# Music Overlayer, source

This folder is the source of Music Overlayer. What it does, how to install it and how to build it are in the [main README](../README.md).

```powershell
cargo build --release
```

You need [Rust](https://rustup.rs) with the `stable-x86_64-pc-windows-gnu` toolchain, and [MinGW-w64](https://winlibs.com) with its `bin` folder in `PATH` (`windres` from it gives the exe its icon). The GNU tools can't handle a space in the build folder's path; if yours has one, set `CARGO_TARGET_DIR` to a folder without spaces.
