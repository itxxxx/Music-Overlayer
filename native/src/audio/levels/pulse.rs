//! The beats as they happen, from the samples directly, so a hit is noticed within about 10 ms.
//! The sound is split in three: the bass, the middle and the top. A beat is a band jumping well
//! above how loud it has been lately, suddenly and more than it usually does. It counts in the
//! bass when what's new is mostly bass (kicks, 808s, drops), and above it when what's new is noisy
//! and wide (snares, claps, crashes) rather than a note (piano, voices) or only the very top
//! (hi-hats). The bigger the hit against the band's loudest lately, the stronger the beat.
//! Once hits land a steady time apart, a clock keeps the beat (see `clock`): every beat is told
//! when it's due, also those whose hit was too quiet or too buried to stand out.

mod clock;

use clock::{Clock, NEAR_CLEAR, Sound, Told};

/// Only what's below this counts as bass (kicks and bass lines).
const BASS_HZ: f32 = 140.0;
/// Above this is the top: the noise of snares, claps and cymbals, little of any note.
const TOP_HZ: f32 = 5000.0;
/// The bass above this is a kick's punch, its first moment, mostly above a held sub-bass.
const PUNCH_HZ: f32 = 70.0;
/// The sound is measured in steps this long, the bass over this many of them, and the punch
/// over these, the middle one counting most, so a note held under a kick hardly wobbles there.
const STEP_S: f32 = 0.005;
const BASS_STEPS: usize = 4;
const PUNCH_STEPS: [f32; 3] = [0.25, 0.5, 0.25];
/// How fast "lately" forgets, and how fast a band's level falls after a hit.
const LATELY_S: f32 = 1.2;
const FALL_S: f32 = 0.07;
/// A hit is at least this much louder than its band just before it...
const RISE: f32 = 1.45;
/// ...and rises this many times more than the band's usual ups and downs above their average, so
/// a band that wobbles all the time (noise, rumble) needs more.
const USUAL: f32 = 6.0;
/// Those ups and downs are learnt over about this long.
const USUAL_S: f32 = 0.4;
/// A rise this much past that bar (on a log scale: twice as loud) counts fully, less a little.
const KNEE: f32 = std::f32::consts::LN_2;
/// How much louder than lately a band is: from the first a hit begins to count, from the second
/// it counts fully.
const JUMP: (f32, f32) = (1.45, 2.1);
/// How much of what's new is bass: below the first a bass hit doesn't count, from the second on
/// it does fully.
const BASS_SHARE: (f32, f32) = (0.25, 0.5);
/// The sound already there counts this much against what's new: a wobble of a band far quieter
/// than the rest isn't a hit.
const SETTLED: f32 = 0.1;
/// How much of what's new above the bass is in the top: below the first it's a note, from the
/// second on it's noise.
const NOISY: (f32, f32) = (0.08, 0.25);
/// From the first to the second it's only the top (hi-hats), which counts this much.
const TOP_ONLY: (f32, f32) = (0.75, 0.9);
const TOP_ONLY_COUNTS: f32 = 0.2;
/// A hit is as strong as it is loud against the loudest of its band over about this long, a
/// little less than that: half as loud is about a third as strong.
const PEAK_S: f32 = 3.0;
const CONTRAST: f32 = 1.5;
/// Beats this weak are left out.
const WEAK: f32 = 0.2;
/// A band far quieter than its loudest a moment ago (a song's calm part) has no hits.
const OF_LOUDEST: f32 = 0.35;
const LOUDEST_S: f32 = 8.0;
/// Quieter than this is silence.
const FLOOR: f32 = 0.0015;
/// Beats are at least this far apart (300 a minute)...
const GAP_S: f32 = 0.2;
/// ...unless the next is this much stronger: a hat doesn't hide the kick right after it.
const STRONGER: f32 = 0.3;
/// Keeping the beat goes by gentler bars than a beat by itself: a kick under a loud held bass
/// or a wide pad still says where the beat is, though it doesn't stand out. The rise past the
/// usual ups and downs, the jump against lately, and the part that isn't calm, as above.
const SOFT_RISE: f32 = 1.15;
const SOFT_USUAL: f32 = 3.0;
const SOFT_KNEE: f32 = 0.35;
const SOFT_JUMP: (f32, f32) = (1.1, 1.4);
const SOFT_OF_LOUDEST: f32 = 0.12;
/// A hit still growing this soon after it's noticed is told again, once this much stronger.
const GROWING_S: f32 = 0.025;
const GROWN: f32 = 0.05;
/// A hit too weak to be a beat still helps keep it, from this strength on, if clear.
const HEARD: f32 = 0.05;
/// A beat due before the next samples come is told this much early at most, so it's seen on time.
const EARLY_S: f64 = 0.012;
/// A hit is noticed about this long after it starts, the bands being measured over the last
/// few steps; heard only in the punch, a little later (it needs to stand out of the bass).
const NOTICED_S: f64 = 0.008;
const NOTICED_IN_PUNCH_S: f64 = 0.018;

