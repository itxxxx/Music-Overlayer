//! The player's volume (volume-control.tsx on slider.tsx): the speaker on the left mutes, the
//! level shows above the slider while it's hovered or dragged, and the slider grows a little
//! under the pointer and stretches when pulled past an end. Up to 100% it's the player's own
//! level in the Windows mixer; above, when the overlay can boost the player, the player stays at
//! 100% and the overlay adds the rest (up to 200%, saved per player).

use std::collections::HashMap;

use eframe::egui::{Color32, CornerRadius, Id, Painter, Rect, Sense, Ui, pos2, vec2};

use super::anim::{self, Spring};
use super::fonts::Weight;
use super::paint::{self, Fx, Icon, Style, black, white};
use super::App;

const WHEEL_STEP: f32 = 0.05;
/// Close to 100% snaps to exactly 100%, so leaving the boost is easy (use-playback.ts).
const SNAP_TO_FULL: f32 = 0.045;
/// While dragging, the mixer is told at most this often.
const SEND_GAP: f64 = 0.04;
/// A level just set shows until the mixer reports it, or this long.
const HOLD: f64 = 2.5;
/// The boosted part of the slider: warm, whatever the artwork's colour.
const BOOST_COLOR: Color32 = Color32::from_rgb(0xff, 0x9d, 0x57);
const HOVER_SCALE: f32 = 1.06;
/// Pulled past an end, the track stretches towards this many points.
const MAX_OVERFLOW: f32 = 16.0;
pub const MAX_BOOST: f32 = 2.0;

pub struct State {
    /// The value just set (0..=max) for an app, until the mixer agrees or HOLD runs out.
    held: Option<(String, f32, f64)>,
    dragging: bool,
    last_send: f64,
    /// A level not yet sent while dragging (sent once SEND_GAP has passed).
    pending: Option<(String, f32)>,
    /// Muted players and the level to give back. The mixer has no separate mute here, so
    /// muting sets the level to 0.
    muted: HashMap<String, f32>,
    hover: Spring,
    overflow: Spring,
    /// Which end the track was pulled past: -1 left, 1 right.
    side: f32,
}

impl Default for State {
    fn default() -> Self {
        State {
            held: None,
            dragging: false,
            last_send: f64::NEG_INFINITY,
            pending: None,
            muted: HashMap::new(),
            hover: Spring::new(1.0, anim::PRESS),
            overflow: Spring::new(0.0, (300.0, 11.0, 1.0)),
            side: 0.0,
        }
    }
}

/// slider.tsx decay: pulling further gives less and less, towards `max`.
fn decay(value: f32, max: f32) -> f32 {
    let entry = value / max;
    2.0 * (1.0 / (1.0 + (-entry).exp()) - 0.5) * max
}

impl App {
    fn boost_of(&self, app: &str) -> f32 {
        self.settings.boosts.get(app).copied().filter(|b| b.is_finite()).unwrap_or(1.0).clamp(1.0, MAX_BOOST)
    }

    fn volume_max(&self) -> f32 {
        if self.music_status.boost_available { MAX_BOOST } else { 1.0 }
    }

    /// What the slider shows for this player (0..=max), or None when it has no volume.
    pub(super) fn shown_volume(&mut self, app: &str) -> Option<f32> {
        let level = self.source.volume(app)?;
        let max = self.volume_max();
        let reported = level * self.boost_of(app);
        let now = self.now;
        if let Some((held_app, value, until)) = &self.volume.held {
            if held_app == app && now < *until && (value - reported).abs() >= 0.006 {
                let (value, until) = (*value, *until);
                self.wake_in(until - now);
                return Some(value.min(max));
            }
            self.volume.held = None;
        }
        // Turned up somewhere else while muted: not muted any more.
        if level > 0.01 {
            self.volume.muted.remove(app);
        }
        if let Some(before) = self.volume.muted.get(app) {
            return Some((before * self.boost_of(app)).min(max));
        }
        Some(reported.min(max))
    }

