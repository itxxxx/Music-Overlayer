use super::*;
use std::f32::consts::TAU;

const RATE: u32 = 48_000;

/// The beats heard in `sound` (of the time) for `seconds`, fed 10 ms at a time: when, in
/// seconds, and how strong. A beat told again as it grows is one beat, as strong as it got.
fn beats(seconds: f32, sound: impl FnMut(f32) -> f32) -> Vec<(f32, f32)> {
    beats_lifted(seconds, 1.0, sound)
}

fn beats_lifted(seconds: f32, lift: f32, sound: impl FnMut(f32) -> f32) -> Vec<(f32, f32)> {
    listen(&mut Pulse::new(), seconds, lift, sound)
}

fn listen(pulse: &mut Pulse, seconds: f32, lift: f32, mut sound: impl FnMut(f32) -> f32) -> Vec<(f32, f32)> {
    let samples: Vec<f32> = (0..(seconds * RATE as f32) as usize).map(|i| sound(i as f32 / RATE as f32)).collect();
    let mut found: Vec<(f32, f32)> = Vec::new();
    for (i, chunk) in samples.chunks(480).enumerate() {
        if let Some(beat) = pulse.feed(chunk, RATE, lift) {
            let at = (i + 1) as f32 * 0.01 - beat.ago;
            match found.last_mut() {
                Some(last) if beat.again => last.1 = last.1.max(beat.strength),
                _ => found.push((at, beat.strength)),
            }
        }
    }
    // A beat due just as the sound ends is the next one, not one of these.
    found.retain(|&(at, _)| at < seconds - 0.005);
    found
}

/// The beats after the first `seconds`, when the detector has heard enough to know the sound.
fn after(seconds: f32, found: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    found.into_iter().filter(|&(at, _)| at > seconds).collect()
}

/// The same white noise every time.
fn noise(t: f32) -> f32 {
    let mut x = (t * RATE as f32).round() as u32;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x as f32 / u32::MAX as f32 * 2.0 - 1.0
}

/// A one-pole filter for the test sounds.
struct Pole {
    k: f32,
    y: f32,
}

impl Pole {
    fn new(hz: f32) -> Pole {
        Pole { k: 1.0 - (-TAU * hz / RATE as f32).exp(), y: 0.0 }
    }

    fn low(&mut self, x: f32) -> f32 {
        self.y += (x - self.y) * self.k;
        self.y
    }

    fn high(&mut self, x: f32) -> f32 {
        x - self.low(x)
    }
}

/// How far into each beat `t` is, beats every `every` seconds from `from` on.
fn into(t: f32, every: f32, from: f32) -> f32 {
    (t - from).rem_euclid(every)
}

/// A kick drum every `every` seconds: a 60 Hz thump dying away.
fn kick(t: f32, every: f32) -> f32 {
    let t = t % every;
    (TAU * 60.0 * t).sin() * (-t / 0.09).exp() * 0.6
}

/// An 808: a long, low boom.
fn boom(t: f32, every: f32) -> f32 {
    let t = t % every;
    (TAU * 50.0 * t).sin() * (-t / 0.3).exp() * 0.6
}

/// A snare every `every` seconds from `from` on: a short body and a burst of noise.
fn snare(every: f32, from: f32) -> impl FnMut(f32) -> f32 {
    let (mut high, mut low) = (Pole::new(500.0), Pole::new(7000.0));
    move |t| {
        let into = into(t, every, from);
        let noise = low.low(high.high(noise(t)));
        if t < from { 0.0 } else { 0.25 * (TAU * 190.0 * into).sin() * (-into / 0.05).exp() + 0.9 * noise * (-into / 0.12).exp() }
    }
}

