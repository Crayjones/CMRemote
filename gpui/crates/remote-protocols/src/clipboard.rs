//! Clipboard transfer types and text codecs (ClipboardTransfer.h/.cpp, VncWorker's
//! latin1CutText).

/// ClipboardStamp: the permission, route and host revision a transfer was made under.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardStamp {
    pub permission: u64,
    pub route: u64,
    pub host: u64,
}

/// ClipboardControl: whether sharing is on and whether this session owns the host
/// clipboard's route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipboardControl {
    pub enabled: bool,
    pub focused: bool,
    pub stamp: ClipboardStamp,
}

/// Remote clipboard text. RDP stamps it with the request's stamp; VNC leaves it to the
/// receiver, as VncWorker::takeClipboard stamps it with the control current then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardDelivery {
    pub text: String,
    pub stamp: Option<ClipboardStamp>,
}

const MAX_WIRE: usize = 1024 * 1024;
/// Texts longer than this many UTF-16 units are never shared (512 KiB - 1).
pub const MAX_TEXT_UNITS: usize = 512 * 1024 - 1;

/// encodeClipboardText: CF_UNICODETEXT (UTF-16LE, CRLF line ends, NUL-terminated),
/// or None for text the protocol cannot carry.
pub fn encode_text(text: &str) -> Option<Vec<u8>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > MAX_WIRE / 2 - 1 || units.contains(&0) {
        return None;
    }
    let mut normalized: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        match units[i] {
            0x0d => {
                if units.get(i + 1) == Some(&0x0a) {
                    i += 1;
                }
                normalized.extend([0x0d, 0x0a]);
            }
            0x0a => normalized.extend([0x0d, 0x0a]),
            unit => normalized.push(unit),
        }
        if normalized.len() > MAX_WIRE / 2 - 1 {
            return None;
        }
        i += 1;
    }
    let mut bytes = Vec::with_capacity((normalized.len() + 1) * 2);
    for unit in normalized {
        bytes.extend(unit.to_le_bytes());
    }
    bytes.extend([0, 0]);
    Some(bytes)
}

/// decodeClipboardText: NUL-terminated UTF-16LE with LF line ends, or None.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let size = bytes.len();
    if size < 2 || size > MAX_WIRE || size % 2 != 0 || bytes[size - 2..] != [0, 0] {
        return None;
    }
    let units: Vec<u16> = bytes[..size - 2].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    if units.contains(&0) {
        return None;
    }
    let text = String::from_utf16(&units).ok()?;
    Some(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// latin1CutText: classic RFB cut text, ISO 8859-1 with LF line ends; each UTF-16
/// unit outside Latin-1 becomes '?'.
pub fn latin1_cut_text(text: &str) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized.encode_utf16().map(|unit| u8::try_from(unit).unwrap_or(b'?')).collect()
}

/// The length Qt checks (QString::size: UTF-16 units).
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_text_round_trips_with_crlf_on_the_wire() {
        let wire = encode_text("a\nb\r\nc\rd é😀").unwrap();
        assert_eq!(&wire[..8], &[b'a', 0, 0x0d, 0, 0x0a, 0, b'b', 0]);
        assert_eq!(&wire[wire.len() - 2..], &[0, 0]);
        assert_eq!(decode_text(&wire).unwrap(), "a\nb\nc\nd é😀");
    }

    #[test]
    fn rejects_what_qt_rejects() {
        assert_eq!(encode_text("a\0b"), None);
        assert_eq!(decode_text(&[b'a', 0]), None); // not terminated
        assert_eq!(decode_text(&[b'a', 0, 0, 0, b'b', 0, 0, 0]), None); // embedded NUL
        assert_eq!(decode_text(&[0x00, 0xd8, 0, 0]), None); // lone surrogate
        assert_eq!(decode_text(&[b'a', 0, 0]), None); // odd size
    }

    #[test]
    fn latin1_replaces_each_utf16_unit() {
        assert_eq!(latin1_cut_text("é\r\n😀"), vec![0xe9, b'\n', b'?', b'?']);
    }
}
