//! Lyrics from LiriQo (https://github.com/AlFarrizi-Studio/LiriQo), a free hosted API that asks
//! several sources at once (Apple Music, KuGou, QQ Music, NetEase, LRCLIB...) and answers with all
//! it found. Its terms ask every request to name the app (User-Agent) and the installation
//! (X-Client-ID, not a secret), to keep the source's name with the lyrics, and to go easy: no
//! polling, back off on 429, cache what can be.

use super::cache::Lru;
use super::format::{MAX_LINES, ProviderLyrics, ProviderQuery, clip, parse_lrc, plain_lines, sort_lines, squash};
use super::http::{self, Gate};
use super::text::normalize_for_match;
use crate::model::LyricLine;
use regex::Regex;
use serde_json::Value;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const API: &str = "https://api.liriqo-alfarrizi.my.id/v1";
/// A song nobody asked for yet takes it a few seconds (3–6 s measured): it asks every source.
const TIMEOUT_MS: u64 = 10_000;
/// At most one request this often, however fast tracks change.
const MIN_GAP_MS: u64 = 1000;
static GATE: Gate = Gate::new(MIN_GAP_MS);
/// A 429 is waited out once if it asks for this long at most; otherwise the lookup fails.
const MAX_RETRY_AFTER_MS: f64 = 5000.0;
const CACHE_SIZE: usize = 100;

static CACHE: LazyLock<Mutex<Lru<String, Option<ProviderLyrics>>>> = LazyLock::new(|| Mutex::new(Lru::new(CACHE_SIZE)));

/// Source ids LiriQo sends -> the name to credit. Unknown ones fall back to `upstreamProvider`.
fn provider_name_of(id: &str) -> Option<&'static str> {
    Some(match id {
        "apple_music_liriqo" => "Apple Music",
        "unison_community" => "Unison",
        "netease" => "NetEase Cloud Music",
        "petitlyrics" => "PetitLyrics",
        "kugou_legato" => "KuGou",
        "kuwo" => "Kuwo",
        "migu" => "Migu Music",
        "qq_portato" => "QQ Music",
        "lrclib" => "LRCLIB",
        "ytm_line" => "YouTube Music",
        _ => return None,
    })
}

/// Credit lines some sources (KuGou, QQ Music, NetEase) put before the words: "Lyrics by: ...",
/// "作词 : ...". Not sung, so not shown.
static CREDIT_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:lyrics|lyricist|words|written|composed|composer|music|produced|producer|arranged|arranger|mixed|mastered|vocals?|作词|作詞|作曲|编曲|編曲|制作人|製作人|词|曲)(?:\s*by)?\s*[:：]").unwrap()
});

/// The track's synced lines: the main voice only (Apple's background vocals overlap it).
fn timed_lines(track: &Value) -> Vec<LyricLine> {
    if let Some(timed) = track.get("timed").and_then(Value::as_array).filter(|t| !t.is_empty()) {
        let mut lines: Vec<LyricLine> = Vec::new();
        for entry in timed {
            if !entry.is_object() || http::flag(entry, "isBackground") {
                continue;
            }
            let Some(start) = http::number(entry, "start") else { continue };
            let words = http::text(entry, "text").map(squash).unwrap_or_default();
            // Only the first lines can be credits: a line in the middle saying "Music:" is sung.
            if lines.iter().filter(|line| !line.text.is_empty()).count() < 4 && CREDIT_LINE.is_match(&words) {
                continue;
            }
            let text = if http::flag(entry, "isInstrumental") { String::new() } else { words };
            // An empty line is a pause (an instrumental break); two in a row say nothing more.
            if text.is_empty() && lines.last().is_none_or(|line| line.text.is_empty()) {
                continue;
            }
            lines.push(LyricLine { time_ms: start.round().max(0.0), text: clip(&text) });
        }
        sort_lines(&mut lines);
        lines.truncate(MAX_LINES);
        return lines;
    }
    match http::filled(track, "lrc") {
        Some(lrc) => parse_lrc(lrc),
        None => Vec::new(),
    }
}

fn plain_of(track: &Value) -> Vec<LyricLine> {
    let Some(plain) = http::filled(track, "plain") else { return Vec::new() };
    let lines = plain_lines(plain);
    // Same credit lines as in the synced ones, at the top.
    let skip = lines.iter().take_while(|line| line.text.is_empty() || CREDIT_LINE.is_match(&line.text)).count();
    lines.into_iter().skip(skip).collect()
}

fn provider_name(track: &Value) -> String {
    let id = http::text(track, "provider").unwrap_or("");
    provider_name_of(id)
        .or_else(|| http::text(track, "upstreamProvider"))
        .or_else(|| http::text(track, "lyricsSource"))
        .unwrap_or(if id.is_empty() { "LiriQo" } else { id })
        .to_string()
}

