//! Open sessions (Qt: `SessionPane` in a session panel of the ADS dock manager).
//!
//! * RDP and VNC: [`RemoteDesktopView`] over the unchanged FreeRDP and
//!   LibVNCClient (remote-protocols shim).
//! * SSH: [`TerminalView`], a libvterm screen (cmremote-terminal) over the core's
//!   russh transport, painted as `TerminalView.cpp` paints its cells.
//!
//! The panel follows theme.qss's session-panel rules: a window-colored title
//! strip with a 2 px `mid` bottom border (`accent` while focused), session tabs
//! with 8 px left padding, the open tab `mid` (`accent` while focused).

use cmremote_remote_protocols::{keys, Session, SessionState, Target};
use cmremote_remote_view::RemoteDesktopView;
use cmremote_terminal::{Appearance, Auth, Key, Screen, SshSession, State, ALT, CTRL, SHIFT};
use futures::StreamExt;
use gpui_kit::*;

/// What a session connects to: a profile's effective values plus the password
/// the credentials prompt supplied.
pub struct Connect {
    pub profile: String,
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub password: String,
    pub key_path: String,
    /// RDP: the profile's settings, the session panel's desktop area and the screen
    /// (RdpConfig::panelSize / screenSize).
    pub rdp: cmremote_remote_protocols::RdpOptions,
    pub panel: (u32, u32),
    pub screen: Option<(u32, u32)>,
    /// Share the clipboard once connected (the connection's Clipboard, or the RDP
    /// prompt's "Allow text clipboard sharing for this session").
    pub clipboard: bool,
    /// VNC: SmartSize (the profile's smart_size other than "off") and view-only.
    pub view: cmremote_remote_view::ViewOptions,
    /// Reconnect: the session tab to reopen in place, and whether to ask for credentials
    /// even when a saved password exists ("Connect with different credentials…").
    pub replace: Option<u64>,
    pub prompt_only: bool,
}

/// `sessionTarget(const QJsonObject&)`: a profile's effective RDP values, with Qt's
/// defaults for absent ones.
pub fn rdp_options(e: &serde_json::Value) -> cmremote_remote_protocols::RdpOptions {
    let text = |key: &str, default: &str| e.get(key).and_then(|v| v.as_str()).unwrap_or(default).to_string();
    let flag = |key: &str, default: bool| e.get(key).and_then(|v| v.as_bool()).unwrap_or(default);
    let number = |key: &str, default: i64| e.get(key).and_then(|v| v.as_i64()).unwrap_or(default);
    cmremote_remote_protocols::RdpOptions {
        resolution: text("resolution", "1024x768"),
        automatic_resize: flag("automatic_resize", true),
        color_depth: number("color_depth", 32) as u8,
        console_session: flag("console_session", false),
        cache_bitmaps: flag("cache_bitmaps", false),
        wallpaper: flag("wallpaper", true),
        themes: flag("themes", true),
        font_smoothing: flag("font_smoothing", true),
        security_protocol: text("security_protocol", "auto"),
        server_auth: text("server_auth", "warn"),
        use_credssp: flag("use_credssp", true),
        idle_minutes: number("idle_minutes", 0).clamp(0, 240) as u16,
        load_balance_info: text("load_balance_info", ""),
        gateway_usage: text("gateway_usage", "never"),
        gateway_host: text("gateway_host", ""),
        gateway_port: number("gateway_port", 443) as u16,
        gateway_username: text("gateway_username", ""),
        gateway_domain: text("gateway_domain", ""),
        gateway_credentials: text("gateway_credentials", "same"),
        sound: text("sound", "local"),
        clipboard: flag("clipboard", false),
        shared_folder: text("shared_folder", ""),
    }
}

pub enum View {
    Desktop(Entity<RemoteDesktopView>),
    Terminal(Entity<TerminalView>),
}

pub struct SessionTab {
    /// Unique per session (the SessionClipboard owner).
    pub id: u64,
    pub profile: String,
    pub protocol: String,
    /// The dock tab's icon (ConnectionIcons::profile) and caption ("VNC · name").
    pub icon: (String, bool),
    pub caption: String,
    /// MainWindow::describeSession: "VNC user@host:port (name)".
    pub description: String,
    pub view: View,
    pub subscriptions: Vec<Subscription>,
    /// SessionPane::connected_ and the clipboard consent the session started with.
    pub connected: bool,
    pub clipboard_consent: bool,
    /// SessionPane::vncSmartSize (the tab menu's SmartSize).
    pub smart_size: bool,
    /// The target's host and port (VncCertificateReview's endpoint).
    pub endpoint: (String, u16),
}

