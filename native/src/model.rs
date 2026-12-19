//! Types shared by the modules: what the media module reports, what the lyrics module finds,
//! and the settings. Each module owns its own file; this one is the contract between them.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// The player shown in the overlay, as Windows' media controls (GSMTC) report it.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// The app's id ("Spotify.exe", "opera.exe").
    pub app_id: String,
    /// A friendly name for the app ("Spotify", "Opera").
    pub app_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    /// Position when it was read, and when that was: the UI moves it along by itself in between.
    pub position_ms: f64,
    pub position_at: Instant,
    /// Length of the track (end - start), 0 when unknown.
    pub duration_ms: f64,
    /// Playback rate the player reports (1.0 normally).
    pub rate: f64,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    pub can_shuffle: bool,
    pub can_repeat: bool,
    /// None when the player doesn't say.
    pub shuffle: Option<bool>,
    pub repeat: Option<RepeatMode>,
    /// "app|title|artist|album": changes with the track.
    pub key: String,
}

impl Track {
    /// The position now, moved along while it plays.
    pub fn position_now(&self) -> f64 {
        if !self.playing {
            return self.position_ms;
        }
        let moved = self.position_at.elapsed().as_secs_f64() * 1000.0 * self.rate.max(0.0);
        let now = self.position_ms + moved;
        if self.duration_ms > 0.0 { now.min(self.duration_ms) } else { now }
    }
}

/// The artwork of a track, as the player shares it (PNG/JPEG/... bytes).
#[derive(Debug)]
pub struct Cover {
    /// The Track::key it belongs to.
    pub key: String,
    pub bytes: Vec<u8>,
}

/// What the media module knows right now.
#[derive(Clone, Debug, Default)]
pub struct MediaSnapshot {
    pub track: Option<Track>,
    pub cover: Option<Arc<Cover>>,
    /// How many players have a session (for "1 of 3").
    pub session_count: usize,
    /// Every app that had a session since the overlay started, also those it doesn't show.
    pub seen: Vec<Player>,
    /// A problem reading Windows media, for the UI to show.
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerKind {
    Music,
    Browser,
    Other,
}

/// An app that plays media.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    /// Windows' app id for it.
    pub id: String,
    pub name: String,
    pub kind: PlayerKind,
}

impl Player {
    /// What to say about it next to its name, if it isn't simply a music app.
    pub fn note(&self) -> Option<&'static str> {
        match self.kind {
            PlayerKind::Music => None,
            PlayerKind::Browser => Some("browser"),
            PlayerKind::Other => Some("not a music app"),
        }
    }
}

/// Which players the overlay shows. Music apps are on and other apps off, unless listed here.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PlayerFilter {
    /// Show browser tabs (SoundCloud, YouTube Music, Deezer web, ...).
    pub browsers: bool,
    /// App ids turned on although they're off by default.
    pub allowed: Vec<String>,
    /// App ids turned off.
    pub blocked: Vec<String>,
}

impl Default for PlayerFilter {
    fn default() -> PlayerFilter {
        PlayerFilter { browsers: true, allowed: Vec::new(), blocked: Vec::new() }
    }
}

impl PlayerFilter {
    /// Whether apps of this kind are shown when nothing else is said about them.
    fn by_default(&self, kind: PlayerKind) -> bool {
        match kind {
            PlayerKind::Music => true,
            PlayerKind::Browser => self.browsers,
            PlayerKind::Other => false,
        }
    }

    pub fn allows(&self, id: &str, kind: PlayerKind) -> bool {
        let listed = |list: &[String]| list.iter().any(|other| other.eq_ignore_ascii_case(id));
        !listed(&self.blocked) && (listed(&self.allowed) || self.by_default(kind))
    }

