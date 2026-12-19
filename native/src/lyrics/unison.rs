//! Finds a song's lyrics on Unison (https://unison.boidu.dev/docs), the community-synced lyrics
//! database Better Lyrics reads from: no key, free for a project that isn't sold. Its terms ask
//! for a credit to Unison and to the person who submitted the lyrics: see the credit line.

use super::cache::Lru;
use super::format::{MAX_LINES, ProviderLyrics, ProviderQuery, clip, parse_lrc, plain_lines, sort_lines, squash};
use super::http::{self, Gate};
use super::text::normalize_for_match;
use crate::model::LyricLine;
use regex::Regex;
use serde_json::Value;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const API: &str = "https://unison.betterlyrics.org";
const TIMEOUT_MS: u64 = 8000;
/// Unison allows 600 requests a minute per IP: far fewer than this ever happen.
static GATE: Gate = Gate::new(300);
/// A lookup still being matched (503): asked again at most this many times, this long apart at most.
const PENDING_RETRIES: u32 = 2;
const PENDING_WAIT_MAX_MS: f64 = 3000.0;
const CACHE_SIZE: usize = 100;
/// An answer is used as it is for this long; after that, Unison is asked whether it changed (ETag).
const FRESH: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone)]
struct Entry {
    lyrics: Option<ProviderLyrics>,
    etag: Option<String>,
    at: Instant,
}

static CACHE: LazyLock<Mutex<Lru<String, Entry>>> = LazyLock::new(|| Mutex::new(Lru::new(CACHE_SIZE)));

/// "2:30.140", "1:02:30.5", "12.345s", "1234ms", "12.5": milliseconds, or None.
pub fn ttml_time(value: Option<&str>) -> Option<f64> {
    static MS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+(?:\.[0-9]+)?)ms$").unwrap());
    static S: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+(?:\.[0-9]+)?)s?$").unwrap());
    static CLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:([0-9]+):)?([0-9]{1,2}):([0-9]{1,2}(?:\.[0-9]+)?)$").unwrap());
    let text = value?.trim();
    if text.is_empty() {
        return None;
    }
    let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
    if let Some(m) = MS.captures(text) {
        return Some(num(&m[1]).round());
    }
    if let Some(m) = S.captures(text) {
        return Some((num(&m[1]) * 1000.0).round());
    }
    if let Some(m) = CLOCK.captures(text) {
        let hours = m.get(1).map_or(0.0, |h| num(h.as_str()));
        return Some((((hours * 60.0 + num(&m[2])) * 60.0 + num(&m[3])) * 1000.0).round());
    }
    None
}

