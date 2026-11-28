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

use cmremote_remote_protocols::{keys, RemoteCursor, Session, SessionEvent, SessionState, Target};

pub mod cursor;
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

/// RdpDesktopFit: DISP requests may be ignored while the server is still opening the
/// desktop, so layout changes are debounced (200 ms) and retried every second, at most
/// six times, until a frame confirms the requested size.
#[derive(Default)]
struct DesktopFit {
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
        self.connected && self.available && self.viewport.is_some() && self.desktop.is_some() && self.desktop != self.viewport
    }
}

pub struct RemoteDesktopView {
    session: Option<Session>,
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
    buttons: u8,
    modifiers: Modifiers,
    focus: FocusHandle,
    stats: FrameStats,
    second_start: Instant,
    second_frames: u32,
    _pump: Task<()>,
}

pub enum RemoteDesktopEvent {
    StateChanged(SessionState),
    /// Anything else the protocol reports (notices, clipboard, resize support, cursor).
    Session(SessionEvent),
}

impl EventEmitter<RemoteDesktopEvent> for RemoteDesktopView {}

impl RemoteDesktopView {
    pub fn connect(target: Target, cx: &mut Context<Self>) -> Self {
        let fit = match &target {
            Target::Rdp { options, .. } if options.dynamic_resize() => Some(DesktopFit::default()),
            _ => None,
        };
        let (frame_tx, mut frame_rx) = futures::channel::mpsc::unbounded::<()>();
        let (event_tx, mut event_rx) = futures::channel::mpsc::unbounded::<SessionEvent>();
        let session = Session::start(
            target,
            move || { let _ = frame_tx.unbounded_send(()); },
            move |event| { let _ = event_tx.unbounded_send(event); },
        );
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
                                .filter(|(i, e)| !matches!(e, SessionEvent::State(_)) || Some(*i) == last_state)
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
            buttons: 0,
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
        self.session = None;
        self.reset_remote_cursor();
        if let Some(fit) = &mut self.fit {
            fit.connected = false;
            fit.timer = None;
        }
        self.status = "Disconnected — use Reconnect or close this tab".into();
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

    fn desktop_point(&self, position: Point<Pixels>) -> Option<(u32, u32)> {
        let placement = self.placement.get()?;
        Some(map_to_desktop(placement.image, placement.desktop, position))
    }

    fn send_pointer(&mut self, position: Point<Pixels>, buttons: u8, wheel: i32) {
        if let (Some(session), Some((x, y))) = (&self.session, self.desktop_point(position)) {
            session.pointer(x, y, buttons, self.buttons, wheel);
        }
        self.buttons = buttons;
    }

    fn send_key(&self, key: &str, down: bool) {
        if let (Some(session), Some((scancode, keysym))) = (&self.session, keys::lookup(key)) {
            session.key(down, scancode, keysym);
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        let buttons = self.buttons & !button_bit(event.button);
        self.send_pointer(event.position, buttons, 0);
    }

    fn modifiers_changed(&mut self, next: Modifiers) {
        let previous = self.modifiers;
        for (was, now, key) in [
            (previous.shift, next.shift, "shift"),
            (previous.control, next.control, "control"),
            (previous.alt, next.alt, "alt"),
            (previous.platform, next.platform, "platform"),
        ] {
            if was != now {
                self.send_key(key, now);
            }
        }
        self.modifiers = next;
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
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        self.refresh_image();
        self.scale_factor = window.scale_factor();
        // RdpDesktopFit::setDesktop: a frame of another size may confirm or undo a request.
        if let (Some(fit), Some(image)) = (&mut self.fit, &self.image) {
            let size = image.size(0);
            let desktop = Some((size.width.0 as u32, size.height.0 as u32));
            if fit.desktop != desktop {
                fit.desktop = desktop;
                self.schedule_fit(cx);
            }
        }
        let image = self.image.clone();
        let placement = self.placement.clone();
        let laid_out = self.laid_out.clone();
        let view = cx.entity().downgrade();
        let surface = canvas(
            move |_, _, _| {},
            move |bounds, _, window, cx| {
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
                let target = fit(bounds, (w, h));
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
                let buttons = view.buttons;
                view.send_pointer(event.position, buttons, 0);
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
                let buttons = view.buttons | button_bit(event.button);
                view.send_pointer(event.position, buttons, 0);
            }))
            // GPUI has no element-level "any button up" listener; register each button.
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(|view, event: &ScrollEvent, _, _| {
                let lines = match event.delta {
                    ScrollDelta::Lines(delta) => delta.y.round() as i32,
                    ScrollDelta::Pixels(delta) => (f32::from(delta.y) / 20.).round() as i32,
                };
                if lines != 0 {
                    let buttons = view.buttons;
                    view.send_pointer(event.position, buttons, lines);
                }
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                view.send_key(&event.keystroke.key, true);
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _, cx| {
                view.send_key(&event.keystroke.key, false);
                cx.stop_propagation();
            }))
            .on_modifiers_changed(cx.listener(|view, event: &ModifiersChangedEvent, _, _| {
                view.modifiers_changed(event.modifiers);
            }))
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui_kit's `test` macro would shadow the built-in #[test].
    use super::{fit, map_to_desktop};
    use gpui_kit::{point, px, size, Bounds, Pixels};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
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
