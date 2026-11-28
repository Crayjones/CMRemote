//! Icons exactly as Qt shows them: the same embedded files, the same ICO
//! frame choice as `QIcon` (the smallest frame covering the device size,
//! highest color depth among equal sizes), and `ThemeIcons::dark`'s recoloring
//! for the dark theme (app/ThemeIcons.cpp, ported line for line).

use gpui_kit::*;
use image::{ImageFormat, RgbaImage};
use smallvec::smallvec;
use std::collections::HashMap;
use std::sync::Arc;

/// Logical icon size used everywhere in the shell (toolbar iconSize, tree rows).
pub const ICON: f32 = 16.;

#[derive(Default)]
pub struct IconCache {
    images: HashMap<(String, bool, Mode, u32, Filter), Option<Arc<RenderImage>>>,
}

impl Global for IconCache {}

/// QIcon::Mode, with the palette color its generated pixmap derives from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Mode {
    Normal,
    /// The disabled Window color (QCommonStyle's gray ramp).
    Disabled([u8; 3]),
    /// The Highlight color, laid over the icon at 30 % (SourceAtop).
    Selected([u8; 3]),
}

/// How a pixmap smaller than the device size reaches it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Filter {
    /// QIcon::pixmap(size, dpr) (toolbars, buttons, the property grid): a smooth
    /// QPixmap::scaled.
    Smooth,
    /// QIcon::paint (item views: the connection tree, the notification list):
    /// QPixmapIconEngine keeps the small pixmap and QPainter::drawPixmap scales it
    /// without SmoothPixmapTransform, i.e. nearest neighbor.
    Nearest,
}

impl Mode {
    pub fn rgb(color: Rgba) -> [u8; 3] {
        [color.r, color.g, color.b].map(|v| (v * 255.).round() as u8)
    }
}

/// The image Qt paints for `path` (an embedded resource path such as
/// `original/AddItem_16x.png`) at `ICON` logical pixels and this scale, scaled
/// up to the device size with `filter` when the file has no frame that large.
pub fn icon_filtered(path: &str, dark: bool, mode: Mode, scale: f32, filter: Filter, cx: &mut App) -> Option<Arc<RenderImage>> {
    let device = (ICON * scale).round() as u32;
    if !cx.has_global::<IconCache>() {
        cx.set_global(IconCache::default());
    }
    let key = (path.to_string(), dark, mode, device, filter);
    if let Some(found) = cx.global::<IconCache>().images.get(&key) {
        return found.clone();
    }
    let image = decode(path, device).map(|mut rgba| {
        if dark {
            dark_image(&mut rgba);
        }
        match mode {
            Mode::Normal => {}
            Mode::Disabled(window) => disabled_image(&mut rgba, window),
            Mode::Selected(highlight) => selected_image(&mut rgba, highlight),
        }
        // Qt paints a smaller pixmap scaled by the painter: bilinear on
        // premultiplied pixels. GPUI would filter straight-alpha texels, letting the
        // color of transparent pixels bleed into edges, so scale here and draw 1:1.
        if rgba.width() < device {
            rgba = match filter {
                Filter::Smooth => upscale(&rgba, device),
                Filter::Nearest => image::imageops::resize(&rgba, device, device, image::imageops::FilterType::Nearest),
            };
        }
        // RenderImage holds BGRA.
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Arc::new(RenderImage::new(smallvec![image::Frame::new(rgba)]))
    });
    cx.global_mut::<IconCache>().images.insert(key, image.clone());
    image
}

fn decode(path: &str, device: u32) -> Option<RgbaImage> {
    let bytes = cmremote_assets::bytes(path)?;
    if path.to_ascii_lowercase().ends_with(".ico") {
        return decode_ico(bytes, device);
    }
    image::load_from_memory_with_format(bytes, ImageFormat::Png).ok().map(|i| i.to_rgba8())
}

