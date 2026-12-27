//! The session surface for RDP and VNC desktops (Qt: `DesktopView`).
//!
//! Behavior owner: [`RemoteDesktopView`] (retained: session, current frame,
//! pressed buttons, focus). Presentation: the desktop image contain-fitted on
//! the session surface color with letterbox bars, as the Qt view draws it.
//!
//! Frames: the protocol thread copies damage into a shared framebuffer and
//! sends one wake-up per batch; the view turns the latest pixels into a GPUI
//! `RenderImage` at most once per painted frame and retires the previous image
//! from the sprite atlas. Pointer positions map back through the same fit.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cmremote_remote_protocols::{RemoteCursor, Session, SessionEvent, SessionState, Target};

pub mod capture;
pub mod cursor;
pub mod input;
use futures::StreamExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use smallvec::smallvec;

/// Qt `QWidget#sessionSurface` (theme.qss) and `QLabel#sessionMessage`.

/// Where the desktop was last painted, for mapping pointer positions.
#[derive(Clone, Copy)]
struct Placement {
    image: Bounds<Pixels>,
    desktop: (u32, u32),
}

/// Rolling frame statistics shown by the prototype and logged for Phase 7.
#[derive(Default, Clone, Copy)]
pub struct FrameStats {
    pub presented: u64,
    pub upload_micros_total: u64,
    pub last_second_frames: u32,
}

/// IdleTimeout::configure's interval override for tests (0: the profile's minutes).
static IDLE_INTERVAL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn set_idle_interval(ms: u64) {
    IDLE_INTERVAL_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// RdpDesktopFit: DISP requests may be ignored while the server is still opening the
/// desktop, so layout changes are debounced (200 ms) and retried every second, at most
/// six times, until a frame confirms the requested size.
#[derive(Default)]
struct DesktopFit {
    /// RDP dynamic resize; VNC SmartSize on and not view-only (SessionPane's setConnected).
    enabled: bool,
    viewport: Option<(u32, u32)>,
    desktop: Option<(u32, u32)>,
    connected: bool,
    available: bool,
    attempts: u32,
    timer: Option<Task<()>>,
}

const FIT_ATTEMPTS: u32 = 6;

impl DesktopFit {
    fn pending(&self) -> bool {
        self.enabled && self.connected && self.available && self.viewport.is_some() && self.desktop.is_some() && self.desktop != self.viewport
    }
}

/// How a session is presented (SessionPane's VNC SmartSize and view-only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewOptions {
    /// VNC SmartSize (SmartSAspect): the server desktop follows the panel, and a desktop
    /// that cannot follow is scaled to fit. Off (SmartSNo) shows it at actual size, scaled
    /// down only when larger than the panel.
    pub smart_size: bool,
    /// VNC view-only: no input, and the desktop is never resized.
    pub view_only: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self { smart_size: true, view_only: false }
    }
}

pub struct RemoteDesktopView {
    session: Option<Session>,
    options: ViewOptions,
    /// DesktopView::actualSize_ (VNC with SmartSize off).
    actual_size: bool,
    /// SessionPane::vncNativeSize_: the size of the connection's first frame.
    native_size: Option<(u32, u32)>,
    /// RDP sessions follow the panel size (None for VNC).
    fit: Option<DesktopFit>,
    /// The size the desktop surface was last laid out at.
    laid_out: Rc<Cell<Option<(u32, u32)>>>,
    /// DesktopView's remote cursor, its native cursor for the current presentation
    /// (desktop, presented size, scale), and whether the view has set it.
    remote_cursor: RemoteCursor,
    native_cursor: Option<((u32, u32), (u32, u32), u32, Option<cursor::NativeCursor>)>,
    cursor_set: bool,
    scale_factor: f32,
    status: SharedString,
    image: Option<Arc<RenderImage>>,
    retired: Vec<Arc<RenderImage>>,
    generation: u64,
    placement: Rc<Cell<Option<Placement>>>,
    /// The view's bounds at the last paint (DesktopView::rect, for the capture's centre).
    surface: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Mouse capture (RDP): the active capture, whether this session allows it
    /// (setPointerCaptureAllowed), whether the server takes relative motion, the motion's
    /// fractional remote pixels, and the Control+Option chord's keys and state.
    capture: Option<capture::Capture>,
    capture_allowed: bool,
    /// IdleTimeout (RDP Minutes to Idle, 0 off): armed while connected, restarted by local
    /// keyboard, text, pointer and wheel input.
    idle_minutes: u16,
    idle_last: Rc<Cell<Instant>>,
    idle_task: Option<Task<()>>,
    relative_supported: bool,
    capture_fraction: (f64, f64),
    chord_down: Vec<i32>,
    chord_armed: bool,
    chord_clean: bool,
    /// Held buttons (RFB bits: left 1, middle 2, right 4).
    buttons: u8,
    modifiers: Modifiers,
    /// DesktopView / VncDesktopView input state: held keys, the last remote pointer
    /// position, and VNC's wheel remainders (angle x/y, pixel x/y) and input switch.
    rdp_keys: input::RdpKeys,
    vnc_keys: input::VncKeys,
    last_pointer: (u16, u16),
    wheel: [i64; 4],
    input_enabled: bool,
    /// focusOutEvent's subscriptions, for the window the view is drawn in (a session
    /// moves to its own window in fullscreen).
    focus_subscriptions: Vec<Subscription>,
    focus_window: Option<AnyWindowHandle>,
    focus: FocusHandle,
    stats: FrameStats,
    second_start: Instant,
    second_frames: u32,
    _pump: Task<()>,
}

