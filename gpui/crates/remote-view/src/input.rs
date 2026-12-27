//! Keyboard and wheel input as Qt's desktop views send it (Views.cpp `DesktopView::key`,
//! `scanCode`, `physicalScanCode`, `wheelEvent`; VncDesktopView.cpp `key`,
//! `namedKeysym`, `wheelEvent`).
//!
//! GPUI's key events carry the layout-translated key and text but no physical key code
//! (framework limitation L4). On macOS the view reads the native event being dispatched
//! (`[NSApp currentEvent]`), so the virtual key code Qt reports as
//! `nativeVirtualKey()` is available too: shifted symbols, the ISO section key, keypad
//! keys and left/right modifiers then behave as in the Qt app.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// Qt::Key values (qnamespace.h), so the tables below read as Qt's.
pub mod qt {
    pub const SPACE: i32 = 0x20;
    pub const ESCAPE: i32 = 0x0100_0000;
    pub const TAB: i32 = 0x0100_0001;
    pub const BACKTAB: i32 = 0x0100_0002;
    pub const BACKSPACE: i32 = 0x0100_0003;
    pub const RETURN: i32 = 0x0100_0004;
    pub const ENTER: i32 = 0x0100_0005;
    pub const INSERT: i32 = 0x0100_0006;
    pub const DELETE: i32 = 0x0100_0007;
    pub const PAUSE: i32 = 0x0100_0008;
    pub const PRINT: i32 = 0x0100_0009;
    pub const SYSREQ: i32 = 0x0100_000a;
    pub const CLEAR: i32 = 0x0100_000b;
    pub const HOME: i32 = 0x0100_0010;
    pub const END: i32 = 0x0100_0011;
    pub const LEFT: i32 = 0x0100_0012;
    pub const UP: i32 = 0x0100_0013;
    pub const RIGHT: i32 = 0x0100_0014;
    pub const DOWN: i32 = 0x0100_0015;
    pub const PAGE_UP: i32 = 0x0100_0016;
    pub const PAGE_DOWN: i32 = 0x0100_0017;
    pub const SHIFT: i32 = 0x0100_0020;
    /// On macOS Qt reports Command as Key_Control and physical Control as Key_Meta.
    pub const CONTROL: i32 = 0x0100_0021;
    pub const META: i32 = 0x0100_0022;
    pub const ALT: i32 = 0x0100_0023;
    pub const CAPS_LOCK: i32 = 0x0100_0024;
    pub const NUM_LOCK: i32 = 0x0100_0025;
    pub const SCROLL_LOCK: i32 = 0x0100_0026;
    pub const F1: i32 = 0x0100_0030;
    pub const F10: i32 = 0x0100_0039;
    pub const F11: i32 = 0x0100_003a;
    pub const F12: i32 = 0x0100_003b;
    pub const F35: i32 = 0x0100_0052;
    pub const SUPER_L: i32 = 0x0100_0053;
    pub const SUPER_R: i32 = 0x0100_0054;
    pub const MENU: i32 = 0x0100_0055;
    pub const HYPER_L: i32 = 0x0100_0056;
    pub const HYPER_R: i32 = 0x0100_0057;
    pub const HELP: i32 = 0x0100_0058;
    pub const ALT_GR: i32 = 0x0100_1103;
}

static COMMAND_AS_CONTROL: AtomicBool = AtomicBool::new(false);

/// DesktopView::setCommandAsControl (Settings › Remote Desktop: Command sends Control).
pub fn set_command_as_control(enabled: bool) {
    COMMAND_AS_CONTROL.store(enabled, Ordering::Relaxed);
}

pub fn command_as_control() -> bool {
    COMMAND_AS_CONTROL.load(Ordering::Relaxed)
}

/// A key event as Qt's QKeyEvent describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: i32,
    pub text: String,
    /// nativeVirtualKey(): the macOS virtual key code (kVK_*).
    pub native: Option<u16>,
    /// Qt::KeypadModifier.
    pub keypad: bool,
    pub shift: bool,
    pub repeat: bool,
}

/// What the views emit to their workers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    RdpKey { scancode: u16, down: bool, repeat: bool },
    RdpText(String),
    VncKey { keysym: u32, down: bool },
}

