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

/// PE_PanelButtonCommand for an enabled, not hovered button (`down`: sunken or checked).
/// Painted as Qt does: a 2 px rounded rect stroked at half-pixel offsets, so the
/// outline is the outer 1 px band and the contrast line the next one in.
pub fn panel_button(palette: &Palette, width: f32, height: f32, down: bool) -> Div {
    let button = qcolor::fusion_button(palette.button);
    let fill: Background = if down {
        qcolor::darker(button, 110).into()
    } else {
        let base = qcolor::darker(button, 104);
        linear_gradient(180., linear_color_stop(qcolor::lighter(base, 124), 0.), linear_color_stop(qcolor::lighter(base, 102), 1.))
    };
    div()
        .absolute()
        .w(px(width))
        .h(px(height))
        .rounded(px(2.5))
        .bg(fill)
        .border_1()
        .border_color(outline(palette))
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
        )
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
