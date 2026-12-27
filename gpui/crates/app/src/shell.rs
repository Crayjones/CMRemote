//! The main window (Qt `MainWindow` with `ShellUi`): the Quick Connect title
//! row, the Connections and Config panes docked on the left, the General
//! panel and the Notifications strip. Geometry is Qt's: theme.qss metrics,
//! Fusion painting, QSplitter proportions and the measured macOS layout
//! (docs/gpui-migration/01-audit.md §5).

use crate::config::{self, Entry, Subject};
use crate::document::{Document, Kind};
use crate::fusion::{self, Arrow};
use crate::icons;
use crate::qtext::{self, Align, Weight};
use cmremote_theme::{font, metrics as m, qcolor, CmTheme, Palette};
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub enum Selection {
    Root,
    Profile(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pane {
    Connections,
    Config,
    Notifications,
}

pub struct Shell {
    pub document: Option<Document>,
    pub root_expanded: bool,
    pub expanded: HashSet<String>,
    pub selection: Selection,
    pub config_key: &'static str,
    pub categorized: bool,
    pub help_visible: bool,
    pub group_expanded: HashMap<&'static str, bool>,
    pub notifications_open: bool,
    pub focused: Pane,
    pub quick_connect: bool,
    pub notices: Vec<crate::notifications::Notice>,
    /// The open context menu, if any.
    pub menu: Option<crate::menu::Menu>,
    /// Parity runs with --show: the window is on screen and renders by itself.
    pub shown: bool,
    /// RM_WITH_RDP: whether this build can open RDP sessions (the parity
    /// reference driver is built without it).
    pub rdp: bool,
    /// The application data directory and the preferences read from it.
    pub data: PathBuf,
    pub preferences: crate::Preferences,
    /// Parity runs keep every window hidden and unfocused.
    pub parity: bool,
    /// A window-modal dialog (the Settings sheet) is open: the window ignores input.
    pub modal: bool,
    options_events: Option<Subscription>,
    /// Open sessions in the session panel, and the open tab.
    pub sessions: Vec<crate::sessions::SessionTab>,
    pub active_session: Option<usize>,
    /// The connection waiting on the credentials prompt (MainWindow::credentialAttempt_).
    pending: Option<crate::sessions::Connect>,
    /// Open VNC password prompts (SessionPane::vncPassword_), one per session at most.
    vnc_prompts: Vec<VncPrompt>,
    /// MainWindow::folderConnect_: a folder's connections, connected one prompt at a time.
    folder_connect: std::collections::VecDeque<String>,
    folder_connect_folder: Option<String>,
    /// The open "Review imported passwords" box's answer.
    review_events: Option<Subscription>,
    /// The VNC certificate review open for a session (SessionPane::vncPassword_ holding a
    /// VncCertificateDialog): its profile and the dialog's subscription.
    certificate_review: Option<(String, Subscription)>,
    /// FreeRDP's in-session credentials request (RdpWorker::credentialsRequired) being asked:
    /// the session's profile and the prompt's subscription.
    rdp_prompt: Option<(String, Subscription)>,
    /// The file password prompt (promptFileUnlock), and whether to ask once the window shows
    /// (MainWindow's open reply: a locked file prompts right away).
    file_unlock: Option<FileUnlock>,
    unlock_on_show: bool,
    /// MainWindow::vncTrust_: vnc-certificates.json next to the preferences.
    vnc_trust: crate::vnc_trust::VncTrustStore,
    credential_events: Option<Subscription>,
    rename_events: Option<Subscription>,
    /// The main window's bounds at the last render, where prompts open as sheets.
    pub window_bounds: Bounds<Pixels>,
    /// The host clipboard endpoint and every session's SessionClipboard.
    clipboards: crate::clipboard::Clipboards,
    /// Parity runs use a private clipboard and never touch the user's.
    host_clipboard: HostClipboard,
    /// Each desktop session's clipboard focus as last applied (SessionPane::refreshClipboardFocus),
    /// and whether its desktop had keyboard focus in the active window at the last render.
    clipboard_focus: Vec<(u64, bool)>,
    desktop_focused: Vec<(u64, bool)>,
    /// Parity: treat the window as active and the open desktop session as focused (the
    /// parity app is never shown or focused, so as not to disturb the user).
    pub parity_clipboard_focus: bool,
    clipboard_poll: Option<Task<()>>,
    /// The open popup is this session tab's menu (MainWindow::sessionMenu); None: the tree's.
    menu_session: Option<u64>,
    /// The main window, for commands that act on it (Minimize tab).
    window_handle: Option<AnyWindowHandle>,
    next_session_id: u64,
    /// Sessions shown in their own fullscreen window (MainWindow::fullscreenWindows_).
    fullscreen: Vec<FullscreenEntry>,
    /// Connections opened with "Connect (with options) › Fullscreen" (MainWindow::fullscreenOnOpen_).
    fullscreen_on_open: Vec<String>,
    /// The window's content size and its display's size at the last render.
    viewport: (f32, f32),
    screen_size: Option<(u32, u32)>,
}

/// MainWindow::FullscreenEntry: a session's fullscreen window.
struct FullscreenEntry {
    id: u64,
    handle: AnyWindowHandle,
    view: Entity<crate::fullscreen::Fullscreen>,
    _events: Subscription,
}

/// A connection waiting for its credentials (MainWindow::CredentialAttempt).
/// What runs once the connection file is unlocked (MainWindow::FileUnlock::continuations).
type Continuation = Box<dyn FnOnce(&mut Shell, &mut Context<Shell>)>;

/// MainWindow::FileUnlock: the file password prompt's attempts and what waits on it.
struct FileUnlock {
    submissions: u32,
    error: String,
    continuations: Vec<Continuation>,
    events: Option<Subscription>,
}

struct Attempt {
    connect: crate::sessions::Connect,
    request: crate::credentials::Request,
    folder: Option<String>,
}

/// A VNC session's password prompt window.
struct VncPrompt {
    profile: String,
    handle: AnyWindowHandle,
    dialog: Entity<crate::credentials::CredentialsDialog>,
    _events: Subscription,
}

/// One visible tree row.
struct TreeRow {
    selection: Selection,
    depth: usize,
    text: String,
    icon: (String, bool),
    children: bool,
    open: bool,
}

/// Window geometry derived like Qt's dock splitters (ShellUi::resetDocks):
/// the left column is 226 px, Connections and Config split 21:25, Config's
/// grid and help split 170:65 with help at least 60 px, Notifications 95 px.
struct Layout {
    width: f32,
    connections_h: f32,
    config_y: f32,
    config_h: f32,
    grid_h: f32,
    help_h: f32,
    main_h: f32,
}

impl Layout {
    fn new(width: f32, height: f32, notifications: bool) -> Self {
        let dock_h = height - m::TITLE_ROW;
        let main_h = if notifications { dock_h - m::SPLITTER - m::NOTIFICATIONS_HEIGHT } else { dock_h };
        let available = main_h - m::SPLITTER;
        let connections_h = (available * 21. / 46.).round();
        let config_h = available - connections_h;
        let contents = config_h - 2. - m::DOCK_TITLE - TOOLBAR_H;
        let mut grid_h = ((contents - m::SPLITTER) * 170. / 235.).round();
        let mut help_h = contents - m::SPLITTER - grid_h;
        if help_h < m::HELP_MIN {
            help_h = m::HELP_MIN;
            grid_h = contents - m::SPLITTER - help_h;
        }
        Self {
            width,
            connections_h,
            config_y: m::TITLE_ROW + connections_h + m::SPLITTER,
            config_h,
            grid_h,
            help_h,
            main_h,
        }
    }
}

/// A pane toolbar: 1 px padding around 25 px tool buttons.
const TOOLBAR_H: f32 = 27.;
const SEARCH_H: f32 = 24.;

fn at(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// A single-line label filling its box: Qt-shaped text, vertically centered (QStyle::drawItemText).
fn label(text: impl Into<SharedString>, color: Rgba) -> Div {
    div().size_full().child(qtext::text(text, color, Weight::Regular, Align::Left, false).size_full())
}

/// `label` with weight and right elision (item views elide with "…").
fn cell(text: impl Into<SharedString>, color: Rgba, weight: Weight) -> Div {
    div().size_full().child(qtext::text(text, color, weight, Align::Left, true).size_full())
}

/// The host clipboard the sessions share.
pub enum HostClipboard {
    System,
    Memory(crate::clipboard::Memory),
}

/// [`HostClipboard`] as the clipboard module's [`crate::clipboard::Host`].
struct HostAccess<'a> {
    clipboard: &'a mut HostClipboard,
    cx: &'a mut App,
}

impl crate::clipboard::Host for HostAccess<'_> {
    fn read(&mut self) -> Option<String> {
        match self.clipboard {
            HostClipboard::System => crate::clipboard::readable(self.cx.read_from_clipboard().and_then(|item| item.text())),
            HostClipboard::Memory(memory) => memory.read(),
        }
    }
    fn write(&mut self, text: &str) {
        match self.clipboard {
            HostClipboard::System => self.cx.write_to_clipboard(ClipboardItem::new_string(text.to_string())),
            HostClipboard::Memory(memory) => memory.write(text),
        }
    }
}

impl Shell {
    pub fn new(data: &PathBuf, preferences: &crate::Preferences, parity: bool) -> Self {
        let path = data.join("confCons.xml");
        let mut notices = Vec::new();
        // MainWindow: DesktopView::setCommandAsControl from Settings.
        cmremote_remote_view::input::set_command_as_control(preferences.command_as_control);
        // Parity runs never detach or hide the user's pointer: capture is a state only.
        cmremote_remote_view::capture::set_native(!parity);
        let document = match Document::open(&path, preferences.clipboard) {
            Ok(doc) => {
                let locked = if doc.unlocked { "" } else { " (locked; enter the file password to use saved passwords)" };
                notices.push(crate::notifications::Notice::information(format!("Opened {}{locked}", doc.path.display())));
                Some(doc)
            }
            // MainWindow::fail: the error goes to the notifications (the warning
            // QMessageBox that also opens outside test mode is not ported yet).
            Err(error) => {
                notices.push(crate::notifications::Notice::error(error));
                None
            }
        };
        // The open reply's prompt: a file with its own password asks for it right away.
        let unlock_on_show = document.as_ref().is_some_and(|doc| !doc.unlocked && doc.password_protected != Some(false));
        Self {
            document,
            root_expanded: true,
            expanded: HashSet::new(),
            selection: Selection::Root,
            config_key: "name",
            categorized: preferences.categorized,
            help_visible: preferences.property_help,
            group_expanded: HashMap::new(),
            notifications_open: false,
            focused: Pane::Connections,
            quick_connect: preferences.quick_connect,
            notices,
            menu: None,
            shown: false,
            rdp: true,
            data: data.clone(),
            preferences: preferences.clone(),
            parity,
            modal: false,
            options_events: None,
            sessions: Vec::new(),
            active_session: None,
            pending: None,
            folder_connect: Default::default(),
            folder_connect_folder: None,
            review_events: None,
            certificate_review: None,
            rdp_prompt: None,
            file_unlock: None,
            unlock_on_show,
            vnc_trust: crate::vnc_trust::VncTrustStore::new(Some(data.join("vnc-certificates.json"))),
            vnc_prompts: Vec::new(),
            credential_events: None,
            rename_events: None,
            window_bounds: Bounds::default(),
            clipboards: Default::default(),
            host_clipboard: if parity { HostClipboard::Memory(Default::default()) } else { HostClipboard::System },
            clipboard_focus: Vec::new(),
            desktop_focused: Vec::new(),
            parity_clipboard_focus: false,
            clipboard_poll: None,
            menu_session: None,
            fullscreen: Vec::new(),
            fullscreen_on_open: Vec::new(),
            window_handle: None,
            next_session_id: 1,
            viewport: (0., 0.),
            screen_size: None,
        }
    }

    pub fn root_text(&self) -> String {
        self.document.as_ref().map(|d| format!("Connections — {}", d.file_name())).unwrap_or_default()
    }

    fn rows(&self) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        let Some(doc) = &self.document else { return rows };
        rows.push(TreeRow {
            selection: Selection::Root,
            depth: 0,
            text: self.root_text(),
            icon: ("original/ASPWebSite_16x.png".into(), true),
            children: doc.children(None).next().is_some(),
            open: self.root_expanded,
        });
        if self.root_expanded {
            self.push_children(doc, None, 1, &mut rows);
        }
        rows
    }

    fn push_children(&self, doc: &Document, parent: Option<&str>, depth: usize, rows: &mut Vec<TreeRow>) {
        for profile in doc.children(parent) {
            let open = self.expanded.contains(&profile.id);
            let children = doc.children(Some(&profile.id)).next().is_some();
            rows.push(TreeRow {
                selection: Selection::Profile(profile.id.clone()),
                depth,
                text: profile.name.clone(),
                icon: config::icon_path(profile.effective_str("icon"), profile.kind == Kind::Folder),
                children,
                open,
            });
            if open {
                self.push_children(doc, Some(&profile.id), depth + 1, rows);
            }
        }
    }

    /// Finds a tree item by its text, as the parity driver's findItem does.
    pub fn find(&self, text: &str) -> Option<Selection> {
        if text == self.root_text() {
            return Some(Selection::Root);
        }
        let doc = self.document.as_ref()?;
        doc.profiles.iter().find(|p| p.name == text).map(|p| Selection::Profile(p.id.clone()))
    }

    /// Expands every ancestor so `selection` is visible.
    pub fn reveal(&mut self, selection: &Selection) {
        let Selection::Profile(id) = selection else { return };
        self.root_expanded = true;
        let mut parent = self.document.as_ref().and_then(|d| d.get(id)).and_then(|p| p.parent.clone());
        while let Some(id) = parent {
            self.expanded.insert(id.clone());
            parent = self.document.as_ref().and_then(|d| d.get(&id)).and_then(|p| p.parent.clone());
        }
    }

    pub fn set_expanded(&mut self, selection: &Selection, open: bool) {
        match selection {
            Selection::Root => self.root_expanded = open,
            Selection::Profile(id) => {
                if open {
                    self.expanded.insert(id.clone());
                } else {
                    self.expanded.remove(id);
                }
            }
        }
    }

    pub fn select(&mut self, selection: Selection) {
        if self.selection != selection {
            self.selection = selection;
            // ProfileEditor::load → rows(): the current row returns to Name, and
            // setCurrentKey expands its category.
            self.config_key = "name";
            if let Some(field) = config::field(self.config_key, self.selection == Selection::Root) {
                self.group_expanded.insert(field.category, true);
            }
        }
    }

    /// The window point Qt pops a tree item's menu at in the parity driver:
    /// QTreeView::visualItemRect(item).center() (the item's rect starts after its
    /// indentation and spans the 226 px column; QRect::center() is integer).
    pub fn tree_item_center(&self, selection: &Selection) -> Option<(f32, f32)> {
        let (index, row) = self.rows().into_iter().enumerate().find(|(_, row)| &row.selection == selection)?;
        let indent = m::TREE_INDENT * (row.depth + 1) as f32;
        let x = 1. + indent + ((m::LEFT_COLUMN - indent - 1.) / 2.).floor();
        let y = m::TITLE_ROW + 1. + m::DOCK_TITLE + TOOLBAR_H + index as f32 * m::TREE_ROW + ((m::TREE_ROW - 1.) / 2.).floor();
        Some((x, y))
    }

    /// MainWindow::treeMenu for the selected item, popped up at (x, y).
    pub fn open_tree_menu(&mut self, x: f32, y: f32, cx: &mut App) {
        let Some(doc) = &self.document else { return };
        let id = match &self.selection {
            Selection::Root => None,
            Selection::Profile(id) => Some(id.as_str()),
        };
        let active = id.is_some_and(|id| self.sessions.iter().any(|s| crate::menu::in_scope(doc, id, &s.profile)));
        let items = crate::menu::tree_menu(&crate::menu::TreeTarget { doc, id, rdp: self.rdp, active });
        let Some(fonts) = qtext::fonts(cx) else { return };
        self.menu = Some(crate::menu::Menu::new(x, y, items, fonts));
        self.menu_session = None;
    }

    /// The session tabs' (x, width) in the session panel's title strip.
    fn session_tab_spans(&self, cx: &mut App) -> Vec<(f32, f32)> {
        let mut x = 0.;
        self.panel_tabs()
            .into_iter()
            .map(|index| {
                let tab = &self.sessions[index];
                // CDockWidgetTab[session]: QSS padding 0 2 0 8, the layout's 8 px left margin, the
                // 16 px icon, 6 px, the caption (its advance), 4 px, the close button (16 px with
                // 1 px margins, a 10 px icon), then 5 px.
                let advance = qtext::fonts(cx).map(|f| f.width(&tab.caption, Weight::Regular, font::SIZE)).unwrap_or(0.).round();
                let w = 8. + 8. + 16. + 6. + advance + 4. + 1. + 16. + 1. + 5. + 2.;
                let span = (x, w);
                x += w;
                span
            })
            .collect()
    }

    /// The window point Qt pops a session tab's menu at in the parity driver: the tab's
    /// QRect::center() (integer).
    pub fn session_tab_center(&self, index: usize, cx: &mut App) -> Option<(f32, f32)> {
        let position = self.panel_tabs().iter().position(|&i| i == index)?;
        let (x, w) = *self.session_tab_spans(cx).get(position)?;
        let left = m::LEFT_COLUMN + m::SPLITTER + 1. + x;
        let top = m::TITLE_ROW + 1.;
        Some(((left + (left + w - 1.)) / 2.).floor()).map(|cx_| (cx_, ((top + (top + m::DOCK_TITLE - 1.)) / 2.).floor()))
    }

    /// MainWindow::eventFilter for a session tab: the tab becomes current, then its menu
    /// (MainWindow::sessionMenu) pops up at (x, y).
    pub fn open_session_menu(&mut self, index: usize, x: f32, y: f32, cx: &mut App) {
        let Some(tab) = self.sessions.get(index) else { return };
        self.active_session = Some(index);
        let target = crate::menu::SessionTarget {
            protocol: tab.protocol.clone(),
            saved: !tab.profile.is_empty(),
            active: tab.active(cx),
            clipboard_sharing: self.clipboards.enabled(tab.id),
            clipboard_available: tab.clipboard_available(cx),
            smart_size: tab.smart_size,
            // SessionPane::pointerCaptureAvailable: a connected RDP desktop.
            capture_available: tab.protocol == "rdp" && tab.connected && tab.active(cx),
            siblings: self.panel_tabs().len(),
        };
        let items = crate::menu::session_menu(&target);
        let Some(fonts) = qtext::fonts(cx) else { return };
        self.menu = Some(crate::menu::Menu::new(x, y, items, fonts));
        self.menu_session = Some(tab.id);
    }

    /// MainWindow::disconnectPane: the session ends and its tab stays (for Reconnect).
    fn disconnect_pane(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.sessions.iter_mut().find(|tab| tab.id == id) else { return };
        let (profile, active, description) = (tab.profile.clone(), tab.active(cx), tab.description.clone());
        tab.connected = false;
        if active {
            self.notices.push(crate::notifications::Notice::information(format!("Disconnecting {description}")));
        }
        self.close_vnc_prompt(&profile, cx);
        self.close_certificate_review(&profile, cx);
        self.close_rdp_prompt(&profile, cx);
        self.with_clipboard(cx, |clipboards, host| clipboards.reset(host, id));
        if let Some(tab) = self.sessions.iter().find(|tab| tab.id == id) {
            tab.close(cx);
        }
        cx.notify();
    }

    /// The session panel's tabs (indices into `sessions`): a fullscreen session's dock
    /// has left it.
    pub fn panel_tabs(&self) -> Vec<usize> {
        (0..self.sessions.len()).filter(|&i| !self.is_fullscreen(self.sessions[i].id)).collect()
    }

    pub fn is_fullscreen(&self, id: u64) -> bool {
        self.fullscreen.iter().any(|entry| entry.id == id)
    }

    /// A fullscreen session's window and view.
    pub fn fullscreen_window(&self, id: u64) -> Option<(AnyWindowHandle, Entity<crate::fullscreen::Fullscreen>)> {
        self.fullscreen.iter().find(|entry| entry.id == id).map(|entry| (entry.handle, entry.view.clone()))
    }

    pub fn fullscreen_ids(&self) -> Vec<u64> {
        self.fullscreen.iter().map(|entry| entry.id).collect()
    }

    pub fn session_focus_handle(&self, id: u64, cx: &App) -> Option<FocusHandle> {
        self.sessions.iter().find(|tab| tab.id == id).map(|tab| tab.focus_handle(cx))
    }

    /// MainWindow::fullscreenPane: the session moves to its own fullscreen window (again:
    /// back to its tab); the panel shows the next tab (the previous when it was last).
    pub fn fullscreen_pane(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.is_fullscreen(id) {
            self.exit_fullscreen(id, cx);
            return;
        }
        let Some(index) = self.sessions.iter().position(|tab| tab.id == id) else { return };
        let title = self.sessions[index].caption.clone();
        let (bounds, parity, shown) = (self.window_bounds, self.parity, self.shown);
        // The new window draws at once and reads the shell: open it once this update ends.
        let shell = cx.weak_entity();
        cx.defer(move |cx| {
            let Some((handle, view)) = crate::fullscreen::open(shell.clone(), id, &title, bounds, parity, shown, cx) else { return };
            let adopted = shell.update(cx, |this, cx| this.adopt_fullscreen(id, handle, view, cx)).unwrap_or(false);
            if !adopted {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    /// The fullscreen window is open: the tab leaves its panel, which shows the next tab
    /// (the previous when it was last).
    fn adopt_fullscreen(&mut self, id: u64, handle: AnyWindowHandle, view: Entity<crate::fullscreen::Fullscreen>, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.sessions.iter().position(|tab| tab.id == id) else { return false };
        if self.is_fullscreen(id) {
            return false;
        }
        let panel = self.panel_tabs();
        if self.active_session == Some(index) {
            let position = panel.iter().position(|&i| i == index).unwrap_or(0);
            self.active_session = panel.get(position + 1).or_else(|| position.checked_sub(1).and_then(|p| panel.get(p))).copied();
        }
        let events = cx.subscribe(&view, move |this, _, event: &crate::fullscreen::Event, cx| match event {
            crate::fullscreen::Event::Exit => this.exit_fullscreen(id, cx),
            // closeRequested → closePane.
            crate::fullscreen::Event::Close => {
                if let Some(index) = this.sessions.iter().position(|tab| tab.id == id) {
                    this.close_session(index, cx);
                }
            }
        });
        self.fullscreen.push(FullscreenEntry { id, handle, view, _events: events });
        // The session's view takes focus in its new window.
        let focus = self.sessions[index].focus_handle(cx);
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| window.focus(&focus, cx));
        });
        cx.notify();
        true
    }

    /// Closes a fullscreen session's window without returning it (it is closing).
    fn retire_fullscreen(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(position) = self.fullscreen.iter().position(|entry| entry.id == id) else { return false };
        let entry = self.fullscreen.remove(position);
        let handle = entry.handle;
        // The window may be dispatching the click that got here; remove it after.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
        true
    }

    /// MainWindow::returnFromFullscreen: the session's tab returns to its panel, becomes
    /// current and takes focus, and the main window comes forward.
    pub fn exit_fullscreen(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.retire_fullscreen(id, cx) {
            return;
        }
        let Some(index) = self.sessions.iter().position(|tab| tab.id == id) else { return };
        self.active_session = Some(index);
        let focus = self.sessions[index].focus_handle(cx);
        let parity = self.parity;
        if let Some(main) = self.window_handle {
            // Deferred: this may run inside the main window's own dispatch.
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, cx| {
                    window.focus(&focus, cx);
                    if !parity {
                        window.activate_window();
                    }
                });
            });
        }
        cx.notify();
    }

    /// MainWindow::renamePane: a window-modal "Rename tab" input; a non-empty name
    /// (trimmed) becomes the tab's title.
    fn rename_pane(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(title) = self.sessions.iter().find(|tab| tab.id == id).map(|tab| tab.caption.clone()) else { return };
        let Some(dialog) = crate::rename::open(self.window_bounds, &title, self.parity, cx) else { return };
        self.modal = true;
        self.rename_events = Some(cx.subscribe(&dialog, move |this, _, event: &crate::rename::Finished, cx| {
            crate::rename::close(cx);
            this.rename_events = None;
            this.modal = false;
            if let Some(value) = event.0.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                if let Some(tab) = this.sessions.iter_mut().find(|tab| tab.id == id) {
                    tab.caption = value.to_string();
                }
            }
            cx.notify();
        }));
        cx.notify();
    }

    /// MainWindow::reconnectPane: disconnects, then requests the session again in the same tab.
    fn reconnect_pane(&mut self, id: u64, prompt_only: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(profile) = self.sessions.iter().find(|tab| tab.id == id).map(|tab| tab.profile.clone()) else { return Ok(()) };
        self.disconnect_pane(id, cx);
        self.request_session(&profile, None, Some(id), prompt_only, cx)
    }

    /// The session tab menu's commands. Others are not ported yet; picking them only closes the menu.
    fn trigger_session(&mut self, id: u64, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(index) = self.sessions.iter().position(|tab| tab.id == id) else { return Ok(()) };
        match name {
            "actionTabReconnect" => self.reconnect_pane(id, false, cx)?,
            "actionDifferentCredentials" => self.reconnect_pane(id, true, cx)?,
            "actionTabDisconnect" => self.disconnect_pane(id, cx),
            "actionSessionClipboard" => {
                let enabled = self.clipboards.enabled(id);
                self.set_clipboard_sharing(id, !enabled, cx);
            }
            "actionTabSmartSize" => {
                let tab = &mut self.sessions[index];
                tab.smart_size = !tab.smart_size;
                let enabled = tab.smart_size;
                if let crate::sessions::View::Desktop(view) = &tab.view {
                    view.update(cx, |view, cx| view.set_smart_size(enabled, cx));
                }
            }
            "actionTabClose" => self.close_session(index, cx),
            // Every other tab of the panel, or those after this one.
            "actionTabDisconnectOthers" | "actionTabDisconnectRight" => {
                let right_only = name == "actionTabDisconnectRight";
                let others: Vec<u64> = self.panel_tabs().into_iter().filter(|&i| i != index && (!right_only || i > index)).map(|i| self.sessions[i].id).collect();
                for other in others {
                    self.disconnect_pane(other, cx);
                }
            }
            "actionTabRename" => self.rename_pane(id, cx),
            // focusPane, then capture once the menu has closed and the window is active again.
            "actionSessionCaptureMouse" => {
                if let (crate::sessions::View::Desktop(view), Some(handle)) = (&self.sessions[index].view, self.window_handle) {
                    let view = view.clone();
                    self.active_session = Some(index);
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, cx| view.update(cx, |view, cx| view.set_pointer_captured(true, window, cx)));
                    });
                }
            }
            "actionTabFullscreen" => self.fullscreen_pane(id, cx),
            "actionTabMinimize" => {
                if let Some(handle) = self.window_handle {
                    let _ = handle.update(cx, |_, window, _| window.minimize_window());
                }
            }
            _ => {}
        }
        cx.notify();
        Ok(())
    }

    /// MainWindow::connectSelected for one connection: an open session of the
    /// profile is shown instead (and reconnected when it ended); otherwise a new
    /// session tab opens in the session panel.
    pub fn connect_profile(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        self.connect_member(id, None, cx)
    }

    fn connect_member(&mut self, id: &str, folder: Option<&str>, cx: &mut Context<Self>) -> Result<(), String> {
        self.request_session(id, folder, None, false, cx)
    }

    /// `connect_profile` for one connection of a folder connect: an empty username
    /// comes from the folder, and the folder's saved password is the fallback
    /// (MainWindow::attemptTarget, lookupFileCredentials).
    /// MainWindow::requestSession. `replace`: reopen in that session tab (reconnectPane);
    /// `prompt_only`: ask for credentials even when a saved password exists.
    fn request_session(&mut self, id: &str, folder: Option<&str>, replace: Option<u64>, prompt_only: bool, cx: &mut Context<Self>) -> Result<(), String> {
        // MainWindow::requestSession: one credential attempt at a time.
        if self.review_events.is_some() {
            return Ok(());
        }
        if let (None, Some(index)) = (replace, self.sessions.iter().position(|s| s.profile == id)) {
            // connectInPanel: an open session is shown (fullscreen when that was asked).
            let before = self.fullscreen_on_open.len();
            self.fullscreen_on_open.retain(|profile| profile != id);
            if self.fullscreen_on_open.len() != before {
                let tab_id = self.sessions[index].id;
                if !self.is_fullscreen(tab_id) {
                    self.fullscreen_pane(tab_id, cx);
                }
            } else if !self.is_fullscreen(self.sessions[index].id) {
                self.active_session = Some(index);
            }
            cx.notify();
            return Ok(());
        }
        let doc = self.document.as_ref().ok_or("No connection file is open.")?;
        if crate::menu::connectable_profiles(doc, id, self.rdp).is_empty() {
            return Err("This connection cannot be opened.".into());
        }
        let profile = doc.get(id).ok_or("No such connection.")?;
        let e = &profile.effective;
        let text = |key: &str| e.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let protocol = text("protocol");
        let port = e.get("port").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(match protocol.as_str() {
            "rdp" => 3389,
            "vnc" => 5900,
            _ => 22,
        }) as u16;
        let private_key = text("ssh_auth") == "private_key";
        let key_path = if private_key { text("ssh_key_path") } else { String::new() };
        let mut connect = crate::sessions::Connect {
            profile: id.to_string(),
            name: profile.name.clone(),
            protocol: protocol.clone(),
            host: text("host"),
            port,
            username: text("username"),
            domain: text("domain"),
            password: String::new(),
            key_path: key_path.clone(),
            rdp: crate::sessions::rdp_options(e),
            panel: self.desktop_area(),
            screen: self.screen_size,
            // The connection's Clipboard (inheriting Settings' default).
            clipboard: e.get("clipboard").and_then(|v| v.as_bool()).unwrap_or(false),
            // RdpTarget: smart_size defaults to "aspect" (on); "off" keeps the server's size.
            view: cmremote_remote_view::ViewOptions {
                smart_size: e.get("smart_size").and_then(|v| v.as_str()).unwrap_or("aspect") != "off",
                view_only: e.get("view_only").and_then(|v| v.as_bool()).unwrap_or(false),
            },
            replace,
            prompt_only,
        };
        if let Some(source) = folder.and_then(|f| doc.get(f)) {
            if connect.username.is_empty() {
                connect.username = source.effective_str("username").to_string();
                if protocol == "rdp" && connect.domain.is_empty() {
                    connect.domain = source.effective_str("domain").to_string();
                }
            }
        }
        // RdpTarget::endpoint: host:port, IPv6 hosts in brackets.
        let endpoint = format!("{}:{port}", if connect.host.contains(':') { format!("[{}]", connect.host) } else { connect.host.clone() });
        let request = match protocol.as_str() {
            "rdp" => crate::credentials::Request::Rdp {
                endpoint,
                username: connect.username.clone(),
                domain: connect.domain.clone(),
                clipboard_option: true,
            },
            "ssh" => crate::credentials::Request::Ssh { endpoint, username: connect.username.clone(), private_key, key_path },
            // VNC connects first and asks only if the server wants a password
            // (MainWindow::promptCredentials → vncPromptAuthentication).
            _ => crate::credentials::Request::Vnc { username: false, initial_username: String::new(), saved_password: false },
        };
        let attempt = Attempt { connect, request, folder: folder.map(str::to_string) };
        // beginFileCredentials: SSH key sign-in never uses a saved password.
        if private_key {
            self.prompt(attempt.connect, attempt.request, cx);
            return Ok(());
        }
        // promptFileUnlock: a locked file asks for its password first; Cancel ends the attempt.
        if !prompt_only && self.document.as_ref().is_some_and(|doc| !doc.unlocked) {
            self.prompt_file_unlock(
                Some(Box::new(move |this: &mut Shell, cx: &mut Context<Shell>| {
                    if let Err(error) = this.continue_attempt(attempt, prompt_only, cx) {
                        this.notices.push(crate::notifications::Notice::error(error));
                    }
                })),
                cx,
            );
            return Ok(());
        }
        self.continue_attempt(attempt, prompt_only, cx)
    }

    /// beginFileCredentials once the file is unlocked: review a native file's passwords, then
    /// look the saved password up.
    fn continue_attempt(&mut self, attempt: Attempt, prompt_only: bool, cx: &mut Context<Self>) -> Result<(), String> {
        // A native file's saved passwords are used only after the user reviews them.
        let reviewable = match &self.document {
            Some(doc) if !prompt_only && doc.unlocked && doc.vault.review_required() => doc.vault.reviewable(),
            _ => Vec::new(),
        };
        if !reviewable.is_empty() {
            self.review_passwords(attempt, reviewable, cx);
            return Ok(());
        }
        self.lookup_credentials(attempt, cx)
    }

    /// MainWindow::reviewFilePasswords: a native file's saved passwords are reused only
    /// after the user allows these connections to. Yes binds them (in memory until the
    /// file is saved) and continues this attempt; Cancel ends it.
    fn review_passwords(&mut self, attempt: Attempt, reviewed: Vec<(String, cmremote_connections::Account)>, cx: &mut Context<Self>) {
        let Some(doc) = &self.document else { return };
        // accountLabel(): "name — SSH — host:port — user" ("domain\\user" for RDP), VNC without a user.
        let accounts: Vec<String> = reviewed
            .iter()
            .map(|(id, account)| {
                let name = doc.get(id).map(|p| p.name.clone()).unwrap_or_default();
                let host = if account.host.contains(':') { format!("[{}]", account.host) } else { account.host.clone() };
                let endpoint = format!("{host}:{}", account.port);
                match account.protocol.as_str() {
                    "vnc" => format!("{name} — VNC — {endpoint}"),
                    protocol => {
                        let user = if account.domain.is_empty() { account.username.clone() } else { format!("{}\\{}", account.domain, account.username) };
                        format!("{name} — {} — {endpoint} — {user}", if protocol == "ssh" { "SSH" } else { "RDP" })
                    }
                }
            })
            .collect();
        let text = format!(
            "This native file has no authenticated password-to-account bindings. Its displayed endpoints, accounts and password sources are not authenticated by the password ciphertext. Removing all private extensions is indistinguishable from a legitimate native file.\n\n\
             Allow password reuse only by these committed connections? Changing an account, endpoint or password source removes authorization. Original mRemoteNG resaves may remove the private bindings and require another review.\n\n{}\n\n\
             Review changes only the in-memory candidate. Save connection file explicitly to persist the bindings. Cancel leaves passwords unavailable for reuse and does not change the XML.",
            accounts.join("\n")
        );
        use crate::message_box::{Button, Icon, MessageBox};
        let build = |cx: &mut Context<MessageBox>| {
            MessageBox::new(Icon::Warning, "Review imported passwords", &text, &[Button::Yes, Button::Cancel], Button::Cancel, cx)
        };
        let Some(dialog) = crate::message_box::open(self.window_bounds, build, self.parity, cx) else { return };
        let mut attempt = Some(attempt);
        self.review_events = Some(cx.subscribe(&dialog, move |this, _, event: &crate::message_box::Finished, cx| {
            crate::message_box::close(cx);
            this.review_events = None;
            let Some(attempt) = attempt.take() else { return };
            if event.0 == Button::Yes {
                let reviewed_ok = this.document.as_mut().is_some_and(|doc| doc.vault.review(&reviewed));
                if !reviewed_ok {
                    this.notices.push(crate::notifications::Notice::error(
                        "The owning file changed or was locked. Unlock and review its current accounts again.".into(),
                    ));
                } else if let Err(error) = this.lookup_credentials(attempt, cx) {
                    this.notices.push(crate::notifications::Notice::error(error));
                }
            }
            this.resume_folder_connect(cx);
            cx.notify();
        }));
    }

    /// The session panel's desktop area for a new session (SessionPane: the panel below the
    /// dock title bar and the 16 px status label, inside the 1 px border).
    fn desktop_area(&self) -> (u32, u32) {
        let layout = Layout::new(self.viewport.0, self.viewport.1, self.notifications_open);
        let x = m::LEFT_COLUMN + m::SPLITTER;
        let width = layout.width - x - 2.;
        let height = layout.main_h - 2. - (m::DOCK_TITLE + 2.) - 16.;
        (width.max(0.) as u32, height.max(0.) as u32)
    }

    /// MainWindow::lookupFileCredentials: a reviewed saved password (the connection's
    /// own, else its folder's in a folder connect) connects without asking.
    fn lookup_credentials(&mut self, attempt: Attempt, cx: &mut Context<Self>) -> Result<(), String> {
        let Attempt { mut connect, request, folder } = attempt;
        let saved = self.document.as_ref().filter(|_| !connect.prompt_only).and_then(|doc| {
            let account = cmremote_connections::Account::new(&connect.protocol, &connect.host, connect.port, &connect.username, &connect.domain)
                .normalize()?;
            doc.password(&connect.profile, &account).or_else(|| doc.folder_password(folder.as_deref()?))
        });
        match (saved, connect.protocol.as_str()) {
            (Some(password), "vnc") => {
                // vncPasswordAuthentication: sent only if the server requires a password.
                let usable = !password.is_empty() && password.len() <= 4096 && !password.contains(&0);
                if usable {
                    connect.password = String::from_utf8_lossy(&password).into_owned();
                } else {
                    self.notices.push(crate::notifications::Notice::error(
                        "The saved VNC password is empty, longer than 4096 bytes or contains NUL; you will be asked if the server requires a password.".into(),
                    ));
                }
                self.open_session(connect, cx)
            }
            (None, "vnc") => self.open_session(connect, cx),
            (Some(password), _) => {
                connect.password = String::from_utf8_lossy(&password).into_owned();
                self.open_session(connect, cx)
            }
            (None, _) => {
                self.prompt(connect, request, cx);
                Ok(())
            }
        }
    }

    /// Shows the credentials prompt for `connect`; the session opens when it is accepted.
    fn prompt(&mut self, connect: crate::sessions::Connect, request: crate::credentials::Request, cx: &mut Context<Self>) {
        let Some(dialog) = crate::credentials::open(self.window_bounds, request, self.parity, cx) else { return };
        self.pending = Some(connect);
        self.modal = true;
        self.credential_events = Some(cx.subscribe(&dialog, |this, _, event, cx| {
            use crate::credentials::{Answer, Event};
            let pending = this.pending.take();
            this.close_credentials(cx);
            this.resume_folder_connect(cx);
            let (Event::Accepted(answer), Some(mut connect)) = (event, pending) else { return };
            match answer {
                Answer::Rdp { username, domain, password, clipboard } => {
                    connect.username = username.clone();
                    connect.domain = domain.clone();
                    connect.password = password.clone();
                    // credentials->clipboard || target.options.clipboard.
                    connect.clipboard |= *clipboard;
                }
                Answer::Vnc { .. } | Answer::FilePassword { .. } => return,
                Answer::Ssh { username, key_path, secret, private_key } => {
                    if username.is_empty() {
                        this.notices.push(crate::notifications::Notice::error("SSH requires a username.".into()));
                        return;
                    }
                    connect.username = username.clone();
                    connect.key_path = if *private_key { key_path.clone() } else { String::new() };
                    connect.password = secret.clone();
                }
            }
            if let Err(error) = this.open_session(connect, cx) {
                this.notices.push(crate::notifications::Notice::error(error));
            }
        }));
        cx.notify();
    }

    /// MainWindow::continueFolderConnect: one credential attempt at a time; each finish or
    /// cancel resumes here. Members with an open session are skipped.
    fn continue_folder_connect(&mut self, cx: &mut Context<Self>) {
        while self.pending.is_none() && self.review_events.is_none() && self.file_unlock.is_none() {
            let Some(id) = self.folder_connect.pop_front() else { return };
            if self.sessions.iter().any(|s| s.profile == id) {
                continue;
            }
            let folder = self.folder_connect_folder.clone();
            if let Err(error) = self.connect_member(&id, folder.as_deref(), cx) {
                self.notices.push(crate::notifications::Notice::error(error));
            }
        }
    }

    /// Drops the rest of a folder connect (the parity driver's reset).
    pub fn cancel_folder_connect(&mut self) {
        self.folder_connect.clear();
    }

    /// Resumes a folder connect after the prompt's handler returns (QTimer::singleShot(0)).
    fn resume_folder_connect(&self, cx: &mut Context<Self>) {
        if self.folder_connect.is_empty() {
            return;
        }
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| this.continue_folder_connect(cx));
        });
    }

    /// MainWindow::promptFileUnlock: asks for the file password (three attempts); `next` runs
    /// once the file is unlocked. An open prompt collects further continuations.
    pub fn prompt_file_unlock(&mut self, next: Option<Continuation>, cx: &mut Context<Self>) {
        let Some(doc) = &self.document else { return };
        if doc.unlocked {
            if let Some(next) = next {
                next(self, cx);
            }
            return;
        }
        match &mut self.file_unlock {
            Some(request) => request.continuations.extend(next),
            None => {
                self.file_unlock = Some(FileUnlock { submissions: 0, error: String::new(), continuations: next.into_iter().collect(), events: None });
                self.show_file_unlock(cx);
            }
        }
    }

    /// processFileUnlocks: the prompt for the next attempt.
    fn show_file_unlock(&mut self, cx: &mut Context<Self>) {
        let (Some(doc), Some(request)) = (&self.document, &self.file_unlock) else { return };
        let path = doc.path.display().to_string();
        let prompt = crate::credentials::Request::FilePassword {
            title: format!("Unlock connection file — {}", doc.file_name()),
            hint: format!(
                "{path}\n\nEnter this file's exact master password (single-byte/Latin-1 characters). Cancel leaves this file locked and unchanged. \
                 Opened metadata and sessions remain visible.\nAttempt {} of 3.",
                request.submissions + 1
            ),
            error: request.error.clone(),
        };
        let Some(dialog) = crate::credentials::open(self.window_bounds, prompt, self.parity, cx) else {
            self.finish_file_unlock(false, cx);
            return;
        };
        self.modal = true;
        let events = cx.subscribe(&dialog, move |this, _, event, cx| {
            use crate::credentials::{Answer, Event};
            crate::credentials::close(cx);
            this.modal = false;
            let Event::Accepted(Answer::FilePassword { master }) = event else {
                this.finish_file_unlock(false, cx);
                return;
            };
            let result = this.document.as_mut().map(|doc| doc.unlock(master)).unwrap_or_else(|| Err("No connection file is open.".into()));
            let Some(request) = this.file_unlock.as_mut() else { return };
            request.submissions += 1;
            match result {
                Ok(()) => {
                    let path = this.document.as_ref().map(|doc| doc.path.display().to_string()).unwrap_or_default();
                    this.notices.push(crate::notifications::Notice::information(format!(
                        "Unlocked {path}; it stays unlocked until you lock or close it."
                    )));
                    this.finish_file_unlock(true, cx);
                }
                Err(error) if request.submissions >= 3 => {
                    // MainWindow::fail (its warning QMessageBox is not ported yet).
                    this.notices.push(crate::notifications::Notice::error(error));
                    this.finish_file_unlock(false, cx);
                }
                Err(error) => {
                    request.error = error;
                    this.show_file_unlock(cx);
                }
            }
            cx.notify();
        });
        if let Some(request) = self.file_unlock.as_mut() {
            request.events = Some(events);
        }
    }

    /// finishFileUnlock: runs the continuations once unlocked; otherwise drops them (the
    /// waiting connection attempt ends) and a folder connect goes on.
    fn finish_file_unlock(&mut self, unlocked: bool, cx: &mut Context<Self>) {
        let Some(request) = self.file_unlock.take() else { return };
        if unlocked {
            for next in request.continuations {
                next(self, cx);
            }
        }
        self.resume_folder_connect(cx);
        cx.notify();
    }

    /// The file password prompt closed without an answer.
    pub fn cancel_file_unlock(&mut self, cx: &mut Context<Self>) {
        if self.file_unlock.is_some() {
            crate::credentials::close(cx);
            self.modal = false;
            self.finish_file_unlock(false, cx);
        }
    }

    /// DocumentService::lock (Lock passwords).
    fn lock_file(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.document.as_mut() else { return };
        doc.lock();
        let path = doc.path.display().to_string();
        self.notices.push(crate::notifications::Notice::information(format!("Locked {path}; saved passwords need the file password again.")));
        cx.notify();
    }

    pub fn close_credentials(&mut self, cx: &mut Context<Self>) {
        crate::credentials::close(cx);
        self.pending = None;
        self.modal = false;
        self.credential_events = None;
        cx.notify();
    }

    fn open_session(&mut self, connect: crate::sessions::Connect, cx: &mut Context<Self>) -> Result<(), String> {
        use crate::sessions::{StateChange, View};
        // ConnectionIcons::profile for the session dock's icon.
        let icon = self.document.as_ref().and_then(|doc| doc.get(&connect.profile)).map(|p| p.effective_str("icon").to_string()).unwrap_or_default();
        // A fullscreen session returns to its tab before it is replaced there.
        if let Some(id) = connect.replace {
            self.exit_fullscreen(id, cx);
        }
        let replace = connect.replace.and_then(|id| self.sessions.iter().position(|tab| tab.id == id));
        let rdp_resolution = connect.rdp.resolution.clone();
        // Re-read so certificates trusted in another window apply; a read error keeps the last good list.
        let trust = if connect.protocol == "vnc" {
            let _ = self.vnc_trust.load();
            cmremote_remote_protocols::VncTrust {
                authorities: self.vnc_trust.authority_certificates(),
                pinned: self.vnc_trust.pinned(&connect.host, connect.port).map(|c| c.der),
            }
        } else {
            Default::default()
        };
        let mut tab = crate::sessions::SessionTab::open(connect, crate::config::icon_path(&icon, false), &self.data, trust, cx)?;
        match replace {
            Some(index) => {
                // startVnc takes SmartSize from the profile again.
                tab.id = self.sessions[index].id;
            }
            None => {
                tab.id = self.next_session_id;
                self.next_session_id += 1;
            }
        }
        // MainWindow::attachSession's notification.
        self.notices.push(crate::notifications::Notice::information(format!("Opening {}", tab.description)));
        let profile = tab.profile.clone();
        // Connect in full screen, or an RDP connection whose mRemoteNG resolution is Fullscreen.
        let requested = self.fullscreen_on_open.iter().any(|p| *p == profile);
        self.fullscreen_on_open.retain(|p| *p != profile);
        let fullscreen = requested || (tab.protocol == "rdp" && rdp_resolution == "fullscreen");
        let subscription = match &tab.view {
            View::Desktop(view) => cx.subscribe(view, move |this, view, event, cx| this.desktop_event(&profile, view, event, cx)),
            View::Terminal(view) => cx.subscribe(view, move |this, _, change: &StateChange, cx| this.session_state(&profile, change.name, &change.detail, cx)),
        };
        tab.subscriptions.push(subscription);
        match replace {
            Some(index) => {
                self.sessions[index] = tab;
                self.active_session = Some(index);
            }
            None => {
                self.sessions.push(tab);
                self.active_session = Some(self.sessions.len() - 1);
            }
        }
        if fullscreen {
            let id = self.sessions[self.active_session.unwrap_or(0)].id;
            self.fullscreen_pane(id, cx);
        }
        cx.notify();
        Ok(())
    }

    /// MainWindow's SessionPane::state handler: a notification per state, Error when
    /// failed, Warning when disconnected, with the status text unless connected.
    fn session_state(&mut self, profile: &str, name: &str, detail: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.sessions.iter().find(|tab| tab.profile == profile) else { return };
        let id = tab.id;
        let detail = detail.trim();
        let text = if detail.is_empty() || name == "connected" {
            format!("{}: {name}", tab.description)
        } else {
            format!("{}: {name} — {detail}", tab.description)
        };
        use crate::notifications::Notice;
        self.notices.push(match name {
            "failed" => Notice::error(text),
            "disconnected" => Notice::warning(text),
            _ => Notice::information(text),
        });
        if name == "failed" || name == "disconnected" {
            self.exit_fullscreen(id, cx);
        }
        cx.notify();
    }

    fn desktop_event(
        &mut self,
        profile: &str,
        view: Entity<cmremote_remote_view::RemoteDesktopView>,
        event: &cmremote_remote_view::RemoteDesktopEvent,
        cx: &mut Context<Self>,
    ) {
        use cmremote_remote_protocols::{SessionEvent, SessionState};
        use cmremote_remote_view::RemoteDesktopEvent;
        match event {
            RemoteDesktopEvent::StateChanged(state) => {
                match state {
                    SessionState::CredentialsRequired(request) => self.open_vnc_prompt(profile, view, request.clone(), cx),
                    SessionState::CertificateReview => self.open_certificate_review(profile, view, cx),
                    // SessionPane::closeVncPassword on every other phase.
                    _ => {
                        self.close_vnc_prompt(profile, cx);
                        self.close_certificate_review(profile, cx);
                        if matches!(state, SessionState::Failed(_) | SessionState::Disconnected(_)) {
                            self.close_rdp_prompt(profile, cx);
                        }
                    }
                }
                self.session_clipboard_state(profile, state, cx);
                self.session_state(profile, crate::sessions::state_name(state), state.detail(), cx);
            }
            // SessionPane's clipboardAvailable handler.
            RemoteDesktopEvent::Session(SessionEvent::Clipboard(delivery)) => {
                let Some(tab) = self.sessions.iter().find(|tab| tab.profile == profile) else { return };
                let id = tab.id;
                let Some(session) = tab.desktop_session(cx) else { return };
                // VncWorker::takeClipboard stamps with the control current now.
                let stamp = delivery.stamp.or_else(|| {
                    let control = session.current_clipboard_control();
                    control.enabled.then_some(control.stamp)
                });
                if let (true, Some(stamp)) = (tab.connected && self.clipboards.enabled(id), stamp) {
                    let text = delivery.text.clone();
                    self.with_clipboard(cx, |clipboards, host| clipboards.receive(host, id, &text, stamp));
                }
            }
            // SessionPane::notice → MainWindow::notification(…, Warning).
            RemoteDesktopEvent::Session(SessionEvent::Notice(text)) => {
                self.notices.push(crate::notifications::Notice::warning(text.clone()));
                cx.notify();
            }
            // SessionPane's capture hint shows while the mouse is captured.
            RemoteDesktopEvent::CaptureChanged(_) => cx.notify(),
            // IdleTimeout::expired: SessionPane emits "disconnected" (the notification reads the
            // status it had) and shuts the session down; the tab stays for Reconnect.
            RemoteDesktopEvent::IdleExpired { detail, .. } => {
                let detail = detail.clone();
                let Some(tab) = self.sessions.iter_mut().find(|tab| tab.profile == profile) else { return };
                tab.connected = false;
                let id = tab.id;
                self.with_clipboard(cx, |clipboards, host| clipboards.reset(host, id));
                self.session_state(profile, "disconnected", &detail, cx);
            }
            RemoteDesktopEvent::Session(SessionEvent::RdpCredentials(request)) => self.open_rdp_prompt(profile, view, request.clone(), cx),
            RemoteDesktopEvent::Session(_) => {}
        }
    }

    /// SessionPane's clipboard handling of a state change: sharing starts with the
    /// connection's Clipboard consent once connected and stops when the session ends.
    fn session_clipboard_state(&mut self, profile: &str, state: &cmremote_remote_protocols::SessionState, cx: &mut Context<Self>) {
        use cmremote_remote_protocols::SessionState;
        let Some(tab) = self.sessions.iter_mut().find(|tab| tab.profile == profile) else { return };
        let id = tab.id;
        match state {
            SessionState::Connected => {
                tab.connected = true;
                let consent = tab.clipboard_consent;
                self.refresh_clipboard_focus(None, cx);
                self.set_clipboard_sharing(id, consent, cx);
            }
            SessionState::Disconnected(_) | SessionState::Failed(_) => {
                tab.connected = false;
                self.with_clipboard(cx, |clipboards, host| clipboards.reset(host, id));
            }
            _ => {}
        }
    }

    /// SessionPane::setClipboardSharingEnabled.
    pub fn set_clipboard_sharing(&mut self, id: u64, enabled: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.sessions.iter().find(|tab| tab.id == id) else { return };
        if enabled && !tab.clipboard_available(cx) {
            return;
        }
        self.with_clipboard(cx, |clipboards, host| clipboards.set_enabled(host, id, enabled));
    }

    /// Runs a clipboard operation against the host clipboard and sends its signals to
    /// the sessions' workers.
    fn with_clipboard<R>(
        &mut self,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&mut crate::clipboard::Clipboards, &mut dyn crate::clipboard::Host) -> R,
    ) -> R {
        let result = {
            let mut host = HostAccess { clipboard: &mut self.host_clipboard, cx };
            operation(&mut self.clipboards, &mut host)
        };
        for action in self.clipboards.take_actions() {
            use crate::clipboard::Action;
            let id = match &action { Action::Configure(id, _) | Action::LocalText(id, ..) => *id };
            let Some(session) = self.sessions.iter().find(|tab| tab.id == id).and_then(|tab| tab.desktop_session(cx)) else { continue };
            match action {
                Action::Configure(_, control) => session.clipboard_control(control),
                Action::LocalText(_, text, stamp) => session.clipboard_text(&text, stamp),
            }
        }
        self.schedule_clipboard_poll(cx);
        result
    }

    /// SessionPane::refreshClipboardFocus for every desktop session: available, the open
    /// tab, its desktop focused and the window active. `window` None keeps the last
    /// window state (state changes arrive outside render).
    pub fn refresh_clipboard_focus(&mut self, window: Option<&Window>, cx: &mut Context<Self>) {
        if let Some(window) = window {
            self.desktop_focused = self
                .sessions
                .iter()
                .filter_map(|tab| match &tab.view {
                    crate::sessions::View::Desktop(view) => {
                        Some((tab.id, view.read(cx).focus_handle().is_focused(window) && window.is_window_active()))
                    }
                    crate::sessions::View::Terminal(_) => None,
                })
                .collect();
        }
        let wanted: Vec<(u64, bool)> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, tab)| matches!(tab.view, crate::sessions::View::Desktop(_)))
            .map(|(index, tab)| {
                // A fullscreen session is open in its own window, focused there.
                let (open, focused) = match self.fullscreen.iter().find(|entry| entry.id == tab.id) {
                    Some(entry) => (true, entry.view.read(cx).focused()),
                    None => (self.active_session == Some(index), self.desktop_focused.iter().any(|(id, focused)| *id == tab.id && *focused)),
                };
                (tab.id, tab.clipboard_available(cx) && open && (focused || self.parity_clipboard_focus))
            })
            .collect();
        if wanted == self.clipboard_focus {
            return;
        }
        let changes: Vec<(u64, bool)> = wanted.iter().filter(|w| !self.clipboard_focus.contains(w)).copied().collect();
        self.clipboard_focus = wanted;
        // Losing focus first, so the newly focused session claims the route last.
        let (lost, gained): (Vec<_>, Vec<_>) = changes.into_iter().partition(|(_, focused)| !focused);
        for (id, focused) in lost.into_iter().chain(gained) {
            self.with_clipboard(cx, |clipboards, host| clipboards.set_focused(host, id, focused));
        }
    }

    /// QClipboard::dataChanged: while a session owns the route, the host clipboard is
    /// checked twice a second and a change is offered to that session.
    fn schedule_clipboard_poll(&mut self, cx: &mut Context<Self>) {
        if self.clipboards.owner().is_none() {
            self.clipboard_poll = None;
            return;
        }
        if self.clipboard_poll.is_some() {
            return;
        }
        self.clipboard_poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let keep = this.update(cx, |this, cx| {
                if this.clipboards.owner().is_none() {
                    this.clipboard_poll = None;
                    return false;
                }
                let text = {
                    let mut host = HostAccess { clipboard: &mut this.host_clipboard, cx };
                    crate::clipboard::Host::read(&mut host)
                };
                if this.clipboards.stale(&text) {
                    this.with_clipboard(cx, |clipboards, host| clipboards.changed(host));
                }
                true
            });
            if !matches!(keep, Ok(true)) {
                break;
            }
        }));
    }

    pub fn clipboard_sharing(&self, id: u64) -> bool {
        self.clipboards.enabled(id)
    }

    pub fn clipboard_owner(&self) -> Option<u64> {
        self.clipboards.owner()
    }

    /// The parity driver's clipboard: set its text (a host copy) or read it.
    pub fn parity_clipboard(&mut self, text: Option<String>, cx: &mut Context<Self>) -> Option<String> {
        let HostClipboard::Memory(memory) = &mut self.host_clipboard else { return None };
        match text {
            Some(text) => {
                memory.0 = Some(text);
                self.with_clipboard(cx, |clipboards, host| clipboards.changed(host));
                None
            }
            None => memory.0.clone(),
        }
    }

    /// SessionPane's PasswordRequired branch: the VncCredentialsDialog for this session.
    fn open_vnc_prompt(
        &mut self,
        profile: &str,
        view: Entity<cmremote_remote_view::RemoteDesktopView>,
        request: cmremote_remote_protocols::CredentialRequest,
        cx: &mut Context<Self>,
    ) {
        if self.vnc_prompts.iter().any(|prompt| prompt.profile == profile) {
            return;
        }
        let request = crate::credentials::Request::Vnc {
            username: request.username,
            initial_username: request.initial_username,
            saved_password: request.saved_password,
        };
        let Some((handle, dialog)) = crate::credentials::open_vnc(self.window_bounds, request, self.parity, cx) else { return };
        let owner = profile.to_string();
        let events = cx.subscribe(&dialog, move |this, _, event, cx| {
            use crate::credentials::{Answer, Event};
            this.close_vnc_prompt(&owner, cx);
            match event {
                Event::Accepted(Answer::Vnc { username, password }) => {
                    let result = view.read(cx).session().map(|session| session.credentials(username, password.as_deref()));
                    if let Some(Err(error)) = result {
                        view.update(cx, |view, cx| view.set_status(error.to_string(), cx));
                    }
                }
                // Cancel ends this connection attempt; the tab stays for Reconnect.
                _ => view.update(cx, |view, cx| {
                    view.disconnect();
                    cx.notify();
                }),
            }
        });
        self.vnc_prompts.push(VncPrompt { profile: profile.to_string(), handle, dialog, _events: events });
    }

    /// SessionPane's CertificateReview phase: VncCertificateDialog over the main window. Its
    /// answer goes to the worker; "Always trust" pins the certificate first
    /// (MainWindow's vncCertificateTrusted handler).
    fn open_certificate_review(&mut self, profile: &str, view: Entity<cmremote_remote_view::RemoteDesktopView>, cx: &mut Context<Self>) {
        use crate::message_box::{Button, Finished};
        use cmremote_remote_protocols::CertificateTrust;
        if self.certificate_review.as_ref().is_some_and(|(owner, _)| owner == profile) || self.vnc_prompts.iter().any(|p| p.profile == profile) {
            return;
        }
        let Some(tab) = self.sessions.iter().find(|tab| tab.profile == profile) else { return };
        let (host, port) = tab.endpoint.clone();
        let Some(review) = view.read(cx).session().and_then(|session| session.certificate_review()) else { return };
        let Some(dialog) = self.certificate_dialog(&host, port, &review, cx) else { return };
        let owner = profile.to_string();
        let der = review.certificate.der;
        let events = cx.subscribe(&dialog, move |this, _, event: &Finished, cx| {
            this.close_certificate_review(&owner, cx);
            let trust = match event.0 {
                Button::TrustAlways | Button::TrustReplace => CertificateTrust::Always,
                Button::TrustOnce => CertificateTrust::Once,
                _ => CertificateTrust::Reject,
            };
            if trust == CertificateTrust::Always {
                if let Err(error) = this.vnc_trust.pin(&host, port, &der) {
                    this.notices.push(crate::notifications::Notice::warning(format!("The VNC server certificate is trusted for this session only. {error}")));
                }
            }
            if let Some(session) = view.read(cx).session() {
                session.trust_certificate(trust);
            }
            cx.notify();
        });
        self.certificate_review = Some((profile.to_string(), events));
    }

    /// VncCertificateDialog: "Unverified VNC server certificate" (Question), or "VNC server
    /// certificate changed" (Warning) when another certificate was pinned for the server.
    pub fn certificate_dialog(
        &mut self,
        host: &str,
        port: u16,
        review: &cmremote_remote_protocols::CertificateReview,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::message_box::MessageBox>> {
        use crate::message_box::{Button, Icon, MessageBox};
        let text = crate::vnc_trust::review_text(host, port, review);
        let changed = review.previous.is_some();
        let build = |cx: &mut Context<MessageBox>| {
            if changed {
                let buttons = [Button::TrustReplace, Button::TrustOnce, Button::Cancel];
                MessageBox::new(Icon::Warning, "VNC server certificate changed", &text, &buttons, Button::Cancel, cx)
            } else {
                let buttons = [Button::TrustAlways, Button::TrustOnce, Button::Cancel];
                MessageBox::new(Icon::Question, "Unverified VNC server certificate", &text, &buttons, Button::Cancel, cx)
            }
        };
        crate::message_box::open(self.window_bounds, build, self.parity, cx)
    }

    /// SessionPane's credentialsRequired handler: the credentials prompt for the gateway or
    /// server ("RDP gateway host:port"), without the clipboard option; the answer is for this
    /// session only. Cancel answers nothing, and FreeRDP fails the connection.
    fn open_rdp_prompt(
        &mut self,
        profile: &str,
        view: Entity<cmremote_remote_view::RemoteDesktopView>,
        request: cmremote_remote_protocols::RdpCredentialRequest,
        cx: &mut Context<Self>,
    ) {
        let answer = |view: &Entity<cmremote_remote_view::RemoteDesktopView>, credentials: Option<(&str, &str, &str)>, cx: &mut App| {
            if let Some(session) = view.read(cx).session() {
                session.rdp_credentials(credentials);
            }
        };
        if !self.sessions.iter().any(|tab| tab.profile == profile) {
            answer(&view, None, cx);
            return;
        }
        let prompt = crate::credentials::Request::Rdp {
            endpoint: format!("{}{}", if request.gateway { "RDP gateway " } else { "RDP server " }, request.endpoint),
            username: request.username,
            domain: request.domain,
            clipboard_option: false,
        };
        let Some(dialog) = crate::credentials::open(self.window_bounds, prompt, self.parity, cx) else {
            answer(&view, None, cx);
            return;
        };
        self.modal = true;
        let owner = profile.to_string();
        let events = cx.subscribe(&dialog, move |this, _, event, cx| {
            use crate::credentials::{Answer, Event};
            this.close_rdp_prompt(&owner, cx);
            match event {
                Event::Accepted(Answer::Rdp { username, domain, password, .. }) => answer(&view, Some((username, domain, password)), cx),
                _ => answer(&view, None, cx),
            }
        });
        self.rdp_prompt = Some((profile.to_string(), events));
    }

    fn close_rdp_prompt(&mut self, profile: &str, cx: &mut Context<Self>) {
        if self.rdp_prompt.as_ref().is_some_and(|(owner, _)| owner == profile) {
            self.rdp_prompt = None;
            self.modal = false;
            crate::credentials::close(cx);
            cx.notify();
        }
    }

    fn close_certificate_review(&mut self, profile: &str, cx: &mut Context<Self>) {
        if self.certificate_review.as_ref().is_some_and(|(owner, _)| owner == profile) {
            self.certificate_review = None;
            crate::message_box::close(cx);
        }
    }

    fn close_vnc_prompt(&mut self, profile: &str, cx: &mut Context<Self>) {
        let (closing, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.vnc_prompts).into_iter().partition(|p| p.profile == profile);
        self.vnc_prompts = kept;
        for prompt in closing {
            crate::credentials::close_window(prompt.handle, cx);
        }
    }

    /// The open VNC prompt, for the parity driver.
    pub fn vnc_prompt(&self) -> Option<(AnyWindowHandle, Entity<crate::credentials::CredentialsDialog>)> {
        self.vnc_prompts.first().map(|prompt| (prompt.handle, prompt.dialog.clone()))
    }

    /// SessionPane::disconnect and close: the tab goes away.
    /// Runs the popup's item at `index` and closes the popup (QMenu triggers, then hides).
    pub fn pick_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else { return };
        cx.notify();
        let Some(crate::menu::Item::Action { name, enabled: true, submenu: false, .. }) = menu.items.get(index) else { return };
        let result = match self.menu_session.take() {
            Some(id) => self.trigger_session(id, name, cx),
            None => self.trigger(name, cx),
        };
        if let Err(error) = result {
            self.notices.push(crate::notifications::Notice::error(error));
        }
    }

    /// The tree menu's commands. Others are not ported yet; picking them only closes the menu.
    pub fn trigger(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        // The connection file's commands (MainWindowTree: the file item's menu).
        match name {
            "actionUnlockPasswords" => {
                self.prompt_file_unlock(None, cx);
                return Ok(());
            }
            "actionLockPasswords" => {
                self.lock_file(cx);
                return Ok(());
            }
            _ => {}
        }
        let Selection::Profile(id) = self.selection.clone() else { return Ok(()) };
        match name {
            // connectCommitted: a folder connects every connection beneath it.
            "actionTreeConnect" => {
                let members = match &self.document {
                    Some(doc) => crate::menu::connectable_profiles(doc, &id, self.rdp),
                    None => Vec::new(),
                };
                if members.is_empty() {
                    return Err("This folder has no connections that can be opened.".into());
                }
                if members == [id.clone()] {
                    self.connect_profile(&id, cx)?;
                } else {
                    self.folder_connect = members.into();
                    self.folder_connect_folder = Some(id.clone());
                    self.continue_folder_connect(cx);
                }
            }
            // connectWithOption(ConnectOption::Fullscreen): opens (or shows) it fullscreen.
            "actionConnectFullscreen" => {
                self.fullscreen_on_open.push(id.clone());
                if let Err(error) = self.connect_profile(&id, cx) {
                    self.fullscreen_on_open.retain(|profile| *profile != id);
                    return Err(error);
                }
            }
            // disconnectSelected: ends every session of the item or beneath it and closes its tab.
            "actionTreeDisconnect" => {
                let Some(doc) = &self.document else { return Ok(()) };
                let scoped: Vec<usize> = (0..self.sessions.len()).rev().filter(|&i| crate::menu::in_scope(doc, &id, &self.sessions[i].profile)).collect();
                for index in scoped {
                    self.close_session(index, cx);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn close_session(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.sessions.len() {
            // MainWindow::closePane: a fullscreen session returns to its panel first.
            let id = self.sessions[index].id;
            self.retire_fullscreen(id, cx);
            let tab = self.sessions.remove(index);
            let id = tab.id;
            self.with_clipboard(cx, |clipboards, host| clipboards.remove(host, id));
            self.clipboard_focus.retain(|(member, _)| *member != id);
            self.desktop_focused.retain(|(member, _)| *member != id);
            // MainWindow::closePane.
            if tab.active(cx) {
                self.notices.push(crate::notifications::Notice::information(format!("Disconnecting {}", tab.description)));
            }
            self.close_vnc_prompt(&tab.profile.clone(), cx);
            self.close_certificate_review(&tab.profile.clone(), cx);
            self.close_rdp_prompt(&tab.profile.clone(), cx);
            tab.close(cx);
            let panel = self.panel_tabs();
            self.active_session = panel.iter().copied().find(|&i| i >= index).or_else(|| panel.last().copied());
            cx.notify();
        }
    }

    /// MainWindow::showOptions → openSettings: the Settings dialog as a sheet of `main`.
    pub fn show_options(&mut self, main: Bounds<Pixels>, cx: &mut Context<Self>) {
        let values = crate::options::Values::from(&self.preferences);
        let Some(dialog) = crate::options::open(main, values, self.parity, cx) else { return };
        self.modal = true;
        self.options_events = Some(cx.subscribe(&dialog, |this, dialog, event, cx| {
            use crate::options::Event;
            match event {
                Event::Save { values, close } => {
                    let result = this.preferences.save(&this.data, values);
                    if let Ok(saved) = &result {
                        this.apply_preferences(saved.clone(), cx);
                    }
                    let ok = result.is_ok();
                    dialog.update(cx, |dialog, cx| {
                        dialog.saved(result.map(|p| crate::options::Values::from(&p)));
                        cx.notify();
                    });
                    if ok && *close {
                        this.close_options(cx);
                    }
                }
                Event::PreviewTheme(theme) => apply_theme(theme, cx),
                Event::Rejected { theme } => {
                    apply_theme(theme, cx);
                    this.close_options(cx);
                }
            }
        }));
        cx.notify();
    }

    pub fn close_options(&mut self, cx: &mut Context<Self>) {
        crate::options::close(cx);
        self.modal = false;
        self.options_events = None;
        cx.notify();
    }

    /// MainWindow::applyPreferences.
    fn apply_preferences(&mut self, preferences: crate::Preferences, cx: &mut Context<Self>) {
        self.categorized = preferences.categorized;
        self.help_visible = preferences.property_help;
        self.quick_connect = preferences.quick_connect;
        apply_theme(&preferences.theme, cx);
        cmremote_remote_view::input::set_command_as_control(preferences.command_as_control);
        // MainWindow::applyClipboardDefault.
        if preferences.clipboard != self.preferences.clipboard {
            if let Some(doc) = self.document.as_mut() {
                if let Err(error) = doc.set_clipboard_default(preferences.clipboard) {
                    self.notices.push(crate::notifications::Notice::error(error));
                }
            }
        }
        self.preferences = preferences;
        cx.notify();
    }

    fn category_expanded(&self, category: &str) -> bool {
        self.group_expanded.get(category).copied().unwrap_or(true)
    }

    fn subject(&self) -> Option<Subject<'_>> {
        let doc = self.document.as_ref()?;
        Some(match &self.selection {
            Selection::Root => Subject::Document(doc),
            Selection::Profile(id) => Subject::Profile(doc, doc.get(id)?),
        })
    }
}

// ---- Rendering ---------------------------------------------------------------

pub(crate) struct Ctx<'a> {
    pub p: &'a Palette,
    pub dark: bool,
    pub scale: f32,
}

impl Ctx<'_> {
    fn icon(&self, path: &str, themed: bool, enabled: bool, cx: &mut App) -> AnyElement {
        let mode = if enabled { icons::Mode::Normal } else { icons::Mode::Disabled(icons::Mode::rgb(self.p.window)) };
        self.icon_mode(path, themed, mode, cx)
    }

    pub(crate) fn icon_mode(&self, path: &str, themed: bool, mode: icons::Mode, cx: &mut App) -> AnyElement {
        self.icon_filtered(path, themed, mode, icons::Filter::Smooth, cx)
    }

    /// An item view's icon (QIcon::paint: nearest-neighbor scaling).
    pub(crate) fn item_icon(&self, path: &str, themed: bool, mode: icons::Mode, cx: &mut App) -> AnyElement {
        self.icon_filtered(path, themed, mode, icons::Filter::Nearest, cx)
    }

    fn icon_filtered(&self, path: &str, themed: bool, mode: icons::Mode, filter: icons::Filter, cx: &mut App) -> AnyElement {
        match icons::icon_filtered(path, themed && self.dark, mode, self.scale, filter, cx) {
            Some(image) => img(ImageSource::Render(image)).w(px(icons::ICON)).h(px(icons::ICON)).into_any_element(),
            None => div().w(px(icons::ICON)).h(px(icons::ICON)).into_any_element(),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_bounds = window.bounds();
        self.window_handle = Some(window.window_handle());
        if std::mem::take(&mut self.unlock_on_show) {
            cx.defer_in(window, |this, _, cx| this.prompt_file_unlock(None, cx));
        }
        if self.sessions.iter().any(|tab| matches!(tab.view, crate::sessions::View::Desktop(_))) {
            // Focus and activation changes re-render the window; apply them after this frame.
            cx.defer_in(window, |this, window, cx| this.refresh_clipboard_focus(Some(window), cx));
        }
        self.viewport = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
        self.screen_size = window.display(cx).map(|display| {
            let size = display.bounds().size;
            (f32::from(size.width) as u32, f32::from(size.height) as u32)
        });
        let palette = *CmTheme::get(cx);
        let dark = cx.global::<CmTheme>().dark;
        let ctx = Ctx { p: &palette, dark, scale: window.scale_factor() };
        let size = window.viewport_size();
        let layout = Layout::new(f32::from(size.width), f32::from(size.height), self.notifications_open);

        let mut root = div()
            .id("shell")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(palette.window)
            .font_family(font::FAMILY)
            .text_size(px(font::SIZE))
            .line_height(px(font::LINE_HEIGHT))
            .text_color(palette.window_text);
        root = root.child(self.title_row(&ctx, &layout, cx));
        root = root.child(self.connections_pane(&ctx, &layout, cx));
        root = root.child(self.config_pane(&ctx, &layout, cx));
        root = root.child(self.general_panel(&ctx, &layout, cx));
        if self.notifications_open {
            root = root.child(crate::notifications::pane(self, &ctx, &layout_bottom(&layout), cx));
        }
        if let Some(menu) = &self.menu {
            let mut menu = menu.clone();
            menu.clamp(layout.width, f32::from(size.height));
            let entity = cx.entity();
            let hover = {
                let entity = entity.clone();
                move |index: Option<usize>, cx: &mut App| {
                    entity.update(cx, |this, cx| {
                        if let Some(menu) = &mut this.menu {
                            if menu.hovered != index {
                                menu.hovered = index;
                                cx.notify();
                            }
                        }
                    })
                }
            };
            let pick = {
                let entity = entity.clone();
                move |index: usize, cx: &mut App| entity.update(cx, |this, cx| this.pick_menu(index, cx))
            };
            // A click outside closes the popup, as QMenu does.
            let dismiss = |this: &mut Self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.menu = None;
                cx.notify();
            };
            root = root
                .child(
                    div()
                        .id("menu-dismiss")
                        .absolute()
                        .size_full()
                        .on_mouse_down(MouseButton::Left, cx.listener(dismiss))
                        .on_mouse_down(MouseButton::Right, cx.listener(dismiss)),
                )
                .child(crate::menu::render(&menu, &ctx, hover, pick, cx));
        }
        if self.modal {
            // A window-modal sheet is open: the window takes no input.
            root = root.child(
                div()
                    .id("modal-block")
                    .absolute()
                    .size_full()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation()),
            );
        }
        root
    }
}

