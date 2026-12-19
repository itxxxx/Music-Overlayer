//! The line being sung (lyric-line.tsx): as wide as its box and never wider. A long line wraps
//! onto a second line, split evenly; only one too long for two gets a smaller font, then an
//! ellipsis. A new line rises in as the old one rises out.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{Align, Color32, Galley, Painter, Rect, pos2};

use super::anim::{self, Spring};
use super::fonts::Weight;
use super::paint::{self, Fx, Style, white};

const MAX_LINES: usize = 2;
/// A new line rises 9 points into place over 0.32 s (lyric-line.tsx).
const RISE: f32 = 9.0;
const RISE_TIME: f32 = 0.32;
pub const HOVER_SCALE: f32 = 1.07;

#[derive(Clone, Copy, PartialEq)]
pub enum Variant {
    /// Inside the open card.
    Card,
    /// By the pill, straight on the desktop, no box.
    Floating,
}

/// Font size, the smallest a line too long for two lines may shrink to, and one line's height.
#[derive(Clone, Copy)]
pub struct Size {
    pub base: f32,
    pub min: f32,
    pub height: f32,
}

/// lyric-line.tsx scaledSize.
pub fn scaled(variant: Variant, scale: f32) -> Size {
    let (base, min, height) = match variant {
        Variant::Card => (15.0, 11.5, 24.0),
        Variant::Floating => (17.5, 12.5, 27.0),
    };
    let tenth = |v: f32| (v * scale * 10.0).round() / 10.0;
    Size { base: tenth(base), min: tenth(min), height: (height * scale).round() }
}

/// What a line shows: the words being sung, or a faint status.
#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    pub key: String,
    pub text: String,
    pub faint: bool,
}

/// The current line and the one on its way out.
#[derive(Default)]
pub struct LineAnim {
    current: Option<Line>,
    previous: Option<Line>,
    changed_at: f64,
}

