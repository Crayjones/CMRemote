//! RDP and VNC sessions for the GPUI port, with no UI dependency.
//!
//! Each [`Session`] runs its protocol loop on a dedicated thread inside the
//! unchanged protocol library (FreeRDP 3 / LibVNCClient, through `shim/`).
//! Damaged regions are copied into a shared [`Framebuffer`]; the UI is woken
//! once per batch through the `on_frame` callback (coalesced, so a slow UI
//! never queues more than one wake-up) and reads the latest pixels when it
//! next paints. Input is queued and sent from the session thread.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

pub mod certificates;
pub mod clipboard;
pub use certificates::{verify_certificate, Certificate, CertificateReview, CertificateTrust, VncTrust};
pub use clipboard::{ClipboardControl, ClipboardDelivery, ClipboardStamp};

mod ffi {
    use super::*;
    #[repr(C)]
    pub struct Sink {
        pub user: *mut c_void,
        pub frame: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, c_int, c_int, c_int, c_int, c_int, c_int)>,
        pub state: Option<unsafe extern "C" fn(*mut c_void, c_int, *const c_char)>,
        pub clipboard: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int)>,
        pub notice: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
        pub resizable: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
        pub cursor: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, *const u8)>,
        pub rdp_clipboard: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, ClipboardStamp)>,
        pub relative_pointer: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
        pub pointer_position: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int)>,
    }
    #[repr(C)]
    pub struct Der {
        pub bytes: *const u8,
        pub length: c_int,
    }
    #[repr(C)]
    pub struct Certificate {
        pub subject: *mut c_char,
        pub issuer: *mut c_char,
        pub not_before: i64,
        pub not_after: i64,
        pub sha256: [u8; 32],
        pub authority: c_int,
    }
    impl Default for Certificate {
        fn default() -> Self {
            Self { subject: std::ptr::null_mut(), issuer: std::ptr::null_mut(), not_before: -1, not_after: -1, sha256: [0; 32], authority: 0 }
        }
    }
    #[repr(C)]
    pub struct ReviewInfo {
        pub leaf: *mut u8,
        pub leaf_length: c_int,
        pub previous: *mut u8,
        pub previous_length: c_int,
        pub reason: *mut c_char,
    }
    /// `cmr_rdp_config` (remote_shim.h).
    #[repr(C)]
    pub struct RdpConfig {
        pub host: *const c_char,
        pub port: c_int,
        pub username: *const c_char,
        pub domain: *const c_char,
        pub password: *const c_char,
        pub width: c_int,
        pub height: c_int,
        pub config_dir: *const c_char,
        pub color_depth: c_int,
        pub console_session: c_int,
        pub cache_bitmaps: c_int,
        pub wallpaper: c_int,
        pub themes: c_int,
        pub font_smoothing: c_int,
        pub dynamic_resize: c_int,
        pub security_protocol: *const c_char,
        pub server_auth: *const c_char,
        pub use_credssp: c_int,
        pub idle_minutes: c_int,
        pub load_balance_info: *const c_char,
        pub gateway_usage: *const c_char,
        pub gateway_host: *const c_char,
        pub gateway_port: c_int,
        pub gateway_username: *const c_char,
        pub gateway_domain: *const c_char,
        pub gateway_credentials: *const c_char,
        pub sound: *const c_char,
        pub shared_folder: *const c_char,
        pub gfx: c_int,
    }
    #[repr(C)]
    pub struct Rdp(c_void);
    #[repr(C)]
    pub struct Vnc(c_void);
    extern "C" {
        pub fn cmr_rdp_new(config: *const RdpConfig, sink: Sink) -> *mut Rdp;
        pub fn cmr_rdp_run(s: *mut Rdp) -> c_int;
        pub fn cmr_rdp_stop(s: *mut Rdp);
        pub fn cmr_rdp_credentials(s: *mut Rdp, username: *const c_char, domain: *const c_char, password: *const c_char) -> c_int;
        pub fn cmr_rdp_mouse(s: *mut Rdp, flags: u16, x: u16, y: u16) -> c_int;
        pub fn cmr_rdp_rel_mouse(s: *mut Rdp, flags: u16, dx: i16, dy: i16) -> c_int;
        pub fn cmr_rdp_key(s: *mut Rdp, down: c_int, scancode: u16, repeat: c_int) -> c_int;
        pub fn cmr_rdp_unicode(s: *mut Rdp, code_unit: u16) -> c_int;
        pub fn cmr_rdp_resize(s: *mut Rdp, width: c_int, height: c_int) -> c_int;
        pub fn cmr_rdp_clipboard_control(s: *mut Rdp, enabled: c_int, focused: c_int, stamp: ClipboardStamp) -> c_int;
        pub fn cmr_rdp_clipboard_text(s: *mut Rdp, utf16: *const u8, length: c_int, stamp: ClipboardStamp) -> c_int;
        pub fn cmr_rdp_free(s: *mut Rdp);
        pub fn cmr_vnc_new(host: *const c_char, port: c_int, username: *const c_char, password: *const c_char, sink: Sink) -> *mut Vnc;
        pub fn cmr_vnc_run(s: *mut Vnc) -> c_int;
        pub fn cmr_vnc_stop(s: *mut Vnc);
        pub fn cmr_vnc_pointer(s: *mut Vnc, x: c_int, y: c_int, buttons: c_int) -> c_int;
        pub fn cmr_vnc_key(s: *mut Vnc, down: c_int, keysym: u32) -> c_int;
        pub fn cmr_vnc_clipboard(s: *mut Vnc, latin1: *const c_char, length: c_int) -> c_int;
        pub fn cmr_vnc_resize(s: *mut Vnc, width: c_int, height: c_int) -> c_int;
        pub fn cmr_vnc_credentials(s: *mut Vnc, username: *const c_char, password: *const c_char) -> c_int;
        pub fn cmr_vnc_cancel_credentials(s: *mut Vnc) -> c_int;
        pub fn cmr_vnc_prompt(s: *mut Vnc, username: *mut c_char, size: c_int, saved_password: *mut c_int) -> c_int;
        pub fn cmr_vnc_free(s: *mut Vnc);
        pub fn cmr_vnc_set_trust(s: *mut Vnc, authorities: *const Der, count: c_int, pinned: *const Der) -> c_int;
        pub fn cmr_vnc_review(s: *mut Vnc, out: *mut ReviewInfo) -> c_int;
        pub fn cmr_vnc_review_free(review: *mut ReviewInfo);
        pub fn cmr_vnc_trust_certificate(s: *mut Vnc, trust: c_int) -> c_int;
        pub fn cmr_vnc_identity(s: *mut Vnc, out: *mut c_char, size: c_int) -> c_int;
        pub fn cmr_x509_describe(der: *const u8, length: c_int, out: *mut Certificate) -> c_int;
        pub fn cmr_certificate_free(certificate: *mut Certificate);
        pub fn cmr_x509_verify(
            host: *const c_char,
            leaf: *const Der,
            chain: *const Der,
            chain_count: c_int,
            authorities: *const Der,
            authority_count: c_int,
            reason: *mut c_char,
            size: c_int,
        ) -> c_int;
        pub fn cmr_x509_read(bytes: *const u8, length: c_int, visit: unsafe extern "C" fn(*mut c_void, *const u8, c_int), user: *mut c_void) -> c_int;
    }
}

