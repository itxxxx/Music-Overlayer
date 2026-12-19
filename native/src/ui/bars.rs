//! The moving bars (visualizer-bars.tsx): five on the pill, 26 over the cover. They follow the
//! music's levels while active, and once inactive they sink to their resting height and stop,
//! so a paused or hidden overlay draws nothing for them.

use eframe::egui::{Color32, CornerRadius, Painter, Rect, pos2, vec2};

/// While the bars move they are redrawn this often (widget.tsx BARS_FPS): smooth enough for
/// bars, half the frames of everything else that moves.
pub const FPS: f64 = 30.0;
/// How many bars the pill and the cover have.
pub const PILL: usize = 5;
pub const CARD: usize = 26;

/// How the bars look.
pub struct Look {
    pub count: usize,
    /// Resting height, 0..1.
    pub floor: f32,
    pub gap: f32,
    /// Width of each bar; None shares the box's width.
    pub bar_width: Option<f32>,
    /// Fully rounded ends.
    pub round: bool,
    pub radius_top: f32,
    pub radius_bottom: f32,
    pub color: Color32,
}

/// One set of bars' current heights.
#[derive(Default)]
pub struct Bars {
    levels: Vec<f32>,
}

impl Bars {
    /// Moves the bars one frame. `levels` is what the music measures now (already smoothed),
    /// or None when the bars aren't active: then they sink to rest. Returns true while they
    /// move.
    pub fn step(&mut self, count: usize, levels: Option<&[f32]>, dt: f32) -> bool {
        if self.levels.len() != count {
            self.levels = vec![0.0; count];
        }
        match levels {
            Some(levels) => {
                for (bar, level) in self.levels.iter_mut().zip(levels) {
                    *bar = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
                }
                true
            }
            None => {
                // visualizer-bars.tsx settles by 0.82 per 60 Hz frame; scaled by the time passed.
                let keep = 0.82f32.powf((dt * 60.0).clamp(0.25, 4.0));
                let mut moving = false;
                for bar in &mut self.levels {
                    *bar = if *bar > 0.004 { *bar * keep } else { 0.0 };
                    moving |= *bar > 0.0;
                }
                moving
            }
        }
    }

    pub fn paint(&self, p: &Painter, rect: Rect, look: &Look, alpha: f32) {
        let count = look.count;
        if count == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 || alpha <= 0.001 {
            return;
        }
        let color = look.color.gamma_multiply(alpha.clamp(0.0, 1.0));
        let bar = look.bar_width.unwrap_or_else(|| ((rect.width() - look.gap * (count - 1) as f32) / count as f32).max(1.0));
        let left = rect.left() + (rect.width() - (bar * count as f32 + look.gap * (count - 1) as f32)) / 2.0;
        for i in 0..count {
            let level = self.levels.get(i).copied().unwrap_or(0.0);
            let h = level.clamp(look.floor, 1.0) * rect.height();
            let limit = (bar / 2.0).min(h / 2.0);
            let (top, bottom) = if look.round { (limit, limit) } else { (look.radius_top.min(limit), look.radius_bottom.min(limit)) };
            let r = Rect::from_min_size(pos2(left + i as f32 * (bar + look.gap), rect.bottom() - h), vec2(bar, h));
            let radius = CornerRadius { nw: top.round() as u8, ne: top.round() as u8, sw: bottom.round() as u8, se: bottom.round() as u8 };
            p.rect_filled(r, radius, color);
        }
    }
}