/// A session's state as SessionPane emits it ("connecting", "connected", "failed",
/// "disconnected") with its status text.
pub struct StateChange {
    pub name: &'static str,
    pub detail: String,
}

/// SessionPane::state's name for a protocol state.
pub fn state_name(state: &SessionState) -> &'static str {
    match state {
        SessionState::Connected => "connected",
        SessionState::Failed(_) => "failed",
        SessionState::Disconnected(_) => "disconnected",
        SessionState::Connecting(_) | SessionState::CredentialsRequired(_) | SessionState::CertificateReview => "connecting",
    }
}

impl SessionTab {
    /// SessionPane::connect for one profile.
    /// `trust`: VNC's imported authorities and the certificate pinned for this endpoint.
    pub fn open(
        connect: Connect,
        icon: (String, bool),
        data: &std::path::Path,
        trust: cmremote_remote_protocols::VncTrust,
        cx: &mut App,
    ) -> Result<Self, String> {
        // RdpTarget::endpoint: host:port, IPv6 hosts in brackets.
        let host = if connect.host.contains(':') { format!("[{}]", connect.host) } else { connect.host.clone() };
        let user = if connect.username.is_empty() { String::new() } else { format!("{}@", connect.username) };
        let protocol = connect.protocol.to_uppercase();
        let description = format!("{protocol} {user}{host}:{} ({})", connect.port, connect.name);
        let caption = format!("{protocol} · {}", connect.name);
        let view = match connect.protocol.as_str() {
            "rdp" => {
                let (width, height) = connect.rdp.initial_size(connect.panel, connect.screen);
                let target = Target::Rdp {
                    host: connect.host.clone(),
                    port: connect.port,
                    username: connect.username.clone(),
                    domain: connect.domain.clone(),
                    password: connect.password.clone(),
                    options: connect.rdp.clone(),
                    width,
                    height,
                    // Qt: <app data>/freerdp. Never FreeRDP's ~/.config fallback.
                    config_dir: data.join("freerdp").display().to_string(),
                    // RdpConfig::graphicsPolicy's default.
                    gfx: true,
                };
                View::Desktop(cx.new(|cx| RemoteDesktopView::connect(target, Default::default(), cx)))
            }
            "vnc" => {
                let target = Target::Vnc {
                    host: connect.host.clone(),
                    port: connect.port,
                    username: connect.username.clone(),
                    password: connect.password.clone(),
                    trust,
                };
                let options = connect.view;
                View::Desktop(cx.new(|cx| RemoteDesktopView::connect(target, options, cx)))
            }
            "ssh" => {
                let auth = if connect.key_path.is_empty() {
                    Auth::Password(connect.password.clone().into_bytes())
                } else {
                    Auth::PrivateKey { path: connect.key_path.clone(), passphrase: Vec::new() }
                };
                let view = TerminalView::connect(&connect.host, connect.port, &connect.username, auth, cx)?;
                View::Terminal(view)
            }
            other => return Err(format!("{other} sessions are not supported")),
        };
        Ok(Self {
            id: 0,
            profile: connect.profile,
            protocol: connect.protocol,
            icon,
            caption,
            description,
            view,
            subscriptions: Vec::new(),
            connected: false,
            clipboard_consent: connect.clipboard,
            smart_size: connect.view.smart_size,
            endpoint: (connect.host.clone(), connect.port),
        })
    }

    /// SessionPane's status label: the state's text, hidden (None) while connected.
    pub fn status(&self, cx: &App) -> Option<String> {
        let text = match &self.view {
            View::Desktop(view) => view.read(cx).status().to_string(),
            View::Terminal(view) => view.read(cx).status(),
        };
        (!text.is_empty()).then_some(text)
    }

