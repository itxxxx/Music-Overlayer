//! The logo the overlay can fold into: the album's cover as a record, or the user's picture, with
//! no surface behind it. It jumps with the beat; the record turns while the music plays, and the
//! picture moves on the beats as the user chose (`LogoMotion`). What turns is drawn by `turn`.

mod turn;

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
use eframe::egui::{self, Color32, ColorImage, CursorIcon, Painter, Pos2, Rect, Shadow, Shape, Stroke, TextureHandle, TextureId, TextureOptions, Vec2, pos2, vec2};

use super::anim::{self, Spring, Tween};
use super::art::{self, MIPMAPPED, Palette};
use super::paint::{self, Icon, black, white};
use super::{App, COVER_FADE};
use crate::background::{self, Background, Status};
use crate::model::{Folded, LogoColor, LogoFinish, LogoMotion, LogoStyle, Settings};

/// What turns is drawn this often: it turns slowly.
const TURN_FPS: f64 = 30.0;
/// How much larger a full beat makes the logo. It goes past that at first, then settles.
const PUNCH: f32 = 0.15;
const PUNCH_SPRING: (f32, f32, f32) = (900.0, 14.0, 0.7);
/// Dancing, the picture leans over to one side on a beat, and back, with this spring.
const SWAY_SPRING: (f32, f32, f32) = (260.0, 13.0, 1.0);
/// How much larger loud music makes it between the beats.
const SWELL: f32 = 0.035;
/// How much of it is left while the music is paused.
const PAUSED: f32 = 0.82;
/// How long a picture may take to load before the record stands in for it, in seconds.
const PATIENCE: f64 = 0.8;
/// A picture no longer drawn is let go after this long, in seconds.
const PICTURE_KEPT: f64 = 5.0;

/// Room around the logo's box for its glow, as a share of the box.
const MARGIN: f32 = 0.28;

/// The user's own picture.
struct Picture {
    source: String,
    file: Background,
    /// Its newest frame, width / height, and its blurred shape.
    shown: Option<Drawn>,
    since: f64,
    used: f64,
}

/// The emblem, white on clear: drawn in the logo's colour.
const EMBLEM: &[u8] = include_bytes!("../../assets/logos/emblem.png");

/// A picture to draw: its texture, width / height, and its blurred shape.
type Drawn = (TextureHandle, f32, TextureHandle);

pub struct State {
    repaint: Arc<dyn Fn() + Send + Sync>,
    picture: Option<Picture>,
    /// The emblem, once it's been shown.
    emblem: Option<Drawn>,
    punch: Spring,
    /// How loud the music is, smoothed.
    level: f32,
    angle: f32,
    /// 1 while it turns as usual, 0 at rest.
    speed: f32,
    /// The demo's: always turned this far.
    turned: Option<f32>,
    /// The picture's motion: how much of it there is (0 paused, 1 playing), the last beat (when
    /// it was on the frame clock and as the audio told it, and how strong), which way it leans,
    /// and how far it has spun and is to spin.
    moves: f32,
    beat_at: f64,
    last_beat: Option<std::time::Instant>,
    strength: f32,
    side: Spring,
    lean: f32,
    spin: f32,
    spin_to: f32,
    turner: turn::Turner,
    alpha: Tween,
    last: f64,
}

impl State {
    pub fn new(settings: &Settings, repaint: impl Fn() + Send + Sync + Clone + 'static) -> State {
        let mut state = State {
            repaint: Arc::new(repaint),
            picture: None,
            emblem: None,
            punch: Spring::new(0.0, PUNCH_SPRING),
            level: 0.0,
            angle: 0.0,
            speed: 0.0,
            turned: if super::demo::enabled() { super::demo::turn() } else { None },
            moves: 0.0,
            beat_at: f64::NEG_INFINITY,
            last_beat: None,
            strength: 0.0,
            side: Spring::new(0.0, SWAY_SPRING),
            lean: 1.0,
            spin: 0.0,
            spin_to: 0.0,
            turner: turn::Turner::default(),
            alpha: Tween::new(1.0),
            last: 0.0,
        };
        if settings.folded == Folded::Logo && settings.logo == LogoStyle::Own {
            state.want_picture(&settings.logo_picture, 0.0);
        }
        state
    }

