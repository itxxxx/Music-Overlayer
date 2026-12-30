//! Demo mode (MUSIC_OVERLAYER_DEMO=1): a made-up player with generated artwork and synced
//! lyrics, so the overlay can be looked at without a real player or the network.
//! MUSIC_OVERLAYER_DEMO_VIEW=card|lyrics|see-through|eq|big|settings|menu opens and pins that view for screenshots,
//! MUSIC_OVERLAYER_DEMO_PAUSED=1 starts paused, MUSIC_OVERLAYER_DEMO_EMPTY=1 plays nothing,
//! MUSIC_OVERLAYER_DEMO_SONG=2 starts with the other song, MUSIC_OVERLAYER_DEMO_COVER=file.png
//! gives both that artwork,
//! MUSIC_OVERLAYER_DEMO_LIGHT=x,y keeps the light around the mouse there (window points).
//! MUSIC_OVERLAYER_DEMO_TURN=<radians> keeps the turning logos turned that far.
//! The bars move by themselves, a beat is "heard" a few seconds after it's asked for, and the
//! player has a volume of its own.
//! MUSIC_OVERLAYER_DEMO_EQ=missing|restart|norouting|error|installing shows the equalizer's
//! notices (default: everything set up). MUSIC_OVERLAYER_DEMO_SHOT=file.png saves what the
//! overlay draws (its own pixels only, on transparency) after MUSIC_OVERLAYER_DEMO_SHOT_AFTER
//! seconds (2.5) and quits.
//! A view with "+menu" after it has the menu open over it.
//! MUSIC_OVERLAYER_DEMO_GRAB=<points>[,<seconds>] pulls the card's grab bar that far down, over a
//! second from then on (1.5), and MUSIC_OVERLAYER_DEMO_NOTES=file.txt gets a line for every frame:
//! where the card and the mouse are on the screen.

use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};

use crate::model::{ApoStatus, AppIcon, AudioApp, Cover, LyricLine, LyricsResult, LyricsStatus, MediaCommand, MediaSnapshot, MusicEqStatus, Player, PlayerKind, RepeatMode, SessionChoice, Track};

pub fn enabled() -> bool {
    std::env::var("MUSIC_OVERLAYER_DEMO").is_ok_and(|v| v == "1")
}

/// Where the light around the mouse is, for pictures of it.
pub fn light() -> Option<eframe::egui::Pos2> {
    let at = std::env::var("MUSIC_OVERLAYER_DEMO_LIGHT").ok()?;
    let (x, y) = at.split_once(',')?;
    Some(eframe::egui::pos2(x.parse().ok()?, y.parse().ok()?))
}

/// How far the turning logos stay turned, for pictures of them turned.
pub fn turn() -> Option<f32> {
    std::env::var("MUSIC_OVERLAYER_DEMO_TURN").ok()?.parse().ok()
}

