//! From samples to bar heights, the way the Electron app's bars get them: Chromium's
//! AnalyserNode (2048-point FFT, Blackman window, smoothing 0.5, -90..-22 dB as bytes), then
//! log-spaced bands, each a mix of its peak and its average.

/// Samples per FFT, as the Electron app's analyser.
pub const FFT_SIZE: usize = 2048;
/// The analyser's settings in the Electron app.
const SMOOTHING: f32 = 0.5;
const MIN_DB: f32 = -90.0;
const MAX_DB: f32 = -22.0;

/// An in-place radix-2 FFT of a fixed size, its tables made once.
pub struct Fft {
    n: usize,
    reverse: Vec<usize>,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Fft {
    /// `n` must be a power of two.
    pub fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two() && n >= 2);
        let bits = n.trailing_zeros();
        let reverse = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        let (cos, sin) = (0..n / 2)
            .map(|k| {
                let angle = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .unzip();
        Fft { n, reverse, cos, sin }
    }

    /// Forward transform (no scaling) of `re` + i·`im`, in place.
    pub fn forward(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        assert!(re.len() == n && im.len() == n);
        for i in 0..n {
            let j = self.reverse[i];
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut size = 2;
        while size <= n {
            let half = size / 2;
            let stride = n / size;
            for start in (0..n).step_by(size) {
                for k in 0..half {
                    let (wr, wi) = (self.cos[k * stride], self.sin[k * stride]);
                    let (a, b) = (start + k, start + k + half);
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            size *= 2;
        }
    }
}

/// Chromium's AnalyserNode, byte frequency data only.
pub struct Analyser {
    fft: Fft,
    window: Vec<f32>,
    smoothed: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
    /// Byte magnitudes, FFT_SIZE / 2 bins, as getByteFrequencyData gives them.
    pub bytes: Vec<u8>,
}

impl Analyser {
    pub fn new() -> Analyser {
        // The Web Audio analyser's window: Blackman with alpha 0.16. (A Hann window would make
        // the bars a little busier than the Electron app's.)
        let alpha = 0.16f64;
        let (a0, a1, a2) = ((1.0 - alpha) / 2.0, 0.5, alpha / 2.0);
        let window = (0..FFT_SIZE)
            .map(|i| {
                let x = 2.0 * std::f64::consts::PI * i as f64 / FFT_SIZE as f64;
                (a0 - a1 * x.cos() + a2 * (2.0 * x).cos()) as f32
            })
            .collect();
        Analyser {
            fft: Fft::new(FFT_SIZE),
            window,
            smoothed: vec![0.0; FFT_SIZE / 2],
            re: vec![0.0; FFT_SIZE],
            im: vec![0.0; FFT_SIZE],
            bytes: vec![0; FFT_SIZE / 2],
        }
    }

    /// One analysis of the latest FFT_SIZE samples (oldest first), smoothed with the last one,
    /// as each getByteFrequencyData call does.
    pub fn analyse(&mut self, samples: impl Iterator<Item = f32>) {
        for (i, x) in samples.take(FFT_SIZE).enumerate() {
            self.re[i] = x * self.window[i];
            self.im[i] = 0.0;
        }
        self.fft.forward(&mut self.re, &mut self.im);
        let scale = 1.0 / FFT_SIZE as f32;
        let range = 255.0 / (MAX_DB - MIN_DB);
        for k in 0..FFT_SIZE / 2 {
            let magnitude = (self.re[k] * self.re[k] + self.im[k] * self.im[k]).sqrt() * scale;
            let value = SMOOTHING * self.smoothed[k] + (1.0 - SMOOTHING) * magnitude;
            // Silence decays toward zero; a value this small can't come back from below 1e-30.
            self.smoothed[k] = if value.is_finite() && value > 1e-30 { value } else { 0.0 };
            let db = if self.smoothed[k] > 0.0 { 20.0 * self.smoothed[k].log10() } else { -1000.0 };
            self.bytes[k] = (range * (db - MIN_DB)).clamp(0.0, 255.0) as u8;
        }
    }

    pub fn clear(&mut self) {
        self.smoothed.fill(0.0);
        self.bytes.fill(0);
    }
}

/// Log-spaced band edges (count + 1 values).
pub fn band_edges(count: usize, min_hz: f64, max_hz: f64) -> Vec<f64> {
    (0..=count).map(|i| min_hz * (max_hz / min_hz).powf(i as f64 / count.max(1) as f64)).collect()
}

/// The frequency range of a set of bars: the pill's five bars leave out the extremes, the
/// cover's (and any other count) span 45 Hz to 14 kHz, as in the Electron app.
pub fn range_for(count: usize) -> (f64, f64) {
    if count == 5 { (60.0, 9000.0) } else { (45.0, 14000.0) }
}

/// Band levels (0..=1) from byte magnitudes into `out` (one per band).
pub fn read_bands(bytes: &[u8], sample_rate: f64, edges: &[f64], out: &mut [f32]) {
    let bin_hz = sample_rate / FFT_SIZE as f64;
    let bins = bytes.len();
    if bins < 2 {
        out.fill(0.0);
        return;
    }
    let count = out.len();
    for (band, level_out) in out.iter_mut().enumerate() {
        let lo = ((edges[band] / bin_hz).floor() as usize).clamp(1, bins - 1);
        let hi = ((edges[band + 1] / bin_hz).ceil() as usize).max(lo + 1).min(bins);
        let mut peak = 0u8;
        let mut sum = 0u32;
        for &value in &bytes[lo..hi] {
            sum += u32::from(value);
            peak = peak.max(value);
        }
        let level = (f64::from(peak) * 0.65 + (f64::from(sum) / (hi - lo) as f64) * 0.35) / 255.0;
        // Treble carries less energy; lift it a little so the right side of the bars moves too.
        let lift = 1.0 + (band as f64 / (count.max(2) - 1) as f64) * 0.3;
        *level_out = (level * lift).powf(1.35).min(1.0) as f32;
    }
}

/// How fast a bar follows the music up and down, per 60 Hz frame (as the Electron app's bars).
const RISE: f64 = 0.55;
const FALL: f64 = 0.12;

/// One set of bars: its bands and its smoothed heights.
pub struct BarSet {
    edges: Vec<f64>,
    target: Vec<f32>,
    pub levels: Vec<f32>,
}

impl BarSet {
    pub fn new(count: usize) -> BarSet {
        let (min_hz, max_hz) = range_for(count);
        BarSet { edges: band_edges(count, min_hz, max_hz), target: vec![0.0; count], levels: vec![0.0; count] }
    }

    /// Follows a new spectrum, `elapsed_ms` after the last one: the rates are per 60 Hz frame,
    /// scaled by the time between frames so the bars move the same at any frame rate.
    pub fn follow(&mut self, bytes: &[u8], sample_rate: f64, elapsed_ms: Option<f64>) {
        read_bands(bytes, sample_rate, &self.edges, &mut self.target);
        let frames = elapsed_ms.map_or(1.0, |ms| (ms / (1000.0 / 60.0)).clamp(0.25, 4.0));
        let rise = (1.0 - (1.0 - RISE).powf(frames)) as f32;
        let fall = (1.0 - (1.0 - FALL).powf(frames)) as f32;
        for (level, &target) in self.levels.iter_mut().zip(&self.target) {
            *level += (target - *level) * if target > *level { rise } else { fall };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain DFT to check the FFT against.
    fn dft(x: &[f32]) -> Vec<(f64, f64)> {
        let n = x.len();
        (0..n)
            .map(|k| {
                x.iter().enumerate().fold((0.0, 0.0), |(re, im), (t, &v)| {
                    let a = -2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                    (re + f64::from(v) * a.cos(), im + f64::from(v) * a.sin())
                })
            })
            .collect()
    }

    #[test]
    fn fft_matches_dft() {
        for n in [2usize, 8, 64, 256] {
            let x: Vec<f32> = (0..n).map(|i| ((i * 7 + 3) % 11) as f32 / 5.0 - 1.0).collect();
            let (mut re, mut im) = (x.clone(), vec![0.0; n]);
            Fft::new(n).forward(&mut re, &mut im);
            for (k, (wr, wi)) in dft(&x).into_iter().enumerate() {
                assert!((f64::from(re[k]) - wr).abs() < 1e-3 && (f64::from(im[k]) - wi).abs() < 1e-3, "n {n} bin {k}");
            }
        }
    }

    #[test]
    fn sine_lands_in_its_bin() {
        let rate = 48000.0;
        let hz = 1000.0;
        let mut analyser = Analyser::new();
        let samples = |offset: usize| (0..FFT_SIZE).map(move |i| (0.5 * (2.0 * std::f64::consts::PI * hz * (i + offset) as f64 / rate).sin()) as f32);
        for frame in 0..8 {
            analyser.analyse(samples(frame * 1600));
        }
        let bin = (hz / (rate / FFT_SIZE as f64)).round() as usize;
        let (peak, _) = analyser.bytes.iter().enumerate().max_by_key(|(_, b)| **b).unwrap();
        assert!(peak.abs_diff(bin) <= 1, "peak at bin {peak}, expected {bin}");
        assert!(analyser.bytes[bin] > 240, "a loud tone is near the top: {}", analyser.bytes[bin]);
        assert_eq!(analyser.bytes[bin * 4], 0, "far from the tone is below -90 dB");
        // Silence afterwards: smoothing halves the level each frame until it's gone.
        for _ in 0..40 {
            analyser.analyse(std::iter::repeat_n(0.0, FFT_SIZE));
        }
        assert!(analyser.bytes.iter().all(|&b| b == 0));
    }

    #[test]
    fn bands_are_log_spaced_and_mapped() {
        let edges = band_edges(5, 60.0, 9000.0);
        assert_eq!(edges.len(), 6);
        assert!((edges[0] - 60.0).abs() < 1e-9 && (edges[5] - 9000.0).abs() < 1e-6);
        let ratio = edges[1] / edges[0];
        for pair in edges.windows(2) {
            assert!((pair[1] / pair[0] - ratio).abs() < 1e-9);
        }
        // A full-scale spectrum reaches the top in every band; an empty one is flat zero.
        let mut out = vec![0.0; 26];
        let edges = band_edges(26, 45.0, 14000.0);
        read_bands(&[255; FFT_SIZE / 2], 48000.0, &edges, &mut out);
        assert!(out.iter().all(|&v| v == 1.0));
        read_bands(&[0; FFT_SIZE / 2], 48000.0, &edges, &mut out);
        assert!(out.iter().all(|&v| v == 0.0));
        // Half level: (0.5)^1.35 on the first band, the treble lifted by up to 30%.
        read_bands(&[128; FFT_SIZE / 2], 48000.0, &edges, &mut out);
        let base = (128.0f64 / 255.0).powf(1.35) as f32;
        assert!((out[0] - base).abs() < 1e-4);
        assert!((out[25] - ((128.0f64 / 255.0) * 1.3).powf(1.35) as f32).abs() < 1e-4);
        // Only the band holding a tone lights up, or two neighbours when it sits on their edge
        // (the bands' bins overlap by one there, as in the Electron app).
        let mut bytes = vec![0u8; FFT_SIZE / 2];
        let bin = (1000.0 / (48000.0 / FFT_SIZE as f64)) as usize;
        bytes[bin] = 200;
        read_bands(&bytes, 48000.0, &edges, &mut out);
        let lit: Vec<usize> = out.iter().enumerate().filter(|(_, v)| **v > 0.0).map(|(i, _)| i).collect();
        assert!(!lit.is_empty() && lit.len() <= 2 && lit.last().unwrap() - lit[0] == lit.len() - 1, "{lit:?}");
        let bin_hz = 48000.0 / FFT_SIZE as f64;
        for &band in &lit {
            assert!(edges[band] <= (bin + 1) as f64 * bin_hz && edges[band + 1] >= (bin - 1) as f64 * bin_hz, "band {band}");
        }
    }

    #[test]
    fn bars_rise_fast_and_fall_slowly() {
        let mut bars = BarSet::new(5);
        bars.follow(&[255; FFT_SIZE / 2], 48000.0, None);
        assert!((bars.levels[0] - 0.55).abs() < 1e-6);
        // At 30 Hz a frame counts twice.
        let mut bars = BarSet::new(5);
        bars.follow(&[255; FFT_SIZE / 2], 48000.0, Some(1000.0 / 30.0));
        assert!((bars.levels[0] - (1.0 - 0.45f32 * 0.45)).abs() < 1e-5);
        let before = bars.levels[0];
        bars.follow(&[0; FFT_SIZE / 2], 48000.0, Some(1000.0 / 30.0));
        assert!((bars.levels[0] - before * 0.88 * 0.88).abs() < 1e-5);
    }
}
