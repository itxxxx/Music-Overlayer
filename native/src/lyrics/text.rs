//! Names as players and uploads write them, made comparable: decorative letters back to plain
//! ones, re-upload tags ("sped up", "(Official Video)") taken off, "Artist - Song" split.

use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// An ASCII word boundary, as JavaScript's `\b` is (Rust's own is Unicode-aware).
macro_rules! wb {
    () => {
        r"(?-u:\b)"
    };
}

/// Edits re-uploaded on SoundCloud and YouTube ("song name sped up bass boost"): the same words
/// as the song, faster, slower or with effects. Removed from the name before looking it up.
macro_rules! edit_words {
    () => {
        r"sped\s*up|speed\s*up|spedup|slowed(?:\s*down)?|(?:\+|&|and)?\s*reverb|bass\s*boost(?:ed)?|nightcore|daycore|8d(?:\s*audio)?|extended(?:\s*version)?|tik\s*tok(?:\s*(?:version|edit))?|(?:audio\s*)?edit(?:ed)?|free\s*(?:download|dl)|lyrics?"
    };
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern")
}

static EDIT_TAGS: LazyLock<Regex> = LazyLock::new(|| re(concat!("(?i)", wb!(), "(?:", edit_words!(), ")", wb!())));
/// Edits that change the speed: the overlay stretches the lyrics' times to match them.
static SPEED_EDIT: LazyLock<Regex> =
    LazyLock::new(|| re(concat!("(?i)", wb!(), r"(sped\s*up|speed\s*up|spedup|slowed|nightcore|daycore)", wb!())));
static BRACKETED_JUNK: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)[(\[{][^)\]}]*(official|video|audio|lyrics?|visualizer|hd|4k|mv|clip|free|prod)[^)\]}]*[)\]}]")
});
static BRACKETED_EDIT: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(r"(?i)[(\[{][^)\]}]*", wb!(), "(?:", edit_words!(), ")", wb!(), r"[^)\]}]*[)\]}]"))
});
static PRODUCED_BY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\s(?:prod\.?|produced)\s+(?:by\s+)?.*$"));
static DECORATION: LazyLock<Regex> =
    LazyLock::new(|| re(r"[|\x{2605}\x{2606}\x{2661}\x{2665}\x{2764}\x{2728}\x{1F525}*~]+"));
static SYMBOLS: LazyLock<Regex> =
    LazyLock::new(|| re(r"[\p{So}\x{2190}-\x{21FF}\x{27F0}-\x{27FF}\x{2900}-\x{297F}\x{2B00}-\x{2BFF}]"));
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| re(r"[(\[{][\s+&,/.:\-]*[)\]}]"));
static LEADING_JOINERS: LazyLock<Regex> = LazyLock::new(|| re(r"(^|\s[-–—]\s|[(\[{])(?:\s*[+&,/])+\s*"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static EDGES: LazyLock<Regex> = LazyLock::new(|| re(r"^[\s\-–—:,.+&]+|[\s\-–—:,.+&]+$"));
static BRACKETED: LazyLock<Regex> = LazyLock::new(|| re(r"[(\[{][^)\]}]*[)\]}]"));
static DASH_SPLIT: LazyLock<Regex> = LazyLock::new(|| re(r"\s+[-–—]\s+"));
static TOPIC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\s+-\s+Topic$"));
static VEVO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)VEVO$"));

static NORM_TOPIC: LazyLock<Regex> = LazyLock::new(|| re(r"\s+-\s+topic$"));
static NORM_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(r"\s+-\s+(remaster(ed)?|live|radio edit|single version|official|lyrics?|audio|video)", wb!(), ".*$"))
});
static NORM_FEAT: LazyLock<Regex> = LazyLock::new(|| re(concat!(wb!(), r"(feat|ft|featuring)\.?\s.*$")));
static NORM_OTHER: LazyLock<Regex> = LazyLock::new(|| re(r"[^\p{L}\p{N}]+"));

/// Whitespace as JavaScript's `\s` sees it.
fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

pub fn is_speed_edit(title: &str) -> bool {
    SPEED_EDIT.is_match(title)
}

