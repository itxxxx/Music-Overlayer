//! The sound processing of the audio path, in the order the Electron app's Web Audio graph has
//! it: the guard (clip at the whisper's ceiling), the make-up gain, the preamp with automatic
//! headroom, the ten peaking bands, then the boost through a limiter. Gain changes glide over
//! 15 ms like Web Audio's setTargetAtTime, so moving a slider doesn't click.
use crate::eq;

/// Changes glide with this time constant.
pub const GLIDE_S: f64 = 0.015;
/// The limiter leaves everything below this level alone.
pub const LIMIT_KNEE: f32 = 0.85;
/// Loudest boost: 2 is 200%.
pub const MAX_BOOST: f32 = 2.0;
/// The player is turned down to 1% at the least: at most 100x back up.
pub const MAX_MAKEUP: f32 = 100.0;
/// The limiter's gain follows peaks up this fast, and lets go this slowly.
const LIMIT_ATTACK_S: f64 = 0.001;
const LIMIT_RELEASE_S: f64 = 0.1;
/// Bands glide in steps of this many frames (coefficients are only worked out again per step).
const SUB_BLOCK: usize = 32;
/// While the make-up gain is up, how often the cable's level is checked: often just after it
/// went up (while a player's sound may still be moving to the cable), then a little less.
const WATCH_S: f64 = 0.05;
const WATCH_SLOW_S: f64 = 0.1;
const WATCH_FAST_FOR_S: f64 = 3.0;
/// The check looks at this many samples (85 ms at 48 kHz).
pub const WATCH_SAMPLES: usize = 4096;
/// This many samples above the ceiling in one check means the player isn't turned down.
const LOUD_SAMPLES: usize = 64;
/// A glide is over once this close (Web Audio's path sets the value outright at that point).
const SETTLED: f64 = 1e-4;

pub fn clamp_makeup(makeup: f32) -> f32 {
    if makeup.is_finite() { makeup.clamp(0.0, MAX_MAKEUP) } else { 1.0 }
}

/// Rounded to 1/1000, or 1 for none.
pub fn clamp_ceiling(ceiling: f32) -> f32 {
    if !ceiling.is_finite() || ceiling >= 1.0 {
        return 1.0;
    }
    (eq::js_round(ceiling as f64 * 1000.0) / 1000.0).max(0.001) as f32
}

pub fn clamp_boost(boost: f32) -> f32 {
    if boost.is_finite() { boost.clamp(1.0, MAX_BOOST) } else { 1.0 }
}

/// What the equalizer is set to: band gains (all 0 when off) and the linear preamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqTargets {
    pub gains: [f32; 10],
    pub preamp: f32,
}

impl EqTargets {
    pub const FLAT: EqTargets = EqTargets { gains: [0.0; 10], preamp: 1.0 };
}

/// What the controller asks for, already clamped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub boost: f32,
    pub makeup: f32,
    pub ceiling: f32,
}

impl Default for Levels {
    fn default() -> Self {
        Levels { boost: 1.0, makeup: 1.0, ceiling: 1.0 }
    }
}

/// A value gliding to a target, one step per sample.
#[derive(Clone, Copy)]
struct Glide {
    value: f64,
    target: f64,
}

impl Glide {
    fn new(value: f64) -> Glide {
        Glide { value, target: value }
    }
    fn settled(&self) -> bool {
        self.value == self.target
    }
    #[inline]
    fn step(&mut self, k: f64) -> f64 {
        if self.value != self.target {
            self.value += (self.target - self.value) * k;
            if (self.target - self.value).abs() < SETTLED * self.target.abs().max(1e-3) {
                self.value = self.target;
            }
        }
        self.value
    }
    fn jump(&mut self, value: f64) {
        self.value = value;
        self.target = value;
    }
}

/// One RBJ peaking band, Direct Form I with f64 state (robust while its coefficients move).
struct Band {
    centre: f64,
    gain: Glide,
    /// b0, b1, b2, a1, a2, divided by a0.
    coeffs: [f64; 5],
    /// x1, x2, y1, y2 per channel.
    state: [[f64; 4]; 2],
}

impl Band {
    fn new(centre: f64) -> Band {
        Band { centre, gain: Glide::new(0.0), coeffs: [1.0, 0.0, 0.0, 0.0, 0.0], state: [[0.0; 4]; 2] }
    }

