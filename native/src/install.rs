//! The exe installs itself: for the install command (`--install`), and when the old Electron
//! version updates to this one. Its updater downloads the file `latest.yml` names and starts it
//! with `--updated /S` (and `--force-run` to start the app afterwards), as it would its own
//! installer. Started that way, this copy puts itself in place, takes the Electron version away,
//! and starts.
//!
//! Installed: `%LOCALAPPDATA%\Programs\Music Overlayer Native\MusicOverlayer.exe`, a Start menu
//! shortcut, and an entry in Installed apps whose uninstall asks the app to quit first (so players
//! get their volume and device back) and then deletes it all. The settings stay.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};

const APP: &str = "Music Overlayer";
const EXE: &str = "MusicOverlayer.exe";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const KEY: &str = "MusicOverlayerNative";
/// Everything goes in this folder instead, and the registry entry is another: for trying it out.
const TEST_ENV: &str = "MUSIC_OVERLAYER_INSTALL_TEST";
/// How long the Electron version may take to quit, and its uninstaller to finish.
const WAIT_FOR_OLD: Duration = Duration::from_secs(20);

/// How the app was started, as an installer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Asked {
    /// Started by the Electron version's updater: that version goes.
    pub from_old: bool,
    /// The app starts once it's installed.
    pub start: bool,
}

/// Whether these arguments ask the exe to install itself.
pub fn asked(args: &[String]) -> Option<Asked> {
    let has = |flag: &str| args.iter().any(|arg| arg.eq_ignore_ascii_case(flag));
    let from_old = has("--updated") || has("/S");
    (from_old || has("--install")).then(|| Asked { from_old, start: has("--force-run") })
}

/// Where everything goes.
struct Places {
    folder: PathBuf,
    programs: PathBuf,
    desktop: PathBuf,
    key: String,
    test: bool,
}

impl Places {
    fn find() -> Option<Places> {
        if let Some(root) = std::env::var_os(TEST_ENV).map(PathBuf::from) {
            return Some(Places {
                folder: root.join("Programs").join(format!("{APP} Native")),
                programs: root.join("Start menu"),
                desktop: root.join("Desktop"),
                key: format!(r"{UNINSTALL}\{KEY}Test"),
                test: true,
            });
        }
        Some(Places {
            folder: PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join(format!("{APP} Native")),
            programs: known_folder(&FOLDERID_Programs)?,
            desktop: known_folder(&FOLDERID_Desktop)?,
            key: format!(r"{UNINSTALL}\{KEY}"),
            test: false,
        })
    }

    fn exe(&self) -> PathBuf {
        self.folder.join(EXE)
    }

    fn shortcut_in(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{APP}.lnk"))
    }
}

/// Installs this exe; true when it worked. Says what it does in the log.
pub fn run(asked: Asked) -> bool {
    let log = |message: &str| crate::log::log("install", message);
    // SAFETY: once, at the start of the thread that makes the shortcuts.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let Some(places) = Places::find() else {
        log("couldn't find where to install");
        return false;
    };
    let target = places.exe();
    if let Err(error) = put_in_place(&target) {
        log(&format!("couldn't put the app in {}: {error}", places.folder.display()));
        return false;
    }
    log(&format!("installed in {}", places.folder.display()));
    let version = env!("CARGO_PKG_VERSION");
    let shortcut = places.shortcut_in(&places.programs);
    if !add_entry(&places, &shortcut, version) {
        log("couldn't add the entry in Installed apps");
    }
    // The old version's uninstaller takes its shortcuts with it, which have the same names: so
    // it goes first, and the shortcuts are made after.
    let mut desktop = false;
    if asked.from_old && !places.test {
        desktop = places.shortcut_in(&places.desktop).exists();
        remove_old(&log);
    }
    let _ = std::fs::create_dir_all(&places.programs);
    if let Err(error) = make_shortcut(&shortcut, &target, &places.folder) {
        log(&format!("couldn't make the Start menu shortcut: {error}"));
    }
    if desktop && let Err(error) = make_shortcut(&places.shortcut_in(&places.desktop), &target, &places.folder) {
        log(&format!("couldn't make the desktop shortcut: {error}"));
    }
    if asked.start {
        log("starting the installed app");
        let _ = Command::new(&target).current_dir(&places.folder).spawn();
    }
    true
}