/// The Qt key for a GPUI key name.
pub fn qt_key(key: &str, native: Option<u16>) -> i32 {
    use qt::*;
    let named = match key {
        "escape" => ESCAPE,
        "tab" => TAB,
        "backspace" => BACKSPACE,
        // kVK_ANSI_KeypadEnter is Key_Enter.
        "enter" => if native == Some(0x4c) { ENTER } else { RETURN },
        "space" => SPACE,
        "delete" => DELETE,
        "insert" => INSERT,
        "home" => HOME,
        "end" => END,
        "pageup" => PAGE_UP,
        "pagedown" => PAGE_DOWN,
        "left" => LEFT,
        "up" => UP,
        "right" => RIGHT,
        "down" => DOWN,
        "capslock" => CAPS_LOCK,
        "shift" => SHIFT,
        "control" => META,
        "alt" => ALT,
        "platform" => CONTROL,
        _ => 0,
    };
    if named != 0 {
        return named;
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()).filter(|n| (1..=35).contains(n)) {
        return F1 + n - 1;
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        // Qt keys for printable characters are their upper-case code points.
        (Some(c), None) => c.to_uppercase().next().unwrap_or(c) as i32,
        _ => 0,
    }
}

/// DesktopView::scanCode.
pub fn scan_code(key: i32) -> u16 {
    use qt::*;
    const LETTERS: [u16; 26] = [
        0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f,
        0x11, 0x2d, 0x15, 0x2c,
    ];
    if (0x41..=0x5a).contains(&key) {
        return LETTERS[(key - 0x41) as usize];
    }
    if (0x31..=0x39).contains(&key) {
        return 0x02 + (key - 0x31) as u16;
    }
    if (F1..=F10).contains(&key) {
        return 0x3b + (key - F1) as u16;
    }
    match key {
        0x30 => 0x0b,
        ESCAPE => 0x01,
        BACKSPACE => 0x0e,
        TAB | BACKTAB => 0x0f,
        RETURN => 0x1c,
        ENTER => 0x11c,
        CONTROL => 0x1d,
        SHIFT => 0x2a,
        ALT => 0x38,
        ALT_GR => 0x138,
        META => 0x15b,
        SPACE => 0x39,
        CAPS_LOCK => 0x3a,
        F11 => 0x57,
        F12 => 0x58,
        HOME => 0x147,
        UP => 0x148,
        PAGE_UP => 0x149,
        LEFT => 0x14b,
        RIGHT => 0x14d,
        END => 0x14f,
        DOWN => 0x150,
        PAGE_DOWN => 0x151,
        INSERT => 0x152,
        DELETE => 0x153,
        0x2d => 0x0c, // Minus
        0x3d => 0x0d, // Equal
        0x5b => 0x1a, // BracketLeft
        0x5d => 0x1b, // BracketRight
        0x5c => 0x2b, // Backslash
        0x3b => 0x27, // Semicolon
        0x27 => 0x28, // Apostrophe
        0x60 => 0x29, // QuoteLeft
        0x2c => 0x33, // Comma
        0x2e => 0x34, // Period
        0x2f => 0x35, // Slash
        _ => 0,
    }
}

