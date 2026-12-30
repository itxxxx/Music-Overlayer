//! Where the overlay is: the window's size and place around the pill, the shell's place in it, and
//! the bar that makes the open card larger or smaller.
//!
//! Three kinds of lengths: physical pixels (the screen's), base points (the window's own: pixels
//! divided by the screen's scale) and points (egui's: base points divided by `App::zoom`).
//!
//! The window is large enough for the card at every size from the start, so pulling the bar never
//! resizes it; only the big view needs a larger one. The bar is followed before egui starts a
//! frame, where its zoom can still be set for that very frame: what's drawn is never a frame
//! behind the cursor, and nothing is laid out for another zoom than it's drawn with.

use std::sync::Arc;

use eframe::egui::{self, CursorIcon, Event, Id, LayerId, Order, Painter, Pos2, Rect, Sense, Shape, Ui, UiBuilder, Vec2, emath::TSTransform, pos2, vec2};
use eframe::glow::{self, HasContext};

use super::anim::{self, Spring};
use super::paint::{self, black, white};
use super::{App, CARD_W, EDGE_GAP, PILL_H, PILL_W, SAVED_H, SAVED_W, SEE_THROUGH_HOVER, View, demo, win};
use crate::model::Folded;

/// The big view at zoom 1, where the screen has room for it.
const BIG: Vec2 = vec2(940.0, 600.0);
/// The window goes this far past what's drawn: the shadow, and the growth on beats.
const AROUND: f32 = 48.0;
/// The logo's box at its usual size.
const LOGO: f32 = 64.0;
/// The bar's own room at the card's free edge, in points: the views aren't drawn there.
pub const GRAB_ROOM: f32 = 10.0;
/// How far in from the card's edge the bar runs along its rounded corner.
const BAR_AT: f32 = 7.0;

pub const ZOOM: std::ops::RangeInclusive<f32> = 0.75..=1.5;
/// Pulled past the ends, the card still gives way by up to this much.
const STRETCH: f32 = 0.04;
/// Pulled this close to the usual size, it stays at it.
const STICK: f32 = 0.02;
/// Cards up to this height have the same limit, so another view isn't another size.
const TALL: f32 = 500.0;
/// The bar follows once the cursor moved this many base points: a double click stays one.
const PULL_THRESHOLD: f32 = 3.0;
/// The glyph texture's width (pictures may be this large too), and the height it may grow to.
const GLYPHS_SIDE: usize = 4096;
const GLYPHS_MOST: usize = 1024;

/// The window's size and the pill's middle in it, in base points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    size: Vec2,
    pill: Pos2,
}

impl Frame {
    /// Room for the pill and for the card at every size, up and down.
    fn normal() -> Frame {
        let most = ZOOM.end() + STRETCH;
        // At the edge of the screen, all that the card grows by goes to the other side.
        let side = CARD_W * most - CARD_W / 2.0 + AROUND;
        let down = TALL * most - PILL_H / 2.0 + AROUND;
        Frame::of(Rect::from_center_size(Pos2::ZERO, 2.0 * vec2(side, down)))
    }

    /// Room around this (against the pill's middle).
    fn around(rect: Rect) -> Frame {
        Frame::of(rect.union(Rect::from_center_size(Pos2::ZERO, vec2(PILL_W, PILL_H))).expand(AROUND))
    }

    /// In steps of 4 base points, whole pixels at the scales Windows offers: the pill stays on its
    /// very pixel when the window gets another size.
    fn of(rect: Rect) -> Frame {
        let min = (rect.min / 4.0).floor() * 4.0;
        let max = (rect.max / 4.0).ceil() * 4.0;
        Frame { size: max - min, pill: (-min.to_vec2()).to_pos2() }
    }

    /// Whether there's room around this.
    fn holds(&self, rect: Rect) -> bool {
        let own = Rect::from_min_size((-self.pill.to_vec2()).to_pos2(), self.size);
        own.expand(0.5).contains_rect(rect.expand(AROUND))
    }
}

pub struct State {
    frame: Frame,
    /// The screen's scale the window was sized for.
    scale: f32,
    /// The window was just given another size: nothing of it shows until that has been drawn.
    veiled: bool,
    /// egui's zoom is the card's; otherwise it's the pill's, 1.
    carded: bool,
    /// The card's zoom as it's shown, on its way to the one in the settings.
    card: Spring,
    moving: bool,
    /// The card's height in the last frame, in points.
    height: f32,
    /// The card's fixed edge against the pill's middle once the bar was pulled, in base points: it
    /// stays there as long as the card is open.
    anchor: Option<f32>,
    /// The card is being pulled, or springs back from it: it may reach past its limits.
    loose: bool,
    grab: Option<Grab>,
    /// When the bar was last let go.
    let_go: f64,
    /// egui's zoom when the last mouse move was reported.
    pointer_zoom: f32,
    /// How often the glyph texture was started afresh.
    glyphs: usize,
    /// Demo only: where the mouse is said to be, and how it pulls the bar.
    pretend: Option<Pos2>,
    pull: Option<demo::Pull>,
}

impl State {
    pub fn new() -> State {
        State {
            frame: Frame::normal(),
            scale: 1.0,
            veiled: false,
            carded: false,
            card: Spring::new(1.0, anim::SHELL),
            moving: false,
            height: TALL,
            anchor: None,
            loose: false,
            grab: None,
            let_go: f64::NEG_INFINITY,
            pointer_zoom: 1.0,
            glyphs: 0,
            pretend: None,
            pull: if demo::enabled() { demo::pull() } else { None },
        }
    }
}

