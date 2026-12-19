//! The per-app volume Windows keeps for each app (the volume mixer), on every output device.
//! Ported from AudioApps in resources/media-native.cs: sessions are matched to a media
//! session's app id by process name, and every process of the app counts (browsers have many).
//! Needs COM on the calling thread; the COM objects never leave it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    ISimpleAudioVolume, eRender,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{GUID, Interface, PWSTR};

use super::devices::{enumerator, take_pwstr};

/// Re-read the sessions this often at most, normally.
const REFRESH_EVERY: Duration = Duration::from_millis(3000);
/// Right after a player is moved to another device, its sound shows up there as a new session:
/// look this often for a while (see refresh_soon).
const REFRESH_FAST: Duration = Duration::from_millis(250);
/// A player that just started may not have had a session at the last read: read again when
/// nothing matched and the last read is older than this.
const REREAD_AFTER: Duration = Duration::from_millis(500);

/// Marks the overlay's own volume changes, so they can be told from the user's.
const OWN_CHANGES: GUID = GUID::from_u128(0x5a0c2b6e_3c1b_4b57_9a9e_6d3b1f4e2c71);

/// App ids that don't contain their process name: a part of the id -> process names.
const ALIASES: &[&[&str]] = &[
    &["spotify", "spotify"],
    &["edge", "msedge"],
    &["chrome", "chrome"],
    &["chromium", "chromium"],
    &["brave", "brave"],
    &["opera", "opera"],
    &["vivaldi", "vivaldi"],
    &["yandex", "browser"],
    &["thebrowsercompany", "arc"],
    &["applemusic", "applemusic", "amplibraryagent"],
    &["itunes", "itunes"],
    &["zunemusic", "microsoft.media.player", "music.ui"],
    &["deezer", "deezer"],
    &["tidal", "tidal", "tidalplayer"],
    &["amazon", "amazon music", "amazonmusic"],
    &["youtubemusic", "youtube music"],
    &["foobar2000", "foobar2000"],
    &["musicbee", "musicbee"],
    &["aimp", "aimp"],
    &["winamp", "winamp"],
    &["videolan", "vlc"],
    &["vlc", "vlc"],
    &["qobuz", "qobuz"],
    &["soundcloud", "soundcloud"],
    &["pandora", "pandora"],
    &["audacious", "audacious"],
    &["cider", "cider"],
];

/// Words in app ids that say nothing about which app it is ("Opera.Browser.Stable"): as a
/// process name they would match another app ("browser" is Yandex's).
const COMMON_PARTS: &[&str] = &[
    "exe", "app", "application", "browser", "stable", "beta", "dev", "canary", "nightly", "desktop", "player", "music", "media",
    "software", "inc", "ltd", "llc", "corp", "win32", "win64", "x64",
];

/// Firefox and its forks use a hash of their install folder as their app id.
const MOZILLA_PROCESSES: &[&str] = &["firefox", "librewolf", "waterfox", "floorp", "zen", "mullvadbrowser", "palemoon", "seamonkey"];