    /// Sets the player's volume, 0..=max: the mixer level up to 1, the boost above.
    fn set_volume(&mut self, app: &str, value: f32, last: bool) {
        let max = self.volume_max();
        let mut target = value.clamp(0.0, max);
        if max > 1.0 && (target - 1.0).abs() < SNAP_TO_FULL {
            target = 1.0;
        }
        let now = self.now;
        self.volume.held = Some((app.to_owned(), target, now + HOLD));
        self.volume.muted.remove(app);
        let level = target.min(1.0);
        if last || now - self.volume.last_send >= SEND_GAP {
            self.source.set_volume(app, level);
            self.volume.last_send = now;
            self.volume.pending = None;
        } else {
            self.volume.pending = Some((app.to_owned(), level));
            self.wake_in(self.volume.last_send + SEND_GAP - now);
        }
        let boost = ((target * 100.0).round() / 100.0).max(1.0);
        if (boost - self.boost_of(app)).abs() > 1e-4 {
            if boost > 1.0 {
                self.settings.boosts.insert(app.to_owned(), boost);
            } else {
                self.settings.boosts.remove(app);
            }
            self.settings_changed();
        }
    }

    fn toggle_mute(&mut self, app: &str) {
        let now = self.now;
        if let Some(before) = self.volume.muted.remove(app) {
            self.source.set_volume(app, before);
            self.volume.held = Some((app.to_owned(), before * self.boost_of(app), now + HOLD));
        } else if let Some(level) = self.source.volume(app) {
            self.volume.muted.insert(app.to_owned(), level);
            self.volume.held = None;
            self.source.set_volume(app, 0.0);
        }
    }

    /// The volume row, 28 points high.
    pub(super) fn draw_volume(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let Some(app) = self.track.as_ref().map(|t| t.app_id.clone()) else { return };
        if let Some((pending_app, level)) = self.volume.pending.clone() {
            if self.now - self.volume.last_send >= SEND_GAP {
                self.source.set_volume(&pending_app, level);
                self.volume.last_send = self.now;
                self.volume.pending = None;
            } else {
                self.wake_in(self.volume.last_send + SEND_GAP - self.now);
            }
        }
        let Some(shown) = self.shown_volume(&app) else { return };
        let max = self.volume_max();
        let muted = self.volume.muted.contains_key(&app);
        let palette = self.palette;
        let dt = self.dt;
        self.no_drag.push(rect);

        // Plain geometry first (scale 1), then everything scaled about the row's centre.
        let mute = Rect::from_min_size(rect.min, vec2(28.0, 28.0));
        let track_area = Rect::from_min_max(pos2(mute.right() + 8.0, rect.top()), pos2(rect.right() - 18.0 - 8.0, rect.bottom()));

        let mut hovered_row = false;
        let mut mute_hovered = false;
        let mut new_value = None;
        let mut released = false;
        let mut past = 0.0;
        if interactive {
            hovered_row = self.cursor.is_some_and(|c| rect.contains(c)) && self.hovered;
            let response = ui.interact(mute, Id::unique("volume-mute"), Sense::click());
            mute_hovered = response.hovered() && self.hovered;
            if response.clicked() {
                self.toggle_mute(&app);
            }
            let response = ui.interact(track_area, Id::unique("volume-track"), Sense::click_and_drag());
            if response.is_pointer_button_down_on() {
                self.volume.dragging = true;
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    let ratio = (pos.x - track_area.left()) / track_area.width();
                    new_value = Some((ratio.clamp(0.0, 1.0) * max * 100.0).round() / 100.0);
                    past = if pos.x < track_area.left() { -(track_area.left() - pos.x) } else { (pos.x - track_area.right()).max(0.0) };
                }
            } else if self.volume.dragging {
                self.volume.dragging = false;
                released = true;
            }
            if hovered_row && !self.volume.dragging {
                let wheel = super::wheel(ui);
                if wheel != 0.0 {
                    let step = if wheel > 0.0 { WHEEL_STEP } else { -WHEEL_STEP };
                    let value = ((shown + step).clamp(0.0, max) * 100.0).round() / 100.0;
                    self.set_volume(&app, value, true);
                }
            }
        } else {
            self.volume.dragging = false;
        }
        if let Some(value) = new_value {
            self.set_volume(&app, value, false);
        }
        if released && let Some((_, value, _)) = self.volume.held.clone() {
            self.set_volume(&app, value, true);
        }
        let shown = if new_value.is_some() || released { self.shown_volume(&app).unwrap_or(shown) } else { shown };

        let active = hovered_row || self.volume.dragging;
        let mut moving = self.volume.hover.step(if active { HOVER_SCALE } else { 1.0 }, dt);
        if past != 0.0 {
            self.volume.side = past.signum();
            self.volume.overflow.snap(decay(past.abs(), MAX_OVERFLOW));
        } else {
            moving |= self.volume.overflow.step(0.0, dt);
        }
        self.moving |= moving;
        let s = self.volume.hover.value;
        let hover_t = ((s - 1.0) / (HOVER_SCALE - 1.0)).clamp(0.0, 1.0);
        let overflow = self.volume.overflow.value.max(0.0);
        let centre = rect.center();
        let sc = |r: Rect| Rect::from_center_size(centre + (r.center() - centre) * s, r.size() * s);
        let row_alpha = 0.78 + 0.22 * hover_t;
        let mut p = p.clone();
        p.multiply_opacity(row_alpha);

