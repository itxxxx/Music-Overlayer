//! The overlay's right-click menu, with what the app uses at the top. It's drawn in the overlay's
//! own window like everything else: a Windows menu runs its own loop until it closes, and the
//! overlay would stand still meanwhile. Switches and steppers leave it open; the rest closes it.

use eframe::egui::text::CCursorRange;
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Align, Color32, Id, Key, Pos2, Rect, Sense, Shadow, Shape, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};

use crate::background::{self, Status};
use crate::model::{EqTarget, LyricsSize, TrayAction};
use crate::usage::{self, Meter, Usage};

use super::anim::{self, Tween};
use super::fonts::{Weight, font};
use super::paint::{self, Fx, Icon, Style, white};
use super::{App, WIN_H, WIN_W, pick, win};

const WIDTH: f32 = 272.0;
const PAD: f32 = 8.0;
const RADIUS: f32 = 16.0;
const HEADER_H: f32 = 30.0;
const USAGE_H: f32 = 58.0;
const ROW_H: f32 = 26.0;
const GAP: f32 = 9.0;
const FOOTER_H: f32 = 30.0;
const ROWS: f32 = 11.0;
const GAPS: f32 = 5.0;
const HEIGHT: f32 = PAD * 2.0 + HEADER_H + USAGE_H + ROWS * ROW_H + GAPS * GAP + FOOTER_H;
/// The menu stays this far inside the window and the screen.
const MARGIN: f32 = 4.0;
// With the pill at the very edge of the screen, 478 points of the window are still on it.
const _: () = assert!(HEIGHT <= 478.0 - 2.0 * MARGIN);
/// The background page's preview, and its field and buttons.
const PREVIEW_H: f32 = 172.0;
const FIELD_H: f32 = 30.0;
const NOTE_H: f32 = 34.0;

const LABEL: Style = Style::new(12.5, Weight::Medium, 16.0);
const NOTE: Style = Style::new(11.0, Weight::Medium, 15.0);
const VALUE: Style = Style::new(11.5, Weight::Semibold, 14.0);

const OPACITIES: [f32; 4] = [0.5, 0.6, 0.75, 0.9];
const DIMS: [f32; 5] = [0.0, 0.2, 0.4, 0.6, 0.8];
const FADE_DELAYS_MS: [u32; 3] = [3000, 4000, 5000];

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Main,
    Players,
    Background,
}

/// The background's link or path while it's being typed.
struct Typing {
    text: String,
    focused: bool,
}

pub struct State {
    open: bool,
    page: Page,
    /// The page's content fading in.
    page_alpha: Tween,
    typing: Option<Typing>,
    rect: Rect,
    alpha: Tween,
    pub meter: Meter,
}

impl Default for State {
    fn default() -> State {
        State { open: false, page: Page::Main, page_alpha: Tween::new(1.0), typing: None, rect: Rect::NOTHING, alpha: Tween::new(0.0), meter: Meter::default() }
    }
}

impl State {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the background's page is open (its preview moves even when the music doesn't play).
    pub fn shows_background(&self) -> bool {
        self.open && self.page == Page::Background
    }

    /// For the demo's pictures.
    pub fn show_page(&mut self, name: &str) {
        self.page = match name {
            "-players" => Page::Players,
            "-background" => Page::Background,
            _ => Page::Main,
        };
    }

    /// Its place while it's open.
    pub fn rect(&self) -> Option<Rect> {
        self.open.then_some(self.rect)
    }

    /// Gone at once, without fading (the overlay is being hidden).
    pub fn vanish(&mut self) {
        self.open = false;
        self.alpha.snap(0.0);
    }
}

/// Where the menu goes for a right click at `at`: below it, else above it, else wherever it fits
/// in `area` (the part of the window that's on the screen).
fn place(at: Pos2, area: Rect) -> Rect {
    let left = at.x.min(area.right() - WIDTH).max(area.left());
    let top = if at.y + HEIGHT <= area.bottom() {
        at.y.max(area.top())
    } else if at.y - HEIGHT >= area.top() {
        at.y.min(area.bottom()) - HEIGHT
    } else {
        (area.bottom() - HEIGHT).max(area.top())
    };
    Rect::from_min_size(pos2(left, top), vec2(WIDTH, HEIGHT))
}