fn decode_entities(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&(#x[0-9a-f]+|#[0-9]+|amp|lt|gt|quot|apos);").unwrap());
    ENTITY
        .replace_all(text, |caps: &regex::Captures| {
            let name = caps[1].to_lowercase();
            match name.as_str() {
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                _ => {
                    let code = match name.strip_prefix("#x") {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => name[1..].parse::<u32>().ok(),
                    };
                    code.filter(|&c| c > 0).and_then(char::from_u32).map_or_else(|| caps[0].to_string(), String::from)
                }
            }
        })
        .into_owned()
}

/// An attribute's value in a tag's attribute text, by its exact name.
fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    static ATTR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\s([A-Za-z_:][A-Za-z0-9_:.\-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
    ATTR.captures_iter(attributes)
        .find(|caps| caps[1].eq_ignore_ascii_case(name))
        .and_then(|caps| caps.get(2).or(caps.get(3)))
        .map(|m| m.as_str())
}

fn tidy(text: &str) -> String {
    squash(&decode_entities(text))
}

struct OpenLine {
    start: f64,
    main: String,
    background: String,
}

/// TTML (Apple Music's timed lyrics, as Unison stores them): each <p begin> is a line, its words
/// in <span>s. Background vocals (a span with ttm:role="x-bg") go in brackets after the line's
/// own words. A <div begin> moves the lines in it. A small walk over the tags, no XML parser.
pub fn parse_ttml(ttml: &str) -> Vec<LyricLine> {
    static TAGS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<(/?)([a-z][A-Za-z0-9_:.\-]*)([^>]*?)(/?)>|([^<]+)").unwrap());
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^.*:").unwrap());
    static OUTER_BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(|\)$").unwrap());
    static BACKGROUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)x-bg").unwrap());
    let mut lines = Vec::new();
    let mut div_offset = 0.0;
    let mut line: Option<OpenLine> = None;
    // One entry per open <span> inside a line: whether it's a background vocal.
    let mut spans: Vec<bool> = Vec::new();
    for caps in TAGS.captures_iter(ttml) {
        if let Some(text) = caps.get(5) {
            if let Some(open) = line.as_mut() {
                if spans.contains(&true) { open.background.push_str(text.as_str()) } else { open.main.push_str(text.as_str()) }
            }
            continue;
        }
        let closing = !caps[1].is_empty();
        let self_closing = !caps[4].is_empty();
        let attributes = &caps[3];
        let lower = caps[2].to_lowercase();
        let name = PREFIX.replace(&lower, "");
        match name.as_ref() {
            "div" => {
                div_offset = if closing { 0.0 } else { ttml_time(attribute(attributes, "begin")).unwrap_or(0.0) };
            }
            "p" => {
                if !closing && !self_closing {
                    line = ttml_time(attribute(attributes, "begin"))
                        .map(|start| OpenLine { start: start + div_offset, main: String::new(), background: String::new() });
                    spans.clear();
                } else if closing && let Some(open) = line.take() {
                    let main = tidy(&open.main);
                    let background = OUTER_BRACKETS.replace_all(&tidy(&open.background), "").into_owned();
                    let words = match (background.is_empty(), main.is_empty()) {
                        (true, _) => main,
                        (false, false) => format!("{main} ({background})"),
                        (false, true) => format!("({background})"),
                    };
                    lines.push(LyricLine { time_ms: open.start.max(0.0), text: clip(&words) });
                }
            }
            "span" if line.is_some() && !self_closing => {
                if closing {
                    spans.pop();
                } else {
                    let role = attribute(attributes, "ttm:role").or_else(|| attribute(attributes, "role")).unwrap_or("");
                    spans.push(BACKGROUND.is_match(role));
                }
            }
            "br" => {
                if let Some(open) = line.as_mut() {
                    if spans.contains(&true) { open.background.push(' ') } else { open.main.push(' ') }
                }
            }
            _ => {}
        }
    }
    sort_lines(&mut lines);
    lines.truncate(MAX_LINES);
    lines
}

/// The song's length from the TTML's <body dur>, in seconds.
fn ttml_duration(ttml: &str) -> Option<f64> {
    static BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<body\b[^>]*>").unwrap());
    let body = BODY.find(ttml)?;
    let ms = ttml_time(attribute(body.as_str(), "dur"))?;
    (ms > 0.0).then_some(ms / 1000.0)
}

fn lyrics_of(record: &Value) -> Option<ProviderLyrics> {
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
    let text = http::text(record, "lyrics").unwrap_or("");
    let format = http::text(record, "format").unwrap_or("").to_lowercase();
    let sync_type = http::text(record, "syncType").unwrap_or("").to_lowercase();
    let instrumental = record.get("instrumental") == Some(&Value::Bool(true)) || sync_type == "instrumental";
    let mut lines = Vec::new();
    let mut synced = false;
    if !instrumental {
        if format == "ttml" {
            lines = parse_ttml(text);
            synced = !lines.is_empty();
        } else if format == "lrc" {
            lines = parse_lrc(text);
            synced = !lines.is_empty();
        }
        if !synced {
            // Plain text, or a timed format that couldn't be read: the words without times.
            let plain = if format == "plain" || format.is_empty() {
                text.to_string()
            } else {
                tidy(&TAG.replace_all(&BR.replace_all(text, "\n"), ""))
            };
            lines = plain_lines(&plain);
        }
        if !lines.iter().any(|line| !line.text.is_empty()) {
            return None;
        }
    }

    let mut credit = "Unison".to_string();
    if let Some(name) = record.get("submitter").and_then(|s| http::filled(s, "displayName")) {
        credit = format!("Unison · submitted by {}", name.trim());
    }
    let duration_s = match http::number(record, "duration").filter(|&d| d > 0.0) {
        Some(d) => Some(d),
        None if format == "ttml" => ttml_duration(text),
        None => None,
    };
    Some(ProviderLyrics {
        instrumental,
        synced: !instrumental && synced,
        lines: if instrumental { Vec::new() } else { lines },
        title: http::text(record, "song").unwrap_or("").to_string(),
        artist: http::text(record, "artist").unwrap_or("").to_string(),
        duration_s,
        credit,
    })
}

/// None when Unison has nothing for it (404); Err on network or server errors.
pub fn find(query: &ProviderQuery) -> Result<Option<ProviderLyrics>, String> {
    let song = query.title.trim();
    let artist = query.artist.trim();
    if song.is_empty() || artist.is_empty() {
        return Ok(None);
    }
    let seconds = if query.seconds > 0.0 { query.seconds.round() } else { 0.0 };
    let key = format!("{}|{}|{}", normalize_for_match(song), normalize_for_match(artist), seconds);
    let hit = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
    if let Some(hit) = &hit
        && hit.at.elapsed() < FRESH
    {
        return Ok(hit.lyrics.clone());
    }
    let album = query.album.trim();
    let duration = seconds.to_string();
    let mut params = vec![("song", song), ("artist", artist)];
    if !album.is_empty() {
        params.push(("album", album));
    }
    if seconds > 0.0 {
        params.push(("duration", &duration));
    }
    let entry = look_up(&params, hit)?;
    let lyrics = entry.lyrics.clone();
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(key, entry);
    Ok(lyrics)
}

fn look_up(params: &[(&str, &str)], stale: Option<Entry>) -> Result<Entry, String> {
    let url = format!("{API}/lyrics");
    let mut attempt = 0;
    loop {
        GATE.wait();
        // Unison asks apps to check a copy they have instead of downloading it again.
        let etag = stale.as_ref().and_then(|s| s.etag.clone());
        let headers: Vec<(&str, &str)> = etag.as_deref().map(|tag| vec![("If-None-Match", tag)]).unwrap_or_default();
        let answer = http::get(&url, params, &headers, TIMEOUT_MS)?;
        if answer.status == 304
            && let Some(stale) = &stale
        {
            return Ok(Entry { at: Instant::now(), ..stale.clone() });
        }
        if answer.status == 404 {
            return Ok(Entry { lyrics: None, etag: None, at: Instant::now() });
        }
        if answer.status == 503 && attempt < PENDING_RETRIES {
            // Still matching the song (LOOKUP_PENDING): wait as it asks, a few seconds at most.
            let wait = answer.retry_after_s.filter(|&s| s > 0.0).map_or(1000.0, |s| (s * 1000.0).min(PENDING_WAIT_MAX_MS));
            std::thread::sleep(Duration::from_millis(wait as u64));
            attempt += 1;
            continue;
        }
        if !answer.ok() {
            return Err(format!("Unison answered {}", answer.status));
        }
        let body = answer.body.unwrap_or(Value::Null);
        let data = body.get("data").filter(|d| d.is_object());
        let Some(data) = data.filter(|_| http::flag(&body, "success")) else {
            return Ok(Entry { lyrics: None, etag: None, at: Instant::now() });
        };
        return Ok(Entry { lyrics: lyrics_of(data), etag: answer.etag, at: Instant::now() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttml_times() {
        assert_eq!(ttml_time(Some("2:30.140")), Some(150140.0));
        assert_eq!(ttml_time(Some("1:02:30.5")), Some(3750500.0));
        assert_eq!(ttml_time(Some("12.345s")), Some(12345.0));
        assert_eq!(ttml_time(Some("1234ms")), Some(1234.0));
        assert_eq!(ttml_time(Some("12.5")), Some(12500.0));
        assert_eq!(ttml_time(Some("soon")), None);
        assert_eq!(ttml_time(None), None);
    }

    #[test]
    fn ttml_lines_with_background_vocals() {
        let ttml = r#"<tt><body dur="3:00.000"><div begin="1s">
            <p begin="0:01.000"><span>Hello</span> <span>there &amp; you</span><span ttm:role="x-bg"><span>(echo)</span></span></p>
            <p begin="0.5"><span ttm:role="x-bg">only back</span></p>
            </div><p begin="10s">line<br/>break</p><p>no time</p></body></tt>"#;
        let lines = parse_ttml(ttml);
        let got: Vec<(f64, &str)> = lines.iter().map(|l| (l.time_ms, l.text.as_str())).collect();
        assert_eq!(got, vec![(1500.0, "(only back)"), (2000.0, "Hello there & you (echo)"), (10000.0, "line break")]);
        assert_eq!(ttml_duration(ttml), Some(180.0));
    }

    #[test]
    fn record_credit_and_plain_fallback() {
        let record = serde_json::json!({
            "song": "song name", "artist": "singer", "format": "lrc", "lyrics": "[00:01.00] words",
            "submitter": { "displayName": " someone ", "keyId": "k" }
        });
        let lyrics = lyrics_of(&record).unwrap();
        assert!(lyrics.synced);
        assert_eq!(lyrics.credit, "Unison · submitted by someone");
        let record = serde_json::json!({ "format": "plain", "lyrics": "a\nb" });
        let lyrics = lyrics_of(&record).unwrap();
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
        assert!(lyrics_of(&serde_json::json!({ "format": "plain", "lyrics": "" })).is_none());
        assert!(lyrics_of(&serde_json::json!({ "syncType": "INSTRUMENTAL" })).unwrap().instrumental);
    }
}
