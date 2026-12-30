//! The decisions of the music-only equalizer and the volume boost, ported from
//! src/main/eq/music-eq.ts (MusicEqController). No Windows calls here: they go through the
//! `Backend` trait, and time is a number of milliseconds handed in by the caller, so the whole
//! state machine runs in tests with a fake backend and a fake clock.
//!
//! While the shown player plays, its sound is sent to VB-CABLE; the pipeline captures the cable,
//! equalizes and/or boosts it and plays it on the normal output. Order matters: the pipeline
//! starts first, then the player is routed, so the music never goes silent. Stopping goes the
//! other way round.
//!
//! Sharing the whole screen on Discord records every program's own sound, wherever it plays: the
//! player (into the cable) and the overlay (its equalized copy, a moment later). So the player's
//! session on the cable is also turned down to a whisper in the Windows mixer and the pipeline
//! turns it back up (the make-up gain). Only the session on the cable is turned down: the
//! player's volume on the speakers is never touched, so a quit or crash before it's given back
//! can't leave it silent there. A player turned down stays in `Records::whispering` (saved) until
//! its volume has been given back, whichever player is shown.
//!
//! `EqTarget::Apps` does the same for every picked app that makes sound, all at once. There is one
//! cable, so one pipeline: one curve, one make-up gain and one boost for all of them. What keeps
//! them apart is how far each is turned down: the loudest one (its level times its own boost) to
//! the whisper as above, the others further, in proportion. Turned back up together, each comes
//! out at its own level with its own boost. The make-up gain is up only while every app on the
//! cable is turned down; one that joins is turned down as soon as its sound shows up there, so the
//! others play on. In that mode only picked apps go on the cable: the boost of a shown player that
//! wasn't picked waits, because on the cable it would be equalized too.

use std::collections::{HashMap, HashSet, VecDeque};

use super::sessions::{equalizable, is_exe_id, match_processes, stem};
use crate::model::{EqSettings, EqTarget, MusicEqStatus, PipelineRequest};

/// Keep the music on the cable through short pauses, so resuming doesn't switch devices.
pub const PAUSE_GRACE_MS: u64 = 20_000;
/// After a failed route, wait this long before trying again.
pub const RETRY_MS: u64 = 4000;
/// Let the last sound drain through the pipeline before it stops.
pub const STOP_DELAY_MS: u64 = 700;
/// A route or unroute never answered stops blocking after this.
pub const ANSWER_TIMEOUT_MS: u64 = 5000;

/// The volume a player on the cable is turned down to: 1% (-40 dB) when the cable carries 24-bit
/// sound; 5% (-26 dB) on a 16-bit cable, where 1% would leave too few bits and the make-up gain
/// would bring up a hiss.
pub const QUIET_LEVEL: f32 = 0.01;
pub const QUIET_LEVEL_16_BIT: f32 = 0.05;
/// Windows has really turned the player down once it reports at most this many times the level.
pub const CONFIRMED_RATIO: f32 = 1.3;
/// The pipeline clips what comes off the cable at this many times the whisper while it turns it
/// back up: if something turns the player up in the Windows mixer meanwhile, it can't blast out
/// 100 times too loud before the controller notices. Songs never reach it.
pub const CEILING_RATIO: f32 = 1.5;
/// After turning a player down, wait this long before turning it back up: what's already on its
/// way through the cable still has the old volume.
pub const SETTLE_MS: u64 = 250;
/// After the pipeline found the cable louder than the whisper, wait longer before trying again.
pub const SETTLE_AFTER_LOUD_MS: u64 = 1000;
/// A player just sent to the cable gets a new audio session there a moment later, with the
/// volume Windows remembers for it on that device. Turn it down once that has happened.
pub const ROUTE_SETTLE_MS: u64 = 800;
/// A player still not turned down after this long: send the volume again.
pub const RESEND_MS: u64 = 1000;
/// The pipeline found the cable loud this many times in a row while Windows said the player was
/// down (its sound comes from somewhere the volume can't reach): leave its volume alone.
pub const LOUD_STRIKES_MAX: u32 = 3;
/// Loud reports further apart than this don't count as in a row.
pub const LOUD_STRIKES_FORGOTTEN_MS: u64 = 30_000;
/// The make-up gain counts as off at or below this.
pub const MAKEUP_OFF: f32 = 1.01;
/// Don't repeat a volume fix for the same player more often than this.
pub const VOLUME_RETRY_MS: u64 = 2000;
/// A level at or below this was left by the whisper, not chosen by the user (the 16-bit whisper
/// with the confirmation margin). Restoring uses the same figure.
pub const WHISPER_CEILING: f32 = QUIET_LEVEL_16_BIT * CONFIRMED_RATIO;
/// A player turned down and not given back yet (the overlay quit or crashed first, or the player
/// wasn't running): try again after this long, twice as long each time up to the maximum.
pub const GIVE_BACK_RETRY_MS: u64 = 5000;
pub const GIVE_BACK_RETRY_MAX_MS: u64 = 5 * 60_000;
/// A slow tick while routing is involved, for the pause grace and the retries.
pub const TICK_MS: u64 = 1000;

/// A picked app that joins the ones on the cable: its new session there is looked for this often,
/// to turn it down before it's heard, for at most JOIN_MS.
pub const JOIN_POLL_MS: u64 = 25;
pub const JOIN_MS: u64 = 3000;
/// An app that left while others stay on the cable: how often to look whether its sound is gone
/// from there, so its volume there can go back up without the make-up gain reaching it.
pub const LEFT_POLL_MS: u64 = 50;
/// A picked app that can't be turned down in this time: nobody is, rather than keeping the others
/// at a whisper while they wait for it.
pub const GIVE_UP_MS: u64 = 2500;
/// A picked app is written down as routed this long before it is, so that the settings file knows
/// about it should the overlay crash right after.
pub const RECORD_FIRST_MS: u64 = 100;
/// After an app left the cable, its changed level or mute is tried this often for BACK_FOR_MS; its
/// sound takes a moment to show up on the normal output again. Later it's done when it's seen.
const BACK_EVERY_MS: u64 = 500;
const BACK_FOR_MS: u64 = 5000;

/// VB-CABLE as last checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CableInfo {
    /// CABLE Input's endpoint id, None when it isn't there.
    pub id: Option<String>,
    /// Windows lets the overlay choose another app's output device.
    pub routing: bool,
    /// Bits per sample the cable carries (the smaller of its two sides), 0 when unknown.
    pub bits: u32,
    /// Why routing isn't available, if it isn't.
    pub why: String,
}

/// The answer to a route, unroute or restore: `n` is how many processes (route, unroute) or
/// audio sessions (restore) it found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteResult {
    pub app: String,
    pub n: usize,
    pub why: String,
    /// An unroute done because the routed process quit.
    pub exited: bool,
    /// Apps an unroute couldn't send back (Windows refused): tried again later.
    pub failed: Vec<String>,
}

/// A picked app's sound, as the mixer has it now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    /// It has an active session on any device.
    pub playing: bool,
    /// Its level and mute on the normal outputs (never whispered there); None: no session there.
    pub level: Option<f32>,
    pub muted: Option<bool>,
    /// Its level (the loudest session's) and mute on the cable; None: no session there.
    pub cable: Option<f32>,
    pub cable_muted: Option<bool>,
}

/// What the controller asks of Windows. The real one is synchronous; its answers are still
/// handled after the decision that asked for them, as the TypeScript did with the bridge's.
pub trait Backend {
    /// Sends the app's sound to the endpoint. Other apps stay where they are.
    fn route(&mut self, app: &str, endpoint: &str) -> RouteResult;
    /// Sends the app back to the default device; "*" is everything routed in this run.
    fn unroute(&mut self, app: &str) -> RouteResult;
    /// Sets the app's volume only in its sessions on `cable` (the whisper). How many it set.
    fn whisper(&mut self, app: &str, level: f32, cable: &str) -> usize;
    /// Gives a player its volume back: its sessions on `cable`, and any elsewhere still at a
    /// whisper. How many sessions the app has (0: not running or no sound yet).
    fn restore(&mut self, app: &str, level: f32, cable: &str) -> usize;
    /// Whether the app plays on `cable` right now.
    fn sounding(&mut self, app: &str, cable: &str) -> bool;
    /// Mutes or unmutes the app in its sessions on `cable` only.
    fn mute(&mut self, app: &str, muted: bool, cable: &str);
    /// Sets the app's level and mute (None: left alone) everywhere but on `cable`. How many
    /// sessions it set.
    fn set_elsewhere(&mut self, app: &str, level: Option<f32>, muted: Option<bool>, cable: &str) -> usize;
}

/// Settings kept until done, so a crash can't leave a player quiet or on the cable for good.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Records {
    /// Players turned down on the cable, with the volume to give back.
    pub whispering: HashMap<String, f32>,
    /// Apps this or an earlier run routed and hasn't undone yet.
    pub routed_apps: Vec<String>,
    /// When VB-CABLE's setup was run (Unix ms).
    pub cable_installed_at: Option<u64>,
    /// Each app's level and mute before the overlay changed them, to give back when it closes.
    pub levels_before: HashMap<String, (f32, bool)>,
    /// The level and mute picked in the overlay, to set again when it opens.
    pub levels_chosen: HashMap<String, (Option<f32>, Option<bool>)>,
}

