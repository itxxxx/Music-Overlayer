//! The surface behind the pill and the card, in the style picked (`Settings::skin`), and what a
//! style changes in the parts drawn on it. Nothing here moves by itself: it follows the beat and
//! the mouse, which bring their own frames.

use eframe::egui::epaint::Mesh;
use eframe::egui::{self, Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle, Vec2, pos2, vec2};

use super::anim::{self, Tween};
use super::art::{self, Palette};
use super::paint::{self, black, white, with_alpha};
use super::{App, BACKDROP_FADE, CARD_W, spotlight};
use crate::model::Skin;

/// One style fades into the other over this long.
const FADE: f32 = 0.25;

/// What a style changes in the parts drawn elsewhere.
#[derive(Clone, Copy)]
pub(super) struct Look {
    /// The corners of the pill, of the card, and of the artwork on the pill.
    pub pill: f32,
    pub card: f32,
    pub cover: f32,
    /// How strong the shadow is (1: as Classic's), and the light around the overlay on a beat.
    pub shadow: f32,
    pub glow: f32,
    /// Text and icons: 0 white, for a dark surface, 1 dark, for a light one.
    ink: f32,
}

impl Look {
    fn of(skin: Skin) -> Look {
        let classic = Look { pill: 20.0, card: 28.0, cover: 12.0, shadow: 1.0, glow: 0.9, ink: 0.0 };
        match skin {
            Skin::Classic => classic,
            // It's seen through, so its shadow and light are only around it (`draw_glass`).
            Skin::Glass => Look { pill: 24.0, card: 30.0, cover: 16.0, shadow: 0.0, glow: 0.0, ink: 1.0 },
            Skin::Neon => Look { pill: 18.0, card: 26.0, cover: 10.0, shadow: 0.8, ..classic },
            Skin::Midnight => Look { shadow: 0.9, glow: 0.4, ..classic },
        }
    }

    /// This one at 0, the other at 1 (the corners have springs of their own).
    fn mix(self, other: Look, t: f32) -> Look {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Look {
            cover: mix(self.cover, other.cover),
            shadow: mix(self.shadow, other.shadow),
            glow: mix(self.glow, other.glow),
            ink: mix(self.ink, other.ink),
            ..other
        }
    }
}

struct Textures {
    /// Glass: its milk, and the light along its top.
    milk: TextureHandle,
    sheen: TextureHandle,
}

pub struct State {
    from: Skin,
    to: Skin,
    fade: Tween,
    /// This frame's.
    pub(super) look: Look,
    /// The song's own colours, before the style changed them.
    own: Palette,
    textures: Textures,
}

impl State {
    pub fn new(ctx: &egui::Context, skin: Skin) -> State {
        let gradient = |name: &str, stops: &[(f32, Color32)]| art::gradient_texture(ctx, name, stops);
        let textures = Textures {
            milk: gradient("glass-milk", &[(0.0, white(0.74)), (0.3, white(0.62)), (0.75, white(0.60)), (1.0, white(0.70))]),
            sheen: gradient("glass-sheen", &[(0.0, white(0.55)), (0.25, white(0.26)), (0.6, white(0.08)), (1.0, Color32::TRANSPARENT)]),
        };
        State { from: skin, to: skin, fade: Tween::new(1.0), look: Look::of(skin), own: Palette::default(), textures }
    }

    pub(super) fn own_palette(&self) -> Palette {
        self.own
    }
}

/// This hue at another saturation, as light as `luminance` (0..=1) says: unlike HSL's lightness,
/// that's equally readable in every hue.
fn toned(color: Color32, saturation: f32, luminance: f32) -> Color32 {
    let (hue, own, _) = art::rgb_to_hsl(color.r(), color.g(), color.b());
    // Black-and-white artwork stays so.
    let saturation = if own < 0.06 { 0.0 } else { saturation };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..9 {
        let middle = (low + high) / 2.0;
        if egui::Rgba::from(art::hsl(hue, saturation, middle)).intensity() < luminance { low = middle } else { high = middle }
    }
    art::hsl(hue, saturation, high)
}

