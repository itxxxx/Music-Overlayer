//! The equalizer in a large window of its own: what it changes, which apps (any number of them),
//! their volumes, and the bands, large enough to be easy to take. Scrolling down reveals every
//! setting (`settings_view`). The bands, presets and notices are the card's own (`eq_view`), only
//! larger.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{
    self, Align, ColorImage, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, UiBuilder, pos2, vec2,
};

use super::anim;
use super::eq_view::{self, AMBER, Bands, CHIP_GAP, CHIP_H, PREAMP, StatusLine, Tone};
use super::fonts::Weight;
use super::paint::{self, Fx, Icon, Style, black, white};
use super::{App, View};
use crate::eq;
use crate::model::{AppIcon, AudioApp, EqSettings, EqTarget};

/// The title and the buttons, which stay while the rest scrolls.
const HEADER: f32 = 60.0;
const PAD: f32 = 18.0;
/// The bands' handles.
const THUMB: f32 = 10.0;
/// Above and below the settings.
const SETTINGS_TOP: f32 = 4.0;
const SETTINGS_BOTTOM: f32 = 26.0;

const HEADING_H: f32 = 26.0;
/// An app with its volume, and one without.
const APP_H: f32 = 52.0;
const QUIET_APP_H: f32 = 40.0;

/// How far one notch of the wheel scrolls.
const NOTCH: f32 = 70.0;
/// The wheel goes on turning what it turned this recently, even where something else has come
/// under the cursor. A band's handle moves away from the cursor, so that one gets longer.
const WHEEL_HOLD: f64 = 0.35;
const WHEEL_HOLD_BAND: f64 = 1.0;

/// While a volume is dragged, the mixer is told at most this often.
const SEND_GAP: f64 = 0.04;
/// A volume just set shows until the list reports it, or this long.
const HOLD: f64 = 2.5;

#[derive(Default)]
pub struct State {
    page: Scroll,
    list: Scroll,
    /// Scroll to the settings in the next frame.
    settings_asked: bool,
    /// What the wheel turned last, and when.
    wheel: Option<(Wheel, f64)>,
    /// When it was left for the card.
    left_at: Option<f64>,
    apps: Arc<Vec<AudioApp>>,
    /// The names and icons of the apps seen, also once they're closed.
    known: HashMap<String, (String, Option<Arc<AppIcon>>)>,
    icons: HashMap<String, (Arc<AppIcon>, TextureHandle)>,
    held: HashMap<String, Held>,
    /// The app whose volume is being dragged.
    dragging: Option<String>,
    last_send: f64,
    /// A volume not yet sent while dragging (sent once SEND_GAP has passed).
    pending: Option<(String, f32)>,
}

/// A volume or mute just set, until the list reports it.
#[derive(Default)]
struct Held {
    level: Option<f32>,
    muted: Option<bool>,
    until: f64,
}

impl State {
    /// Scrolls to where the settings start.
    pub fn show_settings(&mut self) {
        self.settings_asked = true;
    }

    /// It's out of sight: next time it opens at its top.
    pub fn left(&mut self) {
        self.page = Scroll::default();
        self.list = Scroll::default();
        self.wheel = None;
        self.dragging = None;
    }

    pub fn just_left(&self, now: f64) -> bool {
        self.left_at.is_some_and(|at| now - at < 1.0)
    }
}

/// How far something is scrolled down, and where that's going.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Scroll {
    at: f32,
    to: f32,
}

impl Scroll {
    /// Whether it can still go this way (positive: down).
    fn can(&self, points: f32, max: f32) -> bool {
        if points > 0.0 { self.to < max - 0.5 } else { self.to > 0.5 }
    }

    fn by(&mut self, points: f32, max: f32) {
        self.to = (self.to + points).round().clamp(0.0, max);
    }

    /// Moves on; true while it's on its way. `max`: how far it goes.
    fn step(&mut self, max: f32, dt: f32) -> bool {
        self.to = self.to.clamp(0.0, max);
        let left = self.to - self.at;
        if left.abs() < 0.4 {
            self.at = self.to;
            return false;
        }
        self.at += left * (1.0 - (-dt / 0.065).exp());
        true
    }
}

/// What the mouse wheel turns.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wheel {
    Page,
    List,
    Chips,
    /// A band, or PREAMP.
    Band(usize),
}

impl Wheel {
    fn hold(self) -> f64 {
        if matches!(self, Wheel::Band(_)) { WHEEL_HOLD_BAND } else { WHEEL_HOLD }
    }
}

/// `held`: what the wheel turned a moment ago. `under`: what's under the cursor, and whether it has
/// a use for the wheel (a list that can still scroll, a handle close by). Everything else scrolls
/// the page.
fn wheel_for(held: Option<Wheel>, under: Option<(Wheel, bool)>) -> Wheel {
    match (held, under) {
        (Some(Wheel::Page), _) => Wheel::Page,
        (held, Some((to, wants))) if wants || held == Some(to) => to,
        _ => Wheel::Page,
    }
}

/// How far the wheel scrolls in this frame, in points (positive: down).
fn wheel_points(ui: &Ui) -> f32 {
    let points = |event: &egui::Event| match event {
        egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => -delta.y,
        egui::Event::MouseWheel { delta, .. } => -delta.y * NOTCH,
        _ => 0.0,
    };
    ui.input(|i| i.events.iter().map(points).sum())
}

/// Where the first screen's parts go.
struct Layout {
    targets: Rect,
    hint: Rect,
    list: Rect,
    playing: Rect,
    curve: Rect,
    presets: Rect,
    chips: Rect,
    more: Rect,
}