pub enum RemoteDesktopEvent {
    StateChanged(SessionState),
    /// DesktopView::pointerCaptureChanged.
    CaptureChanged(bool),
    /// IdleTimeout::expired (RDP Minutes to Idle): the session has been shut down. `detail`
    /// is the status text it had (SessionPane::statusDetail, read for the notification).
    IdleExpired { minutes: u16, detail: String },
    /// Anything else the protocol reports (notices, clipboard, resize support, cursor).
    Session(SessionEvent),
}

impl EventEmitter<RemoteDesktopEvent> for RemoteDesktopView {}

impl RemoteDesktopView {
    pub fn connect(target: Target, options: ViewOptions, cx: &mut Context<Self>) -> Self {
        let vnc = matches!(target, Target::Vnc { .. });
        let idle_minutes = match &target {
            Target::Rdp { options, .. } => options.idle_minutes,
            _ => 0,
        };
        let fit = match &target {
            Target::Rdp { options, .. } if options.dynamic_resize() => Some(DesktopFit { enabled: true, ..Default::default() }),
            Target::Vnc { .. } => Some(DesktopFit { enabled: options.smart_size && !options.view_only, ..Default::default() }),
            _ => None,
        };
        let (frame_tx, mut frame_rx) = futures::channel::mpsc::unbounded::<()>();
        let (event_tx, mut event_rx) = futures::channel::mpsc::unbounded::<SessionEvent>();
        let session = Session::start(
            target,
            move || { let _ = frame_tx.unbounded_send(()); },
            move |event| { let _ = event_tx.unbounded_send(event); },
        );
        // VncWorker's state is polled (only the latest phase is seen); RdpWorker queues each
        // stateChanged signal ("failed" then "disconnected" both reach SessionPane).
        let polled = session.as_ref().is_ok_and(|session| session.is_vnc());
        let (session, status) = match session {
            Ok(session) => {
                let status = session.state().detail().to_string().into();
                (Some(session), status)
            }
            Err(error) => (None, error.into()),
        };
        let pump = cx.spawn(async move |this, cx| {
            loop {
                futures::select! {
                    frame = frame_rx.next() => if frame.is_none() { break },
                    event = event_rx.next() => match event {
                        Some(event) => {
                            // The worker's state is read when the UI drains it (VncWorker::drain), so
                            // phases that pass before the UI runs are never seen: only the last of the
                            // states queued together is applied. Other events keep their order.
                            let mut batch = vec![event];
                            while let Ok(next) = event_rx.try_recv() {
                                batch.push(next);
                            }
                            let last_state = batch.iter().rposition(|e| matches!(e, SessionEvent::State(_)));
                            let batch = batch.into_iter().enumerate()
                                .filter(|(i, e)| !polled || !matches!(e, SessionEvent::State(_)) || Some(*i) == last_state)
                                .map(|(_, e)| e)
                                .collect::<Vec<_>>();
                            if this.update(cx, |view, cx| for event in batch { view.session_event(event, cx) }).is_err() { break }
                            continue;
                        }
                        None => break,
                    },
                }
                if this.update(cx, |_, cx| cx.notify()).is_err() { break }
            }
        });
        Self {
            session,
            fit,
            laid_out: Rc::new(Cell::new(None)),
            remote_cursor: RemoteCursor::Default,
            native_cursor: None,
            cursor_set: false,
            scale_factor: 1.,
            status,
            image: None,
            retired: Vec::new(),
            generation: 0,
            placement: Rc::new(Cell::new(None)),
            surface: Rc::new(Cell::new(None)),
            capture: None,
            capture_allowed: !vnc,
            idle_minutes,
            idle_last: Rc::new(Cell::new(Instant::now())),
            idle_task: None,
            relative_supported: false,
            capture_fraction: (0., 0.),
            chord_down: Vec::new(),
            chord_armed: false,
            chord_clean: false,
            buttons: 0,
            rdp_keys: Default::default(),
            vnc_keys: Default::default(),
            last_pointer: (0, 0),
            wheel: [0; 4],
            input_enabled: !(vnc && options.view_only),
            options,
            actual_size: vnc && !options.smart_size,
            native_size: None,
            focus_subscriptions: Vec::new(),
            focus_window: None,
            modifiers: Modifiers::default(),
            focus: cx.focus_handle(),
            stats: FrameStats::default(),
            second_start: Instant::now(),
            second_frames: 0,
            _pump: pump,
        }
    }

    pub fn stats(&self) -> FrameStats { self.stats }
    /// SessionPane's status text; empty while connected.
    pub fn status(&self) -> &str { &self.status }
    /// Whether a frame has been presented (DesktopView hides its placeholder then).
    pub fn has_frame(&self) -> bool { self.image.is_some() }
    pub fn session(&self) -> Option<&Session> { self.session.as_ref() }

    /// SessionPane::shutdown: ends the session (Session's Drop stops the protocol thread and
    /// joins it); the tab stays for Reconnect.
    pub fn disconnect(&mut self) {
        // SessionPane::shutdown: capture ends and is no longer allowed; the idle timer stops.
        self.capture = None;
        self.idle_task = None;
        self.capture_allowed = false;
        self.session = None;
        self.reset_remote_cursor();
        if let Some(fit) = &mut self.fit {
            fit.connected = false;
            fit.timer = None;
        }
        self.status = "Disconnected — use Reconnect or close this tab".into();
    }

    pub fn smart_size(&self) -> bool {
        self.options.smart_size
    }

