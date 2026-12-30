//! Drawing helpers: text in the app's styles (with the shadows, fades and scaling CSS gives the
//! Electron app for free), lucide-style icons and textured rounded rects.

use std::cell::Cell;
use std::sync::Arc;

use eframe::egui::{
    Align, Color32, CornerRadius, Galley, Painter, Pos2, Rect, Shape, Stroke, TextureId, Vec2,
    epaint::{RectShape, TextShape},
    pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    vec2,
};

use super::fonts::{Weight, font};

thread_local! {
    static INK: Cell<f32> = const { Cell::new(0.0) };
}

/// On a light surface (1; 0 is a dark one) `white` is a dark ink and `black` is white, so what's
/// written for dark surfaces can be read there too. Lasts as long as what's returned is kept.
pub fn ink(dark: f32) -> Ink {
    Ink(INK.replace(dark))
}

pub struct Ink(f32);

impl Drop for Ink {
    fn drop(&mut self) {
        INK.set(self.0);
    }
}

/// White at a Tailwind-style opacity (`text-white/55` is `white(0.55)`), or ink on a light surface.
pub fn white(alpha: f32) -> Color32 {
    let alpha = alpha.clamp(0.0, 1.0);
    let dark = INK.get();
    if dark > 0.0 {
        // Faint text is harder to read in ink than in white: it gets stronger, faint fills don't.
        let text = ((alpha - 0.15) / 0.2).clamp(0.0, 1.0);
        let alpha = alpha + 0.6 * alpha * (1.0 - alpha) * text * dark;
        return with_alpha(Color32::WHITE.lerp_to_gamma(Color32::from_rgb(18, 18, 18), dark), alpha);
    }
    Color32::from_white_alpha((alpha * 255.0).round() as u8)
}

