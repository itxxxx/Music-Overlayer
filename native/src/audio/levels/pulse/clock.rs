//! The beat kept as a clock. Once a few hits land a steady time apart, every beat is told when
//! it's due, so a kick too quiet or too buried to stand out on its own still gets its beat, on
//! time. Hits near a beat nudge the clock (when the beat is and how fast it goes), as someone
//! tapping along would. Without hits landing on it lately, or with the sound gone, it says
//! nothing, and the hits alone count again.

use std::collections::VecDeque;

/// The beats a clock keeps: 200 down to 60 a minute.
const SHORTEST: f64 = 0.3;
const LONGEST: f64 = 1.0;
/// Hits remembered for finding the beat: at most this many, this far back.
const REMEMBERED: usize = 24;
const REMEMBER_S: f64 = 4.0;
/// Hits this close to each other (seconds) are one, noticed again as it grew.
const SAME_HIT_S: f64 = 0.03;
/// A hit counts towards the beat when it's at least this clear (how sure the bands are that
/// something started, however loud); on a beat that's due, where one is expected, from this.
pub const CLEAR: f32 = 0.5;
pub const NEAR_CLEAR: f32 = 0.3;
/// Finding the beat: a hit this close to where a beat would be (of the time between beats, but
/// within the two) is on it.
const FIT: (f64, f64, f64) = (0.08, 0.02, 0.04);
/// Between a beat and its half or double that fit alike, the one nearer this many seconds apart
/// wins, by this much per octave.
const PREFERRED: f64 = 0.5;
const PREFER: f64 = 0.2;
/// A beat found fits this well at least (0.5: every beat has a clear hit, 0: half of them), each
/// clear hit between its beats counting this much against it.
const FITS: f64 = 0.3;
const BETWEEN: f64 = 0.25;
/// Beats are told only while fewer clear hits than this land between them, on average: in a
/// sound full of hits, some always land on a beat.
const BUSY: f32 = 1.0;
/// Keeping it: a hit this close to a beat (of the time between beats, at most the second) is on
/// it, and moves the clock this much of the way towards it, and its speed this much.
const ON_BEAT: (f64, f64) = (0.15, 0.07);
const NUDGE: f64 = 0.5;
const SPEED: f64 = 0.15;
/// The speed moves at most this much from where the beat was found.
const DRIFT: f64 = 0.08;
/// Until this many hits landed on it, the beat goes by a line through all of them: found on
/// only a few, it's not yet sure how fast it goes.
const YOUNG: usize = 16;
/// Beats are told while the last hit on one is at most this many beats back, or the second
/// number when hits landed on most of the last eight...
const KEEP: (f64, f64) = (1.5, 2.5);
const STEADY: u32 = 6;
/// ...something was loud within this many beats...
const LOUD_WITHIN: f64 = 1.25;
/// ...and the sound just before a beat is at least this much of what it usually is there.
const DROP: f32 = 0.35;
/// What it usually is there follows each beat this much.
const USUAL: f32 = 0.3;
/// No hit on a beat for this many beats, and this long: the beat is lost.
const LOSE: (f64, f64) = (6.0, 3.0);
/// A beat told without a hit is this much of the hits on the beat lately, which follow each one
/// this much: of those strong enough to be beats by themselves if one was this many beats back,
/// or else of all.
const TOLD: f32 = 0.85;
const FOLLOW: f32 = 0.3;
const STRONG_WITHIN: f64 = 4.0;
/// Beats weaker than this aren't told.
const MEANT: f32 = 0.1;
/// After this many hits on the beat, hits off it count only when this strong, and at least this
/// far from the last beat told.
const SURE: u32 = 4;
const OFF_BEAT: f32 = 0.6;
const APART_S: f64 = 0.1;
/// Another beat that fits the hits this much better than the one kept takes over (another song,
/// another tempo).
const BETTER: f64 = 0.05;

