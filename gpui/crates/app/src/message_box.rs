//! QMessageBox as the Qt app shows it on macOS with Fusion (measured with the
//! parity driver's `widgets QMessageBox`): the platform theme's 48 px alert icon
//! at 24,15, the plain-text label 14 px to its right wrapped at the message box's
//! 420 px soft width limit, and the QDialogButtonBox under the label, 16 px below
//! it, in the macOS order (Cancel left of the accept button), with 24 px side,
//! 15 px top and 20 px bottom margins.

use crate::options::{at, push_button_mnemonic, push_button_sized};
use crate::qtext::{self, Align, Weight};
use cmremote_theme::{font, CmTheme};
use gpui_kit::*;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Warning,
    Critical,
    Question,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Yes,
    Cancel,
    /// VncCertificateDialog's added buttons: "Always trust" (or "Replace and always
    /// trust", AcceptRole) and "Connect once" (ActionRole).
    TrustAlways,
    TrustReplace,
    TrustOnce,
}

impl Button {
    /// QPlatformTheme::defaultStandardButtonText with its mnemonic ("&Yes"), or the added
    /// button's text.
    fn text(self) -> (&'static str, Option<usize>) {
        match self {
            Button::Yes => ("Yes", Some(0)),
            Button::Cancel => ("Cancel", None),
            Button::TrustAlways => ("Always trust", None),
            Button::TrustReplace => ("Replace and always trust", None),
            Button::TrustOnce => ("Connect once", None),
        }
    }
    fn rejects(self) -> bool {
        self == Button::Cancel
    }
    /// QMessageBox::ActionRole: laid out at the button box's left.
    fn action(self) -> bool {
        self == Button::TrustOnce
    }
    /// The object name (the Qt dialogs' buttons, for the parity driver).
    pub fn name(self) -> &'static str {
        match self {
            Button::Yes => "yes",
            // QMessageBox's Cancel, or VncCertificateDialog's.
            Button::Cancel => "vncTrustCancel",
            Button::TrustAlways | Button::TrustReplace => "vncTrustAlways",
            Button::TrustOnce => "vncTrustOnce",
        }
    }
    pub fn label(self) -> &'static str {
        self.text().0
    }
    pub fn all() -> [Button; 5] {
        [Button::Yes, Button::Cancel, Button::TrustAlways, Button::TrustReplace, Button::TrustOnce]
    }
}

/// QPushButton::sizeHint's width with Fusion: QFontMetrics::size (the advance rounded up)
/// plus the button margins, at least 80 (measured with the drivers' `text-width`:
/// "Connect once" 83.25 → 98, "Replace and always trust" 149.09 → 164).
fn button_width(button: Button, cx: &mut App) -> f32 {
    let (text, _) = button.text();
    let advance = qtext::fonts(cx).map(|f| f.width(text, Weight::Regular, font::SIZE)).unwrap_or(0.).ceil();
    (advance + BUTTON_MARGINS).max(80.)
}

/// QDialog::finished with the pressed button (the escape button when closed).
pub struct Finished(pub Button);

impl EventEmitter<Finished> for MessageBox {}

pub struct MessageBox {
    icon: Icon,
    title: String,
    text: String,
    /// Left to right as the macOS button box lays them out.
    buttons: Vec<Button>,
    default: Button,
    focus: FocusHandle,
    done: bool,
}

const WIDTH: f32 = 420.;
const MARGIN_X: f32 = 24.;
const MARGIN_TOP: f32 = 15.;
const MARGIN_BOTTOM: f32 = 20.;
const ICON: f32 = 48.;
const ICON_SPACING: f32 = 14.;
const BUTTON_SPACING: f32 = 16.;
const LABEL_X: f32 = MARGIN_X + ICON + ICON_SPACING;
const LABEL_WIDTH: f32 = WIDTH - LABEL_X - MARGIN_X;
const BUTTON_MARGINS: f32 = 14.;

impl MessageBox {
    pub fn new(icon: Icon, title: &str, text: &str, buttons: &[Button], default: Button, cx: &mut Context<Self>) -> Self {
        // QDialogButtonBox::MacLayout: action buttons, then rejecting before accepting ones.
        let mut ordered: Vec<Button> = buttons.iter().copied().filter(|b| b.action()).collect();
        ordered.extend(buttons.iter().copied().filter(|b| b.rejects()));
        ordered.extend(buttons.iter().copied().filter(|b| !b.rejects() && !b.action()));
        Self { icon, title: title.into(), text: text.into(), buttons: ordered, default, focus: cx.focus_handle(), done: false }
    }

