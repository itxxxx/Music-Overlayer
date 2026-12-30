//! Equalizer bands, presets and the curve they make, as in the Electron app's shared/eq.ts:
//! the same numbers, so a curve set in either app sounds the same and Equalizer APO gets the
//! same file.
// Everything eq.ts exports is here for the UI, whether or not it uses it yet.
#![allow(dead_code)]
use crate::model::{EqSettings, EqUserPreset};

/// Centre frequencies (Hz) of the 10 bands.
pub const BANDS: [f32; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
/// Q of every peaking filter: roughly one octave wide, so neighbouring bands blend smoothly.
pub const Q: f32 = 1.41;
/// The same Q in f64: 1.41f32 widened isn't exactly 1.41, and the curve math is done in f64.
pub const Q64: f64 = 1.41;
pub const MIN_DB: f32 = -12.0;
pub const MAX_DB: f32 = 12.0;
pub const PREAMP_MIN_DB: f32 = -12.0;
pub const PREAMP_MAX_DB: f32 = 6.0;
/// Longest name for a saved preset, in characters.
pub const PRESET_NAME_MAX: usize = 40;
/// Most saved presets kept, and longest ids, when reading settings.
pub const USER_PRESETS_MAX: usize = 24;
pub const ID_MAX: usize = 40;
/// The sample rate the drawn curve and the automatic headroom are worked out for.
pub const CURVE_SAMPLE_RATE: f64 = 48000.0;

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub gains: [f32; 10],
}

pub const PRESETS: &[Preset] = &[
    Preset { id: "flat", name: "Flat", gains: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] },
    Preset { id: "bass-boost", name: "Bass boost", gains: [6.0, 5.5, 4.5, 2.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0] },
    Preset { id: "bass-cut", name: "Less bass", gains: [-6.0, -5.0, -3.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] },
    Preset { id: "treble-boost", name: "Treble boost", gains: [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 2.0, 4.0, 5.5, 6.0] },
    Preset { id: "vocal", name: "Vocal", gains: [-2.0, -2.5, -1.5, 0.5, 2.5, 3.5, 3.5, 2.5, 1.0, 0.0] },
    Preset { id: "rock", name: "Rock", gains: [5.0, 4.0, 2.5, -0.5, -1.5, -0.5, 1.5, 3.0, 4.0, 4.5] },
    Preset { id: "pop", name: "Pop", gains: [-1.0, 1.0, 2.5, 3.5, 3.0, 0.5, -0.5, -0.5, 1.0, 1.5] },
    Preset { id: "electronic", name: "Electronic", gains: [5.0, 4.5, 1.5, 0.0, -1.5, 1.0, 0.5, 2.0, 4.0, 5.0] },
    Preset { id: "hip-hop", name: "Hip-hop", gains: [5.0, 4.5, 2.0, 2.5, -0.5, -1.0, 1.0, -0.5, 1.5, 2.5] },
    Preset { id: "jazz", name: "Jazz", gains: [3.0, 2.0, 1.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0] },
    Preset { id: "classical", name: "Classical", gains: [4.0, 3.0, 2.0, 1.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0] },
    Preset { id: "acoustic", name: "Acoustic", gains: [3.0, 3.0, 2.0, 1.0, 1.5, 1.5, 2.5, 3.0, 2.5, 1.5] },
    Preset { id: "loudness", name: "Loudness", gains: [6.0, 4.0, 0.0, 0.0, -1.5, 0.0, -1.0, -2.0, 3.5, 1.5] },
    Preset { id: "laptop", name: "Laptop speakers", gains: [-4.0, -2.0, 1.0, 2.5, 2.0, 1.0, 1.5, 2.5, 3.0, 2.0] },
];

/// The settings a first run starts with (the same as EqSettings::default()).
pub fn default_eq() -> EqSettings {
    EqSettings::default()
}

pub fn clamp(value: f32, min: f32, max: f32) -> f32 {
    value.max(min).min(max)
}

fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// JavaScript's Math.round: halves go up (towards +infinity), unlike Rust's round().
pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// To the nearest half dB, as the sliders step.
pub fn round_half(value: f32) -> f32 {
    (js_round(value as f64 * 2.0) / 2.0) as f32
}

/// A preset name as typed, tidied up: control characters made spaces, runs of white space made
/// one, trimmed, cut to PRESET_NAME_MAX characters. `fallback` when nothing is left.
pub fn tidy_preset_name(name: &str, fallback: &str) -> String {
    let spaced: String = name.chars().map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c }).collect();
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    // Whole characters, so an emoji at the end isn't split in half.
    let cut: String = collapsed.chars().take(PRESET_NAME_MAX).collect();
    let cut = cut.trim();
    if cut.is_empty() { fallback.to_string() } else { cut.to_string() }
}