/// DesktopView::physicalScanCode on macOS: kVK_* virtual key codes (ANSI positions).
pub fn physical_scan_code(native: u16, iso: bool) -> u16 {
    match native {
        0x0a => return if iso { 0x29 } else { 0x56 }, // kVK_ISO_Section
        0x32 => return if iso { 0x56 } else { 0x29 }, // kVK_ANSI_Grave
        _ => {}
    }
    // 0 is kVK_ANSI_A but also what synthesized events carry, so it never maps.
    const KEYS: &[(u16, u16)] = &[
        (0x01, 0x1f), (0x02, 0x20), (0x03, 0x21), (0x04, 0x23), (0x05, 0x22), (0x06, 0x2c), (0x07, 0x2d), (0x08, 0x2e), (0x09, 0x2f),
        (0x0b, 0x30), (0x0c, 0x10), (0x0d, 0x11), (0x0e, 0x12), (0x0f, 0x13), (0x10, 0x15), (0x11, 0x14), (0x12, 0x02),
        (0x13, 0x03), (0x14, 0x04), (0x15, 0x05), (0x16, 0x07), (0x17, 0x06), (0x18, 0x0d), (0x19, 0x0a), (0x1a, 0x08), (0x1b, 0x0c),
        (0x1c, 0x09), (0x1d, 0x0b), (0x1e, 0x1b), (0x1f, 0x18), (0x20, 0x16), (0x21, 0x1a), (0x22, 0x17), (0x23, 0x19), (0x25, 0x26),
        (0x26, 0x24), (0x27, 0x28), (0x28, 0x25), (0x29, 0x27), (0x2a, 0x2b), (0x2b, 0x33), (0x2c, 0x35), (0x2d, 0x31), (0x2e, 0x32),
        (0x2f, 0x34), (0x31, 0x39), (0x41, 0x53), (0x43, 0x37), (0x45, 0x4e), (0x4b, 0x135), (0x4c, 0x11c), (0x4e, 0x4a),
        (0x52, 0x52), (0x53, 0x4f), (0x54, 0x50), (0x55, 0x51), (0x56, 0x4b), (0x57, 0x4c), (0x58, 0x4d), (0x59, 0x47), (0x5b, 0x48), (0x5c, 0x49),
    ];
    KEYS.iter().find(|(key, _)| *key == native).map_or(0, |(_, scan)| *scan)
}

/// DesktopView's keyboard (RDP): Qt key codes first, else the physical key; text
/// without a key code goes as Unicode.
#[derive(Default)]
pub struct RdpKeys {
    held: BTreeSet<u16>,
}

impl RdpKeys {
    pub fn key(&mut self, event: &KeyEvent, down: bool, iso: bool, out: &mut Vec<Output>) {
        let mut scan = scan_code(event.key);
        // Shifted symbols (@, |, ", {, ~, …) have no key code of their own: send the
        // physical key and let Shift reach the remote too.
        if scan == 0 {
            scan = event.native.map_or(0, |native| physical_scan_code(native, iso));
        }
        // Command sends the Windows key and Control sends Ctrl, unless Command is set to
        // send Control (then each sends what Qt's unswapped key codes say).
        if cfg!(target_os = "macos") && !command_as_control() {
            if event.key == qt::CONTROL {
                scan = 0x15b;
            } else if event.key == qt::META {
                scan = 0x1d;
            }
        }
        if scan != 0 {
            if event.repeat && !down {
                return;
            }
            if down {
                self.held.insert(scan);
            } else {
                self.held.remove(&scan);
            }
            out.push(Output::RdpKey { scancode: scan, down, repeat: event.repeat });
        } else if down && !event.text.is_empty() {
            out.push(Output::RdpText(event.text.clone()));
        }
    }

    /// focusOutEvent: every held key is released.
    pub fn release(&mut self, out: &mut Vec<Output>) {
        for scan in std::mem::take(&mut self.held) {
            out.push(Output::RdpKey { scancode: scan, down: false, repeat: false });
        }
    }
}

/// Right-hand modifiers by macOS virtual key code: Shift, Control, Option, Command.
fn right_modifier(event: &KeyEvent) -> bool {
    matches!(event.native, Some(60 | 62 | 61 | 54))
}

