//! The music-only equalizer and the volume boost: sends the shown player (or the apps picked) to
//! VB-CABLE, turns it down to a whisper there, and runs the pipeline. Also every app's volume, and
//! the list of apps that can be picked (`apps`).
//!
//! The decisions are in `controller` (a port of src/main/eq/music-eq.ts); the Windows side
//! (resources/media-native.cs and the routing and volume commands of media-bridge.cs) is in
//! `sessions`, `devices` and `routing`, and VB-CABLE's setup in `setup`. Everything runs on one
//! worker thread with its own COM apartment, which also owns the pipeline; the UI only compares
//! what it shows with what it sent last, sends changes over a channel, and reads a locked
//! snapshot.
//!
//! This changes the user's real volumes and routing. The worst outcome is a player left at 1% or
//! stuck on the cable, so every change is recorded in the settings (whispering, routed_apps)
//! until it has been undone, by this run or the next one.

mod apps;
mod controller;
mod devices;
mod routing;
mod sessions;
mod setup;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use crate::audio::pipeline::Pipeline;
use crate::model::{AudioApp, EqSettings, MusicEqStatus, PipelineRequest, Settings, Track};
use controller::{Backend, CableInfo, Controller, Records, RouteResult, Sound, WHISPER_CEILING};
use routing::Routing;
use sessions::Sessions;

/// VB-CABLE installed, removed or switched between 16 and 24 bit in Sound settings is noticed
/// within this long.
const CABLE_CHECK_MS: u64 = 10_000;
/// How often a routed process that quit is looked for.
const EXITED_CHECK_MS: u64 = 1000;
/// How often apps with leftovers (routes, volumes owed) are looked for among those with sound.
const PRESENCE_CHECK_MS: u64 = 2000;
/// The shown player's volume is read this often while it plays or the controller is busy with
/// it, else less often.
const VOLUME_BUSY_MS: u64 = 500;
const VOLUME_IDLE_MS: u64 = 1500;
/// A stale reading is replaced this soon, not sooner.
const VOLUME_SOON_MS: u64 = 100;
/// After a route or unroute, the player's sound shows up as a new session: read the sessions
/// often for this long.
const AFTER_ROUTE: Duration = Duration::from_millis(4000);
/// The picked apps' sound is read this often while one of them is on the cable, else less often.
const SOUNDS_BUSY_MS: u64 = 500;
const SOUNDS_IDLE_MS: u64 = 1500;
/// The list of apps is made again this often while it's on screen.
const LIST_MS: u64 = 1000;
/// An app counts as playing for this long after its sound was last above SILENCE: the meter is
/// only read once a second, and a quiet moment mustn't make it flicker.
const PLAYING_HOLD_MS: u64 = 2500;
const SILENCE: f32 = 2e-5;
/// The worker looks around at least this often.
const MAX_SLEEP_MS: u64 = 10_000;
/// Dropping MusicEq without shut_down still gives everything back, waiting at most this long.
const DROP_TIMEOUT: Duration = Duration::from_millis(1500);

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// When Windows started (Unix ms): VB-CABLE installed after that needs a restart to show up.
fn booted_at_unix_ms() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // SAFETY: GetTickCount64 has no preconditions.
    unix_ms().saturating_sub(unsafe { GetTickCount64() })
}

// --- the Windows side ------------------------------------------------------------------------------

/// Windows' audio as the controller's backend: sessions (volumes) and routing.
#[derive(Default)]
struct WinAudio {
    sessions: Sessions,
    routing: Routing,
}

impl WinAudio {
    fn cable(&mut self) -> CableInfo {
        let mut why = String::new();
        let id = devices::find_cable_input().unwrap_or_else(|error| {
            why = error;
            None
        });
        let routing = self.routing.available();
        if !routing && why.is_empty() {
            why = self.routing.last_error.clone().unwrap_or_default();
        }
        let bits = if id.is_some() { devices::cable_bits() } else { 0 };
        CableInfo { id, routing, bits, why }
    }

    /// The app's mixer level, from its session on the cable while this run routed it there.
    fn volume(&mut self, app: &str) -> Option<f32> {
        let routing = &self.routing;
        self.sessions.get(app, &|pid| routing.endpoint_of(pid)).map(|volume| volume.level)
    }
}

impl Backend for WinAudio {
    fn route(&mut self, app: &str, endpoint: &str) -> RouteResult {
        let n = self.routing.route(&mut self.sessions, app, endpoint);
        // Its sound now starts a new session on the cable: look for it often for a few seconds.
        self.sessions.refresh_soon(AFTER_ROUTE);
        let mut why = if n == 0 { self.routing.last_error.clone().unwrap_or_default() } else { String::new() };
        if n == 0 && why.is_empty() {
            why = "the player isn't playing through any output device yet".into();
        }
        RouteResult { app: app.to_string(), n, why, ..RouteResult::default() }
    }