/// "My preset N" with the next free number, for a preset saved without a name.
pub fn default_preset_name(user_presets: &[EqUserPreset]) -> String {
    let highest = user_presets
        .iter()
        .filter_map(|p| p.name.strip_prefix("My preset "))
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map(|n| n.parse::<u64>().unwrap_or(0))
        .max()
        .unwrap_or(0);
    format!("My preset {}", highest.saturating_add(1))
}

/// Every gain in range and on a half-dB step; anything unreadable is 0.
pub fn sanitize_gains(gains: &[f32; 10]) -> [f32; 10] {
    gains.map(|g| round_half(clamp(finite(g, 0.0), MIN_DB, MAX_DB)))
}

fn cut_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Most apps equalized at once.
pub const APPS_MAX: usize = 16;

/// Lower case, each once, nothing empty.
fn tidy_apps(apps: Vec<String>) -> Vec<String> {
    let mut tidy: Vec<String> = Vec::new();
    for app in apps {
        let app = app.trim().to_lowercase();
        if !app.is_empty() && app.len() < 300 && !tidy.contains(&app) {
            tidy.push(app);
        }
    }
    tidy.truncate(APPS_MAX);
    tidy
}

/// Puts anything read from disk back in range.
pub fn sanitize(eq: EqSettings) -> EqSettings {
    let user_presets = eq
        .user_presets
        .into_iter()
        .take(USER_PRESETS_MAX)
        .map(|p| EqUserPreset {
            id: cut_chars(&p.id, ID_MAX),
            name: tidy_preset_name(&p.name, "My preset"),
            gains: sanitize_gains(&p.gains),
        })
        .collect();
    EqSettings {
        enabled: eq.enabled,
        target: eq.target,
        apps: tidy_apps(eq.apps),
        gains: sanitize_gains(&eq.gains),
        preamp: round_half(clamp(finite(eq.preamp, 0.0), PREAMP_MIN_DB, PREAMP_MAX_DB)),
        preset_id: cut_chars(&eq.preset_id, ID_MAX),
        user_presets,
    }
}

/// Coefficients (b0, b1, b2, a0, a1, a2), not normalised, of an RBJ-cookbook peaking filter:
/// the same filter as Web Audio's "peaking" and Equalizer APO's "PK".
pub fn peaking_coefficients(centre: f64, gain_db: f64, q: f64, sample_rate: f64) -> [f64; 6] {
    let a = 10f64.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * centre / sample_rate;
    let alpha = w0.sin() / (2.0 * q);
    let cos_w0 = w0.cos();
    [1.0 + alpha * a, -2.0 * cos_w0, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos_w0, 1.0 - alpha / a]
}

/// Magnitude (dB) at `freq` of one peaking filter.
pub fn peaking_response_db(freq: f64, centre: f64, gain_db: f64, q: f64, sample_rate: f64) -> f64 {
    if gain_db == 0.0 {
        return 0.0;
    }
    let [b0, b1, b2, a0, a1, a2] = peaking_coefficients(centre, gain_db, q, sample_rate);
    let w = 2.0 * std::f64::consts::PI * freq / sample_rate;
    let (s1, c1) = w.sin_cos();
    let (s2, c2) = (2.0 * w).sin_cos();
    let num_re = b0 + b1 * c1 + b2 * c2;
    let num_im = -(b1 * s1 + b2 * s2);
    let den_re = a0 + a1 * c1 + a2 * c2;
    let den_im = -(a1 * s1 + a2 * s2);
    10.0 * ((num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im)).log10()
}

fn response_db_f64(freq: f64, gains: &[f32; 10]) -> f64 {
    BANDS
        .iter()
        .zip(gains)
        .map(|(&centre, &gain)| peaking_response_db(freq, centre as f64, gain as f64, Q64, CURVE_SAMPLE_RATE))
        .sum()
}

/// The curve's gain (dB) at `freq` with these band gains, without the preamp.
pub fn response_db(freq: f32, gains: &[f32; 10]) -> f32 {
    response_db_f64(freq as f64, gains) as f32
}

/// `count` log-spaced frequencies from `min` to `max`, both included.
pub fn log_frequencies(count: usize, min: f64, max: f64) -> Vec<f64> {
    let ratio = (max / min).ln();
    (0..count)
        .map(|i| if count < 2 { min } else { min * (ratio * i as f64 / (count - 1) as f64).exp() })
        .collect()
}

