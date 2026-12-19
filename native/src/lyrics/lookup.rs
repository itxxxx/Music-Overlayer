//! Finds a song's lyrics. LRCLIB (https://lrclib.net), a free, open database, comes first; when
//! it has nothing for the song, or only plain text, Unison (community-synced lyrics,
//! https://unison.betterlyrics.org) and then LiriQo (many sources) are asked too. Synced lyrics
//! (a time per line) are preferred; plain text is the fallback.

use super::cache::Lru;
use super::format::{ProviderLyrics, ProviderQuery, parse_lrc, plain_lines};
use super::http::{self, Gate};
use super::text::{
    Reading, clean_artist, clean_title, core_title, is_speed_edit, js_len, names_match, normalize_for_match, plain_letters,
    split_title,
};
use super::{deezer, liriqo, unison};
use crate::model::{LyricsQuery, LyricsResult, LyricsStatus};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

const API: &str = "https://lrclib.net/api";
const TIMEOUT_MS: u64 = 8000;
/// At most one request this often, however fast tracks change.
static GATE: Gate = Gate::new(600);
const CACHE_SIZE: usize = 120;
/// LRCLIB's own matching allows a couple of seconds; a search result may be a bit further off.
const DURATION_SLACK_S: f64 = 4.0;

/// Apple's public iTunes Search lists songs by popularity: when several artists have a song of
/// the same name, it says which one is most likely meant.
const ITUNES_URL: &str = "https://itunes.apple.com/search";
static ITUNES_GATE: Gate = Gate::new(2500);

const LRCLIB: &str = "LRCLIB";

static CACHE: LazyLock<Mutex<Lru<String, LyricsResult>>> = LazyLock::new(|| Mutex::new(Lru::new(CACHE_SIZE)));

/// One LRCLIB record, as far as the matching needs it.
#[derive(Clone, Debug, Default)]
struct Record {
    track: Option<String>,
    artist: Option<String>,
    duration: Option<f64>,
    instrumental: bool,
    plain: Option<String>,
    synced: Option<String>,
}

impl Record {
    fn from(value: &Value) -> Record {
        Record {
            track: http::text(value, "trackName").map(str::to_string),
            artist: http::text(value, "artistName").map(str::to_string),
            duration: http::number(value, "duration"),
            instrumental: http::flag(value, "instrumental"),
            plain: http::text(value, "plainLyrics").map(str::to_string),
            synced: http::text(value, "syncedLyrics").map(str::to_string),
        }
    }

    fn track(&self) -> &str {
        self.track.as_deref().unwrap_or("")
    }

    fn artist(&self) -> &str {
        self.artist.as_deref().unwrap_or("")
    }

    fn has_synced(&self) -> bool {
        self.synced.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    fn has_lyrics(&self) -> bool {
        self.has_synced() || self.plain.as_deref().is_some_and(|s| !s.trim().is_empty())
    }
}

fn records(value: Option<Value>) -> Option<Vec<Record>> {
    match value {
        Some(Value::Array(items)) => Some(items.iter().map(Record::from).collect()),
        _ => None,
    }
}

pub fn none() -> LyricsResult {
    LyricsResult {
        status: LyricsStatus::None,
        synced: false,
        lines: Vec::new(),
        guess: None,
        song_title: String::new(),
        song_artist: String::new(),
        song_duration_s: None,
        speed_edit: false,
        source: String::new(),
        bpm: None,
    }
}

pub fn error() -> LyricsResult {
    LyricsResult { status: LyricsStatus::Error, ..none() }
}

fn found(status: LyricsStatus, synced: bool, lines: Vec<crate::model::LyricLine>, title: &str, artist: &str, duration_s: Option<f64>, source: &str) -> LyricsResult {
    LyricsResult {
        status,
        synced,
        lines,
        guess: None,
        song_title: title.to_string(),
        song_artist: artist.to_string(),
        song_duration_s: duration_s,
        speed_edit: false,
        source: source.to_string(),
        bpm: None,
    }
}

/// What a record holds: synced lines if any, else plain ones.
fn result_of(record: &Record) -> LyricsResult {
    let duration = record.duration.filter(|&d| d > 0.0);
    let (title, artist) = (record.track(), record.artist());
    if record.instrumental {
        return found(LyricsStatus::Instrumental, false, Vec::new(), title, artist, duration, LRCLIB);
    }
    if let Some(lrc) = record.synced.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_lrc(lrc);
        if lines.iter().any(|line| !line.text.is_empty()) {
            return found(LyricsStatus::Found, true, lines, title, artist, duration, LRCLIB);
        }
    }
    if let Some(plain) = record.plain.as_deref().filter(|s| !s.trim().is_empty()) {
        return found(LyricsStatus::Found, false, plain_lines(plain), title, artist, duration, LRCLIB);
    }
    none()
}