    /// SessionPane::setVncSmartSize: on, the desktop follows the panel; off, it is shown
    /// at actual size and the server goes back to the resolution it started with.
    pub fn set_smart_size(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.is_vnc() || self.options.smart_size == enabled {
            return;
        }
        self.options.smart_size = enabled;
        self.actual_size = !enabled;
        let view_only = self.options.view_only;
        let mut restore = None;
        if let Some(fit) = &mut self.fit {
            fit.enabled = enabled && !view_only;
            fit.attempts = 0;
            fit.timer = None;
            if !enabled && fit.connected && !view_only && self.native_size.is_some() && fit.desktop != self.native_size {
                restore = self.native_size;
            }
        }
        if let (Some(session), Some((w, h))) = (&self.session, restore) {
            session.resize(w, h);
        }
        self.schedule_fit(cx);
        cx.notify();
    }

    /// IdleTimeout::start: armed for the configured minutes (the parity driver's interval).
    fn idle_start(&mut self, cx: &mut Context<Self>) {
        if self.idle_minutes == 0 {
            return;
        }
        let interval = match IDLE_INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed) {
            0 => Duration::from_secs(u64::from(self.idle_minutes) * 60),
            ms => Duration::from_millis(ms),
        };
        self.idle_last.set(Instant::now());
        let last = self.idle_last.clone();
        self.idle_task = Some(cx.spawn(async move |this, cx| loop {
            let due = last.get() + interval;
            let now = Instant::now();
            if now < due {
                cx.background_executor().timer(due - now).await;
                continue;
            }
            let _ = this.update(cx, |view, cx| view.idle_expired(cx));
            break;
        }));
    }

    /// IdleTimeout::activity.
    fn idle_activity(&self) {
        self.idle_last.set(Instant::now());
    }

    /// SessionPane's idle expiry: the session ends with "disconnected" and the status says why.
    fn idle_expired(&mut self, cx: &mut Context<Self>) {
        self.idle_task = None;
        let minutes = self.idle_minutes;
        // The status label's text while connected (hidden): RdpWorker's "connected" detail.
        cx.emit(RemoteDesktopEvent::IdleExpired { minutes, detail: "Embedded RDP connected".into() });
        self.disconnect();
        self.status = format!(
            "Disconnected after {minutes} minute{} without input (Minutes to Idle). Use Reconnect or close this tab.",
            if minutes == 1 { "" } else { "s" }
        )
        .into();
        cx.notify();
    }

    /// Shows a status text in place of the desktop (SessionPane's status label).
    pub fn set_status(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = text.into();
        cx.notify();
    }

    fn session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        // After shutdown the stopped worker's last reports belong to no session (SessionPane's
        // `current()` check).
        if self.session.is_none() {
            return;
        }
        match event {
            SessionEvent::State(state) => {
                self.status = state.detail().to_string().into();
                // SessionPane resets the remote cursor when the session ends.
                if matches!(state, SessionState::Disconnected(_) | SessionState::Failed(_)) {
                    self.reset_remote_cursor();
                    self.stop_capture(cx);
                }
                // RdpWorker::stateChanged: idle_->start() when connected, stop() otherwise.
                if state == SessionState::Connected {
                    self.idle_start(cx);
                } else {
                    self.idle_task = None;
                }
                if let Some(fit) = &mut self.fit {
                    let connected = state == SessionState::Connected;
                    if fit.connected != connected {
                        fit.connected = connected;
                        fit.attempts = 0;
                    }
                }
                self.schedule_fit(cx);
                cx.emit(RemoteDesktopEvent::StateChanged(state));
            }
            SessionEvent::Resizable(available) => {
                if let Some(fit) = self.fit.as_mut().filter(|fit| fit.available != available) {
                    fit.available = available;
                    fit.attempts = 0;
                }
                self.schedule_fit(cx);
                cx.emit(RemoteDesktopEvent::Session(SessionEvent::Resizable(available)));
            }
            SessionEvent::RelativePointer(available) => self.relative_supported = available,
            // DesktopView::setRemotePointerPosition: the server re-centred the pointer.
            SessionEvent::PointerPosition(x, y) => {
                if let Some(placement) = self.placement.get() {
                    let (w, h) = placement.desktop;
                    self.last_pointer = (x.min(w.saturating_sub(1)) as u16, y.min(h.saturating_sub(1)) as u16);
                }
            }
            SessionEvent::Cursor(cursor) => {
                // DesktopView::setRemoteCursor: rebuilt now, shown while over the desktop.
                self.remote_cursor = cursor.clone();
                self.native_cursor = None;
                if self.cursor_set {
                    self.apply_cursor(true);
                }
                cx.emit(RemoteDesktopEvent::Session(SessionEvent::Cursor(cursor)));
            }
            other => cx.emit(RemoteDesktopEvent::Session(other)),
        }
        cx.notify();
    }

    /// The remote cursor and whether the view shows it: "default", "hidden" or
    /// "bitmap WxH" (the server's size), then "shown WxH@X,Y" (device pixels, logical
    /// hotspot) while it is set, or "local".
    pub fn cursor_state(&self) -> String {
        let remote = match &self.remote_cursor {
            RemoteCursor::Default => "default".to_string(),
            RemoteCursor::Hidden => "hidden".to_string(),
            RemoteCursor::Bitmap(c) => format!("bitmap {}x{}", c.width, c.height),
        };
        match self.native_cursor.as_ref().and_then(|cached| cached.3.as_ref()).filter(|_| self.cursor_set) {
            Some(native) => {
                let (w, h) = native.size();
                let (x, y) = native.hotspot();
                format!("{remote} shown {w}x{h}@{x},{y}")
            }
            None => format!("{remote} local"),
        }
    }

    fn reset_remote_cursor(&mut self) {
        self.remote_cursor = RemoteCursor::Default;
        self.native_cursor = None;
        if self.cursor_set {
            cursor::set_arrow();
            self.cursor_set = false;
        }
    }

    /// DesktopView::refreshRemoteCursor: the remote cursor over the presented desktop (or
    /// while buttons are held), otherwise the local arrow.
    fn apply_cursor(&mut self, remote: bool) {
        let placement = self.placement.get();
        let native = match (remote, placement) {
            (true, Some(placement)) => {
                let presented = (f32::from(placement.image.size.width), f32::from(placement.image.size.height));
                let key = (placement.desktop, (presented.0.round() as u32, presented.1.round() as u32), (self.scale_factor * 100.).round() as u32);
                if self.native_cursor.as_ref().is_none_or(|cached| (cached.0, cached.1, cached.2) != key) {
                    let native = cursor::native(&self.remote_cursor, placement.desktop, presented, self.scale_factor);
                    self.native_cursor = Some((key.0, key.1, key.2, native));
                }
                self.native_cursor.as_ref().and_then(|cached| cached.3.as_ref())
            }
            _ => None,
        };
        match native {
            Some(native) => {
                native.set();
                self.cursor_set = true;
            }
            None if self.cursor_set => {
                cursor::set_arrow();
                self.cursor_set = false;
            }
            None => {}
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The centre of the presented desktop in window coordinates.
    pub fn desktop_center(&self) -> Option<Point<Pixels>> {
        self.placement.get().map(|p| p.image.center())
    }

    /// Whether the pointer at `position` shows the remote cursor.
    fn over_desktop(&self, position: Point<Pixels>) -> bool {
        self.image.is_some() && (self.buttons != 0 || self.placement.get().is_some_and(|p| p.image.contains(&position)))
    }

    /// RdpDesktopFit::setViewport: the panel's new size, clamped to 200–8192 with an even width.
    fn set_viewport(&mut self, size: (u32, u32), cx: &mut Context<Self>) {
        let Some(fit) = &mut self.fit else { return };
        if size.0 == 0 || size.1 == 0 {
            fit.viewport = None;
            fit.timer = None;
            return;
        }
        let size = (size.0.clamp(200, 8192) & !1, size.1.clamp(200, 8192));
        if fit.viewport == Some(size) {
            return;
        }
        fit.viewport = Some(size);
        fit.attempts = 0;
        fit.timer = None;
        self.schedule_fit(cx);
    }

    fn schedule_fit(&mut self, cx: &mut Context<Self>) {
        let Some(fit) = &mut self.fit else { return };
        if !fit.pending() {
            fit.timer = None;
        } else if fit.timer.is_none() && fit.attempts < FIT_ATTEMPTS {
            fit.timer = Some(Self::fit_timer(Duration::from_millis(200), cx));
        }
    }

    fn fit_timer(delay: Duration, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| view.request_fit(cx));
        })
    }

    /// The debounce expired: ask the server for the panel size, and check again in a second.
    fn request_fit(&mut self, cx: &mut Context<Self>) {
        let Some(fit) = &mut self.fit else { return };
        fit.timer = None;
        if !fit.pending() || fit.attempts >= FIT_ATTEMPTS {
            return;
        }
        fit.attempts += 1;
        if let (Some(session), Some((w, h))) = (&self.session, fit.viewport) {
            session.resize(w, h);
        }
        if fit.pending() && fit.attempts < FIT_ATTEMPTS {
            fit.timer = Some(Self::fit_timer(Duration::from_secs(1), cx));
        }
    }

    /// Converts the latest framebuffer into a RenderImage if it changed.
    fn refresh_image(&mut self) {
        let Some(session) = &self.session else { return };
        let begin = Instant::now();
        let image = {
            let mut framebuffer = session.framebuffer();
            if framebuffer.generation() == self.generation || framebuffer.width() == 0 {
                drop(framebuffer);
                session.frame_consumed();
                return;
            }
            self.generation = framebuffer.generation();
            framebuffer.take_damage();
            image::RgbaImage::from_raw(framebuffer.width(), framebuffer.height(), framebuffer.pixels().to_vec())
        };
        session.frame_consumed();
        let Some(buffer) = image else { return };
        // RenderImage holds BGRA, which is what the framebuffer contains.
        let render = Arc::new(RenderImage::new(smallvec![image::Frame::new(buffer)]));
        if let Some(previous) = self.image.replace(render) {
            self.retired.push(previous);
        }
        self.stats.presented += 1;
        self.stats.upload_micros_total += begin.elapsed().as_micros() as u64;
        self.second_frames += 1;
        if self.second_start.elapsed() >= Duration::from_secs(1) {
            self.stats.last_second_frames = self.second_frames;
            self.second_frames = 0;
            self.second_start = Instant::now();
        }
    }

    fn is_vnc(&self) -> bool {
        self.session.as_ref().is_some_and(Session::is_vnc)
    }

    fn apply(&self, outputs: Vec<input::Output>) {
        let Some(session) = &self.session else { return };
        for output in outputs {
            match output {
                input::Output::RdpKey { scancode, down, repeat } => {
                    self.idle_activity();
                    session.rdp_key(scancode, down, repeat)
                }
                input::Output::RdpText(text) => {
                    self.idle_activity();
                    session.text(&text)
                }
                input::Output::VncKey { keysym, down } => session.vnc_key(keysym, down),
            }
        }
    }

    /// A key event in Qt's terms (the native key code from the event being dispatched).
    fn key_event(keystroke: &Keystroke, repeat: bool) -> input::KeyEvent {
        let native = input::native();
        input::KeyEvent {
            key: input::qt_key(&keystroke.key, native.key_code),
            text: keystroke.key_char.clone().unwrap_or_default(),
            native: native.key_code,
            keypad: native.keypad,
            shift: keystroke.modifiers.shift,
            repeat,
        }
    }

    /// DesktopView::key: the capture chord is watched, then the key goes to the server.
    /// Returns whether the chord toggles capture.
    fn key(&mut self, event: &input::KeyEvent, down: bool) -> bool {
        let chord = self.capture_chord(event, down);
        let mut out = Vec::new();
        if self.is_vnc() {
            if !self.input_enabled {
                return chord;
            }
            self.vnc_keys.key(event, down, &mut out);
        } else {
            self.rdp_keys.key(event, down, input::iso_keyboard(), &mut out);
        }
        self.apply(out);
        chord
    }

    /// DesktopView::captureChord: Control+Option (Ctrl+Alt elsewhere) pressed and released
    /// with no other key between toggles capture.
    fn capture_chord(&mut self, event: &input::KeyEvent, down: bool) -> bool {
        let first = if cfg!(target_os = "macos") { input::qt::META } else { input::qt::CONTROL };
        if !self.capture_allowed || event.repeat {
            return false;
        }
        if event.key != first && event.key != input::qt::ALT {
            if down {
                self.chord_clean = false;
            }
            return false;
        }
        if down {
            if self.chord_down.is_empty() {
                self.chord_clean = true;
                self.chord_armed = false;
            }
            if !self.chord_down.contains(&event.key) {
                self.chord_down.push(event.key);
            }
            if self.chord_down.len() == 2 {
                self.chord_armed = true;
            }
            return false;
        }
        self.chord_down.retain(|key| *key != event.key);
        if !self.chord_down.is_empty() || !self.chord_armed {
            return false;
        }
        self.chord_armed = false;
        self.chord_clean
    }

    pub fn pointer_captured(&self) -> bool {
        self.capture.is_some()
    }

    /// DesktopView::setPointerCaptured: capture needs a desktop on screen in the active
    /// window (parity runs, which never show or activate the window, skip that check).
    pub fn set_pointer_captured(&mut self, captured: bool, window: &mut Window, cx: &mut Context<Self>) {
        if captured == self.pointer_captured() {
            return;
        }
        if !captured {
            self.stop_capture(cx);
            return;
        }
        let native = capture::native();
        if !self.capture_allowed || self.image.is_none() || (native && !window.is_window_active()) {
            return;
        }
        let Some(surface) = self.surface.get() else { return };
        // The view's centre in global points: the window's content origin (below a title
        // bar, when the window has one) plus the centre in the window.
        let bounds = window.bounds();
        let title = f32::from(bounds.size.height) - f32::from(window.viewport_size().height);
        let centre = surface.center();
        let global = (f64::from(f32::from(bounds.origin.x + centre.x)), f64::from(f32::from(bounds.origin.y + centre.y) + title.max(0.)));
        self.capture_fraction = (0., 0.);
        let Some(active) = capture::Capture::start(global) else { return };
        self.capture = Some(active);
        window.focus(&self.focus, cx);
        cx.emit(RemoteDesktopEvent::CaptureChanged(true));
        cx.notify();
    }

    fn stop_capture(&mut self, cx: &mut Context<Self>) {
        self.chord_down.clear();
        self.chord_armed = false;
        if self.capture.take().is_some() {
            cx.emit(RemoteDesktopEvent::CaptureChanged(false));
            cx.notify();
        }
    }

    /// DesktopView::captureMotion: local points to remote pixels at the presentation
    /// scale; relative motion when the server takes it, else a virtual pointer.
    pub fn capture_motion(&mut self, dx: f64, dy: f64) {
        if self.capture.is_none() {
            return;
        }
        let (Some(placement), Some(session)) = (self.placement.get(), &self.session) else { return };
        let (w, h) = placement.desktop;
        let (tw, th) = (f64::from(f32::from(placement.image.size.width)), f64::from(f32::from(placement.image.size.height)));
        if tw <= 0. || th <= 0. {
            return;
        }
        self.capture_fraction.0 += dx * w as f64 / tw;
        self.capture_fraction.1 += dy * h as f64 / th;
        let (rx, ry) = (self.capture_fraction.0.trunc(), self.capture_fraction.1.trunc());
        if rx == 0. && ry == 0. {
            return;
        }
        self.capture_fraction.0 -= rx;
        self.capture_fraction.1 -= ry;
        if self.relative_supported {
            session.rdp_rel_mouse(0x0800, rx.clamp(-32768., 32767.) as i16, ry.clamp(-32768., 32767.) as i16);
            return;
        }
        let x = (self.last_pointer.0 as i64 + rx as i64).clamp(0, w as i64 - 1) as u16;
        let y = (self.last_pointer.1 as i64 + ry as i64).clamp(0, h as i64 - 1) as u16;
        self.last_pointer = (x, y);
        self.idle_activity();
        session.rdp_mouse(0x0800, x, y);
    }

    /// Modifier keys arrive as flag changes: the native event names the key and whether it
    /// went down (Qt's key press/release for it); without one, each changed flag counts.
    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent) -> bool {
        let native = input::native();
        let mut chord = false;
        if let (Some(code), Some(down)) = (native.key_code, native.modifier_down) {
            if let Some(key) = input::modifier_key(code) {
                let event = input::KeyEvent { key, native: Some(code), keypad: native.keypad, ..Default::default() };
                chord |= self.key(&event, down);
            }
        } else {
            let previous = self.modifiers;
            let next = event.modifiers;
            for (was, now, key) in [
                (previous.shift, next.shift, input::qt::SHIFT),
                (previous.control, next.control, input::qt::META),
                (previous.alt, next.alt, input::qt::ALT),
                (previous.platform, next.platform, input::qt::CONTROL),
            ] {
                if was != now {
                    chord |= self.key(&input::KeyEvent { key, ..Default::default() }, now);
                }
            }
        }
        self.modifiers = event.modifiers;
        chord
    }

    /// "captured|released relative|absolute X,Y" (the remote pointer) for the parity driver.
    pub fn capture_state(&self) -> String {
        format!(
            "{} {} {},{}",
            if self.pointer_captured() { "captured" } else { "released" },
            if self.relative_supported { "relative" } else { "absolute" },
            self.last_pointer.0,
            self.last_pointer.1
        )
    }

    /// The parity driver: Qt key presses and releases through the key path (the capture
    /// chord included), as the window would deliver them.
    pub fn parity_keys(&mut self, keys: &[(i32, bool)], window: &mut Window, cx: &mut Context<Self>) {
        for &(key, down) in keys {
            if self.key(&input::KeyEvent { key, ..Default::default() }, down) {
                self.toggle_capture(window, cx);
            }
        }
    }

    /// The parity driver: a mouse button through the pointer path (at the remote pointer
    /// while captured).
    pub fn parity_button(&mut self, button: MouseButton, down: bool) {
        self.pointer(Point::default(), Some((button, down)));
    }

    fn toggle_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let captured = self.pointer_captured();
        self.set_pointer_captured(!captured, window, cx);
    }

    /// DesktopView::pointer (RDP) and VncDesktopView::pointer: `button` with its new state,
    /// or None for motion.
    fn pointer(&mut self, position: Point<Pixels>, button: Option<(MouseButton, bool)>) {
        if self.capture.is_some() {
            // Captured: motion comes from raw deltas; buttons act at the remote pointer.
            match button {
                None => {
                    if let Some((dx, dy)) = capture::current_delta() {
                        self.capture_motion(dx, dy);
                    }
                }
                Some((b, down)) => {
                    let bit = button_bit(b);
                    let Some(session) = &self.session else { return };
                    if bit == 0 {
                        return;
                    }
                    let mut flags = match b {
                        MouseButton::Left => 0x1000,
                        MouseButton::Right => 0x2000,
                        _ => 0x4000,
                    };
                    if down {
                        self.buttons |= bit;
                        flags |= 0x8000;
                    } else {
                        self.buttons &= !bit;
                    }
                    if self.relative_supported {
                        session.rdp_rel_mouse(flags, 0, 0);
                    } else {
                        self.idle_activity();
                        session.rdp_mouse(flags, self.last_pointer.0, self.last_pointer.1);
                    }
                }
            }
            return;
        }
        let Some(placement) = self.placement.get() else { return };
        let Some(session) = &self.session else { return };
        let inside = placement.image.contains(&position);
        let bit = button.map_or(0, |(b, _)| button_bit(b));
        if button.is_some() && bit == 0 {
            return;
        }
        let (x, y) = map_to_desktop(placement.image, placement.desktop, position);
        let (x, y) = (x as u16, y as u16);
        if session.is_vnc() {
            if !self.input_enabled {
                return;
            }
            if let Some((_, false)) = button {
                if self.buttons & bit == 0 {
                    return;
                }
            }
            // A new click must start inside the desktop; motion and release of a drag
            // are clamped to it.
            let clamp = self.buttons != 0 && !matches!(button, Some((_, true)));
            if !inside && !clamp {
                return;
            }
            self.last_pointer = (x, y);
            match button {
                Some((_, true)) => self.buttons |= bit,
                Some((_, false)) => self.buttons &= !bit,
                None => {}
            }
            session.vnc_pointer(self.buttons, x, y);
        } else {
            if !inside && self.buttons == 0 {
                return;
            }
            let flags = match button {
                None => 0x0800,
                Some((b, down)) => {
                    let flag = match b {
                        MouseButton::Left => 0x1000,
                        MouseButton::Right => 0x2000,
                        _ => 0x4000,
                    };
                    if down {
                        self.buttons |= bit;
                        flag | 0x8000
                    } else {
                        self.buttons &= !bit;
                        flag
                    }
                }
            };
            self.last_pointer = (x, y);
            self.idle_activity();
            session.rdp_mouse(flags, x, y);
        }
    }

    /// DesktopView::wheelEvent (RDP: one event of the clamped angle) and
    /// VncDesktopView::wheelEvent (button 4/5 and 6/7 pulses per 120 angle or 40 pixels).
    fn wheel(&mut self, position: Point<Pixels>, delta: ScrollDelta) {
        let ((angle_x, angle_y), (pixel_x, pixel_y)) = input::wheel_deltas(delta);
        let Some(session) = &self.session else { return };
        if !session.is_vnc() {
            let delta = angle_y.clamp(-255, 255);
            // Zero deltas must not be sent: xrdp treats any non-negative wheel PDU as up.
            if delta != 0 {
                let flags = 0x0200 | if delta < 0 { 0x0100 } else { 0 } | (delta as u16 & 0x00ff);
                self.idle_activity();
                session.rdp_mouse(flags, self.last_pointer.0, self.last_pointer.1);
            }
            return;
        }
        if !self.input_enabled {
            return;
        }
        let Some(placement) = self.placement.get() else { return };
        if !placement.image.contains(&position) && self.buttons == 0 {
            return;
        }
        let (x, y) = map_to_desktop(placement.image, placement.desktop, position);
        self.last_pointer = (x as u16, y as u16);
        let pulses = |remainder: i64, delta: i32, unit: i64| (remainder + delta as i64).abs() / unit;
        let x_pulses = if angle_x != 0 { pulses(self.wheel[0], angle_x, 120) } else { pulses(self.wheel[2], pixel_x, 40) };
        let y_pulses = if angle_y != 0 { pulses(self.wheel[1], angle_y, 120) } else { pulses(self.wheel[3], pixel_y, 40) };
        if x_pulses + y_pulses > 256 {
            self.release_input();
            self.input_enabled = false;
            return;
        }
        let (mask, (px_, py_)) = (self.buttons, self.last_pointer);
        let session = self.session.as_ref().unwrap();
        let axis = |remainder: &mut i64, delta: i32, unit: i64, positive: u8, negative: u8| {
            *remainder += delta as i64;
            while *remainder >= unit || *remainder <= -unit {
                let up = *remainder > 0;
                *remainder += if up { -unit } else { unit };
                session.vnc_pointer(mask | if up { positive } else { negative }, px_, py_);
                session.vnc_pointer(mask, px_, py_);
            }
        };
        let [ax, ay, pxr, pyr] = &mut self.wheel;
        if angle_x != 0 {
            axis(ax, angle_x, 120, 64, 32);
        } else if pixel_x != 0 {
            axis(pxr, pixel_x, 40, 64, 32);
        }
        if angle_y != 0 {
            axis(ay, angle_y, 120, 8, 16);
        } else if pixel_y != 0 {
            axis(pyr, pixel_y, 40, 8, 16);
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.pointer(event.position, Some((event.button, false)));
    }

    /// focusOutEvent / releaseInput: held keys and buttons are released.
    fn release_input(&mut self) {
        let mut out = Vec::new();
        self.rdp_keys.release(&mut out);
        self.vnc_keys.release(&mut out);
        self.apply(out);
        if let Some(session) = &self.session {
            let (x, y) = self.last_pointer;
            if session.is_vnc() {
                self.wheel = [0; 4];
                if self.buttons != 0 {
                    session.vnc_pointer(0, x, y);
                }
            } else {
                for (bit, flag) in [(1u8, 0x1000u16), (4, 0x2000), (2, 0x4000)] {
                    if self.buttons & bit != 0 {
                        self.idle_activity();
                        session.rdp_mouse(flag, x, y);
                    }
                }
            }
        }
        self.buttons = 0;
    }
}

