#![windows_subsystem = "windows"]
//! Music Overlayer, native: the now-playing pill and card in Rust (egui), no browser engine.

mod audio;
mod background;
mod eq;
mod install;
mod instance;
mod log;
mod lyrics;
mod media;
mod model;
mod profile;
mod sound;
mod settings;
mod tray;
mod ui;
mod update;
mod usage;

fn main() -> eframe::Result {
    // A crash would otherwise leave no trace (the release build aborts on a panic).
    std::panic::set_hook(Box::new(|info| log::log("crash", &info.to_string())));
    // The demo runs beside the real one and leaves it alone.
    let demo = std::env::var("MUSIC_OVERLAYER_DEMO").is_ok_and(|v| v == "1");
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Started as an installer: by the install command, or by the old version's updater.
    if !demo && let Some(asked) = install::asked(&args) {
        log::log("app", &format!("installing ({asked:?})"));
        install::run(asked);
        return Ok(());
    }
    if !demo && std::env::args().any(|arg| arg == instance::QUIT) {
        let running = instance::ask_to_quit();
        log::log("app", if running { "asked the running one to quit" } else { "asked to quit: none is running" });
        return Ok(());
    }
    if !demo && !instance::claim_at_start() {
        log::log("app", "already running: asked that one to show");
        return Ok(());
    }
    log::log("app", &format!("started, version {}", env!("CARGO_PKG_VERSION")));
    let result = ui::run();
    log::log("app", "closed");
    result
}