/// A beat to tell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Told {
    /// A new one, at this time (seconds of sound heard), this strong.
    New { at: f64, strength: f32 },
    /// The last one told turned out stronger.
    Again { strength: f32 },
}

impl Told {
    /// Two beats told in the same moment, as one: a new beat wins, the strongest strength.
    pub fn and(first: Option<Told>, second: Option<Told>) -> Option<Told> {
        match (first, second) {
            (None, told) | (told, None) => told,
            (Some(Told::New { strength: a, .. }), Some(Told::New { at, strength: b })) => Some(Told::New { at, strength: a.max(b) }),
            (Some(Told::New { at, strength: a }), Some(Told::Again { strength: b })) | (Some(Told::Again { strength: b }), Some(Told::New { at, strength: a })) => {
                Some(Told::New { at, strength: a.max(b) })
            }
            (Some(Told::Again { strength: a }), Some(Told::Again { strength: b })) => Some(Told::Again { strength: a.max(b) }),
        }
    }
}

/// How the sound is now, for whether a beat may be told.
#[derive(Clone, Copy)]
pub struct Sound {
    /// How loud everything is.
    pub level: f32,
    /// When a band was last loud against its loudest a moment ago (not in a calm part).
    pub loud_at: f64,
    /// Quieter than this is silence.
    pub silent: f32,
}

#[derive(Clone, Copy)]
struct Hit {
    /// When it started, and when it was noticed.
    at: f64,
    heard: f64,
    strength: f32,
    clarity: f32,
    /// Strong enough to be a beat by itself.
    fired: bool,
}

/// A beat that fits the hits heard: how far apart, when the newest is, and how well.
struct Fit {
    period: f64,
    at: f64,
    score: f64,
    on_beat: u32,
    /// How strong its hits were: those strong enough to be beats, if any, and all.
    strength: f32,
    soft: f32,
    strong: bool,
    /// Clear hits between its beats, on average.
    between: f64,
    /// Its hits, by beat number (the newest's is 0) and when they started.
    line: [(f64, f64); 9],
    lined: usize,
}

pub struct Clock {
    hits: VecDeque<Hit>,
    /// Seconds between beats (0: no beat), and as it was when found.
    period: f64,
    found: f64,
    /// The beat due last and the next one.
    slot: f64,
    next: f64,
    /// Whether a hit landed on the beat due last, and whether it was told.
    slot_hit: bool,
    slot_told: bool,
    /// The last beat told: when, how strong, and the hit it was (if any).
    told_at: f64,
    told: f32,
    told_hit: f64,
    /// The last clear hit on a beat, and the last strong one.
    landed_at: f64,
    fired_at: f64,
    /// Hits on the beat since it was found.
    landed: u32,
    /// How strong hits on the beat have been lately: those strong enough to be beats, and all.
    strength: f32,
    soft: f32,
    /// How loud it usually is just before a beat.
    usual: Option<f32>,
    /// Clear hits off the beat since the last beat, and how many there usually are.
    off: u32,
    busy: f32,
    /// Which of the last eight beats had a hit (the lowest bit the latest).
    lately: u8,
    /// The beat due last by number, and the hits on the beat since it was found (by number and
    /// when they started) while it's young.
    beat: f64,
    line: [(f64, f64); YOUNG],
    lined: usize,
    slot_lined: bool,
}

impl Clock {
    pub fn new() -> Clock {
        Clock {
            hits: VecDeque::with_capacity(REMEMBERED + 1),
            period: 0.0,
            found: 0.0,
            slot: f64::NEG_INFINITY,
            next: f64::INFINITY,
            slot_hit: false,
            slot_told: false,
            told_at: f64::NEG_INFINITY,
            told: 0.0,
            told_hit: f64::NEG_INFINITY,
            landed_at: f64::NEG_INFINITY,
            fired_at: f64::NEG_INFINITY,
            landed: 0,
            strength: 0.0,
            soft: 0.0,
            usual: None,
            off: 0,
            busy: 0.0,
            lately: 0,
            beat: 0.0,
            line: [(0.0, 0.0); YOUNG],
            lined: 0,
            slot_lined: false,
        }
    }

