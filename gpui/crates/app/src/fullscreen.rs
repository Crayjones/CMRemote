//! A session in its own fullscreen window (FullscreenWindow, SessionFullscreenController).
//!
//! MainWindow::fullscreenPane moves the session's dock into a new window, which goes
//! fullscreen with every bar hidden: the session fills the screen. A connection bar is
//! laid over its top center: a pin, the session's title, then Minimize, Exit fullscreen
//! and Close connection. Unpinned, the bar slides above the top edge once the pointer
//! has been away from it for 900 ms (1500 ms after entering), and slides back when the
//! pointer touches the top 3 px. The pin is shared by every fullscreen window.
//!
//! Layout as Qt lays it out (the Qt driver's `widgets FullscreenWindow`): the bar is a
//! 386 × 34 StyledPanel frame at ((width − 386) / 2, 0); inside its 1 px frame and the
//! 8, 3 margins, 28 × 26 tool buttons at x 9, 285, 317 and 349 and the 240 px title at 41.

use crate::fusion;
use crate::icons;
use crate::qtext::{self, Align, Weight};
use crate::shell::Shell;
use cmremote_theme::{font, CmTheme, Palette};
use gpui_kit::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const BAR: (f32, f32) = (386., 34.);
const BUTTON: (f32, f32) = (28., 26.);
const TITLE: (f32, f32, f32) = (41., 4., 240.);
const REVEAL_EDGE: f32 = 3.;
const RETRACT_DELAY: Duration = Duration::from_millis(900);
const INITIAL_RETRACT_DELAY: Duration = Duration::from_millis(1500);
const TRACK: Duration = Duration::from_millis(80);
const SLIDE: Duration = Duration::from_millis(160);

/// The bar's tool buttons, by Qt object name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Pin,
    Minimize,
    Exit,
    Close,
}

impl Button {
    pub const ALL: [Button; 4] = [Button::Pin, Button::Minimize, Button::Exit, Button::Close];

    pub fn name(self) -> &'static str {
        match self {
            Button::Pin => "pinFullscreenBar",
            Button::Minimize => "minimizeFullscreenConnection",
            Button::Exit => "exitSessionFullscreen",
            Button::Close => "closeFullscreenConnection",
        }
    }

    pub fn from_name(name: &str) -> Option<Button> {
        Self::ALL.into_iter().find(|b| b.name() == name)
    }

    fn x(self) -> f32 {
        match self {
            Button::Pin => 9.,
            Button::Minimize => 285.,
            Button::Exit => 317.,
            Button::Close => 349.,
        }
    }

    /// QStyle::SP_TitleBarMinButton, SP_TitleBarNormalButton, SP_TitleBarCloseButton.
    fn icon(self) -> Option<&'static str> {
        match self {
            Button::Pin => None,
            Button::Minimize => Some("qt-style/titlebar-min.png"),
            Button::Exit => Some("qt-style/titlebar-normal.png"),
            Button::Close => Some("qt-style/titlebar-close.png"),
        }
    }
}

/// SessionFullscreenController::pinned_, shared by every fullscreen window.
#[derive(Default)]
struct PinnedBar(bool);

impl Global for PinnedBar {}

pub fn pinned(cx: &App) -> bool {
    cx.try_global::<PinnedBar>().is_some_and(|p| p.0)
}

/// `exited` (Exit fullscreen, or the window left fullscreen) and `closeRequested`
/// (Close connection, or the window's close button).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Exit,
    Close,
}

impl EventEmitter<Event> for Fullscreen {}