    /// DesktopView's placeholder label before the first frame ("VNC desktop").
    pub fn desktop_label(&self, cx: &App) -> Option<&'static str> {
        match &self.view {
            View::Desktop(view) if !view.read(cx).has_frame() => Some(if self.protocol == "vnc" { "VNC desktop" } else { "RDP desktop" }),
            _ => None,
        }
    }

    /// SessionPane::active(): set when a connection starts and cleared only by shutdown
    /// (a failed session stays active until its tab is closed or reconnected).
    pub fn active(&self, cx: &App) -> bool {
        match &self.view {
            View::Desktop(view) => view.read(cx).session().is_some(),
            View::Terminal(view) => view.read(cx).failure.is_none(),
        }
    }

    /// SessionPane::clipboardSharingAvailable: an RDP or VNC session, active and connected.
    pub fn clipboard_available(&self, cx: &App) -> bool {
        matches!(self.view, View::Desktop(_)) && self.active(cx) && self.connected
    }

    /// DesktopView::pointerCaptured.
    pub fn pointer_captured(&self, cx: &App) -> bool {
        matches!(&self.view, View::Desktop(view) if view.read(cx).pointer_captured())
    }

    /// The view that takes keyboard focus (DesktopView, TerminalView).
    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.view {
            View::Desktop(view) => view.read(cx).focus_handle().clone(),
            View::Terminal(view) => view.read(cx).focus_handle(cx),
        }
    }

    pub fn element(&self) -> AnyView {
        match &self.view {
            View::Desktop(view) => view.clone().into(),
            View::Terminal(view) => view.clone().into(),
        }
    }

    /// "<state> <width>x<height> <frames>" for the parity driver.
    pub fn describe(&self, cx: &App) -> String {
        match &self.view {
            View::Desktop(view) => {
                let view = view.read(cx);
                match view.session() {
                    Some(session) => {
                        let state = match session.state() {
                            SessionState::Failed(e) => format!("failed:{}", e.replace(' ', "_")),
                            SessionState::CredentialsRequired(_) => "credentials".to_string(),
                            other => state_name(&other).to_string(),
                        };
                        let updates = session.stats().frames.load(std::sync::atomic::Ordering::Relaxed);
                        let fb = session.framebuffer();
                        format!("{state} {}x{} {updates} {}", fb.width(), fb.height(), view.stats().presented)
                    }
                    None => "failed 0x0 0".into(),
                }
            }
            View::Terminal(view) => {
                let view = view.read(cx);
                let state = format!("{:?}", view.session.state()).to_lowercase();
                format!("{state} {}x{} {}", view.screen.columns(), view.screen.rows(), view.screen.revision())
            }
        }
    }

    /// Benchmark counters, in the Qt driver's format: "terminal REVISION" or
    /// "desktop WxH FRAMES PRESENTED".
    pub fn stats(&self, cx: &App) -> String {
        match &self.view {
            View::Desktop(view) => {
                let view = view.read(cx);
                match view.session() {
                    Some(session) => {
                        let fb = session.framebuffer();
                        let frames = session.stats().frames.load(std::sync::atomic::Ordering::Relaxed);
                        format!("desktop {}x{} {frames} {}", fb.width(), fb.height(), view.stats().presented)
                    }
                    None => "desktop 0x0 0 0".into(),
                }
            }
            View::Terminal(view) => format!("terminal {}", view.read(cx).screen.revision()),
        }
    }

    pub fn desktop_session<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        match &self.view {
            View::Desktop(view) => view.read(cx).session(),
            View::Terminal(_) => None,
        }
    }

    pub fn close(&self, cx: &mut App) {
        match &self.view {
            View::Desktop(view) => view.update(cx, |view, _| view.disconnect()),
            View::Terminal(view) => view.update(cx, |view, _| view.stop()),
        }
    }
}

/// Types text into a desktop session: each character's key via keys::lookup
/// (the US layout, as the prototype maps keys), with Shift where needed.
pub fn type_into_desktop(session: &Session, text: &str) {
    for c in text.chars() {
        let (name, shift) = match c {
            'A'..='Z' => (c.to_ascii_lowercase().to_string(), true),
            ' ' => ("space".to_string(), false),
            '\n' => ("enter".to_string(), false),
            _ => (c.to_string(), false),
        };
        let Some((scancode, keysym)) = keys::lookup(&name) else { continue };
        let shift_key = keys::lookup("shift");
        if shift {
            if let Some((s, k)) = shift_key {
                session.key(true, s, k);
            }
        }
        session.key(true, scancode, if shift { c as u32 } else { keysym });
        session.key(false, scancode, if shift { c as u32 } else { keysym });
        if shift {
            if let Some((s, k)) = shift_key {
                session.key(false, s, k);
            }
        }
    }
}

// ---- SSH terminal ------------------------------------------------------------

/// TerminalView: the fixed-width system font (Menlo on macOS) at the appearance's
/// size; one cell per column, QFontMetrics line height per row.
pub struct TerminalView {
    pub screen: Screen,
    pub session: SshSession,
    appearance: Appearance,
    focus: FocusHandle,
    cell: Option<(f32, f32, f32)>,
    /// The pty size the server has; SessionPane forwards resizes only while active.
    remote_size: (u16, u16),
    /// The state last reported (SshWorker's phase as the GUI drained it).
    reported: Option<State>,
    /// Set by shutdown: the text shown instead of the state's (SessionPane::shutdown).
    pub failure: Option<String>,
    _pump: Task<()>,
}

impl EventEmitter<StateChange> for TerminalView {}

