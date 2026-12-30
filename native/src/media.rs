//! Windows media sessions (GSMTC): which player to show, what it plays, its artwork and controls.
//!
//! A port of resources/media-bridge.cs (SelectSession, ReadSessionState, ReadArtwork, RunCommand)
//! and of the player list in src/shared/apps.ts. Everything runs on one background thread with
//! its own multithreaded WinRT apartment; the UI only reads a locked snapshot and sends commands
//! through a channel.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use windows::Foundation::{IAsyncOperation, TypedEventHandler};
use windows::Media::MediaPlaybackAutoRepeatMode;
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Properties, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{IUnknown, Interface, RuntimeType};

use crate::model::{Cover, MediaCommand, MediaSnapshot, Player, PlayerFilter, PlayerKind as Kind, RepeatMode, SessionChoice, Track};

/// GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing.
const PLAYING: i32 = 4;
/// Read often while music plays; when it doesn't, nothing moves, so read less. Events from
/// Windows usually come first; these polls catch players whose events don't arrive.
const POLL_PLAYING: Duration = Duration::from_millis(1000);
const POLL_IDLE: Duration = Duration::from_millis(2000);
/// After an event, wait a moment so a burst of them (title, artwork, timeline) is read once.
const EVENT_DELAY: Duration = Duration::from_millis(50);
/// Players can fire timeline events often; never read more often than this because of them.
const EVENT_MIN_GAP: Duration = Duration::from_millis(250);
/// A command gets its answer shown quickly.
const AFTER_COMMAND: Duration = Duration::from_millis(150);
/// Browsers pause or drop their media session for a moment between songs. A player that was
/// just playing keeps being shown for this long while its session is gone.
const HOLD: Duration = Duration::from_millis(15000);
/// A player or tab started while another one plays takes over once it has played this long, so
/// a blip (a notification sound, a preview) doesn't steal the overlay.
const TAKEOVER: Duration = Duration::from_millis(1500);
/// Wait this long before asking Windows for the media controls again after they failed.
const RECONNECT: Duration = Duration::from_secs(10);
/// A position this far from where the overlay expected it is a seek: worth a repaint.
const JUMP_MS: f64 = 1200.0;
/// How many apps the Players menu lists at most (the ones seen longest ago go first).
const MAX_SEEN: usize = 12;
const MAX_ARTWORK_BYTES: u64 = 16_000_000;
/// Positions sampled before this (ms since 1970) are nonsense: treat them as "now".
const YEAR_2000_MS: f64 = 946_684_800_000.0;

/// Known players, as in src/shared/apps.ts: (pattern on the app id, friendly name, kind).
const KNOWN_PLAYERS: &[(&str, &str, Kind)] = &[
    // Music apps
    ("spotify", "Spotify", Kind::Music),
    ("deezer", "Deezer", Kind::Music),
    ("tidal", "TIDAL", Kind::Music),
    (r"applemusic|appleinc\.apple", "Apple Music", Kind::Music),
    ("itunes", "iTunes", Kind::Music),
    ("amazon.?music|amazonmobilellc", "Amazon Music", Kind::Music),
    ("youtube.?music|ytmdesktop|th-ch", "YouTube Music", Kind::Music),
    ("soundcloud", "SoundCloud", Kind::Music),
    ("qobuz", "Qobuz", Kind::Music),
    ("pandora", "Pandora", Kind::Music),
    ("napster", "Napster", Kind::Music),
    ("anghami", "Anghami", Kind::Music),
    ("jiosaavn", "JioSaavn", Kind::Music),
    ("cloudmusic|netease", "NetEase Cloud Music", Kind::Music),
    ("qqmusic", "QQ Music", Kind::Music),
    ("kugou", "Kugou", Kind::Music),
    ("kuwo", "Kuwo", Kind::Music),
    (r"zunemusic|microsoft\.media\.player|^mediaplayer", "Media Player", Kind::Music),
    ("foobar", "foobar2000", Kind::Music),
    ("musicbee", "MusicBee", Kind::Music),
    ("aimp", "AIMP", Kind::Music),
    ("winamp", "Winamp", Kind::Music),
    ("mediamonkey", "MediaMonkey", Kind::Music),
    ("vlc", "VLC", Kind::Music),
    ("plexamp", "Plexamp", Kind::Music),
    ("cider", "Cider", Kind::Music),
    ("audirvana", "Audirvana", Kind::Music),
    ("roon", "Roon", Kind::Music),
    ("dopamine", "Dopamine", Kind::Music),
    ("strawberry", "Strawberry", Kind::Music),
    ("clementine", "Clementine", Kind::Music),
    ("tauon", "Tauon", Kind::Music),
    ("harmonoid", "Harmonoid", Kind::Music),
    ("spotube", "Spotube", Kind::Music),
    ("nuclear", "Nuclear", Kind::Music),
    ("audacious", "Audacious", Kind::Music),
    // Browsers: a tab can be any site (SoundCloud, YouTube Music, Deezer web, ...).
    ("^msedge([._!]|$)|microsoftedge", "Edge", Kind::Browser),
    ("^(google ?)?chrome([._!]|$)|^chromium", "Chrome", Kind::Browser),
    ("^brave", "Brave", Kind::Browser),
    ("^vivaldi", "Vivaldi", Kind::Browser),
    ("^opera", "Opera", Kind::Browser),
    // Firefox registers under a 16-character hash of its install folder.
    ("firefox|mozilla|^[0-9a-f]{16}$", "Firefox", Kind::Browser),
    ("^arc([._!]|$)|thebrowsercompany", "Arc", Kind::Browser),
    ("^zen([._!]|$)|floorp|librewolf|waterfox|thorium|yandex", "Browser", Kind::Browser),
    // Not music: listed only for a friendly name.
    ("discord", "Discord", Kind::Other),
    ("msteams|teams", "Teams", Kind::Other),
    ("^steam|valve", "Steam", Kind::Other),
    ("whatsapp", "WhatsApp", Kind::Other),
    ("telegram", "Telegram", Kind::Other),
    ("slack", "Slack", Kind::Other),
    ("zoom", "Zoom", Kind::Other),
    ("xbox|gamebar", "Xbox", Kind::Other),
    ("epicgames", "Epic Games", Kind::Other),
    (r"battle\.net", "Battle.net", Kind::Other),
    ("obs", "OBS", Kind::Other),
    ("msedgewebview2", "Web app", Kind::Other),
];