/// A beat heard (or due).
#[derive(Clone, Copy, Debug)]
pub struct Beat {
    /// How long before the end of the samples fed it was: below 0, a moment still to come.
    pub ago: f32,
    pub strength: f32,
    /// The beat told last, only stronger: not a new one.
    pub again: bool,
}

/// 0 up to `from`, 1 from `to` on, smooth between them.
fn ramp(x: f32, (from, to): (f32, f32)) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// One band's loudness, step by step.
struct Band {
    /// Up at once, down slowly. And as it was over the last steps.
    level: f32,
    before: [f32; 8],
    lately: f32,
    loudest: f32,
    peak: f32,
    /// How much it rises in a step (on a log scale), on average lately, and how far from that
    /// average it usually is.
    rises: f32,
    spread: f32,
    /// Whether it's rising past that now.
    rising: bool,
}

/// What a band did in a step.
struct Move {
    /// How far a sudden rise goes past the band's usual ones (on a log scale), not in a calm part:
    /// 0 or less isn't a hit. And past the gentler bar for keeping the beat.
    past: f32,
    soft_past: f32,
    /// Against how loud it has been lately.
    jump: f32,
    /// Against its loudest lately (0..=1).
    of_peak: f32,
    /// Its energy now, and how much that rose.
    energy: f32,
    rise: f32,
    /// Not far quieter than its loudest lately (not a calm part).
    loud: bool,
}

impl Band {
    fn new() -> Band {
        Band { level: 0.0, before: [0.0; 8], lately: 0.0, loudest: 0.0, peak: 0.0, rises: 0.0, spread: 0.0, rising: false }
    }

    fn step(&mut self, loudness: f32) -> Move {
        let level = loudness.max(self.level * (-STEP_S / FALL_S).exp());
        self.level = level;
        let before = self.before.iter().copied().fold(f32::INFINITY, f32::min);
        self.before.rotate_left(1);
        self.before[7] = level;
        self.loudest = level.max(self.loudest * (-STEP_S / LOUDEST_S).exp());
        self.peak = level.max(self.peak * (-STEP_S / PEAK_S).exp());
        let jump = level / self.lately.max(FLOOR);
        self.lately += (level - self.lately) * (STEP_S / LATELY_S);
        let rise = (level / before.max(FLOOR)).ln().max(0.0);
        let bar = RISE.ln().max(self.rises + USUAL * self.spread);
        // A hit counts here only once and only up to the bar, so steady beats don't raise their
        // own bar.
        if !self.rising {
            let counted = rise.min(bar);
            self.rises += (counted - self.rises) * (STEP_S / USUAL_S);
            self.spread += ((counted - self.rises).abs() - self.spread) * (STEP_S / USUAL_S);
        }
        self.rising = rise > bar;
        let loud = level > (FLOOR * 2.0).max(self.loudest * OF_LOUDEST);
        let soft_bar = SOFT_RISE.ln().max(self.rises + SOFT_USUAL * self.spread);
        let audible = level > (FLOOR * 2.0).max(self.loudest * SOFT_OF_LOUDEST);
        Move {
            past: if loud { rise - bar } else { -1.0 },
            soft_past: if audible { rise - soft_bar } else { -1.0 },
            jump,
            of_peak: (level / self.peak.max(FLOOR)).powf(CONTRAST),
            energy: level * level,
            rise: (level * level - before * before).max(0.0),
            loud,
        }
    }
}

