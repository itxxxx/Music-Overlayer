//! The beat of what's playing, as the Electron app measures it (tempo-math.ts and tempo.ts): an
//! onset envelope from the audio, its autocorrelation, and the tempo whose beats line up best
//! with that envelope's repetitions. The Electron app searched around the original song's tempo;
//! here nothing is known about the song, so the search spans a wide range of tempos and the
//! lyrics side folds the answer to half or double where needed (see `lyrics_speed_with_beat`).

/// Samples per envelope frame: about 187 frames a second at 48 kHz.
pub const ONSET_HOP: usize = 256;
/// How many beats' worth of repetition count towards a tempo's score.
const BEATS: usize = 8;
/// Below this the beat didn't stand out clearly enough to trust (see `confidence_of`).
pub const CONFIDENT: f64 = 0.5;
/// The tempos searched: wider than an octave, so every song has a version of its beat in it.
pub const MIN_BPM: f64 = 60.0;
pub const MAX_BPM: f64 = 200.0;
/// Between a tempo and its half or double that fit alike, the one nearest this wins.
const PREFERRED_BPM: f64 = 120.0;

/// One-pole low-pass coefficient for a cut-off frequency.
fn one_pole(cutoff_hz: f64, sample_rate: f64) -> f64 {
    1.0 - (-2.0 * std::f64::consts::PI * cutoff_hz / sample_rate).exp()
}

/// Turns audio into an onset envelope, one value per ONSET_HOP samples: the rise in loudness of
/// the lows (kick, bass), mids and highs (snare, hats), each on a log scale and only counted
/// when it goes up, summed. Feed it blocks of any size; it keeps its place between them.
pub struct OnsetDetector {
    pub fps: f64,
    pub sample_rate: u32,
    a_low: f64,
    a_mid: f64,
    a_high: f64,
    low: f64,
    mid_low: f64,
    high_low: f64,
    e_low: f64,
    e_mid: f64,
    e_high: f64,
    count: usize,
    last: [f64; 3],
    primed: bool,
}

impl OnsetDetector {
    pub fn new(sample_rate: u32) -> OnsetDetector {
        let rate = f64::from(sample_rate);
        OnsetDetector {
            fps: rate / ONSET_HOP as f64,
            sample_rate,
            a_low: one_pole(180.0, rate),
            a_mid: one_pole(220.0, rate),
            a_high: one_pole(2200.0, rate),
            low: 0.0,
            mid_low: 0.0,
            high_low: 0.0,
            e_low: 0.0,
            e_mid: 0.0,
            e_high: 0.0,
            count: 0,
            last: [0.0; 3],
            primed: false,
        }
    }

    /// Adds this block's envelope values to `out`.
    pub fn process(&mut self, samples: &[f32], out: &mut Vec<f64>) {
        for &x in samples {
            let x = f64::from(x);
            self.low += self.a_low * (x - self.low);
            self.mid_low += self.a_mid * (x - self.mid_low);
            self.high_low += self.a_high * (x - self.high_low);
            let mid = self.high_low - self.mid_low;
            let high = x - self.high_low;
            self.e_low += self.low * self.low;
            self.e_mid += mid * mid;
            self.e_high += high * high;
            self.count += 1;
            if self.count < ONSET_HOP {
                continue;
            }
            let levels = [(1e-7 + self.e_low).ln(), (1e-7 + self.e_mid).ln(), (1e-7 + self.e_high).ln()];
            let mut rise = 0.0;
            if self.primed {
                for b in 0..3 {
                    rise += (levels[b] - self.last[b]).max(0.0);
                }
            }
            self.last = levels;
            self.primed = true;
            out.push(rise);
            self.count = 0;
            self.e_low = 0.0;
            self.e_mid = 0.0;
            self.e_high = 0.0;
        }
    }
}

/// The envelope with its slow swells taken out (a moving average over about half a second
/// subtracted, what's left below zero dropped), then centred on zero: only the sharp starts of
/// sounds remain, which is what repeats with the beat.
fn sharpen(envelope: &[f64], fps: f64) -> Vec<f64> {
    let n = envelope.len();
    let half = ((fps * 0.25).round() as usize).max(1);
    let mut prefix = vec![0.0; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + envelope[i];
    }
    let mut out = vec![0.0; n];
    let mut sum = 0.0;
    for i in 0..n {
        let from = i.saturating_sub(half);
        let to = (i + half + 1).min(n);
        let local = (prefix[to] - prefix[from]) / (to - from) as f64;
        out[i] = (envelope[i] - local).max(0.0);
        sum += out[i];
    }
    let mean = sum / n.max(1) as f64;
    for value in &mut out {
        *value -= mean;
    }
    out
}

