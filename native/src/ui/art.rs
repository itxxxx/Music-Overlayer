//! Artwork: the cover decoded once per track into a texture, the colours taken from it (as
//! palette.ts does) and the card's blurred backdrop, made once on the CPU and drawn stretched.

use eframe::egui::{self, Color32, ColorImage, TextureFilter, TextureHandle, TextureOptions, TextureWrapMode};
use image::imageops::FilterType;
use image::{Rgba, RgbaImage};

/// Colours sampled from the artwork, so the widget takes on each song's colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// Pastel accent: play button, active states, the floating line's hover glow.
    pub tint: Color32,
    /// Ink that reads on top of `tint`.
    pub tint_ink: Color32,
    /// Dark base under the blurred artwork.
    pub base: Color32,
    /// The picture's three main colours, for the visualizer and the light around the mouse.
    pub accents: [Color32; 3],
}

impl Palette {
    /// From a picture's own main colours; None when it's black and white.
    pub fn of_picture(image: &RgbaImage) -> Option<Palette> {
        let [first, second, third] = main_colors(image)?;
        let accent = |(h, s): (f32, f32)| hsl(h, s, 0.68);
        Some(Palette {
            tint: hsl(first.0, first.1.min(0.88), 0.82),
            tint_ink: hsl(first.0, 0.45, 0.16),
            base: hsl(first.0, first.1 / 3.0, 0.10),
            // The strongest in the middle.
            accents: [second, first, third].map(accent),
        })
    }

    /// This one at 0, the other at 1.
    pub fn mix(self, other: Palette, t: f32) -> Palette {
        let mix = |a, b| lerp_color(a, b, t.clamp(0.0, 1.0));
        Palette {
            tint: mix(self.tint, other.tint),
            tint_ink: mix(self.tint_ink, other.tint_ink),
            base: mix(self.base, other.base),
            accents: [0, 1, 2].map(|i| mix(self.accents[i], other.accents[i])),
        }
    }

    /// The three colours as one run, from the left (0) to the right (1).
    pub fn accent(&self, t: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0) * 2.0;
        if t < 1.0 { lerp_color(self.accents[0], self.accents[1], t) } else { lerp_color(self.accents[1], self.accents[2], t - 1.0) }
    }
}

const GREYS: [f32; 3] = [0.74, 0.92, 0.82];

impl Default for Palette {
    fn default() -> Self {
        Palette { tint: hsl(262.0, 0.90, 0.86), tint_ink: hsl(262.0, 0.42, 0.18), base: hsl(262.0, 0.14, 0.11), accents: [225.0, 262.0, 310.0].map(|h| hsl(h, 0.85, 0.74)) }
    }
}

/// A decoded cover, ready for the GPU.
pub struct Art {
    pub key: String,
    pub cover: TextureHandle,
    /// Width / height of the cover, for object-cover cropping.
    pub aspect: f32,
    pub backdrop: TextureHandle,
    pub palette: Palette,
}

/// Size of the backdrop image: a small version of the card's 320x470, drawn stretched (the
/// blur hides that it's small).
const BACKDROP_W: u32 = 64;
const BACKDROP_H: u32 = 94;
/// Largest cover kept: the card's artwork is 296 points wide, about 450 pixels at 150%.
const COVER_MAX: u32 = 512;

pub const MIPMAPPED: TextureOptions = TextureOptions {
    magnification: TextureFilter::Linear,
    minification: TextureFilter::Linear,
    wrap_mode: TextureWrapMode::ClampToEdge,
    mipmap_mode: Some(TextureFilter::Linear),
};

impl Art {
    pub fn decode(ctx: &egui::Context, key: &str, bytes: &[u8]) -> Option<Art> {
        let image = image::load_from_memory(bytes).ok()?.to_rgba8();
        if image.width() == 0 || image.height() == 0 {
            return None;
        }
        let aspect = image.width() as f32 / image.height() as f32;
        let mut palette = extract_palette(&image);
        if let Some(picture) = Palette::of_picture(&image) {
            palette.accents = picture.accents;
        }
        let backdrop = make_backdrop(&image, palette.base);
        let cover = if image.width().max(image.height()) > COVER_MAX {
            let scale = COVER_MAX as f32 / image.width().max(image.height()) as f32;
            let w = ((image.width() as f32 * scale).round() as u32).max(1);
            let h = ((image.height() as f32 * scale).round() as u32).max(1);
            image::imageops::resize(&image, w, h, FilterType::Triangle)
        } else {
            image
        };
        let cover = ctx.load_texture(format!("cover:{key}"), to_color_image(&cover), MIPMAPPED);
        let backdrop = ctx.load_texture(format!("backdrop:{key}"), to_color_image(&backdrop), TextureOptions::LINEAR);
        Some(Art { key: key.to_owned(), cover, aspect, backdrop, palette })
    }
}