    /// Seconds between beats, while a beat is kept.
    #[cfg(test)]
    pub fn period(&self) -> Option<f64> {
        (self.period > 0.0).then_some(self.period)
    }

    /// How strong a beat told without its hit is.
    fn usual_strength(&self, at: f64) -> f32 {
        TOLD * if at - self.fired_at <= STRONG_WITHIN * self.period { self.strength } else { self.soft }
    }

    fn window(&self) -> f64 {
        (ON_BEAT.0 * self.period).min(ON_BEAT.1)
    }

    /// Whether hits have been landing on the beat lately.
    fn keeping(&self, at: f64) -> bool {
        let keep = if self.lately.count_ones() >= STEADY { KEEP.1 } else { KEEP.0 };
        self.period > 0.0 && at - self.landed_at <= keep * self.period + self.window()
    }

    /// The beats due up to `until`: told when hits keep landing on them and the music goes on.
    pub fn due(&mut self, until: f64, sound: &Sound) -> Option<Told> {
        let mut told = None;
        while self.period > 0.0 && self.next <= until {
            let went_on = self.slot_hit;
            self.lately = (self.lately << 1) | u8::from(went_on);
            self.busy += (self.off as f32 - self.busy) * FOLLOW;
            self.off = 0;
            self.advance();
            if self.slot - self.landed_at > (LOSE.0 * self.period).max(LOSE.1) {
                self.period = 0.0;
                break;
            }
            // Just before a beat is the quietest moment: silence there means the music stopped.
            let usual = *self.usual.get_or_insert(sound.level);
            let sounding = sound.level > sound.silent.max(usual * DROP) && self.slot - sound.loud_at <= LOUD_WITHIN * self.period;
            if went_on {
                self.usual = Some(usual + (sound.level - usual) * USUAL);
            }
            let strength = self.usual_strength(self.slot);
            if sounding && self.busy < BUSY && self.keeping(self.slot) && self.slot - self.told_at >= self.period / 2.0 && strength >= MEANT {
                self.slot_told = true;
                (self.told_at, self.told, self.told_hit) = (self.slot, strength, f64::NEG_INFINITY);
                told = Told::and(told, Some(Told::New { at: self.slot, strength }));
            }
        }
        told
    }

    /// A hit noticed at `at`, `late` after it started: `fired` when strong enough to be a beat by
    /// itself, `clarity` how sure it's a hit. A hit noticed again as it grows is one hit. The beat
    /// is kept by when hits start, so beats told without one are on time.
    pub fn hit(&mut self, at: f64, late: f64, strength: f32, clarity: f32, fired: bool) -> Option<Told> {
        if let Some(last) = self.hits.back_mut()
            && at - last.heard < SAME_HIT_S
        {
            let (was, was_fired) = (last.strength, last.fired);
            // A hit strong enough alone is as strong as the strict bars say, not the gentler ones.
            if fired || !was_fired {
                last.strength = if fired && !was_fired { strength } else { last.strength.max(strength) };
            }
            last.clarity = last.clarity.max(clarity);
            last.fired |= fired;
            let last = *last;
            if last.at == self.landed_at && last.clarity >= NEAR_CLEAR {
                // How strong hits on the beat are: as strong as this one got.
                if was_fired {
                    self.strength += (last.strength - was) * FOLLOW;
                }
                self.soft += (last.strength - was) * FOLLOW;
            }
            if self.told_hit == last.at {
                return self.stronger(last.strength);
            }
            return self.decide(last, false);
        }
        let hit = Hit { at: at - late, heard: at, strength, clarity, fired };
        self.hits.push_back(hit);
        while self.hits.len() > REMEMBERED || self.hits.front().is_some_and(|h| h.at < at - REMEMBER_S) {
            self.hits.pop_front();
        }
        self.decide(hit, true)
    }

