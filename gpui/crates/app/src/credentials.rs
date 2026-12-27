//! The credentials prompts shown before a session connects:
//! * RDP: `app/Credentials.cpp` (PromptCredentialProvider, `ui/CredentialsDialog.ui`);
//! * SSH: `app/SshCredentialsDialog.cpp` (`ui/SshCredentialsDialog.ui`);
//! * VNC: `app/VncCredentialsDialog.cpp` (`ui/VncCredentialsDialog.ui`), shown by the session
//!   when the server's handshake asks for a password that wasn't saved.
//!
//! Qt opens them window-modal (`open()`), which macOS shows as a sheet. GPUI has no
//! sheets, so each is its own borderless window at the sheet position, as the
//! Settings dialog is, and the main window ignores input while it is open.
//!
//! Geometry is the Qt layout's, read with the parity driver (`widgets QDialog`,
//! `widgets SshCredentialsDialog`): 11 px margins, 24 px fields, 6 px spacing.

use crate::fusion::{self, Arrow};
use crate::lineedit::{self, LineEdit};
use crate::options::{at, label, line, push_button};
use crate::qtext::Align;
use cmremote_theme::{font, CmTheme, Palette};
use gpui_kit::*;

/// What a prompt asks for. Saved connections never show "Save to Connections"
/// (`saveOption` is set only for a fresh Quick Connect target, not ported yet),
/// and their SSH method can't be changed (`methodEditable`).
#[derive(Clone, Debug)]
pub enum Request {
    /// `clipboard_option`: CredentialRequest::clipboardOption, the check box shown before
    /// connecting; FreeRDP's in-session request (a gateway's or server's missing credentials)
    /// has none.
    Rdp { endpoint: String, username: String, domain: String, clipboard_option: bool },
    Ssh { endpoint: String, username: String, private_key: bool, key_path: String },
    /// VncCredentialsRequest: VeNCrypt Plain types also ask for a username; with a saved
    /// password, an empty field uses it.
    Vnc { username: bool, initial_username: String, saved_password: bool },
    /// FilePasswordDialogs::passphrase in Unlock mode, with MainWindow::processFileUnlocks'
    /// title, hint (the path and the attempt) and the last attempt's error.
    FilePassword { title: String, hint: String, error: String },
}

/// The accepted answer. Secrets are plain strings for the session's lifetime.
pub enum Answer {
    /// `clipboard`: "Allow text clipboard sharing for this session".
    Rdp { username: String, domain: String, password: String, clipboard: bool },
    Ssh { username: String, private_key: bool, key_path: String, secret: String },
    /// `password` None: use the saved password.
    Vnc { username: String, password: Option<String> },
    /// The master as typed (UTF-8; it encodes to single-byte characters).
    FilePassword { master: String },
}

pub enum Event {
    Accepted(Answer),
    Rejected,
}

impl EventEmitter<Event> for CredentialsDialog {}

pub struct CredentialsDialog {
    request: Request,
    username: Entity<LineEdit>,
    domain: Option<Entity<LineEdit>>,
    key_path: Option<Entity<LineEdit>>,
    secret: Entity<LineEdit>,
    clipboard: bool,
    error: String,
    /// Tab or Shift-Tab from a field, applied at the next render (it needs the window).
    pending_focus: Option<(Entity<LineEdit>, i32)>,
    _events: Vec<Subscription>,
}

