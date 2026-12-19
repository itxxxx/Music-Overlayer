//! The device-wide equalizer, through Equalizer APO. Windows has no API for one app to equalize
//! another app's sound; that takes an audio driver component, and Equalizer APO (free, open
//! source) is one. The overlay installs it for the user, writes its bands to its own file in
//! Equalizer APO's config folder and adds one Include line to config.txt. Equalizer APO applies
//! the files again the moment they change.
// Some of the API is for the UI to use as it grows (the device picker, the download page).
#![allow(dead_code)]
use crate::eq;
use crate::model::{ApoStatus, EqSettings, EqTarget};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const INCLUDE_FILE: &str = "music-overlayer-eq.txt";
/// Project page, offered if the automatic install can't run.
pub const DOWNLOAD_URL: &str = "https://sourceforge.net/projects/equalizerapo/";
/// Official Equalizer APO installer (64-bit), newest first.
const ENGINE_DOWNLOADS: [&str; 3] = [
    "https://downloads.sourceforge.net/project/equalizerapo/1.4.2/EqualizerAPO-x64-1.4.2.exe",
    "https://sourceforge.net/projects/equalizerapo/files/1.4.2/EqualizerAPO-x64-1.4.2.exe/download",
    "https://sourceforge.net/projects/equalizerapo/files/latest/download",
];
/// SourceForge only redirects straight to the file for download tools.
const DOWNLOAD_USER_AGENT: &str = "Wget/1.21.4";
const START_MARK: &str = "# >>> Music Overlayer equalizer";
const END_MARK: &str = "# <<< Music Overlayer equalizer";
const BLOCK_START: &str = "# >>> Music Overlayer equalizer (added by Music Overlayer - delete these lines to unlink it)";
/// What other builds wrote (early ones named "Music Widget", test builds named "Starover"):
/// replaced when linking.
const LEGACY_MARKS: [(&str, &str); 2] =
    [("# >>> Music Widget equalizer", "# <<< Music Widget equalizer"), ("# >>> Starover equalizer", "# <<< Starover equalizer")];
const LEGACY_FILES: [&str; 2] = ["music-widget-eq.txt", "starover-eq.txt"];
/// `R`: `$` also matches before "\r\n", as JavaScript's multiline `$` does.
static INCLUDE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?imR)^[ \t]*Include:[ \t]*music-overlayer-eq\.txt[ \t]*$").unwrap());

/// Where Equalizer APO keeps its config, and where it's installed (None with an override).
#[derive(Clone, Debug, PartialEq)]
struct Location {
    config_dir: PathBuf,
    install_dir: Option<PathBuf>,
}

/// Where to look and what to keep: the defaults find the real Equalizer APO; tests point both
/// at a temp folder.
#[derive(Clone, Debug, Default)]
pub struct ApoPaths {
    /// Use this folder as Equalizer APO's config folder (it must hold config.txt), instead of
    /// looking in the registry and Program Files. MUSIC_OVERLAYER_APO_DIR does the same.
    pub config_dir: Option<PathBuf>,
    /// Where the time of the overlay's last install is kept (for the restart-pending check).
    /// None: %APPDATA%\Music Overlayer Native\equalizer-apo-installed-at.txt.
    pub state_file: Option<PathBuf>,
    /// Never download or run anything (tests).
    pub no_install: bool,
}

enum Job {
    Refresh,
    Apply(EqSettings),
    Install,
}

struct Shared {
    status: Mutex<ApoStatus>,
    location: Mutex<Option<Location>>,
    repaint: Box<dyn Fn() + Send + Sync>,
    paths: ApoPaths,
}

pub struct Apo {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    /// The last settings sent to be written: apply() is a no-op when they haven't changed.
    last: Mutex<Option<EqSettings>>,
}

impl Apo {
    pub fn new(repaint: impl Fn() + Send + Sync + 'static) -> Apo {
        Apo::with_paths(repaint, ApoPaths::default())
    }

