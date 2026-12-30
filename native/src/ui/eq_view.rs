//! The equalizer (equalizer-view.tsx): on/off, what it changes (the music only, the apps picked, or
//! everything on the device), what state its audio engine is in, ten band sliders over the curve they make,
//! the preamp, and the presets, built-in and saved. Changes are applied a moment after the last
//! one and saved a second later, like everything else. The big view (`big_view`) draws the same
//! parts, larger.

use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, Galley, Id, Key, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder,
    epaint::{RectShape, TessellationOptions, Tessellator},
    pos2,
    text::CCursorRange,
    Vec2, vec2,
};

use super::anim::{self, Tween};
use super::fonts::{Weight, font};
use super::paint::{self, Fade, Fx, Icon, Style, black, white};
use super::{App, View};
use crate::eq;
use crate::model::{EqSettings, EqTarget, EqUserPreset};

/// The box the sliders sit in, and the sliders (equalizer-view.tsx).
const INNER: f32 = 296.0;
const BOX_PADDING_X: f32 = 8.0;
const SLIDER_WIDTH: f32 = 22.0;
const SLIDER_AREA_HEIGHT: f32 = 132.0;
const THUMB_RADIUS: f32 = 7.0;
const BOX_HEIGHT: f32 = 12.0 + SLIDER_AREA_HEIGHT + 4.0 + 15.0 + 6.0;
/// One click of a slider's wheel or one step of a drag (dB).
const STEP: f32 = 0.5;
/// The chips' row fades out over this much at each end (the CSS mask).
const CHIPS_FADE_LEFT: f32 = 12.0;
const CHIPS_FADE_RIGHT: f32 = 28.0;
/// The id of the preset being named while it's a new one.
const NEW_PRESET: &str = "new";
/// Index of the preamp among the sliders being dragged.
pub(super) const PREAMP: usize = 10;
pub(super) const CHIP_H: f32 = 28.0;
pub(super) const CHIP_GAP: f32 = 6.0;

const EMERALD: Color32 = Color32::from_rgb(0x6e, 0xe7, 0xb7);
pub(super) const AMBER: Color32 = Color32::from_rgb(0xfc, 0xd3, 0x4d);
const AMBER_TEXT: Color32 = Color32::from_rgb(0xfe, 0xf3, 0xc7);

/// A preset's name being typed, in place of its chip.
pub struct Editing {
    /// NEW_PRESET, or the user preset being renamed.
    id: String,
    text: String,
    /// The text field has been given the keyboard.
    focused: bool,
    /// The window had the keyboard at some point (losing it then means "clicked away").
    had_window_focus: bool,
}

#[derive(Default)]
pub struct State {
    pub editing: Option<Editing>,
    /// The band (or PREAMP) being dragged.
    pub drag: Option<usize>,
    /// How far its handle's middle is from where it was taken.
    grab: f32,
    /// How far the preset chips are scrolled (sideways in the card, up in the big view), and how
    /// far they can be.
    scroll: [f32; 2],
    scroll_max: [f32; 2],
    /// The curve fades back while the equalizer is off or not heard.
    dim: Option<Tween>,
    switch: Option<Tween>,
    /// The chips have been scrolled to the preset in use since the view opened.
    placed: [bool; 2],
}

impl State {
    /// The view was left: next time it opens, the preset in use is scrolled into view.
    pub fn left(&mut self) {
        self.placed = [false; 2];
    }

    /// Whether the big view's chips can still be scrolled this way (positive: down).
    pub fn chips_can_scroll(&self, points: f32) -> bool {
        if points > 0.0 { self.scroll[1] < self.scroll_max[1] - 0.5 } else { self.scroll[1] > 0.5 }
    }
}

/// Where the ten bands are drawn: the curve runs across all of `rect`, the first and last sliders
/// `edge` points inside it, and a handle fits at either end of the scale.
#[derive(Clone, Copy)]
pub(super) struct Bands {
    pub rect: Rect,
    pub edge: f32,
    /// A handle's radius.
    pub thumb: f32,
}

impl Bands {
    pub fn gap(&self) -> f32 {
        (self.rect.width() - self.edge * 2.0) / 9.0
    }

    pub fn x(&self, band: usize) -> f32 {
        self.rect.left() + self.edge + band as f32 * self.gap()
    }

    pub fn y(&self, db: f32) -> f32 {
        let travel = self.rect.height() - self.thumb * 2.0;
        self.rect.top() + self.thumb + (1.0 - (db.clamp(eq::MIN_DB, eq::MAX_DB) - eq::MIN_DB) / (eq::MAX_DB - eq::MIN_DB)) * travel
    }
}