/// Another source's lyrics as a result.
fn provider_result(lyrics: ProviderLyrics, wanted: &ProviderQuery) -> LyricsResult {
    let title = if lyrics.title.is_empty() { &wanted.title } else { &lyrics.title };
    let artist = if lyrics.artist.is_empty() { &wanted.artist } else { &lyrics.artist };
    let duration = lyrics.duration_s.filter(|&d| d > 0.0);
    if lyrics.instrumental {
        return found(LyricsStatus::Instrumental, false, Vec::new(), title, artist, duration, &lyrics.credit);
    }
    if !lyrics.lines.iter().any(|line| !line.text.is_empty()) {
        return none();
    }
    found(LyricsStatus::Found, lyrics.synced, lyrics.lines.clone(), title, artist, duration, &lyrics.credit)
}

fn guessed(mut result: LyricsResult, song: &str, singer: &str) -> LyricsResult {
    result.guess = Some((song.to_string(), singer.to_string()));
    result
}

/// The lyrics for a song, looked up (or remembered). Never fails: an unreachable source gives
/// an Error result, which isn't remembered.
pub fn find(query: &LyricsQuery, client_id: &str) -> LyricsResult {
    let title = plain_letters(&query.title).trim().to_string();
    let artist = plain_letters(&query.artist).trim().to_string();
    if title.is_empty() {
        return none();
    }
    let key = format!("{}|{}", normalize_for_match(&artist), normalize_for_match(&title));
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let wanted = Wanted {
        title: title.clone(),
        artist,
        album: plain_letters(&query.album).trim().to_string(),
        duration_ms: f64::from(query.duration_s) * 1000.0,
    };
    let mut run = Run { client_id, fallback: None, failed: false };
    let result = match run.look_up(&wanted) {
        Ok(result) => with_length(result, &title),
        Err(_) => error(),
    };
    // A failed request is worth trying again next time the song plays.
    if result.status != LyricsStatus::Error {
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(key, result.clone());
    }
    result
}

/// For synced lyrics: marks titles that say they're a speed edit, and asks Deezer for the
/// original song's tempo, and its length when the lyrics didn't say how long their song is (the
/// overlay compares the tempo with the music's beat, and the lengths with the track's, to tell
/// how much faster or slower an edit plays).
fn with_length(result: LyricsResult, title: &str) -> LyricsResult {
    if !result.synced {
        return result;
    }
    let mut edited = LyricsResult { speed_edit: is_speed_edit(title), ..result };
    if edited.song_title.is_empty() && edited.song_artist.is_empty() {
        let (song, singer) = edited.guess.clone().unwrap_or_else(|| (clean_title(title), String::new()));
        edited.song_title = song;
        edited.song_artist = singer;
    }
    if edited.song_title.is_empty() || edited.song_artist.is_empty() {
        return edited;
    }
    // Unreachable or unknown: the lyrics are still good, only without a tempo (or a length).
    if let Ok(Some(tempo)) = deezer::song_tempo(&edited.song_title, &edited.song_artist, edited.song_duration_s) {
        edited.bpm = tempo.bpm.map(|bpm| version_bpm(bpm, tempo.duration_s, edited.song_duration_s));
        if edited.song_duration_s.is_none() {
            edited.song_duration_s = tempo.duration_s;
        }
    }
    edited
}