/// A clap: three quick bursts of noise in the middle of the sound, then a short tail.
fn clap(every: f32, from: f32) -> impl FnMut(f32) -> f32 {
    let (mut high, mut low) = (Pole::new(900.0), Pole::new(3000.0));
    move |t| {
        let into = into(t, every, from);
        let noise = low.low(high.high(noise(t)));
        let bursts = if into < 0.03 { if into % 0.01 < 0.004 { 1.0 } else { 0.2 } } else { (-(into - 0.03) / 0.08).exp() };
        if t < from { 0.0 } else { 1.2 * noise * bursts }
    }
}

/// Closed hi-hats every `every` seconds from `from` on: a tick of the highest noise.
fn hats(every: f32, from: f32, volume: f32) -> impl FnMut(f32) -> f32 {
    let (mut first, mut second) = (Pole::new(7000.0), Pole::new(7000.0));
    move |t| {
        let noise = second.high(first.high(noise(t)));
        if t < from { 0.0 } else { volume * noise * (-into(t, every, from) / 0.03).exp() }
    }
}

fn hiss(t: f32) -> f32 {
    ((t * 91_733.0).sin() * 43_758.547).fract() * 0.2
}

/// Low piano notes: a bass with more above it, struck and dying away.
fn piano(t: f32, bass: f32) -> f32 {
    let (every, notes) = (0.6, [98.0, 110.0, 82.0, 123.0]);
    let (n, t) = ((t / every) as usize, t % every);
    let tone = |f: f32| (t * f * TAU).sin();
    let f = notes[n % notes.len()];
    0.2 * (t / 0.006).min(1.0) * (-t / 0.5).exp() * (bass * tone(f) + 0.8 * tone(f * 4.0) + 0.8 * tone(f * 5.0) + 0.6 * tone(f * 6.0))
}

/// A held chord swelling slowly into the next one, with its root in the bass.
fn pad(t: f32) -> f32 {
    let tone = |f: f32| (t * f * TAU).sin();
    let a = 0.5 + 0.5 * (std::f32::consts::PI * t / 3.0).cos();
    let swell = 0.8 + 0.2 * (TAU * 0.3 * t).sin();
    let first = 0.4 * tone(110.0) + tone(220.0) + tone(277.2) + tone(329.6) + 0.6 * tone(440.0);
    let second = 0.4 * tone(98.0) + tone(196.0) + tone(246.9) + tone(293.7) + 0.6 * tone(392.0);
    0.08 * swell * (a * first + (1.0 - a) * second)
}

/// Something like a voice: a buzz at about 120 Hz shaped into vowels, in syllables that start
/// quickly, some with a "t", and words with pauses between them.
fn speech(t: f32) -> f32 {
    let syllable = (t / 0.22) as usize;
    let into = t % 0.22;
    if t % 1.7 > 1.4 {
        return 0.0;
    }
    let loud = 0.6 + 0.4 * (noise(syllable as f32 / RATE as f32) * 0.5 + 0.5);
    let envelope = loud * (into / 0.02).min(1.0) * (1.0 - into / 0.22);
    let (f1, f2) = [(500.0, 1500.0), (700.0, 1100.0), (400.0, 2000.0)][syllable % 3];
    let f0 = 120.0 + 15.0 * (TAU * 0.6 * t).sin();
    let phase = TAU * (120.0 * t - 15.0 / (TAU * 0.6) * (TAU * 0.6 * t).cos());
    let bump = |f: f32, at: f32, wide: f32| (-((f - at) / wide).powi(2)).exp();
    let voice: f32 = (1..30)
        .map(|n| {
            let f = n as f32 * f0;
            (0.25 / n as f32 + bump(f, f1, 150.0) + 0.5 * bump(f, f2, 250.0) + 0.25 * bump(f, 2600.0, 300.0)) * (n as f32 * phase).sin()
        })
        .sum();
    let consonant = if syllable % 3 == 0 { 0.3 * noise(t) * (-into / 0.015).exp() } else { 0.0 };
    0.06 * envelope * voice + envelope * consonant * 0.3
}

