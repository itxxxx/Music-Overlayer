//! The open card's player view (now-playing-card.tsx): artwork with its bars, the player's name,
//! the lyrics switch and the equalizer button, the line being sung, title and artist, the
//! timeline, the controls (shuffle and repeat when the player has them) and the volume.

use std::sync::Arc;

use eframe::egui::{Align, Color32, CornerRadius, Galley, Id, Painter, Pos2, Rect, Sense, Shadow, Stroke, StrokeKind, Ui, pos2, vec2};

use super::fonts::Weight;
use super::line::{self, Variant};
use super::paint::{self, Fade, Fx, Icon, Style, black, white};
use super::bars::{self, Look};
use super::{APP_AUTHOR, APP_AUTHOR_URL, APP_NAME, App, LyricShown, View, anim, win};
use crate::model::{Folded, MediaCommand, RepeatMode};

/// A clicked shuffle or repeat shows this long before the player has to confirm it.
const SETTING_HOLD: f64 = 2.5;

/// The artwork's height in the card (less while a lyric takes two lines).
const COVER_HEIGHT: f32 = 172.0;
/// The cover never gets smaller than this to make room for the words.
const MIN_COVER_HEIGHT: f32 = 92.0;
/// Past this, the card's words would crowd the cover out; the floating line and the big view keep growing.
const CARD_MAX_SCALE: f32 = 1.6;
/// The card's width inside its 12-point padding.
const INNER: f32 = 296.0;

/// Where everything goes, relative to the card's top-left.
struct Layout {
    cover: Rect,
    line: Option<Rect>,
    title: Rect,
    artist: Rect,
    notice: Option<(Rect, Arc<Galley>)>,
    slider: Rect,
    times: Rect,
    controls: Rect,
    volume: Option<Rect>,
    credit: Rect,
    height: f32,
}

impl App {
    fn card_scale(&self) -> f32 {
        self.settings.lyrics_size.scale().min(CARD_MAX_SCALE)
    }

    fn player_layout(&mut self, painter: &Painter, shown: Option<&LyricShown>) -> Layout {
        let now = self.now;
        let size = line::scaled(Variant::Card, self.card_scale());
        if let Some(shown) = shown {
            self.card_line.update(Some(&shown.line), now);
        }
        // A lyric on two lines takes its second line from the artwork: the card keeps its height.
        let rows = line::rows(painter, &mut self.fits, &self.card_line, size, INNER);
        let extra = if shown.is_some() { rows as f32 * size.height - line::scaled(Variant::Card, 1.0).height } else { 0.0 };
        self.cover_h.set((COVER_HEIGHT - extra).max(MIN_COVER_HEIGHT), now, 0.3, 0.0, anim::ease_out);

        let row = |y: f32, h: f32| Rect::from_min_size(pos2(12.0, y), vec2(INNER, h));
        let mut y = 12.0;
        let cover = row(y, self.cover_h.value(now));
        y += cover.height();
        let line = shown.map(|_| {
            y += 10.0;
            let rect = row(y, self.card_line_h.value);
            y += rect.height() - 4.0;
            rect
        });
        y += 14.0;
        let title = row(y, 22.0);
        y += 24.0;
        let artist = Rect::from_min_size(pos2(20.0, y), vec2(INNER - 16.0, 18.0));
        y += 18.0;
        let notice = self.snapshot.error.clone().map(|text| {
            y += 4.0;
            let galley = paint::wrapped(painter, &text, Style::new(11.5, Weight::Medium, 16.0), INNER - 16.0, 2, Align::Center);
            let rect = Rect::from_min_size(pos2(20.0, y), vec2(INNER - 16.0, galley.rows.len() as f32 * 16.0));
            y += rect.height();
            (rect, galley)
        });
        y += 12.0;
        let slider = Rect::from_min_size(pos2(14.0, y), vec2(INNER - 4.0, 16.0));
        y += 20.0;
        let times = Rect::from_min_size(pos2(14.0, y), vec2(INNER - 4.0, 16.0));
        y += 16.0 + 10.0;
        let controls = row(y, 62.0);
        y += 62.0;
        let empty = self.track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let app = self.track.as_ref().map(|t| t.app_id.clone());
        let volume = app.filter(|_| !empty).and_then(|app| self.source.volume(&app)).map(|_| {
            y += 6.0;
            let rect = Rect::from_min_size(pos2(24.0, y), vec2(INNER - 24.0, 28.0));
            y += 28.0;
            rect
        });
        y += 8.0;
        let credit = row(y, 12.0);
        y += 12.0 - 4.0 + 12.0;
        Layout { cover, line, title, artist, notice, slider, times, controls, volume, credit, height: y }
    }

