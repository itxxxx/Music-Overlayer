# Music Overlayer, Rust version

**Made by ITX**

The same now-playing pill and card as [Music Overlayer](../README.md), written in Rust instead of running on Chromium. It's one `.exe` of about 13 MB, runs as a single process, and uses less memory and CPU.

It's a separate program with its own settings, so you can try it next to the main version. Run only one of them at a time: both use VB-CABLE for the equalizer.

## Install

1. Download `MusicOverlayer-Rust-1.0.0.exe` from the [Rust 1.0.0 release](https://github.com/itxxxx/Music-Overlayer/releases/tag/rust-v1.0.0).
2. Put it in any folder and open it. There's no installer.

The file isn't signed, so Windows may show "Windows protected your PC" the first time. Click **More info** → **Run anyway**.

To remove it, quit it, then delete the `.exe` and the folder `%APPDATA%\Music Overlayer Native`.

It needs 64-bit Windows 10 or 11.

## What it does

- **Now playing.** Title, artist, artwork, timeline and controls for music apps and browser tabs.
- **Lyrics**, timed to the song, also for sped-up and slowed versions. In the card, floating by the pill, or see-through over the screen.
- **Equalizer** with 10 bands and presets, for the music only (through VB-CABLE) or for everything (through Equalizer APO).
- **Volume** up to 200%, per player (needs VB-CABLE).
- **Your own background.** A GIF or picture from a link or a file.
- **Beat reaction.** The overlay glows and bounces a little on the beats.

Right-click the overlay for the menu. It also shows how much CPU and memory the overlay uses. Most of it is in the tray icon's menu too.

## Background

Right-click → **Background and fading**. Then one of these:
- Copy a link, or a file in Explorer, and click **Paste**.
- Click the field and type a link or a file's full path.
- Click **Choose file…**

GIF, PNG, JPEG, WebP and BMP work, up to 60 MB, and so do links to Tenor and Giphy pages. Moving pictures stand still while the music is paused. **Darken picture** makes the text easier to read, and **Remove** goes back to the song's artwork.

A picture from a link is saved in `%APPDATA%\Music Overlayer Native`, so it's downloaded only once.

## Players

Right-click → **Players** lists the apps that have played something since the overlay started. Switch any of them on or off. Music apps and browsers are on; other apps, like Discord and games, are off. **Show browser tabs** turns all browsers on or off at once.

## Not in this version

- Updating itself
- Starting with Windows
- Looking up missing covers online
- Choosing Equalizer APO's devices from the menu

The [main version](../README.md) has these.

## Build it

You need [Rust](https://rustup.rs) with the `stable-x86_64-pc-windows-gnu` toolchain, and [MinGW-w64](https://winlibs.com) with its `bin` folder in `PATH`.

```powershell
cargo build --release
```

The GNU tools can't handle a space in the build folder's path. If yours has one, set `CARGO_TARGET_DIR` to a folder without spaces.

## Credits

Lyrics come from [LRCLIB](https://lrclib.net), [Unison](https://unison.boidu.dev) and [LiriQo](https://github.com/AlFarrizi-Studio/LiriQo). The font is [Manrope](assets/fonts/OFL.txt), under the SIL Open Font License.