    /// Loads the user's picture unless it's the one that's there.
    fn want_picture(&mut self, source: &str, now: f64) {
        if source.is_empty() {
            self.picture = None;
        } else if self.picture.as_ref().is_none_or(|picture| picture.source != source) {
            let repaint = self.repaint.clone();
            let file = Background::start_for(background::LOGO, source, background::Look::default(), move || repaint());
            self.picture = Some(Picture { source: source.to_owned(), file, shown: None, since: now, used: now });
        }
        if let Some(picture) = &mut self.picture {
            picture.used = now;
        }
    }
}

impl Picture {
    fn take_frame(&mut self, ctx: &egui::Context) {
        let Some(frame) = self.file.take_frame() else { return };
        let [w, h] = frame.resolution();
        let aspect = w as f32 / h.max(1) as f32;
        let blurred = silhouette(&frame);
        match &mut self.shown {
            Some((texture, old, halo)) => {
                texture.set(frame, MIPMAPPED);
                halo.set(blurred, TextureOptions::LINEAR);
                *old = aspect;
            }
            None => self.shown = Some((ctx.load_texture("logo-picture", frame, MIPMAPPED), aspect, ctx.load_texture("logo-halo", blurred, TextureOptions::LINEAR))),
        }
    }
}

/// The size of a picture of this shape in a square box 1 across.
fn inside(aspect: f32) -> Vec2 {
    if aspect > 1.0 { vec2(1.0, 1.0 / aspect) } else { vec2(aspect, 1.0) }
}

/// The picture's shape, small and blurred, in a box with the logo's margin: its shadow and glow.
fn silhouette(frame: &ColorImage) -> ColorImage {
    const SIDE: usize = 64;
    let [w, h] = frame.resolution();
    let size = inside(w as f32 / h.max(1) as f32);
    // Where this pixel of the box's starts in the picture, along one side.
    let from = |i: usize, share: f32, pixels: usize| (((i as f32 / SIDE as f32 - 0.5) * (1.0 + 2.0 * MARGIN) / share + 0.5) * pixels as f32).floor();
    let range = |i: usize, share: f32, pixels: usize| {
        let (a, b) = (from(i, share, pixels), from(i + 1, share, pixels));
        a.clamp(0.0, pixels as f32) as usize..b.max(a + 1.0).clamp(0.0, pixels as f32) as usize
    };
    let mut shape: Vec<[f32; 1]> = (0..SIDE * SIDE)
        .map(|i| {
            let (columns, rows) = (range(i % SIDE, size.x, w), range(i / SIDE, size.y, h));
            let count = (columns.len() * rows.len()).max(1) as f32;
            let sum: u32 = rows.flat_map(|y| columns.clone().map(move |x| y * w + x)).map(|at| u32::from(frame.pixels()[at].a())).sum();
            [sum as f32 / count / 255.0]
        })
        .collect();
    for _ in 0..3 {
        art::box_blur(&mut shape, SIDE, SIDE, 2);
    }
    ColorImage::new([SIDE, SIDE], shape.into_iter().map(|[a]| white(a)).collect())
}

/// An emblem's colours: from its top to its bottom, its glow, and what makes it stand out from
/// whatever is behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ink {
    top: Color32,
    bottom: Color32,
    glow: Color32,
    halo: Color32,
}

/// "Its own": the album's (the picture's glow comes from the picture, in `paint_own`).
fn ink(color: LogoColor, palette: &Palette) -> Ink {
    let rgb = Color32::from_rgb;
    let dark = black(0.72);
    let album = Ink { top: palette.tint, bottom: palette.accents[1], glow: palette.accents[1], halo: dark };
    match color {
        LogoColor::White => Ink { top: Color32::WHITE, bottom: rgb(214, 217, 230), glow: rgb(236, 238, 255), halo: dark },
        LogoColor::Black => Ink { top: rgb(46, 46, 56), bottom: rgb(9, 9, 13), glow: rgb(235, 235, 245), halo: white(0.5) },
        LogoColor::Album | LogoColor::Own => album,
    }
}

/// How a logo is right now.
#[derive(Clone, Copy)]
struct Pose {
    centre: Pos2,
    /// Half its box.
    half: f32,
    angle: f32,
    /// How brightly it glows with the music: 0 at rest, 1 on a full beat.
    flare: f32,
    ink: Ink,
    /// False for a preview, which stands still.
    moves: bool,
}