/// The bar, held.
struct Grab {
    /// The cursor when it was pressed, in physical pixels.
    from: f32,
    /// From the cursor to the card's free edge, in base points; None until it's pulled.
    hold: Option<f32>,
    /// Let go, but egui hasn't noticed yet.
    over: bool,
}

/// Where a box goes against the pill's middle: from its fixed edge, the way it opens, and back
/// into the area as far as needed. A `loose` one keeps that edge whatever happens.
fn place(size: Vec2, edge: f32, down: bool, area: Rect, loose: bool) -> Rect {
    let x = (-size.x / 2.0).min(area.right() - size.x).max(area.left());
    let y = if down { edge } else { edge - size.y };
    let y = if loose { y } else { y.min(area.bottom() - size.y).max(area.top()) };
    Rect::from_min_size(pos2(x, y), size)
}

/// The largest zoom the screen has room for: from the fixed edge if that has to stay, else
/// wherever the card fits.
fn most_zoom(size: Vec2, edge: Option<f32>, down: bool, area: Rect) -> f32 {
    let high = match edge {
        Some(edge) if down => area.bottom() - edge,
        Some(edge) => edge - area.top(),
        None => area.height(),
    };
    (area.width() / size.x).min(high / size.y.max(TALL)).clamp(*ZOOM.start(), *ZOOM.end())
}

/// The zoom for a card pulled to `raw` times its height: the same, but it sticks to the usual size
/// and gives way less and less past its limits.
fn pulled(raw: f32, most: f32) -> f32 {
    let within = raw.clamp(*ZOOM.start(), most);
    let past = raw - within;
    let off = within - 1.0;
    // Past the sticky part it catches up with the cursor, without a jump.
    let zoom = if off.abs() < 2.0 * STICK { 1.0 + off.signum() * (off.abs() - STICK).max(0.0) * 2.0 } else { within };
    zoom + past.signum() * STRETCH * (1.0 - 1.0 / (past.abs() * 0.55 / STRETCH + 1.0))
}

/// The `raw` that gives this zoom.
fn pull_of(zoom: f32) -> f32 {
    let off = zoom - 1.0;
    if off != 0.0 && off.abs() < 2.0 * STICK { 1.0 + off.signum() * (STICK + off.abs() / 2.0) } else { zoom }
}

/// The events of a frame come before its zoom: puts their places into the points of the `new` one.
/// winit's side reports a button where the last move was, in the points of that time (`moved_at`).
/// A mouse that didn't move since (`rest`, where egui has it) is somewhere else in points now.
fn rescale(events: &mut Vec<Event>, rest: Option<Pos2>, old: f32, new: f32, moved_at: &mut f32) {
    let mut known = false;
    for event in events.iter_mut() {
        match event {
            Event::PointerMoved(pos) => {
                *pos = *pos * (old / new);
                *moved_at = old;
                known = true;
            }
            Event::PointerButton { pos, .. } => *pos = *pos * (*moved_at / new),
            Event::PointerGone => known = true,
            _ => {}
        }
    }
    if old != new
        && !known
        && let Some(pos) = rest
    {
        events.insert(0, Event::PointerMoved(pos * (old / new)));
    }
}

/// The same text laid out `by` times as large.
fn scaled_job(job: &egui::text::LayoutJob, by: f32) -> egui::text::LayoutJob {
    let mut job = job.clone();
    job.wrap.max_width *= by;
    job.first_row_min_height *= by;
    for section in &mut job.sections {
        section.leading_space *= by;
        let format = &mut section.format;
        format.font_id.size *= by;
        format.extra_letter_spacing *= by;
        format.line_height = format.line_height.map(|height| height * by);
    }
    job
}

impl App {
    /// The pill's middle, in points.
    pub(super) fn middle(&self) -> Pos2 {
        self.place.frame.pill / self.zoom
    }

    /// The window, in base points.
    pub(super) fn window_box(&self) -> Rect {
        Rect::from_min_size(Pos2::ZERO, self.place.frame.size)
    }

    /// The pill's or the logo's box, in base points.
    pub(super) fn folded_size(&self) -> Vec2 {
        match self.settings.folded {
            Folded::Pill => vec2(PILL_W, PILL_H),
            Folded::Logo => Vec2::splat(LOGO * self.settings.logo_size),
        }
    }

    /// The pill's middle on the screen, in physical pixels.
    pub(super) fn pill_on_screen(&self, window: win::Window) -> Pos2 {
        let rect = window.rect();
        pos2(rect.left as f32, rect.top as f32) + self.place.frame.pill.to_vec2() * window.scale()
    }

    /// Moves the window so the pill's middle is there. On another screen the scale may be another,
    /// and with it the pill's place in the window: then once more.
    pub(super) fn move_pill_to(&self, window: win::Window, centre: Pos2) {
        for _ in 0..2 {
            let scale = window.scale();
            let at = centre - self.place.frame.pill.to_vec2() * scale;
            window.move_to(at.x.round() as i32, at.y.round() as i32);
            if window.scale() == scale {
                break;
            }
        }
    }

    /// The screen's work area against the pill's middle, in base points, less the gap at its edges.
    fn room(&self) -> Rect {
        let Some(window) = self.window else { return Rect::from_center_size(Pos2::ZERO, vec2(1900.0, 1000.0)) };
        let (centre, scale) = (self.pill_on_screen(window), window.scale());
        let area = win::work_area_at(centre.x as i32, centre.y as i32);
        Rect::from_min_max(((area.min - centre) / scale).to_pos2(), ((area.max - centre) / scale).to_pos2()).shrink(EDGE_GAP)
    }