#[derive(Clone, Debug, PartialEq)]
enum Event {
    Routed(RouteResult),
    Unrouted(RouteResult),
    Restored(RouteResult),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PendingKind {
    Route,
    Unroute,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    kind: PendingKind,
    at: u64,
}

/// An app on the cable, turned down to `quiet` in the Windows mixer, and the volume the user
/// chose for it (`level`). `confirmed` once Windows reports it turned down: only then does the
/// pipeline turn it back up (the make-up gain), so it can never come out loud.
#[derive(Clone, Debug, PartialEq)]
struct Whisper {
    level: f32,
    /// What the loudest app is turned down to (QUIET_LEVEL...), and this one: the same or less.
    base: f32,
    quiet: f32,
    confirmed: bool,
    at: u64,
    settle: u64,
    /// Not confirmed since (`at` starts over with every attempt, this doesn't).
    since: u64,
}

/// An app this run sent to the cable and Windows confirmed.
#[derive(Clone, Debug)]
struct Routed {
    app: String,
    at: u64,
    /// Picked by the user (`EqTarget::Apps`), not the shown player.
    picked: bool,
    whisper: Option<Whisper>,
    /// Joined while the make-up gain was up: until when its new session is looked for often.
    joining: Option<u64>,
    polled_at: u64,
    /// Picked, but nothing of it is on the cable (it closed its sound, or ignores the route): the
    /// others don't wait for it.
    absent: bool,
    /// Picked: its level and mute as the user has them, and whether they changed since it went on
    /// the cable (then its sessions elsewhere get them when it goes back).
    level: Option<f32>,
    level_changed: bool,
    muted: Option<bool>,
    mute_changed: bool,
    /// The mute was carried over to the cable.
    mute_set: bool,
    /// Picked: its volume on the cable was set to its level elsewhere (before it's turned down,
    /// it mustn't play at whatever Windows remembers for it there).
    matched: bool,
}

/// A whispering app whose volume goes back once no make-up gain can reach it.
#[derive(Clone, Debug, PartialEq)]
struct Restoring {
    app: String,
    level: f32,
    at: u64,
}

/// A level or mute the user changed while the app was on the cable, for its other sessions.
#[derive(Clone, Debug, Default)]
struct Back {
    level: Option<f32>,
    muted: Option<bool>,
    since: u64,
    next: u64,
}

/// An app about to be routed, written down in the records first. `new`: it wasn't there before.
#[derive(Clone, Copy, Debug)]
struct Intent {
    at: u64,
    new: bool,
}

#[derive(Clone, Copy, Debug)]
struct Due {
    at: u64,
    wait: u64,
}

/// What should be on the cable now.
#[derive(Clone, Debug, Default)]
struct Plan {
    wanted: Vec<String>,
    equalize: bool,
    /// The boost while the apps aren't turned down.
    boost: f32,
}

/// What the pipeline should do with what's on the cable.
struct Mix {
    up: bool,
    makeup: f32,
    ceiling: f32,
    boost: f32,
}

/// Whether two ids mean the same app: a media session's id ("Spotify.exe", "Opera.Browser.Stable")
/// and a process name ("opera.exe"), either way round.
fn same_app(a: &str, b: &str) -> bool {
    let belongs = |id: &str, exe: &str| is_exe_id(exe) && !is_exe_id(id) && !match_processes(id, &[stem(exe).to_string()]).is_empty();
    a == b || belongs(a, b) || belongs(b, a)
}

/// Whether Windows' volume is down to the whisper. The second part is for the smallest ones.
fn is_down(volume: f32, quiet: f32) -> bool {
    volume <= quiet * CONFIRMED_RATIO || (volume - quiet).abs() < 1e-4
}

/// "discord.exe" -> "Discord", until its real name is known.
pub fn exe_name(app: &str) -> String {
    let mut chars = stem(app).chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn log(message: &str) {
    crate::log::log("music-eq", message);
}

fn percent(level: f32) -> String {
    let value = level * 100.0;
    if (value - value.round()).abs() < 1e-3 { format!("{}", value.round()) } else { format!("{value:.1}") }
}

pub struct Controller<B: Backend> {
    pub backend: B,
    records: Records,
    records_changed: bool,
    now: u64,
    /// Wall clock of Windows' start (Unix ms), for "restart pending".
    booted_at_unix_ms: u64,

    // What's shown, as the UI and the volume polling report it.
    app: Option<String>,
    playing: bool,
    /// The last readings of the shown player and the picked apps on the cable; none: out of date.
    volumes: HashMap<String, f32>,
    /// The picked apps' sound as last read.
    sounds: HashMap<String, Sound>,
    names: HashMap<String, String>,
    eq: EqSettings,
    boosts: HashMap<String, f32>,

    cable: CableInfo,
    pipeline_wanted: bool,
    pipeline_running: bool,
    pipeline_error: Option<String>,
    /// What this run has on the cable, in the order it went there.
    routed: Vec<Routed>,
    intents: HashMap<String, Intent>,
    pending: Option<Pending>,
    /// Why an app couldn't be routed, and when to try again.
    route_errors: HashMap<String, String>,
    retry_at: HashMap<String, u64>,
    /// Apps Windows refused to send back: when to try again.
    undo_at: HashMap<String, Due>,
    pipeline_retry_at: u64,
    /// The last request for the pipeline, to send changes only; `request_changed` until taken.
    request: Option<PipelineRequest>,
    request_changed: bool,
    /// When each player was last seen playing: the pause grace is per player.
    played_at: HashMap<String, u64>,
    /// The make-up gain is up (asked for): every app on the cable is turned down.
    up: bool,
    loud_strikes: u32,
    last_loud_at: Option<u64>,
    /// Apps whose volume is left alone (see LOUD_STRIKES_MAX): the shown player until it's routed
    /// again, picked ones for the rest of this run. With one of them on the cable nobody is turned
    /// down, as the make-up gain would reach it too.
    no_whisper: HashSet<String>,
    /// When to look again (see settle_soon).
    settles: Vec<u64>,
    restoring: Vec<Restoring>,
    owed_back: HashMap<String, Back>,
    /// The make-up gain the pipeline applies now.
    applied_makeup: f32,
    volume_fixed_at: HashMap<String, u64>,
    /// Players whose volume is due back: when to try next, and the wait.
    give_back_at: HashMap<String, Due>,
    /// Each player's last volume that wasn't a whisper, should its level on the cable be one.
    heard: HashMap<String, f32>,
    installing: bool,
    install_error: Option<String>,
    stop_at: Option<u64>,
    tick: bool,
    events: VecDeque<Event>,
    /// Set by `shut_down`: no more decisions. With the music still playing, the next one would
    /// put the player back on the cable just before the app goes, and leave it silent there.
    closed: bool,
    status: MusicEqStatus,
    status_changed: bool,

    // The pipeline's status as last seen, to notice what changed.
    seen_loud: bool,
    seen_error: Option<String>,
    /// A make-up gain above 1 was asked for since the last loud report.
    loud_armed: bool,
}

impl<B: Backend> Controller<B> {
    /// A controller that has nothing to do until `start` (the records come from the settings).
    pub fn new(backend: B, records: Records, now: u64, booted_at_unix_ms: u64) -> Controller<B> {
        let mut controller = Controller {
            backend,
            records,
            records_changed: false,
            now,
            booted_at_unix_ms,
            app: None,
            playing: false,
            volumes: HashMap::new(),
            sounds: HashMap::new(),
            names: HashMap::new(),
            eq: EqSettings::default(),
            boosts: HashMap::new(),
            cable: CableInfo::default(),
            pipeline_wanted: false,
            pipeline_running: false,
            pipeline_error: None,
            routed: Vec::new(),
            intents: HashMap::new(),
            pending: None,
            route_errors: HashMap::new(),
            retry_at: HashMap::new(),
            undo_at: HashMap::new(),
            pipeline_retry_at: 0,
            request: None,
            request_changed: false,
            played_at: HashMap::new(),
            up: false,
            loud_strikes: 0,
            last_loud_at: None,
            no_whisper: HashSet::new(),
            settles: Vec::new(),
            restoring: Vec::new(),
            owed_back: HashMap::new(),
            applied_makeup: 1.0,
            volume_fixed_at: HashMap::new(),
            give_back_at: HashMap::new(),
            heard: HashMap::new(),
            installing: false,
            install_error: None,
            stop_at: None,
            tick: false,
            events: VecDeque::new(),
            closed: false,
            status: MusicEqStatus::default(),
            status_changed: false,
            seen_loud: false,
            seen_error: None,
            loud_armed: false,
        };
        controller.status = controller.compute_status();
        controller
    }

    /// The first look at Windows: whatever an earlier run routed is undone where it runs, and
    /// every player still turned down gets its volume back straight away.
    pub fn start(&mut self, cable: CableInfo, now: u64) {
        self.now = now;
        self.cable = cable;
        self.routed.clear();
        self.pending = None;
        self.undo_leftovers(None);
        self.give_back_at.clear();
        self.run();
    }

    // --- inputs ---------------------------------------------------------------------------------

    /// The shown player (None: nothing shown) and whether it plays.
    pub fn set_session(&mut self, app: Option<&str>, name: Option<&str>, playing: bool, now: u64) {
        self.now = now;
        let app = app.filter(|app| !app.is_empty()).map(str::to_string);
        if let Some(app) = app.as_ref().filter(|app| Some(*app) != self.app.as_ref() && !self.is_picked(app)) {
            // What was read while it wasn't shown is out of date.
            self.volumes.remove(app);
        }
        if let (Some(app), Some(name)) = (&app, name) {
            self.names.insert(app.clone(), name.to_string());
        }
        self.app = app;
        self.playing = playing;
        self.run();
    }

    /// The shown player's level in the Windows mixer (on the cable while it's routed there).
    pub fn set_volume_reading(&mut self, app: &str, volume: Option<f32>, now: u64) {
        // A picked app's level on the cable comes with set_sounds.
        if self.app.as_deref() != Some(app) || self.is_picked(app) {
            return;
        }
        self.now = now;
        match volume.filter(|v| v.is_finite()) {
            Some(volume) => self.volumes.insert(app.to_string(), volume.clamp(0.0, 1.0)),
            None => self.volumes.remove(app),
        };
        self.run();
    }

    /// The picked apps that could be on the cable (empty unless `EqTarget::Apps` is on): their
    /// sound has to be read regularly.
    pub fn picked_apps(&self) -> Vec<String> {
        if self.eq.target != EqTarget::Apps || !self.eq.enabled {
            return Vec::new();
        }
        self.eq.apps.iter().filter(|app| equalizable(app)).cloned().collect()
    }

    /// The picked apps' sound, read just now.
    pub fn set_sounds(&mut self, sounds: &[(String, Sound)], now: u64) {
        self.now = now;
        for (app, sound) in sounds {
            self.sounds.insert(app.clone(), *sound);
            if sound.playing {
                self.played_at.insert(app.clone(), now);
            }
            let up = self.up;
            let Some(routed) = self.routed.iter_mut().find(|r| r.picked && r.app == *app) else { continue };
            match sound.cable.filter(|level| level.is_finite()) {
                Some(level) => {
                    self.volumes.insert(app.clone(), level.clamp(0.0, 1.0));
                    if std::mem::take(&mut routed.absent) {
                        // It's back with a new session, at whatever volume Windows remembers.
                        routed.at = now;
                        if up {
                            self.join(app);
                        }
                    } else if routed.mute_set && sound.cable_muted.is_some() && sound.cable_muted != routed.muted {
                        // Muted or unmuted in the Windows mixer meanwhile.
                        routed.mute_changed |= routed.muted.is_some();
                        routed.muted = sound.cable_muted;
                    }
                }
                None => {
                    self.volumes.remove(app);
                    if routed.joining.is_none() && now.saturating_sub(routed.at) >= ROUTE_SETTLE_MS {
                        routed.absent = true;
                    }
                }
            }
        }
        self.run();
    }

    /// An app's friendly name.
    pub fn set_name(&mut self, app: &str, name: &str, now: u64) {
        self.now = now;
        self.names.insert(app.to_string(), name.to_string());
        self.run();
    }

    pub fn has_name(&self, app: &str) -> bool {
        self.names.contains_key(app)
    }

    pub fn set_eq(&mut self, eq: &EqSettings, boosts: &HashMap<String, f32>, now: u64) {
        self.now = now;
        self.eq = eq.clone();
        self.boosts = boosts.clone();
        self.run();
    }

    pub fn set_cable(&mut self, cable: CableInfo, now: u64) {
        self.now = now;
        if cable != self.cable {
            if cable.id != self.cable.id {
                log(&match &cable.id {
                    Some(_) => format!("VB-CABLE found ({} bit)", cable.bits),
                    None => "VB-CABLE not found".to_string(),
                });
            }
            self.cable = cable;
        }
        self.run();
    }

    /// Apps that just started playing sound: leftovers from an earlier run are undone, and a
    /// player turned down gets its volume back now, not after a wait.
    pub fn apps_seen(&mut self, apps: &[String], now: u64) {
        self.now = now;
        self.undo_leftovers(Some(apps));
        for app in apps {
            if self.records.whispering.contains_key(app) {
                self.give_back_at.remove(app);
            }
            if let Some(back) = self.owed_back.get_mut(app) {
                back.next = now;
            }
        }
        self.run();
    }

    /// A routed process quit: Windows took its route back (see Routing::take_exited).
    pub fn app_exited(&mut self, app: &str, now: u64) {
        self.now = now;
        if self.is_picked(app) {
            // Other processes of it may play on, or a new one took over: those stay or go on the
            // cable, and may have a new session to turn down.
            let cable = self.cable.id.clone().unwrap_or_default();
            if !self.closed && self.backend.route(app, &cable).n > 0 {
                if self.up {
                    self.join(app);
                }
                self.run();
                return;
            }
            // It's gone. Nothing of it may stay behind, and it only comes back once it plays.
            let failed = self.backend.unroute(app).failed;
            self.sounds.remove(app);
            self.played_at.remove(app);
            self.events.push_back(Event::Unrouted(RouteResult { app: app.to_string(), n: 1, exited: true, failed, ..RouteResult::default() }));
        } else {
            self.events.push_back(Event::Unrouted(RouteResult { app: app.to_string(), n: 1, exited: true, ..RouteResult::default() }));
        }
        self.run();
    }

    /// What the pipeline reports. Called often; acts only on what changed.
    pub fn observe_pipeline(&mut self, running: bool, error: Option<&str>, loud: bool, now: u64) {
        self.now = now;
        // A pipeline asked to stop that hasn't yet doesn't count as running.
        let running = running && self.request.is_some_and(|request| request.run);
        let loud_event = loud && running && (!self.seen_loud || self.loud_armed);
        self.seen_loud = loud;
        if loud_event {
            self.loud_armed = false;
        }
        let error = error.map(str::to_string);
        let new_error = error.is_some() && error != self.seen_error;
        self.seen_error = error.clone();
        if running != self.pipeline_running || (!running && new_error) || loud_event {
            self.set_pipeline_state(running, if running { None } else { error }, loud_event);
        }
        self.run();
    }

    /// Timers: the stop delay, the settle wait and the slow tick.
    pub fn timer(&mut self, now: u64) {
        self.now = now;
        if self.stop_at.is_some_and(|at| at <= now) {
            self.stop_at = None;
            self.stop_now();
        }
        self.settles.retain(|at| *at > now);
        self.run();
    }

    /// When `timer` should be called next, if at all.
    pub fn wake_at(&self) -> Option<u64> {
        let tick = self.tick.then_some(self.now + TICK_MS);
        self.settles.iter().copied().chain(self.stop_at).chain(tick).min()
    }

    pub fn install_started(&mut self, now: u64) {
        self.now = now;
        self.installing = true;
        self.install_error = None;
        self.run();
    }

    pub fn install_done(&mut self, result: Result<(), String>, unix_ms: u64, now: u64) {
        self.now = now;
        self.installing = false;
        match result {
            Ok(()) => {
                self.records.cable_installed_at = Some(unix_ms);
                self.records_changed = true;
            }
            Err(error) => self.install_error = Some(error),
        }
        self.run();
    }

    pub fn installing(&self) -> bool {
        self.installing
    }

    // --- outputs --------------------------------------------------------------------------------

    pub fn status(&self) -> &MusicEqStatus {
        &self.status
    }

    /// True once after the status changed.
    pub fn take_status_changed(&mut self) -> bool {
        std::mem::take(&mut self.status_changed)
    }

    pub fn records(&self) -> &Records {
        &self.records
    }

    /// The records, to be changed (and so saved).
    pub fn records_mut(&mut self) -> &mut Records {
        self.records_changed = true;
        &mut self.records
    }

    /// True once after the records changed (they should be saved).
    pub fn take_records_changed(&mut self) -> bool {
        std::mem::take(&mut self.records_changed)
    }

    /// The pipeline request, once after it changed: the caller hands it to the pipeline, which
    /// takes a lower make-up gain at once (only raising it glides), so from here on what was
    /// asked counts as applied. Call `timer` afterwards: decisions waiting for the make-up gain
    /// to go off can go ahead then.
    pub fn take_request(&mut self) -> Option<PipelineRequest> {
        if !std::mem::take(&mut self.request_changed) {
            return None;
        }
        if let Some(request) = self.request
            && self.pipeline_running
            && request.run
        {
            self.applied_makeup = request.makeup;
        }
        self.request
    }

    /// The pipeline request in force (None before the first one).
    pub fn request(&self) -> Option<PipelineRequest> {
        self.request
    }

    /// The app whose sound is on the cable in this run (the first, if there are several).
    #[cfg(test)]
    pub fn routed_app(&self) -> Option<&str> {
        self.routed.first().map(|r| r.app.as_str())
    }

    #[cfg(test)]
    pub fn routed_apps(&self) -> Vec<&str> {
        self.routed.iter().map(|r| r.app.as_str()).collect()
    }

    pub fn cable_id(&self) -> Option<&str> {
        self.cable.id.as_deref()
    }

    /// The shown player, if any.
    pub fn shown_app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// A volume should be read now (the last reading went stale).
    pub fn wants_volume(&self) -> bool {
        self.app.as_ref().is_some_and(|app| !self.is_picked(app) && !self.volumes.contains_key(app)) || self.wants_sounds()
    }

    /// The same for the picked apps on the cable.
    pub fn wants_sounds(&self) -> bool {
        self.routed.iter().any(|r| r.picked && !r.absent && !self.volumes.contains_key(&r.app))
    }

    /// Whether the shown player plays, or the controller has work going on: the volume is then
    /// read more often.
    pub fn busy(&self) -> bool {
        self.playing || !self.routed.is_empty() || !self.restoring.is_empty()
    }

    /// Apps worth watching for: leftovers to undo and players owed their volume.
    pub fn watched_apps(&self) -> Vec<String> {
        let mut apps: Vec<String> = self.records.routed_apps.iter().filter(|app| !self.is_routed(app)).cloned().collect();
        for app in self.records.whispering.keys().chain(self.owed_back.keys()) {
            if !apps.contains(app) {
                apps.push(app.clone());
            }
        }
        apps
    }

    fn is_routed(&self, app: &str) -> bool {
        self.routed.iter().any(|r| r.app == app)
    }

    /// On the cable because it was picked, not because it's shown.
    fn is_picked(&self, app: &str) -> bool {
        self.routed.iter().any(|r| r.picked && r.app == app)
    }

    fn is_restoring(&self, app: &str) -> bool {
        self.restoring.iter().any(|r| r.app == app)
    }

    /// The volume to show for an app while its level in the mixer isn't the user's: it's turned
    /// down on the cable, or was just moved there. Else None.
    pub fn whisper_level(&self, app: &str) -> Option<f32> {
        if let Some(routed) = self.routed.iter().find(|r| same_app(&r.app, app)) {
            let level = routed.whisper.as_ref().map(|w| w.level).or(routed.level);
            if level.is_some() {
                return level;
            }
        }
        self.restoring.iter().find(|r| same_app(&r.app, app)).map(|r| r.level)
    }

    /// Whether a picked app on the cable is muted as the user sees it; None: ask the mixer.
    pub fn muted(&self, app: &str) -> Option<bool> {
        self.routed.iter().find(|r| same_app(&r.app, app)).and_then(|r| r.muted)
    }

    /// Whether the app is being equalized right now.
    pub fn equalizing(&self, app: &str) -> bool {
        self.pipeline_running
            && self.request.is_some_and(|request| request.run && request.equalize)
            && self.routed.iter().any(|r| !r.absent && same_app(&r.app, app))
    }

    /// The user moved the volume of an app that's turned down on the cable: it changes the
    /// make-up gain (or, with several apps, how far each is turned down), not the volume it has
    /// in Windows elsewhere. False if the app isn't turned down, so the caller sets its Windows
    /// volume as usual.
    pub fn set_whisper_level(&mut self, app: &str, level: f32, now: u64) -> bool {
        self.now = now;
        let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { return false };
        if let Some(routed) = self.routed.iter_mut().find(|r| same_app(&r.app, app)) {
            if routed.picked {
                routed.level = Some(level);
                routed.level_changed = true;
            }
            let id = routed.app.clone();
            let turned_down = routed.whisper.as_mut().map(|w| w.level = level).is_some();
            if turned_down {
                self.heard.insert(id.clone(), level);
                self.save_whispering(&id, Some(level));
                self.run();
                return true;
            }
        }
        let cable = self.cable.id.clone().unwrap_or_default();
        if let Some(restoring) = self.restoring.iter_mut().find(|r| same_app(&r.app, app)) {
            // About to get its volume back: that one then, and on its other devices now.
            restoring.level = level;
            let id = restoring.app.clone();
            self.save_whispering(&id, Some(level));
            self.backend.set_elsewhere(&id, Some(level), None, &cable);
            self.forget_back(&id, true, false);
            return true;
        }
        // Owed its volume: the new one.
        if self.records.whispering.contains_key(app) {
            self.save_whispering(app, Some(level));
        }
        self.forget_back(app, true, false);
        false
    }

    /// The user muted or unmuted an app (the caller does it in the mixer): its sessions on other
    /// devices that aren't there now get it when it goes back.
    pub fn note_muted(&mut self, app: &str, muted: bool) {
        self.forget_back(app, false, true);
        if let Some(routed) = self.routed.iter_mut().find(|r| r.picked && same_app(&r.app, app)) {
            routed.muted = Some(muted);
            routed.mute_changed = true;
        }
    }

    /// Something newer was set directly: what was still to be handed back is out of date.
    fn forget_back(&mut self, app: &str, level: bool, mute: bool) {
        if let Some(back) = self.owed_back.get_mut(app) {
            if level {
                back.level = None;
            }
            if mute {
                back.muted = None;
            }
        }
    }

    /// Quitting: no make-up gain any more, every player off the cable, then every player turned
    /// down gets its volume back. Records stay for what couldn't be done, so the next run
    /// finishes it.
    pub fn shut_down(&mut self, now: u64) {
        self.closed = true;
        self.now = now;
        self.stop_at = None;
        self.settles.clear();
        self.tick = false;
        if self.request.is_some_and(|request| request.run) {
            self.send_pipeline(PipelineRequest::default());
        }
        self.pipeline_wanted = false;
        self.up = false;
        // This run's apps go through the same by-name undo as the leftovers below, and stay
        // recorded unless that worked: "*" alone only covers the processes this run still knew.
        let this_run: Vec<String> = self.routed.iter().map(|r| r.app.clone()).collect();
        if !this_run.is_empty() || !self.restoring.is_empty() {
            let result = self.backend.unroute("*");
            log(&format!("quit: undid this run's routes ({} processes)", result.n));
            self.on_unrouted(result);
        }
        for app in this_run {
            if !self.records.routed_apps.contains(&app) {
                self.records.routed_apps.push(app);
                self.records_changed = true;
            }
        }
        // Leftovers of earlier runs whose app runs now: undone too.
        for app in self.records.routed_apps.clone() {
            let result = self.backend.unroute(&app);
            log(&format!("quit: sent {app} back to the default device ({} processes)", result.n));
            let never_routed = self.intents.get(&app).is_some_and(|intent| intent.new);
            if (result.n > 0 || never_routed) && !result.failed.contains(&app) {
                self.records.routed_apps.retain(|listed| *listed != app);
                self.records_changed = true;
            }
        }
        let mut owed = self.records.whispering.clone();
        for restoring in std::mem::take(&mut self.restoring) {
            owed.insert(restoring.app, restoring.level);
        }
        let cable = self.cable.id.clone().unwrap_or_default();
        for (app, level) in owed {
            if self.backend.restore(&app, level, &cable) > 0 {
                log(&format!("gave {app} its volume back ({}%) on quit", percent(level)));
                self.save_whispering(&app, None);
            }
        }
        for (app, back) in std::mem::take(&mut self.owed_back) {
            self.backend.set_elsewhere(&app, back.level, back.muted, &cable);
        }
        self.events.clear();
        self.publish();
    }

    // --- the decisions --------------------------------------------------------------------------

    /// Re-evaluates everything, then handles the answers that came back, which re-evaluate too.
    fn run(&mut self) {
        if self.closed {
            return;
        }
        self.update();
        let mut handled = 0;
        while let Some(event) = self.events.pop_front() {
            handled += 1;
            if handled > 100 {
                // Never spin: what's left is looked at on the next call.
                self.events.clear();
                break;
            }
            match event {
                Event::Routed(result) => self.on_routed(result),
                Event::Unrouted(result) => self.on_unrouted(result),
                Event::Restored(result) => self.on_restored(result),
            }
            self.update();
        }
    }

    fn boost_of(&self, app: &str) -> f32 {
        // Boosts are kept per player ("Opera.Browser.Stable"), picked apps are process names.
        let boost = self.boosts.get(app).or_else(|| self.boosts.iter().find(|(id, _)| same_app(id, app)).map(|(_, boost)| boost));
        boost.copied().filter(|b| b.is_finite()).map_or(1.0, |b| b.clamp(1.0, 2.0))
    }

    fn recently_played(&self, app: &str) -> bool {
        self.played_at.get(app).is_some_and(|at| self.now.saturating_sub(*at) < PAUSE_GRACE_MS)
    }

    /// What should be on the cable: every picked app that makes sound or did a moment ago, or the
    /// shown player (its own pause counts: another player that was just playing doesn't keep this
    /// one on the cable).
    fn plan(&self) -> Plan {
        if self.cable.id.is_none() || !self.cable.routing {
            return Plan::default();
        }
        let picked = self.picked_apps();
        if !picked.is_empty() {
            let wanted: Vec<String> = picked.into_iter().filter(|app| self.recently_played(app)).collect();
            // Without the whisper there's one boost for all: the smallest, so nothing comes out
            // louder than asked for.
            let boost = wanted.iter().map(|app| self.boost_of(app)).reduce(f32::min).unwrap_or(1.0);
            return Plan { wanted, equalize: true, boost };
        }
        let equalize = self.eq.target == EqTarget::Music && self.eq.enabled;
        let Some(app) = &self.app else { return Plan::default() };
        let boost = self.boost_of(app);
        if (equalize || boost > 1.0) && (self.playing || self.recently_played(app)) {
            Plan { wanted: vec![app.clone()], equalize, boost }
        } else {
            Plan::default()
        }
    }

    fn update(&mut self) {
        let now = self.now;
        if let (Some(app), true) = (&self.app, self.playing) {
            self.played_at.insert(app.clone(), now);
        }
        if self.pending.is_some_and(|p| now.saturating_sub(p.at) > ANSWER_TIMEOUT_MS) {
            self.pending = None;
        }
        let plan = self.plan();
        self.update_whispers(&plan);
        let mix = self.mix(&plan);
        self.up = mix.up;

        if let (false, Some(cable)) = (plan.wanted.is_empty(), self.cable.id.clone()) {
            self.stop_at = None;
            if !self.pipeline_wanted && now >= self.pipeline_retry_at {
                self.pipeline_wanted = true;
                self.request = None;
            }
            if self.pipeline_wanted {
                self.send_pipeline(PipelineRequest {
                    run: true,
                    equalize: plan.equalize,
                    boost: mix.boost,
                    makeup: mix.makeup,
                    ceiling: mix.ceiling,
                });
            }
            self.write_down(&plan);
            if self.pipeline_running && self.pending.is_none() {
                self.move_apps(&plan, &cable);
            }
        } else {
            self.write_down(&plan);
            if let Some(request) = self.request.filter(|r| r.run && r.makeup != 1.0) {
                self.send_pipeline(PipelineRequest { makeup: 1.0, ceiling: 1.0, ..request });
            }
            if !self.routed.is_empty() && self.pending.is_none() {
                self.unroute("*");
            }
            if self.routed.is_empty() && self.pipeline_wanted && self.stop_at.is_none() {
                self.stop_at = Some(now + STOP_DELAY_MS);
            }
        }
        self.undo_refused();
        let owed = !self.records.whispering.is_empty() || !self.owed_back.is_empty() || !self.undo_at.is_empty();
        self.tick = !plan.wanted.is_empty() || !self.routed.is_empty() || self.pipeline_wanted || !self.restoring.is_empty() || owed;
        self.publish();
    }

    /// The boost and make-up gain for what's on the cable. The gain is only up while every app
    /// there is turned down (or joins and is about to be): it reaches all of them.
    fn mix(&self, plan: &Plan) -> Mix {
        let down = Mix { up: false, makeup: 1.0, ceiling: 1.0, boost: plan.boost };
        let staying = self.routed.iter().any(|r| plan.wanted.contains(&r.app));
        let waiting = |r: &Routed| r.joining.is_none() && !r.whisper.as_ref().is_some_and(|w| w.confirmed);
        if !staying || !self.pipeline_running || self.routed.iter().any(|r| !r.absent && waiting(r)) {
            return down;
        }
        let Some((lead, whisper)) = self.lead() else { return down };
        // Whoever just left may still be heard through the cable for a moment.
        let apps = self.routed.iter().filter(|r| !r.absent).count() + self.restoring.len();
        Mix {
            up: true,
            makeup: whisper.level / whisper.base,
            ceiling: (whisper.base * CEILING_RATIO * apps as f32).min(1.0),
            boost: self.boost_of(&lead),
        }
    }

    /// The app that's loudest with its boost: the one the make-up gain and the boost are set for.
    fn lead(&self) -> Option<(String, Whisper)> {
        let mut lead: Option<(&Routed, &Whisper, f32)> = None;
        for routed in self.routed.iter().filter(|r| !r.absent) {
            let Some(whisper) = &routed.whisper else { continue };
            let loudness = whisper.level * self.boost_of(&routed.app);
            if lead.is_none_or(|(_, _, most)| loudness > most) {
                lead = Some((routed, whisper, loudness));
            }
        }
        lead.map(|(routed, whisper, _)| (routed.app.clone(), whisper.clone()))
    }

    /// Sends apps that aren't wanted any more back, then others to the cable: one at a time, the
    /// answer brings the next one.
    fn move_apps(&mut self, plan: &Plan, cable: &str) {
        let now = self.now;
        let quiet = self.applied_makeup <= MAKEUP_OFF;
        let leaving = self.routed.iter().find(|r| !plan.wanted.contains(&r.app)).map(|r| r.app.clone());
        if let Some(app) = leaving {
            if self.routed.iter().any(|r| plan.wanted.contains(&r.app)) {
                self.unroute(&app);
            } else if quiet {
                // Others take over: only once no make-up gain is left from this one.
                self.unroute("*");
            }
            return;
        }
        // While the apps there are being turned down the gain is off: another one now would keep
        // them quiet for longer.
        let busy = !self.up && self.routed.iter().any(|r| !r.absent && r.whisper.is_some());
        if busy || (self.routed.is_empty() && !quiet) {
            return;
        }
        for app in &plan.wanted {
            let wait = self.retry_at.get(app).is_some_and(|at| now < *at);
            if self.is_routed(app) || self.is_restoring(app) || wait {
                continue;
            }
            if let Some(intent) = self.intents.get(app).copied()
                && now < intent.at + RECORD_FIRST_MS
            {
                self.settle_soon(intent.at + RECORD_FIRST_MS - now);
                continue;
            }
            self.pending = Some(Pending { kind: PendingKind::Route, at: now });
            let result = self.backend.route(app, cable);
            self.events.push_back(Event::Routed(result));
            return;
        }
    }

    /// Picked apps go into the records a moment before they're routed (they're saved at once), and
    /// out again if that never happened.
    fn write_down(&mut self, plan: &Plan) {
        let now = self.now;
        let sharing = !self.picked_apps().is_empty();
        let dropped: Vec<(String, Intent)> = self
            .intents
            .iter()
            .filter(|(app, _)| !sharing || !plan.wanted.contains(app))
            .map(|(app, intent)| (app.clone(), *intent))
            .collect();
        for (app, intent) in dropped {
            self.intents.remove(&app);
            self.route_errors.remove(&app);
            if intent.new && !self.is_routed(&app) {
                self.records.routed_apps.retain(|listed| *listed != app);
                self.records_changed = true;
            }
        }
        if !sharing {
            return;
        }
        for app in &plan.wanted {
            if self.is_routed(app) || self.intents.contains_key(app) {
                continue;
            }
            let new = !self.records.routed_apps.contains(app);
            if new {
                self.records.routed_apps.push(app.clone());
                self.records_changed = true;
            }
            self.intents.insert(app.clone(), Intent { at: now, new });
        }
    }

    fn unroute(&mut self, app: &str) {
        self.pending = Some(Pending { kind: PendingKind::Unroute, at: self.now });
        let result = self.backend.unroute(app);
        self.events.push_back(Event::Unrouted(result));
    }

    /// The whispers. Turning down comes first, and the make-up gain only once Windows confirms
    /// it; turning back up waits until the make-up gain is off (or the app is off the cable).
    /// Players left turned down by a crash get their volume back.
    fn update_whispers(&mut self, plan: &Plan) {
        let now = self.now;
        let base = if self.cable.bits >= 24 { QUIET_LEVEL } else { QUIET_LEVEL_16_BIT };
        let left_alone = self.routed.iter().any(|r| self.no_whisper.contains(&r.app));

        // Off the cable, or the cable switched between 16 and 24 bit: back up first (a deeper or
        // shallower whisper starts over once the make-up gain is off).
        let running = self.pipeline_running;
        for routed in &mut self.routed {
            if let Some(whisper) = routed.whisper.take_if(|w| !running || left_alone || w.base != base) {
                log(&format!("giving {} its volume back once the make-up gain is off", routed.app));
                routed.joining = None;
                self.restoring.push(Restoring { app: routed.app.clone(), level: whisper.level, at: now });
            }
        }

        for restoring in std::mem::take(&mut self.restoring) {
            if self.out_of_reach(&restoring.app) {
                self.give_back(&restoring.app, restoring.level);
            } else {
                // Often at first; an app that stays on the cable is looked at with the slow tick.
                if !self.is_routed(&restoring.app) && now.saturating_sub(restoring.at) < JOIN_MS {
                    self.settle_soon(LEFT_POLL_MS);
                }
                self.restoring.push(restoring);
            }
        }

        // Volumes while not turned down, for a level on the cable left at a whisper.
        for (app, volume) in &self.volumes {
            if *volume > WHISPER_CEILING && !self.routed.iter().any(|r| r.app == *app && r.whisper.is_some()) {
                self.heard.insert(app.clone(), *volume);
            }
        }

        let staying = self.routed.iter().any(|r| plan.wanted.contains(&r.app));
        if staying && self.pipeline_running && !left_alone && !self.routed.iter().any(|r| self.is_restoring(&r.app)) {
            self.begin_whispers(base);
        }
        for i in 0..self.routed.len() {
            self.check_whisper(i);
        }
        self.look_for_joining();
        self.retarget(&[]);

        // A record for a player that isn't whispering: it was turned down and not given back yet
        // (the overlay quit or crashed first, or the player had closed). Any player, shown or not.
        let mut owed: Vec<(String, f32)> = self.records.whispering.iter().map(|(a, l)| (a.clone(), *l)).collect();
        owed.sort_by(|a, b| a.0.cmp(&b.0));
        for (target, level) in owed {
            if self.routed.iter().any(|r| r.app == target && r.whisper.is_some()) || self.is_restoring(&target) {
                continue;
            }
            // Still on the cable with the make-up gain up: it waits until that's off.
            if self.is_routed(&target) && self.pipeline_running && self.applied_makeup > MAKEUP_OFF {
                continue;
            }
            if let Some(due) = self.give_back_at.get_mut(&target) {
                // The shown player is surely running: no long wait for it.
                if self.app.as_deref() == Some(target.as_str()) && due.at.saturating_sub(now) > GIVE_BACK_RETRY_MS {
                    due.at = now + GIVE_BACK_RETRY_MS;
                }
                if now < due.at {
                    continue;
                }
            }
            if self.out_of_reach(&target) {
                self.give_back(&target, level);
            }
        }
        self.hand_back();
    }

    /// Whether an app's volume on the cable can go up without the make-up gain (asked for or still
    /// applied) making it many times too loud.
    fn out_of_reach(&mut self, app: &str) -> bool {
        if self.applied_makeup <= MAKEUP_OFF || !self.pipeline_running {
            return true;
        }
        // Still there, or Windows wouldn't let it go.
        if self.is_routed(app) || self.undo_at.contains_key(app) {
            return false;
        }
        // Off the cable. With the gain going off at the same time that's enough; with others
        // staying there, its sound must really be gone: that takes Windows and the app a moment.
        if self.request.is_none_or(|request| request.makeup <= MAKEUP_OFF) {
            return true;
        }
        let cable = self.cable.id.clone().unwrap_or_default();
        !self.backend.sounding(app, &cable)
    }

    /// Turns the apps on the cable down, all at once when there are several: the make-up gain
    /// waits for the last one.
    fn begin_whispers(&mut self, base: f32) {
        let now = self.now;
        let mut waiting: Vec<String> = Vec::new();
        let mut settled = 0;
        for routed in self.routed.iter().filter(|r| r.whisper.is_none() && !r.absent) {
            if !self.volumes.contains_key(&routed.app) {
                return;
            }
            settled = settled.max((routed.at + ROUTE_SETTLE_MS).saturating_sub(now));
            waiting.push(routed.app.clone());
        }
        if waiting.is_empty() {
            return;
        }
        if settled > 0 {
            self.settle_soon(settled + 10);
            return;
        }
        for app in &waiting {
            self.turn_down(app, base);
        }
        self.retarget(&waiting);
        for app in &waiting {
            self.carry_mute(app);
        }
        self.settle_soon(SETTLE_MS + 10);
    }

    /// Notes that the app is to be whispering and the level to give back. Retarget does it.
    fn turn_down(&mut self, app: &str, base: f32) {
        let now = self.now;
        let volume = self.volumes.get(app).copied().unwrap_or(0.0);
        let heard = self.heard.get(app).or_else(|| self.heard.iter().find(|(id, _)| same_app(id, app)).map(|(_, level)| level)).copied();
        let record = self.records.whispering.get(app).copied();
        let Some(routed) = self.routed.iter_mut().find(|r| r.app == app) else { return };
        // A record left by a crash holds the real level: Windows' figure would be the whisper.
        // A picked app keeps the level it had before it went on the cable. With neither, a level
        // that low is a whisper never given back: the volume it had elsewhere.
        let level = record.or(routed.level).unwrap_or(if volume > WHISPER_CEILING { volume } else { heard.unwrap_or(1.0) });
        if routed.picked {
            routed.level = Some(level);
        }
        routed.whisper = Some(Whisper { level, base, quiet: base, confirmed: false, at: now, settle: SETTLE_MS, since: now });
        self.save_whispering(app, Some(level));
    }

    /// A picked app went on the cable (or is back there) while the others are turned down and the
    /// make-up gain is up. Its new session comes with the volume Windows remembers for it there:
    /// turned down the moment it shows up.
    fn join(&mut self, app: &str) {
        let now = self.now;
        let Some(base) = self.lead().map(|(_, whisper)| whisper.base) else { return };
        if self.routed.iter().any(|r| r.app == app && r.whisper.is_none()) {
            self.turn_down(app, base);
        }
        self.volumes.remove(app);
        if let Some(routed) = self.routed.iter_mut().find(|r| r.app == app) {
            routed.absent = false;
            routed.mute_set = false;
            routed.joining = Some(now + JOIN_MS);
            routed.polled_at = 0;
            if let Some(whisper) = routed.whisper.as_mut() {
                whisper.confirmed = false;
                whisper.at = now;
                whisper.since = now;
            }
        }
        self.retarget(&[app.to_string()]);
    }

    fn look_for_joining(&mut self) {
        let now = self.now;
        let cable = self.cable.id.clone().unwrap_or_default();
        for i in 0..self.routed.len() {
            let routed = &mut self.routed[i];
            // Not turned down yet: at its own level there as soon as it shows up.
            if let (true, false, None, Some(level)) = (routed.picked, routed.matched, &routed.whisper, routed.level)
                && now.saturating_sub(routed.at) < JOIN_MS
            {
                if routed.polled_at == 0 || now.saturating_sub(routed.polled_at) >= JOIN_POLL_MS {
                    routed.polled_at = now;
                    let app = routed.app.clone();
                    if self.backend.whisper(&app, level, &cable) > 0 {
                        self.routed[i].matched = true;
                        self.volumes.remove(&app);
                        self.carry_mute(&app);
                        continue;
                    }
                }
                self.settle_soon(JOIN_POLL_MS);
                continue;
            }
            let routed = &mut self.routed[i];
            let (Some(until), Some(whisper)) = (routed.joining, &routed.whisper) else { continue };
            if now >= until {
                // Nothing of it came to the cable: the others don't wait for it.
                routed.joining = None;
                routed.absent = !self.volumes.contains_key(&routed.app);
                continue;
            }
            if routed.polled_at == 0 || now.saturating_sub(routed.polled_at) >= JOIN_POLL_MS {
                routed.polled_at = now;
                let (app, quiet) = (routed.app.clone(), whisper.quiet);
                if self.backend.whisper(&app, quiet, &cable) > 0 {
                    self.volumes.remove(&app);
                    self.carry_mute(&app);
                }
            }
            self.settle_soon(JOIN_POLL_MS);
        }
    }

    /// The mute a picked app had goes with it: Windows keeps one per device.
    fn carry_mute(&mut self, app: &str) {
        let Some(routed) = self.routed.iter_mut().find(|r| r.app == app && r.picked && !r.mute_set) else { return };
        routed.mute_set = true;
        if let Some(muted) = routed.muted {
            let cable = self.cable.id.clone().unwrap_or_default();
            self.backend.mute(app, muted, &cable);
        }
    }

    /// How far each app is turned down: the loudest (with its boost) to the whisper, the others in
    /// proportion. Sends what changed, and everything for `fresh` ones. For a single app this
    /// never changes: its volume moves the make-up gain.
    fn retarget(&mut self, fresh: &[String]) {
        let Some((lead, whisper)) = self.lead() else { return };
        let most = whisper.level * self.boost_of(&lead);
        for i in 0..self.routed.len() {
            let routed = &self.routed[i];
            let (app, Some(whisper)) = (routed.app.clone(), routed.whisper.clone()) else { continue };
            let share = if app == lead || most <= 0.0 { 1.0 } else { (whisper.level * self.boost_of(&app) / most).min(1.0) };
            let quiet = whisper.base * share;
            let new = fresh.contains(&app);
            if !new && (quiet - whisper.quiet).abs() <= whisper.quiet * 0.01 {
                continue;
            }
            if let Some(whisper) = self.routed[i].whisper.as_mut() {
                whisper.quiet = quiet;
            }
            if new {
                let bits =
                    if self.cable.bits > 0 { format!("{}-bit cable", self.cable.bits) } else { "cable of unknown bit depth".into() };
                log(&format!(
                    "turning {app} down to {}% on the {bits}, the overlay plays it at {}%",
                    percent(quiet),
                    percent(whisper.level)
                ));
            }
            if !self.routed[i].absent && self.routed[i].joining.is_none() {
                self.fix_volume(&app, quiet, true);
            } else if self.routed[i].joining.is_some() {
                // Sent at once by look_for_joining.
                self.routed[i].polled_at = 0;
            }
        }
    }

    /// Is this app down? Windows says so, or it's told again.
    fn check_whisper(&mut self, i: usize) {
        let now = self.now;
        let routed = &self.routed[i];
        let (app, picked, joining) = (routed.app.clone(), routed.picked, routed.joining.is_some());
        let Some(whisper) = routed.whisper.clone() else { return };
        let waited = now.saturating_sub(whisper.at);
        if let Some(volume) = self.volumes.get(&app).copied() {
            if is_down(volume, whisper.quiet) {
                if !whisper.confirmed && (waited >= whisper.settle || joining) {
                    let routed = &mut self.routed[i];
                    routed.joining = None;
                    if let Some(w) = routed.whisper.as_mut() {
                        w.confirmed = true;
                    }
                    return;
                }
            } else if joining {
                // Told again in a moment (see look_for_joining).
            } else if whisper.confirmed {
                // Louder again: turned up in the Windows mixer, or its sound moved to a new
                // session (Windows keeps one per device). No make-up gain until it's down again;
                // the volume the user chose on the overlay stays as it was.
                log(&format!("{app} is at {}% in the Windows mixer again, turning it down", percent(volume)));
                // A picked app that keeps setting its own volume would keep interrupting the
                // others.
                if picked && self.strike() {
                    self.leave_alone(&app);
                } else {
                    self.unconfirm(i, SETTLE_MS);
                }
                return;
            } else if waited >= RESEND_MS {
                // Still not down (the command missed a session that just appeared): again.
                self.fix_volume(&app, whisper.quiet, false);
            }
        }
        let absent = self.routed[i].absent;
        if picked && !whisper.confirmed && !joining && !absent && now.saturating_sub(whisper.since) >= GIVE_UP_MS {
            self.leave_alone(&app);
        }
    }

    /// This app can't be kept at a whisper, so nobody on the cable with it is.
    fn leave_alone(&mut self, app: &str) {
        if self.no_whisper.insert(app.to_string()) {
            log(&format!("{app} can't be turned down on the cable, so every volume there is left as it was"));
        }
        self.settle_soon(1);
    }

    /// Counts something that made the make-up gain go off. True at LOUD_STRIKES_MAX in a row.
    fn strike(&mut self) -> bool {
        let now = self.now;
        let forgotten = self.last_loud_at.is_none_or(|at| now.saturating_sub(at) > LOUD_STRIKES_FORGOTTEN_MS);
        self.loud_strikes = if forgotten { 1 } else { self.loud_strikes + 1 };
        self.last_loud_at = Some(now);
        let out = self.loud_strikes >= LOUD_STRIKES_MAX;
        if out {
            self.loud_strikes = 0;
        }
        out
    }

    /// Gives apps that went back to the normal output the level and mute the user set meanwhile.
    fn hand_back(&mut self) {
        let now = self.now;
        let cable = self.cable.id.clone().unwrap_or_default();
        for (app, mut back) in std::mem::take(&mut self.owed_back) {
            if back.level.is_none() && back.muted.is_none() {
                continue;
            }
            if now >= back.next && !self.is_routed(&app) {
                if self.backend.set_elsewhere(&app, back.level, back.muted, &cable) > 0 {
                    continue;
                }
                back.next = if now.saturating_sub(back.since) < BACK_FOR_MS { now + BACK_EVERY_MS } else { u64::MAX };
            }
            if back.next != u64::MAX && back.next > now {
                self.settle_soon(back.next - now);
            }
            self.owed_back.insert(app, back);
        }
    }

    /// Apps Windows refused to send back to the normal output: again, less and less often.
    fn undo_refused(&mut self) {
        let now = self.now;
        let due: Vec<String> = self.undo_at.iter().filter(|(_, due)| due.at <= now).map(|(app, _)| app.clone()).collect();
        for app in due {
            if self.is_routed(&app) || !self.records.routed_apps.contains(&app) {
                self.undo_at.remove(&app);
                continue;
            }
            let wait = self.undo_at.get(&app).map_or(TICK_MS, |due| (due.wait * 2).min(GIVE_BACK_RETRY_MAX_MS));
            self.undo_at.insert(app.clone(), Due { at: now + wait, wait });
            let result = self.backend.unroute(&app);
            self.events.push_back(Event::Unrouted(result));
        }
    }

    /// Gives a player turned down its volume back: on the cable, and anywhere else it's still at
    /// a whisper. Its record stays until Windows says it found the player (see on_restored).
    fn give_back(&mut self, app: &str, level: f32) {
        let previous = self.give_back_at.get(app).copied();
        let wait = previous.map_or(GIVE_BACK_RETRY_MS, |p| (p.wait * 2).min(GIVE_BACK_RETRY_MAX_MS));
        self.give_back_at.insert(app.to_string(), Due { at: self.now + wait, wait });
        if previous.is_none() {
            log(&format!("giving {app} its volume back ({}%)", percent(level)));
        }
        let cable = self.cable.id.clone().unwrap_or_default();
        let n = self.backend.restore(app, level, &cable);
        self.events.push_back(Event::Restored(RouteResult { app: app.to_string(), n, ..RouteResult::default() }));
    }

    /// The make-up gain off until the app is down again (and has been for `settle` ms).
    fn unconfirm(&mut self, i: usize, settle: u64) {
        let now = self.now;
        let routed = &mut self.routed[i];
        let Some(whisper) = routed.whisper.as_mut() else { return };
        whisper.confirmed = false;
        whisper.at = now;
        whisper.since = now;
        whisper.settle = settle;
        routed.joining = None;
        let (app, quiet) = (routed.app.clone(), whisper.quiet);
        self.fix_volume(&app, quiet, true);
        self.settle_soon(settle + 10);
    }

    /// Looks again in `ms` (once the sound turned down has come through the cable, say).
    fn settle_soon(&mut self, ms: u64) {
        let at = self.now + ms;
        if !self.settles.contains(&at) {
            self.settles.push(at);
        }
    }

    /// Sets a player's Windows volume on the cable only, at most every VOLUME_RETRY_MS unless `now`.
    fn fix_volume(&mut self, app: &str, level: f32, at_once: bool) {
        let now = self.now;
        let recent = self.volume_fixed_at.get(app).is_some_and(|at| now.saturating_sub(*at) < VOLUME_RETRY_MS);
        if !at_once && recent {
            return;
        }
        self.volume_fixed_at.insert(app.to_string(), now);
        let cable = self.cable.id.clone().unwrap_or_default();
        self.backend.whisper(app, level, &cable);
        // What was read before says nothing about the volume now: confirming waits for a
        // reading taken after this.
        self.volumes.remove(app);
    }

    fn save_whispering(&mut self, app: &str, level: Option<f32>) {
        let changed = match level {
            Some(level) => self.records.whispering.insert(app.to_string(), level) != Some(level),
            None => self.records.whispering.remove(app).is_some(),
        };
        self.records_changed |= changed;
    }

    /// The pipeline says whether it runs; `loud`: it found the cable louder than the whisper and
    /// took the make-up gain off by itself.
    fn set_pipeline_state(&mut self, running: bool, error: Option<String>, loud: bool) {
        let now = self.now;
        self.pipeline_running = running;
        self.applied_makeup = match self.request {
            Some(request) if running && request.run && !loud => request.makeup,
            _ => 1.0,
        };
        let down = self.routed.iter().find(|r| r.whisper.is_some()).map(|r| r.app.clone());
        if let (true, Some(app)) = (loud, down) {
            let names = if self.routed.len() > 1 { "the apps".to_string() } else { app };
            let quiet = self.lead().map_or(QUIET_LEVEL, |(_, whisper)| whisper.base);
            if self.routed.iter().any(|r| r.joining.is_some()) {
                // Whoever just joined was heard before it was turned down: no strike for that.
                log("an app was still loud when it joined the cable, turning everything down again");
                for i in 0..self.routed.len() {
                    self.unconfirm(i, SETTLE_MS);
                }
            } else if self.strike() {
                log(&format!("{names} stay louder than {}% on the cable, so the volume is left as it was", percent(quiet)));
                self.no_whisper.extend(self.routed.iter().map(|r| r.app.clone()));
            } else {
                log(&format!("the overlay heard {names} louder than {}% on the cable, turning down again", percent(quiet)));
                for i in 0..self.routed.len() {
                    self.unconfirm(i, SETTLE_AFTER_LOUD_MS);
                }
            }
        }
        if running {
            self.pipeline_error = None;
        } else {
            if let Some(error) = error {
                if Some(&error) != self.pipeline_error.as_ref() {
                    log(&format!("audio path failed: {error}"));
                }
                self.pipeline_error = Some(error);
                // Ask again later rather than in a loop.
                self.pipeline_wanted = false;
                self.pipeline_retry_at = now + RETRY_MS;
            }
            // Nothing carries the cable to the speakers any more: send the music straight there.
            if !self.routed.is_empty() {
                self.unroute("*");
            }
        }
    }

    // --- answers --------------------------------------------------------------------------------

    fn on_routed(&mut self, result: RouteResult) {
        self.pending = None;
        if result.app.is_empty() {
            return;
        }
        let app = result.app;
        let picked = self.intents.contains_key(&app);
        if result.n > 0 {
            self.intents.remove(&app);
            self.retry_at.remove(&app);
            self.route_errors.remove(&app);
            self.undo_at.remove(&app);
            // Leftovers from earlier runs stay listed until they're undone.
            self.records.routed_apps.retain(|listed| *listed != app);
            self.records.routed_apps.push(app.clone());
            self.records_changed = true;
            // Its sound plays from a new session on the cable now: an older reading is stale.
            self.volumes.remove(&app);
            let sound = self.sounds.get(&app).copied().unwrap_or_default();
            // Changes not handed back yet since it was last here are newer than what Windows says.
            let back = if picked { self.owed_back.remove(&app).unwrap_or_default() } else { Back::default() };
            if !picked {
                self.no_whisper.clear();
                self.route_errors.clear();
            }
            self.routed.push(Routed {
                app: app.clone(),
                at: self.now,
                picked,
                whisper: None,
                joining: None,
                polled_at: 0,
                absent: false,
                // A record left by a crash holds the real level: what Windows says may be a whisper.
                level: if picked { back.level.or(self.records.whispering.get(&app).copied()).or(sound.level) } else { None },
                level_changed: back.level.is_some(),
                muted: if picked { back.muted.or(sound.muted) } else { None },
                mute_changed: back.muted.is_some(),
                mute_set: false,
                matched: false,
            });
            if picked && self.up {
                self.join(&app);
            }
        } else {
            let what = if picked { self.name_of(&app) } else { "the music".to_string() };
            let error = if result.why.is_empty() {
                format!("Couldn't send {what} through VB-CABLE.")
            } else {
                format!("Couldn't send {what} through VB-CABLE: {}", result.why)
            };
            if picked && self.route_errors.get(&app) != Some(&error) {
                log(&error);
            }
            self.route_errors.insert(app.clone(), error);
            self.retry_at.insert(app, self.now + RETRY_MS);
        }
    }

    fn on_restored(&mut self, result: RouteResult) {
        // n is 0 when the player isn't running or has no sound yet: it's tried again later.
        let whispering = self.routed.iter().any(|r| r.app == result.app && r.whisper.is_some());
        if result.n == 0 || whispering || self.is_restoring(&result.app) {
            return;
        }
        self.save_whispering(&result.app, None);
        self.give_back_at.remove(&result.app);
    }

    fn on_unrouted(&mut self, result: RouteResult) {
        if self.pending.is_some_and(|p| p.kind == PendingKind::Unroute) {
            self.pending = None;
        }
        let before = self.records.routed_apps.len();
        // "*": everything routed in this run.
        let all = result.app == "*";
        let mut undone = Vec::new();
        for routed in std::mem::take(&mut self.routed) {
            if all || routed.app == result.app {
                undone.push(routed.app.clone());
                self.took_off(routed);
            } else {
                self.routed.push(routed);
            }
        }
        if !all {
            if result.n > 0 || result.exited {
                if !undone.contains(&result.app) {
                    undone.push(result.app.clone());
                }
            } else {
                // Nothing of it runs: it stays listed, and is undone when it shows up.
                undone.clear();
                self.undo_at.remove(&result.app);
            }
        }
        for app in &result.failed {
            log(&format!("Windows didn't let {app} go back to the normal output, trying again"));
            undone.retain(|undone| undone != app);
            if !self.records.routed_apps.contains(app) {
                self.records.routed_apps.push(app.clone());
            }
            self.undo_at.entry(app.clone()).or_insert(Due { at: self.now + TICK_MS, wait: TICK_MS });
        }
        for app in &undone {
            self.undo_at.remove(app);
        }
        self.records.routed_apps.retain(|app| !undone.contains(app));
        self.records_changed |= self.records.routed_apps.len() != before || !result.failed.is_empty();
    }

    /// An app went off the cable: its volume there goes back (see update_whispers), and what the
    /// user changed meanwhile goes to its other sessions.
    fn took_off(&mut self, routed: Routed) {
        let now = self.now;
        // What was read came from the cable.
        self.volumes.remove(&routed.app);
        if let Some(whisper) = &routed.whisper {
            self.restoring.push(Restoring { app: routed.app.clone(), level: whisper.level, at: now });
        }
        if routed.level_changed || routed.mute_changed {
            let back = Back {
                level: routed.level.filter(|_| routed.level_changed),
                muted: routed.muted.filter(|_| routed.mute_changed),
                since: now,
                next: now,
            };
            self.owed_back.insert(routed.app, back);
        }
    }

    /// Apps an earlier run routed and couldn't undo (it crashed, or the app was closed while
    /// routed): undone as soon as they're running. `seen` limits it to apps that just showed up.
    fn undo_leftovers(&mut self, seen: Option<&[String]>) {
        for app in self.records.routed_apps.clone() {
            if self.is_routed(&app) || self.intents.contains_key(&app) || seen.is_some_and(|seen| !seen.contains(&app)) {
                continue;
            }
            let result = self.backend.unroute(&app);
            self.events.push_back(Event::Unrouted(result));
        }
    }

    // --- helpers --------------------------------------------------------------------------------

    fn stop_now(&mut self) {
        if !self.routed.is_empty() || !self.pipeline_wanted {
            return;
        }
        self.pipeline_wanted = false;
        self.pipeline_running = false;
        self.applied_makeup = 1.0;
        self.send_pipeline(PipelineRequest::default());
    }

    fn send_pipeline(&mut self, request: PipelineRequest) {
        if self.request == Some(request) {
            return;
        }
        self.request = Some(request);
        self.request_changed = true;
        if request.run && request.makeup > MAKEUP_OFF {
            self.loud_armed = true;
        }
    }

    fn name_of(&self, app: &str) -> String {
        self.names.get(app).cloned().unwrap_or_else(|| if is_exe_id(app) { exe_name(app) } else { app.to_string() })
    }

    /// "Opera", "Opera and Discord" or "Opera and 2 more".
    fn active(&self) -> Option<String> {
        if !self.pipeline_running {
            return None;
        }
        let mut apps: Vec<&str> = self.routed.iter().filter(|r| !r.absent).map(|r| r.app.as_str()).collect();
        // In the order they were picked: joining and leaving doesn't shuffle them.
        apps.sort_by_key(|app| self.eq.apps.iter().position(|picked| picked == app));
        match apps[..] {
            [] => None,
            [one] => Some(self.name_of(one)),
            [one, two] => Some(format!("{} and {}", self.name_of(one), self.name_of(two))),
            [one, ..] => Some(format!("{} and {} more", self.name_of(one), apps.len() - 1)),
        }
    }

    /// Why an app couldn't be routed. With picked apps, only while none is on the cable: one that
    /// refuses doesn't hide that the others are equalized.
    fn route_error(&self) -> Option<String> {
        let picked = self.picked_apps();
        if picked.is_empty() {
            return self.app.as_ref().and_then(|app| self.route_errors.get(app)).or_else(|| self.route_errors.values().next()).cloned();
        }
        if !self.routed.is_empty() {
            return None;
        }
        picked.iter().find_map(|app| self.route_errors.get(app)).cloned()
    }

    fn compute_status(&self) -> MusicEqStatus {
        let cable = self.cable.id.is_some();
        let mut error = self.install_error.clone().or_else(|| self.pipeline_error.clone()).or_else(|| self.route_error());
        if error.is_none() && cable && !self.cable.routing {
            error = Some(if self.cable.why.is_empty() {
                "Windows won't let apps move another app's sound.".to_string()
            } else {
                format!("Windows won't let apps move another app's sound: {}", self.cable.why)
            });
        }
        let active = self.active();
        MusicEqStatus {
            cable,
            routing: self.cable.routing,
            installing: self.installing,
            restart_pending: !cable && self.records.cable_installed_at.is_some_and(|at| self.booted_at_unix_ms < at),
            active,
            boost_available: cable && self.cable.routing,
            error,
        }
    }

    fn publish(&mut self) {
        let next = self.compute_status();
        if next != self.status {
            self.status = next;
            self.status_changed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "Spotify.exe";
    const CABLE: &str = "{0.0.0.00000000}.{cable}";

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Route(String),
        Unroute(String),
        Whisper(String, f32),
        Restore(String, f32),
        Mute(String, bool),
        Elsewhere(String, Option<f32>, Option<bool>),
    }

    /// Windows as a few fields: which apps run, and whether a route works. It also keeps each
    /// app's volume on the cable and elsewhere, for the tests with several apps.
    struct Fake {
        calls: Vec<Call>,
        running: Vec<String>,
        route_fails: bool,
        /// What's on the cable now.
        routed: Vec<String>,
        /// Apps whose route Windows refuses, and whose route it won't undo.
        refuse: Vec<String>,
        stuck: Vec<String>,
        /// Still heard on the cable after going back.
        sounding: Vec<String>,
        playing: Vec<String>,
        /// Volumes on the cable (what Windows remembers there) and elsewhere, and mutes.
        cable: HashMap<String, f32>,
        speakers: HashMap<String, f32>,
        cable_muted: HashMap<String, bool>,
        muted: HashMap<String, bool>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                calls: Vec::new(),
                running: vec![APP.to_string()],
                route_fails: false,
                routed: Vec::new(),
                refuse: Vec::new(),
                stuck: Vec::new(),
                sounding: Vec::new(),
                playing: Vec::new(),
                cable: HashMap::new(),
                speakers: HashMap::new(),
                cable_muted: HashMap::new(),
                muted: HashMap::new(),
            }
        }

        fn runs(&self, app: &str) -> bool {
            self.running.iter().any(|a| a == app)
        }

        fn sound(&self, app: &str) -> Sound {
            if !self.runs(app) {
                return Sound::default();
            }
            let on_cable = self.routed.iter().any(|a| a == app);
            Sound {
                playing: self.playing.iter().any(|a| a == app),
                level: Some(self.speakers.get(app).copied().unwrap_or(1.0)),
                muted: Some(self.muted.get(app).copied().unwrap_or(false)),
                cable: on_cable.then(|| self.cable.get(app).copied().unwrap_or(1.0)),
                cable_muted: on_cable.then(|| self.cable_muted.get(app).copied().unwrap_or(false)),
            }
        }
    }

    impl Backend for Fake {
        fn route(&mut self, app: &str, endpoint: &str) -> RouteResult {
            assert_eq!(endpoint, CABLE);
            self.calls.push(Call::Route(app.into()));
            if self.route_fails || !self.runs(app) || self.refuse.iter().any(|a| a == app) {
                return RouteResult { app: app.into(), n: 0, why: "refused".into(), ..RouteResult::default() };
            }
            if !self.routed.iter().any(|a| a == app) {
                self.routed.push(app.into());
            }
            RouteResult { app: app.into(), n: 2, ..RouteResult::default() }
        }
        fn unroute(&mut self, app: &str) -> RouteResult {
            self.calls.push(Call::Unroute(app.into()));
            let stuck = |a: &String| self.stuck.contains(a);
            if app == "*" {
                let failed: Vec<String> = self.routed.iter().filter(|a| stuck(a)).cloned().collect();
                let before = self.routed.len();
                self.routed.retain(|a| failed.contains(a));
                return RouteResult { app: app.into(), n: before - self.routed.len(), failed, ..RouteResult::default() };
            }
            if self.stuck.iter().any(|a| a == app) {
                return RouteResult { app: app.into(), failed: vec![app.into()], ..RouteResult::default() };
            }
            self.routed.retain(|a| a != app);
            RouteResult { app: app.into(), n: usize::from(self.runs(app)), ..RouteResult::default() }
        }
        fn whisper(&mut self, app: &str, level: f32, cable: &str) -> usize {
            assert_eq!(cable, CABLE);
            self.calls.push(Call::Whisper(app.into(), level));
            if self.routed.iter().any(|a| a == app) {
                self.cable.insert(app.into(), level);
            }
            1
        }
        fn restore(&mut self, app: &str, level: f32, _cable: &str) -> usize {
            self.calls.push(Call::Restore(app.into(), level));
            if !self.runs(app) {
                return 0;
            }
            self.cable.insert(app.into(), level);
            if self.speakers.get(app).is_some_and(|l| *l <= WHISPER_CEILING) {
                self.speakers.insert(app.into(), level);
            }
            2
        }
        fn sounding(&mut self, app: &str, _cable: &str) -> bool {
            self.sounding.iter().any(|a| a == app)
        }
        fn mute(&mut self, app: &str, muted: bool, _cable: &str) {
            self.calls.push(Call::Mute(app.into(), muted));
            self.cable_muted.insert(app.into(), muted);
        }
        fn set_elsewhere(&mut self, app: &str, level: Option<f32>, muted: Option<bool>, _cable: &str) -> usize {
            self.calls.push(Call::Elsewhere(app.into(), level, muted));
            if !self.runs(app) {
                return 0;
            }
            if let Some(level) = level {
                self.speakers.insert(app.into(), level);
            }
            if let Some(muted) = muted {
                self.muted.insert(app.into(), muted);
            }
            1
        }
    }

    fn cable(bits: u32) -> CableInfo {
        CableInfo { id: Some(CABLE.into()), routing: true, bits, why: String::new() }
    }

    /// A controller with VB-CABLE (24-bit) and the EQ on in music mode, started at t = 1000.
    fn controller(records: Records) -> Controller<Fake> {
        let mut c = Controller::new(Fake::new(), records, 1000, 0);
        c.start(cable(24), 1000);
        c.set_eq(&EqSettings::default(), &HashMap::new(), 1000);
        c
    }

    /// Plays the shown player and lets the pipeline come up: the player gets routed.
    fn playing_and_routed(c: &mut Controller<Fake>, volume: f32) -> u64 {
        c.set_session(Some(APP), Some("Spotify"), true, 1000);
        c.set_volume_reading(APP, Some(volume), 1000);
        let request = c.take_request().expect("pipeline asked to start");
        assert!(request.run);
        c.observe_pipeline(true, None, false, 1100);
        assert_eq!(c.routed_app(), Some(APP));
        // The reading from before the route went stale: a new one, from the cable.
        assert!(c.wants_volume());
        c.set_volume_reading(APP, Some(volume), 1100);
        1100
    }

    fn calls(c: &mut Controller<Fake>) -> Vec<Call> {
        std::mem::take(&mut c.backend.calls)
    }

    #[test]
    fn pipeline_first_then_route() {
        let mut c = controller(Records::default());
        c.set_session(Some(APP), Some("Spotify"), true, 1000);
        // The pipeline is asked to start, but nothing is routed until it runs.
        let request = c.take_request().unwrap();
        assert_eq!(request, PipelineRequest { run: true, equalize: true, boost: 1.0, makeup: 1.0, ceiling: 1.0 });
        assert!(calls(&mut c).is_empty());
        c.observe_pipeline(true, None, false, 1050);
        assert_eq!(calls(&mut c), vec![Call::Route(APP.into())]);
        assert_eq!(c.records().routed_apps, vec![APP.to_string()]);
        assert!(c.take_records_changed());
        assert_eq!(c.status().active.as_deref(), Some("Spotify"));
    }

    #[test]
    fn nothing_without_cable_eq_or_boost() {
        // EQ off and no boost: nothing to do.
        let mut c = controller(Records::default());
        c.set_eq(&EqSettings { enabled: false, ..EqSettings::default() }, &HashMap::new(), 1000);
        c.set_session(Some(APP), None, true, 1000);
        assert_eq!(c.take_request(), None);
        // Device mode doesn't use the cable either.
        c.set_eq(&EqSettings { target: EqTarget::Device, ..EqSettings::default() }, &HashMap::new(), 1000);
        assert_eq!(c.take_request(), None);
        // A boost alone does.
        let boosts = HashMap::from([(APP.to_string(), 1.5)]);
        c.set_eq(&EqSettings { enabled: false, ..EqSettings::default() }, &boosts, 1000);
        let request = c.take_request().unwrap();
        assert!(request.run && !request.equalize && request.boost == 1.5);

        // No cable: nothing.
        let mut c = Controller::new(Fake::new(), Records::default(), 0, 0);
        c.start(CableInfo::default(), 0);
        c.set_session(Some(APP), None, true, 0);
        assert_eq!(c.take_request(), None);
        assert!(!c.status().boost_available);
    }

    #[test]
    fn whisper_waits_for_the_route_to_settle_then_confirms() {
        let mut c = controller(Records::default());
        let t = playing_and_routed(&mut c, 0.8);
        calls(&mut c);
        // Too soon after the route: the new session on the cable may not be there yet.
        c.timer(t + 400);
        assert!(calls(&mut c).is_empty());
        c.timer(t + ROUTE_SETTLE_MS + 10);
        assert_eq!(calls(&mut c), vec![Call::Whisper(APP.into(), QUIET_LEVEL)]);
        assert_eq!(c.records().whispering.get(APP), Some(&0.8));
        assert_eq!(c.whisper_level(APP), Some(0.8));
        // No make-up gain until Windows reports the player down, and settled.
        assert_eq!(c.request().unwrap().makeup, 1.0);
        c.set_volume_reading(APP, Some(0.01), t + ROUTE_SETTLE_MS + 100);
        assert_eq!(c.take_request(), None);
        c.timer(t + ROUTE_SETTLE_MS + 10 + SETTLE_MS + 10);
        let request = c.take_request().unwrap();
        assert!((request.makeup - 80.0).abs() < 1e-3, "{request:?}");
        assert!((request.ceiling - QUIET_LEVEL * CEILING_RATIO).abs() < 1e-6);
    }

    #[test]
    fn sixteen_bit_cable_whispers_at_five_percent() {
        let mut c = Controller::new(Fake::new(), Records::default(), 1000, 0);
        c.start(cable(16), 1000);
        c.set_eq(&EqSettings::default(), &HashMap::new(), 1000);
        let t = playing_and_routed(&mut c, 0.5);
        calls(&mut c);
        c.timer(t + 1000);
        assert_eq!(calls(&mut c), vec![Call::Whisper(APP.into(), QUIET_LEVEL_16_BIT)]);
        c.set_volume_reading(APP, Some(0.05), t + 1100);
        c.timer(t + 1400);
        assert!((c.take_request().unwrap().makeup - 10.0).abs() < 1e-3);
    }

    #[test]
    fn crash_record_and_low_level_keep_the_real_volume() {
        // A record from a crash holds the real level, though Windows says 1%. Spotify wasn't
        // running at the start, so its volume couldn't be given back yet.
        let records = Records { whispering: HashMap::from([(APP.to_string(), 0.6)]), ..Records::default() };
        let mut fake = Fake::new();
        fake.running.clear();
        let mut c = Controller::new(fake, records, 1000, 0);
        c.start(cable(24), 1000);
        c.set_eq(&EqSettings::default(), &HashMap::new(), 1000);
        c.backend.running.push(APP.into());
        let t = playing_and_routed(&mut c, 0.01);
        c.timer(t + 1000);
        assert_eq!(c.whisper_level(APP), Some(0.6));

        // No record and a level that low: a whisper never given back. 100%, not 1%.
        let mut c = controller(Records::default());
        let t = playing_and_routed(&mut c, 0.01);
        c.timer(t + 1000);
        assert_eq!(c.whisper_level(APP), Some(1.0));
    }

    #[test]
    fn whisper_is_resent_until_windows_reports_it() {
        let mut c = controller(Records::default());
        let t = playing_and_routed(&mut c, 0.8);
        c.timer(t + 1000);
        calls(&mut c);
        // Windows still says 80%: resent after RESEND_MS, then at most every VOLUME_RETRY_MS.
        c.set_volume_reading(APP, Some(0.8), t + 1500);
        assert!(calls(&mut c).is_empty());
        c.set_volume_reading(APP, Some(0.8), t + 1000 + VOLUME_RETRY_MS + 10);
        assert_eq!(calls(&mut c), vec![Call::Whisper(APP.into(), QUIET_LEVEL)]);
        c.set_volume_reading(APP, Some(0.8), t + 1000 + VOLUME_RETRY_MS + 500);
        assert!(calls(&mut c).is_empty());
        // Still no make-up gain.
        assert!(c.request().unwrap().makeup <= 1.0);
    }

    /// Routed, whispering and confirmed: returns the time.
    fn confirmed(c: &mut Controller<Fake>) -> u64 {
        let t = playing_and_routed(c, 0.8);
        c.timer(t + 1000);
        c.set_volume_reading(APP, Some(0.01), t + 1100);
        c.timer(t + 1300);
        assert!(c.take_request().unwrap().makeup > 1.0);
        calls(c);
        t + 1300
    }

    #[test]
    fn turned_up_in_the_mixer_drops_the_makeup_and_whispers_again() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        c.set_volume_reading(APP, Some(0.5), t + 100);
        assert_eq!(c.take_request().unwrap().makeup, 1.0);
        assert_eq!(calls(&mut c), vec![Call::Whisper(APP.into(), QUIET_LEVEL)]);
        // The volume the user chose stays.
        assert_eq!(c.whisper_level(APP), Some(0.8));
    }