    /// On to the next beat.
    fn advance(&mut self) {
        self.slot = self.next;
        self.next += self.period;
        self.beat += 1.0;
        (self.slot_hit, self.slot_told, self.slot_lined) = (false, false, false);
    }

    fn stronger(&mut self, strength: f32) -> Option<Told> {
        (strength > self.told).then(|| {
            self.told = strength;
            Told::Again { strength }
        })
    }

    fn decide(&mut self, hit: Hit, fresh: bool) -> Option<Told> {
        let clear = hit.clarity >= CLEAR;
        if self.period > 0.0 {
            let window = self.window();
            if (hit.at - self.slot).abs() <= window {
                return self.landed(hit, false);
            }
            if self.next - hit.at <= window {
                // The next beat, a little early.
                self.advance();
                return self.landed(hit, false);
            }
            // Off the beat: maybe the beat changed (a new song, another tempo).
            if fresh && clear && let Some(fit) = self.find() {
                let on_grid = ((fit.at - self.slot) / self.period).rem_euclid(1.0);
                let apart = on_grid.min(1.0 - on_grid) * self.period;
                let other = (fit.period / self.period - 1.0).abs() > 0.04 || apart > window;
                let last = self.slot + ((hit.at + window - self.slot) / self.period).floor() * self.period;
                if other && fit.score > self.score(last, self.period, hit.at) + BETTER {
                    self.lock(fit);
                    return self.landed(hit, true);
                }
            }
            return self.off_beat(hit);
        }
        if fresh && clear && let Some(fit) = self.find() {
            self.lock(fit);
            return self.landed(hit, true);
        }
        self.off_beat(hit)
    }

    /// A hit off the beat (or with no beat known): a beat by itself if strong enough.
    fn off_beat(&mut self, hit: Hit) -> Option<Told> {
        if hit.clarity >= CLEAR && self.period > 0.0 {
            self.off += 1;
        }
        if !hit.fired {
            return None;
        }
        let sure = self.landed >= SURE && self.keeping(hit.at);
        if sure && hit.strength < OFF_BEAT {
            return None;
        }
        if hit.at - self.told_at < APART_S.min(self.period.max(SHORTEST) / 2.0) && sure {
            return self.stronger(hit.strength);
        }
        self.tell(hit, hit.strength)
    }

    /// Tells a hit as a beat, when it was noticed: no sooner.
    fn tell(&mut self, hit: Hit, strength: f32) -> Option<Told> {
        (self.told_at, self.told, self.told_hit) = (hit.at, strength, hit.at);
        Some(Told::New { at: hit.heard, strength })
    }

    /// A hit on the beat due last: it moves the clock, and it's that beat if not told yet.
    fn landed(&mut self, hit: Hit, just_found: bool) -> Option<Told> {
        let clear = hit.clarity >= NEAR_CLEAR;
        if clear && !just_found {
            if self.lined < YOUNG {
                if !self.slot_lined && hit.clarity >= CLEAR {
                    self.slot_lined = true;
                    self.line[self.lined] = (self.beat, hit.at);
                    self.lined += 1;
                    if let Some((at, period)) = line(&self.line[..self.lined], self.beat) {
                        let period = period.clamp(self.found * (1.0 - DRIFT), self.found * (1.0 + DRIFT));
                        (self.slot, self.period) = (at, period);
                        self.next = at + period;
                    }
                }
            } else if !self.slot_hit {
                // Weaker hits are less sure of their time.
                let gain = if hit.fired { 1.0 } else if hit.clarity >= CLEAR { 0.5 } else { 0.25 };
                let error = hit.at - self.slot;
                let speed = (self.period + SPEED * gain * error).clamp(self.found * (1.0 - DRIFT), self.found * (1.0 + DRIFT));
                self.slot += NUDGE * gain * error;
                self.next = self.slot + speed;
                self.period = speed;
            }
        }
        if clear {
            if !self.slot_hit && !just_found {
                self.landed += 1;
            }
            self.slot_hit = true;
            self.landed_at = hit.at;
            if hit.fired {
                self.fired_at = hit.at;
                self.strength += (hit.strength - self.strength) * FOLLOW;
            }
            self.soft += (hit.strength - self.soft) * FOLLOW;
        }
        if self.slot_told {
            self.told_hit = hit.at;
            return self.stronger(hit.strength);
        }
        let sure = clear && self.keeping(hit.at) && self.landed >= SURE;
        if sure {
            // A hit on the beat before it was due: the beat, at least as strong as usual.
            self.slot_told = true;
            return self.tell(hit, self.usual_strength(hit.at).max(hit.strength));
        }
        if hit.fired {
            self.slot_told = true;
            return self.tell(hit, hit.strength);
        }
        None
    }