fn letters(value: &str) -> String {
    value.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn is_hex_id(value: &str) -> bool {
    value.len() == 16 && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Process names (lower case, no .exe) that can belong to a media session's app id.
pub fn candidates_for(app_id: &str) -> Vec<String> {
    let mut names = Vec::new();
    if app_id.is_empty() {
        return names;
    }
    let id = app_id.to_lowercase();
    let mut bare = id.strip_suffix(".exe").unwrap_or(&id).to_string();
    names.push(bare.clone());
    if let Some(bang) = bare.find('!') {
        names.push(bare[bang + 1..].to_string());
        bare.truncate(bang);
    }
    // "C:\Program Files\App\app.exe" -> "app". Only the file name is split into parts: the
    // folders above it (the user's name, "Program Files", "Brave-Browser") would match
    // unrelated processes.
    let slash = bare.rfind(['\\', '/']);
    let leaf = match slash {
        Some(at) => bare[at + 1..].to_string(),
        None => bare.clone(),
    };
    if slash.is_some() {
        names.push(leaf.clone());
    }
    for part in leaf.split(['.', '_', '-', ' ']) {
        if part.chars().count() >= 3 && !COMMON_PARTS.contains(&part) {
            names.push(part.to_string());
        }
    }
    if is_hex_id(app_id) {
        names.extend(MOZILLA_PROCESSES.iter().map(|s| s.to_string()));
    }
    let compact = letters(app_id);
    for alias in ALIASES {
        if compact.contains(alias[0]) {
            names.extend(alias[1..].iter().map(|s| s.to_string()));
        }
    }
    names
}

/// Which of these process names (lower case, no .exe) belong to the app id.
pub fn match_processes(app_id: &str, processes: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let names = candidates_for(app_id);
    if names.is_empty() {
        return found;
    }
    for process in processes {
        if names.contains(process) && !found.contains(process) {
            found.push(process.clone());
        }
    }
    if !found.is_empty() {
        return found;
    }
    // Loose match: the app id spells out the process name (TIDAL, YouTube Music, ...).
    let compact = letters(app_id);
    for process in processes {
        let short = letters(process);
        if short.chars().count() >= 5 && compact.contains(&short) && !found.contains(process) {
            found.push(process.clone());
        }
    }
    found
}

/// Every running process of the app, found by name from Windows' process list rather than from
/// its audio sessions: a route must be undone even for a process that has no session right now
/// (a browser restarts its audio process at times, and the old list loses track of it).
pub fn all_process_ids(app_id: &str) -> Vec<u32> {
    let mut pids = vec![0u32; 4096];
    let mut used = 0u32;
    // SAFETY: the buffer is as big as stated; `used` gets the bytes written.
    let ok = unsafe { windows::Win32::System::ProcessStatus::K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut used) };
    if !ok.as_bool() {
        return Vec::new();
    }
    pids.truncate(used as usize / 4);
    let named: Vec<(u32, String)> = pids.into_iter().filter(|&pid| pid != 0).filter_map(|pid| process_name(pid).map(|name| (pid, name))).collect();
    let mut names: Vec<String> = Vec::new();
    for (_, name) in &named {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    let matched = match_processes(app_id, &names);
    named.into_iter().filter(|(_, name)| matched.contains(name)).map(|(pid, _)| pid).collect()
}

/// A process's file name without ".exe", lower case, as .NET's Process.ProcessName gives it.
fn process_name(pid: u32) -> Option<String> {
    // SAFETY: the handle is opened and closed here; the buffer outlives the call.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let read = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        read.ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_lowercase();
        let name = file.strip_suffix(".exe").unwrap_or(&file).to_string();
        (!name.is_empty()).then_some(name)
    }
}

struct Session {
    pid: u32,
    process: String,
    /// Endpoint id of the output device the session plays on.
    device_id: String,
    control: IAudioSessionControl2,
    volume: Option<ISimpleAudioVolume>,
}

impl Session {
    fn level(&self) -> Option<f32> {
        // SAFETY: a COM call on an interface this session holds.
        self.volume.as_ref().and_then(|v| unsafe { v.GetMasterVolume() }.ok())
    }

    fn set_level(&self, level: f32) -> bool {
        // SAFETY: as above; OWN_CHANGES outlives the call.
        self.volume.as_ref().is_some_and(|v| unsafe { v.SetMasterVolume(level, &OWN_CHANGES) }.is_ok())
    }

    fn active(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.control.GetState() }.is_ok_and(|state| state == AudioSessionStateActive)
    }
}

fn same_device(a: &str, b: &str) -> bool {
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

/// One app's volume as the Windows mixer shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct AppVolume {
    pub level: f32,
    pub muted: bool,
    /// Process names that matched, for diagnostics.
    pub processes: Vec<String>,
}

/// One session, for diagnostics and tests.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub pid: u32,
    pub process: String,
    pub device_id: String,
    pub active: bool,
    pub level: Option<f32>,
    pub muted: Option<bool>,
}

#[derive(Default)]
pub struct Sessions {
    list: Vec<Session>,
    names: HashMap<u32, String>,
    refreshed_at: Option<Instant>,
    fast_until: Option<Instant>,
    pub last_error: Option<String>,
}

impl Sessions {
    /// Re-reads every app's audio session on every active output device.
    pub fn refresh(&mut self) {
        self.refreshed_at = Some(Instant::now());
        self.list.clear();
        let mut alive = HashSet::new();
        match self.read(&mut alive) {
            Ok(()) => self.last_error = None,
            Err(error) => self.last_error = Some(error.message()),
        }
        // Forget processes that have gone, so a reused id gets its new name.
        self.names.retain(|pid, _| alive.contains(pid));
    }