/// A slider for one band or the preamp.
struct Slider {
    /// The band, or PREAMP.
    index: usize,
    rect: Rect,
    value: f32,
    min: f32,
    max: f32,
    vertical: bool,
    /// The handle's radius.
    thumb: f32,
    /// The wheel's turn, if it's for this one.
    wheel: f32,
    /// Says its value while it's hovered too, not only while it's dragged.
    talks: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tone {
    Live,
    Muted,
    Warn,
    Busy,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    InstallCable,
    InstallApo,
    OpenEditor,
    Reapply,
    UseDevice,
}

pub(super) struct Status {
    text: String,
    pub tone: Tone,
    action: Option<(&'static str, bool, Action)>,
}

/// The status laid out: a dot, the text and maybe a button.
pub(super) struct StatusLine {
    pub rect: Rect,
    text: Arc<Galley>,
    text_left: f32,
    action: Option<(Rect, Arc<Galley>)>,
}

impl StatusLine {
    /// From `at`, this wide. `hug`: no wider than it needs to be, the button right after the text.
    pub fn new(p: &Painter, status: &Status, at: Pos2, width: f32, hug: bool) -> StatusLine {
        let action = status.action.map(|(label, refresh, _)| {
            let galley = paint::line(p, label, Style::new(11.5, Weight::Bold, 16.0));
            (galley.size().x + 20.0 + if refresh { 16.0 } else { 0.0 }, galley)
        });
        let dot_w = if status.tone == Tone::Busy { 14.0 } else { 6.0 };
        let text_left = at.x + 4.0 + dot_w + 8.0;
        let button = action.as_ref().map_or(0.0, |(w, _)| w + 8.0);
        let text = paint::wrapped(p, &status.text, Style::new(11.5, Weight::Semibold, 15.0), at.x + width - button - text_left, 2, Align::LEFT);
        let width = if hug { (text_left - at.x + text.size().x + button).min(width) } else { width };
        let rect = Rect::from_min_size(at, vec2(width, text.size().y.max(28.0)));
        let action = action.map(|(w, galley)| (Rect::from_min_size(pos2(rect.right() - w, rect.center().y - 12.0), vec2(w, 24.0)), galley));
        StatusLine { rect, text, text_left, action }
    }
}

/// Where the parts go, relative to the view's top-left.
struct Layout {
    header: Rect,
    target: Rect,
    /// The apps picked, while those are equalized.
    apps: Option<Rect>,
    status: StatusLine,
    eq_box: Rect,
    preamp: Rect,
    chips: Rect,
    height: f32,
}

/// formatDb (lib/format.ts): "0 dB", "+3.5 dB", "−2.0 dB".
pub fn format_db(value: f32) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == 0.0 {
        "0 dB".to_owned()
    } else {
        format!("{}{:.1} dB", if rounded > 0.0 { '+' } else { '\u{2212}' }, rounded.abs())
    }
}

/// Rounded rects drawn with an alpha that fades towards the row's ends (the chips' CSS mask).
fn faded_rect(p: &Painter, rect: Rect, radius: f32, fill: Color32, stroke: Option<Stroke>, fade: &Fade) {
    let mut tessellator = Tessellator::new(p.pixels_per_point(), TessellationOptions::default(), [1, 1], Vec::new());
    let mut mesh = Mesh::default();
    let mut shape = RectShape::filled(rect, radius, fill);
    if let Some(stroke) = stroke {
        shape = RectShape::new(rect, radius, fill, stroke, StrokeKind::Inside);
    }
    tessellator.tessellate_rect(&shape, &mut mesh);
    for vertex in &mut mesh.vertices {
        vertex.color = vertex.color.gamma_multiply(fade_alpha(fade, vertex.pos));
    }
    p.add(Shape::mesh(mesh));
}

fn fade_alpha(fade: &Fade, at: Pos2) -> f32 {
    let edge = |d: f32, len: f32| if len <= 0.0 { 1.0 } else { (d / len).clamp(0.0, 1.0) };
    edge(at.x - fade.rect.left(), fade.left)
        * edge(fade.rect.right() - at.x, fade.right)
        * edge(at.y - fade.rect.top(), fade.top)
        * edge(fade.rect.bottom() - at.y, fade.bottom)
}

/// Where each chip goes, from the top-left: one after the other, in rows of this width (all in one
/// row without it).
fn chip_places(widths: &[f32], row_width: Option<f32>) -> Vec<Pos2> {
    let mut at = Pos2::ZERO;
    widths
        .iter()
        .map(|w| {
            if at.x > 0.0 && row_width.is_some_and(|row| at.x + w > row) {
                at = pos2(0.0, at.y + CHIP_H + CHIP_GAP);
            }
            let place = at;
            at.x += w + CHIP_GAP;
            place
        })
        .collect()
}

impl App {
    pub(super) fn eq_status(&self) -> Status {
        let eq = &self.settings.eq;
        let music = &self.music_status;
        let apo = &self.apo_status;
        let status = |text: &str, tone: Tone, action: Option<(&'static str, bool, Action)>| Status { text: text.to_owned(), tone, action };
        match eq.target {
            EqTarget::Music | EqTarget::Apps => {
                if music.installing {
                    status("Setting up VB-CABLE. Allow it in the Windows prompts.", Tone::Busy, None)
                } else if let Some(error) = &music.error {
                    status(error, Tone::Warn, (!music.cable).then_some(("Try again", true, Action::InstallCable)))
                } else if !music.cable && music.restart_pending {
                    status("Restart Windows to finish setting up VB-CABLE.", Tone::Warn, None)
                } else if !music.cable {
                    status(
                        if eq.target == EqTarget::Music {
                            "One-time setup: installs VB-CABLE, a free virtual audio cable, so only your music is equalized."
                        } else {
                            "One-time setup: installs VB-CABLE, a free virtual audio cable, so only the apps you pick are equalized."
                        },
                        Tone::Warn,
                        Some(("Set up", false, Action::InstallCable)),
                    )
                } else if !music.routing {
                    status(
                        "This Windows can't send one app to VB-CABLE.",
                        Tone::Warn,
                        Some(("Use Everything", false, Action::UseDevice)),
                    )
                } else if !eq.enabled {
                    status("Equalizer is off", Tone::Muted, None)
                } else if eq.target == EqTarget::Apps && eq.apps.is_empty() {
                    status("No apps are picked yet", Tone::Muted, None)
                } else if let Some(active) = &music.active {
                    let only = if eq.target == EqTarget::Music { " only" } else { "" };
                    status(&format!("Equalizing {active}{only}"), Tone::Live, None)
                } else if eq.target == EqTarget::Apps {
                    status("Ready. It equalizes the picked apps once they make a sound.", Tone::Muted, None)
                } else {
                    status("Ready. It equalizes the player shown here while it plays.", Tone::Muted, None)
                }
            }
            EqTarget::Device => {
                if apo.installing {
                    status("Setting up the equalizer. Follow the setup window and tick your speakers or headphones.", Tone::Busy, None)
                } else if let Some(error) = &apo.error {
                    let action = if apo.installed { ("Try again", true, Action::Reapply) } else { ("Try again", true, Action::InstallApo) };
                    status(error, Tone::Warn, Some(action))
                } else if !apo.installed {
                    status(
                        "One-time setup: installs the free audio engine that applies these bands.",
                        Tone::Warn,
                        Some(("Set up", false, Action::InstallApo)),
                    )
                } else if !apo.connected {
                    status("The equalizer is unlinked.", Tone::Muted, Some(("Open editor", false, Action::OpenEditor)))
                } else if apo.restart_pending {
                    status("Restart Windows to finish setting up the equalizer.", Tone::Warn, None)
                } else if eq.enabled {
                    status("Applied to everything you hear, voices in calls included", Tone::Live, None)
                } else {
                    status("Equalizer is off", Tone::Muted, None)
                }
            }
        }
    }

    /// The equalizer is actually heard (the curve is drawn bright).
    pub(super) fn eq_live(&self) -> bool {
        match self.settings.eq.target {
            EqTarget::Music | EqTarget::Apps => self.music_status.cable && self.music_status.error.is_none(),
            EqTarget::Device => self.apo_status.connected && self.apo_status.error.is_none(),
        }
    }

    fn eq_layout(&self, p: &Painter) -> Layout {
        let status = self.eq_status();
        let row = |y: f32, h: f32| Rect::from_min_size(pos2(12.0, y), vec2(INNER, h));
        let header = row(12.0, 36.0);
        let target = row(header.bottom() + 8.0, 34.0);
        let apps = (self.settings.eq.target == EqTarget::Apps).then(|| row(target.bottom() + 6.0, 30.0));
        let status = StatusLine::new(p, &status, pos2(12.0, apps.unwrap_or(target).bottom() + 6.0), INNER, false);
        let eq_box = row(status.rect.bottom() + 8.0, BOX_HEIGHT);
        let preamp = Rect::from_min_size(pos2(16.0, eq_box.bottom() + 10.0), vec2(INNER - 8.0, 20.0));
        // The chips run the card's full width (-mx-3 px-3), scrolling under its edges.
        let chips = Rect::from_min_size(pos2(0.0, preamp.bottom() + 10.0), vec2(INNER + 24.0, CHIP_H));
        let height = chips.bottom() + 12.0;
        Layout { header, target, apps, status, eq_box, preamp, chips, height }
    }

    pub(super) fn eq_height(&self, p: &Painter) -> f32 {
        self.eq_layout(p).height
    }

    /// A change to the equalizer settings: shown at once, applied in a moment, saved later.
    pub(super) fn edit_eq(&mut self, change: impl FnOnce(&mut EqSettings)) {
        let before = self.settings.eq.clone();
        change(&mut self.settings.eq);
        if self.settings.eq != before {
            self.eq_changed();
        }
    }

    pub(super) fn draw_eq_view(&mut self, ui: &Ui, p: &Painter, origin: Pos2, interactive: bool) {
        let layout = self.eq_layout(p);
        let at = |r: Rect| r.translate(origin.to_vec2());
        let status = self.eq_status();

        // Header: back, title, reset, the big view, the switch.
        let header = at(layout.header);
        let back = Rect::from_center_size(pos2(header.left() + 16.0, header.center().y), vec2(32.0, 32.0));
        let button = self.button(ui, "eq-back", back, true, interactive);
        p.circle_filled(back.center(), 16.0, white(if button.hovered { 0.18 } else { 0.10 }));
        paint::icon(p, Icon::ChevronLeft, back.center(), 18.0, white(1.0), 2.6);
        if button.clicked {
            self.finish_editing(true);
            self.view = View::Player;
        }
        let title = paint::line(p, "Equalizer", Style::new(15.0, Weight::Extrabold, 20.0).tracking(-0.01));
        paint::text(p, &title, pos2(back.right() + 8.0, header.center().y - title.size().y / 2.0), white(1.0), Fx::default());

        let switch = Rect::from_min_size(pos2(header.right() - 38.0, header.center().y - 11.0), vec2(38.0, 22.0));
        self.draw_switch(ui, p, switch, interactive);
        let expand = Rect::from_center_size(pos2(switch.left() - 8.0 - 14.0, header.center().y), vec2(28.0, 28.0));
        let button = self.button(ui, "eq-expand", expand, true, interactive);
        p.circle_filled(expand.center(), 14.0, white(if button.hovered { 0.18 } else { 0.10 }));
        paint::icon(p, Icon::Maximize, expand.center(), 13.0, white(0.9), 2.6);
        if button.clicked {
            self.view = View::Big;
        }
        if !self.eq_is_flat() {
            // Not in the Electron view: one click back to flat bands and no preamp.
            let reset = expand.translate(vec2(-36.0, 0.0));
            let button = self.button(ui, "eq-reset", reset, true, interactive);
            p.circle_filled(reset.center(), 14.0, white(if button.hovered { 0.18 } else { 0.10 }));
            paint::icon(p, Icon::RotateCcw, reset.center(), 14.0, white(0.9), 2.6);
            if button.clicked {
                self.flatten_eq();
            }
        }

        self.draw_target(ui, p, at(layout.target), interactive);
        if let Some(apps) = layout.apps {
            self.draw_picked(ui, p, at(apps), interactive);
        }
        self.draw_status(ui, p, &layout.status, origin.to_vec2(), &status, interactive);

        // The bands over their curve.
        let eq_box = at(layout.eq_box);
        self.draw_panel(p, eq_box, 18.0);
        let area = Rect::from_min_size(pos2(eq_box.left() + BOX_PADDING_X, eq_box.top() + 12.0), vec2(INNER - BOX_PADDING_X * 2.0, SLIDER_AREA_HEIGHT));
        let bands = Bands { rect: Rect::from_min_size(pos2(eq_box.left(), area.top()), vec2(INNER, SLIDER_AREA_HEIGHT)), edge: BOX_PADDING_X + SLIDER_WIDTH / 2.0, thumb: THUMB_RADIUS };
        self.draw_eq_curve(p, &bands);

        // In the card, the wheel always turns the slider under it.
        let wheel = super::wheel(ui);
        let mut bubble = None;
        for (index, freq) in eq::BANDS.iter().enumerate() {
            let x = bands.x(index);
            let rect = Rect::from_center_size(pos2(x, area.center().y), vec2(SLIDER_WIDTH, area.height()));
            self.band_slider(ui, p, &bands, index, rect, wheel, false, interactive, &mut bubble);
            let label = paint::line(p, &eq::format_band(*freq), Style::new(10.0, Weight::Bold, 15.0));
            paint::text(p, &label, pos2(x - label.size().x / 2.0, area.bottom() + 4.0), white(0.45), Fx::default());
        }

        self.draw_preamp(ui, p, at(layout.preamp), THUMB_RADIUS, wheel, interactive, &mut bubble);
        let chips = at(layout.chips);
        let over = self.cursor.is_some_and(|c| chips.contains(c));
        self.draw_chips(ui, p, chips, false, over, interactive);
        draw_bubble(p, bubble);
        self.wake_for_setup(&status, interactive);
    }

    /// While something is being set up: the spinner turns, and the demo's pretend setup ends by itself.
    pub(super) fn wake_for_setup(&mut self, status: &Status, interactive: bool) {
        if status.tone == Tone::Busy && interactive {
            self.wake_in(1.0 / 30.0);
        }
        if let super::Source::Demo(demo) = &self.source
            && demo.setup_running()
        {
            self.wake_in(0.5);
        }
    }

    pub(super) fn eq_is_flat(&self) -> bool {
        self.settings.eq.gains.iter().all(|g| *g == 0.0) && self.settings.eq.preamp == 0.0
    }

    pub(super) fn flatten_eq(&mut self) {
        self.edit_eq(|eq| {
            eq.gains = [0.0; 10];
            eq.preamp = 0.0;
            eq.preset_id = "flat".into();
        });
    }

    /// The curve behind the sliders, faded back while the equalizer is off or not heard.
    pub(super) fn draw_eq_curve(&mut self, p: &Painter, bands: &Bands) {
        let now = self.now;
        let enabled = self.settings.eq.enabled;
        let to = if enabled && self.eq_live() { 1.0 } else { 0.35 };
        let dim = self.eq_view.dim.get_or_insert_with(|| Tween::new(to));
        dim.set(to, now, 0.3, 0.0, anim::ease_out);
        let dim = *dim;
        self.tween_moving(&[dim]);
        let gains = if enabled { self.settings.eq.gains } else { [0.0; 10] };
        draw_curve(p, bands, &gains, self.palette.tint, dim.value(now));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn band_slider(
        &mut self,
        ui: &Ui,
        p: &Painter,
        bands: &Bands,
        index: usize,
        rect: Rect,
        wheel: f32,
        talks: bool,
        interactive: bool,
        bubble: &mut Option<(Pos2, String)>,
    ) {
        let value = self.settings.eq.gains[index];
        let slider = Slider { index, rect, value, min: eq::MIN_DB, max: eq::MAX_DB, vertical: true, thumb: bands.thumb, wheel, talks };
        if let Some(changed) = self.range_slider(ui, p, &slider, interactive, bubble) {
            self.edit_eq(|eq| {
                eq.gains[index] = changed;
                eq.preset_id = "custom".into();
            });
        }
    }

    /// "Preamp", its slider and its value, in one row.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_preamp(&mut self, ui: &Ui, p: &Painter, row: Rect, thumb: f32, wheel: f32, interactive: bool, bubble: &mut Option<(Pos2, String)>) {
        let value = self.settings.eq.preamp;
        let label = paint::line(p, "Preamp", Style::new(12.0, Weight::Bold, 18.0));
        paint::text(p, &label, pos2(row.left(), row.center().y - label.size().y / 2.0), white(0.7), Fx::default());
        let value_text = paint::line(p, &format_db(value), Style::new(11.5, Weight::Bold, 16.0));
        paint::text(p, &value_text, pos2(row.right() - value_text.size().x, row.center().y - value_text.size().y / 2.0), white(0.7), Fx::default());
        let rect = Rect::from_min_max(pos2(row.left() + label.size().x + 10.0, row.top()), pos2(row.right() - 52.0 - 10.0, row.bottom()));
        let slider = Slider { index: PREAMP, rect, value, min: eq::PREAMP_MIN_DB, max: eq::PREAMP_MAX_DB, vertical: false, thumb, wheel, talks: false };
        if let Some(changed) = self.range_slider(ui, p, &slider, interactive, bubble) {
            self.edit_eq(|eq| eq.preamp = changed);
        }
    }

    /// The card's line of the apps picked; it opens the big view, where they're chosen.
    fn draw_picked(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        self.look_at_apps();
        let picked = self.settings.eq.apps.clone();
        let button = self.button(ui, "eq-picked", rect, true, interactive);
        p.rect_filled(rect, 15.0, white(if button.hovered { 0.14 } else { 0.08 }));
        let style = Style::new(12.0, Weight::Bold, 16.0);
        let y = rect.center().y;
        if picked.is_empty() {
            let text = paint::line(p, "Pick apps", style);
            let left = rect.center().x - (text.size().x + 19.0) / 2.0;
            paint::icon(p, Icon::Plus, pos2(left + 7.0, y), 14.0, white(0.85), 2.8);
            paint::text(p, &text, pos2(left + 19.0, y - text.size().y / 2.0), white(0.9), Fx::default());
        } else {
            let mut x = rect.left() + 8.0;
            for id in picked.iter().take(4) {
                let icon = Rect::from_min_size(pos2(x, y - 9.0), vec2(18.0, 18.0));
                self.draw_app_icon(p, icon, id, 1.0);
                x += 21.0;
            }
            let names: Vec<String> = picked.iter().map(|id| self.app_name(id)).collect();
            let text = paint::truncated(p, &names.join(", "), style, rect.right() - 28.0 - (x + 4.0), Align::LEFT);
            paint::text(p, &text, pos2(x + 4.0, y - text.size().y / 2.0), white(0.9), Fx::default());
            paint::icon(p, Icon::ChevronRight, pos2(rect.right() - 15.0, y), 14.0, white(0.6), 2.6);
        }
        if button.clicked {
            self.view = View::Big;
        }
    }

    /// switch.tsx: the tint when on, the knob sliding over in 0.2 s.
    pub(super) fn draw_switch(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let now = self.now;
        let on = self.settings.eq.enabled;
        let tween = self.eq_view.switch.get_or_insert_with(|| Tween::new(if on { 1.0 } else { 0.0 }));
        tween.set(if on { 1.0 } else { 0.0 }, now, 0.2, 0.0, anim::ease_out);
        let tween = *tween;
        self.tween_moving(&[tween]);
        let t = tween.value(now);
        let button = self.button(ui, "eq-switch", rect, true, interactive);
        let palette = self.palette;
        p.rect_filled(rect, 11.0, white(0.18).lerp_to_gamma(palette.tint, t));
        let knob = pos2(rect.left() + 3.0 + 8.0 + 16.0 * t, rect.center().y);
        p.circle_filled(knob + vec2(0.0, 1.0), 8.5, black(0.18));
        p.circle_filled(knob, 8.0, Color32::WHITE.lerp_to_gamma(palette.tint_ink, t));
        if button.clicked {
            self.edit_eq(|eq| eq.enabled = !on);
        }
    }

    /// "Music only" / "Apps" / "Everything".
    pub(super) fn draw_target(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let palette = self.palette;
        self.draw_panel(p, rect, 17.0);
        let w = (rect.width() - 6.0 - 8.0) / 3.0;
        let targets = [(EqTarget::Music, "Music only"), (EqTarget::Apps, "Apps"), (EqTarget::Device, "Everything")];
        for (i, (target, label)) in targets.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.left() + 3.0 + i as f32 * (w + 4.0), rect.top() + 3.0), vec2(w, 28.0));
            let selected = self.settings.eq.target == target;
            self.no_drag.push(r);
            let (hovered, clicked) = if interactive {
                let response = ui.interact(r, Id::unique(("eq-target", i)), Sense::click());
                (response.hovered() && self.hovered, response.clicked())
            } else {
                (false, false)
            };
            let ink = if selected {
                p.rect_filled(r, 14.0, palette.tint);
                palette.tint_ink
            } else {
                if hovered {
                    p.rect_filled(r, 14.0, white(0.10));
                }
                white(if hovered { 1.0 } else { 0.7 })
            };
            let galley = paint::line(p, label, Style::new(12.0, Weight::Bold, 16.0));
            paint::text(p, &galley, r.center() - galley.size() / 2.0, ink, Fx::default());
            if clicked && !selected {
                self.edit_eq(|eq| eq.target = target);
            }
        }
    }

    pub(super) fn draw_status(&mut self, ui: &Ui, p: &Painter, line: &StatusLine, origin: Vec2, status: &Status, interactive: bool) {
        let row = line.rect.translate(origin);
        let cy = row.center().y;
        let dot = pos2(row.left() + 4.0, cy);
        match status.tone {
            Tone::Busy => {
                let angle = (self.now % 1.0) as f32 * std::f32::consts::TAU;
                paint::spinner(p, dot + vec2(7.0, 0.0), 14.0, white(0.8), 2.6, angle);
            }
            Tone::Live => {
                p.circle_filled(dot + vec2(3.0, 0.0), 6.0, paint::with_alpha(EMERALD, 0.18));
                p.circle_filled(dot + vec2(3.0, 0.0), 3.0, EMERALD);
            }
            Tone::Warn => {
                p.circle_filled(dot + vec2(3.0, 0.0), 3.0, AMBER);
            }
            Tone::Muted => {
                p.circle_filled(dot + vec2(3.0, 0.0), 3.0, white(0.35));
            }
        }
        let color = if status.tone == Tone::Warn { paint::with_alpha(paint::readable(AMBER_TEXT), 0.9) } else { white(0.65) };
        let text = &line.text;
        paint::text(p, text, pos2(origin.x + line.text_left, cy - text.size().y / 2.0), color, Fx::default());

        let Some(((rect, galley), (_, refresh, action))) = line.action.as_ref().zip(status.action) else { return };
        let rect = rect.translate(origin);
        let button = self.button(ui, "eq-status-action", rect, true, interactive);
        p.rect_filled(rect, 12.0, white(if button.hovered { 0.20 } else { 0.12 }));
        let mut x = rect.left() + 10.0;
        if refresh {
            paint::icon(p, Icon::RefreshCw, pos2(x + 6.0, rect.center().y), 12.0, white(1.0), 2.6);
            x += 16.0;
        }
        paint::text(p, galley, pos2(x, rect.center().y - galley.size().y / 2.0), white(1.0), Fx::default());
        if button.clicked {
            match action {
                Action::InstallCable => self.source.install_cable(),
                Action::InstallApo => self.source.install_apo(),
                Action::OpenEditor => self.source.open_apo_editor(),
                Action::Reapply => self.source.apply_eq(&self.settings.eq),
                Action::UseDevice => self.edit_eq(|eq| eq.target = EqTarget::Device),
            }
        }
    }

    /// range-slider.tsx: a thin track with a fill from 0 and a round thumb; drag, wheel, or
    /// double-click for 0. Returns the new value when it changed.
    fn range_slider(&mut self, ui: &Ui, p: &Painter, slider: &Slider, interactive: bool, bubble: &mut Option<(Pos2, String)>) -> Option<f32> {
        let &Slider { index, rect, value, min, max, vertical, thumb: radius, wheel, talks } = slider;
        let enabled = self.settings.eq.enabled;
        let palette = self.palette;
        let span = max - min;
        let ratio_of = |v: f32| (v.clamp(min, max) - min) / span;
        // Half the track's thickness: 1.5 in the card.
        let half = radius * 1.5 / THUMB_RADIUS;
        let track = if vertical {
            Rect::from_min_max(pos2(rect.center().x - half, rect.top() + radius), pos2(rect.center().x + half, rect.bottom() - radius))
        } else {
            Rect::from_min_max(pos2(rect.left() + radius, rect.center().y - half), pos2(rect.right() - radius, rect.center().y + half))
        };
        let point = |ratio: f32| if vertical { pos2(track.center().x, track.bottom() - track.height() * ratio) } else { pos2(track.left() + track.width() * ratio, track.center().y) };

        let mut changed = None;
        let mut hovered = false;
        self.no_drag.push(rect);
        if interactive {
            let response = ui.interact(rect, Id::unique(("eq-slider", index)), Sense::click_and_drag());
            hovered = response.hovered() && self.hovered;
            let down = response.is_pointer_button_down_on();
            if enabled && down {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    if self.eq_view.drag != Some(index) {
                        self.eq_view.drag = Some(index);
                        // Taken by its handle, it doesn't jump to the pointer.
                        let off = point(ratio_of(value)) - pos;
                        let off = if vertical { off.y } else { off.x };
                        self.eq_view.grab = if off.abs() <= radius + 2.0 { off } else { 0.0 };
                    }
                    let pos = pos + Vec2::splat(self.eq_view.grab);
                    let r = if vertical { 1.0 - (pos.y - track.top()) / track.height() } else { (pos.x - track.left()) / track.width() };
                    let raw = min + r.clamp(0.0, 1.0) * span;
                    changed = Some((raw / STEP).round() * STEP);
                }
            } else if self.eq_view.drag == Some(index) {
                self.eq_view.drag = None;
            }
            if enabled && response.double_clicked() {
                changed = Some(0.0);
            }
            if enabled && hovered && !down && wheel != 0.0 {
                changed = Some(value + if wheel > 0.0 { STEP } else { -STEP });
            }
        }
        let changed = changed.map(|v| v.clamp(min, max)).filter(|v| (v - value).abs() > 1e-4);
        let shown = changed.unwrap_or(value);
        let dragging = self.eq_view.drag == Some(index);

        p.rect_filled(track, half, white(0.12));
        let (a, b) = (point(ratio_of(0.0)), point(ratio_of(shown)));
        let fill = Rect::from_two_pos(a, b).expand2(if vertical { vec2(half, 0.0) } else { vec2(0.0, half) });
        p.rect_filled(fill, half, if enabled { palette.tint } else { white(0.25) });
        let grow = self.spring(&format!("eq-thumb-{index}"), if enabled && (dragging || hovered) { 1.1 } else { 1.0 }, anim::PRESS);
        let thumb = point(ratio_of(shown));
        p.circle_filled(thumb + vec2(0.0, 1.0), (radius + 0.5) * grow, black(0.3));
        p.circle_filled(thumb, radius * grow, white(if enabled { 1.0 } else { 0.45 }));
        if dragging || (talks && enabled && hovered && self.eq_view.drag.is_none()) {
            *bubble = Some((thumb - vec2(0.0, radius + 1.0), format_db(shown)));
        }
        changed
    }

    /// The presets: Custom and Save while the bands match none, then the built-in ones and
    /// the saved ones (click to use, double-click a saved one to rename, x to delete). In one row,
    /// or `wrapped` into several (the big view, which has a Save button of its own). `wheel`: they
    /// take the mouse wheel.
    pub(super) fn draw_chips(&mut self, ui: &Ui, p: &Painter, row: Rect, wrapped: bool, wheel: bool, interactive: bool) {
        let palette = self.palette;
        let active = eq::matching_preset(&self.settings.eq);
        let style = Style::new(12.0, Weight::Bold, 16.0);
        let way = wrapped as usize;
        let fade = if wrapped {
            // Only towards what's scrolled out of sight.
            let (above, below) = (self.eq_view.scroll[way], self.eq_view.scroll_max[way] - self.eq_view.scroll[way]);
            Fade { rect: row, top: above.clamp(0.0, 10.0), bottom: below.clamp(0.0, 10.0), left: 0.0, right: 0.0 }
        } else {
            Fade { rect: row, top: 0.0, bottom: 0.0, left: CHIPS_FADE_LEFT, right: CHIPS_FADE_RIGHT }
        };
        let clip = p.with_clip_rect(row.intersect(p.clip_rect()));
        let editing_id = self.eq_view.editing.as_ref().map(|e| e.id.clone());

        enum Chip {
            Custom,
            Save,
            Field,
            Preset { id: String, name: String, removable: bool },
        }
        let mut chips = Vec::new();
        if active == "custom" && !wrapped {
            chips.push(Chip::Custom);
            if editing_id.as_deref() == Some(NEW_PRESET) {
                chips.push(Chip::Field);
            } else if self.settings.eq.user_presets.len() < eq::USER_PRESETS_MAX {
                // Past the most that are kept, Save would only lose one on the next start.
                chips.push(Chip::Save);
            }
        }
        for preset in eq::PRESETS {
            chips.push(Chip::Preset { id: preset.id.to_owned(), name: preset.name.to_owned(), removable: false });
        }
        for preset in &self.settings.eq.user_presets {
            if editing_id.as_deref() == Some(preset.id.as_str()) {
                chips.push(Chip::Field);
            } else {
                chips.push(Chip::Preset { id: preset.id.clone(), name: preset.name.clone(), removable: true });
            }
        }
        if wrapped && editing_id.as_deref() == Some(NEW_PRESET) {
            chips.push(Chip::Field);
        }

        let ch = paint::line(p, "0", style).size().x;
        let field_w = self.eq_view.editing.as_ref().map_or(0.0, |e| (e.text.chars().count() + 1).clamp(6, 22) as f32 * ch + 24.0);
        let widths: Vec<f32> = chips
            .iter()
            .map(|chip| match chip {
                Chip::Custom => paint::line(p, "Custom", style).size().x + 24.0,
                Chip::Save => paint::line(p, "Save", style).size().x + 10.0 + 14.0 + 4.0 + 10.0,
                Chip::Field => field_w,
                Chip::Preset { name, removable, .. } => {
                    paint::truncated(p, name, style, 150.0, Align::LEFT).size().x + if *removable { 40.0 } else { 24.0 }
                }
            })
            .collect();
        // The one row has some room at its ends, which fade out.
        let pad = if wrapped { 0.0 } else { 12.0 };
        let places = chip_places(&widths, wrapped.then_some(row.width()));
        let end = places.iter().zip(&widths).fold(Vec2::ZERO, |end, (at, w)| end.max(at.to_vec2() + vec2(*w, CHIP_H)));
        let max_scroll = if wrapped { end.y - row.height() } else { pad + end.x + pad - row.width() }.max(0.0);

        // Scrolling: in the one row, the wheel turns into sideways movement.
        if interactive && wheel && self.eq_view.drag.is_none() {
            let delta = ui.input(|i| i.smooth_scroll_delta);
            let step = -(delta.y + delta.x);
            if step != 0.0 {
                self.eq_view.scroll[way] += step;
                self.moving = true;
            }
        }
        // A name being typed stays in view, and so does the preset in use when the view opens.
        let mut scroll = self.eq_view.scroll[way];
        for ((chip, w), at) in chips.iter().zip(&widths).zip(&places) {
            let in_use = matches!(chip, Chip::Preset { id, .. } if *id == active) && !self.eq_view.placed[way];
            let naming = matches!(chip, Chip::Field) && self.eq_view.editing.as_ref().is_some_and(|e| !e.focused);
            if in_use || naming {
                let (first, last) = if wrapped {
                    (at.y, at.y + CHIP_H - row.height())
                } else {
                    (at.x, at.x + w + pad * 2.0 + if in_use { CHIPS_FADE_RIGHT } else { 0.0 } - row.width())
                };
                scroll = scroll.min(first).max(last);
            }
        }
        self.eq_view.placed[way] = true;
        let scroll = scroll.clamp(0.0, max_scroll);
        self.eq_view.scroll[way] = scroll;
        self.eq_view.scroll_max[way] = max_scroll;

        let start = row.min + if wrapped { vec2(0.0, -scroll) } else { vec2(pad - scroll, 0.0) };
        let mut apply = None;
        let mut rename = None;
        let mut delete = None;
        let mut save = false;
        for ((chip, w), at) in chips.iter().zip(&widths).zip(&places) {
            let rect = Rect::from_min_size(start + at.to_vec2(), vec2(*w, CHIP_H));
            if !rect.intersects(row) {
                if matches!(chip, Chip::Field) {
                    self.draw_name_field(ui, &clip, rect, row, &fade, interactive);
                }
                continue;
            }
            let visible = rect.intersect(row);
            let fx = Fx { fade: Some(fade), ..Fx::default() };
            match chip {
                Chip::Custom => {
                    faded_rect(&clip, rect, 14.0, palette.tint, None, &fade);
                    let g = paint::line(p, "Custom", style);
                    paint::text(&clip, &g, rect.center() - g.size() / 2.0, palette.tint_ink, fx);
                }
                Chip::Save => {
                    self.no_drag.push(visible);
                    let hovered = interactive && {
                        let response = ui.interact(visible, Id::unique("eq-save"), Sense::click());
                        save = response.clicked();
                        response.hovered() && self.hovered
                    };
                    faded_rect(&clip, rect, 14.0, white(if hovered { 0.16 } else { 0.10 }), None, &fade);
                    let a = fade_alpha(&fade, rect.center());
                    paint::icon(&clip, Icon::Plus, pos2(rect.left() + 10.0 + 7.0, rect.center().y), 14.0, white(0.85 * a), 2.8);
                    let g = paint::line(p, "Save", style);
                    paint::text(&clip, &g, pos2(rect.left() + 10.0 + 14.0 + 4.0, rect.center().y - g.size().y / 2.0), white(0.85), fx);
                }
                Chip::Field => self.draw_name_field(ui, &clip, rect, row, &fade, interactive),
                Chip::Preset { id, name, removable } => {
                    let selected = *id == active;
                    let close = Rect::from_min_size(pos2(rect.right() - 4.0 - 20.0, rect.top() + 4.0), vec2(20.0, 20.0));
                    let mut hovered = false;
                    let mut close_hovered = false;
                    self.no_drag.push(visible);
                    if interactive {
                        if *removable {
                            let response = ui.interact(close.intersect(row), Id::unique(("eq-delete", id.as_str())), Sense::click());
                            close_hovered = response.hovered() && self.hovered;
                            if response.clicked() {
                                delete = Some(id.clone());
                            }
                        }
                        let response = ui.interact(visible, Id::unique(("eq-preset", id.as_str())), Sense::click());
                        hovered = response.hovered() && self.hovered && !close_hovered;
                        if response.clicked() && !close_hovered {
                            apply = Some(id.clone());
                        }
                        if *removable && response.double_clicked() && !close_hovered {
                            rename = Some((id.clone(), name.clone()));
                        }
                    }
                    let (fill, ink) = if selected {
                        (palette.tint, palette.tint_ink)
                    } else {
                        (white(if hovered { 0.16 } else { 0.10 }), white(if hovered { 1.0 } else { 0.8 }))
                    };
                    faded_rect(&clip, rect, 14.0, fill, None, &fade);
                    let g = paint::truncated(p, name, style, 150.0, Align::LEFT);
                    paint::text(&clip, &g, pos2(rect.left() + 12.0, rect.center().y - g.size().y / 2.0), ink, fx);
                    if *removable {
                        let a = fade_alpha(&fade, close.center());
                        if close_hovered {
                            clip.circle_filled(close.center(), 10.0, black(0.2 * a));
                        }
                        let color = if selected { palette.tint_ink } else { white(1.0) };
                        paint::icon(&clip, Icon::X, close.center(), 12.0, paint::with_alpha(color, if close_hovered { 1.0 } else { 0.6 } * a), 3.0);
                    }
                }
            }
        }

        if save {
            self.name_new_preset();
        }
        if let Some((id, name)) = rename {
            self.start_editing(id, name);
        }
        if let Some(id) = apply {
            self.edit_eq(|eq| {
                let gains = eq::PRESETS.iter().find(|p| p.id == id).map(|p| p.gains).or_else(|| eq.user_presets.iter().find(|p| p.id == id).map(|p| p.gains));
                if let Some(gains) = gains {
                    eq.gains = gains;
                    eq.preset_id = id;
                    eq.enabled = true;
                }
            });
        }
        if let Some(id) = delete {
            self.edit_eq(|eq| {
                eq.user_presets.retain(|p| p.id != id);
                if eq.preset_id == id {
                    eq.preset_id = "custom".into();
                }
            });
        }
    }

    /// These bands as a preset of the user's own, once it has a name.
    pub(super) fn name_new_preset(&mut self) {
        let name = eq::default_preset_name(&self.settings.eq.user_presets);
        self.start_editing(NEW_PRESET.to_owned(), name);
    }

    pub(super) fn start_editing(&mut self, id: String, text: String) {
        self.finish_editing(true);
        self.eq_view.editing = Some(Editing { id, text, focused: false, had_window_focus: false });
        if let Some(window) = self.window {
            window.set_typing(true);
        }
    }

    /// Ends the typing: `keep` saves the name (a new preset, or the new name), otherwise things
    /// stay as they were.
    pub(super) fn finish_editing(&mut self, keep: bool) {
        let Some(editing) = self.eq_view.editing.take() else { return };
        if let Some(window) = self.window {
            window.set_typing(false);
        }
        if !keep {
            return;
        }
        if editing.id == NEW_PRESET {
            let fallback = eq::default_preset_name(&self.settings.eq.user_presets);
            let name = eq::tidy_preset_name(&editing.text, &fallback);
            let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
            let id = format!("user-{millis:x}");
            self.edit_eq(|eq| {
                eq.user_presets.push(EqUserPreset { id: id.clone(), name, gains: eq.gains });
                eq.preset_id = id;
            });
        } else {
            self.edit_eq(|eq| {
                if let Some(preset) = eq.user_presets.iter_mut().find(|p| p.id == editing.id) {
                    preset.name = eq::tidy_preset_name(&editing.text, &preset.name);
                }
            });
        }
    }

    /// The name being typed: Enter or clicking away keeps it, Escape leaves things as they were.
    fn draw_name_field(&mut self, ui: &Ui, p: &Painter, rect: Rect, row: Rect, fade: &Fade, interactive: bool) {
        let Some(editing) = self.eq_view.editing.as_mut() else { return };
        faded_rect(p, rect, 14.0, white(0.14), Some(Stroke::new(1.0, white(0.4))), fade);
        self.no_drag.push(rect.intersect(row));
        if !interactive {
            let g = paint::line(p, &editing.text, Style::new(12.0, Weight::Bold, 16.0));
            paint::text(p, &g, pos2(rect.left() + 12.0, rect.center().y - g.size().y / 2.0), white(1.0), Fx::default());
            return;
        }
        let id = Id::unique("eq-preset-name");
        let builder = UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 5.0))).layer_id(ui.layer_id());
        let mut child = Ui::new(ui.ctx().clone(), Id::unique("eq-preset-name-row"), builder);
        child.set_clip_rect(row.intersect(p.clip_rect()));
        let edit = egui::TextEdit::singleline(&mut editing.text)
            .id(id)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .font(font(12.0, Weight::Bold))
            .text_color(white(1.0))
            .hint_text("Name")
            .char_limit(eq::PRESET_NAME_MAX)
            .desired_width(rect.width() - 24.0);
        let response = child.add(edit);
        let ctx = ui.ctx().clone();
        if !editing.focused {
            editing.focused = true;
            response.request_focus();
            if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
                state.cursor.set_char_range(Some(CCursorRange::select_all_str(&editing.text)));
                state.store(&ctx, id);
            } else {
                let mut state = egui::text_edit::TextEditState::default();
                state.cursor.set_char_range(Some(CCursorRange::select_all_str(&editing.text)));
                state.store(&ctx, id);
            }
            self.moving = true;
            return;
        }
        let window_focused = ctx.input(|i| i.focused);
        editing.had_window_focus |= window_focused;
        let clicked_away = editing.had_window_focus && !window_focused;
        let (escape, enter) = ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
        if escape {
            self.finish_editing(false);
        } else if enter || response.lost_focus() || clicked_away {
            self.finish_editing(true);
        }
        // The text cursor blinks.
        if self.eq_view.editing.is_some() {
            self.wake_in(0.5);
        }
    }
}