    fn unroute(&mut self, app: &str) -> RouteResult {
        self.sessions.refresh_soon(AFTER_ROUTE);
        let (n, failed) = if app == "*" {
            self.routing.unroute_all(&mut self.sessions)
        } else {
            let (n, refused) = self.routing.unroute(&mut self.sessions, app);
            (n, if refused { vec![app.to_string()] } else { Vec::new() })
        };
        RouteResult { app: app.to_string(), n, failed, ..RouteResult::default() }
    }

    fn whisper(&mut self, app: &str, level: f32, cable: &str) -> usize {
        self.sessions.set_level_on(app, level, cable)
    }

    fn restore(&mut self, app: &str, level: f32, cable: &str) -> usize {
        self.sessions.restore(app, level, cable, WHISPER_CEILING)
    }

    fn sounding(&mut self, app: &str, cable: &str) -> bool {
        self.sessions.sounding_on(app, cable)
    }

    fn mute(&mut self, app: &str, muted: bool, cable: &str) {
        self.sessions.set_muted_on(app, muted, cable);
    }

    fn set_elsewhere(&mut self, app: &str, level: Option<f32>, muted: Option<bool>, cable: &str) -> usize {
        self.sessions.set_elsewhere(app, level, muted, cable)
    }
}

// --- the handle the UI holds -----------------------------------------------------------------------

/// What the UI shows, compared every frame with what was sent last.
#[derive(Clone, PartialEq)]
struct Input {
    app: Option<String>,
    name: Option<String>,
    playing: bool,
    eq: EqSettings,
    boosts: HashMap<String, f32>,
}

enum Msg {
    /// What's shown; the records come with the first one (they're in the settings).
    Input(Box<Input>, Option<Records>),
    SetVolume(String, f32),
    SetMuted(String, bool),
    InstallCable,
    InstallDone(Result<(), String>),
    /// The list of apps is on screen (or not any more).
    WantApps(bool),
    /// An app's friendly name, for the status line.
    Named(String, String),
    /// The pipeline's status changed.
    Wake,
    /// Answered with the records as they're left, None if the worker never had them.
    ShutDown(Sender<Option<Records>>),
}

#[derive(Default)]
struct Shared {
    status: MusicEqStatus,
    records: Records,
    /// Bumped whenever the records change; 0 until the worker has them.
    version: u64,
    /// The shown player's mixer level, as last read.
    volume: Option<(String, f32)>,
    /// The level shown while it's turned down on the cable (the make-up gain follows it).
    whisper: Option<(String, f32)>,
    apps: Arc<Vec<AudioApp>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct MusicEq {
    tx: Sender<Msg>,
    shared: Arc<Mutex<Shared>>,
    sent: Option<Input>,
    seen_version: u64,
    done: bool,
    apps_wanted: AtomicBool,
}

impl MusicEq {
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> MusicEq {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (tx, rx) = mpsc::channel();
        let worker_shared = shared.clone();
        let worker_tx = tx.clone();
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(repaint);
        let spawned = std::thread::Builder::new().name("music-eq".into()).spawn(move || {
            // SAFETY: called once at the start of a thread this module owns.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            Worker::new(worker_shared, repaint, worker_tx).run(rx);
        });
        if let Err(error) = spawned {
            lock(&shared).status.error = Some(format!("Couldn't start the music equalizer: {error}"));
        }
        MusicEq { tx, shared, sent: None, seen_version: 0, done: false, apps_wanted: AtomicBool::new(false) }
    }

    /// Called every frame with what's shown: cheap; does its work on its own thread. Returns
    /// true when it changed `settings` (whispering, routed apps...), which should then be saved.
    pub fn update(&mut self, track: Option<&Track>, settings: &mut Settings) -> bool {
        if self.done {
            return false;
        }
        let changed = match &self.sent {
            None => true,
            Some(sent) => {
                sent.app.as_deref() != track.map(|t| t.app_id.as_str())
                    || sent.playing != track.is_some_and(|t| t.playing)
                    || sent.name.as_deref() != track.map(|t| t.app_name.as_str())
                    || sent.eq != settings.eq
                    || sent.boosts != settings.boosts
            }
        };
        if changed {
            let input = Input {
                app: track.map(|t| t.app_id.clone()),
                name: track.map(|t| t.app_name.clone()),
                playing: track.is_some_and(|t| t.playing),
                eq: settings.eq.clone(),
                boosts: settings.boosts.clone(),
            };
            let records = self.sent.is_none().then(|| Records {
                whispering: settings.whispering.clone(),
                routed_apps: settings.routed_apps.clone(),
                cable_installed_at: settings.cable_installed_at,
                levels_before: settings.levels_before.clone(),
                levels_chosen: settings.levels_chosen.clone(),
            });
            let _ = self.tx.send(Msg::Input(Box::new(input.clone()), records));
            self.sent = Some(input);
        }
        let shared = lock(&self.shared);
        if shared.version == self.seen_version {
            return false;
        }
        self.seen_version = shared.version;
        copy_records(&shared.records, settings)
    }