    fn read(&mut self, alive: &mut HashSet<u32>) -> windows::core::Result<()> {
        // SAFETY: COM calls on interfaces held here; a failing device or session is skipped.
        unsafe {
            let devices = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for index in 0..devices.GetCount()? {
                let Ok(device) = devices.Item(index) else { continue };
                let device_id = device.GetId().map(take_pwstr).unwrap_or_default();
                let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let Ok(list) = manager.GetSessionEnumerator() else { continue };
                let Ok(count) = list.GetCount() else { continue };
                for i in 0..count {
                    let Ok(control) = list.GetSession(i).and_then(|c| c.cast::<IAudioSessionControl2>()) else { continue };
                    let keep = control.GetState().is_ok_and(|state| state != AudioSessionStateExpired);
                    let pid = if keep { control.GetProcessId().unwrap_or(0) } else { 0 };
                    if pid == 0 {
                        continue;
                    }
                    let name = match self.names.get(&pid) {
                        Some(name) => Some(name.clone()),
                        None => process_name(pid),
                    };
                    let Some(name) = name else { continue };
                    self.names.insert(pid, name.clone());
                    alive.insert(pid);
                    let volume = control.cast::<ISimpleAudioVolume>().ok();
                    self.list.push(Session { pid, process: name, device_id: device_id.clone(), control, volume });
                }
            }
        }
        Ok(())
    }

    fn refresh_if_stale(&mut self) {
        let now = Instant::now();
        let fast = self.fast_until.is_some_and(|until| now < until);
        let every = if fast { REFRESH_FAST } else { REFRESH_EVERY };
        if self.refreshed_at.is_none_or(|at| now.duration_since(at) > every) {
            self.refresh();
        }
    }

    /// Read the sessions more often for the next `duration`: a player just moved to another
    /// output device gets a new session there (with the volume Windows remembers for it).
    pub fn refresh_soon(&mut self, duration: Duration) {
        self.fast_until = Some(Instant::now() + duration);
        self.refreshed_at = None;
    }

    fn matching(&self, app_id: &str) -> Vec<&Session> {
        let mut processes: Vec<String> = Vec::new();
        for session in &self.list {
            if !processes.contains(&session.process) {
                processes.push(session.process.clone());
            }
        }
        let matched = match_processes(app_id, &processes);
        self.list.iter().filter(|s| matched.contains(&s.process)).collect()
    }

    /// Matches, reading again if nothing matched and the last read is a while ago.
    fn matching_fresh(&mut self, app_id: &str) -> Vec<&Session> {
        let reread = self.matching(app_id).is_empty() && self.refreshed_at.is_none_or(|at| at.elapsed() > REREAD_AFTER);
        if reread {
            self.refresh();
        }
        self.matching(app_id)
    }

    /// Ids of the processes that play the app's sound (each has an audio session).
    pub fn process_ids(&mut self, app_id: &str) -> Vec<u32> {
        self.refresh_if_stale();
        let mut ids = Vec::new();
        for session in self.matching_fresh(app_id) {
            if !ids.contains(&session.pid) {
                ids.push(session.pid);
            }
        }
        ids
    }

    /// Whether the app has any audio session now (it runs and has made a sound).
    pub fn has_sessions(&mut self, app_id: &str) -> bool {
        self.refresh_if_stale();
        !self.matching(app_id).is_empty()
    }

    /// The mixer level of the app behind a media session. `routed_to` says which device the
    /// overlay sent a process to: that session is the one that plays (the one left on the old
    /// device keeps its own volume but plays nothing).
    pub fn get(&mut self, app_id: &str, routed_to: &dyn Fn(u32) -> Option<String>) -> Option<AppVolume> {
        self.refresh_if_stale();
        let matches = self.matching_fresh(app_id);
        let on_routed: Vec<&Session> = matches
            .iter()
            .copied()
            .filter(|s| routed_to(s.pid).is_some_and(|endpoint| same_device(&s.device_id, &endpoint)))
            .collect();
        let matches = if on_routed.is_empty() { matches } else { on_routed };
        // The loudest session that's playing (an app can have one per output device, each with
        // its own volume), or the first one when none is playing.
        let mut best: Option<(&Session, f32, bool)> = None;
        for session in &matches {
            let Some(level) = session.level() else { continue };
            let active = session.active();
            let better = match best {
                None => true,
                Some((_, best_level, best_active)) => active && (!best_active || level > best_level),
            };
            if better {
                best = Some((session, level, active));
            }
        }
        let (session, level, _) = best?;
        // SAFETY: a COM call on an interface the session holds.
        let muted = unsafe { session.volume.as_ref()?.GetMute() }.ok()?.as_bool();
        let mut processes: Vec<String> = Vec::new();
        for s in &matches {
            if !processes.contains(&s.process) {
                processes.push(s.process.clone());
            }
        }
        Some(AppVolume { level: (level.clamp(0.0, 1.0) * 1000.0).round() / 1000.0, muted, processes })
    }