    pub fn has(&self, button: Button) -> bool {
        self.buttons.contains(&button)
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn press(&mut self, button: Button, cx: &mut Context<Self>) {
        if !self.done {
            self.done = true;
            cx.emit(Finished(button));
        }
    }

    /// QMessageBox's escape button: Cancel when there is one.
    pub fn escape(&mut self, cx: &mut Context<Self>) {
        let button = self.buttons.iter().copied().find(|b| b.rejects()).unwrap_or(self.default);
        self.press(button, cx);
    }

    /// QMessageBoxPrivate::updateSize: a text wider than the 420 px soft limit wraps; the
    /// label then is as wide as its longest word (a fingerprint), at least the soft limit's.
    fn label_width(&self, cx: &mut App) -> f32 {
        let longest = qtext::fonts(cx)
            .map(|fonts| self.text.split(['\n', ' ']).map(|word| fonts.width(word, Weight::Regular, font::SIZE)).fold(0., f32::max))
            .unwrap_or(0.);
        LABEL_WIDTH.max(longest.ceil())
    }

    fn lines(&self, cx: &mut App) -> usize {
        let width = self.label_width(cx);
        qtext::fonts(cx).map(|fonts| qtext::wrap(fonts, &self.text, Weight::Regular, font::SIZE, width).len()).unwrap_or(1)
    }

    pub fn size(&self, cx: &mut App) -> (f32, f32) {
        let label = (self.lines(cx) as f32 * qtext::LINE_SPACING).max(ICON);
        (LABEL_X + self.label_width(cx) + MARGIN_X, MARGIN_TOP + label + BUTTON_SPACING + 24. + MARGIN_BOTTOM)
    }
}

impl Render for MessageBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *CmTheme::get(cx);
        let (w, h) = self.size(cx);
        let label_h = self.lines(cx) as f32 * qtext::LINE_SPACING;
        let buttons_y = h - MARGIN_BOTTOM - 24.;
        let mut body = div()
            .id("message-box")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(p.window)
            .font_family(font::FAMILY)
            .text_size(px(font::SIZE))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => this.escape(cx),
                "enter" => {
                    let default = this.default;
                    this.press(default, cx);
                }
                _ => {}
            }));
        if let Some(image) = alert_image(self.icon, ICON, window.scale_factor(), crate::icons::Mode::Normal, cx) {
            body = body.child(at(MARGIN_X, MARGIN_TOP, ICON, ICON).child(img(image).size_full()));
        }
        // setTextFormat(Qt::PlainText): QLabel lays it out without the rich-text
        // label's half-pixel offset (as VncCredentialsDialog's error label).
        let label_w = self.label_width(cx);
        body = body.child(
            at(LABEL_X, MARGIN_TOP, label_w, label_h)
                .child(qtext::paragraph(self.text.clone(), p.window_text, Weight::Regular, Align::Left).size_full()),
        );
        // The button box spans the label's column: action buttons at its left, the others
        // right-aligned 6 px apart.
        let widths: Vec<(Button, f32)> = self.buttons.iter().map(|&b| (b, button_width(b, cx))).collect();
        let right: f32 = widths.iter().filter(|(b, _)| !b.action()).map(|(_, w)| w + 6.).sum::<f32>() - 6.;
        let mut left_x = LABEL_X;
        let mut right_x = w - MARGIN_X - right;
        for (button, width) in widths {
            let (text, mnemonic) = button.text();
            let x = if button.action() { left_x } else { right_x };
            let element = if mnemonic.is_some() {
                push_button_mnemonic(button.name(), x, buttons_y, text, mnemonic, button == self.default, true, &p)
            } else {
                push_button_sized(button.name(), x, buttons_y, width, text, button == self.default, true, &p)
            };
            body = body.child(element.on_click(cx.listener(move |this, _, _, cx| this.press(button, cx))));
            if button.action() {
                left_x += width + 6.;
            } else {
                right_x += width + 6.;
            }
        }
        body
    }
}

#[derive(Default)]
struct AlertIcons(std::collections::HashMap<(Icon, u32, u32, crate::icons::Mode), Option<Arc<RenderImage>>>);

impl Global for AlertIcons {}