impl Layout {
    /// `page`: the first screen, below the header.
    fn new(page: Rect) -> Layout {
        let more = Rect::from_center_size(pos2(page.center().x, page.bottom() - 27.0), vec2(124.0, 24.0));
        let (top, bottom) = (page.top() + 2.0, more.top() - 8.0);
        let left = Rect::from_min_max(pos2(page.left() + PAD, top), pos2(page.left() + PAD + (page.width() * 0.34).clamp(230.0, 312.0), bottom));
        let right = Rect::from_min_max(pos2(left.right() + 14.0, top), pos2(page.right() - PAD, bottom));

        let across = |column: Rect, y: f32, h: f32| Rect::from_min_size(pos2(column.left(), y), vec2(column.width(), h));
        let targets = across(left, top, 34.0);
        let hint = across(left, targets.bottom() + 6.0, 18.0);
        let playing = across(left, bottom - 62.0, 62.0);
        let list = Rect::from_min_max(pos2(left.left(), hint.bottom() + 6.0), pos2(left.right(), playing.top() - 10.0));

        // The bands get what the presets leave; on a small screen those have two rows, not three.
        let rows = if page.height() < 440.0 { 2.0 } else { 3.0 };
        let chips_h = rows * CHIP_H + (rows - 1.0) * CHIP_GAP;
        let chips = across(right, bottom - chips_h, chips_h);
        let presets = across(right, chips.top() - 32.0, 26.0);
        let curve = Rect::from_min_max(right.min, pos2(right.right(), presets.top() - 10.0));
        Layout { targets, hint, list, playing, curve, presets, chips, more }
    }

    fn bands(&self) -> Bands {
        // Room for a value above the highest handle, and the labels and the preamp below.
        let rect = Rect::from_min_max(self.curve.min + vec2(50.0, 24.0), self.curve.max - vec2(12.0, 78.0));
        Bands { rect, edge: 26.0, thumb: THUMB }
    }

    fn preamp(&self) -> Rect {
        Rect::from_min_max(pos2(self.curve.left() + 16.0, self.curve.bottom() - 34.0), pos2(self.curve.right() - 16.0, self.curve.bottom() - 10.0))
    }
}

/// One line of the app list.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Heading(&'static str),
    /// Index in the apps.
    App(usize),
    /// Picked, but it isn't open.
    Closed(String),
}

impl Row {
    fn height(&self, apps: &[AudioApp]) -> f32 {
        match self {
            Row::Heading(_) => HEADING_H,
            Row::App(index) if apps[*index].volume.is_some() => APP_H,
            _ => QUIET_APP_H,
        }
    }
}

/// Apps with sound, then the other open ones, then those picked that aren't open.
fn rows(apps: &[AudioApp], picked: &[String]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (sound, heading) in [(true, "Apps with sound"), (false, "Other open apps")] {
        let some: Vec<usize> = (0..apps.len()).filter(|&i| apps[i].sound == sound).collect();
        if !some.is_empty() {
            rows.push(Row::Heading(heading));
            rows.extend(some.into_iter().map(Row::App));
        }
    }
    let closed: Vec<&String> = picked.iter().filter(|id| !apps.iter().any(|app| app.id == **id)).collect();
    if !closed.is_empty() {
        rows.push(Row::Heading("Picked, not open"));
        rows.extend(closed.into_iter().cloned().map(Row::Closed));
    }
    rows
}

/// A click on an app's tick. While something else is equalized, it means "this one": the target
/// becomes the apps, with this one and those picked before.
fn toggle_app(eq: &mut EqSettings, id: &str) {
    let picked = eq.apps.iter().any(|app| app == id);
    if picked && eq.target == EqTarget::Apps {
        eq.apps.retain(|app| app != id);
        return;
    }
    if !picked {
        if eq.apps.len() >= eq::APPS_MAX {
            return;
        }
        eq.apps.push(id.to_owned());
    }
    eq.target = EqTarget::Apps;
}

/// "Opera" for "opera.exe": for an app that's only known from the settings.
fn name_from_id(id: &str) -> String {
    let mut chars = id.strip_suffix(".exe").unwrap_or(id).chars();
    chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
}

/// A Ui whose widgets only react inside `clip`.
fn clipped(ui: &Ui, id: &str, clip: Rect) -> Ui {
    let builder = UiBuilder::new().max_rect(clip).layer_id(ui.layer_id());
    let mut inner = Ui::new(ui.ctx().clone(), Id::unique(id), builder);
    inner.set_clip_rect(clip);
    inner
}

/// A thin bar at the right of `area`: how far down it's scrolled.
fn scroll_bar(p: &Painter, area: Rect, at: f32, max: f32, alpha: f32) {
    if max <= 0.5 {
        return;
    }
    let length = (area.height() * area.height() / (area.height() + max)).max(24.0);
    let top = area.top() + (area.height() - length) * (at / max).clamp(0.0, 1.0);
    p.rect_filled(Rect::from_min_size(pos2(area.right() - 3.0, top), vec2(3.0, length)), 1.5, white(alpha));
}

impl App {
    /// `rect`: the whole view; `p` already clips to the shell.
    pub(super) fn draw_big_view(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let escaped = std::mem::take(&mut self.hits.lock().unwrap_or_else(|e| e.into_inner()).escaped);
        if escaped && interactive {
            self.back_to_card();
        }
        self.look_at_apps();
        self.send_pending_volume();

        let body = Rect::from_min_max(pos2(rect.left(), rect.top() + HEADER), rect.max);
        let clip = body.intersect(p.clip_rect());
        let settings_w = rect.width() - PAD * 2.0;
        let settings_h = self.settings_height(p, settings_w);
        // The page goes down until the settings fill the screen, at least.
        let max = (SETTINGS_TOP + settings_h + SETTINGS_BOTTOM).max(body.height());
        if std::mem::take(&mut self.big_view.settings_asked) {
            self.big_view.page.to = body.height();
            if self.big_t.value(self.now) < 0.999 {
                // Only just opening: it opens there.
                self.big_view.page.at = body.height();
            }
        }
        let rows = rows(&self.big_view.apps, &self.settings.eq.apps);
        let layout = Layout::new(body.translate(vec2(0.0, -self.big_view.page.at)));
        let list_max = (rows.iter().map(|row| row.height(&self.big_view.apps)).sum::<f32>() + 8.0 - layout.list.height()).max(0.0);
        let wheel = if interactive { self.turn_wheel(ui, clip, &layout, max, list_max) } else { None };
        let dt = self.dt;
        self.moving |= self.big_view.page.step(max, dt);
        self.moving |= self.big_view.list.step(list_max, dt);

        let scroll = self.big_view.page.at;
        let page = body.translate(vec2(0.0, -scroll));
        let p_body = p.with_clip_rect(clip);
        let ui_body = clipped(ui, "big-view-body", clip);
        let first = self.no_drag.len();
        if page.bottom() > body.top() + 0.5 {
            self.draw_first_screen(&ui_body, &p_body, &Layout::new(page), &rows, list_max, wheel, interactive);
        }
        if page.bottom() < body.bottom() - 0.5 {
            let at = pos2(rect.left() + PAD, page.bottom() + SETTINGS_TOP);
            self.draw_settings(&ui_body, &p_body, Rect::from_min_size(at, vec2(settings_w, settings_h)), interactive);
        }
        self.clip_no_drag(first, clip);

        // The page's edge shows once something has gone under it.
        let under = (scroll / 24.0).clamp(0.0, 1.0);
        p.hline(rect.x_range(), body.top(), Stroke::new(1.0, white(0.08 * under)));
        let over = interactive && self.cursor.is_some_and(|c| rect.contains(c));
        let alpha = self.spring("big-scroll-bar", if over { 0.34 } else { 0.16 }, anim::SHELL);
        scroll_bar(p, Rect::from_min_max(body.min + vec2(0.0, 6.0), body.max - vec2(5.0, 24.0)), scroll, max, alpha);

        self.draw_big_header(ui, p, Rect::from_min_max(rect.min, pos2(rect.right(), body.top())), scroll / body.height(), interactive);
    }