/// VncDesktopView::namedKeysym.
pub fn named_keysym(event: &KeyEvent) -> u32 {
    use qt::*;
    let key = event.key;
    let right = right_modifier(event) as u32;
    if event.keypad {
        if (0x30..=0x39).contains(&key) {
            return 0xffb0 + (key - 0x30) as u32;
        }
        let keypad = match key {
            SPACE => 0xff80,
            TAB | BACKTAB => 0xff89,
            RETURN | ENTER => 0xff8d,
            HOME => 0xff95,
            LEFT => 0xff96,
            UP => 0xff97,
            RIGHT => 0xff98,
            DOWN => 0xff99,
            PAGE_UP => 0xff9a,
            PAGE_DOWN => 0xff9b,
            END => 0xff9c,
            CLEAR => 0xff9d,
            INSERT => 0xff9e,
            DELETE => 0xff9f,
            0x2a => 0xffaa,
            0x2b => 0xffab,
            0x2c => 0xffac,
            0x2d => 0xffad,
            0x2e => 0xffae,
            0x2f => 0xffaf,
            0x3d => 0xffbd,
            _ => 0,
        };
        if keypad != 0 {
            return keypad;
        }
    }
    if (F1..=F35).contains(&key) {
        return 0xffbe + (key - F1) as u32;
    }
    // Qt swaps Command/Control by default: Command → Super, physical Control → Control.
    // Command sends Control instead when Settings says so.
    let swap = command_as_control();
    match key {
        BACKSPACE => 0xff08,
        TAB | BACKTAB => 0xff09,
        CLEAR => 0xff0b,
        RETURN => 0xff0d,
        ENTER => 0xff8d,
        PAUSE => 0xff13,
        SCROLL_LOCK => 0xff14,
        SYSREQ => 0xff15,
        ESCAPE => 0xff1b,
        HOME => 0xff50,
        LEFT => 0xff51,
        UP => 0xff52,
        RIGHT => 0xff53,
        DOWN => 0xff54,
        PAGE_UP => 0xff55,
        PAGE_DOWN => 0xff56,
        END => 0xff57,
        PRINT => 0xff61,
        INSERT => 0xff63,
        MENU => 0xff67,
        HELP => 0xff6a,
        NUM_LOCK => 0xff7f,
        SHIFT => 0xffe1 + right,
        CONTROL if cfg!(target_os = "macos") => (if swap { 0xffe3 } else { 0xffeb }) + right,
        META if cfg!(target_os = "macos") => (if swap { 0xffeb } else { 0xffe3 }) + right,
        CONTROL => 0xffe3 + right,
        META => 0xffeb + right,
        CAPS_LOCK => 0xffe5,
        ALT => 0xffe9 + right,
        ALT_GR => 0xfe03,
        SUPER_L => 0xffeb,
        SUPER_R => 0xffec,
        HYPER_L => 0xffed,
        HYPER_R => 0xffee,
        DELETE => 0xffff,
        _ => 0,
    }
}

/// scalarKeysym: Latin-1 as itself, other Unicode as 0x01000000 + scalar.
fn scalar_keysym(c: char) -> u32 {
    let scalar = c as u32;
    if (0x20..=0x7e).contains(&scalar) || (0xa0..=0xff).contains(&scalar) { scalar } else { 0x0100_0000 | scalar }
}

/// VncDesktopView::textKeysyms (control characters are skipped).
fn text_keysyms(text: &str) -> Vec<u32> {
    text.chars().filter(|&c| !((c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)))).map(scalar_keysym).collect()
}

/// VncDesktopView's keyboard: keysyms held per physical key, each symbol released when
/// the last key holding it is.
#[derive(Default)]
pub struct VncKeys {
    held: BTreeMap<u64, Vec<u32>>,
    holds: BTreeMap<u32, u32>,
}

impl VncKeys {
    /// VncDesktopView::identity.
    fn identity(event: &KeyEvent) -> u64 {
        match event.native.filter(|&native| native != 0) {
            Some(native) => (1 << 62) | native as u64,
            None => {
                let key = if event.key == qt::BACKTAB { qt::TAB } else { event.key };
                key as u32 as u64 | if event.keypad { 1 << 32 } else { 0 }
            }
        }
    }