    /// Keeps the pill (and the card's width) inside its screen's work area.
    fn clamp_centre(&self, centre: Pos2, scale: f32) -> Pos2 {
        let area = win::work_area_at(centre.x as i32, centre.y as i32);
        let (half_w, half_h) = match self.settings.folded {
            Folded::Pill => (CARD_W / 2.0, PILL_H / 2.0),
            // No closer to the top and bottom than the pill: the menu needs its room.
            Folded::Logo => (self.folded_size().x / 2.0, (self.folded_size().y / 2.0).max(PILL_H / 2.0)),
        };
        let (half_w, half_h) = ((half_w + EDGE_GAP) * scale, (half_h + EDGE_GAP) * scale);
        pos2(
            centre.x.clamp(area.left() + half_w, (area.right() - half_w).max(area.left() + half_w)),
            centre.y.clamp(area.top() + half_h, (area.bottom() - half_h).max(area.top() + half_h)),
        )
    }

    /// How far something this wide, in the middle of the folded logo, has to move aside to be on
    /// the screen. (The pill is never that close to the edge.)
    pub(super) fn aside(&self, width: f32) -> f32 {
        if self.settings.folded == Folded::Pill { 0.0 } else { place(vec2(width, 0.0), 0.0, true, self.room(), false).center().x.round() }
    }

    /// The pill's place is saved as the top-left of a window of SAVED_W x SAVED_H around it.
    fn saved_corner(scale: f32) -> Vec2 {
        vec2(SAVED_W, SAVED_H) / 2.0 * scale
    }

    /// Gives the new window its real size: eframe makes none larger than the screen.
    pub(super) fn size_initially(&mut self, window: win::Window) {
        self.place.scale = window.scale();
        let (rect, size) = (window.rect(), self.place.frame.size * self.place.scale);
        window.reshape(rect.left, rect.top, size.x.round() as i32, size.y.round() as i32);
    }

    pub(super) fn place_initially(&mut self, window: win::Window) {
        let scale = window.scale();
        let saved = match (self.settings.window_x, self.settings.window_y) {
            (Some(x), Some(y)) => {
                let centre = pos2(x as f32, y as f32) + Self::saved_corner(scale);
                win::on_a_monitor(centre.x as i32, centre.y as i32).then_some(centre)
            }
            _ => None,
        };
        let centre = saved.unwrap_or_else(|| {
            // Top right of the main screen (the one at 0,0).
            let area = win::work_area_at(0, 0);
            pos2(area.right() - (CARD_W / 2.0 + 24.0) * scale, area.top() + (PILL_H / 2.0 + 24.0) * scale)
        });
        let centre = self.clamp_centre(centre, scale);
        self.move_pill_to(window, centre);
        self.place.anchor = None;
        self.open_towards(Self::opens_down(centre));
    }

    /// Open the card towards the larger side of the screen.
    fn opens_down(centre: Pos2) -> bool {
        let area = win::work_area_at(centre.x as i32, centre.y as i32);
        centre.y <= area.center().y
    }

    fn open_towards(&mut self, down: bool) {
        if down != self.down {
            self.down = down;
            // The other edge is the fixed one now; the shell stays where it is.
            let height = self.shell_h.value;
            self.shell_edge.snap(self.shell_edge.value + if down { -height } else { height });
        }
    }

    /// After a drag: back inside the screen, and remembered.
    pub(super) fn settle(&mut self) {
        let Some(window) = self.window else { return };
        let scale = window.scale();
        let centre = self.clamp_centre(self.pill_on_screen(window), scale);
        self.move_pill_to(window, centre);
        self.place.anchor = None;
        let corner = centre - Self::saved_corner(scale);
        self.settings.window_x = Some(corner.x.round() as i32);
        self.settings.window_y = Some(corner.y.round() as i32);
        self.settings_changed();
    }

    // --- the card's zoom -----------------------------------------------------------------

    /// What's open, in points.
    fn layout(&self) -> Vec2 {
        if self.view == View::Big { BIG } else { vec2(CARD_W, self.place.height) }
    }

    fn zoom_limit(&self) -> f32 {
        let edge = self.place.anchor.filter(|_| self.place.loose);
        most_zoom(self.layout(), edge, self.down, self.room())
    }

    /// egui's zoom is that of what's to be shown. With a card of another size it changes while
    /// neither the pill nor the card can be seen.
    pub(super) fn zoom_settled(&self) -> bool {
        self.place.carded == self.expanded
    }

    /// The surface's shadow and light against their usual size in points: they grow along with the
    /// opening shell, whenever the zoom changes.
    pub(super) fn surface_scale(&self) -> f32 {
        self.shell_z.value / self.zoom
    }

    /// The shell's corners, in points.
    pub(super) fn shell_radius(&self) -> f32 {
        self.shell_r.value / self.zoom
    }

    /// The big view's size, in points.
    pub(super) fn big_size(&self) -> Vec2 {
        BIG.min(self.room().size() / self.zoom)
    }

    /// The mouse on the screen, in physical pixels.
    pub(super) fn pointer(&self) -> Pos2 {
        self.place.pretend.unwrap_or_else(win::cursor)
    }

    /// Demo only: the mouse isn't the real one right now.
    pub(super) fn pretending(&self) -> bool {
        self.place.pretend.is_some()
    }