    pub fn status(&self) -> MusicEqStatus {
        lock(&self.shared).status.clone()
    }

    /// The app's level in the Windows volume mixer (0..=1); None when it has no sound session.
    /// While the player is turned down on the cable, the level the user chose, not the whisper.
    pub fn volume(&self, app_id: &str) -> Option<f32> {
        let shared = lock(&self.shared);
        if let Some((app, level)) = &shared.whisper
            && app == app_id
        {
            return Some(*level);
        }
        shared.volume.as_ref().filter(|(app, _)| app == app_id).map(|(_, level)| *level)
    }

    pub fn set_volume(&self, app_id: &str, level: f32) {
        if !level.is_finite() || app_id.is_empty() {
            return;
        }
        let level = level.clamp(0.0, 1.0);
        {
            // Shown at once, so the slider doesn't jump back until the next reading.
            let mut shared = lock(&self.shared);
            match &mut shared.whisper {
                Some((app, shown)) if app == app_id => *shown = level,
                _ => {
                    if let Some((app, shown)) = &mut shared.volume
                        && app == app_id
                    {
                        *shown = level;
                    }
                }
            }
            change_app(&mut shared.apps, app_id, |app| app.volume = Some(level));
        }
        let _ = self.tx.send(Msg::SetVolume(app_id.to_string(), level));
    }

    /// Mutes or unmutes the app in the Windows mixer (the bridge's "mute" command).
    pub fn set_muted(&self, app_id: &str, muted: bool) {
        if app_id.is_empty() {
            return;
        }
        change_app(&mut lock(&self.shared).apps, app_id, |app| app.muted = muted);
        let _ = self.tx.send(Msg::SetMuted(app_id.to_string(), muted));
    }

    /// The apps that can be equalized: those with sound first, then other open ones. Empty until
    /// the first look after `want_apps(true)`.
    pub fn apps(&self) -> Arc<Vec<AudioApp>> {
        lock(&self.shared).apps.clone()
    }

    /// Whether the list of apps is on screen: only then is it kept up to date. Cheap; called
    /// every frame.
    pub fn want_apps(&self, wanted: bool) {
        if self.apps_wanted.swap(wanted, Ordering::Relaxed) != wanted {
            let _ = self.tx.send(Msg::WantApps(wanted));
        }
    }

    /// Downloads and runs VB-CABLE's setup.
    pub fn install_cable(&self) {
        let _ = self.tx.send(Msg::InstallCable);
    }

    /// Gives every player back its volume and its device. Called on quit; waits up to `timeout`.
    pub fn shut_down(&mut self, settings: &mut Settings, timeout: std::time::Duration) {
        if self.done {
            return;
        }
        self.done = true;
        let (reply_tx, reply_rx) = mpsc::channel();
        let records = match self.tx.send(Msg::ShutDown(reply_tx)) {
            Ok(()) => reply_rx.recv_timeout(timeout).ok().flatten(),
            Err(_) => None,
        };
        // Whatever couldn't be given back in time stays recorded for the next run.
        let shared = lock(&self.shared);
        match records {
            Some(records) => copy_records(&records, settings),
            None if shared.version > 0 => copy_records(&shared.records, settings),
            None => false,
        };
    }
}

impl Drop for MusicEq {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // Never leave a player on the cable or turned down, even without shut_down.
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(Msg::ShutDown(reply_tx)).is_ok() {
            let _ = reply_rx.recv_timeout(DROP_TIMEOUT);
        }
    }
}

/// Shown at once in the list, so a slider doesn't jump back until the next look.
fn change_app(apps: &mut Arc<Vec<AudioApp>>, id: &str, change: impl FnOnce(&mut AudioApp)) {
    if let Some(i) = apps.iter().position(|app| app.id == id) {
        change(&mut Arc::make_mut(apps)[i]);
    }
}

fn copy_records(records: &Records, settings: &mut Settings) -> bool {
    let changed = settings.whispering != records.whispering
        || settings.routed_apps != records.routed_apps
        || settings.cable_installed_at != records.cable_installed_at
        || settings.levels_before != records.levels_before
        || settings.levels_chosen != records.levels_chosen;
    settings.levels_before = records.levels_before.clone();
    settings.levels_chosen = records.levels_chosen.clone();
    settings.whispering = records.whispering.clone();
    settings.routed_apps = records.routed_apps.clone();
    settings.cable_installed_at = records.cable_installed_at;
    changed
}

