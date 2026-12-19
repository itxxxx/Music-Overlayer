//! Sound: what's playing measured for the bars and the beat (levels), the overlay's own audio
//! path for the music-only equalizer (pipeline), routing players to VB-CABLE and their volumes
//! (music_eq), and the device-wide equalizer through Equalizer APO (apo).

pub mod apo;
pub mod levels;
pub mod music_eq;
pub mod pipeline;