/// applyTheme: the light or dark palette ("system" follows the appearance), on every window.
pub fn apply_theme(theme: &str, cx: &mut App) {
    let dark = match theme {
        "dark" => true,
        "light" => false,
        _ => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
    };
    if cx.global::<CmTheme>().dark != dark {
        CmTheme::install(dark, cx);
        cx.refresh_windows();
    }
}

/// Where the Notifications strip goes: full width under the left column and General.
pub struct BottomArea {
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn layout_bottom(layout: &Layout) -> BottomArea {
    BottomArea { y: m::TITLE_ROW + layout.main_h + m::SPLITTER, width: layout.width, height: m::NOTIFICATIONS_HEIGHT }
}

/// Dock glyphs (Appearance.cpp DockGlyph): drawn at 16 px from a 10 px design, 1.2 px stroke, square caps.
#[derive(Clone, Copy)]
pub enum Glyph {
    Close,
    Pin,
}

pub fn glyph(glyph: Glyph, color: Rgba) -> Canvas<()> {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let side = f32::from(bounds.size.width.min(bounds.size.height));
        let scale = side / 10.;
        let ox = f32::from(bounds.origin.x) + (f32::from(bounds.size.width) - side) / 2.;
        let oy = f32::from(bounds.origin.y) + (f32::from(bounds.size.height) - side) / 2.;
        let p = |x: f32, y: f32| point(px(ox + x * scale), px(oy + y * scale));
        let stroke = || {
            PathBuilder::stroke(px(1.2 * scale)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.2 * scale,
                line_cap: LineCap::Square,
                line_join: LineJoin::Miter,
                ..Default::default()
            }))
        };
        let mut lines: Vec<[Point<Pixels>; 2]> = Vec::new();
        let mut rects: Vec<(f32, f32, f32, f32)> = Vec::new();
        match glyph {
            Glyph::Close => {
                lines.push([p(1.5, 1.5), p(8.5, 8.5)]);
                lines.push([p(8.5, 1.5), p(1.5, 8.5)]);
            }
            Glyph::Pin => {
                rects.push((3., 1., 4., 4.5));
                lines.push([p(5.5, 1.5), p(5.5, 5.)]);
                lines.push([p(1.5, 5.5), p(8.5, 5.5)]);
                lines.push([p(5., 5.5), p(5., 9.5)]);
            }
        }
        for (x, y, w, h) in rects {
            let mut b = stroke();
            b.add_polygon(&[p(x, y), p(x + w, y), p(x + w, y + h), p(x, y + h)], true);
            if let Ok(path) = b.build() {
                window.paint_path(path, color);
            }
        }
        for [a, z] in lines {
            let mut b = stroke();
            b.move_to(a);
            b.line_to(z);
            if let Ok(path) = b.build() {
                window.paint_path(path, color);
            }
        }
    })
}