/// Synced before plain; among the synced, the one LiriQo ranks first (`primary`), then in order.
fn best(answer: &Value) -> Option<ProviderLyrics> {
    let tracks: Vec<&Value> = answer.get("tracks").and_then(Value::as_array)?.iter().filter(|t| t.is_object()).collect();
    let primary = answer.get("primary").and_then(|p| http::text(p, "provider"));
    let mut ordered = tracks;
    // (A stable sort: the others keep LiriQo's order.)
    ordered.sort_by_key(|track| if http::text(track, "provider") == primary { 0 } else { 1 });
    let metadata = answer.get("metadata").filter(|m| m.is_object());
    let result = |track: &Value, synced: bool, lines: Vec<LyricLine>| {
        let from_metadata = |key: &str| metadata.and_then(|m| http::text(m, key));
        ProviderLyrics {
            instrumental: false,
            synced,
            lines,
            title: http::text(track, "title").or_else(|| from_metadata("title")).unwrap_or("").to_string(),
            artist: http::text(track, "artist").or_else(|| from_metadata("artist")).unwrap_or("").to_string(),
            duration_s: http::number(track, "duration")
                .filter(|&d| d > 0.0)
                .or_else(|| metadata.and_then(|m| http::number(m, "duration")))
                .filter(|&d| d > 0.0),
            credit: format!("LiriQo · {}", provider_name(track)),
        }
    };
    for track in &ordered {
        if http::text(track, "syncLevel") == Some("plain") {
            continue;
        }
        let lines = timed_lines(track);
        if lines.iter().any(|line| !line.text.is_empty()) {
            return Some(result(track, true, lines));
        }
    }
    for track in &ordered {
        let lines = plain_of(track);
        if lines.iter().any(|line| !line.text.is_empty()) {
            return Some(result(track, false, lines));
        }
    }
    None
}

/// None when LiriQo has nothing for it; Err on network or server errors.
pub fn find(query: &ProviderQuery, client_id: &str) -> Result<Option<ProviderLyrics>, String> {
    let title = query.title.trim();
    let artist = query.artist.trim();
    if title.is_empty() {
        return Ok(None);
    }
    let key = format!("{}|{}|{}", normalize_for_match(title), normalize_for_match(artist), query.seconds);
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(hit.clone());
    }
    let duration = query.seconds.round().to_string();
    let mut params = vec![("title", title)];
    if !artist.is_empty() {
        params.push(("artist", artist));
    }
    if !query.album.is_empty() {
        params.push(("album", query.album.as_str()));
    }
    if query.seconds > 0.0 {
        params.push(("duration", &duration));
    }
    let result = request(&params, client_id, false)?.and_then(|answer| {
        let empty = answer.get("tracks").and_then(Value::as_array).is_none_or(|t| t.is_empty());
        if http::flag(&answer, "error") || empty { None } else { best(&answer) }
    });
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(key, result.clone());
    Ok(result)
}

/// None on "not found" (404); Err on anything else that went wrong. Waits out one short 429.
fn request(params: &[(&str, &str)], client_id: &str, retried: bool) -> Result<Option<Value>, String> {
    GATE.wait();
    let headers = [("X-Client-ID", client_id)];
    let answer = http::get(&format!("{API}/lyrics"), params, &headers, TIMEOUT_MS)?;
    if answer.status == 404 {
        return Ok(None);
    }
    if answer.status == 429 {
        let ms = answer.retry_after_s.filter(|&s| s > 0.0).map_or(MIN_GAP_MS as f64 * 2.0, |s| s * 1000.0);
        if retried || ms > MAX_RETRY_AFTER_MS {
            return Err("LiriQo is busy (429)".to_string());
        }
        std::thread::sleep(Duration::from_millis(ms as u64));
        return request(params, client_id, true);
    }
    if !answer.ok() {
        return Err(format!("LiriQo answered {}", answer.status));
    }
    Ok(answer.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_synced_main_voice_without_credits() {
        let answer = serde_json::json!({
            "primary": { "provider": "kugou_legato" },
            "metadata": { "title": "song name", "artist": "singer", "duration": 200 },
            "tracks": [
                { "provider": "lrclib", "syncLevel": "plain", "plain": "plain words" },
                { "provider": "kugou_legato", "timed": [
                    { "text": "Lyrics by: someone", "start": 0 },
                    { "text": "", "start": 500, "isInstrumental": true },
                    { "text": "first  line", "start": 1000.4 },
                    { "text": "echo", "start": 1100, "isBackground": true },
                    { "text": "", "start": 2000, "isInstrumental": true },
                    { "text": "", "start": 2500, "isInstrumental": true },
                    { "text": "second", "start": 3000 }
                ] }
            ]
        });
        let lyrics = best(&answer).unwrap();
        assert!(lyrics.synced);
        assert_eq!(lyrics.credit, "LiriQo · KuGou");
        assert_eq!(lyrics.duration_s, Some(200.0));
        let got: Vec<(f64, &str)> = lyrics.lines.iter().map(|l| (l.time_ms, l.text.as_str())).collect();
        assert_eq!(got, vec![(1000.0, "first line"), (2000.0, ""), (3000.0, "second")]);
    }

    #[test]
    fn plain_without_credit_lines() {
        let answer = serde_json::json!({ "tracks": [ { "provider": "netease", "plain": "作词 : someone\n\nwords" } ] });
        let lyrics = best(&answer).unwrap();
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.credit, "LiriQo · NetEase Cloud Music");
    }
}
