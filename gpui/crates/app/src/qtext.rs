//! Text laid out the way Qt lays it out on macOS.
//!
//! Qt shapes with HarfBuzz, which applies the system font's AAT `trak`
//! (tracking) table at the point size, and keeps every advance in 26.6 fixed
//! point (QFixed). GPUI shapes whole lines with CoreText, which does not track
//! SF at 13 px, so its text runs about 1.6 % wider than Qt's ("Production":
//! 66.1 px against Qt's 65.0). Labels in the shell therefore shape with
//! harfrust (HarfBuzz's Rust port) on the same font file and instance CoreText
//! uses, and paint the glyphs through GPUI at those positions. Rasterization
//! is still CoreText's, as in Qt.

use gpui_kit::*;
use harfrust::{FontRef, ShaperData, Tag, UnicodeBuffer};
use std::collections::HashMap;
use std::sync::Arc;

/// QFontMetricsF for the 13 px UI font (Qt probe: ascent 12.5625, descent 2.734375).
pub const ASCENT: f32 = 804. / 64.;
pub const DESCENT: f32 = 175. / 64.;

const ELLIPSIS: char = '\u{2026}';

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Regular,
    Bold,
    /// Regular weight in the italic face (`font-style: italic`).
    Italic,
}

#[derive(Clone, Debug)]
pub struct Shaped {
    /// (glyph id, x offset of its origin) in pixels.
    pub glyphs: Vec<(u32, f32)>,
    pub width: f32,
}

/// One font file: the upright UI font (regular and bold are instances of it) or its italic.
struct Face {
    data: Arc<Vec<u8>>,
    shaper: ShaperData,
    trak: Option<Trak>,
    units_per_em: f32,
}

impl Face {
    fn load(font: &core_text::font::CTFont) -> Option<Self> {
        let path = font.url()?.to_path()?;
        let data = Arc::new(std::fs::read(path).ok()?);
        let font = FontRef::new(&data).ok()?;
        let shaper = ShaperData::new(&font);
        let trak = font.table_data(Tag::new(b"trak")).and_then(|t| Trak::parse(t.as_bytes()));
        let units_per_em = shaper.shaper(&font).build().units_per_em() as f32;
        Some(Self { data: data.clone(), shaper, trak, units_per_em })
    }
}

pub struct Fonts {
    upright: Face,
    italic: Option<Face>,
    cache: HashMap<(String, Weight, u32), Arc<Shaped>>,
}

impl Global for Fonts {}

/// CoreText's UI font (what Qt's `.AppleSystemUIFont` is) in `weight` at `size`.
fn system_font(weight: Weight, size: f32) -> core_text::font::CTFont {
    let regular = core_text::font::new_ui_font_for_language(2 /* kCTFontUIFontSystem */, size as f64, None);
    let trait_bit = match weight {
        Weight::Regular => return regular,
        Weight::Bold => 2,   // kCTFontBoldTrait
        Weight::Italic => 1, // kCTFontItalicTrait
    };
    regular.clone_with_symbolic_traits(trait_bit, trait_bit).unwrap_or(regular)
}

impl Fonts {
    pub fn load() -> Option<Self> {
        let upright = Face::load(&system_font(Weight::Regular, 13.))?;
        let italic = Face::load(&system_font(Weight::Italic, 13.));
        Some(Self { upright, italic, cache: HashMap::new() })
    }

    fn face(&self, weight: Weight) -> &Face {
        match (weight, &self.italic) {
            (Weight::Italic, Some(italic)) => italic,
            _ => &self.upright,
        }
    }

