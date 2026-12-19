//! The equalizer (equalizer-view.tsx): on/off, what it changes (the music only, or everything on
//! the device), what state its audio engine is in, ten band sliders over the curve they make,
//! the preamp, and the presets, built-in and saved. Changes are applied a moment after the last
//! one and saved a second later, like everything else.

use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, Galley, Id, Key, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder,
    epaint::{RectShape, TessellationOptions, Tessellator},
    pos2,
    text::CCursorRange,
    vec2,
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
const PREAMP: usize = 10;

const EMERALD: Color32 = Color32::from_rgb(0x6e, 0xe7, 0xb7);
const AMBER: Color32 = Color32::from_rgb(0xfc, 0xd3, 0x4d);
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
    drag: Option<usize>,
    /// How far the preset chips are scrolled.
    scroll: f32,
    /// The curve fades back while the equalizer is off or not heard.
    dim: Option<Tween>,
    switch: Option<Tween>,
    /// The chips have been scrolled to the preset in use since the view opened.
    placed: bool,
}

impl State {
    /// The view was left: next time it opens, the preset in use is scrolled into view.
    pub fn left(&mut self) {
        self.placed = false;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Live,
    Muted,
    Warn,
    Busy,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    InstallCable,
    InstallApo,
    OpenEditor,
    Reapply,
    UseDevice,
}

struct Status {
    text: String,
    tone: Tone,
    action: Option<(&'static str, bool, Action)>,
}

/// Where the parts go, relative to the view's top-left.
struct Layout {
    header: Rect,
    target: Rect,
    status: Rect,
    status_text: Arc<Galley>,
    status_text_left: f32,
    action: Option<(Rect, Arc<Galley>)>,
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
    edge(at.x - fade.rect.left(), fade.left) * edge(fade.rect.right() - at.x, fade.right)
}

impl App {
    fn eq_status(&self) -> Status {
        let eq = &self.settings.eq;
        let music = &self.music_status;
        let apo = &self.apo_status;
        let status = |text: &str, tone: Tone, action: Option<(&'static str, bool, Action)>| Status { text: text.to_owned(), tone, action };
        match eq.target {
            EqTarget::Music => {
                if music.installing {
                    status("Setting up VB-CABLE. Allow it in the Windows prompts.", Tone::Busy, None)
                } else if let Some(error) = &music.error {
                    status(error, Tone::Warn, (!music.cable).then_some(("Try again", true, Action::InstallCable)))
                } else if !music.cable && music.restart_pending {
                    status("Restart Windows to finish setting up VB-CABLE.", Tone::Warn, None)
                } else if !music.cable {
                    status(
                        "One-time setup: installs VB-CABLE, a free virtual audio cable, so only your music is equalized.",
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
                } else if let Some(active) = &music.active {
                    status(&format!("Equalizing {active} only"), Tone::Live, None)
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
    fn eq_live(&self) -> bool {
        match self.settings.eq.target {
            EqTarget::Music => self.music_status.cable && self.music_status.error.is_none(),
            EqTarget::Device => self.apo_status.connected && self.apo_status.error.is_none(),
        }
    }

    fn eq_layout(&self, p: &Painter) -> Layout {
        let status = self.eq_status();
        let row = |y: f32, h: f32| Rect::from_min_size(pos2(12.0, y), vec2(INNER, h));
        let header = row(12.0, 36.0);
        let target = row(header.bottom() + 8.0, 34.0);
        let action = status.action.map(|(label, _, _)| paint::line(p, label, Style::new(11.5, Weight::Bold, 16.0)));
        let action_w = action.as_ref().map(|g| g.size().x + 20.0 + if status.action.is_some_and(|a| a.1) { 16.0 } else { 0.0 });
        let dot_w = if status.tone == Tone::Busy { 14.0 } else { 6.0 };
        let text_left = 12.0 + 4.0 + dot_w + 8.0;
        let text_right = 12.0 + INNER - action_w.map_or(0.0, |w| w + 8.0);
        let text = paint::wrapped(p, &status.text, Style::new(11.5, Weight::Semibold, 15.0), text_right - text_left, 2, Align::LEFT);
        let status_rect = row(target.bottom() + 6.0, text.size().y.max(28.0));
        let action = action.zip(action_w).map(|(galley, w)| {
            (Rect::from_min_size(pos2(12.0 + INNER - w, status_rect.center().y - 12.0), vec2(w, 24.0)), galley)
        });
        let eq_box = row(status_rect.bottom() + 8.0, BOX_HEIGHT);
        let preamp = Rect::from_min_size(pos2(16.0, eq_box.bottom() + 10.0), vec2(INNER - 8.0, 20.0));
        // The chips run the card's full width (-mx-3 px-3), scrolling under its edges.
        let chips = Rect::from_min_size(pos2(0.0, preamp.bottom() + 10.0), vec2(INNER + 24.0, 28.0));
        let height = chips.bottom() + 12.0;
        Layout { header, target, status: status_rect, status_text: text, status_text_left: text_left, action, eq_box, preamp, chips, height }
    }

    pub(super) fn eq_height(&self, p: &Painter) -> f32 {
        self.eq_layout(p).height
    }

    /// A change to the equalizer settings: shown at once, applied in a moment, saved later.
    fn edit_eq(&mut self, change: impl FnOnce(&mut EqSettings)) {
        let before = self.settings.eq.clone();
        change(&mut self.settings.eq);
        if self.settings.eq != before {
            self.eq_changed();
        }
    }

    pub(super) fn draw_eq_view(&mut self, ui: &Ui, p: &Painter, origin: Pos2, interactive: bool) {
        let now = self.now;
        let palette = self.palette;
        let layout = self.eq_layout(p);
        let at = |r: Rect| r.translate(origin.to_vec2());
        let status = self.eq_status();
        let enabled = self.settings.eq.enabled;

        // Header: back, title, reset, the switch.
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
        let flat = self.settings.eq.gains.iter().all(|g| *g == 0.0) && self.settings.eq.preamp == 0.0;
        if !flat {
            // Not in the Electron view: one click back to flat bands and no preamp.
            let reset = Rect::from_center_size(pos2(switch.left() - 8.0 - 14.0, header.center().y), vec2(28.0, 28.0));
            let button = self.button(ui, "eq-reset", reset, true, interactive);
            p.circle_filled(reset.center(), 14.0, white(if button.hovered { 0.18 } else { 0.10 }));
            paint::icon(p, Icon::RotateCcw, reset.center(), 14.0, white(0.9), 2.6);
            if button.clicked {
                self.edit_eq(|eq| {
                    eq.gains = [0.0; 10];
                    eq.preamp = 0.0;
                    eq.preset_id = "flat".into();
                });
            }
        }

        self.draw_target(ui, p, at(layout.target), interactive);
        self.draw_status(ui, p, &layout, origin, &status, interactive);

        // The bands over their curve.
        let eq_box = at(layout.eq_box);
        p.rect_filled(eq_box, 18.0, black(0.25));
        p.rect_stroke(eq_box, 18.0, Stroke::new(1.0, white(0.06)), StrokeKind::Inside);
        let area = Rect::from_min_size(pos2(eq_box.left() + BOX_PADDING_X, eq_box.top() + 12.0), vec2(INNER - BOX_PADDING_X * 2.0, SLIDER_AREA_HEIGHT));
        let dimmed = !enabled || !self.eq_live();
        let dim = self.eq_view.dim.get_or_insert_with(|| Tween::new(if dimmed { 0.35 } else { 1.0 }));
        dim.set(if dimmed { 0.35 } else { 1.0 }, now, 0.3, 0.0, anim::ease_out);
        let dim = *dim;
        self.tween_moving(&[dim]);
        let gains = if enabled { self.settings.eq.gains } else { [0.0; 10] };
        draw_curve(p, Rect::from_min_size(pos2(eq_box.left(), area.top()), vec2(INNER, SLIDER_AREA_HEIGHT)), &gains, palette.tint, dim.value(now));

        let gap = (area.width() - SLIDER_WIDTH) / 9.0;
        let mut bubble = None;
        for (index, freq) in eq::BANDS.iter().enumerate() {
            let x = area.left() + SLIDER_WIDTH / 2.0 + index as f32 * gap;
            let rect = Rect::from_center_size(pos2(x, area.center().y), vec2(SLIDER_WIDTH, area.height()));
            let value = self.settings.eq.gains[index];
            if let Some(changed) = self.range_slider(ui, p, rect, index, value, eq::MIN_DB, eq::MAX_DB, true, enabled, interactive, &mut bubble) {
                self.edit_eq(|eq| {
                    eq.gains[index] = changed;
                    eq.preset_id = "custom".into();
                });
            }
            let label = paint::line(p, &eq::format_band(*freq), Style::new(10.0, Weight::Bold, 15.0));
            paint::text(p, &label, pos2(x - label.size().x / 2.0, area.bottom() + 4.0), white(0.45), Fx::default());
        }

        // Preamp.
        let preamp = at(layout.preamp);
        let label = paint::line(p, "Preamp", Style::new(12.0, Weight::Bold, 18.0));
        paint::text(p, &label, pos2(preamp.left(), preamp.center().y - label.size().y / 2.0), white(0.7), Fx::default());
        let value_text = paint::line(p, &format_db(self.settings.eq.preamp), Style::new(11.5, Weight::Bold, 16.0));
        paint::text(p, &value_text, pos2(preamp.right() - value_text.size().x, preamp.center().y - value_text.size().y / 2.0), white(0.7), Fx::default());
        let slider = Rect::from_min_max(pos2(preamp.left() + label.size().x + 10.0, preamp.top()), pos2(preamp.right() - 52.0 - 10.0, preamp.bottom()));
        let value = self.settings.eq.preamp;
        if let Some(changed) = self.range_slider(ui, p, slider, PREAMP, value, eq::PREAMP_MIN_DB, eq::PREAMP_MAX_DB, false, enabled, interactive, &mut bubble) {
            self.edit_eq(|eq| eq.preamp = changed);
        }

        self.draw_chips(ui, p, at(layout.chips), interactive);

        // The value being dragged, over everything else.
        if let Some((anchor, text)) = bubble {
            let galley = paint::line(p, &text, Style::new(10.5, Weight::Bold, 14.0));
            let rect = Rect::from_min_size(pos2(anchor.x - galley.size().x / 2.0 - 6.0, anchor.y - galley.size().y - 4.0), galley.size() + vec2(12.0, 4.0));
            p.rect_filled(rect, 6.0, black(0.8));
            paint::text(p, &galley, rect.min + vec2(6.0, 2.0), white(1.0), Fx::default());
        }

        if status.tone == Tone::Busy && interactive {
            self.wake_in(1.0 / 30.0);
        }
        if let super::Source::Demo(demo) = &self.source
            && demo.setup_running()
        {
            self.wake_in(0.5);
        }
    }

    /// switch.tsx: the tint when on, the knob sliding over in 0.2 s.
    fn draw_switch(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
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

    /// "Music only" / "Everything".
    fn draw_target(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let palette = self.palette;
        p.rect_filled(rect, 17.0, black(0.25));
        p.rect_stroke(rect, 17.0, Stroke::new(1.0, white(0.06)), StrokeKind::Inside);
        let w = (rect.width() - 6.0 - 4.0) / 2.0;
        for (i, (target, label)) in [(EqTarget::Music, "Music only"), (EqTarget::Device, "Everything")].into_iter().enumerate() {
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

    fn draw_status(&mut self, ui: &Ui, p: &Painter, layout: &Layout, origin: Pos2, status: &Status, interactive: bool) {
        let row = layout.status.translate(origin.to_vec2());
        let cy = row.center().y;
        let dot = pos2(origin.x + 12.0 + 4.0, cy);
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
        let color = if status.tone == Tone::Warn { paint::with_alpha(AMBER_TEXT, 0.9) } else { white(0.65) };
        let text = &layout.status_text;
        paint::text(p, text, pos2(origin.x + layout.status_text_left, cy - text.size().y / 2.0), color, Fx::default());

        let Some(((rect, galley), (_, refresh, action))) = layout.action.as_ref().zip(status.action) else { return };
        let rect = rect.translate(origin.to_vec2());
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
    #[allow(clippy::too_many_arguments)]
    fn range_slider(
        &mut self,
        ui: &Ui,
        p: &Painter,
        rect: Rect,
        index: usize,
        value: f32,
        min: f32,
        max: f32,
        vertical: bool,
        enabled: bool,
        interactive: bool,
        bubble: &mut Option<(Pos2, String)>,
    ) -> Option<f32> {
        let palette = self.palette;
        let span = max - min;
        let ratio_of = |v: f32| (v.clamp(min, max) - min) / span;
        let track = if vertical {
            Rect::from_min_max(pos2(rect.center().x - 1.5, rect.top() + THUMB_RADIUS), pos2(rect.center().x + 1.5, rect.bottom() - THUMB_RADIUS))
        } else {
            Rect::from_min_max(pos2(rect.left() + THUMB_RADIUS, rect.center().y - 1.5), pos2(rect.right() - THUMB_RADIUS, rect.center().y + 1.5))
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
                self.eq_view.drag = Some(index);
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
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
            if enabled && hovered && !down {
                let wheel = super::wheel(ui);
                if wheel != 0.0 {
                    changed = Some(value + if wheel > 0.0 { STEP } else { -STEP });
                }
            }
        }
        let changed = changed.map(|v| v.clamp(min, max)).filter(|v| (v - value).abs() > 1e-4);
        let shown = changed.unwrap_or(value);
        let dragging = self.eq_view.drag == Some(index);

        p.rect_filled(track, 1.5, white(0.12));
        let (a, b) = (point(ratio_of(0.0)), point(ratio_of(shown)));
        let fill = Rect::from_two_pos(a, b).expand2(if vertical { vec2(1.5, 0.0) } else { vec2(0.0, 1.5) });
        p.rect_filled(fill, 1.5, if enabled { palette.tint } else { white(0.25) });
        let grow = self.spring(&format!("eq-thumb-{index}"), if enabled && (dragging || hovered) { 1.1 } else { 1.0 }, anim::PRESS);
        let thumb = point(ratio_of(shown));
        p.circle_filled(thumb + vec2(0.0, 1.0), 7.5 * grow, black(0.3));
        p.circle_filled(thumb, 7.0 * grow, white(if enabled { 1.0 } else { 0.45 }));
        if dragging {
            *bubble = Some((thumb - vec2(0.0, 8.0), format_db(shown)));
        }
        changed
    }

    /// The presets: Custom and Save while the bands match none, then the built-in ones and
    /// the saved ones (click to use, double-click a saved one to rename, x to delete).
    fn draw_chips(&mut self, ui: &Ui, p: &Painter, row: Rect, interactive: bool) {
        let palette = self.palette;
        let active = eq::matching_preset(&self.settings.eq);
        let style = Style::new(12.0, Weight::Bold, 16.0);
        let fade = Fade { rect: row, top: 0.0, bottom: 0.0, left: CHIPS_FADE_LEFT, right: CHIPS_FADE_RIGHT };
        let clip = p.with_clip_rect(row.intersect(p.clip_rect()));
        let editing_id = self.eq_view.editing.as_ref().map(|e| e.id.clone());

        enum Chip {
            Custom,
            Save,
            Field,
            Preset { id: String, name: String, removable: bool },
        }
        let mut chips = Vec::new();
        if active == "custom" {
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
        let content = widths.iter().sum::<f32>() + 6.0 * (widths.len().saturating_sub(1)) as f32;
        let max_scroll = (12.0 + content + 12.0 - row.width()).max(0.0);

        // Scrolling: the wheel turns into sideways movement over the row.
        let over = self.cursor.is_some_and(|c| row.contains(c));
        if interactive && over && self.eq_view.drag.is_none() {
            let delta = ui.input(|i| i.smooth_scroll_delta);
            let step = -(delta.y + delta.x);
            if step != 0.0 {
                self.eq_view.scroll += step;
                self.moving = true;
            }
        }
        // A name being typed stays in view, and so does the preset in use when the view opens.
        let mut x = 12.0;
        for (chip, w) in chips.iter().zip(&widths) {
            let in_use = matches!(chip, Chip::Preset { id, .. } if *id == active);
            if in_use && !self.eq_view.placed {
                let (left, right) = (x - 12.0, x + w + 12.0 + CHIPS_FADE_RIGHT - row.width());
                self.eq_view.scroll = self.eq_view.scroll.min(left).max(right);
            }
            if matches!(chip, Chip::Field) && self.eq_view.editing.as_ref().is_some_and(|e| !e.focused) {
                let (left, right) = (x - 12.0, x + w + 12.0 - row.width());
                self.eq_view.scroll = self.eq_view.scroll.min(left).max(right);
            }
            x += w + 6.0;
        }
        self.eq_view.placed = true;
        self.eq_view.scroll = self.eq_view.scroll.clamp(0.0, max_scroll);

        let mut x = row.left() + 12.0 - self.eq_view.scroll;
        let mut apply = None;
        let mut rename = None;
        let mut delete = None;
        let mut save = false;
        for (chip, w) in chips.iter().zip(&widths) {
            let rect = Rect::from_min_size(pos2(x, row.top()), vec2(*w, 28.0));
            x += w + 6.0;
            if rect.right() < row.left() || rect.left() > row.right() {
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
            let name = eq::default_preset_name(&self.settings.eq.user_presets);
            self.start_editing(NEW_PRESET.to_owned(), name);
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

    fn start_editing(&mut self, id: String, text: String) {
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

/// response-curve.tsx: a smooth line through the sliders' handles on their dB scale (a
/// monotone cubic, flat past the first and last band), over a tinted fill to the 0 dB line.
fn draw_curve(p: &Painter, rect: Rect, gains: &[f32; 10], tint: Color32, alpha: f32) {
    let edge = BOX_PADDING_X + SLIDER_WIDTH / 2.0;
    let travel = rect.height() - THUMB_RADIUS * 2.0;
    let to_y = |db: f32| rect.top() + THUMB_RADIUS + (1.0 - (db.clamp(eq::MIN_DB, eq::MAX_DB) - eq::MIN_DB) / (eq::MAX_DB - eq::MIN_DB)) * travel;
    let gap = (rect.width() - edge * 2.0) / 9.0;
    let xs: Vec<f32> = (0..10).map(|i| rect.left() + edge + i as f32 * gap).collect();
    let ys: Vec<f32> = gains.iter().map(|g| to_y(*g)).collect();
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

    let zero = to_y(0.0);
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
    p.add(Shape::line(points, Stroke::new(2.0, paint::with_alpha(tint, 0.9 * alpha))));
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
}