    fn lock(&mut self, fit: Fit) {
        (self.period, self.found) = (fit.period, fit.period);
        self.slot = fit.at;
        self.next = fit.at + fit.period;
        (self.slot_hit, self.slot_told) = (true, false);
        self.landed_at = fit.at;
        self.landed = fit.on_beat;
        (self.strength, self.soft) = (fit.strength, fit.soft);
        if fit.strong {
            self.fired_at = fit.at;
        }
        self.usual = None;
        (self.off, self.busy) = (0, fit.between as f32);
        self.lately = 0;
        (self.beat, self.slot_lined) = (0.0, true);
        self.lined = fit.lined;
        self.line[..fit.lined].copy_from_slice(&fit.line[..fit.lined]);
    }

    /// The beat the hits remembered fit best, the newest on it, if one fits well enough.
    fn find(&self) -> Option<Fit> {
        let newest = *self.hits.back()?;
        let mut best: Option<Fit> = None;
        for older in self.hits.iter().rev().skip(1).filter(|h| h.clarity >= CLEAR) {
            let apart = newest.at - older.at;
            if apart > LONGEST * 4.0 {
                break;
            }
            for times in 1..=4 {
                let period = apart / times as f64;
                if !(SHORTEST..=LONGEST).contains(&period) || best.as_ref().is_some_and(|b| (b.period / period - 1.0).abs() < 0.01) {
                    continue;
                }
                if let Some(fit) = self.fit(period)
                    && best.as_ref().is_none_or(|b| fit.score > b.score)
                {
                    best = Some(fit);
                }
            }
        }
        best
    }

    /// How well beats every `period` seconds up to one at `last` fit the hits remembered up to
    /// `until`, as `fit` scores them.
    fn score(&self, last: f64, period: f64, until: f64) -> f64 {
        let Some(oldest) = self.hits.front().map(|h| h.at) else { return 0.0 };
        let near = (period * FIT.0).clamp(FIT.1, FIT.2);
        let (mut sum, mut places, mut empty) = (0.0, 0u32, 0u32);
        for beat in 0..=8 {
            let due = last - beat as f64 * period;
            if due < oldest - near {
                break;
            }
            places += 1;
            if self.hits.iter().any(|h| h.clarity >= CLEAR && (h.at - due).abs() <= near) {
                sum += 0.5;
                empty = 0;
            } else {
                sum -= 0.5;
                empty += 1;
                if empty == 2 {
                    break;
                }
            }
        }
        sum += 0.5 * f64::from(empty);
        places -= empty;
        if places == 0 {
            return -1.0;
        }
        let first = last - f64::from(places - 1) * period - near;
        let between = self.hits.iter().filter(|h| h.clarity >= CLEAR && h.at > first && h.at <= until).filter(|h| {
            let beats = (last - h.at) / period;
            (beats - beats.round()).abs() * period > near
        });
        sum -= BETWEEN * between.count() as f64;
        sum / f64::from(places) * (1.0 - PREFER * (period / PREFERRED).log2().abs())
    }