/// A slider's value, over everything else.
pub(super) fn draw_bubble(p: &Painter, bubble: Option<(Pos2, String)>) {
    let Some((anchor, text)) = bubble else { return };
    let galley = paint::line(p, &text, Style::new(10.5, Weight::Bold, 14.0));
    let rect = Rect::from_min_size(pos2(anchor.x - galley.size().x / 2.0 - 6.0, anchor.y - galley.size().y - 4.0), galley.size() + vec2(12.0, 4.0));
    p.rect_filled(rect, 6.0, black(0.8));
    paint::text(p, &galley, rect.min + vec2(6.0, 2.0), white(1.0), Fx::default());
}

/// response-curve.tsx: a smooth line through the sliders' handles on their dB scale (a
/// monotone cubic, flat past the first and last band), over a tinted fill to the 0 dB line.
fn draw_curve(p: &Painter, bands: &Bands, gains: &[f32; 10], tint: Color32, alpha: f32) {
    let rect = bands.rect;
    let gap = bands.gap();
    let xs: Vec<f32> = (0..10).map(|i| bands.x(i)).collect();
    let ys: Vec<f32> = gains.iter().map(|g| bands.y(*g)).collect();
    let slopes = eq::monotone_slopes(&ys, gap);

    // The curve as points: flat in, a cubic between each pair of handles, flat out.
    let mut points = vec![pos2(rect.left(), ys[0])];
    for i in 0..9 {
        let third = gap / 3.0;
        let (p0, p3) = (pos2(xs[i], ys[i]), pos2(xs[i + 1], ys[i + 1]));
        let p1 = pos2(xs[i] + third, ys[i] + slopes[i] * third);
        let p2 = pos2(xs[i + 1] - third, ys[i + 1] - slopes[i + 1] * third);
        for s in 0..12 {
            let t = s as f32 / 12.0;
            let u = 1.0 - t;
            let at = p0.to_vec2() * u * u * u + p1.to_vec2() * 3.0 * u * u * t + p2.to_vec2() * 3.0 * u * t * t + p3.to_vec2() * t * t * t;
            points.push(at.to_pos2());
        }
    }
    points.push(pos2(xs[9], ys[9]));
    points.push(pos2(rect.right(), ys[9]));

    let zero = bands.y(0.0);
    // The dashed 0 dB line.
    let dash = Stroke::new(1.0, white(0.14 * alpha));
    let mut x = rect.left();
    while x < rect.right() {
        p.line_segment([pos2(x, zero), pos2((x + 2.0).min(rect.right()), zero)], dash);
        x += 6.0;
    }

    // The fill: the SVG's gradient runs over the filled area's height, strong at its top and
    // bottom (0.32) and faint in its middle (0.06).
    let top = points.iter().map(|p| p.y).fold(zero, f32::min);
    let bottom = points.iter().map(|p| p.y).fold(zero, f32::max);
    if bottom - top > 0.5 {
        let middle = (top + bottom) / 2.0;
        let shade = |y: f32| {
            let t = ((y - top) / (bottom - top)).clamp(0.0, 1.0);
            paint::with_alpha(tint, (0.06 + 0.26 * (2.0 * t - 1.0).abs()) * alpha)
        };
        let mut mesh = Mesh::default();
        for (i, point) in points.iter().enumerate() {
            let mid = middle.clamp(point.y.min(zero), point.y.max(zero));
            for y in [point.y, mid, zero] {
                mesh.colored_vertex(pos2(point.x, y), shade(y));
            }
            if i > 0 {
                let (a, b) = ((i as u32 - 1) * 3, i as u32 * 3);
                for k in 0..2 {
                    mesh.add_triangle(a + k, b + k, b + k + 1);
                    mesh.add_triangle(a + k, b + k + 1, a + k + 1);
                }
            }
        }
        p.add(Shape::mesh(mesh));
    }
    p.add(Shape::line(points, Stroke::new(2.0 * bands.thumb / THUMB_RADIUS, paint::with_alpha(tint, 0.9 * alpha))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_text() {
        assert_eq!(format_db(0.0), "0 dB");
        assert_eq!(format_db(0.04), "0 dB");
        assert_eq!(format_db(3.5), "+3.5 dB");
        assert_eq!(format_db(-2.0), "\u{2212}2.0 dB");
    }

    #[test]
    fn chips_go_on_in_the_next_row() {
        let widths = [60.0, 60.0, 60.0, 300.0, 10.0];
        assert_eq!(chip_places(&widths, None).last(), Some(&pos2(504.0, 0.0)));
        // Two fit in a row; one wider than a row still gets a row of its own.
        let wrapped = chip_places(&widths, Some(150.0));
        assert_eq!(wrapped, [pos2(0.0, 0.0), pos2(66.0, 0.0), pos2(0.0, 34.0), pos2(0.0, 68.0), pos2(0.0, 102.0)]);
    }

    #[test]
    fn bands_run_from_edge_to_edge() {
        let bands = Bands { rect: Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 100.0)), edge: 10.0, thumb: 5.0 };
        assert_eq!((bands.x(0), bands.x(9)), (20.0, 200.0));
        assert_eq!((bands.y(eq::MAX_DB), bands.y(0.0), bands.y(-99.0)), (25.0, 70.0, 115.0));
    }
}