    /// Back to the card it came from.
    fn back_to_card(&mut self) {
        self.finish_editing(true);
        self.view = View::Player;
        self.big_view.left_at = Some(self.now);
    }

    /// What was pushed to `no_drag` since `first` only counts inside `clip`.
    fn clip_no_drag(&mut self, first: usize, clip: Rect) {
        for rect in &mut self.no_drag[first..] {
            *rect = rect.intersect(clip);
        }
    }

    /// Gives the wheel's turn to what it's for, and says what that was.
    fn turn_wheel(&mut self, ui: &Ui, clip: Rect, layout: &Layout, page_max: f32, list_max: f32) -> Option<Wheel> {
        let now = self.now;
        let held = self.big_view.wheel.filter(|(wheel, at)| now - at < wheel.hold()).map(|(wheel, _)| wheel);
        let dragging = self.eq_view.drag.is_some() || self.big_view.dragging.is_some();
        let cursor = self.cursor.filter(|c| clip.contains(*c) && self.hovered && !dragging)?;
        let points = wheel_points(ui);
        if points == 0.0 {
            // The chips still glide on after the last turn.
            return held.filter(|wheel| *wheel == Wheel::Chips);
        }
        let bands = layout.bands();
        let enabled = self.settings.eq.enabled;
        let under = if layout.list.contains(cursor) {
            Some((Wheel::List, self.big_view.list.can(points, list_max)))
        } else if layout.chips.contains(cursor) {
            Some((Wheel::Chips, self.eq_view.chips_can_scroll(points)))
        } else if bands.rect.contains(cursor) {
            (0..eq::BANDS.len()).find(|&i| (bands.x(i) - cursor.x).abs() <= bands.gap() / 2.0).map(|i| {
                let handle = pos2(bands.x(i), bands.y(self.settings.eq.gains[i]));
                (Wheel::Band(i), enabled && handle.distance(cursor) < THUMB * 2.4)
            })
        } else if layout.preamp().contains(cursor) {
            Some((Wheel::Band(PREAMP), enabled))
        } else {
            None
        };
        let wheel = wheel_for(held, under);
        match wheel {
            Wheel::Page => self.big_view.page.by(points, page_max),
            Wheel::List => self.big_view.list.by(points, list_max),
            Wheel::Chips | Wheel::Band(_) => {}
        }
        self.big_view.wheel = Some((wheel, now));
        Some(wheel)
    }

    /// Back, the title, what the equalizer does right now, its switch, and the way out. `down`: how
    /// far the page is scrolled towards the settings, 0..=1.
    fn draw_big_header(&mut self, ui: &Ui, p: &Painter, rect: Rect, down: f32, interactive: bool) {
        let y = rect.center().y + 2.0;
        let round = |x: f32| Rect::from_center_size(pos2(x, y), vec2(32.0, 32.0));
        let back = round(rect.left() + PAD + 16.0);
        let button = self.button(ui, "big-back", back, true, interactive);
        p.circle_filled(back.center(), 16.0, white(if button.hovered { 0.18 } else { 0.10 }));
        paint::icon(p, Icon::ChevronLeft, back.center(), 18.0, white(1.0), 2.6);
        if button.clicked {
            self.back_to_card();
        }
        let close = round(rect.right() - PAD - 16.0);
        let button = self.button(ui, "big-close", close, true, interactive);
        p.circle_filled(close.center(), 16.0, white(if button.hovered { 0.18 } else { 0.10 }));
        paint::icon(p, Icon::X, close.center(), 16.0, white(1.0), 2.6);
        if button.clicked {
            self.close();
        }

        // The equalizer's part fades into the settings' as they come up.
        let t = ((down - 0.3) / 0.4).clamp(0.0, 1.0);
        let left = back.right() + 10.0;
        let title = |p: &Painter, text: &str| {
            let galley = paint::line(p, text, Style::new(17.0, Weight::Extrabold, 22.0).tracking(-0.01));
            paint::text(p, &galley, pos2(left, y - galley.size().y / 2.0), white(1.0), Fx::default());
            left + galley.size().x
        };
        if t < 1.0 {
            let mut p = p.clone();
            p.multiply_opacity(1.0 - t);
            let interactive = interactive && t < 0.5;
            let title_end = title(&p, "Equalizer");
            let switch = Rect::from_min_size(pos2(close.left() - 14.0 - 38.0, y - 11.0), vec2(38.0, 22.0));
            self.draw_switch(ui, &p, switch, interactive);
            let word = paint::line(&p, if self.settings.eq.enabled { "On" } else { "Off" }, Style::new(12.0, Weight::Bold, 16.0));
            let word_left = switch.left() - 8.0 - word.size().x;
            paint::text(&p, &word, pos2(word_left, y - word.size().y / 2.0), white(0.6), Fx::default());

            let status = self.eq_status();
            let notice = matches!(status.tone, Tone::Warn | Tone::Busy);
            let from = title_end + if notice { 30.0 } else { 18.0 };
            let line = StatusLine::new(&p, &status, pos2(from, 0.0), word_left - 30.0 - from, true);
            let place = vec2(0.0, y - line.rect.height() / 2.0);
            if notice {
                // Something to do or to wait for: it stands out.
                let around = line.rect.translate(place).expand2(vec2(10.0, 4.0));
                p.rect_filled(around, 16.0, paint::with_alpha(AMBER, 0.13));
                p.rect_stroke(around, 16.0, Stroke::new(1.0, paint::with_alpha(AMBER, 0.25)), StrokeKind::Inside);
            }
            self.draw_status(ui, &p, &line, place, &status, interactive);
            self.wake_for_setup(&status, interactive);
        }
        if t > 0.0 {
            let mut p = p.clone();
            p.multiply_opacity(t);
            title(&p, "All settings");
            if self.pill_button(ui, &p, "big-up", pos2(close.left() - 12.0, y), Icon::ChevronUp, "Equalizer", interactive && t >= 0.5).0 {
                self.big_view.page.to = 0.0;
                self.moving = true;
            }
        }
    }