/// Contain-fit of a desktop into `bounds` with centered letterbox bars, as
/// Qt's DesktopView fits a fixed-size desktop to its panel.
pub fn fit(bounds: Bounds<Pixels>, (w, h): (u32, u32)) -> Bounds<Pixels> {
    let (w, h) = (w as f32, h as f32);
    let scale = (f32::from(bounds.size.width) / w).min(f32::from(bounds.size.height) / h);
    let fitted = size(px(w * scale), px(h * scale));
    let origin = bounds.origin + point((bounds.size.width - fitted.width) / 2., (bounds.size.height - fitted.height) / 2.);
    Bounds::new(origin, fitted)
}

/// DesktopView::presentationRect with actualSize_: the desktop at one point per pixel,
/// centered (integer division), unless it is larger than `bounds` (then `fit`).
pub fn actual_size(bounds: Bounds<Pixels>, (w, h): (u32, u32)) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if w as f32 > bw || h as f32 > bh {
        return fit(bounds, (w, h));
    }
    let origin = bounds.origin + point(px(((bw - w as f32) / 2.).floor()), px(((bh - h as f32) / 2.).floor()));
    Bounds::new(origin, size(px(w as f32), px(h as f32)))
}

/// Window position → desktop pixel through a fit, clamped to the desktop
/// (letterbox bars map to the nearest edge pixel).
pub fn map_to_desktop(image: Bounds<Pixels>, (w, h): (u32, u32), position: Point<Pixels>) -> (u32, u32) {
    let local = position - image.origin;
    let x = (f32::from(local.x) / f32::from(image.size.width) * w as f32).floor();
    let y = (f32::from(local.y) / f32::from(image.size.height) * h as f32).floor();
    (x.clamp(0.0, w as f32 - 1.0) as u32, y.clamp(0.0, h as f32 - 1.0) as u32)
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 4,
        _ => 0,
    }
}