/// The bass of `sound` raised to `lift` times, as an equalizer would.
fn lifted(lift: f32, mut sound: impl FnMut(f32) -> f32) -> impl FnMut(f32) -> f32 {
    let (mut first, mut second) = (Pole::new(150.0), Pole::new(150.0));
    move |t| {
        let x = sound(t);
        x + (lift - 1.0) * second.low(first.low(x))
    }
}

fn strengths(found: &[(f32, f32)]) -> Vec<f32> {
    found.iter().map(|&(_, strength)| (strength * 100.0).round() / 100.0).collect()
}

/// Whether every beat is soon after a hit (or a moment before it), and every hit has one: hits
/// every `every` seconds from `from` on, until `until`.
fn one_for_each_hit(found: &[(f32, f32)], every: f32, from: f32, until: f32) -> bool {
    let hits = ((until - from) / every).ceil() as usize;
    found.len() == hits && found.iter().all(|&(at, _)| into(at, every, from) <= 0.04 || into(at, every, from) >= every - 0.015)
}

#[test]
fn every_kick_is_a_strong_beat_soon_after_it() {
    for (volume, every) in [(1.0, 0.5), (0.05, 0.5), (1.0, 0.35), (1.0, 0.8), (0.3, 0.3)] {
        let found = beats(10.0, |t| volume * (kick(t, every) + 0.4 * hiss(t) + 0.05 * (t * 440.0 * TAU).sin()));
        assert!(one_for_each_hit(&found, every, 0.0, 10.0), "at {volume}, {every}: {found:?}");
        assert!(found.iter().all(|&(_, strength)| strength > 0.9), "at {volume}, {every}: {:?}", strengths(&found));
    }
    // Long 808s, and kicks under music far louder than them.
    let found = beats(10.0, |t| boom(t, 0.5));
    assert!(one_for_each_hit(&found, 0.5, 0.0, 10.0), "{found:?}");
    assert!(found.iter().all(|&(_, strength)| strength > 0.9), "{:?}", strengths(&found));
    let found = after(0.2, beats(10.0, |t| 0.5 * kick(t, 0.5) + 3.0 * pad(t)));
    assert!(one_for_each_hit(&found, 0.5, 0.5, 10.0), "{found:?}");
    let mean = found.iter().map(|&(_, strength)| strength).sum::<f32>() / found.len() as f32;
    assert!(mean > 0.6, "{:?}", strengths(&found));
}

#[test]
fn snares_and_claps_are_beats_without_any_bass() {
    let found = beats(8.0, snare(1.0, 0.5));
    assert!(one_for_each_hit(&found, 1.0, 0.5, 8.0), "{found:?}");
    assert!(found.iter().all(|&(_, strength)| strength > 0.9), "{:?}", strengths(&found));
    let mut drum = snare(1.0, 0.5);
    let found = beats(8.0, |t| drum(t) + pad(t));
    assert!(one_for_each_hit(&found, 1.0, 0.5, 8.0), "{found:?}");
    assert!(found.iter().all(|&(_, strength)| strength > 0.8), "{:?}", strengths(&found));
    let found = beats(8.0, clap(0.75, 0.5));
    assert!(one_for_each_hit(&found, 0.75, 0.5, 8.0), "{found:?}");
    assert!(found.iter().all(|&(_, strength)| strength > 0.9), "{:?}", strengths(&found));
}

#[test]
fn hi_hats_alone_are_small_beats_at_most() {
    for every in [0.25, 0.125] {
        let found = beats(8.0, hats(every, 0.0, 0.3));
        assert!(found.iter().all(|&(_, strength)| strength <= 0.25), "every {every}: {:?}", strengths(&found));
    }
}

