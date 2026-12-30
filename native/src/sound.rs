//! Short sounds: a soft click when a button is pressed, a quiet one when something is picked, and
//! a ding when a new version is out. They're in the program, and Windows plays them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sound {
    Press,
    Select,
    Update,
}

static PRESS: &[u8] = include_bytes!("../assets/sounds/press.wav");
static SELECT: &[u8] = include_bytes!("../assets/sounds/select.wav");
static UPDATE: &[u8] = include_bytes!("../assets/sounds/update.wav");

/// The user's switch (off in the demo and the tests).
static ON: AtomicBool = AtomicBool::new(false);
/// Until when the ding plays: a click doesn't cut it short.
static DING_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

fn bytes(sound: Sound) -> &'static [u8] {
    match sound {
        Sound::Press => PRESS,
        Sound::Select => SELECT,
        Sound::Update => UPDATE,
    }
}

/// How long a WAV of 16-bit samples plays.
fn length(wav: &[u8]) -> Duration {
    let read = |at: usize| u32::from_le_bytes(wav.get(at..at + 4).and_then(|b| b.try_into().ok()).unwrap_or_default());
    let (channels, rate) = (u32::from(u16::from_le_bytes([wav[22], wav[23]])), read(24));
    Duration::from_secs_f64(wav.len().saturating_sub(44) as f64 / f64::from((rate * channels * 2).max(1)))
}

/// Plays it, unless sounds are off. Another sound that's playing stops, but the ding.
pub fn play(sound: Sound) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let now = Instant::now();
    let mut ding = DING_UNTIL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if sound != Sound::Update && ding.is_some_and(|until| now < until) {
        return;
    }
    let wav = bytes(sound);
    if sound == Sound::Update {
        *ding = Some(now + length(wav));
    }
    // SAFETY: the sound is in the program, so it outlives the playing; SND_MEMORY makes the
    // pointer that of the WAV's bytes rather than of a name.
    unsafe {
        let _ = PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sounds_are_short_quiet_wavs() {
        for (sound, longest, loudest) in [(Sound::Press, 0.3, 0.2), (Sound::Select, 0.8, 0.2), (Sound::Update, 2.0, 0.6)] {
            let wav = bytes(sound);
            assert!(&wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE" && &wav[36..40] == b"data", "{sound:?}");
            // Mono, 16-bit.
            assert_eq!((u16::from_le_bytes([wav[22], wav[23]]), u16::from_le_bytes([wav[34], wav[35]])), (1, 16), "{sound:?}");
            assert!(length(wav).as_secs_f64() < longest, "{sound:?} {:?}", length(wav));
            let peak = wav[44..].chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs()).max().unwrap_or(0);
            assert!(f32::from(peak) / 32768.0 <= loudest, "{sound:?} {peak}");
        }
        // The clicks are quieter than the ding.
        assert!(length(PRESS) < length(UPDATE));
    }

    #[test]
    fn nothing_plays_while_off() {
        set_on(false);
        play(Sound::Update);
        assert!(DING_UNTIL.lock().unwrap().is_none());
    }
}