/// Connection state reported by the protocol thread, with the session pane's text
/// (SessionPane's status label: VncWorker and RdpWorker details).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    Connecting(String),
    Connected,
    Disconnected(String),
    Failed(String),
    /// VNC: the server asked for credentials that weren't saved. The handshake waits
    /// for [`Session::credentials`] or [`Session::cancel_credentials`].
    CredentialsRequired(CredentialRequest),
    /// VNC: the server certificate could not be verified; the TLS handshake waits for
    /// [`Session::trust_certificate`] (VncWorker::Phase::CertificateReview).
    CertificateReview,
}

impl SessionState {
    /// The status text Qt's SessionPane shows for this state (hidden when connected).
    pub fn detail(&self) -> &str {
        match self {
            SessionState::Connecting(text) | SessionState::Disconnected(text) | SessionState::Failed(text) => text,
            SessionState::Connected => "",
            SessionState::CertificateReview => "VNC — review the server certificate",
            SessionState::CredentialsRequired(request) => {
                if request.username { "VNC — username and password required" } else { "VNC — password required" }
            }
        }
    }
}

/// VncCredentialsRequest: what the VNC prompt asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialRequest {
    /// VeNCrypt Plain types also ask for a username.
    pub username: bool,
    pub initial_username: String,
    /// An empty password field uses the saved password.
    pub saved_password: bool,
}

/// The server's pointer (RdpCursor / VNC cursor shape).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteCursor {
    /// The local default cursor (Pointer_SetDefault).
    Default,
    /// No cursor (Pointer_SetNull).
    Hidden,
    Bitmap(Cursor),
}

/// A server cursor: straight-alpha BGRA pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub hot: (u32, u32),
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Everything but frames, delivered in order from the protocol thread.
#[derive(Clone, Debug)]
pub enum SessionEvent {
    State(SessionState),
    /// A notice for the notification area (VncWorker::securityWarning).
    Notice(String),
    /// Remote clipboard text.
    Clipboard(ClipboardDelivery),
    /// Whether the server accepts desktop resize requests.
    Resizable(bool),
    /// The server cursor changed.
    Cursor(RemoteCursor),
    /// RDP: whether the server takes relative mouse input (RdpWorker::relativePointerAvailable).
    RelativePointer(bool),
    /// RDP: the server moved the pointer, in desktop pixels (RdpWorker::remotePointerMoved).
    PointerPosition(u32, u32),
    /// RDP: FreeRDP asks for a missing username or password (RdpWorker::credentialsRequired);
    /// answer with [`Session::rdp_credentials`]. The connection waits until then.
    RdpCredentials(RdpCredentialRequest),
}

/// What RdpWorker::credentialsRequired asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RdpCredentialRequest {
    /// The RD Gateway (else the server).
    pub gateway: bool,
    /// host:port, IPv6 hosts in brackets.
    pub endpoint: String,
    pub username: String,
    pub domain: String,
}