/// QPixmapIconEngine: every ICO frame is a candidate; the best match is the
/// smallest frame at least as large as the device size, else the largest.
/// Among frames of one size the deepest wins.
fn decode_ico(bytes: &[u8], device: u32) -> Option<RgbaImage> {
    let count = u16::from_le_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
    let mut entries = Vec::new();
    for index in 0..count {
        let entry = bytes.get(6 + index * 16..6 + (index + 1) * 16)?;
        let side = |b: u8| if b == 0 { 256 } else { u32::from(b) };
        let depth = u16::from_le_bytes([entry[6], entry[7]]);
        entries.push((side(entry[0]), depth, entry));
    }
    let covering = entries.iter().filter(|(s, ..)| *s >= device).map(|(s, ..)| *s).min();
    let size = covering.or_else(|| entries.iter().map(|(s, ..)| *s).max())?;
    let (_, _, entry) = entries.iter().filter(|(s, ..)| *s == size).max_by_key(|(_, depth, _)| *depth)?;
    // A one-frame ICO holding only the chosen entry, decoded by the image crate.
    let length = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
    let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
    let mut single = vec![0, 0, 1, 0, 1, 0];
    single.extend_from_slice(&entry[..12]);
    single.extend_from_slice(&22u32.to_le_bytes());
    single.extend_from_slice(bytes.get(offset..offset + length)?);
    image::load_from_memory_with_format(&single, ImageFormat::Ico).ok().map(|i| i.to_rgba8())
}

// ---- ThemeIcons::dark -------------------------------------------------------

const ACCENTS: [(u32, u32); 3] = [(0x00539c, 0x3794ff), (0xa1260d, 0xf48771), (0x388a34, 0x89d185)];

fn near(p: [u8; 4], rgb: u32) -> bool {
    let c = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8];
    (0..3).all(|i| (i32::from(p[i]) - i32::from(c[i])).abs() <= 3)
}

/// Gray level of a neutral pixel, or -1 for a colored one.
fn gray(p: [u8; 4]) -> i32 {
    let high = i32::from(p[0].max(p[1]).max(p[2]));
    let low = i32::from(p[0].min(p[1]).min(p[2]));
    if high - low <= 6 { (high + low) / 2 } else { -1 }
}

/// Visual Studio-style icons: a dark-gray glyph inside a #f6f6f6 outline, or a small all-gray shape.
fn vs_style(image: &RgbaImage) -> bool {
    let (mut glyph, mut outline, mut opaque, mut colored) = (0, 0, 0u32, false);
    for p in image.pixels() {
        if p.0[3] < 200 {
            continue;
        }
        opaque += 1;
        let level = gray(p.0);
        if level < 0 {
            colored = true;
        } else if (0x30..=0x60).contains(&level) {
            glyph += 1;
        } else if near(p.0, 0xf6f6f6) {
            outline += 1;
        }
    }
    glyph >= 6 && (outline >= 4 || (!colored && opaque * 2 < image.width() * image.height()))
}

pub fn dark_image(image: &mut RgbaImage) {
    if !vs_style(image) {
        return;
    }
    for p in image.pixels_mut() {
        if p.0[3] == 0 {
            continue;
        }
        let level = gray(p.0);
        let mut to = -1;
        if (0..=0x9c).contains(&level) {
            to = (312 - level).min(255);
        } else if level >= 0xe8 {
            to = 0x25 + (0xf6 - level.min(0xf6));
        }
        if to >= 0 {
            let v = to as u8;
            p.0 = [v, v, v, p.0[3]];
            continue;
        }
        if let Some((_, to)) = ACCENTS.iter().find(|(from, _)| near(p.0, *from)) {
            p.0 = [(to >> 16) as u8, (to >> 8) as u8, *to as u8, p.0[3]];
        }
    }
}

