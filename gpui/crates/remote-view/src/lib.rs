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

use cmremote_remote_protocols::{keys, Session, SessionState, Target};
use futures::StreamExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use smallvec::smallvec;

/// Qt `QWidget#sessionSurface` (theme.qss) and `QLabel#sessionMessage`.
const SESSION_SURFACE: u32 = 0x191919;
const SESSION_MESSAGE: u32 = 0xdddddd;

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

pub struct RemoteDesktopView {
    session: Option<Session>,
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
}

impl EventEmitter<RemoteDesktopEvent> for RemoteDesktopView {}

impl RemoteDesktopView {
    pub fn connect(target: Target, cx: &mut Context<Self>) -> Self {
        let (frame_tx, mut frame_rx) = futures::channel::mpsc::unbounded::<()>();
        let (state_tx, mut state_rx) = futures::channel::mpsc::unbounded::<SessionState>();
        let session = Session::start(
            target,
            move || { let _ = frame_tx.unbounded_send(()); },
            move |state| { let _ = state_tx.unbounded_send(state); },
        );
        let (session, status) = match session {
            Ok(session) => (Some(session), "Connecting…".into()),
            Err(error) => (None, error.into()),
        };
        let pump = cx.spawn(async move |this, cx| {
            loop {
                futures::select! {
                    frame = frame_rx.next() => if frame.is_none() { break },
                    state = state_rx.next() => match state {
                        Some(state) => {
                            if this.update(cx, |view, cx| view.state_changed(state, cx)).is_err() { break }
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
    pub fn session(&self) -> Option<&Session> { self.session.as_ref() }

    /// Ends the session (Session's Drop stops the protocol thread and joins it).
    pub fn disconnect(&mut self) {
        self.session = None;
        self.status = "Disconnected.".into();
    }

    fn state_changed(&mut self, state: SessionState, cx: &mut Context<Self>) {
        self.status = match &state {
            SessionState::Connecting => "Connecting…".into(),
            SessionState::Connected => SharedString::default(),
            SessionState::Disconnected => "Disconnected".into(),
            SessionState::Failed(message) => format!("Connection failed: {message}").into(),
        };
        cx.emit(RemoteDesktopEvent::StateChanged(state));
        cx.notify();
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
        let image = self.image.clone();
        let placement = self.placement.clone();
        let surface = canvas(
            move |_, _, _| {},
            move |bounds, _, window, _| {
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
            .bg(rgb(SESSION_SURFACE))
            .child(surface)
            .when(!self.status.is_empty(), |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(SESSION_MESSAGE))
                        .child(self.status.clone()),
                )
            })
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, _| {
                let buttons = view.buttons;
                view.send_pointer(event.position, buttons, 0);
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
