//! The other visualizer, shown instead of the bars when `Settings::new_visualizer` is on. It comes
//! in five styles: on the pill beside the title, and large over the artwork in the
//! open card. The low notes are in the middle and the high ones at the ends; around the radial
//! one's ring the lows are at the top and the bottom, the highs at the sides.
//!
//! It follows the music's levels while active. Once inactive it sinks to rest and stops, so a
//! paused or hidden overlay draws nothing new for it.

use eframe::egui::epaint::Mesh;
use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::paint::{self, white};
use crate::model::VisualizerStyle;

/// While it moves it's redrawn this often: smooth enough, at half the frames of everything else.
pub const FPS: f64 = 30.0;
/// How many levels it's drawn from.
pub const BANDS: usize = 24;
/// The size of the hole in the radial one's ring, against the whole (over the artwork).
pub const HOLE: f32 = 0.5;
/// Colours at their faintest, where the music is quiet.
const FAINTEST: f32 = 0.5;
const DARK_EDGE: f32 = 0.3;

/// In most songs every band stays close to its own level, near the top: drawn as they are, they'd
/// hardly move. So each is drawn by how far it is from what's usual for it lately, with this in
/// the middle, and this much more or less for a usual step away from it.
const MIDDLE: f32 = 0.42;
const SWING: f32 = 0.36;
/// How long "lately" is, in seconds, and the smallest step that counts as usual: a steady tone
/// stays calm.
const LATELY: f32 = 2.0;
const LEAST_STEP: f32 = 0.05;
/// Music quieter than this (its highest band) isn't turned up any further.
const LEAST_PEAK: f32 = 0.45;
/// How fast the highest band is forgotten, per second.
const PEAK_FALL: f32 = 0.08;

/// Where it's drawn, and how.
pub struct Place<'a> {
    pub rect: Rect,
    /// On the pill: fewer and finer parts.
    pub small: bool,
    /// From the left (0) to the right (1).
    pub color: &'a dyn Fn(f32) -> Color32,
    pub alpha: f32,
}

#[derive(Default)]
pub struct Visualizer {
    /// Each band's level now, lows first.
    levels: Vec<f32>,
    /// What's usual for each band lately, and for its distance from that.
    usual: Vec<(f32, f32)>,
    /// The highest band lately: the music is drawn against it, so quiet music shows too.
    peak: f32,
    /// How far it has come out, 0..=1.
    shown: f32,
}

impl Visualizer {
    /// Moves it one frame. `levels` is what the music measures now (already smoothed), or None
    /// when it isn't active: then it sinks to rest. Returns true while it needs more frames for
    /// that (or for coming out).
    pub fn step(&mut self, levels: Option<&[f32]>, dt: f32) -> bool {
        self.levels.resize(BANDS, 0.0);
        match levels {
            Some(levels) => {
                for (band, level) in self.levels.iter_mut().zip(levels) {
                    *band = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
                }
                let highest = self.levels.iter().copied().fold(0.0, f32::max);
                self.peak = highest.max(self.peak - PEAK_FALL * dt).max(LEAST_PEAK);
                let peak = self.peak;
                if self.usual.len() != BANDS {
                    self.usual = self.levels.iter().map(|&level| (level, LEAST_STEP)).collect();
                }
                let follow = 1.0 - (-dt / LATELY).exp();
                for (band, (usual, step)) in self.levels.iter_mut().zip(&mut self.usual) {
                    let off = *band - *usual;
                    *usual += off * follow;
                    *step += (off.abs() - *step) * follow;
                    let moved = MIDDLE + off / step.max(LEAST_STEP) * SWING;
                    // A band with little in it stays low, whatever it does.
                    *band = moved.clamp(0.0, 1.0) * (*band / peak).min(1.0);
                }
                // Each leans on its neighbours, so it swells as one shape instead of in spikes.
                let alone = self.levels.clone();
                for (i, band) in self.levels.iter_mut().enumerate() {
                    let beside = (alone[i.saturating_sub(1)] + alone[(i + 1).min(BANDS - 1)]) / 2.0;
                    *band = ((alone[i] * 0.55 + beside * 0.45) * 1.12).min(1.0);
                }
                self.shown = (self.shown + dt / 0.35).min(1.0);
                self.shown < 1.0
            }
            None => {
                // It settles by 0.82 per 60 Hz frame; scaled by the time passed.
                let keep = 0.82f32.powf((dt * 60.0).clamp(0.25, 4.0));
                for band in &mut self.levels {
                    *band = if *band > 0.004 { *band * keep } else { 0.0 };
                }
                self.shown = (self.shown - dt / 0.35).max(0.0);
                if self.shown == 0.0 {
                    // Another song may be next.
                    self.usual.clear();
                }
                self.shown > 0.0
            }
        }
    }

