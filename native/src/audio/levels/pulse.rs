//! The beats as they happen: a jump in the bass against how loud the bass has been lately. Works
//! on the samples directly, so a kick is noticed within about 10 ms.

/// Only what's below this counts as bass (kicks and bass lines).
const CUTOFF_HZ: f32 = 140.0;
/// The bass is measured in steps this long.
const STEP_S: f32 = 0.005;
/// How fast "lately" forgets, and how fast the bass level falls after a hit.
const LATELY_S: f32 = 1.2;
const FALL_S: f32 = 0.07;
/// A beat is this much louder than the bass has been lately...
const JUMP: f32 = 1.45;
/// ...and this much louder than just before it.
const RISE: f32 = 1.45;
/// Quieter than this is silence.
const FLOOR: f32 = 0.0015;
/// Beats are at least this far apart (240 a minute).
const GAP_S: f32 = 0.25;

pub struct Pulse {
    /// Two low-pass filters in a row.
    low: [f32; 2],
    /// The step being measured: its sum of squares and its samples so far.
    sum: f32,
    count: usize,
    /// The bass level: up at once, down slowly. And as it was over the last steps.
    level: f32,
    before: [f32; 8],
    lately: f32,
    since: f32,
}

impl Pulse {
    pub fn new() -> Pulse {
        Pulse { low: [0.0; 2], sum: 0.0, count: 0, level: 0.0, before: [0.0; 8], lately: 0.0, since: GAP_S }
    }

    /// Takes the next samples (mono). Gives the strength (0..=1) of a beat in them, if there is one.
    pub fn feed(&mut self, samples: &[f32], rate: u32) -> Option<f32> {
        let rate = rate.max(1) as f32;
        let k = 1.0 - (-std::f32::consts::TAU * CUTOFF_HZ / rate).exp();
        let step = ((rate * STEP_S) as usize).max(1);
        let mut beat: Option<f32> = None;
        for &x in samples {
            let x = if x.is_finite() { x } else { 0.0 };
            self.low[0] += (x - self.low[0]) * k;
            self.low[1] += (self.low[0] - self.low[1]) * k;
            self.sum += self.low[1] * self.low[1];
            self.count += 1;
            if self.count >= step {
                let loudness = (self.sum / self.count as f32).sqrt();
                (self.sum, self.count) = (0.0, 0);
                if let Some(strength) = self.step(loudness) {
                    beat = Some(beat.map_or(strength, |other| other.max(strength)));
                }
            }
        }
        beat
    }

    fn step(&mut self, loudness: f32) -> Option<f32> {
        self.since += STEP_S;
        self.level = loudness.max(self.level * (-STEP_S / FALL_S).exp());
        let before = self.before.iter().copied().fold(f32::INFINITY, f32::min);
        self.before.rotate_left(1);
        self.before[7] = self.level;
        let jump = self.level / self.lately.max(FLOOR);
        let beat = self.level > FLOOR * 2.0 && jump > JUMP && self.level > before * RISE && self.since >= GAP_S;
        self.lately += (self.level - self.lately) * (STEP_S / LATELY_S);
        if !beat {
            return None;
        }
        self.since = 0.0;
        Some((0.45 + (jump - JUMP) * 0.35).clamp(0.45, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// When beats come, in seconds, hearing `sound` (a function of time) for `seconds`.
    fn beats(seconds: f32, sound: impl Fn(f32) -> f32) -> Vec<f32> {
        let mut pulse = Pulse::new();
        let samples: Vec<f32> = (0..(seconds * RATE as f32) as usize).map(|i| sound(i as f32 / RATE as f32)).collect();
        samples
            .chunks(480)
            .enumerate()
            .filter_map(|(i, chunk)| pulse.feed(chunk, RATE).map(|_| (i + 1) as f32 * 0.01))
            .collect()
    }

    /// A kick drum every `every` seconds: a 60 Hz thump dying away.
    fn kick(t: f32, every: f32) -> f32 {
        let t = t % every;
        (std::f32::consts::TAU * 60.0 * t).sin() * (-t / 0.09).exp() * 0.6
    }

    fn hiss(t: f32) -> f32 {
        ((t * 91_733.0).sin() * 43_758.547).fract() * 0.2
    }

    #[test]
    fn every_kick_is_a_beat_soon_after_it() {
        for (volume, every) in [(1.0, 0.5), (0.05, 0.5), (1.0, 0.35), (1.0, 0.8)] {
            let found = beats(10.0, |t| volume * (kick(t, every) + hiss(t) + 0.12 * (t * 440.0 * std::f32::consts::TAU).sin()));
            let expected = (10.0 / every).ceil() as usize;
            assert!(found.len().abs_diff(expected) <= 1, "{} beats instead of {expected} at {volume}, {every}: {found:?}", found.len());
            for at in found {
                assert!(at % every <= 0.04 || every - at % every < 0.005, "a beat at {at} with a kick every {every}");
            }
        }
    }

    #[test]
    fn steady_sound_and_silence_have_no_beats() {
        assert!(beats(5.0, |_| 0.0).is_empty());
        // Only the start of a held bass note counts.
        assert!(beats(8.0, |t| 0.4 * (t * 55.0 * std::f32::consts::TAU).sin()).len() <= 2);
        assert!(beats(8.0, |t| 0.4 * (t * 1200.0 * std::f32::consts::TAU).sin()).len() <= 1);
    }
}