    /// As new(), looking where `paths` says. Detects Equalizer APO and links the overlay's file
    /// to it on its own thread straight away.
    pub fn with_paths(repaint: impl Fn() + Send + Sync + 'static, paths: ApoPaths) -> Apo {
        let shared = Arc::new(Shared {
            status: Mutex::new(ApoStatus::default()),
            location: Mutex::new(None),
            repaint: Box::new(repaint),
            paths,
        });
        let (jobs, rx) = mpsc::channel();
        let worker = shared.clone();
        let spawned = std::thread::Builder::new().name("equalizer-apo".into()).spawn(move || worker.run(rx));
        if let Err(e) = spawned {
            shared.set(|s| s.error = Some(format!("Couldn't start the equalizer's helper thread: {e}")));
        }
        let _ = jobs.send(Job::Refresh);
        Apo { shared, jobs, last: Mutex::new(None) }
    }

    pub fn status(&self) -> ApoStatus {
        lock(&self.shared.status).clone()
    }

    /// Writes the overlay's settings file (flat when off or the target isn't the device). Cheap
    /// when nothing changed; the writing happens on the helper thread, the latest settings win.
    pub fn apply(&self, eq: &EqSettings) {
        let mut last = lock(&self.last);
        if last.as_ref() == Some(eq) {
            return;
        }
        *last = Some(eq.clone());
        let _ = self.jobs.send(Job::Apply(eq.clone()));
    }

    /// Looks for Equalizer APO again and links the overlay's file (after it was installed by
    /// hand, say).
    pub fn refresh(&self) {
        let _ = self.jobs.send(Job::Refresh);
    }

    /// Downloads and runs Equalizer APO's setup (Windows asks for permission). Its setup window
    /// lets the user tick the speakers or headphones to equalize.
    pub fn install(&self) {
        let mut status = lock(&self.shared.status);
        if status.installing || status.installed {
            return;
        }
        // Shown at once; the helper thread keeps it up until setup has finished.
        status.installing = true;
        status.error = None;
        drop(status);
        (self.shared.repaint)();
        let _ = self.jobs.send(Job::Install);
    }

    /// Opens Equalizer APO's own editor.
    pub fn open_editor(&self) {
        self.open_tool("Editor.exe");
    }

    /// Equalizer APO's device picker, to choose which speakers or headphones get the equalizer.
    pub fn open_device_picker(&self) {
        self.open_tool("Configurator.exe");
    }

    /// Whether Equalizer APO's editor can be opened (it's installed where we found it).
    pub fn can_open_editor(&self) -> bool {
        lock(&self.shared.location).as_ref().and_then(|l| l.install_dir.as_ref()).is_some_and(|d| d.join("Editor.exe").exists())
    }

    fn open_tool(&self, exe: &str) {
        let install_dir = lock(&self.shared.location).as_ref().and_then(|l| l.install_dir.clone());
        let Some(path) = install_dir.map(|d| d.join(exe)).filter(|p| p.exists()) else { return };
        shell_open(&path);
    }
}

impl Shared {
    fn run(&self, rx: Receiver<Job>) {
        let mut latest: Option<EqSettings> = None;
        while let Ok(first) = rx.recv() {
            // Coalesce: of several settings waiting, only the newest is written.
            let mut jobs = vec![first];
            jobs.extend(rx.try_iter());
            let mut refresh = false;
            let mut install = false;
            let mut write = false;
            for job in jobs {
                match job {
                    Job::Refresh => refresh = true,
                    Job::Install => install = true,
                    Job::Apply(eq) => {
                        latest = Some(eq);
                        write = true;
                    }
                }
            }
            if install {
                self.install(latest.as_ref());
            } else if refresh {
                self.refresh(latest.as_ref());
            } else if write && let Some(eq) = &latest {
                self.write_settings(eq);
            }
        }
    }

    /// Re-detects the engine, links the overlay's file to it, and writes the settings.
    fn refresh(&self, eq: Option<&EqSettings>) {
        self.detect();
        let status = lock(&self.status).clone();
        if status.installed && !status.connected {
            self.connect(eq);
        } else if status.connected && let Some(eq) = eq {
            self.write_settings(eq);
        }
    }

    fn set(&self, change: impl FnOnce(&mut ApoStatus)) {
        let restart_pending = self.restart_pending();
        let changed = {
            let mut status = lock(&self.status);
            let before = status.clone();
            change(&mut status);
            status.restart_pending = restart_pending;
            *status != before
        };
        if changed {
            (self.repaint)();
        }
    }

