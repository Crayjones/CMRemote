//! CMRemote's design tokens: the Qt palette (app/Appearance.cpp), theme.qss
//! metrics and measured geometry, as GPUI values.
//!
//! This is the only place in the GPUI port with literal colors and pixel
//! sizes (the GPUI Kit coding guide's sanctioned exception for the token
//! definition itself). Values must equal docs/gpui-migration/design-tokens.json;
//! the tests below fail if they drift. GPUI Kit's own theme is not used for
//! appearance; only its font family/size (the rem base) is set to match Qt.

use gpui_kit::*;

pub mod qcolor;

/// QPalette roles for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub window: Rgba,
    pub window_text: Rgba,
    pub base: Rgba,
    pub alternate_base: Rgba,
    pub text: Rgba,
    pub button: Rgba,
    pub button_text: Rgba,
    pub light: Rgba,
    pub midlight: Rgba,
    pub mid: Rgba,
    pub dark: Rgba,
    pub shadow: Rgba,
    pub bright_text: Rgba,
    pub tool_tip_base: Rgba,
    pub tool_tip_text: Rgba,
    pub placeholder_text: Rgba,
    pub link: Rgba,
    pub highlight: Rgba,
    pub highlighted_text: Rgba,
    pub accent: Rgba,
    pub disabled_text: Rgba,
    pub disabled_base: Rgba,
}

const fn hex(value: u32) -> Rgba {
    Rgba {
        r: ((value >> 16) & 0xff) as f32 / 255.,
        g: ((value >> 8) & 0xff) as f32 / 255.,
        b: (value & 0xff) as f32 / 255.,
        a: 1.,
    }
}

/// The classic Windows look (Qt light palette).
pub const LIGHT: Palette = Palette {
    window: hex(0xf0f0f0), window_text: hex(0x202020), base: hex(0xffffff), alternate_base: hex(0xf7f7f7),
    text: hex(0x202020), button: hex(0xe5e5e5), button_text: hex(0x202020), light: hex(0xffffff),
    midlight: hex(0xcce8ff), mid: hex(0xababab), dark: hex(0xa0a0a0), shadow: hex(0x696969),
    bright_text: hex(0xffffff), tool_tip_base: hex(0xffffe1), tool_tip_text: hex(0x202020),
    placeholder_text: hex(0x6d6d6d), link: hex(0x0066cc), highlight: hex(0x0078d7), highlighted_text: hex(0xffffff),
    accent: hex(0x0078d7), disabled_text: hex(0x808080), disabled_base: hex(0xffffff),
};

/// Visual Studio Dark (Qt dark palette).
pub const DARK: Palette = Palette {
    window: hex(0x252526), window_text: hex(0xf1f1f1), base: hex(0x1e1e1e), alternate_base: hex(0x252526),
    text: hex(0xf1f1f1), button: hex(0x2d2d30), button_text: hex(0xf1f1f1), light: hex(0xd0d0d0),
    midlight: hex(0x3e3e40), mid: hex(0x3f3f46), dark: hex(0x2d2d30), shadow: hex(0x121212),
    bright_text: hex(0xffffff), tool_tip_base: hex(0x424245), tool_tip_text: hex(0xf1f1f1),
    placeholder_text: hex(0x999999), link: hex(0x3794ff), highlight: hex(0x0078d7), highlighted_text: hex(0xffffff),
    accent: hex(0x007acc), disabled_text: hex(0x6d6d6d), disabled_base: hex(0x252526),
};

/// theme.qss fixed colors.
pub const SESSION_SURFACE: Rgba = hex(0x191919);
pub const SESSION_MESSAGE: Rgba = hex(0xdddddd);
pub const CAPTURE_HINT_BACKGROUND: Rgba = hex(0x1f4e8c);
pub const CAPTURE_HINT_TEXT: Rgba = hex(0xffffff);

/// QColor::darker(factor) as Qt computes it (HSV value divided by factor/100).
pub fn darker(color: Rgba, factor: f32) -> Rgba {
    let Rgba { r, g, b, a } = color;
    let max = r.max(g).max(b);
    if max == 0. {
        return color;
    }
    let value = max / (factor / 100.);
    let scale = value / max;
    Rgba { r: r * scale, g: g * scale, b: b * scale, a }
}

/// Typography (font probe: Qt renders the UI in the system font at 13 px on macOS).
pub mod font {
    pub const FAMILY: &str = ".SystemUIFont";
    pub const SIZE: f32 = 13.;
    pub const LINE_HEIGHT: f32 = 16.;
    pub const TOOLTIP_SIZE: f32 = 11.;
}

