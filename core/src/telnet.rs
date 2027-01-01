//! Telnet and raw TCP sessions, shown in the same terminal as SSH.
//!
//! Neither protocol encrypts anything or proves which server answered, so there is no saved
//! sign-in: the user answers the server's own prompt. `Wire` holds the protocol and does no I/O.
use super::{Failure, ffi::TelnetTarget, stream::{PACKET_BYTES, StreamCommand, StreamWorker, TerminalSize}, transport::{BackendControl, Phase}};
use socket2::SockRef;
use std::{cell::RefCell, io::ErrorKind, net::IpAddr};
use tokio::{net::TcpStream, sync::{Mutex, Notify, oneshot}};
use unicode_width::UnicodeWidthChar;

const READ_BYTES: usize = 16 * 1024;
// A server that keeps asking without reading the answers is cut off here.
const OUTGOING_BYTES: usize = 256 * 1024;
const LINE_BYTES: usize = 4096;
const SUBNEGOTIATION_BYTES: usize = 64;
const TELNET_PORT: u16 = 23;
const TERMINAL: &[u8] = b"xterm-256color"; // as the SSH backend asks for

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;
const BINARY: u8 = 0;
const ECHO: u8 = 1;
const SUPPRESS_GO_AHEAD: u8 = 3;
const TERMINAL_TYPE: u8 = 24;
const WINDOW_SIZE: u8 = 31;

#[derive(Clone, Copy, PartialEq)]
enum Side { Off, Asked, On }
#[derive(Clone, Copy)]
enum Parse { Data, Command, Option(u8), Sub, SubCommand }

/// Option negotiation (RFC 854, 855). An answer is sent only when a state changes, or to
/// refuse, so two sides can never answer each other forever.
struct Telnet { parse: Parse, offered: bool, us: [Side; 256], them: [Side; 256], sub: Vec<u8> }

#[derive(Clone, Copy)]
enum Escape { None, Start, Sequence, Single }
impl Escape {
    /// Whether this byte belongs to an escape sequence, such as an arrow key.
    fn part(&mut self, byte: u8) -> bool {
        let (next, part) = match (*self, byte) {
            (Self::None, 0x1b) => (Self::Start, true),
            (Self::None, _) => (Self::None, false),
            (Self::Start, b'[') => (Self::Sequence, true),
            (Self::Start, b'O') => (Self::Single, true),
            (Self::Sequence, byte) if !(0x40..=0x7e).contains(&byte) => (Self::Sequence, true),
            _ => (Self::None, true),
        };
        *self = next; part
    }
}

pub struct Wire { telnet: Option<Telnet>, local_echo: bool, size: TerminalSize, line: Vec<u8>, escape: Escape, after_return: bool, outgoing: Vec<u8> }
impl Wire {
    /// local_echo is for raw TCP. Telnet servers say themselves whether they echo.
    pub fn new(raw: bool, local_echo: bool, port: u16, size: TerminalSize) -> Self {
        let telnet = (!raw).then(|| Telnet { parse: Parse::Data, offered: false, us: [Side::Off; 256], them: [Side::Off; 256], sub: Vec::new() });
        let mut wire = Self { telnet, local_echo, size, line: Vec::new(), escape: Escape::None, after_return: false, outgoing: Vec::new() };
        // Like other clients, speak first only on Telnet's own port. Elsewhere the server may
        // not know Telnet at all and would take the offers for typed text.
        if port == TELNET_PORT { wire.offer(); }
        wire
    }
    pub fn take_outgoing(&mut self) -> Vec<u8> { std::mem::take(&mut self.outgoing) }

    /// Whether typing is edited here a line at a time, and whether it is shown here.
    fn modes(&self) -> (bool, bool) {
        match &self.telnet {
            Some(telnet) => (telnet.them[usize::from(SUPPRESS_GO_AHEAD)] != Side::On, telnet.them[usize::from(ECHO)] != Side::On),
            None => (self.local_echo, self.local_echo),
        }
    }