/// Small capitals, which aren't letters' compatibility forms and so survive NFKC.
fn small_cap(c: char) -> Option<char> {
    Some(match c {
        '\u{1D00}' => 'a',
        '\u{0299}' => 'b',
        '\u{1D04}' => 'c',
        '\u{1D05}' => 'd',
        '\u{1D07}' => 'e',
        '\u{A730}' => 'f',
        '\u{0262}' => 'g',
        '\u{029C}' => 'h',
        '\u{026A}' => 'i',
        '\u{1D0A}' => 'j',
        '\u{1D0B}' => 'k',
        '\u{029F}' => 'l',
        '\u{1D0D}' => 'm',
        '\u{0274}' => 'n',
        '\u{1D0F}' => 'o',
        '\u{1D18}' => 'p',
        '\u{01EB}' => 'q',
        '\u{0280}' => 'r',
        '\u{A731}' => 's',
        '\u{1D1B}' => 't',
        '\u{1D1C}' => 'u',
        '\u{1D20}' => 'v',
        '\u{1D21}' => 'w',
        '\u{028F}' => 'y',
        '\u{1D22}' => 'z',
        _ => return None,
    })
}

/// Names written in decorative letters (mathematical bold or fraktur, circled, small capitals,
/// full-width), common in re-upload titles: back to plain ones, so they can be looked up.
pub fn plain_letters(text: &str) -> String {
    text.nfkc().map(|c| small_cap(c).unwrap_or(c)).collect()
}

/// Lowercase, no accents, no brackets, no "feat. X" or " - Remastered", words separated by
/// single spaces: two ways of writing one name end up equal.
pub fn normalize_for_match(text: &str) -> String {
    let stripped: String = text.nfd().filter(|c| !('\u{0300}'..='\u{036F}').contains(c)).collect();
    let lower = stripped.to_lowercase();
    let s = NORM_TOPIC.replace(&lower, "");
    let s = BRACKETED.replace_all(&s, " ");
    let s = NORM_VERSION.replace(&s, " ");
    let s = NORM_FEAT.replace(&s, " ");
    let s = NORM_OTHER.replace_all(&s, " ");
    s.trim().to_string()
}

/// True when two names are the same once normalized, or one contains the other as whole words.
pub fn names_match(a: &str, b: &str) -> bool {
    let x = normalize_for_match(a);
    let y = normalize_for_match(b);
    if x.is_empty() || y.is_empty() {
        return false;
    }
    if x == y {
        return true;
    }
    let (short, long) = if x.chars().count() <= y.chars().count() { (x, y) } else { (y, x) };
    short.chars().count() >= 3 && format!(" {long} ").contains(&format!(" {short} "))
}

/// "Artist - Topic" (YouTube's auto channels) and "ArtistVEVO": the artist's own name.
pub fn clean_artist(artist: &str) -> String {
    let s = TOPIC.replace(artist, "");
    VEVO.replace(&s, "").trim().to_string()
}