/// Draws along the outline of a rounded box. `rings`: how far outside it each one is, and how
/// strong; `color` gets the point and its direction outwards.
fn outline(p: &Painter, rect: Rect, radius: f32, rings: &[(f32, f32)], color: impl Fn(Pos2, Vec2) -> Color32) {
    let points = spotlight::outline(rect, radius, 12.0);
    let mut mesh = Mesh::default();
    for &(point, out) in &points {
        let color = color(point, out);
        for &(distance, strength) in rings {
            mesh.colored_vertex(point + out * distance, with_alpha(color, strength));
        }
    }
    spotlight::join_rings(&mut mesh, rings.len(), points.len());
    p.add(Shape::mesh(mesh));
}

/// How far along the overlay's width a point is, 0..=1.
fn along(shell: Rect, point: Pos2) -> f32 {
    ((point.x - shell.left()) / shell.width().max(1.0)).clamp(0.0, 1.0)
}

impl App {
    /// Notices that another style was picked, and sets this frame's colours for what's drawn on
    /// it. The menu keeps the song's own (`State::own_palette`).
    pub(super) fn step_skin(&mut self) {
        let wanted = self.settings.skin;
        if wanted != self.skin.to {
            self.skin.from = self.skin.to;
            self.skin.to = wanted;
            self.skin.fade.snap(0.0);
            self.skin.fade.set(1.0, self.now, FADE, 0.0, anim::ease_out);
        }
        self.tween_moving(&[self.skin.fade]);
        let t = self.skin.fade.value(self.now);
        let (from, to) = (self.skin.from, self.skin.to);
        self.skin.look = if t < 1.0 { Look::of(from).mix(Look::of(to), t) } else { Look::of(to) };
        self.skin.own = self.palette;
        let mut palette = self.palette_in(to);
        if t < 1.0 {
            palette = self.palette_in(from).mix(palette, t);
        }
        // The logo has no surface under it.
        self.palette = palette.mix(self.skin.own, self.bare.value(self.now));
    }

    /// How much of a light surface there is to write on: a picture in its place is dark, and the
    /// see-through lyrics have none.
    fn lightness(&self) -> f32 {
        let now = self.now;
        (1.0 - self.picture_alpha.value(now)) * self.backdrop_alpha.value(now) * (1.0 - self.bare.value(now))
    }

    /// How dark text and icons are on the surface now (`paint::ink`).
    pub(super) fn surface_ink(&self) -> f32 {
        self.skin.look.ink * self.lightness()
    }

    /// The song's colours as this style shows them.
    fn palette_in(&self, skin: Skin) -> Palette {
        let own = self.skin.own;
        match skin {
            Skin::Classic | Skin::Midnight => own,
            Skin::Glass => {
                let deep = Palette { tint: toned(own.tint, 0.85, 0.18), tint_ink: Color32::WHITE, accents: own.accents.map(|c| toned(c, 0.8, 0.24)), ..own };
                own.mix(deep, self.lightness())
            }
            Skin::Neon => Palette {
                tint: toned(own.accents[1], 0.95, 0.56),
                tint_ink: toned(own.accents[1], 0.6, 0.012),
                accents: own.accents.map(|c| toned(c, 1.0, 0.36)),
                ..own
            },
        }
    }

    /// Everything behind the pill's or the card's content: colour, artwork or picture, and the
    /// edge. `backdrop`: how much of it there is, 0..=1.
    pub(super) fn draw_surface(&self, p: &Painter, shell: Rect, radius: f32, backdrop: f32) {
        let _ink = paint::ink(0.0);
        let t = self.skin.fade.value(self.now);
        let (from, to) = (self.skin.from, self.skin.to);
        if t >= 1.0 {
            self.draw_skin(p, shell, radius, backdrop, to, 1.0);
        } else if to == Skin::Glass {
            // The desktop shines through the glass only, not through two half-faded styles.
            self.draw_skin(p, shell, radius, backdrop, to, 1.0);
            self.draw_skin(p, shell, radius, backdrop * (1.0 - t), from, 1.0);
        } else {
            self.draw_skin(p, shell, radius, backdrop, from, 1.0);
            self.draw_skin(p, shell, radius, backdrop * t, to, 1.0);
        }
    }

