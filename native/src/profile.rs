//! A profile: how someone's overlay looks and sounds (its style, logo, background, lyrics and
//! equalizer), to send to others as a short code or as a file.
//!
//! A code is the settings that differ from the usual ones, packed and written in letters:
//! "MO1-" then base64url of deflated JSON. Pictures only go along in it as links. A file is JSON
//! with every one of those settings, and the pictures from this PC in it, so they work on another
//! PC too; the paths they had here aren't in it.
//!
//! Nothing else goes along: the overlay's place, the players, the boosts, the apps the equalizer
//! works on, and what the audio owes are this PC's. Reading one is careful: every value goes
//! through the settings' own checks, links are the only pictures a code can name, and a picture
//! in a file is kept only if it is one.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::model::{EqUserPreset, LogoStyle, Settings};

const CODE_START: &str = "MO1-";
/// What a file's JSON is known by.
const FILE_MARK: &str = "music_overlayer_profile";
/// A profile file's extension (it is JSON).
pub const EXTENSION: &str = "moprofile";
/// The most a code unpacks to, a file may be, and a picture in it, in bytes.
const UNPACKED_MAX: usize = 64 << 10;
pub const FILE_MAX: usize = 24 << 20;
const PICTURE_MAX: usize = 8 << 20;
/// The folder, next to the settings, that pictures from profile files are kept in.
const PICTURES_DIR: &str = "Profile pictures";

/// The settings a profile has.
const KEYS: &[&str] = &[
    "lyrics",
    "lyrics_size",
    "lyrics_see_through",
    "idle_opacity",
    "idle_delay_ms",
    "visualizer",
    "visualizer_style",
    "beat_reaction",
    "background",
    "background_dim",
    "background_blur",
    "background_color",
    "background_zoom",
    "background_tints",
    "spotlight",
    "folded",
    "logo",
    "logo_finish",
    "logo_color",
    "logo_size",
    "logo_picture",
    "logo_motion",
    "skin",
    "card_zoom",
];
/// And of the equalizer's. The preset picked goes along too when it's one of the user's own.
const EQ_KEYS: &[&str] = &["enabled", "gains", "preamp", "preset_id"];
/// The settings that are pictures.
const PICTURES: [&str; 2] = ["background", "logo_picture"];

