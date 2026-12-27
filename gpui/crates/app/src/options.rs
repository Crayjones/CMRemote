//! The Settings dialog (app/OptionsDialog.cpp, app/ui/OptionsDialog.ui).
//!
//! Qt opens it window-modal (`open()`), which macOS shows as a sheet on the main
//! window. GPUI has no sheets: the dialog is its own borderless window at the
//! sheet's position (centered on the main window, top-aligned), and the main
//! window ignores input while it is open.
//!
//! Geometry is the Qt layout's (the parity driver's `widgets OptionsDialog`):
//! QVBoxLayout margins 11 and page margins 9, a 150 px category list, and the
//! dialog's size hint, which the Remote Desktop page's height sets.

use crate::fusion::{self, Arrow};
use crate::qtext::{self, Align, Weight};
use crate::Preferences;
use cmremote_theme::{font, CmTheme, Palette};
use gpui_kit::*;

/// QDialog::sizeHint() on macOS at 13 pt: the tallest page (Remote Desktop) plus margins.
pub const SIZE: (f32, f32) = (831., 738.);
const PAGES: [&str; 5] = ["Appearance", "Terminal", "Tabs & Panels", "Remote Desktop", "Updates"];
/// An unstyled QListWidget takes QListView's platform font, 12 pt on macOS
/// (QApplication::font(widget) matches the QListView class), and its item height
/// is that font's 15 px line (QStyledItemDelegate, no margins).
const LIST_FONT: f32 = 12.;
const LIST_ROW: f32 = 15.;
const THEMES: [(&str, &str); 3] = [("Match System", "system"), ("Light", "light"), ("Dark", "dark")];

/// PreferenceValues: what the dialog edits.
#[derive(Clone, Debug, PartialEq)]
pub struct Values {
    pub theme: String,
    pub categorized: bool,
    pub property_help: bool,
    pub quick_connect: bool,
    pub lock_toolbars: bool,
    pub openh264: bool,
    pub clipboard: bool,
    pub command_as_control: bool,
    pub auto_update: bool,
}