/// Highest boost (dB, at least 0) anywhere from 20 Hz to 20 kHz: overlapping bands can add up
/// past a single slider.
pub fn peak_boost_db(gains: &[f32; 10]) -> f64 {
    thread_local! {
        static PROBES: Vec<f64> = log_frequencies(160, 20.0, 20000.0);
    }
    PROBES.with(|probes| probes.iter().fold(0.0f64, |peak, &f| peak.max(response_db_f64(f, gains))))
}

/// The automatic headroom (dB, 0 or less): enough to keep the curve's highest boost from clipping.
pub fn headroom_db(gains: &[f32; 10]) -> f32 {
    (-peak_boost_db(gains)) as f32
}

/// The preamp actually applied: the user's preamp plus the automatic headroom, to 0.1 dB.
pub fn effective_preamp_db(eq: &EqSettings) -> f32 {
    let total = eq.preamp as f64 - peak_boost_db(&eq.gains);
    (js_round(total * 10.0) / 10.0) as f32
}

/// "1k", "16k", "500": a band's label.
pub fn format_band(freq: f32) -> String {
    if freq >= 1000.0 { format!("{}k", freq / 1000.0) } else { format!("{}", freq) }
}

/// The name of the preset in use, or "Custom".
pub fn preset_name(eq: &EqSettings) -> String {
    if let Some(p) = PRESETS.iter().find(|p| p.id == eq.preset_id) {
        return p.name.to_string();
    }
    match eq.user_presets.iter().find(|p| p.id == eq.preset_id) {
        Some(p) => p.name.clone(),
        None => "Custom".into(),
    }
}

fn same_gains(a: &[f32; 10], b: &[f32; 10]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

/// The id of the preset whose bands match the current curve (the named one first), or "custom".
pub fn matching_preset(eq: &EqSettings) -> String {
    let all = PRESETS.iter().map(|p| (p.id, &p.gains)).chain(eq.user_presets.iter().map(|p| (p.id.as_str(), &p.gains)));
    let named = all.clone().find(|(id, _)| *id == eq.preset_id);
    if let Some((id, gains)) = named {
        if same_gains(gains, &eq.gains) {
            return id.to_string();
        }
    }
    all.into_iter().find(|(_, gains)| same_gains(gains, &eq.gains)).map(|(id, _)| id.to_string()).unwrap_or_else(|| "custom".into())
}

/// Written in Equalizer APO's file while the music-only mode is on.
pub const MUSIC_ONLY_NOTE: &str =
    "Music Overlayer is in \"Music only\" mode: it equalizes just the music app, so this file stays flat.";

/// Text of Equalizer APO's include file. `bypass` says why it's flat although the equalizer is
/// on (the music-only mode, say).
pub fn apo_config_text(eq: &EqSettings, preset_name: &str, bypass: Option<&str>) -> String {
    let mut lines = vec![
        "# Music Overlayer equalizer".to_string(),
        "# Written automatically by Music Overlayer. Changes made here will be overwritten.".to_string(),
        format!("# Preset: {preset_name}"),
        String::new(),
    ];
    if !eq.enabled {
        lines.push("# Equalizer is switched off in Music Overlayer.".into());
    } else if let Some(reason) = bypass.filter(|r| !r.is_empty()) {
        let one_line = collapse_line_breaks(reason);
        lines.push(format!("# {}", cut_utf16(&one_line, 160)));
    } else {
        lines.push(format!("Preamp: {:.1} dB", effective_preamp_db(eq)));
        for (i, (&freq, &gain)) in BANDS.iter().zip(&eq.gains).enumerate() {
            if gain == 0.0 {
                continue;
            }
            lines.push(format!("Filter {}: ON PK Fc {} Hz Gain {:.1} dB Q {:.2}", i + 1, freq as i64, gain, Q64));
        }
    }
    lines.join("\r\n") + "\r\n"
}

/// Runs of line breaks made one space, as the TS regex /[\r\n]+/g does.
fn collapse_line_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_break = false;
    for c in text.chars() {
        if c == '\r' || c == '\n' {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
        } else {
            out.push(c);
            in_break = false;
        }
    }
    out
}

/// The first `max` UTF-16 units (JavaScript's slice), without splitting a character.
fn cut_utf16(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..i];
        }
    }
    text
}

