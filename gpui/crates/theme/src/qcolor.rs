//! QColor's HSV arithmetic (qcolor.cpp, Qt 6.12): 16-bit components, the same
//! rounding, so derived colors (`lighter`, `darker`, Fusion's button color)
//! equal Qt's to the last bit.

use gpui_kit::Rgba;

const MAX: f32 = 65535.;

fn div_257(x: u32) -> u8 {
    ((x - (x >> 8) + 0x80) >> 8) as u8
}

#[derive(Clone, Copy, Debug)]
struct Hsv {
    hue: u32, // 0..35999, or u16::MAX for achromatic
    saturation: i64,
    value: i64,
    alpha: u8,
}

fn to_hsv(c: Rgba) -> Hsv {
    let [r8, g8, b8] = [c.r, c.g, c.b].map(|v| (v * 255.).round() as u32);
    let [r, g, b] = [r8, g8, b8].map(|v| (v * 0x101) as f32 / MAX);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let value = (max * MAX).round() as i64;
    let alpha = (c.a * 255.).round() as u8;
    if delta.abs() <= 0.00001 {
        return Hsv { hue: u16::MAX as u32, saturation: 0, value, alpha };
    }
    let saturation = ((delta / max) * MAX).round() as i64;
    let mut h = if r == max {
        (g - b) / delta
    } else if g == max {
        2. + (b - r) / delta
    } else {
        4. + (r - g) / delta
    };
    h *= 60.;
    if h < 0. {
        h += 360.;
    }
    Hsv { hue: (h * 100.).round() as u32, saturation, value, alpha }
}

fn to_rgb(c: Hsv) -> Rgba {
    let (r, g, b) = if c.saturation == 0 || c.hue == u16::MAX as u32 {
        let v = c.value as f32 / MAX;
        (v, v, v)
    } else {
        let h = if c.hue == 36000 { 0. } else { c.hue as f32 / 6000. };
        let s = c.saturation as f32 / MAX;
        let v = c.value as f32 / MAX;
        let i = h as i32;
        let f = h - i as f32;
        let p = v * (1. - s);
        if i & 1 == 1 {
            let q = v * (1. - s * f);
            match i { 1 => (q, v, p), 3 => (p, q, v), _ => (v, p, q) }
        } else {
            let t = v * (1. - s * (1. - f));
            match i { 0 => (v, t, p), 2 => (p, v, t), _ => (t, p, v) }
        }
    };
    let eight = |x: f32| div_257((x * MAX).round() as u32) as f32 / 255.;
    Rgba { r: eight(r), g: eight(g), b: eight(b), a: c.alpha as f32 / 255. }
}

/// QColor::lighter(factor).
pub fn lighter(color: Rgba, factor: u32) -> Rgba {
    if factor == 0 {
        return color;
    }
    if factor < 100 {
        return darker(color, 10000 / factor);
    }
    let mut hsv = to_hsv(color);
    let mut v = (factor as i64 * hsv.value) / 100;
    if v > MAX as i64 {
        hsv.saturation = (hsv.saturation - (v - MAX as i64)).max(0);
        v = MAX as i64;
    }
    hsv.value = v;
    to_rgb(hsv)
}

/// QColor::darker(factor).
pub fn darker(color: Rgba, factor: u32) -> Rgba {
    if factor == 0 {
        return color;
    }
    if factor < 100 {
        return lighter(color, 10000 / factor);
    }
    let mut hsv = to_hsv(color);
    hsv.value = (hsv.value * 100) / factor as i64;
    to_rgb(hsv)
}

/// QFusionStylePrivate::buttonColor.
pub fn fusion_button(button: Rgba) -> Rgba {
    let [r, g, b] = [button.r, button.g, button.b].map(|v| (v * 255.).round() as i32);
    let gray = (r * 11 + g * 16 + b * 5) / 32; // qGray
    let lifted = lighter(button, (100 + 1.max((180 - gray) / 6)) as u32);
    let hsv = to_hsv(lifted);
    // QColor::setHsv(hue(), saturation() * 0.75, value(), alpha()) with 8-bit components.
    let hue = if hsv.hue == u16::MAX as u32 { u16::MAX as u32 } else { (hsv.hue / 100) * 100 };
    let saturation = (div_257(hsv.saturation as u32) as f64 * 0.75) as i64 * 0x101;
    let value = div_257(hsv.value as u32) as i64 * 0x101;
    to_rgb(Hsv { hue, saturation, value, alpha: hsv.alpha })
}

/// QColor with a replaced alpha (0–255).
pub fn alpha(color: Rgba, alpha: u8) -> Rgba {
    Rgba { a: alpha as f32 / 255., ..color }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DARK, LIGHT};

    fn hex(c: Rgba) -> u32 {
        [c.r, c.g, c.b].iter().fold(0, |acc, v| (acc << 8) | (v * 255.).round() as u32)
    }

    #[test]
    fn matches_measured_qt_pixels() {
        // Fusion outline = window.darker(140), measured on the Quick Connect buttons.
        assert_eq!(hex(darker(LIGHT.window, 140)), 0xababab);
        assert_eq!(hex(darker(DARK.window, 140)), 0x1a1a1b);
        // Title-bar separator = window.darker(118).
        assert_eq!(hex(darker(LIGHT.window, 118)), 0xcbcbcb);
        assert_eq!(hex(darker(DARK.window, 118)), 0x1f1f20);
        // Property grid lines = base.darker(120) (SH_Table_GridLineColor).
        assert_eq!(hex(darker(LIGHT.base, 120)), 0xd4d4d4);
        assert_eq!(hex(darker(DARK.base, 120)), 0x191919);
    }
}
