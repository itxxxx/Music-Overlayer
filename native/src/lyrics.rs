//! Lyrics: looked up in the background (LRCLIB, then Unison and LiriQo, see `lookup`), kept in
//! memory per song, and the timing helpers the UI needs to follow them.

mod cache;
mod deezer;
mod format;
pub mod http;
mod liriqo;
mod lookup;
mod text;
mod unison;

use crate::model::{LyricLine, LyricsQuery, LyricsResult, LyricsStatus};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub enum LyricsState {
    Loading,
    Ready(Arc<LyricsResult>),
}

/// Lookups running at once: one slow song (a closest-match search can take a while) doesn't
/// hold up the next. The sites' own spacing between requests is shared by both.
const WORKERS: usize = 2;
/// A moment's wait before asking: skipping through songs doesn't ask for every one of them.
const SETTLE: Duration = Duration::from_millis(350);
/// A queued song not asked for this long, while another one is, was skipped: it isn't looked up.
const SKIPPED: Duration = Duration::from_secs(3);
/// A lookup that failed (offline, say) is tried again after this long.
const RETRY: Duration = Duration::from_secs(60);
/// Answers kept per song, so going back to one doesn't ask again.
const KEPT: usize = 120;

enum Entry {
    Queued { first: Instant, last: Instant },
    Running,
    Done { result: Arc<LyricsResult>, at: Instant, used: u64 },
}

#[derive(Default)]
struct State {
    entries: HashMap<LyricsQuery, Entry>,
    queue: Vec<LyricsQuery>,
    tick: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    repaint: Box<dyn Fn() + Send + Sync>,
    client_id: String,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Lyrics {
    shared: Arc<Shared>,
}

impl Lyrics {
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> Lyrics {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            repaint: Box::new(repaint),
            client_id: client_id(),
        });
        for index in 0..WORKERS {
            let shared = Arc::clone(&shared);
            // If a thread can't be made the songs stay "Loading": nothing else to do about it.
            let _ = std::thread::Builder::new().name(format!("lyrics-{index}")).spawn(move || work(&shared));
        }
        Lyrics { shared }
    }

    /// The lyrics for this song: looked up in the background the first time it's asked.
    pub fn get(&self, query: &LyricsQuery) -> LyricsState {
        let now = Instant::now();
        let mut state = self.shared.lock();
        state.tick += 1;
        let tick = state.tick;
        match state.entries.get_mut(query) {
            Some(Entry::Done { result, at, used }) => {
                if result.status != LyricsStatus::Error || at.elapsed() < RETRY {
                    *used = tick;
                    return LyricsState::Ready(Arc::clone(result));
                }
            }
            Some(Entry::Queued { last, .. }) => {
                *last = now;
                return LyricsState::Loading;
            }
            Some(Entry::Running) => return LyricsState::Loading,
            None => {}
        }
        if query.title.trim().is_empty() {
            let result = Arc::new(lookup::none());
            state.entries.insert(query.clone(), Entry::Done { result: Arc::clone(&result), at: now, used: tick });
            return LyricsState::Ready(result);
        }
        state.entries.insert(query.clone(), Entry::Queued { first: now, last: now });
        state.queue.push(query.clone());
        drop(state);
        self.shared.wake.notify_all();
        LyricsState::Loading
    }
}