    fn state_file(&self) -> Option<PathBuf> {
        self.paths.state_file.clone().or_else(|| {
            let appdata = std::env::var_os("APPDATA")?;
            Some(PathBuf::from(appdata).join("Music Overlayer Native").join("equalizer-apo-installed-at.txt"))
        })
    }

    fn installed_at(&self) -> Option<u64> {
        std::fs::read_to_string(self.state_file()?).ok()?.trim().parse().ok()
    }

    /// Installed since Windows last started: it's only heard after a restart.
    fn restart_pending(&self) -> bool {
        let Some(installed_at) = self.installed_at() else { return false };
        boot_time_ms().is_some_and(|booted| booted < installed_at)
    }

    fn detect(&self) {
        let location = locate(self.paths.config_dir.as_deref());
        *lock(&self.location) = location.clone();
        match location {
            None => self.set(|s| {
                s.installed = false;
                s.connected = false;
                s.config_dir = None;
            }),
            Some(location) => {
                let connected = std::fs::read_to_string(location.config_dir.join("config.txt"))
                    .map(|text| INCLUDE_LINE.is_match(&text))
                    .unwrap_or(false);
                self.set(|s| {
                    s.installed = true;
                    s.connected = connected;
                    s.config_dir = Some(location.config_dir.display().to_string());
                });
            }
        }
    }

    fn location(&self) -> Option<Location> {
        lock(&self.location).clone()
    }