    /// Takes bytes from the server and returns what the terminal shows.
    pub fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.telnet.is_none() {
            if !self.local_echo { return bytes.to_vec(); }
            // Line-based text services often end lines with a bare line feed.
            let mut shown = Vec::with_capacity(bytes.len());
            for &byte in bytes {
                if byte == b'\n' && !self.after_return { shown.push(b'\r'); }
                self.after_return = byte == b'\r'; shown.push(byte);
            }
            return shown;
        }
        let mut shown = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            let Some(telnet) = &mut self.telnet else { break };
            match telnet.parse {
                Parse::Data if byte == IAC => telnet.parse = Parse::Command,
                // A return that is not a new line arrives as CR NUL (RFC 854).
                Parse::Data if byte == 0 && self.after_return && telnet.them[usize::from(BINARY)] != Side::On => self.after_return = false,
                Parse::Data => { self.after_return = byte == b'\r'; shown.push(byte); },
                Parse::Command if byte == IAC => { telnet.parse = Parse::Data; shown.push(byte); },
                Parse::Command => telnet.command(byte),
                Parse::Option(verb) => { telnet.parse = Parse::Data; self.negotiate(verb, byte); },
                // The first byte is the option, even when it is 255.
                Parse::Sub if byte == IAC && !telnet.sub.is_empty() => telnet.parse = Parse::SubCommand,
                Parse::Sub => telnet.collect(byte),
                Parse::SubCommand if byte == IAC => { telnet.parse = Parse::Sub; telnet.collect(byte); },
                Parse::SubCommand if byte == SE => { telnet.parse = Parse::Data; self.subnegotiated(); },
                // The end marker is missing: do not swallow the rest of the session.
                Parse::SubCommand => telnet.command(byte),
            }
        }
        // The server now edits lines itself, so it needs what was already typed.
        if !self.modes().0 { self.send_line(); }
        shown
    }

    /// Takes typed bytes and returns what the terminal shows of them.
    pub fn input(&mut self, bytes: &[u8]) -> Vec<u8> {
        let (edit, echo) = self.modes(); let mut shown = Vec::new();
        if !edit { self.send(bytes); if !echo { return shown; } }
        for &byte in bytes {
            if self.escape.part(byte) { continue; }
            match byte {
                b'\r' | b'\n' => {
                    shown.extend(b"\r\n");
                    if edit { self.send_line(); self.send(if self.telnet.is_some() { b"\r" } else { b"\r\n" }); }
                },
                b'\t' | 0x20..=0x7e | 0x80.. => {
                    shown.push(if byte == b'\t' { b' ' } else { byte });
                    if edit { self.line.push(byte); if self.line.len() >= LINE_BYTES { self.send_line(); } }
                },
                0x08 | 0x7f if edit => self.erase(&mut shown),
                0x15 if edit => while !self.line.is_empty() { self.erase(&mut shown); }, // Ctrl+U
                0x03 if edit => { self.line.clear(); shown.extend(b"^C\r\n"); self.send(&[byte]); },
                // Any other control key acts at once, on what was typed before it.
                _ if edit => { self.send_line(); self.send(&[byte]); },
                _ => {},
            }
        }
        if echo { shown } else { Vec::new() }
    }

    pub fn resize(&mut self, size: TerminalSize) {
        if self.size == size { return; }
        self.size = size; self.send_size();
    }

    fn erase(&mut self, shown: &mut Vec<u8>) {
        let Some(last) = self.line.iter().rposition(|byte| byte & 0xc0 != 0x80) else { self.line.clear(); return };
        let removed = self.line.split_off(last);
        let width = std::str::from_utf8(&removed).ok().and_then(|text| text.chars().next()).and_then(char::width).unwrap_or(1);
        for _ in 0..width { shown.extend(b"\x08 \x08"); }
    }
    fn send_line(&mut self) { let line = std::mem::take(&mut self.line); self.send(&line); }
    fn send(&mut self, bytes: &[u8]) {
        let Some(telnet) = &self.telnet else { self.outgoing.extend(bytes); return };
        let binary = telnet.us[usize::from(BINARY)] == Side::On;
        for &byte in bytes {
            self.outgoing.push(byte);
            // A return is sent as CR LF (RFC 1123, 3.3.1). The byte 255 is doubled.
            if byte == IAC { self.outgoing.push(IAC); } else if byte == b'\r' && !binary { self.outgoing.push(b'\n'); }
        }
    }

    fn offer(&mut self) {
        let Some(telnet) = &mut self.telnet else { return };
        telnet.offered = true;
        for option in [WINDOW_SIZE, TERMINAL_TYPE, SUPPRESS_GO_AHEAD] { telnet.us[usize::from(option)] = Side::Asked; self.outgoing.extend([IAC, WILL, option]); }
        for option in [SUPPRESS_GO_AHEAD, ECHO] { telnet.them[usize::from(option)] = Side::Asked; self.outgoing.extend([IAC, DO, option]); }
    }
    fn negotiate(&mut self, verb: u8, option: u8) {
        if self.telnet.as_ref().is_some_and(|telnet| !telnet.offered) { self.offer(); }
        let Some(telnet) = &mut self.telnet else { return };
        let index = usize::from(option);
        let (side, known, accept, refuse) = if matches!(verb, WILL | WONT) {
            (&mut telnet.them[index], matches!(option, BINARY | ECHO | SUPPRESS_GO_AHEAD), DO, DONT)
        } else {
            (&mut telnet.us[index], matches!(option, BINARY | SUPPRESS_GO_AHEAD | TERMINAL_TYPE | WINDOW_SIZE), WILL, WONT)
        };
        let answer = match (matches!(verb, WILL | DO), *side) {
            (true, Side::On) | (false, Side::Off) => return,
            (true, Side::Asked) => { *side = Side::On; None },
            (true, Side::Off) if known => { *side = Side::On; Some(accept) },
            (true, Side::Off) => Some(refuse),
            (false, Side::Asked) => { *side = Side::Off; None },
            (false, Side::On) => { *side = Side::Off; Some(refuse) },
        };
        if let Some(answer) = answer { self.outgoing.extend([IAC, answer, option]); }
        if (verb, option) == (DO, WINDOW_SIZE) { self.send_size(); }
    }
    fn subnegotiated(&mut self) {
        let Some(telnet) = &self.telnet else { return };
        const SEND: u8 = 1; const IS: u8 = 0;
        if telnet.sub == [TERMINAL_TYPE, SEND] && telnet.us[usize::from(TERMINAL_TYPE)] == Side::On {
            self.outgoing.extend([IAC, SB, TERMINAL_TYPE, IS]); self.outgoing.extend(TERMINAL); self.outgoing.extend([IAC, SE]);
        }
    }
    fn send_size(&mut self) {
        if !self.telnet.as_ref().is_some_and(|telnet| telnet.us[usize::from(WINDOW_SIZE)] == Side::On) { return; }
        self.outgoing.extend([IAC, SB, WINDOW_SIZE]);
        for byte in [self.size.columns.to_be_bytes(), self.size.rows.to_be_bytes()].concat() {
            self.outgoing.push(byte); if byte == IAC { self.outgoing.push(IAC); }
        }
        self.outgoing.extend([IAC, SE]);
    }
}
impl Telnet {
    fn command(&mut self, byte: u8) {
        self.parse = match byte {
            WILL | WONT | DO | DONT => Parse::Option(byte),
            SB => { self.sub.clear(); Parse::Sub },
            _ => Parse::Data, // no-operation, go-ahead, data mark
        };
    }
    // Longer subnegotiations are none that this client answers.
    fn collect(&mut self, byte: u8) { if self.sub.len() < SUBNEGOTIATION_BYTES { self.sub.push(byte); } }
}

