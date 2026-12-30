//! The big lyrics (lyrics-view.tsx): all the words, the sung line lit up and the list scrolling
//! along with the song; clicking a synced line jumps there. In see-through mode the card behind
//! fades away and the words get a dark shadow to stay readable on anything.

use std::sync::Arc;

use eframe::egui::{Align, Galley, Id, Painter, Pos2, Rect, Sense, Ui, pos2, vec2};

use super::anim::{self, Tween};
use super::fonts::Weight;
use super::paint::{self, Fade, Fx, Icon, Shade, Style, black, white};
use super::{App, Lyr, View};
use crate::model::{LyricsResult, LyricsStatus, MediaCommand};

/// The big lyrics' height: most of what the card may take.
pub const HEIGHT: f32 = 440.0;
/// Scrolling by hand stops the lyrics following the song for this long.
const MANUAL_SCROLL_HOLD: f64 = 3.5;
/// One press of Sooner/Later moves the lyrics this much; held down, it keeps going.
pub const NUDGE_MS: f64 = 250.0;
const NUDGE_REPEAT_DELAY: f64 = 0.38;
const NUDGE_REPEAT: f64 = 0.09;
/// The list fades out over this much at its top and bottom (the CSS mask).
const FADE_TOP: f32 = 28.0;
const FADE_BOTTOM: f32 = 44.0;
/// Colour changes between past, current and future lines.
const LINE_FADE: f32 = 0.3;

#[derive(Default)]
pub struct State {
    scroll: f32,
    scroll_tween: Option<Tween>,
    manual_until: f64,
    /// Which song's lyrics are shown: a new song starts at the top.
    lines_of: String,
    /// The sung line, the one before, and when it changed.
    current: Option<usize>,
    previous: Option<usize>,
    changed_at: f64,
    /// The line the list last scrolled to.
    followed: Option<Option<usize>>,
    /// A held Sooner/Later button: its step and when it repeats.
    nudge: Option<(f64, f64)>,
}

/// A line laid out in the list.
struct Row {
    galley: Arc<Galley>,
    top: f32,
    height: f32,
    /// Index into the lyrics' lines; None for the notes above them.
    index: Option<usize>,
    color: f32,
}

