//! SSH terminal sessions without UI.
//!
//! * [`Screen`]: libvterm 0.3.3 through `shim/terminal_shim.c`, a Qt-free port of
//!   `app/TerminalScreen.cpp` (same screen setup, default colors, palette and
//!   color conversion).
//! * [`SshSession`]: the core's russh transport (`ssh::transport`), driven as
//!   `app/SshWorker.cpp` drives it: the UI resolves the host name, hands the
//!   addresses to the backend, polls output on each wake-up and answers host-key
//!   challenges.
//! * [`HostKeys`]: `ssh-host-keys.json` in the application data directory, in the
//!   core's encoding (`SshHostKeyStore`).

use remotemanager_core::ssh::{self, ffi::HostKeyIdentity, transport::Phase, BackendControl};
use std::ffi::c_char;
use std::path::PathBuf;

mod ffi {
    use std::ffi::c_char;
    #[repr(C)]
    pub struct Term(std::ffi::c_void);
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Cell {
        pub chars: [u32; 6],
        pub width: u8,
        pub bold: u8,
        pub italic: u8,
        pub underline: u8,
        pub strike: u8,
        pub conceal: u8,
        pub fg: [u8; 3],
        pub bg: [u8; 3],
    }
    extern "C" {
        pub fn cmr_term_new(rows: i32, columns: i32, colors: *const u8, bold_bright: i32) -> *mut Term;
        pub fn cmr_term_free(term: *mut Term);
        pub fn cmr_term_feed(term: *mut Term, bytes: *const c_char, length: usize) -> usize;
        pub fn cmr_term_resize(term: *mut Term, rows: i32, columns: i32) -> i32;
        pub fn cmr_term_cell(term: *mut Term, row: i32, column: i32, out: *mut Cell);
        pub fn cmr_term_cursor(term: *mut Term, row: *mut i32, column: *mut i32, visible: *mut i32);
        pub fn cmr_term_revision(term: *const Term) -> u64;
        pub fn cmr_term_key(term: *mut Term, key: i32, modifiers: i32, out: *mut c_char, capacity: usize) -> usize;
        pub fn cmr_term_text(term: *mut Term, codepoint: u32, modifiers: i32, out: *mut c_char, capacity: usize) -> usize;
    }
}

/// TerminalAppearance: default colors, the 16 ANSI colors and bold brightening.
#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
    pub bold_bright: bool,
    pub font_size: f32,
}

impl Appearance {
    /// TerminalAppearance::classic(), the default.
    pub fn classic() -> Self {
        Self {
            foreground: [187, 187, 187],
            background: [0, 0, 0],
            cursor: [187, 187, 187],
            ansi: [
                [0, 0, 0], [187, 0, 0], [0, 187, 0], [187, 187, 0], [0, 0, 187], [187, 0, 187], [0, 187, 187], [187, 187, 187],
                [85, 85, 85], [255, 0, 0], [0, 255, 0], [255, 255, 0], [0, 0, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255],
            ],
            bold_bright: false,
            font_size: 12.,
        }
    }
}

/// One character cell, colors resolved (reverse video applied).
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub text: String,
    /// 0 for the right half of a wide character.
    pub width: u8,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub conceal: bool,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
}

/// VTermKey values (vterm_keycodes.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter = 1,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
}

/// VTermModifier bits.
pub const SHIFT: i32 = 1;
pub const ALT: i32 = 2;
pub const CTRL: i32 = 4;

pub struct Screen {
    term: *mut ffi::Term,
    rows: u16,
    columns: u16,
}

// The libvterm state is owned by this value and only touched through &mut self.
unsafe impl Send for Screen {}

impl Screen {
    pub fn new(rows: u16, columns: u16, appearance: &Appearance) -> Option<Self> {
        let mut colors = Vec::with_capacity(54);
        colors.extend_from_slice(&appearance.foreground);
        colors.extend_from_slice(&appearance.background);
        for color in &appearance.ansi {
            colors.extend_from_slice(color);
        }
        // SAFETY: `colors` holds the 54 bytes the shim reads.
        let term = unsafe { ffi::cmr_term_new(rows as i32, columns as i32, colors.as_ptr(), appearance.bold_bright as i32) };
        (!term.is_null()).then_some(Self { term, rows, columns })
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn columns(&self) -> u16 {
        self.columns
    }

    /// Feeds remote output; returns whether every byte was consumed.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        // SAFETY: valid pointer and length.
        unsafe { ffi::cmr_term_feed(self.term, bytes.as_ptr() as *const c_char, bytes.len()) == bytes.len() }
    }

    /// TerminalScreen::resizeCells: 1–256 rows, 1–512 columns.
    pub fn resize(&mut self, rows: u16, columns: u16) -> bool {
        // SAFETY: the shim validates the size.
        let ok = unsafe { ffi::cmr_term_resize(self.term, rows as i32, columns as i32) } != 0;
        if ok {
            self.rows = rows;
            self.columns = columns;
        }
        ok
    }