/// Copies this exe to `target`. An installed copy that runs is asked to quit first (giving players
/// back their volume and device), and has a few seconds to go.
fn put_in_place(target: &Path) -> std::io::Result<()> {
    let me = std::env::current_exe()?;
    if same_file(&me, target) {
        return Ok(());
    }
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    if target.exists() {
        crate::instance::ask_to_quit();
    }
    let started = Instant::now();
    loop {
        match std::fs::copy(&me, target) {
            Ok(_) => return Ok(()),
            Err(error) if started.elapsed() > Duration::from_secs(10) => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The entry in Installed apps. Its uninstall asks the app to quit, waits for it, then deletes the
/// folder, the shortcut and the entry itself.
fn add_entry(places: &Places, shortcut: &Path, version: &str) -> bool {
    let exe = places.exe();
    let quote = |path: &Path| path.display().to_string().replace('\'', "''");
    let key_path = format!(r"HKCU:\{}", places.key);
    let remove = format!(
        "$exe = '{exe}'; Start-Process -FilePath $exe -ArgumentList '--quit' -Wait -ErrorAction SilentlyContinue; \
         for ($i = 0; $i -lt 40 -and (Get-Process | Where-Object {{ $_.Path -eq $exe }}); $i++) {{ Start-Sleep -Milliseconds 250 }}; \
         Get-Process | Where-Object {{ $_.Path -eq $exe }} | Stop-Process -Force; \
         Remove-Item -LiteralPath '{folder}' -Recurse -Force; Remove-Item -LiteralPath '{shortcut}' -Force -ErrorAction SilentlyContinue; \
         Remove-Item -LiteralPath '{key}' -Recurse -Force",
        exe = quote(&exe),
        folder = quote(&places.folder),
        shortcut = quote(shortcut),
        key = key_path.replace('\'', "''"),
    );
    let Some(key) = Key::create(&places.key) else { return false };
    key.set("DisplayName", APP)
        && key.set("DisplayVersion", version)
        && key.set("Publisher", "ITX")
        && key.set("DisplayIcon", &exe.display().to_string())
        && key.set("InstallLocation", &places.folder.display().to_string())
        && key.set("UninstallString", &format!("powershell.exe -NoProfile -WindowStyle Hidden -Command \"{remove}\""))
        && key.set_number("NoModify", 1)
        && key.set_number("NoRepair", 1)
}

/// An entry of the Electron version in Installed apps.
#[derive(Clone, Debug, PartialEq)]
struct Old {
    key: String,
    /// Its uninstaller and the arguments that make it silent.
    uninstaller: PathBuf,
    args: Vec<String>,
}

impl Old {
    /// The Electron version's exe, next to its uninstaller.
    fn exe(&self) -> PathBuf {
        self.uninstaller.with_file_name(format!("{APP}.exe"))
    }
}

/// The Electron version among Installed apps' entries (key, display name, uninstall command, quiet
/// uninstall command). Its uninstaller is "Uninstall Music Overlayer.exe".
fn find_old(entries: &[(String, String, String, String)]) -> Option<Old> {
    entries.iter().find_map(|(key, name, uninstall, quiet)| {
        if key.eq_ignore_ascii_case(KEY) || !name.starts_with(APP) {
            return None;
        }
        let command = if quiet.is_empty() { format!("{uninstall} /S") } else { quiet.clone() };
        let (program, rest) = split_command(&command)?;
        let uninstaller = PathBuf::from(program);
        let file = uninstaller.file_name()?.to_string_lossy().to_lowercase();
        (file == format!("uninstall {}.exe", APP.to_lowercase())).then(|| {
            let mut args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
            if !args.iter().any(|arg| arg.eq_ignore_ascii_case("/S")) {
                args.push("/S".into());
            }
            Old { key: key.clone(), uninstaller, args }
        })
    })
}

/// A command line's program (quoted or not) and the rest.
fn split_command(command: &str) -> Option<(String, String)> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some((rest[..end].to_string(), rest[end + 1..].trim().to_string()));
    }
    let lower = command.to_lowercase();
    let end = lower.find(".exe").map(|i| i + 4)?;
    Some((command[..end].to_string(), command[end..].trim().to_string()))
}

/// Takes the Electron version away: once it has quit (it's quitting to let its update in), its
/// own uninstaller runs silently. Its settings stay. Starting it with Windows goes too.
fn remove_old(log: &dyn Fn(&str)) {
    let entries = uninstall_entries();
    let Some(old) = find_old(&entries) else {
        log("no Electron version to take away");
        return;
    };
    let exe = old.exe();
    let started = Instant::now();
    while exe.exists() && std::fs::OpenOptions::new().write(true).open(&exe).is_err() && started.elapsed() < WAIT_FOR_OLD {
        std::thread::sleep(Duration::from_millis(250));
    }
    log(&format!("taking the Electron version away ({})", old.key));
    match Command::new(&old.uninstaller).args(&old.args).status() {
        Ok(status) => log(&format!("its uninstaller answered {status}")),
        Err(error) => log(&format!("its uninstaller didn't start: {error}")),
    }
    // It starts a copy of itself and returns at once: the exe going is what says it's done.
    let started = Instant::now();
    while exe.exists() && started.elapsed() < WAIT_FOR_OLD {
        std::thread::sleep(Duration::from_millis(250));
    }
    remove_old_autostart(&exe, log);
}

/// A "start with Windows" of the Electron version, which would point at nothing now.
fn remove_old_autostart(old_exe: &Path, log: &dyn Fn(&str)) {
    let Some(key) = Key::open(RUN, KEY_READ | KEY_SET_VALUE) else { return };
    let old = old_exe.display().to_string().to_lowercase();
    for (name, value) in key.values() {
        if value.to_lowercase().contains(&old) {
            log(&format!("no longer starting the Electron version with Windows ({name})"));
            key.delete_value(&name);
        }
    }
}

/// Installed apps' entries for this user: key, display name, uninstall and quiet uninstall commands.
fn uninstall_entries() -> Vec<(String, String, String, String)> {
    let Some(list) = Key::open(UNINSTALL, KEY_READ) else { return Vec::new() };
    list.subkeys()
        .into_iter()
        .map(|name| {
            let path = format!(r"{UNINSTALL}\{name}");
            let read = |value: &str| read_string(&path, value).unwrap_or_default();
            (name.clone(), read("DisplayName"), read("UninstallString"), read("QuietUninstallString"))
        })
        .collect()
}

fn make_shortcut(shortcut: &Path, target: &Path, folder: &Path) -> windows::core::Result<()> {
    // SAFETY: COM calls on interfaces made here, with strings that outlive them.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(folder.as_os_str()))?;
        link.SetDescription(&HSTRING::from(APP))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut.as_os_str()), true)
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is read, then freed as the call asks.
    unsafe {
        let path = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(PathBuf::from)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_string(path: &str, value: &str) -> Option<String> {
    let (path, value) = (wide(path), wide(value));
    let mut buffer = vec![0u16; 2048];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer and its size in bytes go together.
    let read = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size))
    };
    (read == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]))
}