/// Where to save a picture of the overlay, and after how many seconds.
pub fn shot() -> Option<(std::path::PathBuf, f64)> {
    let path = std::env::var_os("MUSIC_OVERLAYER_DEMO_SHOT")?;
    let after = std::env::var("MUSIC_OVERLAYER_DEMO_SHOT_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or(2.5);
    Some((path.into(), after))
}

/// Saves the drawn part of a frame as PNG (cropped to what isn't transparent).
/// The mouse pulling the card's grab bar, without moving the real one.
#[derive(Clone, Copy)]
pub struct Pull {
    points: f32,
    start: f64,
    /// Where the bar was taken, in pixels, and whether it's held.
    pub from: Option<eframe::egui::Pos2>,
    pub held: bool,
}

pub fn pull() -> Option<Pull> {
    let wanted = std::env::var("MUSIC_OVERLAYER_DEMO_GRAB").ok()?;
    let (points, start) = wanted.split_once(',').unwrap_or((&wanted, "1.5"));
    Some(Pull { points: points.parse().ok()?, start: start.parse().ok()?, from: None, held: false })
}

impl Pull {
    /// How far it has come by now, and whether the button is down; None before and long after.
    pub fn at(&self, now: f64) -> Option<(f32, bool)> {
        let t = now - self.start;
        let moved = self.points * super::anim::ease_in_out((t as f32 - 0.1).clamp(0.0, 1.0));
        (-0.3..2.0).contains(&t).then_some((moved, (0.0..1.4).contains(&t)))
    }
}

pub fn notes() -> bool {
    enabled() && std::env::var_os("MUSIC_OVERLAYER_DEMO_NOTES").is_some()
}

pub fn note(line: &str) {
    use std::io::Write;
    let Some(path) = std::env::var_os("MUSIC_OVERLAYER_DEMO_NOTES") else { return };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

pub fn save_shot(image: &eframe::egui::ColorImage, path: &std::path::Path) {
    let [w, h] = image.resolution();
    let pixels = image.pixels();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if pixels[y * w + x].a() > 0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let out = RgbaImage::from_fn((x1 - x0) as u32, (y1 - y0) as u32, |x, y| Rgba(pixels[(y as usize + y0) * w + x as usize + x0].to_srgba_unmultiplied()));
    let _ = out.save(path);
}

/// MUSIC_OVERLAYER_DEMO_PRESET=<preset id>|custom: the equalizer shows these bands (for
/// screenshots; not saved unless something else changes).
pub fn preset(eq: &mut crate::model::EqSettings) {
    let Ok(id) = std::env::var("MUSIC_OVERLAYER_DEMO_PRESET") else { return };
    if id == "custom" {
        eq.gains = [4.0, 3.0, 1.5, 0.0, -2.0, -1.0, 1.0, 3.5, 2.0, 0.5];
        eq.preamp = -2.5;
        eq.preset_id = "custom".into();
    } else if let Some(preset) = crate::eq::PRESETS.iter().find(|p| p.id == id) {
        eq.gains = preset.gains;
        eq.preset_id = id;
    }
}

/// The view to pin, if asked for.
pub fn pinned_view() -> Option<String> {
    std::env::var("MUSIC_OVERLAYER_DEMO_VIEW").ok().filter(|v| !v.is_empty())
}

struct Song {
    title: &'static str,
    artist: &'static str,
    album: &'static str,
    duration_ms: f64,
    hue: f32,
    bpm: f64,
    /// (seconds, words); empty words are an instrumental break.
    lines: &'static [(f64, &'static str)],
}

const SONGS: [Song; 2] = [
    Song {
        title: "Midnight Overdrive (Extended Version)",
        artist: "The Neon Satellites",
        album: "Night Drive",
        duration_ms: 214_000.0,
        hue: 285.0,
        bpm: 118.0,
        lines: &[
            (2.0, "Headlights cutting through the rain"),
            (6.0, "Every sign is calling out your name"),
            (10.0, ""),
            (14.0, "We were running on a borrowed light, chasing every star across the sky tonight"),
            (19.0, "Turn it up, turn it up"),
            (23.0, "Let the city hum along"),
            (27.0, "Nothing here can slow us down"),
            (31.0, "Midnight overdrive"),
            (35.0, ""),
            (40.0, "Static on the radio"),
            (44.0, "Singing songs we used to know"),
            (48.0, "Hold on tight, we're almost home"),
        ],
    },
    Song {
        title: "Paper Boats",
        artist: "Lena Hart",
        album: "Shorelines",
        duration_ms: 187_000.0,
        hue: 28.0,
        bpm: 92.0,
        lines: &[
            (3.0, "Folded all my worries into paper boats"),
            (8.0, "Watched them drift away"),
            (12.0, "Down the river, past the willow trees"),
            (17.0, "Where the summer used to stay"),
            (22.0, ""),
            (26.0, "And if the tide comes back for me"),
            (31.0, "I'll be waiting by the shore"),
        ],
    },
];

/// What the Players menu lists.
fn seen() -> Vec<Player> {
    let player = |id: &str, name: &str, kind| Player { id: id.into(), name: name.into(), kind };
    vec![
        player("Spotify.exe", "Spotify", PlayerKind::Music),
        player("opera.exe", "Opera", PlayerKind::Browser),
        player("Discord.exe", "Discord", PlayerKind::Other),
    ]
}

/// Pretend apps: id, name and their icon's hue.
const APPS: [(&str, &str, f32); 7] = [
    ("demo.exe", "Demo Player", 285.0),
    ("opera.exe", "Opera", 355.0),
    ("discord.exe", "Discord", 235.0),
    ("spotify.exe", "Spotify", 140.0),
    ("robloxplayerbeta.exe", "Roblox", 200.0),
    ("vlc.exe", "VLC media player", 30.0),
    ("obs64.exe", "OBS Studio", 260.0),
];