pub struct Fullscreen {
    shell: WeakEntity<Shell>,
    id: u64,
    title: String,
    /// Parity runs keep the window hidden: no native fullscreen, no animation.
    parity: bool,
    shown: bool,
    /// The bar's top edge, and a running slide (from, to, start).
    y: f32,
    slide: Option<(f32, f32, Instant)>,
    away_since: Option<Instant>,
    /// The window has reached fullscreen (leaving it afterwards exits).
    entered: bool,
    minimizing: bool,
    minimized: bool,
    minimize_checks: u32,
    pressed: Option<Button>,
    /// Whether the session's view had keyboard focus in the active window at the last render.
    focused: bool,
    /// The parity driver's pointer (the window is never under the real one).
    pointer: Option<Point<Pixels>>,
    tracker: Option<Task<()>>,
    minimizer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Fullscreen {
    fn new(shell: WeakEntity<Shell>, id: u64, title: String, parity: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            // eventFilter's WindowStateChange: leaving fullscreen other than by Minimize exits.
            cx.observe_window_bounds(window, |this, window, cx| this.window_state(window, cx)),
            cx.observe_window_activation(window, |this, window, cx| this.window_state(window, cx)),
        ];
        let mut this = Self {
            shell,
            id,
            title,
            parity,
            shown: true,
            y: 0.,
            slide: None,
            away_since: None,
            entered: false,
            minimizing: false,
            minimized: false,
            minimize_checks: 0,
            pressed: None,
            focused: false,
            pointer: None,
            tracker: None,
            minimizer: None,
            _subscriptions: subscriptions,
        };
        let pinned = pinned(cx);
        this.set_pinned(pinned, cx);
        this.place(true, false);
        this.tracker = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(TRACK).await;
            if this.update_in(cx, |this, window, cx| this.track(window, cx)).is_err() {
                break;
            }
        }));
        this
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn minimizing(&self) -> bool {
        self.minimizing
    }

    /// The bar's top edge now.
    pub fn bar_y(&self) -> f32 {
        self.current_y()
    }

    pub fn set_pointer(&mut self, pointer: Point<Pixels>) {
        self.pointer = Some(pointer);
    }

    /// SessionFullscreenController::setPinned.
    pub fn set_pinned(&mut self, pinned: bool, cx: &mut Context<Self>) {
        cx.set_global(PinnedBar(pinned));
        self.away_since = if pinned { None } else { Some(Instant::now() - RETRACT_DELAY + INITIAL_RETRACT_DELAY) };
        if pinned {
            self.place(true, true);
        }
        cx.notify();
    }

    fn current_y(&self) -> f32 {
        match self.slide {
            Some((from, to, start)) => {
                let t = (start.elapsed().as_secs_f32() / SLIDE.as_secs_f32()).min(1.);
                // OutCubic while showing, InCubic while hiding.
                let eased = if to > from { 1. - (1. - t).powi(3) } else { t.powi(3) };
                (from + (to - from) * eased).round()
            }
            None => self.y,
        }
    }

    /// SessionFullscreenController::place.
    fn place(&mut self, shown: bool, animate: bool) {
        let target = if shown { 0. } else { -BAR.1 };
        let from = self.current_y();
        self.shown = shown;
        self.y = target;
        self.slide = (animate && !self.parity && from != target).then(|| (from, target, Instant::now()));
    }

    /// SessionFullscreenController::track, every 80 ms.
    fn track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let width = f32::from(window.viewport_size().width);
        let pointer = self.pointer.unwrap_or_else(|| window.mouse_position());
        let (x, y) = (f32::from(pointer.x), f32::from(pointer.y));
        let at_edge = y <= REVEAL_EDGE && x >= 0. && x < width;
        let left = ((width - BAR.0) / 2.).floor();
        // The bar's rect adjusted (−12, 0, 12, 24).
        let reach = x >= left - 12. && x < left + BAR.0 + 12. && y >= 0. && y < BAR.1 + 24.;
        if !self.shown {
            if at_edge {
                self.away_since = None;
                self.place(true, true);
                cx.notify();
            }
            return;
        }
        if pinned(cx) {
            return;
        }
        let now = Instant::now();
        if reach {
            self.away_since = None;
            return;
        }
        match self.away_since {
            None => self.away_since = Some(now),
            Some(since) if now.duration_since(since) >= RETRACT_DELAY => {
                self.away_since = None;
                self.place(false, true);
                cx.notify();
            }
            Some(_) => {}
        }
    }

    fn window_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.parity {
            return;
        }
        if window.is_fullscreen() {
            self.entered = true;
        } else if self.entered && !self.minimizing {
            self.entered = false;
            cx.emit(Event::Exit);
        }
    }

    /// The Minimize button: AppKit cannot miniaturize a fullscreen window, so it leaves
    /// fullscreen first; back from the Dock it returns to fullscreen
    /// (SessionFullscreenController::watchMinimize).
    pub fn minimize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.minimizing = true;
        self.minimized = false;
        self.minimize_checks = 0;
        cx.notify();
        if self.parity {
            return;
        }
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else {
            window.minimize_window();
        }
        self.minimizer = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            match this.update_in(cx, |this, window, cx| this.watch_minimize(window, cx)) {
                Ok(true) => {}
                _ => break,
            }
        }));
    }

    fn watch_minimize(&mut self, window: &mut Window, _: &mut Context<Self>) -> bool {
        if !self.minimizing {
            return false;
        }
        if !window.is_visible() && !window.is_fullscreen() {
            self.minimized = true;
            return true;
        }
        if self.minimized {
            // Back from the Dock.
            self.minimizing = false;
            self.minimized = false;
            if !window.is_fullscreen() {
                self.entered = false;
                window.toggle_fullscreen();
            }
            return false;
        }
        self.minimize_checks += 1;
        // Leaving fullscreen animates; minimize once it has finished, and ask again if
        // AppKit dropped the request.
        if !window.is_fullscreen() && (self.minimize_checks == 1 || self.minimize_checks % 5 == 0) {
            window.minimize_window();
        }
        if self.minimize_checks > 50 {
            self.minimizing = false;
            return false;
        }
        true
    }

    /// A tool button's click.
    pub fn click(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        match button {
            Button::Pin => {
                let pinned = !pinned(cx);
                self.set_pinned(pinned, cx);
            }
            Button::Minimize => self.minimize(window, cx),
            Button::Exit => cx.emit(Event::Exit),
            Button::Close => cx.emit(Event::Close),
        }
    }

    fn tool_button(&self, button: Button, p: &Palette, scale: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let down = self.pressed == Some(button) || (button == Button::Pin && pinned(cx));
        let icon = match button.icon() {
            Some(path) => icons::icon_filtered(path, false, icons::Mode::Normal, scale, icons::Filter::Smooth, cx),
            None => pin_image(p.button_text, scale, cx),
        };
        let mut cell = div()
            .id(button.name())
            .absolute()
            .left(px(button.x()))
            .top(px(4.))
            .w(px(BUTTON.0))
            .h(px(BUTTON.1))
            .child(fusion::panel_button(p, BUTTON.0, BUTTON.1, down));
        if let Some(icon) = icon {
            cell = cell.child(div().absolute().left(px(6.)).top(px(5.)).size(px(16.)).child(img(ImageSource::Render(icon)).size(px(16.))));
        }
        // Qt's tool tips ("Pin the bar in place" / "Unpin: hide the bar above the screen
        // edge", "Minimize", "Exit fullscreen", "Close connection") wait for the tool tip port.
        cell.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.pressed = Some(button);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.pressed = None;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pressed = None;
                this.click(button, window, cx);
            }))
    }

    /// The connection bar (QFrame fullscreenBar): the window color, PE_Frame's 1 px line,
    /// the pin, the title and the three window buttons.
    fn bar(&self, p: &Palette, scale: f32, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .absolute()
            .size_full()
            .bg(p.window)
            .child(div().absolute().size_full().border_1().border_color(fusion::frame_color(p)))
            // QLabel: left aligned, vertically centered, clipped to its 240 px.
            .child(
                div()
                    .absolute()
                    .left(px(TITLE.0))
                    .top(px(TITLE.1))
                    .w(px(TITLE.2))
                    .h(px(BUTTON.1))
                    .overflow_hidden()
                    .child(qtext::text(self.title.clone(), p.window_text, Weight::Regular, Align::Left, false).size_full()),
            );
        for button in Button::ALL {
            bar = bar.child(self.tool_button(button, p, scale, cx));
        }
        bar
    }
}