    /// Writes the overlay's settings file: flat when the equalizer is off or works on the music
    /// only (then the overlay's own audio path equalizes, and the device must stay as it is).
    fn write_settings(&self, eq: &EqSettings) {
        let Some(location) = self.location() else { return };
        let bypass = (eq.target != EqTarget::Device).then_some(eq::MUSIC_ONLY_NOTE);
        let text = eq::apo_config_text(eq, &eq::preset_name(eq), bypass);
        let path = location.config_dir.join(INCLUDE_FILE);
        // Equalizer APO reloads on every change: leave the file alone when it's the same.
        if std::fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
            if lock(&self.status).error.is_some() {
                self.set(|s| s.error = None);
            }
            return;
        }
        match write_atomic(&path, text.as_bytes()) {
            Ok(()) => {
                if lock(&self.status).error.is_some() {
                    self.set(|s| s.error = None);
                }
            }
            Err(e) => self.set(|s| s.error = Some(describe_error(&e, &location.config_dir))),
        }
    }

    /// Adds the Include line to Equalizer APO's config.txt (once), after writing the settings
    /// file so it never includes a file that isn't there.
    fn connect(&self, eq: Option<&EqSettings>) {
        let Some(location) = self.location() else { return };
        let fallback = EqSettings::default();
        self.write_settings(eq.unwrap_or(&fallback));
        if lock(&self.status).error.is_some() {
            return;
        }
        let config_file = location.config_dir.join("config.txt");
        let result = (|| -> std::io::Result<()> {
            let original = std::fs::read_to_string(&config_file)?;
            let text = link_config(&original);
            if text != original {
                write_atomic(&config_file, text.as_bytes())?;
            }
            for file in LEGACY_FILES {
                let _ = std::fs::remove_file(location.config_dir.join(file));
            }
            Ok(())
        })();
        match result {
            Ok(()) => self.set(|s| {
                s.connected = true;
                s.error = None;
            }),
            Err(e) => self.set(|s| s.error = Some(describe_error(&e, &location.config_dir))),
        }
    }

    fn install(&self, eq: Option<&EqSettings>) {
        self.detect();
        if lock(&self.status).installed {
            self.set(|s| s.installing = false);
            self.refresh(eq);
            return;
        }
        self.set(|s| {
            s.installing = true;
            s.error = None;
        });
        let result = if self.paths.no_install { Err("Installing is turned off here.".to_string()) } else { self.download_and_run() };
        self.detect();
        let installed = lock(&self.status).installed;
        if installed {
            self.remember_install();
        }
        let error = match result {
            Ok(code) if !installed && code != 0 => Some("Setup closed before Equalizer APO was installed.".to_string()),
            Ok(_) => None,
            Err(e) => Some(e),
        };
        self.set(|s| {
            s.installing = false;
            if error.is_some() {
                s.error = error;
            }
        });
        if installed {
            self.refresh(eq);
        }
    }

    fn remember_install(&self) {
        if let Some(file) = self.state_file() {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = write_atomic(&file, now_ms().to_string().as_bytes());
        }
    }

    /// Downloads the official setup to the temp folder, runs it elevated, then deletes it.
    fn download_and_run(&self) -> Result<i32, String> {
        let target = std::env::temp_dir().join("EqualizerAPO-setup.exe");
        download_engine(&target)?;
        let code = run_elevated(&target);
        let _ = std::fs::remove_file(&target);
        code
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The override (or MUSIC_OVERLAYER_APO_DIR) if it holds config.txt; otherwise the registry's
/// paths, then Program Files: the first with a config.txt.
fn locate(override_dir: Option<&Path>) -> Option<Location> {
    let env_dir = std::env::var_os("MUSIC_OVERLAYER_APO_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    if let Some(dir) = override_dir.map(Path::to_path_buf).or(env_dir) {
        return dir.join("config.txt").exists().then_some(Location { config_dir: dir, install_dir: None });
    }
    let mut candidates = Vec::new();
    let registry = read_registry(r"HKLM\SOFTWARE\EqualizerAPO");
    let value = |name: &str| registry.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    if let Some(config) = value("ConfigPath") {
        candidates.push(Location { config_dir: config.into(), install_dir: value("InstallPath").map(PathBuf::from) });
    }
    if let Some(install) = value("InstallPath") {
        candidates.push(Location { config_dir: Path::new(&install).join("config"), install_dir: Some(install.into()) });
    }
    let bases = [std::env::var("ProgramW6432").ok(), std::env::var("ProgramFiles").ok(), Some(r"C:\Program Files".to_string())];
    for base in bases.into_iter().flatten().filter(|b| !b.is_empty()) {
        let install = Path::new(&base).join("EqualizerAPO");
        candidates.push(Location { config_dir: install.join("config"), install_dir: Some(install) });
    }
    candidates.into_iter().find(|c| c.config_dir.join("config.txt").exists())
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn system32(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let path = root.join("System32").join(exe);
    if path.exists() { path } else { PathBuf::from(exe) }
}

/// The string values of a registry key, from the 64-bit view (as reg.exe prints them).
fn read_registry(key: &str) -> Vec<(String, String)> {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new(system32("reg.exe"))
        .args(["query", key, "/reg:64"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(output) = output else { return Vec::new() };
    if !output.status.success() {
        return Vec::new();
    }
    parse_reg_output(&String::from_utf8_lossy(&output.stdout))
}

fn parse_reg_output(text: &str) -> Vec<(String, String)> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s+(\S+)\s+REG_(?:EXPAND_)?SZ\s+(.*)$").unwrap());
    text.lines()
        .filter_map(|line| LINE.captures(line.trim_end_matches('\r')))
        .map(|c| (c[1].to_string(), c[2].trim().to_string()))
        .collect()
}

/// config.txt with the overlay's block added (once) and older builds' links taken out.
fn link_config(original: &str) -> String {
    let mut text = strip_links(original, &LEGACY_MARKS, &LEGACY_FILES);
    if !INCLUDE_LINE.is_match(&text) {
        let eol = if text.contains("\r\n") || !text.contains('\n') { "\r\n" } else { "\n" };
        let lead = if text.is_empty() || text.ends_with('\n') { "" } else { eol };
        // Device and Channel reset, so the overlay's bands apply to every device and channel
        // whatever the lines above selected.
        let include = format!("Include: {INCLUDE_FILE}");
        let block = [BLOCK_START, "Device: all", "Channel: all", include.as_str(), END_MARK].join(eol);
        text = format!("{text}{lead}{block}{eol}");
    }
    text
}

/// What unlinking does: config.txt without the overlay's block (nor older builds').
pub fn unlink_config(text: &str) -> String {
    let mut marks = vec![(START_MARK, END_MARK)];
    marks.extend(LEGACY_MARKS);
    let mut files = vec![INCLUDE_FILE];
    files.extend(LEGACY_FILES);
    strip_links(text, &marks, &files)
}

/// Removes the marked blocks and the Include lines of these files.
fn strip_links(text: &str, marks: &[(&str, &str)], files: &[&str]) -> String {
    let mut next = text.to_string();
    for (start, end) in marks {
        let block = Regex::new(&format!(r"(\r?\n)?{}[^\r\n]*[\s\S]*?{}[^\r\n]*(\r?\n)?", regex::escape(start), regex::escape(end))).unwrap();
        next = block
            .replace_all(&next, |c: &regex::Captures| match (c.get(1), c.get(2)) {
                // Between two lines: keep one line break.
                (Some(before), Some(_)) => before.as_str().to_string(),
                _ => String::new(),
            })
            .into_owned();
    }
    for file in files {
        let line = Regex::new(&format!(r"(?im)^[ \t]*Include:[ \t]*{}[ \t]*(\r?\n|$)", regex::escape(file))).unwrap();
        next = line.replace_all(&next, "").into_owned();
    }
    next
}

/// Writes next to the file and renames over it, so Equalizer APO (or a crash) never sees half.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn describe_error(error: &std::io::Error, dir: &Path) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return format!(
            "Windows blocked writing to {}. Give your account write access to that folder, or start Music Overlayer once as administrator.",
            dir.display()
        );
    }
    format!("Couldn't update the equalizer: {error}")
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetTickCount64() -> u64;
}

