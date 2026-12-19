//! Moves sound from the cable's clock to the speakers' clock. Even at the same nominal rate the
//! two drift apart, so the ratio is adjusted continually (by the caller) to keep the output
//! buffer near its target. A windowed-sinc interpolator (32 taps, Kaiser window, 256 phases with
//! linear interpolation between them) keeps the top octave intact, which a cubic wouldn't at the
//! fractional offsets a near-1 ratio sweeps through.

const TAPS: usize = 32;
const HALF: usize = TAPS / 2;
const PHASES: usize = 256;
const KAISER_BETA: f64 = 7.0;
/// Input kept waiting at most (frames), beyond which the oldest is dropped.
const MAX_PENDING: usize = 48000;

pub struct Resampler {
    /// (PHASES + 1) rows of TAPS coefficients: row p is for a fractional offset p / PHASES.
    table: Vec<f32>,
    channels: usize,
    fifo: Vec<Vec<f32>>,
    /// Where the next output is read, in input frames from the start of the fifo.
    pos: f64,
    /// Input frames per output frame.
    step: f64,
    nominal: f64,
    coefs: [f32; TAPS],
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(in_rate: f64, out_rate: f64, channels: usize) -> Resampler {
        let nominal = in_rate / out_rate;
        // Downsampling: cut at the lower Nyquist, so nothing folds back down.
        let cutoff = (out_rate / in_rate).min(1.0);
        let mut table = vec![0.0f32; (PHASES + 1) * TAPS];
        let i0_beta = bessel_i0(KAISER_BETA);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row = &mut table[p * TAPS..(p + 1) * TAPS];
            let mut sum = 0.0;
            let mut values = [0.0f64; TAPS];
            for (j, v) in values.iter_mut().enumerate() {
                // Tap j is input frame (i - HALF + 1 + j); the output sits at i + frac.
                let t = j as f64 - (HALF as f64 - 1.0) - frac;
                let x = t / HALF as f64;
                let window = if x.abs() >= 1.0 { 0.0 } else { bessel_i0(KAISER_BETA * (1.0 - x * x).sqrt()) / i0_beta };
                let arg = std::f64::consts::PI * cutoff * t;
                let sinc = if t.abs() < 1e-12 { 1.0 } else { arg.sin() / arg };
                *v = cutoff * sinc * window;
                sum += *v;
            }
            // Unity gain at DC for every phase.
            for (r, v) in row.iter_mut().zip(values) {
                *r = (v / sum) as f32;
            }
        }
        let mut r = Resampler {
            table,
            channels: channels.max(1),
            fifo: vec![Vec::with_capacity(4096); channels.max(1)],
            pos: 0.0,
            step: nominal,
            nominal,
            coefs: [0.0; TAPS],
        };
        r.reset();
        r
    }

    /// Back to the start, with silence as history.
    pub fn reset(&mut self) {
        for f in &mut self.fifo {
            f.clear();
            f.resize(HALF - 1, 0.0);
        }
        self.pos = (HALF - 1) as f64;
    }

    pub fn nominal(&self) -> f64 {
        self.nominal
    }

    /// The ratio as a correction of the nominal one (1.001: read 0.1% faster).
    pub fn set_correction(&mut self, correction: f64) {
        self.step = self.nominal * correction;
    }

    /// Input frames waiting to be read.
    pub fn pending(&self) -> f64 {
        (self.fifo[0].len() as f64 - self.pos).max(0.0)
    }

    pub fn push(&mut self, planar: &[Vec<f32>], frames: usize) {
        for c in 0..self.channels {
            let source = &planar[c.min(planar.len() - 1)];
            self.fifo[c].extend_from_slice(&source[..frames]);
        }
        let excess = self.fifo[0].len().saturating_sub(MAX_PENDING + TAPS);
        if excess > 0 {
            self.skip(excess as f64);
        }
    }

    /// Throws away this much input (to catch up after a hiccup).
    pub fn skip(&mut self, frames: f64) {
        self.pos += frames.max(0.0);
        self.compact();
    }

    /// How many output frames the waiting input can make.
    pub fn available(&self) -> usize {
        let last = self.fifo[0].len() as f64 - HALF as f64 - 1.0;
        if last < self.pos { 0 } else { ((last - self.pos) / self.step) as usize + 1 }
    }

    /// Makes up to `max` output frames into `out` (one Vec per channel, appended). Returns how many.
    pub fn produce(&mut self, out: &mut [Vec<f32>], max: usize) -> usize {
        let mut made = 0;
        let len = self.fifo[0].len();
        while made < max {
            let i = self.pos.floor() as usize;
            if i + HALF >= len {
                break;
            }
            let phase = (self.pos - i as f64) * PHASES as f64;
            let p = (phase as usize).min(PHASES - 1);
            let t = (phase - p as f64) as f32;
            let (a, b) = (&self.table[p * TAPS..(p + 1) * TAPS], &self.table[(p + 1) * TAPS..(p + 2) * TAPS]);
            for j in 0..TAPS {
                self.coefs[j] = a[j] + (b[j] - a[j]) * t;
            }
            let start = i + 1 - HALF;
            for (c, o) in out.iter_mut().enumerate().take(self.channels) {
                let window = &self.fifo[c][start..start + TAPS];
                let mut acc = 0.0f32;
                for j in 0..TAPS {
                    acc += window[j] * self.coefs[j];
                }
                o.push(acc);
            }
            self.pos += self.step;
            made += 1;
        }
        self.compact();
        made
    }

    /// Drops input no output needs any more.
    fn compact(&mut self) {
        let keep_from = (self.pos.floor() as usize + 1).saturating_sub(HALF).min(self.fifo[0].len());
        if keep_from > 0 {
            for f in &mut self.fifo {
                f.drain(..keep_from);
            }
            self.pos -= keep_from as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fits a sine at `freq` (least squares) and returns its amplitude and the residual's RMS.
    fn fit(samples: &[f32], freq: f64, rate: f64) -> (f64, f64) {
        let (mut ss, mut sc, mut cc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (n, &y) in samples.iter().enumerate() {
            let w = 2.0 * std::f64::consts::PI * freq * n as f64 / rate;
            let (s, c) = w.sin_cos();
            ss += s * s;
            sc += s * c;
            cc += c * c;
            ys += y as f64 * s;
            yc += y as f64 * c;
        }
        let det = ss * cc - sc * sc;
        let a = (ys * cc - yc * sc) / det;
        let b = (yc * ss - ys * sc) / det;
        let mut residual = 0.0;
        for (n, &y) in samples.iter().enumerate() {
            let w = 2.0 * std::f64::consts::PI * freq * n as f64 / rate;
            let e = y as f64 - (a * w.sin() + b * w.cos());
            residual += e * e;
        }
        ((a * a + b * b).sqrt(), (residual / samples.len() as f64).sqrt())
    }

    fn convert(in_rate: f64, out_rate: f64, freq: f64, correction: f64) -> Vec<f32> {
        let mut r = Resampler::new(in_rate, out_rate, 1);
        r.set_correction(correction);
        let input: Vec<f32> = (0..in_rate as usize).map(|n| (0.5 * (2.0 * std::f64::consts::PI * freq * n as f64 / in_rate).sin()) as f32).collect();
        let mut out = vec![Vec::new()];
        // In packets, as the cable delivers them.
        for chunk in input.chunks(441) {
            r.push(&[chunk.to_vec()], chunk.len());
            let n = r.available();
            assert_eq!(r.produce(&mut out, n), n);
        }
        out.remove(0)
    }

    #[test]
    fn same_rate_is_exact_at_whole_offsets() {
        let out = convert(48000.0, 48000.0, 1000.0, 1.0);
        // The silent history sits before the first input: no delay at whole offsets.
        let delay = 0;
        for n in 0..1000 {
            let want = (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * n as f64 / 48000.0).sin()) as f32;
            assert!((out[n + delay] - want).abs() < 1e-5);
        }
    }

    #[test]
    fn converts_rates_cleanly() {
        for (inr, outr, f) in [(44100.0, 48000.0, 1000.0), (48000.0, 44100.0, 1000.0), (48000.0, 48000.0, 15000.0), (44100.0, 96000.0, 12000.0)] {
            for correction in [1.0, 1.0013] {
                let out = convert(inr, outr, f, correction);
                let tail = &out[out.len() / 4..out.len() * 3 / 4];
                let (amp, residual) = fit(tail, f * correction, outr);
                let gain_db = 20.0 * (amp / 0.5).log10();
                let noise_db = 20.0 * (residual / (0.5 / 2f64.sqrt())).log10();
                assert!(gain_db.abs() < 0.1, "{inr}->{outr} {f} Hz x{correction}: gain {gain_db:.3} dB");
                assert!(noise_db < -60.0, "{inr}->{outr} {f} Hz x{correction}: residual {noise_db:.1} dB");
            }
        }
    }

    #[test]
    fn drops_old_input_beyond_the_limit() {
        let mut r = Resampler::new(48000.0, 48000.0, 2);
        let block = vec![vec![0.0f32; 10000]; 2];
        for _ in 0..10 {
            r.push(&block, 10000);
        }
        assert!(r.pending() <= (MAX_PENDING + TAPS) as f64);
    }
}
