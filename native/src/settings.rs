//! Settings saved between runs, in %APPDATA%\Music Overlayer Native\settings.json.
//!
//! Loading never fails: a missing or broken file gives the defaults, and a single bad field
//! only loses that field, so an old or hand-edited file keeps everything else. The same goes one
//! level down for the equalizer: a bad band list loses the bands, a bad saved preset only that
//! preset, a bad boost only that player's boost.
use crate::model::{EqSettings, PlayerFilter, Settings};
use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const DIR_NAME: &str = "Music Overlayer Native";
const FILE_NAME: &str = "settings.json";

/// The folder the settings live in, or None when %APPDATA% isn't set (then nothing is saved).
pub fn folder() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(DIR_NAME))
}

fn settings_path() -> Option<PathBuf> {
    Some(folder()?.join(FILE_NAME))
}

/// Settings from JSON as a file has them, as carefully as the file is read.
pub fn from_json(text: &str) -> Settings {
    sanitize(parse(text))
}

pub fn load() -> Settings {
    match settings_path() {
        Some(path) => load_from(&path),
        None => Settings::default(),
    }
}

pub fn save(settings: &Settings) {
    let Some(path) = settings_path() else { return };
    if let Err(err) = save_to(&path, settings) {
        crate::log::log("settings", &format!("couldn't save {}: {err}", path.display()));
    }
}

fn load_from(path: &Path) -> Settings {
    let Ok(text) = fs::read_to_string(path) else { return Settings::default() };
    sanitize(parse(&text))
}

fn parse(text: &str) -> Settings {
    // The usual case: the whole file is valid.
    if let Ok(settings) = serde_json::from_str::<Settings>(text) {
        return settings;
    }
    // Otherwise take the fields one at a time over the defaults, keeping each one that still
    // makes a valid Settings. #[serde(default)] already covers missing fields; this covers a
    // field with the wrong type or an unknown value (say a lyrics size from a newer version).
    let Ok(Value::Object(mut found)) = serde_json::from_str::<Value>(text) else {
        return Settings::default();
    };
    // The nested parts first, so a bad piece inside them doesn't lose all of them.
    if let Some(eq) = found.get_mut("eq") {
        *eq = repair_eq(eq.take());
    }
    if let Some(players) = found.get_mut("players") {
        *players = repair_players(players.take());
    }
    for key in ["boosts", "whispering"] {
        if let Some(Value::Object(map)) = found.get_mut(key) {
            map.retain(|_, value| value.is_number());
        }
    }
    merge_fields::<Settings>(found)
}

/// Takes `found`'s fields one at a time over T's defaults, keeping each one that still makes a
/// valid T. #[serde(default)] already covers missing fields; this covers a field with the
/// wrong type or an unknown value (say a lyrics size from a newer version).
fn merge_fields<T: Default + serde::Serialize + serde::de::DeserializeOwned>(found: Map<String, Value>) -> T {
    let Ok(Value::Object(mut merged)) = serde_json::to_value(T::default()) else {
        return T::default();
    };
    for (key, value) in found {
        let previous = merged.insert(key.clone(), value);
        if serde_json::from_value::<T>(Value::Object(merged.clone())).is_err() {
            match previous {
                Some(previous) => merged.insert(key, previous),
                None => merged.remove(&key),
            };
        }
    }
    serde_json::from_value(Value::Object(merged)).unwrap_or_default()
}

/// Band lists of the wrong length are padded with 0 or cut to 10 (non-numbers become 0), saved
/// presets that still don't parse are dropped one by one, then the fields are merged.
fn repair_eq(value: Value) -> Value {
    let Value::Object(mut eq) = value else { return value };
    let fix_gains = |gains: &mut Value| {
        if let Value::Array(list) = gains {
            let mut fixed: Vec<Value> = list.iter().take(10).map(|v| if v.is_number() { v.clone() } else { Value::from(0.0) }).collect();
            fixed.resize(10, Value::from(0.0));
            *list = fixed;
        }
    };
    if let Some(gains) = eq.get_mut("gains") {
        fix_gains(gains);
    }
    if let Some(Value::Array(apps)) = eq.get_mut("apps") {
        apps.retain(Value::is_string);
    }
    if let Some(Value::Array(presets)) = eq.get_mut("user_presets") {
        for preset in presets.iter_mut() {
            if let Some(gains) = preset.get_mut("gains") {
                fix_gains(gains);
            }
        }
        presets.retain(|preset| serde_json::from_value::<crate::model::EqUserPreset>(preset.clone()).is_ok());
    }
    serde_json::to_value(merge_fields::<EqSettings>(eq)).unwrap_or(Value::Null)
}

/// Drops entries that aren't app ids, then merges the fields.
fn repair_players(value: Value) -> Value {
    let Value::Object(mut players) = value else { return value };
    for key in ["allowed", "blocked"] {
        if let Some(Value::Array(list)) = players.get_mut(key) {
            list.retain(Value::is_string);
        }
    }
    serde_json::to_value(merge_fields::<PlayerFilter>(players)).unwrap_or(Value::Null)
}