/// Names apps, and tells music apps and browsers from everything else (Discord, games, ...).
struct Players {
    known: Vec<(Regex, &'static str, Kind)>,
}

impl Players {
    fn new() -> Players {
        let known = KNOWN_PLAYERS
            .iter()
            .filter_map(|(pattern, name, kind)| Regex::new(&format!("(?i){pattern}")).ok().map(|regex| (regex, *name, *kind)))
            .collect();
        Players { known }
    }

    fn classify(&self, app_id: &str) -> (String, Kind) {
        let id = app_id.trim();
        if id.is_empty() {
            return ("Media".to_string(), Kind::Other);
        }
        match self.known.iter().find(|(regex, _, _)| regex.is_match(id)) {
            Some((_, name, kind)) => (name.to_string(), *kind),
            None => (fallback_name(id), Kind::Other),
        }
    }

    fn player(&self, app_id: &str) -> Player {
        let (name, kind) = self.classify(app_id);
        Player { id: app_id.to_string(), name, kind }
    }
}

/// A readable name from an unknown app id ("Company.App_hash!App" -> "App", "thing.exe" -> "Thing").
fn fallback_name(app_id: &str) -> String {
    let mut name = app_id.rsplit('!').next().unwrap_or(app_id);
    name = name.rsplit('\\').next().unwrap_or(name);
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        name = &name[..name.len() - 4];
    }
    if let Some((first, _)) = name.split_once('_') {
        name = first;
    }
    if let Some((_, last)) = name.rsplit_once('.') {
        name = last;
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Media".to_string(),
    }
}

enum Msg {
    Command(MediaCommand),
    /// Other players are to be shown from now on.
    Filter(PlayerFilter),
    /// Windows said something changed (sessions, a track, play state, the timeline).
    Changed,
    Quit,
}

pub struct Media {
    shared: Arc<Mutex<MediaSnapshot>>,
    tx: Sender<Msg>,
}

impl Media {
    /// Starts watching the players; `repaint` is called whenever the snapshot changes.
    pub fn start(filter: PlayerFilter, repaint: impl Fn() + Send + Sync + 'static) -> Media {
        let shared = Arc::new(Mutex::new(MediaSnapshot::default()));
        let (tx, rx) = mpsc::channel();
        let worker_shared = shared.clone();
        let worker_tx = tx.clone();
        let spawned = std::thread::Builder::new().name("media".into()).spawn(move || {
            // WinRT needs an apartment on this thread; multithreaded, so Windows' callbacks
            // and async completions can arrive on its own threads.
            // SAFETY: called once at the start of a thread this module owns.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            Worker::new(worker_shared, filter, Box::new(repaint), worker_tx).run(rx);
        });
        if let Err(error) = spawned {
            lock(&shared).error = Some(format!("Couldn't start reading Windows media: {error}"));
        }
        Media { shared, tx }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        lock(&self.shared).clone()
    }

    pub fn send(&self, command: MediaCommand) {
        let _ = self.tx.send(Msg::Command(command));
    }

    pub fn set_filter(&self, filter: PlayerFilter) {
        let _ = self.tx.send(Msg::Filter(filter));
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // Windows' event handlers hold senders too, so the channel alone wouldn't close.
        let _ = self.tx.send(Msg::Quit);
    }
}

/// A poisoned lock still holds a usable snapshot; never panic over it.
fn lock(shared: &Mutex<MediaSnapshot>) -> MutexGuard<'_, MediaSnapshot> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// --- WinRT helpers -----------------------------------------------------------------------------

/// Carries a result from the thread an async operation completes on back to the media thread.
/// The GSMTC objects and streams are agile (usable from any thread of the multithreaded
/// apartment), so moving them is fine even where the bindings don't say so.
struct Sendable<T>(T);
// SAFETY: see above; the value is only used on the media thread after it arrives.
unsafe impl<T> Send for Sendable<T> {}

fn why(error: windows::core::Error) -> String {
    let message = error.message();
    let message = message.trim();
    if message.is_empty() { format!("error 0x{:08X}", error.code().0 as u32) } else { message.to_string() }
}

/// Waits for a WinRT async operation, but not forever: a player that stops answering must not
/// hang the media thread.
fn wait<T: RuntimeType + 'static>(operation: windows::core::Result<IAsyncOperation<T>>, timeout_ms: u64) -> Result<T, String> {
    let operation = operation.map_err(why)?;
    let (tx, rx) = mpsc::channel();
    operation
        .when(move |result| {
            let _ = tx.send(Sendable(result));
        })
        .map_err(why)?;
    match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
        Ok(Sendable(result)) => result.map_err(why),
        Err(_) => {
            let _ = operation.Cancel();
            Err("Windows didn't answer in time".to_string())
        }
    }
}

/// The COM identity of a session: the same player session gives the same pointer every time,
/// which tells two tabs of one browser apart even when they share an app id.
fn identity(session: &Session) -> usize {
    session.cast::<IUnknown>().map(|unknown| unknown.as_raw() as usize).unwrap_or(0)
}

fn app_id(session: &Session) -> String {
    session.SourceAppUserModelId().map(|id| id.to_string_lossy()).unwrap_or_default()
}

fn status(session: &Session) -> i32 {
    session.GetPlaybackInfo().and_then(|info| info.PlaybackStatus()).map(|status| status.0).unwrap_or(-1)
}

fn read_properties(session: &Session, timeout_ms: u64) -> Result<Properties, String> {
    wait(session.TryGetMediaPropertiesAsync(), timeout_ms)
}

fn title_of(session: &Session) -> String {
    read_properties(session, 1500).and_then(|p| p.Title().map_err(why)).map(|t| t.to_string_lossy()).unwrap_or_default()
}