/// A texture's part over a box, turned; its colour goes from the box's top to its bottom on the
/// screen, whichever way it's turned. Turned, a texture twice as fine as the screen is drawn by
/// `turner`.
fn quad(p: &Painter, texture: &TextureHandle, uv: Rect, centre: Pos2, half: Vec2, angle: f32, (top, bottom): (Color32, Color32), turner: Option<&turn::Turner>) {
    let turn = egui::emath::Rot2::from_angle(angle);
    let tall = half.y * if angle == 0.0 { 1.0 } else { std::f32::consts::SQRT_2 };
    let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, y)| {
        let at = turn * vec2(x * half.x, y * half.y);
        let uv = uv.lerp_inside(vec2((x + 1.0) / 2.0, (y + 1.0) / 2.0));
        Vertex { pos: centre + at, uv, color: top.lerp_to_gamma(bottom, (at.y / tall + 1.0) / 2.0) }
    });
    match turner {
        Some(turner) if angle != 0.0 && turner.works() => turner.draw(p, texture.id(), corners),
        _ => {
            let mut mesh = Mesh::with_texture(texture.id());
            mesh.vertices.extend(corners);
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            p.add(Shape::mesh(mesh));
        }
    }
}

/// A texture's part as a disc, turned, with smooth edges and a colour from top to bottom.
fn disc(p: &Painter, texture: TextureId, uv: Rect, centre: Pos2, radius: f32, angle: f32, (top, bottom): (Color32, Color32)) {
    const AROUND: u32 = 96;
    let turn = egui::emath::Rot2::from_angle(-angle);
    let soft = 0.5 / p.ctx().pixels_per_point();
    let mut mesh = Mesh::with_texture(texture);
    let mut put = |at: Vec2, shown: f32| {
        let color = top.lerp_to_gamma(bottom, (at.y / radius + 1.0) / 2.0).gamma_multiply(shown);
        let from = turn * (at / radius / 2.0);
        mesh.vertices.push(Vertex { pos: centre + at, uv: uv.center() + from * uv.size(), color });
    };
    put(Vec2::ZERO, 1.0);
    for i in 0..AROUND {
        let way = Vec2::angled(i as f32 / AROUND as f32 * TAU);
        put(way * (radius - soft), 1.0);
        put(way * (radius + soft), 0.0);
    }
    for i in 0..AROUND {
        let (a, b) = (1 + i * 2, 1 + (i + 1) % AROUND * 2);
        mesh.indices.extend([0, a, b, a, a + 1, b, b, a + 1, b + 1]);
    }
    p.add(Shape::mesh(mesh));
}

impl App {
    /// The logo is all that's there (or will be, once the card has folded into it).
    pub(super) fn is_logo(&self) -> bool {
        !self.expanded && self.settings.folded == Folded::Logo
    }

    /// Whether this place is on the pill or card, or on the round logo.
    pub(super) fn on_shell(&self, at: Pos2) -> bool {
        let shell = self.shell_rect();
        if self.is_logo() { shell.center().distance(at) <= shell.width() / 2.0 } else { shell.expand(2.0).contains(at) }
    }

    /// Where the shell takes the mouse: boxes, which a circle is made up of.
    pub(super) fn shell_hits(&self) -> Vec<Rect> {
        let shell = self.shell_rect();
        if self.is_logo() { circle_boxes(shell.center(), shell.width() / 2.0) } else { vec![shell] }
    }

    /// The song's colours, following its artwork as that fades over to the next.
    fn logo_palette(&self) -> Palette {
        let t = anim::ease_out(((self.now - self.art_changed) as f32 / COVER_FADE).clamp(0.0, 1.0));
        self.old_art.as_ref().map_or(self.palette, |old| old.palette.mix(self.palette, t))
    }

    /// Every frame, also while the logo isn't drawn: its picture only moves with the music, and is
    /// let go once it isn't used.
    pub(super) fn step_logo_picture(&mut self, shown: bool) {
        let used = self.settings.logo == LogoStyle::Own;
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        if self.logo.picture.as_ref().is_some_and(|picture| !used && self.now - picture.used > PICTURE_KEPT) {
            self.logo.picture = None;
        }
        if let Some(picture) = &self.logo.picture {
            picture.file.set_moving(shown && used && playing && self.is_logo());
        }
    }