    /// Before each frame: follows the bar being pulled, and gives egui the zoom for this frame.
    pub(super) fn step_zoom(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput, dt: f32) {
        raw.max_texture_side = Some(GLYPHS_SIDE + self.place.glyphs % 2);
        self.place.moving = false;
        if !self.shown {
            return;
        }
        let now = raw.time.unwrap_or(self.now);
        let old = ctx.zoom_factor();
        self.pretend_pull(raw, now, old);

        let before = self.place.card.value;
        let limit = self.zoom_limit();
        let target = self.settings.card_zoom.min(limit);
        if !self.place.carded {
            self.place.card.snap(target);
        } else if let Some(raw) = self.pull(raw) {
            self.place.card.snap(pulled(raw, limit));
            self.place.moving = true;
        } else if self.place.grab.as_ref().is_some_and(|grab| grab.over) {
            // Let go: it stays as it is until the bar hears of it, later in this frame.
            self.place.moving = true;
        } else if self.expanded && (self.place.loose || !ctx.input(|i| i.pointer.any_down())) {
            // Not while something else is held: a slider for this very size would move away from
            // under the cursor.
            self.place.moving = self.place.card.step(target, dt);
            self.place.loose &= self.place.moving || self.place.grab.is_some();
        }
        self.follow_zoom(before, self.place.card.value);

        if !self.zoom_settled() {
            let gone = |alpha: &anim::Tween| alpha.value(now) <= 0.001;
            let hidden = if self.expanded { gone(&self.pill_alpha) && gone(&self.floating_alpha) } else { gone(&self.card_alpha) };
            if hidden || (self.place.card.value - 1.0).abs() < 1e-4 {
                self.place.carded = self.expanded;
            }
            self.place.moving = true;
        }
        let zoom = if self.place.carded { self.place.card.value } else { 1.0 };
        if zoom != old {
            ctx.set_zoom_factor(zoom);
            // Every zoom has glyphs of its own, and egui keeps them until its texture is nearly
            // full: hundreds of megabytes. Another side makes it start afresh, once it's this large.
            if ctx.fonts(|fonts| fonts.font_image_resolution()[1]) > GLYPHS_MOST {
                self.place.glyphs += 1;
                raw.max_texture_side = Some(GLYPHS_SIDE + self.place.glyphs % 2);
            }
        }
        rescale(&mut raw.events, ctx.input(|i| i.pointer.latest_pos()), old, zoom, &mut self.place.pointer_zoom);
    }