    /// How well a beat every `period` seconds, on the newest hit, fits the hits before it.
    fn fit(&self, period: f64) -> Option<Fit> {
        let newest = *self.hits.back()?;
        let oldest = self.hits.front()?.at;
        let near = (period * FIT.0).clamp(FIT.1, FIT.2);
        let mut sum = 0.5;
        let (mut places, mut on_beat, mut fired, mut empty) = (1u32, 0u32, u32::from(newest.fired), 0u32);
        let (mut strengths, mut strong) = (if newest.fired { newest.strength } else { 0.0 }, u32::from(newest.fired));
        let mut all = newest.strength;
        let mut points = [(0.0, newest.at); 9];
        let mut lined = 1;
        for beat in 1..=8 {
            let due = newest.at - beat as f64 * period;
            if due < oldest - near {
                break;
            }
            places += 1;
            let hit = self.hits.iter().filter(|h| h.clarity >= CLEAR && (h.at - due).abs() <= near).max_by(|a, b| a.clarity.total_cmp(&b.clarity));
            match hit {
                Some(hit) => {
                    sum += 0.5;
                    on_beat += 1;
                    empty = 0;
                    all += hit.strength;
                    if hit.fired {
                        fired += 1;
                        strengths += hit.strength;
                        strong += 1;
                    }
                    points[lined] = (-(beat as f64), hit.at);
                    lined += 1;
                }
                None => {
                    sum -= 0.5;
                    empty += 1;
                    if empty == 2 {
                        break;
                    }
                }
            }
        }
        // Empty beats before the first hit only say where the music began.
        sum += 0.5 * f64::from(empty);
        places -= empty;
        let first = newest.at - f64::from(places - 1) * period - near;
        let between = self.hits.iter().filter(|h| h.clarity >= CLEAR && h.at > first && h.at < newest.at - near).filter(|h| {
            let beats = (newest.at - h.at) / period;
            (beats - beats.round()).abs() * period > near
        });
        let between = between.count() as f64;
        sum -= BETWEEN * between;
        // Two of them strong enough to be beats, or more that are only clear.
        if on_beat < 2 || (fired < 2 && on_beat < 3) {
            return None;
        }
        let fits = sum / f64::from(places);
        if fits < FITS {
            return None;
        }
        // A line through the hits on it: the beat's time and speed.
        let (at, period) = line(&points[..lined], 0.0).filter(|&(_, fitted)| (fitted / period - 1.0).abs() < 0.1).unwrap_or((newest.at, period));
        let score = fits * (1.0 - PREFER * (period / PREFERRED).log2().abs());
        let soft = all / (on_beat + 1) as f32;
        let strength = if strong > 0 { strengths / strong as f32 } else { soft };
        Some(Fit { period, at, score, on_beat: on_beat + 1, strength, soft, strong: strong > 0, between: between / f64::from(places), line: points, lined })
    }
}

/// A point this far off the line (seconds) is left out of it, if there are enough without it.
const OFF_LINE_S: f64 = 0.012;