    /// The folded logo in its box, with the beat.
    pub(super) fn draw_logo(&mut self, p: &Painter, rect: Rect) {
        let now = self.now;
        let dt = ((now - self.logo.last) as f32).clamp(0.0, 0.1);
        self.logo.last = now;
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        let reacts = playing && self.settings.beat_reaction;

        // A beat makes it jump past its new size and swing back (`pulse` is 0 when it shouldn't).
        let pulse = self.pulse;
        self.moving |= self.logo.punch.step(pulse, dt);
        let loud = if reacts && self.levels_wanted.0 {
            let levels = self.source.bars(super::bars::PILL);
            levels.iter().sum::<f32>() / levels.len().max(1) as f32
        } else {
            0.0
        };
        let level = self.logo.level;
        let follow = if loud > level { 0.05 } else { 0.25 };
        self.logo.level = level + (loud - level) * (1.0 - (-dt / follow).exp());
        if loud == 0.0 && level > 0.0 {
            // Sinking to rest. (While it follows the music, new levels ask for their frames.)
            self.moving = true;
            if level < 0.01 {
                self.logo.level = 0.0;
            }
        }

        // Turning, a little faster on a beat; a pause lets it run out.
        let turn = if self.settings.logo == LogoStyle::Cover { 0.45 } else { 0.0 };
        let wanted = if playing { 1.0 } else { 0.0 };
        if turn != 0.0 {
            self.logo.speed += (wanted - self.logo.speed) * (1.0 - (-dt / 0.3).exp());
            if (self.logo.speed - wanted).abs() < 0.02 {
                self.logo.speed = wanted;
            } else {
                self.moving = true;
            }
            self.logo.angle = (self.logo.angle + turn * self.logo.speed * (1.0 + 5.0 * pulse) * dt).rem_euclid(TAU);
            if playing {
                self.wake_in(1.0 / TURN_FPS);
            }
        }

        if let Some(turned) = self.logo.turned {
            self.logo.angle = turned;
        }
        if self.settings.logo.moves_on_beats() {
            self.step_motion(dt, playing, reacts);
        }

        let hovered = self.hovered && self.is_logo() && !self.menu.is_open();
        let held = hovered && self.press.as_ref().is_some_and(|press| !press.dragging);
        if hovered {
            p.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let lift = self.spring("logo-lift", if hovered { 1.0 } else { 0.0 }, anim::PRESS);
        let press = self.spring("logo-press", if held { 1.0 } else { 0.0 }, anim::PRESS);
        self.logo.alpha.set(if playing || hovered { 1.0 } else { PAUSED }, now, 0.35, 0.0, anim::ease_out);
        self.tween_moving(&[self.logo.alpha]);

        // Folding, it comes up out of the shrinking card; opening, it grows into it.
        let bare = self.bare.value(now);
        let shown = if self.expanded { 1.0 + 0.35 * (1.0 - bare) } else { 0.6 + 0.4 * bare };
        let level = self.logo.level;
        let scale = shown * (1.0 + 0.06 * lift - 0.05 * press + PUNCH * self.logo.punch.value + SWELL * level);
        let mut p = p.clone();
        p.multiply_opacity(self.logo.alpha.value(now) * bare);
        let half = rect.width() / 2.0;
        let pose = Pose {
            centre: rect.center() - vec2(0.0, 0.05 * half * lift),
            half: half * scale,
            angle: self.logo.angle,
            flare: (pulse + 0.25 * level + 0.12 * lift).min(1.2),
            ink: ink(self.settings.logo_color, &self.logo_palette()),
            moves: true,
        };
        self.paint_logo(&p, self.settings.logo, pose);
    }

    /// A logo of this style in a box, standing still, with the finish and colour that are set.
    pub(super) fn draw_logo_preview(&mut self, p: &Painter, rect: Rect, style: LogoStyle) {
        let half = rect.width().min(rect.height()) / 2.0;
        let pose = Pose { centre: rect.center(), half, angle: 0.0, flare: 0.0, ink: ink(self.settings.logo_color, &self.logo_palette()), moves: false };
        self.paint_logo(p, style, pose);
    }

    fn paint_logo(&mut self, p: &Painter, style: LogoStyle, pose: Pose) {
        match style {
            LogoStyle::Cover => self.paint_record(p, &pose),
            LogoStyle::Emblem => self.paint_emblem(p, pose),
            LogoStyle::Own => {
                if !self.paint_own(p, pose) {
                    let ink = ink(self.settings.logo_color, &self.logo_palette());
                    self.paint_record(p, &Pose { ink, ..pose });
                }
            }
        }
    }

    /// The user's picture. False when there's none to show.
    fn paint_own(&mut self, p: &Painter, pose: Pose) -> bool {
        let now = self.now;
        // Its motion, unless it's a preview (which stands still).
        let motion = if pose.moves { self.logo.moved(self.settings.logo_motion, now) } else { Moved::STILL };
        let angle = if pose.moves { motion.angle + self.logo.spin } else { 0.0 };
        let turner = self.logo.turner.clone();
        self.logo.want_picture(&self.settings.logo_picture, now);
        let Some(picture) = &mut self.logo.picture else { return false };
        picture.take_frame(p.ctx());
        let status = picture.file.status();
        let Some((texture, aspect, halo)) = picture.shown.as_ref().filter(|_| !matches!(status, Status::Failed(_))) else {
            // A moment of nothing rather than the record flashing by.
            let left = picture.since + PATIENCE - now;
            let soon = status == Status::Loading && left > 0.0;
            if soon {
                self.wake_in(left);
            }
            return soon;
        };
        let mut ink = pose.ink;
        if self.settings.logo_color == LogoColor::Own
            && let Some(palette) = picture.file.palette()
        {
            ink.glow = palette.accents[1];
        }
        let glow = if self.settings.logo_finish == LogoFinish::Neon { 0.8 + 0.4 * pose.flare } else { 0.85 * pose.flare };
        paint_moving(p, &pose, &motion, angle, (texture, *aspect, halo), &ink, glow, (Color32::WHITE, Color32::WHITE), &turner);
        true
    }

    /// The emblem in the logo's colour, moving like a picture of the user's.
    fn paint_emblem(&mut self, p: &Painter, pose: Pose) {
        let motion = if pose.moves { self.logo.moved(self.settings.logo_motion, self.now) } else { Moved::STILL };
        let angle = if pose.moves { motion.angle + self.logo.spin } else { 0.0 };
        let emblem = self.logo.emblem.get_or_insert_with(|| {
            let image = image::load_from_memory(EMBLEM).map(|image| image.to_rgba8()).unwrap_or_else(|_| image::RgbaImage::new(1, 1));
            let frame = ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
            let aspect = image.width() as f32 / image.height().max(1) as f32;
            (p.ctx().load_texture("logo-emblem", frame.clone(), MIPMAPPED), aspect, p.ctx().load_texture("logo-emblem-halo", silhouette(&frame), TextureOptions::LINEAR))
        });
        let ink = pose.ink;
        // Thin and bright, it would drown in a glow as strong as a picture's.
        let glow = if self.settings.logo_finish == LogoFinish::Neon { 0.4 + 0.3 * pose.flare } else { 0.45 * pose.flare };
        paint_moving(p, &pose, &motion, angle, (&emblem.0, emblem.1, &emblem.2), &ink, glow, (ink.top, ink.bottom), &self.logo.turner);
    }

    /// The album's cover as a record in a thin ring.
    fn paint_record(&self, p: &Painter, pose: &Pose) {
        let Pose { centre, half, angle, flare, ink, .. } = *pose;
        // The usual logo is 64 points across.
        let unit = half / 32.0;
        let finish = self.settings.logo_finish;
        let ring = half - 2.0 * unit;
        let radius = if finish == LogoFinish::Outline { ring - 4.0 * unit } else { ring };
        let around = |r: f32| Rect::from_center_size(centre, Vec2::splat(r * 2.0));
        let shadow = |r: f32, down: f32, blur: f32, color: Color32| {
            p.add(Shadow { offset: [0, down.round() as i8], blur: blur.round() as u8, spread: 0, color }.as_shape(around(r), r));
        };
        shadow(ring, 2.0 * unit, 12.0 * unit, ink.halo);
        let glow = if finish == LogoFinish::Neon { 0.75 + 0.4 * flare } else { 0.9 * flare };
        shadow(ring + 2.0 * unit * flare, 0.0, 18.0 * unit, paint::with_alpha(ink.glow, glow));

        let t = anim::ease_out(((self.now - self.art_changed) as f32 / COVER_FADE).clamp(0.0, 1.0));
        p.circle_filled(centre, radius, self.palette.base);
        let cover = |art: &art::Art, alpha: f32| {
            let uv = paint::cover_uv(art.aspect, around(radius));
            disc(p, art.cover.id(), uv, centre, radius, angle, (white(alpha), white(alpha)));
        };
        if let Some(old) = &self.old_art {
            cover(old, 1.0 - t);
        }
        match &self.art {
            Some(art) => {
                cover(art, if self.old_art.is_some() { t } else { 1.0 });
                // The hole in the middle of a record.
                p.circle_filled(centre, 3.2 * unit, black(0.55));
                p.circle_stroke(centre, 3.2 * unit, Stroke::new(1.1 * unit, paint::with_alpha(ink.top, 0.9)));
            }
            None => {
                disc(p, self.gradients.placeholder.id(), paint::FULL_UV, centre, radius, 0.0, (Color32::WHITE, Color32::WHITE));
                paint::icon(p, Icon::Music, centre, 24.0 * unit, white(0.6), 2.2);
            }
        }

        let circle = |r: f32, width: f32, color: Color32| {
            p.circle_stroke(centre, r, Stroke::new(width * unit, color));
        };
        match finish {
            LogoFinish::Solid => {
                circle(ring - 1.6 * unit, 1.2, black(0.35));
                circle(ring, 2.4, ink.top);
            }
            LogoFinish::Glass => {
                disc(p, TextureId::default(), Rect::from_min_max(WHITE_UV, WHITE_UV), centre, radius, 0.0, (white(0.5), white(0.0)));
                circle(ring - 1.4 * unit, 1.6, white(0.2));
                circle(ring, 1.3, white(0.85));
            }
            LogoFinish::Neon => {
                circle(ring, 4.6, paint::with_alpha(ink.glow, 0.4));
                circle(ring, 2.6, ink.glow.lerp_to_gamma(ink.top, 0.35));
                circle(ring, 1.1, ink.top.lerp_to_gamma(Color32::WHITE, 0.75));
            }
            LogoFinish::Outline => circle(ring, 1.5, ink.top),
        }
    }
}

/// A picture moved on the beats, with its shadow on the ground and its glow, coloured top to bottom.
#[allow(clippy::too_many_arguments)]
fn paint_moving(p: &Painter, pose: &Pose, motion: &Moved, angle: f32, (texture, aspect, halo): (&TextureHandle, f32, &TextureHandle), ink: &Ink, glow: f32, colors: (Color32, Color32), turner: &turn::Turner) {
    let centre = pose.centre + motion.offset * pose.half;
    let squash = vec2(1.0 + 0.8 * (1.0 - motion.squash), motion.squash);
    let around = Vec2::splat(pose.half * (1.0 + 2.0 * MARGIN)) * squash;
    let halo_color = paint::with_alpha(ink.halo, 0.8);
    // The shadow stays on the ground while it hops.
    let ground = vec2(motion.offset.x * pose.half, pose.half * 0.04 + (-motion.offset.y * pose.half).max(0.0) * 0.3);
    quad(p, halo, paint::FULL_UV, pose.centre + ground, around, angle, (halo_color, halo_color), None);
    let glow_color = paint::with_alpha(ink.glow, glow);
    quad(p, halo, paint::FULL_UV, centre, around * (1.0 + 0.12 * pose.flare), angle, (glow_color, glow_color), None);
    quad(p, texture, paint::FULL_UV, centre, inside(aspect) * pose.half * squash, angle, colors, Some(turner));
}

/// How the user's picture is moved right now: off its middle (in halves of its box, y down),
/// turned, and squashed (below 1: flatter and wider, as when it lands).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Moved {
    offset: Vec2,
    angle: f32,
    squash: f32,
}