impl App {
    pub(super) fn draw_lyrics_view(&mut self, ui: &Ui, p: &Painter, origin: Pos2, interactive: bool, see_through: bool) {
        let now = self.now;
        let scale = self.settings.lyrics_size.scale();
        let shade_list = paint::see_through_shadow();
        let shadows: &[Shade] = if see_through { &shade_list } else { &[] };
        let at = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(origin + vec2(x, y), vec2(w, h));
        let track = self.track.clone();
        let empty = track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let (title, artist) = match &track {
            Some(t) if !empty => (
                if t.title.is_empty() { t.app_name.clone() } else { t.title.clone() },
                if t.artist.is_empty() { t.app_name.clone() } else { t.artist.clone() },
            ),
            _ => ("Nothing playing".to_owned(), String::new()),
        };

        // Header: artwork, title and artist, the see-through switch and the close button.
        let cover = at(12.0, 12.0, 36.0, 36.0);
        self.draw_cover(p, cover, 10.0, 16.0);
        let close = at(276.0, 14.0, 32.0, 32.0);
        let blend = at(234.0, 14.0, 32.0, 32.0);
        let text_left = cover.right() + 10.0;
        let text_w = blend.left() - 10.0 - text_left;
        let tg = paint::truncated(p, &title, Style::new(13.5, Weight::Extrabold, 18.0).tracking(-0.01), text_w, Align::LEFT);
        let ag = paint::truncated(p, &artist, Style::new(11.5, Weight::Semibold, 16.0), text_w, Align::LEFT);
        let fx = Fx { shadows, ..Fx::default() };
        paint::text(p, &tg, pos2(text_left, cover.top() + 1.0), white(1.0), fx);
        paint::text(p, &ag, pos2(text_left, cover.top() + 19.0), white(0.55), fx);

        let button = self.button(ui, "see-through", blend, true, interactive);
        let fill = match (see_through, button.hovered) {
            (true, false) => white(0.25),
            (true, true) => white(0.35),
            (false, false) => white(0.10),
            (false, true) => white(0.18),
        };
        p.circle_filled(blend.center(), 16.0, fill);
        paint::icon(p, Icon::Blend, blend.center(), 16.0, white(1.0), 2.5);
        if button.clicked {
            self.settings.lyrics_see_through = !self.settings.lyrics_see_through;
            self.settings_changed();
        }
        let button = self.button(ui, "close-lyrics", close, true, interactive);
        let fill = match (see_through, button.hovered) {
            (true, false) => black(0.35),
            (true, true) => black(0.5),
            (false, false) => white(0.10),
            (false, true) => white(0.18),
        };
        p.circle_filled(close.center(), 16.0, fill);
        paint::icon(p, Icon::X, close.center(), 17.0, white(1.0), 2.6);
        if button.clicked {
            self.close_lyrics();
        }

        let result = match &self.lyrics {
            Lyr::Ready(result) => Some(result.clone()),
            _ => None,
        };
        let synced = result.as_ref().is_some_and(|r| r.status == LyricsStatus::Found && r.synced);
        let footer_h = if synced { 26.0 } else { 14.0 };
        let list = at(12.0, 56.0, 296.0, HEIGHT - 56.0 - footer_h - 12.0);

        match (&self.lyrics, &result) {
            (Lyr::Loading, _) => {
                let angle = (now % 1.0) as f32 * std::f32::consts::TAU;
                paint::spinner(p, list.center(), 24.0, white(0.45), 2.4, angle);
                self.wake_in(1.0 / 30.0);
            }
            (_, Some(result)) if result.status == LyricsStatus::Found => {
                self.draw_lyric_list(ui, p, list, result, scale, interactive, shadows);
            }
            _ => {
                let message = match result.as_ref().map(|r| r.status) {
                    Some(LyricsStatus::Instrumental) => "♪  Instrumental",
                    Some(LyricsStatus::None) => "No lyrics found for this song",
                    Some(LyricsStatus::Error) => "Couldn't reach LRCLIB. Lyrics come back once you're online.",
                    _ => "Nothing playing",
                };
                let galley = paint::wrapped(p, message, Style::new(14.0, Weight::Bold, 20.0), list.width() - 48.0, usize::MAX, Align::Center);
                paint::text(p, &galley, pos2(list.center().x, list.center().y - galley.size().y / 2.0), white(0.5), fx);
            }
        }

        let footer = at(12.0, HEIGHT - 12.0 - footer_h + 6.0, 296.0, footer_h - 6.0);
        if synced {
            self.draw_nudge(ui, p, Rect::from_min_size(footer.min, vec2(footer.width(), 24.0)), interactive, shadows);
        } else {
            let text = match &result {
                Some(r) if !r.source.is_empty() => format!("Lyrics from {}", r.source),
                _ => "Lyrics from LRCLIB, Unison and LiriQo".to_owned(),
            };
            let galley = paint::line(p, &text, Style::new(10.0, Weight::Semibold, 12.0).tracking(0.02));
            paint::text(p, &galley, pos2(footer.center().x - galley.size().x / 2.0, footer.top()), white(0.3), fx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_lyric_list(&mut self, ui: &Ui, p: &Painter, list: Rect, result: &Arc<LyricsResult>, scale: f32, interactive: bool, shadows: &[Shade]) {
        let now = self.now;
        let synced = result.synced;
        let open = interactive && self.view == View::Lyrics;
        let state = &mut self.lyrics_view;
        let song = format!("{}|{}|{}", self.track_key.as_deref().unwrap_or(""), result.lines.len(), result.synced);
        if state.lines_of != song {
            // A new song starts at the top.
            *state = State { lines_of: song, current: self.current, previous: self.current, ..State::default() };
        }
        if !open {
            // Opened again: scroll to the sung line straight away.
            state.followed = None;
        }
        if state.current != self.current {
            state.previous = state.current;
            state.current = self.current;
            state.changed_at = now;
        }

        // Synced lines are big, plain text a bit smaller, both times the size setting.
        let px = |v: f32| (v * scale * 10.0).round() / 10.0;
        let line_style = if synced {
            Style::new(px(21.0), Weight::Extrabold, px(27.0)).tracking(-0.015)
        } else {
            Style::new(px(16.0), Weight::Bold, px(23.0))
        };
        let width = list.width() - 12.0;
        let note = Style::new(11.0, Weight::Bold, 16.0);
        let mut rows = Vec::new();
        let mut y = if synced { 24.0 } else { 20.0 };
        let push_note = |rows: &mut Vec<Row>, y: &mut f32, text: String, alpha: f32| {
            let galley = paint::truncated(p, &text, note, width, Align::LEFT);
            rows.push(Row { galley, top: *y, height: 16.0, index: None, color: alpha });
            *y += 16.0 + 16.0;
        };
        if let Some((title, artist)) = &result.guess {
            push_note(&mut rows, &mut y, format!("CLOSEST MATCH · {title} – {artist}"), 0.4);
        }
        if synced && (self.speed - 1.0).abs() > 1e-3 {
            let kind = if self.speed > 1.0 { "SPED UP" } else { "SLOWED" };
            let speed = format!("{:.2}", self.speed);
            let speed = speed.strip_suffix('0').unwrap_or(&speed);
            push_note(&mut rows, &mut y, format!("{kind} · timed for {speed}× speed"), 0.4);
        }
        if !synced {
            push_note(&mut rows, &mut y, "NOT SYNCED TO THE SONG".to_owned(), 0.35);
        }
        for (index, lyric) in result.lines.iter().enumerate() {
            let text = if lyric.text.is_empty() && synced { "♪" } else { lyric.text.as_str() };
            if text.is_empty() {
                y += 16.0;
                continue;
            }
            let galley = paint::wrapped(p, text, line_style, width, usize::MAX, Align::LEFT);
            let height = galley.size().y;
            rows.push(Row { galley, top: y, height, index: Some(index), color: 0.85 });
            y += height + if synced { 14.0 } else { 6.0 };
        }
        let credit_top = y + 24.0 - if synced { 14.0 } else { 6.0 };
        let content_h = credit_top + 16.0 + if synced { list.width() * 0.55 } else { 40.0 };
        let max_scroll = (content_h - list.height()).max(0.0);

        // Follow the song: the sung line sits a third of the way down.
        let state = &mut self.lyrics_view;
        if open && synced && now >= state.manual_until && state.followed != Some(state.current) {
            let target = match state.current.and_then(|c| rows.iter().find(|r| r.index == Some(c))) {
                Some(row) => row.top - list.height() * 0.34 + row.height / 2.0,
                None => 0.0,
            };
            let target = target.clamp(0.0, max_scroll);
            if state.scroll == 0.0 && state.current.is_none_or(|c| c == 0) {
                state.scroll = target;
                state.scroll_tween = None;
            } else {
                let mut tween = Tween::new(state.scroll);
                tween.set(target, now, 0.5, 0.0, anim::ease_out);
                state.scroll_tween = Some(tween);
            }
            state.followed = Some(state.current);
        }
        if let Some(tween) = state.scroll_tween {
            state.scroll = tween.value(now);
            if tween.moving(now) {
                self.moving = true;
            } else {
                state.scroll_tween = None;
            }
        }
        // Scrolling by hand.
        let over_list = self.cursor.is_some_and(|c| list.contains(c));
        let state = &mut self.lyrics_view;
        if open && over_list {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if delta != 0.0 {
                state.scroll = (state.scroll - delta).clamp(0.0, max_scroll);
                state.scroll_tween = None;
                state.manual_until = now + MANUAL_SCROLL_HOLD;
                state.followed = None;
                self.moving = true;
            }
        }
        let state = &mut self.lyrics_view;
        state.scroll = state.scroll.clamp(0.0, max_scroll);
        if state.manual_until > now {
            let until = state.manual_until;
            self.wake_in(until - now + 0.01);
        }

        let state = &self.lyrics_view;
        let scroll = state.scroll;
        let change = anim::ease_out(((now - state.changed_at) as f32 / LINE_FADE).clamp(0.0, 1.0));
        if change < 1.0 {
            self.moving = true;
        }
        let (current, previous) = (state.current, state.previous);
        let brightness = |index: usize, current: Option<usize>| match current {
            Some(c) if index == c => 1.0,
            Some(c) if index < c => 0.5,
            _ => 0.3,
        };
        let clip = p.with_clip_rect(list.intersect(p.clip_rect()));
        let fade = Fade { rect: list, top: FADE_TOP, bottom: FADE_BOTTOM, left: 0.0, right: 0.0 };
        let can_seek = self.track.as_ref().is_some_and(|t| t.can_seek);
        let glow = paint::glow(self.palette.tint, 0.35);
        let mut seek_to = None;
        for row in &rows {
            let top = list.top() + row.top - scroll;
            if top > list.bottom() || top + row.height < list.top() {
                continue;
            }
            let pos = pos2(list.left() + 6.0, top);
            let rect = Rect::from_min_size(pos, vec2(width, row.height));
            let Some(index) = row.index else {
                paint::text(&clip, &row.galley, pos, white(row.color), Fx { fade: Some(fade), shadows, ..Fx::default() });
                continue;
            };
            let mut alpha = row.color;
            let mut line_scale = 1.0;
            let mut hovered = false;
            if synced {
                let was = brightness(index, previous);
                let is = brightness(index, current);
                alpha = was + (is - was) * change;
                let was_scale = if previous == Some(index) { 1.02 } else { 1.0 };
                let is_scale = if current == Some(index) { 1.02 } else { 1.0 };
                line_scale = was_scale + (is_scale - was_scale) * change;
                if open && can_seek && rect.intersects(list) {
                    let response = ui.interact(rect.intersect(list), Id::unique(("lyric", index)), Sense::click());
                    hovered = response.hovered() && self.hovered && current != Some(index);
                    if response.clicked() {
                        seek_to = Some(result.lines[index].time_ms);
                    }
                }
                if hovered {
                    alpha = alpha.max(0.75);
                }
            }
            let mut layers: Vec<Shade> = shadows.to_vec();
            if current == Some(index) {
                layers.extend(glow.iter().map(|g| Shade { color: paint::with_alpha(g.color, change), ..*g }));
            }
            let pivot = pos2(pos.x, top + row.height / 2.0);
            paint::text(&clip, &row.galley, pos, white(alpha), Fx { scale: line_scale, pivot, fade: Some(fade), shadows: &layers });
        }
        if let Some(source) = (!result.source.is_empty()).then_some(&result.source) {
            let top = list.top() + credit_top - scroll;
            if top < list.bottom() && top + 16.0 > list.top() {
                let style = Style::new(11.0, Weight::Semibold, 16.0);
                let lead = paint::line(p, "Lyrics from ", style);
                let name = paint::line(p, source, Style { weight: Weight::Bold, ..style });
                let fx = Fx { fade: Some(fade), shadows, ..Fx::default() };
                paint::text(&clip, &lead, pos2(list.left() + 6.0, top), white(0.4), fx);
                paint::text(&clip, &name, pos2(list.left() + 6.0 + lead.size().x, top), white(0.6), fx);
            }
        }
        if let Some(time_ms) = seek_to {
            // The line's time is in the lyrics' own timing: back to the track's, nudge taken off.
            let target = (time_ms / self.speed - self.offset()).max(0.0);
            self.source.send(MediaCommand::Seek(target));
        }
        if open && synced {
            self.wake_for_next_line();
        }
    }

    /// "‹ Later · In sync · Sooner ›": lyrics running early or late (another version of the
    /// song) are moved a quarter second a press, kept for this song while the app runs.
    fn draw_nudge(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool, shadows: &[Shade]) {
        let now = self.now;
        let offset = self.offset();
        let style = Style::new(10.5, Weight::Bold, 24.0);
        let fx = Fx { shadows, ..Fx::default() };
        let middle = paint::line(p, &nudge_text(offset), style);
        let later = paint::line(p, "Later", style);
        let sooner = paint::line(p, "Sooner", style);
        let middle_w = middle.size().x.max(86.0 - 16.0) + 16.0;
        let later_w = later.size().x + 14.0 + 2.0 + 16.0;
        let sooner_w = sooner.size().x + 14.0 + 2.0 + 16.0;
        let total = later_w + middle_w + sooner_w + 8.0;
        let mut x = rect.center().x - total / 2.0;
        let later_rect = Rect::from_min_size(pos2(x, rect.top()), vec2(later_w, 24.0));
        x += later_w + 4.0;
        let middle_rect = Rect::from_min_size(pos2(x, rect.top()), vec2(middle_w, 24.0));
        x += middle_w + 4.0;
        let sooner_rect = Rect::from_min_size(pos2(x, rect.top()), vec2(sooner_w, 24.0));

        let mut step = None;
        for (id, r, galley, sign, chevron) in [
            ("nudge-later", later_rect, &later, -1.0, Icon::ChevronLeft),
            ("nudge-sooner", sooner_rect, &sooner, 1.0, Icon::ChevronRight),
        ] {
            self.no_drag.push(r);
            let (hovered, pressed, released) = if interactive {
                let response = ui.interact(r, Id::unique(id), Sense::click());
                (response.hovered() && self.hovered, response.is_pointer_button_down_on(), !response.is_pointer_button_down_on())
            } else {
                (false, false, true)
            };
            if hovered {
                p.rect_filled(r, 12.0, white(0.12));
            }
            let color = white(if hovered { 1.0 } else { 0.6 });
            let (icon_x, text_x) = if sign < 0.0 { (r.left() + 8.0 + 7.0, r.left() + 8.0 + 16.0) } else { (r.right() - 8.0 - 7.0, r.left() + 8.0) };
            paint::icon(p, chevron, pos2(icon_x, r.center().y), 14.0, color, 2.6);
            paint::text(p, galley, pos2(text_x, r.top()), color, fx);
            let held = self.lyrics_view.nudge.is_some_and(|(s, _)| s == sign * NUDGE_MS);
            if pressed && !held {
                step = Some(sign * NUDGE_MS);
                self.lyrics_view.nudge = Some((sign * NUDGE_MS, now + NUDGE_REPEAT_DELAY));
            } else if pressed && held {
                if let Some((s, next)) = self.lyrics_view.nudge
                    && now >= next
                {
                    step = Some(s);
                    self.lyrics_view.nudge = Some((s, now + NUDGE_REPEAT));
                }
            } else if released && held {
                self.lyrics_view.nudge = None;
            }
        }
        if let Some((_, next)) = self.lyrics_view.nudge {
            self.wake_in(next - now);
        }

        self.no_drag.push(middle_rect);
        let mut middle_hovered = false;
        if interactive && offset != 0.0 {
            let response = ui.interact(middle_rect, Id::unique("nudge-reset"), Sense::click());
            middle_hovered = response.hovered() && self.hovered;
            if response.clicked() {
                step = Some(-offset);
            }
        }
        if middle_hovered {
            p.rect_filled(middle_rect, 12.0, white(0.12));
        }
        let color = white(if offset == 0.0 { 0.35 } else { 0.8 });
        paint::text(p, &middle, pos2(middle_rect.center().x - middle.size().x / 2.0, middle_rect.top()), color, fx);

        if let Some(step) = step {
            self.nudge_lyrics(step);
        }
    }

    /// Moves this song's lyrics by so many ms (positive: sooner).
    pub(super) fn nudge_lyrics(&mut self, step: f64) {
        let Some(key) = self.track_key.clone() else { return };
        let value = self.offsets.get(&key).copied().unwrap_or(0.0) + step;
        if value.abs() < 1e-6 {
            self.offsets.remove(&key);
        } else {
            self.offsets.insert(key, value);
        }
        self.lyrics_view.followed = None;
    }
}

/// "In sync", "0.25s sooner".
pub fn nudge_text(offset: f64) -> String {
    if offset == 0.0 {
        return "In sync".to_owned();
    }
    let seconds = format!("{:.2}", offset.abs() / 1000.0);
    let seconds = seconds.strip_suffix('0').unwrap_or(&seconds);
    format!("{seconds}s {}", if offset > 0.0 { "sooner" } else { "later" })
}