/// Why [`Session::credentials`] did not deliver an answer (VncWorker::credentials's texts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialsError {
    NotWaiting,
    InvalidPassword,
    PasswordNeeded,
    UsernameNeeded,
}

impl std::fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CredentialsError::NotWaiting => "VNC credentials could not be delivered",
            CredentialsError::InvalidPassword => "VNC passwords must be 1–4096 bytes without NUL characters.",
            CredentialsError::PasswordNeeded => "Enter the VNC password.",
            CredentialsError::UsernameNeeded => "Enter the VNC username.",
        })
    }
}

/// The remote desktop's pixels: tightly packed BGRA, alpha forced opaque.
#[derive(Default)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// Bumped on every update, so a renderer can skip unchanged frames.
    generation: u64,
    /// Union of damage since the renderer last called [`Framebuffer::take_damage`], in desktop pixels.
    damage: Option<[u32; 4]>,
}

impl Framebuffer {
    pub fn width(&self) -> u32 { self.width }
    pub fn height(&self) -> u32 { self.height }
    pub fn pixels(&self) -> &[u8] { &self.pixels }
    pub fn generation(&self) -> u64 { self.generation }
    pub fn take_damage(&mut self) -> Option<[u32; 4]> { self.damage.take() }

    fn apply(&mut self, data: &[u8], width: u32, height: u32, stride: usize, rect: [u32; 4]) {
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            self.pixels = vec![0; width as usize * height as usize * 4];
            self.damage = Some([0, 0, width, height]);
            return self.copy(data, stride, [0, 0, width, height]);
        }
        self.copy(data, stride, rect);
        self.damage = Some(match self.damage {
            None => rect,
            Some([x, y, w, h]) => {
                let (l, t) = (x.min(rect[0]), y.min(rect[1]));
                let (r, b) = ((x + w).max(rect[0] + rect[2]), (y + h).max(rect[1] + rect[3]));
                [l, t, r - l, b - t]
            }
        });
    }

    fn copy(&mut self, data: &[u8], stride: usize, [x, y, w, h]: [u32; 4]) {
        let row_bytes = self.width as usize * 4;
        for row in y..y + h {
            let source = &data[row as usize * stride + x as usize * 4..][..w as usize * 4];
            let target = &mut self.pixels[row as usize * row_bytes + x as usize * 4..][..w as usize * 4];
            target.copy_from_slice(source);
            // LibVNCClient leaves the padding byte at 0; GPUI treats it as alpha.
            for alpha in target.iter_mut().skip(3).step_by(4) {
                *alpha = 0xff;
            }
        }
        self.generation += 1;
    }
}

/// Measurements for Phase 7: callback count and protocol-side copy time.
#[derive(Default)]
pub struct SessionStats {
    pub frames: AtomicU64,
    pub copy_nanos: AtomicU64,
    pub bytes: AtomicU64,
}

struct Shared {
    framebuffer: Mutex<Framebuffer>,
    state: Mutex<SessionState>,
    wake_pending: AtomicBool,
    on_frame: Box<dyn Fn() + Send + Sync>,
    on_event: Box<dyn Fn(SessionEvent) + Send + Sync>,
    stats: SessionStats,
    /// Set once the protocol object exists, so the state callback can read the prompt.
    vnc: std::sync::atomic::AtomicPtr<ffi::Vnc>,
    /// VncWorker::clipboard_: the latest ClipboardControl (VNC filters on it here).
    clipboard: Mutex<ClipboardControl>,
}

unsafe extern "C" fn frame_callback(user: *mut c_void, data: *const u8, width: c_int, height: c_int, stride: c_int,
                                    x: c_int, y: c_int, w: c_int, h: c_int) {
    let shared = unsafe { &*(user as *const Shared) };
    if data.is_null() || width <= 0 || height <= 0 || stride < width * 4 {
        return;
    }
    // Clamp the damaged rectangle to the framebuffer; servers may report edges outside it.
    let (x0, y0) = (x.clamp(0, width), y.clamp(0, height));
    let (x1, y1) = ((x + w).clamp(0, width), (y + h).clamp(0, height));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let begin = Instant::now();
    let data = unsafe { std::slice::from_raw_parts(data, stride as usize * height as usize) };
    let rect = [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32];
    shared.framebuffer.lock().unwrap().apply(data, width as u32, height as u32, stride as usize, rect);
    shared.stats.frames.fetch_add(1, Ordering::Relaxed);
    shared.stats.bytes.fetch_add(rect[2] as u64 * rect[3] as u64 * 4, Ordering::Relaxed);
    shared.stats.copy_nanos.fetch_add(begin.elapsed().as_nanos() as u64, Ordering::Relaxed);
    if !shared.wake_pending.swap(true, Ordering::AcqRel) {
        (shared.on_frame)();
    }
}

fn c_text(text: *const c_char) -> String {
    if text.is_null() { String::new() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned() }
}

