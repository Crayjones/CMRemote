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
    // 16-bit components, as QColor stores them (an 8-bit color is v × 0x101).
    let [r, g, b] = [c.r, c.g, c.b].map(|v| (v * MAX).round() / MAX);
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
    // Kept at 16-bit precision, so chained lighter()/darker() calls round as Qt's do;
    // drawing rounds to 8 bits (qt_div_257) exactly as `x × 255` rounding does.
    let sixteen = |x: f32| (x * MAX).round() / MAX;
    Rgba { r: sixteen(r), g: sixteen(g), b: sixteen(b), a: c.alpha as f32 / 255. }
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

/// QColor::hue(), saturation() and value() (HSV, 8-bit; hue −1 when achromatic).
pub fn hsv(color: Rgba) -> (i32, u8, u8) {
    let c = to_hsv(color);
    let hue = if c.hue == u16::MAX as u32 { -1 } else { (c.hue / 100) as i32 };
    (hue, div_257(c.saturation as u32), div_257(c.value as u32))
}

/// QColor::fromHsl(h, s, l) converted to RGB (qcolor.cpp `toRgb`, float math on 16-bit components).
pub fn from_hsl(hue: i32, saturation: u8, lightness: u8) -> Rgba {
    let to8 = |v: f32| -> f32 {
        let mut x = (v * MAX).round() as u32;
        if x == 1 {
            x = 0;
        }
        div_257(x) as f32 / 255.
    };
    let l16 = lightness as u32 * 0x101;
    if saturation == 0 || hue < 0 {
        let v = div_257(l16) as f32 / 255.;
        return Rgba { r: v, g: v, b: v, a: 1. };
    }
    if lightness == 0 {
        return Rgba { r: 0., g: 0., b: 0., a: 1. };
    }
    let h16 = (hue % 360) as u32 * 100;
    let h = if h16 == 36000 { 0. } else { h16 as f32 / 36000. };
    let s = (saturation as u32 * 0x101) as f32 / MAX;
    let l = l16 as f32 / MAX;
    let temp2 = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
    let temp1 = 2. * l - temp2;
    let mut out = [0_f32; 3];
    for (i, t) in [h + 1. / 3., h, h - 1. / 3.].into_iter().enumerate() {
        let t = if t < 0. { t + 1. } else if t > 1. { t - 1. } else { t };
        out[i] = if t * 6. < 1. {
            temp1 + (temp2 - temp1) * t * 6.
        } else if t * 2. < 1. {
            temp2
        } else if t * 3. < 2. {
            temp1 + (temp2 - temp1) * (2. / 3. - t) * 6.
        } else {
            temp1
        };
    }
    Rgba { r: to8(out[0]), g: to8(out[1]), b: to8(out[2]), a: 1. }
}

/// Fusion's mergedColors(a, b, factor): integer per-channel mix, `factor` percent of `a`.
pub fn merged(a: Rgba, b: Rgba, factor: u32) -> Rgba {
    let mix = |x: f32, y: f32| {
        let (x, y) = ((x * 255.).round() as u32, (y * 255.).round() as u32);
        ((x * factor) / 100 + (y * (100 - factor)) / 100) as f32 / 255.
    };
    Rgba { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: a.a }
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