    #[test]
    fn three_loud_reports_leave_the_volume_alone() {
        let mut c = controller(Records::default());
        let mut t = confirmed(&mut c);
        for strike in 1..=3 {
            c.observe_pipeline(true, None, true, t);
            if strike < 3 {
                // Turned down again, and the make-up gain only once it settled again.
                assert_eq!(calls(&mut c), vec![Call::Whisper(APP.into(), QUIET_LEVEL)]);
                assert_eq!(c.take_request().unwrap().makeup, 1.0);
                c.observe_pipeline(true, None, false, t + 10);
                c.set_volume_reading(APP, Some(0.01), t + 10);
                c.timer(t + SETTLE_AFTER_LOUD_MS + 20);
                assert!(c.take_request().unwrap().makeup > 1.0);
                t += SETTLE_AFTER_LOUD_MS + 100;
            }
        }
        // Third strike: no more whisper; its volume goes back, the record goes once done.
        assert_eq!(c.whisper_level(APP), None);
        assert!(calls(&mut c).contains(&Call::Restore(APP.into(), 0.8)));
        assert!(c.records().whispering.is_empty());
        // And it isn't turned down again while it stays on the cable.
        c.timer(t + 5000);
        assert!(!calls(&mut c).iter().any(|call| matches!(call, Call::Whisper(..))));
    }