    /// Shapes `text` as Qt does: CoreText's glyph advances truncated to
    /// 1/64 px, plus HarfBuzz kerning and `trak` tracking at `size` points.
    pub fn shape(&mut self, text: &str, weight: Weight, size: f32) -> Arc<Shaped> {
        let key = (text.to_string(), weight, size.to_bits());
        if let Some(found) = self.cache.get(&key) {
            return found.clone();
        }
        let face = self.face(weight);
        let font = FontRef::new(&face.data).expect("system font");
        // Qt builds its HarfBuzz face from the CTFont's tables without variation
        // coordinates, so kerning comes from the font's default instance; the
        // advances themselves come from CoreText's instance (below).
        let shaper = face.shaper.shaper(&font).point_size(Some(size)).build();
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        // harfrust applies 'trak' only to fonts with a STAT table; Qt's HarfBuzz
        // applies it whenever the table exists, so it is applied below instead.
        let no_trak = harfrust::Feature::new(Tag::new(b"trak"), 0, ..);
        let no_kern = harfrust::Feature::new(Tag::new(b"kern"), 0, ..);
        let mut plain = UnicodeBuffer::new();
        plain.push_str(text);
        plain.guess_segment_properties();
        let output = shaper.shape(buffer, &[no_trak]);
        let unkerned = shaper.shape(plain, &[no_trak, no_kern]);
        let scale = size / shaper.units_per_em() as f32;
        let fixed = |units: f32| (units * scale * 64.).round() / 64.;
        let tracking = face.trak.as_ref().map(|t| fixed(t.tracking(size))).unwrap_or(0.);
        // Qt's HarfBuzz takes glyph advances from CoreText (QFixed-rounded) and
        // adds the font's own positioning (kerning) on top.
        let ids: Vec<u16> = output.glyph_infos().iter().map(|i| i.glyph_id as u16).collect();
        let advances = core_text_advances(&ids, weight, size);
        let same_glyphs = unkerned.len() == output.len()
            && unkerned.glyph_infos().iter().zip(output.glyph_infos()).all(|(a, b)| a.glyph_id == b.glyph_id);
        let mut x = 0.;
        let mut glyphs = Vec::with_capacity(output.len());
        let mut cluster = None;
        for (index, (info, pos)) in output.glyph_infos().iter().zip(output.glyph_positions()).enumerate() {
            glyphs.push((info.glyph_id, x + fixed(pos.x_offset as f32)));
            let kern = if same_glyphs { pos.x_advance - unkerned.glyph_positions()[index].x_advance } else { 0 };
            x += match advances.get(index) {
                // QFixed::fromReal truncates to 1/64 px.
                Some(advance) => (advance * 64.).trunc() / 64. + fixed(kern as f32),
                None => fixed(pos.x_advance as f32),
            };
            // HarfBuzz adds the tracking to the first glyph of each grapheme.
            if cluster != Some(info.cluster) {
                x += tracking;
                cluster = Some(info.cluster);
            }
        }
        let shaped = Arc::new(Shaped { glyphs, width: x });
        self.cache.insert(key, shaped.clone());
        shaped
    }

    /// The `trak` tracking HarfBuzz adds per grapheme, in QFixed pixels.
    fn tracking(&self, weight: Weight, size: f32) -> f32 {
        let face = self.face(weight);
        face.trak.as_ref().map(|t| (t.tracking(size) * size / face.units_per_em * 64.).round() / 64.).unwrap_or(0.)
    }

    pub fn width(&mut self, text: &str, weight: Weight, size: f32) -> f32 {
        self.shape(text, weight, size).width
    }

    /// QFontMetrics::elidedText(text, Qt::ElideRight, width) (QTextEngine::elidedText):
    /// characters are kept while the running width stays strictly below
    /// `width` minus the ellipsis, then "…" is appended.
    pub fn elide(&mut self, text: &str, weight: Weight, size: f32, width: f32) -> String {
        if self.width(text, weight, size) <= width {
            return text.to_string();
        }
        // The ellipsis is measured unshaped (stringToCMap): its raw advance, without tracking.
        let available = width - (self.width(&ELLIPSIS.to_string(), weight, size) - self.tracking(weight, size));
        let mut best = String::new();
        let mut prefix = String::new();
        for ch in text.chars() {
            prefix.push(ch);
            if self.width(&prefix, weight, size) >= available {
                break;
            }
            best = prefix.clone();
        }
        best.push(ELLIPSIS);
        best
    }
}

/// CTFontGetAdvancesForGlyphs on the UI font (bold, italic: its trait copies) at `size`.
fn core_text_advances(glyphs: &[u16], weight: Weight, size: f32) -> Vec<f32> {
    let font = system_font(weight, size);
    let mut advances = vec![core_graphics::geometry::CGSize::new(0., 0.); glyphs.len()];
    // SAFETY: both buffers hold `glyphs.len()` elements.
    unsafe { font.get_advances_for_glyphs(1 /* horizontal */, glyphs.as_ptr(), advances.as_mut_ptr(), glyphs.len() as isize) };
    advances.iter().map(|a| a.width as f32).collect()
}

/// The AAT 'trak' table's horizontal track 0 (hb-aat-layout-trak-table.hh).
struct Trak {
    sizes: Vec<f32>,
    values: Vec<i16>,
}

