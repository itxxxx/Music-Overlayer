#![windows_subsystem = "windows"]
//! Music Overlayer, native: the now-playing pill and card in Rust (egui), no browser engine.

mod audio;
mod background;
mod eq;
mod log;
mod lyrics;
mod media;
mod model;
mod settings;
mod tray;
mod ui;
mod usage;

fn main() -> eframe::Result {
    // A crash would otherwise leave no trace (the release build aborts on a panic).
    std::panic::set_hook(Box::new(|info| log::log("crash", &info.to_string())));
    log::log("app", &format!("started, version {}", env!("CARGO_PKG_VERSION")));
    let result = ui::run();
    log::log("app", "closed");
    result
}