    /// The level `along` the bands (0: the lowest, 1: the highest), without corners in between.
    fn level(&self, along: f32) -> f32 {
        let at = along.clamp(0.0, 1.0) * (BANDS - 1) as f32;
        let (i, t) = (at as usize, at.fract());
        let next = self.levels[(i + 1).min(BANDS - 1)];
        self.levels[i] + (next - self.levels[i]) * t * t * (3.0 - 2.0 * t)
    }

    /// The level around `along`, for parts that stand for several bands. On the pill it's lifted,
    /// so it shows at that size.
    fn level_around(&self, along: f32, reach: f32, small: bool) -> f32 {
        let level = (self.level(along - reach) + self.level(along) + self.level(along + reach)) / 3.0;
        if small { level.powf(0.72) } else { level }
    }

    /// How far it has come out, 0..=1.
    pub fn shown(&self) -> f32 {
        self.shown
    }

    pub fn paint(&self, p: &Painter, style: VisualizerStyle, place: &Place) {
        if self.levels.len() != BANDS || place.alpha <= 0.001 || place.rect.width() < 8.0 || place.rect.height() < 8.0 {
            return;
        }
        match style {
            VisualizerStyle::Radial => self.radial(p, place),
            VisualizerStyle::Bars => self.bars(p, place),
            VisualizerStyle::Grid => self.grid(p, place),
            VisualizerStyle::Line => self.line(p, place),
            VisualizerStyle::Dots => self.dots(p, place),
        }
    }

    /// Rays out of a ring.
    fn radial(&self, p: &Painter, place: &Place) {
        let (count, hole, thick) = if place.small { (18, 0.36, 0.78) } else { (56, HOLE, 0.62) };
        let middle = place.rect.center();
        let outer = place.rect.size().min_elem() / 2.0;
        let width = outer * hole * std::f32::consts::TAU / count as f32 * thick;
        let inner = outer * hole + if place.small { width / 2.0 } else { width };
        let rays: Vec<_> = (0..count)
            .map(|i| {
                let turn = i as f32 / count as f32;
                let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
                // Folded twice: 0 at the top and the bottom, 1 at the sides.
                let level = self.level_around(1.0 - (1.0 - 4.0 * (turn % 0.5)).abs(), 0.02, place.small);
                let out = vec2(sin, -cos);
                (out, level, middle + out * inner, middle + out * (inner + level * (outer - inner - width / 2.0)))
            })
            .collect();
        if !place.small {
            // All the dark edges first, so none of them covers a ray next to it.
            for (out, _, from, to) in &rays {
                p.add(capsule(*from, *to, *out, width + 2.0, paint::black(DARK_EDGE * place.alpha)));
            }
        }
        for (out, level, from, to) in &rays {
            p.add(capsule(*from, *to, *out, width, place.ink(from.x, *level)));
        }
    }

    /// Upright bars growing both ways from the middle.
    fn bars(&self, p: &Painter, place: &Place) {
        let (count, gap) = if place.small { (6, 0.55) } else { (15, 0.5) };
        let rect = place.rect;
        let width = rect.width() / (count as f32 + (count - 1) as f32 * gap);
        for i in 0..count {
            let level = self.level_around(from_middle(i, count), 0.5 / count as f32, place.small);
            let x = rect.left() + width / 2.0 + i as f32 * width * (1.0 + gap);
            let bar = Rect::from_center_size(pos2(x, rect.center().y), vec2(width, width + level * (rect.height() - width)));
            if !place.small {
                p.rect_filled(bar.expand(1.0), width / 2.0 + 1.0, paint::black(DARK_EDGE * place.alpha));
            }
            p.rect_filled(bar, width / 2.0, place.ink(x, level));
        }
    }