    /// Sets the app's volume (0 to 1) in every session it has. `fresh`: read the sessions again
    /// first, so one that just appeared (the player moved to another device) gets it too.
    /// Returns how many it set.
    pub fn set_level(&mut self, app_id: &str, level: f32, fresh: bool) -> usize {
        let level = level.clamp(0.0, 1.0);
        if fresh {
            self.refresh();
        } else {
            self.refresh_if_stale();
        }
        self.matching_fresh(app_id).iter().filter(|s| s.set_level(level)).count()
    }

    /// Mutes or unmutes the app in every session it has. Returns how many it set.
    pub fn set_muted(&mut self, app_id: &str, muted: bool) -> usize {
        self.refresh_if_stale();
        self.matching_fresh(app_id)
            .iter()
            .filter(|s| {
                // SAFETY: a COM call on an interface the session holds.
                s.volume.as_ref().is_some_and(|v| unsafe { v.SetMute(muted, &OWN_CHANGES) }.is_ok())
            })
            .count()
    }

    /// Sets the app's volume only in its sessions on one output device (VB-CABLE): the overlay
    /// turning a player down there. Its sessions on other devices keep their volume, so it can
    /// never be left quiet on the speakers. Returns how many it set.
    pub fn set_level_on(&mut self, app_id: &str, level: f32, device_id: &str) -> usize {
        if device_id.is_empty() {
            return 0;
        }
        let level = level.clamp(0.0, 1.0);
        self.refresh();
        self.matching(app_id).iter().filter(|s| same_device(&s.device_id, device_id) && s.set_level(level)).count()
    }

    /// Gives back a player the overlay turned down: its sessions on `device_id` (VB-CABLE) go to
    /// `level`, and so do any on other devices still at or below `lowest` (left there by an
    /// earlier version, which turned down every session). A volume the user chose above that is
    /// left alone. Returns how many sessions the app has (0: not running, or no sound yet).
    pub fn restore(&mut self, app_id: &str, level: f32, device_id: &str, lowest: f32) -> usize {
        let level = level.clamp(0.0, 1.0);
        self.refresh();
        let mut found = 0;
        for session in self.matching(app_id) {
            if session.volume.is_none() {
                continue;
            }
            found += 1;
            let Some(current) = session.level() else { continue };
            let on_device = same_device(&session.device_id, device_id);
            if on_device || current <= lowest {
                session.set_level(level);
            }
        }
        found
    }

    /// Every session, read fresh.
    #[cfg(test)]
    pub fn describe(&mut self) -> Vec<SessionInfo> {
        self.refresh();
        self.list
            .iter()
            .map(|s| SessionInfo {
                pid: s.pid,
                process: s.process.clone(),
                device_id: s.device_id.clone(),
                active: s.active(),
                level: s.level(),
                // SAFETY: a COM call on an interface the session holds.
                muted: s.volume.as_ref().and_then(|v| unsafe { v.GetMute() }.ok()).map(|b| b.as_bool()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn matches_processes_like_the_bridge() {
        let running = names(&["spotify", "chrome", "msedge", "opera", "firefox", "discord", "browser", "tidalplayer"]);
        assert_eq!(match_processes("Spotify.exe", &running), names(&["spotify"]));
        assert_eq!(match_processes("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", &running), names(&["spotify"]));
        assert_eq!(match_processes("Chrome", &running), names(&["chrome"]));
        assert_eq!(match_processes("MSEdge", &running), names(&["msedge"]));
        assert_eq!(match_processes("opera.exe", &running), names(&["opera"]));
        // "Browser" says nothing: it must not match Yandex's "browser" process.
        assert_eq!(match_processes("Opera.Browser.Stable", &running), names(&["opera"]));
        assert_eq!(match_processes("308046B0AF4A39CB", &running), names(&["firefox"]));
        // Loose match: the id spells out the process name.
        assert_eq!(match_processes("com.tidal.TidalPlayer", &running), names(&["tidalplayer"]));
        // Folders above the file name don't count.
        assert_eq!(match_processes(r"C:\Users\discord\Apps\opera.exe", &running), names(&["opera"]));
        assert!(match_processes("", &running).is_empty());
        assert!(match_processes("Unknown.Thing", &running).is_empty());
    }
}

#[cfg(test)]
mod by_name {
    /// Read-only: lists the running processes of a browser by name.
    #[test]
    #[ignore]
    fn all_process_ids_finds_a_browser() {
        let pids = super::all_process_ids("opera.exe");
        println!("opera.exe processes: {}", pids.len());
        assert!(!pids.is_empty(), "is Opera running?");
    }
}