/// The next song to look up: the one asked for most recently, once it has settled.
fn next_job(shared: &Shared) -> LyricsQuery {
    let mut state = shared.lock();
    loop {
        let now = Instant::now();
        let last_of = |state: &State, query: &LyricsQuery| match state.entries.get(query) {
            Some(Entry::Queued { first, last }) => Some((*first, *last)),
            _ => None,
        };
        let newest = state.queue.iter().filter_map(|q| last_of(&state, q).map(|(_, last)| last)).max();
        // Songs skipped past: forgotten, so asking for one again later starts it anew.
        if let Some(newest) = newest {
            let skipped: Vec<LyricsQuery> = state
                .queue
                .iter()
                .filter(|q| last_of(&state, q).is_some_and(|(_, last)| last < newest && now.duration_since(last) > SKIPPED))
                .cloned()
                .collect();
            for query in &skipped {
                state.entries.remove(query);
            }
            state.queue.retain(|q| !skipped.contains(q));
        }
        let chosen = state
            .queue
            .iter()
            .enumerate()
            .filter_map(|(index, q)| last_of(&state, q).map(|times| (index, times)))
            .max_by_key(|(_, (_, last))| *last);
        let Some((index, (first, _))) = chosen else {
            state.queue.clear();
            state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let ready_at = first + SETTLE;
        if now < ready_at {
            state = shared.wake.wait_timeout(state, ready_at - now).unwrap_or_else(|e| e.into_inner()).0;
            continue;
        }
        let query = state.queue.remove(index);
        state.entries.insert(query.clone(), Entry::Running);
        return query;
    }
}

fn work(shared: &Shared) {
    loop {
        let query = next_job(shared);
        let result = Arc::new(lookup::find(&query, &shared.client_id));
        {
            let mut state = shared.lock();
            state.tick += 1;
            let used = state.tick;
            state.entries.insert(query, Entry::Done { result, at: Instant::now(), used });
            forget_oldest(&mut state);
        }
        (shared.repaint)();
    }
}

/// Keeps the answers of the songs most recently shown.
fn forget_oldest(state: &mut State) {
    let done = state.entries.values().filter(|e| matches!(e, Entry::Done { .. })).count();
    if done <= KEPT {
        return;
    }
    let mut ages: Vec<(u64, LyricsQuery)> = state
        .entries
        .iter()
        .filter_map(|(q, e)| match e {
            Entry::Done { used, .. } => Some((*used, q.clone())),
            _ => None,
        })
        .collect();
    ages.sort_by_key(|(used, _)| *used);
    for (_, query) in ages.into_iter().take(done - KEPT) {
        state.entries.remove(&query);
    }
}

/// This installation's stable random id, which LiriQo asks every request to send
/// (%APPDATA%\Music Overlayer Native\client-id). Made up again if it can't be kept.
fn client_id() -> String {
    let path = std::env::var_os("APPDATA").map(|dir| std::path::PathBuf::from(dir).join("Music Overlayer Native").join("client-id"));
    if let Some(saved) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
        let saved = saved.trim();
        if saved.len() == 36 && saved.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return saved.to_string();
        }
    }
    let id = random_uuid();
    if let Some(path) = path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, &id);
    }
    id
}

