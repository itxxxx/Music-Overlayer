//! A small log file (%APPDATA%\Music Overlayer Native\native.log) for what's worth knowing after
//! the fact, like gaps in the equalizer's sound. Kept under about 1 MB.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1_000_000;

fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Music Overlayer Native").join("native.log"))
}

pub fn log(tag: &str, message: &str) {
    // Tests talk about made-up players: not in the app's own log.
    if cfg!(test) {
        eprintln!("[{tag}] {message}");
        return;
    }
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    // Too big: start over, keeping the previous file as native.old.log.
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&path, path.with_file_name("native.old.log"));
    }
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{seconds} [{tag}] {message}");
    }
}