/// Geometry in logical pixels (theme.qss, Shell.cpp, MainWindow.cpp, measured AX tree).
pub mod metrics {
    pub const WINDOW_SIZE: (f32, f32) = (1129., 603.);
    pub const WINDOW_MIN: (f32, f32) = (640., 480.);
    pub const TITLE_ROW: f32 = 32.;
    pub const TRAFFIC_LIGHTS_X: f32 = 8.;
    pub const TRAFFIC_LIGHTS_Y: f32 = 8.;
    pub const TOOLBAR_START_X: f32 = 82.;
    pub const TOOL_BUTTON: f32 = 25.;
    pub const TOOLBAR_SPACING: f32 = 1.;
    pub const TOOLBAR_PADDING: f32 = 1.;
    pub const ICON: f32 = 16.;
    pub const FIELD_HEIGHT: f32 = 24.;
    pub const DOCK_TITLE: f32 = 21.;
    pub const DOCK_TITLE_TEXT_X: f32 = 14.;
    pub const DOCK_BUTTON: (f32, f32) = (25., 21.);
    pub const DOCK_GLYPH: f32 = 10.;
    pub const DOCK_GLYPH_STROKE: f32 = 1.2;
    pub const SPLITTER: f32 = 4.;
    pub const LEFT_COLUMN: f32 = 226.;
    /// The Notifications dock area: its 95 px minimum contents (NotificationsPane.ui)
    /// under the 21 px title, inside the 1 px frame. Shell.cpp asks the root splitter
    /// for 95 px, below that minimum, so Qt shows the area at exactly this height.
    pub const NOTIFICATIONS_HEIGHT: f32 = 1. + 21. + 95. + 1.;
    pub const TREE_ROW: f32 = 19.;
    pub const TREE_INDENT: f32 = 16.;
    pub const GRID_ROW: f32 = 23.;
    pub const GRID_CATEGORY_INDENT: f32 = 15.;
    pub const GRID_NAME_INDENT: f32 = 29.;
    pub const GRID_NAME_COLUMN: f32 = 112.;
    pub const HELP_MIN: f32 = 60.;
    pub const SCROLLBAR: f32 = 14.;
    pub const SCROLL_HANDLE_RADIUS: f32 = 4.;
}

/// The active palette, as a GPUI global. `dark` follows the user's choice
/// ("system" resolves to the OS appearance, like Appearance.cpp).
#[derive(Clone, Copy, Debug)]
pub struct CmTheme {
    pub palette: Palette,
    pub dark: bool,
}

impl Global for CmTheme {}

impl CmTheme {
    pub fn new(dark: bool) -> Self {
        Self { palette: if dark { DARK } else { LIGHT }, dark }
    }

    pub fn get(cx: &App) -> &Palette {
        &cx.global::<CmTheme>().palette
    }

    /// Installs the palette and points GPUI Kit's base font at Qt's UI font,
    /// which also fixes the rem size at 13 px (no zoom, as in Qt).
    pub fn install(dark: bool, cx: &mut App) {
        cx.set_global(Self::new(dark));
        gpui_kit::component::Theme::update(cx, |theme| {
            theme.font_family = font::FAMILY.into();
            theme.font_size = px(font::SIZE);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{hex, Palette, DARK, LIGHT};
    use gpui_kit::Rgba;

    fn tokens() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../../docs/gpui-migration/design-tokens.json")).unwrap()
    }

    fn parse(value: &str) -> Rgba {
        hex(u32::from_str_radix(value.trim_start_matches('#'), 16).unwrap())
    }

    fn check(palette: &Palette, colors: &serde_json::Value) {
        let pairs = [
            ("window", palette.window), ("windowText", palette.window_text), ("base", palette.base),
            ("alternateBase", palette.alternate_base), ("text", palette.text), ("button", palette.button),
            ("buttonText", palette.button_text), ("light", palette.light), ("midlight", palette.midlight),
            ("mid", palette.mid), ("dark", palette.dark), ("shadow", palette.shadow), ("brightText", palette.bright_text),
            ("toolTipBase", palette.tool_tip_base), ("toolTipText", palette.tool_tip_text),
            ("placeholderText", palette.placeholder_text), ("link", palette.link), ("highlight", palette.highlight),
            ("highlightedText", palette.highlighted_text), ("accent", palette.accent),
            ("disabledText", palette.disabled_text), ("disabledBase", palette.disabled_base),
        ];
        for (name, value) in pairs {
            assert_eq!(parse(colors[name].as_str().unwrap()), value, "{name}");
        }
    }

    #[test]
    fn palettes_match_design_tokens() {
        let tokens = tokens();
        check(&LIGHT, &tokens["colors"]["light"]);
        check(&DARK, &tokens["colors"]["dark"]);
    }

    #[test]
    fn darker_matches_qt() {
        // TitleBarDecoration: window.darker(118) — light #f0f0f0 → #cbcbcb.
        let c = super::darker(LIGHT.window, 118.);
        assert_eq!((c.r * 255.).round() as u8, 0xcb);
    }
}