impl Moved {
    const STILL: Moved = Moved { offset: Vec2::ZERO, angle: 0.0, squash: 1.0 };
}

/// Up and down once over `long` seconds, `since` seconds after it started: 0, up to 1, back to 0.
fn hop(since: f32, long: f32) -> f32 {
    if (0.0..long).contains(&since) { (PI * since / long).sin() } else { 0.0 }
}

/// The picture's motion. `since`: seconds since the last beat; `strength`: how strong it was,
/// 0..=1; `side`: which way it leans, -1..=1; `amount`: 0 still, 1 all of it. Between the beats
/// it comes to rest.
fn motion(motion: LogoMotion, since: f32, strength: f32, side: f32, amount: f32) -> Moved {
    let moved = match motion {
        // Spinning is its angle (`State::spin`).
        LogoMotion::Still | LogoMotion::Spin => Moved::STILL,
        // Over to one side on a beat, leaning into it with a hop, and back to the middle.
        LogoMotion::Dance => {
            let up = hop(since, 0.26) * strength;
            Moved { offset: vec2(0.12 * side, -0.1 * up), angle: 0.24 * side, squash: 1.0 }
        }
        // Up on a beat, as high as it's strong, and down again, squashed for a moment where it
        // lands.
        LogoMotion::Bounce => {
            let (up, landing) = (hop(since, 0.34), hop(since - 0.34, 0.14));
            let high = 0.35 + 0.65 * strength;
            Moved { offset: vec2(0.0, -0.26 * high * up * up.sqrt()), angle: 0.0, squash: 1.0 - 0.14 * high * landing + 0.05 * high * up }
        }
        // Lifted by a beat, tilting a little, then drifting back down.
        LogoMotion::Float => {
            const RISE: f32 = 0.12;
            let lifted = if !(0.0..2.0).contains(&since) {
                0.0
            } else if since < RISE {
                (since / RISE * std::f32::consts::FRAC_PI_2).sin()
            } else {
                (-(since - RISE) / 0.35).exp()
            } * strength;
            Moved { offset: vec2(0.0, -0.14 * lifted), angle: 0.08 * lifted * side.signum(), squash: 1.0 }
        }
    };
    Moved { offset: moved.offset * amount, angle: moved.angle * amount, squash: 1.0 + (moved.squash - 1.0) * amount }
}

