//! GPUI key names to RDP scancodes (US layout) and X11 keysyms.
//!
//! Prototype mapping. GPUI reports the layout-translated key name, not the
//! physical key, so this matches the Qt app (which assumes a US remote
//! layout) only on US/ANSI local keyboards. Parity needs the native key
//! code; see docs/gpui-migration/03-architecture.md, "Keyboard".

/// (scancode with KBDEXT 0x100, keysym) for a GPUI `Keystroke::key`.
pub fn lookup(key: &str) -> Option<(u16, u32)> {
    const EXT: u16 = 0x100;
    let named = match key {
        "escape" => (0x01, 0xff1b), "backspace" => (0x0e, 0xff08), "tab" => (0x0f, 0xff09),
        "enter" => (0x1c, 0xff0d), "space" => (0x39, 0x0020), "delete" => (EXT | 0x53, 0xffff),
        "insert" => (EXT | 0x52, 0xff63), "home" => (EXT | 0x47, 0xff50), "end" => (EXT | 0x4f, 0xff57),
        "pageup" => (EXT | 0x49, 0xff55), "pagedown" => (EXT | 0x51, 0xff56),
        "left" => (EXT | 0x4b, 0xff51), "up" => (EXT | 0x48, 0xff52), "right" => (EXT | 0x4d, 0xff53), "down" => (EXT | 0x50, 0xff54),
        "shift" => (0x2a, 0xffe1), "control" => (0x1d, 0xffe3), "alt" => (0x38, 0xffe9), "platform" => (EXT | 0x5b, 0xffeb),
        "capslock" => (0x3a, 0xffe5),
        "f1" => (0x3b, 0xffbe), "f2" => (0x3c, 0xffbf), "f3" => (0x3d, 0xffc0), "f4" => (0x3e, 0xffc1),
        "f5" => (0x3f, 0xffc2), "f6" => (0x40, 0xffc3), "f7" => (0x41, 0xffc4), "f8" => (0x42, 0xffc5),
        "f9" => (0x43, 0xffc6), "f10" => (0x44, 0xffc7), "f11" => (0x57, 0xffc8), "f12" => (0x58, 0xffc9),
        _ => (0, 0),
    };
    if named.0 != 0 {
        return Some(named);
    }
    let mut chars = key.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    // US ANSI rows: scancode per printable character.
    const ROWS: &[(&str, u16)] = &[("1234567890-=", 0x02), ("qwertyuiop[]", 0x10), ("asdfghjkl;'", 0x1e), ("zxcvbnm,./", 0x2c)];
    for (row, first) in ROWS {
        if let Some(index) = row.find(c.to_ascii_lowercase()) {
            return Some((first + index as u16, c as u32));
        }
    }
    match c {
        '`' => Some((0x29, c as u32)),
        '\\' => Some((0x2b, c as u32)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::lookup;

    #[test]
    fn letters_digits_and_named_keys() {
        assert_eq!(lookup("a"), Some((0x1e, 'a' as u32)));
        assert_eq!(lookup("q"), Some((0x10, 'q' as u32)));
        assert_eq!(lookup("1"), Some((0x02, '1' as u32)));
        assert_eq!(lookup("0"), Some((0x0b, '0' as u32)));
        assert_eq!(lookup("/"), Some((0x35, '/' as u32)));
        assert_eq!(lookup("enter"), Some((0x1c, 0xff0d)));
        assert_eq!(lookup("left"), Some((0x14b, 0xff51)));
        assert_eq!(lookup("unknown"), None);
    }
}