unsafe extern "C" fn state_callback(user: *mut c_void, state: c_int, message: *const c_char) {
    let shared = unsafe { &*(user as *const Shared) };
    let message = c_text(message);
    if state == 7 {
        let mut parts = message.split('\u{1f}').map(str::to_string);
        let mut next = || parts.next().unwrap_or_default();
        let request = RdpCredentialRequest { gateway: next() == "1", endpoint: next(), username: next(), domain: next() };
        (shared.on_event)(SessionEvent::RdpCredentials(request));
        return;
    }
    let state = match state {
        0 => SessionState::Connecting(message),
        1 => SessionState::Connected,
        2 => SessionState::Disconnected(message),
        6 => SessionState::CertificateReview,
        4 | 5 => {
            let raw = shared.vnc.load(Ordering::Acquire);
            let mut username = vec![0 as c_char; 4100];
            let mut saved = 0;
            if !raw.is_null() {
                unsafe { ffi::cmr_vnc_prompt(raw, username.as_mut_ptr(), username.len() as c_int, &mut saved) };
            }
            SessionState::CredentialsRequired(CredentialRequest {
                username: state == 5,
                initial_username: c_text(username.as_ptr()),
                saved_password: saved != 0,
            })
        }
        _ => SessionState::Failed(message),
    };
    *shared.state.lock().unwrap() = state.clone();
    (shared.on_event)(SessionEvent::State(state));
}

unsafe extern "C" fn clipboard_callback(user: *mut c_void, text: *const c_char, length: c_int) {
    let shared = unsafe { &*(user as *const Shared) };
    if text.is_null() || length < 0 { return; }
    // Classic RFB cut text is ISO 8859-1.
    let bytes = unsafe { std::slice::from_raw_parts(text as *const u8, length as usize) };
    // VncWorker::gotCutText ignores more than 1 MiB.
    if bytes.len() > 1 << 20 || !shared.clipboard.lock().unwrap().enabled { return; }
    let text = bytes.iter().map(|&b| b as char).collect();
    (shared.on_event)(SessionEvent::Clipboard(ClipboardDelivery { text, stamp: None }));
}

unsafe extern "C" fn rdp_clipboard_callback(user: *mut c_void, utf16: *const u8, length: c_int, stamp: ClipboardStamp) {
    let shared = unsafe { &*(user as *const Shared) };
    let bytes = if utf16.is_null() || length <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(utf16, length as usize) } };
    // ClipboardProtocol::response delivers only text decodeClipboardText accepts.
    if let Some(text) = clipboard::decode_text(bytes) {
        (shared.on_event)(SessionEvent::Clipboard(ClipboardDelivery { text, stamp: Some(stamp) }));
    }
}

unsafe extern "C" fn notice_callback(user: *mut c_void, message: *const c_char) {
    let shared = unsafe { &*(user as *const Shared) };
    (shared.on_event)(SessionEvent::Notice(c_text(message)));
}

unsafe extern "C" fn resizable_callback(user: *mut c_void, resizable: c_int) {
    let shared = unsafe { &*(user as *const Shared) };
    (shared.on_event)(SessionEvent::Resizable(resizable != 0));
}

unsafe extern "C" fn relative_pointer_callback(user: *mut c_void, available: c_int) {
    let shared = unsafe { &*(user as *const Shared) };
    (shared.on_event)(SessionEvent::RelativePointer(available != 0));
}

unsafe extern "C" fn pointer_position_callback(user: *mut c_void, x: c_int, y: c_int) {
    let shared = unsafe { &*(user as *const Shared) };
    (shared.on_event)(SessionEvent::PointerPosition(x.max(0) as u32, y.max(0) as u32));
}

unsafe extern "C" fn cursor_callback(user: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int, bgra: *const u8) {
    let shared = unsafe { &*(user as *const Shared) };
    let cursor = if w < 0 {
        RemoteCursor::Default
    } else if w == 0 || h <= 0 || bgra.is_null() {
        RemoteCursor::Hidden
    } else {
        RemoteCursor::Bitmap(Cursor {
            hot: (x.max(0) as u32, y.max(0) as u32),
            width: w as u32,
            height: h as u32,
            bgra: unsafe { std::slice::from_raw_parts(bgra, w as usize * h as usize * 4) }.to_vec(),
        })
    };
    (shared.on_event)(SessionEvent::Cursor(cursor));
}

enum Handle {
    Rdp(*mut ffi::Rdp),
    Vnc(*mut ffi::Vnc),
}
// The shim's stop/input functions are thread-safe; run happens on our thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// A profile's RDP settings (app/RdpTarget.h `RdpOptions`, Rust model names), with
/// Qt's defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RdpOptions {
    pub resolution: String,
    pub automatic_resize: bool,
    pub color_depth: u8,
    pub console_session: bool,
    pub cache_bitmaps: bool,
    pub wallpaper: bool,
    pub themes: bool,
    pub font_smoothing: bool,
    pub security_protocol: String,
    pub server_auth: String,
    pub use_credssp: bool,
    pub idle_minutes: u16,
    pub load_balance_info: String,
    pub gateway_usage: String,
    pub gateway_host: String,
    pub gateway_port: u16,
    pub gateway_username: String,
    pub gateway_domain: String,
    pub gateway_credentials: String,
    pub sound: String,
    pub clipboard: bool,
    pub shared_folder: String,
}