fn to_color_image(image: &RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw())
}

/// A vertical gradient strip, drawn stretched over a rounded rect as its texture: egui has no
/// gradient fills, but a textured rect keeps the rounded, anti-aliased edges.
pub fn gradient_texture(ctx: &egui::Context, name: &str, stops: &[(f32, Color32)]) -> TextureHandle {
    const H: usize = 64;
    let pixels = (0..H)
        .map(|i| {
            let t = i as f32 / (H - 1) as f32;
            let mut color = stops[0].1;
            for pair in stops.windows(2) {
                let ((t0, c0), (t1, c1)) = (pair[0], pair[1]);
                if t >= t0 && t <= t1 {
                    let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
                    color = lerp_color(c0, c1, f);
                }
            }
            if t > stops[stops.len() - 1].0 {
                color = stops[stops.len() - 1].1;
            }
            color
        })
        .collect();
    ctx.load_texture(name, ColorImage::new([1, H], pixels), TextureOptions::LINEAR)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    // Mixed premultiplied, as a browser does for gradients between see-through colours.
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// HSL (degrees, 0..1, 0..1) to an opaque colour.
pub fn hsl(h: f32, s: f32, l: f32) -> Color32 {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(to(r), to(g), to(b))
}

pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

/// palette.ts's extractPalette: the hue averaged as a vector over a 28x28 thumbnail, weighted
/// towards saturated, mid-light pixels.
fn extract_palette(image: &RgbaImage) -> Palette {
    let small = image::imageops::resize(image, 28, 28, FilterType::Triangle);
    let (mut x, mut y, mut weight_sum, mut saturation_sum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for Rgba([r, g, b, a]) in small.pixels().copied() {
        if a < 128 {
            continue;
        }
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let weight = s * s * (1.0 - (l - 0.5).abs() * 1.6);
        if weight <= 0.0 {
            continue;
        }
        let radians = h.to_radians();
        x += radians.cos() * weight;
        y += radians.sin() * weight;
        weight_sum += weight;
        saturation_sum += s * weight;
    }
    if weight_sum < 2.0 {
        // Black-and-white artwork: stay neutral.
        return Palette { tint: hsl(0.0, 0.0, 0.90), tint_ink: hsl(0.0, 0.0, 0.12), base: hsl(0.0, 0.0, 0.10), accents: GREYS.map(|l| hsl(0.0, 0.0, l)) };
    }
    let hue = (y.atan2(x).to_degrees() + 360.0).round() % 360.0;
    let saturation = (saturation_sum / weight_sum * 100.0).clamp(42.0, 88.0).round();
    Palette {
        tint: hsl(hue, saturation / 100.0, 0.85),
        tint_ink: hsl(hue, 0.45, 0.16),
        base: hsl(hue, (saturation / 3.0).min(30.0).round() / 100.0, 0.10),
        accents: [hue - 24.0, hue, hue + 24.0].map(|h| hsl(h, saturation / 100.0, 0.72)),
    }
}

/// The three main colours (hue, saturation), the strongest first; None when there's no colour to
/// speak of. Fewer than three: the rest are close to the ones there are.
fn main_colors(image: &RgbaImage) -> Option<[(f32, f32); 3]> {
    const BINS: usize = 36;
    let small = image::imageops::thumbnail(image, image.width().min(48), image.height().min(48));
    // Per hue: how much of it there is, and its saturation times that.
    let mut bins = [(0.0f32, 0.0f32); BINS];
    let mut seen = 0.0;
    for Rgba([r, g, b, a]) in small.pixels().copied() {
        if a < 128 {
            continue;
        }
        seen += 1.0;
        let (h, s, _) = rgb_to_hsl(r, g, b);
        let colorful = f32::from(r.max(g).max(b) - r.min(g).min(b)) / 255.0;
        if colorful > 0.06 {
            let bin = &mut bins[(h / 360.0 * BINS as f32) as usize % BINS];
            bin.0 += colorful;
            bin.1 += s * colorful;
        }
    }
    let total: f32 = bins.iter().map(|bin| bin.0).sum();
    if total < seen * 0.03 || total <= 0.0 {
        return None;
    }
    let mut found: Vec<(f32, f32)> = Vec::new();
    while found.len() < 3 {
        let around = |bins: &[(f32, f32); BINS], at: usize| -> f32 { (0..3).map(|i| bins[(at + BINS + i - 1) % BINS].0).sum() };
        let peak = (0..BINS).max_by(|&a, &b| around(&bins, a).total_cmp(&around(&bins, b)))?;
        let (mut amount, mut turn, mut saturation) = (0.0, 0.0, 0.0);
        for i in 0..3 {
            let bin = bins[(peak + BINS + i - 1) % BINS];
            amount += bin.0;
            turn += bin.0 * (i as f32 - 1.0);
            saturation += bin.1;
        }
        if amount < total * 0.05 {
            break;
        }
        let hue = (peak as f32 + 0.5 + turn / amount) * 360.0 / BINS as f32;
        found.push((hue.rem_euclid(360.0), (saturation / amount).clamp(0.5, 0.95)));
        // Colours close to this one are the same colour.
        for i in 0..7 {
            bins[(peak + BINS + i - 3) % BINS] = (0.0, 0.0);
        }
    }
    let first = *found.first()?;
    let near = |(h, s): (f32, f32), by: f32| ((h + by).rem_euclid(360.0), s);
    let second = found.get(1).copied().unwrap_or(near(first, -24.0));
    Some([first, second, found.get(2).copied().unwrap_or(near(first, 24.0))])
}

/// palette.ts's makeBackdrop: the artwork zoomed 1.5x, blurred and saturated, here laid over the
/// base colour at 62% straight away (the card draws it as one opaque image).
fn make_backdrop(image: &RgbaImage, base: Color32) -> RgbaImage {
    let (w, h) = (BACKDROP_W, BACKDROP_H);
    // object-cover, then 1.5x about the centre.
    let fit = (w as f32 / image.width() as f32).max(h as f32 / image.height() as f32) * 1.5;
    let sw = (image.width() as f32 * fit).round().max(1.0) as u32;
    let sh = (image.height() as f32 * fit).round().max(1.0) as u32;
    let scaled = image::imageops::resize(image, sw, sh, FilterType::Triangle);
    let ox = (sw.saturating_sub(w)) / 2;
    let oy = (sh.saturating_sub(h)) / 2;
    let mut pixels: Vec<[f32; 3]> = (0..w * h)
        .map(|i| {
            let p = scaled.get_pixel((ox + i % w).min(sw - 1), (oy + i / w).min(sh - 1));
            [p[0] as f32, p[1] as f32, p[2] as f32]
        })
        .collect();
    // blur(30px) on the full-size card: about 9 pixels of standard deviation at this size.
    // Three box passes of radius 8 come close to that gaussian.
    for _ in 0..3 {
        box_blur(&mut pixels, w as usize, h as usize, 8);
    }
    let base = [base.r() as f32, base.g() as f32, base.b() as f32];
    let mut out = RgbaImage::new(w, h);
    for (i, p) in pixels.iter().enumerate() {
        let s = saturate(*p, 1.35);
        let px = [0, 1, 2].map(|c| (base[c] * 0.38 + s[c] * 0.62).round().clamp(0.0, 255.0) as u8);
        out.put_pixel(i as u32 % w, i as u32 / w, Rgba([px[0], px[1], px[2], 255]));
    }
    out
}

/// CSS saturate(): the filter-effects matrix.
pub fn saturate([r, g, b]: [f32; 3], s: f32) -> [f32; 3] {
    [
        (0.213 + 0.787 * s) * r + (0.715 - 0.715 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 + 0.285 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 - 0.715 * s) * g + (0.072 + 0.928 * s) * b,
    ]
}

/// One horizontal and one vertical box pass, edges clamped. Each pixel's sum comes from its
/// neighbour's (one pixel in, one out), so a wide blur costs no more than a narrow one.
pub fn box_blur<const N: usize>(pixels: &mut [[f32; N]], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let share = 1.0 / (2 * radius + 1) as f32;
    let before = pixels.to_vec();
    for (from, to) in before.chunks_exact(w).zip(pixels.chunks_exact_mut(w)) {
        let mut sum = [0.0f32; N];
        for k in 0..=2 * radius {
            let pixel = &from[k.saturating_sub(radius).min(w - 1)];
            for c in 0..N {
                sum[c] += pixel[c];
            }
        }
        for x in 0..w {
            to[x] = sum.map(|v| v * share);
            let (new, old) = (&from[(x + radius + 1).min(w - 1)], &from[x.saturating_sub(radius)]);
            for c in 0..N {
                sum[c] += new[c] - old[c];
            }
        }
    }
    // The same downwards, a whole row at a time.
    let before = pixels.to_vec();
    let row = |y: usize| &before[y * w..(y + 1) * w];
    let mut sums = vec![[0.0f32; N]; w];
    for k in 0..=2 * radius {
        for (sum, pixel) in sums.iter_mut().zip(row(k.saturating_sub(radius).min(h - 1))) {
            for c in 0..N {
                sum[c] += pixel[c];
            }
        }
    }
    for (y, to) in pixels.chunks_exact_mut(w).enumerate() {
        let (new, old) = (row((y + radius + 1).min(h - 1)), row(y.saturating_sub(radius)));
        for (((to, sum), new), old) in to.iter_mut().zip(&mut sums).zip(new).zip(old) {
            *to = sum.map(|v| v * share);
            for c in 0..N {
                sum[c] += new[c] - old[c];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hue(color: Color32) -> f32 {
        rgb_to_hsl(color.r(), color.g(), color.b()).0
    }

    #[test]
    fn box_blur_is_the_mean_of_the_box() {
        for (w, h, radius) in [(13usize, 9usize, 2usize), (5, 4, 8), (1, 7, 3)] {
            let from: Vec<[f32; 2]> = (0..w * h).map(|i| [(i * 37 % 251) as f32, (i * 91 % 239) as f32]).collect();
            let mut blurred = from.clone();
            box_blur(&mut blurred, w, h, radius);
            let r = radius as isize;
            let at = |v: usize, by: isize, size: usize| (v as isize + by).clamp(0, size as isize - 1) as usize;
            for (i, found) in blurred.iter().enumerate() {
                for c in 0..2 {
                    let sum: f32 = (-r..=r).flat_map(|dy| (-r..=r).map(move |dx| (dx, dy))).map(|(dx, dy)| from[at(i / w, dy, h) * w + at(i % w, dx, w)][c]).sum();
                    assert!((found[c] - sum / ((2 * r + 1) * (2 * r + 1)) as f32).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn three_colours_come_from_the_picture() {
        // Mostly blue, then red, then a little green, on black.
        let image = RgbaImage::from_fn(100, 100, |x, y| match (x, y) {
            (_, 0..20) => Rgba([4, 4, 5, 255]),
            (0..50, _) => Rgba([20, 60, 220, 255]),
            (50..80, _) => Rgba([220, 30, 40, 255]),
            _ => Rgba([40, 200, 60, 255]),
        });
        let palette = Palette::of_picture(&image).unwrap();
        let [red, blue, green] = palette.accents.map(hue);
        assert!((blue - 228.0).abs() < 8.0 && (green - 127.0).abs() < 8.0, "{blue} {green}");
        assert!(red > 350.0 || red < 8.0, "{red}");
        assert!((hue(palette.tint) - 228.0).abs() < 10.0);
        assert_eq!((palette.accent(0.0), palette.accent(0.5), palette.accent(1.0)), (palette.accents[0], palette.accents[1], palette.accents[2]));
        // One colour: three shades near it. None at all: none.
        let one = Palette::of_picture(&RgbaImage::from_pixel(20, 20, Rgba([220, 120, 20, 255]))).unwrap();
        assert!(one.accents.map(hue).iter().all(|h| (0.0..70.0).contains(h)), "{:?}", one.accents);
        assert!(Palette::of_picture(&RgbaImage::from_pixel(20, 20, Rgba([90, 90, 92, 255]))).is_none());
    }
}
