//! Installs VB-CABLE (VB-Audio, donationware). It adds a virtual output device, "CABLE Input",
//! whose sound comes out of a virtual recording device, "CABLE Output". Ported from
//! src/main/eq/virtual-cable.ts: download VB-Audio's driver pack, unpack it, run its setup as
//! administrator (Windows asks for permission, then asks to allow the driver).

use std::ffi::OsStr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// VB-Audio's official driver pack.
const DOWNLOADS: &[&str] = &["https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip"];
const USER_AGENT: &str = concat!("Music-Overlayer-Native/", env!("CARGO_PKG_VERSION"));
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_DOWNLOAD: u64 = 64 << 20;

fn download() -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let mut last_error = "no connection".to_string();
    for url in DOWNLOADS {
        let attempt = (|| -> Result<Vec<u8>, String> {
            let mut response = agent.get(*url).call().map_err(|e| e.to_string())?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(format!("the server answered {status}"));
            }
            let data = response.body_mut().with_config().limit(MAX_DOWNLOAD).read_to_vec().map_err(|e| e.to_string())?;
            // A zip file starts with "PK"; anything else is an error page.
            if data.len() < 100_000 || !data.starts_with(b"PK") {
                return Err("the download was not a zip file".into());
            }
            Ok(data)
        })();
        match attempt {
            Ok(data) => return Ok(data),
            Err(error) => last_error = error,
        }
    }
    Err(format!("Couldn't download VB-CABLE ({last_error})."))
}

fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let path = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    if path.exists() { path } else { PathBuf::from("powershell.exe") }
}

/// Runs a PowerShell command, values passed through the environment (never pasted into the
/// command). Returns the exit code and the end of what it wrote to stderr.
fn run_powershell(command: &str, env: &[(&str, &OsStr)]) -> Result<(i32, String), String> {
    let mut child = Command::new(powershell());
    child.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", command]);
    for (key, value) in env {
        child.env(key, value);
    }
    let output = child.creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("Couldn't start PowerShell ({e})."))?;
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((output.status.code().unwrap_or(1), stderr))
}

/// Runs a program as administrator (Windows asks first) and waits until it closes.
fn run_elevated(file: &Path, args: &str) -> Result<i32, String> {
    let command = "$p = Start-Process -FilePath $env:MO_FILE -ArgumentList $env:MO_ARGS -Verb RunAs -Wait -PassThru; exit $p.ExitCode";
    let (code, stderr) = run_powershell(command, &[("MO_FILE", file.as_os_str()), ("MO_ARGS", OsStr::new(args))])?;
    // Saying no to Windows' permission prompt ends Start-Process with an error ("canceled by
    // the user").
    let lower = stderr.to_lowercase();
    if code != 0 && (lower.contains("cancel") || lower.contains("annul")) {
        return Err("Installation was cancelled.".into());
    }
    Ok(code)
}

/// Downloads VB-CABLE and runs its setup as administrator. Returns when the setup closes.
pub fn install() -> Result<(), String> {
    let folder = std::env::temp_dir().join("music-overlayer-native-vbcable");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't prepare a folder for VB-CABLE ({e})."))?;
    let result = install_in(&folder);
    let _ = std::fs::remove_dir_all(&folder);
    result
}

fn install_in(folder: &Path) -> Result<(), String> {
    let zip = folder.join("VBCABLE_Driver_Pack.zip");
    std::fs::write(&zip, download()?).map_err(|e| format!("Couldn't save VB-CABLE ({e})."))?;
    let (code, stderr) = run_powershell(
        "Expand-Archive -LiteralPath $env:MO_ZIP -DestinationPath $env:MO_DIR -Force",
        &[("MO_ZIP", zip.as_os_str()), ("MO_DIR", folder.as_os_str())],
    )?;
    if code != 0 {
        let first = stderr.lines().map(str::trim).find(|l| !l.is_empty()).map_or_else(|| code.to_string(), str::to_string);
        return Err(format!("Couldn't unpack VB-CABLE ({first})."));
    }
    let setup = ["VBCABLE_Setup_x64.exe", "VBCABLE_Setup.exe"]
        .iter()
        .map(|name| folder.join(name))
        .find(|file| file.exists())
        .ok_or("VB-CABLE's download didn't contain its setup program.")?;
    // -i installs, -h keeps the setup window hidden. Windows still asks to allow the driver.
    run_elevated(&setup, "-i -h")?;
    Ok(())
}