/// A version 4 UUID from the standard library's randomly seeded hasher (no secret: an id).
fn random_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = |salt: u64| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(salt);
        hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        hasher.finish()
    };
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&half(1).to_le_bytes());
    bytes[8..].copy_from_slice(&half(2).to_le_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// A speed that can be the same song played faster or slower (an edit), not another song.
fn plausible_speed(speed: f64) -> bool {
    speed.is_finite() && (0.6..=1.6).contains(&speed)
}

/// Lengths this close (2%) are the same version, played at its own speed.
const SAME_LENGTH: f64 = 0.02;

/// How fast the lyrics should run for what's playing (1.0 = as written): lyric time = track
/// position × speed. Only a title that says it's a speed edit ("sped up", "slowed") stretches
/// them, by the lyrics' song length over the track's. Another length with no such words is
/// another version (radio edit, longer intro), not a faster one: only the music's beat tells
/// those apart (see `lyrics_speed_with_beat`); without it they run as written.
// Kept for callers without a beat; the overlay itself now uses `lyrics_speed_with_beat`.
#[allow(dead_code)]
pub fn lyrics_speed(result: &LyricsResult, playing_duration_ms: f64) -> f64 {
    if !result.synced {
        return 1.0;
    }
    let lyrics_s = result.song_duration_s.filter(|&s| s > 0.0);
    let track_s = (playing_duration_ms > 0.0).then(|| playing_duration_ms / 1000.0);
    let by_length = match (lyrics_s, track_s) {
        (Some(lyrics), Some(track)) if plausible_speed(lyrics / track) => Some(lyrics / track),
        _ => None,
    };
    match by_length {
        Some(ratio) if (ratio - 1.0).abs() > SAME_LENGTH && result.speed_edit => ratio,
        _ => 1.0,
    }
}

/// Below this far from 1, a measured tempo is the song at its own speed (measuring isn't exact).
const SAME_SPEED: f64 = 0.03;
/// The tempo and the lengths agree when this close: the lengths are then the more exact figure.
const AGREE: f64 = 0.04;

/// The beat's speed against the lyrics' song: the measured beat over the song's tempo, taken at
/// half or double where that's the plausible one (a beat measured on every other beat, or on
/// the off-beats too). When both fit, the one nearest `hint` wins (the speed the lengths
/// suggest, else 1: the song at its own speed).
fn beat_speed(beat_bpm: f64, song_bpm: f64, hint: f64) -> Option<f64> {
    if !(beat_bpm > 0.0 && song_bpm > 0.0) || !beat_bpm.is_finite() {
        return None;
    }
    let ratio = beat_bpm / song_bpm;
    [0.25, 0.5, 1.0, 2.0, 4.0]
        .iter()
        .map(|factor| ratio * factor)
        .filter(|&speed| plausible_speed(speed))
        .min_by(|a, b| (a / hint).ln().abs().total_cmp(&(b / hint).ln().abs()))
}

/// How fast the lyrics should run for what's playing (1.0 = as written), with the beat measured
/// from the music (`beat_bpm`, see `Levels::beat`), and what decided it. In order of how much
/// each can be trusted:
/// - a title that says it's an edit ("sped up", "slowed"): the lyrics' length over the track's;
/// - another length with no such words: an edit only when the beat agrees, else another
///   version (radio edit, longer intro) that runs as written;
/// - the same length and no such words: the song at its own speed (a beat measured wrong, or a
///   tempo Deezer has wrong, can't stretch a normal song);
/// - otherwise (no usable length: a player that reports a wrong one, say) the beat against the
///   song's tempo, when it's clearly off 1.
pub fn lyrics_speed_with_beat(result: &LyricsResult, playing_duration_ms: f64, beat_bpm: Option<f64>) -> (f64, &'static str) {
    if !result.synced {
        return (1.0, "not synced");
    }
    let lyrics_s = result.song_duration_s.filter(|&s| s > 0.0);
    let track_s = (playing_duration_ms > 0.0).then(|| playing_duration_ms / 1000.0);
    let by_length = match (lyrics_s, track_s) {
        (Some(lyrics), Some(track)) if plausible_speed(lyrics / track) => Some(lyrics / track),
        _ => None,
    };
    // The lookup already turned Deezer's tempo into that of the lyrics' own version.
    let by_beat = match (beat_bpm, result.bpm) {
        (Some(beat), Some(song)) => beat_speed(beat, song, by_length.unwrap_or(1.0)),
        _ => None,
    };
    if let Some(length) = by_length.filter(|l| (l - 1.0).abs() > SAME_LENGTH) {
        if result.speed_edit {
            return (length, "edit by its title, by the lengths");
        }
        if by_beat.is_some_and(|beat| (length / beat - 1.0).abs() < AGREE) {
            return (length, "lengths differ and the beat agrees");
        }
        return (1.0, "lengths differ but nothing says it's an edit");
    }
    if by_length.is_some() && !result.speed_edit {
        return (1.0, "same length");
    }
    match by_beat {
        Some(beat) if (beat - 1.0).abs() >= SAME_SPEED => (beat, "by the beat"),
        Some(_) => (1.0, "the beat is the song's own"),
        None if result.bpm.is_none() => (1.0, "no tempo for this song"),
        None => (1.0, "beat not measured yet"),
    }
}

/// Show a line this much before its time: it takes a moment to fade in, and the player reports late.
const LEAD_MS: f64 = 220.0;

/// The line being sung at this position (ms), if any: the last one started by then. For synced
/// lyrics only. Give it the position already scaled to the lyrics' times (position × speed,
/// plus any sync nudge); the lead is added here.
pub fn current_line(lines: &[LyricLine], position_ms: f64) -> Option<usize> {
    let position = position_ms + LEAD_MS;
    // Lines are sorted by time: the first one after the position, minus one.
    let after = lines.partition_point(|line| line.time_ms <= position);
    after.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(duration_s: Option<f64>, speed_edit: bool) -> LyricsResult {
        LyricsResult { synced: true, song_duration_s: duration_s, speed_edit, status: LyricsStatus::Found, ..lookup::none() }
    }

    /// The Electron app's cases that don't need the beat, and those where the beat only decides
    /// when it was measured: without it the speed is as the "no beat" rules give.
    #[test]
    fn speed_by_length_and_title() {
        let cases: &[(&str, Option<f64>, bool, f64, f64)] = &[
            ("sped up edit, length right", Some(163.0), true, 140455.0, 1.16),
            ("player length far off", Some(191.0), true, 624000.0, 1.0),
            ("normal song", Some(234.0), false, 234000.0, 1.0),
            ("untitled sped-up upload, no beat to agree", Some(200.0), false, 160000.0, 1.0),
            ("radio edit, other length", Some(240.0), false, 200000.0, 1.0),
            ("slowed, length from Deezer", Some(265.0), true, 330000.0, 0.803),
            ("slowed lyrics record for a slowed track", Some(261.0), true, 250000.0, 1.044),
            ("edit at its own length", Some(200.0), true, 201000.0, 1.0),
            ("no length for the lyrics", None, true, 200000.0, 1.0),
            ("no length for the track", Some(200.0), true, 0.0, 1.0),
        ];
        for (name, duration, edit, track_ms, want) in cases {
            let speed = lyrics_speed(&result(*duration, *edit), *track_ms);
            assert!((speed - want).abs() < 0.01, "{name}: {speed} instead of {want}");
        }
        let plain = LyricsResult { synced: false, ..result(Some(163.0), true) };
        assert_eq!(lyrics_speed(&plain, 140455.0), 1.0);
    }

    /// The Electron app's speed cases (song names replaced): (name, lyrics' length, Deezer's
    /// tempo, Deezer's length, edit by its title, track length ms, the beat as a speed against
    /// the original or none, the speed expected).
    #[test]
    fn speed_with_the_beat() {
        type Case = (&'static str, Option<f64>, f64, f64, bool, f64, Option<f64>, f64);
        let cases: &[Case] = &[
            ("song A sped up, length right", Some(163.0), 106.0, 163.0, true, 140455.0, None, 1.16),
            ("same, beat measured wrong ~1", Some(163.0), 106.0, 163.0, true, 140455.0, Some(1.0), 1.16),
            ("song B, player length 624 s, beat 1.25", Some(191.0), 164.0, 190.0, true, 624000.0, Some(1.25), 1.256),
            ("song B, player length 624 s, no beat yet", Some(191.0), 164.0, 190.0, true, 624000.0, None, 1.0),
            ("normal song", Some(234.0), 96.0, 233.0, false, 234000.0, None, 1.0),
            ("normal song, beat misread 1.07", Some(234.0), 96.0, 233.0, false, 234000.0, Some(1.07), 1.0),
            ("untitled sped-up upload, beat agrees", Some(200.0), 120.0, 200.0, false, 160000.0, Some(1.24), 1.25),
            ("radio edit, other length, beat ~1", Some(240.0), 120.0, 240.0, false, 200000.0, Some(1.0), 1.0),
            ("slowed, lyrics have no length, Deezer does", None, 112.0, 265.0, true, 330000.0, None, 0.803),
            ("slowed lyrics record (261 s) for a 200 s original, track slowed 0.8", Some(261.0), 171.0, 200.0, true, 250000.0, Some(0.8), 1.044),
        ];
        for &(name, lyrics_s, bpm, deezer_s, edit, track_ms, tempo, want) in cases {
            // As the lookup fills them: Deezer's length when the lyrics have none, and the tempo
            // of the lyrics' own version.
            let result = LyricsResult {
                bpm: Some(lookup::version_bpm(bpm, Some(deezer_s), lyrics_s)),
                ..result(lyrics_s.or(Some(deezer_s)), edit)
            };
            let beat = tempo.map(|t| t * bpm);
            let (speed, why) = lyrics_speed_with_beat(&result, track_ms, beat);
            assert!((speed - want).abs() < 0.01, "{name}: {speed:.3} instead of {want} ({why})");
            // A beat heard at half or double the tempo decides the same.
            for factor in [0.5, 2.0] {
                let (other, why) = lyrics_speed_with_beat(&result, track_ms, beat.map(|b| b * factor));
                assert!((other - want).abs() < 0.01, "{name}, beat x{factor}: {other:.3} instead of {want} ({why})");
            }
        }
    }

    #[test]
    fn speed_by_the_beat_alone() {
        // No usable length (a player that reports none): the beat decides, near 1 is 1.
        let song = LyricsResult { bpm: Some(100.0), ..result(Some(200.0), false) };
        assert!((lyrics_speed_with_beat(&song, 0.0, Some(125.0)).0 - 1.25).abs() < 1e-9);
        assert_eq!(lyrics_speed_with_beat(&song, 0.0, Some(102.0)).0, 1.0);
        // Heard at double: 250 BPM is a 1.25x edit, not 2.5x.
        assert!((lyrics_speed_with_beat(&song, 0.0, Some(250.0)).0 - 1.25).abs() < 1e-9);
        // 0.75x and 1.5x both fit a beat of 75 for a 100 BPM song: nearer 1 wins without a hint.
        assert!((lyrics_speed_with_beat(&song, 0.0, Some(75.0)).0 - 0.75).abs() < 1e-9);
        assert_eq!(lyrics_speed_with_beat(&song, 0.0, None), (1.0, "beat not measured yet"));
        let no_tempo = result(Some(200.0), false);
        assert_eq!(lyrics_speed_with_beat(&no_tempo, 0.0, Some(120.0)), (1.0, "no tempo for this song"));
        let plain = LyricsResult { synced: false, ..song };
        assert_eq!(lyrics_speed_with_beat(&plain, 160000.0, Some(125.0)), (1.0, "not synced"));
        // Matches the beat-less rule whenever there's no beat.
        for (duration, edit, track_ms) in [(Some(163.0), true, 140455.0), (Some(240.0), false, 200000.0), (None, true, 1.0)] {
            let r = result(duration, edit);
            assert_eq!(lyrics_speed_with_beat(&r, track_ms, None).0, lyrics_speed(&r, track_ms));
        }
    }

    #[test]
    fn current_line_with_lead() {
        let line = |time_ms: f64| LyricLine { time_ms, text: "x".into() };
        let lines = [line(1000.0), line(2000.0), line(2000.0), line(5000.0)];
        assert_eq!(current_line(&lines, 0.0), None);
        assert_eq!(current_line(&lines, 779.0), None);
        assert_eq!(current_line(&lines, 780.0), Some(0));
        assert_eq!(current_line(&lines, 1790.0), Some(2));
        assert_eq!(current_line(&lines, 4000.0), Some(2));
        assert_eq!(current_line(&lines, 99000.0), Some(3));
        assert_eq!(current_line(&[], 1000.0), None);
    }

    #[test]
    fn nothing_to_look_up_without_a_title() {
        let lyrics = Lyrics::start(|| {});
        let query = LyricsQuery { title: "  ".into(), artist: "singer".into(), album: String::new(), duration_s: 0 };
        assert!(matches!(lyrics.get(&query), LyricsState::Ready(r) if r.status == LyricsStatus::None));
    }

    #[test]
    fn uuid_shape() {
        let id = random_uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, random_uuid());
    }

    /// Real titles as players and re-uploads report them: (title, artist, length ms), and the
    /// song the Electron app found for each (title, artist, whether only a closest match).
    const CASES: &[(&str, &str, u32, &str, &str, bool)] = &[
        ("DOJA CAT - Like That (bass boosted + sped up)", "srvighter", 140455, "Like That", "Doja Cat", false),
        ("hot girl bummer - sped up + bass boosted (fuck you and you)", "blxckie edits", 150000, "hot girl bummer", "blackbear", true),
        // Ambiguous: several songs have this name; the popular one is expected.
        ("Mamma mia (sped up + bass boost) | TIK TOK EDIT", "oxeo", 76000, "Mamma Mia", "ABBA", true),
        ("high hopes speed up bass boost", "xela", 624000, "High Hopes", "Panic! At The Disco", true),
        ("Travis Scott - FE!N (sped up)", "speed songs", 160000, "FE!N", "Travis Scott", false),
        ("metro boomin - creepin (slowed + reverb)", "slowed vibes", 270000, "Creepin'", "Metro Boomin", false),
        ("the weeknd - die for you (sped up)", "xxsped", 200000, "Die For You", "The Weeknd", false),
        ("kendrick lamar - not like us sped up", "nightcorez", 220000, "Not Like Us", "Kendrick Lamar", false),
        ("Lana Del Rey - Summertime Sadness (sped up)", "zz audio", 210000, "Summertime Sadness", "Lana Del Rey", false),
        ("SZA - Kill Bill (Sped Up)", "sped up hits", 125000, "Kill Bill", "SZA", false),
        ("Billie Eilish - lovely (slowed)", "slowmo", 260000, "lovely", "Billie Eilish", false),
        ("Rihanna - Diamonds (Sped Up Version)", "aaa", 180000, "Diamonds", "Rihanna", false),
        ("cupid twin version sped up", "kpop sped", 150000, "Cupid - Twin Version", "FIFTY FIFTY", true),
        ("Mockingbird - Eminem (slowed + reverb)", "chill", 300000, "Mockingbird", "Eminem", false),
        ("Arctic Monkeys - I Wanna Be Yours (slowed)", "lofi", 220000, "I Wanna Be Yours", "Arctic Monkeys", false),
        ("heat waves glass animals sped up", "tiktok songs", 190000, "Heat Waves", "Glass Animals", false),
        ("Doja Cat - Paint The Town Red [sped up]", "speedy", 190000, "Paint The Town Red", "Doja Cat", false),
        ("505 - Arctic Monkeys (Sped Up)", "speedy", 150000, "505", "Arctic Monkeys", false),
        ("Espresso", "Sabrina Carpenter", 175000, "Espresso", "Sabrina Carpenter", false),
        ("wait a minute - willow (sped up tiktok version)", "tt", 160000, "Wait a Minute!", "WILLOW", false),
        ("Sweater Weather - The Neighbourhood (sped up)", "vibes", 200000, "Sweater Weather", "The Neighbourhood", false),
        ("Daylight - David Kushner (slowed + reverb)", "reverbed", 250000, "Daylight", "David Kushner", false),
        ("ANOTHER LOVE TOM ODELL SPED UP", "audios", 200000, "Another Love", "Tom Odell", false),
        ("Jimin - Who (Sped Up)", "kpop", 140000, "Who", "Jimin", false),
        ("Snooze (sped up) - SZA", "sza fan", 170000, "Snooze", "SZA", false),
        ("Gangsta's Paradise (Slowed)", "lofi king", 280000, "Gangsta's Paradise", "Coolio", true),
        ("Love Story - Taylor Swift [Sped Up]", "tswift", 190000, "Love Story", "Taylor Swift", false),
        ("Rasputin sped up", "nightcore club", 180000, "Rasputin", "Boney M.", true),
        ("Shape of You", "Ed Sheeran", 233000, "Shape of You", "Ed Sheeran", false),
        ("stay - the kid laroi & justin bieber (sped up)", "speed", 120000, "STAY", "The Kid LAROI", false),
        ("Nightcore ⇴ CITY OF ANGELS [24kGolden]", "Nightcore Featurez", 107000, "CITY OF ANGELS", "24kgoldn", true),
        ("𝑫𝑰𝑺𝑪𝑶𝑹𝑫", "Blossom <3", 240000, "Discord", "The Living Tombstone", true),
        ("jawny - honeypie (sped up)", "𝘭𝘪𝘭𝘭𝘢", 113000, "Honeypie", "JAWNY", false),
    ];

    /// Asks the real sources: `cargo test --release -- --ignored --nocapture lyrics`.
    #[test]
    #[ignore]
    fn lyrics_regression_cases() {
        let client = random_uuid();
        let mut failed = Vec::new();
        for (index, (title, artist, ms, want_title, want_artist, want_guess)) in CASES.iter().enumerate() {
            let query = LyricsQuery { title: title.to_string(), artist: artist.to_string(), album: String::new(), duration_s: ms / 1000 };
            let started = Instant::now();
            let r = lookup::find(&query, &client);
            let song_ok = text::names_match(&r.song_title, want_title) && text::names_match(&r.song_artist, want_artist);
            let ok = r.status == LyricsStatus::Found && r.synced && song_ok && r.guess.is_some() == *want_guess;
            println!(
                "{} #{index} {title:?} [{artist}] ({} ms)\n    {:?}{} {} from {} -> {} / {} len {:?} edit {} speed {:.3}",
                if ok { "ok " } else { "BAD" },
                started.elapsed().as_millis(),
                r.status,
                if r.synced { " synced" } else { "" },
                r.guess.as_ref().map_or("sure".to_string(), |g| format!("GUESS {g:?}")),
                r.source,
                r.song_title,
                r.song_artist,
                r.song_duration_s,
                r.speed_edit,
                lyrics_speed(&r, f64::from(*ms)),
            );
            if !ok {
                failed.push(index);
            }
        }
        println!("{} of {} matched; failed: {failed:?}", CASES.len() - failed.len(), CASES.len());
        assert!(failed.is_empty(), "failed cases: {failed:?}");
    }

    /// The sources after LRCLIB, asked directly: they answer, and in the shape expected.
    #[test]
    #[ignore]
    fn lyrics_other_sources_answer() {
        let query = format::ProviderQuery { title: "Shape of You".into(), artist: "Ed Sheeran".into(), album: String::new(), seconds: 234.0 };
        let unison = unison::find(&query).expect("Unison reachable");
        println!("Unison: {:?}", unison.as_ref().map(|l| (&l.title, &l.artist, l.synced, l.lines.len(), &l.credit)));
        let liriqo = liriqo::find(&query, &random_uuid()).expect("LiriQo reachable");
        println!("LiriQo: {:?}", liriqo.as_ref().map(|l| (&l.title, &l.artist, l.synced, l.lines.len(), &l.credit)));
        let length = deezer::song_length("Shape of You", "Ed Sheeran").expect("Deezer reachable");
        println!("Deezer: {length:?}");
        assert!(unison.is_some_and(|l| l.lines.len() > 10));
        assert!(liriqo.is_some_and(|l| l.lines.len() > 10));
        assert!(length.is_some_and(|s| (s - 234.0).abs() < 5.0));
    }
}