/// The tempo of the version the lyrics are for, from the original's: the lyrics may be for
/// another release of the song (one already slowed, say), whose length gives away how much
/// slower or faster it is. The same version (or no length to compare) keeps Deezer's figure.
/// The beat measured from what's playing is then compared with the lyrics' own version.
pub fn version_bpm(original_bpm: f64, original_s: Option<f64>, lyrics_s: Option<f64>) -> f64 {
    match (original_s, lyrics_s) {
        (Some(original), Some(lyrics)) if original > 0.0 && lyrics > 0.0 && (0.6..=1.6).contains(&(original / lyrics)) => original_bpm * original / lyrics,
        _ => original_bpm,
    }
}

struct Wanted {
    title: String,
    artist: String,
    album: String,
    duration_ms: f64,
}

/// One lookup's state: plain lyrics (or a guess) found on the way, and whether a source failed.
struct Run<'a> {
    client_id: &'a str,
    /// Used if no source has synced ones.
    fallback: Option<LyricsResult>,
    /// A source that couldn't be reached: "error" (asked again later) rather than "none".
    failed: bool,
}

impl Run<'_> {
    /// Synced or instrumental: the answer. Plain: kept as the fallback, and the lookup goes on.
    fn keep(&mut self, result: LyricsResult) -> Option<LyricsResult> {
        if result.status == LyricsStatus::None {
            return None;
        }
        if result.synced || result.status == LyricsStatus::Instrumental {
            return Some(result);
        }
        if self.fallback.is_none() {
            self.fallback = Some(result);
        }
        None
    }

    fn lrclib(&mut self, path: &str, params: &[(&str, &str)]) -> Option<Value> {
        match request(path, params) {
            Ok(value) => value,
            Err(_) => {
                self.failed = true;
                None
            }
        }
    }

    fn search(&mut self, attempt: &Reading, seconds: f64) -> Vec<Record> {
        if attempt.title.is_empty() {
            return Vec::new();
        }
        let params: Vec<(&str, &str)> = if attempt.artist.is_empty() {
            vec![("q", &attempt.title)]
        } else {
            vec![("track_name", &attempt.title), ("artist_name", &attempt.artist)]
        };
        records(self.lrclib("search", &params)).map_or_else(Vec::new, |list| matching(&list, attempt, seconds))
    }

    fn look_up(&mut self, query: &Wanted) -> Result<LyricsResult, String> {
        let length = if query.duration_ms > 0.0 { (query.duration_ms / 1000.0).round() } else { 0.0 };
        // A sped up or slowed edit is longer or shorter than the song: its length can't pick it.
        let speed_edit = is_speed_edit(&query.title);
        let seconds = if speed_edit { 0.0 } else { length };
        let artist = clean_artist(&query.artist);

        // 1. The exact track: LRCLIB matches the name, artist, album and length (within 2 s).
        if !artist.is_empty() && !speed_edit {
            let duration = seconds.to_string();
            let mut params = vec![("track_name", query.title.as_str()), ("artist_name", artist.as_str())];
            if !query.album.is_empty() {
                params.push(("album_name", &query.album));
            }
            if seconds > 0.0 {
                params.push(("duration", &duration));
            }
            if let Some(record) = self.lrclib("get", &params).filter(Value::is_object)
                && let Some(found) = self.keep(result_of(&Record::from(&record)))
            {
                return Ok(found);
            }
        }

        // 2. A search by cleaned-up name and artist, then (browser tabs) by "Artist - Song" and
        // "Song - Artist". Of those two, the reading LRCLIB has more records for is the right
        // one: a record with the names swapped exists for some songs, but only one.
        let mut attempts: Vec<Reading> = Vec::new();
        let title = clean_title(&query.title);
        if !artist.is_empty() {
            let attempt = Reading { title: title.clone(), artist: artist.clone() };
            let list = self.search(&attempt, seconds);
            attempts.push(attempt);
            if let Some(best) = best(&list, seconds)
                && let Some(found) = self.keep(result_of(best))
            {
                return Ok(found);
            }
        }
        let readings = split_title(&query.title);
        if !readings.is_empty() {
            let found: Vec<Vec<Record>> = readings.iter().map(|reading| self.search(reading, seconds)).collect();
            let order = if found[1].len() > found[0].len() { [1, 0] } else { [0, 1] };
            for index in order {
                attempts.push(readings[index].clone());
                if let Some(best) = best(&found[index], seconds)
                    && let Some(kept) = self.keep(result_of(best))
                {
                    return Ok(kept);
                }
            }
        }

        // 3. The same song and artist on Unison, then LiriQo. Not with the uploader as the artist
        // of an edit ("song name sped up" by "an uploader"): a source that has the words echoes
        // the names it was asked for, so the song would never be known (step 4 finds it by name).
        for attempt in &attempts {
            if speed_edit && attempt.artist == artist && attempt.title == title {
                continue;
            }
            let wanted =
                ProviderQuery { title: attempt.title.clone(), artist: attempt.artist.clone(), album: query.album.clone(), seconds };
            if let Some(found) = self.ask_others(&wanted)
                && let Some(kept) = self.keep(found)
            {
                return Ok(kept);
            }
        }
        if let Some(fallback) = self.fallback.take() {
            return Ok(fallback);
        }

        // 4. By the name alone: SoundCloud and re-uploads give the uploader as the artist (their
        // channel name), not the singer. Taken only when it can't be another song of the same
        // name. The name as written, then without what's in brackets ("song name (a subtitle)"),
        // then each side of "A - B" (one is the song, the other its singer).
        // (Compared as written: normalizing would drop the brackets and make two of them one.)
        let mut names: Vec<String> = Vec::new();
        for name in [title.clone(), core_title(&title)].into_iter().chain(readings.iter().map(|r| r.title.clone())) {
            if js_len(&normalize_for_match(&name)) >= 3 && !names.iter().any(|other| other.to_lowercase() == name.to_lowercase()) {
                names.push(name);
            }
        }
        let context = format!("{} {}", query.title, query.artist);
        let mut likely: Option<(String, String)> = None;
        for name in &names {
            let list = records(self.lrclib("search", &[("q", name)])).unwrap_or_default();
            if let Some(best) = pick_by_name(&list, name, &context, seconds)
                && let Some(found) = self.keep(result_of(best))
            {
                return Ok(found);
            }

            // 5. Still not sure which song it is: the closest match, marked as a guess.
            let (record, top_artist) = closest(&list, name, seconds);
            if let Some(record) = &record {
                let song = record.track.as_deref().unwrap_or(name);
                let result = guessed(result_of(record), song, record.artist());
                if result.synced {
                    return Ok(result);
                }
                if result.status != LyricsStatus::None && self.fallback.is_none() {
                    self.fallback = Some(result);
                }
            }
            let singer = record.as_ref().and_then(|r| r.artist.clone()).or(top_artist);
            if let Some(singer) = singer.filter(|s| !s.is_empty())
                && likely.is_none()
            {
                let song = record.as_ref().and_then(|r| r.track.clone()).unwrap_or_else(|| name.clone());
                likely = Some((song, singer));
            }
        }
        // LRCLIB has no synced lyrics for any of them: the other sources, for the likeliest song.
        if let Some((song, singer)) = likely {
            let wanted = ProviderQuery { title: song.clone(), artist: singer.clone(), album: String::new(), seconds };
            if let Some(found) = self.ask_others(&wanted) {
                if found.synced {
                    return Ok(guessed(found, &song, &singer));
                }
                if found.status != LyricsStatus::None && self.fallback.is_none() {
                    self.fallback = Some(guessed(found, &song, &singer));
                }
            }
        }
        if let Some(fallback) = self.fallback.take() {
            return Ok(fallback);
        }
        if self.failed {
            return Err("couldn't reach every lyrics source".to_string());
        }
        Ok(none())
    }

    /// Unison, then LiriQo, for a song and artist: the first synced lyrics, else the first plain
    /// ones, else None. Only lyrics for that song and artist (and length, when known) count.
    fn ask_others(&mut self, query: &ProviderQuery) -> Option<LyricsResult> {
        if query.title.is_empty() || query.artist.is_empty() {
            return None;
        }
        let mut plain: Option<LyricsResult> = None;
        for source in 0..2 {
            let answer = if source == 0 { unison::find(query) } else { liriqo::find(query, self.client_id) };
            let lyrics = match answer {
                Ok(Some(lyrics)) => lyrics,
                Ok(None) => continue,
                Err(_) => {
                    self.failed = true;
                    continue;
                }
            };
            // A source may answer with its nearest song: only this one counts.
            if !lyrics.title.is_empty() && !names_match(&lyrics.title, &query.title) {
                continue;
            }
            if !lyrics.artist.is_empty() && !names_match(&lyrics.artist, &query.artist) {
                continue;
            }
            if query.seconds > 0.0
                && let Some(duration) = lyrics.duration_s.filter(|&d| d != 0.0)
                && (duration - query.seconds).abs() > DURATION_SLACK_S
            {
                continue;
            }
            let result = provider_result(lyrics, query);
            if result.synced || result.status == LyricsStatus::Instrumental {
                return Some(result);
            }
            if result.status != LyricsStatus::None && plain.is_none() {
                plain = Some(result);
            }
        }
        plain
    }
}