fn text(properties: Option<&Properties>, read: impl Fn(&Properties) -> windows::core::Result<windows::core::HSTRING>) -> String {
    properties.and_then(|p| read(p).ok()).map(|value| value.to_string_lossy()).unwrap_or_default()
}

fn now_unix_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn image_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    bytes.starts_with(&[0x89, b'P', b'N', b'G'])
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"GIF")
        || bytes.starts_with(b"BM")
        || (bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP")
}

/// The track's artwork as the player shares it, or empty. Players hand over streams of many
/// kinds; reading through a DataReader works whatever the stream is.
fn read_artwork(properties: &Properties) -> Vec<u8> {
    let Ok(reference) = properties.Thumbnail() else { return Vec::new() };
    let Ok(stream) = wait(reference.OpenReadAsync(), 4000) else { return Vec::new() };
    let size = stream.Size().unwrap_or(0);
    if size > MAX_ARTWORK_BYTES {
        return Vec::new();
    }
    let Ok(reader) = DataReader::CreateDataReader(&stream) else { return Vec::new() };
    let mut bytes = Vec::with_capacity(size as usize);
    loop {
        // Some streams don't know their size: read those in chunks until they end.
        let want = if size > 0 { (size - bytes.len() as u64).min(1 << 20) } else { 1 << 18 };
        if want == 0 {
            break;
        }
        let Ok(got) = wait(reader.LoadAsync(want as u32), 4000) else { break };
        if got == 0 {
            break;
        }
        let start = bytes.len();
        bytes.resize(start + got as usize, 0);
        if reader.ReadBytes(&mut bytes[start..]).is_err() {
            bytes.truncate(start);
            break;
        }
        if bytes.len() as u64 > MAX_ARTWORK_BYTES {
            bytes.clear();
            break;
        }
    }
    let _ = reader.Close();
    if image_bytes(&bytes) { bytes } else { Vec::new() }
}

fn notify<S: RuntimeType + 'static, A: RuntimeType + 'static>(tx: &Sender<Msg>) -> TypedEventHandler<S, A> {
    let tx = tx.clone();
    TypedEventHandler::new(move |_, _| {
        let _ = tx.send(Msg::Changed);
        Ok(())
    })
}

// --- The media thread --------------------------------------------------------------------------

/// A session of an allowed player, read once per update.
struct Entry {
    session: Session,
    id: usize,
    app: String,
    status: i32,
}

/// Event handlers on one session, removed when it goes away.
struct Watched {
    session: Session,
    id: usize,
    tokens: [i64; 3],
}

impl Watched {
    fn remove(&self) {
        let [media, playback, timeline] = self.tokens;
        let _ = self.session.RemoveMediaPropertiesChanged(media);
        let _ = self.session.RemovePlaybackInfoChanged(playback);
        let _ = self.session.RemoveTimelinePropertiesChanged(timeline);
    }
}

struct Connection {
    manager: Manager,
    tokens: [i64; 2],
}

enum Choice {
    Show(usize),
    /// The shown player is between two songs: leave the overlay as it is for now.
    Hold,
    Nothing,
}

struct Worker {
    shared: Arc<Mutex<MediaSnapshot>>,
    repaint: Box<dyn Fn() + Send + Sync>,
    tx: Sender<Msg>,
    players: Players,
    filter: PlayerFilter,
    /// Every app that had a session, in the order they turned up.
    seen: Vec<Player>,
    connection: Option<Connection>,
    watched: Vec<Watched>,
    failures: u32,

    /// The session commands go to (None while holding or with nothing shown).
    selected: Option<Session>,
    /// The session shown last, kept while a browser is between songs.
    shown_session: Option<Session>,
    shown_id: Option<String>,
    /// Its title: tabs of one browser share an app id.
    shown_title: String,
    shown_playing: bool,
    /// Its timeline's start: seeks are relative to the track, the player wants absolute.
    shown_start_ms: f64,
    /// The app picked by hand with "cycle", and when.
    pinned_id: Option<String>,
    pinned_at: Option<Instant>,
    started_at: HashMap<String, Instant>,
    last_played: HashMap<String, Instant>,
    was_playing: HashSet<String>,
    /// When each session (by identity) started playing this time; only sessions playing now.
    session_started: HashMap<usize, Instant>,
    /// Sessions already playing when the overlay first looked: they never take over.
    first_seen: HashSet<usize>,
    looked_once: bool,

    /// Artwork: read when the track changes and twice more shortly after, because some players
    /// (Spotify among them) publish the new title before the new artwork.
    cover_key: Option<String>,
    cover_read: bool,
    cover: Option<Arc<Cover>>,
    cover_schedule: Vec<Instant>,
    /// The song before's artwork: a browser often still gives it for a moment after the song
    /// changed.
    previous_cover: Option<Arc<Cover>>,
}