    /// How far the bar is pulled now: the card's height to be, as times the one it has at zoom 1.
    fn pull(&mut self, raw: &egui::RawInput) -> Option<f32> {
        let window = self.window?;
        let released = raw.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, button: egui::PointerButton::Primary, .. }));
        let held = self.place.pretend.is_some() || win::any_button_down();
        let grab = self.place.grab.as_mut()?;
        grab.over |= released || !held;
        let hold = grab.hold.filter(|_| !grab.over)?;
        Some((self.reach(window) + hold) / self.layout().y)
    }

    /// From the card's fixed edge to the cursor, in base points.
    fn reach(&self, window: win::Window) -> f32 {
        let edge = self.place.anchor.unwrap_or(self.shell_edge.value);
        let below = (self.pointer().y - self.pill_on_screen(window).y) / window.scale() - edge;
        if self.down { below } else { -below }
    }

    /// The shell goes along with the card's zoom exactly, wherever its springs are.
    fn follow_zoom(&mut self, before: f32, after: f32) {
        if before == after || !self.expanded || !self.place.carded {
            return;
        }
        let (a, b) = (self.shell_target(before), self.shell_target(after));
        self.shell_w.value += b.width() - a.width();
        self.shell_h.value += b.height() - a.height();
        self.shell_x.value += b.center().x - a.center().x;
        self.shell_r.value += self.skin.look.card * (after - before);
        self.shell_z.value += after - before;
    }

    // --- the shell -----------------------------------------------------------------------

    /// The shell in the window, in points.
    pub(super) fn shell_rect(&self) -> Rect {
        let size = vec2(self.shell_w.value, self.shell_h.value);
        let top = if self.down { self.shell_edge.value } else { self.shell_edge.value - size.y };
        let min = self.place.frame.pill + vec2(self.shell_x.value - size.x / 2.0, top);
        Rect::from_min_size(min / self.zoom, size / self.zoom)
    }

    /// Where the shell belongs against the pill's middle, in base points, with a card this large.
    fn shell_target(&self, zoom: f32) -> Rect {
        let folded = self.folded_size();
        if !self.expanded {
            return Rect::from_center_size(Pos2::ZERO, folded);
        }
        let room = self.room();
        let size = self.layout() * zoom;
        let size = if self.view == View::Big { size.min(room.size()) } else { size };
        let edge = self.place.anchor.unwrap_or(if self.down { -folded.y / 2.0 } else { folded.y / 2.0 });
        place(size, edge, self.down, room, self.place.loose)
    }

    /// Moves the shell towards its place; true while it's on its way. `height`: what the open view
    /// takes, in points.
    pub(super) fn step_shell(&mut self, height: f32) -> bool {
        self.place.height = height + GRAB_ROOM;
        if !self.expanded {
            (self.place.anchor, self.place.loose) = (None, false);
        }
        let zoom = self.place.card.value;
        let target = self.shell_target(zoom);
        let (mut x, mut edge) = (target.center().x, if self.down { target.top() } else { target.bottom() });
        if self.press.as_ref().is_some_and(|press| press.dragging) {
            // An open card comes along as it is, and finds its place once it's let go.
            (x, edge) = (self.shell_x.value, self.shell_edge.value);
        }
        let (radius, scale) = match (self.expanded, self.settings.folded) {
            (true, _) => (self.skin.look.card * zoom, zoom),
            (false, Folded::Pill) => (self.skin.look.pill, 1.0),
            (false, Folded::Logo) => (target.height() / 2.0, 1.0),
        };
        let dt = self.dt;
        let mut moving = self.place.moving;
        for (spring, to) in [
            (&mut self.shell_w, target.width()),
            (&mut self.shell_h, target.height()),
            (&mut self.shell_x, x),
            (&mut self.shell_edge, edge),
            (&mut self.shell_r, radius),
            (&mut self.shell_z, scale),
        ] {
            moving |= spring.step(to, dt);
        }
        // The direction only changes while the card is folded away; an open card never jumps.
        if !self.expanded
            && !moving
            && let Some(window) = self.window
        {
            self.open_towards(Self::opens_down(self.pill_on_screen(window)));
        }
        moving
    }

    // --- the window ----------------------------------------------------------------------

    /// Gives the window the room this view needs: more at once, less only once everything is folded
    /// away, and neither while something is dragged.
    pub(super) fn fit_window(&mut self, ctx: &egui::Context, gl: Option<&Arc<glow::Context>>) {
        let Some(window) = self.window else { return };
        if self.grabbing() || self.press.is_some() {
            return;
        }
        let most = self.zoom_limit() + STRETCH;
        let need = self.expanded.then(|| self.shell_target(most));
        let folded = !self.expanded && (vec2(self.shell_w.value, self.shell_h.value) - self.folded_size()).abs().max_elem() < 0.5;
        if let Some(need) = need.filter(|need| !self.place.frame.holds(*need)) {
            // The small card may come next: room for it too.
            let edge = if self.down { -PILL_H / 2.0 } else { PILL_H / 2.0 };
            let card = place(vec2(CARD_W, TALL) * (ZOOM.end() + STRETCH), edge, self.down, self.room(), false);
            self.reshape(window, Frame::around(need.union(card)), ctx, gl);
        } else if folded && !self.menu.is_open() && self.place.frame != Frame::normal() {
            self.reshape(window, Frame::normal(), ctx, gl);
        } else if window.scale() != self.place.scale {
            // Moved to a screen with another scale.
            self.reshape(window, self.place.frame, ctx, gl);
        }
    }

    /// Another size, with the pill staying where it is on the screen. Between the new size and the
    /// first picture drawn for it, Windows shows the old picture in the new window, so somewhere
    /// else. That moment starts right after the screen was refreshed and is over with this frame's
    /// picture, mostly before the next refresh; and nothing of the window shows meanwhile.
    fn reshape(&mut self, window: win::Window, frame: Frame, ctx: &egui::Context, gl: Option<&Arc<glow::Context>>) {
        let centre = self.pill_on_screen(window);
        self.menu.shift(frame.pill - self.place.frame.pill);
        self.place.frame = frame;
        self.place.scale = window.scale();
        let at = centre - frame.pill.to_vec2() * self.place.scale;
        let size = frame.size * self.place.scale;
        win::wait_for_screen();
        window.veil(true);
        window.reshape(at.x.round() as i32, at.y.round() as i32, size.x.round() as i32, size.y.round() as i32);
        if let Some(gl) = gl {
            // eframe cleared the picture before this, at its old size.
            // SAFETY: plain calls on the context that's current while a frame is drawn.
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
        }
        self.place.veiled = true;
        ctx.request_repaint();
    }

    pub(super) fn veiled(&self) -> bool {
        self.place.veiled
    }

    /// Shows the window again, right after the frame that gave it another size, whatever became of
    /// that frame.
    pub(super) fn lift_veil(&mut self, gl: Option<&Arc<glow::Context>>) {
        if !std::mem::take(&mut self.place.veiled) {
            return;
        }
        if let Some(gl) = gl {
            // Until the picture is really there, not only asked for.
            // SAFETY: as in `reshape`.
            unsafe { gl.finish() };
        }
        if let Some(window) = self.window {
            window.veil(false);
        }
    }

    // --- the bar -------------------------------------------------------------------------

    pub(super) fn grabbing(&self) -> bool {
        self.place.grab.is_some()
    }

    /// How long ago the bar was let go, in seconds.
    pub(super) fn since_grab(&self) -> f64 {
        self.now - self.place.let_go
    }

    /// The bar along the card's rounded corner on the right of its free edge: pulled, it makes the
    /// card larger or smaller; a double click gives it back its usual size.
    pub(super) fn draw_grab_bar(&mut self, ui: &Ui, p: &Painter, shell: Rect, appear: f32, see_through: bool) {
        let shown = self.card_alpha.value(self.now);
        // The see-through lyrics show it only under the mouse, like their card.
        let backdrop = if see_through { (self.backdrop_alpha.value(self.now) / SEE_THROUGH_HOVER).min(1.0) } else { 1.0 };
        let alpha = shown * appear * backdrop;
        let live = self.expanded && self.zoom_settled() && shown > 0.5 && !self.menu.is_open();
        let inward = if self.down { -1.0 } else { 1.0 };
        // The corner's circle, and the bar's middle on it: halfway round the corner.
        let radius = self.shell_radius().max(BAR_AT * 2.0);
        let centre = pos2(shell.right() - radius, if self.down { shell.bottom() } else { shell.top() } + radius * inward);
        let along = radius - BAR_AT;
        let middle_angle = if self.down { std::f32::consts::FRAC_PI_4 } else { -std::f32::consts::FRAC_PI_4 };
        let middle = centre + along * vec2(middle_angle.cos(), middle_angle.sin());
        let mut hovered = false;
        let mut pressed = false;
        if live {
            let area = Rect::from_center_size(middle, Vec2::splat(30.0));
            self.no_drag.push(area);
            let response = ui.interact(area, Id::unique("grab-bar"), Sense::click_and_drag());
            hovered = response.hovered() && self.hovered;
            pressed = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
            if response.double_clicked() {
                self.keep_edge();
                self.set_card_zoom(1.0);
            }
            if hovered || pressed {
                ui.ctx().set_cursor_icon(if self.down { CursorIcon::ResizeNwSe } else { CursorIcon::ResizeNeSw });
            }
        }
        if pressed {
            self.hold_bar();
        } else {
            self.let_go();
        }
        // How far round the corner it reaches, in radians, how thick it is, and how bright.
        let (wide, high, ink) = match (pressed, hovered) {
            (true, _) => (1.15, 5.0, 0.95),
            (_, true) => (0.95, 4.5, 0.7),
            _ => (0.7, 4.0, 0.32),
        };
        let size = vec2(self.spring("grab-bar", wide, anim::PRESS), self.spring("grab-bar-high", high, anim::PRESS));
        let ink = self.spring("grab-bar-ink", ink, anim::SHELL).clamp(0.0, 1.0);
        let pulled = self.place.grab.as_ref().is_some_and(|grab| grab.hold.is_some());
        let chip = self.spring("grab-chip", if pulled { 1.0 } else { 0.0 }, anim::SHELL).clamp(0.0, 1.0) * alpha;
        if alpha <= 0.001 {
            return;
        }
        let arc: Vec<Pos2> = (0..=16)
            .map(|i| {
                let angle = middle_angle + (i as f32 / 16.0 - 0.5) * size.x;
                centre + along * vec2(angle.cos(), angle.sin())
            })
            .collect();
        let line = |width: f32, color: egui::Color32| {
            for end in [arc[0], arc[arc.len() - 1]] {
                p.circle_filled(end, width / 2.0, color);
            }
            p.add(Shape::line(arc.clone(), egui::Stroke::new(width, color)));
        };
        if see_through {
            line(size.y + 2.0, black(0.4 * alpha));
        }
        line(size.y, white(ink * alpha));
        if chip > 0.01 {
            let style = paint::Style::new(12.0, super::fonts::Weight::Bold, 16.0);
            let text = paint::line(p, &format!("{:.0}%", self.place.card.value * 100.0), style);
            // As wide for every number, so it doesn't twitch; past the edge, over nothing of the card's.
            let size = vec2(54.0, 24.0);
            let out = vec2(middle_angle.cos(), middle_angle.sin());
            let back = Rect::from_center_size(middle + out * (BAR_AT + 8.0 + size.y), size);
            p.rect_filled(back, size.y / 2.0, black(0.82 * chip));
            p.rect_stroke(back, size.y / 2.0, egui::Stroke::new(1.0, white(0.14 * chip)), egui::StrokeKind::Inside);
            paint::text(p, &text, back.center() - text.size() / 2.0, white(chip), paint::Fx::default());
        }
    }

    /// The bar is held down: from the threshold on, the card's edge goes where the cursor goes.
    fn hold_bar(&mut self) {
        let Some(window) = self.window else { return };
        let cursor = self.pointer().y;
        let grab = self.place.grab.get_or_insert(Grab { from: cursor, hold: None, over: false });
        let far = (cursor - grab.from).abs() >= PULL_THRESHOLD * window.scale();
        if far && grab.hold.is_none() && !grab.over {
            self.keep_edge();
            let hold = pull_of(self.place.card.value) * self.layout().y - self.reach(window);
            if let Some(grab) = &mut self.place.grab {
                grab.hold = Some(hold);
            }
        }
        self.moving = true;
    }

    /// The card's fixed edge stays where it is now, whatever the card's size becomes.
    fn keep_edge(&mut self) {
        let target = self.shell_target(self.place.card.value);
        self.place.anchor = Some(if self.down { target.top() } else { target.bottom() });
        self.place.loose = true;
    }

    fn let_go(&mut self) {
        let Some(grab) = self.place.grab.take() else { return };
        self.moving = true;
        if grab.hold.is_some() {
            self.place.let_go = self.now;
            self.set_card_zoom(self.place.card.value.min(self.zoom_limit()));
        }
    }

    /// How large the open card is to be; it gets there by itself.
    pub(super) fn set_card_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(*ZOOM.start(), *ZOOM.end());
        if zoom != self.settings.card_zoom {
            self.settings.card_zoom = zoom;
            self.settings_changed();
        }
        self.moving = true;
    }

    // --- the menu ------------------------------------------------------------------------

    /// A layer over everything else, in base points: the menu is as large over a card of any size.
    pub(super) fn menu_layer(&self, ui: &Ui) -> Ui {
        let layer = LayerId::new(Order::Foreground, Id::unique("menu-layer"));
        ui.ctx().set_transform_layer(layer, TSTransform::from_scaling(1.0 / self.zoom));
        let builder = UiBuilder::new().layer_id(layer).max_rect(self.window_box());
        let mut menu = Ui::new(ui.ctx().clone(), Id::unique("menu-ui"), builder);
        menu.set_clip_rect(self.window_box());
        menu
    }

    /// egui lays out that layer's text for the card's zoom and then scales it back, which blurs it:
    /// this lays it out again at the size it ends up with.
    pub(super) fn sharpen(&self, ui: &Ui) {
        let zoom = self.zoom;
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let p = ui.painter();
        let texts: Vec<_> = ui.ctx().graphics(|graphics| {
            let shapes = graphics.get(p.layer_id()).into_iter().flat_map(|list| list.all_entries()).enumerate();
            shapes.filter_map(|(i, clipped)| if let Shape::Text(text) = &clipped.shape { Some((i, text.clone())) } else { None }).collect()
        });
        for (i, mut text) in texts {
            // Only as it was laid out: one with a selection painted into it would lose that.
            if !Arc::ptr_eq(&p.layout_job((*text.galley.job).clone()), &text.galley) {
                continue;
            }
            let pos = text.pos;
            text.galley = p.layout_job(scaled_job(&text.galley.job, 1.0 / zoom));
            text.transform(TSTransform::from_scaling(zoom));
            text.pos = pos;
            ui.ctx().graphics_mut(|graphics| {
                graphics.entry(p.layer_id()).mutate_shape(egui::layers::ShapeIdx(i), |clipped| clipped.shape = Shape::Text(text));
            });
        }
    }

    // --- demo ----------------------------------------------------------------------------

    /// Demo only: the mouse taking the bar, pulling it and letting it go, as events.
    fn pretend_pull(&mut self, raw: &mut egui::RawInput, now: f64, zoom: f32) {
        let (Some(mut pull), Some(window)) = (self.place.pull, self.window) else { return };
        let Some((moved, held)) = pull.at(now) else {
            self.place.pretend = None;
            return;
        };
        let (rect, scale) = (window.rect(), window.scale());
        let corner = vec2(rect.left as f32, rect.top as f32);
        let shell = self.shell_rect();
        let bar = pos2(shell.center().x, if self.down { shell.bottom() - BAR_AT } else { shell.top() + BAR_AT });
        // Taken where the bar is when it's pressed.
        if !pull.held {
            pull.from = Some(bar * (zoom * scale) + corner);
        }
        let from = pull.from.unwrap_or_default();
        let at = (from + vec2(0.0, moved * scale)).round();
        let pos = (at - corner) / (zoom * scale);
        raw.events.retain(|e| !matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone));
        raw.events.push(Event::PointerMoved(pos));
        if held != pull.held {
            raw.events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: held, modifiers: Default::default() });
        }
        pull.held = held;
        self.place.pull = Some(pull);
        self.place.pretend = Some(at);
    }

    /// Demo only: notes where everything is on the screen in this frame, in pixels.
    pub(super) fn note_frame(&self) {
        let Some(window) = self.window.filter(|_| demo::notes()) else { return };
        let rect = window.rect();
        let shell = (self.shell_rect() * (self.zoom * window.scale())).translate(vec2(rect.left as f32, rect.top as f32));
        demo::note(&format!(
            "{:.4} zoom {:.4} card {:.4} x {:.2} {:.2} y {:.2} {:.2} pointer {:.1} held {} window {} {} {} {} veiled {} open {} alphas {:.2} {:.2}",
            self.now,
            self.zoom,
            self.place.card.value,
            shell.left(),
            shell.right(),
            shell.top(),
            shell.bottom(),
            self.pointer().y,
            self.grabbing(),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            self.place.veiled,
            self.expanded,
            self.pill_alpha.value(self.now),
            self.card_alpha.value(self.now),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that are all over the place, but the same in every run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, least: f32, most: f32) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            least + (most - least) * ((self.0 >> 40) as f32 / (1u64 << 24) as f32)
        }
    }

    const FROM_PILL: f32 = -PILL_H / 2.0;

    #[test]
    fn boxes_open_from_the_pill_and_stay_on_the_screen() {
        // The pill at the top right of a screen: the big view moves left, its top stays.
        let room = Rect::from_min_max(pos2(-1700.0, -44.0), pos2(168.0, 980.0));
        let big = place(BIG, FROM_PILL, true, room, false);
        assert_eq!((big.right(), big.top()), (168.0, -28.0));
        // In the middle of a small screen, a large card moves up as far as it must.
        let room = Rect::from_min_max(pos2(-600.0, -300.0), pos2(600.0, 300.0));
        let card = place(vec2(480.0, 590.0), FROM_PILL, true, room, false);
        assert_eq!((card.center().x, card.bottom()), (0.0, 300.0));
        // Opening up: from the pill's bottom edge.
        assert_eq!(place(vec2(320.0, 200.0), -FROM_PILL, false, room, false).bottom(), 28.0);
    }

    #[test]
    fn the_window_has_room_for_the_card_at_every_size_and_place() {
        let normal = Frame::normal();
        assert_eq!(normal.pill.to_vec2() * 2.0, normal.size);
        let mut dice = Dice(1);
        for _ in 0..2000 {
            // A screen around the pill, which `clamp_centre` keeps this far from its edges.
            let (side, end) = (CARD_W / 2.0, PILL_H / 2.0);
            let room = Rect::from_min_max(
                pos2(-dice.roll(side, 2000.0), -dice.roll(end, 1200.0)),
                pos2(dice.roll(side, 2000.0), dice.roll(end, 1200.0)),
            );
            let down = room.center().y >= 0.0;
            let size = vec2(CARD_W, dice.roll(300.0, TALL));
            let edge = if down { FROM_PILL } else { -FROM_PILL };
            let zoom = dice.roll(*ZOOM.start(), most_zoom(size, None, down, room) + STRETCH);
            if room.height() < 560.0 || room.width() < 500.0 {
                continue;
            }
            let card = place(size * zoom, edge, down, room, false);
            assert!(room.expand(0.01).contains_rect(card) || zoom > most_zoom(size, None, down, room), "{card:?} in {room:?}");
            assert!(normal.holds(card), "{card:?}");
            // The big view's window: whole pixels at every scale, and it holds both.
            let big = place((BIG * zoom).min(room.size()), edge, down, room, false);
            let frame = Frame::around(big.union(card));
            assert!(frame.holds(big) && frame.holds(card));
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5] {
                assert_eq!((frame.pill * scale).round(), frame.pill * scale);
            }
        }
    }

    #[test]
    fn the_zoom_follows_without_jumps_and_sticks_to_the_usual_size() {
        assert_eq!((pulled(1.0, 1.5), pulled(1.0 + STICK, 1.5), pulled(1.0 - STICK, 1.5)), (1.0, 1.0, 1.0));
        assert_eq!((pulled(1.25, 1.5), pulled(0.8, 1.5)), (1.25, 0.8));
        for most in [0.75, 1.01, 1.2, 1.5] {
            let mut last = pulled(0.0, most);
            assert!(last >= ZOOM.start() - STRETCH);
            for step in 1..=3000 {
                let zoom = pulled(step as f32 / 1000.0, most);
                assert!(zoom >= last - 1e-6 && zoom - last < 0.0021, "from {last} to {zoom}");
                last = zoom;
            }
            assert!(last <= most + STRETCH);
        }
        for step in 750..=1500 {
            let zoom = step as f32 / 1000.0;
            assert!((pulled(pull_of(zoom), 1.5) - zoom).abs() < 1e-4, "{zoom}");
        }
    }

    #[test]
    fn a_pulled_card_keeps_one_edge_and_the_cursor_has_the_other() {
        let mut dice = Dice(7);
        for _ in 0..500 {
            let down = dice.roll(0.0, 1.0) < 0.5;
            let room = Rect::from_min_max(pos2(-dice.roll(168.0, 1500.0), -dice.roll(100.0, 900.0)), pos2(dice.roll(168.0, 1500.0), dice.roll(100.0, 900.0)));
            let size = vec2(CARD_W, dice.roll(380.0, TALL));
            let start = dice.roll(*ZOOM.start(), most_zoom(size, None, down, room));
            let opened = place(size * start, if down { FROM_PILL } else { -FROM_PILL }, down, room, false);
            let edge = if down { opened.top() } else { opened.bottom() };
            let way = if down { 1.0 } else { -1.0 };
            let most = most_zoom(size, Some(edge), down, room);
            // Taken somewhere on the bar.
            let mut cursor = edge + way * (size.y * start - dice.roll(0.0, 14.0));
            let hold = pull_of(start) * size.y - (cursor - edge) * way;
            for _ in 0..60 {
                let raw = ((cursor - edge) * way + hold) / size.y;
                let zoom = pulled(raw, most);
                let card = place(size * zoom, edge, down, room, true);
                let (fixed, free) = if down { (card.top(), card.bottom()) } else { (card.bottom(), card.top()) };
                assert!((fixed - edge).abs() < 1e-3);
                if raw > *ZOOM.start() && raw < most && (raw - 1.0).abs() > 2.0 * STICK {
                    assert!((free - cursor - hold * way).abs() < 0.01, "the edge is at {free}, the cursor at {cursor}");
                }
                // On the screen sideways, and no further past its end than it gives way.
                assert!(card.left() >= room.left() - 0.01 && (card.right() <= room.right() + 0.01 || card.width() > room.width()));
                let past = if down { card.bottom() - room.bottom() } else { room.top() - card.top() };
                assert!(past <= STRETCH * size.y + 0.1 || most == *ZOOM.start(), "{past}");
                cursor += dice.roll(-60.0, 60.0);
            }
        }
    }

    #[test]
    fn a_resting_mouse_stays_where_it_is_when_the_zoom_changes() {
        let button = |pos| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() };
        let mut moved_at = 1.0;
        // Nothing moved while the card opened at 1.5: said once.
        let mut events = vec![];
        rescale(&mut events, Some(pos2(300.0, 150.0)), 1.0, 1.5, &mut moved_at);
        assert_eq!(events, [Event::PointerMoved(pos2(200.0, 100.0))]);
        // A click there, reported in the points of the last move.
        let mut events = vec![button(pos2(300.0, 150.0))];
        rescale(&mut events, Some(pos2(200.0, 100.0)), 1.5, 1.5, &mut moved_at);
        assert_eq!(events, [button(pos2(200.0, 100.0))]);
        // After a move it's right by itself.
        let mut events = vec![Event::PointerMoved(pos2(200.0, 100.0)), button(pos2(200.0, 100.0))];
        rescale(&mut events, None, 1.5, 1.5, &mut moved_at);
        assert_eq!(events, [Event::PointerMoved(pos2(200.0, 100.0)), button(pos2(200.0, 100.0))]);
    }

    #[test]
    fn a_zoom_set_before_a_frame_is_that_frames_zoom() {
        let ctx = egui::Context::default();
        for (i, zoom) in [1.0, 1.3, 0.8].into_iter().enumerate() {
            ctx.set_zoom_factor(zoom);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                max_texture_side: Some(GLYPHS_SIDE + i % 2),
                ..Default::default()
            };
            let mut seen = 0.0;
            let mut output = ctx.run_ui(input, |ui| {
                let font = egui::FontId::proportional(14.0);
                let _ = ui.painter().layout_no_wrap(format!("Laid out at {zoom}"), font, egui::Color32::WHITE);
                seen = ui.ctx().pixels_per_point();
            });
            output.textures_delta.clear();
            assert_eq!(seen, zoom);
            // The glyphs of the other sizes are gone: the texture doesn't grow with each one.
            let [width, height] = ctx.fonts(|fonts| fonts.font_image_resolution());
            assert!(width == GLYPHS_SIDE + i % 2 && height <= 64, "{width} x {height}");
        }
    }
}