/// When Windows last started (Unix ms).
fn boot_time_ms() -> Option<u64> {
    // SAFETY: no arguments, no side effects.
    let uptime = unsafe { GetTickCount64() };
    now_ms().checked_sub(uptime)
}

/// Fetches the official installer; refuses anything that isn't a Windows program (an error
/// page, say).
fn download_engine(target: &Path) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();
    let mut last_error = "no connection".to_string();
    for url in ENGINE_DOWNLOADS {
        let attempt = (|| -> Result<(), String> {
            let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
            let data = response.body_mut().with_config().limit(200 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())?;
            if data.len() < 1_000_000 || data[0] != b'M' || data[1] != b'Z' {
                return Err("the download was not an installer".into());
            }
            std::fs::write(target, &data).map_err(|e| e.to_string())
        })();
        match attempt {
            Ok(()) => return Ok(()),
            Err(e) => last_error = e,
        }
    }
    Err(format!("Couldn't download Equalizer APO ({last_error})."))
}

/// Runs `file` elevated (Windows asks for permission) and waits; its exit code.
fn run_elevated(file: &Path) -> Result<i32, String> {
    use std::os::windows::process::CommandExt;
    let command = "$p = Start-Process -FilePath $env:MO_FILE -Verb RunAs -Wait -PassThru; exit $p.ExitCode";
    let output = std::process::Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", command])
        .env("MO_FILE", file)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Couldn't start the installer: {e}"))?;
    let code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
    // Saying no to Windows' permission prompt ends Start-Process with an error ("canceled").
    if code != 0 && (stderr.contains("cancel") || stderr.contains("annul")) {
        return Err("Installation was cancelled.".into());
    }
    Ok(code)
}