/// Bilinear upscale in premultiplied space with pixel-center alignment and edge
/// clamping (QPainter's smooth transformed fetch), returned with straight alpha.
fn upscale(image: &RgbaImage, size: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let premultiplied = |x: i64, y: i64| -> [f32; 4] {
        let p = image.get_pixel(x.clamp(0, w as i64 - 1) as u32, y.clamp(0, h as i64 - 1) as u32).0;
        let a = p[3] as f32 / 255.;
        [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, p[3] as f32]
    };
    let mut out = RgbaImage::new(size, size);
    for oy in 0..size {
        let fy = (oy as f32 + 0.5) * h as f32 / size as f32 - 0.5;
        let (y0, ty) = (fy.floor() as i64, fy - fy.floor());
        for ox in 0..size {
            let fx = (ox as f32 + 0.5) * w as f32 / size as f32 - 0.5;
            let (x0, tx) = (fx.floor() as i64, fx - fx.floor());
            let (a, b, c, d) = (premultiplied(x0, y0), premultiplied(x0 + 1, y0), premultiplied(x0, y0 + 1), premultiplied(x0 + 1, y0 + 1));
            let mut v = [0f32; 4];
            for i in 0..4 {
                v[i] = (a[i] * (1. - tx) + b[i] * tx) * (1. - ty) + (c[i] * (1. - tx) + d[i] * tx) * ty;
            }
            let alpha = v[3];
            let px = if alpha <= 0. {
                [0, 0, 0, 0]
            } else {
                let un = |c: f32| (c / (alpha / 255.)).round().clamp(0., 255.) as u8;
                [un(v[0]), un(v[1]), un(v[2]), alpha.round() as u8]
            };
            out.put_pixel(ox, oy, image::Rgba(px));
        }
    }
    out
}

/// QCommonStyle::generatedIconPixmap(QIcon::Selected): Highlight at alpha 0.3, SourceAtop.
pub fn selected_image(image: &mut RgbaImage, highlight: [u8; 3]) {
    for p in image.pixels_mut() {
        for c in 0..3 {
            p.0[c] = (0.3 * highlight[c] as f32 + 0.7 * p.0[c] as f32).round() as u8;
        }
    }
}

/// QCommonStyle::generatedIconPixmap(QIcon::Disabled): a gray ramp through the window color.
pub fn disabled_image(image: &mut RgbaImage, window: [u8; 3]) {
    let [red, green, blue] = window.map(i32::from);
    let mut table = [[0u8; 3]; 256];
    for i in 0..128 {
        for (c, base) in [red, green, blue].into_iter().enumerate() {
            table[i][c] = ((base * ((i as i32) << 1)) >> 8) as u8;
            table[i + 128][c] = (base + ((i as i32) << 1)).min(255) as u8;
        }
    }
    let mut intensity = (77 * red + 150 * green + 28 * blue) / 255;
    let factor = 191;
    if (red - factor > green && red - factor > blue)
        || (green - factor > red && green - factor > blue)
        || (blue - factor > red && blue - factor > green)
    {
        intensity = (intensity + 91).min(255);
    } else if intensity <= 128 {
        intensity -= 51;
    }
    for p in image.pixels_mut() {
        let [r, g, b, a] = p.0.map(i32::from);
        let gray = (r * 11 + g * 16 + b * 5) / 32;
        let ci = (gray / 3 + (130 - intensity / 3)) as usize;
        let [r, g, b] = table[ci.min(255)];
        p.0 = [r, g, b, a as u8];
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, decode_ico};

    #[test]
    fn ico_frame_choice_matches_qicon() {
        let bytes = cmremote_assets::bytes("original/Connection.ico").unwrap();
        assert_eq!(decode_ico(bytes, 32).unwrap().dimensions(), (32, 32));
        assert_eq!(decode_ico(bytes, 16).unwrap().dimensions(), (16, 16));
        assert_eq!(decode_ico(bytes, 33).unwrap().dimensions(), (40, 40));
        // Single-frame icons are scaled by the painter, like Qt.
        assert_eq!(decode("connection-icons/SSH.ico", 32).unwrap().dimensions(), (16, 16));
        assert_eq!(decode("original/AddItem_16x.png", 32).unwrap().dimensions(), (16, 16));
    }
}
