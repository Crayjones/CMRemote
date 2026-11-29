//! PointerCapture (PointerCapture.cpp, PointerCaptureMac.mm): locks the local pointer to
//! the desktop and reports raw motion deltas in local points, for games and other
//! relative-mouse applications.
//!
//! macOS detaches the cursor from the mouse (CGAssociateMouseAndMouseCursorPosition)
//! after warping it to the desktop's centre, and hides it. Qt reads the deltas with a
//! local NSEvent monitor; here the view reads them from the mouse event being dispatched
//! (`[NSApp currentEvent]`), which is the same NSEvent.
//!
//! Parity runs never touch the user's pointer: `set_native(false)` makes capture a state
//! only, fed by the driver's motion.

use std::sync::atomic::{AtomicBool, Ordering};

static NATIVE: AtomicBool = AtomicBool::new(true);

/// Whether capture detaches and hides the real pointer (off in parity runs).
pub fn set_native(native: bool) {
    NATIVE.store(native, Ordering::Relaxed);
}

pub fn native() -> bool {
    NATIVE.load(Ordering::Relaxed)
}

/// An active capture; dropping it gives the pointer back.
pub struct Capture {
    native: bool,
}

impl Capture {
    /// rmNativePointerCaptureStart: `centre` in global display points (top-left origin).
    pub fn start(centre: (f64, f64)) -> Option<Capture> {
        if !native() {
            return Some(Capture { native: false });
        }
        if platform::start(centre) { Some(Capture { native: true }) } else { None }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.native {
            platform::stop();
        }
    }
}

/// The motion deltas of the mouse event being dispatched (NSEvent deltaX/deltaY).
pub fn current_delta() -> Option<(f64, f64)> {
    platform::current_delta()
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod platform {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWarpMouseCursorPosition(point: CgPoint) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    }

    pub fn start((x, y): (f64, f64)) -> bool {
        unsafe {
            CGWarpMouseCursorPosition(CgPoint { x, y });
            if CGAssociateMouseAndMouseCursorPosition(0) != 0 {
                return false;
            }
            let _: () = msg_send![class!(NSCursor), hide];
        }
        true
    }

    pub fn stop() {
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(1);
            let _: () = msg_send![class!(NSCursor), unhide];
        }
    }

    pub fn current_delta() -> Option<(f64, f64)> {
        unsafe {
            let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
            if app.is_null() {
                return None;
            }
            let event: *mut Object = msg_send![app, currentEvent];
            if event.is_null() {
                return None;
            }
            let kind: usize = msg_send![event, type];
            // NSEventTypeMouseMoved, LeftMouseDragged, RightMouseDragged, OtherMouseDragged.
            if !matches!(kind, 5 | 6 | 7 | 27) {
                return None;
            }
            let dx: f64 = msg_send![event, deltaX];
            let dy: f64 = msg_send![event, deltaY];
            Some((dx, dy))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    // The generic path (grab, hide and warp back to the centre) is not ported.
    pub fn start(_: (f64, f64)) -> bool {
        false
    }
    pub fn stop() {}
    pub fn current_delta() -> Option<(f64, f64)> {
        None
    }
}
