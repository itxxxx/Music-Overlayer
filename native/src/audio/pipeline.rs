//! The overlay's own audio path for the music-only equalizer, as the Electron window's Web Audio
//! graph did it: VB-CABLE's "CABLE Output" in, the guard and make-up gain (the player plays into
//! the cable at a whisper so a screen share doesn't get the music twice), the equalizer with
//! automatic headroom, the boost and its limiter, and out to the default playback device.
// Some of the API (CPU time, the cable check) is for the controller and tests.
#![allow(dead_code)]
mod dsp;
mod resample;
mod wasapi;

use crate::eq;
use crate::model::{EqSettings, PipelineRequest, PipelineStatus};
use dsp::{EqTargets, Levels};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

#[allow(unused_imports)]
pub use dsp::{MAX_BOOST, MAX_MAKEUP};

/// What the UI thread and the audio thread share.
struct Shared {
    /// Which start of the path is current: a thread whose number isn't this one stops.
    session: AtomicU64,
    /// Bumped whenever `wanted` changes, so the audio thread only locks when there's news.
    changes: AtomicU64,
    wanted: Mutex<(EqTargets, Levels)>,
    status: Mutex<PipelineStatus>,
    /// The make-up gain applied now (f32 bits).
    makeup: AtomicU32,
    /// The audio thread's CPU time so far (ns), updated twice a second.
    cpu_ns: AtomicU64,
    /// Only digital silence on the cable lately (the processing is skipped).
    idle: AtomicBool,
    /// Times the playback buffer ran low and was topped up with silence.
    dropouts: AtomicU64,
    repaint: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn wanted(&self) -> (EqTargets, Levels) {
        *lock(&self.wanted)
    }

    fn update(&self, session: u64, change: impl FnOnce(&mut PipelineStatus)) {
        if self.session.load(Ordering::SeqCst) != session {
            return;
        }
        let changed = {
            let mut status = lock(&self.status);
            let before = status.clone();
            change(&mut status);
            *status != before
        };
        if changed {
            (self.repaint)();
        }
    }

    fn report(&self, session: u64, running: bool, error: Option<String>) {
        self.update(session, |s| {
            s.running = running;
            s.error = error;
        });
        if !running && self.session.load(Ordering::SeqCst) == session {
            self.set_makeup(1.0);
        }
    }

    /// The cable was louder than the whisper; the make-up gain has already dropped to 1.
    fn loud(&self, session: u64) {
        crate::log::log("audio", "the cable was louder than the whisper: make-up gain off");
        self.update(session, |s| s.loud = true);
    }

    fn set_makeup(&self, makeup: f32) {
        self.makeup.store(makeup.to_bits(), Ordering::Relaxed);
    }
}

/// What set() was last given, to see what changed.
#[derive(Default)]
struct Last {
    request: Option<PipelineRequest>,
    equalizing: bool,
    gains: [f32; 10],
    preamp: f32,
}

pub struct Pipeline {
    shared: Arc<Shared>,
    last: Mutex<Last>,
}

impl Pipeline {
    /// Nothing runs until asked to.
    pub fn new(repaint: impl Fn() + Send + Sync + 'static) -> Pipeline {
        Pipeline {
            shared: Arc::new(Shared {
                session: AtomicU64::new(0),
                changes: AtomicU64::new(0),
                wanted: Mutex::new((EqTargets::FLAT, Levels::default())),
                status: Mutex::new(PipelineStatus::default()),
                makeup: AtomicU32::new(1f32.to_bits()),
                cpu_ns: AtomicU64::new(0),
                idle: AtomicBool::new(false),
                dropouts: AtomicU64::new(0),
                repaint: Box::new(repaint),
            }),
            last: Mutex::new(Last::default()),
        }
    }

    /// Starts, changes or stops the path. Cheap when nothing changed (called every frame).
    pub fn set(&self, request: &PipelineRequest, eq: &EqSettings) {
        let mut last = lock(&self.last);
        let equalizing = request.equalize && eq.enabled;
        let eq_changed = equalizing != last.equalizing || (equalizing && (eq.gains != last.gains || eq.preamp != last.preamp));
        let previous = last.request;
        if previous == Some(*request) && !eq_changed {
            return;
        }
        let was_running = previous.is_some_and(|r| r.run);
        last.request = Some(*request);
        last.equalizing = equalizing;
        last.gains = eq.gains;
        last.preamp = eq.preamp;
        drop(last);

        if !request.run {
            if was_running {
                // The thread sees the new session within a device period and lets go of both
                // devices; the status says stopped straight away.
                self.shared.session.fetch_add(1, Ordering::SeqCst);
                *lock(&self.shared.status) = PipelineStatus::default();
                self.shared.set_makeup(1.0);
                (self.shared.repaint)();
            }
            return;
        }

        let levels = Levels {
            boost: dsp::clamp_boost(request.boost),
            makeup: dsp::clamp_makeup(request.makeup),
            ceiling: dsp::clamp_ceiling(request.ceiling),
        };
        {
            let mut wanted = lock(&self.shared.wanted);
            // While stopped, changes weren't passed on: a start always takes the settings anew.
            if eq_changed || !was_running {
                wanted.0 = if equalizing {
                    // The same preamp Equalizer APO would get: the user's plus the headroom.
                    let preamp = 10f32.powf(eq::effective_preamp_db(eq) / 20.0);
                    EqTargets { gains: eq.gains.map(|g| eq::clamp(g, eq::MIN_DB, eq::MAX_DB)), preamp }
                } else {
                    EqTargets::FLAT
                };
            }
            wanted.1 = levels;
        }
        self.shared.changes.fetch_add(1, Ordering::SeqCst);
        // A new make-up gain or ceiling is a new attempt: forget the last loud report.
        if previous.is_some_and(|p| p.makeup != request.makeup || p.ceiling != request.ceiling) {
            let mut status = lock(&self.shared.status);
            if status.loud {
                status.loud = false;
                drop(status);
                (self.shared.repaint)();
            }
        }

        if !was_running {
            let session = self.shared.session.fetch_add(1, Ordering::SeqCst) + 1;
            let shared = self.shared.clone();
            let spawned = std::thread::Builder::new().name("music-eq-audio".into()).spawn(move || wasapi::thread_main(shared, session));
            if let Err(e) = spawned {
                self.shared.update(session, |s| {
                    s.running = false;
                    s.error = Some(format!("Couldn't start the audio thread: {e}"));
                });
            }
        }
    }