/// Autocorrelation up to `max_lag`, divided by the value at lag 0 (so 1 there, ±1 at most).
fn autocorrelation(x: &[f64], max_lag: usize) -> Vec<f64> {
    let n = x.len();
    let mut acf: Vec<f64> = (0..=max_lag)
        .map(|lag| if lag >= n { 0.0 } else { x[..n - lag].iter().zip(&x[lag..]).map(|(a, b)| a * b).sum::<f64>() / (n - lag) as f64 })
        .collect();
    let zero = if acf[0] != 0.0 { acf[0] } else { 1.0 };
    for value in &mut acf {
        *value /= zero;
    }
    acf
}

fn at(acf: &[f64], lag: f64) -> f64 {
    if lag < 0.0 {
        return 0.0;
    }
    let i = lag.floor() as usize;
    if i + 1 >= acf.len() {
        return 0.0;
    }
    let t = lag - i as f64;
    acf[i] * (1.0 - t) + acf[i + 1] * t
}

/// How well a beat every `lag` frames matches: the average over its first BEATS repeats.
fn beat_score(acf: &[f64], lag: f64) -> f64 {
    let mut sum = 0.0;
    let mut used = 0;
    for k in 1..=BEATS {
        let position = k as f64 * lag;
        if position + 1.0 >= acf.len() as f64 {
            break;
        }
        sum += at(acf, position);
        used += 1;
    }
    if used >= 2 { sum / used as f64 } else { 0.0 }
}

#[derive(Clone, Copy, Debug)]
pub struct Estimate {
    pub bpm: f64,
    /// 0..1: how far the best tempo's beat stands out from the rest (CONFIDENT and up is usable).
    pub confidence: f64,
}

/// The tempo, from `min_bpm` to `max_bpm`, whose beat lines up best with the envelope's
/// repetitions. Half and double tempo line up too (every other beat is still a beat): when both
/// are in range and score alike, the one nearest `prefer_bpm` wins.
pub fn estimate_tempo(envelope: &[f64], fps: f64, min_bpm: f64, max_bpm: f64, prefer_bpm: f64) -> Option<Estimate> {
    if !(min_bpm > 0.0 && max_bpm > min_bpm) || (envelope.len() as f64) < fps * 6.0 {
        return None;
    }
    let x = sharpen(envelope, fps);
    let lag_of = |bpm: f64| 60.0 / bpm * fps;
    let max_lag = ((x.len() as f64 * 0.6).floor() as usize).min((lag_of(min_bpm) * BEATS as f64).ceil() as usize + 2);
    if (max_lag as f64) < lag_of(min_bpm) * 2.0 {
        return None;
    }
    let acf = autocorrelation(&x, max_lag);
    let score_of = |bpm: f64| beat_score(&acf, lag_of(bpm));

    // Coarse search in 0.2% steps (as the Electron app's 0.002 ratio steps), then a finer one.
    let mut tempos = Vec::new();
    let mut scores = Vec::new();
    let mut bpm = min_bpm;
    while bpm <= max_bpm * (1.0 + 1e-9) {
        tempos.push(bpm);
        scores.push(score_of(bpm));
        bpm *= 1.002;
    }
    let mut sorted = scores.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    let refine = |center: f64| -> (f64, f64) {
        let mut best = (center, score_of(center));
        let mut step = -0.003;
        while step <= 0.003 + 1e-12 {
            let bpm = center * (1.0 + step);
            if (min_bpm..=max_bpm).contains(&bpm) {
                let score = score_of(bpm);
                if score > best.1 {
                    best = (bpm, score);
                }
            }
            step += 0.0002;
        }
        best
    };
    let top = scores.iter().enumerate().fold(0, |best, (i, s)| if *s > scores[best] { i } else { best });
    let mut best = refine(tempos[top]);

    // Half or double the tempo: pick between them as described above.
    for factor in [0.5, 2.0] {
        let other = best.0 * factor;
        if other < min_bpm || other > max_bpm {
            continue;
        }
        let candidate = refine(other);
        let alike = candidate.1 >= best.1 * 0.85;
        if alike && (candidate.0 / prefer_bpm).ln().abs() < (best.0 / prefer_bpm).ln().abs() {
            best = candidate;
        }
    }
    Some(Estimate { bpm: best.0, confidence: confidence_of(best.1, median) })
}

/// A beat that's really there makes the envelope repeat strongly at its lag and much less
/// elsewhere; noise repeats about as weakly everywhere.
fn confidence_of(best: f64, median: f64) -> f64 {
    ((best - median) / 0.12).clamp(0.0, 1.0)
}