fn shell_open(path: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let file = HSTRING::from(path.as_os_str());
    // SAFETY: both strings outlive the call; ShellExecute copes with an elevated target.
    unsafe {
        ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mo-apo-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_for(apo: &Apo, what: impl Fn(&ApoStatus) -> bool) -> ApoStatus {
        for _ in 0..200 {
            let status = apo.status();
            if what(&status) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out: {:?}", apo.status());
    }

    #[test]
    fn links_config_once_and_strips_legacy() {
        let original = "Preamp: -3 dB\r\n# >>> Music Widget equalizer (old)\r\nInclude: music-widget-eq.txt\r\n# <<< Music Widget equalizer\r\nGraphicEQ: 25 0\r\nInclude: starover-eq.txt\r\n";
        let linked = link_config(original);
        assert_eq!(
            linked,
            "Preamp: -3 dB\r\nGraphicEQ: 25 0\r\n# >>> Music Overlayer equalizer (added by Music Overlayer - delete these lines to unlink it)\r\nDevice: all\r\nChannel: all\r\nInclude: music-overlayer-eq.txt\r\n# <<< Music Overlayer equalizer\r\n"
        );
        assert_eq!(link_config(&linked), linked);
        assert!(INCLUDE_LINE.is_match(&linked));
        assert_eq!(unlink_config(&linked), "Preamp: -3 dB\r\nGraphicEQ: 25 0\r\n");
        // Unix line endings and no final line break.
        assert_eq!(link_config("A: 1\nB: 2"), format!("A: 1\nB: 2\n{BLOCK_START}\nDevice: all\nChannel: all\nInclude: {INCLUDE_FILE}\n{END_MARK}\n"));
        // A hand-written Include line counts.
        assert_eq!(link_config("  include:  Music-Overlayer-EQ.txt \r\n"), "  include:  Music-Overlayer-EQ.txt \r\n");
    }

    #[test]
    fn reads_reg_output() {
        let text = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\EqualizerAPO\r\n    InstallPath    REG_SZ    D:\\Apps\\Equalizer\r\n    ConfigPath    REG_SZ    D:\\Apps\\Equalizer\\config\r\n    Count    REG_DWORD    0x1\r\n";
        assert_eq!(
            parse_reg_output(text),
            vec![("InstallPath".into(), "D:\\Apps\\Equalizer".into()), ("ConfigPath".into(), "D:\\Apps\\Equalizer\\config".into())]
        );
    }

    #[test]
    fn detects_links_and_writes_in_a_temp_dir() {
        let dir = temp_dir("flow");
        std::fs::write(dir.join("config.txt"), "Preamp: 0 dB\r\n").unwrap();
        std::fs::write(dir.join("starover-eq.txt"), "old").unwrap();
        let repaints = Arc::new(AtomicUsize::new(0));
        let counter = repaints.clone();
        let paths = ApoPaths { config_dir: Some(dir.clone()), state_file: Some(dir.join("installed-at.txt")), no_install: true };
        let apo = Apo::with_paths(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
            paths,
        );
        let status = wait_for(&apo, |s| s.connected);
        assert!(status.installed && status.error.is_none() && !status.restart_pending);
        assert_eq!(status.config_dir.as_deref(), Some(dir.display().to_string().as_str()));
        assert!(repaints.load(Ordering::SeqCst) > 0);
        assert!(!dir.join("starover-eq.txt").exists());
        let config = std::fs::read_to_string(dir.join("config.txt")).unwrap();
        assert!(config.starts_with("Preamp: 0 dB\r\n# >>> Music Overlayer equalizer"));

        let rock = EqSettings {
            target: EqTarget::Device,
            gains: [5.0, 4.0, 2.5, -0.5, -1.5, -0.5, 1.5, 3.0, 4.0, 4.5],
            preset_id: "rock".into(),
            ..EqSettings::default()
        };
        let file = dir.join(INCLUDE_FILE);
        let wait_file = |what: &dyn Fn(&str) -> bool| {
            for _ in 0..200 {
                if std::fs::read_to_string(&file).is_ok_and(|t| what(&t)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("file never matched: {:?}", std::fs::read_to_string(&file));
        };
        apo.apply(&rock);
        wait_file(&|t| t.contains("Filter 10: ON PK Fc 16000 Hz Gain 4.5 dB Q 1.41"));
        // Music only: flat, with the reason.
        apo.apply(&EqSettings { target: EqTarget::Music, ..rock.clone() });
        wait_file(&|t| t.contains("\"Music only\" mode") && !t.contains("Filter"));
        apo.apply(&EqSettings { enabled: false, ..rock.clone() });
        wait_file(&|t| t.contains("switched off") && !t.contains("Filter"));
        // No temp files left behind.
        let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(leftovers, 0);

        // Installing is refused here, and says so.
        std::fs::remove_file(dir.join("config.txt")).unwrap();
        apo.refresh();
        wait_for(&apo, |s| !s.installed);
        apo.install();
        let status = wait_for(&apo, |s| !s.installing && s.error.is_some());
        assert!(!status.installed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_pending_after_install() {
        let dir = temp_dir("restart");
        std::fs::write(dir.join("config.txt"), "").unwrap();
        let state = dir.join("installed-at.txt");
        std::fs::write(&state, now_ms().to_string()).unwrap();
        let paths = ApoPaths { config_dir: Some(dir.clone()), state_file: Some(state.clone()), no_install: true };
        let apo = Apo::with_paths(|| {}, paths);
        let status = wait_for(&apo, |s| s.connected);
        assert!(status.restart_pending);
        // Installed before Windows started: nothing pending.
        std::fs::write(&state, "1000").unwrap();
        apo.refresh();
        wait_for(&apo, |s| !s.restart_pending);
        let config = std::fs::read_to_string(dir.join("config.txt")).unwrap();
        assert!(config.starts_with(BLOCK_START) && config.ends_with("\r\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