    /// Flips one player on or off. The lists only keep what differs from the default.
    pub fn toggle(&mut self, id: &str, kind: PlayerKind) {
        let on = !self.allows(id, kind);
        self.allowed.retain(|other| !other.eq_ignore_ascii_case(id));
        self.blocked.retain(|other| !other.eq_ignore_ascii_case(id));
        if on != self.by_default(kind) {
            if on { &mut self.allowed } else { &mut self.blocked }.push(id.to_owned());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    None,
    Track,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
    /// Jump to this position (ms).
    Seek(f64),
    /// Show the next player (when several have a session).
    CycleSession,
    Shuffle(bool),
    Repeat(RepeatMode),
}

/// What to look lyrics up for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LyricsQuery {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Whole seconds; 0 when unknown.
    pub duration_s: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    /// When it's sung (ms from the start), 0 for plain (unsynced) lyrics.
    pub time_ms: f64,
    /// Empty for an instrumental break.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricsStatus {
    Found,
    Instrumental,
    None,
    /// Couldn't reach the lyrics sources (asked again next time the song plays).
    Error,
}

#[derive(Clone, Debug)]
pub struct LyricsResult {
    pub status: LyricsStatus,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    /// Set when no song matched for sure: the closest match's (title, artist).
    pub guess: Option<(String, String)>,
    /// The song the lyrics are for, and its length (seconds) when known.
    pub song_title: String,
    pub song_artist: String,
    pub song_duration_s: Option<f64>,
    /// The title says it's sped up or slowed ("sped up", "slowed", "nightcore"...).
    pub speed_edit: bool,
    /// Where they came from ("LRCLIB").
    pub source: String,
    /// The original song's tempo (beats per minute, from Deezer) when known: with the beat
    /// measured from what's playing, it tells a sped-up upload that isn't titled as one.
    pub bpm: Option<f64>,
}

/// Lyrics sizes, as in the Electron app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsSize {
    Small,
    Normal,
    Large,
    Xlarge,
    Huge,
    Giant,
}

impl LyricsSize {
    pub const ALL: [LyricsSize; 6] = [Self::Small, Self::Normal, Self::Large, Self::Xlarge, Self::Huge, Self::Giant];
    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.85,
            Self::Normal => 1.0,
            Self::Large => 1.2,
            Self::Xlarge => 1.45,
            Self::Huge => 1.75,
            Self::Giant => 2.1,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Normal => "Normal",
            Self::Large => "Large",
            Self::Xlarge => "Extra large",
            Self::Huge => "Huge",
            Self::Giant => "Giant",
        }
    }
}

/// Saved between runs (%APPDATA%\Music Overlayer Native\settings.json).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub lyrics: bool,
    pub lyrics_size: LyricsSize,
    pub lyrics_see_through: bool,
    /// Opacity of the pill while idle (not hovered), 0.2..1.
    pub idle_opacity: f32,
    /// How long the pill waits before it fades, in ms.
    pub idle_delay_ms: u32,
    /// Where the overlay window's top-left is on screen (physical pixels); None: top right.
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    /// The moving bars on the pill and the cover.
    pub visualizer: bool,
    /// The overlay glows and bounces a little on the music's beats.
    pub beat_reaction: bool,
    /// A link or path to the picture behind the pill and the card; empty: the blurred artwork.
    pub background: String,
    /// How much that picture is darkened, 0..=0.9.
    pub background_dim: f32,
    pub eq: EqSettings,
    pub players: PlayerFilter,
    /// The overlay's boost per app id ("Spotify.exe"), 1..=2 (2 is 200%). Missing: 1.
    pub boosts: HashMap<String, f32>,
    /// Players turned down to a whisper on the cable, and the level to give each back: kept
    /// until it's given back, so a crash can't leave a player quiet for good.
    pub whispering: HashMap<String, f32>,
    /// Players the overlay sent to VB-CABLE and hasn't sent back yet (same reason).
    pub routed_apps: Vec<String>,
    /// When VB-CABLE's setup was run (Unix ms): until Windows restarts it may not show up.
    pub cable_installed_at: Option<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            lyrics: true,
            lyrics_size: LyricsSize::Normal,
            lyrics_see_through: false,
            idle_opacity: 0.75,
            idle_delay_ms: 4000,
            window_x: None,
            window_y: None,
            visualizer: true,
            beat_reaction: true,
            background: String::new(),
            background_dim: 0.4,
            eq: EqSettings::default(),
            players: PlayerFilter::default(),
            boosts: HashMap::new(),
            whispering: HashMap::new(),
            routed_apps: Vec::new(),
            cable_installed_at: None,
        }
    }
}