impl Values {
    pub fn from(preferences: &Preferences) -> Self {
        Self {
            theme: preferences.theme.clone(),
            categorized: preferences.categorized,
            property_help: preferences.property_help,
            quick_connect: preferences.quick_connect,
            lock_toolbars: preferences.lock_toolbars,
            openh264: preferences.openh264,
            clipboard: preferences.clipboard,
            command_as_control: preferences.command_as_control,
            auto_update: preferences.auto_update,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Check {
    Categorized,
    PropertyHelp,
    QuickConnect,
    LockToolbars,
    OpenH264,
    Clipboard,
    CommandAsControl,
    AutoUpdate,
}

impl Check {
    fn get(self, v: &Values) -> bool {
        match self {
            Check::Categorized => v.categorized,
            Check::PropertyHelp => v.property_help,
            Check::QuickConnect => v.quick_connect,
            Check::LockToolbars => v.lock_toolbars,
            Check::OpenH264 => v.openh264,
            Check::Clipboard => v.clipboard,
            Check::CommandAsControl => v.command_as_control,
            Check::AutoUpdate => v.auto_update,
        }
    }

    fn toggle(self, v: &mut Values) {
        let flag = match self {
            Check::Categorized => &mut v.categorized,
            Check::PropertyHelp => &mut v.property_help,
            Check::QuickConnect => &mut v.quick_connect,
            Check::LockToolbars => &mut v.lock_toolbars,
            Check::OpenH264 => &mut v.openh264,
            Check::Clipboard => &mut v.clipboard,
            Check::CommandAsControl => &mut v.command_as_control,
            Check::AutoUpdate => &mut v.auto_update,
        };
        *flag = !*flag;
    }
}

/// What the dialog asks its owner to do.
pub enum Event {
    /// Save these values (OptionsDialog::save); `close` for OK.
    Save { values: Values, close: bool },
    /// The theme combo changed (themePreviewed): apply it without saving.
    PreviewTheme(String),
    /// Cancel or the window closed: restore `theme` if it was previewed.
    Rejected { theme: String },
}

impl EventEmitter<Event> for OptionsDialog {}

pub struct OptionsDialog {
    pub page: usize,
    saved: Values,
    draft: Values,
    theme_open: bool,
    /// The save error OptionsDialog shows above the buttons.
    error: String,
}

impl OptionsDialog {
    pub fn new(values: Values) -> Self {
        Self { page: 0, saved: values.clone(), draft: values, theme_open: false, error: String::new() }
    }

    /// The store's reply to a save.
    pub fn saved(&mut self, result: Result<Values, String>) {
        match result {
            Ok(values) => {
                self.saved = values;
                self.error.clear();
            }
            Err(error) => self.error = error,
        }
    }

    /// OptionsDialog::reject's theme restore.
    pub fn reject_theme(&self) -> String {
        self.saved.theme.clone()
    }

    fn theme_text(&self) -> &'static str {
        THEMES.iter().find(|(_, key)| *key == self.draft.theme).map(|(text, _)| *text).unwrap_or(THEMES[0].0)
    }
}

/// An item view's text (QCommonStylePrivate::viewItemDrawText): the layout's
/// size is rounded to whole pixels and QStyle::alignedRect centers it with
/// integer math, so the baseline is the row top + (15 − 14) / 2 + ascent. The box
/// here is the exact line height (12 pt: ascent 11.59 + descent 2.53), which the
/// centered text then fills.
fn list_text(text: &'static str, color: Rgba) -> Div {
    const LINE: f32 = (742. + 162.) / 64.;
    let top = ((LIST_ROW - LINE.round()) / 2.).floor();
    // PM_FocusFrameHMargin + 1 = 3 px text margin.
    at(3., top, 142., LINE).child(qtext::sized(text, color, Weight::Regular, Align::Left, false, LIST_FONT).size_full())
}

pub(crate) fn at(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

pub(crate) fn line(text: impl Into<SharedString>, color: Rgba, align: Align) -> Canvas<()> {
    qtext::text(text, color, Weight::Regular, align, false)
}

/// An 80 × 24 QPushButton (QDialogButtonBox's size), drawn by Fusion.
pub(crate) fn push_button(id: &'static str, x: f32, y: f32, text: &str, default: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
    push_button_sized(id, x, y, 80., text, default, enabled, p)
}

/// `push_button` at its size hint's width (wider than 80 for longer texts).
pub(crate) fn push_button_sized(id: &'static str, x: f32, y: f32, w: f32, text: &str, default: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
    let color = if enabled { p.button_text } else { p.disabled_text };
    at(x, y, w, 24.)
        .id(id)
        .child(fusion::push_button_panel(p, w, 24., default, enabled))
        .child(at(0., 0., w, 24.).child(line(text.to_string(), color, Align::Center).size_full()))
}

/// `push_button` whose text has a mnemonic ("&Yes"): Fusion underlines that character.
pub(crate) fn push_button_mnemonic(id: &'static str, x: f32, y: f32, text: &str, mnemonic: Option<usize>, default: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
    let Some(index) = mnemonic else { return push_button(id, x, y, text, default, enabled, p) };
    let color = if enabled { p.button_text } else { p.disabled_text };
    at(x, y, 80., 24.)
        .id(id)
        .child(fusion::push_button_panel(p, 80., 24., default, enabled))
        .child(at(0., 0., 80., 24.).child(qtext::mnemonic(text.to_string(), index, color).size_full()))
}

/// A QLabel: one line, or wrapped (wordWrap) at the label's width.
pub(crate) fn label(x: f32, y: f32, w: f32, h: f32, text: &str, p: &Palette, wrap: bool) -> Div {
    let body = if wrap {
        qtext::label_paragraph(text.to_string(), p.window_text, Weight::Regular, Align::Left).size_full()
    } else {
        line(text.to_string(), p.window_text, Align::Left).size_full()
    };
    at(x, y, w, h).child(body)
}

impl OptionsDialog {
    fn check(&self, id: Check, x: f32, y: f32, w: f32, text: &str, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        // QCheckBox 21 px tall: the 14 px indicator centered ((21 − 14) / 2 = 3), the
        // label at indicator.right() + PM_CheckBoxLabelSpacing (13 + 6, SE_CheckBoxContents).
        at(x, y, w, 21.)
            .id(SharedString::from(format!("check-{id:?}")))
            .child(at(0., 3., 14., 14.).child(fusion::check_box(p, dark, id.get(&self.draft), true)))
            .child(at(19., 0., w - 19., 21.).child(line(text.to_string(), p.window_text, Align::Left).size_full()))
            .on_click(cx.listener(move |this, _, _, cx| {
                id.toggle(&mut this.draft);
                cx.notify();
            }))
    }

    fn button(&self, id: &'static str, x: f32, y: f32, text: &str, default: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
        push_button(id, x, y, text, default, enabled, p)
    }

    /// A QListWidget: PE_Frame around a base-colored viewport.
    fn list(x: f32, y: f32, w: f32, h: f32, p: &Palette) -> Div {
        at(x, y, w, h).bg(p.base).border_1().border_color(fusion::frame_color(p))
    }

    fn appearance(&self, p: &Palette, dark: bool, scale: f32, cx: &mut Context<Self>) -> Div {
        // The theme QComboBox: theme.qss field (base, 1 px mid border, padding 2) with
        // QWindowsStyle's drop-down bevel; the label starts 3 px inside the frame
        // (measured against the reference: border + padding, less one).
        let combo = at(224., 20., 107., 24.)
            .id("theme")
            .bg(p.base)
            .border_1()
            .border_color(p.mid)
            .child(at(2., 0., 105. - 2. - 16., 22.).child(line(self.theme_text(), p.text, Align::Left).size_full()))
            .child(fusion::qss_combo_drop_down(p.base, (105. - 16., 0., 16., 22.), scale))
            .child(at(105. - 16., 0., 16., 22.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(p)).size_full()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.theme_open = !this.theme_open;
                cx.notify();
            }));
        div()
            .size_full()
            .child(label(176., 20., 42., 24., "Theme", p, false))
            .child(combo)
            .child(label(176., 50., 635., 16., "Config appearance", p, false))
            .child(self.check(Check::Categorized, 176., 72., 635., "Group properties by category", p, dark, cx))
            .child(self.check(Check::PropertyHelp, 176., 99., 635., "Show property help", p, dark, cx))
    }

    fn panels(&self, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .child(label(176., 20., 635., 16., "Toolbars", p, false))
            .child(self.check(Check::QuickConnect, 176., 42., 635., "Show Quick Connect toolbar", p, dark, cx))
            .child(self.check(Check::LockToolbars, 176., 69., 635., "Lock toolbar positions", p, dark, cx))
    }

    fn remote_desktop(&self, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Div {
        // OpenH264Codec::statusText() while the codec is off.
        let status = if self.saved.openh264 { "" } else { "Off. Remote desktops use other graphics formats." };
        div()
            .size_full()
            .child(label(176., 20., 635., 16., "Video", p, false))
            .child(self.check(Check::OpenH264, 176., 42., 635., "Use H.264 video (downloads Cisco's OpenH264)", p, dark, cx))
            .child(label(176., 69., 635., 16., "OpenH264 Video Codec provided by Cisco Systems, Inc.", p, true))
            .child(label(176., 91., 635., 16., status, p, true))
            .child(label(176., 113., 635., 32., "H.264 makes video and animation smoother on slow connections. When it is off, remote desktops use other graphics formats.", p, true))
            .child(label(176., 151., 635., 16., "Clipboard", p, false))
            .child(self.check(Check::Clipboard, 176., 173., 635., "Share clipboard text with remote desktops", p, dark, cx))
            .child(label(176., 200., 635., 48., "Applies to Quick Connect and to every RDP or VNC connection whose Clipboard is not set on the connection or one of its folders. Set Clipboard in Config to change one connection. RDP also shares files; images are not shared.", p, true))
            .child(label(176., 254., 635., 16., "Keyboard", p, false))
            .child(self.check(Check::CommandAsControl, 176., 276., 635., "Command key sends Control (Control key sends Windows)", p, dark, cx))
            .child(label(176., 303., 635., 32., "Applies to RDP and VNC desktops. When off, Control sends Control and Command sends the Windows/Super key.", p, true))
            .child(label(176., 341., 635., 16., "VNC certificates", p, false))
            .child(label(176., 363., 635., 48., "Servers using a VeNCrypt X509 type are verified like websites: certificate authorities your system trusts (Keychain on macOS) are always accepted, and the certificate must name the host you connect to. Import a private certificate authority to trust every server it issued. Changes here are saved immediately.", p, true))
            .child(label(176., 417., 635., 16., "Imported certificate authorities", p, false))
            .child(Self::list(176., 439., 635., 70., p))
            .child(self.button("vnc-import", 176., 515., "Import…", false, true, p))
            .child(self.button("vnc-authority-remove", 262., 515., "Remove", false, false, p))
            .child(label(176., 545., 635., 16., "Server certificates you chose to always trust", p, false))
            .child(Self::list(176., 567., 635., 69., p))
            .child(self.button("vnc-server-remove", 176., 642., "Remove", false, false, p))
    }

    fn updates(&self, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .child(label(176., 20., 635., 16., "Updates", p, false))
            .child(self.check(Check::AutoUpdate, 176., 42., 635., "Automatically check for and download new versions", p, dark, cx))
            .child(label(176., 69., 635., 64., "CMRemote checks GitHub at startup and once a day. A verified update downloads in the background, then CMRemote asks whether to install it now, when you quit, later, or not at all. Nothing installs or restarts without your choice. The macOS app and the Linux AppImage install updates themselves; other copies link to the download.", p, true))
    }

    /// The theme combo's popup: QComboBox's list view in a PE_PanelMenu-colored frame,
    /// one 16 px row per item, the current item highlighted.
    fn theme_popup(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut popup = at(224., 44., 107., THEMES.len() as f32 * 16. + 2.).bg(p.base).border_1().border_color(cmremote_theme::qcolor::darker(p.window, 160));
        for (index, (text, key)) in THEMES.iter().enumerate() {
            let selected = *key == self.draft.theme;
            let mut row = at(0., index as f32 * 16., 105., 16.).id(("theme-item", index));
            if selected {
                row = row.bg(p.highlight);
            }
            let color = if selected { p.highlighted_text } else { p.text };
            let key = key.to_string();
            popup = popup.child(row.child(at(3., 0., 100., 16.).child(line(*text, color, Align::Left).size_full())).on_click(cx.listener(move |this, _, _, cx| {
                this.theme_open = false;
                if this.draft.theme != key {
                    this.draft.theme = key.clone();
                    cx.emit(Event::PreviewTheme(key.clone()));
                }
                cx.notify();
            })));
        }
        popup
    }
}

impl Render for OptionsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *CmTheme::get(cx);
        let dark = cx.global::<CmTheme>().dark;
        let scale = window.scale_factor();
        // The category list.
        let mut categories = Self::list(11., 11., 150., 664., &p);
        for (index, name) in PAGES.iter().enumerate() {
            let selected = index == self.page;
            let mut row = at(0., index as f32 * LIST_ROW, 148., LIST_ROW).id(("category", index));
            if selected {
                row = row.bg(p.highlight);
            }
            let color = if selected { p.highlighted_text } else { p.text };
            categories = categories.child(
                row.child(list_text(*name, color)).on_click(cx.listener(move |this, _, _, cx| {
                    this.page = index;
                    this.theme_open = false;
                    cx.notify();
                })),
            );
        }
        let page = match self.page {
            0 => self.appearance(&p, dark, scale, cx),
            // The Terminal page (TerminalAppearancePage) is not ported yet.
            1 => div(),
            2 => self.panels(&p, dark, cx),
            3 => self.remote_desktop(&p, dark, cx),
            _ => self.updates(&p, dark, cx),
        };
        let mut root = div()
            .id("options")
            .relative()
            .size_full()
            .bg(p.window)
            .font_family(font::FAMILY)
            .text_size(px(font::SIZE))
            .child(categories)
            .child(page)
            .child(label(11., 681., 809., 16., &self.error.clone(), &p, true))
            .child(self.button("apply", 11., 703., "Apply", false, true, &p).on_click(cx.listener(|this, _, _, cx| {
                cx.emit(Event::Save { values: this.draft.clone(), close: false });
            })))
            .child(self.button("cancel", 654., 703., "Cancel", false, true, &p).on_click(cx.listener(|this, _, _, cx| {
                cx.emit(Event::Rejected { theme: this.reject_theme() });
            })))
            .child(self.button("ok", 740., 703., "OK", true, true, &p).on_click(cx.listener(|this, _, _, cx| {
                cx.emit(Event::Save { values: this.draft.clone(), close: true });
            })));
        if self.theme_open && self.page == 0 {
            root = root.child(self.theme_popup(&p, cx));
        }
        root
    }
}