impl Trak {
    fn parse(data: &[u8]) -> Option<Self> {
        let u16_at = |o: usize| Some(u16::from_be_bytes(data.get(o..o + 2)?.try_into().ok()?));
        let u32_at = |o: usize| Some(u32::from_be_bytes(data.get(o..o + 4)?.try_into().ok()?));
        let fixed = |o: usize| Some(u32_at(o)? as i32 as f32 / 65536.);
        let horizontal = u16_at(6)? as usize;
        if horizontal == 0 {
            return None;
        }
        let tracks = u16_at(horizontal)? as usize;
        let count = u16_at(horizontal + 2)? as usize;
        let size_table = u32_at(horizontal + 4)? as usize;
        let sizes = (0..count).map(|i| fixed(size_table + i * 4)).collect::<Option<Vec<_>>>()?;
        for t in 0..tracks {
            let entry = horizontal + 8 + t * 8;
            if fixed(entry)? == 0. {
                let offset = u16_at(entry + 6)? as usize;
                let values = (0..count).map(|i| u16_at(offset + i * 2).map(|v| v as i16)).collect::<Option<Vec<_>>>()?;
                return Some(Self { sizes, values });
            }
        }
        None
    }

    /// Tracking in font units at `ptem`, interpolated between the table's sizes.
    fn tracking(&self, ptem: f32) -> f32 {
        let n = self.sizes.len();
        if n == 0 {
            return 0.;
        }
        let mut index = 0;
        while index < n - 1 && self.sizes[index] < ptem {
            index += 1;
        }
        if index == 0 {
            return self.values[0] as f32;
        }
        let (s0, s1) = (self.sizes[index - 1], self.sizes[index]);
        let t = if s0 == s1 { 0. } else { (ptem - s0) / (s1 - s0) };
        (t * self.values[index] as f32 + (1. - t) * self.values[index - 1] as f32).round()
    }
}

pub fn fonts(cx: &mut App) -> Option<&mut Fonts> {
    if !cx.has_global::<Fonts>() {
        let fonts = Fonts::load()?;
        cx.set_global(fonts);
    }
    Some(cx.global_mut::<Fonts>())
}

/// Horizontal alignment inside the label's box.
#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
}

/// A single line of Qt-laid-out text, vertically centered in its box like
/// QPainter::drawText(rect, AlignVCenter, …): baseline at
/// top + (height − (ascent + descent)) / 2 + ascent. Elided at the right
/// when `elide` is set and the box is too narrow.
pub fn text(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight, align: Align, elide: bool) -> Canvas<()> {
    sized(content, color, weight, align, elide, cmremote_theme::font::SIZE)
}

/// `text` at another pixel size (QToolButton uses the 10 px small system font on macOS).
pub fn sized(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight, align: Align, elide: bool, size: f32) -> Canvas<()> {
    let content: SharedString = content.into();
    let color: Hsla = color.into();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let width = f32::from(bounds.size.width);
            let Some(fonts) = fonts(cx) else { return };
            let line = if elide { fonts.elide(&content, weight, size, width) } else { content.to_string() };
            let shaped = fonts.shape(&line, weight, size);
            let x0 = f32::from(bounds.origin.x) + if align == Align::Center { (width - shaped.width) / 2. } else { 0. };
            let height = f32::from(bounds.size.height);
            let (ascent, descent) = (ASCENT * size / 13., DESCENT * size / 13.);
            let baseline = f32::from(bounds.origin.y) + (height - (ascent + descent)) / 2. + ascent;
            paint_line(window, &shaped, point(px(x0), px(baseline)), weight, size, color);
        },
    )
}

/// A centered line with the character at `index` underlined, as QPainter draws a
/// mnemonic (Qt::TextShowMnemonic): the underline is a format range, so the text is
/// shaped in separate runs (no kerning across the underlined character), and the
/// line is one device pixel thick, 2 px under the baseline, spanning that
/// character's advance with both ends floored (measured on "&Yes").
pub fn mnemonic(content: impl Into<SharedString>, index: usize, color: impl Into<Hsla>) -> Canvas<()> {
    let content: SharedString = content.into();
    let color: Hsla = color.into();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let size = cmremote_theme::font::SIZE;
            let width = f32::from(bounds.size.width);
            let Some(fonts) = fonts(cx) else { return };
            let chars: Vec<char> = content.chars().collect();
            let runs: Vec<String> = [&chars[..index.min(chars.len())], &chars[index.min(chars.len())..(index + 1).min(chars.len())], &chars[(index + 1).min(chars.len())..]]
                .iter()
                .map(|run| run.iter().collect())
                .collect();
            let shaped: Vec<_> = runs.iter().map(|run| fonts.shape(run, Weight::Regular, size)).collect();
            let total: f32 = shaped.iter().map(|run| run.width).sum();
            let x0 = f32::from(bounds.origin.x) + (width - total) / 2.;
            let height = f32::from(bounds.size.height);
            let baseline = f32::from(bounds.origin.y) + (height - (ASCENT + DESCENT)) / 2. + ASCENT;
            let mut x = x0;
            let mut underline = (x0, x0);
            for (i, run) in shaped.iter().enumerate() {
                paint_line(window, run, point(px(x), px(baseline)), Weight::Regular, size, color);
                if i == 1 {
                    underline = (x, x + run.width);
                }
                x += run.width;
            }
            let scale = window.scale_factor();
            // drawTextItemDecoration: QLineF(qFloor(x), y, qFloor(x + width), y), in logical pixels.
            let (left, right) = (underline.0.floor(), underline.1.floor());
            let y = ((baseline + 2.) * scale).round() / scale;
            window.paint_quad(fill(Bounds { origin: point(px(left), px(y)), size: gpui_kit::size(px(right - left), px(1. / scale)) }, color));
        },
    )
}

