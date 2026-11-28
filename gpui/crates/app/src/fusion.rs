//! Qt Fusion primitives the shell uses, ported from qfusionstyle.cpp /
//! qcommonstyle.cpp (Qt 6.12.0) with the same geometry and color math.

use cmremote_theme::{qcolor, Palette};
use gpui_kit::*;

/// QFusionStylePrivate::innerContrastLine.
pub fn inner_contrast_line() -> Rgba {
    Rgba { r: 1., g: 1., b: 1., a: 30. / 255. }
}

/// QFusionStylePrivate::outline: window.darker(140).
pub fn outline(palette: &Palette) -> Rgba {
    qcolor::darker(palette.window, 140)
}

/// QFusionStylePrivate::highlightedOutline: highlight.darker(125); when its value
/// exceeds 160, setHsl(hue(), saturation(), 160) with the HSV hue and saturation.
pub fn highlighted_outline(palette: &Palette) -> Rgba {
    let outline = qcolor::darker(palette.highlight, 125);
    let (hue, saturation, value) = qcolor::hsv(outline);
    if value > 160 {
        return qcolor::from_hsl(hue, saturation, 160);
    }
    outline
}

/// PE_PanelButtonCommand for an enabled, not hovered button (`down`: sunken or checked).
/// Painted as Qt does: a 2 px rounded rect stroked at half-pixel offsets, so the
/// outline is the outer 1 px band and the contrast line the next one in.
pub fn panel_button(palette: &Palette, width: f32, height: f32, down: bool) -> Div {
    panel(qcolor::fusion_button(palette.button), outline(palette), width, height, down)
}

/// A QPushButton's PE_PanelButtonCommand. The default button (QDialogButtonBox's
/// OK) mixes buttonColor with highlightedOutline.lighter(130) (mergedColors, 90)
/// and takes highlightedOutline as its outline; a disabled one lightens the outline (115).
pub fn push_button_panel(palette: &Palette, width: f32, height: f32, default: bool, enabled: bool) -> Div {
    let default = default && enabled;
    let mut button = qcolor::fusion_button(palette.button);
    let mut line = outline(palette);
    if default {
        button = qcolor::merged(button, qcolor::lighter(highlighted_outline(palette), 130), 90);
        line = highlighted_outline(palette);
    }
    if !enabled {
        line = qcolor::lighter(line, 115);
    }
    panel(button, line, width, height, false)
}

fn panel(button: Rgba, line: Rgba, width: f32, height: f32, down: bool) -> Div {
    let mut panel = div().absolute().w(px(width)).h(px(height)).rounded(px(2.5));
    if down {
        panel = panel.bg(qcolor::darker(button, 110));
    } else {
        // qt_fusion_gradient on buttonColor.darker(104), sampled as Qt's raster engine
        // does: at each device row's center, in the painter's translate(0.5, −0.5)
        // space, over QRect top → bottom (height − 1), rounded to 8 bits.
        let base = qcolor::darker(button, 104);
        panel = panel.child(gradient_rows(qcolor::lighter(base, 124), qcolor::lighter(base, 102), width, height));
    }
    panel.child(
        div()
            .absolute()
            .size_full()
            .rounded(px(2.5))
            .border_1()
            .border_color(line)
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(width - 2.))
                    .h(px(height - 2.))
                    .rounded(px(1.5))
                    .border_1()
                    .border_color(inner_contrast_line()),
            ),
    )
}

/// One solid strip per device row (2× here) with Qt's vertical gradient color.
fn gradient_rows(top: Rgba, bottom: Rgba, width: f32, height: f32) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let scale = window.scale_factor();
        let rows = (height * scale).round() as i32;
        let channel = |a: f32, b: f32, t: f32| ((a + (b - a) * t) * 255.).round() / 255.;
        // Only inside the 1 px outline: the outline and its antialiased corners cover the rest.
        let inset = scale.round() as i32;
        for j in inset..rows - inset {
            let y = (j as f32 + 0.5) / scale + 0.5;
            let t = (y / (height - 1.)).clamp(0., 1.);
            let color = Rgba { r: channel(top.r, bottom.r, t), g: channel(top.g, bottom.g, t), b: channel(top.b, bottom.b, t), a: 1. };
            let origin = point(bounds.origin.x + px(1.), bounds.origin.y + px(j as f32 / scale));
            window.paint_quad(fill(Bounds { origin, size: size(px(width - 2.), px(1. / scale)) }, color));
        }
    })
    .absolute()
    .size_full()
}