/// The open dialog, so the parity driver and the main window can reach it.
#[derive(Default)]
pub struct OptionsWindow(pub Option<(AnyWindowHandle, Entity<OptionsDialog>)>);

impl Global for OptionsWindow {}

pub fn current(cx: &App) -> Option<(AnyWindowHandle, Entity<OptionsDialog>)> {
    cx.try_global::<OptionsWindow>().and_then(|w| w.0.clone())
}

/// Opens the dialog at the sheet position of `main` (MainWindow::openSettings); raises it if open.
pub fn open(main: Bounds<Pixels>, values: Values, parity: bool, cx: &mut App) -> Option<Entity<OptionsDialog>> {
    if let Some((handle, entity)) = current(cx) {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return Some(entity);
    }
    let (w, h) = SIZE;
    let origin = point(main.origin.x + px(((f32::from(main.size.width) - w) / 2.).floor()), main.origin.y);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: size(px(w), px(h)) })),
        titlebar: None,
        is_resizable: false,
        is_minimizable: false,
        focus: !parity,
        show: !parity,
        ..Default::default()
    };
    let (handle, entity) = gpui_kit::open_window(options, cx, move |_, cx| cx.new(|_| OptionsDialog::new(values))).ok()?;
    cx.set_global(OptionsWindow(Some((handle, entity.clone()))));
    Some(entity)
}

pub fn close(cx: &mut App) {
    if let Some((handle, _)) = current(cx) {
        cx.set_global(OptionsWindow(None));
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}