/// The choice `by` steps away from the one nearest to the value; None past the ends.
fn step<T: Copy>(choices: &[T], distance: impl Fn(T) -> f32, by: i32) -> Option<T> {
    let near = (0..choices.len()).min_by(|&a, &b| distance(choices[a]).total_cmp(&distance(choices[b])))?;
    choices.get(usize::try_from(near as i32 + by).ok()?).copied()
}

/// Covers the pill and the card while the menu is open, so a click beside it only closes it.
fn cover(ui: &Ui) {
    ui.interact(Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H)), Id::unique("menu-outside"), Sense::click_and_drag());
}

impl App {
    pub(super) fn open_menu(&mut self, at: Pos2, ppp: f32) {
        let mut area = Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H));
        if let Some(window) = self.window {
            let rect = window.rect();
            let origin = vec2(rect.left as f32, rect.top as f32);
            let clicked = at.to_vec2() * ppp + origin;
            let screen = win::work_area_at(clicked.x as i32, clicked.y as i32);
            let local = |p: Pos2| ((p - origin).to_vec2() / ppp).to_pos2();
            area = area.intersect(Rect::from_min_max(local(screen.min), local(screen.max)));
        }
        self.menu.rect = place(at, area.shrink(MARGIN));
        self.menu.open = true;
        self.menu.page = Page::Main;
        self.menu.page_alpha.snap(1.0);
        self.menu.alpha.snap(0.0);
        self.menu.alpha.set(1.0, self.now, 0.12, 0.0, anim::ease_out);
        self.moving = true;
        // The pill stays as it is under the menu.
        self.due.expand = None;
        self.due.collapse = None;
        self.due.idle = None;
        // Clicks from before the menu don't count as clicks outside it.
        win::clicked_lately();
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).dismissed = None;
    }

    pub(super) fn close_menu(&mut self) {
        self.finish_typing(true);
        if self.menu.open {
            self.menu.open = false;
            self.menu.alpha.set(0.0, self.now, 0.1, 0.0, anim::linear);
            // The cursor may be off the pill by now: the next frame notices, and its timers run.
            self.moving = true;
        }
    }

    /// Closes the menu after a click anywhere else or Escape (the cursor watcher sees those).
    pub(super) fn check_menu(&mut self) {
        let dismissed = std::mem::take(&mut self.hits.lock().unwrap_or_else(|e| e.into_inner()).dismissed);
        if let Some(how) = dismissed
            && self.pinned.is_none()
        {
            // Escape leaves the background as it was; a click beside the menu keeps what was typed.
            self.finish_typing(how == win::Dismissed::Click);
            self.close_menu();
        }
    }

    fn open_page(&mut self, page: Page) {
        self.finish_typing(true);
        self.menu.page = page;
        self.menu.page_alpha.snap(0.0);
        self.menu.page_alpha.set(1.0, self.now, 0.14, 0.0, anim::ease_out);
        self.moving = true;
    }

    /// Ends typing the background's link; `keep` uses it.
    pub(super) fn finish_typing(&mut self, keep: bool) {
        let Some(typing) = self.menu.typing.take() else { return };
        if let Some(window) = self.window {
            window.set_typing(false);
        }
        if keep && background::tidy(&typing.text) != self.settings.background {
            self.set_background(&typing.text);
        }
    }

    /// Draws the menu over everything else. Returns its place while it's open.
    pub(super) fn draw_menu(&mut self, ui: &Ui, painter: &egui::Painter) -> Option<Rect> {
        let alpha = self.menu.alpha.value(self.now);
        self.tween_moving(&[self.menu.alpha]);
        if !self.menu.open && alpha <= 0.001 {
            return None;
        }
        self.menu.meter.tick();
        self.wake_in(usage::EVERY.as_secs_f64());

        let rect = self.menu.rect;
        let live = self.menu.open;
        if live {
            cover(ui);
        }
        // Slides the last few points into place.
        let shown = rect.translate(vec2(0.0, if live { (alpha - 1.0) * 6.0 } else { 0.0 }));
        let mut p = painter.clone();
        p.set_opacity(alpha);
        let shadow = Shadow { offset: [0, 10], blur: 28, spread: 0, color: paint::black(0.45) };
        p.add(shadow.as_shape(shown.shrink(4.0), RADIUS));
        p.rect_filled(shown, RADIUS, self.palette.base);
        p.rect_filled(shown, RADIUS, white(0.035));
        p.rect_stroke(shown, RADIUS, Stroke::new(1.0, white(0.12)), StrokeKind::Inside);

        self.tween_moving(&[self.menu.page_alpha]);
        p.multiply_opacity(self.menu.page_alpha.value(self.now));
        let mut m = Menu { ui, p, live, left: shown.left() + PAD, right: shown.right() - PAD, y: shown.top() + PAD };
        match self.menu.page {
            Page::Main => {
                self.main_page(&mut m);
                debug_assert!((m.y + PAD - shown.bottom()).abs() < 0.5, "the menu ends at {}, not {}", m.y + PAD, shown.bottom());
            }
            Page::Players => self.players_page(&mut m),
            Page::Background => self.background_page(&mut m, shown.bottom() - PAD),
        }
        live.then_some(rect)
    }

    fn pick(&mut self, m: &Menu, action: TrayAction) {
        self.apply_action(action, m.ui.ctx());
        self.moving = true;
    }

    fn main_page(&mut self, m: &mut Menu) {
        m.header();
        m.usage(&self.menu.meter, self.palette.tint);
        m.y += GAP;

        let mut action = None;
        let mut page = None;
        let mut done = false;
        if self.menu_switch(m, "Equalizer", self.settings.eq.enabled) {
            action = Some(TrayAction::ToggleEq);
        }
        if let Some(target) = self.menu_targets(m) {
            action = Some(TrayAction::SetEqTarget(target));
        }
        if m.command("Open equalizer", Icon::ChevronRight) {
            (action, done) = (Some(TrayAction::OpenEq), true);
        }
        m.separator();
        if self.menu_switch(m, "Lyrics", self.settings.lyrics) {
            action = Some(TrayAction::ToggleLyrics);
        }
        let size = self.settings.lyrics_size;
        let sizes = |by| step(&LyricsSize::ALL, |s| (s.scale() - size.scale()).abs(), by);
        if let Some(size) = m.stepper("Lyrics size", size.label(), sizes(-1), sizes(1)) {
            action = Some(TrayAction::SetLyricsSize(size));
        }
        if self.menu_switch(m, "See-through lyrics", self.settings.lyrics_see_through) {
            action = Some(TrayAction::ToggleSeeThrough);
        }
        m.separator();
        if self.menu_switch(m, "Visualizer", self.settings.visualizer) {
            action = Some(TrayAction::ToggleVisualizer);
        }
        if self.menu_switch(m, "Beat reaction", self.settings.beat_reaction) {
            action = Some(TrayAction::ToggleBeatReaction);
        }
        if m.command("Background and fading", Icon::ChevronRight) {
            page = Some(Page::Background);
        }
        m.separator();
        if m.command("Players", Icon::ChevronRight) {
            page = Some(Page::Players);
        }
        if m.command("Reset position", Icon::RotateCcw) {
            (action, done) = (Some(TrayAction::ResetPosition), true);
        }
        m.y += GAP;
        if let Some(picked) = m.footer() {
            (action, done) = (Some(picked), true);
        }

        if done {
            self.close_menu();
        }
        if let Some(page) = page {
            self.open_page(page);
        }
        if let Some(action) = action {
            self.pick(m, action);
        }
    }

    /// Which players the overlay shows.
    fn players_page(&mut self, m: &mut Menu) {
        if m.back("Players") {
            self.open_page(Page::Main);
        }
        let mut action = None;
        let seen = self.snapshot.seen.clone();
        if seen.is_empty() {
            m.note("Players show up here once they play something.", white(0.5));
        }
        for player in &seen {
            let on = self.settings.players.allows(&player.id, player.kind);
            if self.menu_switch_with(m, &player.id, &player.name, player.note().unwrap_or_default(), on) {
                action = Some(TrayAction::TogglePlayer(player.id.clone()));
            }
        }
        m.separator();
        if self.menu_switch(m, "Show browser tabs", self.settings.players.browsers) {
            action = Some(TrayAction::ToggleBrowsers);
        }
        m.note("SoundCloud, YouTube Music and other sites play in browser tabs.", white(0.45));
        if let Some(action) = action {
            self.pick(m, action);
        }
    }

    /// The picture behind the overlay, and how it fades while it isn't used.
    fn background_page(&mut self, m: &mut Menu, bottom: f32) {
        if m.back("Background and fading") {
            self.open_page(Page::Main);
        }
        let preview = m.take(PREVIEW_H);
        m.p.rect_filled(preview, 10.0, white(0.06));
        let status = self.background.status();
        let picture = self.picture_alpha.value(self.now);
        if picture < 1.0 {
            let text = if status == Status::Loading { "Loading…" } else { "The song's artwork, blurred" };
            m.centred(text, NOTE, preview, white(0.5 * (1.0 - picture)));
        }
        self.draw_picture(&m.p, preview, 10.0, picture);
        m.y += GAP;

        self.source_field(m);
        match &status {
            Status::Failed(error) => m.note(error, Color32::from_rgb(255, 150, 140)),
            _ => m.note("GIF, PNG, JPEG or WebP, from the web or this PC. GIFs stand still while the music is paused.", white(0.45)),
        }
        let set = !self.settings.background.is_empty();
        match m.buttons(&[("Paste", true), ("Choose file…", true), ("Remove", set)]) {
            Some(0) => {
                self.finish_typing(false);
                if let Some(text) = pick::clipboard().filter(|text| !background::tidy(text).is_empty()) {
                    self.set_background(&text);
                }
            }
            Some(1) => {
                self.finish_typing(false);
                if self.picking.is_none() {
                    let ctx = m.ui.ctx().clone();
                    self.picking = Some(pick::picture(move || ctx.request_repaint()));
                }
                self.close_menu();
            }
            Some(_) => {
                self.finish_typing(false);
                self.set_background("");
            }
            None => {}
        }
        m.y += GAP;
        let dim = self.settings.background_dim;
        let dims = |by| step(&DIMS, |d| (d - dim).abs(), by);
        if let Some(dim) = m.stepper("Darken picture", &format!("{:.0}%", dim * 100.0), dims(-1), dims(1)) {
            self.settings.background_dim = dim;
            self.settings_changed();
        }
        m.separator();
        let opacity = self.settings.idle_opacity;
        let opacities = |by| step(&OPACITIES, |o| (o - opacity).abs(), by);
        if let Some(opacity) = m.stepper("Faded opacity", &format!("{:.0}%", opacity * 100.0), opacities(-1), opacities(1)) {
            self.settings.idle_opacity = opacity;
            self.settings_changed();
        }
        let delay = self.settings.idle_delay_ms;
        let delays = |by| step(&FADE_DELAYS_MS, |d| d.abs_diff(delay) as f32, by);
        if let Some(delay) = m.stepper("Fade after", &format!("{} s", delay as f32 / 1000.0), delays(-1), delays(1)) {
            self.settings.idle_delay_ms = delay;
            self.settings_changed();
        }
        debug_assert!(m.y <= bottom, "the background page ends at {}, past {bottom}", m.y);
    }

    /// The background's link or path: shown, and typed after a click. Enter or a click elsewhere
    /// uses it, Escape leaves things as they were.
    fn source_field(&mut self, m: &mut Menu) {
        let rect = m.take(FIELD_H);
        let inside = rect.shrink2(vec2(10.0, 7.0));
        let Some(typing) = self.menu.typing.as_mut() else {
            let (hovered, clicked) = m.press("background-source", rect);
            m.p.rect_filled(rect, 8.0, white(if hovered { 0.12 } else { 0.08 }));
            let source = &self.settings.background;
            let (text, ink) = if source.is_empty() { ("Click to type a link or a file's path", 0.45) } else { (source.as_str(), 0.85) };
            let galley = paint::truncated(&m.p, text, LABEL, inside.width(), Align::LEFT);
            paint::text(&m.p, &galley, pos2(inside.left(), rect.center().y - galley.size().y / 2.0), white(ink), Fx::default());
            if clicked {
                self.menu.typing = Some(Typing { text: source.clone(), focused: false });
                if let Some(window) = self.window {
                    window.set_typing(true);
                }
                self.moving = true;
            }
            return;
        };
        m.p.rect_filled(rect, 8.0, white(0.14));
        m.p.rect_stroke(rect, 8.0, Stroke::new(1.0, white(0.4)), StrokeKind::Inside);
        let id = Id::unique("background-source-edit");
        let ctx = m.ui.ctx().clone();
        let builder = UiBuilder::new().max_rect(inside).layer_id(m.ui.layer_id());
        let mut child = Ui::new(ctx.clone(), Id::unique("background-source-row"), builder);
        child.set_clip_rect(inside.expand2(vec2(1.0, 4.0)));
        let edit = egui::TextEdit::singleline(&mut typing.text)
            .id(id)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .font(font(12.5, Weight::Medium))
            .text_color(white(1.0))
            .hint_text("https://… or C:\\…")
            .char_limit(background::SOURCE_MAX)
            .desired_width(inside.width());
        let response = child.add(edit);
        if !typing.focused {
            typing.focused = true;
            response.request_focus();
            let mut state = TextEditState::load(&ctx, id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::select_all_str(&typing.text)));
            state.store(&ctx, id);
            self.moving = true;
            return;
        }
        let (escape, enter) = ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
        if escape {
            self.finish_typing(false);
        } else if enter || response.lost_focus() {
            self.finish_typing(true);
        } else {
            // The text cursor blinks.
            self.wake_in(0.5);
        }
    }

    /// A row with a switch on the right. True when it was clicked.
    fn menu_switch(&mut self, m: &mut Menu, label: &str, on: bool) -> bool {
        self.menu_switch_with(m, label, label, "", on)
    }

    /// The same, with its own id and something to say after the label.
    fn menu_switch_with(&mut self, m: &mut Menu, id: &str, label: &str, after: &str, on: bool) -> bool {
        let (row, clicked) = m.row(id, label);
        if !after.is_empty() {
            let x = row.left() + 8.0 + paint::line(&m.p, label, LABEL).size().x + 7.0;
            m.text(after, NOTE, x, row.center().y + 0.5, white(0.42));
        }
        let t = self.spring(&format!("menu-switch-{id}"), if on { 1.0 } else { 0.0 }, anim::SHELL).clamp(0.0, 1.0);
        let track = Rect::from_center_size(pos2(row.right() - 8.0 - 14.0, row.center().y), vec2(28.0, 16.0));
        m.p.rect_filled(track, 8.0, white(0.16).lerp_to_gamma(self.palette.tint, t));
        let knob = pos2(track.left() + 8.0 + 12.0 * t, track.center().y);
        m.p.circle_filled(knob, 6.0, white(0.92).lerp_to_gamma(self.palette.tint_ink, t));
        clicked
    }

    /// Music only, or everything on the device.
    fn menu_targets(&mut self, m: &mut Menu) -> Option<EqTarget> {
        let row = m.plain_row("Applies to");
        let current = self.settings.eq.target;
        let right = row.right() - 8.0;
        let bar = Rect::from_min_max(pos2(right - 144.0, row.top() + 3.0), pos2(right, row.bottom() - 3.0));
        m.p.rect_filled(bar, 7.0, white(0.07));
        let t = self.spring("menu-target", if current == EqTarget::Device { 1.0 } else { 0.0 }, anim::SHELL).clamp(0.0, 1.0);
        let half = vec2(bar.width() / 2.0, bar.height());
        m.p.rect_filled(Rect::from_min_size(bar.min + vec2(half.x * t, 0.0), half).shrink(1.5), 5.5, white(0.17));
        let mut picked = None;
        for (index, (target, label)) in [(EqTarget::Music, "Music only"), (EqTarget::Device, "Everything")].into_iter().enumerate() {
            let part = Rect::from_min_size(bar.min + vec2(half.x * index as f32, 0.0), half);
            let (hovered, clicked) = m.press(label, part);
            let ink = if target == current {
                0.95
            } else if hovered {
                0.8
            } else {
                0.5
            };
            m.centred(label, VALUE, part, white(ink));
            if clicked && target != current {
                picked = Some(target);
            }
        }
        picked
    }
}