    /// A small button with an icon, its right end at `right`. Whether it was clicked, and its left.
    #[allow(clippy::too_many_arguments)]
    fn pill_button(&mut self, ui: &Ui, p: &Painter, id: &str, right: Pos2, icon: Icon, label: &str, interactive: bool) -> (bool, f32) {
        let text = paint::line(p, label, Style::new(11.5, Weight::Bold, 16.0));
        let rect = Rect::from_min_max(pos2(right.x - text.size().x - 38.0, right.y - 13.0), pos2(right.x, right.y + 13.0));
        let button = self.button(ui, id, rect, true, interactive);
        p.rect_filled(rect, 13.0, white(if button.hovered { 0.18 } else { 0.10 }));
        paint::icon(p, icon, pos2(rect.left() + 17.0, right.y), 13.0, white(0.85), 2.6);
        paint::text(p, &text, pos2(rect.left() + 27.0, right.y - text.size().y / 2.0), white(0.9), Fx::default());
        (button.clicked, rect.left())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_first_screen(&mut self, ui: &Ui, p: &Painter, layout: &Layout, rows: &[Row], list_max: f32, wheel: Option<Wheel>, interactive: bool) {
        self.draw_target(ui, p, layout.targets, interactive);
        let eq = &self.settings.eq;
        let hint = match (eq.target, eq.apps.len()) {
            (EqTarget::Music, _) => "Only the player shown here is equalized.".to_owned(),
            (EqTarget::Apps, 0) => "Tick any number of apps. They share one curve.".to_owned(),
            (EqTarget::Apps, 1) => "1 app picked. More can be, all with this curve.".to_owned(),
            (EqTarget::Apps, eq::APPS_MAX) => format!("{} apps, the most at once, share this curve.", eq::APPS_MAX),
            (EqTarget::Apps, count) => format!("{count} apps picked. They all share this curve."),
            (EqTarget::Device, _) => "Everything you hear, voices in calls included.".to_owned(),
        };
        let text = paint::truncated(p, &hint, Style::new(11.5, Weight::Semibold, 16.0), layout.hint.width() - 12.0, Align::LEFT);
        paint::text(p, &text, pos2(layout.hint.left() + 6.0, layout.hint.center().y - text.size().y / 2.0), white(0.55), Fx::default());

        self.draw_app_list(ui, p, layout.list, rows, list_max, interactive);
        self.draw_playing(ui, p, layout.playing, interactive);
        self.draw_big_curve(ui, p, layout, wheel, interactive);
        self.draw_presets_head(ui, p, layout.presets, interactive);
        self.draw_chips(ui, p, layout.chips, true, wheel == Some(Wheel::Chips), interactive);

        // The way down to the settings.
        let button = self.button(ui, "big-more", layout.more, true, interactive);
        if button.hovered {
            p.rect_filled(layout.more, 12.0, white(0.10));
        }
        let ink = white(if button.hovered { 1.0 } else { 0.6 });
        let text = paint::line(p, "All settings", Style::new(11.5, Weight::Bold, 16.0));
        let left = layout.more.center().x - (text.size().x + 19.0) / 2.0;
        paint::text(p, &text, pos2(left, layout.more.center().y - text.size().y / 2.0), ink, Fx::default());
        paint::icon(p, Icon::ChevronDown, pos2(left + text.size().x + 12.0, layout.more.center().y + 0.5), 14.0, ink, 2.6);
        if button.clicked {
            self.big_view.show_settings();
            self.moving = true;
        }
    }

    /// The player shown, with the buttons it's used with the most.
    fn draw_playing(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        self.draw_panel(p, rect, 18.0);
        let cover = Rect::from_min_size(rect.min + vec2(9.0, 9.0), vec2(44.0, 44.0));
        self.draw_cover(p, cover, 12.0, 18.0);
        let cy = rect.center().y;
        let next = Rect::from_center_size(pos2(rect.right() - 26.0, cy), vec2(30.0, 30.0));
        let play = Rect::from_center_size(pos2(next.left() - 5.0 - 18.0, cy), vec2(36.0, 36.0));
        let prev = Rect::from_center_size(pos2(play.left() - 5.0 - 15.0, cy), vec2(30.0, 30.0));
        let either = |first: &String, other: &String| if first.is_empty() { other.clone() } else { first.clone() };
        let (title, artist) = match &self.track {
            Some(t) if !t.title.is_empty() || !t.artist.is_empty() => (either(&t.title, &t.app_name), either(&t.artist, &t.app_name)),
            _ => ("Nothing playing".to_owned(), "Start music in any app".to_owned()),
        };
        let left = cover.right() + 10.0;
        let width = prev.left() - 6.0 - left;
        let title = paint::truncated(p, &title, Style::new(12.5, Weight::Bold, 17.0), width, Align::LEFT);
        let artist = paint::truncated(p, &artist, Style::new(11.5, Weight::Semibold, 16.0), width, Align::LEFT);
        paint::text(p, &title, pos2(left, cy - 17.0), white(1.0), Fx::default());
        paint::text(p, &artist, pos2(left, cy + 1.0), white(0.6), Fx::default());
        self.draw_transport(ui, p, [prev, play, next], interactive);
    }

    /// The bands over a grid, with room for the hand.
    fn draw_big_curve(&mut self, ui: &Ui, p: &Painter, layout: &Layout, wheel: Option<Wheel>, interactive: bool) {
        self.draw_panel(p, layout.curve, 18.0);
        let bands = layout.bands();
        let grid = bands.rect;
        let beside = |text: &str, y: f32| {
            let galley = paint::line(p, text, Style::new(10.0, Weight::Semibold, 14.0));
            paint::text(p, &galley, pos2(grid.left() - 8.0 - galley.size().x, y - galley.size().y / 2.0), white(0.42), Fx::default());
        };
        for step in -4..=4 {
            let db = step as f32 * 3.0;
            let y = bands.y(db);
            let named = step % 2 == 0;
            if step != 0 {
                p.hline(grid.x_range(), y, Stroke::new(1.0, white(if named { 0.085 } else { 0.035 })));
            }
            if named {
                let label = eq_view::format_db(db).replace(".0", "");
                beside(if db == eq::MAX_DB { &label } else { label.trim_end_matches(" dB") }, y);
            }
        }
        beside("Hz", grid.bottom() + 14.0);

        // The band under the cursor, behind the curve and the handles.
        let column = |i: usize| Rect::from_center_size(pos2(bands.x(i), grid.center().y), vec2(bands.gap(), grid.height()));
        let enabled = self.settings.eq.enabled;
        let cursor = self.cursor.filter(|_| interactive && enabled && self.hovered);
        let lit = self.eq_view.drag.or_else(|| (0..eq::BANDS.len()).find(|&i| cursor.is_some_and(|c| column(i).contains(c))));
        if let Some(band) = lit.filter(|band| *band < eq::BANDS.len()) {
            p.rect_filled(column(band).shrink2(vec2(3.0, 0.0)), 10.0, white(0.05));
        }
        self.draw_eq_curve(p, &bands);

        let turn = super::wheel(ui);
        let mut bubble = None;
        for (index, freq) in eq::BANDS.iter().enumerate() {
            let turn = if wheel == Some(Wheel::Band(index)) { turn } else { 0.0 };
            self.band_slider(ui, p, &bands, index, column(index), turn, true, interactive, &mut bubble);
            let centred = |text: &str, style: Style, y: f32, ink| {
                let galley = paint::line(p, text, style);
                paint::text(p, &galley, pos2(bands.x(index) - galley.size().x / 2.0, y), ink, Fx::default());
            };
            let name = white(if lit == Some(index) { 1.0 } else { 0.65 });
            centred(&eq::format_band(*freq), Style::new(11.5, Weight::Bold, 16.0), grid.bottom() + 6.0, name);
            let value = self.settings.eq.gains[index];
            let ink = if value == 0.0 || !enabled { white(0.32) } else { paint::with_alpha(self.palette.tint, 0.85) };
            centred(eq_view::format_db(value).trim_end_matches(" dB"), Style::new(10.5, Weight::Semibold, 14.0), grid.bottom() + 23.0, ink);
        }
        let turn = if wheel == Some(Wheel::Band(PREAMP)) { turn } else { 0.0 };
        self.draw_preamp(ui, p, layout.preamp(), 8.0, turn, interactive, &mut bubble);
        eq_view::draw_bubble(p, bubble);
    }

    /// Which preset is in use, and what can be done with it.
    fn draw_presets_head(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let y = rect.center().y;
        let label = paint::line(p, "Presets", Style::new(13.0, Weight::Bold, 18.0));
        paint::text(p, &label, pos2(rect.left() + 4.0, y - label.size().y / 2.0), white(0.95), Fx::default());
        let mut right = pos2(rect.right(), y);
        if !self.eq_is_flat() {
            let (clicked, left) = self.pill_button(ui, p, "big-reset", right, Icon::RotateCcw, "Reset", interactive);
            right.x = left - 6.0;
            if clicked {
                self.flatten_eq();
            }
        }
        let active = eq::matching_preset(&self.settings.eq);
        let own = self.settings.eq.user_presets.iter().find(|preset| preset.id == active).cloned();
        let name = match (&own, eq::PRESETS.iter().find(|preset| preset.id == active)) {
            (Some(preset), _) => preset.name.clone(),
            (None, Some(preset)) => preset.name.to_owned(),
            (None, None) => "Custom".to_owned(),
        };
        let naming = self.eq_view.editing.is_some();
        if let Some(preset) = own.filter(|_| !naming) {
            let (clicked, left) = self.pill_button(ui, p, "big-rename", right, Icon::Pencil, "Rename", interactive);
            right.x = left - 6.0;
            if clicked {
                self.start_editing(preset.id, preset.name);
            }
        } else if active == "custom" && !naming && self.settings.eq.user_presets.len() < eq::USER_PRESETS_MAX {
            let (clicked, left) = self.pill_button(ui, p, "big-save", right, Icon::Plus, "Save as preset", interactive);
            right.x = left - 6.0;
            if clicked {
                self.name_new_preset();
            }
        }
        let left = rect.left() + 4.0 + label.size().x + 8.0;
        let name = paint::truncated(p, &name, Style::new(12.0, Weight::Semibold, 18.0), right.x - left - 8.0, Align::LEFT);
        paint::text(p, &name, pos2(left, y - name.size().y / 2.0 + 0.5), white(0.5), Fx::default());
    }

    // --- the apps --------------------------------------------------------------------------

    /// Takes the newest list of apps, and remembers their names and icons.
    pub(super) fn look_at_apps(&mut self) {
        let apps = self.source.audio_apps(&self.settings);
        if Arc::ptr_eq(&apps, &self.big_view.apps) {
            return;
        }
        for app in apps.iter() {
            let known = self.big_view.known.entry(app.id.clone()).or_default();
            if known.0 != app.name {
                known.0 = app.name.clone();
            }
            if app.icon.is_some() {
                known.1 = app.icon.clone();
            }
        }
        self.big_view.apps = apps;
    }

    pub(super) fn app_name(&self, id: &str) -> String {
        self.big_view.known.get(id).map_or_else(|| name_from_id(id), |(name, _)| name.clone())
    }

    /// An app's icon; a note in a box while it has none.
    pub(super) fn draw_app_icon(&mut self, p: &Painter, rect: Rect, id: &str, alpha: f32) {
        let icon = self.big_view.known.get(id).and_then(|(_, icon)| icon.clone());
        let Some(icon) = icon.filter(|icon| icon.size > 0 && icon.rgba.len() == icon.size * icon.size * 4) else {
            p.rect_filled(rect, rect.width() * 0.28, white(0.12 * alpha));
            paint::icon(p, Icon::Music, rect.center(), rect.width() * 0.55, white(0.6 * alpha), 2.2);
            return;
        };
        if !self.big_view.icons.get(id).is_some_and(|(of, _)| Arc::ptr_eq(of, &icon)) {
            let image = ColorImage::from_rgba_unmultiplied([icon.size, icon.size], &icon.rgba);
            let texture = p.ctx().load_texture(format!("app:{id}"), image, TextureOptions::LINEAR);
            self.big_view.icons.insert(id.to_owned(), (icon, texture));
        }
        if let Some((_, texture)) = self.big_view.icons.get(id) {
            paint::image(p, rect, 0.0, texture.id(), paint::FULL_UV, white(alpha));
        }
    }

    fn draw_app_list(&mut self, ui: &Ui, p: &Painter, rect: Rect, rows: &[Row], max: f32, interactive: bool) {
        self.draw_panel(p, rect, 18.0);
        if rows.is_empty() {
            let text = paint::line(p, "Open apps show up here", Style::new(12.0, Weight::Semibold, 17.0));
            paint::text(p, &text, rect.center() - text.size() / 2.0, white(0.45), Fx::default());
            return;
        }
        let apps = self.big_view.apps.clone();
        let clip = rect.shrink(1.0).intersect(p.clip_rect());
        let p_list = p.with_clip_rect(clip);
        let ui_list = clipped(ui, "big-view-apps", clip);
        let first = self.no_drag.len();
        let mut y = rect.top() + 4.0 - self.big_view.list.at;
        for row in rows {
            let at = Rect::from_min_max(pos2(rect.left() + 6.0, y), pos2(rect.right() - 10.0, y + row.height(&apps)));
            y = at.bottom();
            if !at.intersects(clip) {
                continue;
            }
            match row {
                Row::Heading(text) => {
                    let text = paint::line(p, text, Style::new(10.5, Weight::Bold, 14.0));
                    paint::text(&p_list, &text, pos2(at.left() + 8.0, at.bottom() - 17.0), white(0.42), Fx::default());
                }
                Row::App(index) => self.draw_app_row(&ui_list, &p_list, at, &apps[*index].id, Some(&apps[*index]), interactive),
                Row::Closed(id) => self.draw_app_row(&ui_list, &p_list, at, id, None, interactive),
            }
        }
        self.clip_no_drag(first, clip);
        // Its app has gone meanwhile.
        if self.big_view.dragging.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            self.big_view.dragging = None;
        }
        let over = interactive && self.cursor.is_some_and(|c| rect.contains(c));
        let alpha = self.spring("big-list-bar", if over { 0.34 } else { 0.18 }, anim::SHELL);
        scroll_bar(p, Rect::from_min_max(rect.min + vec2(0.0, 14.0), rect.max - vec2(4.0, 14.0)), self.big_view.list.at, max, alpha);
    }