    pub fn cell(&self, row: u16, column: u16) -> Cell {
        let mut raw = ffi::Cell::default();
        // SAFETY: `raw` is a valid out pointer; the shim bounds-checks.
        unsafe { ffi::cmr_term_cell(self.term, row as i32, column as i32, &mut raw) };
        let mut text: String = raw.chars.iter().take_while(|&&c| c != 0).filter_map(|&c| char::from_u32(c)).collect();
        if raw.width > 0 && text.is_empty() {
            text.push(' ');
        }
        Cell {
            text,
            width: raw.width,
            bold: raw.bold != 0,
            italic: raw.italic != 0,
            underline: raw.underline != 0,
            strike: raw.strike != 0,
            conceal: raw.conceal != 0,
            foreground: raw.fg,
            background: raw.bg,
        }
    }

    /// The visible text of a row, trailing spaces removed (TerminalScreen::lineText).
    pub fn row_text(&self, row: u16) -> String {
        let text: String = (0..self.columns).map(|c| self.cell(row, c).text).collect();
        text.trim_end_matches(' ').to_string()
    }

    /// (row, column, visible).
    pub fn cursor(&self) -> (u16, u16, bool) {
        let (mut row, mut column, mut visible) = (0, 0, 0);
        // SAFETY: valid out pointers.
        unsafe { ffi::cmr_term_cursor(self.term, &mut row, &mut column, &mut visible) };
        (row.max(0) as u16, column.max(0) as u16, visible != 0)
    }

    pub fn revision(&self) -> u64 {
        // SAFETY: valid pointer.
        unsafe { ffi::cmr_term_revision(self.term) }
    }

    /// TerminalScreen::encodeKey.
    pub fn encode_key(&mut self, key: Key, modifiers: i32) -> Vec<u8> {
        let mut out = vec![0u8; 64];
        // SAFETY: `out` has the stated capacity.
        let n = unsafe { ffi::cmr_term_key(self.term, key as i32, modifiers, out.as_mut_ptr() as *mut c_char, out.len()) };
        out.truncate(n);
        out
    }

    /// TerminalScreen::encodeText (at most 4096 UTF-8 bytes).
    pub fn encode_text(&mut self, text: &str, modifiers: i32) -> Vec<u8> {
        if text.len() > 4096 {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        let mut out = vec![0u8; 64];
        for c in text.chars() {
            // SAFETY: as above.
            let n = unsafe { ffi::cmr_term_text(self.term, c as u32, modifiers, out.as_mut_ptr() as *mut c_char, out.len()) };
            bytes.extend_from_slice(&out[..n]);
        }
        bytes
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: created by cmr_term_new, freed once.
        unsafe { ffi::cmr_term_free(self.term) };
    }
}

/// SshSessionState in the Qt app, from the transport's phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Resolving,
    Connecting,
    Handshaking,
    WaitingTrust,
    Authenticating,
    Opening,
    Connected,
    Disconnected,
    Cancelled,
    Failed,
}

impl From<Phase> for State {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Resolving => State::Resolving,
            Phase::Connecting => State::Connecting,
            Phase::Handshaking => State::Handshaking,
            Phase::WaitingTrust => State::WaitingTrust,
            Phase::Authenticating => State::Authenticating,
            Phase::Opening => State::Opening,
            Phase::Connected => State::Connected,
            Phase::Disconnected => State::Disconnected,
            Phase::Cancelled => State::Cancelled,
            Phase::Failed => State::Failed,
        }
    }
}

pub enum Auth {
    Password(Vec<u8>),
    PrivateKey { path: String, passphrase: Vec<u8> },
}

/// A host key the user must decide on (SshHostKeyStatus::Unknown or Changed).
#[derive(Clone, Debug)]
pub struct HostChallenge {
    pub request: String,
    pub identity: HostKeyIdentity,
    /// The stored key for this host and port when it changed.
    pub previous: Option<HostKeyIdentity>,
}

/// `ssh-host-keys.json`, encoded by the core as the Qt store does.
pub struct HostKeys {
    path: PathBuf,
}

