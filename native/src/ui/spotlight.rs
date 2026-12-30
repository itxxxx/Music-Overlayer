//! A light that follows the mouse: the overlay's edge glows near it, in the palette's three colours
//! from left to right, and its surface brightens a little.

use eframe::egui::epaint::Mesh;
use eframe::egui::{self, Color32, ColorImage, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions, Vec2};

use super::paint::{self, white};

/// How far the light reaches along the edge, and over the surface.
const REACH: f32 = 170.0;
const SURFACE: f32 = 170.0;
/// The glowing edge from the inside out: how far from the overlay's outline, and how bright. A
/// thin line, with a glow that falls off quickly at first and then ever more slowly, so there's
/// no visible rim where it ends.
const RINGS: [(f32, f32); 15] = [
    (-9.0, 0.0),
    (-6.0, 0.02),
    (-3.5, 0.07),
    (-1.5, 0.15),
    (-0.8, 0.9),
    (0.0, 0.9),
    (0.7, 0.34),
    (2.0, 0.26),
    (3.5, 0.185),
    (5.5, 0.115),
    (8.0, 0.062),
    (11.0, 0.028),
    (14.0, 0.011),
    (17.0, 0.003),
    (20.0, 0.0),
];
/// Points along the edge are at most this far apart.
const STEP: f32 = 3.0;

/// A soft round spot, white, see-through at its rim.
pub fn texture(ctx: &egui::Context) -> TextureHandle {
    const N: usize = 64;
    let pixels = (0..N * N)
        .map(|i| {
            let at = |v: usize| (v as f32 / (N - 1) as f32) * 2.0 - 1.0;
            let left = (1.0 - at(i % N).hypot(at(i / N))).clamp(0.0, 1.0);
            white(left * left)
        })
        .collect();
    ctx.load_texture("spotlight", ColorImage::new([N, N], pixels), TextureOptions::LINEAR)
}

/// Points around a rounded box, each with its direction outwards: at most `step` apart along the
/// straight sides.
pub fn outline(rect: Rect, radius: f32, step: f32) -> Vec<(Pos2, Vec2)> {
    let radius = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let inner = rect.shrink(radius);
    let mut points = Vec::new();
    let corners = [inner.right_top(), inner.right_bottom(), inner.left_bottom(), inner.left_top()];
    for (i, &corner) in corners.iter().enumerate() {
        let from = (i as f32 - 1.0) * std::f32::consts::FRAC_PI_2;
        let turns = ((radius * std::f32::consts::FRAC_PI_2 / STEP).ceil() as usize).max(1);
        for k in 0..=turns {
            let out = Vec2::angled(from + std::f32::consts::FRAC_PI_2 * k as f32 / turns as f32);
            points.push((corner + out * radius, out));
        }
        // The straight side on to the next corner.
        let out = Vec2::angled(from + std::f32::consts::FRAC_PI_2);
        let (start, end) = (corner + out * radius, corners[(i + 1) % 4] + out * radius);
        let steps = (start.distance(end) / step).ceil() as usize;
        points.extend((1..steps).map(|k| (start.lerp(end, k as f32 / steps as f32), out)));
    }
    points
}

/// `scale`: how large the light is (1: as above).
#[allow(clippy::too_many_arguments)]
pub fn paint(p: &Painter, shell: Rect, radius: f32, at: Pos2, scale: f32, spot: &TextureHandle, color: impl Fn(f32) -> Color32, alpha: f32) {
    let along = |x: f32| ((x - shell.left()) / shell.width().max(1.0)).clamp(0.0, 1.0);
    // The spot's picture laid over the whole overlay, so it's cut off at the rounded corners.
    let box_ = Rect::from_center_size(at, Vec2::splat(2.0 * SURFACE * scale));
    let uv = |point: Pos2| ((point - box_.min) / box_.size()).to_pos2();
    let surface = paint::with_alpha(color(along(at.x)), 0.3 * alpha);
    paint::image(p, shell, radius, spot.id(), Rect::from_min_max(uv(shell.min), uv(shell.max)), surface);

    let outline = outline(shell, radius, STEP);
    let mut mesh = Mesh::default();
    for &(point, out) in &outline {
        let near = (1.0 - point.distance(at) / (REACH * scale)).clamp(0.0, 1.0);
        // White right by the mouse, in colour further on.
        let light = color(along(point.x)).lerp_to_gamma(Color32::WHITE, 0.45 * near.powi(5));
        for (distance, bright) in RINGS {
            mesh.colored_vertex(point + out * distance * scale, paint::with_alpha(light, alpha * bright * near.powf(0.8)));
        }
    }
    join_rings(&mut mesh, RINGS.len(), outline.len());
    p.add(Shape::mesh(mesh));
}

/// Fills in between the rings around an outline (`rings` vertices at each of its `count` points).
pub fn join_rings(mesh: &mut Mesh, rings: usize, count: usize) {
    let (rings, count) = (rings as u32, count as u32);
    for i in 0..count {
        let (a, b) = (i * rings, (i + 1) % count * rings);
        for ring in 0..rings - 1 {
            mesh.add_triangle(a + ring, b + ring, a + ring + 1);
            mesh.add_triangle(b + ring, b + ring + 1, a + ring + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn the_outline_goes_once_around_in_small_steps() {
        for (size, radius) in [(vec2(288.0, 56.0), 20.0), (vec2(320.0, 470.0), 28.0), (vec2(40.0, 40.0), 30.0)] {
            let rect = Rect::from_min_size(pos2(36.0, 472.0), size);
            let points = outline(rect, radius, STEP);
            for (i, &(point, out)) in points.iter().enumerate() {
                let next = points[(i + 1) % points.len()].0;
                assert!(point.distance(next) <= STEP + 0.1, "{point:?} to {next:?}");
                assert!(rect.expand(0.01).contains(point), "{point:?}");
                // Outwards is away from the middle of the box.
                assert!(out.dot(point - rect.center()) > 0.0 && (out.length() - 1.0).abs() < 1e-3);
            }
        }
    }
}