    fn compute(&mut self, rate: f64) {
        let [b0, b1, b2, a0, a1, a2] = eq::peaking_coefficients(self.centre, self.gain.value, eq::Q64, rate);
        self.coeffs = [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0];
    }

    /// Exactly 0 dB and staying there: the band changes nothing, so it's skipped.
    fn idle(&self) -> bool {
        self.gain.value == 0.0 && self.gain.target == 0.0
    }

    #[inline]
    fn run(&mut self, channel: usize, samples: &mut [f32]) {
        let [b0, b1, b2, a1, a2] = self.coeffs;
        let [mut x1, mut x2, mut y1, mut y2] = self.state[channel];
        for s in samples.iter_mut() {
            let x = *s as f64;
            let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            *s = y as f32;
        }
        // Flush denormals: a decaying tail would otherwise slow the maths down a lot.
        let flush = |v: f64| if v.abs() < 1e-25 { 0.0 } else { v };
        self.state[channel] = [flush(x1), flush(x2), flush(y1), flush(y2)];
    }

    /// While skipped, the state follows the signal as if the band ran at 0 dB (y = x), so it
    /// comes back into the path without a click.
    fn follow(&mut self, channel: usize, samples: &[f32]) {
        let n = samples.len();
        if n >= 2 {
            let (x1, x2) = (samples[n - 1] as f64, samples[n - 2] as f64);
            self.state[channel] = [x1, x2, x1, x2];
        } else if n == 1 {
            let s = &mut self.state[channel];
            let x = samples[0] as f64;
            *s = [x, s[0], x, s[0]];
        }
    }
}

/// The limiter's static curve: unchanged up to LIMIT_KNEE, then bending smoothly towards full
/// scale without reaching it (as the Electron app's wave shaper does, for up to 2x).
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let level = x.abs().min(2.0);
    if level <= LIMIT_KNEE {
        return x;
    }
    let room = 1.0 - LIMIT_KNEE;
    (LIMIT_KNEE + room * ((level - LIMIT_KNEE) / room).tanh()).copysign(x)
}

/// Sound in, sound out: the whole processing for one stream (one or two channels).
pub struct Chain {
    rate: f64,
    channels: usize,
    /// Per-sample glide factor, and per sub-block for the bands.
    k: f64,
    k_sub: f64,
    makeup: Glide,
    preamp: Glide,
    bands: Vec<Band>,
    /// 1: straight through; 0: through the limiter. Crossfaded, like the Electron app.
    direct: Glide,
    boost: Glide,
    envelope: f64,
    attack: f64,
    release: f64,
    /// Where the guard clips (1: it doesn't).
    guard: f32,
    /// The make-up gain asked for (dropped to 1 when the cable turns out loud).
    makeup_target: f32,
    /// The last WATCH_SAMPLES off the cable (mono, before the guard), for the loud check.
    watch_ring: Vec<f32>,
    watch_pos: usize,
    watching: bool,
    frames_to_check: usize,
    fast_frames_left: usize,
}

/// What happened while processing.
#[derive(Default, Debug, PartialEq)]
pub struct Events {
    /// The cable was louder than the whisper: the make-up gain is back to 1 and the guard off.
    pub loud: bool,
}