impl HostKeys {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn load(&self) -> Result<Vec<HostKeyIdentity>, String> {
        match std::fs::read(&self.path) {
            Ok(bytes) => ssh::decode_host_keys(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// SshHostKeyStore::inspect: trusted, or the stored key for this host when it differs.
    pub fn inspect(&self, candidate: &HostKeyIdentity) -> Result<(bool, Option<HostKeyIdentity>), String> {
        let records = self.load()?;
        if records.iter().any(|r| r == candidate) {
            return Ok((true, None));
        }
        Ok((false, records.into_iter().find(|r| r.host == candidate.host && r.port == candidate.port)))
    }

    /// TrustAndSave / ReplaceAndConnect: store the key, replacing any for the same host and port.
    pub fn trust(&self, identity: &HostKeyIdentity) -> Result<(), String> {
        let mut records = self.load()?;
        records.retain(|r| !(r.host == identity.host && r.port == identity.port));
        records.push(identity.clone());
        let encoded = ssh::encode_host_keys(&records).map_err(|e| e.to_string())?;
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, encoded).and_then(|_| std::fs::rename(&temporary, &self.path)).map_err(|e| e.to_string())
    }
}

pub struct SshSession {
    control: BackendControl,
    state: State,
    error: Option<String>,
    challenge: Option<HostChallenge>,
    ended: bool,
    host_keys: HostKeys,
}

impl SshSession {
    /// Starts the backend thread. `wake` runs on the backend's threads whenever
    /// output, a phase change or a host challenge is ready; the owner then calls `poll`.
    pub fn start(host: &str, port: u16, user: &str, auth: Auth, rows: u16, columns: u16, host_keys: HostKeys,
                 wake: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        let (kind, key_path, authentication) = match auth {
            Auth::Password(password) => ("password", String::new(), ssh::password_auth(password)),
            Auth::PrivateKey { path, passphrase } => ("private_key", path.clone(), ssh::private_key_auth(path, passphrase)),
        };
        let authentication = authentication.map_err(|e| e.to_string())?;
        let target = ssh::ffi::BackendTarget {
            host: host.to_string(),
            port,
            username: user.to_string(),
            auth: kind.to_string(),
            key_path,
            rows,
            columns,
            command: String::new(),
        };
        let (control, backend) = ssh::transport::create(target, authentication, wake).map_err(|e| e.to_string())?;
        // SshWorker: the UI side resolves the name (QHostInfo) and hands the addresses over.
        let resolver = control.clone();
        let name = host.to_string();
        std::thread::Builder::new().name("ssh-resolve".into()).spawn(move || {
            use std::net::ToSocketAddrs;
            let addresses: Vec<String> = (name.as_str(), port).to_socket_addrs().map(|a| a.map(|s| s.ip().to_string()).take(16).collect()).unwrap_or_default();
            resolver.resolved(addresses);
        }).map_err(|e| e.to_string())?;
        std::thread::Builder::new().name("ssh-backend".into()).spawn(move || backend.run()).map_err(|e| e.to_string())?;
        Ok(Self { control, state: State::Resolving, error: None, challenge: None, ended: false, host_keys })
    }

    /// Drains output and status. A host key already in the store is accepted here
    /// (SshHostKeyDecision::UseTrusted); others become a pending challenge.
    pub fn poll(&mut self) -> Vec<Vec<u8>> {
        let drained = self.control.drain();
        self.state = drained.phase.into();
        if let Some(error) = drained.error {
            self.error = Some(error.to_string());
        }
        if let Some(host) = drained.host {
            match self.host_keys.inspect(&host.identity) {
                Ok((true, _)) => {
                    self.control.host_answer(&host.request, true);
                }
                Ok((false, previous)) => self.challenge = Some(HostChallenge { request: host.request, identity: host.identity, previous }),
                Err(error) => {
                    self.error = Some(format!("The SSH host-key store could not be read: {error}"));
                    self.control.host_answer(&host.request, false);
                }
            }
        }
        self.ended |= drained.stream.ended;
        drained.stream.packets
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn challenge(&self) -> Option<&HostChallenge> {
        self.challenge.as_ref()
    }

    pub fn ended(&self) -> bool {
        self.ended
    }

    /// The user's decision on the pending host key: trust and save, or cancel.
    pub fn answer_host(&mut self, trust: bool) -> Result<(), String> {
        let Some(challenge) = self.challenge.take() else { return Err("no host key is pending".into()) };
        if trust {
            self.host_keys.trust(&challenge.identity)?;
        }
        self.control.host_answer(&challenge.request, trust);
        Ok(())
    }

    pub fn input(&self, bytes: &[u8]) -> Result<(), String> {
        self.control.input(bytes).map_err(|e| e.to_string())
    }

    pub fn resize(&self, rows: u16, columns: u16) -> Result<(), String> {
        self.control.resize(rows, columns).map_err(|e| e.to_string())
    }

    pub fn stop(&self) {
        self.control.stop();
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        self.control.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_renders_and_encodes() {
        let mut screen = Screen::new(4, 20, &Appearance::classic()).unwrap();
        assert!(screen.feed(b"hello \x1b[1;31mred\x1b[0m\r\nnext"));
        assert_eq!(screen.row_text(0), "hello red");
        assert_eq!(screen.row_text(1), "next");
        let red = screen.cell(0, 6);
        assert_eq!((red.text.as_str(), red.bold, red.foreground), ("r", true, [187, 0, 0]));
        assert_eq!(screen.cell(0, 0).background, [0, 0, 0]);
        assert_eq!(screen.cursor(), (1, 4, true));
        assert_eq!(screen.encode_key(Key::Enter, 0), b"\r");
        assert_eq!(screen.encode_key(Key::Up, 0), b"\x1b[A");
        assert_eq!(screen.encode_text("c", CTRL), b"\x03");
        assert!(screen.resize(10, 40));
        assert_eq!((screen.rows(), screen.columns()), (10, 40));
        // 256-color cube uses the xterm ramp (TerminalScreen::convert).
        screen.feed(b"\x1b[38;5;208mX");
        let x = screen.cell(1, 4);
        assert_eq!(x.foreground, [255, 135, 0]);
    }
}