/// None on "not found" (404) or a request LRCLIB won't take (400: an odd name, nothing to find
/// that way); Err on anything else that went wrong.
fn request(path: &str, params: &[(&str, &str)]) -> Result<Option<Value>, String> {
    GATE.wait();
    let answer = http::get(&format!("{API}/{path}"), params, &[], TIMEOUT_MS)?;
    if answer.status == 404 || answer.status == 400 {
        return Ok(None);
    }
    if !answer.ok() {
        return Err(format!("LRCLIB answered {}", answer.status));
    }
    Ok(answer.body)
}

/// Songs of that name on iTunes, most popular first: (name, artist).
fn itunes_songs(title: &str) -> Result<Vec<(String, String)>, String> {
    ITUNES_GATE.wait();
    let term: String = title.chars().take(150).collect();
    let params = [("term", term.as_str()), ("media", "music"), ("entity", "song"), ("limit", "10")];
    let answer = http::get(ITUNES_URL, &params, &[], TIMEOUT_MS)?;
    if !answer.ok() {
        return Ok(Vec::new());
    }
    let results = answer.body.as_ref().and_then(|b| b.get("results")).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(results
        .iter()
        .map(|song| {
            (http::text(song, "trackName").unwrap_or("").to_string(), http::text(song, "artistName").unwrap_or("").to_string())
        })
        .collect())
}

