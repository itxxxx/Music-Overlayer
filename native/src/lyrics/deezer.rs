//! A song's tempo (BPM) and length from Deezer's public API (no key). The overlay compares the
//! tempo with the music's own beat to tell how much faster or slower an edit plays than the
//! song, and uses the length for synced lyrics whose source didn't say how long the song is.

use super::cache::Lru;
use super::http::{self, Gate};
use super::text::{names_match, normalize_for_match};
use serde_json::Value;
use std::sync::{LazyLock, Mutex};

const API: &str = "https://api.deezer.com";
const TIMEOUT_MS: u64 = 6000;
/// Deezer allows 50 requests every 5 s; this stays far below.
static GATE: Gate = Gate::new(300);
const CACHE_SIZE: usize = 150;

static CACHE: LazyLock<Mutex<Lru<String, Option<SongTempo>>>> = LazyLock::new(|| Mutex::new(Lru::new(CACHE_SIZE)));

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SongTempo {
    /// None when Deezer doesn't know it (it says 0).
    pub bpm: Option<f64>,
    pub duration_s: Option<f64>,
}

/// The song's length (seconds), or None when Deezer has no such song. Err when unreachable.
#[cfg(test)]
pub fn song_length(title: &str, artist: &str) -> Result<Option<f64>, String> {
    Ok(song_tempo(title, artist, None)?.and_then(|t| t.duration_s))
}

/// A tempo Deezer gives that can be real: it says 0 when it doesn't know.
fn usable_bpm(bpm: Option<f64>) -> Option<f64> {
    bpm.filter(|&b| b > 30.0 && b < 300.0)
}

/// The song's tempo and length, or None when Deezer has no such song. Err when unreachable.
/// `duration_s`, the lyrics' length when known, picks among several releases of the song.
pub fn song_tempo(title: &str, artist: &str, duration_s: Option<f64>) -> Result<Option<SongTempo>, String> {
    let key = format!("{}|{}", normalize_for_match(artist), normalize_for_match(title));
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(*hit);
    }
    let q = format!("artist:\"{artist}\" track:\"{title}\"");
    let search = get("/search", &[("q", &q), ("limit", "10")])?;
    let mut found: Vec<&Value> = search
        .as_ref()
        .and_then(|s| s.get("data"))
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter(|track| {
                    let name = http::filled(track, "title_short").or_else(|| http::text(track, "title")).unwrap_or("");
                    let by = track.get("artist").and_then(|a| http::text(a, "name")).unwrap_or("");
                    names_match(name, title) && names_match(by, artist)
                })
                .collect()
        })
        .unwrap_or_default();
    // Several releases of the song: the one with the lyrics' length first, else Deezer's order.
    if let Some(wanted) = duration_s.filter(|&d| d > 0.0) {
        let off = |track: &Value| (http::number(track, "duration").unwrap_or(0.0) - wanted).abs();
        found.sort_by(|a, b| off(a).total_cmp(&off(b)));
    }
    let mut tempo: Option<SongTempo> = None;
    // The search leaves the tempo out: each candidate's own page has it (often 0 on some releases).
    for candidate in found.iter().take(3) {
        let Some(id) = candidate.get("id").and_then(Value::as_i64) else { continue };
        let track = get(&format!("/track/{id}"), &[])?;
        let bpm = usable_bpm(track.as_ref().and_then(|t| http::number(t, "bpm")));
        let length = track.as_ref().and_then(|t| http::number(t, "duration")).filter(|&d| d > 0.0);
        if tempo.is_none() || bpm.is_some() {
            tempo = Some(SongTempo { bpm, duration_s: length });
        }
        if bpm.is_some() {
            break;
        }
    }
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(key, tempo);
    Ok(tempo)
}

fn get(path: &str, params: &[(&str, &str)]) -> Result<Option<Value>, String> {
    GATE.wait();
    let answer = http::get(&format!("{API}{path}"), params, &[], TIMEOUT_MS)?;
    if !answer.ok() {
        return Err(format!("Deezer answered {}", answer.status));
    }
    let data = answer.body.unwrap_or(Value::Null);
    // Deezer answers errors (an unknown id, too many requests) with 200 and an "error" field.
    if http::flag(&data, "error") {
        return Ok(None);
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_tempos() {
        assert_eq!(usable_bpm(Some(0.0)), None);
        assert_eq!(usable_bpm(Some(30.0)), None);
        assert_eq!(usable_bpm(Some(128.0)), Some(128.0));
        assert_eq!(usable_bpm(Some(300.0)), None);
        assert_eq!(usable_bpm(None), None);
    }
}