#[test]
fn harder_hits_are_stronger_beats() {
    // A hard kick, a kick half as loud between them, and hats between those.
    let mut ticks = hats(0.5, 0.25, 0.3);
    let found = after(0.9, beats(10.0, |t| kick(t, 1.0) + 0.5 * kick((t + 0.5) % 1.0, 1.0) + ticks(t)));
    let near = |from: f32| -> Vec<f32> { found.iter().filter(|&&(at, _)| into(at, 1.0, from) <= 0.04 || into(at, 1.0, from) >= 0.985).map(|&(_, strength)| strength).collect() };
    let mean = |strengths: &[f32]| strengths.iter().sum::<f32>() / strengths.len().max(1) as f32;
    let (hard, soft, hat) = (near(0.0), near(0.5), [near(0.25), near(0.75)].concat());
    assert_eq!((hard.len(), soft.len()), (9, 9), "{found:?}");
    let (hard, soft, hat) = (mean(&hard), mean(&soft), mean(&hat));
    assert!(hard > 0.95 && soft > 0.4 && soft < 0.85 && hat < 0.25, "hard {hard}, soft {soft}, hats {hat}: {found:?}");
}

#[test]
fn a_drop_after_a_quiet_part_is_a_strong_beat() {
    let (mut drum, mut ticks) = (snare(1.0, 4.5), hats(0.25, 4.0, 0.2));
    let found = after(1.5, beats(7.0, |t| if t < 4.0 { 0.3 * pad(t) } else { kick(t, 0.5) + drum(t) + ticks(t) + pad(t) }));
    let (at, strength) = found[0];
    assert!((4.0..=4.03).contains(&at) && strength > 0.9, "{found:?}");
}

#[test]
fn calm_music_has_no_beats() {
    let calm = |found: Vec<(f32, f32)>| after(1.5, found);
    assert_eq!(calm(beats(10.0, |t| piano(t, 0.6))), []);
    assert_eq!(calm(beats(10.0, pad)), []);
    assert_eq!(calm(beats(10.0, speech)), []);
    // With the bass turned up by an equalizer it's still the same calm music.
    assert_eq!(calm(beats_lifted(10.0, 2.5, |t| piano(t, 1.5))), []);
    assert_eq!(calm(beats_lifted(10.0, 2.5, lifted(2.5, pad))), []);
    assert_eq!(calm(beats_lifted(10.0, 2.5, lifted(2.5, speech))), []);
    // A loud part with kicks, then a calm one with a quiet bass: only the kicks count.
    let quiet = |t: f32| 0.03 * (t * 60.0 * TAU).sin() * (-(t % 0.7) / 0.2).exp();
    let found = beats(9.0, |t| if t < 5.0 { kick(t, 0.5) } else { quiet(t) });
    assert!(found.iter().all(|&(at, _)| at < 5.1), "{found:?}");
}

#[test]
fn steady_sound_and_silence_have_no_beats() {
    assert!(beats(5.0, |_| 0.0).is_empty());
    // Only the start of a held bass note counts.
    assert!(beats(8.0, |t| 0.4 * (t * 55.0 * TAU).sin()).len() <= 2);
    assert!(beats(8.0, |t| 0.4 * (t * 1200.0 * TAU).sin()).len() <= 1);
    // Noise, and a deep rumble that wobbles all the time.
    assert_eq!(after(1.0, beats(8.0, |t| 0.2 * noise(t))), []);
    let rumble = || {
        let mut low = Pole::new(80.0);
        move |t| 3.0 * low.low(noise(t)) + 0.05 * noise(t)
    };
    assert_eq!(after(1.0, beats(8.0, rumble())), []);
    assert_eq!(after(1.0, beats_lifted(8.0, 2.5, lifted(2.5, rumble()))), []);
}

/// The drums of a song: each hit when, which drum, how loud.
#[derive(Clone, Copy, PartialEq)]
enum Drum {
    Kick,
    Snare,
    Hat,
}

/// A song for keeping the beat: drums, maybe a held bass line and a pad (pumped by the kick or
/// not), from `from` until `until`; and when its beats are.
struct Song {
    hits: Vec<(f32, Drum, f32)>,
    beats: Vec<f32>,
    bass: f32,
    pad: f32,
    pumped: bool,
    /// When the pad and bass play (they may go on after the drums stop).
    until: f32,
}

