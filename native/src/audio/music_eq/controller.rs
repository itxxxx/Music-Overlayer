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

use std::collections::{HashMap, VecDeque};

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
}

/// What the controller asks of Windows. The real one is synchronous; its answers are still
/// handled after the decision that asked for them, as the TypeScript did with the bridge's.
pub trait Backend {
    /// Sends the app's sound to the endpoint; anything routed before for another app goes back
    /// to the default first.
    fn route(&mut self, app: &str, endpoint: &str) -> RouteResult;
    /// Sends the app back to the default device; "*" is everything routed in this run.
    fn unroute(&mut self, app: &str) -> RouteResult;
    /// Sets the app's volume only in its sessions on `cable` (the whisper). How many it set.
    fn whisper(&mut self, app: &str, level: f32, cable: &str) -> usize;
    /// Gives a player its volume back: its sessions on `cable`, and any elsewhere still at a
    /// whisper. How many sessions the app has (0: not running or no sound yet).
    fn restore(&mut self, app: &str, level: f32, cable: &str) -> usize;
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

/// The player on the cable, turned down to `quiet` in the Windows mixer, and the volume the user
/// chose for it (`level`). `confirmed` once Windows reports it turned down: only then does the
/// pipeline turn it back up (the make-up gain), so it can never come out loud.
#[derive(Clone, Debug, PartialEq)]
struct Whisper {
    app: String,
    level: f32,
    quiet: f32,
    confirmed: bool,
    at: u64,
    settle: u64,
}

/// A whispering player whose volume goes back once no make-up gain can reach it.
#[derive(Clone, Debug, PartialEq)]
struct Restoring {
    app: String,
    level: f32,
}

#[derive(Clone, Copy, Debug)]
struct Due {
    at: u64,
    wait: u64,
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
    volume: Option<f32>,
    names: HashMap<String, String>,
    eq: EqSettings,
    boosts: HashMap<String, f32>,

    cable: CableInfo,
    pipeline_wanted: bool,
    pipeline_running: bool,
    pipeline_error: Option<String>,
    /// The app this run routed and Windows confirmed.
    routed_app: Option<String>,
    pending: Option<Pending>,
    route_error: Option<String>,
    retry_at: u64,
    pipeline_retry_at: u64,
    /// The last request for the pipeline, to send changes only; `request_changed` until taken.
    request: Option<PipelineRequest>,
    request_changed: bool,
    /// When each player was last seen playing: the pause grace is per player.
    played_at: HashMap<String, u64>,
    whisper: Option<Whisper>,
    /// When the shown player went on the cable.
    routed_at: Option<u64>,
    loud_strikes: u32,
    last_loud_at: Option<u64>,
    /// A player whose volume is left alone (see LOUD_STRIKES_MAX) until it's routed again.
    no_whisper: Option<String>,
    settle_at: Option<u64>,
    restoring: Option<Restoring>,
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
            volume: None,
            names: HashMap::new(),
            eq: EqSettings::default(),
            boosts: HashMap::new(),
            cable: CableInfo::default(),
            pipeline_wanted: false,
            pipeline_running: false,
            pipeline_error: None,
            routed_app: None,
            pending: None,
            route_error: None,
            retry_at: 0,
            pipeline_retry_at: 0,
            request: None,
            request_changed: false,
            played_at: HashMap::new(),
            whisper: None,
            routed_at: None,
            loud_strikes: 0,
            last_loud_at: None,
            no_whisper: None,
            settle_at: None,
            restoring: None,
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
        self.routed_app = None;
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
        if app != self.app {
            // Another player's volume says nothing about this one.
            self.volume = None;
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
        if self.app.as_deref() != Some(app) {
            return;
        }
        self.now = now;
        self.volume = volume.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
        self.run();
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
        }
        self.run();
    }

    /// A routed process quit: Windows took its route back (see Routing::take_exited).
    pub fn app_exited(&mut self, app: &str, now: u64) {
        self.now = now;
        self.events.push_back(Event::Unrouted(RouteResult { app: app.to_string(), n: 1, why: String::new(), exited: true }));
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
        if self.settle_at.is_some_and(|at| at <= now) {
            self.settle_at = None;
        }
        self.run();
    }