impl CredentialsDialog {
    pub fn new(request: Request, cx: &mut Context<Self>) -> Self {
        let edit = |text: &str, placeholder: &str, cx: &mut Context<Self>| {
            let (text, placeholder) = (text.to_string(), placeholder.to_string());
            cx.new(|cx| {
                let mut edit = LineEdit::new(cx).placeholder(placeholder);
                edit.set_text(text, cx);
                edit
            })
        };
        let (username, domain, key_path, secret) = match &request {
            Request::Rdp { username, domain, .. } => (
                edit(username, "Username or DOMAIN\\username", cx),
                Some(edit(domain, "Domain (empty for qualified username or UPN)", cx)),
                None,
                cx.new(|cx| LineEdit::new(cx).placeholder("Password").password()),
            ),
            Request::Ssh { username, private_key, key_path, .. } => (
                edit(username, "", cx),
                None,
                // keyPathEdit->setReadOnly(!methodEditable): saved connections keep their key.
                private_key.then(|| cx.new(|cx| {
                    let mut edit = LineEdit::new(cx).read_only(true);
                    edit.set_text(key_path.clone(), cx);
                    edit
                })),
                cx.new(|cx| LineEdit::new(cx).password()),
            ),
            Request::Vnc { initial_username, saved_password, .. } => (
                edit(initial_username, "Username", cx),
                None,
                None,
                cx.new(|cx| {
                    let edit = LineEdit::new(cx).password();
                    if *saved_password { edit.placeholder("Saved password") } else { edit }
                }),
            ),
            Request::FilePassword { .. } => (edit("", "", cx), None, None, cx.new(|cx| LineEdit::new(cx).password())),
        };
        let error = match &request {
            Request::FilePassword { error, .. } => error.clone(),
            _ => String::new(),
        };
        let mut this = Self { request, username, domain, key_path, secret, clipboard: false, error, pending_focus: None, _events: Vec::new() };
        let edits: Vec<Entity<LineEdit>> = this.tab_order();
        for edit in edits {
            let subscription = cx.subscribe(&edit, |this, edit, event, cx| match event {
                lineedit::Event::Submit => this.accept(cx),
                lineedit::Event::Cancel => this.reject(cx),
                lineedit::Event::FocusNext | lineedit::Event::FocusPrevious => {
                    let step = if matches!(event, lineedit::Event::FocusNext) { 1 } else { -1 };
                    this.pending_focus = Some((edit, step));
                    cx.notify();
                }
            });
            this._events.push(subscription);
        }
        this
    }

    /// QWidget::setTabOrder for the line edits: Username, then the password, then the rest.
    fn tab_order(&self) -> Vec<Entity<LineEdit>> {
        if let Request::Vnc { username: false, .. } | Request::FilePassword { .. } = self.request {
            return vec![self.secret.clone()];
        }
        let mut order = vec![self.username.clone(), self.secret.clone()];
        order.extend(self.domain.clone());
        order.extend(self.key_path.clone());
        order
    }

    /// The first focus: Username when it is editable and empty, else the password.
    pub fn initial_focus(&self, cx: &App) -> FocusHandle {
        if let Request::Vnc { username: false, .. } | Request::FilePassword { .. } = self.request {
            return self.secret.read(cx).focus_handle().clone();
        }
        let username = self.username.read(cx);
        if username.is_enabled() && username.text().is_empty() { username.focus_handle().clone() } else { self.secret.read(cx).focus_handle().clone() }
    }

