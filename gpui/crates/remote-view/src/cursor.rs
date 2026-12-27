//! Server cursors (framework limitation L5): GPUI only offers its fixed set of
//! system cursors, so while the pointer is over the presented desktop the view
//! sets a native cursor itself, as Qt's `DesktopView::refreshRemoteCursor` does
//! with `QCursor(QPixmap, hotspot)`.
//!
//! GPUI applies its cursor through AppKit cursor rects and invalidates them only
//! when its style changes, so a cursor set here stays until the pointer leaves the
//! desktop (the view then restores the arrow) or GPUI's style changes.

use cmremote_remote_protocols::{Cursor, RemoteCursor};

/// `scaleRemoteCursor`: the cursor at the desktop's presentation scale, in device
/// pixels (at most 1024), with its hotspot in logical pixels.
pub fn scale(cursor: &Cursor, desktop: (u32, u32), presentation: (f32, f32), dpr: f32) -> Option<(image::RgbaImage, (f32, f32))> {
    if desktop.0 == 0 || desktop.1 == 0 || presentation.0 <= 0. || presentation.1 <= 0. || dpr <= 0. || cursor.width == 0 || cursor.height == 0 {
        return None;
    }
    let scale = (presentation.0 / desktop.0 as f32).min(presentation.1 / desktop.1 as f32);
    let physical = (scale * dpr).min(1024. / cursor.width.max(cursor.height) as f32);
    let size = (((cursor.width as f32 * physical).round() as u32).max(1), ((cursor.height as f32 * physical).round() as u32).max(1));
    // The protocol delivers straight-alpha BGRA; scale in RGBA.
    let mut rgba = image::RgbaImage::from_raw(cursor.width, cursor.height, cursor.bgra.clone())?;
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let scaled = image::imageops::resize(&rgba, size.0, size.1, image::imageops::FilterType::Triangle);
    let bound = |value: f32, extent: u32| value.round().clamp(0., ((extent as f32 / dpr).ceil() - 1.).max(0.));
    let hotspot = (bound(cursor.hot.0 as f32 * physical / dpr, size.0), bound(cursor.hot.1 as f32 * physical / dpr, size.1));
    Some((scaled, hotspot))
}

/// A native cursor the view can set.
pub struct NativeCursor {
    handle: platform::Handle,
    /// The image in device pixels and the hotspot in logical pixels.
    size: (u32, u32),
    hotspot: (f32, f32),
}

impl NativeCursor {
    /// A bitmap cursor: `image` in device pixels shown at `dpr`, hotspot in logical pixels.
    pub fn bitmap(image: &image::RgbaImage, hotspot: (f32, f32), dpr: f32) -> Option<Self> {
        platform::bitmap(image, hotspot, dpr).map(|handle| Self { handle, size: image.dimensions(), hotspot })
    }

    /// Qt::BlankCursor.
    pub fn blank() -> Option<Self> {
        let image = image::RgbaImage::new(1, 1);
        platform::bitmap(&image, (0., 0.), 1.).map(|handle| Self { handle, size: (1, 1), hotspot: (0., 0.) })
    }