    /// `size` makes the edge and its glow smaller, for a preview.
    fn draw_skin(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32, skin: Skin, size: f32) {
        let palette = self.palette_in(skin);
        match skin {
            Skin::Classic => self.draw_classic(p, shell, radius, alpha),
            Skin::Glass => self.draw_glass(p, shell, radius, alpha, &palette, size),
            Skin::Neon => self.draw_neon(p, shell, radius, alpha, &palette, size),
            Skin::Midnight => self.draw_midnight(p, shell, radius, alpha, &palette),
        }
    }

    /// The blurred artwork, crossfading between songs.
    fn draw_artwork(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32) {
        // It's the card's full size, pinned to the edge the card grows from.
        let size = (vec2(CARD_W, 470.0) * self.surface_scale()).max(shell.size());
        let image = if self.down {
            Rect::from_min_size(pos2(shell.center().x - size.x / 2.0, shell.top()), size)
        } else {
            Rect::from_min_size(pos2(shell.center().x - size.x / 2.0, shell.bottom() - size.y), size)
        };
        let uv = Rect::from_min_max(
            ((shell.min - image.min) / image.size()).to_pos2(),
            ((shell.max - image.min) / image.size()).to_pos2(),
        );
        let t = anim::ease_out(((self.now - self.art_changed) as f32 / BACKDROP_FADE).clamp(0.0, 1.0));
        if let Some(old) = &self.old_art {
            paint::image(p, shell, radius, old.backdrop.id(), uv, white(alpha * (1.0 - t)));
        }
        if let Some(art) = &self.art {
            paint::image(p, shell, radius, art.backdrop.id(), uv, white(alpha * t));
        }
    }

    /// A soft spot of colour somewhere on the surface, cut off at its edge.
    fn draw_blob(&self, p: &Painter, shell: Rect, radius: f32, at: Pos2, reach: Vec2, color: Color32) {
        let area = Rect::from_center_size(at, reach * 2.0);
        let uv = |point: Pos2| ((point - area.min) / area.size()).to_pos2();
        paint::image(p, shell, radius, self.gradients.spot.id(), Rect::from_min_max(uv(shell.min), uv(shell.max)), color);
    }

    fn draw_classic(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32) {
        let palette = &self.skin.own;
        p.rect_filled(shell, radius, with_alpha(palette.base, alpha));
        self.draw_artwork(p, shell, radius, alpha);
        let picture = self.picture_alpha.value(self.now);
        paint::image(p, shell, radius, self.gradients.shell.id(), paint::FULL_UV, white(alpha * (1.0 - picture)));
        if picture > 0.001 {
            self.draw_picture(p, shell, radius, alpha * picture);
        }
        p.rect_stroke(shell, radius, Stroke::new(1.0, with_alpha(white(0.09).lerp_to_gamma(palette.tint, 0.8 * self.pulse), alpha)), StrokeKind::Inside);
    }

