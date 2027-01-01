use remotemanager_core::ssh::{Failure, ffi::{Route, TelnetTarget}, stream::TerminalSize, telnet::{self, Wire}, transport::{BackendControl, Phase}};
use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, thread::{self, JoinHandle}, time::{Duration, Instant}};

const SIZE: TerminalSize = TerminalSize { rows: 24, columns: 80 };
const IAC: u8 = 255; const DONT: u8 = 254; const DO: u8 = 253; const WONT: u8 = 252; const WILL: u8 = 251; const SB: u8 = 250; const SE: u8 = 240;
const BINARY: u8 = 0; const ECHO: u8 = 1; const SGA: u8 = 3; const TTYPE: u8 = 24; const NAWS: u8 = 31; const LINEMODE: u8 = 34; const ENVIRON: u8 = 39;
const OFFERS: [u8; 15] = [IAC, WILL, NAWS, IAC, WILL, TTYPE, IAC, WILL, SGA, IAC, DO, SGA, IAC, DO, ECHO];

fn telnet() -> Wire { let mut wire = Wire::new(false, true, 23, SIZE); assert_eq!(wire.take_outgoing(), OFFERS); wire }
// A server that edits and echoes lines itself, as login shells and network devices do.
fn remote() -> Wire { let mut wire = telnet(); wire.receive(&[IAC, WILL, ECHO, IAC, WILL, SGA]); assert!(wire.take_outgoing().is_empty()); wire }
fn typed(wire: &mut Wire, bytes: &[u8]) -> (String, Vec<u8>) { let shown = wire.input(bytes); (String::from_utf8(shown).unwrap(), wire.take_outgoing()) }

#[test]
fn speaks_first_only_on_the_telnet_port() {
    for port in [2001, 80] {
        let mut wire = Wire::new(false, true, port, SIZE); assert!(wire.take_outgoing().is_empty());
        assert_eq!(wire.receive(b"220 ready\r\n"), b"220 ready\r\n"); assert!(wire.take_outgoing().is_empty());
        // The first negotiation shows that the server knows Telnet.
        assert!(wire.receive(&[IAC, WILL, ECHO]).is_empty()); assert_eq!(wire.take_outgoing(), OFFERS);
    }
}

#[test]
fn answers_each_option_once_and_refuses_the_rest() {
    let mut wire = telnet();
    // Answers to our own offers need no reply, except the size that follows its acceptance.
    wire.receive(&[IAC, DO, NAWS, IAC, DO, TTYPE, IAC, DO, SGA, IAC, WILL, SGA, IAC, WILL, ECHO]);
    assert_eq!(wire.take_outgoing(), [IAC, SB, NAWS, 0, 80, 0, 24, IAC, SE]);
    wire.receive(&[IAC, DO, NAWS, IAC, WILL, ECHO]); assert!(wire.take_outgoing().is_empty());
    // The environment stays private, and the server cannot turn this client into an echo.
    wire.receive(&[IAC, DO, ENVIRON, IAC, DO, LINEMODE, IAC, DO, ECHO, IAC, WILL, 200]);
    assert_eq!(wire.take_outgoing(), [IAC, WONT, ENVIRON, IAC, WONT, LINEMODE, IAC, WONT, ECHO, IAC, DONT, 200]);
    wire.receive(&[IAC, DONT, ENVIRON, IAC, WONT, 200]); assert!(wire.take_outgoing().is_empty());
    wire.receive(&[IAC, WONT, ECHO, IAC, WILL, ECHO, IAC, DONT, NAWS]);
    assert_eq!(wire.take_outgoing(), [IAC, DONT, ECHO, IAC, DO, ECHO, IAC, WONT, NAWS]);
    wire.resize(TerminalSize { rows: 30, columns: 90 }); assert!(wire.take_outgoing().is_empty());
}