    /// An app: its icon, name and volume, and the tick that equalizes it. Without `app` it's one
    /// that was picked but isn't open.
    fn draw_app_row(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, app: Option<&AudioApp>, interactive: bool) {
        let eq = &self.settings.eq;
        let picked = eq.apps.iter().any(|app| app == id);
        let by_apps = eq.target == EqTarget::Apps;
        let full = !picked && eq.apps.len() >= eq::APPS_MAX;
        let name = self.app_name(id);
        let player = eq.target == EqTarget::Music && self.track.as_ref().is_some_and(|t| t.app_id.eq_ignore_ascii_case(id) || t.app_name == name);
        let tint = self.palette.tint;

        self.no_drag.push(rect);
        let mut hovered = false;
        if interactive {
            let response = ui.interact(rect, Id::unique(("big-app", id)), Sense::click());
            hovered = response.hovered() && self.hovered && !full;
            if response.clicked() && !full {
                // A closed one can only be taken off the list.
                self.edit_eq(|eq| if app.is_some() { toggle_app(eq, id) } else { eq.apps.retain(|app| app != id) });
            }
        }
        if hovered {
            p.rect_filled(rect.shrink2(vec2(0.0, 1.0)), 12.0, white(0.06));
        }
        let dim = if app.is_some() { 1.0 } else { 0.45 };
        let icon = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(28.0, 28.0));
        self.draw_app_icon(p, icon, id, dim);

