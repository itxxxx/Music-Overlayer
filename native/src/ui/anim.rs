//! The two kinds of motion the Electron app uses (framer-motion's springs and timed tweens),
//! stepped by the frame clock. Each says whether it's still moving, so the UI only asks for
//! frames while something does.

/// A damped spring, like framer-motion's `{ type: 'spring', stiffness, damping, mass }`.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    velocity: f32,
    stiffness: f32,
    damping: f32,
    mass: f32,
}

/// The shell's spring (widget.tsx SPRING).
pub const SHELL: (f32, f32, f32) = (380.0, 34.0, 0.9);
/// The lyric line's hover bounce (lyric-line.tsx BOUNCE).
pub const BOUNCE: (f32, f32, f32) = (520.0, 14.0, 0.7);
/// Buttons' whileHover / whileTap (framer-motion's default spring for those).
pub const PRESS: (f32, f32, f32) = (500.0, 25.0, 1.0);

impl Spring {
    pub fn new(value: f32, (stiffness, damping, mass): (f32, f32, f32)) -> Spring {
        Spring { value, velocity: 0.0, stiffness, damping, mass }
    }

    /// Moves towards `target` by `dt` seconds. Returns true while still moving.
    pub fn step(&mut self, target: f32, dt: f32) -> bool {
        let distance = (target - self.value).abs();
        if distance < 1e-3 && self.velocity.abs() < 1e-2 {
            self.value = target;
            self.velocity = 0.0;
            return false;
        }
        // Small fixed steps keep the stiff springs stable whatever the frame rate.
        let mut left = dt.min(0.05);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let force = -self.stiffness * (self.value - target) - self.damping * self.velocity;
            self.velocity += force / self.mass * h;
            self.value += self.velocity * h;
            left -= h;
        }
        true
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.velocity = 0.0;
    }
}

/// A value easing from where it is to a target over a fixed time, after an optional delay.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    start: f64,
    duration: f32,
    ease: fn(f32) -> f32,
}

impl Tween {
    pub fn new(value: f32) -> Tween {
        Tween { from: value, to: value, start: 0.0, duration: 0.0, ease: linear }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Heads for `to` from wherever it is now. Does nothing if it's already heading there.
    pub fn set(&mut self, to: f32, now: f64, duration: f32, delay: f32, ease: fn(f32) -> f32) {
        if (self.to - to).abs() < 1e-6 {
            return;
        }
        self.from = self.value(now);
        self.to = to;
        self.start = now + delay as f64;
        self.duration = duration;
        self.ease = ease;
    }

    pub fn snap(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.duration = 0.0;
    }

    pub fn value(&self, now: f64) -> f32 {
        if self.duration <= 0.0 || now >= self.start + self.duration as f64 {
            return self.to;
        }
        if now <= self.start {
            return self.from;
        }
        let t = ((now - self.start) as f32 / self.duration).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * (self.ease)(t)
    }

    pub fn moving(&self, now: f64) -> bool {
        self.duration > 0.0 && now < self.start + self.duration as f64 && (self.to - self.from).abs() > 1e-6
    }
}

pub fn linear(t: f32) -> f32 {
    t
}

/// CSS / framer-motion "easeOut" (cubic-bezier(0, 0, 0.58, 1)), close enough.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powf(2.2)
}

/// CSS "ease-in-out".
pub fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 { 2.0 * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(2) / 2.0 }
}

/// cubic-bezier(0.22, 1, 0.36, 1): the lyric line's rise.
pub fn ease_out_quint(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(5)
}