impl Default for RdpOptions {
    fn default() -> Self {
        Self {
            resolution: "1024x768".into(),
            automatic_resize: true,
            color_depth: 32,
            console_session: false,
            cache_bitmaps: false,
            wallpaper: true,
            themes: true,
            font_smoothing: true,
            security_protocol: "auto".into(),
            server_auth: "warn".into(),
            use_credssp: true,
            idle_minutes: 0,
            load_balance_info: String::new(),
            gateway_usage: "never".into(),
            gateway_host: String::new(),
            gateway_port: 443,
            gateway_username: String::new(),
            gateway_domain: String::new(),
            gateway_credentials: "same".into(),
            sound: "local".into(),
            clipboard: false,
            shared_folder: String::new(),
        }
    }
}

impl RdpOptions {
    pub fn gateway_enabled(&self) -> bool {
        self.gateway_usage != "never"
    }

    /// mRemoteNG SmartSize scales a screen-sized desktop and never resizes the session.
    pub fn dynamic_resize(&self) -> bool {
        self.automatic_resize && self.resolution != "smart_size"
    }

    /// `RdpOptions::initialSize`: the panel for "fit", the screen for SmartSize and
    /// Fullscreen (like mRemoteNG), else the fixed resolution.
    pub fn initial_size(&self, panel: (u32, u32), screen: Option<(u32, u32)>) -> (u32, u32) {
        match self.resolution.as_str() {
            "fit" => (panel.0.clamp(200, 4096), panel.1.clamp(200, 4096)),
            "smart_size" | "fullscreen" => {
                let size = screen.filter(|s| s.0 > 0 && s.1 > 0).unwrap_or(panel);
                (size.0.clamp(200, 8192), size.1.clamp(200, 8192))
            }
            fixed => fixed
                .split_once('x')
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                .unwrap_or((1024, 768)),
        }
    }
}

/// What to connect to. Passwords are wiped from the shim after use.
pub enum Target {
    /// `config_dir` holds FreeRDP's own state; Qt uses `<app data>/freerdp`. `width` ×
    /// `height` is the initial desktop ([`RdpOptions::initial_size`]); `gfx` selects
    /// RdpGraphicsPolicy::Gfx (Qt's default).
    Rdp { host: String, port: u16, username: String, domain: String, password: String, options: RdpOptions,
          width: u32, height: u32, config_dir: String, gfx: bool },
    /// An empty password asks through [`SessionState::CredentialsRequired`] when the server wants one.
    Vnc { host: String, port: u16, username: String, password: String, trust: VncTrust },
}