/// Keeps values in the ranges the UI expects.
fn sanitize(mut settings: Settings) -> Settings {
    settings.idle_opacity = if settings.idle_opacity.is_finite() {
        settings.idle_opacity.clamp(0.2, 1.0)
    } else {
        Settings::default().idle_opacity
    };
    settings.idle_delay_ms = settings.idle_delay_ms.clamp(1000, 60_000);
    settings.background = crate::background::tidy(&settings.background);
    settings.logo_picture = crate::background::tidy(&settings.logo_picture);
    let usual = Settings::default();
    for (value, usual, least, most) in [
        (&mut settings.background_dim, usual.background_dim, 0.0, 0.9),
        (&mut settings.background_blur, usual.background_blur, 0.0, 40.0),
        (&mut settings.background_color, usual.background_color, 0.0, 2.0),
        (&mut settings.background_zoom, usual.background_zoom, 1.0, 4.0),
        (&mut settings.logo_size, usual.logo_size, 0.6, 2.0),
        (&mut settings.card_zoom, usual.card_zoom, 0.75, 1.5),
    ] {
        *value = if value.is_finite() { value.clamp(least, most) } else { usual };
    }
    settings.eq = crate::eq::sanitize(settings.eq);
    for ids in [&mut settings.players.allowed, &mut settings.players.blocked] {
        ids.retain(|id| !id.is_empty() && id.len() < 300);
        ids.truncate(60);
    }
    // Boosts are 1..=2 (200%); 1 is the same as none.
    settings.boosts.retain(|_, boost| boost.is_finite() && *boost > 1.0);
    for boost in settings.boosts.values_mut() {
        *boost = boost.min(2.0);
    }
    // A level to give back that makes no sense gives the player back its full volume, rather
    // than leaving it quiet.
    for level in settings.whispering.values_mut() {
        *level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 1.0 };
    }
    settings
}