const FONT_FAMILY: &str = "Menlo";

impl TerminalView {
    pub fn connect(host: &str, port: u16, user: &str, auth: Auth, cx: &mut App) -> Result<Entity<Self>, String> {
        let appearance = Appearance::classic();
        let (rows, columns) = (24, 80);
        let screen = Screen::new(rows, columns, &appearance).ok_or("The terminal could not be created.")?;
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let session = SshSession::start(host, port, user, auth, rows, columns, move || {
            let _ = wake_tx.unbounded_send(());
        })?;
        Ok(cx.new(|cx| {
            // One coalesced poll per batch of wake-ups (SshWorker's drain on wake).
            let pump = cx.spawn(async move |this, cx| {
                while wake_rx.next().await.is_some() {
                    while let Ok(()) = wake_rx.try_recv() {}
                    if this.update(cx, |this: &mut TerminalView, cx| this.pump(cx)).is_err() {
                        break;
                    }
                }
            });
            Self {
                screen,
                session,
                appearance,
                focus: cx.focus_handle(),
                cell: None,
                remote_size: (rows, columns),
                reported: None,
                failure: None,
                _pump: pump,
            }
        }))
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        for packet in self.session.poll() {
            self.screen.feed(&packet);
        }
        self.sync_size();
        // SshWorker::phaseChanged, as SessionPane::startSsh turns it into state and text.
        let state = self.session.state();
        // SessionPane ignores a worker's phases once the pane has shut down.
        if self.failure.is_none() && self.reported != Some(state) && state != State::Resolving {
            self.reported = Some(state);
            let name = match state {
                State::Connected => "connected",
                State::Failed => "failed",
                State::Disconnected | State::Cancelled => "disconnected",
                _ => "connecting",
            };
            cx.emit(StateChange { name, detail: self.status() });
        }
        cx.notify();
    }

    /// SessionPane::startSsh's status texts.
    pub fn status(&self) -> String {
        if let Some(failure) = &self.failure {
            return failure.clone();
        }
        match self.session.state() {
            State::Connected => String::new(),
            State::WaitingTrust => "SSH — verify server key".into(),
            State::Authenticating => "SSH — authenticating".into(),
            State::Failed | State::Disconnected | State::Cancelled => match self.session.error() {
                Some(error) if !error.is_empty() => error.to_string(),
                _ => "SSH — disconnected; use Reconnect or close this tab".into(),
            },
            _ => "SSH — connecting".into(),
        }
    }

    /// SessionPane::shutdown for a terminal.
    pub fn stop(&mut self) {
        self.session.stop();
        self.failure = Some("Disconnected — use Reconnect or close this tab".into());
    }

    /// Sends the grid size to the server once the session is active (TerminalView::viewportChanged
    /// → SessionPane::resized only while `active_`).
    fn sync_size(&mut self) {
        let size = (self.screen.rows(), self.screen.columns());
        if self.session.state() == State::Connected && size != self.remote_size && self.session.resize(size.0, size.1).is_ok() {
            self.remote_size = size;
        }
    }

    /// The visible text, one line per row (TerminalScreen::lineText).
    pub fn text(&self) -> Vec<String> {
        (0..self.screen.rows()).map(|r| self.screen.row_text(r)).collect()
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        let bytes = self.screen.encode_text(text, 0);
        self.session.input(&bytes)
    }

    pub fn send_key(&mut self, key: Key, modifiers: i32) -> Result<(), String> {
        let bytes = self.screen.encode_key(key, modifiers);
        self.session.input(&bytes)
    }