impl Worker {
    fn new(shared: Arc<Mutex<MediaSnapshot>>, filter: PlayerFilter, repaint: Box<dyn Fn() + Send + Sync>, tx: Sender<Msg>) -> Worker {
        Worker {
            shared,
            repaint,
            tx,
            players: Players::new(),
            filter,
            seen: Vec::new(),
            connection: None,
            watched: Vec::new(),
            failures: 0,
            selected: None,
            shown_session: None,
            shown_id: None,
            shown_title: String::new(),
            shown_playing: false,
            shown_start_ms: 0.0,
            pinned_id: None,
            pinned_at: None,
            started_at: HashMap::new(),
            last_played: HashMap::new(),
            was_playing: HashSet::new(),
            session_started: HashMap::new(),
            first_seen: HashSet::new(),
            looked_once: false,
            cover_key: None,
            cover_read: false,
            cover: None,
            cover_schedule: Vec::new(),
            previous_cover: None,
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        let mut next_poll = Instant::now();
        let mut last_update = Instant::now().checked_sub(EVENT_MIN_GAP).unwrap_or_else(Instant::now);
        loop {
            let timeout = next_poll.saturating_duration_since(Instant::now());
            match rx.recv_timeout(timeout) {
                Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Msg::Command(command)) => {
                    if self.ensure_connected() {
                        self.command(command);
                    }
                    next_poll = next_poll.min(Instant::now() + AFTER_COMMAND);
                }
                Ok(Msg::Filter(filter)) => {
                    self.filter = filter;
                    next_poll = Instant::now();
                }
                Ok(Msg::Changed) => {
                    let at = (Instant::now() + EVENT_DELAY).max(last_update + EVENT_MIN_GAP);
                    next_poll = next_poll.min(at);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if now < next_poll {
                continue;
            }

            if !self.ensure_connected() {
                next_poll = Instant::now() + RECONNECT;
                continue;
            }
            match self.update() {
                Ok(()) => self.failures = 0,
                Err(error) => {
                    self.failures += 1;
                    self.set_error(format!("Couldn't read media sessions: {error}"));
                    if self.failures >= 5 {
                        // Start over with a new connection to Windows' media controls.
                        self.disconnect();
                        self.failures = 0;
                    }
                }
            }
            last_update = Instant::now();
            let interval = if self.shown_playing { POLL_PLAYING } else { POLL_IDLE };
            next_poll = last_update + interval;
            if let Some(&cover_at) = self.cover_schedule.first() {
                next_poll = next_poll.min(cover_at.max(last_update + EVENT_DELAY));
            }
        }
        self.disconnect();
    }

    fn ensure_connected(&mut self) -> bool {
        if self.connection.is_some() {
            return true;
        }
        match wait(Manager::RequestAsync(), 8000) {
            Ok(manager) => {
                let sessions = manager.SessionsChanged(&notify::<Manager, SessionsChangedEventArgs>(&self.tx)).unwrap_or(0);
                let current =
                    manager.CurrentSessionChanged(&notify::<Manager, CurrentSessionChangedEventArgs>(&self.tx)).unwrap_or(0);
                self.connection = Some(Connection { manager, tokens: [sessions, current] });
                true
            }
            Err(error) => {
                self.set_error(format!("Windows media controls aren't available on this PC: {error}"));
                false
            }
        }
    }

    fn disconnect(&mut self) {
        for watched in self.watched.drain(..) {
            watched.remove();
        }
        if let Some(connection) = self.connection.take() {
            let _ = connection.manager.RemoveSessionsChanged(connection.tokens[0]);
            let _ = connection.manager.RemoveCurrentSessionChanged(connection.tokens[1]);
        }
        self.selected = None;
    }

    fn allowed(&self, app_id: &str) -> bool {
        self.filter.allows(app_id, self.players.classify(app_id).1)
    }

    /// Keeps the list of apps for the Players menu. Apps stay where they are in it, so the menu
    /// doesn't move under the cursor.
    fn remember(&mut self, present: &[String]) {
        let mut changed = false;
        for id in present {
            if !self.seen.iter().any(|player| player.id == *id) {
                let player = self.players.player(id);
                self.seen.push(player);
                changed = true;
            }
        }
        while self.seen.len() > MAX_SEEN {
            let gone = self.seen.iter().position(|player| !present.contains(&player.id)).unwrap_or(0);
            self.seen.remove(gone);
        }
        if changed {
            lock(&self.shared).seen = self.seen.clone();
            (self.repaint)();
        }
    }

    /// Every session Windows has, then those of the players the overlay shows.
    fn allowed_sessions(&mut self, manager: &Manager) -> Result<Vec<Entry>, String> {
        let mut all = Vec::new();
        match manager.GetSessions() {
            Ok(sessions) => {
                let count = sessions.Size().map_err(why)?;
                for index in 0..count {
                    if let Ok(session) = sessions.GetAt(index) {
                        all.push(session);
                    }
                }
            }
            Err(error) => match manager.GetCurrentSession() {
                Ok(current) => all.push(current),
                Err(_) => return Err(why(error)),
            },
        }
        let all: Vec<(String, Session)> =
            all.into_iter().map(|session| (app_id(&session), session)).filter(|(app, _)| !app.is_empty()).collect();
        let mut present: Vec<String> = Vec::new();
        for (app, _) in &all {
            if !present.contains(app) {
                present.push(app.clone());
            }
        }
        // Never more than the list holds, or it would change on every read.
        present.truncate(MAX_SEEN);
        self.remember(&present);
        Ok(all
            .into_iter()
            .filter(|(app, _)| self.allowed(app))
            .map(|(app, session)| Entry { id: identity(&session), status: status(&session), app, session })
            .collect())
    }

    /// Keeps event handlers on exactly the sessions in the list.
    fn watch(&mut self, list: &[Entry]) {
        self.watched.retain(|watched| {
            let keep = list.iter().any(|entry| entry.id == watched.id);
            if !keep {
                watched.remove();
            }
            keep
        });
        for entry in list {
            if entry.id == 0 || self.watched.iter().any(|watched| watched.id == entry.id) {
                continue;
            }
            let session = &entry.session;
            let media = session.MediaPropertiesChanged(&notify::<Session, MediaPropertiesChangedEventArgs>(&self.tx));
            let playback = session.PlaybackInfoChanged(&notify::<Session, PlaybackInfoChangedEventArgs>(&self.tx));
            let timeline = session.TimelinePropertiesChanged(&notify::<Session, TimelinePropertiesChangedEventArgs>(&self.tx));
            self.watched.push(Watched {
                session: session.clone(),
                id: entry.id,
                tokens: [media.unwrap_or(0), playback.unwrap_or(0), timeline.unwrap_or(0)],
            });
        }
    }

    fn update(&mut self) -> Result<(), String> {
        let Some(manager) = self.connection.as_ref().map(|c| c.manager.clone()) else {
            return Err("not connected".to_string());
        };
        let list = self.allowed_sessions(&manager)?;
        self.watch(&list);

        let index = match self.select(&manager, &list) {
            Choice::Hold => {
                self.selected = None;
                return Ok(());
            }
            Choice::Nothing => {
                self.selected = None;
                self.shown_session = None;
                self.shown_id = None;
                self.shown_title.clear();
                self.shown_playing = false;
                self.shown_start_ms = 0.0;
                self.cover_key = None;
                self.cover_read = false;
                self.cover = None;
                self.cover_schedule.clear();
                self.commit(None, 0);
                return Ok(());
            }
            Choice::Show(index) => index,
        };

        let entry = &list[index];
        if self.pinned_id.as_deref() != Some(entry.app.as_str()) {
            self.pinned_id = None;
        }
        self.selected = Some(entry.session.clone());
        self.shown_session = Some(entry.session.clone());
        self.shown_id = Some(entry.app.clone());

        let (track, properties, start_ms) = self.read_state(&entry.session, &entry.app)?;
        self.shown_title = track.title.clone();
        self.shown_playing = track.playing;
        self.shown_start_ms = start_ms;
        let key = track.key.clone();
        self.update_cover(properties.as_ref(), &key);
        self.commit(Some(track), list.len());
        Ok(())
    }

    /// Which player to show. The shown player stays until a different player is started after
    /// it stopped (or after it was picked by hand). Another app that was already playing doesn't
    /// take over: Spotify can report "playing" while it plays on another device, and a browser
    /// pauses or drops its session between two songs. With nothing shown, show what plays,
    /// preferring the player Windows considers current.
    fn select(&mut self, manager: &Manager, list: &[Entry]) -> Choice {
        let now = Instant::now();
        let mut playing = Vec::new();
        let mut now_playing = HashSet::new();
        for (index, entry) in list.iter().enumerate() {
            if entry.status != PLAYING {
                continue;
            }
            playing.push(index);
            if !self.was_playing.contains(&entry.app) {
                self.started_at.insert(entry.app.clone(), now);
            }
            self.last_played.insert(entry.app.clone(), now);
            now_playing.insert(entry.app.clone());
        }
        self.was_playing = now_playing;
        // Per session too: two tabs of one browser share an app id.
        let playing_ids: HashSet<usize> = playing.iter().map(|&i| list[i].id).collect();
        self.session_started.retain(|id, _| playing_ids.contains(id));
        for &id in &playing_ids {
            self.session_started.entry(id).or_insert(now);
        }
        if !self.looked_once {
            self.looked_once = true;
            self.first_seen = playing_ids.clone();
        }
        self.first_seen.retain(|id| playing_ids.contains(id));

        if let Some(shown_id) = self.shown_id.clone() {
            let shown = self.find_shown(list, &shown_id);
            if let Some(index) = shown
                && list[index].status == PLAYING
            {
                // Picked by hand and now playing: the usual rules apply again.
                if self.pinned_id.as_deref() == Some(shown_id.as_str()) {
                    self.pinned_id = None;
                }
                if let Some(other) = self.newer_session(list, &playing, index, now) {
                    return Choice::Show(other);
                }
                return Choice::Show(index);
            }
            let played_at = self.last_played.get(&shown_id).copied();
            // A second of slack: a player started just before this one was paused still counts.
            let mut since = played_at.map(|at| at.checked_sub(Duration::from_secs(1)).unwrap_or(at));
            let pinned = self.pinned_id.as_deref() == Some(shown_id.as_str());
            if pinned && self.pinned_at > since {
                since = self.pinned_at;
            }
            if let Some(index) = self.started_after(list, &playing, since, Some(&shown_id)) {
                return Choice::Show(index);
            }
            // Another tab of the same browser plays: show that tab, unless this one was picked by hand.
            if self.was_playing.contains(&shown_id) && !pinned {
                if let Some(&index) = playing.iter().find(|&&i| list[i].app == shown_id && Some(i) != shown) {
                    return Choice::Show(index);
                }
            }
            if let Some(index) = shown {
                return Choice::Show(index);
            }
            // Gone right after playing: most likely between two songs.
            if self.allowed(&shown_id) && played_at.is_some_and(|at| now.duration_since(at) <= HOLD) {
                return Choice::Hold;
            }
        }

        if list.is_empty() {
            return Choice::Nothing;
        }
        let current_id = manager.GetCurrentSession().ok().map(|session| app_id(&session));
        if !playing.is_empty() {
            if let Some(&index) = playing.iter().find(|&&i| Some(&list[i].app) == current_id.as_ref()) {
                return Choice::Show(index);
            }
            if let Some(index) = self.started_after(list, &playing, None, None) {
                return Choice::Show(index);
            }
            return Choice::Show(playing[0]);
        }
        // Nothing plays: the player that played last, else the one Windows considers current.
        let mut best = None;
        let mut best_at = None;
        for (index, entry) in list.iter().enumerate() {
            let at = self.last_played.get(&entry.app).copied();
            if at > best_at {
                best = Some(index);
                best_at = at;
            }
        }
        if let Some(index) = best {
            return Choice::Show(index);
        }
        let current = list.iter().position(|entry| Some(&entry.app) == current_id.as_ref());
        Choice::Show(current.unwrap_or(0))
    }

    /// The shown session in the list: the same session object if Windows hands that back, else
    /// the one of the same app with the same title. A lone session of that app with another
    /// title counts as another tab, not as the shown one.
    fn find_shown(&self, list: &[Entry], shown_id: &str) -> Option<usize> {
        let same: Vec<usize> = (0..list.len()).filter(|&i| list[i].app == shown_id).collect();
        let shown = self.shown_session.as_ref().map(identity).unwrap_or(0);
        if let Some(&index) = same.iter().find(|&&i| shown != 0 && list[i].id == shown) {
            return Some(index);
        }
        same.into_iter().find(|&i| title_of(&list[i].session) == self.shown_title)
    }

    /// A session started after the shown one while the shown one plays on (a SoundCloud tab
    /// started over a YouTube tab), once it has played for TAKEOVER. Sessions already playing
    /// when the overlay started never count: Spotify can report "playing" while it plays on
    /// another device.
    fn newer_session(&self, list: &[Entry], playing: &[usize], shown: usize, now: Instant) -> Option<usize> {
        let shown_started = self.session_started.get(&list[shown].id).copied()?;
        let since = match self.pinned_at {
            Some(at) if self.pinned_id.is_some() && at > shown_started => at,
            _ => shown_started,
        };
        playing
            .iter()
            .copied()
            .filter(|&i| i != shown && list[i].id != list[shown].id && !self.first_seen.contains(&list[i].id))
            .filter(|&i| self.allowed(&list[i].app))
            .filter_map(|i| self.session_started.get(&list[i].id).map(|&at| (i, at)))
            .filter(|&(_, at)| at > since && now.duration_since(at) >= TAKEOVER)
            .max_by_key(|&(_, at)| at)
            .map(|(i, _)| i)
    }

    /// The playing session whose player started most recently after `since`, other than `except`.
    /// `None` for `since` means "ever".
    fn started_after(&self, list: &[Entry], playing: &[usize], since: Option<Instant>, except: Option<&str>) -> Option<usize> {
        let mut best = None;
        let mut best_at = since;
        for &index in playing {
            let app = &list[index].app;
            if Some(app.as_str()) == except {
                continue;
            }
            let at = self.started_at.get(app).copied();
            if at.is_some() && at > best_at {
                best = Some(index);
                best_at = at;
            }
        }
        best
    }

    /// Reads what the session plays: the track, its media properties (for the artwork) and the
    /// timeline's start.
    fn read_state(&self, session: &Session, app: &str) -> Result<(Track, Option<Properties>, f64), String> {
        let info = session.GetPlaybackInfo().map_err(why)?;
        let timeline = session.GetTimelineProperties().map_err(why)?;
        let properties = read_properties(session, 2500).ok();
        let read_at = Instant::now();

        let status = info.PlaybackStatus().map(|s| s.0).unwrap_or(-1);
        let playing = status == PLAYING;
        let rate = info.PlaybackRate().and_then(|r| r.Value()).unwrap_or(1.0);
        let rate = if rate.is_finite() && rate > 0.0 { rate } else { 1.0 };

        let mut flags = [false; 8];
        if let Ok(controls) = info.Controls() {
            flags = [
                controls.IsPlayEnabled().unwrap_or(false),
                controls.IsPauseEnabled().unwrap_or(false),
                controls.IsPlayPauseToggleEnabled().unwrap_or(false),
                controls.IsNextEnabled().unwrap_or(false),
                controls.IsPreviousEnabled().unwrap_or(false),
                controls.IsPlaybackPositionEnabled().unwrap_or(false),
                controls.IsShuffleEnabled().unwrap_or(false),
                controls.IsRepeatEnabled().unwrap_or(false),
            ];
        }
        // Both are optional: a player that doesn't report them gives no value (None), which the
        // UI shows differently from "off".
        let shuffle = info.IsShuffleActive().ok().and_then(|value| value.Value().ok());
        let repeat = info.AutoRepeatMode().ok().and_then(|value| value.Value().ok()).and_then(repeat_mode);

        let ms = |span: windows::core::Result<windows::Foundation::TimeSpan>| {
            span.map(|span| span.duration as f64 / 10_000.0).unwrap_or(0.0)
        };
        let start = ms(timeline.StartTime());
        let end = ms(timeline.EndTime());
        let position = ms(timeline.Position());
        let duration = (end - start).max(0.0);
        let mut position_ms = (position - start).max(0.0);
        if playing {
            // Players say when they sampled the position; move it on by the time since then.
            // A missing or nonsense time means "now".
            let now_ms = now_unix_ms();
            let updated = timeline
                .LastUpdatedTime()
                .map(|time| time.universal_time as f64 / 10_000.0 - 11_644_473_600_000.0)
                .unwrap_or(0.0);
            if updated > YEAR_2000_MS && updated <= now_ms + 5000.0 {
                position_ms += (now_ms - updated).max(0.0) * rate;
            }
        }
        if duration > 0.0 {
            position_ms = position_ms.min(duration);
        }

        let mut title = text(properties.as_ref(), Properties::Title);
        let mut artist = text(properties.as_ref(), Properties::Artist);
        let mut album = text(properties.as_ref(), Properties::AlbumTitle);
        let album_artist = text(properties.as_ref(), Properties::AlbumArtist);
        if properties.is_none() {
            // The details didn't come this time (a slow player): keep what this player showed,
            // rather than flash an empty track.
            let previous = lock(&self.shared).track.clone();
            if let Some(previous) = previous.filter(|t| t.app_id == app) {
                title = previous.title;
                artist = previous.artist;
                album = previous.album;
            }
        }
        let key = format!("{app}|{title}|{artist}|{album}");
        if artist.is_empty() {
            artist = album_artist;
        }

        let [play, pause, toggle, next, prev, seek, can_shuffle, can_repeat] = flags;
        let track = Track {
            app_id: app.to_string(),
            app_name: self.players.classify(app).0,
            title,
            artist,
            album,
            playing,
            position_ms,
            position_at: read_at,
            duration_ms: duration,
            rate,
            can_play_pause: play || pause || toggle,
            can_next: next,
            can_prev: prev,
            can_shuffle,
            can_repeat,
            shuffle,
            repeat,
            can_seek: seek && duration > 0.0,
            key,
        };
        Ok((track, properties, start))
    }

    fn update_cover(&mut self, properties: Option<&Properties>, key: &str) {
        let now = Instant::now();
        if self.cover_key.as_deref() != Some(key) {
            self.cover_key = Some(key.to_string());
            self.cover_read = false;
            self.cover_schedule = COVER_READS.iter().map(|&ms| now + Duration::from_millis(ms)).collect();
            if self.cover.is_some() {
                self.previous_cover = self.cover.clone();
            }
        }
        match self.cover_schedule.first() {
            Some(&at) if at <= now => {
                self.cover_schedule.remove(0);
            }
            _ => return,
        }
        let bytes = properties.map(read_artwork).unwrap_or_default();
        if held_back(&bytes, self.previous_cover.as_deref(), !self.cover_schedule.is_empty()) {
            // Not the old song's artwork on the new one: nothing until the right one comes.
            if !self.cover_read {
                self.cover = None;
            }
            return;
        }
        if self.cover_read {
            // Keep artwork already shown if a later read comes back empty or the same.
            let same = self.cover.as_ref().is_some_and(|cover| cover.bytes == bytes);
            if bytes.is_empty() || same {
                return;
            }
        }
        self.cover_read = true;
        self.cover = if bytes.is_empty() { None } else { Some(Arc::new(Cover { key: key.to_string(), bytes })) };
    }

    /// Stores what was read; repaints only when something visible changed.
    fn commit(&self, track: Option<Track>, session_count: usize) {
        let changed = {
            let mut snapshot = lock(&self.shared);
            let cover_changed = match (&snapshot.cover, &self.cover) {
                (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                (None, None) => false,
                _ => true,
            };
            let track_changed = match (&snapshot.track, &track) {
                (Some(old), Some(new)) => visibly_different(old, new),
                (None, None) => false,
                _ => true,
            };
            let changed =
                cover_changed || track_changed || snapshot.session_count != session_count || snapshot.error.is_some();
            snapshot.track = track;
            snapshot.cover = self.cover.clone();
            snapshot.session_count = session_count;
            snapshot.error = None;
            changed
        };
        if changed {
            (self.repaint)();
        }
    }

    fn set_error(&self, error: String) {
        let changed = {
            let mut snapshot = lock(&self.shared);
            let changed = snapshot.error.as_deref() != Some(error.as_str());
            snapshot.error = Some(error);
            changed
        };
        if changed {
            (self.repaint)();
        }
    }

    fn command(&mut self, command: MediaCommand) {
        match command {
            MediaCommand::ListSessions => return self.list_sessions(),
            MediaCommand::ShowSession(key) => return self.show_session(key),
            _ => {}
        }
        let Some(session) = self.selected.clone() else { return };
        // A player turning a command down isn't an error worth showing; the next read shows
        // what it really does.
        match command {
            MediaCommand::TogglePlayPause => {
                let toggled = wait(session.TryTogglePlayPauseAsync(), 3000).unwrap_or(false);
                if !toggled {
                    // Some players only take play and pause, not the toggle.
                    let fallback = if self.shown_playing { session.TryPauseAsync() } else { session.TryPlayAsync() };
                    let _ = wait(fallback, 3000);
                }
            }
            MediaCommand::Next => {
                let _ = wait(session.TrySkipNextAsync(), 3000);
            }
            MediaCommand::Previous => {
                let _ = wait(session.TrySkipPreviousAsync(), 3000);
            }
            MediaCommand::Seek(position_ms) => {
                let ticks = ((position_ms.max(0.0) + self.shown_start_ms) * 10_000.0).round() as i64;
                let _ = wait(session.TryChangePlaybackPositionAsync(ticks), 3000);
            }
            MediaCommand::ListSessions | MediaCommand::ShowSession(_) => {}
            MediaCommand::Shuffle(on) => {
                let _ = wait(session.TryChangeShuffleActiveAsync(on), 3000);
            }
            MediaCommand::Repeat(mode) => {
                let mode = match mode {
                    RepeatMode::None => MediaPlaybackAutoRepeatMode::None,
                    RepeatMode::Track => MediaPlaybackAutoRepeatMode::Track,
                    RepeatMode::List => MediaPlaybackAutoRepeatMode::List,
                };
                let _ = wait(session.TryChangeAutoRepeatModeAsync(mode), 3000);
            }
        }
    }

    /// Shows this session (by hand).
    fn show_entry(&mut self, entry: &Entry, title: String) {
        self.shown_id = Some(entry.app.clone());
        self.shown_session = Some(entry.session.clone());
        self.shown_title = title;
        self.pinned_id = Some(entry.app.clone());
        self.pinned_at = Some(Instant::now());
    }

    /// Tells the UI which players have a session, and what each plays.
    fn list_sessions(&mut self) {
        let Some(manager) = self.connection.as_ref().map(|c| c.manager.clone()) else { return };
        let Ok(list) = self.allowed_sessions(&manager) else { return };
        let shown = self.shown_session.as_ref().map(identity);
        let choices = list
            .iter()
            .map(|entry| SessionChoice {
                key: entry.id as u64,
                name: self.players.classify(&entry.app).0,
                title: title_of(&entry.session),
                playing: entry.status == PLAYING,
                shown: shown == Some(entry.id),
            })
            .collect();
        lock(&self.shared).sessions = choices;
        (self.repaint)();
    }

    /// Shows the session picked from that list, if it's still there.
    fn show_session(&mut self, key: u64) {
        let Some(manager) = self.connection.as_ref().map(|c| c.manager.clone()) else { return };
        let Ok(list) = self.allowed_sessions(&manager) else { return };
        if let Some(entry) = list.iter().find(|entry| entry.id as u64 == key) {
            self.show_entry(entry, title_of(&entry.session));
        }
        self.list_sessions();
    }
}

/// When the artwork is read after the song changed, in ms: often at first, as a browser can take a
/// moment to give the new one.
const COVER_READS: [u64; 7] = [0, 400, 1000, 2000, 3500, 6000, 10_000];

/// Whether this artwork is the song before's, given while the new one isn't there yet. On the
/// last read it's taken: two songs of one album have the same.
fn held_back(bytes: &[u8], previous: Option<&Cover>, more_reads: bool) -> bool {
    more_reads && !bytes.is_empty() && previous.is_some_and(|cover| cover.bytes == bytes)
}

/// Windows' repeat mode as the overlay's; None for a value this version doesn't know.
fn repeat_mode(mode: MediaPlaybackAutoRepeatMode) -> Option<RepeatMode> {
    match mode {
        MediaPlaybackAutoRepeatMode::None => Some(RepeatMode::None),
        MediaPlaybackAutoRepeatMode::Track => Some(RepeatMode::Track),
        MediaPlaybackAutoRepeatMode::List => Some(RepeatMode::List),
        _ => None,
    }
}

/// Whether the overlay would look different: not the normal advance of the position.
fn visibly_different(old: &Track, new: &Track) -> bool {
    old.key != new.key
        || old.app_name != new.app_name
        || old.title != new.title
        || old.artist != new.artist
        || old.playing != new.playing
        || (old.duration_ms - new.duration_ms).abs() > 1.0
        || (old.rate - new.rate).abs() > 1e-6
        || old.can_play_pause != new.can_play_pause
        || old.can_next != new.can_next
        || old.can_prev != new.can_prev
        || old.can_seek != new.can_seek
        || old.can_shuffle != new.can_shuffle
        || old.can_repeat != new.can_repeat
        || old.shuffle != new.shuffle
        || old.repeat != new.repeat
        || (old.position_now() - new.position_now()).abs() > JUMP_MS
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_song_befores_cover_isnt_kept_for_the_new_one() {
        let old = Cover { key: "old".into(), bytes: vec![1, 2, 3] };
        // Still the old artwork, with more reads to come: wait for the new one.
        assert!(held_back(&[1, 2, 3], Some(&old), true));
        // The new one, or nothing yet: taken as it is.
        assert!(!held_back(&[4, 5], Some(&old), true));
        assert!(!held_back(&[], Some(&old), true));
        // On the last read the same artwork is taken: one album, one cover.
        assert!(!held_back(&[1, 2, 3], Some(&old), false));
        assert!(!held_back(&[1, 2, 3], None, true));
    }

    use super::*;

    #[test]
    fn names_and_filter() {
        let players = Players::new();
        assert_eq!(players.classify("Spotify.exe").0, "Spotify");
        assert_eq!(players.classify("opera.exe").0, "Opera");
        assert_eq!(players.classify("Chrome").0, "Chrome");
        assert_eq!(players.classify("MSEdge").0, "Edge");
        assert_eq!(players.classify("308046B0AF4A39CB").0, "Firefox");
        assert_eq!(players.classify("Some.Player_8wekyb3d8bbwe").0, "Player");
        let filter = PlayerFilter::default();
        let allowed = |id: &str| filter.allows(id, players.classify(id).1);
        assert!(allowed("Spotify.exe"));
        assert!(allowed("opera.exe"));
        assert!(!allowed("Discord.exe"));
        assert!(!allowed("msedgewebview2.exe"));
    }

    #[test]
    fn players_are_turned_on_and_off() {
        let mut filter = PlayerFilter::default();
        filter.toggle("Spotify.exe", Kind::Music);
        assert!(!filter.allows("spotify.EXE", Kind::Music), "ids don't depend on their case");
        filter.toggle("Discord.exe", Kind::Other);
        assert!(filter.allows("Discord.exe", Kind::Other));
        assert_eq!((filter.allowed.len(), filter.blocked.len()), (1, 1));
        // Back to how they were: nothing is left in the lists.
        filter.toggle("SPOTIFY.exe", Kind::Music);
        filter.toggle("Discord.exe", Kind::Other);
        assert_eq!(filter, PlayerFilter::default());

        // With browser tabs off, one browser can still be turned on, and stays on after.
        filter.browsers = false;
        assert!(!filter.allows("opera.exe", Kind::Browser));
        filter.toggle("opera.exe", Kind::Browser);
        assert!(filter.allows("opera.exe", Kind::Browser) && !filter.allows("chrome.exe", Kind::Browser));
        filter.browsers = true;
        assert!(filter.allows("opera.exe", Kind::Browser));
        filter.toggle("opera.exe", Kind::Browser);
        assert!(!filter.allows("opera.exe", Kind::Browser) && filter.allows("chrome.exe", Kind::Browser));
    }

    #[test]
    fn seen_players_keep_their_place_and_the_list_stays_short() {
        let (tx, _rx) = mpsc::channel();
        let shared: Arc<Mutex<MediaSnapshot>> = Arc::default();
        let mut worker = Worker::new(shared.clone(), PlayerFilter::default(), Box::new(|| {}), tx);
        let ids = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        worker.remember(&ids(&["Spotify.exe", "opera.exe"]));
        worker.remember(&ids(&["Discord.exe", "opera.exe"]));
        let seen = lock(&shared).seen.clone();
        assert_eq!(seen.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Spotify", "Opera", "Discord"]);
        assert_eq!(seen.iter().map(Player::note).collect::<Vec<_>>(), [None, Some("browser"), Some("not a music app")]);
        // Over the limit: what isn't there any more goes first.
        let many: Vec<String> = (0..MAX_SEEN - 1).map(|i| format!("app{i}.exe")).chain(["opera.exe".into()]).collect();
        worker.remember(&many);
        let seen = lock(&shared).seen.clone();
        assert_eq!(seen.len(), MAX_SEEN);
        assert_eq!(seen[0].id, "opera.exe");
    }

    /// Reads what plays on this PC. Run: cargo test --release -- --ignored --nocapture media
    #[test]
    #[ignore]
    fn media_snapshot() {
        let media = Media::start(PlayerFilter::default(), || {});
        std::thread::sleep(Duration::from_secs(3));
        let snapshot = media.snapshot();
        match &snapshot.track {
            Some(track) => println!(
                "title: {:?}\nartist: {:?}\nalbum: {:?}\napp: {} ({})\nplaying: {}\nposition: {:.1}s of {:.1}s (rate {})\ncontrols: play/pause {}, next {}, prev {}, seek {}, shuffle {}, repeat {}\nshuffle: {:?}, repeat: {:?}\nkey: {}",
                track.title,
                track.artist,
                track.album,
                track.app_name,
                track.app_id,
                track.playing,
                track.position_now() / 1000.0,
                track.duration_ms / 1000.0,
                track.rate,
                track.can_play_pause,
                track.can_next,
                track.can_prev,
                track.can_seek,
                track.can_shuffle,
                track.can_repeat,
                track.shuffle,
                track.repeat,
                track.key
            ),
            None => println!("nothing is playing (no session of a music app or browser)"),
        }
        println!("cover: {} bytes", snapshot.cover.as_ref().map_or(0, |cover| cover.bytes.len()));
        println!("sessions: {}", snapshot.session_count);
        for player in &snapshot.seen {
            println!("seen: {} ({}) {:?}", player.name, player.id, player.kind);
        }
        println!("error: {:?}", snapshot.error);
        std::thread::sleep(Duration::from_secs(2));
        if let Some(track) = media.snapshot().track {
            println!("2 s later: position {:.1}s, playing {}", track.position_now() / 1000.0, track.playing);
        }
    }
}