    /// SshCredentialsDialog::accept's checks, then QDialog::accept.
    pub fn accept(&mut self, cx: &mut Context<Self>) {
        let username = self.username.read(cx).text().to_string();
        let secret = self.secret.read(cx).text().to_string();
        let answer = match &self.request {
            Request::Rdp { .. } => {
                let domain = self.domain.as_ref().map(|d| d.read(cx).text().to_string()).unwrap_or_default();
                Answer::Rdp { username, domain, password: secret, clipboard: self.clipboard }
            }
            Request::Ssh { private_key, .. } => {
                let key_path = self.key_path.as_ref().map(|k| k.read(cx).text().to_string()).unwrap_or_default();
                let controls = |s: &str| s.chars().any(char::is_control);
                if username.len() > 4096 || controls(&username) {
                    return self.fail("Invalid SSH username.", cx);
                }
                if key_path.len() > 4096 || controls(&key_path) || (*private_key && key_path.is_empty()) {
                    return self.fail("Choose a valid OpenSSH private-key path.", cx);
                }
                if secret.len() > 4096 {
                    return self.fail("SSH authentication must be at most 4096 UTF-8 bytes.", cx);
                }
                Answer::Ssh { username, private_key: *private_key, key_path, secret }
            }
            // VncCredentialsDialog::accept.
            Request::Vnc { username: asks_username, saved_password, .. } => {
                let control = |s: &str| s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f);
                let password_valid = (!secret.is_empty() || *saved_password) && secret.len() <= 4096 && !control(&secret);
                let username_valid = !*asks_username || (!username.is_empty() && username.len() <= 4096 && !control(&username));
                if !username_valid || !password_valid {
                    return self.fail(
                        if !username_valid {
                            "Enter a username without control characters."
                        } else {
                            "Enter a password of up to 4096 bytes without control characters. Nothing is truncated."
                        },
                        cx,
                    );
                }
                let username = if *asks_username { username } else { String::new() };
                Answer::Vnc { username, password: (!secret.is_empty()).then_some(secret) }
            }
            // FilePasswordDialogs::passphrase's Unlock check (ConnectionCrypto::encodeMaster).
            Request::FilePassword { .. } => {
                if cmremote_connections::crypto::encode_master(secret.as_bytes()).is_none() {
                    return self.fail("Enter 1–4096 single-byte characters (U+0000–U+00FF), exactly as used by this file.", cx);
                }
                Answer::FilePassword { master: secret }
            }
        };
        self.secret.update(cx, |edit, cx| edit.clear(cx));
        cx.emit(Event::Accepted(answer));
    }

    pub fn reject(&mut self, cx: &mut Context<Self>) {
        self.secret.update(cx, |edit, cx| edit.clear(cx));
        cx.emit(Event::Rejected);
    }

    fn fail(&mut self, error: &str, cx: &mut Context<Self>) {
        self.error = error.to_string();
        cx.notify();
    }

    /// The parity driver's `dialog-username`: what typing into the username field does.
    pub fn set_username(&mut self, username: &str, cx: &mut Context<Self>) {
        let username = username.to_string();
        self.username.update(cx, |edit, cx| edit.set_text(username, cx));
    }

    /// The parity driver's `dialog-password`: what typing into the password field does.
    pub fn set_secret(&mut self, secret: &str, cx: &mut Context<Self>) {
        let secret = secret.to_string();
        self.secret.update(cx, |edit, cx| edit.set_text(secret, cx));
    }

    pub fn size(&self, cx: &mut App) -> (f32, f32) {
        match &self.request {
            Request::Rdp { clipboard_option: true, .. } => (306., 223.),
            // Measured: sized for the generic hint before MainWindow sets the longer one.
            Request::FilePassword { .. } => (342., 168.),
            Request::Rdp { endpoint, .. } => {
                let layout = rdp_session_layout(endpoint, cx);
                (layout.width, layout.height)
            }
            Request::Ssh { private_key: false, .. } => (334., 234.),
            Request::Ssh { private_key: true, .. } => (334., 264.),
            Request::Vnc { username, .. } => {
                let layout = self.vnc_layout(*username, cx);
                (328., layout.height)
            }
        }
    }

    /// VncCredentialsDialog.ui's grid (measured with the parity driver): the fields in column 0
    /// (220 px), the vertical button box at 237 spanning the rows, 11 px margins, 6 px spacing.
    /// SetFixedSize: the dialog grows when the error label shows.
    fn vnc_layout(&self, username: bool, cx: &mut App) -> VncLayout {
        let lines = if self.error.is_empty() {
            0
        } else {
            crate::qtext::fonts(cx)
                .map(|fonts| crate::qtext::wrap(fonts, &self.error, crate::qtext::Weight::Regular, font::SIZE, 220.).len())
                .unwrap_or(1)
        };
        let label_h = lines as f32 * crate::qtext::LINE_SPACING;
        let (username_y, password_y) = match (username, lines > 0) {
            // Measured: the lone password field centered beside the 54 px button box.
            (false, false) => (None, 29.),
            (false, true) => (None, 17.),
            (true, _) => (Some(11.), 41.),
        };
        let label_y = password_y + 24. + 6.;
        let content = if lines > 0 { label_y + label_h } else { 11. + 54. };
        VncLayout { username_y, password_y, label_y, label_h, height: content.max(11. + 54.) + 11. }
    }

    /// The QDialog class name the parity driver's `grab` uses for this prompt.
    pub fn class(&self) -> &'static str {
        match &self.request {
            Request::Rdp { .. } | Request::FilePassword { .. } => "QDialog",
            Request::Ssh { .. } => "SshCredentialsDialog",
            Request::Vnc { .. } => "VncCredentialsDialog",
        }
    }

    /// The Qt dialog's windowTitle.
    pub fn title(&self) -> String {
        match &self.request {
            Request::Rdp { .. } => "RDP session credentials".into(),
            Request::Ssh { .. } => "SSH credentials".into(),
            Request::Vnc { username: true, .. } => "Username and password".into(),
            Request::Vnc { username: false, .. } => "Password".into(),
            Request::FilePassword { title, .. } => title.clone(),
        }
    }

    fn vnc(&self, username: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let layout = self.vnc_layout(username, cx);
        let mut body = div().size_full();
        if let Some(y) = layout.username_y {
            body = body.child(at(11., y, 220., 24.).child(self.username.clone()));
        }
        body = body.child(at(11., layout.password_y, 220., 24.).child(self.secret.clone()));
        if layout.label_h > 0. {
            // errorLabel is Qt::PlainText: QLabel lays it out without the rich-text label's
            // half-pixel offset (measured).
            body = body.child(
                at(11., layout.label_y, 220., layout.label_h)
                    .child(crate::qtext::paragraph(self.error.clone(), p.window_text, crate::qtext::Weight::Regular, Align::Left).size_full()),
            );
        }
        // A vertical QDialogButtonBox: OK (the default) above Cancel.
        body.child(
            div()
                .size_full()
                .absolute()
                .child(push_button("ok", 237., 11., "OK", true, true, p).on_click(cx.listener(|this, _, _, cx| this.accept(cx))))
                .child(push_button("cancel", 237., 41., "Cancel", false, true, p).on_click(cx.listener(|this, _, _, cx| this.reject(cx)))),
        )
    }

    /// "Allow text clipboard sharing for this session".
    fn check(&self, x: f32, y: f32, w: f32, text: &str, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        // QCheckBox 21 px tall: the 14 px indicator centered, the label at 19 (as in Settings).
        at(x, y, w, 21.)
            .id("clipboard")
            .child(at(0., 3., 14., 14.).child(fusion::check_box(p, dark, self.clipboard, true)))
            .child(at(19., 0., w - 19., 21.).child(line(text.to_string(), p.window_text, Align::Left).size_full()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.clipboard = !this.clipboard;
                cx.notify();
            }))
    }

    /// A disabled QComboBox in theme.qss's field style (the method can't change for a saved
    /// connection); QSS `color` keeps its text in the text color.
    fn combo(x: f32, y: f32, w: f32, text: &str, p: &Palette, scale: f32) -> Div {
        let inner = w - 2.;
        at(x, y, w, 24.)
            .bg(p.base)
            .border_1()
            .border_color(p.mid)
            .child(at(2., 0., inner - 2. - 16., 22.).child(line(text.to_string(), p.text, Align::Left).size_full()))
            .child(fusion::qss_combo_drop_down(p.base, (inner - 16., 0., 16., 22.), scale))
            .child(at(inner - 16., 0., 16., 22.).child(fusion::arrow(Arrow::Down, fusion::arrow_color(p)).size_full()))
    }

    fn rdp(&self, endpoint: &str, p: &Palette, dark: bool, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .child(label(11., 11., 284., 16., endpoint, p, true))
            .child(label(11., 33., 284., 32., HINT, p, true))
            .child(at(11., 71., 284., 24.).child(self.username.clone()))
            .children(self.domain.clone().map(|domain| at(11., 101., 284., 24.).child(domain)))
            .child(at(11., 131., 284., 24.).child(self.secret.clone()))
            .child(self.check(11., 161., 284., "Allow text clipboard sharing for this session", p, dark, cx))
            .child(self.buttons(129., 215., 188., p, cx))
    }

    /// FilePasswordDialog (Unlock): the hint and error labels word-wrap in their measured
    /// rectangles; the hint MainWindow sets after the dialog was sized does not fit its 64 px
    /// and is clipped as Qt's is.
    fn file_password(&self, hint: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        use crate::qtext::{label_paragraph_clipped, Weight};
        div()
            .size_full()
            .child(at(11., 11., 320., 64.).child(label_paragraph_clipped(hint.to_string(), p.window_text, Weight::Regular).size_full()))
            .child(label(11., 81., 83., 24., "File password", p, false))
            .child(at(100., 81., 231., 24.).child(self.secret.clone()))
            .child(at(11., 111., 320., 16.).child(label_paragraph_clipped(self.error.clone(), p.window_text, Weight::Regular).size_full()))
            .child(self.buttons(165., 251., 133., p, cx))
    }

    /// Without the clipboard check box the dialog takes its minimum width, the line edits'
    /// size hint (178 + 2 × 11, measured), and both labels wrap in it.
    fn rdp_session(&self, endpoint: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let layout = rdp_session_layout(endpoint, cx);
        let w = layout.width - 22.;
        let field = |y: f32, edit: &Entity<LineEdit>| at(11., y, w, 24.).child(edit.clone());
        let hint_y = 11. + layout.endpoint_h + 6.;
        let fields_y = hint_y + layout.hint_h + 6.;
        div()
            .size_full()
            .child(label(11., 11., w, layout.endpoint_h, endpoint, p, true))
            .child(label(11., hint_y, w, layout.hint_h, HINT, p, true))
            .child(field(fields_y, &self.username))
            .children(self.domain.as_ref().map(|domain| field(fields_y + 30., domain)))
            .child(field(fields_y + 60., &self.secret))
            .child(self.buttons(11. + w - 166., 11. + w - 80., fields_y + 90., p, cx))
    }

    fn ssh(&self, endpoint: &str, private_key: bool, p: &Palette, scale: f32, cx: &mut Context<Self>) -> Div {
        // QFormLayout: labels at 11, fields at 104 (219 wide), rows 24 + 6.
        let shift = if private_key { 30. } else { 0. };
        let mut body = div()
            .size_full()
            .child(label(11., 11., 312., 16., endpoint, p, true))
            .child(label(11., 33., 61., 24., "Username", p, false))
            .child(at(104., 33., 219., 24.).child(self.username.clone()))
            .child(label(11., 63., 87., 24., "Authentication", p, false))
            .child(Self::combo(104., 63., 219., if private_key { "Private key" } else { "Password" }, p, scale));
        if let Some(key_path) = &self.key_path {
            body = body.child(label(11., 93., 44., 24., "Key file", p, false)).child(at(104., 93., 219., 24.).child(key_path.clone()));
        }
        let secret_label = if private_key { ("Passphrase", 69.) } else { ("Password", 58.) };
        body.child(label(11., 93. + shift, secret_label.1, 24., secret_label.0, p, false))
            .child(at(104., 93. + shift, 219., 24.).child(self.secret.clone()))
            .child(label(11., 123. + shift, 312., 48., "Credentials are used only for this session. No password, key contents, or passphrase are saved by this dialog.", p, true))
            .child(label(11., 177. + shift, 312., 16., &self.error.clone(), p, true))
            .child(self.buttons(157., 243., 199. + shift, p, cx))
    }

    /// QDialogButtonBox Cancel | OK on macOS, OK the default button.
    fn buttons(&self, cancel_x: f32, ok_x: f32, y: f32, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .absolute()
            .child(push_button("cancel", cancel_x, y, "Cancel", false, true, p).on_click(cx.listener(|this, _, _, cx| this.reject(cx))))
            .child(push_button("ok", ok_x, y, "OK", true, true, p).on_click(cx.listener(|this, _, _, cx| this.accept(cx))))
    }
}

