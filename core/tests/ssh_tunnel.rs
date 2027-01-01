//! Sessions through an SSH jump host that this test owns.
#[cfg(unix)]
mod files_scenario;
#[cfg(unix)]
mod ftp_server;
use remotemanager_core::ssh::{self, Failure, ffi::{BackendTarget, Route, TelnetTarget, WinrmTarget}, telnet, transport::{self, BackendControl, Phase}, tunnel, winrm};
use russh::{Channel, ChannelOpenFailure, server};
use russh::keys::ssh_key::{PrivateKey, private::Ed25519Keypair};
use std::{sync::{Arc, Mutex}, thread::JoinHandle, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional}, net::{TcpListener, TcpStream}, time::{sleep, timeout}};

const SECRET: &[u8] = b"synthetic-tunnel-password";
type Asked = Arc<Mutex<Vec<(String, u32)>>>;

// Names ending in .invalid exist only behind this server, which finds them on its own computer.
struct Jump { asked: Asked }
impl server::Handler for Jump {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, password: &str) -> Result<server::Auth, Self::Error> {
        Ok(if password.as_bytes() == SECRET { server::Auth::Accept } else { server::Auth::reject() })
    }
    async fn channel_open_session(&mut self, _: Channel<server::Msg>, _: server::ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> { panic!("A tunnel needs no session channel") }
    async fn channel_open_direct_tcpip(&mut self, channel: Channel<server::Msg>, host: &str, port: u32, _: &str, _: u32, reply: server::ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> {
        self.asked.lock().unwrap().push((host.into(), port));
        if host == "forbidden.invalid" { reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await; return Ok(()); }
        match TcpStream::connect(("127.0.0.1", port as u16)).await {
            Ok(mut socket) => { reply.accept().await; tokio::spawn(async move { let _ = copy_bidirectional(&mut socket, &mut channel.into_stream()).await; }); },
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }
}
async fn jump() -> (u16, Asked, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let port = listener.local_addr().unwrap().port(); let asked = Asked::default(); let seen = asked.clone();
    let key = PrivateKey::new(Ed25519Keypair::from_seed(&[73; 32]).into(), "").unwrap();
    let config = Arc::new(server::Config { keys: vec![key], auth_rejection_time: Duration::ZERO, ..Default::default() });
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let _ = server::run_stream(config, socket, Jump { asked: seen }).await.unwrap().await;
    });
    (port, asked, task)
}
fn hop(host: &str, port: u16, via: Route) -> (BackendControl, JoinHandle<()>) {
    let target = BackendTarget { host: host.into(), port, username: "someone".into(), auth: "password".into(), key_path: String::new(), rows: 24, columns: 80, command: String::new(), tunnel: true, files: false, via };
    let (control, backend) = transport::create(target, ssh::password_auth(SECRET.to_vec()).unwrap(), || {}).unwrap();
    control.resolved(vec!["127.0.0.1".into()]); (control, std::thread::spawn(move || backend.run()))
}
fn raw(host: &str, port: u16, via: Route) -> (BackendControl, JoinHandle<()>) {
    let (control, backend) = telnet::create(TelnetTarget { host: host.into(), port, raw: true, local_echo: false, rows: 24, columns: 80, via }, || {}).unwrap();
    (control, std::thread::spawn(move || backend.run()))
}
// Polls until the session is in this phase, accepting its server key. Returns the output and error so far.
async fn reach(control: &BackendControl, phase: Phase) -> (Vec<u8>, Option<Failure>) {
    let mut output = Vec::new();
    timeout(Duration::from_secs(10), async {
        loop {
            let event = control.drain(); if let Some(host) = event.host { control.host_answer(&host.request, true); }
            output.extend(event.stream.packets.concat()); if event.phase == phase { return (output, event.error); }
            assert!(!matches!(event.phase, Phase::Failed | Phase::Disconnected), "{:?} {:?}", event.phase, event.error); sleep(Duration::from_millis(2)).await;
        }
    }).await.unwrap_or_else(|_| panic!("never reached {phase:?}"))
}
async fn read(control: &BackendControl, length: usize) -> Vec<u8> {
    let mut output = Vec::new();
    timeout(Duration::from_secs(20), async { while output.len() < length { output.extend(control.drain().stream.packets.concat()); sleep(Duration::from_millis(1)).await; } }).await.expect("output"); output
}
async fn tunnel(port: u16) -> (BackendControl, JoinHandle<()>, Route) {
    let (control, thread) = hop("jump.invalid", port, Route::direct()); reach(&control, Phase::Connected).await; let route = control.route(); assert!(!route.is_direct()); (control, thread, route)
}
async fn listener() -> (TcpListener, u16) { let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let port = listener.local_addr().unwrap().port(); (listener, port) }