#[derive(Debug)]
pub struct Profile {
    /// Its settings, as the settings' JSON has them; "eq" holds the equalizer's.
    values: Map<String, Value>,
    /// The pictures a file carries, for these settings.
    pictures: Vec<(String, Vec<u8>)>,
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn is_link(source: &str) -> bool {
    let start = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    start.starts_with("https://") || start.starts_with("http://")
}

/// The profile's settings: all of them, or only those that aren't as they are at first.
fn values(settings: &Settings, all: bool) -> Map<String, Value> {
    let (now, usual) = (object(serde_json::to_value(settings).unwrap_or_default()), object(serde_json::to_value(Settings::default()).unwrap_or_default()));
    let mut values = Map::new();
    for &key in KEYS {
        if let Some(value) = now.get(key).filter(|value| all || usual.get(key) != Some(value)) {
            values.insert(key.into(), value.clone());
        }
    }
    let (eq_now, eq_usual) = (object(serde_json::to_value(&settings.eq).unwrap_or_default()), object(serde_json::to_value(Settings::default().eq).unwrap_or_default()));
    let mut eq = Map::new();
    for &key in EQ_KEYS {
        if let Some(value) = eq_now.get(key).filter(|value| all || eq_usual.get(key) != Some(value)) {
            eq.insert(key.into(), value.clone());
        }
    }
    if let Some(preset) = settings.eq.user_presets.iter().find(|preset| preset.id == settings.eq.preset_id) {
        eq.insert("user_presets".into(), json!([preset]));
    }
    if !eq.is_empty() {
        values.insert("eq".into(), Value::Object(eq));
    }
    values
}

/// The pictures that aren't links: they don't go along (a file carries them apart).
fn forget_paths(values: &mut Map<String, Value>) {
    for key in PICTURES {
        if values.get(key).and_then(Value::as_str).is_some_and(|source| !source.is_empty() && !is_link(source)) {
            values.insert(key.into(), Value::from(""));
        }
    }
}

/// The settings' profile as a code, for the clipboard.
pub fn code(settings: &Settings) -> String {
    let mut values = values(settings, false);
    forget_paths(&mut values);
    values.retain(|key, value| !(PICTURES.contains(&key.as_str()) && value == ""));
    let packed = miniz_oxide::deflate::compress_to_vec(Value::Object(values).to_string().as_bytes(), 10);
    format!("{CODE_START}{}", base64_encode(&packed))
}

/// Whether the code has pictures from this PC, which only go along in a file.
pub fn leaves_pictures_out(settings: &Settings) -> bool {
    [&settings.background, &settings.logo_picture].iter().any(|source| !source.is_empty() && !is_link(source))
}

/// The settings' profile as a file's text, with the pictures from this PC in it.
pub fn file(settings: &Settings) -> String {
    let mut values = values(settings, true);
    let mut pictures = Map::new();
    for key in PICTURES {
        let source = values.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        if source.is_empty() || is_link(&source) {
            continue;
        }
        let bytes = std::fs::metadata(&source).ok().filter(|file| file.len() as usize <= PICTURE_MAX).and_then(|_| std::fs::read(&source).ok());
        if let Some(bytes) = bytes.filter(|bytes| extension(bytes).is_some()) {
            pictures.insert(key.into(), Value::from(base64_encode(&bytes)));
        }
    }
    forget_paths(&mut values);
    let file = json!({ FILE_MARK: 1, "settings": values, "pictures": pictures });
    serde_json::to_string_pretty(&file).unwrap_or_default()
}

/// The profile in this text: a code (anywhere in it) or a file's.
pub fn read(text: &str) -> Result<Profile, String> {
    let not = || "That isn't a Music Overlayer profile.".to_owned();
    let text = text.trim().trim_start_matches('\u{feff}');
    if let Some(at) = text.find(CODE_START) {
        // To the first space or anything else that isn't in a code; broken over lines, it goes on.
        let letters: String = text[at + CODE_START.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\r' | '\n'))
            .filter(|c| !c.is_whitespace())
            .collect();
        let packed = base64_decode(&letters).ok_or_else(not)?;
        let json = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, UNPACKED_MAX).map_err(|_| "That code is cut short or mistyped.".to_owned())?;
        let Ok(Value::Object(mut values)) = serde_json::from_slice::<Value>(&json) else { return Err(not()) };
        forget_paths(&mut values);
        return Ok(Profile { values, pictures: Vec::new() });
    }
    let Ok(Value::Object(mut file)) = serde_json::from_str::<Value>(text) else { return Err(not()) };
    if !file.contains_key(FILE_MARK) {
        return Err(not());
    }
    let mut values = object(file.remove("settings").unwrap_or_default());
    forget_paths(&mut values);
    let pictures = object(file.remove("pictures").unwrap_or_default())
        .into_iter()
        .filter(|(key, _)| PICTURES.contains(&key.as_str()))
        .filter_map(|(key, data)| Some((key, base64_decode(data.as_str()?)?)))
        .filter(|(_, bytes)| bytes.len() <= PICTURE_MAX && extension(bytes).is_some())
        .collect();
    Ok(Profile { values, pictures })
}

/// What kind of picture these bytes are, as a file's extension; None when they aren't one.
fn extension(bytes: &[u8]) -> Option<&'static str> {
    Some(match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Bmp => "bmp",
        _ => return None,
    })
}