/// The menu being drawn, from the top down.
struct Menu<'a> {
    ui: &'a Ui,
    p: egui::Painter,
    /// Open, not fading away: takes clicks.
    live: bool,
    left: f32,
    right: f32,
    /// Where the next part starts.
    y: f32,
}

impl Menu<'_> {
    fn take(&mut self, height: f32) -> Rect {
        let rect = Rect::from_min_max(pos2(self.left, self.y), pos2(self.right, self.y + height));
        self.y += height;
        rect
    }

    /// Whether something is hovered, and clicked.
    fn press(&self, id: &str, rect: Rect) -> (bool, bool) {
        if !self.live {
            return (false, false);
        }
        let response = self.ui.interact(rect, Id::unique("menu").with(id), Sense::click());
        (response.hovered(), response.clicked())
    }

    fn text(&self, text: &str, style: Style, x: f32, y: f32, color: Color32) {
        let galley = paint::line(&self.p, text, style);
        paint::text(&self.p, &galley, pos2(x, y - galley.size().y / 2.0), color, Fx::default());
    }

    fn text_right(&self, text: &str, style: Style, x: f32, y: f32, color: Color32) {
        let width = paint::line(&self.p, text, style).size().x;
        self.text(text, style, x - width, y, color);
    }

    fn centred(&self, text: &str, style: Style, rect: Rect, color: Color32) {
        let width = paint::line(&self.p, text, style).size().x;
        self.text(text, style, rect.center().x - width / 2.0, rect.center().y, color);
    }

    fn header(&mut self) {
        let rect = self.take(HEADER_H);
        let y = rect.center().y - 2.0;
        self.text(super::APP_NAME, Style::new(13.0, Weight::Bold, 16.0), rect.left() + 8.0, y, white(0.95));
        let version = format!("Rust {}", env!("CARGO_PKG_VERSION"));
        self.text_right(&version, Style::new(11.0, Weight::Medium, 14.0), rect.right() - 8.0, y, white(0.4));
    }

    /// A page's title, with the way back. True when that was clicked.
    fn back(&mut self, title: &str) -> bool {
        let rect = self.take(HEADER_H);
        let (hovered, clicked) = self.press("back", rect);
        if hovered {
            self.p.rect_filled(rect, 8.0, white(0.08));
        }
        paint::icon(&self.p, Icon::ChevronLeft, pos2(rect.left() + 15.0, rect.center().y), 15.0, white(0.8), 2.4);
        self.text(title, Style::new(13.0, Weight::Bold, 16.0), rect.left() + 29.0, rect.center().y, white(0.95));
        self.y += 6.0;
        clicked
    }

    /// Small print, up to two lines.
    fn note(&mut self, text: &str, color: Color32) {
        let rect = self.take(NOTE_H + 6.0);
        let galley = paint::wrapped(&self.p, text, NOTE, rect.width() - 16.0, 2, Align::LEFT);
        paint::text(&self.p, &galley, pos2(rect.left() + 8.0, rect.top() + 4.0), color, Fx::default());
    }

    /// CPU and memory, each with its last readings.
    fn usage(&mut self, meter: &Meter, tint: Color32) {
        let rect = self.take(USAGE_H);
        let latest = meter.latest();
        let width = (rect.width() - 6.0) / 2.0;
        // The last number is the least the graph's top stands for: next to nothing shouldn't
        // look like a lot.
        let tiles: [(&str, String, fn(Usage) -> f32, f32); 2] = [
            ("CPU", latest.map_or("…".into(), Usage::cpu_text), |u| u.cpu, 2.0),
            ("Memory", latest.map_or("…".into(), Usage::memory_text), |u| u.memory_mb, 100.0),
        ];
        for (index, (label, value, read, least)) in tiles.into_iter().enumerate() {
            let tile = Rect::from_min_size(rect.min + vec2((width + 6.0) * index as f32, 0.0), vec2(width, rect.height()));
            self.p.rect_filled(tile, 10.0, white(0.06));
            let readings: Vec<f32> = meter.history.iter().map(|&u| read(u)).collect();
            self.graph(tile, &readings, least, tint);
            self.text(label, Style::new(10.5, Weight::Semibold, 13.0), tile.left() + 10.0, tile.top() + 13.0, white(0.5));
            self.text(&value, Style::new(16.0, Weight::Bold, 20.0), tile.left() + 10.0, tile.top() + 30.0, white(0.96));
        }
    }

    /// The newest reading on the right; the top is the highest one, with some room.
    fn graph(&self, tile: Rect, readings: &[f32], least: f32, tint: Color32) {
        if readings.len() < 2 {
            return;
        }
        let top = readings.iter().copied().fold(least, f32::max) * 1.25;
        let area = Rect::from_min_max(pos2(tile.left() + 8.0, tile.bottom() - 20.0), pos2(tile.right() - 8.0, tile.bottom() - 4.0));
        let dx = area.width() / (usage::KEPT - 1) as f32;
        let first = area.right() - dx * (readings.len() - 1) as f32;
        let line: Vec<Pos2> =
            readings.iter().enumerate().map(|(i, v)| pos2(first + dx * i as f32, area.bottom() - v / top * area.height())).collect();
        for pair in line.windows(2) {
            let under = vec![pair[0], pair[1], pos2(pair[1].x, area.bottom()), pos2(pair[0].x, area.bottom())];
            self.p.add(Shape::convex_polygon(under, paint::with_alpha(tint, 0.12), Stroke::NONE));
        }
        self.p.add(Shape::line(line, Stroke::new(1.3, paint::with_alpha(tint, 0.75))));
    }

    fn separator(&mut self) {
        let rect = self.take(GAP);
        self.p.hline(rect.left() + 8.0..=rect.right() - 8.0, rect.center().y, Stroke::new(1.0, white(0.09)));
    }

    fn plain_row(&mut self, label: &str) -> Rect {
        let row = self.take(ROW_H);
        self.text(label, LABEL, row.left() + 8.0, row.center().y, white(0.88));
        row
    }

    /// A row that's clicked as a whole.
    fn row(&mut self, id: &str, label: &str) -> (Rect, bool) {
        let at = Rect::from_min_max(pos2(self.left, self.y), pos2(self.right, self.y + ROW_H));
        let (hovered, clicked) = self.press(id, at);
        if hovered {
            self.p.rect_filled(at, 8.0, white(0.08));
        }
        (self.plain_row(label), clicked)
    }

    fn command(&mut self, label: &str, icon: Icon) -> bool {
        let (row, clicked) = self.row(label, label);
        paint::icon(&self.p, icon, pos2(row.right() - 18.0, row.center().y), 14.0, white(0.5), 2.2);
        clicked
    }

    /// A value with an arrow on each side; an arrow with nothing beyond it is dimmed.
    fn stepper<T>(&mut self, label: &str, value: &str, less: Option<T>, more: Option<T>) -> Option<T> {
        let row = self.plain_row(label);
        let side = 21.0;
        let right = Rect::from_center_size(pos2(row.right() - 8.0 - side / 2.0, row.center().y), vec2(side, side));
        let left = right.translate(vec2(side - 144.0, 0.0));
        self.centred(value, VALUE, left.union(right), white(0.92));
        let mut picked = None;
        for (id, icon, rect, to) in [("less", Icon::ChevronLeft, left, less), ("more", Icon::ChevronRight, right, more)] {
            let (hovered, clicked) = self.press(&format!("{label} {id}"), rect);
            let can = to.is_some();
            self.p.rect_filled(rect, 7.0, white(if can && hovered { 0.18 } else { 0.07 }));
            paint::icon(&self.p, icon, rect.center(), 13.0, white(if can { 0.85 } else { 0.22 }), 2.4);
            if clicked && can {
                picked = to;
            }
        }
        picked
    }

    fn footer(&mut self) -> Option<TrayAction> {
        let picked = self.buttons(&[("Hide", true), ("Restart", true), ("Quit", true)])?;
        Some([TrayAction::ShowHide, TrayAction::Restart, TrayAction::Quit][picked].clone())
    }

    /// A row of buttons (a label, and whether it can be clicked). Gives the one clicked.
    fn buttons(&mut self, buttons: &[(&str, bool)]) -> Option<usize> {
        let rect = self.take(FOOTER_H);
        let count = buttons.len() as f32;
        let width = (rect.width() - 6.0 * (count - 1.0)) / count;
        let mut picked = None;
        for (index, &(label, can)) in buttons.iter().enumerate() {
            let button = Rect::from_min_size(rect.min + vec2((width + 6.0) * index as f32, 0.0), vec2(width, rect.height()));
            let (hovered, clicked) = self.press(label, button);
            let fill = match (hovered && can, label) {
                (true, "Quit") => Color32::from_rgb(190, 58, 66),
                (true, _) => white(0.17),
                _ => white(if can { 0.08 } else { 0.04 }),
            };
            self.p.rect_filled(button, 9.0, fill);
            let ink = if !can {
                0.3
            } else if hovered {
                1.0
            } else {
                0.85
            };
            self.centred(label, Style::new(12.0, Weight::Semibold, 15.0), button, white(ink));
            if clicked && can {
                picked = Some(index);
            }
        }
        picked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = Rect { min: Pos2::ZERO, max: pos2(WIN_W, WIN_H) };

    #[test]
    fn opens_below_the_cursor_or_above_it_and_stays_on_screen() {
        assert_eq!(place(pos2(60.0, 430.0), WINDOW).min, pos2(60.0, 430.0));
        // The pill at the bottom of the screen: the window goes on below it.
        let cut = Rect::from_min_max(Pos2::ZERO, pos2(WIN_W, 486.0));
        assert_eq!(place(pos2(60.0, 470.0), cut).bottom(), 470.0);
        // Too far right, and not enough room either way.
        let top = Rect::from_min_max(pos2(0.0, 414.0), WINDOW.max);
        for (at, area) in [(pos2(350.0, 430.0), WINDOW), (pos2(200.0, 440.0), cut), (pos2(40.0, 470.0), top)] {
            let menu = place(at, area);
            assert!(area.contains_rect(menu), "{menu:?} isn't in {area:?}");
        }
    }

    /// What one click at `at` does: the row, the footer button, the stepper's pick, and whether
    /// it reached the button the pill has under the menu.
    fn click(ctx: &egui::Context, at: Pos2) -> (bool, Option<TrayAction>, Option<i32>, bool) {
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut done = (false, None, None, false);
        for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            let input = egui::RawInput { screen_rect: Some(WINDOW), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let under = ui.interact(WINDOW, Id::unique("under"), Sense::click()).clicked();
                cover(ui);
                let mut m = Menu { ui, p: ui.painter().clone(), live: true, left: 50.0, right: 306.0, y: 100.0 };
                let row = m.row("Lyrics", "Lyrics").1;
                let step = m.stepper("Lyrics size", "Normal", Some(-1), Some(1));
                let picked = m.footer();
                done = (done.0 | row, done.1.take().or(picked), done.2.or(step), done.3 | under);
            });
            output.textures_delta.clear();
        }
        done
    }

    #[test]
    fn clicks_reach_the_menu_and_nothing_under_it() {
        let ctx = egui::Context::default();
        super::super::fonts::install(&ctx);
        let row = 100.0 + ROW_H / 2.0;
        assert_eq!(click(&ctx, pos2(120.0, row)), (true, None, None, false));
        assert_eq!(click(&ctx, pos2(288.0, row + ROW_H)), (false, None, Some(1), false));
        assert_eq!(click(&ctx, pos2(165.0, row + ROW_H)), (false, None, Some(-1), false));
        let footer = 100.0 + 2.0 * ROW_H + FOOTER_H / 2.0;
        assert_eq!(click(&ctx, pos2(90.0, footer)).1, Some(TrayAction::ShowHide));
        assert_eq!(click(&ctx, pos2(178.0, footer)).1, Some(TrayAction::Restart));
        assert_eq!(click(&ctx, pos2(265.0, footer)), (false, Some(TrayAction::Quit), None, false));
        // Beside the menu: nothing at all.
        assert_eq!(click(&ctx, pos2(180.0, 600.0)), (false, None, None, false));
    }

    #[test]
    fn steps_stop_at_the_ends() {
        let near = |value: f32| move |o: f32| (o - value).abs();
        assert_eq!(step(&OPACITIES, near(0.75), 1), Some(0.9));
        assert_eq!(step(&OPACITIES, near(0.75), -1), Some(0.6));
        assert_eq!(step(&OPACITIES, near(0.9), 1), None);
        assert_eq!(step(&OPACITIES, near(0.5), -1), None);
    }
}
