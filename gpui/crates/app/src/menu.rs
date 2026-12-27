//! Popup menus as Qt draws them: a QMenu under QStyleSheetStyle (theme.qss has
//! no QMenu rules), so Fusion's PE_PanelMenu, CE_MenuItem and CT_MenuItem
//! (qfusionstyle.cpp) with QMenuPrivate::updateActionRects' sizing (qmenu.cpp,
//! Qt 6.12.0). Item contents and enablement follow MainWindow::treeMenu.
//!
//! GPUI has no child popup windows, so the menu is drawn inside the main
//! window at the position Qt's popup window takes; a menu that would cross the
//! window's bottom or right edge is moved inside it (Qt keeps it on screen instead).

use crate::document::{Document, Kind};
use crate::fusion::{self, Arrow};
use crate::icons;
use crate::qtext::{self, Align, Weight};
use crate::shell::Ctx;
use cmremote_theme::{font, qcolor, Palette};
use gpui_kit::*;

/// QCommonStyle CT_MenuItem: font height + 8 (the 16 px icon + 4 is smaller).
pub const ITEM_H: f32 = 24.;
/// A plain separator: 2 px.
pub const SEPARATOR_H: f32 = 2.;
/// Fusion's check/icon column starts at menuItemHMargin + windowsItemFrame − 1.
const CHECK_COL_X: f32 = 3. + 2. - 1.;
/// Fusion menuRightBorder.
const RIGHT_BORDER: f32 = 15.;

#[derive(Clone, Debug)]
pub enum Item {
    Action {
        /// The QAction objectName (empty for submenus), as the parity dump reports it.
        name: &'static str,
        text: String,
        shortcut: &'static str,
        icon: Option<&'static str>,
        enabled: bool,
        submenu: bool,
        /// A checkable action's state.
        check: Option<bool>,
    },
    Separator,
}

impl Item {
    fn action(name: &'static str, text: &str, shortcut: &'static str, icon: Option<&'static str>, enabled: bool) -> Self {
        Item::Action { name, text: text.into(), shortcut, icon, enabled, submenu: false, check: None }
    }

    fn checkable(name: &'static str, text: &str, checked: bool, enabled: bool) -> Self {
        Item::Action { name, text: text.into(), shortcut: "", icon: None, enabled, submenu: false, check: Some(checked) }
    }

    fn submenu(text: &str, icon: Option<&'static str>, enabled: bool) -> Self {
        Item::Action { name: "", text: text.into(), shortcut: "", icon, enabled, submenu: true, check: None }
    }