impl Render for Fullscreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *CmTheme::get(cx);
        let scale = window.scale_factor();
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        if let Some((_, to, start)) = self.slide {
            if start.elapsed() >= SLIDE {
                self.slide = None;
                self.y = to;
            } else {
                window.request_animation_frame();
            }
        }
        // SessionClipboard focus: the session's view has keyboard focus in the active window.
        let id = self.id;
        let shell = self.shell.clone();
        cx.defer_in(window, move |this, window, cx| {
            let Some(shell) = shell.upgrade() else { return };
            let focused = shell.read(cx).session_focus_handle(id, cx).is_some_and(|f| f.is_focused(window)) && window.is_window_active();
            if focused != this.focused {
                this.focused = focused;
                shell.update(cx, |shell, cx| shell.refresh_clipboard_focus(None, cx));
            }
        });
        let body = self.shell.upgrade().and_then(|shell| {
            let shell = shell.read(cx);
            shell.sessions.iter().find(|tab| tab.id == self.id).map(|tab| crate::shell::session_body(tab, w, h, &p, cx))
        });
        let bar_y = self.current_y();
        let left = ((w - BAR.0) / 2.).floor();
        div()
            .id("fullscreen-window")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.window)
            .font_family(font::FAMILY)
            .text_size(px(font::SIZE))
            .line_height(px(font::LINE_HEIGHT))
            .text_color(p.window_text)
            .children(body)
            .child(div().absolute().left(px(left)).top(px(bar_y)).w(px(BAR.0)).h(px(BAR.1)).child(self.bar(&p, scale, cx)))
    }
}