        // The tick, or the x that takes a closed one off the list. While something else is
        // equalized the ticks wait, dimmed.
        let tick = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(20.0, 20.0));
        if app.is_some() {
            let alpha = if by_apps && !full { 1.0 } else { 0.4 };
            let t = self.spring(&format!("big-tick-{id}"), if picked { 1.0 } else { 0.0 }, anim::PRESS).clamp(0.0, 1.0);
            p.rect_filled(tick, 6.5, white(if hovered { 0.16 } else { 0.07 * alpha }));
            p.rect_stroke(tick, 6.5, Stroke::new(1.5, white(if hovered { 0.6 } else { 0.32 * alpha } * (1.0 - t))), StrokeKind::Inside);
            if t > 0.01 {
                p.rect_filled(Rect::from_center_size(tick.center(), tick.size() * (0.6 + 0.4 * t)), 6.5, paint::with_alpha(tint, t * alpha));
                paint::icon(p, Icon::Check, tick.center(), 14.0 * t, paint::with_alpha(self.palette.tint_ink, t), 3.4);
            }
        } else {
            paint::icon(p, Icon::X, tick.center(), 14.0, white(if hovered { 0.95 } else { 0.5 }), 2.6);
        }

        let left = icon.right() + 11.0;
        let right = tick.left() - 12.0;
        let volume = app.filter(|app| app.volume.is_some());
        let name_y = if volume.is_some() { rect.top() + 16.0 } else { rect.center().y };
        // After the name: which one is the music's player, and whether it makes a sound.
        let mark = player.then(|| paint::line(p, "Player", Style::new(10.0, Weight::Bold, 14.0)));
        let mark_w = mark.as_ref().map_or(0.0, |mark| mark.size().x + 20.0);
        let playing = app.is_some_and(|app| app.playing);
        let width = right - left - mark_w - if playing { 18.0 } else { 0.0 };
        let galley = paint::truncated(p, &name, Style::new(12.5, Weight::Bold, 17.0), width, Align::LEFT);
        let ink = if app.is_some_and(|app| app.sound) || picked { 0.95 } else { 0.75 };
        paint::text(p, &galley, pos2(left, name_y - galley.size().y / 2.0), white(dim * ink), Fx::default());
        let mut x = left + galley.size().x + 8.0;
        if let Some(mark) = mark {
            let chip = Rect::from_min_size(pos2(x, name_y - 8.0), vec2(mark.size().x + 12.0, 16.0));
            p.rect_filled(chip, 8.0, paint::with_alpha(tint, 0.2));
            paint::text(p, &mark, pos2(chip.left() + 6.0, name_y - mark.size().y / 2.0), tint, Fx::default());
            x = chip.right() + 8.0;
        }
        if playing {
            // Three still bars, in the tint while it's equalized.
            let ink = if app.is_some_and(|app| app.equalized) { tint } else { white(0.5) };
            for (i, h) in [5.0, 10.0, 7.0].into_iter().enumerate() {
                let x = x + i as f32 * 3.5;
                p.rect_filled(Rect::from_min_max(pos2(x, name_y + 5.0 - h), pos2(x + 2.0, name_y + 5.0)), 1.0, ink);
            }
        }
        if let Some(app) = volume {
            let row = Rect::from_min_max(pos2(left - 4.0, rect.bottom() - 25.0), pos2(right, rect.bottom() - 5.0));
            self.draw_app_volume(ui, p, row, app, interactive);
        }
    }

    /// An app's own level in the mixer: mute, slider, percent.
    fn draw_app_volume(&mut self, ui: &Ui, p: &Painter, rect: Rect, app: &AudioApp, interactive: bool) {
        let (mut level, mut muted) = self.shown_level(app);
        let mute = Rect::from_min_size(rect.min, vec2(20.0, 20.0));
        let area = Rect::from_min_max(pos2(mute.right() + 8.0, rect.top()), pos2(rect.right() - 42.0, rect.bottom()));
        let mut hovered = false;
        let mut mute_hovered = false;
        if interactive {
            let response = ui.interact(mute, Id::unique(("big-app-mute", &app.id)), Sense::click());
            mute_hovered = response.hovered() && self.hovered;
            if response.clicked() {
                muted = !muted;
                self.set_app_muted(&app.id, muted);
            }
            let response = ui.interact(area, Id::unique(("big-app-volume", &app.id)), Sense::click_and_drag());
            hovered = response.hovered() && self.hovered;
            if response.is_pointer_button_down_on() {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    level = (((pos.x - area.left()) / area.width()).clamp(0.0, 1.0) * 100.0).round() / 100.0;
                    self.set_app_level(&app.id, level, false);
                    if muted {
                        // Moved on purpose: it's meant to be heard.
                        muted = false;
                        self.set_app_muted(&app.id, false);
                    }
                }
                if self.big_view.dragging.is_none() {
                    self.big_view.dragging = Some(app.id.clone());
                }
            } else if self.big_view.dragging.as_deref() == Some(&app.id) {
                self.big_view.dragging = None;
                self.set_app_level(&app.id, level, true);
            }
        }
        let active = hovered || self.big_view.dragging.as_deref() == Some(&app.id);
        let cy = rect.center().y;
        let silent = muted || level <= 0.0;
        if mute_hovered {
            p.circle_filled(mute.center(), 10.0, white(0.14));
        }
        let (speaker, ink) = if silent { (Icon::VolumeX, 0.85) } else { (Icon::Volume2, 0.6) };
        paint::icon(p, speaker, mute.center(), 13.5, white(if mute_hovered { 1.0 } else { ink }), 2.4);

        let grow = self.spring(&format!("big-volume-{}", app.id), if active { 1.0 } else { 0.0 }, anim::PRESS).clamp(0.0, 1.2);
        let thickness = 4.0 + 1.5 * grow;
        let track = Rect::from_center_size(pos2(area.center().x, cy), vec2(area.width(), thickness));
        p.rect_filled(track, thickness / 2.0, white(0.16));
        let end = track.left() + track.width() * level;
        if level > 0.0 {
            let fill = Rect::from_min_max(track.min, pos2(end.max(track.left() + thickness), track.bottom()));
            p.rect_filled(fill, thickness / 2.0, paint::with_alpha(self.palette.tint, if silent { 0.35 } else { 0.9 }));
        }
        if grow > 0.01 {
            p.circle_filled(pos2(end, cy + 0.5), 5.5 * grow, black(0.3));
            p.circle_filled(pos2(end, cy), 5.0 * grow, white(1.0));
        }
        let text = if muted { "Muted".to_owned() } else { format!("{:.0}%", level * 100.0) };
        let text = paint::line(p, &text, Style::new(10.5, Weight::Semibold, 14.0));
        paint::text(p, &text, pos2(rect.right() - text.size().x, cy - text.size().y / 2.0), white(if active { 0.9 } else { 0.5 }), Fx::default());
    }

    /// An app's level and mute: what was just set until the list reports it (or long enough has
    /// passed), otherwise what the list says.
    fn shown_level(&mut self, app: &AudioApp) -> (f32, bool) {
        let reported = (app.volume.unwrap_or(0.0).clamp(0.0, 1.0), app.muted);
        let Some(held) = self.big_view.held.get(&app.id) else { return reported };
        let (level, muted) = (held.level.unwrap_or(reported.0), held.muted.unwrap_or(reported.1));
        let left = held.until - self.now;
        if left <= 0.0 || ((level - reported.0).abs() < 0.006 && muted == reported.1) {
            self.big_view.held.remove(&app.id);
            return reported;
        }
        self.wake_in(left);
        (level, muted)
    }

    fn hold(&mut self, id: &str, level: Option<f32>, muted: Option<bool>) {
        let held = self.big_view.held.entry(id.to_owned()).or_default();
        held.level = level.or(held.level);
        held.muted = muted.or(held.muted);
        held.until = self.now + HOLD;
    }

    fn set_app_muted(&mut self, id: &str, muted: bool) {
        self.hold(id, None, Some(muted));
        self.source.set_app_muted(id, muted);
    }

    fn set_app_level(&mut self, id: &str, level: f32, last: bool) {
        self.hold(id, Some(level), None);
        if last || self.now - self.big_view.last_send >= SEND_GAP {
            self.source.set_app_volume(id, level);
            self.big_view.last_send = self.now;
            self.big_view.pending = None;
        } else {
            self.big_view.pending = Some((id.to_owned(), level));
            self.wake_in(self.big_view.last_send + SEND_GAP - self.now);
        }
    }

    fn send_pending_volume(&mut self) {
        if self.big_view.pending.is_none() {
            return;
        }
        let left = self.big_view.last_send + SEND_GAP - self.now;
        if left > 0.0 {
            self.wake_in(left);
        } else if let Some((id, level)) = self.big_view.pending.take() {
            self.source.set_app_volume(&id, level);
            self.big_view.last_send = self.now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, sound: bool) -> AudioApp {
        AudioApp { id: id.into(), name: name_from_id(id), playing: false, sound, volume: sound.then_some(0.5), muted: false, equalized: false, icon: None }
    }

    #[test]
    fn everything_has_its_place_on_any_screen() {
        for size in [vec2(940.0, 540.0), vec2(760.0, 430.0), vec2(700.0, 380.0)] {
            let page = Rect::from_min_size(pos2(30.0, 60.0), size);
            let l = Layout::new(page);
            let parts = [l.targets, l.hint, l.list, l.playing, l.curve, l.presets, l.chips, l.more];
            for (i, part) in parts.iter().enumerate() {
                assert!(page.contains_rect(*part), "{size}: {i} sticks out");
                assert!(part.width() > 20.0 && part.height() > 10.0, "{size}: {i} is too small");
                for (j, other) in parts.iter().enumerate().skip(i + 1) {
                    assert!(!part.shrink(0.5).intersects(*other), "{size}: {i} and {j} overlap");
                }
            }
            assert!(l.list.height() > 2.0 * APP_H);
            let bands = l.bands();
            assert!(l.curve.contains_rect(bands.rect) && bands.rect.height() > 90.0 && bands.gap() > THUMB * 2.0);
            // The labels under the bands, then the preamp.
            assert!(bands.rect.bottom() + 37.0 <= l.preamp().top() && l.curve.contains_rect(l.preamp()));
        }
    }

    #[test]
    fn scrolling_stays_inside_and_arrives() {
        let mut scroll = Scroll::default();
        assert!(!scroll.can(-70.0, 100.0) && scroll.can(70.0, 100.0) && !scroll.can(70.0, 0.0));
        scroll.by(70.0, 100.0);
        scroll.by(70.0, 100.0);
        assert_eq!(scroll.to, 100.0);
        assert!(!scroll.can(70.0, 100.0) && scroll.can(-70.0, 100.0));
        let frames = (0..200).take_while(|_| scroll.step(100.0, 1.0 / 60.0)).count();
        assert!((5..60).contains(&frames), "{frames} frames");
        assert_eq!(scroll.at, 100.0);
        // What it scrolls got shorter: back up to its new end.
        while scroll.step(40.0, 1.0 / 60.0) {}
        assert_eq!(scroll, Scroll { at: 40.0, to: 40.0 });
    }

    #[test]
    fn the_wheel_goes_to_what_it_was_meant_for() {
        use Wheel::*;
        assert_eq!(wheel_for(None, None), Page);
        assert_eq!(wheel_for(None, Some((List, true))), List);
        // A list at its end gives the wheel to the page, but not in the middle of a turn.
        assert_eq!(wheel_for(None, Some((List, false))), Page);
        assert_eq!(wheel_for(Some(List), Some((List, false))), List);
        // The page goes on scrolling over a list or a handle that comes under the cursor.
        assert_eq!(wheel_for(Some(Page), Some((List, true))), Page);
        assert_eq!(wheel_for(Some(Page), Some((Band(3), true))), Page);
        // A handle that has moved away from the cursor still follows; another band's doesn't.
        assert_eq!(wheel_for(Some(Band(3)), Some((Band(3), false))), Band(3));
        assert_eq!(wheel_for(Some(Band(3)), Some((Band(4), false))), Page);
    }

    #[test]
    fn apps_are_listed_by_sound_and_closed_picks_last() {
        let apps = [app("opera.exe", true), app("notepad.exe", false), app("discord.exe", true)];
        let picked = ["opera.exe".to_owned(), "gone.exe".to_owned()];
        let list = rows(&apps, &picked);
        let want = [
            Row::Heading("Apps with sound"),
            Row::App(0),
            Row::App(2),
            Row::Heading("Other open apps"),
            Row::App(1),
            Row::Heading("Picked, not open"),
            Row::Closed("gone.exe".into()),
        ];
        assert_eq!(list, want);
        assert_eq!(list.iter().map(|row| row.height(&apps)).sum::<f32>(), 3.0 * HEADING_H + 2.0 * APP_H + 2.0 * QUIET_APP_H);
        assert!(rows(&[], &[]).is_empty());
    }

    #[test]
    fn ticking_an_app_equalizes_the_apps() {
        let mut eq = EqSettings { apps: vec!["opera.exe".into()], ..EqSettings::default() };
        // From "Music only", a pick of before stays picked; another joins it.
        toggle_app(&mut eq, "opera.exe");
        assert_eq!((eq.target, eq.apps.len()), (EqTarget::Apps, 1));
        eq.target = EqTarget::Device;
        toggle_app(&mut eq, "discord.exe");
        assert_eq!((eq.target, eq.apps.len()), (EqTarget::Apps, 2));
        toggle_app(&mut eq, "opera.exe");
        assert_eq!(eq.apps, ["discord.exe"]);
        // No more than the most.
        for i in 0..30 {
            toggle_app(&mut eq, &format!("{i}.exe"));
        }
        assert_eq!(eq.apps.len(), eq::APPS_MAX);
        toggle_app(&mut eq, "discord.exe");
        assert_eq!(eq.apps.len(), eq::APPS_MAX - 1);
    }

    #[test]
    fn closed_apps_still_have_a_name() {
        assert_eq!(name_from_id("opera.exe"), "Opera");
        assert_eq!(name_from_id("élan"), "Élan");
        assert_eq!(name_from_id(""), "");
    }
}
