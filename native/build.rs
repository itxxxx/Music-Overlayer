//! Gives the exe its icon, with windres (from WinLibs, as `cargo.sh` puts it on PATH). Without
//! windres the app still builds, only without one.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let icon = dir.join("assets").join("icon.ico").to_string_lossy().replace('\\', "/");
    let script = out.join("app.rc");
    let object = out.join("app-icon.o");
    if std::fs::write(&script, format!("1 ICON \"{icon}\"\n")).is_err() {
        return;
    }
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".into());
    let made = Command::new(windres).arg("-O").arg("coff").arg("-i").arg(&script).arg("-o").arg(&object).status();
    match made {
        Ok(status) if status.success() => println!("cargo:rustc-link-arg-bins={}", object.display()),
        _ => println!("cargo:warning=windres didn't run: the exe has no icon"),
    }
}