fn app_icon(hue: f32) -> AppIcon {
    const N: usize = 32;
    let mut rgba = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - 15.5).powi(2) + (y as f32 - 15.5).powi(2)).sqrt();
            let c = super::art::hsl(hue, 0.75, if d < 6.0 { 0.9 } else { 0.5 });
            rgba.extend([c.r(), c.g(), c.b(), ((15.5 - d).clamp(0.0, 1.0) * 255.0) as u8]);
        }
    }
    AppIcon { size: N, rgba }
}

struct State {
    song: usize,
    playing: bool,
    position_ms: f64,
    position_at: Instant,
    shuffle: bool,
    repeat: RepeatMode,
    /// The player's level in the (pretend) volume mixer.
    volume: f32,
    /// Since when a beat has been asked for.
    beat_since: Option<Instant>,
    /// The pretend apps' levels and mutes, changed on the equalizer.
    levels: std::collections::HashMap<String, (f32, bool)>,
    /// When a pretend setup was started (it "finishes" a few seconds later).
    installing: Option<Instant>,
}

/// How long the pretend beat measurement and setups take.
const BEAT_AFTER: Duration = Duration::from_secs(3);
const SETUP_TAKES: Duration = Duration::from_secs(4);

pub struct Demo {
    state: Mutex<State>,
    started: Instant,
    eq_case: String,
    covers: Vec<Arc<Cover>>,
    icons: Vec<Arc<AppIcon>>,
    lyrics: Vec<Arc<LyricsResult>>,
}

impl Demo {
    pub fn new() -> Demo {
        let own = std::env::var_os("MUSIC_OVERLAYER_DEMO_COVER").and_then(|path| std::fs::read(path).ok());
        let cover = |song: &Song| own.clone().unwrap_or_else(|| cover_png(song.hue));
        let covers = SONGS.iter().map(|song| Arc::new(Cover { key: key(song), bytes: cover(song) })).collect();
        let lyrics = SONGS
            .iter()
            .map(|song| {
                Arc::new(LyricsResult {
                    status: LyricsStatus::Found,
                    synced: true,
                    lines: song.lines.iter().map(|&(s, text)| LyricLine { time_ms: s * 1000.0, text: text.to_owned() }).collect(),
                    guess: None,
                    song_title: song.title.to_owned(),
                    song_artist: song.artist.to_owned(),
                    song_duration_s: Some(song.duration_ms / 1000.0),
                    speed_edit: false,
                    source: "LRCLIB".to_owned(),
                    bpm: Some(song.bpm),
                })
            })
            .collect();
        Demo {
            state: Mutex::new(State {
                song: usize::from(std::env::var("MUSIC_OVERLAYER_DEMO_SONG").is_ok_and(|v| v == "2")),
                playing: std::env::var("MUSIC_OVERLAYER_DEMO_PAUSED").is_err(),
                position_ms: 12_000.0,
                position_at: Instant::now(),
                shuffle: false,
                repeat: RepeatMode::None,
                volume: 0.8,
                beat_since: None,
                levels: Default::default(),
                installing: None,
            }),
            started: Instant::now(),
            eq_case: std::env::var("MUSIC_OVERLAYER_DEMO_EQ").unwrap_or_default(),
            covers,
            icons: APPS.iter().map(|app| Arc::new(app_icon(app.2))).collect(),
            lyrics,
        }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut track = track(&state);
        // At the end: on to the next song.
        if track.position_now() >= track.duration_ms {
            let next = (state.song + 1) % SONGS.len();
            state.song = next;
            state.playing = true;
            state.position_ms = 0.0;
            state.position_at = Instant::now();
            track = self::track(&state);
        }
        if std::env::var("MUSIC_OVERLAYER_DEMO_EMPTY").is_ok() {
            return MediaSnapshot::default();
        }
        // One player for each song: picking a player picks its song.
        let sessions = (0..SONGS.len())
            .map(|i| SessionChoice { key: i as u64, name: ["Demo Player", "Opera"][i].into(), title: SONGS[i].title.into(), playing: i == state.song && state.playing, shown: i == state.song })
            .collect();
        MediaSnapshot { track: Some(track), cover: Some(self.covers[state.song].clone()), session_count: 2, seen: seen(), sessions, error: None }
    }

