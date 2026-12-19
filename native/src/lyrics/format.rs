//! What every lyrics source (LRCLIB, Unison, LiriQo) turns its answer into, and the helpers to
//! read the formats they send.

use crate::model::LyricLine;
use regex::Regex;
use std::sync::LazyLock;

pub const MAX_LINES: usize = 600;
pub const MAX_LINE_LENGTH: usize = 300;

/// A song to look up. `seconds`: its length, 0 when unknown or not to be used (an edit).
#[derive(Clone, Debug)]
pub struct ProviderQuery {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: f64,
}

/// One source's lyrics for a song.
#[derive(Clone, Debug)]
pub struct ProviderLyrics {
    pub instrumental: bool,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    /// The song the lyrics are for, as the source names it, and its length if known (seconds).
    pub title: String,
    pub artist: String,
    pub duration_s: Option<f64>,
    /// Who to credit, as shown after "Lyrics from ".
    pub credit: String,
}

pub fn clip(text: &str) -> String {
    if text.chars().count() > MAX_LINE_LENGTH {
        let mut short: String = text.chars().take(MAX_LINE_LENGTH - 1).collect();
        short.push('…');
        short
    } else {
        text.to_string()
    }
}

/// Splits on "\n" or "\r\n".
pub fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line))
}

static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[([0-9]{1,3}):([0-9]{1,2}(?:[.:][0-9]{1,3})?)\]").unwrap());
static OFFSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\[offset:\s*([+-]?[0-9]+)\s*\]").unwrap());
static WORD_TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[0-9]{1,3}:[0-9]{1,2}(?:[.:][0-9]{1,3})?>").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Whitespace runs to one space, trimmed.
pub fn squash(text: &str) -> String {
    SPACES.replace_all(text, " ").trim().to_string()
}

/// LRC: "[mm:ss.xx] words", sometimes several times on one line ("[00:12.00][01:30.00] chorus"),
/// an "[offset:+250]" tag, and word timings ("<00:12.50>") that only karaoke players use.
pub fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    let mut offset = 0.0;
    for raw in split_lines(lrc) {
        if let Some(tag) = OFFSET.captures(raw.trim()) {
            offset = tag[1].parse::<f64>().unwrap_or(0.0);
            continue;
        }
        // The times are the stamps one after the other at the start of the line.
        let mut times = Vec::new();
        let mut end = 0;
        while let Some(stamp) = STAMP.captures(&raw[end..]) {
            let minutes: f64 = stamp[1].parse().unwrap_or(0.0);
            let seconds: f64 = stamp[2].replace(':', ".").parse().unwrap_or(0.0);
            times.push(((minutes * 60.0 + seconds) * 1000.0).round());
            end += stamp.get(0).map_or(0, |m| m.end());
        }
        if times.is_empty() {
            continue;
        }
        let rest = squash(&WORD_TIME.replace_all(&raw[end..], ""));
        for time in times {
            lines.push(LyricLine { time_ms: time, text: clip(&rest) });
        }
    }
    // A positive offset means the lyrics come sooner.
    for line in &mut lines {
        line.time_ms = (line.time_ms - offset).max(0.0);
    }
    sort_lines(&mut lines);
    lines.truncate(MAX_LINES);
    lines
}

/// By time, keeping the order of lines with the same time.
pub fn sort_lines(lines: &mut [LyricLine]) {
    lines.sort_by(|a, b| a.time_ms.total_cmp(&b.time_ms));
}

pub fn plain_lines(text: &str) -> Vec<LyricLine> {
    split_lines(text).take(MAX_LINES).map(|line| LyricLine { time_ms: 0.0, text: clip(line.trim()) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(lines: &[LyricLine]) -> Vec<(f64, &str)> {
        lines.iter().map(|line| (line.time_ms, line.text.as_str())).collect()
    }

    #[test]
    fn synced_lrc() {
        let lrc = "[ar:someone]\r\n[00:12.00][01:30.50] chorus line\n[00:05.5]first  <00:05.80>word\n[00:20:25]colon\n[00:25.00]\nno stamp\n x [00:30.00] late";
        let lines = parse_lrc(lrc);
        assert_eq!(
            pairs(&lines),
            vec![(5500.0, "first word"), (12000.0, "chorus line"), (20250.0, "colon"), (25000.0, ""), (90500.0, "chorus line")]
        );
    }

    #[test]
    fn lrc_offset_moves_lines_sooner() {
        let lines = parse_lrc("[offset:+250]\n[00:01.00]a\n[00:00.10]b");
        assert_eq!(pairs(&lines), vec![(0.0, "b"), (750.0, "a")]);
        let lines = parse_lrc("[OFFSET: -500 ]\n[00:01.00]a");
        assert_eq!(pairs(&lines), vec![(1500.0, "a")]);
    }

    #[test]
    fn plain_text_and_clipping() {
        let lines = plain_lines("  one \r\n\ntwo");
        assert_eq!(pairs(&lines), vec![(0.0, "one"), (0.0, ""), (0.0, "two")]);
        let long = "a".repeat(400);
        let clipped = clip(&long);
        assert_eq!(clipped.chars().count(), MAX_LINE_LENGTH);
        assert!(clipped.ends_with('…'));
        let many = "x\n".repeat(700);
        assert_eq!(plain_lines(&many).len(), MAX_LINES);
    }
}
