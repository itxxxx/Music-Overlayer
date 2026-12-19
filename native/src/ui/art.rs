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
}

impl Default for Palette {
    fn default() -> Self {
        Palette { tint: hsl(262.0, 0.90, 0.86), tint_ink: hsl(262.0, 0.42, 0.18), base: hsl(262.0, 0.14, 0.11) }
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

const MIPMAPPED: TextureOptions = TextureOptions {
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
        let palette = extract_palette(&image);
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

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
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
        return Palette { tint: hsl(0.0, 0.0, 0.90), tint_ink: hsl(0.0, 0.0, 0.12), base: hsl(0.0, 0.0, 0.10) };
    }
    let hue = (y.atan2(x).to_degrees() + 360.0).round() % 360.0;
    let saturation = (saturation_sum / weight_sum * 100.0).clamp(42.0, 88.0).round();
    Palette {
        tint: hsl(hue, saturation / 100.0, 0.85),
        tint_ink: hsl(hue, 0.45, 0.16),
        base: hsl(hue, (saturation / 3.0).min(30.0).round() / 100.0, 0.10),
    }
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
fn saturate([r, g, b]: [f32; 3], s: f32) -> [f32; 3] {
    [
        (0.213 + 0.787 * s) * r + (0.715 - 0.715 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 + 0.285 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 - 0.715 * s) * g + (0.072 + 0.928 * s) * b,
    ]
}

/// One horizontal and one vertical box pass, edges clamped.
fn box_blur(pixels: &mut [[f32; 3]], w: usize, h: usize, radius: usize) {
    let mut line = vec![[0.0f32; 3]; w.max(h)];
    let r = radius as isize;
    let n = (2 * radius + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0f32; 3];
            for k in -r..=r {
                let xx = (x as isize + k).clamp(0, w as isize - 1) as usize;
                let p = pixels[y * w + xx];
                for c in 0..3 {
                    sum[c] += p[c];
                }
            }
            line[x] = sum.map(|v| v / n);
        }
        pixels[y * w..(y + 1) * w].copy_from_slice(&line[..w]);
    }
    for x in 0..w {
        for y in 0..h {
            let mut sum = [0.0f32; 3];
            for k in -r..=r {
                let yy = (y as isize + k).clamp(0, h as isize - 1) as usize;
                let p = pixels[yy * w + x];
                for c in 0..3 {
                    sum[c] += p[c];
                }
            }
            line[y] = sum.map(|v| v / n);
        }
        for y in 0..h {
            pixels[y * w + x] = line[y];
        }
    }
}