/// A two-pole Butterworth filter (the RBJ cookbook's), low- or high-pass: sharper than a
/// one-pole one, so a band hardly hears its neighbours.
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    state: [f32; 2],
}

impl Biquad {
    fn new() -> Biquad {
        Biquad { b: [0.0; 3], a: [0.0; 2], state: [0.0; 2] }
    }

    fn tune(&mut self, hz: f32, rate: f32, high: bool) {
        // Kept below half the rate, where a filter can't be.
        let (sin, cos) = (std::f32::consts::TAU * hz / rate).min(3.0).sin_cos();
        let alpha = sin * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high { ((1.0 + cos) / 2.0, -(1.0 + cos)) } else { ((1.0 - cos) / 2.0, 1.0 - cos) };
        self.b = [b0 / a0, b1 / a0, b0 / a0];
        self.a = [-2.0 * cos / a0, (1.0 - alpha) / a0];
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.state[0];
        self.state[0] = self.b[1] * x - self.a[0] * y + self.state[1];
        self.state[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

pub struct Pulse {
    /// Two low-pass filters in a row for the bass, a high-pass above it and a low-pass below the
    /// top for the middle, a high-pass for the top, and one for the punch (of the bass).
    low: [f32; 2],
    middle: [Biquad; 2],
    top: Biquad,
    punch: Biquad,
    tuned_for: f32,
    /// The step being measured: each band's sum of squares, and its samples so far.
    sums: [f32; 4],
    count: usize,
    /// The bass's and the punch's mean square over the last steps: measured over 5 ms they
    /// wobble even in a steady rumble, being so low.
    bass_steps: [f32; BASS_STEPS],
    punch_steps: [f32; PUNCH_STEPS.len()],
    /// The bass, the middle, the top, everything above the bass, and the punch.
    bands: [Band; 5],
    /// Since the last beat, and how strong it was, and since the last hit too weak to be one,
    /// and how clear and strong that was.
    since: f32,
    last: f32,
    since_weak: f32,
    weak: (f32, f32),
    /// Samples heard, for when each step is.
    heard: u64,
    /// When a band was last loud, and how the sound is now.
    loud_at: f64,
    sound: Sound,
    clock: Clock,
    /// Without the clock (to compare): every beat is a hit, as before it.
    #[cfg(test)]
    hits_only: bool,
    /// Each step's strength and clarity, to see what the bands heard.
    #[cfg(test)]
    trace: Vec<(f64, f32, f32)>,
    /// The hits given to the clock: when noticed, how late, strength, clarity, strong enough.
    #[cfg(test)]
    hit_trace: Vec<(f64, f64, f32, f32, bool)>,
}

impl Pulse {
    pub fn new() -> Pulse {
        Pulse {
            low: [0.0; 2],
            middle: [Biquad::new(), Biquad::new()],
            top: Biquad::new(),
            punch: Biquad::new(),
            tuned_for: 0.0,
            sums: [0.0; 4],
            count: 0,
            bass_steps: [0.0; BASS_STEPS],
            punch_steps: [0.0; PUNCH_STEPS.len()],
            bands: [Band::new(), Band::new(), Band::new(), Band::new(), Band::new()],
            since: GAP_S,
            last: 0.0,
            since_weak: GAP_S,
            weak: (0.0, 0.0),
            heard: 0,
            loud_at: f64::NEG_INFINITY,
            sound: Sound { level: 0.0, loud_at: f64::NEG_INFINITY, silent: FLOOR * 2.0 },
            clock: Clock::new(),
            #[cfg(test)]
            hits_only: false,
            #[cfg(test)]
            trace: Vec::new(),
            #[cfg(test)]
            hit_trace: Vec::new(),
        }
    }

    /// Without the clock, to compare: every beat is a hit.
    #[cfg(test)]
    pub fn hits_only() -> Pulse {
        Pulse { hits_only: true, ..Pulse::new() }
    }

    /// The hits given to the clock so far.
    #[cfg(test)]
    pub fn hit_trace(&self) -> &[(f64, f64, f32, f32, bool)] {
        &self.hit_trace
    }

    /// Takes the next samples (mono). Gives a beat in them (strength 0..=1), or one due before
    /// the next samples are likely to come, if there is one. `lift` is how much an equalizer
    /// raised the bass over the rest (1: not at all): with that taken back out, calm music stays
    /// calm however much bass is added.
    pub fn feed(&mut self, samples: &[f32], rate: u32, lift: f32) -> Option<Beat> {
        let rate = rate.max(1) as f32;
        if rate != self.tuned_for {
            self.middle[0].tune(BASS_HZ, rate, true);
            self.middle[1].tune(TOP_HZ, rate, false);
            self.top.tune(TOP_HZ, rate, true);
            self.punch.tune(PUNCH_HZ, rate, true);
            self.tuned_for = rate;
        }
        let k = 1.0 - (-std::f32::consts::TAU * BASS_HZ / rate).exp();
        let step = ((rate * STEP_S) as usize).max(1);
        let mut told = None;
        for &x in samples {
            self.heard += 1;
            let x = if x.is_finite() { x } else { 0.0 };
            self.low[0] += (x - self.low[0]) * k;
            self.low[1] += (self.low[0] - self.low[1]) * k;
            let above_bass = self.middle[0].run(x);
            let mid = self.middle[1].run(above_bass);
            let top = self.top.run(x);
            let punch = self.punch.run(self.low[1]);
            self.sums[0] += self.low[1] * self.low[1];
            self.sums[1] += mid * mid;
            self.sums[2] += top * top;
            self.sums[3] += punch * punch;
            self.count += 1;
            if self.count >= step {
                let [low, mid, top, punch] = self.sums.map(|sum| sum / self.count as f32);
                (self.sums, self.count) = ([0.0; 4], 0);
                let now = self.heard as f64 / f64::from(rate);
                told = Told::and(told, self.step([low, mid, top, punch], lift, now));
            }
        }
        // A beat due before the next samples come is told now, so it isn't seen late.
        let end = self.heard as f64 / f64::from(rate);
        let early = (samples.len() as f64 / f64::from(rate)).min(EARLY_S);
        told = Told::and(told, self.clock.due(end + early, &self.sound));
        told.map(|told| match told {
            Told::New { at, strength } => Beat { ago: (end - at) as f32, strength, again: false },
            Told::Again { strength } => Beat { ago: 0.0, strength, again: true },
        })
    }

    /// One step, from each band's mean square, ending at `now` (seconds heard).
    fn step(&mut self, [low, mid, top, punch]: [f32; 4], lift: f32, now: f64) -> Option<Told> {
        self.since += STEP_S;
        self.bass_steps.rotate_left(1);
        self.bass_steps[BASS_STEPS - 1] = low;
        let low = self.bass_steps.iter().sum::<f32>() / BASS_STEPS as f32;
        self.punch_steps.rotate_left(1);
        self.punch_steps[PUNCH_STEPS.len() - 1] = punch;
        let punch = self.punch_steps.iter().zip(PUNCH_STEPS).map(|(step, weight)| step * weight).sum::<f32>();
        let [bass_band, mid_band, top_band, upper_band, punch_band] = &mut self.bands;
        let (bass, middle, high, upper) = (bass_band.step(low.sqrt()), mid_band.step(mid.sqrt()), top_band.step(top.sqrt()), upper_band.step((mid + top).sqrt()));
        let punch = punch_band.step(punch.sqrt());
        // The bass counts when it's most of what's new, with the equalizer's lift taken out.
        let lift = (lift * lift).max(1e-3);
        let new = bass.rise / lift;
        let share = new / (new + middle.rise + SETTLED * (bass.energy / lift + middle.energy)).max(1e-12);
        let from_bass = ramp(bass.past, (0.0, KNEE)) * ramp(bass.jump, JUMP) * bass.of_peak * ramp(share, BASS_SHARE);
        let clear_bass = ramp(bass.soft_past, (0.0, SOFT_KNEE)) * ramp(bass.jump, SOFT_JUMP) * ramp(share, BASS_SHARE);
        // A kick under a held sub-bass shows in its punch.
        let new = punch.rise / lift;
        let share = new / (new + middle.rise + SETTLED * (punch.energy / lift + middle.energy)).max(1e-12);
        let clear_punch = ramp(punch.soft_past, (0.0, SOFT_KNEE)) * ramp(punch.jump, SOFT_JUMP) * ramp(share, BASS_SHARE);
        // Above it, when what's new is noise and not only the very top.
        let noisy = high.rise / (middle.rise + high.rise).max(1e-12);
        let wide = ramp(noisy, NOISY) * (1.0 - (1.0 - TOP_ONLY_COUNTS) * ramp(noisy, TOP_ONLY));
        let spike = ramp(upper.past, (0.0, KNEE)) * ramp(upper.jump, JUMP) * upper.of_peak * wide;
        let clear_spike = ramp(upper.soft_past, (0.0, SOFT_KNEE)) * ramp(upper.jump, SOFT_JUMP) * wide;
        let strength = from_bass.max(spike);
        // How sure the gentler bars are of a hit, and how strong it is by them.
        let clarity = clear_bass.max(clear_punch).max(clear_spike);
        let late = if strength >= WEAK || clear_bass.max(clear_spike) >= clear_punch { NOTICED_S } else { NOTICED_IN_PUNCH_S };
        let soft = (clear_bass * bass.of_peak).max(clear_punch * punch.of_peak).max(clear_spike * upper.of_peak);
        if bass.loud || upper.loud {
            self.loud_at = now;
        }
        self.sound = Sound { level: (bass.energy + upper.energy).sqrt(), loud_at: self.loud_at, ..self.sound };
        #[cfg(test)]
        {
            self.trace.push((now, strength, clarity));
            if self.hits_only {
                return self.hear(strength, clarity, soft).filter(|&(_, fired)| fired).map(|(strength, _)| {
                    if self.since > 0.0 { Told::Again { strength } } else { Told::New { at: now, strength } }
                });
            }
        }
        let due = self.clock.due(now, &self.sound);
        let heard = self.hear(strength, clarity, soft);
        #[cfg(test)]
        if let Some((strength, fired)) = heard {
            self.hit_trace.push((now, late, strength, clarity, fired));
        }
        let hit = heard.map(|(strength, fired)| self.clock.hit(now, late, strength, clarity, fired));
        Told::and(due, hit.flatten())
    }

    /// Whether this step has a hit, and how strong: strong enough to be a beat by itself (true),
    /// or only clear enough by the gentler bars to help keep the beat (false).
    fn hear(&mut self, strength: f32, clarity: f32, soft: f32) -> Option<(f32, bool)> {
        self.since_weak += STEP_S;
        if strength < WEAK {
            let grown = clarity > self.weak.0 + GROWN * 2.0 || soft > self.weak.1 + GROWN;
            let growing = self.since_weak < GROWING_S && grown;
            if growing || (clarity >= NEAR_CLEAR && soft >= HEARD && self.since >= GAP_S && self.since_weak >= GAP_S / 2.0) {
                if !growing {
                    self.since_weak = 0.0;
                }
                self.weak = (clarity, soft);
                return Some((soft.max(strength), false));
            }
            return None;
        }
        let growing = self.since < GROWING_S && strength > self.last + GROWN;
        if growing {
            self.last = strength;
            return Some((strength, true));
        }
        if self.since < GAP_S && strength < self.last + STRONGER {
            return None;
        }
        (self.since, self.last, self.since_weak, self.weak) = (0.0, strength, 0.0, (clarity, soft));
        Some((strength, true))
    }
}

#[cfg(test)]
mod tests;