    /// Small cells, lit up and down from the middle row as far as the music goes.
    fn grid(&self, p: &Painter, place: &Place) {
        let (columns, gap) = if place.small { (8, 1.6) } else { (25, 2.6) };
        let rect = place.rect;
        let cell = (rect.width() + gap) / columns as f32 - gap;
        let half = (((rect.height() + gap) / (cell + gap) - 1.0) / 2.0).max(1.0) as i32;
        let round = (cell / 3.0).min(2.4);
        for column in 0..columns {
            let lit = self.level_around(from_middle(column, columns), 0.5 / columns as f32, place.small) * (half as f32 + 1.0);
            let x = rect.left() + cell / 2.0 + column as f32 * (cell + gap);
            for row in -half..=half {
                let at = pos2(x, rect.center().y + row as f32 * (cell + gap));
                let cell = Rect::from_center_size(at, Vec2::splat(cell));
                if !place.small {
                    p.rect_filled(cell, round, paint::black(0.22 * place.alpha));
                }
                p.rect_filled(cell, round, white(0.13 * place.alpha));
                // The cell the level ends in is partly lit, so it moves smoothly.
                let lit = (lit - row.abs() as f32).clamp(0.0, 1.0);
                if lit > 0.0 {
                    p.rect_filled(cell, round, paint::with_alpha((place.color)(place.across(x)), lit * place.alpha));
                }
            }
        }
    }

    /// Two lines mirrored around the middle, meeting at both ends, with light between them.
    fn line(&self, p: &Painter, place: &Place) {
        let (count, width) = if place.small { (32, 2.0) } else { (96, 3.0) };
        let rect = place.rect;
        let middle = rect.center().y;
        let high = rect.height() / 2.0 - width;
        let points: Vec<(f32, f32)> = (0..=count)
            .map(|i| {
                let t = i as f32 / count as f32;
                let ends = (std::f32::consts::PI * t).sin().max(0.0).powf(0.8);
                (rect.left() + rect.width() * t, (0.04 + 0.96 * self.level_around((2.0 * t - 1.0).abs(), if place.small { 0.09 } else { 0.02 }, place.small)) * ends * high)
            })
            .collect();
        let mut light = Mesh::default();
        for (i, &(x, y)) in points.iter().enumerate() {
            let color = paint::with_alpha((place.color)(place.across(x)), 0.3 * place.alpha);
            light.colored_vertex(pos2(x, middle - y), color);
            light.colored_vertex(pos2(x, middle + y), color);
            if i > 0 {
                let at = 2 * i as u32;
                light.add_triangle(at - 2, at - 1, at);
                light.add_triangle(at - 1, at + 1, at);
            }
        }
        p.add(Shape::mesh(light));
        for (way, strength) in [(1.0, 0.6), (-1.0, 1.0)] {
            let path: Vec<Pos2> = points.iter().map(|&(x, y)| pos2(x, middle + way * y)).collect();
            if !place.small {
                p.add(Shape::line(path.clone(), Stroke::new(width + 2.0, paint::black(DARK_EDGE * strength * place.alpha))));
            }
            p.add(ribbon(&path, width, |x| paint::with_alpha((place.color)(place.across(x)), strength * place.alpha)));
        }
    }

    /// A row of dots that grow.
    fn dots(&self, p: &Painter, place: &Place) {
        let count = if place.small { 5 } else { 11 };
        let pitch = place.rect.width() / count as f32;
        let most = (pitch * 0.47).min(place.rect.height() / 2.0);
        for i in 0..count {
            let level = self.level_around(from_middle(i, count), 0.5 / count as f32, place.small);
            let at = pos2(place.rect.left() + pitch * (i as f32 + 0.5), place.rect.center().y);
            let radius = most * (0.28 + 0.72 * (level * 1.2).min(1.0));
            if !place.small {
                p.circle_filled(at, radius + 1.0, paint::black(DARK_EDGE * place.alpha));
            }
            p.circle_filled(at, radius, place.ink(at.x, level));
        }
    }
}

impl Place<'_> {
    fn across(&self, x: f32) -> f32 {
        ((x - self.rect.left()) / self.rect.width().max(1.0)).clamp(0.0, 1.0)
    }

    /// The colour here, stronger where the music is.
    fn ink(&self, x: f32, level: f32) -> Color32 {
        let strength = FAINTEST + (1.0 - FAINTEST) * (level * 2.4).min(1.0);
        paint::with_alpha((self.color)(self.across(x)), strength * self.alpha)
    }
}

/// 0 in the middle of a row, 1 at either end.
fn from_middle(i: usize, count: usize) -> f32 {
    let middle = (count - 1) as f32 / 2.0;
    (i as f32 - middle).abs() / middle
}