    pub fn send(&self, command: MediaCommand) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = track(&state).position_now();
        match command {
            MediaCommand::TogglePlayPause => {
                state.position_ms = now;
                state.position_at = Instant::now();
                state.playing = !state.playing;
            }
            MediaCommand::Next => {
                state.song = (state.song + 1) % SONGS.len();
                state.position_ms = 0.0;
                state.position_at = Instant::now();
            }
            MediaCommand::Previous => {
                if now < 3000.0 {
                    state.song = (state.song + SONGS.len() - 1) % SONGS.len();
                }
                state.position_ms = 0.0;
                state.position_at = Instant::now();
            }
            MediaCommand::ShowSession(key) if (key as usize) < SONGS.len() && key as usize != state.song => {
                state.song = key as usize;
                state.position_ms = 0.0;
                state.position_at = Instant::now();
            }
            MediaCommand::ListSessions | MediaCommand::ShowSession(_) => {}
            MediaCommand::Shuffle(on) => state.shuffle = on,
            MediaCommand::Repeat(mode) => state.repeat = mode,
            MediaCommand::Seek(ms) => {
                state.position_ms = ms.max(0.0);
                state.position_at = Instant::now();
            }
        }
    }

    pub fn lyrics(&self, title: &str) -> Option<Arc<LyricsResult>> {
        SONGS.iter().position(|s| s.title == title).map(|i| self.lyrics[i].clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pretend levels: each bar drifts on a few slow waves of its own, lows higher than highs,
    /// with a kick on the song's beat. Smooth, so they look like smoothed measurements.
    pub fn bars(&self, count: usize) -> Vec<f32> {
        let state = self.lock();
        let t = self.started.elapsed().as_secs_f32();
        let beat_period = 60.0 / SONGS[state.song].bpm as f32;
        let kick = (-((t % beat_period) / beat_period) * 6.0).exp();
        (0..count)
            .map(|i| {
                let x = i as f32 / count.max(2) as f32;
                let seed = i as f32 * 12.9898;
                let wave = 0.5 + 0.22 * (t * (1.7 + seed.sin().abs() * 2.1) + seed).sin() + 0.14 * (t * (3.9 + seed.cos().abs() * 2.7) + seed * 1.7).sin();
                let tilt = 0.95 - 0.45 * x;
                (wave * tilt + kick * 0.3 * (1.0 - x)).clamp(0.0, 1.0)
            })
            .collect()
    }

    /// Whether a beat is wanted: it's "measured" a few seconds after it's first asked for.
    pub fn want_beat(&self, wanted: bool) {
        let mut state = self.lock();
        if !wanted {
            state.beat_since = None;
        } else if state.beat_since.is_none() {
            state.beat_since = Some(Instant::now());
        }
    }

    /// The last beat of the pretend bars' kick.
    pub fn pulse(&self) -> Option<(Instant, f32)> {
        let period = 60.0 / SONGS[self.lock().song].bpm;
        Some((Instant::now() - Duration::from_secs_f64(self.started.elapsed().as_secs_f64() % period), 0.9))
    }

    pub fn beat(&self) -> Option<f64> {
        let state = self.lock();
        state.beat_since.filter(|since| since.elapsed() >= BEAT_AFTER).map(|_| SONGS[state.song].bpm)
    }

    pub fn reset_beat(&self) {
        let mut state = self.lock();
        if state.beat_since.is_some() {
            state.beat_since = Some(Instant::now());
        }
    }

    /// A few apps to equalize: the first ones have sound.
    pub fn apps(&self, eq: &crate::model::EqSettings) -> Arc<Vec<AudioApp>> {
        let state = self.lock();
        let apps = APPS.iter().zip(&self.icons).enumerate().map(|(i, (&(id, name, _), icon))| {
            let sound = i < 4;
            let (volume, muted) = state.levels.get(id).copied().unwrap_or((0.9 - 0.15 * i as f32, false));
            let picked = match eq.target {
                crate::model::EqTarget::Music => i == 0,
                crate::model::EqTarget::Apps => eq.apps.iter().any(|app| app == id),
                crate::model::EqTarget::Device => false,
            };
            let playing = sound && i != 2 && state.playing;
            AudioApp {
                id: id.into(),
                name: name.into(),
                playing,
                sound,
                volume: sound.then_some(volume),
                muted,
                equalized: eq.enabled && picked && playing,
                icon: Some(icon.clone()),
            }
        });
        Arc::new(apps.collect())
    }

    pub fn set_app_volume(&self, id: &str, level: f32) {
        self.lock().levels.entry(id.to_owned()).or_insert((level, false)).0 = level.clamp(0.0, 1.0);
    }

    pub fn set_app_muted(&self, id: &str, muted: bool) {
        self.lock().levels.entry(id.to_owned()).or_insert((0.6, muted)).1 = muted;
    }

    pub fn volume(&self) -> f32 {
        self.lock().volume
    }

    pub fn set_volume(&self, level: f32) {
        self.lock().volume = level.clamp(0.0, 1.0);
    }

    /// A pretend setup (VB-CABLE or Equalizer APO): shown as running for a few seconds.
    pub fn install(&self) {
        self.lock().installing = Some(Instant::now());
    }

    fn installing(&self) -> bool {
        self.lock().installing.is_some_and(|at| at.elapsed() < SETUP_TAKES)
    }

    pub fn music_eq_status(&self, eq_on: bool) -> MusicEqStatus {
        let playing = self.lock().playing;
        let mut status = MusicEqStatus {
            cable: true,
            routing: true,
            active: (eq_on && playing).then(|| "Demo Player".to_owned()),
            boost_available: true,
            ..MusicEqStatus::default()
        };
        match self.eq_case.as_str() {
            "missing" => status = MusicEqStatus { routing: true, ..MusicEqStatus::default() },
            "restart" => status = MusicEqStatus { routing: true, restart_pending: true, ..MusicEqStatus::default() },
            "norouting" => {
                status.routing = false;
                status.active = None;
            }
            "error" => status.error = Some("Couldn't open CABLE Output: the device is in use".to_owned()),
            "installing" => status = MusicEqStatus { routing: true, installing: true, ..MusicEqStatus::default() },
            _ => {}
        }
        if self.installing() {
            status.installing = true;
        }
        status
    }

    pub fn apo_status(&self) -> ApoStatus {
        let mut status = ApoStatus { installed: true, connected: true, ..ApoStatus::default() };
        match self.eq_case.as_str() {
            "missing" => status = ApoStatus::default(),
            "restart" => status.restart_pending = true,
            "norouting" => status.connected = false,
            "error" => status.error = Some("Couldn't write the equalizer's settings file".to_owned()),
            "installing" => status = ApoStatus { installing: true, ..ApoStatus::default() },
            _ => {}
        }
        if self.installing() {
            status.installing = true;
        }
        status
    }

    /// While a pretend setup runs, its status changes by itself: when to look again.
    pub fn setup_running(&self) -> bool {
        self.installing()
    }
}

/// The last line started by this position.
pub fn current_line(lines: &[LyricLine], position_ms: f64) -> Option<usize> {
    lines.partition_point(|line| line.time_ms <= position_ms + 200.0).checked_sub(1)
}

fn key(song: &Song) -> String {
    format!("Demo.exe|{}|{}|{}", song.title, song.artist, song.album)
}

fn track(state: &State) -> Track {
    let song = &SONGS[state.song];
    Track {
        app_id: "Demo.exe".into(),
        app_name: "Demo Player".into(),
        title: song.title.into(),
        artist: song.artist.into(),
        album: song.album.into(),
        playing: state.playing,
        position_ms: state.position_ms,
        position_at: state.position_at,
        duration_ms: song.duration_ms,
        rate: 1.0,
        can_play_pause: true,
        can_next: true,
        can_prev: true,
        can_seek: true,
        can_shuffle: true,
        can_repeat: true,
        shuffle: Some(state.shuffle),
        repeat: Some(state.repeat),
        key: key(song),
    }
}

/// Artwork: a diagonal gradient around `hue` with a sun and a horizon, as PNG bytes.
fn cover_png(hue: f32) -> Vec<u8> {
    const N: u32 = 400;
    let image = RgbaImage::from_fn(N, N, |x, y| {
        let (fx, fy) = (x as f32 / N as f32, y as f32 / N as f32);
        let sun = ((fx - 0.62).powi(2) + (fy - 0.42).powi(2)).sqrt();
        let (h, s, l) = if fy > 0.68 {
            (hue + 40.0, 0.55, 0.16 + 0.05 * ((fx * 40.0).sin() * 0.5 + 0.5))
        } else if sun < 0.17 {
            (hue + 60.0, 0.9, 0.68 - sun)
        } else {
            (hue - 40.0 * fy + 30.0 * fx, 0.7, 0.22 + 0.32 * (1.0 - fy))
        };
        let c = super::art::hsl(h, s, l);
        Rgba([c.r(), c.g(), c.b(), 255])
    });
    let mut bytes = Vec::new();
    let _ = image.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png);
    bytes
}