    pub fn status(&self) -> PipelineStatus {
        lock(&self.shared.status).clone()
    }

    /// Whether the cable was found loud since last asked, clearing it.
    pub fn take_loud(&self) -> bool {
        let mut status = lock(&self.shared.status);
        std::mem::take(&mut status.loud)
    }

    /// The make-up gain applied right now (1 while stopped or after a loud cable).
    pub fn applied_makeup(&self) -> f32 {
        f32::from_bits(self.shared.makeup.load(Ordering::Relaxed))
    }

    /// CPU time the current audio thread has used.
    pub fn cpu_time(&self) -> Duration {
        Duration::from_nanos(self.shared.cpu_ns.load(Ordering::Relaxed))
    }

    /// Whether the cable carries only digital silence right now (nothing is processed then).
    pub fn idle(&self) -> bool {
        self.shared.idle.load(Ordering::Relaxed)
    }

    /// How often the playback buffer ran low since the path started (each is a short gap).
    pub fn dropouts(&self) -> u64 {
        self.shared.dropouts.load(Ordering::Relaxed)
    }

    /// Whether VB-CABLE's "CABLE Output" is there (slowish: asks Windows).
    pub fn cable_present() -> bool {
        wasapi::cable_present()
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // The thread notices and closes the devices by itself.
        self.shared.session.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Runs the real path for a few seconds if VB-CABLE is installed, and prints what it did.
    /// It plays whatever is on the cable on the default output device.
    #[test]
    #[ignore]
    fn live_cable() {
        if !Pipeline::cable_present() {
            println!("VB-CABLE's \"CABLE Output\" isn't installed: skipped");
            return;
        }
        let pipeline = Pipeline::new(|| {});
        // A faint tone into the cable (-66 dB) so the path carries sound, not silence; with the
        // make-up gain at 0 nothing of it reaches the speakers, but every stage still runs.
        let tone = std::thread::spawn(|| wasapi::tone_into_cable(6.5, 0.0005));
        let rock = EqSettings { gains: [5.0, 4.0, 2.5, -0.5, -1.5, -0.5, 1.5, 3.0, 4.0, 4.5], ..EqSettings::default() };
        let request = PipelineRequest { run: true, equalize: true, boost: 1.5, makeup: 0.0, ceiling: 1.0 };
        let wall = Instant::now();
        // Called every "frame", as the UI does.
        while wall.elapsed() < Duration::from_secs(6) {
            pipeline.set(&request, &rock);
            std::thread::sleep(Duration::from_millis(16));
        }
        let status = pipeline.status();
        let cpu = pipeline.cpu_time();
        println!("cable silent at the end: {}, dropouts: {}", pipeline.idle(), pipeline.dropouts());
        println!("status: {status:?}");
        println!("audio thread CPU: {:?} over {:?} ({:.3}% of one core)", cpu, wall.elapsed(), cpu.as_secs_f64() / wall.elapsed().as_secs_f64() * 100.0);
        // set() every frame with nothing new must be cheap.
        let t = Instant::now();
        for _ in 0..10_000 {
            pipeline.set(&request, &rock);
        }
        println!("set() unchanged: {:?} per call", t.elapsed() / 10_000);
        println!("tone: {:?}", tone.join());
        assert!(status.running, "{status:?}");
        pipeline.set(&PipelineRequest::default(), &rock);
        assert!(!pipeline.status().running);
        std::thread::sleep(Duration::from_millis(300));
    }

    /// The processing alone, on 10 s of loud noise and of silence: the CPU it takes.
    #[test]
    #[ignore]
    fn offline_cpu() {
        let rate = 48000.0;
        let mut chain = dsp::Chain::new(rate, 2);
        chain.jump_eq(&EqTargets { gains: [5.0, 4.0, 2.5, -0.5, -1.5, -0.5, 1.5, 3.0, 4.0, 4.5], preamp: 0.5 });
        chain.set_levels(&Levels { boost: 1.5, makeup: 1.0, ceiling: 1.0 });
        chain.settle();
        let mut resampler = resample::Resampler::new(48000.0, 48000.0, 2);
        resampler.set_correction(1.0001);
        let mut seed = 1u32;
        let block: Vec<f32> = (0..480)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let mut out = vec![Vec::new(), Vec::new()];
        let t = Instant::now();
        for _ in 0..1000 {
            let mut planar = vec![block.clone(), block.clone()];
            chain.process(&mut planar, 480);
            resampler.push(&planar, 480);
            out[0].clear();
            out[1].clear();
            let n = resampler.available();
            resampler.produce(&mut out, n);
        }
        let busy = t.elapsed();
        println!("10 s of music processed in {busy:?}: {:.3}% of one core", busy.as_secs_f64() / 10.0 * 100.0);
    }
}