// --- the worker thread -----------------------------------------------------------------------------

struct Worker {
    shared: Arc<Mutex<Shared>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Msg>,
    clock: Instant,
    controller: Controller<WinAudio>,
    pipeline: Pipeline,
    started: bool,
    input: Option<Input>,
    /// What the pipeline was last given, to give it the equalizer's changes too.
    pipeline_sent: Option<(PipelineRequest, EqSettings)>,
    next_cable: u64,
    next_exited: u64,
    next_presence: u64,
    next_volume: u64,
    volume_read_at: u64,
    volume: Option<(String, f32)>,
    /// Watched apps that had sound at the last look.
    present: HashSet<String>,
    next_sounds: u64,
    sounds_read_at: u64,
    /// Picked apps whose name was asked for.
    named: HashSet<String>,
    apps_wanted: bool,
    next_list: u64,
    /// When each app's sound was last above silence.
    heard_at: HashMap<String, u64>,
    lister: Sender<apps::Ask>,
    /// Apps given their chosen level again in this run.
    reapplied: HashSet<String>,
}

impl Worker {
    fn new(shared: Arc<Mutex<Shared>>, repaint: Arc<dyn Fn() + Send + Sync>, tx: Sender<Msg>) -> Worker {
        let pipeline_repaint = repaint.clone();
        let pipeline_tx = tx.clone();
        let pipeline = Pipeline::new(move || {
            pipeline_repaint();
            let _ = pipeline_tx.send(Msg::Wake);
        });
        let (list_shared, list_repaint, name_tx) = (shared.clone(), repaint.clone(), tx.clone());
        let lister = apps::start(
            move |apps| {
                lock(&list_shared).apps = apps;
                list_repaint();
            },
            move |app, name| {
                let _ = name_tx.send(Msg::Named(app, name));
            },
        );
        Worker {
            shared,
            repaint,
            tx,
            clock: Instant::now(),
            controller: Controller::new(WinAudio::default(), Records::default(), 0, booted_at_unix_ms()),
            pipeline,
            started: false,
            input: None,
            pipeline_sent: None,
            next_cable: 0,
            next_exited: 0,
            next_presence: 0,
            next_volume: 0,
            volume_read_at: 0,
            volume: None,
            present: HashSet::new(),
            next_sounds: 0,
            sounds_read_at: 0,
            named: HashSet::new(),
            apps_wanted: false,
            next_list: 0,
            heard_at: HashMap::new(),
            lister,
            reapplied: HashSet::new(),
        }
    }