/// A bar between two points with round ends; a dot when they're the same. `along` is its direction.
fn capsule(from: Pos2, to: Pos2, along: Vec2, width: f32, color: Color32) -> Shape {
    const TURNS: usize = 5;
    let along = along * (width / 2.0);
    let side = along.rot90();
    let mut points = Vec::with_capacity(2 * TURNS + 2);
    for (middle, way) in [(to, 1.0), (from, -1.0)] {
        for k in 0..=TURNS {
            let (sin, cos) = (std::f32::consts::PI * k as f32 / TURNS as f32).sin_cos();
            points.push(middle + (along * sin - side * cos) * way);
        }
    }
    Shape::convex_polygon(points, color, Stroke::NONE)
}

/// A line in colours that change along it, with soft edges.
fn ribbon(path: &[Pos2], width: f32, color: impl Fn(f32) -> Color32) -> Shape {
    let half = width / 2.0;
    let across = [(-half - 0.6, 0.0), (-half + 0.4, 1.0), (half - 0.4, 1.0), (half + 0.6, 0.0)];
    let mut mesh = Mesh::default();
    for (i, &at) in path.iter().enumerate() {
        let ahead = path[(i + 1).min(path.len() - 1)] - path[i.saturating_sub(1)];
        let side = ahead.normalized().rot90();
        for (off, bright) in across {
            mesh.colored_vertex(at + side * off, color(at.x).gamma_multiply(bright));
        }
        if i > 0 {
            let (a, b) = (4 * (i as u32 - 1), 4 * i as u32);
            for ring in 0..3 {
                mesh.add_triangle(a + ring, b + ring, a + ring + 1);
                mesh.add_triangle(b + ring, b + ring + 1, a + ring + 1);
            }
        }
    }
    Shape::mesh(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every style stays inside its box, at rest and at its loudest, on the pill and the card.
    #[test]
    fn every_style_stays_in_its_place() {
        for (size, small) in [(vec2(44.0, 42.0), true), (vec2(250.0, 122.0), false), (vec2(250.0, 42.0), false)] {
            let rect = Rect::from_min_size(pos2(50.0, 50.0), size);
            for (style, level) in VisualizerStyle::ALL.into_iter().flat_map(|style| [(style, 0.0), (style, 1.0)]) {
                let it = Visualizer { levels: vec![level; BANDS], ..Visualizer::default() };
                let ctx = eframe::egui::Context::default();
                let mut output = ctx.run_ui(Default::default(), |ui| it.paint(ui.painter(), style, &Place { rect, small, color: &|_| Color32::WHITE, alpha: 1.0 }));
                output.textures_delta.clear();
                let drawn = output.shapes.iter().fold(Rect::NOTHING, |all, shape| all.union(shape.shape.visual_bounding_rect()));
                assert!(drawn.is_positive() && rect.expand(2.5).contains_rect(drawn), "{style:?} at {level}: {drawn:?} in {rect:?}");
            }
        }
    }

    /// The lowest and highest a band gets, with a level moving between these two.
    fn range(low: f32, high: f32) -> (f32, f32) {
        let mut it = Visualizer::default();
        let mut range = (1.0f32, 0.0f32);
        for frame in 0..300 {
            let level = low + (high - low) * (0.5 + 0.5 * (frame as f32 * 0.5).sin());
            it.step(Some(&[level; BANDS]), 1.0 / 30.0);
            if frame > 150 {
                range = (range.0.min(it.level(0.3)), range.1.max(it.level(0.3)));
            }
        }
        range
    }

    #[test]
    fn loud_and_quiet_music_both_move_it() {
        // As a loud song's bands really are, and the same song turned down.
        for (low, high) in [(0.8, 1.0), (0.3, 0.5), (0.2, 1.0)] {
            let (least, most) = range(low, high);
            assert!(least < 0.2 && most > 0.65, "{low} to {high} gives {least} to {most}");
        }
        // A steady tone hardly does, and silence not at all.
        let (least, most) = range(0.8, 0.805);
        assert!(most - least < 0.1, "{least} to {most}");
        assert_eq!(range(0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn a_pause_puts_it_to_rest() {
        let mut it = Visualizer::default();
        for _ in 0..30 {
            it.step(Some(&[f32::NAN; BANDS]), 1.0 / 30.0);
            it.step(Some(&[0.9; BANDS]), 1.0 / 30.0);
        }
        assert!(it.level(0.5).is_finite() && it.shown == 1.0);
        let mut steps = 0;
        while it.step(None, 1.0 / 30.0) {
            steps += 1;
            assert!(steps < 60);
        }
        assert_eq!(it.shown, 0.0);
    }
}