/// A running remote desktop session.
pub struct Session {
    handle: Arc<Handle>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// Starts connecting on a new thread. `on_frame` runs on the protocol thread
    /// at most once per [`Session::frame_consumed`]; `on_event` runs on it too.
    pub fn start(target: Target, on_frame: impl Fn() + Send + Sync + 'static,
                 on_event: impl Fn(SessionEvent) + Send + Sync + 'static) -> Result<Self, String> {
        // SessionPane's first status text: the protocol and " — connecting".
        let connecting = match &target { Target::Rdp { .. } => "RDP — connecting", Target::Vnc { .. } => "VNC — connecting" };
        let shared = Arc::new(Shared {
            framebuffer: Mutex::new(Framebuffer::default()),
            state: Mutex::new(SessionState::Connecting(connecting.into())),
            wake_pending: AtomicBool::new(false),
            on_frame: Box::new(on_frame),
            on_event: Box::new(on_event),
            stats: SessionStats::default(),
            vnc: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            clipboard: Mutex::new(ClipboardControl::default()),
        });
        let sink = ffi::Sink {
            user: Arc::as_ptr(&shared) as *mut c_void,
            frame: Some(frame_callback),
            state: Some(state_callback),
            clipboard: Some(clipboard_callback),
            notice: Some(notice_callback),
            resizable: Some(resizable_callback),
            cursor: Some(cursor_callback),
            rdp_clipboard: Some(rdp_clipboard_callback),
            relative_pointer: Some(relative_pointer_callback),
            pointer_position: Some(pointer_position_callback),
        };
        let text = |s: &str| CString::new(s).map_err(|_| "text contains NUL".to_string());
        let handle = match &target {
            Target::Rdp { host, port, username, domain, password, options: o, width, height, config_dir, gfx } => {
                std::fs::create_dir_all(config_dir).map_err(|e| format!("{config_dir}: {e}"))?;
                let strings = [host, username, domain, password, config_dir, &o.security_protocol, &o.server_auth, &o.load_balance_info,
                    &o.gateway_usage, &o.gateway_host, &o.gateway_username, &o.gateway_domain, &o.gateway_credentials, &o.sound,
                    &o.shared_folder]
                    .map(|s| text(s));
                let mut owned = Vec::with_capacity(strings.len());
                for s in strings {
                    owned.push(s?);
                }
                let config = ffi::RdpConfig {
                    host: owned[0].as_ptr(),
                    port: *port as c_int,
                    username: owned[1].as_ptr(),
                    domain: owned[2].as_ptr(),
                    password: owned[3].as_ptr(),
                    width: *width as c_int,
                    height: *height as c_int,
                    config_dir: owned[4].as_ptr(),
                    color_depth: o.color_depth as c_int,
                    console_session: o.console_session as c_int,
                    cache_bitmaps: o.cache_bitmaps as c_int,
                    wallpaper: o.wallpaper as c_int,
                    themes: o.themes as c_int,
                    font_smoothing: o.font_smoothing as c_int,
                    dynamic_resize: o.dynamic_resize() as c_int,
                    security_protocol: owned[5].as_ptr(),
                    server_auth: owned[6].as_ptr(),
                    use_credssp: o.use_credssp as c_int,
                    idle_minutes: o.idle_minutes as c_int,
                    load_balance_info: owned[7].as_ptr(),
                    gateway_usage: owned[8].as_ptr(),
                    gateway_host: owned[9].as_ptr(),
                    gateway_port: o.gateway_port as c_int,
                    gateway_username: owned[10].as_ptr(),
                    gateway_domain: owned[11].as_ptr(),
                    gateway_credentials: owned[12].as_ptr(),
                    sound: owned[13].as_ptr(),
                    shared_folder: owned[14].as_ptr(),
                    gfx: *gfx as c_int,
                };
                let raw = unsafe { ffi::cmr_rdp_new(&config, sink) };
                // The shim copied the password; wipe this copy.
                let mut secret = owned.swap_remove(3).into_bytes();
                secret.iter_mut().for_each(|b| *b = 0);
                if raw.is_null() { return Err("cannot create RDP session".into()); }
                Handle::Rdp(raw)
            }
            Target::Vnc { host, port, username, password, trust } => {
                let raw = unsafe {
                    ffi::cmr_vnc_new(text(host)?.as_ptr(), *port as c_int, text(username)?.as_ptr(), text(password)?.as_ptr(), sink)
                };
                if raw.is_null() { return Err("The VNC worker could not start.".into()); }
                let authorities: Vec<ffi::Der> = trust.authorities.iter().map(|der| ffi::Der { bytes: der.as_ptr(), length: der.len() as c_int }).collect();
                let pinned = trust.pinned.as_ref().map(|der| ffi::Der { bytes: der.as_ptr(), length: der.len() as c_int });
                unsafe {
                    ffi::cmr_vnc_set_trust(raw, authorities.as_ptr(), authorities.len() as c_int, pinned.as_ref().map_or(std::ptr::null(), |p| p as *const _))
                };
                shared.vnc.store(raw, Ordering::Release);
                Handle::Vnc(raw)
            }
        };
        let handle = Arc::new(handle);
        let run = handle.clone();
        let keep = shared.clone(); // the sink's user pointer must outlive the thread
        let thread = std::thread::Builder::new()
            .name("cmremote-session".into())
            .spawn(move || {
                match &*run {
                    Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_run(*raw); },
                    Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_run(*raw); },
                }
                drop(keep);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { handle, shared, thread: Some(thread) })
    }

    /// Locks the framebuffer for painting.
    pub fn framebuffer(&self) -> std::sync::MutexGuard<'_, Framebuffer> {
        self.shared.framebuffer.lock().unwrap()
    }

    /// Call after reading a frame so the next update wakes the UI again.
    pub fn frame_consumed(&self) {
        self.shared.wake_pending.store(false, Ordering::Release);
    }

    pub fn state(&self) -> SessionState { self.shared.state.lock().unwrap().clone() }
    pub fn stats(&self) -> &SessionStats { &self.shared.stats }

    /// Pointer input in desktop pixels. `buttons`: bit 0 left, 1 middle, 2 right.
    /// `wheel` is in notches (positive = away from the user).
    pub fn pointer(&self, x: u32, y: u32, buttons: u8, previous: u8, wheel: i32) {
        match *self.handle {
            Handle::Rdp(raw) => {
                const MOVE: u16 = 0x0800; const DOWN: u16 = 0x8000; const WHEEL: u16 = 0x0200; const NEGATIVE: u16 = 0x0100;
                let (x, y) = (x.min(0x7fff) as u16, y.min(0x7fff) as u16);
                let changed = buttons ^ previous;
                if changed == 0 && wheel == 0 { unsafe { ffi::cmr_rdp_mouse(raw, MOVE, x, y) }; }
                for (bit, flag) in [(1u8, 0x1000u16), (4, 0x2000), (2, 0x4000)] {
                    if changed & bit != 0 {
                        unsafe { ffi::cmr_rdp_mouse(raw, flag | if buttons & bit != 0 { DOWN } else { 0 }, x, y) };
                    }
                }
                if wheel != 0 {
                    let flags = if wheel > 0 { WHEEL | 0x0078 } else { WHEEL | NEGATIVE | 0x0088 };
                    for _ in 0..wheel.unsigned_abs().min(10) { unsafe { ffi::cmr_rdp_mouse(raw, flags, x, y) }; }
                }
            }
            Handle::Vnc(raw) => {
                // RFB uses the same bit order: left, middle, right.
                let mask = buttons & 7;
                unsafe { ffi::cmr_vnc_pointer(raw, x as c_int, y as c_int, mask as c_int); }
                if wheel != 0 {
                    let bit = if wheel > 0 { 8 } else { 16 };
                    for _ in 0..wheel.unsigned_abs().min(10) {
                        unsafe {
                            ffi::cmr_vnc_pointer(raw, x as c_int, y as c_int, (mask | bit) as c_int);
                            ffi::cmr_vnc_pointer(raw, x as c_int, y as c_int, mask as c_int);
                        }
                    }
                }
            }
        }
    }

    /// The certificate under review ([`SessionState::CertificateReview`]).
    pub fn certificate_review(&self) -> Option<CertificateReview> {
        let Handle::Vnc(raw) = *self.handle else { return None };
        let mut info = ffi::ReviewInfo { leaf: std::ptr::null_mut(), leaf_length: 0, previous: std::ptr::null_mut(), previous_length: 0, reason: std::ptr::null_mut() };
        if unsafe { ffi::cmr_vnc_review(raw, &mut info) } == 0 {
            unsafe { ffi::cmr_vnc_review_free(&mut info) };
            return None;
        }
        let bytes = |p: *mut u8, n: c_int| if p.is_null() || n <= 0 { None } else { Some(unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()) };
        let leaf = bytes(info.leaf, info.leaf_length);
        let previous = bytes(info.previous, info.previous_length);
        let reason = c_text(info.reason);
        unsafe { ffi::cmr_vnc_review_free(&mut info) };
        Some(CertificateReview {
            certificate: Certificate::describe(&leaf?)?,
            previous: previous.and_then(|der| Certificate::describe(&der)),
            reason,
        })
    }

    /// Answers [`SessionState::CertificateReview`]; false when no review is open.
    pub fn trust_certificate(&self, trust: CertificateTrust) -> bool {
        let Handle::Vnc(raw) = *self.handle else { return false };
        let value = match trust {
            CertificateTrust::Reject => 0,
            CertificateTrust::Once => 1,
            CertificateTrust::Always => 2,
        };
        unsafe { ffi::cmr_vnc_trust_certificate(raw, value) != 0 }
    }

    /// How the server's certificate was accepted (VncWorker::identity), empty for none.
    pub fn identity(&self) -> String {
        let Handle::Vnc(raw) = *self.handle else { return String::new() };
        let mut out = vec![0 as c_char; 64];
        unsafe { ffi::cmr_vnc_identity(raw, out.as_mut_ptr(), out.len() as c_int) };
        c_text(out.as_ptr())
    }

    /// Answers [`SessionState::CredentialsRequired`]. `password` None uses the saved one.
    pub fn credentials(&self, username: &str, password: Option<&str>) -> Result<(), CredentialsError> {
        let Handle::Vnc(raw) = *self.handle else { return Err(CredentialsError::NotWaiting) };
        let username = CString::new(username).map_err(|_| CredentialsError::UsernameNeeded)?;
        let password = password.map(CString::new).transpose().map_err(|_| CredentialsError::InvalidPassword)?;
        let result = unsafe { ffi::cmr_vnc_credentials(raw, username.as_ptr(), password.as_ref().map_or(std::ptr::null(), |p| p.as_ptr())) };
        // CString has no zeroing drop; overwrite the copy we made.
        if let Some(password) = password {
            let mut bytes = password.into_bytes();
            bytes.iter_mut().for_each(|b| *b = 0);
        }
        match result {
            1 => Ok(()),
            -1 => Err(CredentialsError::InvalidPassword),
            -2 => Err(CredentialsError::PasswordNeeded),
            -3 => Err(CredentialsError::UsernameNeeded),
            _ => Err(CredentialsError::NotWaiting),
        }
    }

    /// RdpWorker::provideCredentials: the answer to [`SessionEvent::RdpCredentials`], for this
    /// session only. None cancels. False when nothing is waiting.
    pub fn rdp_credentials(&self, answer: Option<(&str, &str, &str)>) -> bool {
        let Handle::Rdp(raw) = *self.handle else { return false };
        let text = |value: &str| CString::new(value.replace('\0', "")).unwrap_or_default();
        let result = match answer {
            Some((username, domain, password)) => {
                let (username, domain, password) = (text(username), text(domain), text(password));
                let result = unsafe { ffi::cmr_rdp_credentials(raw, username.as_ptr(), domain.as_ptr(), password.as_ptr()) };
                // CString has no zeroing drop; overwrite the copy we made.
                let mut bytes = password.into_bytes();
                bytes.iter_mut().for_each(|b| *b = 0);
                result
            }
            None => unsafe { ffi::cmr_rdp_credentials(raw, std::ptr::null(), std::ptr::null(), std::ptr::null()) },
        };
        result != 0
    }

    /// The workers' configureClipboard. VNC keeps it here; RDP queues it for the
    /// clipboard channel.
    pub fn clipboard_control(&self, control: ClipboardControl) {
        *self.shared.clipboard.lock().unwrap() = control;
        if let Handle::Rdp(raw) = *self.handle {
            unsafe { ffi::cmr_rdp_clipboard_control(raw, control.enabled as c_int, control.focused as c_int, control.stamp) };
        }
    }

    /// The latest ClipboardControl (VncWorker::takeClipboard stamps deliveries with it).
    pub fn current_clipboard_control(&self) -> ClipboardControl {
        *self.shared.clipboard.lock().unwrap()
    }

    /// The workers' clipboardText: the host clipboard's text for the server.
    /// VNC sends ISO 8859-1 cut text at once; RDP offers it on the clipboard channel.
    pub fn clipboard_text(&self, text: &str, stamp: ClipboardStamp) {
        if clipboard::units(text) > clipboard::MAX_TEXT_UNITS {
            return;
        }
        match *self.handle {
            Handle::Vnc(raw) => {
                let control = self.current_clipboard_control();
                if !control.enabled || stamp.permission != control.stamp.permission {
                    return;
                }
                let latin1 = clipboard::latin1_cut_text(text);
                unsafe { ffi::cmr_vnc_clipboard(raw, latin1.as_ptr() as *const c_char, latin1.len() as c_int) };
            }
            Handle::Rdp(raw) => {
                match clipboard::encode_text(text) {
                    Some(bytes) => unsafe { ffi::cmr_rdp_clipboard_text(raw, bytes.as_ptr(), bytes.len() as c_int, stamp) },
                    None => unsafe { ffi::cmr_rdp_clipboard_text(raw, std::ptr::null(), -1, stamp) },
                };
            }
        }
    }

    /// Asks the server for a desktop size (VNC ExtendedDesktopSize, RDP DISP).
    pub fn resize(&self, width: u32, height: u32) -> bool {
        match *self.handle {
            Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_resize(raw, width as c_int, height as c_int) != 0 },
            Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_resize(raw, width as c_int, height as c_int) != 0 },
        }
    }

    /// Text typed without a key mapping, as Unicode keyboard events (RDP only).
    pub fn text(&self, text: &str) {
        if let Handle::Rdp(raw) = *self.handle {
            // RdpWorker::text: at most 4096 UTF-16 units per call.
            if text.encode_utf16().count() > 4096 {
                return;
            }
            for unit in text.encode_utf16() {
                unsafe { ffi::cmr_rdp_unicode(raw, unit) };
            }
        }
    }

    /// The password prompt was cancelled: the attempt ends as disconnected.
    pub fn cancel_credentials(&self) {
        if let Handle::Vnc(raw) = *self.handle {
            unsafe { ffi::cmr_vnc_cancel_credentials(raw) };
        }
    }

    /// A key, as an RDP scancode (KBDEXT = 0x100) and an X11 keysym for VNC.
    pub fn is_vnc(&self) -> bool {
        matches!(*self.handle, Handle::Vnc(_))
    }

    /// RdpWorker::pointerInput: one FreeRDP PTR_FLAGS_* event at desktop coordinates.
    pub fn rdp_mouse(&self, flags: u16, x: u16, y: u16) {
        if let Handle::Rdp(raw) = *self.handle {
            unsafe { ffi::cmr_rdp_mouse(raw, flags, x, y) };
        }
    }

    /// RdpWorker::relativePointer: relative motion or a button, for servers that take it.
    pub fn rdp_rel_mouse(&self, flags: u16, dx: i16, dy: i16) {
        if let Handle::Rdp(raw) = *self.handle {
            unsafe { ffi::cmr_rdp_rel_mouse(raw, flags, dx, dy) };
        }
    }

    /// RdpWorker::keyInput: a scancode (KBDEXT 0x100 for extended keys).
    pub fn rdp_key(&self, scancode: u16, down: bool, repeat: bool) {
        if let Handle::Rdp(raw) = *self.handle {
            unsafe { ffi::cmr_rdp_key(raw, down as c_int, scancode, repeat as c_int) };
        }
    }

    /// VncWorker::pointerInput: the RFB button mask at desktop coordinates.
    pub fn vnc_pointer(&self, mask: u8, x: u16, y: u16) {
        if let Handle::Vnc(raw) = *self.handle {
            unsafe { ffi::cmr_vnc_pointer(raw, x as c_int, y as c_int, mask as c_int) };
        }
    }

    /// VncWorker::keyInput: an X11 keysym.
    pub fn vnc_key(&self, keysym: u32, down: bool) {
        if let Handle::Vnc(raw) = *self.handle {
            unsafe { ffi::cmr_vnc_key(raw, down as c_int, keysym) };
        }
    }

    pub fn key(&self, down: bool, scancode: u16, keysym: u32) {
        match *self.handle {
            Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_key(raw, down as c_int, scancode, 0); },
            Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_key(raw, down as c_int, keysym); },
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        match *self.handle {
            Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_stop(raw) },
            Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_stop(raw) },
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        match *self.handle {
            Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_free(raw) },
            Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_free(raw) },
        }
    }
}

pub mod keys;