    fn now(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let now = self.now();
            let wake = self.wake_at().unwrap_or(now + MAX_SLEEP_MS).min(now + MAX_SLEEP_MS);
            let first = match rx.recv_timeout(Duration::from_millis(wake.saturating_sub(now))) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                // The handle is gone without a shut down (it can't be: Drop sends one). Still
                // give everything back.
                Err(RecvTimeoutError::Disconnected) => {
                    self.shut_down();
                    return;
                }
            };
            // Handle everything waiting at once: a dragged volume slider sends many levels, and
            // only the last one per app matters.
            let mut batch: Vec<Msg> = first.into_iter().collect();
            batch.extend(rx.try_iter());
            let mut volumes: Vec<(String, f32)> = Vec::new();
            for msg in batch {
                match msg {
                    Msg::SetVolume(app, level) => {
                        volumes.retain(|(a, _)| *a != app);
                        volumes.push((app, level));
                    }
                    Msg::ShutDown(reply) => {
                        let records = self.shut_down();
                        let _ = reply.send(records);
                        return;
                    }
                    other => self.handle(other),
                }
            }
            for (app, level) in volumes {
                self.set_volume(&app, level);
            }
            if self.started {
                self.step();
            }
        }
    }

    fn handle(&mut self, msg: Msg) {
        let now = self.now();
        match msg {
            Msg::Input(input, records) => {
                if !self.started {
                    if let Some(records) = records {
                        self.begin(records);
                    }
                }
                let previous = self.input.replace(*input);
                let input = self.input.as_ref().expect("just set");
                if previous.as_ref().is_none_or(|p| p.eq != input.eq || p.boosts != input.boosts) {
                    let (eq, boosts) = (input.eq.clone(), input.boosts.clone());
                    // Picked apps are process names: only that process is theirs.
                    self.controller.backend.sessions.by_exe(&eq.apps);
                    self.next_sounds = now;
                    self.controller.set_eq(&eq, &boosts, now);
                }
                let (app, name, playing) = (input.app.clone(), input.name.clone(), input.playing);
                if previous.as_ref().is_none_or(|p| p.app != app || p.name != name || p.playing != playing) {
                    if previous.as_ref().is_none_or(|p| p.app != app) {
                        self.next_volume = now;
                    }
                    self.controller.set_session(app.as_deref(), name.as_deref(), playing, now);
                }
            }
            Msg::SetMuted(app, muted) => {
                self.controller.note_muted(&app, muted);
                self.note_level_before(&app);
                self.controller.records_mut().levels_chosen.entry(app.clone()).or_default().1 = Some(muted);
                self.controller.backend.sessions.set_muted(&app, muted);
                self.next_list = now;
            }
            Msg::WantApps(wanted) => {
                self.apps_wanted = wanted;
                self.next_list = now;
            }
            Msg::Named(app, name) => {
                if self.started {
                    self.controller.set_name(&app, &name, now);
                }
            }
            Msg::InstallCable => {
                if self.started && !self.controller.installing() {
                    self.controller.install_started(now);
                    let tx = self.tx.clone();
                    let spawned = std::thread::Builder::new().name("vb-cable-setup".into()).spawn(move || {
                        let _ = tx.send(Msg::InstallDone(setup::install()));
                    });
                    if let Err(error) = spawned {
                        self.controller.install_done(Err(format!("Couldn't start VB-CABLE's setup: {error}")), 0, now);
                    }
                }
            }
            Msg::InstallDone(result) => {
                self.controller.install_done(result, unix_ms(), now);
                // Look for the cable now, not in 10 seconds.
                self.next_cable = now;
            }
            Msg::Wake | Msg::SetVolume(..) | Msg::ShutDown(_) => {}
        }
    }

    /// The records are in: whatever an earlier run left is undone from here on.
    fn begin(&mut self, records: Records) {
        let now = self.now();
        self.controller = Controller::new(WinAudio::default(), records, now, booted_at_unix_ms());
        let cable = self.controller.backend.cable();
        self.next_cable = now + CABLE_CHECK_MS;
        self.controller.start(cable, now);
        self.started = true;
        // The worker owns the records from now on.
        lock(&self.shared).version = 1;
        self.publish(true);
    }

    fn set_volume(&mut self, app: &str, level: f32) {
        let now = self.now();
        if self.started {
            self.controller.records_mut().levels_chosen.entry(app.to_string()).or_default().0 = Some(level);
        }
        // One turned down on the cable keeps its whisper: the make-up gain follows instead.
        if self.started && self.controller.set_whisper_level(app, level, now) {
            self.step();
            return;
        }
        self.note_level_before(app);
        // Every session it has, read fresh: moving it to the cable starts a new one.
        self.controller.backend.sessions.set_level(app, level, true);
        self.next_volume = now;
        self.next_sounds = now;
        self.next_list = now;
    }

    /// Notes the app's own level and mute before the overlay first changes them, to give back
    /// when it closes. Kept from an earlier run that couldn't give it back.
    fn note_level_before(&mut self, app: &str) {
        if !self.started || self.controller.records().levels_before.contains_key(app) {
            return;
        }
        if let Some(volume) = self.controller.backend.sessions.get(app, &|_| None) {
            self.controller.records_mut().levels_before.insert(app.to_string(), (volume.level, volume.muted));
        }
    }

    /// Apps with a level picked in the overlay get it again once they're there.
    fn reapply_levels(&mut self) {
        let waiting: Vec<(String, (Option<f32>, Option<bool>))> =
            self.controller.records().levels_chosen.iter().filter(|(app, _)| !self.reapplied.contains(*app)).map(|(app, chosen)| (app.clone(), *chosen)).collect();
        for (app, (level, muted)) in waiting {
            if !self.controller.backend.sessions.has_sessions(&app) {
                continue;
            }
            self.reapplied.insert(app.clone());
            if let Some(level) = level {
                self.set_volume(&app, level);
            }
            if let Some(muted) = muted {
                self.note_level_before(&app);
                self.controller.backend.sessions.set_muted(&app, muted);
            }
        }
    }

    /// Closing: every app the overlay changed gets its own level and mute back.
    fn give_levels_back(&mut self) {
        let before = self.controller.records().levels_before.clone();
        for (app, (level, muted)) in before {
            let set = self.controller.backend.sessions.set_level(&app, level, true);
            self.controller.backend.sessions.set_muted(&app, muted);
            if set > 0 {
                crate::log::log("music-eq", &format!("gave {app} its own volume back ({}%) on quit", (level * 100.0).round()));
                self.controller.records_mut().levels_before.remove(&app);
            }
        }
    }

    fn wake_at(&self) -> Option<u64> {
        if !self.started {
            return None;
        }
        let mut wake = self.next_cable.min(self.next_exited).min(self.next_presence);
        if self.controller.shown_app().is_some() {
            wake = wake.min(self.next_volume);
            if self.controller.wants_volume() {
                wake = wake.min(self.volume_read_at + VOLUME_SOON_MS);
            }
        }
        if !self.controller.picked_apps().is_empty() {
            wake = wake.min(self.next_sounds);
            if self.controller.wants_sounds() {
                wake = wake.min(self.sounds_read_at + VOLUME_SOON_MS);
            }
        }
        if self.apps_wanted {
            wake = wake.min(self.next_list);
        }
        Some(self.controller.wake_at().map_or(wake, |at| at.min(wake)))
    }

    /// Looks around (cable, quit processes, apps with sound, the volume, the pipeline), lets the
    /// controller decide, and passes on what it asks of the pipeline.
    fn step(&mut self) {
        let mut now = self.now();
        if now >= self.next_cable {
            let cable = self.controller.backend.cable();
            self.controller.set_cable(cable, now);
            self.next_cable = now + CABLE_CHECK_MS;
        }
        if now >= self.next_exited {
            let exited = self.controller.backend.routing.take_exited();
            if !exited.is_empty() {
                // What's left of them is read again, without the processes that quit.
                self.controller.backend.sessions.refresh_soon(AFTER_ROUTE);
            }
            for app in exited {
                self.controller.app_exited(&app, now);
            }
            self.next_exited = now + EXITED_CHECK_MS;
        }
        if now >= self.next_presence {
            let watched = self.controller.watched_apps();
            let present: HashSet<String> =
                watched.into_iter().filter(|app| self.controller.backend.sessions.has_sessions(app)).collect();
            let appeared: Vec<String> = present.difference(&self.present).cloned().collect();
            self.present = present;
            if !appeared.is_empty() {
                self.controller.apps_seen(&appeared, now);
            }
            self.reapply_levels();
            self.next_presence = now + PRESENCE_CHECK_MS;
        }
        now = self.now();
        if let Some(app) = self.controller.shown_app().map(str::to_string) {
            let soon = self.controller.wants_volume() && now >= self.volume_read_at + VOLUME_SOON_MS;
            if now >= self.next_volume || soon {
                let volume = self.controller.backend.volume(&app);
                self.controller.set_volume_reading(&app, volume, now);
                self.volume = volume.map(|level| (app.clone(), level));
                self.volume_read_at = now;
                self.next_volume = now + if self.controller.busy() { VOLUME_BUSY_MS } else { VOLUME_IDLE_MS };
            }
        } else {
            self.volume = None;
        }
        now = self.now();
        self.read_sounds(now);
        if self.apps_wanted && now >= self.next_list {
            self.list_apps(now);
        }
        let status = self.pipeline.status();
        self.controller.observe_pipeline(status.running, status.error.as_deref(), status.loud, now);
        self.controller.timer(now);
        self.drive_pipeline();
        self.publish(false);
    }

    /// The picked apps' sound, for the controller. Their names are asked for once they're seen.
    fn read_sounds(&mut self, now: u64) {
        let picked = self.controller.picked_apps();
        if picked.is_empty() {
            return;
        }
        let soon = self.controller.wants_sounds() && now >= self.sounds_read_at + VOLUME_SOON_MS;
        if now < self.next_sounds && !soon {
            return;
        }
        let cable = self.controller.cable_id().unwrap_or_default().to_string();
        let sessions = &mut self.controller.backend.sessions;
        sessions.refresh_if_older(Duration::from_millis(SOUNDS_BUSY_MS * 2));
        let sounds: Vec<(String, Sound)> = picked.iter().map(|app| (app.clone(), sessions.sound_of(app, &cable))).collect();
        for app in &picked {
            if !self.named.contains(app)
                && !self.controller.has_name(app)
                && let Some((path, pid)) = self.controller.backend.sessions.path_of(app)
            {
                self.named.insert(app.clone());
                let _ = self.lister.send(apps::Ask::Name(app.clone(), path, pid));
            }
        }
        self.controller.set_sounds(&sounds, now);
        self.sounds_read_at = now;
        self.next_sounds = now + if self.controller.busy() { SOUNDS_BUSY_MS } else { SOUNDS_IDLE_MS };
    }

    /// What the mixer has, for the list of apps (made on its own thread, with the open ones).
    fn list_apps(&mut self, now: u64) {
        self.next_list = now + LIST_MS;
        let cable = self.controller.cable_id().unwrap_or_default().to_string();
        let sessions = &mut self.controller.backend.sessions;
        sessions.refresh_if_older(Duration::from_millis(LIST_MS - 100));
        let mixer = sessions.apps(&cable);
        let ids: Vec<String> = mixer.iter().map(|app| app.id.clone()).collect();
        sessions.by_exe(&ids);
        let mut heard = Vec::new();
        for app in mixer {
            if app.sound.playing && app.peak > SILENCE {
                self.heard_at.insert(app.id.clone(), now);
            }
            let playing = self.heard_at.get(&app.id).is_some_and(|at| now.saturating_sub(*at) < PLAYING_HOLD_MS);
            heard.push(apps::Heard {
                volume: self.controller.whisper_level(&app.id).or(app.sound.level).or(app.sound.cable),
                muted: self.controller.muted(&app.id).or(app.sound.muted).or(app.sound.cable_muted).unwrap_or(false),
                equalized: self.controller.equalizing(&app.id),
                playing,
                id: app.id,
                path: app.path,
                pid: app.pid,
            });
        }
        self.heard_at.retain(|_, at| now.saturating_sub(*at) < PLAYING_HOLD_MS);
        let _ = self.lister.send(apps::Ask::List(heard));
    }

    fn drive_pipeline(&mut self) {
        // A few rounds: a decision waiting for the make-up gain to go off goes ahead once the
        // pipeline has the request, and may ask for another.
        for _ in 0..4 {
            let changed = self.controller.take_request();
            let Some(request) = changed.or_else(|| self.controller.request()) else { return };
            let eq = self.input.as_ref().map(|input| input.eq.clone()).unwrap_or_default();
            if self.pipeline_sent.as_ref().is_none_or(|(r, e)| *r != request || *e != eq) {
                self.pipeline.set(&request, &eq);
                self.pipeline_sent = Some((request, eq));
            }
            if changed.is_none() {
                return;
            }
            let now = self.now();
            self.controller.timer(now);
        }
    }

    fn publish(&mut self, force: bool) {
        let status_changed = self.controller.take_status_changed();
        let records_changed = self.controller.take_records_changed();
        let shown = self.controller.shown_app().map(str::to_string);
        let whisper = shown.as_ref().and_then(|app| self.controller.whisper_level(app).map(|level| (app.clone(), level)));
        let volume = self.volume.clone().filter(|(app, _)| Some(app) == shown.as_ref());
        let repaint = {
            let mut shared = lock(&self.shared);
            let visible = status_changed || shared.volume != volume || shared.whisper != whisper || force;
            if status_changed || force {
                shared.status = self.controller.status().clone();
            }
            if records_changed || force {
                shared.records = self.controller.records().clone();
                shared.version += 1;
            }
            shared.volume = volume;
            shared.whisper = whisper;
            visible || records_changed
        };
        if repaint {
            (self.repaint)();
        }
    }

    /// Quitting: everything given back, then the records as they are left. None when the
    /// records never came (nothing was done, and the settings keep theirs).
    fn shut_down(&mut self) -> Option<Records> {
        if !self.started {
            return None;
        }
        let now = self.now();
        // No make-up gain from here on: an app given its volume back on the cable while its sound
        // is still on its way there can't come out many times too loud.
        if let Some(request) = self.controller.request().filter(|request| request.run) {
            let eq = self.input.as_ref().map(|input| input.eq.clone()).unwrap_or_default();
            self.pipeline.set(&PipelineRequest { makeup: 1.0, ceiling: 1.0, ..request }, &eq);
        }
        self.controller.shut_down(now);
        self.give_levels_back();
        // Then the pipeline stops, as the controller asked.
        self.drive_pipeline();
        self.publish(false);
        Some(self.controller.records().clone())
    }
}