impl Render for CredentialsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((edit, step)) = self.pending_focus.take() {
            let order = self.tab_order();
            if let Some(index) = order.iter().position(|e| e == &edit) {
                let next = &order[(index as i32 + step).rem_euclid(order.len() as i32) as usize];
                let handle = next.read(cx).focus_handle().clone();
                window.focus(&handle, cx);
            }
        }
        let p = *CmTheme::get(cx);
        let dark = cx.global::<CmTheme>().dark;
        let scale = window.scale_factor();
        let body = match self.request.clone() {
            Request::Rdp { endpoint, clipboard_option: true, .. } => self.rdp(&endpoint, &p, dark, cx),
            Request::Rdp { endpoint, .. } => self.rdp_session(&endpoint, &p, cx),
            Request::FilePassword { hint, .. } => self.file_password(&hint, &p, cx),
            Request::Ssh { endpoint, private_key, .. } => self.ssh(&endpoint, private_key, &p, scale, cx),
            Request::Vnc { username, .. } => self.vnc(username, &p, cx),
        };
        div().id("credentials").relative().size_full().bg(p.window).font_family(font::FAMILY).text_size(px(font::SIZE)).child(body)
    }
}

const HINT: &str = "Password is used for this session only. It is not saved.";

struct RdpSessionLayout {
    width: f32,
    endpoint_h: f32,
    hint_h: f32,
    height: f32,
}