/// The likeliest record for a song name several artists share: higher on iTunes (popularity),
/// more often on LRCLIB, the same length (not an edit), synced, the exact name. If LRCLIB's
/// search had none of these, iTunes' most popular song of that name is asked for directly.
/// Also gives that most popular song's artist, for when no record has lyrics.
fn closest(records: &[Record], title: &str, seconds: f64) -> (Option<Record>, Option<String>) {
    let songs = itunes_songs(title).unwrap_or_default();
    let name = normalize_for_match(title);
    let same_song = |record: &Record| names_match(record.track(), title) && record.has_lyrics();
    let mut candidates: Vec<Record> = records.iter().filter(|r| same_song(r)).cloned().collect();
    let popular: Vec<&(String, String)> =
        songs.iter().filter(|(track, artist)| names_match(track, title) && !artist.is_empty()).collect();

    // The most popular song of that name isn't in the search: ask LRCLIB for it by its artist.
    let top = popular.first().map(|(_, artist)| artist.clone());
    if let Some(top) = &top
        && !candidates.iter().any(|record| names_match(record.artist(), top))
    {
        // LRCLIB unreachable: the other sources can still be asked for this artist's song.
        if let Ok(Some(list)) = request("search", &[("track_name", title), ("artist_name", top)])
            && let Some(list) = self::records(Some(list))
        {
            candidates.extend(list.into_iter().filter(|r| same_song(r)));
        }
    }
    if candidates.is_empty() {
        return (None, top);
    }

    let artist_of = |record: &Record| normalize_for_match(record.artist());
    let mut counts: HashMap<String, usize> = HashMap::new();
    for record in &candidates {
        *counts.entry(artist_of(record)).or_default() += 1;
    }
    let score = |record: &Record| -> f64 {
        let rank = popular.iter().position(|(_, artist)| names_match(artist, record.artist()));
        let mut total = rank.map_or(10.0, |r| r as f64);
        total -= 2.0 * counts.get(&artist_of(record)).copied().unwrap_or(0).min(3) as f64;
        if normalize_for_match(record.track()) != name {
            total += 3.0;
        }
        if !record.has_synced() {
            total += 2.0;
        }
        // The same length is the same version: another one (radio edit, longer intro) is out of sync.
        if seconds > 0.0
            && let Some(duration) = record.duration
        {
            let off = (duration - seconds).abs();
            total += if off <= 3.0 { -5.0 } else { (off / 4.0).min(8.0) };
        }
        total
    };
    let best = lowest(&candidates, score).cloned();
    let artist = best.as_ref().and_then(|b| b.artist.clone()).or(top);
    (best, artist)
}