    /// Frosted: milk over what's behind, with a hint of the artwork, light along its top and a
    /// bright rim.
    fn draw_glass(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32, palette: &Palette, size: f32) {
        // Around it only: anything under it would show through.
        const SHADOW: [(f32, f32); 7] = [(-0.5, 0.0), (0.2, 0.30), (2.0, 0.17), (5.0, 0.10), (10.0, 0.045), (16.0, 0.014), (23.0, 0.0)];
        let shadow = SHADOW.map(|(distance, strength)| (distance * size, strength));
        outline(p, shell, radius, &shadow, |_, out| black((0.72 + 0.28 * out.y) * alpha));
        if self.pulse > 0.0 {
            const LIGHT: [(f32, f32); 5] = [(0.0, 0.75), (3.0, 0.45), (8.0, 0.2), (15.0, 0.06), (24.0, 0.0)];
            outline(p, shell, radius, &LIGHT, |point, _| with_alpha(palette.accent(along(shell, point)), self.pulse * alpha));
        }

        let picture = self.picture_alpha.value(self.now);
        let milk = alpha * (1.0 - picture);
        if milk > 0.001 {
            self.draw_artwork(p, shell, radius, 0.34 * milk);
            paint::image(p, shell, radius, self.skin.textures.milk.id(), paint::FULL_UV, white(milk));
        }
        if picture > 0.001 {
            self.draw_picture(p, shell, radius, 0.9 * alpha * picture);
        }
        // Past the gradient's end the texture's last, see-through row goes on.
        let sheen = Rect::from_min_max(Pos2::ZERO, pos2(1.0, shell.height() / (shell.height() * 0.5).clamp(1.0, 64.0)));
        paint::image(p, shell, radius, self.skin.textures.sheen.id(), sheen, white(alpha * (1.0 - 0.6 * picture)));

        // Light catches the rim most at the top, and a little at the bottom.
        let rim = |_: Pos2, out: Vec2| white(alpha * (0.62 + 0.38 * out.y * out.y - 0.12 * out.y.max(0.0)));
        outline(p, shell, radius, &[(-1.9, 0.0), (-1.2, 1.0), (-0.5, 1.0), (0.1, 0.0)], rim);
        outline(p, shell, radius, &[(-9.0 * size, 0.0), (-4.0 * size, 0.12), (-1.5, 0.42)], rim);
    }

    /// Near-black, with an edge glowing in the song's colours, brighter on a beat.
    fn draw_neon(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32, palette: &Palette, size: f32) {
        let dark = Color32::from_rgb(8, 7, 12).lerp_to_gamma(palette.base, 0.25);
        p.rect_filled(shell, radius, with_alpha(dark, alpha));
        let picture = self.picture_alpha.value(self.now);
        if picture > 0.001 {
            self.draw_picture(p, shell, radius, alpha * picture);
            p.rect_filled(shell, radius, black(0.3 * alpha * picture));
        }
        let lit = 0.72 + 0.28 * self.pulse;
        let reach = vec2(shell.width() * 0.62, (shell.height() * 0.6).max(70.0 * size));
        for (corner, color) in [(shell.left_top(), palette.accent(0.0)), (shell.right_bottom(), palette.accent(1.0))] {
            self.draw_blob(p, shell, radius, corner, reach, with_alpha(color, 0.34 * lit * alpha));
        }

        const GLOW: [(f32, f32); 10] =
            [(-14.0, 0.0), (-8.0, 0.045), (-4.0, 0.13), (-1.6, 0.30), (0.0, 0.50), (2.0, 0.30), (5.0, 0.16), (9.0, 0.075), (14.0, 0.026), (20.0, 0.0)];
        let wide = size * (1.0 + 0.35 * self.pulse);
        let glow = GLOW.map(|(distance, strength)| (distance * wide, strength));
        outline(p, shell, radius, &glow, |point, _| with_alpha(palette.accent(along(shell, point)), lit * alpha));
        // The tube itself: nearly white inside its colour.
        outline(p, shell, radius, &[(-2.1, 0.0), (-1.3, 1.0), (-0.5, 1.0), (0.3, 0.0)], |point, _| {
            let color = palette.accent(along(shell, point)).lerp_to_gamma(Color32::WHITE, 0.35 + 0.35 * self.pulse);
            with_alpha(color, (0.85 + 0.15 * self.pulse) * alpha)
        });
    }