    pub fn height(&self) -> f32 {
        match self {
            Item::Action { .. } => ITEM_H,
            Item::Separator => SEPARATOR_H,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Menu {
    /// Top-left in window coordinates (QMenu::popup's global position).
    pub x: f32,
    pub y: f32,
    pub items: Vec<Item>,
    pub width: f32,
    /// The width QMenuPrivate reserves for shortcut text (its `tabWidth`).
    pub tab_width: f32,
    pub hovered: Option<usize>,
}

impl Menu {
    /// Lays the menu out as QMenuPrivate::updateActionRects does.
    pub fn new(x: f32, y: f32, items: Vec<Item>, fonts: &mut qtext::Fonts) -> Self {
        // maxIconWidth: the 16 px small icon + 4 when any action has an icon.
        let icons = items.iter().any(|i| matches!(i, Item::Action { icon: Some(_), .. }));
        let check_col = if icons { 20_f32 } else { 0. }.max(12.);
        let mut tab_width = 0_f32;
        let mut column = 0_f32;
        for item in &items {
            let width = match item {
                Item::Separator => 2.,
                Item::Action { text, shortcut, submenu, .. } => {
                    // QStyleOptionMenuItem::reservedShortcutWidth is the running tabWidth
                    // before this action adds its own shortcut.
                    let reserved = tab_width;
                    if !shortcut.is_empty() {
                        tab_width = tab_width.max(fonts.width(shortcut, Weight::Regular, font::SIZE).round());
                    }
                    // fm.boundingRect(...).width(): the advance rounded up to whole pixels.
                    let mut w = fonts.width(text, Weight::Regular, font::SIZE).ceil();
                    if !shortcut.is_empty() {
                        w += reserved;
                    } else if *submenu {
                        w += 2. * 6.; // menuArrowHMargin
                    }
                    w
                }
            };
            // QFusionStyle CT_MenuItem.
            let w = (width + check_col + 2. + RIGHT_BORDER + 10. + 12.).max(120.);
            column = column.max(w);
        }
        Self { x, y, items, width: column + tab_width, tab_width, hovered: None }
    }

    pub fn height(&self) -> f32 {
        self.items.iter().map(Item::height).sum()
    }

    /// Each item's top edge, as QMenu::actionGeometry reports it.
    pub fn tops(&self) -> Vec<f32> {
        let mut y = 0.;
        self.items
            .iter()
            .map(|item| {
                let top = y;
                y += item.height();
                top
            })
            .collect()
    }

    /// Keeps the menu inside a window of this size (see the module comment).
    pub fn clamp(&mut self, width: f32, height: f32) {
        self.x = self.x.min(width - self.width).max(0.);
        self.y = self.y.min(height - self.height()).max(0.);
    }

    /// The parity driver's `menu-dump` reply.
    pub fn dump(&self, origin: (f32, f32)) -> String {
        let mut out = vec![format!("{},{},{},{}", origin.0 + self.x, origin.1 + self.y, self.width, self.height())];
        for (item, top) in self.items.iter().zip(self.tops()) {
            out.push(match item {
                Item::Separator => format!("|||es|0,{top},{},2", self.width),
                Item::Action { name, text, shortcut, icon, enabled, submenu, check } => {
                    let mut flags = String::new();
                    if *enabled {
                        flags.push('e');
                    }
                    if *submenu {
                        flags.push('m');
                    }
                    if icon.is_some() {
                        flags.push('i');
                    }
                    match check {
                        Some(true) => flags.push_str("cx"),
                        Some(false) => flags.push('c'),
                        None => {}
                    }
                    format!("{name}|{text}|{shortcut}|{flags}|0,{top},{},{}", self.width, ITEM_H)
                }
            });
        }
        out.join(";")
    }
}

/// What a tree context menu is for (MainWindow::treeMenu's `id` and `document`).
pub struct TreeTarget<'a> {
    pub doc: &'a Document,
    /// None for the file's root item.
    pub id: Option<&'a str>,
    /// RM_WITH_RDP: RDP connections are connectable only in builds with RDP.
    pub rdp: bool,
    /// Whether a session of this profile (or one beneath it) is open.
    pub active: bool,
}

/// MainWindow::treeMenu.
pub fn tree_menu(target: &TreeTarget) -> Vec<Item> {
    let doc = target.doc;
    let profile = target.id.and_then(|id| doc.get(id));
    // DocumentContext::canWrite with no transition pending.
    let writable = true;
    let has_id = target.id.is_some();
    let connection = profile.is_some_and(|p| p.kind == Kind::Connection);
    let protocol = profile.map(|p| p.effective_str("protocol")).unwrap_or_default();
    let can_connect = target.id.is_some_and(|id| !connectable_profiles(doc, id, target.rdp).is_empty());
    let sibling = |delta: i32| target.id.is_some_and(|id| sibling_move(doc, id, delta));
    use Item as I;
    let mut items = vec![
        I::action("actionTreeConnect", "Connect", "⇧⌘C", Some("original/Run_16x.png"), can_connect),
        I::submenu("Connect (with options)", None, can_connect && connection),
        I::action("actionTreeDisconnect", "Disconnect", "", Some("original/Stop_16x.png"), target.active),
        I::Separator,
        I::submenu("External Tools", Some("original/Console_16x.png"), true),
        I::action("actionTreeTransfer", "Transfer File (SSH)", "", Some("original/SyncArrow_16x.png"), connection && protocol == "ssh"),
        I::Separator,
        I::action("actionTreeDuplicate", "Duplicate", "⌘D", Some("original/Copy_16x.png"), writable && has_id),
        I::action("actionTreeRename", "Rename", "F2", Some("original/Rename_16x.png"), writable && has_id),
        I::action("actionTreeDelete", "Delete…", "⌦", Some("original/Close_16x.png"), writable && has_id),
        I::Separator,
        I::submenu("Import", None, writable),
        // DocumentStatus::metadataAvailable: the file was read.
        I::action("actionExport", "Export to File…", "", None, true),
        I::Separator,
        I::action("actionAddConnection", "New Connection", "", Some("original/AddItem_16x.png"), writable),
        I::action("actionAddFolder", "New folder", "", Some("original/AddFolder_16x.png"), writable),
        I::Separator,
        I::submenu("Sort", None, true),
        I::action("actionMoveUp", "Move up", "⌘↑", Some("original/GlyphUp_16x.png"), writable && sibling(-1)),
        I::action("actionMoveDown", "Move down", "⌘↓", Some("original/GlyphDown_16x.png"), writable && sibling(1)),
    ];
    if !has_id {
        // Connection files are a CMRemote addition; their commands follow mRemoteNG's items.
        items.push(I::Separator);
        if !doc.unlocked {
            items.push(I::action("actionUnlockPasswords", "Unlock passwords…", "", None, true));
        } else {
            items.push(I::action("actionLockPasswords", "Lock passwords", "", None, true));
        }
        items.push(I::action("actionChangeMaster", "Set or change file password…", "", None, true));
        items.push(I::action("actionSaveFile", "Save connection file", "", None, writable));
        items.push(I::action("actionCloseFile", "Close connection file", "", None, true));
    }
    items
}

/// What a session tab's menu is for (MainWindow::sessionMenu's pane).
pub struct SessionTarget {
    pub protocol: String,
    /// A saved connection (Quick Connect sessions have none).
    pub saved: bool,
    pub active: bool,
    pub clipboard_sharing: bool,
    pub clipboard_available: bool,
    pub smart_size: bool,
    pub capture_available: bool,
    /// Sessions in the same panel, this one included.
    pub siblings: usize,
}

/// MainWindow::sessionMenu (no transition pending, the window not closing, no mock sessions).
pub fn session_menu(t: &SessionTarget) -> Vec<Item> {
    use Item as I;
    let mut items = Vec::new();
    if t.protocol == "ssh" {
        items.push(I::action("actionTerminalAppearance", "Terminal Settings…", "", None, true));
    }
    items.push(I::action("actionTabReconnect", "Reconnect", "", Some("original/Refresh_16x.png"), true));
    items.push(I::action("actionDifferentCredentials", "Connect with different credentials…", "", None, t.saved));
    items.push(I::action("actionTabDisconnect", "Disconnect", "", Some("original/Remove_16x.png"), t.active));
    if !t.saved {
        items.push(I::action("actionSaveAsConnection", "Save as connection…", "", None, true));
    }
    let rdp = t.protocol == "rdp";
    items.push(I::checkable(
        "actionSessionClipboard",
        if rdp { "Share clipboard for this session" } else { "Share text clipboard for this session" },
        t.clipboard_sharing,
        t.clipboard_available,
    ));
    if t.protocol == "vnc" {
        items.push(I::checkable("actionTabSmartSize", "SmartSize", t.smart_size, true));
    }
    // DesktopView::captureChordText.
    let chord = if cfg!(target_os = "macos") { "Control+Option" } else { "Ctrl+Alt" };
    items.push(I::action("actionSessionCaptureMouse", &format!("Capture mouse ({chord} to release)"), "", None, t.capture_available));
    items.push(I::action("actionTabClose", "Close tab", "", None, true));
    items.push(I::action("actionTabDisconnectOthers", "Disconnect other tabs", "", Some("original/Remove_16x.png"), t.siblings > 1));
    items.push(I::action("actionTabDisconnectRight", "Disconnect tabs to the right", "", Some("original/Remove_16x.png"), t.siblings > 1));
    items.push(I::action("actionTabRename", "Rename tab", "", Some("original/Rename_16x.png"), true));
    items.push(I::submenu("Move to panel", Some("original/Panel_16x.png"), true));
    items.push(I::Separator);
    items.push(I::action("actionTabFullscreen", "Fullscreen (RDP)", "", Some("original/FullScreen_16x.png"), true));
    items.push(I::action("actionTabMinimize", "Minimize tab", "", Some("original/GlyphDown_16x.png"), true));
    if t.saved {
        items.push(I::Separator);
        if t.protocol == "ssh" {
            items.push(I::action("actionTabTransfer", "Transfer File (SSH)", "", Some("original/SyncArrow_16x.png"), true));
        }
        items.push(I::submenu("External Tools", Some("original/Console_16x.png"), true));
    }
    items
}

/// MainWindow::connectableProfiles: the connection itself, or every connection in a folder.
pub fn connectable_profiles(doc: &Document, id: &str, rdp: bool) -> Vec<String> {
    let connectable = |p: &crate::document::Profile| {
        let protocol = p.effective_str("protocol");
        p.kind == Kind::Connection
            && (protocol == "ssh" || protocol == "vnc" || (rdp && protocol == "rdp"))
            && p.effective.get("unsupported").and_then(|u| u.as_array()).is_none_or(|u| u.is_empty())
            && !p.effective_str("host").is_empty()
    };
    let Some(profile) = doc.get(id) else { return Vec::new() };
    if profile.kind != Kind::Folder {
        return if connectable(profile) { vec![id.to_string()] } else { Vec::new() };
    }
    let mut inside = vec![id.to_string()];
    let mut result = Vec::new();
    for p in &doc.profiles {
        if p.parent.as_ref().is_some_and(|parent| inside.contains(parent)) {
            inside.push(p.id.clone());
            if connectable(p) {
                result.push(p.id.clone());
            }
        }
    }
    result
}

/// MainWindow::profileInScope: the session's profile is the item or lies beneath it.
pub fn in_scope(doc: &Document, id: &str, profile: &str) -> bool {
    let mut current = Some(profile);
    while let Some(p) = current {
        if p == id {
            return true;
        }
        current = doc.get(p).and_then(|p| p.parent.as_deref());
    }
    false
}

/// MainWindow::siblingMove: whether the profile has a sibling in that direction.
fn sibling_move(doc: &Document, id: &str, delta: i32) -> bool {
    let Some(profile) = doc.get(id) else { return false };
    let siblings: Vec<&str> = doc.children(profile.parent.as_deref()).map(|p| p.id.as_str()).collect();
    let Some(from) = siblings.iter().position(|s| *s == id) else { return false };
    let to = from as i32 + delta;
    to >= 0 && (to as usize) < siblings.len()
}

fn place(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// The menu window's contents.
pub fn render(menu: &Menu, ctx: &Ctx, on_hover: impl Fn(Option<usize>, &mut App) + Clone + 'static, on_pick: impl Fn(usize, &mut App) + Clone + 'static, cx: &mut App) -> Stateful<Div> {
    let p: &Palette = ctx.p;
    let width = menu.width;
    // PE_PanelMenu: base.lighter(108) inside a 1 px window.darker(160) frame.
    let mut panel = place(menu.x, menu.y, width, menu.height())
        .id("popup-menu")
        .bg(qcolor::lighter(p.base, 108))
        .border_1()
        .border_color(qcolor::darker(p.window, 160))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
    // checkcol = max(h × 0.79, max(maxIconWidth, 21)) = 21 for 24 px items with 16 px icons.
    let check_col = 21_f32;
    let text_x = CHECK_COL_X + check_col + 3.;
    for (index, (item, top)) in menu.items.iter().zip(menu.tops()).enumerate() {
        // Children are placed relative to the panel's border box; the frame overlays item rects.
        let row = match item {
            Item::Separator => {
                // darkShade.lighter(106) (black at alpha 60), from 5 to right − 5 at center + 0.5.
                place(-1., top - 1., width, SEPARATOR_H).id(("menu-separator", index)).child(place(4.5, 0., width - 4.5 - 6., 1.).bg(qcolor::alpha(qcolor::lighter(rgba(0x000000ff), 106), 60)))
            }
            Item::Action { text, shortcut, icon, enabled, submenu, check, .. } => {
                let selected = menu.hovered == Some(index) && *enabled;
                let mut row = place(-1., top - 1., width, ITEM_H).id(("menu-item", index));
                if selected {
                    row = row.bg(p.highlight).child(place(0., 0., width, ITEM_H).border_1().border_color(fusion::highlighted_outline(p)));
                }
                if let Some(icon) = icon {
                    // QIcon::pixmap (smooth) centered in the check column: QRect::center() is integer.
                    let mode = if *enabled { icons::Mode::Normal } else { icons::Mode::Disabled(icons::Mode::rgb(p.window)) };
                    let cx_ = CHECK_COL_X + ((check_col - 1.) / 2.).floor();
                    let cy_ = ((ITEM_H - 1.) / 2.).floor();
                    row = row.child(place(cx_ - 7., cy_ - 7., 16., 16.).child(ctx.icon_mode(icon, true, mode, cx)));
                }
                if let Some(checked) = check {
                    // Fusion CE_MenuItem: PE_IndicatorCheckBox, 14 px, at (8, 5) in the item.
                    row = row.child(place(8., 5., 14., 14.).child(fusion::check_box(p, ctx.dark, *checked, *enabled)));
                }
                let color = if !enabled { p.disabled_text } else if selected { p.highlighted_text } else { p.text };
                // textRect: windowsItemVMargin (8) top and bottom, AlignVCenter.
                let text_w = width - text_x - RIGHT_BORDER - menu.tab_width + 2.;
                row = row.child(place(text_x, 8., text_w, ITEM_H - 16.).child(qtext::text(text.clone(), color, Weight::Regular, Align::Left, false).size_full()));
                if !shortcut.is_empty() {
                    // From textRect.topRight() (its right() is x + width − 1) to the item's right.
                    let shortcut_x = text_x + text_w - 1.;
                    row = row.child(place(shortcut_x, 8., width - shortcut_x, ITEM_H - 16.).child(qtext::text(*shortcut, color, Weight::Regular, Align::Left, false).size_full()));
                }
                if *submenu {
                    // dim = (h − 4) / 2 at right − 3 − dim, centered with integer math.
                    let dim = ((ITEM_H - 4.) / 2.).floor();
                    let arrow_color = if !enabled {
                        qcolor::alpha(p.disabled_text, 160)
                    } else if selected {
                        qcolor::alpha(p.highlighted_text, 160)
                    } else {
                        fusion::arrow_color(p)
                    };
                    row = row.child(place(width - 3. - dim, (ITEM_H / 2.).floor() - (dim / 2.).floor(), dim, dim).child(fusion::arrow(Arrow::Right, arrow_color).size_full()));
                }
                let hover = on_hover.clone();
                let pick = on_pick.clone();
                let enabled = *enabled;
                row.on_mouse_move(move |_, _, cx| hover(Some(index), cx)).on_mouse_up(MouseButton::Left, move |_, _, cx| {
                    if enabled {
                        pick(index, cx);
                    }
                })
            }
        };
        panel = panel.child(row);
    }
    let leave = on_hover.clone();
    panel.on_hover(move |inside, _, cx| {
        if !inside {
            leave(None, cx)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{qtext, tree_menu, Document, Menu, TreeTarget};

    /// QMenu::sizeHint widths measured with the parity driver's `menu-dump`.
    #[test]
    fn widths_match_qt() {
        let mut fonts = qtext::Fonts::load().unwrap();
        let doc = Document::open(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools/parity/fixtures/confCons.xml"), true).unwrap();
        let rdp = doc.profiles.iter().find(|p| p.name == "rdp-01").unwrap().id.clone();
        let menu = Menu::new(0., 0., tree_menu(&TreeTarget { doc: &doc, id: Some(&rdp), rdp: false, active: false }), &mut fonts);
        assert_eq!((menu.width, menu.height()), (242., 370.));
        let root = Menu::new(0., 0., tree_menu(&TreeTarget { doc: &doc, id: None, rdp: false, active: false }), &mut fonts);
        assert_eq!((root.width, root.height()), (270., 468.));
    }
}