/// Slopes at each point of a monotone cubic through evenly spaced points (Fritsch-Carlson), for
/// drawing the curve through the sliders: flat at a peak, a dip or a level stretch and at both
/// ends, and never steep enough to overshoot.
pub fn monotone_slopes(ys: &[f32], gap: f32) -> Vec<f32> {
    let n = ys.len();
    let mut slopes = vec![0.0; n];
    if n < 3 || gap <= 0.0 {
        return slopes;
    }
    let secants: Vec<f32> = ys.windows(2).map(|w| (w[1] - w[0]) / gap).collect();
    for i in 1..n - 1 {
        let (before, after) = (secants[i - 1], secants[i]);
        slopes[i] = if before * after <= 0.0 { 0.0 } else { 2.0 * before * after / (before + after) };
    }
    slopes
}

/// How much louder these gains make the bass against the rest of the sound (1: not at all).
pub fn bass_lift(gains: &[f32; 10]) -> f32 {
    let mean = |gains: &[f32]| gains.iter().sum::<f32>() / gains.len() as f32;
    10f32.powf((mean(&gains[..3]) - mean(&gains[3..8])) / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::EqTarget;

    fn preset(id: &str) -> [f32; 10] {
        PRESETS.iter().find(|p| p.id == id).unwrap().gains
    }

    #[test]
    fn fourteen_presets_with_unique_ids() {
        assert_eq!(PRESETS.len(), 14);
        for (i, p) in PRESETS.iter().enumerate() {
            assert!(PRESETS[i + 1..].iter().all(|q| q.id != p.id));
        }
    }

    // Expected values worked out with the TypeScript formulas in node.
    #[test]
    fn response_matches_typescript() {
        let rock = preset("rock");
        let cases = [(20.0, 2.014_252), (32.0, 5.828_882), (1000.0, -0.356_694), (3000.0, 2.625_125), (16000.0, 4.813_795)];
        for (f, want) in cases {
            let got = response_db(f, &rock);
            assert!((got - want).abs() < 1e-4, "{f} Hz: {got} vs {want}");
        }
        assert_eq!(response_db(1000.0, &[0.0; 10]), 0.0);
        let single = peaking_response_db(1000.0, 1000.0, 6.0, Q64, 48000.0);
        assert!((single - 6.0).abs() < 1e-9);
    }

    #[test]
    fn headroom_matches_typescript() {
        assert!((peak_boost_db(&preset("bass-boost")) - 7.625_844).abs() < 1e-4);
        assert!((peak_boost_db(&preset("rock")) - 5.843_720).abs() < 1e-4);
        assert_eq!(peak_boost_db(&preset("bass-cut")), 0.0);
        assert_eq!(headroom_db(&[0.0; 10]), 0.0);
        let eq = EqSettings { gains: preset("bass-boost"), preamp: 1.5, ..EqSettings::default() };
        assert_eq!(effective_preamp_db(&eq), -6.1);
        let eq = EqSettings { gains: preset("vocal"), preamp: 0.0, ..EqSettings::default() };
        assert_eq!(effective_preamp_db(&eq), -4.7);
    }

    #[test]
    fn config_text_matches_typescript() {
        let eq = EqSettings { gains: preset("rock"), preset_id: "rock".into(), ..EqSettings::default() };
        let text = apo_config_text(&eq, &preset_name(&eq), None);
        let want = "# Music Overlayer equalizer\r\n\
# Written automatically by Music Overlayer. Changes made here will be overwritten.\r\n\
# Preset: Rock\r\n\
\r\n\
Preamp: -5.8 dB\r\n\
Filter 1: ON PK Fc 32 Hz Gain 5.0 dB Q 1.41\r\n\
Filter 2: ON PK Fc 64 Hz Gain 4.0 dB Q 1.41\r\n\
Filter 3: ON PK Fc 125 Hz Gain 2.5 dB Q 1.41\r\n\
Filter 4: ON PK Fc 250 Hz Gain -0.5 dB Q 1.41\r\n\
Filter 5: ON PK Fc 500 Hz Gain -1.5 dB Q 1.41\r\n\
Filter 6: ON PK Fc 1000 Hz Gain -0.5 dB Q 1.41\r\n\
Filter 7: ON PK Fc 2000 Hz Gain 1.5 dB Q 1.41\r\n\
Filter 8: ON PK Fc 4000 Hz Gain 3.0 dB Q 1.41\r\n\
Filter 9: ON PK Fc 8000 Hz Gain 4.0 dB Q 1.41\r\n\
Filter 10: ON PK Fc 16000 Hz Gain 4.5 dB Q 1.41\r\n";
        assert_eq!(text, want);

        let off = EqSettings { enabled: false, ..eq.clone() };
        assert!(apo_config_text(&off, "Rock", None).ends_with("\r\n\r\n# Equalizer is switched off in Music Overlayer.\r\n"));
        let bypassed = apo_config_text(&eq, "Rock", Some("line one\r\n\nline two"));
        assert!(bypassed.ends_with("\r\n\r\n# line one line two\r\n"));
        assert!(!bypassed.contains("Filter"));
        let flat = apo_config_text(&EqSettings::default(), "Flat", None);
        assert!(flat.ends_with("Preamp: 0.0 dB\r\n"));
    }

    #[test]
    fn sanitizing() {
        let raw = EqSettings {
            enabled: false,
            target: EqTarget::Device,
            apps: vec!["Opera.exe".into(), " opera.exe".into(), String::new()],
            gains: [13.0, -20.0, f32::NAN, 1.24, 1.25, -1.25, 0.74, f32::INFINITY, 2.0, -0.2],
            preamp: 9.0,
            preset_id: "x".repeat(50),
            user_presets: (0..30)
                .map(|i| EqUserPreset { id: format!("user-{i}"), name: "  a\tb\u{1}  ".into(), gains: [99.0; 10] })
                .collect(),
        };
        let eq = sanitize(raw);
        assert_eq!(eq.gains, [12.0, -12.0, 0.0, 1.0, 1.5, -1.0, 0.5, 0.0, 2.0, 0.0]);
        assert_eq!(eq.preamp, 6.0);
        assert_eq!(eq.preset_id.len(), 40);
        assert_eq!(eq.user_presets.len(), 24);
        assert_eq!(eq.user_presets[0].name, "a b");
        assert_eq!(eq.user_presets[0].gains, [12.0; 10]);
        assert!(!eq.enabled);
        assert_eq!(eq.target, EqTarget::Device);
        assert_eq!(eq.apps, ["opera.exe"]);
        assert_eq!(sanitize(EqSettings { preamp: -13.0, ..EqSettings::default() }).preamp, -12.0);
    }

    #[test]
    fn preset_names() {
        assert_eq!(tidy_preset_name("   ", "Fallback"), "Fallback");
        assert_eq!(tidy_preset_name(" My\n\n  mix ", "x"), "My mix");
        let long: String = "é".repeat(50);
        assert_eq!(tidy_preset_name(&long, "x").chars().count(), PRESET_NAME_MAX);
        let emoji = format!("{}🎵🎵", "a".repeat(39));
        assert_eq!(tidy_preset_name(&emoji, "x"), format!("{}🎵", "a".repeat(39)));

        let user = |id: &str, name: &str| EqUserPreset { id: id.into(), name: name.into(), gains: [1.0; 10] };
        assert_eq!(default_preset_name(&[]), "My preset 1");
        assert_eq!(default_preset_name(&[user("a", "My preset 3"), user("b", "Mine"), user("c", "My preset x")]), "My preset 4");

        let mut eq = EqSettings { user_presets: vec![user("user-1", "Mine")], ..EqSettings::default() };
        assert_eq!(preset_name(&eq), "Flat");
        eq.preset_id = "user-1".into();
        assert_eq!(preset_name(&eq), "Mine");
        eq.preset_id = "gone".into();
        assert_eq!(preset_name(&eq), "Custom");
    }

    #[test]
    fn matching_presets() {
        let mut eq = EqSettings { gains: preset("jazz"), preset_id: "custom".into(), ..EqSettings::default() };
        assert_eq!(matching_preset(&eq), "jazz");
        eq.gains[0] = 0.5;
        assert_eq!(matching_preset(&eq), "custom");
        // A user preset with the same bands as a built-in one wins when it's the one chosen.
        eq.user_presets.push(EqUserPreset { id: "user-1".into(), name: "Same".into(), gains: preset("rock") });
        eq.gains = preset("rock");
        eq.preset_id = "user-1".into();
        assert_eq!(matching_preset(&eq), "user-1");
        eq.preset_id = "flat".into();
        assert_eq!(matching_preset(&eq), "rock");
    }

    #[test]
    fn labels_and_slopes() {
        assert_eq!(format_band(500.0), "500");
        assert_eq!(format_band(1000.0), "1k");
        assert_eq!(format_band(16000.0), "16k");
        assert_eq!(monotone_slopes(&[0.0, 1.0, 0.0], 1.0), vec![0.0, 0.0, 0.0]);
        let s = monotone_slopes(&[0.0, 1.0, 3.0, 3.0], 1.0);
        assert!((s[1] - 4.0 / 3.0).abs() < 1e-6 && s[2] == 0.0);
        let f = log_frequencies(3, 20.0, 20000.0);
        assert!((f[1] - 632.455_532).abs() < 1e-5 && (f[2] - 20000.0).abs() < 1e-9);
    }
}