impl Render for RemoteDesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_window != Some(window.window_handle()) {
            self.focus_window = Some(window.window_handle());
            self.focus_subscriptions.clear();
            // focusOutEvent; VNC also releases when the window deactivates.
            self.focus_subscriptions.push(cx.on_blur(&self.focus, window, |view, _, cx| {
                view.release_input();
                view.stop_capture(cx);
            }));
            self.focus_subscriptions.push(cx.observe_window_activation(window, |view, window, cx| {
                if !window.is_window_active() {
                    // WindowDeactivate releases capture in every session.
                    view.stop_capture(cx);
                }
                if !window.is_window_active() && view.is_vnc() {
                    view.release_input();
                }
            }));
        }
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        self.refresh_image();
        self.scale_factor = window.scale_factor();
        // RdpDesktopFit::setDesktop: a frame of another size may confirm or undo a request.
        if let (Some(fit), Some(image)) = (&mut self.fit, &self.image) {
            let size = image.size(0);
            let desktop = Some((size.width.0 as u32, size.height.0 as u32));
            if self.native_size.is_none() {
                self.native_size = desktop;
            }
            if fit.desktop != desktop {
                fit.desktop = desktop;
                self.schedule_fit(cx);
            }
        }
        let image = self.image.clone();
        let actual = self.actual_size;
        let placement = self.placement.clone();
        let surface_bounds = self.surface.clone();
        let laid_out = self.laid_out.clone();
        let view = cx.entity().downgrade();
        let surface = canvas(
            move |_, _, _| {},
            move |bounds, _, window, cx| {
                surface_bounds.set(Some(bounds));
                // DesktopView::viewportChanged, after layout.
                let size = (f32::from(bounds.size.width).round() as u32, f32::from(bounds.size.height).round() as u32);
                if laid_out.get() != Some(size) {
                    laid_out.set(Some(size));
                    let view = view.clone();
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |view, cx| view.set_viewport(size, cx));
                    });
                }
                let Some(image) = image else { placement.set(None); return };
                let pixels = image.size(0);
                let (w, h) = (pixels.width.0 as u32, pixels.height.0 as u32);
                let target = if actual { actual_size(bounds, (w, h)) } else { fit(bounds, (w, h)) };
                placement.set(Some(Placement { image: target, desktop: (w, h) }));
                let _ = window.paint_image(target, target, Corners::default(), image, 0, false);
            },
        )
        .size_full();

        div()
            .id("remote-desktop")
            .track_focus(&self.focus)
            .size_full()
            // DesktopView clears to black once it draws a frame (letterbox bars); before
            // that the panel's placeholder shows through.
            .when(self.image.is_some(), |this| this.bg(rgb(0x000000)))
            .child(surface)
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, _| {
                view.pointer(event.position, None);
                let remote = view.over_desktop(event.position);
                view.apply_cursor(remote);
            }))
            .on_hover(cx.listener(|view, hovered: &bool, _, _| {
                if !*hovered && view.buttons == 0 {
                    view.apply_cursor(false);
                }
            }))
            .on_any_mouse_down(cx.listener(|view, event: &MouseDownEvent, window, cx| {
                window.focus(&view.focus, cx);
                view.pointer(event.position, Some((event.button, true)));
            }))
            // GPUI has no element-level "any button up" listener; register each button.
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(|view, event: &ScrollEvent, _, _| {
                view.wheel(event.position, event.delta);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let key = Self::key_event(&event.keystroke, event.is_held);
                if view.key(&key, true) {
                    view.toggle_capture(window, cx);
                }
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, window, cx| {
                let key = Self::key_event(&event.keystroke, false);
                if view.key(&key, false) {
                    view.toggle_capture(window, cx);
                }
                cx.stop_propagation();
            }))
            .on_modifiers_changed(cx.listener(|view, event: &ModifiersChangedEvent, window, cx| {
                if view.modifiers_changed(event) {
                    view.toggle_capture(window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui_kit's `test` macro would shadow the built-in #[test].
    use super::{actual_size, fit, map_to_desktop};
    use gpui_kit::{point, px, size, Bounds, Pixels};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn actual_size_centers_one_point_per_pixel_and_fits_when_larger() {
        // A 640×480 desktop in a 1129×571 panel: actual size, centered by integer division.
        let image = actual_size(bounds(0., 32., 1129., 571.), (640, 480));
        assert_eq!(image, bounds(244., 77., 640., 480.));
        // Larger than the panel: scaled down like `fit`.
        assert_eq!(actual_size(bounds(0., 32., 1129., 571.), (1280, 800)), fit(bounds(0., 32., 1129., 571.), (1280, 800)));
    }

    #[test]
    fn fit_letterboxes_and_centers() {
        // 1280×800 desktop in a 1129×571 panel at (0, 32): height-limited.
        let image = fit(bounds(0., 32., 1129., 571.), (1280, 800));
        assert!((f32::from(image.size.height) - 571.).abs() < 0.01);
        assert!((f32::from(image.size.width) - 913.6).abs() < 0.01);
        assert!((f32::from(image.origin.x) - 107.7).abs() < 0.01);
    }

    #[test]
    fn pointer_maps_corners_center_and_bars() {
        let panel = bounds(0., 32., 1129., 571.);
        let image = fit(panel, (1280, 800));
        let origin = image.origin;
        assert_eq!(map_to_desktop(image, (1280, 800), origin), (0, 0));
        let far = origin + point(image.size.width - px(0.01), image.size.height - px(0.01));
        assert_eq!(map_to_desktop(image, (1280, 800), far), (1279, 799));
        let center = origin + point(image.size.width / 2., image.size.height / 2.);
        assert_eq!(map_to_desktop(image, (1280, 800), center), (640, 400));
        // The left letterbox bar clamps to the first column.
        assert_eq!(map_to_desktop(image, (1280, 800), point(px(5.), center.y)).0, 0);
    }

    #[test]
    fn one_to_one_is_exact() {
        let image = fit(bounds(10., 20., 1280., 800.), (1280, 800));
        for (x, y) in [(0u32, 0u32), (17, 33), (1279, 799)] {
            let position = image.origin + point(px(x as f32 + 0.5), px(y as f32 + 0.5));
            assert_eq!(map_to_desktop(image, (1280, 800), position), (x, y));
        }
    }
}