impl Song {
    /// Steady beats at `bpm` from `from` to `until`; `drums` gives the hits in each beat (where in
    /// it, which drum, how loud) for beat number n.
    fn new(bpm: f32, from: f32, until: f32, drums: impl Fn(usize) -> Vec<(f32, Drum, f32)>) -> Song {
        let every = 60.0 / bpm;
        let mut song = Song { hits: Vec::new(), beats: Vec::new(), bass: 0.0, pad: 0.0, pumped: false, until };
        song.add(every, from, until, drums);
        song
    }

    fn add(&mut self, every: f32, from: f32, until: f32, drums: impl Fn(usize) -> Vec<(f32, Drum, f32)>) {
        let mut n = 0;
        while from + n as f32 * every < until - 0.001 {
            let at = from + n as f32 * every;
            self.beats.push(at);
            self.hits.extend(drums(n).into_iter().map(|(into, drum, volume)| (at + into * every, drum, volume)));
            n += 1;
        }
        self.hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    fn with(mut self, bass: f32, pad: f32, pumped: bool) -> Song {
        (self.bass, self.pad, self.pumped) = (bass, pad, pumped);
        self
    }

    /// The sound, sample by sample.
    fn sound(&self) -> impl FnMut(f32) -> f32 + '_ {
        let (mut snare_high, mut snare_low, mut hat_first, mut hat_second) = (Pole::new(500.0), Pole::new(7000.0), Pole::new(7000.0), Pole::new(7000.0));
        let mut last: [Option<(f32, f32)>; 3] = [None; 3];
        let mut next = 0;
        let mut last_kick = f32::NEG_INFINITY;
        move |t| {
            while next < self.hits.len() && self.hits[next].0 <= t {
                let (at, drum, volume) = self.hits[next];
                last[drum as usize] = Some((at, volume));
                if drum == Drum::Kick {
                    last_kick = at;
                }
                next += 1;
            }
            let white = noise(t);
            let (snare_noise, hat_noise) = (snare_low.low(snare_high.high(white)), hat_second.high(hat_first.high(white)));
            let mut x = 0.0;
            if let Some((at, volume)) = last[0] {
                // A kick: a thump falling from 120 to 50 Hz, with a click.
                let s = t - at;
                let phase = TAU * (50.0 * s + 70.0 * 0.03 * (1.0 - (-s / 0.03).exp()));
                x += volume * (0.6 * phase.sin() * (-s / 0.15).exp() + 0.2 * white * (-s / 0.002).exp());
            }
            if let Some((at, volume)) = last[1] {
                let s = t - at;
                x += volume * (0.25 * (TAU * 190.0 * s).sin() * (-s / 0.05).exp() + 0.9 * snare_noise * (-s / 0.12).exp());
            }
            if let Some((at, volume)) = last[2] {
                x += volume * hat_noise * (-(t - at) / 0.03).exp();
            }
            if t < self.until {
                // A bass line held under it all, a note each two seconds, and a pad.
                let note = [55.0, 49.0, 41.2, 46.2][(t / 2.0) as usize % 4];
                let into = t % 2.0;
                let duck = if self.pumped { 0.15 + 0.85 * (1.0 - (-(t - last_kick).max(0.0) / 0.12).exp()) } else { 1.0 };
                x += self.bass * (TAU * note * t).sin() * (into / 0.05).min(1.0) + self.pad * pad(t) * duck;
            }
            x
        }
    }
}

/// How well beats were told against the song's: beats told (of those after the first `settle`),
/// the median and worst timing error (ms), and beats told where there was none.
struct Kept {
    told: usize,
    beats: usize,
    median_ms: f32,
    worst_ms: f32,
    extra: usize,
    /// How strong the beats told were: on average and the weakest.
    mean: f32,
    weakest: f32,
}