    /// When `timer` should be called next, if at all.
    pub fn wake_at(&self) -> Option<u64> {
        let tick = self.tick.then_some(self.now + TICK_MS);
        [self.settle_at, self.stop_at, tick].into_iter().flatten().min()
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

    /// The app whose sound is on the cable in this run.
    #[cfg(test)]
    pub fn routed_app(&self) -> Option<&str> {
        self.routed_app.as_deref()
    }

    /// The shown player, if any.
    pub fn shown_app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// The shown player's volume should be read now (the last reading went stale).
    pub fn wants_volume(&self) -> bool {
        self.app.is_some() && self.volume.is_none()
    }

    /// Whether the shown player plays, or the controller has work going on: the volume is then
    /// read more often.
    pub fn busy(&self) -> bool {
        self.playing || self.routed_app.is_some() || self.whisper.is_some() || self.restoring.is_some()
    }

    /// Apps worth watching for: leftovers to undo and players owed their volume.
    pub fn watched_apps(&self) -> Vec<String> {
        let mut apps: Vec<String> =
            self.records.routed_apps.iter().filter(|app| Some(app.as_str()) != self.routed_app.as_deref()).cloned().collect();
        for app in self.records.whispering.keys() {
            if !apps.contains(app) {
                apps.push(app.clone());
            }
        }
        apps
    }

    /// The volume to show for a player while it's turned down on the cable, else None.
    pub fn whisper_level(&self, app: &str) -> Option<f32> {
        if let Some(whisper) = self.whisper.as_ref().filter(|w| w.app == app) {
            return Some(whisper.level);
        }
        self.restoring.as_ref().filter(|r| r.app == app).map(|r| r.level)
    }

    /// The user moved the volume of a player that's turned down on the cable: it changes the
    /// make-up gain, not the player's Windows volume (that one stays at a whisper). False if the
    /// player isn't turned down, so the caller sets its Windows volume as usual.
    pub fn set_whisper_level(&mut self, app: &str, level: f32, now: u64) -> bool {
        self.now = now;
        let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { return false };
        match self.whisper.as_mut() {
            Some(whisper) if whisper.app == app => whisper.level = level,
            _ => return false,
        }
        self.save_whispering(app, Some(level));
        self.run();
        true
    }

    /// Quitting: no make-up gain any more, every player off the cable, then every player turned
    /// down gets its volume back. Records stay for what couldn't be done, so the next run
    /// finishes it.
    pub fn shut_down(&mut self, now: u64) {
        self.closed = true;
        self.now = now;
        self.stop_at = None;
        self.settle_at = None;
        self.tick = false;
        let turned_down = self
            .whisper
            .as_ref()
            .map(|w| (w.app.clone(), w.level))
            .or_else(|| self.restoring.as_ref().map(|r| (r.app.clone(), r.level)));
        if self.request.is_some_and(|request| request.run) {
            self.send_pipeline(PipelineRequest::default());
        }
        self.pipeline_wanted = false;
        // This run's app goes through the same by-name undo as the leftovers below, and stays
        // recorded unless that worked: "*" alone only covers the processes this run still knew.
        let this_run = self.routed_app.clone();
        if turned_down.is_some() || self.routed_app.is_some() {
            let result = self.backend.unroute("*");
            log(&format!("quit: undid this run's routes ({} processes)", result.n));
            self.on_unrouted(result);
        }
        if let Some(app) = this_run
            && !self.records.routed_apps.contains(&app)
        {
            self.records.routed_apps.push(app);
        }
        // Leftovers of earlier runs whose app runs now: undone too.
        for app in self.records.routed_apps.clone() {
            let result = self.backend.unroute(&app);
            log(&format!("quit: sent {app} back to the default device ({} processes)", result.n));
            if result.n > 0 {
                self.records.routed_apps.retain(|listed| *listed != app);
                self.records_changed = true;
            }
        }
        let mut owed = self.records.whispering.clone();
        if let Some((app, level)) = turned_down {
            owed.insert(app, level);
        }
        self.whisper = None;
        self.restoring = None;
        let cable = self.cable.id.clone().unwrap_or_default();
        for (app, level) in owed {
            if self.backend.restore(&app, level, &cable) > 0 {
                log(&format!("gave {app} its volume back ({}%) on quit", percent(level)));
                self.save_whispering(&app, None);
            }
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
        self.boosts.get(app).copied().filter(|b| b.is_finite()).map_or(1.0, |b| b.clamp(1.0, 2.0))
    }

    fn update(&mut self) {
        let now = self.now;
        let music_mode = self.eq.target == EqTarget::Music;
        self.update_whisper();
        let (makeup, ceiling) = match self.whisper.as_ref().filter(|w| w.confirmed) {
            Some(w) => (w.level / w.quiet, w.quiet * CEILING_RATIO),
            None => (1.0, 1.0),
        };

        let app = self.app.clone();
        if let (Some(app), true) = (&app, self.playing) {
            self.played_at.insert(app.clone(), now);
        }
        if self.pending.is_some_and(|p| now.saturating_sub(p.at) > ANSWER_TIMEOUT_MS) {
            self.pending = None;
        }

        let cable_id = self.cable.id.clone();
        let equalize = music_mode && self.eq.enabled;
        let boost = app.as_deref().map_or(1.0, |app| self.boost_of(app));
        // Only the shown player's own pause counts: another player that was just playing doesn't
        // keep this one on the cable.
        let recent = app
            .as_ref()
            .and_then(|app| self.played_at.get(app))
            .is_some_and(|at| now.saturating_sub(*at) < PAUSE_GRACE_MS);
        let wanted =
            (equalize || boost > 1.0) && cable_id.is_some() && self.cable.routing && app.is_some() && (self.playing || recent);

        if let (true, Some(cable_id), Some(app)) = (wanted, &cable_id, &app) {
            self.stop_at = None;
            if !self.pipeline_wanted && now >= self.pipeline_retry_at {
                self.pipeline_wanted = true;
                self.request = None;
            }
            if self.pipeline_wanted {
                self.send_pipeline(PipelineRequest { run: true, equalize, boost, makeup, ceiling });
            }
            // A new player only goes on the cable once no make-up gain is left from another one.
            let quiet = self.applied_makeup <= MAKEUP_OFF;
            if self.pipeline_running
                && quiet
                && self.pending.is_none()
                && self.routed_app.as_ref() != Some(app)
                && now >= self.retry_at
            {
                self.pending = Some(Pending { kind: PendingKind::Route, at: now });
                let result = self.backend.route(app, cable_id);
                self.events.push_back(Event::Routed(result));
            }
        } else {
            if let Some(request) = self.request.filter(|r| r.run && r.makeup != 1.0) {
                self.send_pipeline(PipelineRequest { makeup: 1.0, ceiling: 1.0, ..request });
            }
            if self.routed_app.is_some() && self.pending.is_none() {
                self.pending = Some(Pending { kind: PendingKind::Unroute, at: now });
                let result = self.backend.unroute("*");
                self.events.push_back(Event::Unrouted(result));
            }
            if self.routed_app.is_none() && self.pipeline_wanted && self.stop_at.is_none() {
                self.stop_at = Some(now + STOP_DELAY_MS);
            }
        }
        let owed = !self.records.whispering.is_empty();
        self.tick = wanted
            || self.routed_app.is_some()
            || self.pipeline_wanted
            || self.whisper.is_some()
            || self.restoring.is_some()
            || owed;
        self.publish();
    }

    /// The whisper. Turning down comes first, and the make-up gain only once Windows confirms
    /// it; turning back up waits until the make-up gain is off (or the player is off the cable).
    /// Players left turned down by a crash get their volume back.
    fn update_whisper(&mut self) {
        let now = self.now;
        let app = self.app.clone();
        let volume = self.volume;
        let on_cable = app.is_some() && self.routed_app == app && self.pipeline_running;
        let quiet = if self.cable.bits >= 24 { QUIET_LEVEL } else { QUIET_LEVEL_16_BIT };

        // Off the cable, or the cable switched between 16 and 24 bit: back up first (a deeper or
        // shallower whisper starts over once the make-up gain is off).
        if let Some(whisper) = &self.whisper
            && !(on_cable && app.as_deref() == Some(whisper.app.as_str()) && quiet == whisper.quiet)
        {
            log(&format!("giving {} its volume back once the make-up gain is off", whisper.app));
            self.restoring = Some(Restoring { app: whisper.app.clone(), level: whisper.level });
            self.whisper = None;
        }

        if let Some(restoring) = self.restoring.clone() {
            let safe = self.applied_makeup <= MAKEUP_OFF
                || !self.pipeline_running
                || self.routed_app.as_deref() != Some(restoring.app.as_str());
            if safe {
                self.restoring = None;
                self.give_back(&restoring.app, restoring.level);
            }
        }

        // The player's volume while it isn't turned down, for a level on the cable left at a whisper.
        if let (Some(app), Some(volume)) = (&app, volume)
            && volume > WHISPER_CEILING
            && self.whisper.as_ref().is_none_or(|w| w.app != *app)
        {
            self.heard.insert(app.clone(), volume);
        }

        let since_routed = self.routed_at.map_or(u64::MAX, |at| now.saturating_sub(at));
        let can_join = self.whisper.is_none()
            && self.restoring.is_none()
            && on_cable
            && app.is_some()
            && app != self.no_whisper
            && volume.is_some();
        if let (true, Some(app), Some(volume)) = (can_join, &app, volume) {
            if since_routed < ROUTE_SETTLE_MS {
                self.settle_soon(ROUTE_SETTLE_MS - since_routed + 10);
            } else {
                // A record left by a crash holds the real level: Windows' figure would be the
                // whisper. With no record, a level that low is a whisper never given back: the
                // volume it had elsewhere.
                let level = self.records.whispering.get(app).copied().unwrap_or(if volume > WHISPER_CEILING {
                    volume
                } else {
                    self.heard.get(app).copied().unwrap_or(1.0)
                });
                self.whisper = Some(Whisper { app: app.clone(), level, quiet, confirmed: false, at: now, settle: SETTLE_MS });
                self.save_whispering(app, Some(level));
                let bits =
                    if self.cable.bits > 0 { format!("{}-bit cable", self.cable.bits) } else { "cable of unknown bit depth".into() };
                log(&format!(
                    "turning {app} down to {}% on the {bits}, the overlay plays it at {}%",
                    percent(quiet),
                    percent(level)
                ));
                self.fix_volume(app, quiet, true);
                self.settle_soon(SETTLE_MS + 10);
            }
        }

        if let (Some(whisper), Some(app), Some(volume)) = (self.whisper.clone(), &app, volume)
            && *app == whisper.app
        {
            let waited = now.saturating_sub(whisper.at);
            if volume <= whisper.quiet * CONFIRMED_RATIO {
                if !whisper.confirmed && waited >= whisper.settle {
                    if let Some(w) = self.whisper.as_mut() {
                        w.confirmed = true;
                    }
                }
            } else if whisper.confirmed {
                // Louder again: turned up in the Windows mixer, or its sound moved to a new
                // session (Windows keeps one per device). No make-up gain until it's down again;
                // the volume the user chose on the overlay stays as it was.
                log(&format!("{app} is at {}% in the Windows mixer again, turning it down", percent(volume)));
                self.unconfirm(SETTLE_MS);
            } else if waited >= RESEND_MS {
                // Still not down (the command missed a session that just appeared): again.
                self.fix_volume(app, whisper.quiet, false);
            }
        }

        // A record for a player that isn't whispering: it was turned down and not given back yet
        // (the overlay quit or crashed first, or the player had closed). Any player, shown or not.
        let mut owed: Vec<(String, f32)> = self.records.whispering.iter().map(|(a, l)| (a.clone(), *l)).collect();
        owed.sort_by(|a, b| a.0.cmp(&b.0));
        for (target, level) in owed {
            if self.whisper.as_ref().is_some_and(|w| w.app == target) || self.restoring.as_ref().is_some_and(|r| r.app == target) {
                continue;
            }
            // Still on the cable with the make-up gain up: it waits until that's off.
            if self.routed_app.as_deref() == Some(target.as_str()) && self.pipeline_running && self.applied_makeup > MAKEUP_OFF {
                continue;
            }
            if let Some(due) = self.give_back_at.get_mut(&target) {
                // The shown player is surely running: no long wait for it.
                if app.as_deref() == Some(target.as_str()) && due.at.saturating_sub(now) > GIVE_BACK_RETRY_MS {
                    due.at = now + GIVE_BACK_RETRY_MS;
                }
                if now < due.at {
                    continue;
                }
            }
            self.give_back(&target, level);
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
        self.events.push_back(Event::Restored(RouteResult { app: app.to_string(), n, why: String::new(), exited: false }));
    }

    /// The make-up gain off until the player is down again (and has been for `settle` ms).
    fn unconfirm(&mut self, settle: u64) {
        let now = self.now;
        let Some(whisper) = self.whisper.as_mut() else { return };
        whisper.confirmed = false;
        whisper.at = now;
        whisper.settle = settle;
        let (app, quiet) = (whisper.app.clone(), whisper.quiet);
        self.fix_volume(&app, quiet, true);
        self.settle_soon(settle + 10);
    }

    /// Looks again in `ms` (once the sound turned down has come through the cable, say).
    fn settle_soon(&mut self, ms: u64) {
        self.settle_at = Some(self.now + ms);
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
        if self.app.as_deref() == Some(app) {
            self.volume = None;
        }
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
        if let (true, Some(whisper)) = (loud, self.whisper.clone()) {
            let forgotten = self.last_loud_at.is_none_or(|at| now.saturating_sub(at) > LOUD_STRIKES_FORGOTTEN_MS);
            self.loud_strikes = if forgotten { 1 } else { self.loud_strikes + 1 };
            self.last_loud_at = Some(now);
            if self.loud_strikes >= LOUD_STRIKES_MAX {
                log(&format!(
                    "{} stays louder than {}% on the cable, so its volume is left as it was",
                    whisper.app,
                    percent(whisper.quiet)
                ));
                self.no_whisper = Some(whisper.app.clone());
                self.loud_strikes = 0;
                self.restoring = Some(Restoring { app: whisper.app, level: whisper.level });
                self.whisper = None;
            } else {
                log(&format!(
                    "the overlay heard {} louder than {}% on the cable, turning it down again",
                    whisper.app,
                    percent(whisper.quiet)
                ));
                self.unconfirm(SETTLE_AFTER_LOUD_MS);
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
            if self.routed_app.is_some() {
                self.pending = Some(Pending { kind: PendingKind::Unroute, at: now });
                let result = self.backend.unroute("*");
                self.events.push_back(Event::Unrouted(result));
            }
        }
    }

    // --- answers --------------------------------------------------------------------------------

    fn on_routed(&mut self, result: RouteResult) {
        self.pending = None;
        if result.n > 0 && !result.app.is_empty() {
            // The previous app (if any) was sent back by the route itself. Leftovers from
            // earlier runs stay listed until they're undone.
            let previous = self.routed_app.clone();
            self.records.routed_apps.retain(|app| Some(app) != previous.as_ref() && *app != result.app);
            self.records.routed_apps.push(result.app.clone());
            self.records_changed = true;
            // Its sound plays from a new session on the cable now: an older reading is stale.
            if self.app.as_deref() == Some(result.app.as_str()) {
                self.volume = None;
            }
            self.routed_app = Some(result.app);
            self.routed_at = Some(self.now);
            self.no_whisper = None;
            self.route_error = None;
        } else {
            self.route_error = Some(if result.why.is_empty() {
                "Couldn't send the music through VB-CABLE.".to_string()
            } else {
                format!("Couldn't send the music through VB-CABLE: {}", result.why)
            });
            self.retry_at = self.now + RETRY_MS;
        }
    }

    fn on_restored(&mut self, result: RouteResult) {
        // n is 0 when the player isn't running or has no sound yet: it's tried again later.
        if result.n == 0
            || self.whisper.as_ref().is_some_and(|w| w.app == result.app)
            || self.restoring.as_ref().is_some_and(|r| r.app == result.app)
        {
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
        if result.app == "*" {
            // Everything routed in this run: that's this run's app.
            if let Some(undone) = self.routed_app.take() {
                self.records.routed_apps.retain(|app| *app != undone);
            }
        } else {
            if self.routed_app.as_deref() == Some(result.app.as_str()) {
                self.routed_app = None;
            }
            if result.n > 0 || result.exited {
                self.records.routed_apps.retain(|app| *app != result.app);
            }
        }
        self.records_changed |= self.records.routed_apps.len() != before;
    }

    /// Apps an earlier run routed and couldn't undo (it crashed, or the app was closed while
    /// routed): undone as soon as they're running. `seen` limits it to apps that just showed up.
    fn undo_leftovers(&mut self, seen: Option<&[String]>) {
        for app in self.records.routed_apps.clone() {
            if Some(&app) == self.routed_app.as_ref() || seen.is_some_and(|seen| !seen.contains(&app)) {
                continue;
            }
            let result = self.backend.unroute(&app);
            self.events.push_back(Event::Unrouted(result));
        }
    }

    // --- helpers --------------------------------------------------------------------------------

    fn stop_now(&mut self) {
        if self.routed_app.is_some() || !self.pipeline_wanted {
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

    fn compute_status(&self) -> MusicEqStatus {
        let cable = self.cable.id.is_some();
        let mut error = self.install_error.clone().or_else(|| self.pipeline_error.clone()).or_else(|| self.route_error.clone());
        if error.is_none() && cable && !self.cable.routing {
            error = Some(if self.cable.why.is_empty() {
                "Windows won't let apps move another app's sound.".to_string()
            } else {
                format!("Windows won't let apps move another app's sound: {}", self.cable.why)
            });
        }
        let active = match (&self.routed_app, self.pipeline_running) {
            (Some(app), true) => Some(self.names.get(app).cloned().unwrap_or_else(|| app.clone())),
            _ => None,
        };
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
    }

    /// Windows as a few fields: which apps run, and whether a route works.
    struct Fake {
        calls: Vec<Call>,
        running: Vec<String>,
        route_fails: bool,
        routed: Option<String>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake { calls: Vec::new(), running: vec![APP.to_string()], route_fails: false, routed: None }
        }
    }

    impl Backend for Fake {
        fn route(&mut self, app: &str, endpoint: &str) -> RouteResult {
            assert_eq!(endpoint, CABLE);
            self.calls.push(Call::Route(app.into()));
            if self.route_fails || !self.running.iter().any(|a| a == app) {
                return RouteResult { app: app.into(), n: 0, why: "refused".into(), exited: false };
            }
            self.routed = Some(app.into());
            RouteResult { app: app.into(), n: 2, why: String::new(), exited: false }
        }
        fn unroute(&mut self, app: &str) -> RouteResult {
            self.calls.push(Call::Unroute(app.into()));
            let n = if app == "*" {
                usize::from(self.routed.take().is_some())
            } else {
                usize::from(self.running.iter().any(|a| a == app))
            };
            RouteResult { app: app.into(), n, why: String::new(), exited: false }
        }
        fn whisper(&mut self, app: &str, level: f32, cable: &str) -> usize {
            assert_eq!(cable, CABLE);
            self.calls.push(Call::Whisper(app.into(), level));
            1
        }
        fn restore(&mut self, app: &str, level: f32, _cable: &str) -> usize {
            self.calls.push(Call::Restore(app.into(), level));
            if self.running.iter().any(|a| a == app) { 2 } else { 0 }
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
}