#[tokio::test]
async fn a_session_reaches_a_name_that_only_the_jump_host_knows() {
    let (port, asked, server) = jump().await; let (control, thread, route) = tunnel(port).await; let (inner, inner_port) = listener().await;
    let (session, session_thread) = raw("inner.invalid", inner_port, route); let (mut peer, _) = inner.accept().await.unwrap(); reach(&session, Phase::Connected).await;
    // More than every window and buffer on the way holds, in both directions at once.
    let sent: Vec<u8> = (0..6_000_000u32).map(|i| (i % 251) as u8).collect(); let expected = sent.clone(); let (mut from, mut to) = peer.split();
    session.input(b"typed").unwrap(); let mut typed = [0; 5];
    let (_, _, received) = tokio::join!(async { to.write_all(&sent).await.unwrap() }, async { from.read_exact(&mut typed).await.unwrap() }, read(&session, expected.len()));
    assert_eq!(&typed, b"typed"); assert!(received == expected); assert_eq!(*asked.lock().unwrap(), [("inner.invalid".into(), inner_port.into())]);
    drop(peer); reach(&session, Phase::Disconnected).await; session_thread.join().unwrap();
    control.stop(); thread.join().unwrap(); reach(&control, Phase::Cancelled).await; server.await.unwrap();
}

#[tokio::test]
async fn tunnels_chain_and_end_together() {
    let (first, asked, _first_server) = jump().await; let (second, behind, _second_server) = jump().await;
    let (cable, cable_port) = listener().await; let network = tokio::spawn(async move {
        let (mut near, _) = cable.accept().await.unwrap(); let mut far = TcpStream::connect(("127.0.0.1", first)).await.unwrap(); let _ = copy_bidirectional(&mut near, &mut far).await;
    });
    let (outer, outer_thread, route) = tunnel(cable_port).await;
    let (inner, inner_thread) = hop("second.invalid", second, route); reach(&inner, Phase::Connected).await; let (listener, port) = listener().await;
    let (session, session_thread) = raw("inner.invalid", port, inner.route()); let (_peer, _) = listener.accept().await.unwrap(); reach(&session, Phase::Connected).await;
    assert_eq!(*asked.lock().unwrap(), [("second.invalid".into(), second.into())]); assert_eq!(*behind.lock().unwrap(), [("inner.invalid".into(), port.into())]);
    // The jump host goes away: everything behind it ends instead of hanging.
    network.abort(); let _ = network.await;
    for control in [&outer, &inner, &session] {
        timeout(Duration::from_secs(10), async { while !matches!(control.drain().phase, Phase::Disconnected | Phase::Failed) { sleep(Duration::from_millis(5)).await; } }).await.expect("ended");
    }
    for thread in [outer_thread, inner_thread, session_thread] { thread.join().unwrap(); }
}

#[tokio::test]
async fn refusals_are_told_apart_and_never_go_direct() {
    let (port, asked, _server) = jump().await; let (control, thread, route) = tunnel(port).await; let (closed, closed_port) = listener().await; drop(closed);
    for (host, port, failure) in [("forbidden.invalid", 22, Failure::TunnelRefused), ("inner.invalid", closed_port, Failure::TunnelConnect)] {
        let (session, session_thread) = raw(host, port, route.clone()); assert_eq!(reach(&session, Phase::Failed).await.1, Some(failure)); session_thread.join().unwrap();
    }
    assert_eq!(asked.lock().unwrap().len(), 2); control.stop(); thread.join().unwrap();
    // The server itself is reachable from here, but the tunnel is gone.
    let (open, open_port) = listener().await; let (session, session_thread) = raw("127.0.0.1", open_port, route); assert_eq!(reach(&session, Phase::Failed).await.1, Some(Failure::TunnelConnect));
    session_thread.join().unwrap(); assert!(timeout(Duration::from_millis(100), open.accept()).await.is_err());
}