fn kept(found: &[(f32, f32)], beats: &[f32], settle: usize) -> Kept {
    let near = |at: f32| beats.iter().any(|&beat| (at - beat).abs() <= 0.07);
    // The sound starting before the first beat is a hit, not one told where there's none.
    let found: Vec<(f32, f32)> = found.iter().copied().filter(|&(at, _)| at > beats[0] - 0.07).collect();
    let told: Vec<(f32, f32)> = beats[settle.min(beats.len())..]
        .iter()
        .filter_map(|&beat| found.iter().map(|&(at, strength)| (at - beat, strength)).filter(|e| e.0.abs() <= 0.07).min_by(|a, b| a.0.abs().total_cmp(&b.0.abs())))
        .collect();
    let mut errors: Vec<f32> = told.iter().map(|&(error, _)| error).collect();
    errors.sort_by(|a, b| a.abs().total_cmp(&b.abs()));
    let ms = |e: Option<&f32>| e.map_or(0.0, |e| e * 1000.0);
    Kept {
        told: errors.len(),
        beats: beats.len().saturating_sub(settle),
        median_ms: ms(errors.get(errors.len() / 2)),
        worst_ms: ms(errors.last()),
        extra: found.iter().filter(|&&(at, _)| !near(at)).count(),
        mean: told.iter().map(|&(_, strength)| strength).sum::<f32>() / told.len().max(1) as f32,
        weakest: told.iter().map(|&(_, strength)| strength).reduce(f32::min).unwrap_or(0.0),
    }
}

fn four_on_the_floor(quiet: f32) -> impl Fn(usize) -> Vec<(f32, Drum, f32)> {
    move |n| vec![(0.0, Drum::Kick, if n % 2 == 1 { quiet } else { 1.0 }), (0.5, Drum::Hat, 0.15)]
}

/// The songs, by name, with how many beats to settle before they count.
fn songs() -> Vec<(String, Song, usize)> {
    let mut songs = Vec::new();
    for bpm in [90.0, 120.0, 128.0, 150.0] {
        songs.push((format!("{bpm} BPM, every other kick 3x quieter"), Song::new(bpm, 0.5, 16.0, four_on_the_floor(1.0 / 3.0)), 4));
        songs.push((format!("{bpm} BPM, under a loud held bass and pad"), Song::new(bpm, 0.5, 16.0, four_on_the_floor(1.0)).with(0.45, 3.0, false), 4));
    }
    songs.push(("128 BPM, pad pumped by the kick".into(), Song::new(128.0, 0.5, 16.0, four_on_the_floor(0.6)).with(0.3, 4.0, true), 4));
    // Kick on 1 and 3 (the 3 softer), snare on 2 and 4, quiet ghost snares and hats on the
    // swung sixteenths and eighths.
    let swing = |n: usize| {
        let mut hits = vec![(0.0, Drum::Hat, 0.15), (0.67, Drum::Hat, 0.1)];
        hits.push(if n % 2 == 0 { (0.0, Drum::Kick, if n % 4 == 0 { 1.0 } else { 0.6 }) } else { (0.0, Drum::Snare, 0.8) });
        if n % 2 == 1 {
            hits.push((0.83, Drum::Snare, 0.15));
        }
        if n % 4 == 1 {
            hits.push((0.4, Drum::Snare, 0.12));
        }
        hits
    };
    songs.push(("92 BPM swung hip-hop, ghost notes".into(), Song::new(92.0, 0.5, 16.0, swing).with(0.2, 1.0, false), 4));
    songs
}