/// QCommonStyle::standardIcon(SP_MessageBoxWarning / SP_MessageBoxCritical) on macOS,
/// painted at `logical` pixels: the QIcon holds the Cocoa theme's pixmaps at its
/// IconPixmapSizes (16 … 512 px); QIcon::pixmap takes the smallest one covering the
/// device size and smooth-scales it down, then applies the icon mode.
pub fn alert_image(icon: Icon, logical: f32, scale: f32, mode: crate::icons::Mode, cx: &mut App) -> Option<Arc<RenderImage>> {
    let device = (logical * scale).round() as u32;
    let key = (icon, device, (logical * 100.).round() as u32, mode);
    if let Some(found) = cx.try_global::<AlertIcons>().and_then(|icons| icons.0.get(&key)) {
        return found.clone();
    }
    let image = source_pixels(icon, device).map(|mut rgba| {
        match mode {
            crate::icons::Mode::Normal => {}
            crate::icons::Mode::Disabled(window) => crate::icons::disabled_image(&mut rgba, window),
            crate::icons::Mode::Selected(highlight) => crate::icons::selected_image(&mut rgba, highlight),
        }
        // RenderImage holds BGRA.
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]))
    });
    cx.default_global::<AlertIcons>().0.insert(key, image.clone());
    image
}

/// The image `alert_image` paints, straight-alpha RGBA (the parity driver's `icon-pixmap`).
pub fn alert_pixels(icon: Icon, logical: f32, scale: f32) -> Option<image::RgbaImage> {
    source_pixels(icon, (logical * scale).round() as u32)
}

/// QIcon::pixmap at `device` pixels: the smallest source size covering it, smooth-scaled down.
/// Warning and Critical come from the Cocoa theme (16 … 512 px). Qt 6.12's Cocoa theme has
/// no question pixmap, so QCommonStyle's own question icon (32, 64, 128 px) is used.
fn source_pixels(icon: Icon, device: u32) -> Option<image::RgbaImage> {
    let sizes: &[u32] = if icon == Icon::Question { &[32, 64, 128] } else { &[16, 32, 64, 128, 256, 512] };
    let source = sizes.iter().copied().find(|&s| s >= device).unwrap_or(*sizes.last()?);
    let rgba = if icon == Icon::Question {
        let bytes = cmremote_assets::bytes(&format!("qt-style/messagebox-question-{source}.png"))?;
        image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?.to_rgba8()
    } else {
        platform_icon(icon, source)?
    };
    Some(if source == device { rgba } else { downscale(&rgba, device) })
}