/// A Qt ADS dock area: 1 px button-colored frame and a 21 px title bar,
/// accent-colored while the pane has focus, with pin and close buttons.
pub fn dock_area(p: &Palette, x: f32, y: f32, w: f32, h: f32, title: &str, focused: bool, contents: Div, cx: &mut App) -> Div {
    let title_bg = if focused { p.accent } else { p.button };
    let title_fg = if focused { p.highlighted_text } else { p.button_text };
    let bar_w = w - 2.;
    // CDockWidgetTab: the title CElidingLabel sits 2 × round(height / 4) = 8 px in from
    // the tab (after its 5 px QSS padding) and 2 px down, as wide as
    // QFontMetrics::horizontalAdvance (rounded) and 16 px tall, text AlignCenter.
    let advance = qtext::fonts(cx).map(|f| f.width(title, Weight::Regular, font::SIZE)).unwrap_or(0.);
    at(x, y, w, h)
        .bg(p.window)
        .border_1()
        .border_color(p.button)
        .child(
            at(0., 0., bar_w, m::DOCK_TITLE)
                .bg(title_bg)
                .child(
                    at(m::DOCK_TITLE_TEXT_X - 1., 2., advance.round(), 16.)
                        .child(qtext::text(title.to_string(), title_fg, Weight::Regular, Align::Center, false).size_full()),
                )
                .child(at(bar_w - 51. + 5., 2., 16., 16.).child(glyph(Glyph::Pin, p.button_text).size_full()))
                .child(at(bar_w - 26. + 5., 2., 16., 16.).child(glyph(Glyph::Close, p.button_text).size_full())),
        )
        // Pane contents keep their 226 px minimum width; the area's frame clips them (as Qt does).
        .child(at(0., m::DOCK_TITLE, bar_w, h - 2. - m::DOCK_TITLE).overflow_hidden().child(contents))
}