/// The in-session RDP prompt's QVBoxLayout: the labels' heights for their wrapped lines,
/// 6 px apart, then the three fields and the button box 30 px apart (measured: 200 × 212 for
/// "RDP gateway 127.0.0.1:34443" on two lines). A word wider than the fields widens it.
fn rdp_session_layout(endpoint: &str, cx: &mut App) -> RdpSessionLayout {
    use crate::qtext::{wrap, Weight, LINE_SPACING};
    let Some(fonts) = crate::qtext::fonts(cx) else {
        return RdpSessionLayout { width: 200., endpoint_h: 16., hint_h: 32., height: 196. };
    };
    let longest = endpoint.split(' ').map(|word| fonts.width(word, Weight::Regular, font::SIZE)).fold(0., f32::max).ceil();
    let inner = longest.max(178.);
    let mut lines = |text: &str| wrap(fonts, text, Weight::Regular, font::SIZE, inner).len().max(1) as f32 * LINE_SPACING;
    let (endpoint_h, hint_h) = (lines(endpoint), lines(HINT));
    let height = 11. + endpoint_h + 6. + hint_h + 6. + 90. + 24. + 11.;
    RdpSessionLayout { width: inner + 22., endpoint_h, hint_h, height }
}

struct VncLayout {
    username_y: Option<f32>,
    password_y: f32,
    label_y: f32,
    label_h: f32,
    height: f32,
}