/// The envelope kept for each estimate.
const KEEP_S: f64 = 25.0;
/// No estimate before this much has been heard.
const MIN_S: f64 = 10.0;
/// Two estimates this close (0.5%) agree.
const AGREE: f64 = 0.005;
/// Done once this many estimates in a row agreed.
const STABLE_COUNT: u32 = 3;
/// Heard this long without a clear beat: give up (the beat stays unknown).
const GIVE_UP_S: f64 = 45.0;

/// Whether two tempos are the same beat, possibly one at half or double the other.
fn same_beat(a: f64, b: f64) -> bool {
    let octaves = (a / b).log2();
    (octaves - octaves.round()).abs() * std::f64::consts::LN_2 <= AGREE.ln_1p()
}

/// One song's measurement: the envelope heard so far, and the answers.
pub struct Measurement {
    pub done: bool,
    detector: Option<OnsetDetector>,
    envelope: Vec<f64>,
    /// Envelope frames heard in all, for giving up.
    heard: usize,
    pub bpm: Option<f64>,
    agreed: u32,
    last: Option<f64>,
}

impl Measurement {
    pub fn new() -> Measurement {
        Measurement { done: false, detector: None, envelope: Vec::new(), heard: 0, bpm: None, agreed: 0, last: None }
    }

    /// Adds audio heard (mono, at `sample_rate`).
    pub fn feed(&mut self, samples: &[f32], sample_rate: u32) {
        if self.done {
            return;
        }
        if self.detector.as_ref().is_none_or(|d| d.sample_rate != sample_rate) {
            // Another sample rate: what was heard so far no longer lines up in time.
            self.detector = Some(OnsetDetector::new(sample_rate));
            self.envelope.clear();
        }
        let Some(detector) = self.detector.as_mut() else { return };
        let before = self.envelope.len();
        detector.process(samples, &mut self.envelope);
        self.heard += self.envelope.len() - before;
        let keep = (KEEP_S * detector.fps).ceil() as usize;
        if self.envelope.len() as f64 > keep as f64 * 1.5 {
            self.envelope.drain(..self.envelope.len() - keep);
        }
    }