pub fn paint_line(window: &mut Window, shaped: &Shaped, origin: Point<Pixels>, weight: Weight, size: f32, color: Hsla) {
    let font = font(cmremote_theme::font::FAMILY);
    let font = Font {
        weight: if weight == Weight::Bold { FontWeight::BOLD } else { FontWeight::NORMAL },
        style: if weight == Weight::Italic { FontStyle::Italic } else { FontStyle::Normal },
        ..font
    };
    let font_id = window.text_system().resolve_font(&font);
    // Qt picks a glyph's subpixel position from its device x (QFontEngine::
    // subPixelPositionFor): one QFixed unit (1/64) is added and the fraction is
    // floored to the glyph cache's position count. QTextureGlyphCache measures that
    // count by rendering; at 2x every observed glyph fits two positions per device
    // pixel (a quarter logical pixel). GPUI rounds to the nearest quarter device
    // pixel, so positions are snapped Qt's way here first.
    let scale = window.scale_factor();
    let positions = (4. / scale).max(1.);
    for (glyph, x) in &shaped.glyphs {
        let device = (f32::from(origin.x) + x) * scale;
        let snapped = ((device + 1. / 64.) * positions + 1e-4).floor() / positions / scale;
        let _ = window.paint_glyph(point(px(snapped), origin.y), font_id, GlyphId(*glyph), px(size), color);
    }
}

/// Line breaks as QTextLayout makes them for wrapped labels: after spaces
/// (which hang at the line end) and after '/', never inside a word unless a
/// word alone is wider than the line.
pub fn wrap(fonts: &mut Fonts, text: &str, weight: Weight, size: f32, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        // Segments end at a break opportunity.
        let mut segments: Vec<String> = Vec::new();
        let mut current = String::new();
        let chars: Vec<char> = paragraph.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            current.push(ch);
            let next = chars.get(i + 1).copied();
            let prev = i.checked_sub(1).map(|p| chars[p]);
            // UAX #14 as QTextLayout applies it: after a hyphen between letters too ("password-to-").
            let breaks = (ch == ' ' && next != Some(' '))
                || (ch == '/' && next.is_some_and(|n| n != '/' && n != ' ' && !n.is_ascii_digit()))
                || (ch == '-' && prev.is_some_and(char::is_alphabetic) && next.is_some_and(char::is_alphabetic));
            if breaks {
                segments.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            segments.push(current);
        }
        let mut line = String::new();
        for segment in segments {
            let candidate = format!("{line}{segment}");
            if !line.is_empty() && fonts.width(candidate.trim_end(), weight, size) > width {
                lines.push(line.trim_end().to_string());
                line = segment;
            } else {
                line = candidate;
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

/// A word-wrapped block (QLabel wordWrap / centered placeholder), lines 16 px apart
/// (QFontMetricsF height 15.30, rounded line spacing as QTextLayout places lines).
pub fn paragraph(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight, align: Align) -> Canvas<()> {
    paragraph_at(content, color, weight, align, 0.)
}

/// A word-wrapped QLabel (QLabel::paintEvent → drawItemText with TextWordWrap):
/// the same lines, one device pixel (half a logical pixel at 2×) lower than a
/// QTextDocument paragraph, as measured against Qt on every wrapped label of the
/// Settings dialog.
pub fn label_paragraph(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight, align: Align) -> Canvas<()> {
    paragraph_at(content, color, weight, align, 0.5)
}

fn paragraph_at(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight, align: Align, dy: f32) -> Canvas<()> {
    let content: SharedString = content.into();
    let color: Hsla = color.into();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let size = cmremote_theme::font::SIZE;
            let width = f32::from(bounds.size.width);
            let Some(fonts) = fonts(cx) else { return };
            let lines = wrap(fonts, &content, weight, size, width);
            let shaped: Vec<_> = lines.iter().map(|l| fonts.shape(l, weight, size)).collect();
            for (index, line) in shaped.iter().enumerate() {
                let x = f32::from(bounds.origin.x) + if align == Align::Center { (width - line.width) / 2. } else { 0. };
                let y = f32::from(bounds.origin.y) + index as f32 * LINE_SPACING + ASCENT + dy;
                paint_line(window, line, point(px(x), px(y)), weight, size, color);
            }
        },
    )
}

/// A word-wrapped QLabel whose text may not fit its height (Qt::AlignVCenter, the QLabel
/// default). qt_format_text lays lines out until their height reaches the rectangle's,
/// centers that block (snapped to device pixels) and clips to the label.
pub fn label_paragraph_clipped(content: impl Into<SharedString>, color: impl Into<Hsla>, weight: Weight) -> Canvas<()> {
    let content: SharedString = content.into();
    let color: Hsla = color.into();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let size = cmremote_theme::font::SIZE;
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let scale = window.scale_factor();
            let Some(fonts) = fonts(cx) else { return };
            let lines = wrap(fonts, &content, weight, size, width);
            let (count, laid) = laid_out_lines(lines.len(), height);
            let dy = (((height - laid) / 2.) * scale).round() / scale;
            let shaped: Vec<_> = lines.iter().take(count).map(|l| fonts.shape(l, weight, size)).collect();
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (index, line) in shaped.iter().enumerate() {
                    let y = f32::from(bounds.origin.y) + index as f32 * LINE_SPACING + ASCENT + dy;
                    paint_line(window, line, point(bounds.origin.x, px(y)), weight, size, color);
                }
            });
        },
    )
}