/// The first of the lowest-scored, as a stable sort would put first.
fn lowest<T>(items: &[T], score: impl Fn(&T) -> f64) -> Option<&T> {
    let mut best: Option<(&T, f64)> = None;
    for item in items {
        let s = score(item);
        if best.is_none_or(|(_, b)| s < b) {
            best = Some((item, s));
        }
    }
    best.map(|(item, _)| item)
}

/// A record found by its name alone, or None when nothing says which song of that name it is:
/// the artist written in the title or uploader name, or (not an edit) a single artist with the
/// right length. One artist alone isn't enough: a search for a short word mostly finds artists
/// of that name. Those go to the closest match instead, marked as a guess.
fn pick_by_name<'a>(records: &'a [Record], title: &str, context: &str, seconds: f64) -> Option<&'a Record> {
    let name = normalize_for_match(title);
    let with_lyrics: Vec<&Record> = records.iter().filter(|r| r.instrumental || r.has_lyrics()).collect();
    let track_of = |record: &Record| normalize_for_match(record.track());
    let artist_of = |record: &Record| normalize_for_match(record.artist());
    let best = |list: &[&'a Record]| -> &'a Record { list.iter().find(|r| r.has_synced()).copied().unwrap_or(list[0]) };
    let single = |list: &[&Record]| list.iter().map(|r| artist_of(r)).collect::<HashSet<_>>().len() == 1;

    // Both the song and its singer written in the title or the uploader's name ("song name
    // singer name sped up").
    let words = format!(" {} ", normalize_for_match(context));
    let named: Vec<&Record> = with_lyrics
        .iter()
        .copied()
        .filter(|record| {
            let track = track_of(record);
            let artist = artist_of(record);
            if js_len(&track) < 3 || js_len(&artist) < 3 || !words.contains(&format!(" {track} ")) {
                return false;
            }
            words.replacen(&format!(" {track} "), " ", 1).contains(&format!(" {artist} "))
        })
        .collect();
    if !named.is_empty() && single(&named) {
        return Some(best(&named));
    }

    let usable: Vec<&Record> = with_lyrics.iter().copied().filter(|r| track_of(r) == name).collect();
    if usable.is_empty() {
        return None;
    }
    if seconds > 0.0 {
        let timed: Vec<&Record> =
            usable.iter().copied().filter(|r| r.duration.is_some_and(|d| (d - seconds).abs() <= 2.0)).collect();
        if !timed.is_empty() && single(&timed) {
            return Some(best(&timed));
        }
    }
    None
}

/// The records that really are this song (and length, when known), with lyrics.
fn matching(records: &[Record], wanted: &Reading, seconds: f64) -> Vec<Record> {
    records
        .iter()
        .filter(|record| {
            if !names_match(record.track(), &wanted.title) {
                return false;
            }
            if !wanted.artist.is_empty() && !names_match(record.artist(), &wanted.artist) {
                return false;
            }
            if seconds > 0.0 && record.duration.is_some_and(|d| (d - seconds).abs() > DURATION_SLACK_S) {
                return false;
            }
            record.instrumental || record.has_lyrics()
        })
        .cloned()
        .collect()
}

/// Of those, synced and closest in length first.
fn best(records: &[Record], seconds: f64) -> Option<&Record> {
    lowest(records, |record| {
        let synced = if record.has_synced() { 0.0 } else { 100.0 };
        let off = match record.duration {
            Some(d) if seconds > 0.0 => (d - seconds).abs(),
            _ => 0.0,
        };
        synced + off
    })
}