/// The pin icon (SessionFullscreenController's pinIcon in the ButtonText color): Qt's
/// pixels, tinted.
fn pin_image(color: Rgba, scale: f32, cx: &mut App) -> Option<Arc<RenderImage>> {
    #[derive(Default)]
    struct Pins(HashMap<([u8; 3], u32), Option<Arc<RenderImage>>>);
    impl Global for Pins {}
    let rgb = icons::Mode::rgb(color);
    let device = (16. * scale).round() as u32;
    if let Some(found) = cx.default_global::<Pins>().0.get(&(rgb, device)) {
        return found.clone();
    }
    let image = cmremote_assets::bytes("qt-style/fullscreen-pin.png")
        .and_then(|bytes| image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok())
        .map(|image| {
            let mut rgba = image.to_rgba8();
            if rgba.width() != device {
                rgba = image::imageops::resize(&rgba, device, device, image::imageops::FilterType::Triangle);
            }
            // RenderImage holds BGRA.
            for pixel in rgba.pixels_mut() {
                pixel.0 = [rgb[2], rgb[1], rgb[0], pixel.0[3]];
            }
            Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]))
        });
    cx.default_global::<Pins>().0.insert((rgb, device), image.clone());
    image
}

/// FullscreenWindow: a window titled like the session, at the main window's bounds,
/// which then goes fullscreen. Parity runs keep it hidden and windowed.
pub fn open(shell: WeakEntity<Shell>, id: u64, title: &str, bounds: Bounds<Pixels>, parity: bool, show: bool, cx: &mut App) -> Option<(AnyWindowHandle, Entity<Fullscreen>)> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(title.to_string().into()), ..Default::default() }),
        focus: !parity,
        show: !parity || show,
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        ..Default::default()
    };
    let title = title.to_string();
    let (handle, view) = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Fullscreen::new(shell, id, title, parity, window, cx))).ok()?;
    let weak = view.downgrade();
    let _ = handle.update(cx, |_, window, cx| {
        // FullscreenWindow::closeEvent: the shell decides (closeRequested).
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak.update(cx, |_, cx| cx.emit(Event::Close));
            false
        });
        if !parity {
            window.toggle_fullscreen();
        }
    });
    Some((handle, view))
}