pub struct Backend { target: TelnetTarget, control: BackendControl, output: StreamWorker, resolved: oneshot::Receiver<Vec<IpAddr>> }

pub fn create(target: TelnetTarget, wake: impl Fn() + Send + Sync + 'static) -> Result<(BackendControl, Backend), Failure> {
    crate::model::validate_telnet_target(&target.host, target.port).map_err(|_| Failure::Target)?;
    if !(1..=256).contains(&target.rows) || !(1..=512).contains(&target.columns) { return Err(Failure::TerminalSize); }
    let (control, output) = BackendControl::new(wake); let resolved = control.expect_addresses();
    Ok((control.clone(), Backend { target, control, output, resolved }))
}

impl Backend {
    pub fn control(&self) -> Box<BackendControl> { Box::new(self.control.clone()) }
    // Like the SSH backend: called once on the session's own thread, and the final phase is
    // published only after the connection is gone.
    pub fn run(self) {
        let Self { target, control, mut output, resolved } = self;
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(_) => { control.complete(Err(Failure::Runtime)); return; },
        };
        let result = runtime.block_on(session(&target, &control, &mut output, resolved)); drop(runtime);
        // The shared texts for these name SSH.
        match result {
            Err(Failure::Resolve) => control.describe("The host name could not be resolved.".into()),
            Err(Failure::Connect | Failure::Deadline) => control.describe("The server could not be reached.".into()),
            Err(Failure::Channel) => control.describe("The connection was lost.".into()),
            _ => {},
        }
        control.complete(result); output.finish();
    }
}