/// What the equalizer changes. Music: only the player the overlay shows (its sound goes through
/// VB-CABLE and the overlay equalizes it). Device: everything on the output device, through
/// Equalizer APO.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqTarget {
    Music,
    Device,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EqUserPreset {
    pub id: String,
    pub name: String,
    pub gains: [f32; 10],
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    pub target: EqTarget,
    /// One gain (dB) per band in eq::BANDS.
    pub gains: [f32; 10],
    /// Manual preamp (dB). Automatic headroom is added on top so boosts never clip.
    pub preamp: f32,
    /// A built-in preset id, a user preset id, or "custom".
    pub preset_id: String,
    pub user_presets: Vec<EqUserPreset>,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self { enabled: true, target: EqTarget::Music, gains: [0.0; 10], preamp: 0.0, preset_id: "flat".into(), user_presets: Vec::new() }
    }
}

/// What the music-only equalizer's controller asks of the audio path (VB-CABLE in, speakers out).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PipelineRequest {
    pub run: bool,
    /// Apply the equalizer; otherwise stay flat.
    pub equalize: bool,
    /// Gain on top, 1..=2, with a limiter so it can't clip.
    pub boost: f32,
    /// Make-up gain: the player plays into the cable at a whisper (so a screen share doesn't get
    /// the music twice); this turns it back up to the level chosen. Applied first; 1 while the
    /// player isn't turned down.
    pub makeup: f32,
    /// Clip what comes off the cable at this level before the make-up gain (1: no clipping).
    pub ceiling: f32,
}

impl Default for PipelineRequest {
    fn default() -> Self {
        Self { run: false, equalize: false, boost: 1.0, makeup: 1.0, ceiling: 1.0 }
    }
}

/// How the audio path is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PipelineStatus {
    pub running: bool,
    pub error: Option<String>,
    /// What comes off the cable is clearly louder than the whisper: the player's volume wasn't
    /// really turned down (the controller then stops whispering it).
    pub loud: bool,
}

/// The music-only equalizer: VB-CABLE, routing and the overlay's own audio path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MusicEqStatus {
    /// VB-CABLE's playback side ("CABLE Input") is there.
    pub cable: bool,
    /// Windows lets the overlay choose another app's output device.
    pub routing: bool,
    /// VB-CABLE's setup is downloading or running.
    pub installing: bool,
    /// VB-CABLE was installed but doesn't show up yet: Windows must restart.
    pub restart_pending: bool,
    /// The player being equalized right now (its name).
    pub active: Option<String>,
    /// Volume can go above 100%.
    pub boost_available: bool,
    pub error: Option<String>,
}

/// The device-wide equalizer (Equalizer APO).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApoStatus {
    /// Equalizer APO is installed.
    pub installed: bool,
    /// Its config.txt includes the overlay's settings file.
    pub connected: bool,
    pub installing: bool,
    /// Just installed: Windows must restart before it's heard.
    pub restart_pending: bool,
    pub config_dir: Option<String>,
    pub error: Option<String>,
}

/// What the tray menu asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum TrayAction {
    ShowHide,
    ToggleLyrics,
    SetLyricsSize(LyricsSize),
    ToggleSeeThrough,
    ToggleVisualizer,
    ToggleBeatReaction,
    ToggleEq,
    SetEqTarget(EqTarget),
    /// Opens the card on the equalizer view.
    OpenEq,
    /// Shows or ignores the player with this app id.
    TogglePlayer(String),
    /// Shows or ignores browser tabs.
    ToggleBrowsers,
    /// Back to the top right of the main screen.
    ResetPosition,
    /// Quits and starts again.
    Restart,
    Quit,
}