    pub(super) fn player_height(&mut self, painter: &Painter, shown: Option<&LyricShown>) -> f32 {
        self.player_layout(painter, shown).height
    }

    pub(super) fn draw_player(&mut self, ui: &Ui, p: &Painter, origin: Pos2, interactive: bool) {
        let now = self.now;
        let shown = self.lyric_shown();
        let layout = self.player_layout(p, shown.as_ref());
        let at = |r: Rect| r.translate(origin.to_vec2());
        let track = self.track.clone();
        let empty = track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let palette = self.palette;
        self.tween_moving(&[self.cover_h]);

        // Artwork, its bottom shade, the player's name and the lyrics switch.
        let cover = at(layout.cover);
        self.draw_cover(p, cover, 18.0, 40.0);
        // The artwork is dark to write on, whatever the surface is.
        let over_cover = paint::ink(0.0);
        if !empty {
            let shade = Rect::from_min_max(pos2(cover.left(), cover.bottom() - cover.height() * 0.62), cover.max);
            paint::image(p, shade, CornerRadius { nw: 0, ne: 0, sw: 18, se: 18 }, self.gradients.cover.id(), paint::FULL_UV, white(1.0));
            if self.settings.new_visualizer {
                self.draw_cover_visualizer(p, cover, 18.0);
            } else {
                // 26 bars over the artwork's lower half (inset-x-3 bottom-2.5 h-[48%]).
                let h = cover.height() * 0.48;
                let area = Rect::from_min_max(pos2(cover.left() + 12.0, cover.bottom() - 10.0 - h), pos2(cover.right() - 12.0, cover.bottom() - 10.0));
                let look = Look { count: bars::CARD, floor: 0.05, gap: 3.0, bar_width: None, round: false, radius_top: 3.0, radius_bottom: 1.5, color: white(0.8) };
                self.card_bars.paint(p, area, &look, 1.0);
            }
        }
        let mut player_chip = None;
        if !self.expanded {
            self.player_list = false;
        }
        if let Some(track) = &track
            && !track.app_name.is_empty()
        {
            let name = paint::line(p, &track.app_name, Style::new(11.5, Weight::Bold, 16.0));
            let several = self.snapshot.session_count > 1;
            let width = name.size().x + 20.0 + if several { 18.0 } else { 0.0 };
            let chip = Rect::from_min_size(cover.min + vec2(10.0, 10.0), vec2(width, 28.0));
            let button = self.button(ui, "player-chip", chip, several, interactive);
            p.rect_filled(chip, 14.0, black(if button.hovered { 0.6 } else { 0.45 }));
            paint::text(p, &name, pos2(chip.left() + 10.0, chip.center().y - name.size().y / 2.0), white(0.9), Fx::default());
            if several {
                let icon = if self.player_list { Icon::ChevronUp } else { Icon::ChevronDown };
                paint::icon(p, icon, pos2(chip.right() - 16.0, chip.center().y), 13.0, white(0.9 * 0.75), 2.6);
            }
            if button.clicked {
                // The list is asked for as it opens: reading every player all the time would cost.
                self.player_list = !self.player_list;
                if self.player_list {
                    self.source.send(MediaCommand::ListSessions);
                }
            }
            player_chip = several.then_some((chip, cover));
        }
        if player_chip.is_none() {
            self.player_list = false;
        }
        let eq_button = Rect::from_min_size(pos2(cover.right() - 80.0, cover.top() + 10.0), vec2(32.0, 32.0));
        let button = self.button(ui, "eq-open", eq_button, true, interactive);
        p.circle_filled(eq_button.center(), 16.0, black(if button.hovered { 0.6 } else { 0.45 }));
        paint::icon(p, Icon::SlidersHorizontal, eq_button.center(), 16.0, white(0.9), 2.4);
        if button.clicked {
            self.view = View::Eq;
        }
        let toggle = Rect::from_min_size(pos2(cover.right() - 118.0, cover.top() + 10.0), vec2(32.0, 32.0));
        let button = self.button(ui, "lyrics-toggle", toggle, true, interactive);
        let on = self.settings.lyrics;
        let (fill, ink) = if on { (palette.tint, palette.tint_ink) } else { (black(if button.hovered { 0.6 } else { 0.45 }), white(0.9)) };
        p.circle_filled(toggle.center(), 16.0, fill);
        paint::icon(p, Icon::Mic, toggle.center(), 16.0, ink, 2.4);
        if button.clicked {
            self.settings.lyrics = !on;
            self.settings_changed();
        }
        let minimize = Rect::from_min_size(pos2(cover.right() - 42.0, cover.top() + 10.0), vec2(32.0, 32.0));
        let button = self.button(ui, "minimize", minimize, true, interactive);
        p.circle_filled(minimize.center(), 16.0, black(if button.hovered { 0.6 } else { 0.45 }));
        paint::icon(p, Icon::Minus, minimize.center(), 16.0, white(0.9), 2.4);
        if button.clicked {
            // Straight into the logo, also from the pill's card.
            if self.settings.folded != Folded::Logo {
                self.set_folded(Folded::Logo);
            }
            self.close();
        }

        drop(over_cover);

        // The line being sung, right under the artwork.
        if let (Some(shown), Some(rect)) = (&shown, layout.line) {
            let rect = at(rect);
            let size = line::scaled(Variant::Card, self.card_scale());
            let rows = line::rows(p, &mut self.fits, &self.card_line, size, INNER);
            let dt = self.dt;
            let mut moving = self.card_line_h.step(rows as f32 * size.height, dt);
            let mut hovered = false;
            if interactive && shown.open {
                self.no_drag.push(rect);
                let response = ui.interact(rect, Id::unique("card-line"), Sense::click());
                hovered = response.hovered() && self.hovered;
                if response.clicked() {
                    self.open_lyrics(false);
                }
            }
            moving |= self.card_line_scale.step(if hovered { line::HOVER_SCALE } else { 1.0 }, dt);
            self.moving |= moving || self.card_line.moving(now);
            let look = line::Look { variant: Variant::Card, rect, size, hovered, hover_scale: self.card_line_scale.value, tint: palette.tint, alpha: 1.0 };
            line::paint_line(p, &mut self.fits, &self.card_line, &look, now);
            if interactive {
                self.wake_for_next_line();
            }
        }

        // Title (scrolling when it doesn't fit) and artist.
        let (title, artist) = match &track {
            Some(t) if !empty => (if t.title.is_empty() { t.app_name.clone() } else { t.title.clone() }, t.artist.clone()),
            _ => (
                "Nothing playing".to_owned(),
                if self.snapshot.error.is_some() { "Windows media controls didn't respond".to_owned() } else { "Play music in any app or browser tab".to_owned() },
            ),
        };
        self.draw_marquee(p, at(layout.title), &title, interactive);
        let artist_box = at(layout.artist);
        let artist = paint::truncated(p, &artist, Style::new(13.0, Weight::Semibold, 18.0), artist_box.width(), Align::Center);
        paint::text(p, &artist, pos2(artist_box.center().x, artist_box.top()), white(0.6), Fx::default());
        if let Some((rect, galley)) = &layout.notice {
            let rect = at(*rect);
            let amber = eframe::egui::Color32::from_rgb(0xfd, 0xe6, 0x8a);
            paint::text(p, galley, pos2(rect.center().x, rect.top()), paint::with_alpha(paint::readable(amber), 0.9), Fx::default());
        }

        self.draw_timeline(ui, p, at(layout.slider), at(layout.times), interactive);
        self.draw_controls(ui, p, at(layout.controls), interactive);
        if let Some(volume) = layout.volume {
            self.draw_volume(ui, p, at(volume), interactive);
        }
        self.draw_credit(ui, p, at(layout.credit), interactive);
        // Last, so it's over everything else and takes the clicks first.
        if let (true, Some((chip, cover))) = (self.player_list, player_chip) {
            self.draw_player_list(ui, p, chip, cover, interactive);
        }
    }