/// Removes every run of `unit` that is followed by what `ahead` accepts, trying the longest run
/// first at each place, as a regex `(?:unit)+(?=ahead)` would (the regex crate has no lookahead).
fn remove_runs(text: &str, unit: fn(&[char], usize) -> Option<usize>, ahead: fn(&[char], usize) -> bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let mut ends = Vec::new();
        let mut at = i;
        while let Some(end) = unit(&chars, at) {
            ends.push(end);
            at = end;
        }
        if let Some(&end) = ends.iter().rev().find(|&&end| ahead(&chars, end)) {
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn skip_spaces(chars: &[char], mut at: usize) -> usize {
    while at < chars.len() && is_space(chars[at]) {
        at += 1;
    }
    at
}

fn is_dash(c: char) -> bool {
    matches!(c, '-' | '–' | '—')
}

/// `\s*[+&,/]`
fn joiner(chars: &[char], at: usize) -> Option<usize> {
    let at = skip_spaces(chars, at);
    (at < chars.len() && matches!(chars[at], '+' | '&' | ',' | '/')).then_some(at + 1)
}

/// `\s+[-–—]`
fn spaced_dash(chars: &[char], at: usize) -> Option<usize> {
    let after = skip_spaces(chars, at);
    (after > at && after < chars.len() && is_dash(chars[after])).then_some(after + 1)
}

/// `\s+[-–—]\s`
fn dash_ahead(chars: &[char], at: usize) -> bool {
    spaced_dash(chars, at).is_some_and(|end| end < chars.len() && is_space(chars[end]))
}

/// `\s+[-–—]\s|\s*[)\]}]|\s*$`
fn joiner_ahead(chars: &[char], at: usize) -> bool {
    if dash_ahead(chars, at) {
        return true;
    }
    let after = skip_spaces(chars, at);
    after == chars.len() || matches!(chars[after], ')' | ']' | '}')
}

pub fn clean_title(title: &str) -> String {
    let s = BRACKETED_JUNK.replace_all(title, " ");
    let s = BRACKETED_EDIT.replace_all(&s, " ");
    let s = EDIT_TAGS.replace_all(&s, " ");
    // "(prod. by X)" without brackets, and the decoration around the name.
    let s = PRODUCED_BY.replace(&s, " ");
    let s = DECORATION.replace_all(&s, " ");
    // Other decoration: symbols and emoji ("Nightcore ⇴ SONG NAME", "♪"), arrows.
    let s = SYMBOLS.replace_all(&s, " ");
    // What the removed words leave behind: "song name - sped up + bass boosted" became
    // "song name - +", and "(sped up)" an empty "()".
    let s = EMPTY_BRACKETS.replace_all(&s, " ");
    let s = LEADING_JOINERS.replace_all(&s, "${1}");
    let s = remove_runs(&s, joiner, joiner_ahead);
    let s = remove_runs(&s, spaced_dash, dash_ahead);
    let s = SPACES.replace_all(&s, " ");
    let s = EDGES.replace_all(&s, "");
    s.trim().to_string()
}

/// The name without anything in brackets ("song name (a subtitle)" → "song name").
pub fn core_title(title: &str) -> String {
    let s = BRACKETED.replace_all(title, " ");
    let s = SPACES.replace_all(&s, " ");
    let s = EDGES.replace_all(&s, "");
    s.trim().to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub artist: String,
    pub title: String,
}

/// Browser tabs often show "Artist - Song" as the title and the channel as the artist, and
/// re-uploads just as often "Song - Artist": both readings, "Artist - Song" first, or none if
/// the title doesn't look like that. A side that's only words in brackets isn't a name.
pub fn split_title(title: &str) -> Vec<Reading> {
    let cleaned = clean_title(title);
    let parts: Vec<&str> = DASH_SPLIT.split(&cleaned).filter(|part| !core_title(part).is_empty()).collect();
    if parts.len() < 2 {
        return Vec::new();
    }
    let first = parts[0];
    let last = parts[parts.len() - 1];
    vec![
        Reading { artist: first.to_string(), title: parts[1..].join(" - ") },
        Reading { artist: last.to_string(), title: parts[..parts.len() - 1].join(" - ") },
    ]
}

/// Length as JavaScript counts it (UTF-16 units), for the rules that compare lengths.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the TypeScript version gives for these titles: (title, cleaned, core, readings).
    const CLEAN: &[(&str, &str, &str, &[&str])] = &[
        ("DOJA CAT - Like That (bass boosted + sped up)", "DOJA CAT - Like That", "DOJA CAT - Like That", &["DOJA CAT / Like That", "Like That / DOJA CAT"]),
        ("hot girl bummer - sped up + bass boosted (fuck you and you)", "hot girl bummer - (fuck you and you)", "hot girl bummer", &[]),
        ("Mamma mia (sped up + bass boost) | TIK TOK EDIT", "Mamma mia", "Mamma mia", &[]),
        ("high hopes speed up bass boost", "high hopes", "high hopes", &[]),
        ("Travis Scott - FE!N (sped up)", "Travis Scott - FE!N", "Travis Scott - FE!N", &["Travis Scott / FE!N", "FE!N / Travis Scott"]),
        ("metro boomin - creepin (slowed + reverb)", "metro boomin - creepin", "metro boomin - creepin", &["metro boomin / creepin", "creepin / metro boomin"]),
        ("kendrick lamar - not like us sped up", "kendrick lamar - not like us", "kendrick lamar - not like us", &["kendrick lamar / not like us", "not like us / kendrick lamar"]),
        ("Rihanna - Diamonds (Sped Up Version)", "Rihanna - Diamonds", "Rihanna - Diamonds", &["Rihanna / Diamonds", "Diamonds / Rihanna"]),
        ("cupid twin version sped up", "cupid twin version", "cupid twin version", &[]),
        ("Doja Cat - Paint The Town Red [sped up]", "Doja Cat - Paint The Town Red", "Doja Cat - Paint The Town Red", &["Doja Cat / Paint The Town Red", "Paint The Town Red / Doja Cat"]),
        ("505 - Arctic Monkeys (Sped Up)", "505 - Arctic Monkeys", "505 - Arctic Monkeys", &["505 / Arctic Monkeys", "Arctic Monkeys / 505"]),
        ("Espresso", "Espresso", "Espresso", &[]),
        ("wait a minute - willow (sped up tiktok version)", "wait a minute - willow", "wait a minute - willow", &["wait a minute / willow", "willow / wait a minute"]),
        ("ANOTHER LOVE TOM ODELL SPED UP", "ANOTHER LOVE TOM ODELL", "ANOTHER LOVE TOM ODELL", &[]),
        ("Snooze (sped up) - SZA", "Snooze - SZA", "Snooze - SZA", &["Snooze / SZA", "SZA / Snooze"]),
        ("Gangsta's Paradise (Slowed)", "Gangsta's Paradise", "Gangsta's Paradise", &[]),
        ("Rasputin sped up", "Rasputin", "Rasputin", &[]),
        ("stay - the kid laroi & justin bieber (sped up)", "stay - the kid laroi & justin bieber", "stay - the kid laroi & justin bieber", &["stay / the kid laroi & justin bieber", "the kid laroi & justin bieber / stay"]),
        ("Nightcore ⇴ CITY OF ANGELS [24kGolden]", "CITY OF ANGELS", "CITY OF ANGELS", &[]),
        ("𝑫𝑰𝑺𝑪𝑶𝑹𝑫", "𝑫𝑰𝑺𝑪𝑶𝑹𝑫", "𝑫𝑰𝑺𝑪𝑶𝑹𝑫", &[]),
        ("jawny - honeypie (sped up)", "jawny - honeypie", "jawny - honeypie", &["jawny / honeypie", "honeypie / jawny"]),
        // The leftovers of removed words: joiners before a dash, at the end, and doubled dashes.
        ("song name - sped up + bass boosted", "song name", "song name", &[]),
        ("song name (slowed + reverb) - - singer", "song name - singer", "song name - singer", &["song name / singer", "singer / song name"]),
        ("song name prod. by someone", "song name", "song name", &[]),
        ("★ song name ★ (Official Video)", "song name", "song name", &[]),
    ];

    #[test]
    fn clean_core_and_split_like_the_typescript() {
        for (title, cleaned, core, readings) in CLEAN {
            assert_eq!(clean_title(title), *cleaned, "clean {title:?}");
            assert_eq!(core_title(&clean_title(title)), *core, "core {title:?}");
            let got: Vec<String> = split_title(title).iter().map(|r| format!("{} / {}", r.artist, r.title)).collect();
            assert_eq!(got, *readings, "split {title:?}");
        }
    }

    #[test]
    fn decorative_letters_become_plain() {
        assert_eq!(plain_letters("ꜱʟᴏᴡᴇᴅ"), "slowed");
        assert_eq!(plain_letters("ｓｌｏｗｅｄ"), "slowed");
        assert_eq!(plain_letters("𝐬𝐥𝐨𝐰𝐞𝐝"), "slowed");
        assert_eq!(plain_letters("ⓢⓛⓞⓦⓔⓓ"), "slowed");
        assert_eq!(plain_letters("𝑫𝑰𝑺𝑪𝑶𝑹𝑫"), "DISCORD");
    }

    #[test]
    fn names_compare_loosely() {
        assert_eq!(normalize_for_match("Café (Remix) feat. Someone"), "cafe");
        assert_eq!(normalize_for_match("Song Name - Remastered 2011"), "song name");
        assert!(names_match("Song Name", "song name (a subtitle)"));
        assert!(names_match("The Singer", "Singer, The Singer & Another"));
        assert!(!names_match("ab", "ab cd"));
        assert!(!names_match("", "x"));
        assert_eq!(clean_artist("Singer - Topic"), "Singer");
        assert_eq!(clean_artist("SingerVEVO"), "Singer");
        assert!(is_speed_edit("song name (Sped Up)"));
        assert!(!is_speed_edit("speedy"));
    }
}