/// PE_Frame (a QAbstractScrollArea's StyledPanel): one antialiased 1 px line of
/// outline.lighter(108) on the rect's outer pixels.
pub fn frame_color(palette: &Palette) -> Rgba {
    qcolor::lighter(outline(palette), 108)
}

/// PE_IndicatorCheckBox (14 × 14): the base color with a darker(115) top
/// gradient (to 15 %), an outline.lighter(110) frame (lighter(240) in a dark color
/// scheme), and when checked Fusion's checkmark path in text.darker(120).
pub fn check_box(palette: &Palette, dark_scheme: bool, checked: bool, enabled: bool) -> Div {
    let side = 14.;
    let base = palette.base;
    let line = if dark_scheme { qcolor::lighter(outline(palette), 240) } else { qcolor::lighter(outline(palette), 110) };
    // QLinearGradient(rect.topLeft(), rect.bottomLeft()) on the (0, 0, 13, 13) rect in the
    // painter's translate(0.5, 0.5): darker(115) at 0, the base color from 15 % on,
    // sampled at each device row's center.
    let top = qcolor::darker(base, 115);
    let fill = canvas(|_, _, _| (), move |bounds, _, window, _| {
        let scale = window.scale_factor();
        let mix = |a: f32, b: f32, t: f32| ((a + (b - a) * t) * 255.).round() / 255.;
        for j in (scale.round() as i32)..((side - 1.) * scale).round() as i32 {
            let t = (((j as f32 + 0.5) / scale - 0.5) / 13. / 0.15).clamp(0., 1.);
            let color = Rgba { r: mix(top.r, base.r, t), g: mix(top.g, base.g, t), b: mix(top.b, base.b, t), a: 1. };
            let origin = point(bounds.origin.x + px(1.), bounds.origin.y + px(j as f32 / scale));
            window.paint_quad(gpui_kit::fill(Bounds { origin, size: size(px(side - 2.), px(1. / scale)) }, color));
        }
    })
    .absolute()
    .size_full();
    let mark = if enabled { qcolor::darker(palette.text, 120) } else { qcolor::darker(palette.disabled_text, 120) };
    // The 1 px antialiased drawRect: full lines on the edges, and each outermost
    // corner device pixel half covered (QPainter strokes the rect without a join there).
    let d = 0.5; // one device pixel at 2×
    let half = qcolor::alpha(line, 128);
    let mut indicator = div()
        .absolute()
        .w(px(side))
        .h(px(side))
        .child(fill)
        .child(div().absolute().left(px(d)).top(px(0.)).w(px(side - 2. * d)).h(px(1.)).bg(line))
        .child(div().absolute().left(px(d)).top(px(side - 1.)).w(px(side - 2. * d)).h(px(1.)).bg(line))
        .child(div().absolute().left(px(0.)).top(px(d)).w(px(1.)).h(px(side - 2. * d)).bg(line))
        .child(div().absolute().left(px(side - 1.)).top(px(d)).w(px(1.)).h(px(side - 2. * d)).bg(line));
    for (x, y) in [(0., 0.), (side - d, 0.), (0., side - d), (side - d, side - d)] {
        indicator = indicator.child(div().absolute().left(px(x)).top(px(y)).w(px(d)).h(px(d)).bg(half));
    }
    if checked {
        indicator = indicator.child(
            canvas(|_, _, _| (), move |bounds, _, window, _| {
                // rect = (0, 0, 13, 13) after translate(0.5, 0.5); the mark adds translate(-0.8, 0.5).
                let h = 13_f32;
                let padding = 1. + h * 0.13;
                let pen = 1.5_f32.max(0.13 * h).min(0.20 * h);
                let ox = f32::from(bounds.origin.x) + 0.5 - 0.8;
                let oy = f32::from(bounds.origin.y) + 0.5 + 0.5;
                let p = |x: f32, y: f32| point(px(ox + x), px(oy + y));
                let mut builder = PathBuilder::stroke(px(pen)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: pen,
                    line_cap: LineCap::Square,
                    line_join: LineJoin::Bevel,
                    ..Default::default()
                }));
                builder.move_to(p(padding + h * 0.11, h * 0.47));
                builder.line_to(p(h * 0.5, h - padding));
                builder.line_to(p(h - padding, padding));
                if let Ok(path) = builder.build() {
                    window.paint_path(path, mark);
                }
            })
            .absolute()
            .size_full(),
        );
    }
    indicator
}