        let silent = muted || shown <= 0.0;
        let boosted = shown > 1.001;

        // Mute button, pushed out when the track is pulled past its end.
        let push = |side: f32| if self.volume.side == side { overflow * side } else { 0.0 };
        let mute_r = sc(mute).translate(vec2(push(-1.0), 0.0));
        if muted || mute_hovered {
            p.circle_filled(mute_r.center(), 14.0 * s, white(if muted && !mute_hovered { 0.14 } else { 0.12 }));
        }
        paint::icon(&p, Icon::VolumeX, mute_r.center(), 18.0 * s, white(if muted || mute_hovered { 1.0 } else { 0.75 }), 2.2);

        // The track: 6 high, 10 under the pointer; stretched and squeezed when pulled.
        let area = sc(track_area);
        let thickness = (6.0 + 4.0 * hover_t) * (1.0 - 0.2 * overflow / MAX_OVERFLOW);
        let mut track = Rect::from_center_size(area.center(), vec2(area.width(), thickness));
        if overflow > 0.0 {
            if self.volume.side < 0.0 {
                track.min.x -= overflow;
            } else {
                track.max.x += overflow;
            }
        }
        let radius = thickness / 2.0;
        p.rect_filled(track, radius, white(0.18));
        let fill_alpha = if silent { 0.45 } else { 1.0 };
        let fill_w = track.width() * (shown / max).clamp(0.0, 1.0);
        if fill_w > 0.0 {
            let fill = Rect::from_min_size(track.min, vec2(fill_w.max(thickness), thickness));
            p.rect_filled(fill, radius, paint::with_alpha(palette.tint, fill_alpha));
            if boosted {
                let from = track.left() + track.width() / max;
                let warm = Rect::from_min_max(pos2(from, track.top()), pos2(fill.right(), track.bottom()));
                let r = radius.round() as u8;
                p.rect_filled(warm, CornerRadius { nw: 0, sw: 0, ne: r, se: r }, paint::with_alpha(BOOST_COLOR, fill_alpha));
            }
        }
        if max > 1.0 {
            let x = track.left() + track.width() / max;
            p.rect_filled(Rect::from_center_size(pos2(x, track.center().y), vec2(2.0, thickness)), 0.0, black(0.35));
        }

        let end = sc(Rect::from_min_size(pos2(rect.right() - 18.0, rect.center().y - 9.0), vec2(18.0, 18.0))).translate(vec2(push(1.0), 0.0));
        let end_color = if boosted && !silent { BOOST_COLOR } else { white(0.75) };
        paint::icon(&p, Icon::Volume2, end.center(), 18.0 * s, end_color, 2.2);

        // The level, above where the slider is, while hovered or dragged.
        if hover_t > 0.01 {
            let percent = (shown * 100.0).round() as i32;
            let text = if muted { "Muted".to_owned() } else { format!("{percent}%") };
            let galley = paint::line(&p, &text, Style::new(10.5, Weight::Bold, 16.0));
            let x = track.left() + fill_w;
            let bubble = Rect::from_min_size(pos2(x - galley.size().x / 2.0 - 6.0, track.center().y - 8.0 - 18.0), vec2(galley.size().x + 12.0, 18.0));
            let mut bp = p.clone();
            bp.multiply_opacity(hover_t / row_alpha.max(0.01));
            bp.rect_filled(bubble, 9.0, black(0.7));
            bp.rect_stroke(bubble, 9.0, eframe::egui::Stroke::new(1.0, white(0.1)), eframe::egui::StrokeKind::Inside);
            let color = if silent { white(0.5) } else if boosted { BOOST_COLOR } else { white(1.0) };
            paint::text(&bp, &galley, pos2(bubble.left() + 6.0, bubble.top() + 1.0), color, Fx::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulling_gives_less_and_less() {
        assert_eq!(decay(0.0, MAX_OVERFLOW), 0.0);
        assert!(decay(8.0, MAX_OVERFLOW) < 8.0);
        assert!(decay(1000.0, MAX_OVERFLOW) <= MAX_OVERFLOW);
        assert!(decay(20.0, MAX_OVERFLOW) > decay(10.0, MAX_OVERFLOW));
    }
}