    /// The players to pick from, below their chip, over the artwork.
    fn draw_player_list(&mut self, ui: &Ui, p: &Painter, chip: Rect, cover: Rect, interactive: bool) {
        const ROW_H: f32 = 40.0;
        const PAD: f32 = 4.0;
        let sessions = self.snapshot.sessions.clone();
        let room = ((cover.bottom() - 10.0 - chip.bottom() - 6.0 - 2.0 * PAD) / ROW_H).floor().max(1.0) as usize;
        let shown = sessions.len().clamp(1, room);
        let width = chip.width().max(220.0).min(cover.width() - 20.0);
        let panel = Rect::from_min_size(chip.left_bottom() + vec2(0.0, 6.0), vec2(width, shown as f32 * ROW_H + 2.0 * PAD));
        self.no_drag.push(panel);
        p.add(Shadow { offset: [0, 6], blur: 18, spread: 0, color: black(0.45) }.as_shape(panel, 14.0));
        p.rect_filled(panel, 14.0, Color32::from_rgb(20, 18, 26).gamma_multiply(0.94));
        p.rect_stroke(panel, 14.0, Stroke::new(1.0, white(0.08)), StrokeKind::Inside);
        if sessions.is_empty() {
            let text = paint::line(p, "Looking for players…", Style::new(12.0, Weight::Semibold, 16.0));
            paint::text(p, &text, pos2(panel.left() + 14.0, panel.center().y - text.size().y / 2.0), white(0.6), Fx::default());
        }
        let tint = self.palette.tint;
        for (index, session) in sessions.iter().take(shown).enumerate() {
            let row = Rect::from_min_size(panel.min + vec2(PAD, PAD + index as f32 * ROW_H), vec2(width - 2.0 * PAD, ROW_H));
            let button = self.button(ui, &format!("player-row {}", session.key), row, true, interactive);
            if session.shown {
                p.rect_filled(row, 10.0, paint::with_alpha(tint, 0.22));
            } else if button.hovered {
                p.rect_filled(row, 10.0, white(0.08));
            }
            let text_w = row.width() - 46.0;
            let name = paint::truncated(p, &session.name, Style::new(12.5, Weight::Bold, 16.0), text_w, Align::LEFT);
            let title = if session.title.is_empty() { "Nothing playing" } else { session.title.as_str() };
            let what = paint::truncated(p, title, Style::new(11.0, Weight::Medium, 14.0), text_w, Align::LEFT);
            paint::text(p, &name, pos2(row.left() + 12.0, row.top() + 4.0), white(0.95), Fx::default());
            paint::text(p, &what, pos2(row.left() + 12.0, row.top() + 21.0), white(0.55), Fx::default());
            let side = pos2(row.right() - 18.0, row.center().y);
            if session.shown {
                paint::icon(p, Icon::Check, side, 14.0, tint, 2.6);
            } else if session.playing {
                p.circle_filled(side, 3.5, paint::with_alpha(tint, 0.9));
            }
            if button.clicked {
                if !session.shown {
                    self.source.send(MediaCommand::ShowSession(session.key));
                }
                self.player_list = false;
            }
        }
        // A click anywhere else closes it.
        let away = ui.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|at| !panel.contains(at) && !chip.contains(at)));
        if away {
            self.player_list = false;
        }
        // Once what the players play has been read, it's shown.
        self.moving = true;
    }

    /// marquee-text.tsx: one line that slowly scrolls back and forth when it doesn't fit,
    /// holding still a moment at each end.
    fn draw_marquee(&mut self, p: &Painter, rect: Rect, text: &str, active: bool) {
        let now = self.now;
        let galley = paint::line(p, text, Style::new(16.5, Weight::Extrabold, 22.0).tracking(-0.01));
        let width = galley.size().x;
        if width - rect.width() <= 2.0 {
            paint::text(p, &galley, pos2(rect.center().x - width / 2.0, rect.top()), white(1.0), Fx::default());
            return;
        }
        if !active || text != self.marquee_title {
            self.marquee_since = now;
            self.marquee_title = text.to_owned();
        }
        let distance = width - (rect.width() - 20.0);
        let duration = (distance / 18.0 + 5.0).max(7.0) as f64;
        let elapsed = (now - self.marquee_since).max(0.0) / duration;
        let raw = elapsed.fract() as f32;
        let phase = if (elapsed.floor() as i64) % 2 == 1 { 1.0 - raw } else { raw };
        let eased = if phase <= 0.12 {
            0.0
        } else if phase >= 0.88 {
            1.0
        } else {
            anim::ease_in_out((phase - 0.12) / 0.76)
        };
        let offset = if active { distance * eased } else { 0.0 };
        let clip = p.with_clip_rect(rect.expand2(vec2(0.0, 4.0)).intersect(p.clip_rect()));
        let fade = Fade { rect, top: 0.0, bottom: 0.0, left: 10.0, right: 10.0 };
        paint::text(&clip, &galley, pos2(rect.left() + 10.0 - offset, rect.top()), white(1.0), Fx { fade: Some(fade), ..Fx::default() });
        if active {
            // Holding at an end: nothing to draw until it moves again. Moving: about 30 frames
            // a second is smooth at this speed.
            let raw = raw as f64;
            if raw < 0.12 {
                self.wake_in((0.12 - raw) * duration);
            } else if raw > 0.88 {
                self.wake_in((1.12 - raw) * duration);
            } else {
                self.wake_in(1.0 / 30.0);
            }
        }
    }

    /// The seek bar and the times under it.
    fn draw_timeline(&mut self, ui: &Ui, p: &Painter, slider: Rect, times: Rect, interactive: bool) {
        let now = self.now;
        let Some(track) = self.track.clone() else { return };
        let duration = track.duration_ms;
        let has_timeline = duration > 0.0;
        let enabled = track.can_seek && has_timeline;
        let position = track.position_now();
        let mut progress = if has_timeline { (position / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
        // Just seeked: show where it's going until the player says it's there.
        if let Some((target, until)) = self.seek_hold {
            if now < until && (progress - target).abs() > 0.005 {
                progress = target;
                self.wake_in(until - now);
            } else {
                self.seek_hold = None;
            }
        }

        let mut hovered = false;
        if interactive && enabled {
            self.no_drag.push(slider);
            let response = ui.interact(slider, Id::unique("seek"), Sense::click_and_drag());
            hovered = response.hovered() && self.hovered;
            let ratio = ui
                .input(|i| i.pointer.interact_pos())
                .map(|pos| ((pos.x - slider.left()) / slider.width()).clamp(0.0, 1.0));
            if response.is_pointer_button_down_on() {
                if let Some(ratio) = ratio {
                    self.scrub = Some(ratio);
                }
            }
            if response.clicked() || response.drag_stopped() {
                if let Some(ratio) = self.scrub.or(ratio) {
                    self.source.send(MediaCommand::Seek(ratio as f64 * duration));
                    self.seek_hold = Some((ratio, now + 1.2));
                    progress = ratio;
                }
                self.scrub = None;
            } else if !response.is_pointer_button_down_on() {
                self.scrub = None;
            }
        } else {
            self.scrub = None;
        }
        let shown = self.scrub.unwrap_or(progress);
        let active = hovered || self.scrub.is_some();
        let dim = if enabled { 1.0 } else { 0.4 };
        let thickness = self.spring("seek-thickness", if active { 7.0 } else { 5.0 }, anim::PRESS);
        let bar = Rect::from_center_size(slider.center(), vec2(slider.width(), thickness));
        p.rect_filled(bar, thickness / 2.0, white(0.2 * dim));
        if shown > 0.0 {
            let fill = Rect::from_min_size(bar.min, vec2((bar.width() * shown).max(thickness), thickness));
            p.rect_filled(fill, thickness / 2.0, white(0.9 * dim));
        }
        let thumb = self.spring("seek-thumb", if active && enabled { 1.0 } else { 0.0 }, anim::PRESS).clamp(0.0, 1.0);
        if thumb > 0.01 {
            let center = pos2(bar.left() + bar.width() * shown, bar.center().y);
            p.circle_filled(center + vec2(0.0, 1.0), 7.0, black(0.25 * thumb));
            p.circle_filled(center, 6.0, white(thumb));
        }

        let style = Style::new(11.0, Weight::Bold, 16.0);
        let left = paint::format_time(if self.scrub.is_some() && has_timeline { shown as f64 * duration } else { position });
        let right = if has_timeline { paint::format_time(duration) } else { "–:––".to_owned() };
        let lg = paint::line(p, &left, style);
        let rg = paint::line(p, &right, style);
        paint::text(p, &lg, times.min, white(0.55), Fx::default());
        paint::text(p, &rg, pos2(times.right() - rg.size().x, times.top()), white(0.55), Fx::default());

        // The time moves on each second; a short track's bar moves visibly faster than that.
        if interactive && track.playing {
            let rate = track.rate.max(0.01);
            let to_next_second = (1000.0 - position.rem_euclid(1000.0)) / rate / 1000.0 + 0.005;
            let step = if has_timeline && duration < 75_000.0 { 0.25 } else { 0.5 };
            self.wake_in(to_next_second.min(step));
        }
    }

    /// The shuffle or repeat state to show: what was just clicked, until the player reports it
    /// (or ignores it for long enough), otherwise what the player says.
    fn held_shuffle(&mut self, reported: Option<bool>) -> Option<bool> {
        let now = self.now;
        match self.held_shuffle {
            Some((value, until)) if now < until && reported != Some(value) => {
                self.wake_in(until - now);
                Some(value)
            }
            _ => {
                self.held_shuffle = None;
                reported
            }
        }
    }

    fn held_repeat(&mut self, reported: Option<RepeatMode>) -> Option<RepeatMode> {
        let now = self.now;
        match self.held_repeat {
            Some((value, until)) if now < until && reported != Some(value) => {
                self.wake_in(until - now);
                Some(value)
            }
            _ => {
                self.held_repeat = None;
                reported
            }
        }
    }

    fn draw_controls(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let track = self.track.clone();
        let (can_shuffle, can_repeat) = track.as_ref().map_or((false, false), |t| (t.can_shuffle, t.can_repeat));
        self.draw_panel(p, rect, 20.0);
        let cy = rect.center().y;
        // Players that can't shuffle or repeat don't get dead buttons: the three in the middle,
        // 24 apart. With either, five spread over the row (justify-between inside px-3).
        let side_buttons = can_shuffle || can_repeat;
        let (shuffle_x, prev_x, play_x, next_x, repeat_x) = if side_buttons {
            let gap = (rect.width() - 24.0 - (36.0 * 4.0 + 46.0)) / 4.0;
            let left = rect.left() + 12.0;
            (left + 18.0, left + 36.0 + gap + 18.0, left + 72.0 + gap * 2.0 + 23.0, left + 72.0 + 46.0 + gap * 3.0 + 18.0, rect.right() - 12.0 - 18.0)
        } else {
            let start = rect.center().x - (36.0 + 24.0 + 46.0 + 24.0 + 36.0) / 2.0;
            (0.0, start + 18.0, start + 36.0 + 24.0 + 23.0, start + 36.0 + 24.0 + 46.0 + 24.0 + 18.0, 0.0)
        };
        let prev = Rect::from_center_size(pos2(prev_x, cy), vec2(36.0, 36.0));
        let play = Rect::from_center_size(pos2(play_x, cy), vec2(46.0, 46.0));
        let next = Rect::from_center_size(pos2(next_x, cy), vec2(36.0, 36.0));

        self.draw_transport(ui, p, [prev, play, next], interactive);

        if can_shuffle {
            let shuffle = self.held_shuffle(track.as_ref().and_then(|t| t.shuffle));
            let on = shuffle == Some(true);
            let rect = Rect::from_center_size(pos2(shuffle_x, cy), vec2(36.0, 36.0));
            if self.toggle_button(ui, p, "shuffle", rect, Icon::Shuffle, on, None, interactive) {
                let value = !shuffle.unwrap_or(false);
                self.held_shuffle = Some((value, self.now + SETTING_HOLD));
                self.source.send(MediaCommand::Shuffle(value));
            }
        }
        if can_repeat {
            let repeat = self.held_repeat(track.as_ref().and_then(|t| t.repeat));
            let on = matches!(repeat, Some(RepeatMode::List | RepeatMode::Track));
            let one = repeat == Some(RepeatMode::Track);
            let rect = Rect::from_center_size(pos2(repeat_x, cy), vec2(36.0, 36.0));
            let icon = if one { Icon::Repeat1 } else { Icon::Repeat };
            if self.toggle_button(ui, p, "repeat", rect, icon, on, one.then_some("1"), interactive) {
                // Off, repeat all, repeat one, off: the same order as most players.
                let value = match repeat {
                    Some(RepeatMode::List) => RepeatMode::Track,
                    Some(RepeatMode::Track) => RepeatMode::None,
                    _ => RepeatMode::List,
                };
                self.held_repeat = Some((value, self.now + SETTING_HOLD));
                self.source.send(MediaCommand::Repeat(value));
            }
        }
    }

    /// Previous, play or pause, and next, each in its box.
    pub(super) fn draw_transport(&mut self, ui: &Ui, p: &Painter, [prev, play, next]: [Rect; 3], interactive: bool) {
        let palette = self.palette;
        let (can_prev, can_play, can_next, playing) =
            self.track.as_ref().map_or((false, false, false, false), |t| (t.can_prev, t.can_play_pause, t.can_next, t.playing));
        for (id, rect, enabled, icon, command) in
            [("prev", prev, can_prev, Icon::SkipBack, MediaCommand::Previous), ("next", next, can_next, Icon::SkipForward, MediaCommand::Next)]
        {
            let button = self.button(ui, id, rect, enabled, interactive);
            let size = rect.width() * button.scale;
            if button.hovered {
                p.circle_filled(rect.center(), size / 2.0, white(0.15));
            }
            paint::icon(p, icon, rect.center(), size * 20.0 / 36.0, white(if enabled { 1.0 } else { 0.3 }), 2.2);
            if button.clicked {
                self.source.send(command);
            }
        }

        let button = self.button(ui, "play", play, can_play, interactive);
        let dim = if can_play { 1.0 } else { 0.4 };
        let radius = play.width() / 2.0 * button.scale;
        let shadow = eframe::egui::Shadow { offset: [0, 6], blur: 16, spread: 0, color: black(0.4 * dim) };
        p.add(shadow.as_shape(Rect::from_center_size(play.center(), vec2(radius * 1.6, radius * 1.6)), radius));
        let fill = if button.hovered { palette.tint.lerp_to_gamma(eframe::egui::Color32::WHITE, 0.05) } else { palette.tint };
        p.circle_filled(play.center(), radius, paint::with_alpha(fill, dim));
        let ink = paint::with_alpha(palette.tint_ink, dim);
        let size = radius * 19.0 / 23.0;
        if playing {
            paint::icon(p, Icon::Pause, play.center(), size, ink, 2.2);
        } else {
            paint::icon(p, Icon::Play, play.center() + vec2(size / 19.0, 0.0), size, ink, 2.2);
        }
        if button.clicked {
            self.source.send(MediaCommand::TogglePlayPause);
        }
    }

    /// A soft round toggle (shuffle, repeat): filled with the tint when on, with an optional
    /// badge on its corner ("1" for repeat one). Returns true when clicked.
    #[allow(clippy::too_many_arguments)]
    fn toggle_button(&mut self, ui: &Ui, p: &Painter, id: &str, rect: Rect, icon: Icon, on: bool, badge: Option<&str>, interactive: bool) -> bool {
        let palette = self.palette;
        let button = self.button(ui, id, rect, true, interactive);
        let r = 18.0 * button.scale;
        let ink = if on {
            let shadow = eframe::egui::Shadow { offset: [0, 4], blur: 10, spread: 0, color: black(0.4) };
            p.add(shadow.as_shape(Rect::from_center_size(rect.center(), vec2(r * 1.5, r * 1.5)), r));
            p.circle_filled(rect.center(), r, palette.tint);
            palette.tint_ink
        } else {
            p.circle_filled(rect.center(), r, white(if button.hovered { 0.15 } else { 0.10 }));
            white(1.0)
        };
        paint::icon(p, icon, rect.center(), 17.0 * button.scale, ink, 2.4);
        if let Some(badge) = badge {
            let centre = rect.center() + vec2(r - 5.5, -r + 5.5);
            p.circle_filled(centre + vec2(0.0, 1.0), 8.0, black(0.3));
            p.circle_filled(centre, 7.5, palette.tint_ink);
            let galley = paint::line(p, badge, Style::new(9.5, Weight::Extrabold, 10.0));
            paint::text(p, &galley, centre - galley.size() / 2.0, palette.tint, Fx::default());
        }
        button.clicked
    }

    /// "Music Overlayer, made by ITX", the name linking to the author's page.
    fn draw_credit(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        let style = Style::new(10.0, Weight::Semibold, 12.0).tracking(0.02);
        let lead = paint::line(p, &format!("{APP_NAME}, made by "), style);
        let name = paint::line(p, APP_AUTHOR, Style { weight: Weight::Extrabold, ..style });
        let left = rect.center().x - (lead.size().x + name.size().x) / 2.0;
        paint::text(p, &lead, pos2(left, rect.top()), white(0.3), Fx::default());
        let link = Rect::from_min_size(pos2(left + lead.size().x, rect.top()), vec2(name.size().x, 12.0));
        let button = self.button(ui, "author", link, true, interactive);
        paint::text(p, &name, link.min, white(if button.hovered { 1.0 } else { 0.6 }), Fx::default());
        let underline = link.bottom() + 1.5;
        p.line_segment([pos2(link.left(), underline), pos2(link.right(), underline)], Stroke::new(1.0, white(if button.hovered { 0.7 } else { 0.25 })));
        if button.clicked {
            win::open_url(APP_AUTHOR_URL);
        }
    }
}