pub fn black(alpha: f32) -> Color32 {
    let dark = INK.get();
    if dark > 0.0 {
        return with_alpha(Color32::BLACK.lerp_to_gamma(Color32::WHITE, dark), alpha);
    }
    Color32::from_black_alpha((alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// A light colour for text, darkened on a light surface.
pub fn readable(color: Color32) -> Color32 {
    let keep = 1.0 - 0.7 * INK.get();
    let [r, g, b, a] = color.to_array();
    let dim = |v: u8| (f32::from(v) * keep).round() as u8;
    Color32::from_rgba_premultiplied(dim(r), dim(g), dim(b), a)
}

pub fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    color.gamma_multiply(alpha.clamp(0.0, 1.0))
}

/// One piece of text to lay out.
#[derive(Clone, Copy)]
pub struct Style {
    pub size: f32,
    pub weight: Weight,
    /// CSS line-height, in points.
    pub line_height: f32,
    /// letter-spacing, in em.
    pub tracking: f32,
}

impl Style {
    pub const fn new(size: f32, weight: Weight, line_height: f32) -> Style {
        Style { size, weight, line_height, tracking: 0.0 }
    }

    pub const fn tracking(mut self, em: f32) -> Style {
        self.tracking = em;
        self
    }
}

fn job(text: &str, style: Style, wrap: TextWrapping, halign: Align) -> LayoutJob {
    let format = TextFormat {
        font_id: font(style.size, style.weight),
        line_height: Some(style.line_height),
        extra_letter_spacing: style.tracking * style.size,
        color: Color32::PLACEHOLDER,
        valign: Align::Center,
        ..Default::default()
    };
    let mut job = LayoutJob::single_section(text.to_owned(), format);
    job.wrap = wrap;
    job.halign = halign;
    job
}

/// One line, no wrapping.
pub fn line(painter: &Painter, text: &str, style: Style) -> Arc<Galley> {
    painter.layout_job(job(text, style, TextWrapping::no_max_width(), Align::LEFT))
}

/// One line cut with an ellipsis at `width` (Tailwind's `truncate`).
pub fn truncated(painter: &Painter, text: &str, style: Style, width: f32, halign: Align) -> Arc<Galley> {
    let wrap = TextWrapping { max_width: width.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    painter.layout_job(job(text, style, wrap, halign))
}

/// Wrapped at `width`, at most `max_rows` rows, the last one ellipsed.
pub fn wrapped(painter: &Painter, text: &str, style: Style, width: f32, max_rows: usize, halign: Align) -> Arc<Galley> {
    let wrap = TextWrapping { max_width: width.max(1.0), max_rows, break_anywhere: false, overflow_character: Some('…') };
    painter.layout_job(job(text, style, wrap, halign))
}

/// A soft shadow under text, approximated by copies of the glyphs (egui can't blur): one
/// offset copy, or a ring of copies `spread` away for a halo.
#[derive(Clone, Copy)]
pub struct Shade {
    pub offset: Vec2,
    pub spread: f32,
    pub color: Color32,
}

/// `0 1px 2px rgb(0 0 0 / 0.85), 0 0 10px rgb(0 0 0 / 0.55)`: the floating line.
pub fn floating_shadow() -> [Shade; 2] {
    [
        Shade { offset: vec2(0.0, 1.0), spread: 0.8, color: black(0.55) },
        Shade { offset: Vec2::ZERO, spread: 2.2, color: black(0.16) },
    ]
}

/// The lyrics view without its card: readable white text on anything.
pub fn see_through_shadow() -> [Shade; 3] {
    [
        Shade { offset: vec2(0.0, 1.0), spread: 0.8, color: black(0.6) },
        Shade { offset: Vec2::ZERO, spread: 1.8, color: black(0.22) },
        Shade { offset: Vec2::ZERO, spread: 3.5, color: black(0.08) },
    ]
}

/// A coloured glow (the hover glow, the sung line's glow in the lyrics view).
pub fn glow(color: Color32, alpha: f32) -> [Shade; 2] {
    [
        Shade { offset: Vec2::ZERO, spread: 2.5, color: with_alpha(color, alpha * 0.12) },
        Shade { offset: Vec2::ZERO, spread: 5.0, color: with_alpha(color, alpha * 0.05) },
    ]
}

/// Where text fades out near the edges of a box (CSS mask-image with a linear gradient).
#[derive(Clone, Copy)]
pub struct Fade {
    pub rect: Rect,
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

impl Fade {
    fn alpha(&self, p: Pos2) -> f32 {
        let edge = |d: f32, len: f32| if len <= 0.0 { 1.0 } else { (d / len).clamp(0.0, 1.0) };
        edge(p.y - self.rect.top(), self.top)
            * edge(self.rect.bottom() - p.y, self.bottom)
            * edge(p.x - self.rect.left(), self.left)
            * edge(self.rect.right() - p.x, self.right)
    }
}

/// How to draw a galley beyond its plain colour.
#[derive(Clone, Copy)]
pub struct Fx<'a> {
    /// Scale about `pivot` (CSS transform: scale()).
    pub scale: f32,
    pub pivot: Pos2,
    pub fade: Option<Fade>,
    pub shadows: &'a [Shade],
}

impl Default for Fx<'_> {
    fn default() -> Self {
        Fx { scale: 1.0, pivot: Pos2::ZERO, fade: None, shadows: &[] }
    }
}

const RING: [Vec2; 8] = [
    vec2(1.0, 0.0),
    vec2(0.707, 0.707),
    vec2(0.0, 1.0),
    vec2(-0.707, 0.707),
    vec2(-1.0, 0.0),
    vec2(-0.707, -0.707),
    vec2(0.0, -1.0),
    vec2(0.707, -0.707),
];

/// Draws a laid-out galley at `pos` in `color`, with its shadows, fade and scale.
pub fn text(painter: &Painter, galley: &Arc<Galley>, pos: Pos2, color: Color32, fx: Fx<'_>) {
    if color.a() == 0 || galley.is_empty() {
        return;
    }
    let plain = (fx.scale - 1.0).abs() < 1e-4 && fx.fade.is_none();
    // Shadows fade with the text: a half-transparent line has a half-transparent shadow.
    let alpha = color.a() as f32 / 255.0;
    for shade in fx.shadows {
        let shade_color = with_alpha(shade.color, alpha);
        let offsets: &[Vec2] = if shade.spread > 0.0 { &RING } else { &[Vec2::ZERO] };
        for dir in offsets {
            let offset = shade.offset + *dir * shade.spread;
            if plain {
                let mut shape = TextShape::new(pos + offset, galley.clone(), shade_color);
                shape.override_text_color = Some(shade_color);
                painter.add(shape);
            } else {
                painter.add(TextShape::new(pos, Arc::new(baked(galley, pos, offset, shade_color, &fx)), shade_color));
            }
        }
    }
    if plain {
        painter.galley(pos, galley.clone(), color);
    } else {
        painter.add(TextShape::new(pos, Arc::new(baked(galley, pos, Vec2::ZERO, color, &fx)), color));
    }
}

/// A copy of the galley with the scale, offset and fade baked into its vertices.
fn baked(galley: &Galley, pos: Pos2, offset: Vec2, color: Color32, fx: &Fx<'_>) -> Galley {
    let mut out = galley.clone();
    let mut bounds = Rect::NOTHING;
    for placed in &mut out.rows {
        let mut row = (*placed.row).clone();
        let origin = pos + placed.pos.to_vec2();
        let mut row_bounds = Rect::NOTHING;
        for vertex in &mut row.visuals.mesh.vertices {
            let at = origin + vertex.pos.to_vec2();
            let moved = fx.pivot + (at - fx.pivot) * fx.scale + offset;
            let fade = fx.fade.map_or(1.0, |f| f.alpha(moved));
            vertex.color = with_alpha(color, fade);
            vertex.pos = (moved - pos).to_pos2();
            row_bounds.extend_with(vertex.pos);
        }
        row.visuals.mesh_bounds = row_bounds;
        placed.pos = Pos2::ZERO;
        placed.row = Arc::new(row);
        bounds = bounds.union(row_bounds);
    }
    out.mesh_bounds = bounds;
    out
}

/// A rect filled with a texture (or a colour), rounded, `uv` choosing the part shown.
pub fn image(painter: &Painter, rect: Rect, radius: impl Into<CornerRadius>, texture: TextureId, uv: Rect, mut tint: Color32) {
    // A picture drawn in `white` keeps its colours on a light surface, where that's an ink.
    if INK.get() > 0.0 && tint.r() == tint.g() && tint.g() == tint.b() {
        tint = Color32::from_white_alpha(tint.a());
    }
    painter.add(RectShape::filled(rect, radius, tint).with_texture(texture, uv));
}

/// The uv rect that crops an image of `aspect` (w/h) to fill `rect` (CSS object-fit: cover).
pub fn cover_uv(aspect: f32, rect: Rect) -> Rect {
    let target = rect.width() / rect.height().max(1.0);
    if aspect > target {
        let w = target / aspect;
        Rect::from_min_max(pos2(0.5 - w / 2.0, 0.0), pos2(0.5 + w / 2.0, 1.0))
    } else {
        let h = aspect / target;
        Rect::from_min_max(pos2(0.0, 0.5 - h / 2.0), pos2(1.0, 0.5 + h / 2.0))
    }
}

pub const FULL_UV: Rect = Rect { min: Pos2::ZERO, max: pos2(1.0, 1.0) };

/// Lucide icons used by the widget, drawn from their 24x24 outlines.
#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Play,
    Pause,
    SkipBack,
    SkipForward,
    Music,
    Mic,
    X,
    Blend,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Check,
    Maximize,
    Pencil,
    Shuffle,
    Repeat,
    Repeat1,
    SlidersHorizontal,
    Volume2,
    VolumeX,
    Plus,
    Minus,
    RefreshCw,
    RotateCcw,
    Search,
}

/// Draws `icon` centred on `center`, `size` points across, with lucide's `strokeWidth`.
pub fn icon(painter: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32, stroke_width: f32) {
    let k = size / 24.0;
    let at = |x: f32, y: f32| center + vec2(x - 12.0, y - 12.0) * k;
    let stroke = Stroke::new(stroke_width * k, color);
    let polyline = |points: &[(f32, f32)]| {
        let points: Vec<Pos2> = points.iter().map(|&(x, y)| at(x, y)).collect();
        // Round caps, as lucide's stroke-linecap: round.
        painter.circle_filled(points[0], stroke.width / 2.0, color);
        painter.circle_filled(points[points.len() - 1], stroke.width / 2.0, color);
        painter.add(Shape::line(points, stroke));
    };
    let filled = |points: &[(f32, f32)]| {
        let points: Vec<Pos2> = points.iter().map(|&(x, y)| at(x, y)).collect();
        painter.add(Shape::convex_polygon(points, color, stroke));
    };
    // An arc of lucide's outline: centre, radius, from and to (degrees, y pointing down).
    let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| -> Vec<(f32, f32)> {
        let steps = ((to - from).abs() / 6.0).ceil().max(2.0) as usize;
        (0..=steps)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    };
    let path = |parts: &[&[(f32, f32)]]| parts.concat();
    // The speaker of volume-2 and volume-x, filled (lucide's fill-current): two convex halves.
    let speaker = || {
        filled(&[(2.0, 9.0), (3.0, 8.0), (5.4, 8.0), (5.4, 16.0), (3.0, 16.0), (2.0, 15.0)]);
        filled(&[(5.4, 8.0), (6.4, 7.6), (9.8, 4.2), (11.0, 4.7), (11.0, 19.3), (9.8, 19.8), (6.4, 16.4), (5.4, 16.0)]);
    };
    match icon {
        Icon::Play => filled(&[(6.0, 3.5), (20.0, 12.0), (6.0, 20.5)]),
        Icon::Pause => {
            for x in [6.0, 14.0] {
                let rect = Rect::from_min_max(at(x, 4.0), at(x + 4.0, 20.0)).expand(stroke.width / 2.0);
                painter.rect_filled(rect, 2.0 * k + stroke.width / 2.0, color);
            }
        }
        Icon::SkipBack => {
            filled(&[(19.0, 20.0), (9.0, 12.0), (19.0, 4.0)]);
            polyline(&[(5.0, 19.0), (5.0, 5.0)]);
        }
        Icon::SkipForward => {
            filled(&[(5.0, 4.0), (15.0, 12.0), (5.0, 20.0)]);
            polyline(&[(19.0, 5.0), (19.0, 19.0)]);
        }
        Icon::Music => {
            painter.circle_stroke(at(8.0, 18.0), 4.0 * k, stroke);
            polyline(&[(12.0, 18.0), (12.0, 2.0), (19.0, 6.0)]);
        }
        Icon::Mic => {
            painter.circle_stroke(at(16.0, 7.0), 5.0 * k, stroke);
            polyline(&[(11.0, 7.6), (5.0, 15.8), (5.1, 17.1), (5.9, 17.9), (7.2, 18.0), (15.1, 12.0)]);
            polyline(&[(16.5, 21.2), (15.0, 20.3), (13.0, 20.0), (10.0, 21.0), (7.0, 22.0), (5.2, 21.0), (4.6, 19.3), (5.5, 17.5)]);
        }
        Icon::X => {
            polyline(&[(18.0, 6.0), (6.0, 18.0)]);
            polyline(&[(6.0, 6.0), (18.0, 18.0)]);
        }
        Icon::Blend => {
            painter.circle_stroke(at(9.0, 9.0), 7.0 * k, stroke);
            painter.circle_stroke(at(15.0, 15.0), 7.0 * k, stroke);
        }
        Icon::ChevronLeft => polyline(&[(15.0, 18.0), (9.0, 12.0), (15.0, 6.0)]),
        Icon::ChevronRight => polyline(&[(9.0, 18.0), (15.0, 12.0), (9.0, 6.0)]),
        Icon::ChevronDown => polyline(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        Icon::ChevronUp => polyline(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
        Icon::Check => polyline(&[(20.0, 6.0), (9.0, 17.0), (4.0, 12.0)]),
        Icon::Pencil => {
            polyline(&[(17.0, 3.0), (21.0, 7.0), (7.5, 20.5), (2.0, 22.0), (3.5, 16.5), (17.0, 3.0)]);
            polyline(&[(14.0, 6.0), (18.0, 10.0)]);
        }
        Icon::Maximize => {
            polyline(&[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)]);
            polyline(&[(9.0, 21.0), (3.0, 21.0), (3.0, 15.0)]);
            polyline(&[(21.0, 3.0), (14.0, 10.0)]);
            polyline(&[(3.0, 21.0), (10.0, 14.0)]);
        }
        Icon::Shuffle => {
            polyline(&[(2.0, 18.0), (3.4, 18.0), (5.2, 17.7), (6.7, 16.3), (12.8, 7.7), (14.2, 6.5), (16.1, 6.0), (22.0, 6.0)]);
            polyline(&[(18.0, 2.0), (22.0, 6.0), (18.0, 10.0)]);
            polyline(&[(2.0, 6.0), (3.9, 6.0), (5.9, 6.6), (7.5, 8.2)]);
            polyline(&[(22.0, 18.0), (16.1, 18.0), (14.3, 17.5), (12.8, 16.2), (12.3, 15.4)]);
            polyline(&[(18.0, 14.0), (22.0, 18.0), (18.0, 22.0)]);
        }
        Icon::Repeat | Icon::Repeat1 => {
            polyline(&[(17.0, 2.0), (21.0, 6.0), (17.0, 10.0)]);
            polyline(&path(&[&[(3.0, 11.0)], &arc(7.0, 10.0, 4.0, 180.0, 270.0), &[(21.0, 6.0)]]));
            polyline(&[(7.0, 22.0), (3.0, 18.0), (7.0, 14.0)]);
            polyline(&path(&[&[(21.0, 13.0)], &arc(17.0, 14.0, 4.0, 0.0, 90.0), &[(3.0, 18.0)]]));
            if icon == Icon::Repeat1 {
                polyline(&[(11.0, 10.0), (12.0, 10.0), (12.0, 14.0)]);
            }
        }
        Icon::SlidersHorizontal => {
            for line in [
                [(21.0, 4.0), (14.0, 4.0)],
                [(10.0, 4.0), (3.0, 4.0)],
                [(21.0, 12.0), (12.0, 12.0)],
                [(8.0, 12.0), (3.0, 12.0)],
                [(21.0, 20.0), (16.0, 20.0)],
                [(12.0, 20.0), (3.0, 20.0)],
                [(14.0, 2.0), (14.0, 6.0)],
                [(8.0, 10.0), (8.0, 14.0)],
                [(16.0, 18.0), (16.0, 22.0)],
            ] {
                polyline(&line);
            }
        }
        Icon::Volume2 => {
            speaker();
            polyline(&arc(12.0, 12.0, 5.0, -36.87, 36.87));
            polyline(&arc(13.0, 12.0, 9.0, -45.0, 45.0));
        }
        Icon::VolumeX => {
            speaker();
            polyline(&[(22.0, 9.0), (16.0, 15.0)]);
            polyline(&[(16.0, 9.0), (22.0, 15.0)]);
        }
        Icon::Plus => {
            polyline(&[(5.0, 12.0), (19.0, 12.0)]);
            polyline(&[(12.0, 5.0), (12.0, 19.0)]);
        }
        Icon::Minus => polyline(&[(5.0, 12.0), (19.0, 12.0)]),
        Icon::RefreshCw => {
            polyline(&path(&[&arc(12.0, 12.0, 9.0, 180.0, 315.0), &[(21.0, 8.0)]]));
            polyline(&[(21.0, 3.0), (21.0, 8.0), (16.0, 8.0)]);
            polyline(&path(&[&arc(12.0, 12.0, 9.0, 0.0, 135.0), &[(3.0, 16.0)]]));
            polyline(&[(8.0, 16.0), (3.0, 16.0), (3.0, 21.0)]);
        }
        Icon::Search => {
            painter.circle_stroke(at(11.0, 11.0), 8.0 * k, stroke);
            polyline(&[(21.0, 21.0), (16.7, 16.7)]);
        }
        Icon::RotateCcw => {
            polyline(&path(&[&arc(12.0, 12.0, 9.0, 180.0, -135.0), &[(3.0, 8.0)]]));
            polyline(&[(3.0, 3.0), (3.0, 8.0), (8.0, 8.0)]);
        }
    }
}

/// lucide's loader-circle, turned by `angle` (radians).
pub fn spinner(painter: &Painter, center: Pos2, size: f32, color: Color32, stroke_width: f32, angle: f32) {
    let k = size / 24.0;
    let r = 9.0 * k;
    let points: Vec<Pos2> = (0..=40)
        .map(|i| {
            let a = angle + i as f32 / 40.0 * std::f32::consts::PI * 1.6;
            center + vec2(a.cos(), a.sin()) * r
        })
        .collect();
    let stroke = Stroke::new(stroke_width * k, color);
    painter.circle_filled(points[0], stroke.width / 2.0, color);
    painter.circle_filled(points[points.len() - 1], stroke.width / 2.0, color);
    painter.add(Shape::line(points, stroke));
}

/// "3:07", "1:02:03" (format.ts formatTime).
pub fn format_time(ms: f64) -> String {
    let ms = if ms.is_finite() && ms > 0.0 { ms } else { 0.0 };
    let total = (ms / 1000.0).floor() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}