#[derive(Clone, Copy, PartialEq)]
pub enum Arrow {
    Down,
    Right,
}

/// qt_fusion_draw_arrow: a filled triangle at most 14×8 (mac DPI 72 = base DPI),
/// centered in `rect`; its height is integer arithmetic (8 × size / 14).
pub fn paint_arrow(window: &mut Window, rect: Bounds<Pixels>, arrow: Arrow, color: Rgba) {
    let (w, h) = (f32::from(rect.size.width), f32::from(rect.size.height));
    let size = 8_i32.min(w as i32).min(h as i32);
    let (mut aw, mut ah) = (size as f32, (8 * size / 14) as f32);
    if arrow == Arrow::Right {
        std::mem::swap(&mut aw, &mut ah);
    }
    let x = f32::from(rect.origin.x) + (w - aw) / 2.;
    let y = f32::from(rect.origin.y) + (h - ah) / 2.;
    let triangle = match arrow {
        Arrow::Down => [point(px(x), px(y)), point(px(x + aw), px(y)), point(px(x + aw / 2.), px(y + ah))],
        Arrow::Right => [point(px(x), px(y)), point(px(x), px(y + ah)), point(px(x + aw), px(y + ah / 2.))],
    };
    let mut builder = PathBuilder::fill();
    builder.add_polygon(&triangle, true);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// PE_IndicatorArrow*: window text at alpha 160.
pub fn arrow_color(palette: &Palette) -> Rgba {
    qcolor::alpha(palette.window_text, 160)
}

/// An element that paints one arrow filling its bounds.
pub fn arrow(arrow: Arrow, color: Rgba) -> Canvas<()> {
    canvas(|_, _, _| (), move |bounds, _, window, _| paint_arrow(window, bounds, arrow, color))
}

/// PE_IndicatorToolBarSeparator (horizontal toolbar): two 1 px lines at the
/// middle of the 6 px separator, 6 px in from top and bottom.
pub fn toolbar_separator(palette: &Palette, x: f32, y: f32, height: f32) -> Div {
    let offset = 3.;
    // Aliased 1 px lines at integer coordinates cover [c - 0.5, c + 0.5] at 2×.
    let line = |dx: f32, color: Rgba| {
        div().absolute().left(px(x + offset + dx - 0.5)).top(px(y + 6. - 0.5)).w(px(1.)).h(px(height - 1. - 12. + 1.)).bg(color)
    };
    div()
        .child(line(0., qcolor::darker(palette.window, 110)))
        .child(line(1., qcolor::lighter(palette.window, 110)))
}

/// CE_Splitter grip for a vertical QSplitter's handle: six 2×2 light dots with
/// 1×1 dark centers, 3 px apart, around the handle's center.
pub fn splitter_grip(x: f32, y: f32, width: f32, height: f32) -> Div {
    let cx = x + ((width as i32 - 1) / 2) as f32;
    let cy = y + ((height as i32 - 1) / 2) as f32;
    let mut grip = div();
    let mut i = -6;
    while i < 12 {
        let gx = cx + i as f32;
        grip = grip
            .child(div().absolute().left(px(gx)).top(px(cy)).w(px(2.)).h(px(2.)).bg(Rgba { r: 1., g: 1., b: 1., a: 90. / 255. }))
            .child(div().absolute().left(px(gx)).top(px(cy)).w(px(1.)).h(px(1.)).bg(Rgba { r: 0., g: 0., b: 0., a: 60. / 255. }));
        i += 3;
    }
    grip
}

/// CE_Splitter grip for a horizontal QSplitter's (vertical) handle: the same
/// dots stacked downward, one pixel right of the handle's center.
pub fn splitter_grip_vertical(x: f32, y: f32, width: f32, height: f32) -> Div {
    let cx = x + ((width as i32 - 1) / 2) as f32 + 1.;
    let cy = y + ((height as i32 - 1) / 2) as f32;
    let mut grip = div();
    let mut j = -6;
    while j < 12 {
        let gy = cy + j as f32;
        grip = grip
            .child(div().absolute().left(px(cx)).top(px(gy)).w(px(2.)).h(px(2.)).bg(Rgba { r: 1., g: 1., b: 1., a: 90. / 255. }))
            .child(div().absolute().left(px(cx)).top(px(gy)).w(px(1.)).h(px(1.)).bg(Rgba { r: 0., g: 0., b: 0., a: 60. / 255. }));
        j += 3;
    }
    grip
}

/// qDrawWinShades (qdrawutil.cpp): two-pixel bevel lines drawn in device pixels
/// (Qt 6 unscales the painter first), `outer_tl`/`outer_br` on the outside,
/// `inner_tl`/`inner_br` inside, then the fill.
pub fn win_shades(rect: (f32, f32, f32, f32), scale: f32, colors: [Rgba; 4], fill: Option<Rgba>) -> Div {
    let [outer_tl, outer_br, inner_tl, inner_br] = colors;
    let device = |v: f32| (v * scale).round();
    let (x, y) = (device(rect.0), device(rect.1));
    let (w, h) = ((rect.2 * scale).trunc(), (rect.3 * scale).trunc());
    if w < 2. || h < 2. {
        return div();
    }
    let mut spans = Vec::new();
    // A device-pixel span [x0, x1] × [y0, y1], inclusive.
    let mut span = |x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba| {
        spans.push(div().absolute().left(px(x0 / scale)).top(px(y0 / scale)).w(px((x1 - x0 + 1.) / scale)).h(px((y1 - y0 + 1.) / scale)).bg(color));
    };
    span(x, y, x, y + h - 2., outer_tl);
    span(x, y, x + w - 2., y, outer_tl);
    span(x, y + h - 1., x + w - 1., y + h - 1., outer_br);
    span(x + w - 1., y, x + w - 1., y + h - 1., outer_br);
    if w > 4. && h > 4. {
        span(x + 1., y + 1., x + 1., y + h - 3., inner_tl);
        span(x + 1., y + 1., x + w - 3., y + 1., inner_tl);
        span(x + 1., y + h - 2., x + w - 2., y + h - 2., inner_br);
        span(x + w - 2., y + 1., x + w - 2., y + h - 2., inner_br);
        if let Some(fill) = fill {
            span(x + 2., y + 2., x + w - 3., y + h - 3., fill);
        }
    }
    div().children(spans)
}

/// The drop-down button QStyleSheetStyle leaves to QWindowsStyle when a styled
/// QComboBox has no ::drop-down rule: qDrawWinButton with Button and Light
/// swapped, in the palette QRenderRule::configurePalette derives from the QSS
/// background (light = lighter(115), dark = darker(150), shadow = darker(300)).
pub fn qss_combo_drop_down(background: Rgba, rect: (f32, f32, f32, f32), scale: f32) -> Div {
    let light = qcolor::lighter(background, 115);
    let dark = qcolor::darker(background, 150);
    let shadow = qcolor::darker(background, 300);
    win_shades(rect, scale, [background, shadow, light, dark], Some(background))
}

/// PlaceholderText of a widget whose QSS sets `color:` (QLineEdit, QComboBox in
/// theme.qss): QRenderRule::configurePalette uses the foreground at half alpha.
pub fn qss_placeholder(foreground: Rgba) -> Rgba {
    qcolor::alpha(foreground, 128)
}