/// Prints how each song's beats were told: `cargo test -- --nocapture keeps_the_beat`.
#[test]
fn keeps_the_beat_of_steady_songs() {
    println!("{:<44} {:>9} {:>8} {:>8} {:>6} {:>11}   hits only: {:>9} {:>6} {:>11}", "song", "told", "median", "worst", "extra", "strength", "told", "extra", "strength");
    let mut failed = Vec::new();
    for (name, song, settle) in songs() {
        let found = beats(16.0, song.sound());
        let k = kept(&found, &song.beats, settle);
        let before = kept(&listen(&mut Pulse { hits_only: true, ..Pulse::new() }, 16.0, 1.0, song.sound()), &song.beats, settle);
        println!(
            "{name:<44} {:>4}/{:<4} {:>6.1}ms {:>6.1}ms {:>6}   {:.2} ({:.2})   {:>15}/{:<4} {:>6}   {:.2} ({:.2})",
            k.told, k.beats, k.median_ms, k.worst_ms, k.extra, k.mean, k.weakest, before.told, before.beats, before.extra, before.mean, before.weakest
        );
        if k.told < k.beats || k.worst_ms.abs() > 25.0 || k.extra > 0 {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// 120 BPM, then 132 from a moment that isn't on the beat.
fn new_tempo() -> Song {
    let mut song = Song::new(120.0, 0.5, 8.0, four_on_the_floor(0.5)).with(0.0, 1.5, false);
    song.add(60.0 / 132.0, 8.13, 16.0, four_on_the_floor(0.5));
    song.until = 16.0;
    song
}

#[test]
fn a_new_tempo_is_kept_soon() {
    let song = new_tempo();
    let found = beats(16.0, song.sound());
    let later: Vec<f32> = song.beats.iter().copied().filter(|&at| at > 8.1).collect();
    let k = kept(&found, &later, 4);
    println!("120 then 132 BPM: {}/{} told after the change, median {:.1} ms, worst {:.1} ms, extra {}", k.told, k.beats, k.median_ms, k.worst_ms, k.extra);
    assert!(k.told == k.beats && k.worst_ms.abs() <= 25.0 && k.extra <= 1, "{found:?}");
}

#[test]
fn no_beats_once_the_song_stops() {
    // It all stops, or only the drums do and the pad goes on (a breakdown).
    for (stop, until) in [(6.2, 6.2), (6.0, 12.0)] {
        let song = Song::new(124.0, 0.5, stop, four_on_the_floor(0.4)).with(0.3, 1.5, false);
        let song = Song { until, ..song };
        let found = beats(12.0, song.sound());
        let last = *song.beats.last().unwrap();
        let late: Vec<_> = found.iter().filter(|&&(at, _)| at > last + 0.07).collect();
        println!("stopping at {stop} (last beat {last:.2}): told after it {late:?}");
        assert!(late.iter().all(|&&(at, _)| at < last + 60.0 / 124.0 + 0.02), "{late:?}");
        assert!(late.len() <= 1, "{late:?}");
    }
}

#[test]
fn hi_hats_alone_keep_no_beat() {
    for every in [0.25, 0.125] {
        let song = Song::new(60.0 / every, 0.0, 10.0, |_| vec![(0.0, Drum::Hat, 0.3)]);
        let found = beats(10.0, song.sound());
        println!("hats every {every}: {:?}", strengths(&found));
        assert!(found.iter().all(|&(_, strength)| strength <= 0.25), "every {every}: {:?}", strengths(&found));
    }
}

/// What the bands heard around each beat of a song: `cargo test -- --ignored --nocapture heard_around`.
#[test]
#[ignore]
fn heard_around_each_beat() {
    let only = std::env::var("SONG").unwrap_or_default();
    for (name, song, _) in songs().into_iter().filter(|(name, _, _)| name.contains(&only)) {
        let mut pulse = Pulse::new();
        let found = listen(&mut pulse, 16.0, 1.0, song.sound());
        println!("{name}");
        for &beat in &song.beats {
            let near: Vec<_> = pulse.trace.iter().filter(|&&(at, _, _)| at as f32 >= beat - 0.01 && (at as f32) < beat + 0.06).collect();
            let strongest = near.iter().fold((0.0f32, 0.0f32), |(s, c), &&(_, strength, clarity)| (s.max(strength), c.max(clarity)));
            let told: Vec<String> = found.iter().filter(|&&(at, _)| (at - beat).abs() < 0.07).map(|&(at, strength)| format!("{:+.0}ms {strength:.2}", (at - beat) * 1000.0)).collect();
            println!("  {beat:6.3}  strength {:.2} clarity {:.2}  told {told:?}", strongest.0, strongest.1);
        }
    }
}

/// The hits the clock was given in a song, against its beats: `SONG=... cargo test -- --ignored
/// --nocapture hits_given`.
#[test]
#[ignore]
fn hits_given_to_the_clock() {
    let only = std::env::var("SONG").unwrap_or_default();
    let mut all = songs();
    all.push(("new tempo".into(), new_tempo(), 0));
    for (name, song, _) in all.into_iter().filter(|(name, _, _)| name.contains(&only)) {
        let mut pulse = Pulse::new();
        let found = listen(&mut pulse, 16.0, 1.0, song.sound());
        println!("{name}");
        for &(at, late, strength, clarity, fired) in &pulse.hit_trace {
            let beat = song.beats.iter().copied().min_by(|a, b| (at as f32 - a).abs().total_cmp(&(at as f32 - b).abs())).unwrap_or(0.0);
            println!("  {at:6.3} ({:+4.0}ms from {beat:.3}, start {:+4.0}ms) late {:.0}ms strength {strength:.2} clarity {clarity:.2} {}", (at as f32 - beat) * 1000.0, (at as f32 - late as f32 - beat) * 1000.0, late * 1000.0, if fired { "strong" } else { "" });
        }
        for &(at, strength) in &found {
            println!("  told {at:6.3} {strength:.2}");
        }
    }
}

#[test]
fn a_pause_tells_nothing_and_the_beat_comes_back() {
    // Paused for a second and a half, then on again, not where the old beats would have been.
    let mut song = Song::new(124.0, 0.5, 6.0, four_on_the_floor(0.5)).with(0.3, 1.5, false);
    song.add(60.0 / 124.0, 7.73, 14.0, four_on_the_floor(0.5));
    let mut sound = song.sound();
    let found = beats(14.0, |t| if (6.0..7.5).contains(&t) { 0.0 } else { sound(t) });
    let quiet: Vec<_> = found.iter().filter(|&&(at, _)| (6.07..7.72).contains(&at)).collect();
    let after: Vec<f32> = song.beats.iter().copied().filter(|&at| at > 7.7).collect();
    let k = kept(&found, &after, 3);
    println!("paused: told {quiet:?} while paused, then {}/{}, median {:.1} ms, worst {:.1} ms, extra {}", k.told, k.beats, k.median_ms, k.worst_ms, k.extra);
    assert!(quiet.is_empty() && k.told == k.beats && k.worst_ms.abs() <= 25.0 && k.extra == 0, "{found:?}");
}

/// What keeping the beat costs, with and without the clock:
/// `cargo test --release -- --ignored --nocapture what_it_costs`.
#[test]
#[ignore]
fn what_it_costs() {
    let song = Song::new(128.0, 0.5, 60.0, four_on_the_floor(0.5)).with(0.3, 2.0, false);
    let mut sound = song.sound();
    let samples: Vec<f32> = (0..60 * RATE as usize).map(|i| sound(i as f32 / RATE as f32)).collect();
    for hits_only in [true, false] {
        let mut pulse = Pulse { hits_only, ..Pulse::new() };
        let started = std::time::Instant::now();
        for chunk in samples.chunks(480) {
            std::hint::black_box(pulse.feed(chunk, RATE, 1.0));
        }
        let took = started.elapsed();
        println!("{}: {:.1} ms for 60 s of sound, {:.3}% of one core", if hits_only { "hits only " } else { "with clock" }, took.as_secs_f64() * 1000.0, took.as_secs_f64() / 60.0 * 100.0);
    }
}