/// SessionPane: the status QLabel (16 px, hidden while connected), then the desktop
/// or terminal; a desktop before its first frame shows the base color and its centered
/// placeholder label ("VNC desktop\nWaiting for decoded frames.\n\n").
/// QLabel#sessionCaptureHint's height: one 16 px line and 3 px padding above and below.
const CAPTURE_HINT: f32 = 22.;

pub(crate) fn session_body(tab: &crate::sessions::SessionTab, w: f32, h: f32, p: &Palette, cx: &App) -> Div {
    let mut body = at(0., 0., w, h);
    let status = tab.status(cx);
    let mut top = if status.is_some() { 16. } else { 0. };
    if let Some(status) = status {
        body = body.child(at(0., 0., w, 16.).child(label(status, p.window_text).size_full()));
    }
    // QLabel#sessionCaptureHint (theme.qss: #1f4e8c, white, padding 3px 6px): a row of its
    // own above the desktop while the mouse is captured.
    if tab.pointer_captured(cx) {
        let hint = "Mouse captured — press Control+Option to release";
        body = body.child(
            at(0., top, w, CAPTURE_HINT)
                .bg(rgb(0x1f4e8c))
                .child(at(6., 3., (w - 12.).max(0.), CAPTURE_HINT - 6.).child(label(hint, rgb(0xffffff).into()).size_full())),
        );
        top += CAPTURE_HINT;
    }
    let mut area = at(0., top, w, h - top);
    if let Some(desktop) = tab.desktop_label(cx) {
        let text = format!("{desktop}\nWaiting for decoded frames.\n\n");
        let lines = text.split('\n').count() as f32;
        let block = lines * qtext::LINE_SPACING;
        area = area.bg(p.base).child(
            at(0., ((h - top - block) / 2.).floor(), w, block).child(qtext::label_paragraph(text, p.text, Weight::Regular, Align::Center).size_full()),
        );
    }
    body.child(area.child(div().absolute().size_full().child(tab.element())))
}