/// An open registry key under HKEY_CURRENT_USER, closed when dropped.
struct Key(HKEY);

impl Key {
    fn open(path: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<Key> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: a plain call; the key is closed on drop.
        let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, access, &mut key) };
        (opened == ERROR_SUCCESS).then_some(Key(key))
    }

    fn create(path: &str) -> Option<Key> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: as above.
        let made = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None) };
        (made == ERROR_SUCCESS).then_some(Key(key))
    }

    fn set(&self, name: &str, value: &str) -> bool {
        let (name, value) = (wide(name), wide(value));
        // SAFETY: the bytes of a terminated UTF-16 string, as REG_SZ wants.
        let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len() * 2) };
        // SAFETY: as above.
        unsafe { RegSetValueExW(self.0, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)) == ERROR_SUCCESS }
    }

    fn set_number(&self, name: &str, value: u32) -> bool {
        let name = wide(name);
        // SAFETY: as above.
        unsafe { RegSetValueExW(self.0, PCWSTR(name.as_ptr()), None, REG_DWORD, Some(&value.to_le_bytes())) == ERROR_SUCCESS }
    }

    fn delete_value(&self, name: &str) {
        let name = wide(name);
        // SAFETY: as above.
        let _ = unsafe { RegDeleteValueW(self.0, PCWSTR(name.as_ptr())) };
    }

    fn subkeys(&self) -> Vec<String> {
        let mut names = Vec::new();
        for index in 0.. {
            let mut buffer = [0u16; 256];
            let mut length = buffer.len() as u32;
            // SAFETY: the buffer and its length in characters go together.
            let read = unsafe { RegEnumKeyExW(self.0, index, Some(PWSTR(buffer.as_mut_ptr())), &mut length, None, None, None, None) };
            if read != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..length as usize]));
        }
        names
    }

    /// Its text values, by name.
    fn values(&self) -> Vec<(String, String)> {
        let mut values = Vec::new();
        for index in 0.. {
            let mut name = [0u16; 512];
            let mut name_length = name.len() as u32;
            let mut data = vec![0u8; 4096];
            let mut data_length = data.len() as u32;
            let mut kind = REG_VALUE_TYPE::default();
            // SAFETY: each buffer goes with its length.
            let read = unsafe {
                RegEnumValueW(self.0, index, Some(PWSTR(name.as_mut_ptr())), &mut name_length, None, Some(&mut kind.0), Some(data.as_mut_ptr()), Some(&mut data_length))
            };
            if read != ERROR_SUCCESS {
                break;
            }
            if kind == REG_SZ || kind == windows::Win32::System::Registry::REG_EXPAND_SZ {
                let text: Vec<u16> = data[..data_length as usize].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
                let text = String::from_utf16_lossy(&text).trim_end_matches('\0').to_string();
                values.push((String::from_utf16_lossy(&name[..name_length as usize]), text));
            }
        }
        values
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: closes the key this owns.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// Deletes the test install's registry entry (for the test below and trying it out by hand).
#[cfg(test)]
fn delete_key(path: &str) {
    let path = wide(path);
    // SAFETY: a plain call.
    let _ = unsafe { windows::Win32::System::Registry::RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn the_old_versions_updater_and_the_install_command_are_told_apart() {
        assert_eq!(asked(&strings(&["--updated", "/S", "--force-run"])), Some(Asked { from_old: true, start: true }));
        assert_eq!(asked(&strings(&["--updated", "/S"])), Some(Asked { from_old: true, start: false }));
        assert_eq!(asked(&strings(&["--install"])), Some(Asked { from_old: false, start: false }));
        assert_eq!(asked(&strings(&[])), None);
        assert_eq!(asked(&strings(&["--restarted"])), None);
        assert_eq!(asked(&strings(&["--quit"])), None);
    }

    #[test]
    fn the_electron_version_is_found_among_installed_apps() {
        let entries = vec![
            ("{other}".to_string(), "Music Overlay Pro".to_string(), r#""C:\X\Uninstall Something.exe""#.to_string(), String::new()),
            (KEY.to_string(), APP.to_string(), "powershell.exe -Command \"...\"".to_string(), String::new()),
            (
                "0ab1-guid".to_string(),
                "Music Overlayer 1.4.0".to_string(),
                r#""C:\Users\O'Brien\AppData\Local\Programs\Music Overlayer\Uninstall Music Overlayer.exe" /currentuser"#.to_string(),
                r#""C:\Users\O'Brien\AppData\Local\Programs\Music Overlayer\Uninstall Music Overlayer.exe" /currentuser /S"#.to_string(),
            ),
        ];
        let old = find_old(&entries).expect("found");
        assert_eq!(old.key, "0ab1-guid");
        assert_eq!(old.uninstaller, PathBuf::from(r"C:\Users\O'Brien\AppData\Local\Programs\Music Overlayer\Uninstall Music Overlayer.exe"));
        assert_eq!(old.args, vec!["/currentuser", "/S"]);
        assert_eq!(old.exe(), PathBuf::from(r"C:\Users\O'Brien\AppData\Local\Programs\Music Overlayer\Music Overlayer.exe"));
        // Without a quiet command, the usual one is made silent.
        let only_loud = vec![(entries[2].0.clone(), entries[2].1.clone(), entries[2].2.clone(), String::new())];
        assert_eq!(find_old(&only_loud).expect("found").args, vec!["/currentuser", "/S"]);
        // This version's own entry and other apps are left alone.
        assert_eq!(find_old(&entries[..2]), None);
    }

    #[test]
    fn commands_are_split_into_program_and_arguments() {
        assert_eq!(split_command(r#""C:\a b\u.exe" /x /S"#), Some((r"C:\a b\u.exe".into(), "/x /S".into())));
        assert_eq!(split_command(r"C:\ab\u.exe /S"), Some((r"C:\ab\u.exe".into(), "/S".into())));
        assert_eq!(split_command("nothing"), None);
    }

    /// Installs into a test folder with a test entry, checks it, and takes the entry away:
    /// `cargo test -- --ignored --nocapture install_into_a_test_folder`.
    #[test]
    #[ignore]
    fn install_into_a_test_folder() {
        let root = std::env::temp_dir().join(format!("mo-install-test-{}", std::process::id()));
        // SAFETY: this test is run on its own.
        unsafe { std::env::set_var(TEST_ENV, &root) };
        assert!(run(Asked { from_old: false, start: false }));
        let places = Places::find().expect("places");
        assert!(places.exe().exists(), "the exe is there");
        assert!(places.shortcut_in(&places.programs).exists(), "the shortcut is there");
        assert_eq!(read_string(&places.key, "DisplayName").as_deref(), Some(APP));
        let uninstall = read_string(&places.key, "UninstallString").expect("uninstall");
        println!("{uninstall}");
        delete_key(&places.key);
        let _ = std::fs::remove_dir_all(&root);
    }
}