impl Chain {
    pub fn new(rate: f64, channels: usize) -> Chain {
        let rate = rate.max(8000.0);
        let mut chain = Chain {
            rate,
            channels: channels.clamp(1, 2),
            k: 1.0 - (-1.0 / (GLIDE_S * rate)).exp(),
            k_sub: 1.0 - (-(SUB_BLOCK as f64) / (GLIDE_S * rate)).exp(),
            makeup: Glide::new(1.0),
            preamp: Glide::new(1.0),
            bands: eq::BANDS.iter().map(|&f| Band::new(f as f64)).collect(),
            direct: Glide::new(1.0),
            boost: Glide::new(1.0),
            envelope: 0.0,
            attack: 1.0 - (-1.0 / (LIMIT_ATTACK_S * rate)).exp(),
            release: 1.0 - (-1.0 / (LIMIT_RELEASE_S * rate)).exp(),
            guard: 1.0,
            makeup_target: 1.0,
            watch_ring: vec![0.0; WATCH_SAMPLES],
            watch_pos: 0,
            watching: false,
            frames_to_check: 0,
            fast_frames_left: 0,
        };
        for band in &mut chain.bands {
            band.compute(rate);
        }
        chain
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// The make-up gain applied now (1 after the cable was found loud).
    pub fn makeup(&self) -> f32 {
        self.makeup_target
    }

    /// New equalizer settings: the bands and the preamp glide there.
    pub fn set_eq(&mut self, targets: &EqTargets) {
        for (band, &gain) in self.bands.iter_mut().zip(&targets.gains) {
            band.gain.target = gain as f64;
        }
        self.preamp.target = targets.preamp as f64;
    }

    /// Sets everything at once, without gliding (the stream just started).
    pub fn jump_eq(&mut self, targets: &EqTargets) {
        for (band, &gain) in self.bands.iter_mut().zip(&targets.gains) {
            band.gain.jump(gain as f64);
            band.compute(self.rate);
        }
        self.preamp.jump(targets.preamp as f64);
    }

    /// New boost, make-up gain and ceiling. Returns loud events as process() does.
    pub fn set_levels(&mut self, levels: &Levels) -> Events {
        let boosted = levels.boost > 1.001;
        self.direct.target = if boosted { 0.0 } else { 1.0 };
        self.boost.target = levels.boost as f64;
        self.apply_makeup(levels.makeup, levels.ceiling)
    }

    fn apply_makeup(&mut self, makeup: f32, ceiling: f32) -> Events {
        // Turning up while the cable is still loud would come out many times too loud: stay at
        // 1 and say so.
        if makeup > 1.0 && self.louder_than(ceiling) {
            return self.drop_makeup();
        }
        self.makeup_target = makeup;
        // Down at once and then the guard, or the guard first and then up with a glide: in
        // between, the sound can only be quieter, never louder.
        if (makeup as f64) < self.makeup.value {
            self.makeup.jump(makeup as f64);
        } else {
            self.makeup.target = makeup as f64;
        }
        self.guard = ceiling;
        if makeup > 1.0 {
            self.watching = true;
            self.fast_frames_left = (WATCH_FAST_FOR_S * self.rate) as usize;
            self.frames_to_check = (WATCH_S * self.rate) as usize;
        } else {
            self.watching = false;
        }
        Events::default()
    }

    fn drop_makeup(&mut self) -> Events {
        self.makeup_target = 1.0;
        self.makeup.jump(1.0);
        self.guard = 1.0;
        self.watching = false;
        Events { loud: true }
    }

    /// Whether the last WATCH_SAMPLES off the cable went above `ceiling` more than a stray peak.
    fn louder_than(&self, ceiling: f32) -> bool {
        if ceiling >= 1.0 {
            return false;
        }
        let mut over = 0;
        for &s in &self.watch_ring {
            if s > ceiling || s < -ceiling {
                over += 1;
                if over >= LOUD_SAMPLES {
                    return true;
                }
            }
        }
        false
    }

    /// Forgets all sound (filter memories, limiter, the loud check's samples): used after a
    /// stretch of digital silence, where they'd hold nothing but zeros anyway.
    pub fn clear(&mut self) {
        for band in &mut self.bands {
            band.state = [[0.0; 4]; 2];
        }
        self.envelope = 0.0;
        self.watch_ring.fill(0.0);
    }

    /// Settles every glide at once (nothing to hear while silent, so nothing to smooth).
    pub fn settle(&mut self) {
        let rate = self.rate;
        for band in &mut self.bands {
            if !band.gain.settled() {
                band.gain.jump(band.gain.target);
                band.compute(rate);
            }
        }
        for glide in [&mut self.makeup, &mut self.preamp, &mut self.direct, &mut self.boost] {
            glide.jump(glide.target);
        }
    }

    /// Processes `frames` frames in place: one slice per channel (self.channels() of them).
    pub fn process(&mut self, planar: &mut [Vec<f32>], frames: usize) -> Events {
        let channels = self.channels.min(planar.len());
        let mut events = Events::default();
        if channels == 0 || frames == 0 {
            return events;
        }

        // The loud check sees the cable as it is (mono, as Web Audio's analyser mixes it).
        for i in 0..frames {
            let mono = if channels == 2 { (planar[0][i] + planar[1][i]) * 0.5 } else { planar[0][i] };
            self.watch_ring[self.watch_pos] = mono;
            self.watch_pos = (self.watch_pos + 1) % WATCH_SAMPLES;
        }

        // Guard, then make-up gain and preamp (one multiply when neither moves).
        let guard = self.guard;
        let k = self.k;
        if self.makeup.settled() && self.preamp.settled() {
            let gain = (self.makeup.value * self.preamp.value) as f32;
            for channel in planar.iter_mut().take(channels) {
                for s in &mut channel[..frames] {
                    let x = if guard < 1.0 { s.clamp(-guard, guard) } else { *s };
                    *s = x * gain;
                }
            }
        } else {
            for i in 0..frames {
                let gain = (self.makeup.step(k) * self.preamp.step(k)) as f32;
                for channel in planar.iter_mut().take(channels) {
                    let s = channel[i];
                    let x = if guard < 1.0 { s.clamp(-guard, guard) } else { s };
                    channel[i] = x * gain;
                }
            }
        }

        // The bands, gliding per sub-block.
        let rate = self.rate;
        let k_sub = self.k_sub;
        for band in &mut self.bands {
            if band.idle() {
                for (c, channel) in planar.iter().enumerate().take(channels) {
                    band.follow(c, &channel[..frames]);
                }
                continue;
            }
            let mut start = 0;
            while start < frames {
                let end = (start + SUB_BLOCK).min(frames);
                if !band.gain.settled() {
                    band.gain.step(k_sub);
                    // Once within a hundredth of a dB, it's there.
                    if (band.gain.target - band.gain.value).abs() < 0.01 {
                        band.gain.value = band.gain.target;
                    }
                    band.compute(rate);
                }
                for (c, channel) in planar.iter_mut().enumerate().take(channels) {
                    band.run(c, &mut channel[start..end]);
                }
                start = end;
            }
        }

        // The boost: straight through at 100%, through the limiter above, crossfaded.
        if !(self.direct.settled() && self.direct.value == 1.0) || !self.boost.settled() {
            let (attack, release) = (self.attack, self.release);
            for i in 0..frames {
                let mix = self.direct.step(k) as f32;
                let boost = self.boost.step(k) as f32;
                let mut peak = 0.0f32;
                for channel in planar.iter().take(channels) {
                    peak = peak.max((channel[i] * boost).abs());
                }
                let peak = peak as f64;
                let coeff = if peak > self.envelope { attack } else { release };
                self.envelope += (peak - self.envelope) * coeff;
                let gain = if self.envelope > LIMIT_KNEE as f64 { (LIMIT_KNEE as f64 / self.envelope) as f32 } else { 1.0 };
                for channel in planar.iter_mut().take(channels) {
                    let x = channel[i];
                    let limited = soft_clip(x * boost * gain);
                    channel[i] = if mix == 0.0 { limited } else { mix * x + (1.0 - mix) * limited };
                }
            }
        } else {
            self.envelope = 0.0;
        }

        // The loud check, at the Electron app's pace.
        if self.watching {
            if self.makeup_target <= 1.0 {
                self.watching = false;
            } else if frames >= self.frames_to_check {
                if self.louder_than(self.guard) {
                    events = self.drop_makeup();
                } else {
                    let fast = self.fast_frames_left > 0;
                    self.frames_to_check = ((if fast { WATCH_S } else { WATCH_SLOW_S }) * self.rate) as usize;
                }
            } else {
                self.frames_to_check -= frames;
            }
            self.fast_frames_left = self.fast_frames_left.saturating_sub(frames);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f64 {
        (samples.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    fn sine(freq: f64, rate: f64, frames: usize, amp: f32) -> Vec<f32> {
        (0..frames).map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32).collect()
    }

    #[test]
    fn bands_match_the_drawn_curve() {
        let rate = 48000.0;
        let gains = [5.0, -4.0, 2.5, -0.5, 6.0, -12.0, 1.5, 3.0, 12.0, 4.5];
        for &f in &eq::BANDS {
            let mut chain = Chain::new(rate, 1);
            chain.jump_eq(&EqTargets { gains, preamp: 1.0 });
            // Long enough for the 32 Hz band to settle, then a whole number of cycles measured.
            let frames = 96000;
            let mut buf = vec![sine(f as f64, rate, frames, 0.01)];
            chain.process(&mut buf, frames);
            // Every band's period divides 48000 samples: the last second is whole cycles.
            let tail = &buf[0][frames - 48000..];
            let measured = 20.0 * (rms(tail) / (0.01 / 2f64.sqrt())).log10();
            let want = eq::response_db(f, &gains) as f64;
            assert!((measured - want).abs() < 0.1, "{f} Hz: measured {measured:.3} dB, curve {want:.3} dB");
        }
    }

    #[test]
    fn limiter_never_exceeds_full_scale() {
        let rate = 48000.0;
        let mut chain = Chain::new(rate, 2);
        chain.set_levels(&Levels { boost: 2.0, makeup: 1.0, ceiling: 1.0 });
        chain.settle();
        // Loud noise with peaks well past full scale, boosted 2x.
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 23) as f32 * 2.0 - 1.0
        };
        let frames = 48000;
        let mut buf: Vec<Vec<f32>> = (0..2).map(|_| (0..frames).map(|_| noise() * 1.5).collect()).collect();
        chain.process(&mut buf, frames);
        let peak = buf.iter().flatten().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(peak < 1.0, "peak {peak}");
        // Quiet sound goes through a boost untouched by the limiter: 2x.
        let mut chain = Chain::new(rate, 1);
        chain.set_levels(&Levels { boost: 2.0, makeup: 1.0, ceiling: 1.0 });
        chain.settle();
        let mut buf = vec![sine(1000.0, rate, 4800, 0.1)];
        chain.process(&mut buf, 4800);
        assert!((rms(&buf[0][2400..]) / rms(&sine(1000.0, rate, 4800, 0.1)[2400..]) - 2.0).abs() < 0.01);
        assert!(soft_clip(5.0) < 1.0 && soft_clip(-5.0) > -1.0 && soft_clip(0.5) == 0.5);
    }

    #[test]
    fn guard_makeup_and_loud_cable() {
        let rate = 48000.0;
        let mut chain = Chain::new(rate, 1);
        // Whisper at 1%, ceiling 1.5%, back up 50x.
        assert_eq!(chain.set_levels(&Levels { boost: 1.0, makeup: 50.0, ceiling: 0.015 }), Events::default());
        chain.settle();
        let mut buf = vec![sine(440.0, rate, 4800, 0.01)];
        assert!(!chain.process(&mut buf, 4800).loud);
        assert!((rms(&buf[0]) - 0.5 / 2f64.sqrt()).abs() < 0.01);
        // The player comes back at full volume: clipped by the guard, then the gain drops.
        let mut loud = false;
        let mut peak = 0.0f32;
        for _ in 0..20 {
            let mut buf = vec![sine(440.0, rate, 480, 0.5)];
            loud |= chain.process(&mut buf, 480).loud;
            peak = peak.max(buf[0].iter().fold(0.0f32, |m, &s| m.max(s.abs())));
        }
        assert!(loud);
        assert_eq!(chain.makeup(), 1.0);
        // Never more than the ceiling times the make-up gain.
        assert!(peak <= 0.015 * 50.0 + 1e-3, "peak {peak}");
        // Asking to turn up again while it's still loud: refused at once.
        assert!(chain.set_levels(&Levels { boost: 1.0, makeup: 50.0, ceiling: 0.015 }).loud);
        assert_eq!(clamp_ceiling(0.01234), 0.012);
        assert_eq!(clamp_ceiling(f32::NAN), 1.0);
        assert_eq!(clamp_makeup(500.0), MAX_MAKEUP);
        assert_eq!(clamp_boost(0.5), 1.0);
    }

    #[test]
    fn gain_changes_glide() {
        let rate = 48000.0;
        let mut chain = Chain::new(rate, 1);
        chain.set_eq(&EqTargets { gains: [0.0; 10], preamp: 0.5 });
        let mut buf = vec![vec![1.0f32; 9600]];
        chain.process(&mut buf, 9600);
        // No jump: the first samples barely move, and it's there within 8 time constants.
        assert!(buf[0][0] > 0.99 && buf[0][1] > 0.99);
        assert!((buf[0][(8.0 * GLIDE_S * rate) as usize] - 0.5).abs() < 1e-3);
        // Flat bands cost nothing and change nothing.
        let mut chain = Chain::new(rate, 2);
        let input = sine(1000.0, rate, 1000, 0.3);
        let mut buf = vec![input.clone(), input.clone()];
        chain.process(&mut buf, 1000);
        assert_eq!(buf[0], input);
    }
}