/// The beat that turns the picture round once: stronger than this.
const SPIN_BEAT: f32 = 0.5;

impl State {
    fn moved(&self, how: LogoMotion, now: f64) -> Moved {
        motion(how, (now - self.beat_at) as f32, self.strength, self.side.value, self.moves)
    }
}

impl App {
    /// Moves the user's picture with the music's beats: each one sets it going, and between them it
    /// comes to rest. Paused, or with no beats to go by, it stays still.
    fn step_motion(&mut self, dt: f32, playing: bool, reacts: bool) {
        let now = self.now;
        let how = self.settings.logo_motion;
        let beat = if reacts { self.source.pulse() } else { None };
        let logo = &mut self.logo;
        let wanted = if playing && how != LogoMotion::Still { 1.0 } else { 0.0 };
        logo.moves += (wanted - logo.moves) * (1.0 - (-dt / 0.25).exp());
        if (logo.moves - wanted).abs() < 0.01 {
            logo.moves = wanted;
        }
        if let Some((at, strength)) = beat.filter(|(at, _)| logo.last_beat != Some(*at)) {
            logo.last_beat = Some(at);
            logo.beat_at = now - at.elapsed().as_secs_f64().min(0.1);
            logo.strength = strength.clamp(0.0, 1.0);
            logo.lean = -logo.lean;
            // Once round on a strong beat; one more after it at most.
            if how == LogoMotion::Spin && strength >= SPIN_BEAT && logo.spin_to - logo.spin < PI {
                logo.spin_to += TAU;
            }
        }
        let since = now - logo.beat_at;
        let side = if logo.moves > 0.0 && since < 0.45 { logo.lean } else { 0.0 };
        let swaying = logo.side.step(side, dt);
        let left = logo.spin_to - logo.spin;
        let spinning = left > 1e-3;
        if spinning {
            logo.spin += left * (1.0 - (-dt / 0.13).exp());
        } else {
            (logo.spin, logo.spin_to) = (0.0, 0.0);
        }
        if since < 2.0 || swaying || spinning || logo.moves != wanted {
            self.moving = true;
            self.wake_in(1.0 / TURN_FPS);
        }
    }
}