async fn session(target: &TelnetTarget, control: &BackendControl, output: &mut StreamWorker, resolved: oneshot::Receiver<Vec<IpAddr>>) -> Result<(), Failure> {
    let socket = control.open_socket(resolved, &target.host, target.port, &target.via).await?;
    // Servers send the data mark that follows an interrupt as TCP urgent data. The system would
    // take it out of the stream, and the next byte would be read as the command instead.
    SockRef::from(&socket).set_out_of_band_inline(true).map_err(|_| Failure::Connect)?;
    let mut commands = output.take_commands().ok_or(Failure::Channel)?;
    let wire = RefCell::new(Wire::new(target.raw, target.local_echo, target.port, TerminalSize { rows: target.rows, columns: target.columns }));
    let output = Mutex::new(output); let answers = Notify::new();
    control.phase(Phase::Connected);
    // Reading and writing take turns in one task but never wait for each other, so a server that
    // echoes a long paste cannot stall it.
    let read = async {
        let mut buffer = vec![0; READ_BYTES];
        loop {
            socket.readable().await.map_err(|_| Failure::Channel)?;
            let length = match socket.try_read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(length) => length,
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => continue,
                Err(_) => return Err(Failure::Channel),
            };
            let shown = wire.borrow_mut().receive(&buffer[..length]);
            if wire.borrow().outgoing.len() > OUTGOING_BYTES { return Err(Failure::Channel); }
            answers.notify_one(); show(&output, shown).await?;
        }
    };
    let write = async {
        loop {
            let outgoing = wire.borrow_mut().take_outgoing();
            if !outgoing.is_empty() {
                // The reader reports how the connection ended, after the server's last words.
                if send(&socket, &outgoing).await.is_err() { std::future::pending::<()>().await; }
                continue;
            }
            tokio::select! { biased;
                _ = answers.notified() => {},
                command = commands.next_command() => match command? {
                    StreamCommand::Input(bytes) => { let shown = wire.borrow_mut().input(&bytes); show(&output, shown).await?; },
                    StreamCommand::Resize(size) => wire.borrow_mut().resize(size),
                    StreamCommand::Break => {},
                },
            }
        }
    };
    tokio::select! { biased;
        _ = control.cancelled() => Err(Failure::Cancelled),
        result = read => result,
        result = write => result,
    }
}
async fn show(output: &Mutex<&mut StreamWorker>, bytes: Vec<u8>) -> Result<(), Failure> {
    let mut output = output.lock().await;
    for packet in bytes.chunks(PACKET_BYTES) { output.output(packet.to_vec()).await?; }
    Ok(())
}
async fn send(socket: &TcpStream, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        socket.writable().await?;
        match socket.try_write(bytes) {
            Ok(length) => bytes = &bytes[length..],
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {},
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
