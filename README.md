<img src="resources/icon.png" width="96" alt="Music Overlayer logo">

# Music Overlayer

**Made by ITX**

A small always-on-top now-playing overlay for Windows, with lyrics, a 10-band equalizer and a beat reaction. It follows music apps (Spotify, Deezer, TIDAL, Apple Music and more) and browser tabs (SoundCloud, YouTube Music, Deezer and Spotify Web); Discord, games and other apps are left out.

It's written in Rust: one `.exe` of about 13 MB that runs as a single process and uses very little memory and CPU.

## Install

Open **PowerShell** and run:

```powershell
irm https://raw.githubusercontent.com/itxxxx/Music-Overlayer/main/install.ps1 | iex
```

This installs Music Overlayer for your account (no admin needed), adds it to the Start menu, offers to set up the equalizer (VB-CABLE) and starts the app. Running the same command again updates it. To uninstall, go to Windows Settings → Apps → Installed apps → Music Overlayer.

Or download `MusicOverlayer-2.0.0.exe` from the [latest release](https://github.com/itxxxx/Music-Overlayer/releases/latest), open it and it runs from where it is (open it with `--install` to install it as the command does). The file isn't signed, so Windows may show "Windows protected your PC" the first time: click **More info** → **Run anyway**.

It needs 64-bit Windows 10 or 11. Its settings are in `%APPDATA%\Music Overlayer Native`.

### Coming from 1.4.0 or before

Those were the Electron version, described in [ELECTRON.md](ELECTRON.md). An installed copy updates itself to this version like to any other: click **Restart to update to 2.0.0** on the card or in the tray menu. It installs this version, removes the Electron one and starts. Your settings don't carry over, so the equalizer, presets and look start fresh. The portable Electron version can't update itself: download this one instead.

If you installed this version yourself while the Electron one is still there, run only one of them at a time, since both use VB-CABLE. You can remove the old one in Installed apps.

## What's new in 2.0.0

- **The Electron version updates to this one.** Installed copies of 1.4.0 and before find this version and install it on their own, removing themselves.
- **One installer.** The install command and the Electron version's update both use the exe's own install: a Start menu shortcut and an entry in Installed apps, whose uninstall lets players get their volume back first.

## What's new in 1.1.0

- **Steadier beat reaction.** Once it has found the beat it keeps it, also through kicks too quiet or too buried under the bass to stand out.
- **Logos.** The album cover as a turning record, a spiked emblem, or a picture of your own that bounces, floats, dances or spins on the beats.
- **Share your look** as a short code or a file.
- **Players dropdown.** The player's name on the card opens a list of every player to switch to.
- **Sounds.** A soft click on buttons and a ding when a new version is out.
- **Volumes given back.** Quitting gives every app the volume it had before you changed it in the overlay, and the overlay sets yours again when it opens.
- **Resize grip** in the card's bottom-right corner.
- **SoundCloud covers** no longer stay on the song before.
- The app has its icon.

## What it does

- **Now playing.** Title, artist, artwork, timeline and controls for music apps and browser tabs.
- **Lyrics**, timed to the song, also for sped-up and slowed versions. In the card, floating by the pill, or see-through over the screen.
- **Equalizer** with 10 bands and presets, for the music only or for apps you pick (through VB-CABLE), or for everything (through Equalizer APO).
- **Big equalizer.** A large view with every app on your PC, their volumes, a large curve and your presets. Scroll down for every setting.
- **Volume** up to 200%, per player (needs VB-CABLE).
- **Your own background.** A GIF or picture from a link or a file.
- **Visualizer.** Small bars on the pill, and a row of them over the artwork in the open card, follow the music.
- **Beat reaction.** The whole overlay grows a little and glows on the beat, and stays still in calm music. Once it has found the beat, it keeps it, also through kicks too quiet to stand out.
- **Light around the mouse.** The overlay's edge glows near your mouse.
- **Styles.** Classic, Glass, Neon and Midnight.
- **Logo.** The overlay can fold into a small logo that jumps with the beat, instead of the pill.
- **Share your look.** Send your style, logo, background, lyrics and equalizer to others as a short code or a file.
- **Sounds.** A soft click on buttons, and a ding when a new version is out. **All settings** → **Overlay** → **Sounds** turns them off.
- **New versions.** It checks GitHub for a newer version now and then; **All settings** shows it with a link to get it.
- **Any size.** Pull the grip in the open card's bottom-right corner to make it larger or smaller. Double-click it for the usual size.

Right-click the overlay for the menu. It also shows how much CPU and memory the overlay uses. Most of it is in the tray icon's menu too. **All settings** in the menu opens every setting at once, with a search field.

## Equalizing apps

Open the equalizer from the card, then the expand button at its top right. Tick the apps to equalize: any number of them, also ones that are only open and not playing yet. They all go through the one curve, since there's one VB-CABLE. Each one keeps its own volume, which you can change there too.

When you untick an app, switch the equalizer off or quit the overlay, the app gets its sound back as it was.

The overlay's volume sliders change the apps' levels in the Windows volume mixer. When you quit the overlay, every app gets back the level it had before, so an app opened without the overlay isn't left quiet. The levels you picked come back when the overlay opens again.

## Logo

Click the **–** on the card to fold the overlay into a logo, and click the logo to open the card again. Right-click → **Style and background** → **Fold into** goes back to the pill.

Pick the logo in **All settings**: the album's cover as a turning record, a spiked emblem in the logo's colour, or a picture of your own (a link or a file, GIFs too; one with a see-through background looks best). The emblem and your picture can bounce, float, dance or spin on the beats (with **Beat reaction** on), or stand still. Each logo comes in Solid, Glass, Neon or Outline, in its own colour, the album's, white or black, and at any size.

## Background

Right-click → **Style and background**. Then one of these:
- Copy a link, or a file in Explorer, and click **Paste**.
- Click the field and type a link or a file's full path.
- Click **Choose file…**

GIF, PNG, JPEG, WebP and BMP work, up to 60 MB, and so do links to Tenor and Giphy pages. Moving pictures stand still while the music is paused. **Remove** goes back to the song's artwork.

You can change how it looks:
- **Darken picture** makes the text easier to read.
- **Blur**, **Colour strength** and **Zoom** change the picture itself.
- **Use the picture's colours** takes three colours from it for the visualizer, the light around the mouse and the buttons. Switched off, they come from the song's artwork.

A picture from a link is saved in `%APPDATA%\Music Overlayer Native`, so it's downloaded only once.

## Sharing your look

In **All settings** → **Share your look**:

- **Copy code** puts a short code on the clipboard (it starts with `MO1-`). Send it to anyone; they click **Paste code** with it copied.
- **Save file…** makes a `.moprofile` file with the same, and the pictures from your PC in it too. A code only carries pictures that are links. **Open file…** uses one.

A profile changes the style, logo, background, lyrics and equalizer, and nothing else: your players, boosts and the overlay's place stay. **Undo** puts things back as they were.

## Players

Right-click → **Players** lists the apps that have played something since the overlay started. Switch any of them on or off. Music apps and browsers are on; other apps, like Discord and games, are off. **Show browser tabs** turns all browsers on or off at once.

## Not in this version

- Installing updates by itself (it tells you when one is out)
- Starting with Windows
- Looking up missing covers online
- Choosing Equalizer APO's devices from the menu

The [older version](ELECTRON.md) has these.

## Build it

The source is in [`native`](native). You need [Rust](https://rustup.rs) with the `stable-x86_64-pc-windows-gnu` toolchain, and [MinGW-w64](https://winlibs.com) with its `bin` folder in `PATH`.

```powershell
cd native
cargo build --release
```

The GNU tools can't handle a space in the build folder's path. If yours has one, set `CARGO_TARGET_DIR` to a folder without spaces.

## Credits

Lyrics come from [LRCLIB](https://lrclib.net), [Unison](https://unison.boidu.dev) and [LiriQo](https://github.com/AlFarrizi-Studio/LiriQo). The font is [Manrope](native/assets/fonts/OFL.txt), under the SIL Open Font License.