    pub fn key(&mut self, event: &KeyEvent, down: bool, out: &mut Vec<Output>) {
        if event.repeat && !down {
            return;
        }
        let id = Self::identity(event);
        if !down {
            let Some(symbols) = self.held.remove(&id) else { return };
            for symbol in symbols {
                if let Some(count) = self.holds.get_mut(&symbol) {
                    *count -= 1;
                    if *count == 0 {
                        self.holds.remove(&symbol);
                        out.push(Output::VncKey { keysym: symbol, down: false });
                    }
                }
            }
            return;
        }
        if let Some(symbols) = self.held.get(&id) {
            // Auto-repeat: press the same symbols again.
            out.extend(symbols.iter().map(|&keysym| Output::VncKey { keysym, down: true }));
            return;
        }
        let mut symbols = Vec::new();
        let named = named_keysym(event);
        if named != 0 {
            symbols.push(named);
        } else {
            symbols = text_keysyms(&event.text);
            if symbols.is_empty() {
                let key = event.key;
                if (0x41..=0x5a).contains(&key) {
                    symbols.push(if event.shift { key as u32 } else { key as u32 + 0x20 });
                } else if (0x20..=0x7e).contains(&key) || (0xa0..=0xff).contains(&key) {
                    symbols.push(key as u32);
                }
            }
        }
        if symbols.is_empty() {
            return;
        }
        for &symbol in &symbols {
            *self.holds.entry(symbol).or_default() += 1;
        }
        out.extend(symbols.iter().map(|&keysym| Output::VncKey { keysym, down: true }));
        self.held.insert(id, symbols);
    }

    /// releaseInput: every held symbol is released.
    pub fn release(&mut self, out: &mut Vec<Output>) {
        self.held.clear();
        for (symbol, _) in std::mem::take(&mut self.holds) {
            out.push(Output::VncKey { keysym: symbol, down: false });
        }
    }
}

/// QWheelEvent's angle and pixel deltas for a GPUI scroll delta, as Qt's Cocoa
/// backend computes them (qnsview_mouse.mm): precise deltas are pixels with 2 angle
/// units per pixel; line deltas are ±120 per event and 20 pixels per line.
pub fn wheel_deltas(delta: gpui_kit::ScrollDelta) -> ((i32, i32), (i32, i32)) {
    match delta {
        gpui_kit::ScrollDelta::Pixels(d) => {
            let (x, y) = (f32::from(d.x) as f64, f32::from(d.y) as f64);
            (((x * 2.) as i32, (y * 2.) as i32), (x as i32, y as i32))
        }
        gpui_kit::ScrollDelta::Lines(d) => {
            let (x, y) = (d.x as f64, d.y as f64);
            let angle = |v: f64| ((v * 10000.) as i32).clamp(-120, 120);
            ((angle(x), angle(y)), ((x * 20.) as i32, (y * 20.) as i32))
        }
    }
}

/// The native event being dispatched, as Qt's QKeyEvent reports it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Native {
    /// kVK_* for key and flags-changed events.
    pub key_code: Option<u16>,
    pub keypad: bool,
    /// For a flags-changed event: whether its modifier key is now down.
    pub modifier_down: Option<bool>,
}