impl Shell {
    /// A session panel: an ADS dock area (theme.qss `sessionPanel`) whose title bar holds one
    /// CDockWidgetTab per session, over the open SessionPane: its status label, then the
    /// desktop or terminal.
    fn session_panel(&self, ctx: &Ctx, x: f32, y: f32, w: f32, h: f32, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        // Session focus is not tracked yet: the strip shows the unfocused colors.
        let focused = false;
        // CDockAreaTitleBar[sessionPanel]: the window color, 21 px plus a 2 px bottom border.
        let bar = m::DOCK_TITLE;
        let strip_line = if focused { p.accent } else { p.mid };
        let mut strip = at(0., 0., w - 2., bar + 2.).bg(p.window).child(at(0., bar, w - 2., 2.).bg(strip_line));
        let spans = self.session_tab_spans(cx);
        for (index, (tab_x, tab_w)) in self.panel_tabs().into_iter().zip(spans) {
            let tab = &self.sessions[index];
            let active = self.active_session == Some(index);
            let advance = qtext::fonts(cx).map(|f| f.width(&tab.caption, Weight::Regular, font::SIZE)).unwrap_or(0.).round();
            let label_x = 8. + 8. + 16. + 6.;
            let close_x = label_x + advance + 4. + 1.;
            let mut cell = at(tab_x, 0., tab_w, bar);
            if active {
                cell = cell.bg(if focused { p.accent } else { p.mid });
            }
            let color = match (active, focused) {
                (true, true) => p.highlighted_text,
                (true, false) => p.text,
                (false, _) => p.placeholder_text,
            };
            cell = cell
                .child(at(16., 2., 16., 16.).child(ctx.item_icon(&tab.icon.0, tab.icon.1, icons::Mode::Normal, cx)))
                .child(at(label_x, 2., advance, 16.).child(qtext::text(tab.caption.clone(), color, Weight::Regular, Align::Center, false).size_full()))
                .child(
                    at(close_x, 2., 16., 16.)
                        .id(("session-tab-close", tab.id as usize))
                        .child(glyph(Glyph::Close, p.button_text).size_full())
                        // CDockWidgetTab's close button: MainWindow::closePane.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_session(index, cx);
                        })),
                );
            let cell = cell
                .id(("session-tab", tab.id as usize))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.active_session = Some(index);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.open_session_menu(index, f32::from(event.position.x), f32::from(event.position.y), cx);
                        cx.notify();
                    }),
                );
            strip = strip.child(cell);
        }
        let body_h = h - 2. - (bar + 2.);
        let mut body = at(0., bar + 2., w - 2., body_h);
        if let Some(tab) = self.active_session.and_then(|i| self.sessions.get(i)).filter(|tab| !self.is_fullscreen(tab.id)) {
            body = body.child(session_body(tab, w - 2., body_h, p, cx));
        }
        at(x, y, w, h).bg(p.window).border_1().border_color(p.button).child(strip).child(body)
    }

    fn title_row(&self, ctx: &Ctx, layout: &Layout, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        let mut row = at(0., 0., layout.width, m::TITLE_ROW)
            // TitleBarDecoration: window.darker(118) line on the row's last pixel.
            .child(at(0., m::TITLE_ROW - 1.5, layout.width, 1.).bg(qcolor::darker(p.window, 118)));
        if self.quick_connect {
            row = row
                .child(at(85., 3., 55., 25.).child(label("Connect:", p.window_text).h_full()))
                .child(self.quick_connect_combo(ctx))
                .child(self.rdp_button(ctx, cx))
                .child(self.globe_button(ctx, cx));
        }
        // The window title, bold and centered on the row.
        // TitleBarDecoration: a rect of the integer advance, moveCenter(width / 2, 16).
        let advance = qtext::fonts(cx).map(|f| f.width("CMRemote", Weight::Bold, font::SIZE)).unwrap_or(70.).round();
        let left = (layout.width / 2.).floor() - ((advance - 1.) / 2.).floor();
        // It keeps 16 px clear of the rightmost toolbar control (QRect::right(), so
        // x + width - 1): the globe button, or the traffic-light inset alone.
        let controls = if self.quick_connect { 388. + 25. - 1. } else { m::TOOLBAR_START_X - 1. };
        if left < controls + 16. {
            return row;
        }
        row.child(at(left, 1., advance, m::TITLE_ROW).child(qtext::text("CMRemote", p.window_text, Weight::Bold, Align::Center, false).size_full()))
    }

    fn quick_connect_combo(&self, ctx: &Ctx) -> Div {
        let p = ctx.p;
        at(144., 3., 180., 24.)
            .bg(p.base)
            .border_1()
            .border_color(p.mid)
            // The line edit's text starts at the edit field (border 1 + padding 2) plus QLineEdit's 2 px margin.
            .child(at(4., 0., 150., 22.).child(label("Hostname or IP", fusion::qss_placeholder(p.text)).h_full()))
            // ::drop-down defaults: 16 px at the top right of the padding rect.
            .child(fusion::qss_combo_drop_down(p.base, (178. - 16., 0., 16., 22.), ctx.scale))
            .child(at(178. - 16., 0., 16., 22.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(p)).size_full()))
    }

    fn rdp_button(&self, ctx: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        at(328., 3., 56., 25.)
            .child(fusion::panel_button(p, 44., 25., false))
            .child(at(44., 0., 12., 25.).child(fusion::panel_button(p, 12., 25., false)))
            .child(at(44., 0., 12., 25.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(p)).size_full()))
            .child(at(3., 4., 16., 16.).child(ctx.icon("original/Run_16x.png", true, true, cx)))
            .child(at(21., 1., 22., 23.).child(qtext::sized("RDP", p.button_text, Weight::Regular, Align::Left, false, 10.).size_full()))
    }

    fn globe_button(&self, ctx: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        at(388., 3., 25., 25.)
            .child(fusion::panel_button(p, 25., 25., false))
            .child(at(4., 4., 16., 16.).child(ctx.icon("original/ASPWebSite_16x.png", true, true, cx)))
            .child(at(17., 17. + 0.29, 6., 6.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(p)).size_full()))
    }

    /// A toolbar tool button (AutoRaise): a sunken panel only when checked.
    fn tool_button(&self, ctx: &Ctx, x: f32, icon: &str, checked: bool, enabled: bool, menu: bool, cx: &mut Context<Self>) -> Div {
        let mut button = at(x, 1., 25., 25.);
        if checked {
            button = button.child(fusion::panel_button(ctx.p, 25., 25., true));
        }
        button = button.child(at(4., 4., 16., 16.).child(ctx.icon(icon, !icon.starts_with("connection-icons/"), enabled, cx)));
        if menu {
            // CC_ToolButton HasMenu: a 6 px arrow at (right + 5 - 12, bottom - 12 + 4).
            button = button.child(at(25. - 1. + 5. - 12., 25. - 12. + 4., 6., 6.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(ctx.p)).size_full()));
        }
        button
    }

    fn connections_pane(&self, ctx: &Ctx, layout: &Layout, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        // connectionsContents' minimum width; 2 px of it sit under the area's right frame.
        let inner_w = m::LEFT_COLUMN;
        let inner_h = layout.connections_h - 2. - m::DOCK_TITLE;
        let tree_h = inner_h - TOOLBAR_H - SEARCH_H;
        let toolbar = at(0., 0., inner_w, TOOLBAR_H)
            .child(self.tool_button(ctx, 1., "original/AddItem_16x.png", false, true, false, cx))
            .child(self.tool_button(ctx, 27., "original/AddFolder_16x.png", false, true, false, cx))
            .child(self.tool_button(ctx, 53., "original/ExpandAll_16x.png", false, true, false, cx))
            .child(self.tool_button(ctx, 79., "original/SortAscending_16x.png", false, true, true, cx));
        let contents = div()
            .size_full()
            .child(toolbar)
            .child(self.tree(ctx, inner_w, tree_h, cx))
            .child(self.search(ctx, TOOLBAR_H + tree_h, inner_w, cx));
        dock_area(p, 0., m::TITLE_ROW, m::LEFT_COLUMN, layout.connections_h, "Connections", self.focused == Pane::Connections, contents, cx)
    }

    fn tree(&self, ctx: &Ctx, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        let mut tree = at(0., TOOLBAR_H, width, height).bg(p.base).overflow_hidden();
        for (index, row) in self.rows().into_iter().enumerate() {
            let y = index as f32 * m::TREE_ROW;
            let selected = row.selection == self.selection;
            let x = m::TREE_INDENT * (row.depth + 1) as f32;
            let mut line = at(0., y, width, m::TREE_ROW);
            if selected {
                line = line.bg(p.highlight);
            }
            if row.children {
                let arrow = if row.open { Arrow::Down } else { Arrow::Right };
                line = line.child(at(x - m::TREE_INDENT, 0., m::TREE_INDENT, m::TREE_ROW).child(fusion::arrow(arrow, fusion::arrow_color(p)).size_full()));
            }
            let text_color = if selected { p.highlighted_text } else { p.text };
            line = line
                // The decoration rect is centered with integer division: (19 - 16) / 2 = 1.
                .child(at(x + 3., 1., 16., 16.).child(ctx.item_icon(
                    &row.icon.0,
                    row.icon.1,
                    if selected { icons::Mode::Selected(icons::Mode::rgb(p.highlight)) } else { icons::Mode::Normal },
                    cx,
                )))
                .child(at(x + 25., -1., width - x - 25., m::TREE_ROW).child(label(row.text, text_color).h_full()));
            let selection = row.selection.clone();
            let toggles = row.children;
            line = line.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.focused = Pane::Connections;
                    let on_branch = f32::from(event.position.x) < x + 1.;
                    if toggles && (on_branch || event.click_count == 2) {
                        let open = this.is_open(&selection);
                        this.set_expanded(&selection, !open);
                    }
                    if !on_branch || !toggles {
                        this.select(selection.clone());
                    }
                    // A double-click on a connection opens it (folders toggle instead).
                    if event.click_count == 2 && !toggles {
                        if let Selection::Profile(id) = &selection {
                            if let Err(error) = this.connect_profile(&id.clone(), cx) {
                                this.notices.push(crate::notifications::Notice::error(error));
                            }
                        }
                    }
                    cx.notify();
                }),
            );
            let selection = row.selection.clone();
            line = line.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    // MainWindow::eventFilter (ContextMenu): select the item, then pop its menu at the pointer.
                    this.focused = Pane::Connections;
                    this.select(selection.clone());
                    this.open_tree_menu(f32::from(event.position.x), f32::from(event.position.y), cx);
                    cx.notify();
                }),
            );
            tree = tree.child(line);
        }
        tree
    }

    pub fn is_open(&self, selection: &Selection) -> bool {
        match selection {
            Selection::Root => self.root_expanded,
            Selection::Profile(id) => self.expanded.contains(id),
        }
    }

    fn search(&self, ctx: &Ctx, y: f32, width: f32, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        at(0., y, width, SEARCH_H)
            .bg(p.base)
            .border_1()
            .border_color(p.mid)
            .child(at(6., 3., 16., 16.).child(ctx.icon("original/Search_16x.png", true, false, cx)))
            .child(at(30., 0., width - 32., SEARCH_H - 2.).child(label("Search", fusion::qss_placeholder(p.text)).h_full()))
    }

    fn config_pane(&self, ctx: &Ctx, layout: &Layout, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        let inner_w = m::LEFT_COLUMN;
        let profile = match (&self.selection, &self.document) {
            (Selection::Profile(id), Some(doc)) => doc.get(id),
            _ => None,
        };
        let root = self.selection == Selection::Root;
        let has_parent = profile.is_some_and(|p| p.parent.is_some());
        let (icon_path, _) = config::icon_path(profile.map(|p| p.effective_str("icon")).unwrap_or_default(), profile.is_some_and(|p| p.kind == Kind::Folder));
        let toolbar = at(0., 0., inner_w, TOOLBAR_H)
            .child(self.tool_button(ctx, 1., "original/SchemaObjectProperty_16x.png", self.categorized, true, false, cx))
            .child(self.tool_button(ctx, 27., "original/SortAscending_16x.png", !self.categorized, true, false, cx))
            .child(fusion::toolbar_separator(p, 53., 1., 25.))
            .child(self.tool_button(ctx, 60., "original/Property_16x.png", true, true, false, cx))
            .child(self.tool_button(ctx, 86., "original/Schema_16x.png", false, has_parent, false, cx))
            .child(self.tool_button(ctx, 112., "original/ExtendedProperty_16x.png", false, root, false, cx))
            .child(self.tool_button(ctx, 138., "original/ViewDownBySchema_16x.png", false, root, false, cx))
            .child(fusion::toolbar_separator(p, 164., 1., 25.))
            .child(self.tool_button(ctx, 171., &icon_path, false, profile.is_some(), true, cx))
            .child(self.tool_button(ctx, 197., "original/HostStatus_Check.png", false, profile.is_some_and(|p| p.kind == Kind::Connection), false, cx));
        let grid_y = TOOLBAR_H;
        let help_y = grid_y + layout.grid_h + m::SPLITTER;
        let mut contents = div()
            .size_full()
            .child(toolbar)
            .child(self.grid(ctx, grid_y, inner_w, layout.grid_h, cx))
            .child(fusion::splitter_grip(0., grid_y + layout.grid_h, inner_w, m::SPLITTER));
        if self.help_visible {
            contents = contents.child(self.help(ctx, help_y, inner_w, layout.help_h));
        }
        dock_area(p, 0., layout.config_y, m::LEFT_COLUMN, layout.config_h, "Config", self.focused == Pane::Config, contents, cx)
    }

    fn grid(&self, ctx: &Ctx, y: f32, width: f32, height: f32, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        let mut grid = at(0., y, width, height).bg(p.base).overflow_hidden();
        let Some(subject) = self.subject() else { return grid };
        // Rows under a collapsed category are hidden (ProfileEditor keeps each
        // category's expansion by name across loads; categories start expanded).
        let mut collapsed = false;
        let entries: Vec<Entry> = config::entries(&subject, self.categorized)
            .into_iter()
            .filter(|entry| match entry {
                Entry::Category(name) => {
                    collapsed = !self.category_expanded(name);
                    true
                }
                Entry::Property(_) => !collapsed,
            })
            .collect();
        let visible_rows = (height / m::GRID_ROW).floor().max(1.);
        let scrolls = entries.len() as f32 > visible_rows;
        let view_w = if scrolls { width - m::SCROLLBAR } else { width };
        // ProfileEditor::fitColumns: label column 140, leaving the value at least 80.
        let label_w = (view_w - 80.).min(140.).max(40.);
        let grid_line = qcolor::darker(p.base, 120);
        let indent = 14.;
        for (index, entry) in entries.iter().enumerate() {
            let top = index as f32 * m::GRID_ROW;
            let mut row = at(0., top, view_w, m::GRID_ROW);
            match entry {
                Entry::Category(name) => {
                    let arrow = if self.category_expanded(name) { Arrow::Down } else { Arrow::Right };
                    let name: &'static str = name;
                    row = row
                        .bg(p.dark)
                        .child(at(0., 0., indent, m::GRID_ROW).child(fusion::arrow(arrow, fusion::arrow_color(p)).size_full()))
                        .child(at(indent + 3., -0.5, view_w - indent - 3., m::GRID_ROW - 1.).child(label(name.to_string(), p.bright_text).h_full()))
                        // QTreeView: the branch indicator toggles; so does a double-click on the row.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.focused = Pane::Config;
                                let on_branch = f32::from(event.position.x) < indent;
                                if on_branch || event.click_count == 2 {
                                    let expanded = this.category_expanded(name);
                                    this.group_expanded.insert(name, !expanded);
                                }
                                cx.notify();
                            }),
                        );
                }
                Entry::Property(property) => {
                    let selected = property.key == self.config_key;
                    let text = if selected { p.highlighted_text } else { p.text };
                    if selected {
                        row = row.bg(p.highlight);
                    }
                    let weight = if property.local { Weight::Bold } else { Weight::Regular };
                    row = row.child(at(indent * 2. + 3., -0.5, label_w - indent * 2. - 3. - 3., m::GRID_ROW - 1.).child(cell(property.label, text, weight)));
                    let mut value_x = label_w + 3.;
                    if let Some(icon) = &property.icon {
                        row = row.child(at(label_w + 3., 3., 16., 16.).child(ctx.icon(icon, false, true, cx)));
                        value_x += 16. + 4.;
                    }
                    row = row.child(at(value_x, -0.5, view_w - value_x - 3., m::GRID_ROW - 1.).child(cell(property.value.clone(), text, Weight::Regular)));
                    // Column separator: QtPropertyEditorDelegate draws it at opt.rect.right()
                    // (label_w - 1), an aliased 1 px line covering ±0.5 px around it.
                    row = row.child(at(label_w - 1.5, 0., 1., m::GRID_ROW).bg(grid_line));
                    let key = property.key;
                    row = row.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.focused = Pane::Config;
                            this.config_key = key;
                            cx.notify();
                        }),
                    );
                }
            }
            // Row grid line at the row's bottom pixel.
            row = row.child(at(0., m::GRID_ROW - 1.5, view_w, 1.).bg(grid_line));
            grid = grid.child(row);
        }
        if scrolls {
            let page = visible_rows;
            let range = entries.len() as f32 - page;
            // QCommonStyle: pageStep × track / (range + pageStep), integer division.
            let length = (height * page / (range + page)).floor().max(24.);
            grid = grid.child(
                at(view_w, 0., m::SCROLLBAR, height)
                    .bg(p.window)
                    .child(at(3., 2., m::SCROLLBAR - 6., length - 4.).rounded(px(m::SCROLL_HANDLE_RADIUS)).bg(p.placeholder_text)),
            );
        }
        grid
    }

    fn help(&self, ctx: &Ctx, y: f32, width: f32, height: f32) -> Div {
        let p = ctx.p;
        let (title, text) = match self.subject() {
            Some(subject) => config::help(&subject, self.config_key),
            None => ("Connections".into(), "Select a connection or folder to edit its settings.".into()),
        };
        at(0., y, width, height)
            .bg(p.window)
            .border_t_1()
            .border_color(p.button)
            .overflow_hidden()
            // configHelpLayout: margins 5, spacing 2; the title is one 16 px line.
            .child(at(5., 4., width - 10., 16.).child(qtext::text(title, p.window_text, Weight::Bold, Align::Left, false).size_full()))
            .child(at(5., 22., width - 10., height - 27.).overflow_hidden().child(qtext::paragraph(text, p.window_text, Weight::Regular, Align::Left).size_full()))
    }

    fn general_panel(&self, ctx: &Ctx, layout: &Layout, cx: &mut Context<Self>) -> Div {
        let p = ctx.p;
        let x = m::LEFT_COLUMN + m::SPLITTER;
        if !self.panel_tabs().is_empty() {
            return self.session_panel(ctx, x, m::TITLE_ROW, layout.width - x, layout.main_h, cx);
        }
        at(x, m::TITLE_ROW, layout.width - x, layout.main_h)
            .bg(p.base)
            .border_1()
            .border_color(p.button)
            .child(qtext::text("Double-click a connection to open it here.", p.placeholder_text, Weight::Regular, Align::Center, false).size_full())
    }
}