/// Writes to a temp file next to the real one, then renames it over: a crash or power cut
/// mid-write leaves the old file intact instead of a half-written one.
fn save_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(settings).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
    }
    // std's rename replaces an existing file on Windows (MoveFileExW with REPLACE_EXISTING).
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LyricsSize;

    /// A fresh directory per test, so tests running in parallel don't share files.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("music-overlayer-settings-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("round-trip");
        let path = dir.join("nested").join(FILE_NAME);
        let settings = Settings {
            lyrics: false,
            lyrics_size: LyricsSize::Huge,
            lyrics_see_through: true,
            idle_opacity: 0.5,
            idle_delay_ms: 3000,
            window_x: Some(-1200),
            window_y: Some(40),
            ..Settings::default()
        };
        save_to(&path, &settings).unwrap();
        assert_eq!(load_from(&path), settings);
        assert!(!path.with_extension("json.tmp").exists(), "temp file left behind");

        // Saving again replaces the existing file.
        let changed = Settings { lyrics: true, ..settings };
        save_to(&path, &changed).unwrap();
        assert_eq!(load_from(&path), changed);

        // Pretty-printed and uses the lowercase size names.
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\n  \"lyrics_size\": \"huge\""), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(load_from(&dir.join(FILE_NAME)), Settings::default());
    }

    #[test]
    fn missing_and_unknown_fields() {
        let settings = parse(r#"{ "lyrics": false, "some_future_setting": 3 }"#);
        assert_eq!(settings, Settings { lyrics: false, ..Settings::default() });
        assert_eq!(parse("{}"), Settings::default());
    }

    #[test]
    fn bad_fields_fall_back_one_by_one() {
        let settings = parse(r#"{ "lyrics": "yes", "lyrics_size": "tiny", "lyrics_see_through": true, "window_x": 10 }"#);
        assert_eq!(
            settings,
            Settings { lyrics_see_through: true, window_x: Some(10), ..Settings::default() }
        );
    }

    #[test]
    fn logos_old_and_new_load() {
        use crate::model::{LogoFinish, LogoStyle};
        let settings = parse(r#"{ "logo": "cover", "logo_finish": "neon", "logo_motion": "spin" }"#);
        assert_eq!((settings.logo, settings.logo_finish, settings.logo_motion), (LogoStyle::Cover, LogoFinish::Neon, crate::model::LogoMotion::Spin));
        // The emblems and the style of earlier versions are gone: the usual ones stand in for them.
        for old in ["sigil", "heart", "serpent", "whirl", "eye"] {
            let settings = parse(&format!(r#"{{ "logo": "{old}", "logo_finish": "neon", "skin": "chrome" }}"#));
            assert_eq!((settings.logo, settings.logo_finish, settings.skin), (LogoStyle::Cover, LogoFinish::Neon, crate::model::Skin::Classic));
        }
        // One this version doesn't know keeps the rest.
        let settings = parse(r#"{ "logo": "comet", "logo_finish": "neon" }"#);
        assert_eq!((settings.logo, settings.logo_finish), (LogoStyle::default(), LogoFinish::Neon));
    }

    #[test]
    fn garbage_gives_defaults() {
        assert_eq!(parse("not json"), Settings::default());
        assert_eq!(parse("[1, 2]"), Settings::default());
        assert_eq!(parse(""), Settings::default());
    }

    #[test]
    fn equalizer_round_trip() {
        let dir = temp_dir("eq-round-trip");
        let path = dir.join(FILE_NAME);
        let mut settings = Settings { visualizer: false, ..Settings::default() };
        settings.eq.enabled = false;
        settings.eq.target = crate::model::EqTarget::Device;
        settings.eq.gains[0] = 4.5;
        settings.eq.preamp = -3.0;
        settings.eq.preset_id = "user-1".into();
        settings.eq.user_presets.push(crate::model::EqUserPreset { id: "user-1".into(), name: "Mine".into(), gains: settings.eq.gains });
        settings.boosts.insert("Spotify.exe".into(), 1.5);
        save_to(&path, &settings).unwrap();
        assert_eq!(load_from(&path), settings);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"target\": \"device\""), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_equalizer_parts_fall_back_one_by_one() {
        let settings = parse(
            r#"{
                "lyrics": false,
                "eq": {
                    "enabled": "no",
                    "target": "device",
                    "gains": [1, 2, "x", 4],
                    "preamp": -2,
                    "user_presets": [
                        { "id": "user-a", "name": "Kept", "gains": [3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3] },
                        { "id": 5, "name": "Dropped", "gains": [] },
                        "nonsense"
                    ]
                }
            }"#,
        );
        assert!(!settings.lyrics);
        let eq = &settings.eq;
        assert_eq!(eq.enabled, EqSettings::default().enabled);
        assert_eq!(eq.target, crate::model::EqTarget::Device);
        assert_eq!(eq.gains, [1.0, 2.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(eq.preamp, -2.0);
        assert_eq!(eq.user_presets.len(), 1);
        assert_eq!(eq.user_presets[0].name, "Kept");
        assert_eq!(eq.user_presets[0].gains, [3.0; 10]);

        // Not even an object: the default equalizer, the rest kept.
        let settings = parse(r#"{ "eq": 3, "visualizer": false }"#);
        assert_eq!(settings.eq, EqSettings::default());
        assert!(!settings.visualizer);
    }

    #[test]
    fn background_is_tidied() {
        let settings = sanitize(parse(r#"{ "background": " C:\\a b.gif ", "background_dim": 7, "beat_reaction": false }"#));
        assert_eq!((settings.background.as_str(), settings.background_dim, settings.beat_reaction), ("C:\\a b.gif", 0.9, false));
        assert_eq!(sanitize(parse(r#"{ "background": 3 }"#)).background, "");
        let settings = sanitize(parse(r#"{ "background_blur": -3, "background_color": 9, "background_zoom": 0 }"#));
        assert_eq!((settings.background_blur, settings.background_color, settings.background_zoom), (0.0, 2.0, 1.0));
    }

    #[test]
    fn players_are_kept_and_repaired() {
        let settings = parse(r#"{ "players": { "browsers": false, "blocked": ["opera.exe"] } }"#);
        assert!(!settings.players.browsers);
        assert_eq!(settings.players.blocked, ["opera.exe"]);
        let settings = sanitize(parse(r#"{ "players": { "browsers": "no", "allowed": [3, "", "vlc.exe"], "blocked": 1 } }"#));
        assert_eq!(settings.players, PlayerFilter { allowed: vec!["vlc.exe".into()], ..PlayerFilter::default() });
    }

    #[test]
    fn boosts_and_whispers_are_kept_in_range() {
        let settings = parse(r#"{ "boosts": { "a.exe": 1.5, "b.exe": 7, "c.exe": 0.3, "d.exe": "loud" }, "whispering": { "a.exe": 0.6, "b.exe": 4, "c.exe": [] } }"#);
        let settings = sanitize(settings);
        assert_eq!(settings.boosts.len(), 2);
        assert_eq!(settings.boosts["a.exe"], 1.5);
        assert_eq!(settings.boosts["b.exe"], 2.0);
        assert_eq!(settings.whispering.len(), 2);
        assert_eq!(settings.whispering["a.exe"], 0.6);
        assert_eq!(settings.whispering["b.exe"], 1.0);

        let mut odd = Settings::default();
        odd.boosts.insert("x.exe".into(), f32::NAN);
        odd.whispering.insert("x.exe".into(), f32::INFINITY);
        let odd = sanitize(odd);
        assert!(odd.boosts.is_empty());
        assert_eq!(odd.whispering["x.exe"], 1.0);
    }

    #[test]
    fn idle_opacity_is_clamped_on_load() {
        let dir = temp_dir("clamp");
        let path = dir.join(FILE_NAME);
        fs::create_dir_all(&dir).unwrap();
        for (written, expected) in [("0.05", 0.2), ("3", 1.0), ("0.6", 0.6), ("-1", 0.2)] {
            fs::write(&path, format!(r#"{{ "idle_opacity": {written} }}"#)).unwrap();
            assert_eq!(load_from(&path).idle_opacity, expected, "written {written}");
        }
        assert_eq!(sanitize(Settings { idle_opacity: f32::NAN, ..Settings::default() }).idle_opacity, 0.75);
        let _ = fs::remove_dir_all(&dir);
    }
}