impl LineAnim {
    /// Takes the line to show now; a different key starts the change animation.
    pub fn update(&mut self, line: Option<&Line>, now: f64) {
        let same = match (&self.current, line) {
            (Some(a), Some(b)) => a.key == b.key && a.text == b.text,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let first = self.current.is_none();
        self.previous = self.current.take();
        self.current = line.cloned();
        // The first line after none just appears (its box fades in instead).
        self.changed_at = if first { now - RISE_TIME as f64 } else { now };
    }

    pub fn current(&self) -> Option<&Line> {
        self.current.as_ref()
    }

    pub fn moving(&self, now: f64) -> bool {
        now - self.changed_at < RISE_TIME as f64
    }

    fn progress(&self, now: f64) -> f32 {
        anim::ease_out_quint(((now - self.changed_at) as f32 / RISE_TIME).clamp(0.0, 1.0))
    }
}

/// How a text fits a width.
#[derive(Clone, Copy)]
struct Fit {
    size: f32,
    rows: usize,
    wrap: f32,
}

/// Fits are worked out once per text and width; laying the line out again is then a cache hit.
#[derive(Default)]
pub struct FitCache {
    fits: HashMap<(String, u32, u32), Fit>,
}

impl FitCache {
    /// The galley for `text` fitted into `width`, and how many rows it takes.
    pub fn layout(&mut self, painter: &Painter, text: &str, size: Size, width: f32) -> (Arc<Galley>, usize) {
        let room = (width - 8.0).max(1.0);
        let key = (text.to_owned(), size.base.to_bits(), room.to_bits());
        let fit = match self.fits.get(&key) {
            Some(fit) => *fit,
            None => {
                let fit = fit(painter, text, size, room);
                if self.fits.len() > 64 {
                    self.fits.clear();
                }
                self.fits.insert(key, fit);
                fit
            }
        };
        let style = style(fit.size, size.height);
        let galley = if fit.rows == 1 {
            paint::truncated(painter, text, style, room, Align::Center)
        } else {
            paint::wrapped(painter, text, style, fit.wrap, MAX_LINES, Align::Center)
        };
        (galley, fit.rows)
    }
}

fn style(size: f32, line_height: f32) -> Style {
    Style::new(size, Weight::Extrabold, line_height).tracking(-0.01)
}

fn fit(painter: &Painter, text: &str, size: Size, room: f32) -> Fit {
    let one = paint::line(painter, text, style(size.base, size.height));
    if one.size().x <= room {
        return Fit { size: size.base, rows: 1, wrap: room };
    }
    // Two lines at the normal size; smaller only while that still overflows.
    let rows_at = |font: f32, width: f32| {
        let galley = paint::wrapped(painter, text, style(font, size.height), width, usize::MAX, Align::Center);
        galley.rows.len()
    };
    let mut font = size.base;
    while font > size.min && rows_at(font, room) > MAX_LINES {
        font = (((font - 0.5) * 10.0).round() / 10.0).max(size.min);
    }
    // Balanced: the narrowest width that still takes two lines, so the second isn't a lone word.
    let (mut lo, mut hi) = (room * 0.5, room);
    if rows_at(font, hi) <= MAX_LINES {
        for _ in 0..7 {
            let mid = (lo + hi) / 2.0;
            if rows_at(font, mid) <= MAX_LINES { hi = mid } else { lo = mid }
        }
    }
    Fit { size: font, rows: MAX_LINES, wrap: hi.ceil() + 1.0 }
}

/// Everything about how a line is drawn this frame.
pub struct Look {
    pub variant: Variant,
    /// The box: its top-left, width and (animated) height.
    pub rect: Rect,
    pub size: Size,
    pub hovered: bool,
    pub hover_scale: f32,
    pub tint: Color32,
    pub alpha: f32,
}

/// Draws the current line rising in and the previous one rising out, centred in the box.
pub fn paint_line(painter: &Painter, cache: &mut FitCache, anim: &LineAnim, look: &Look, now: f64) {
    let p = anim.progress(now);
    let parts = [(anim.previous.as_ref(), -RISE * p, 1.0 - p), (anim.current.as_ref(), RISE * (1.0 - p), p)];
    let center = look.rect.center();
    for (line, dy, alpha) in parts {
        let Some(line) = line else { continue };
        if alpha <= 0.001 {
            continue;
        }
        let (galley, _) = cache.layout(painter, &line.text, look.size, look.rect.width());
        let color = if line.faint {
            white(0.45)
        } else if look.hovered {
            white(1.0)
        } else if look.variant == Variant::Floating {
            white(0.93)
        } else {
            white(0.85)
        };
        let color = paint::with_alpha(color, alpha * look.alpha);
        let pos = pos2(center.x, center.y - galley.size().y / 2.0 + dy);
        let shadows: Vec<paint::Shade> = match (look.variant, look.hovered) {
            (Variant::Floating, false) => paint::floating_shadow().to_vec(),
            (Variant::Floating, true) => {
                let mut s = vec![paint::floating_shadow()[0]];
                s.extend(paint::glow(look.tint, 1.0));
                s
            }
            (Variant::Card, true) => paint::glow(look.tint, 0.55).to_vec(),
            (Variant::Card, false) => Vec::new(),
        };
        paint::text(painter, &galley, pos, color, Fx { scale: look.hover_scale, pivot: center, fade: None, shadows: &shadows });
    }
}

/// How many rows the current line takes (for its box's height).
pub fn rows(painter: &Painter, cache: &mut FitCache, anim: &LineAnim, size: Size, width: f32) -> usize {
    anim.current().map_or(1, |line| cache.layout(painter, &line.text, size, width).1)
}

/// The box grows to a second line and back without a bounce (lyric-line.tsx GROW).
pub fn grow_spring(height: f32) -> Spring {
    Spring::new(height, (380.0, 36.0, 1.0))
}