/// The open prompt, so the parity driver and the main window can reach it.
#[derive(Default)]
pub struct CredentialsWindow(pub Option<(AnyWindowHandle, Entity<CredentialsDialog>)>);

impl Global for CredentialsWindow {}

pub fn current(cx: &App) -> Option<(AnyWindowHandle, Entity<CredentialsDialog>)> {
    cx.try_global::<CredentialsWindow>().and_then(|w| w.0.clone())
}

/// Opens the prompt centered over `main`. Qt opens it window-modal (QDialog::open, no
/// Qt::Sheet), as a frameless window placed by QDialog::adjustPosition. Measured in the Qt
/// app (1129 × 603 main window): the 334 × 264 SSH prompt at +398,+169 and the 306 × 223
/// RDP prompt at +412,+190, so odd horizontal remainders round right and vertical ones up.
pub fn open(main: Bounds<Pixels>, request: Request, parity: bool, cx: &mut App) -> Option<Entity<CredentialsDialog>> {
    close(cx);
    let entity = cx.new(|cx| CredentialsDialog::new(request, cx));
    let (w, h) = entity.update(cx, |dialog, cx| dialog.size(cx));
    let dx = ((f32::from(main.size.width) - w + 1.) / 2.).floor();
    let dy = ((f32::from(main.size.height) - h) / 2.).floor();
    let origin = point(main.origin.x + px(dx), main.origin.y + px(dy));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: size(px(w), px(h)) })),
        titlebar: None,
        is_resizable: false,
        is_minimizable: false,
        focus: !parity,
        show: !parity,
        ..Default::default()
    };
    let view = entity.clone();
    let handle = gpui_kit::open_window(options, cx, move |_, _| view).ok()?.0;
    let focus = entity.read(cx).initial_focus(cx);
    let _ = handle.update(cx, |_, window, cx| window.focus(&focus, cx));
    cx.set_global(CredentialsWindow(Some((handle, entity.clone()))));
    Some(entity)
}