impl Profile {
    /// Keeps the pictures it carries in this folder, and uses them from there. Without a folder,
    /// or when one can't be kept, there's none.
    pub fn keep_pictures(&mut self, folder: Option<&Path>) {
        for (key, bytes) in std::mem::take(&mut self.pictures) {
            let kept = folder.and_then(|folder| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut hasher);
                let path: PathBuf = folder.join(PICTURES_DIR).join(format!("{:016x}.{}", hasher.finish(), extension(&bytes)?));
                std::fs::create_dir_all(path.parent()?).ok()?;
                if !path.exists() {
                    std::fs::write(&path, &bytes).ok()?;
                }
                Some(path.to_string_lossy().into_owned())
            });
            self.values.insert(key, Value::from(kept.unwrap_or_default()));
        }
    }

    /// These settings with the profile's look and sound: what the profile has, and the usual for
    /// what it doesn't. The rest stays.
    pub fn apply(&self, settings: &Settings) -> Settings {
        let usual = object(serde_json::to_value(Settings::default()).unwrap_or_default());
        let mut now = object(serde_json::to_value(settings).unwrap_or_default());
        for &key in KEYS {
            let value = self.values.get(key).or(usual.get(key)).cloned().unwrap_or_default();
            now.insert(key.into(), value);
        }
        let shared_eq = self.values.get("eq").cloned().map(object).unwrap_or_default();
        let usual_eq = object(serde_json::to_value(Settings::default().eq).unwrap_or_default());
        let mut eq = object(serde_json::to_value(&settings.eq).unwrap_or_default());
        for &key in EQ_KEYS {
            eq.insert(key.into(), shared_eq.get(key).or(usual_eq.get(key)).cloned().unwrap_or_default());
        }
        now.insert("eq".into(), Value::Object(eq));
        let mut after = crate::settings::from_json(&Value::Object(now).to_string());

        // Its own preset joins the user's, under a name of its own if that's taken by another.
        let shared: Option<EqUserPreset> = shared_eq.get("user_presets").and_then(|list| list.get(0)).and_then(|preset| serde_json::from_value(preset.clone()).ok());
        let picked = shared_eq.get("preset_id").and_then(Value::as_str).unwrap_or_default();
        if let Some(mut preset) = shared.filter(|preset| preset.id == picked) {
            let presets = &mut after.eq.user_presets;
            if let Some(same) = presets.iter().find(|mine| mine.gains == preset.gains && mine.name == preset.name) {
                after.eq.preset_id = same.id.clone();
            } else {
                if presets.iter().any(|mine| mine.id == preset.id) {
                    preset.id = (1..).map(|n| format!("user-{n}")).find(|id| presets.iter().all(|mine| mine.id != *id)).unwrap_or_default();
                }
                after.eq.preset_id = preset.id.clone();
                presets.push(preset);
                after = crate::settings::from_json(&serde_json::to_string(&after).unwrap_or_default());
            }
        } else if picked.starts_with("user") || (after.eq.preset_id.starts_with("user") && !after.eq.user_presets.iter().any(|mine| mine.id == after.eq.preset_id)) {
            after.eq.preset_id = "custom".into();
        }
        if after.logo == LogoStyle::Own && after.logo_picture.is_empty() {
            after.logo = LogoStyle::default();
        }
        after
    }
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 with the letters safe in links and file names, and no padding.
fn base64_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            text.push(LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    text
}

