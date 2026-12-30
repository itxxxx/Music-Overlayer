//! What's playing, measured: bar levels and the beat, from a loopback capture of the default
//! output device (whatever the PC plays, the overlay's own equalized music included: it's the
//! music). The capture runs on its own thread and only while something needs it: bars on
//! screen, or a beat still to measure. At rest the audio client is closed and the thread sleeps.

mod capture;
mod pulse;
mod spectrum;
mod tempo;

use pulse::Pulse;
use spectrum::{Analyser, BarSet, FFT_SIZE};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tempo::Measurement;

/// How often the capture is read.
const POLL: Duration = Duration::from_millis(10);
/// The bars' frame rate, as the Electron app's (its analyser was read 30 times a second).
const FRAME: Duration = Duration::from_micros(33_333);
/// A bar must move this much (of its full height) for a repaint: well under a pixel otherwise.
const VISIBLE: f32 = 0.004;
/// A new beat estimate this often, as the Electron app.
const ESTIMATE_EVERY: Duration = Duration::from_secs(2);
/// Another device may have become the default: looked at this often.
const DEVICE_CHECK: Duration = Duration::from_secs(3);
/// After a failure to open the device (none, or it's busy changing), try again after this.
const RETRY: Duration = Duration::from_secs(2);
/// No audio for this long means nothing plays (loopback sends nothing then): the bars are fed
/// silence so they fall, as the browser's stream would.
const SILENT_AFTER: Duration = Duration::from_millis(60);

#[derive(Default)]
struct State {
    want_bars: bool,
    want_beat: bool,
    want_pulse: bool,
    /// How much an equalizer raised the bass over the rest of what's heard.
    bass_lift: f32,
    quit: bool,
    /// The capture is open now.
    capturing: bool,
    /// Why the capture last failed to open, for the live test (and a debugger).
    #[cfg_attr(not(test), allow(dead_code))]
    last_error: Option<String>,
    /// The latest beat estimate (BPM, confidence), likewise.
    #[cfg_attr(not(test), allow(dead_code))]
    last_estimate: Option<(f64, f64)>,
    /// Bar heights per bar count asked for, kept up to date while capturing bars.
    bars: HashMap<usize, Vec<f32>>,
    /// The beat measured, once usable, and whether measuring is over (settled or given up).
    beat: Option<f64>,
    beat_done: bool,
    /// When the last beat was heard, and how strong it was (0..=1).
    pulse: Option<(Instant, f32)>,
    /// Bumped by `reset_beat`: the capture thread starts a new measurement.
    beat_generation: u64,
}