pub fn close(cx: &mut App) {
    if let Some((handle, _)) = current(cx) {
        cx.set_global(CredentialsWindow(None));
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// The VNC prompt (SessionPane: `dialog->show(); raise(); activateWindow()`), owned by its
/// session rather than the main window: an application-modal dialog with a title bar and
/// only a close button. QDialog::adjustPosition placed it, measured against a 1129 × 603
/// main window, with its frame at +390,+223: centered as if the dialog were 348 × 92 with
/// a 32 px title bar (the size before its layout settles).
pub fn open_vnc(main: Bounds<Pixels>, request: Request, parity: bool, cx: &mut App) -> Option<(AnyWindowHandle, Entity<CredentialsDialog>)> {
    let entity = cx.new(|cx| CredentialsDialog::new(request, cx));
    let (w, h) = entity.update(cx, |dialog, cx| dialog.size(cx));
    let title = entity.read(cx).title();
    let x = (f32::from(main.size.width) / 2.).floor() - ((w + 20.) / 2.).floor();
    let y = (f32::from(main.size.height) / 2.).floor() - ((h + 16.) / 2.).floor() - 32.;
    let options = WindowOptions {
        // GPUI places the frame's top-left at the origin and sizes the content.
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: main.origin + point(px(x), px(y)), size: size(px(w), px(h)) })),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: false, traffic_light_position: None }),
        is_resizable: false,
        is_minimizable: false,
        focus: !parity,
        show: !parity,
        ..Default::default()
    };
    let view = entity.clone();
    let handle = gpui_kit::open_window(options, cx, move |_, _| view).ok()?.0;
    // SetFixedSize: the window follows the layout when the error label shows.
    let resize = cx.observe(&entity, move |dialog, cx| {
        let (w, h) = dialog.update(cx, |dialog, cx| dialog.size(cx));
        let _ = handle.update(cx, |_, window, _| {
            if window.viewport_size() != size(px(w), px(h)) {
                window.resize(size(px(w), px(h)));
            }
        });
    });
    entity.update(cx, |dialog, _| dialog._events.push(resize));
    let focus = entity.read(cx).initial_focus(cx);
    let dialog = entity.clone();
    let _ = handle.update(cx, |_, window, cx| {
        window.focus(&focus, cx);
        // The title bar's close button is Cancel (QDialog::reject); the owner closes the window.
        window.on_window_should_close(cx, move |_, cx| {
            dialog.update(cx, |dialog, cx| dialog.reject(cx));
            false
        });
    });
    Some((handle, entity))
}

pub fn close_window(handle: AnyWindowHandle, cx: &mut App) {
    let _ = handle.update(cx, |_, window, _| window.remove_window());
}