// objc 0.2's msg_send! checks a `cargo-clippy` feature this crate doesn't declare.
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn platform_icon(icon: Icon, device: u32) -> Option<image::RgbaImage> {
    use objc::runtime::{Object, NO};
    use objc::{class, msg_send, sel, sel_impl};
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        size: Size,
    }
    unsafe impl objc::Encode for Size {
        fn encode() -> objc::Encoding {
            unsafe { objc::Encoding::from_str("{CGSize=dd}") }
        }
    }
    unsafe impl objc::Encode for Rect {
        fn encode() -> objc::Encoding {
            unsafe { objc::Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
        }
    }
    let type_code = match icon {
        Icon::Warning => c"'caut'",
        Icon::Critical => c"'stop'",
        Icon::Question => return None,
    };
    unsafe {
        let pool: *mut Object = msg_send![class!(NSAutoreleasePool), new];
        let result = (|| {
            let workspace: *mut Object = msg_send![class!(NSWorkspace), sharedWorkspace];
            let file_type: *mut Object = msg_send![class!(NSString), stringWithUTF8String: type_code.as_ptr()];
            let image: *mut Object = msg_send![workspace, iconForFileType: file_type];
            if image.is_null() {
                return None;
            }
            // qt_mac_toQImage: a premultiplied sRGB bitmap context (QMacCGContext) scaled to
            // the device pixel ratio, wrapped in an unflipped NSGraphicsContext.
            let space = core_graphics::color_space::CGColorSpace::create_with_name(core_graphics::color_space::kCGColorSpaceSRGB)?;
            let mut bitmap = core_graphics::context::CGContext::create_bitmap_context(
                None,
                device as usize,
                device as usize,
                8,
                device as usize * 4,
                &space,
                core_graphics::base::kCGImageAlphaPremultipliedLast | core_graphics::base::kCGBitmapByteOrder32Big,
            );
            let ratio = f64::from(device) / f64::from(ICON);
            bitmap.scale(ratio, ratio);
            let points = Size { width: f64::from(ICON), height: f64::from(ICON) };
            let cg = {
                use core_graphics::context::CGContextRef;
                use foreign_types::ForeignTypeRef;
                let reference: &CGContextRef = &bitmap;
                reference.as_ptr() as *mut std::ffi::c_void
            };
            let context: *mut Object = msg_send![class!(NSGraphicsContext), graphicsContextWithCGContext: cg flipped: NO];
            let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
            let _: () = msg_send![class!(NSGraphicsContext), setCurrentContext: context];
            let rect = Rect { x: 0., y: 0., size: points };
            let _: () = msg_send![image, drawInRect: rect];
            let _: () = msg_send![context, flushGraphics];
            let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
            let mut pixels = bitmap.data().to_vec();
            // The bitmap is premultiplied; GPUI's images are straight alpha.
            for p in pixels.chunks_exact_mut(4) {
                let a = u32::from(p[3]);
                if a > 0 && a < 255 {
                    for c in &mut p[..3] {
                        *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
            image::RgbaImage::from_raw(device, device, pixels)
        })();
        let _: () = msg_send![pool, drain];
        result
    }
}

/// QImage::scaled(SmoothTransformation) when shrinking: each output pixel is the
/// area-weighted average of the premultiplied source pixels it covers.
fn downscale(image: &image::RgbaImage, size: u32) -> image::RgbaImage {
    let (w, _) = image.dimensions();
    let ratio = w as f32 / size as f32;
    let mut out = image::RgbaImage::new(size, size);
    for oy in 0..size {
        let (y0, y1) = (oy as f32 * ratio, (oy + 1) as f32 * ratio);
        for ox in 0..size {
            let (x0, x1) = (ox as f32 * ratio, (ox + 1) as f32 * ratio);
            let mut sum = [0f32; 4];
            for sy in y0.floor() as u32..(y1.ceil() as u32).min(w) {
                let wy = (y1.min(sy as f32 + 1.) - y0.max(sy as f32)).max(0.);
                for sx in x0.floor() as u32..(x1.ceil() as u32).min(w) {
                    let wx = (x1.min(sx as f32 + 1.) - x0.max(sx as f32)).max(0.);
                    let p = image.get_pixel(sx, sy).0;
                    let a = p[3] as f32 / 255.;
                    let weight = wx * wy;
                    for i in 0..3 {
                        sum[i] += p[i] as f32 * a * weight;
                    }
                    sum[3] += p[3] as f32 * weight;
                }
            }
            let area = ratio * ratio;
            let alpha = sum[3] / area;
            let px = if alpha <= 0. {
                [0, 0, 0, 0]
            } else {
                let un = |c: f32| (c / area / (alpha / 255.)).round().clamp(0., 255.) as u8;
                [un(sum[0]), un(sum[1]), un(sum[2]), alpha.round() as u8]
            };
            out.put_pixel(ox, oy, image::Rgba(px));
        }
    }
    out
}

#[cfg(not(target_os = "macos"))]
fn platform_icon(_: Icon, _: u32) -> Option<image::RgbaImage> {
    None
}

/// The open message box, so the parity driver can reach it.
#[derive(Default)]
pub struct MessageBoxWindow(pub Option<(AnyWindowHandle, Entity<MessageBox>)>);

impl Global for MessageBoxWindow {}

pub fn current(cx: &App) -> Option<(AnyWindowHandle, Entity<MessageBox>)> {
    cx.try_global::<MessageBoxWindow>().and_then(|w| w.0.clone())
}

/// Opens a non-modal message box over `main` (QMessageBox::show with a parent).
/// QDialog::adjustPosition centers it as the VNC prompt (measured: a 420 × 395 box
/// over a 1129 × 603 main window has its frame at +344,+64), as if 20 px wider and
/// 16 px taller, under a 32 px title bar.
pub fn open(main: Bounds<Pixels>, build: impl FnOnce(&mut Context<MessageBox>) -> MessageBox, parity: bool, cx: &mut App) -> Option<Entity<MessageBox>> {
    close(cx);
    let entity = cx.new(build);
    let (w, h) = entity.update(cx, |dialog, cx| dialog.size(cx));
    let title = entity.read(cx).title().to_string();
    let x = (f32::from(main.size.width) / 2.).floor() - ((w + 20.) / 2.).floor();
    let y = (f32::from(main.size.height) / 2.).floor() - ((h + 16.) / 2.).floor() - 32.;
    let options = WindowOptions {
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
    let dialog = entity.clone();
    let focus = entity.read(cx).focus.clone();
    let _ = handle.update(cx, |_, window, cx| {
        window.focus(&focus, cx);
        // The title bar's close button is the escape button.
        window.on_window_should_close(cx, move |_, cx| {
            dialog.update(cx, |dialog, cx| dialog.escape(cx));
            false
        });
    });
    cx.set_global(MessageBoxWindow(Some((handle, entity.clone()))));
    Some(entity)
}

pub fn close(cx: &mut App) {
    if let Some((handle, _)) = current(cx) {
        cx.set_global(MessageBoxWindow(None));
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}