/// qt_format_text's layout loop: lines at whole pixels, each QFontMetricsF::height (15.30)
/// tall, stopping once their height reaches `limit`. Returns the lines laid out and their height.
fn laid_out_lines(total: usize, limit: f32) -> (usize, f32) {
    let mut height = 0f32;
    for index in 0..total {
        height = height.ceil() + LINE_HEIGHT;
        if height >= limit {
            return (index + 1, height);
        }
    }
    (total, height)
}

/// QFontMetricsF::height for the UI font.
const LINE_HEIGHT: f32 = 15.30;

/// Distance between wrapped lines: QTextLayout's line height (ascent + descent,
/// 15.30 px) rounded up to whole pixels by the document layout (measured 16).
pub const LINE_SPACING: f32 = 16.;

#[cfg(test)]
mod tests {
    #[test]
    fn clipped_label_lays_out_until_full() {
        // The file password hint: seven lines in a 64 px label stop after five (79.3 px).
        let (count, height) = super::laid_out_lines(7, 64.);
        assert_eq!(count, 5);
        assert!((height - 79.3).abs() < 0.01);
        assert_eq!(super::laid_out_lines(2, 64.).0, 2);
    }

    use super::{Fonts, Weight};

    /// QFontMetricsF::horizontalAdvance from a Qt 6.12 probe on this macOS.
    #[test]
    fn widths_match_qt() {
        let mut fonts = Fonts::load().unwrap();
        for (text, qt) in [("Production", 65.0), ("Connections — confCons.xml", 175.219), ("Double-click a connection to open it here.", 249.766)] {
            let width = fonts.width(text, Weight::Regular, 13.);
            assert!((width - qt).abs() < 0.02, "{text}: {width} vs Qt {qt}");
        }
        let bold = fonts.width("CMRemote", Weight::Bold, 13.);
        assert!((bold - 70.125).abs() < 0.02, "bold: {bold}");
        for (text, qt) in [("Information · 2026-11-28T00:34:33.723", 239.1406), ("Information · 2026-11-28T01:35:07.123", 232.0625)] {
            let width = fonts.width(text, Weight::Italic, 13.);
            assert!((width - qt).abs() < 0.02, "italic {text}: {width} vs Qt {qt}");
        }
        // QFontMetrics::elidedText probe: (bold) ellipsis 12.3125 unshaped, "Encrypt entire " 93.75.
        for (text, qt) in [("Encrypt entire ", 93.75), ("Encrypt entire", 90.5625)] {
            let width = fonts.width(text, Weight::Bold, 13.);
            assert!((width - qt).abs() < 0.02, "bold {text:?}: {width} vs Qt {qt}");
        }
        for (width, qt) in [(102., "Encrypt entir\u{2026}"), (103., "Encrypt entire\u{2026}"), (106., "Encrypt entire\u{2026}"), (107., "Encrypt entire \u{2026}")] {
            assert_eq!(fonts.elide("Encrypt entire file", Weight::Bold, 13., width), qt, "at {width}");
        }
    }
}