#[tokio::test]
async fn other_programs_cannot_use_the_tunnel() {
    let (port, asked, _server) = jump().await; let (control, thread, route) = tunnel(port).await; let (_inner, inner_port) = listener().await;
    assert_eq!(route.secret.len(), 64);
    for secret in ["", "guess", &"0".repeat(64), &route.secret[..63], &format!("{}0", route.secret)] {
        assert_eq!(tunnel::connect(&Route { port: route.port, secret: secret.into() }, "inner.invalid", inner_port).await.unwrap_err(), Failure::TunnelConnect, "{secret}");
    }
    // Without a password, and with a request that skips the sign-in.
    for attempt in [&[5, 1, 0][..], &[5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1, 0, 22], &[4, 1, 0, 22, 127, 0, 0, 1, 0], b"GET / HTTP/1.1\r\n\r\n"] {
        let mut socket = TcpStream::connect(("127.0.0.1", route.port)).await.unwrap(); socket.write_all(attempt).await.unwrap(); let mut answer = Vec::new();
        let _ = timeout(Duration::from_secs(5), socket.read_to_end(&mut answer)).await.expect("closed"); assert!(answer.is_empty() || answer == [5, 255], "{answer:?}");
    }
    assert!(asked.lock().unwrap().is_empty()); tunnel::connect(&route, "inner.invalid", inner_port).await.unwrap(); assert_eq!(asked.lock().unwrap().len(), 1);
    control.stop(); thread.join().unwrap();
}

#[tokio::test]
async fn winrm_goes_through_the_tunnel() {
    let (port, asked, _server) = jump().await; let (control, thread, route) = tunnel(port).await;
    for https in [false, true] {
        let (inner, inner_port) = listener().await; asked.lock().unwrap().clear();
        let target = WinrmTarget { host: "inner.invalid".into(), port: inner_port, username: "someone".into(), domain: String::new(), https, rows: 24, columns: 80, via: route.clone() };
        let (session, backend) = winrm::create(target, ssh::password_auth(b"synthetic".to_vec()).unwrap().into_password().unwrap(), || {}).unwrap(); let session_thread = std::thread::spawn(move || backend.run());
        let (mut peer, _) = timeout(Duration::from_secs(10), inner.accept()).await.expect("request").unwrap(); let mut start = [0; 1024]; let length = peer.read(&mut start).await.unwrap(); let text = String::from_utf8_lossy(&start[..length]).to_lowercase();
        // A TLS handshake names the server; a plain request has it in its Host header.
        assert!(if https { start[0] == 22 && text.contains("inner.invalid") } else { text.starts_with("post /wsman") && text.contains(&format!("host: inner.invalid:{inner_port}")) }, "{text}");
        assert_eq!(asked.lock().unwrap()[0], ("inner.invalid".into(), inner_port.into())); session.stop(); drop(peer); session_thread.join().unwrap();
    }
    control.stop(); thread.join().unwrap();
}

// Both of FTP's connections, and every data connection, go through the tunnel.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ftp_goes_through_the_tunnel() {
    use files_scenario::{Folder, Session, run}; use ftp_server::{PASSWORD, Server, Tls, USER}; use remotemanager_core::ssh::{ffi::FtpTarget, ftp};
    let (port, asked, _server) = jump().await; let (control, thread, route) = tunnel(port).await;
    for modern in [true, false] {
        let home = Folder::new("ftp-tunnel"); let server = Server { modern, ..Server::new(&home.0, Tls::Explicit) }; let inner = server.start(); asked.lock().unwrap().clear();
        let target = FtpTarget { host: "inner.invalid".into(), port: inner, username: USER.into(), security: "explicit".into(), via: route.clone() };
        let (session, backend) = ftp::create(target, ssh::password_auth(PASSWORD.as_bytes().to_vec()).unwrap().into_password().unwrap(), || {}).unwrap(); let worker = std::thread::spawn(move || backend.run());
        tokio::task::block_in_place(|| { let mut session = Session::new(Box::new(session)); run(&mut session, home.0.to_str().unwrap()); session.stop(); worker.join().unwrap(); });
        let asked = asked.lock().unwrap(); assert!(asked.len() > 10 && asked.iter().all(|(host, _)| host == "inner.invalid")); assert!(asked.iter().filter(|(_, port)| *port == u32::from(inner)).count() >= 2);
    }
    control.stop(); thread.join().unwrap();
}