impl State {
    fn needs_capture(&self) -> bool {
        !self.quit && (self.want_bars || self.want_pulse || (self.want_beat && !self.beat_done))
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    repaint: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Levels {
    shared: Arc<Shared>,
}

impl Levels {
    /// Captures the default output device (loopback) on its own thread while wanted.
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> Levels {
        let shared = Arc::new(Shared { state: Mutex::new(State { bass_lift: 1.0, ..State::default() }), wake: Condvar::new(), repaint: Box::new(repaint) });
        let worker = Arc::clone(&shared);
        // Without the thread nothing is measured: the bars stay at rest and there's no beat.
        let _ = std::thread::Builder::new().name("levels".into()).spawn(move || run(&worker));
        Levels { shared }
    }

    /// Capture only while something needs it (bars visible, or a beat to measure).
    pub fn set_wanted(&self, bars: bool, beat: bool) {
        let mut state = self.shared.lock();
        if state.want_bars == bars && state.want_beat == beat {
            return;
        }
        state.want_bars = bars;
        state.want_beat = beat;
        if !bars {
            for levels in state.bars.values_mut() {
                levels.fill(0.0);
            }
        }
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Listen for each beat as it happens (`pulse`).
    pub fn set_pulse_wanted(&self, pulse: bool) {
        let mut state = self.shared.lock();
        if state.want_pulse != pulse {
            state.want_pulse = pulse;
            state.pulse = None;
            drop(state);
            self.shared.wake.notify_all();
        }
    }

    /// How much an equalizer raises the bass over the rest of the sound (1: not at all).
    pub fn set_bass_lift(&self, lift: f32) {
        self.shared.lock().bass_lift = lift;
    }

    /// When the last beat was heard, and its strength (0..=1).
    pub fn pulse(&self) -> Option<(Instant, f32)> {
        self.shared.lock().pulse
    }

    /// `count` bar heights, 0..=1, smoothed, lowest frequencies first. All 0 when not capturing.
    pub fn bars(&self, count: usize) -> Vec<f32> {
        let mut state = self.shared.lock();
        let capturing = state.capturing && state.want_bars;
        // A count not seen before is added: the capture thread fills it from the next frame.
        let levels = state.bars.entry(count).or_insert_with(|| vec![0.0; count]);
        if capturing { levels.clone() } else { vec![0.0; count] }
    }

    /// The beat measured from what's playing (beats per minute), once it's settled. It may be
    /// half or double the song's written tempo: `lyrics_speed_with_beat` allows for that.
    pub fn beat(&self) -> Option<f64> {
        self.shared.lock().beat
    }

    /// Forget the beat measured so far (a new song started).
    pub fn reset_beat(&self) {
        let mut state = self.shared.lock();
        state.beat = None;
        state.beat_done = false;
        state.beat_generation += 1;
        drop(state);
        self.shared.wake.notify_all();
    }
}

impl Drop for Levels {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_all();
    }
}

/// The capture thread: sleeps until wanted, then captures until no longer wanted.
fn run(shared: &Shared) {
    // COM for this thread; the capture can't open without it (it then retries, in vain).
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut worker = Worker::new();
    loop {
        {
            let mut state = shared.lock();
            while !state.quit && !state.needs_capture() {
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.quit {
                return;
            }
        }
        match worker.capture(shared) {
            Ok(()) => {}
            Err(error) => {
                // No device or it went away: wait a little (or until no longer wanted), then try again.
                let mut state = shared.lock();
                state.last_error = Some(error.to_string());
                let _ = shared.wake.wait_timeout_while(state, RETRY, |s| s.needs_capture());
            }
        }
    }
}

/// What the capture thread keeps between captures.
struct Worker {
    enumerator: Option<windows::Win32::Media::Audio::IMMDeviceEnumerator>,
    analyser: Analyser,
    /// The latest FFT_SIZE mono samples, a ring.
    ring: Vec<f32>,
    ring_at: usize,
    bar_sets: HashMap<usize, BarSet>,
    /// The heights last repainted, to repaint only when they moved visibly.
    painted: HashMap<usize, Vec<f32>>,
    measurement: Measurement,
    generation: u64,
}

impl Worker {
    fn new() -> Worker {
        Worker {
            enumerator: None,
            analyser: Analyser::new(),
            ring: vec![0.0; FFT_SIZE],
            ring_at: 0,
            bar_sets: HashMap::new(),
            painted: HashMap::new(),
            measurement: Measurement::new(),
            generation: 0,
        }
    }

    fn push_ring(&mut self, samples: &[f32]) {
        for &x in samples.iter().rev().take(FFT_SIZE).rev() {
            self.ring[self.ring_at] = x;
            self.ring_at = (self.ring_at + 1) % FFT_SIZE;
        }
    }

    /// Captures until nothing needs it any more (Ok) or the device fails (Err).
    fn capture(&mut self, shared: &Shared) -> windows::core::Result<()> {
        if self.enumerator.is_none() {
            self.enumerator = Some(capture::enumerator()?);
        }
        let enumerator = self.enumerator.clone().expect("set above");
        let loopback = capture::Loopback::open(&enumerator)?;
        {
            let mut state = shared.lock();
            state.capturing = true;
            state.last_error = None;
        }
        let result = self.capture_from(shared, &enumerator, &loopback);
        drop(loopback);
        self.stopped(shared);
        result
    }

    fn capture_from(&mut self, shared: &Shared, enumerator: &windows::Win32::Media::Audio::IMMDeviceEnumerator, loopback: &capture::Loopback) -> windows::core::Result<()> {
        let rate = loopback.sample_rate;
        // Started afresh whenever beats are wanted again: it keeps the beat by the samples heard.
        let mut pulse: Option<Pulse> = None;
        let mut samples = Vec::with_capacity(4096);
        let mut silence = Vec::new();
        let started = Instant::now();
        let mut last_audio = started;
        let mut fed_until = started;
        let mut next_frame = started;
        let mut last_frame: Option<Instant> = None;
        let mut next_estimate = started + ESTIMATE_EVERY;
        let mut next_device_check = started + DEVICE_CHECK;
        loop {
            let (want_bars, want_beat, want_pulse, bass_lift, generation) = {
                let state = shared.lock();
                if !state.needs_capture() {
                    return Ok(());
                }
                let state = shared.wake.wait_timeout(state, POLL).unwrap_or_else(|e| e.into_inner()).0;
                if !state.needs_capture() {
                    return Ok(());
                }
                (state.want_bars, state.want_beat && !state.beat_done, state.want_pulse, state.bass_lift, state.beat_generation)
            };
            if generation != self.generation {
                self.generation = generation;
                self.measurement = Measurement::new();
            }
            let now = Instant::now();
            samples.clear();
            loopback.read(&mut samples)?;
            if !samples.is_empty() {
                last_audio = now;
                fed_until = now;
                self.push_ring(&samples);
                if want_beat {
                    self.measurement.feed(&samples, rate);
                }
                if !want_pulse {
                    pulse = None;
                } else if let Some(beat) = pulse.get_or_insert_with(Pulse::new).feed(&samples, rate, bass_lift) {
                    // The samples end about now. A beat due a moment from now is told with its
                    // own time, so it shows on the beat rather than after it.
                    let at = if beat.ago >= 0.0 { now.checked_sub(Duration::from_secs_f32(beat.ago)).unwrap_or(now) } else { now + Duration::from_secs_f32(-beat.ago) };
                    let mut state = shared.lock();
                    state.pulse = match state.pulse {
                        Some((when, strength)) if beat.again => Some((when, strength.max(beat.strength))),
                        _ => Some((at, beat.strength)),
                    };
                    drop(state);
                    (shared.repaint)();
                }
            } else if now.duration_since(last_audio) > SILENT_AFTER {
                // Nothing plays: the bars hear silence for the time that passed.
                let missing = (now.duration_since(fed_until).as_secs_f64() * f64::from(rate)) as usize;
                if missing > 0 {
                    silence.resize(missing.min(FFT_SIZE), 0.0);
                    self.push_ring(&silence);
                    fed_until = now;
                    // Silence takes time too, for keeping the beat: no beat is told in it.
                    if let Some(pulse) = pulse.as_mut() {
                        let mut left = missing;
                        while left > 0 {
                            let n = left.min(silence.len());
                            let _ = pulse.feed(&silence[..n], rate, bass_lift);
                            left -= n;
                        }
                    }
                }
            }

            if want_bars && now >= next_frame {
                let elapsed = last_frame.map(|at| now.duration_since(at).as_secs_f64() * 1000.0);
                last_frame = Some(now);
                next_frame = if now.duration_since(next_frame) > FRAME { now + FRAME } else { next_frame + FRAME };
                self.bars_frame(shared, rate, elapsed);
            } else if !want_bars {
                last_frame = None;
            }

            if want_beat && now >= next_estimate {
                next_estimate = now + ESTIMATE_EVERY;
                let estimate = self.measurement.step();
                let mut state = shared.lock();
                if state.beat_generation == self.generation {
                    if let Some(estimate) = estimate {
                        state.last_estimate = Some((estimate.bpm, estimate.confidence));
                    }
                    state.beat = self.measurement.bpm;
                    state.beat_done = self.measurement.done;
                }
            }

            if now >= next_device_check {
                next_device_check = now + DEVICE_CHECK;
                if capture::default_device_id(enumerator).as_deref() != Some(loopback.device_id.as_str()) {
                    // Another default device (or none): reopen on whatever is the default now.
                    return Err(windows::core::Error::from(windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED));
                }
            }
        }
    }

    /// One bars frame: the spectrum of the latest samples, every set of bars asked for
    /// follows it, and a repaint if any of them moved visibly.
    fn bars_frame(&mut self, shared: &Shared, rate: u32, elapsed_ms: Option<f64>) {
        let ring = &self.ring;
        let at = self.ring_at;
        self.analyser.analyse((0..FFT_SIZE).map(|i| ring[(at + i) % FFT_SIZE]));
        let counts: Vec<usize> = shared.lock().bars.keys().copied().collect();
        let mut moved = false;
        for &count in &counts {
            let set = self.bar_sets.entry(count).or_insert_with(|| BarSet::new(count));
            set.follow(&self.analyser.bytes, f64::from(rate), elapsed_ms);
            let painted = self.painted.entry(count).or_insert_with(|| vec![0.0; count]);
            if set.levels.iter().zip(painted.iter()).any(|(a, b)| (a - b).abs() > VISIBLE) {
                moved = true;
            }
        }
        {
            let mut state = shared.lock();
            for &count in &counts {
                if let (Some(out), Some(set)) = (state.bars.get_mut(&count), self.bar_sets.get(&count)) {
                    out.copy_from_slice(&set.levels);
                }
            }
        }
        if moved {
            for &count in &counts {
                if let (Some(painted), Some(set)) = (self.painted.get_mut(&count), self.bar_sets.get(&count)) {
                    painted.copy_from_slice(&set.levels);
                }
            }
            (shared.repaint)();
        }
    }

    /// The capture closed: the bars drop to rest (one repaint if they weren't there already).
    fn stopped(&mut self, shared: &Shared) {
        let mut state = shared.lock();
        state.capturing = false;
        for levels in state.bars.values_mut() {
            levels.fill(0.0);
        }
        drop(state);
        self.analyser.clear();
        self.ring.fill(0.0);
        self.bar_sets.clear();
        let was_up = self.painted.values().any(|levels| levels.iter().any(|&v| v > 0.0));
        self.painted.clear();
        if was_up {
            (shared.repaint)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn at_rest_without_capture() {
        let levels = Levels::start(|| {});
        assert!(levels.pulse().is_none());
        assert_eq!(levels.bars(5), vec![0.0; 5]);
        assert_eq!(levels.bars(26).len(), 26);
        assert_eq!(levels.beat(), None);
        levels.reset_beat();
        levels.set_wanted(false, false);
        assert!(!levels.shared.lock().capturing);
    }

    /// CPU time this process has used so far.
    fn cpu_time() -> Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut a, mut b, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe {
            let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user);
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    /// Threads in this process, as Windows counts them.
    fn thread_count() -> String {
        let script = format!("(Get-Process -Id {}).Threads.Count", std::process::id());
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| "?".into())
    }

    /// Captures what the PC plays for a few seconds and prints the bars and any beat, with the
    /// CPU used at rest and while capturing: `cargo test --release -- --ignored --nocapture levels`.
    #[test]
    #[ignore]
    fn levels_live_capture() {
        let repaints = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&repaints);
        let levels = Levels::start(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let measure = |what: &str, seconds: u64, during: &dyn Fn()| {
            let cpu = cpu_time();
            let wall = Instant::now();
            during();
            std::thread::sleep(Duration::from_secs(seconds).saturating_sub(wall.elapsed()));
            let used = cpu_time() - cpu;
            println!(
                "{what}: {:.2}% of one core ({} ms CPU in {:.1} s), {} threads",
                used.as_secs_f64() / wall.elapsed().as_secs_f64() * 100.0,
                used.as_millis(),
                wall.elapsed().as_secs_f64(),
                thread_count()
            );
        };
        std::thread::sleep(Duration::from_millis(300));
        measure("at rest (before)", 5, &|| {});
        let _ = levels.bars(5);
        let _ = levels.bars(26);
        levels.set_wanted(true, true);
        levels.set_pulse_wanted(true);
        measure("capturing bars + beat", 5, &|| {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                let pill: Vec<String> = levels.bars(5).iter().map(|v| format!("{v:.2}")).collect();
                let cover: String = levels.bars(26).iter().map(|v| [' ', '.', ':', '-', '=', '+', '*', '#', '%', '@'][(v * 9.99) as usize]).collect();
                println!("  pill [{}]  cover |{cover}|", pill.join(" "));
            }
        });
        println!("repaints asked: {} in 5 s, capture error: {:?}", repaints.load(Ordering::Relaxed), levels.shared.lock().last_error);
        levels.set_wanted(false, true);
        measure("capturing beat only", 5, &|| {});
        println!("beat so far: {:?} (needs 10 s or more of music with a beat)", levels.beat());
        levels.set_wanted(false, false);
        levels.set_pulse_wanted(false);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!levels.shared.lock().capturing, "closed when nothing wants it");
        assert_eq!(levels.bars(5), vec![0.0; 5]);
        measure("at rest (after)", 5, &|| {});
    }

    /// A longer listen for the beat alone: `cargo test --release -- --ignored --nocapture levels_live_beat`.
    #[test]
    #[ignore]
    fn levels_live_beat() {
        let levels = Levels::start(|| {});
        levels.set_wanted(false, true);
        for second in 1..=50 {
            std::thread::sleep(Duration::from_secs(1));
            let done = levels.shared.lock().beat_done;
            if second % 2 == 0 || done {
                let estimate = levels.shared.lock().last_estimate;
                println!("{second} s: beat {:?}{}, last estimate {estimate:?}", levels.beat(), if done { " (done)" } else { "" });
            }
            if done {
                break;
            }
        }
    }

    /// The beats of what the PC plays for 20 s (kept in memory only), with the clock and without:
    /// `cargo test --release -- --ignored --nocapture levels_live_pulse`.
    #[test]
    #[ignore]
    fn levels_live_pulse() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let enumerator = capture::enumerator().expect("device enumerator");
        let loopback = capture::Loopback::open(&enumerator).expect("loopback");
        let rate = loopback.sample_rate;
        let mut samples = Vec::new();
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(POLL);
            loopback.read(&mut samples).expect("read");
        }
        if samples.iter().all(|&x| x == 0.0) {
            println!("silent: nothing is playing");
            return;
        }
        let chunk = rate as usize / 100;
        for (name, mut pulse) in [("hits only", Pulse::hits_only()), ("with clock", Pulse::new())] {
            let mut beats: Vec<(f32, f32)> = Vec::new();
            for (i, block) in samples.chunks(chunk).enumerate() {
                if let Some(beat) = pulse.feed(block, rate, 1.0) {
                    let at = (i + 1) as f32 * 0.01 - beat.ago;
                    match beats.last_mut() {
                        Some(last) if beat.again => last.1 = last.1.max(beat.strength),
                        _ => beats.push((at, beat.strength)),
                    }
                }
            }
            let mut apart: Vec<f32> = beats.windows(2).map(|w| w[1].0 - w[0].0).collect();
            apart.sort_by(f32::total_cmp);
            let median = apart.get(apart.len() / 2).copied().unwrap_or(0.0);
            let steady = apart.iter().filter(|&&a| median > 0.0 && (a / median - (a / median).round()).abs() < 0.06 && (a / median).round() >= 1.0).count();
            let gaps = apart.iter().filter(|&&a| median > 0.0 && a > median * 1.5).count();
            println!(
                "{name}: {} beats in 20 s, median {:.3} s apart ({:.1} BPM), {steady}/{} a whole number of beats apart, {gaps} gaps of a beat or more",
                beats.len(),
                median,
                if median > 0.0 { 60.0 / median } else { 0.0 },
                apart.len()
            );
            let line: Vec<String> = beats.iter().map(|&(at, strength)| format!("{at:.2}:{strength:.1}")).collect();
            println!("  {}", line.join(" "));
            let heard: Vec<String> = pulse.hit_trace().iter().map(|&(at, _, strength, clarity, fired)| format!("{at:.2}:{strength:.1}/{clarity:.1}{}", if fired { "!" } else { "" })).collect();
            println!("  hits heard (strength/clarity, ! strong enough alone): {}", heard.join(" "));
        }
    }

    /// The capture hands over every sample while music plays (none lost between reads):
    /// `cargo test -- --ignored --nocapture levels_live_continuity`.
    #[test]
    #[ignore]
    fn levels_live_continuity() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let enumerator = capture::enumerator().expect("device enumerator");
        let loopback = capture::Loopback::open(&enumerator).expect("loopback");
        let started = Instant::now();
        let mut samples = Vec::new();
        let mut peak = 0.0f32;
        while started.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(POLL);
            let before = samples.len();
            loopback.read(&mut samples).expect("read");
            peak = samples[before..].iter().fold(peak, |p, x| p.max(x.abs()));
        }
        let expected = started.elapsed().as_secs_f64() * f64::from(loopback.sample_rate);
        println!("{} Hz: {} samples in 4 s ({:.1}% of real time), peak {peak:.3}", loopback.sample_rate, samples.len(), samples.len() as f64 / expected * 100.0);
        if peak == 0.0 {
            println!("silent: nothing is playing");
        }
    }
}