// --- live checks -----------------------------------------------------------------------------------

#[cfg(test)]
mod live {
    //! Read-only looks at this PC's audio. Nothing here changes a volume or a route.
    //! Run: ./cargo.sh test --release -- --ignored --nocapture music_eq

    use super::*;

    fn com() {
        // SAFETY: the test thread gets a multithreaded apartment.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    }

    #[test]
    #[ignore]
    fn music_eq_live_sessions() {
        com();
        let mut audio = WinAudio::default();
        let outputs = devices::outputs();
        println!("output devices:");
        for (id, name) in &outputs {
            println!("  {name} ({id})");
        }
        let name_of = |id: &str| outputs.iter().find(|(i, _)| i.eq_ignore_ascii_case(id)).map_or(id.to_string(), |(_, n)| n.clone());
        println!("audio sessions:");
        let list = audio.sessions.describe();
        if list.is_empty() {
            println!("  (no app is using audio)");
        }
        for s in &list {
            let sent = audio.routing.device_of(s.pid).map(|id| format!(", sent to {}", name_of(&id))).unwrap_or_default();
            println!(
                "  {}.exe (pid {}) {} on {}: volume {}{}{}",
                s.process,
                s.pid,
                if s.active { "active" } else { "idle" },
                name_of(&s.device_id),
                s.level.map_or("?".into(), |l| format!("{:.0}%", l * 100.0)),
                if s.muted == Some(true) { ", muted" } else { "" },
                sent
            );
        }
        for app in ["Spotify.exe", "Chrome", "opera.exe", "MSEdge"] {
            match audio.sessions.get(app, &|_| None) {
                Some(v) => println!("{app}: {:.0}%{} (processes: {})", v.level * 100.0, if v.muted { ", muted" } else { "" }, v.processes.join(",")),
                None => println!("{app}: no audio session"),
            }
        }
        if let Some(error) = &audio.sessions.last_error {
            println!("sessions error: {error}");
        }
    }

    #[test]
    #[ignore]
    fn music_eq_live_cable_and_routing() {
        com();
        let mut audio = WinAudio::default();
        let cable = audio.cable();
        println!("CABLE Input: {:?}", cable.id);
        println!("CABLE Output: {:?}", devices::find_cable_output());
        println!("cable bit depth: {}", cable.bits);
        println!(
            "routing: {} (interface: {}){}",
            cable.routing,
            if audio.routing.variant().is_empty() { "none" } else { audio.routing.variant() },
            if cable.why.is_empty() { String::new() } else { format!(", why: {}", cable.why) }
        );
        println!("Windows started {} s ago", (unix_ms() - booted_at_unix_ms()) / 1000);
    }

    /// Changes a route for a moment: sends Opera to the cable, then back, and prints where each
    /// of its processes is sent before and after. Only run with Opera paused.
    #[test]
    #[ignore]
    fn music_eq_live_route_and_back() {
        com();
        let mut audio = WinAudio::default();
        let cable = audio.cable().id.expect("no cable");
        let app = "opera.exe";
        let where_ = |audio: &mut WinAudio| {
            let pids = sessions::all_process_ids(app, false);
            let on: Vec<String> = pids.iter().filter_map(|&pid| audio.routing.device_of(pid).map(|d| format!("{pid}->{}", &d[..d.len().min(20)]))).collect();
            format!("{} processes, {} not on the default: {on:?}", pids.len(), on.len())
        };
        println!("before: {}", where_(&mut audio));
        let routed = Backend::route(&mut audio, app, &cable);
        println!("route: n={} why={:?}", routed.n, routed.why);
        println!("routed: {}", where_(&mut audio));
        let star = Backend::unroute(&mut audio, "*");
        println!("refused: {:?}", star.failed);
        println!("unroute *: n={}", star.n);
        println!("after *: {}", where_(&mut audio));
        let by_name = Backend::unroute(&mut audio, app);
        println!("unroute by name: n={}", by_name.n);
        println!("after by name: {}", where_(&mut audio));
    }

    /// Read-only: where each Opera process is sent now, and its volume on each device.
    #[test]
    #[ignore]
    fn music_eq_live_state() {
        com();
        let mut audio = WinAudio::default();
        println!("state cable: {:?}", audio.cable().id);
        for pid in sessions::all_process_ids("opera.exe", false) {
            if let Some(device) = audio.routing.device_of(pid) {
                println!("state route: {pid} -> {device}");
            }
        }
        for s in audio.sessions.describe().into_iter().filter(|s| s.process.to_ascii_lowercase().contains("opera")) {
            println!("state session: pid {} on {} active {} level {:?} muted {:?}", s.pid, s.device_id, s.active, s.level, s.muted);
        }
    }

    /// The real worker, told that Opera is playing: it goes on the cable, then the app quits.
    /// Nothing of Opera may be left there.
    #[test]
    #[ignore]
    fn music_eq_live_quit_while_playing() {
        com();
        let app = "opera.exe";
        let on_cable = || {
            let mut audio = WinAudio::default();
            sessions::all_process_ids(app, false).into_iter().filter(|&pid| audio.routing.device_of(pid).is_some()).count()
        };
        let mut settings = Settings::default();
        settings.eq.enabled = true;
        settings.eq.target = crate::model::EqTarget::Music;
        let track = Track {
            app_id: app.into(),
            app_name: "Opera".into(),
            title: "t".into(),
            artist: String::new(),
            album: String::new(),
            playing: true,
            position_ms: 0.0,
            position_at: std::time::Instant::now(),
            duration_ms: 0.0,
            rate: 1.0,
            can_play_pause: true,
            can_next: false,
            can_prev: false,
            can_seek: false,
            can_shuffle: false,
            can_repeat: false,
            shuffle: None,
            repeat: None,
            key: "t".into(),
        };
        let mut eq = MusicEq::start(|| {});
        for _ in 0..80 {
            eq.update(Some(&track), &mut settings);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("live playing: {} on the cable, records {:?}", on_cable(), settings.routed_apps);
        eq.shut_down(&mut settings, std::time::Duration::from_secs(3));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let left = on_cable();
        println!("live after quit: {left} on the cable, records {:?}, whispering {:?}", settings.routed_apps, settings.whispering);
        assert_eq!(left, 0);
        assert!(settings.routed_apps.is_empty());
    }
}