#[test]
fn terminal_type_and_size_are_reported() {
    let mut wire = telnet(); let request = [IAC, SB, TTYPE, 1, IAC, SE];
    wire.receive(&request); assert!(wire.take_outgoing().is_empty());
    wire.receive(&[IAC, DO, TTYPE]); wire.receive(&request);
    assert_eq!(wire.take_outgoing(), [&[IAC, SB, TTYPE, 0][..], b"xterm-256color", &[IAC, SE]].concat());
    wire.receive(&[IAC, DO, NAWS]); wire.take_outgoing();
    wire.resize(TerminalSize { rows: 50, columns: 255 }); assert_eq!(wire.take_outgoing(), [IAC, SB, NAWS, 0, IAC, IAC, 0, 50, IAC, SE]);
    wire.resize(TerminalSize { rows: 50, columns: 255 }); assert!(wire.take_outgoing().is_empty());
}

#[test]
fn commands_split_anywhere_never_reach_the_terminal() {
    let stream = [b"one", &[IAC, IAC][..], &[IAC, DO, TTYPE, IAC, SB, TTYPE, 1, IAC, SE, IAC, 249], b"two", &[IAC, SB, 200], &[7; 5000], &[IAC, IAC, IAC, SE], b"three"].concat();
    let mut whole = telnet(); let expected = whole.receive(&stream); let answers = whole.take_outgoing();
    assert_eq!(expected, [b"one", &[IAC][..], b"two", b"three"].concat());
    let mut split = telnet(); let shown: Vec<u8> = stream.iter().flat_map(|byte| split.receive(&[*byte])).collect();
    assert_eq!(shown, expected); assert_eq!(split.take_outgoing(), answers);
    // The option byte is never a command, and CR NUL is a plain return unless the data is binary.
    let mut wire = telnet(); assert_eq!(wire.receive(&[&[IAC, SB, IAC, 1, 2, IAC, SE][..], b"a\r"].concat()), b"a\r"); assert_eq!(wire.receive(b"\0b\0\r\n\0"), b"b\0\r\n\0");
    wire.receive(&[IAC, WILL, BINARY]); assert_eq!(wire.receive(b"\r\0"), b"\r\0");
    // A missing end marker costs one command, not the rest of the session.
    let mut wire = telnet(); assert_eq!(wire.receive(&[&[IAC, SB, 200, 1, IAC, 241][..], b"visible"].concat()), b"visible");
}

#[test]
fn a_server_that_echoes_gets_every_key_at_once() {
    let mut wire = remote();
    assert_eq!(typed(&mut wire, b"ls\r"), (String::new(), b"ls\r\n".to_vec()));
    assert_eq!(typed(&mut wire, b"\x1b[A\x7f\x03"), (String::new(), b"\x1b[A\x7f\x03".to_vec()));
    assert_eq!(typed(&mut wire, &[b'a', IAC]).1, [b'a', IAC, IAC]);
    // A binary session sends a return as it is.
    wire.receive(&[IAC, DO, BINARY]); assert_eq!(wire.take_outgoing(), [IAC, WILL, BINARY]); assert_eq!(typed(&mut wire, b"\r").1, b"\r");
}

#[test]
fn a_silent_server_gets_edited_lines() {
    let mut wire = telnet();
    assert_eq!(typed(&mut wire, "h\u{e9}\u{4f60}".as_bytes()), ("h\u{e9}\u{4f60}".into(), vec![]));
    assert_eq!(typed(&mut wire, b"\x7f"), ("\x08 \x08\x08 \x08".into(), vec![])); assert_eq!(typed(&mut wire, b"\x08"), ("\x08 \x08".into(), vec![]));
    assert_eq!(typed(&mut wire, b"\x1b[A\x1bOPi\r"), ("i\r\n".into(), b"hi\r\n".to_vec()));
    assert_eq!(typed(&mut wire, b"\x7fwrong\x15ok\r").1, b"ok\r\n"); assert_eq!(typed(&mut wire, b"half\x03").1, b"\x03"); assert_eq!(typed(&mut wire, b"\r").1, b"\r\n");
    assert_eq!(typed(&mut wire, b"end\x04").1, b"end\x04");
    // Text longer than one line is sent in parts, never dropped.
    let long = vec![b'x'; 10_000]; let mut sent = typed(&mut wire, &long).1; sent.extend(typed(&mut wire, b"\r").1); assert_eq!(sent, [&long[..], b"\r\n"].concat());
}

