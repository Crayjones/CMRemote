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

mod ffi {
    use super::*;
    #[repr(C)]
    pub struct Sink {
        pub user: *mut c_void,
        pub frame: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, c_int, c_int, c_int, c_int, c_int, c_int)>,
        pub state: Option<unsafe extern "C" fn(*mut c_void, c_int, *const c_char)>,
    }
    #[repr(C)]
    pub struct Rdp(c_void);
    #[repr(C)]
    pub struct Vnc(c_void);
    extern "C" {
        pub fn cmr_rdp_new(host: *const c_char, port: c_int, user: *const c_char, domain: *const c_char,
                           password: *const c_char, width: c_int, height: c_int, config_dir: *const c_char,
                           sink: Sink) -> *mut Rdp;
        pub fn cmr_rdp_run(s: *mut Rdp) -> c_int;
        pub fn cmr_rdp_stop(s: *mut Rdp);
        pub fn cmr_rdp_mouse(s: *mut Rdp, flags: u16, x: u16, y: u16);
        pub fn cmr_rdp_key(s: *mut Rdp, down: c_int, scancode: u16);
        pub fn cmr_rdp_free(s: *mut Rdp);
        pub fn cmr_vnc_new(host: *const c_char, port: c_int, password: *const c_char, sink: Sink) -> *mut Vnc;
        pub fn cmr_vnc_run(s: *mut Vnc) -> c_int;
        pub fn cmr_vnc_stop(s: *mut Vnc);
        pub fn cmr_vnc_pointer(s: *mut Vnc, x: c_int, y: c_int, buttons: c_int);
        pub fn cmr_vnc_key(s: *mut Vnc, down: c_int, keysym: u32);
        pub fn cmr_vnc_free(s: *mut Vnc);
    }
}

/// Connection state reported by the protocol thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    Connecting,
    Connected,
    Disconnected,
    Failed(String),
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
    on_state: Box<dyn Fn(SessionState) + Send + Sync>,
    stats: SessionStats,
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

unsafe extern "C" fn state_callback(user: *mut c_void, state: c_int, message: *const c_char) {
    let shared = unsafe { &*(user as *const Shared) };
    let message = if message.is_null() { String::new() } else { unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned() };
    let state = match state {
        0 => SessionState::Connecting,
        1 => SessionState::Connected,
        2 => SessionState::Disconnected,
        _ => SessionState::Failed(message),
    };
    *shared.state.lock().unwrap() = state.clone();
    (shared.on_state)(state);
}

enum Handle {
    Rdp(*mut ffi::Rdp),
    Vnc(*mut ffi::Vnc),
}
// The shim's stop/input functions are thread-safe; run happens on our thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// What to connect to. Passwords are wiped from the shim after use.
pub enum Target {
    /// `config_dir` holds FreeRDP's own state; Qt uses `<app data>/freerdp`.
    Rdp { host: String, port: u16, username: String, domain: String, password: String, width: u32, height: u32,
          config_dir: String },
    Vnc { host: String, port: u16, password: String },
}

/// A running remote desktop session.
pub struct Session {
    handle: Arc<Handle>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// Starts connecting on a new thread. `on_frame` runs on the protocol thread
    /// at most once per [`Session::frame_consumed`]; `on_state` runs on it too.
    pub fn start(target: Target, on_frame: impl Fn() + Send + Sync + 'static,
                 on_state: impl Fn(SessionState) + Send + Sync + 'static) -> Result<Self, String> {
        let shared = Arc::new(Shared {
            framebuffer: Mutex::new(Framebuffer::default()),
            state: Mutex::new(SessionState::Connecting),
            wake_pending: AtomicBool::new(false),
            on_frame: Box::new(on_frame),
            on_state: Box::new(on_state),
            stats: SessionStats::default(),
        });
        let sink = ffi::Sink { user: Arc::as_ptr(&shared) as *mut c_void, frame: Some(frame_callback), state: Some(state_callback) };
        let text = |s: &str| CString::new(s).map_err(|_| "text contains NUL".to_string());
        let handle = match &target {
            Target::Rdp { host, port, username, domain, password, width, height, config_dir } => {
                std::fs::create_dir_all(config_dir).map_err(|e| format!("{config_dir}: {e}"))?;
                let raw = unsafe {
                    ffi::cmr_rdp_new(text(host)?.as_ptr(), *port as c_int, text(username)?.as_ptr(), text(domain)?.as_ptr(),
                                     text(password)?.as_ptr(), *width as c_int, *height as c_int, text(config_dir)?.as_ptr(), sink)
                };
                if raw.is_null() { return Err("cannot create RDP session".into()); }
                Handle::Rdp(raw)
            }
            Target::Vnc { host, port, password } => {
                let raw = unsafe { ffi::cmr_vnc_new(text(host)?.as_ptr(), *port as c_int, text(password)?.as_ptr(), sink) };
                if raw.is_null() { return Err("cannot create VNC session".into()); }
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
                unsafe { ffi::cmr_vnc_pointer(raw, x as c_int, y as c_int, mask as c_int) };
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

    /// A key, as an RDP scancode (KBDEXT = 0x100) and an X11 keysym for VNC.
    pub fn key(&self, down: bool, scancode: u16, keysym: u32) {
        match *self.handle {
            Handle::Rdp(raw) => unsafe { ffi::cmr_rdp_key(raw, down as c_int, scancode) },
            Handle::Vnc(raw) => unsafe { ffi::cmr_vnc_key(raw, down as c_int, keysym) },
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