/// Takes either alphabet's letters, and padding. None when it isn't base64.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'-' | b'+' => Some(62),
        b'_' | b'/' => Some(63),
        _ => None,
    };
    let letters: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').map(value).collect::<Option<_>>()?;
    if letters.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(letters.len() * 3 / 4);
    for chunk in letters.chunks(4) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &v)| n | u32::from(v) << (18 - 6 * i));
        for i in 0..chunk.len() - 1 {
            bytes.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EqUserPreset, LogoMotion, Skin};

    fn styled() -> Settings {
        let mut s = Settings { skin: Skin::Neon, logo: LogoStyle::Own, logo_picture: "https://example.com/cat.gif".into(), logo_motion: LogoMotion::Bounce, card_zoom: 1.2, ..Settings::default() };
        s.background = "C:\\Users\\Someone\\Pictures\\wall.png".into();
        s.background_blur = 12.0;
        s.eq.gains[0] = 6.0;
        s.eq.user_presets.push(EqUserPreset { id: "user-1".into(), name: "Bassy".into(), gains: s.eq.gains });
        s.eq.preset_id = "user-1".into();
        // What isn't a look stays at home.
        s.window_x = Some(300);
        s.set_boost("Spotify.exe", 1.5);
        s.eq.apps = vec!["opera.exe".into()];
        s
    }

    #[test]
    fn base64_goes_both_ways() {
        for length in 0..40 {
            let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&bytes)).unwrap(), bytes);
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert!(base64_decode("TW*u").is_none() && base64_decode("T").is_none());
    }

    #[test]
    fn a_code_brings_the_look_and_sound_and_nothing_else() {
        let code = code(&styled());
        assert!(code.starts_with(CODE_START) && code.len() < 400, "{} letters", code.len());
        assert!(code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        let mine = Settings { window_x: Some(5), lyrics_size: crate::model::LyricsSize::Huge, ..Settings::default() };
        // Pasted with words around it, and broken over lines.
        let pasted = format!("here's mine: {}\n{} enjoy", &code[..30], &code[30..]);
        let after = read(&pasted).unwrap().apply(&mine);
        assert_eq!((after.skin, after.logo, after.logo_motion, after.card_zoom, after.background_blur), (Skin::Neon, LogoStyle::Own, LogoMotion::Bounce, 1.2, 12.0));
        assert_eq!(after.logo_picture, "https://example.com/cat.gif");
        // A picture from someone's PC doesn't come in a code, nor their name in its path.
        assert_eq!(after.background, "");
        assert!(!String::from_utf8_lossy(&miniz_oxide::inflate::decompress_to_vec(&base64_decode(&code[4..]).unwrap()).unwrap()).contains("Someone"));
        // What the profile doesn't change is the usual; what isn't in profiles stays.
        assert_eq!(after.lyrics_size, Settings::default().lyrics_size);
        assert_eq!((after.window_x, after.boosts.len(), after.eq.apps.len()), (Some(5), 0, 0));
        // Their preset comes along and is picked.
        assert_eq!(after.eq.preset_id, "user-1");
        assert_eq!(after.eq.gains[0], 6.0);
        assert_eq!(after.eq.user_presets.len(), 1);
    }

    #[test]
    fn a_preset_of_the_same_name_isnt_overwritten() {
        let mut mine = Settings::default();
        mine.eq.user_presets.push(EqUserPreset { id: "user-1".into(), name: "Mine".into(), gains: [-3.0; 10] });
        let after = read(&code(&styled())).unwrap().apply(&mine);
        assert_eq!(after.eq.user_presets.len(), 2);
        assert_eq!(after.eq.user_presets[0].name, "Mine");
        assert_eq!((after.eq.preset_id.as_str(), after.eq.user_presets[1].name.as_str()), ("user-2", "Bassy"));
        // Applied twice, it's there once.
        let again = read(&code(&styled())).unwrap().apply(&after);
        assert_eq!(again.eq.user_presets.len(), 2);
    }

    #[test]
    fn the_usual_look_makes_a_tiny_code() {
        let code = code(&Settings::default());
        assert!(code.len() < 20, "{code}");
        let after = read(&code).unwrap().apply(&styled());
        assert_eq!((after.skin, after.logo, after.card_zoom, after.window_x), (Skin::Classic, LogoStyle::default(), 1.0, Some(300)));
    }

    #[test]
    fn a_file_carries_the_pictures_from_this_pc() {
        let folder = std::env::temp_dir().join(format!("mo-profile-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let picture = folder.join("wall.png");
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 30, 30, 255])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        std::fs::write(&picture, &png).unwrap();
        let mut s = styled();
        s.background = picture.to_string_lossy().into_owned();
        let text = file(&s);
        // Not where it was on this PC.
        assert!(!text.contains("wall.png") && !text.contains(&*folder.to_string_lossy().replace('\\', "\\\\")));
        let mut profile = read(&text).unwrap();
        let home = folder.join("other");
        profile.keep_pictures(Some(&home));
        let after = profile.apply(&Settings::default());
        assert!(after.background.starts_with(&*home.join(PICTURES_DIR).to_string_lossy()) && after.background.ends_with(".png"), "{}", after.background);
        assert_eq!(std::fs::read(&after.background).unwrap(), png);
        assert_eq!((after.skin, after.logo_motion), (Skin::Neon, LogoMotion::Bounce));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn what_isnt_a_profile_is_turned_down() {
        for text in ["", "hello", "MO1-!!!!", "MO1-AAAA", "{\"skin\": \"neon\"}", "[1, 2]"] {
            assert!(read(text).is_err(), "{text}");
        }
        // A code that names a file on this PC, or a picture in a file that isn't one: none.
        let sneaky = format!("{CODE_START}{}", base64_encode(&miniz_oxide::deflate::compress_to_vec(br#"{"background":"C:\\Windows\\x.png","logo":"own","logo_picture":"\\\\server\\a.png"}"#, 6)));
        let after = read(&sneaky).unwrap().apply(&Settings::default());
        assert_eq!((after.background.as_str(), after.logo_picture.as_str(), after.logo), ("", "", LogoStyle::default()));
        let fake = json!({ FILE_MARK: 1, "settings": { "skin": "glass", "card_zoom": 99.0 }, "pictures": { "background": base64_encode(b"not a picture"), "window_x": "AAAA" } });
        let mut profile = read(&fake.to_string()).unwrap();
        assert!(profile.pictures.is_empty());
        profile.keep_pictures(None);
        let after = profile.apply(&Settings::default());
        // Out of range is brought back in.
        assert_eq!((after.skin, after.card_zoom, after.background.as_str()), (Skin::Glass, 1.5, ""));
    }
}