#[test]
fn a_password_prompt_hides_typing_but_keeps_editing() {
    let mut wire = telnet(); wire.receive(&[IAC, WILL, ECHO]);
    assert_eq!(typed(&mut wire, b"secrex\x7ft\r"), (String::new(), b"secret\r\n".to_vec()));
    wire.receive(&[IAC, WONT, ECHO]); wire.take_outgoing(); assert_eq!(typed(&mut wire, b"look").0, "look");
    // The server takes over editing: it gets what was already typed.
    wire.receive(&[IAC, WILL, SGA]); assert_eq!(wire.take_outgoing(), b"look");
}

#[test]
fn raw_connections_have_no_protocol() {
    let mut line = Wire::new(true, true, 23, SIZE); assert!(line.take_outgoing().is_empty());
    assert_eq!(typed(&mut line, b"GET /\r"), ("GET /\r\n".into(), b"GET /\r\n".to_vec())); assert_eq!(typed(&mut line, &[0xc3, 0xbf, b'\r']).1, [0xc3, 0xbf, b'\r', b'\n']);
    assert_eq!(line.receive(b"a\nb\r"), b"a\r\nb\r"); assert_eq!(line.receive(b"\nc"), b"\nc");
    let mut keys = Wire::new(true, false, 23, SIZE); let every: Vec<u8> = (0..=255).collect();
    assert_eq!(keys.receive(&every), every); assert_eq!(keys.input(&every), b""); assert_eq!(keys.take_outgoing(), every);
    keys.resize(TerminalSize { rows: 1, columns: 1 }); assert!(keys.take_outgoing().is_empty());
}

fn target(port: u16, raw: bool, local_echo: bool) -> TelnetTarget { TelnetTarget { host: "localhost".into(), port, raw, local_echo, rows: 24, columns: 80, via: Route::direct() } }
fn start(target: TelnetTarget) -> (BackendControl, JoinHandle<()>) {
    let (control, backend) = telnet::create(target, || {}).unwrap(); assert!(control.resolved(vec!["127.0.0.1".into()]));
    (control, thread::spawn(move || backend.run()))
}
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() { assert!(Instant::now() < deadline, "timed out: {what}"); thread::sleep(Duration::from_millis(2)); }
}
fn connected(control: &BackendControl) { wait("connect", || control.drain().phase == Phase::Connected); }
fn accept(listener: &TcpListener) -> TcpStream { let (socket, _) = listener.accept().unwrap(); socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap(); socket }
fn finish(control: &BackendControl, worker: JoinHandle<()>) -> (Phase, String, Vec<u8>) {
    let mut output = Vec::new(); let mut last = None;
    wait("end", || { let drained = control.drain(); output.extend(drained.stream.packets.concat()); let ended = drained.stream.ended; last = Some(drained.phase); ended });
    worker.join().unwrap(); (last.unwrap(), control.poll().error, output)
}

#[test]
fn a_session_exchanges_text_and_ends_with_the_server() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let (control, worker) = start(target(listener.local_addr().unwrap().port(), false, true));
    let mut server = accept(&listener); connected(&control);
    server.write_all(&[IAC, WILL, ECHO, IAC, WILL, SGA, IAC, DO, NAWS]).unwrap(); let mut answers = [0; 24]; server.read_exact(&mut answers).unwrap();
    assert_eq!(answers[..15], OFFERS); assert_eq!(answers[15..], [IAC, SB, NAWS, 0, 80, 0, 24, IAC, SE]);
    control.resize(40, 120).unwrap(); let mut size = [0; 9]; server.read_exact(&mut size).unwrap(); assert_eq!(size, [IAC, SB, NAWS, 0, 120, 0, 40, IAC, SE]);
    control.input(b"exit\r").unwrap(); let mut line = [0; 6]; server.read_exact(&mut line).unwrap(); assert_eq!(&line, b"exit\r\n");
    server.write_all(b"bye\r\n").unwrap(); drop(server);
    assert_eq!(finish(&control, worker), (Phase::Disconnected, String::new(), b"bye\r\n".to_vec())); assert_eq!(control.input(b"x"), Err(Failure::StreamClosed));
}