/// The straight line through these (beat number, time) points that fits them best: the time
/// of beat `beat` on it, and the time between beats. A point far off it (a hit that wasn't the
/// beat's, such as the sound starting) is left out, two at most.
fn line(points: &[(f64, f64)], beat: f64) -> Option<(f64, f64)> {
    let mut used = [true; YOUNG];
    let mut fitted = None;
    for _ in 0..3 {
        let kept = || points.iter().zip(used).filter(|(_, used)| *used).map(|(point, _)| *point);
        let n = kept().count() as f64;
        if n < 2.0 {
            break;
        }
        let (sx, sy) = kept().fold((0.0, 0.0), |(sx, sy), (x, y)| (sx + x, sy + y));
        let (mx, my) = (sx / n, sy / n);
        let (sxx, sxy) = kept().fold((0.0, 0.0), |(sxx, sxy), (x, y)| (sxx + (x - mx) * (x - mx), sxy + (x - mx) * (y - my)));
        let slope = sxy / sxx;
        if !slope.is_finite() {
            break;
        }
        fitted = Some((my + slope * (beat - mx), slope));
        let off = |&(x, y): &(f64, f64)| (y - (my + slope * (x - mx))).abs();
        let worst = points.iter().enumerate().filter(|(i, _)| used[*i]).max_by(|a, b| off(a.1).total_cmp(&off(b.1)));
        match worst {
            Some((i, point)) if off(point) > OFF_LINE_S && n > 3.0 => used[i] = false,
            _ => break,
        }
    }
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTICED_S: f64 = 0.008;
    const SOUND: Sound = Sound { level: 0.1, loud_at: f64::INFINITY, silent: 0.003 };

    /// The clock fed hits starting at these times (all clear and strong), checked every 5 ms:
    /// the beats it tells, new ones only.
    fn told(hits: &[f64], until: f64) -> Vec<f64> {
        let mut clock = Clock::new();
        let mut out = Vec::new();
        let mut hits = hits.iter().copied().peekable();
        let mut now = 0.0;
        while now < until {
            now += 0.005;
            let mut told = clock.due(now, &Sound { loud_at: now, ..SOUND });
            while let Some(at) = hits.next_if(|&at| at + NOTICED_S <= now) {
                told = Told::and(told, clock.hit(at + NOTICED_S, NOTICED_S, 1.0, 1.0, true));
            }
            if let Some(Told::New { at, .. }) = told {
                out.push(at);
            }
        }
        out
    }

    #[test]
    fn keeps_the_beat_through_missing_hits() {
        // Every half second, with the 5th, 7th and 10th missing.
        let hits: Vec<f64> = (0..12).filter(|i| ![5, 7, 10].contains(i)).map(|i| 1.0 + 0.5 * i as f64).collect();
        let out: Vec<f64> = told(&hits, 7.0).into_iter().filter(|&at| at < 6.9).collect();
        let beats: Vec<f64> = (0..12).map(|i| 1.0 + 0.5 * i as f64).collect();
        assert_eq!(out.len(), beats.len(), "{out:?}");
        assert!(out.iter().zip(&beats).all(|(a, b)| (a - b).abs() <= NOTICED_S + 0.005), "{out:?}");
    }

    #[test]
    fn stops_without_hits() {
        let hits: Vec<f64> = (0..6).map(|i| 1.0 + 0.5 * i as f64).collect();
        let out = told(&hits, 8.0);
        assert!(out.iter().all(|&at| at < 4.1), "{out:?}");
    }

    #[test]
    fn finds_the_beat_and_its_speed() {
        let mut clock = Clock::new();
        for i in 0..4 {
            clock.hit(0.3 + 0.469 * i as f64, 0.0, 1.0, 1.0, true);
        }
        assert!((clock.period().unwrap() - 0.469).abs() < 0.002, "{:?}", clock.period());
        // An uneven run of hits has no beat.
        let mut clock = Clock::new();
        for at in [0.1, 0.45, 1.2, 1.5, 2.45] {
            clock.hit(at, 0.0, 1.0, 1.0, true);
        }
        assert_eq!(clock.period(), None);
    }

    #[test]
    fn telling_two_at_once() {
        let new = |at, strength| Some(Told::New { at, strength });
        assert_eq!(Told::and(new(1.0, 0.5), Some(Told::Again { strength: 0.9 })), new(1.0, 0.9));
        assert_eq!(Told::and(new(1.0, 0.5), new(1.2, 0.3)), new(1.2, 0.5));
        assert_eq!(Told::and(None, Some(Told::Again { strength: 0.2 })), Some(Told::Again { strength: 0.2 }));
    }
}