/// The Qt key a flags-changed event's virtual key code reports.
pub fn modifier_key(key_code: u16) -> Option<i32> {
    match key_code {
        56 | 60 => Some(qt::SHIFT),
        59 | 62 => Some(qt::META),
        58 | 61 => Some(qt::ALT),
        55 | 54 => Some(qt::CONTROL),
        57 => Some(qt::CAPS_LOCK),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc 0.2's msg_send! checks a `cargo-clippy` feature.
pub fn native() -> Native {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return Native::default();
        }
        let event: *mut Object = msg_send![app, currentEvent];
        if event.is_null() {
            return Native::default();
        }
        let kind: usize = msg_send![event, type];
        // NSEventTypeKeyDown, KeyUp, FlagsChanged.
        if !matches!(kind, 10 | 11 | 12) {
            return Native::default();
        }
        let key_code: u16 = msg_send![event, keyCode];
        let flags: usize = msg_send![event, modifierFlags];
        let modifier_down = (kind == 12).then(|| {
            // Device-dependent modifier bits (NX_DEVICE*KEYMASK), and Caps Lock's state.
            let mask = match key_code {
                56 => 0x2,
                60 => 0x4,
                59 => 0x1,
                62 => 0x2000,
                58 => 0x20,
                61 => 0x40,
                55 => 0x8,
                54 => 0x10,
                57 => 1 << 16,
                _ => 0,
            };
            flags & mask != 0
        });
        Native { key_code: Some(key_code), keypad: flags & (1 << 21) != 0, modifier_down }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn native() -> Native {
    Native::default()
}

/// rmNativeIsoKeyboard: the current keyboard is an ISO one (KBGetLayoutType).
#[cfg(target_os = "macos")]
pub fn iso_keyboard() -> bool {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn LMGetKbdType() -> u8;
        fn KBGetLayoutType(keyboard_type: i16) -> u32;
    }
    const ISO: u32 = u32::from_be_bytes(*b"ISO ");
    unsafe { KBGetLayoutType(LMGetKbdType() as i16) == ISO }
}

#[cfg(not(target_os = "macos"))]
pub fn iso_keyboard() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(key: &str, text: &str, native: Option<u16>) -> KeyEvent {
        KeyEvent { key: qt_key(key, native), text: text.into(), native, ..Default::default() }
    }

    #[test]
    fn rdp_scancodes_follow_qt() {
        let mut keys = RdpKeys::default();
        let mut out = Vec::new();
        keys.key(&event("a", "a", Some(0x00)), true, false, &mut out);
        // Shift+2 on a US layout: '@' has no key code, so the physical 2 key goes.
        keys.key(&event("@", "@", Some(0x13)), true, false, &mut out);
        // Command → Windows key, physical Control → Ctrl.
        keys.key(&event("platform", "", Some(55)), true, false, &mut out);
        keys.key(&event("control", "", Some(59)), true, false, &mut out);
        // A character with no key at all goes as text.
        keys.key(&event("é", "é", None), true, false, &mut out);
        assert_eq!(out, vec![
            Output::RdpKey { scancode: 0x1e, down: true, repeat: false },
            Output::RdpKey { scancode: 0x03, down: true, repeat: false },
            Output::RdpKey { scancode: 0x15b, down: true, repeat: false },
            Output::RdpKey { scancode: 0x1d, down: true, repeat: false },
            Output::RdpText("é".into()),
        ]);
        out.clear();
        keys.release(&mut out);
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn iso_section_and_grave_swap() {
        assert_eq!(physical_scan_code(0x0a, false), 0x56);
        assert_eq!(physical_scan_code(0x0a, true), 0x29);
        assert_eq!(physical_scan_code(0x32, true), 0x56);
        assert_eq!(physical_scan_code(0x00, false), 0);
    }

    #[test]
    fn vnc_keysyms_and_holds() {
        let mut keys = VncKeys::default();
        let mut out = Vec::new();
        // Right Shift, then '@' through the 2 key, released in the other order.
        keys.key(&event("shift", "", Some(60)), true, &mut out);
        keys.key(&event("@", "@", Some(0x13)), true, &mut out);
        keys.key(&event("shift", "", Some(60)), false, &mut out);
        keys.key(&event("@", "@", Some(0x13)), false, &mut out);
        // Command is Super (left), Control is Control.
        keys.key(&event("platform", "", Some(55)), true, &mut out);
        keys.key(&event("control", "", Some(59)), true, &mut out);
        assert_eq!(out, vec![
            Output::VncKey { keysym: 0xffe2, down: true },
            Output::VncKey { keysym: 0x40, down: true },
            Output::VncKey { keysym: 0xffe2, down: false },
            Output::VncKey { keysym: 0x40, down: false },
            Output::VncKey { keysym: 0xffeb, down: true },
            Output::VncKey { keysym: 0xffe3, down: true },
        ]);
        // Non-Latin-1 text is a Unicode keysym; Ctrl+A's control text falls back to the letter.
        out.clear();
        keys.key(&event("я", "я", Some(0x01)), true, &mut out);
        keys.key(&KeyEvent { key: 0x41, text: "\u{1}".into(), native: Some(0x00), ..Default::default() }, true, &mut out);
        assert_eq!(out, vec![Output::VncKey { keysym: 0x0100_044f, down: true }, Output::VncKey { keysym: 0x61, down: true }]);
    }

    #[test]
    fn wheel_deltas_follow_cocoa() {
        use gpui_kit::{point, px, ScrollDelta};
        assert_eq!(wheel_deltas(ScrollDelta::Lines(point(0., -3.5))), ((0, -120), (0, -70)));
        assert_eq!(wheel_deltas(ScrollDelta::Pixels(point(px(1.5), px(-10.7)))), ((3, -21), (1, -10)));
    }
}