    pub fn set(&self) {
        platform::set(&self.handle);
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn hotspot(&self) -> (f32, f32) {
        self.hotspot
    }
}

/// Restores the arrow (QWidget::unsetCursor over GPUI's default style).
pub fn set_arrow() {
    platform::arrow();
}

/// The native cursor for a remote cursor at the current presentation, or None for the
/// default (local) cursor.
pub fn native(cursor: &RemoteCursor, desktop: (u32, u32), presentation: (f32, f32), dpr: f32) -> Option<NativeCursor> {
    match cursor {
        RemoteCursor::Default => None,
        RemoteCursor::Hidden => NativeCursor::blank(),
        RemoteCursor::Bitmap(bitmap) => {
            let (image, hotspot) = scale(bitmap, desktop, presentation, dpr)?;
            NativeCursor::bitmap(&image, hotspot, dpr)
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc 0.2's msg_send! checks a `cargo-clippy` feature.
mod platform {
    use objc::runtime::{Object, NO, YES};
    use objc::{class, msg_send, sel, sel_impl};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    unsafe impl objc::Encode for Size {
        fn encode() -> objc::Encoding {
            unsafe { objc::Encoding::from_str("{CGSize=dd}") }
        }
    }
    unsafe impl objc::Encode for Point {
        fn encode() -> objc::Encoding {
            unsafe { objc::Encoding::from_str("{CGPoint=dd}") }
        }
    }

    /// A retained NSCursor.
    pub struct Handle(*mut Object);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _: () = msg_send![self.0, release];
            }
        }
    }

    pub fn bitmap(image: &image::RgbaImage, hotspot: (f32, f32), dpr: f32) -> Option<Handle> {
        let (w, h) = image.dimensions();
        unsafe {
            let space: *mut Object = msg_send![class!(NSString), stringWithUTF8String: c"NSDeviceRGBColorSpace".as_ptr()];
            let rep: *mut Object = msg_send![class!(NSBitmapImageRep), alloc];
            let planes: *mut *mut u8 = std::ptr::null_mut();
            // NSBitmapFormatAlphaNonpremultiplied: the pixels are straight alpha.
            let rep: *mut Object = msg_send![rep, initWithBitmapDataPlanes: planes pixelsWide: w as isize pixelsHigh: h as isize
                bitsPerSample: 8isize samplesPerPixel: 4isize hasAlpha: YES isPlanar: NO colorSpaceName: space
                bitmapFormat: 2usize bytesPerRow: (w * 4) as isize bitsPerPixel: 32isize];
            if rep.is_null() {
                return None;
            }
            let data: *mut u8 = msg_send![rep, bitmapData];
            if data.is_null() {
                let _: () = msg_send![rep, release];
                return None;
            }
            std::ptr::copy_nonoverlapping(image.as_raw().as_ptr(), data, (w * h * 4) as usize);
            let points = Size { width: f64::from(w) / f64::from(dpr), height: f64::from(h) / f64::from(dpr) };
            let _: () = msg_send![rep, setSize: points];
            let ns_image: *mut Object = msg_send![class!(NSImage), alloc];
            let ns_image: *mut Object = msg_send![ns_image, initWithSize: points];
            let _: () = msg_send![ns_image, addRepresentation: rep];
            let _: () = msg_send![rep, release];
            let cursor: *mut Object = msg_send![class!(NSCursor), alloc];
            let hot = Point { x: f64::from(hotspot.0), y: f64::from(hotspot.1) };
            let cursor: *mut Object = msg_send![cursor, initWithImage: ns_image hotSpot: hot];
            let _: () = msg_send![ns_image, release];
            (!cursor.is_null()).then_some(Handle(cursor))
        }
    }

    pub fn set(handle: &Handle) {
        unsafe {
            let _: () = msg_send![handle.0, set];
        }
    }

    pub fn arrow() {
        unsafe {
            let arrow: *mut Object = msg_send![class!(NSCursor), arrowCursor];
            let _: () = msg_send![arrow, set];
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub struct Handle;
    pub fn bitmap(_: &image::RgbaImage, _: (f32, f32), _: f32) -> Option<Handle> {
        None
    }
    pub fn set(_: &Handle) {}
    pub fn arrow() {}
}

#[cfg(test)]
mod tests {
    use super::scale;
    use cmremote_remote_protocols::Cursor;

    #[test]
    fn scales_with_the_presentation_like_qt() {
        let cursor = Cursor { hot: (4, 6), width: 32, height: 32, bgra: vec![255; 32 * 32 * 4] };
        // A 1280×800 desktop shown at 640×400 on a 2× display: one device pixel per desktop pixel.
        let (image, hotspot) = scale(&cursor, (1280, 800), (640., 400.), 2.).unwrap();
        assert_eq!(image.dimensions(), (32, 32));
        assert_eq!(hotspot, (2., 3.));
        // Unscaled at 1×.
        let (image, hotspot) = scale(&cursor, (1280, 800), (1280., 800.), 1.).unwrap();
        assert_eq!((image.dimensions(), hotspot), ((32, 32), (4., 6.)));
    }
}