/// Boxes that together are about this circle: a wide one through the middle, and narrower ones
/// above and below it.
fn circle_boxes(centre: Pos2, radius: f32) -> Vec<Rect> {
    // Each row is as wide as the circle is at the row's middle.
    const ROWS: [f32; 3] = [-0.95, -0.7, -0.4];
    let wide = |y: f32| radius * (1.0 - y * y).sqrt();
    let mut boxes = vec![Rect::from_center_size(centre, vec2(radius, radius * 0.4) * 2.0)];
    for pair in ROWS.windows(2) {
        let half = wide((pair[0] + pair[1]) / 2.0);
        let upper = Rect::from_min_max(pos2(centre.x - half, centre.y + pair[0] * radius), pos2(centre.x + half, centre.y + pair[1] * radius));
        boxes.push(upper);
        boxes.push(upper.translate(vec2(0.0, 2.0 * (centre.y - upper.center().y))));
    }
    boxes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_make_up_the_circle() {
        let boxes = circle_boxes(pos2(50.0, 50.0), 32.0);
        let on = |x: f32, y: f32| boxes.iter().any(|b| b.contains(pos2(x, y)));
        let (mut wrong, mut inside) = (0, 0);
        for i in 0..100 * 100 {
            let (x, y) = ((i % 100) as f32 + 0.5, (i / 100) as f32 + 0.5);
            let in_circle = pos2(x, y).distance(pos2(50.0, 50.0)) <= 32.0;
            inside += usize::from(in_circle);
            wrong += usize::from(on(x, y) != in_circle);
        }
        assert!(wrong * 10 < inside, "{wrong} of {inside}");
        // The corners of its square are not on it.
        assert!(!on(21.0, 21.0) && !on(79.0, 79.0) && on(50.0, 50.0) && on(20.0, 50.0));
    }

    #[test]
    fn every_logo_stands_out_from_what_is_behind_it() {
        let light = |c: Color32| f32::from(c.r()) * 0.3 + f32::from(c.g()) * 0.59 + f32::from(c.b()) * 0.11;
        for &color in LogoColor::ALL {
            let ink = ink(color, &Palette::default());
            let halo = if ink.halo.r() > 0 { 255.0 } else { 0.0 };
            assert!((light(ink.top) - halo).abs() > 70.0, "{color:?}");
        }
        // Only the album's colours follow the song (its own are the album's).
        let other = Palette { tint: Color32::RED, ..Palette::default() };
        for (color, follows) in [(LogoColor::Own, true), (LogoColor::Album, true), (LogoColor::White, false), (LogoColor::Black, false)] {
            assert_eq!(ink(color, &other) != ink(color, &Palette::default()), follows);
        }
    }

    #[test]
    fn pictures_keep_their_shape() {
        assert_eq!(inside(2.0), vec2(1.0, 0.5));
        assert_eq!(inside(0.25), vec2(0.25, 1.0));
        // A wide picture, see-through on its left: so is its shadow, which is only in the middle.
        let picture = ColorImage::new([200, 50], (0..200 * 50).map(|i| if i % 200 < 100 { Color32::TRANSPARENT } else { Color32::WHITE }).collect());
        let shape = silhouette(&picture);
        let at = |x: usize, y: usize| shape.pixels()[y * 64 + x].a();
        assert!(at(42, 32) > 150 && at(18, 32) < 10 && at(42, 8) < 10, "{} {} {}", at(42, 32), at(18, 32), at(42, 8));
    }

    #[test]
    fn the_picture_moves_with_the_beats_only() {
        // Still, spinning (which its angle does), or paused: nothing else moves it.
        for how in [LogoMotion::Still, LogoMotion::Spin] {
            assert_eq!(motion(how, 0.1, 1.0, 1.0, 1.0), Moved::STILL);
        }
        for &how in LogoMotion::ALL {
            assert_eq!(motion(how, 0.1, 1.0, 1.0, 0.0), Moved::STILL, "{how:?}");
            // Long after a beat, or before the first one, it's at rest (dancing: once its lean
            // has sprung back, which the spring does).
            for since in [3.0, f32::INFINITY] {
                let moved = motion(how, since, 1.0, 0.0, 1.0);
                assert!(moved.offset.length() < 1e-3 && moved.angle.abs() < 1e-3 && (moved.squash - 1.0).abs() < 1e-3, "{how:?} {since}");
            }
        }
        // Dancing, it leans the way it sways and hops on the beat, higher on a stronger one.
        let (left, right) = (motion(LogoMotion::Dance, 0.13, 1.0, -1.0, 1.0), motion(LogoMotion::Dance, 0.13, 1.0, 1.0, 1.0));
        assert!(left.offset.x < 0.0 && left.angle < 0.0 && right.offset.x > 0.0 && right.angle > 0.0);
        assert!(right.offset.y < motion(LogoMotion::Dance, 0.13, 0.3, 1.0, 1.0).offset.y);
        // Bouncing, it goes up on the beat, as high as it's strong, and lands squashed.
        let (big, small) = (motion(LogoMotion::Bounce, 0.17, 1.0, 0.0, 1.0), motion(LogoMotion::Bounce, 0.17, 0.3, 0.0, 1.0));
        assert!(big.offset.y < -0.2 && small.offset.y > big.offset.y);
        assert!(motion(LogoMotion::Bounce, 0.41, 1.0, 0.0, 1.0).squash < 0.9);
        // Floating, a beat lifts it and it drifts back down.
        let float = |since: f32| motion(LogoMotion::Float, since, 1.0, 1.0, 1.0).offset.y;
        assert!(float(0.12) < -0.13 && float(0.12) < float(0.5) && float(0.5) < float(1.2) && float(1.2) < 0.0);
    }

    #[test]
    fn a_beat_goes_past_its_size_and_settles() {
        let mut punch = Spring::new(0.0, PUNCH_SPRING);
        let mut most = 0.0f32;
        for _ in 0..12 {
            punch.step(1.0, 1.0 / 60.0);
            most = most.max(punch.value);
        }
        assert!(most > 1.2 && most < 1.6, "{most}");
        // Nothing moves before long once the beat is over: no more frames.
        assert!((0..90).any(|_| !punch.step(0.0, 1.0 / 60.0)));
    }
}