    /// Black, for OLED screens, and nothing but a hairline around it.
    fn draw_midnight(&self, p: &Painter, shell: Rect, radius: f32, alpha: f32, palette: &Palette) {
        p.rect_filled(shell, radius, black(alpha));
        let picture = self.picture_alpha.value(self.now);
        if picture > 0.001 {
            self.draw_picture(p, shell, radius, alpha * picture);
        }
        let edge = white(0.15).lerp_to_gamma(palette.tint, 0.45 * self.pulse);
        p.rect_stroke(shell, radius, Stroke::new(1.0, with_alpha(edge, alpha)), StrokeKind::Inside);
    }

    /// The box that holds a group of controls (the player's buttons, the equalizer's sliders).
    pub(super) fn draw_panel(&self, p: &Painter, rect: Rect, radius: f32) {
        let _ink = paint::ink(0.0);
        let t = self.skin.fade.value(self.now);
        let (mut fill, mut edge) = self.panel_colors(self.skin.to);
        if t < 1.0 {
            let before = self.panel_colors(self.skin.from);
            (fill, edge) = (before.0.lerp_to_gamma(fill, t), before.1.lerp_to_gamma(edge, t));
        }
        p.rect_filled(rect, radius, fill);
        p.rect_stroke(rect, radius, Stroke::new(1.0, edge), StrokeKind::Inside);
    }

    /// Its fill and its edge.
    fn panel_colors(&self, skin: Skin) -> (Color32, Color32) {
        let classic = (black(0.25), white(0.06));
        match skin {
            Skin::Classic => classic,
            Skin::Glass => {
                let light = self.lightness();
                (classic.0.lerp_to_gamma(white(0.30), light), classic.1.lerp_to_gamma(white(0.55), light))
            }
            Skin::Neon => (black(0.4), with_alpha(self.palette.accent(0.5), 0.30)),
            Skin::Midnight => (white(0.055), white(0.07)),
        }
    }

    /// A small card in this style, to pick it by (about 96x56 points).
    pub(super) fn draw_skin_preview(&self, p: &Painter, rect: Rect, skin: Skin) {
        let k = (rect.width() / 96.0).min(rect.height() / 56.0);
        let palette = self.palette_in(skin);
        {
            let _ink = paint::ink(0.0);
            self.draw_skin(p, rect, 14.0 * k, 1.0, skin, 0.5);
        }
        let _ink = paint::ink(Look::of(skin).ink * (1.0 - self.picture_alpha.value(self.now)));
        let part = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(rect.min + vec2(x, y) * k, vec2(w, h) * k);
        self.draw_cover(p, part(10.0, 9.0, 22.0, 22.0), Look::of(skin).cover * 0.55 * k, 10.0 * k);
        p.rect_filled(part(38.0, 13.0, 44.0, 5.0), 2.5 * k, white(0.95));
        p.rect_filled(part(38.0, 22.0, 30.0, 4.0), 2.0 * k, white(0.5));
        p.rect_filled(part(10.0, 41.0, 76.0, 4.0), 2.0 * k, white(0.2));
        p.rect_filled(part(10.0, 41.0, 42.0, 4.0), 2.0 * k, palette.tint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toned_colours_keep_their_hue_and_are_equally_light() {
        for hue in [0.0, 55.0, 120.0, 210.0, 285.0] {
            let color = toned(art::hsl(hue, 0.8, 0.85), 0.72, 0.13);
            assert!((egui::Rgba::from(color).intensity() - 0.13).abs() < 0.01, "{hue}");
            let (found, _, _) = art::rgb_to_hsl(color.r(), color.g(), color.b());
            assert!((found - hue).abs() < 3.0 || (found - hue).abs() > 357.0, "{found}, not {hue}");
        }
        // No colour: none made up.
        let grey = toned(Color32::from_rgb(230, 230, 230), 0.9, 0.3);
        assert!(grey.r() == grey.g() && grey.g() == grey.b());
    }

    #[test]
    fn classic_is_the_usual_look() {
        let look = Look::of(Skin::default());
        assert_eq!((look.pill, look.card, look.cover, look.shadow, look.glow, look.ink), (20.0, 28.0, 12.0, 1.0, 0.9, 0.0));
    }
}