    /// A new estimate from what's been heard (every couple of seconds). Returns the estimate
    /// made, if any, for the log.
    pub fn step(&mut self) -> Option<Estimate> {
        let fps = self.detector.as_ref()?.fps;
        if self.done {
            return None;
        }
        if self.bpm.is_none() && self.heard as f64 >= GIVE_UP_S * fps {
            self.done = true;
            self.envelope = Vec::new();
            return None;
        }
        if (self.envelope.len() as f64) < MIN_S * fps {
            return None;
        }
        let keep = (KEEP_S * fps).ceil() as usize;
        let recent = &self.envelope[self.envelope.len().saturating_sub(keep)..];
        let estimate = estimate_tempo(recent, fps, MIN_BPM, MAX_BPM, PREFERRED_BPM)?;
        if estimate.confidence < CONFIDENT {
            self.last = None;
            self.agreed = 0;
            return Some(estimate);
        }
        let agrees = self.last.is_some_and(|last| same_beat(estimate.bpm, last));
        self.agreed = if agrees { self.agreed + 1 } else { 1 };
        self.last = Some(estimate.bpm);
        // Two in a row that agree: worth using. Three: settled, stop listening.
        if self.agreed >= 2 {
            self.bpm = Some(estimate.bpm);
        }
        if self.agreed >= STABLE_COUNT {
            self.done = true;
            self.envelope = Vec::new();
        }
        Some(estimate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48000;

    /// A click track: a short decaying noise burst on every beat, a softer one between beats,
    /// over quiet noise, so it isn't too clean to be real.
    fn clicks(bpm: f64, seconds: f64, offbeats: bool) -> Vec<f32> {
        let n = (seconds * f64::from(RATE)) as usize;
        let mut seed = 0x1234_5678u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        let period = 60.0 / bpm * f64::from(RATE);
        (0..n)
            .map(|i| {
                let phase = i as f64 % period;
                let half = (i as f64 + period / 2.0) % period;
                let mut x = noise() * 0.01;
                if phase < 2400.0 {
                    x += noise() * 0.8 * (-phase / 400.0).exp() as f32;
                }
                if offbeats && half < 2400.0 {
                    x += noise() * 0.25 * (-half / 300.0).exp() as f32;
                }
                x
            })
            .collect()
    }

    fn envelope_of(samples: &[f32]) -> (Vec<f64>, f64) {
        let mut detector = OnsetDetector::new(RATE);
        let mut out = Vec::new();
        for block in samples.chunks(441) {
            detector.process(block, &mut out);
        }
        (out, detector.fps)
    }

    fn near(got: f64, want: f64) -> bool {
        (got / want - 1.0).abs() < 0.005
    }

    #[test]
    fn envelope_rate_and_onsets() {
        let (envelope, fps) = envelope_of(&clicks(120.0, 4.0, false));
        assert!((fps - 187.5).abs() < 1e-9);
        assert_eq!(envelope.len(), 4 * 48000 / ONSET_HOP);
        // The strongest rises sit on the beats, every half second.
        let mut peaks: Vec<usize> = (1..envelope.len() - 1).filter(|&i| envelope[i] > 5.0).collect();
        peaks.dedup_by(|a, b| a.abs_diff(*b) < 10);
        assert!(peaks.len() >= 7, "{peaks:?}");
        for pair in peaks.windows(2) {
            assert!((pair[1] - pair[0]).abs_diff(94) <= 2, "{peaks:?}");
        }
    }

    #[test]
    fn finds_known_tempos() {
        for (bpm, offbeats) in [(120.0, false), (87.0, false), (87.0, true), (140.0, true), (100.0, false)] {
            let (envelope, fps) = envelope_of(&clicks(bpm, 20.0, offbeats));
            let estimate = estimate_tempo(&envelope, fps, MIN_BPM, MAX_BPM, PREFERRED_BPM).expect("an estimate");
            assert!(near(estimate.bpm, bpm), "{bpm} BPM: got {estimate:?}");
            assert!(estimate.confidence >= CONFIDENT, "{bpm} BPM: {estimate:?}");
        }
    }

    #[test]
    fn half_and_double_go_to_the_preferred_one() {
        // 160 fits at 80 too (every other beat); 160 is nearer 120. Equally, 64 is a tempo whose
        // double (128) only scores on the off-beats, so it stays at 64.
        let (envelope, fps) = envelope_of(&clicks(160.0, 20.0, false));
        let estimate = estimate_tempo(&envelope, fps, MIN_BPM, MAX_BPM, PREFERRED_BPM).unwrap();
        assert!(near(estimate.bpm, 160.0), "{estimate:?}");
        let low = estimate_tempo(&envelope, fps, MIN_BPM, MAX_BPM, 70.0).unwrap();
        assert!(near(low.bpm, 80.0), "preferring 70: {low:?}");
        let (envelope, fps) = envelope_of(&clicks(64.0, 20.0, false));
        let estimate = estimate_tempo(&envelope, fps, MIN_BPM, MAX_BPM, PREFERRED_BPM).unwrap();
        assert!(near(estimate.bpm, 64.0), "{estimate:?}");
        // The Electron app's own search, around an original tempo: a 0.8x slowed 120 BPM song.
        let (envelope, fps) = envelope_of(&clicks(96.0, 20.0, true));
        let ratio = estimate_tempo(&envelope, fps, 0.6 * 120.0, 1.6 * 120.0, 120.0).unwrap().bpm / 120.0;
        assert!((ratio - 0.8).abs() < 0.004, "{ratio}");
    }

    #[test]
    fn noise_has_no_confident_beat() {
        let mut seed = 99u32;
        let noise: Vec<f32> = (0..48000 * 15)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let (envelope, fps) = envelope_of(&noise);
        let estimate = estimate_tempo(&envelope, fps, MIN_BPM, MAX_BPM, PREFERRED_BPM).unwrap();
        assert!(estimate.confidence < CONFIDENT, "{estimate:?}");
    }

    #[test]
    fn measurement_settles_and_gives_up() {
        let mut measurement = Measurement::new();
        let audio = clicks(87.0, 40.0, true);
        let second = RATE as usize;
        let mut settled_at = None;
        for (index, block) in audio.chunks(second * 2).enumerate() {
            measurement.feed(block, RATE);
            measurement.step();
            if measurement.done {
                settled_at = Some((index + 1) * 2);
                break;
            }
        }
        assert!(near(measurement.bpm.unwrap(), 87.0), "{:?}", measurement.bpm);
        // Three estimates in a row, two seconds apart, from 10 s on.
        assert_eq!(settled_at, Some(14));

        let mut measurement = Measurement::new();
        let silence = vec![0.0f32; second * 2];
        for _ in 0..30 {
            measurement.feed(&silence, RATE);
            measurement.step();
        }
        assert!(measurement.done && measurement.bpm.is_none());
    }

    #[test]
    fn beats_agree_across_octaves() {
        assert!(same_beat(120.0, 120.5));
        assert!(same_beat(120.0, 60.1));
        assert!(same_beat(87.0, 174.3));
        assert!(!same_beat(120.0, 121.0));
        assert!(!same_beat(120.0, 90.0));
    }
}
