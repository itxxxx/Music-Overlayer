//! Manrope, the Electron app's font, embedded as TTF (converted from @fontsource-variable/manrope's
//! WOFF2 subsets, which egui can't read). It's a variable font: each weight the UI uses is the
//! same data with its "wght" axis set. Characters Manrope lacks (Japanese, Korean, symbols...)
//! come from Windows' own fonts, loaded only once a text needs them.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, FontData, FontDefinitions, FontFamily, FontId, FontInsert, FontTweak, InsertFontFamily,
    epaint::text::{FallbackRequest, FontPriority, FontProvider, VariationCoords},
};

const SUBSETS: [(&str, &[u8]); 6] = [
    ("latin", include_bytes!("../../assets/fonts/manrope-latin.ttf")),
    ("latin-ext", include_bytes!("../../assets/fonts/manrope-latin-ext.ttf")),
    ("vietnamese", include_bytes!("../../assets/fonts/manrope-vietnamese.ttf")),
    ("cyrillic", include_bytes!("../../assets/fonts/manrope-cyrillic.ttf")),
    ("cyrillic-ext", include_bytes!("../../assets/fonts/manrope-cyrillic-ext.ttf")),
    ("greek", include_bytes!("../../assets/fonts/manrope-greek.ttf")),
];

/// The weights in use (Tailwind's font-medium, semibold, bold, extrabold).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Weight {
    Medium,
    Semibold,
    Bold,
    Extrabold,
}

impl Weight {
    const ALL: [Weight; 4] = [Weight::Medium, Weight::Semibold, Weight::Bold, Weight::Extrabold];

    fn name(self) -> &'static str {
        match self {
            Weight::Medium => "manrope-500",
            Weight::Semibold => "manrope-600",
            Weight::Bold => "manrope-700",
            Weight::Extrabold => "manrope-800",
        }
    }

    fn value(self) -> f32 {
        match self {
            Weight::Medium => 500.0,
            Weight::Semibold => 600.0,
            Weight::Bold => 700.0,
            Weight::Extrabold => 800.0,
        }
    }

    pub fn family(self) -> FontFamily {
        FontFamily::Name(self.name().into())
    }
}

pub fn font(size: f32, weight: Weight) -> FontId {
    FontId::new(size, weight.family())
}

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    // egui's own fonts stay as the last resort (they have a few symbols Manrope lacks).
    let builtin: Vec<String> = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    for weight in Weight::ALL {
        let mut chain = Vec::new();
        for (subset, bytes) in SUBSETS {
            let name = format!("{}-{subset}", weight.name());
            let tweak = FontTweak { coords: VariationCoords::new([(b"wght", weight.value())]), ..Default::default() };
            defs.font_data.insert(name.clone(), Arc::new(FontData::from_static(bytes).tweak(tweak)));
            chain.push(name);
        }
        chain.extend(builtin.iter().cloned());
        defs.families.insert(weight.family(), chain);
    }
    // Anything drawn with egui's default style gets Manrope too.
    let semibold = defs.families[&Weight::Semibold.family()].clone();
    defs.families.insert(FontFamily::Proportional, semibold);
    ctx.set_fonts(defs);
    ctx.add_font_provider(Arc::new(SystemFallback::default()));
}

/// Finds a Windows font for a character none of the embedded fonts has.
#[derive(Default)]
struct SystemFallback {
    loaded: Mutex<HashSet<&'static str>>,
}

impl FontProvider for SystemFallback {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
        let mut loaded = self.loaded.lock().ok()?;
        for file in candidates(c) {
            if loaded.contains(file) {
                continue;
            }
            let Ok(bytes) = std::fs::read(dir.join(file)) else { continue };
            loaded.insert(file);
            // One font serves every weight (Windows' CJK fonts aren't variable).
            let families = Weight::ALL
                .iter()
                .map(|w| w.family())
                .chain([FontFamily::Proportional])
                .map(|family| InsertFontFamily { family, priority: FontPriority::Lowest })
                .collect();
            return Some(FontInsert::new(file, FontData::from_owned(bytes), families));
        }
        None
    }
}

/// Windows fonts likely to have `c`, best first.
fn candidates(c: char) -> &'static [&'static str] {
    match c as u32 {
        // Kana, and the CJK ideographs and punctuation (Japanese lyrics are the most common).
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => &["YuGothM.ttc", "msgothic.ttc"],
        0x3000..=0x303F | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF => {
            &["YuGothM.ttc", "msyh.ttc", "msgothic.ttc", "simsun.ttc"]
        }
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &["malgun.ttf"],
        0x0900..=0x0DFF => &["Nirmala.ttf"],
        0x0E00..=0x0E7F => &["LeelawUI.ttf", "tahoma.ttf"],
        0x2000..=0x2BFF => &["seguisym.ttf", "segoeui.ttf"],
        0x1F000..=0x1FAFF => &["seguiemj.ttf", "seguisym.ttf"],
        _ => &["segoeui.ttf", "seguisym.ttf", "arial.ttf"],
    }
}