    #[test]
    fn set_volume_while_whispering_moves_the_makeup_only() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        assert!(c.set_whisper_level(APP, 0.4, t));
        assert!((c.take_request().unwrap().makeup - 40.0).abs() < 1e-3);
        assert_eq!(c.records().whispering.get(APP), Some(&0.4));
        assert!(calls(&mut c).is_empty());
        assert!(!c.set_whisper_level("chrome.exe", 0.4, t));
    }

    #[test]
    fn pause_grace_then_makeup_off_unroute_give_back_and_stop_in_order() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        c.set_session(Some(APP), Some("Spotify"), false, t);
        // A short pause changes nothing.
        c.timer(t + PAUSE_GRACE_MS - 100);
        assert!(calls(&mut c).is_empty());
        assert!(c.request().unwrap().makeup > 1.0);
        // After the grace: make-up gain off first...
        c.timer(t + PAUSE_GRACE_MS + 10);
        let request = c.take_request().unwrap();
        assert!(request.run && request.makeup == 1.0);
        // ...then off the cable, and the volume back once no make-up gain can reach it.
        let done = calls(&mut c);
        assert_eq!(done, vec![Call::Unroute("*".into()), Call::Restore(APP.into(), 0.8)]);
        assert!(c.records().whispering.is_empty());
        assert!(c.records().routed_apps.is_empty());
        // The pipeline stops a moment later.
        let at = c.wake_at().unwrap();
        assert!(at <= t + PAUSE_GRACE_MS + 10 + STOP_DELAY_MS);
        c.timer(t + PAUSE_GRACE_MS + 10 + STOP_DELAY_MS);
        assert!(!c.take_request().unwrap().run);
    }

    #[test]
    fn closed_player_gets_its_volume_back_when_it_shows_up() {
        let records = Records { whispering: HashMap::from([("chrome.exe".to_string(), 0.7)]), ..Records::default() };
        let mut c = Controller::new(Fake::new(), records, 0, 0);
        c.start(cable(24), 0);
        // Not running: tried at once, then after 5 s, 10 s, 20 s...
        assert_eq!(calls(&mut c), vec![Call::Restore("chrome.exe".into(), 0.7)]);
        c.timer(4000);
        assert!(calls(&mut c).is_empty());
        c.timer(5000);
        assert_eq!(calls(&mut c).len(), 1);
        c.timer(14_000);
        assert!(calls(&mut c).is_empty());
        c.timer(15_000);
        assert_eq!(calls(&mut c).len(), 1);
        assert_eq!(c.records().whispering.get("chrome.exe"), Some(&0.7));
        // It starts: no waiting for the next try.
        c.backend.running.push("chrome.exe".into());
        c.apps_seen(&["chrome.exe".to_string()], 16_000);
        assert_eq!(calls(&mut c), vec![Call::Restore("chrome.exe".into(), 0.7)]);
        assert!(c.records().whispering.is_empty());
        assert!(c.take_records_changed());
    }

    #[test]
    fn leftover_routes_are_undone_when_the_app_runs() {
        let records = Records { routed_apps: vec![APP.to_string(), "chrome.exe".to_string()], ..Records::default() };
        let mut c = Controller::new(Fake::new(), records, 0, 0);
        c.start(cable(24), 0);
        let done = calls(&mut c);
        assert!(done.contains(&Call::Unroute(APP.into())) && done.contains(&Call::Unroute("chrome.exe".into())));
        // Spotify runs and was sent back; Chrome doesn't run and stays listed.
        assert_eq!(c.records().routed_apps, vec!["chrome.exe".to_string()]);
        c.backend.running.push("chrome.exe".into());
        c.apps_seen(&["chrome.exe".to_string()], 100);
        assert!(c.records().routed_apps.is_empty());
    }

    #[test]
    fn pipeline_failure_unroutes_and_retries_later() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        c.observe_pipeline(false, Some("CABLE Output went away"), false, t);
        let done = calls(&mut c);
        assert_eq!(done[0], Call::Unroute("*".into()));
        assert!(done.contains(&Call::Restore(APP.into(), 0.8)), "{done:?}");
        assert_eq!(c.routed_app(), None);
        assert_eq!(c.status().error.as_deref(), Some("CABLE Output went away"));
        // Asked again only after RETRY_MS.
        c.take_request();
        c.timer(t + 1000);
        assert_eq!(c.take_request(), None);
        c.timer(t + RETRY_MS + 10);
        assert!(c.take_request().unwrap().run);
    }

    #[test]
    fn failed_route_shows_an_error_and_retries() {
        let mut c = controller(Records::default());
        c.backend.route_fails = true;
        c.set_session(Some(APP), None, true, 1000);
        c.observe_pipeline(true, None, false, 1000);
        assert_eq!(calls(&mut c), vec![Call::Route(APP.into())]);
        assert!(c.status().error.as_deref().unwrap().contains("refused"));
        c.timer(1000 + RETRY_MS - 10);
        assert!(calls(&mut c).is_empty());
        c.backend.route_fails = false;
        c.timer(1000 + RETRY_MS + 10);
        assert_eq!(calls(&mut c), vec![Call::Route(APP.into())]);
        assert_eq!(c.status().error, None);
    }

    #[test]
    fn another_player_waits_until_the_makeup_is_off() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        c.backend.running.push("chrome.exe".into());
        c.set_session(Some("chrome.exe"), Some("Chrome"), true, t);
        // Nothing moves until the pipeline has the make-up gain off.
        assert!(calls(&mut c).is_empty());
        assert_eq!(c.take_request().unwrap().makeup, 1.0);
        c.timer(t + 10);
        let done = calls(&mut c);
        // Spotify's volume goes back (the make-up gain went off first), then Chrome is routed.
        let restore = done.iter().position(|call| *call == Call::Restore(APP.into(), 0.8)).unwrap();
        let route = done.iter().position(|call| *call == Call::Route("chrome.exe".into())).unwrap();
        assert!(restore < route, "{done:?}");
        assert_eq!(c.request().unwrap().makeup, 1.0);
        assert_eq!(c.routed_app(), Some("chrome.exe"));
        assert_eq!(c.records().routed_apps, vec!["chrome.exe".to_string()]);
    }

    #[test]
    fn quit_gives_everything_back() {
        let records = Records { whispering: HashMap::from([("chrome.exe".to_string(), 0.3)]), ..Records::default() };
        let mut c = controller(records);
        c.backend.running.push("chrome.exe".into());
        let t = confirmed(&mut c);
        c.shut_down(t + 10);
        assert!(!c.take_request().unwrap().run);
        let done = calls(&mut c);
        assert_eq!(done[0], Call::Unroute("*".into()));
        assert!(done.contains(&Call::Restore(APP.into(), 0.8)));
        assert!(c.records().whispering.is_empty() && c.records().routed_apps.is_empty(), "{:?}", c.records());
    }

    #[test]
    fn quit_while_playing_routes_nothing_again() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        c.shut_down(t + 10);
        calls(&mut c);
        // The worker still hands the pipeline its stop, with the music playing and the EQ on:
        // none of that may put the player back on the cable.
        c.take_request();
        c.timer(t + 20);
        c.observe_pipeline(true, None, false, t + 30);
        c.observe_pipeline(false, None, false, t + 40);
        c.timer(t + 60_000);
        assert_eq!(calls(&mut c), vec![]);
        assert!(c.records().routed_apps.is_empty(), "{:?}", c.records());
        assert!(!c.request().is_some_and(|request| request.run));
    }

    #[test]
    fn quit_keeps_records_it_could_not_finish() {
        let mut c = controller(Records::default());
        let t = confirmed(&mut c);
        // Spotify closed just before the quit: its record stays for the next run.
        c.backend.running.clear();
        c.shut_down(t);
        assert_eq!(c.records().whispering.get(APP), Some(&0.8));
    }

    #[test]
    fn exited_app_is_routed_again_when_it_plays() {
        let mut c = controller(Records::default());
        let t = playing_and_routed(&mut c, 0.8);
        calls(&mut c);
        c.app_exited(APP, t + 10);
        // One of its processes quit; the shown one still plays, so it goes back on the cable.
        assert_eq!(calls(&mut c), vec![Call::Route(APP.into())]);
        assert_eq!(c.routed_app(), Some(APP));
    }

    #[test]
    fn restart_pending_after_install() {
        let mut c = Controller::new(Fake::new(), Records::default(), 0, 5_000);
        c.start(CableInfo::default(), 0);
        c.install_started(0);
        assert!(c.status().installing);
        c.install_done(Ok(()), 9_000, 10);
        assert!(c.status().restart_pending && !c.status().installing);
        assert_eq!(c.records().cable_installed_at, Some(9_000));
        c.set_cable(cable(24), 20);
        assert!(!c.status().restart_pending);
        c.install_done(Err("Installation was cancelled.".into()), 0, 30);
        assert_eq!(c.status().error.as_deref(), Some("Installation was cancelled."));
    }

    #[test]
    fn stop_is_cancelled_when_it_plays_again() {
        let mut c = controller(Records::default());
        c.set_eq(&EqSettings::default(), &HashMap::new(), 1000);
        c.set_session(Some(APP), None, true, 1000);
        c.take_request();
        // Switched to device mode: the pipeline stops after the delay unless wanted again.
        c.set_eq(&EqSettings { target: EqTarget::Device, ..EqSettings::default() }, &HashMap::new(), 1100);
        c.set_eq(&EqSettings::default(), &HashMap::new(), 1200);
        c.timer(1100 + STOP_DELAY_MS + 10);
        assert_eq!(c.take_request(), None);
    }

    // --- several apps (EqTarget::Apps) ---------------------------------------------------------

    const OPERA: &str = "opera.exe";
    const DISCORD: &str = "discord.exe";
    const GAME: &str = "game.exe";

    fn apps_eq(apps: &[&str]) -> EqSettings {
        EqSettings { target: EqTarget::Apps, apps: apps.iter().map(|a| a.to_string()).collect(), ..EqSettings::default() }
    }

    /// The EQ on for these apps (with their levels), all running and playing, at t = 1000.
    fn apps_controller(apps: &[(&str, f32)]) -> Controller<Fake> {
        let mut fake = Fake::new();
        for (app, level) in apps {
            fake.running.push(app.to_string());
            fake.playing.push(app.to_string());
            fake.speakers.insert(app.to_string(), *level);
        }
        let mut c = Controller::new(fake, Records::default(), 1000, 0);
        c.start(cable(24), 1000);
        let names: Vec<&str> = apps.iter().map(|(app, _)| *app).collect();
        c.set_eq(&apps_eq(&names), &HashMap::new(), 1000);
        c
    }

    /// How loud an app comes out now: through the overlay while it's on the cable, else
    /// straight. 0 when silent.
    fn heard(c: &Controller<Fake>, app: &str) -> f32 {
        let fake = &c.backend;
        if !fake.runs(app) || !fake.playing.iter().any(|a| a == app) {
            return 0.0;
        }
        if fake.routed.iter().any(|a| a == app) {
            if fake.cable_muted.get(app) == Some(&true) {
                return 0.0;
            }
            let level = fake.cable.get(app).copied().unwrap_or(1.0);
            return match c.request() {
                // Louder than the ceiling: the pipeline drops its make-up gain at once.
                Some(request) if request.run && level > request.ceiling => level,
                Some(request) if request.run => level * request.makeup,
                _ => 0.0,
            };
        }
        if fake.muted.get(app) == Some(&true) { 0.0 } else { fake.speakers.get(app).copied().unwrap_or(1.0) }
    }

    /// What the user set for an app: its level on the overlay while it's turned down, else in
    /// the mixer elsewhere.
    fn chosen(c: &Controller<Fake>, app: &str) -> f32 {
        c.whisper_level(app).unwrap_or_else(|| c.backend.speakers.get(app).copied().unwrap_or(1.0))
    }

    /// Does the worker's part every 25 ms from `from` to `to`: reads the apps' sound (and the
    /// shown player's volume), hands the pipeline its request, runs the timers. Nothing may ever
    /// come out much louder than chosen. Returns the lowest make-up gain seen.
    fn drive(c: &mut Controller<Fake>, from: u64, to: u64) -> f32 {
        let mut lowest = f32::MAX;
        let mut t = from;
        while t <= to {
            let sounds: Vec<(String, Sound)> = c.picked_apps().iter().map(|app| (app.clone(), c.backend.sound(app))).collect();
            if !sounds.is_empty() {
                c.set_sounds(&sounds, t);
            }
            if let Some(app) = c.shown_app().map(str::to_string) {
                let fake = &c.backend;
                let on_cable = fake.routed.contains(&app);
                let level = if on_cable { fake.cable.get(&app) } else { fake.speakers.get(&app) };
                let level = level.copied().unwrap_or(1.0);
                c.set_volume_reading(&app, Some(level), t);
            }
            let running = c.request().is_some_and(|request| request.run);
            let loud = c.request().is_some_and(|request| {
                request.makeup > 1.0
                    && c.backend.routed.iter().any(|app| {
                        c.backend.playing.contains(app) && c.backend.cable.get(app).copied().unwrap_or(1.0) > request.ceiling
                    })
            });
            c.observe_pipeline(running, None, loud, t);
            c.take_request();
            c.timer(t);
            for app in c.backend.running.clone() {
                let (heard, chosen) = (heard(c, &app), chosen(c, &app));
                assert!(heard <= chosen * CONFIRMED_RATIO + 0.01, "{app} at {heard} instead of {chosen} at {t}");
            }
            if c.request().is_some_and(|request| request.run) && !c.backend.routed.is_empty() {
                lowest = lowest.min(c.request().unwrap().makeup);
            }
            t += 25;
        }
        lowest
    }

    fn assert_heard_as_chosen(c: &Controller<Fake>, apps: &[&str]) {
        for app in apps {
            let (heard, chosen) = (heard(c, app), chosen(c, app));
            assert!((heard - chosen).abs() < 0.01, "{app} at {heard} instead of {chosen}");
        }
    }

    fn routed_sorted(c: &Controller<Fake>) -> Vec<&str> {
        let mut apps = c.routed_apps();
        apps.sort();
        apps
    }

    /// Everything back as it was: nothing on the cable, every volume on the cable the user's,
    /// nothing left in the records.
    fn assert_all_given_back(c: &Controller<Fake>, levels: &[(&str, f32)]) {
        assert!(c.backend.routed.is_empty(), "{:?}", c.backend.routed);
        assert!(c.records().routed_apps.is_empty() && c.records().whispering.is_empty(), "{:?}", c.records());
        for (app, level) in levels {
            if let Some(on_cable) = c.backend.cable.get(*app) {
                assert!((on_cable - level).abs() < 1e-6, "{app} left at {on_cable} on the cable");
            }
            assert!((c.backend.speakers[*app] - level).abs() < 1e-6, "{app} at {} elsewhere", c.backend.speakers[*app]);
        }
    }

    #[test]
    fn several_apps_go_on_the_cable_together_and_keep_their_levels() {
        let levels = [(OPERA, 0.8), (DISCORD, 0.4), (GAME, 0.6)];
        let mut c = apps_controller(&levels);
        c.backend.playing.retain(|app| app != GAME);
        drive(&mut c, 1000, 4000);
        assert_eq!(routed_sorted(&c), [DISCORD, OPERA]);
        // One make-up gain for the loudest; Discord turned down further, in proportion.
        let request = c.request().unwrap();
        assert!(request.run && request.equalize && (request.makeup - 80.0).abs() < 1e-3, "{request:?}");
        assert!((c.backend.cable[DISCORD] - QUIET_LEVEL / 2.0).abs() < 1e-6);
        assert!((request.ceiling - QUIET_LEVEL * CEILING_RATIO * 2.0).abs() < 1e-6);
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        assert_eq!(c.status().active.as_deref(), Some("Opera and Discord"));
        assert!(c.records().routed_apps.len() == 2 && c.records().whispering.len() == 2);

        // The game starts: it joins without the others' make-up gain going off.
        c.backend.playing.push(GAME.into());
        let lowest = drive(&mut c, 4025, 6000);
        assert!(lowest > 1.0, "the others went quiet while the game joined");
        assert_eq!(routed_sorted(&c), [DISCORD, GAME, OPERA]);
        assert_heard_as_chosen(&c, &[OPERA, DISCORD, GAME]);
        assert_eq!(c.status().active.as_deref(), Some("Opera and 2 more"));

        // Discord stops: it goes back after the pause grace, the others play on.
        c.backend.playing.retain(|app| app != DISCORD);
        let lowest = drive(&mut c, 6025, 6000 + PAUSE_GRACE_MS - 500);
        assert!(lowest > 1.0);
        assert!(c.routed_apps().contains(&DISCORD));
        let lowest = drive(&mut c, 6000 + PAUSE_GRACE_MS, 6000 + PAUSE_GRACE_MS + 3000);
        assert!(lowest > 1.0);
        assert_eq!(routed_sorted(&c), [GAME, OPERA]);
        assert!((c.backend.cable[DISCORD] - 0.4).abs() < 1e-6, "Discord left at a whisper on the cable");
        assert!(!c.records().whispering.contains_key(DISCORD) && !c.records().routed_apps.contains(&DISCORD.to_string()));
        assert_heard_as_chosen(&c, &[OPERA, GAME]);

        // Everything stops: all given back, then the pipeline stops.
        c.backend.playing.clear();
        let t = 7000 + 2 * PAUSE_GRACE_MS;
        drive(&mut c, t, t + 3000);
        assert_all_given_back(&c, &levels);
        assert!(!c.request().unwrap().run);
    }

    #[test]
    fn boosts_are_kept_per_app() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.6)]);
        // Boosts are kept per player id: Opera's media session's.
        let boosts = HashMap::from([("Opera.Browser.Stable".to_string(), 1.5)]);
        c.set_eq(&apps_eq(&[OPERA, DISCORD]), &boosts, 1000);
        drive(&mut c, 1000, 4000);
        let request = c.request().unwrap();
        assert!((request.boost - 1.5).abs() < 1e-6 && (request.makeup - 80.0).abs() < 1e-3, "{request:?}");
        // Discord comes out at 0.6 after Opera's boost: turned down by 0.6 / (0.8 * 1.5).
        let discord = c.backend.cable[DISCORD] * request.makeup * request.boost;
        assert!((discord - 0.6).abs() < 0.01, "{discord}");
        // Before they're turned down there's one boost for both: the smaller.
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.6)]);
        c.set_eq(&apps_eq(&[OPERA, DISCORD]), &boosts, 1000);
        drive(&mut c, 1000, 1200);
        assert_eq!(c.request().unwrap().boost, 1.0);
    }

    #[test]
    fn one_route_refused_doesnt_harm_the_others() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        c.backend.refuse.push(DISCORD.into());
        drive(&mut c, 1000, 1000 + 3 * RETRY_MS);
        assert_eq!(c.routed_apps(), [OPERA]);
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        assert!(c.request().unwrap().makeup > 1.0);
        // Opera is equalized: the status says so, not Discord's error.
        assert_eq!(c.status().error, None);
        assert_eq!(c.status().active.as_deref(), Some("Opera"));
        let tries = c.backend.calls.iter().filter(|call| **call == Call::Route(DISCORD.into())).count();
        assert!(tries >= 2, "tried {tries} times");
        // Discord stops: written down before its route, out again as it never happened.
        assert!(c.records().routed_apps.contains(&DISCORD.to_string()));
        c.backend.playing.retain(|app| app != DISCORD);
        let t = 2000 + 3 * RETRY_MS + PAUSE_GRACE_MS;
        drive(&mut c, t, t + 1000);
        assert_eq!(c.records().routed_apps, vec![OPERA.to_string()]);
    }

    #[test]
    fn written_down_before_routed() {
        let mut c = apps_controller(&[(OPERA, 0.8)]);
        c.set_sounds(&[(OPERA.to_string(), c.backend.sound(OPERA))], 1000);
        c.observe_pipeline(true, None, false, 1000);
        // In the records (saved at once) before anything is routed.
        assert_eq!(c.records().routed_apps, vec![OPERA.to_string()]);
        assert!(c.backend.routed.is_empty());
        c.timer(1000 + RECORD_FIRST_MS);
        assert_eq!(c.backend.routed, vec![OPERA.to_string()]);
    }

    #[test]
    fn level_changed_while_whispering() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 4000);
        // Discord down: only how far it's turned down changes, Opera stays as it was.
        assert!(c.set_whisper_level(DISCORD, 0.2, 4000));
        drive(&mut c, 4000, 4500);
        assert_eq!(c.whisper_level(DISCORD), Some(0.2));
        assert_eq!(c.records().whispering.get(DISCORD), Some(&0.2));
        assert!((c.request().unwrap().makeup - 80.0).abs() < 1e-3);
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        // Opera (the loudest) set through its player's id: the make-up gain follows, Discord
        // stays where it is.
        assert!(c.set_whisper_level("Opera.Browser.Stable", 0.3, 4500));
        drive(&mut c, 4500, 5000);
        assert_eq!(c.whisper_level(OPERA), Some(0.3));
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        // Discord made the loudest: now it leads.
        assert!(c.set_whisper_level(DISCORD, 0.9, 5000));
        drive(&mut c, 5000, 5500);
        assert!((c.request().unwrap().makeup - 90.0).abs() < 1e-3);
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        // Unpicked: back on the speakers at the level chosen on the overlay, and muted there too,
        // as it was muted on the overlay.
        c.note_muted(DISCORD, true);
        c.backend.cable_muted.insert(DISCORD.into(), true);
        c.set_eq(&apps_eq(&[OPERA]), &HashMap::new(), 5500);
        drive(&mut c, 5500, 7000);
        assert_eq!(c.backend.speakers[DISCORD], 0.9);
        assert_eq!(c.backend.muted.get(DISCORD), Some(&true));
        assert_eq!(c.backend.cable[DISCORD], 0.9);
        assert_heard_as_chosen(&c, &[OPERA]);
    }

    #[test]
    fn unpicked_goes_back_at_once_and_its_cable_volume_once_it_is_gone_from_there() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 4000);
        // Its sound takes a moment to leave the cable: its volume there waits for that.
        c.backend.sounding.push(DISCORD.into());
        c.set_eq(&apps_eq(&[OPERA]), &HashMap::new(), 4000);
        let lowest = drive(&mut c, 4000, 4300);
        assert!(lowest > 1.0, "Opera went quiet");
        assert_eq!(c.routed_apps(), [OPERA]);
        assert!(!c.backend.routed.contains(&DISCORD.to_string()));
        assert!(c.backend.cable[DISCORD] < 0.01);
        assert_eq!(c.records().whispering.get(DISCORD), Some(&0.4));
        c.backend.sounding.clear();
        drive(&mut c, 4325, 4500);
        assert_eq!(c.backend.cable[DISCORD], 0.4);
        assert!(!c.records().whispering.contains_key(DISCORD) && !c.records().routed_apps.contains(&DISCORD.to_string()));
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
    }

    #[test]
    fn mute_goes_along_to_the_cable() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        c.backend.muted.insert(DISCORD.into(), true);
        // The cable remembers it unmuted: it must not be heard there.
        c.backend.cable_muted.insert(DISCORD.into(), false);
        drive(&mut c, 1000, 4000);
        assert_eq!(c.backend.cable_muted.get(DISCORD), Some(&true));
        assert_eq!(heard(&c, DISCORD), 0.0);
        assert!(!c.backend.calls.iter().any(|call| matches!(call, Call::Elsewhere(..))));
    }

    #[test]
    fn one_that_cant_be_turned_down_leaves_everyone_alone() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 2500);
        // Discord sets its own volume back to where it had it, whatever it's told.
        let mut t = 2500;
        while t < 9000 {
            c.backend.cable.insert(DISCORD.into(), 0.4);
            drive(&mut c, t, t + 100);
            t += 125;
        }
        // Nobody is turned down any more, nobody is silent.
        assert!(c.request().unwrap().makeup <= 1.0);
        assert_eq!(routed_sorted(&c), [DISCORD, OPERA]);
        assert_eq!(c.backend.cable[OPERA], 0.8);
        assert!(c.records().whispering.is_empty());
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
    }

    #[test]
    fn crash_records_for_several_apps_are_undone() {
        let levels = [(OPERA, 0.8), (DISCORD, 0.4)];
        let mut c = apps_controller(&levels);
        drive(&mut c, 1000, 4000);
        let records = c.records().clone();
        assert_eq!(records.routed_apps.len(), 2);
        assert_eq!(records.whispering, HashMap::from([(OPERA.to_string(), 0.8), (DISCORD.to_string(), 0.4)]));
        // The overlay is gone: Windows keeps everything as it was. The next run undoes it.
        let mut fake = std::mem::replace(&mut c.backend, Fake::new());
        fake.calls.clear();
        let mut c = Controller::new(fake, records, 0, 0);
        c.start(cable(24), 0);
        drive(&mut c, 0, 1000);
        assert_all_given_back(&c, &levels);
    }

    #[test]
    fn after_a_crash_the_picked_apps_come_back_at_their_own_levels() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 4000);
        let records = c.records().clone();
        // Windows also shows the whisper for Discord elsewhere.
        let mut fake = std::mem::replace(&mut c.backend, Fake::new());
        fake.speakers.insert(DISCORD.into(), QUIET_LEVEL / 2.0);
        let mut c = Controller::new(fake, records, 0, 0);
        c.start(cable(24), 0);
        c.set_eq(&apps_eq(&[OPERA, DISCORD]), &HashMap::new(), 0);
        drive(&mut c, 0, 4000);
        assert_eq!(routed_sorted(&c), [DISCORD, OPERA]);
        assert_eq!(c.whisper_level(DISCORD), Some(0.4));
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
        c.set_eq(&EqSettings { target: EqTarget::Device, ..EqSettings::default() }, &HashMap::new(), 4000);
        drive(&mut c, 4000, 6000);
        assert_all_given_back(&c, &[(OPERA, 0.8), (DISCORD, 0.4)]);
    }

    #[test]
    fn records_in_the_old_format_are_read() {
        // As an earlier version saved them: player ids and process names alike.
        let old = r#"{ "whispering": { "Spotify.exe": 0.6, "opera.exe": 0.5 }, "routed_apps": ["Spotify.exe", "opera.exe", "discord.exe"] }"#;
        let settings: crate::model::Settings = serde_json::from_str(old).unwrap();
        let records = Records { whispering: settings.whispering, routed_apps: settings.routed_apps, cable_installed_at: None, ..Records::default() };
        let mut fake = Fake::new();
        for (app, level) in [(APP, 0.01), (OPERA, 0.01), (DISCORD, 0.7)] {
            fake.running.push(app.into());
            fake.routed.push(app.into());
            fake.cable.insert(app.into(), level);
            fake.speakers.insert(app.into(), 0.7);
        }
        let mut c = Controller::new(fake, records, 0, 0);
        c.start(cable(24), 0);
        drive(&mut c, 0, 500);
        assert!(c.backend.routed.is_empty());
        assert_eq!(c.backend.cable[APP], 0.6);
        assert_eq!(c.backend.cable[OPERA], 0.5);
        assert!(c.records().routed_apps.is_empty() && c.records().whispering.is_empty());
    }

    #[test]
    fn quit_with_several_apps_gives_everything_back_in_order() {
        let levels = [(OPERA, 0.8), (DISCORD, 0.4), (GAME, 0.6)];
        let mut c = apps_controller(&levels);
        drive(&mut c, 1000, 4000);
        c.backend.calls.clear();
        c.shut_down(4000);
        // The make-up gain off first, then off the cable, then the volumes.
        assert!(!c.take_request().unwrap().run);
        let calls = c.backend.calls.clone();
        assert_eq!(calls[0], Call::Unroute("*".into()));
        let last_unroute = calls.iter().rposition(|call| matches!(call, Call::Unroute(_))).unwrap();
        let first_restore = calls.iter().position(|call| matches!(call, Call::Restore(..))).unwrap();
        assert!(last_unroute < first_restore, "{calls:?}");
        assert!(!calls.iter().any(|call| matches!(call, Call::Route(_))));
        assert_all_given_back(&c, &levels);
        // Nothing more happens after.
        c.timer(60_000);
        assert_eq!(c.backend.calls.len(), calls.len());
    }

    #[test]
    fn switching_music_apps_and_device() {
        let mut c = controller(Records::default());
        // Windows remembers the player at 80% on the cable.
        c.backend.speakers.insert(APP.into(), 0.8);
        c.backend.cable.insert(APP.into(), 0.8);
        c.backend.playing.push(APP.into());
        c.set_session(Some(APP), Some("Spotify"), true, 1000);
        drive(&mut c, 1000, 3000);
        assert_eq!(c.routed_apps(), [APP]);
        assert!((c.request().unwrap().makeup - 80.0).abs() < 1e-3);

        // To Apps: the player goes back first, the picked apps come on.
        for app in [OPERA, DISCORD] {
            c.backend.running.push(app.into());
            c.backend.playing.push(app.into());
        }
        c.backend.speakers.insert(OPERA.into(), 0.5);
        c.backend.speakers.insert(DISCORD.into(), 0.25);
        c.set_eq(&apps_eq(&[OPERA, DISCORD]), &HashMap::new(), 3000);
        drive(&mut c, 3000, 6000);
        assert_eq!(routed_sorted(&c), [DISCORD, OPERA]);
        assert_eq!(c.backend.cable[APP], 0.8);
        assert_heard_as_chosen(&c, &[APP, OPERA, DISCORD]);
        assert!(!c.records().whispering.contains_key(APP));

        // To Device: everything back.
        c.set_eq(&EqSettings { target: EqTarget::Device, ..EqSettings::default() }, &HashMap::new(), 6000);
        drive(&mut c, 6000, 7500);
        assert_all_given_back(&c, &[(APP, 0.8), (OPERA, 0.5), (DISCORD, 0.25)]);
        assert!(!c.request().unwrap().run);

        // Back to Music: the player again, alone.
        c.set_eq(&EqSettings::default(), &HashMap::new(), 7500);
        drive(&mut c, 7500, 10_000);
        assert_eq!(c.routed_apps(), [APP]);
        assert_heard_as_chosen(&c, &[APP, OPERA, DISCORD]);

        // Apps again, then the equalizer off.
        c.set_eq(&apps_eq(&[OPERA, DISCORD]), &HashMap::new(), 10_000);
        drive(&mut c, 10_000, 13_000);
        assert_eq!(routed_sorted(&c), [DISCORD, OPERA]);
        c.set_eq(&EqSettings { enabled: false, ..apps_eq(&[OPERA, DISCORD]) }, &HashMap::new(), 13_000);
        drive(&mut c, 13_000, 14_500);
        assert_all_given_back(&c, &[(APP, 0.8), (OPERA, 0.5), (DISCORD, 0.25)]);
    }

    #[test]
    fn an_unroute_windows_refuses_is_tried_again() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 4000);
        c.backend.stuck.push(DISCORD.into());
        c.set_eq(&apps_eq(&[OPERA]), &HashMap::new(), 4000);
        drive(&mut c, 4000, 6000);
        // Still on the cable: still recorded, and its volume there stays down while the make-up
        // gain is up (it's heard at its level, not many times too loud).
        assert!(c.records().routed_apps.contains(&DISCORD.to_string()));
        assert!(c.backend.cable[DISCORD] < 0.01);
        c.backend.stuck.clear();
        drive(&mut c, 6000, 12_000);
        assert!(!c.backend.routed.contains(&DISCORD.to_string()));
        assert!(!c.records().routed_apps.contains(&DISCORD.to_string()));
        assert_eq!(c.backend.cable[DISCORD], 0.4);
        assert!(c.records().whispering.get(DISCORD).is_none());
        assert_heard_as_chosen(&c, &[OPERA, DISCORD]);
    }

    #[test]
    fn a_picked_app_that_quits_leaves_nothing_behind() {
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        drive(&mut c, 1000, 4000);
        c.backend.running.retain(|app| app != DISCORD);
        c.backend.playing.retain(|app| app != DISCORD);
        c.backend.routed.retain(|app| app != DISCORD);
        c.app_exited(DISCORD, 4000);
        drive(&mut c, 4000, 6000);
        assert_eq!(c.routed_apps(), [OPERA]);
        assert!(!c.records().routed_apps.contains(&DISCORD.to_string()));
        // Its volume is owed until it's back.
        assert_eq!(c.records().whispering.get(DISCORD), Some(&0.4));
        assert!(c.request().unwrap().makeup > 1.0);
        assert_eq!(c.status().error, None);
        c.backend.running.push(DISCORD.into());
        c.apps_seen(&[DISCORD.to_string()], 6000);
        assert_eq!(c.backend.cable[DISCORD], 0.4);
        assert!(c.records().whispering.is_empty() || !c.records().whispering.contains_key(DISCORD));
    }

    #[test]
    fn active_names_and_same_app() {
        assert!(same_app("Opera.Browser.Stable", OPERA) && same_app(OPERA, "Opera.Browser.Stable"));
        assert!(same_app(APP, "spotify.exe"));
        assert!(!same_app("msedgewebview2.exe", "msedge.exe") && !same_app(APP, OPERA));
        assert_eq!(exe_name(DISCORD), "Discord");
        let mut c = apps_controller(&[(OPERA, 0.8), (DISCORD, 0.4)]);
        c.set_name(OPERA, "Opera GX", 1000);
        drive(&mut c, 1000, 3000);
        assert_eq!(c.status().active.as_deref(), Some("Opera GX and Discord"));
        assert!(c.equalizing(OPERA) && c.equalizing("Opera.Browser.Stable") && !c.equalizing(GAME));
    }
}