    /// TerminalView::keyPressEvent's mapping onto libvterm keys and text.
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let mut modifiers = 0;
        if m.shift {
            modifiers |= SHIFT;
        }
        if m.alt {
            modifiers |= ALT;
        }
        if m.control {
            modifiers |= CTRL;
        }
        // Command shortcuts belong to the application (copy, paste, menus).
        if m.platform {
            return;
        }
        let key = match keystroke.key.as_str() {
            "enter" => Some(Key::Enter),
            "tab" => Some(Key::Tab),
            "backspace" => Some(Key::Backspace),
            "escape" => Some(Key::Escape),
            "up" => Some(Key::Up),
            "down" => Some(Key::Down),
            "left" => Some(Key::Left),
            "right" => Some(Key::Right),
            "insert" => Some(Key::Insert),
            "delete" => Some(Key::Delete),
            "home" => Some(Key::Home),
            "end" => Some(Key::End),
            "pageup" => Some(Key::PageUp),
            "pagedown" => Some(Key::PageDown),
            _ => None,
        };
        let bytes = match key {
            Some(key) => self.screen.encode_key(key, modifiers),
            None => {
                let text = match (&keystroke.key_char, m.control) {
                    (Some(text), false) => text.clone(),
                    _ if keystroke.key.chars().count() == 1 => keystroke.key.clone(),
                    _ => return,
                };
                // Shift is already in the produced character.
                self.screen.encode_text(&text, modifiers & !SHIFT)
            }
        };
        if !bytes.is_empty() {
            let _ = self.session.input(&bytes);
            cx.stop_propagation();
        }
    }

    /// Cell size from the font: the advance of 'M' and QFontMetrics' line height.
    fn cell_size(&mut self, window: &mut Window) -> (f32, f32, f32) {
        if let Some(cell) = self.cell {
            return cell;
        }
        let font_size = self.appearance.font_size;
        let font_id = window.text_system().resolve_font(&font(FONT_FAMILY));
        let width = window.text_system().advance(font_id, px(font_size), 'M').map(|a| f32::from(a.width)).unwrap_or(font_size * 0.6);
        let ascent = f32::from(window.text_system().ascent(font_id, px(font_size)));
        let descent = f32::from(window.text_system().descent(font_id, px(font_size))).abs();
        let cell = (width, (ascent + descent).round(), ascent);
        self.cell = Some(cell);
        cell
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn rgb3(c: [u8; 3]) -> Rgba {
    Rgba { r: c[0] as f32 / 255., g: c[1] as f32 / 255., b: c[2] as f32 / 255., a: 1. }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (cell_w, cell_h, _) = self.cell_size(window);
        let background = rgb3(self.appearance.background);
        let cursor_color = rgb3(self.appearance.cursor);
        let font_size = self.appearance.font_size;
        // A snapshot of the cells, painted by the canvas below.
        let rows = self.screen.rows();
        let columns = self.screen.columns();
        let mut cells = Vec::with_capacity(rows as usize);
        for r in 0..rows {
            cells.push((0..columns).map(|c| self.screen.cell(r, c)).collect::<Vec<_>>());
        }
        let cursor = self.screen.cursor();
        let entity = cx.entity();
        div()
            .id("terminal")
            .size_full()
            .bg(background)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus.focus(window, cx)))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        // TerminalView::resizeEvent: the cell grid that fits.
                        let fit_rows = ((f32::from(bounds.size.height) / cell_h).floor() as u16).clamp(1, 256);
                        let fit_columns = ((f32::from(bounds.size.width) / cell_w).floor() as u16).clamp(1, 512);
                        entity.update(cx, |this, _| {
                            if (fit_rows, fit_columns) != (this.screen.rows(), this.screen.columns()) && this.screen.resize(fit_rows, fit_columns) {
                                this.sync_size();
                            }
                        });
                    },
                    move |bounds, _, window, cx| {
                        let origin = bounds.origin;
                        let font_regular = font(FONT_FAMILY);
                        let font_bold = Font { weight: FontWeight::BOLD, ..font(FONT_FAMILY) };
                        for (r, row) in cells.iter().enumerate() {
                            let y = origin.y + px(r as f32 * cell_h);
                            for (c, cell) in row.iter().enumerate() {
                                if cell.width == 0 {
                                    continue;
                                }
                                let x = origin.x + px(c as f32 * cell_w);
                                let bg = rgb3(cell.background);
                                if bg != background {
                                    window.paint_quad(fill(Bounds { origin: point(x, y), size: size(px(cell_w * cell.width as f32), px(cell_h)) }, bg));
                                }
                                if cell.conceal || cell.text.trim().is_empty() {
                                    continue;
                                }
                                let run = TextRun {
                                    len: cell.text.len(),
                                    font: if cell.bold { font_bold.clone() } else { font_regular.clone() },
                                    color: rgb3(cell.foreground).into(),
                                    background_color: None,
                                    underline: cell.underline.then(|| UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
                                    strikethrough: cell.strike.then(|| StrikethroughStyle { thickness: px(1.), color: None }),
                                };
                                let line = window.text_system().shape_line(cell.text.clone().into(), px(font_size), &[run], None);
                                let _ = line.paint(point(x, y), px(cell_h), TextAlign::Left, None, window, cx);
                            }
                        }
                        let (row, column, visible) = cursor;
                        if visible {
                            let x = origin.x + px(column as f32 * cell_w);
                            let y = origin.y + px(row as f32 * cell_h);
                            window.paint_quad(outline(Bounds { origin: point(x, y), size: size(px(cell_w), px(cell_h)) }, cursor_color, BorderStyle::Solid));
                        }
                    },
                )
                .size_full(),
            )
    }
}

