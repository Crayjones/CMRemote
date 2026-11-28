//! The credentials prompts shown before a session connects:
//! * RDP: `app/Credentials.cpp` (PromptCredentialProvider, `ui/CredentialsDialog.ui`);
//! * SSH: `app/SshCredentialsDialog.cpp` (`ui/SshCredentialsDialog.ui`).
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
    Rdp { endpoint: String, username: String, domain: String },
    Ssh { endpoint: String, username: String, private_key: bool, key_path: String },
}

/// The accepted answer. Secrets are plain strings for the session's lifetime.
pub enum Answer {
    Rdp { username: String, domain: String, password: String },
    Ssh { username: String, private_key: bool, key_path: String, secret: String },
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
        };
        let mut this = Self { request, username, domain, key_path, secret, clipboard: false, error: String::new(), pending_focus: None, _events: Vec::new() };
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
        let mut order = vec![self.username.clone(), self.secret.clone()];
        order.extend(self.domain.clone());
        order.extend(self.key_path.clone());
        order
    }

    /// The first focus: Username when it is editable and empty, else the password.
    pub fn initial_focus(&self, cx: &App) -> FocusHandle {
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
                Answer::Rdp { username, domain, password: secret }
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

    /// The parity driver's `dialog-password`: what typing into the password field does.
    pub fn set_secret(&mut self, secret: &str, cx: &mut Context<Self>) {
        let secret = secret.to_string();
        self.secret.update(cx, |edit, cx| edit.set_text(secret, cx));
    }

    pub fn size(&self) -> (f32, f32) {
        match &self.request {
            Request::Rdp { .. } => (306., 223.),
            Request::Ssh { private_key: false, .. } => (334., 234.),
            Request::Ssh { private_key: true, .. } => (334., 264.),
        }
    }

    /// The QDialog class name the parity driver's `grab` uses for this prompt.
    pub fn class(&self) -> &'static str {
        match &self.request {
            Request::Rdp { .. } => "QDialog",
            Request::Ssh { .. } => "SshCredentialsDialog",
        }
    }

    /// The Qt dialog's windowTitle.
    pub fn title(&self) -> &'static str {
        match &self.request {
            Request::Rdp { .. } => "RDP session credentials",
            Request::Ssh { .. } => "SSH credentials",
        }
    }

    /// "Allow text clipboard sharing for this session". Session clipboard sharing is
    /// not ported yet, so the choice is shown but not used.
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
            .child(label(11., 33., 284., 32., "Password is used for this session only. It is not saved.", p, true))
            .child(at(11., 71., 284., 24.).child(self.username.clone()))
            .children(self.domain.clone().map(|domain| at(11., 101., 284., 24.).child(domain)))
            .child(at(11., 131., 284., 24.).child(self.secret.clone()))
            .child(self.check(11., 161., 284., "Allow text clipboard sharing for this session", p, dark, cx))
            .child(self.buttons(129., 215., 188., p, cx))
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
            Request::Rdp { endpoint, .. } => self.rdp(&endpoint, &p, dark, cx),
            Request::Ssh { endpoint, private_key, .. } => self.ssh(&endpoint, private_key, &p, scale, cx),
        };
        div().id("credentials").relative().size_full().bg(p.window).font_family(font::FAMILY).text_size(px(font::SIZE)).child(body)
    }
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
    let (w, h) = entity.read(cx).size();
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