#[test]
fn a_long_paste_to_an_echoing_server_does_not_stall() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let (control, worker) = start(target(listener.local_addr().unwrap().port(), true, false));
    let mut server = accept(&listener); connected(&control); let total = 8 * 1024 * 1024;
    // Reads only as fast as its echo is taken.
    let echo = thread::spawn(move || { let mut buffer = [0; 4096]; let mut seen = 0; while seen < total { let length = server.read(&mut buffer).unwrap(); server.write_all(&buffer[..length]).unwrap(); seen += length; } });
    let block = vec![b'p'; 32 * 1024]; let (mut sent, mut received) = (0, 0);
    wait("echo", || {
        while sent < total && control.input(&block).is_ok() { sent += block.len(); }
        received += control.drain().stream.packets.iter().map(Vec::len).sum::<usize>(); received == total
    });
    echo.join().unwrap(); assert_eq!(finish(&control, worker).0, Phase::Disconnected);
}

#[test]
fn stopping_and_failures_end_promptly() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let port = listener.local_addr().unwrap().port();
    // A server that never reads cannot hold up closing the tab.
    let (control, worker) = start(target(port, true, false)); let server = accept(&listener); connected(&control);
    let block = vec![b'p'; 32 * 1024]; let mut full = 0;
    while full < 20 { if control.input(&block).is_err() { full += 1; thread::sleep(Duration::from_millis(5)); } }
    let stopped = Instant::now(); control.stop(); assert_eq!(finish(&control, worker).0, Phase::Cancelled); assert!(stopped.elapsed() < Duration::from_secs(2)); drop(server);
    drop(listener); let (control, worker) = start(target(port, false, true));
    assert_eq!(finish(&control, worker), (Phase::Failed, "The server could not be reached.".into(), vec![]));
    let (control, backend) = telnet::create(target(port, false, true), || {}).unwrap(); assert!(control.resolved(vec![]));
    let worker = thread::spawn(move || backend.run()); assert_eq!(finish(&control, worker).1, "The host name could not be resolved.");
    for bad in [TelnetTarget { host: "telnet://host".into(), ..target(23, false, true) }, target(0, true, true)] { assert!(matches!(telnet::create(bad, || {}), Err(Failure::Target))); }
}

#[test]
fn an_urgent_data_mark_stays_in_the_stream() {
    // After an interrupt, servers send the mark as TCP urgent data: BSD's marks its second byte, GNU telnetd its first.
    for (urgent, rest) in [(&[IAC, 242][..], &[][..]), (&[IAC], &[242])] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let (control, worker) = start(target(listener.local_addr().unwrap().port(), false, true));
        let mut server = accept(&listener); connected(&control);
        server.write_all(b"one").unwrap(); socket2::SockRef::from(&server).send_out_of_band(urgent).unwrap(); server.write_all(&[rest, &[IAC, WILL, ECHO], b"two"].concat()).unwrap();
        server.shutdown(std::net::Shutdown::Write).unwrap(); let (phase, _, output) = finish(&control, worker);
        assert_eq!((phase, String::from_utf8_lossy(&output).into_owned()), (Phase::Disconnected, "onetwo".into()));
    }
}

#[test]
fn a_server_that_only_asks_is_cut_off() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let (control, worker) = start(target(listener.local_addr().unwrap().port(), false, true));
    let mut server = accept(&listener); connected(&control); let questions = [IAC, DO, 200].repeat(10_000);
    let flood = thread::spawn(move || { while server.write_all(&questions).is_ok() {} });
    assert_eq!(finish(&control, worker), (Phase::Failed, "The connection was lost.".into(), vec![])); flood.join().unwrap();
}
