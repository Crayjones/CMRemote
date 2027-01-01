//! How a WinRM session reaches and trusts its server, on this computer only. Signing in and
//! running commands need Windows: see winrm_live.rs.
mod certificates;
use certificates::{CERTIFICATES, bytes};
use remotemanager_core::ssh::{BackendControl, Failure, ffi::WinrmTarget, password_auth, transport::Phase, winrm};
use std::{sync::Arc, thread, time::{Duration, Instant}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::mpsc};
use tokio_rustls::{TlsAcceptor, rustls::{ServerConfig, crypto::ring, pki_types::{CertificateDer, PrivateKeyDer}}};

/// Serves one certificate per connection, in order. Reports what each connection sent (None: it
/// did not finish the handshake) and answers a request with 401.
fn server(certificates: Vec<usize>) -> (u16, mpsc::UnboundedReceiver<Option<String>>) {
    let (send, receive) = mpsc::unbounded_channel(); let (ready, port) = std::sync::mpsc::channel();
    thread::spawn(move || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); ready.send(listener.local_addr().unwrap().port()).unwrap();
        for index in certificates {
            let (certificate, key) = CERTIFICATES[index];
            #[allow(deprecated)]
            let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider())).with_safe_default_protocol_versions().unwrap().with_no_client_auth()
                .with_single_cert(vec![CertificateDer::from(bytes(certificate))], PrivateKeyDer::try_from(bytes(key)).unwrap()).unwrap();
            let (socket, _) = listener.accept().await.unwrap(); let send = send.clone();
            // The next connection can come before this one closes.
            tokio::spawn(async move {
                let Ok(mut socket) = TlsAcceptor::from(Arc::new(config)).accept(socket).await else { let _ = send.send(None); return; };
                let mut buffer = vec![0; 16384]; let mut seen = Vec::new();
                while let Ok(length @ 1..) = socket.read(&mut buffer).await {
                    seen.extend_from_slice(&buffer[..length]);
                    if socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\n\r\n").await.is_err() { break; }
                }
                let _ = send.send(Some(String::from_utf8_lossy(&seen).into_owned()));
            });
        }
        // Keep the connections' tasks running until every report is in.
        send.closed().await;
    }));
    (port.recv().unwrap(), receive)
}
fn target(host: &str, port: u16, https: bool) -> WinrmTarget {
    WinrmTarget { host: host.into(), port, username: "EXAMPLE\\someone".into(), domain: String::new(), https, rows: 24, columns: 80, via: remotemanager_core::ssh::ffi::Route::direct() }
}
fn start(target: WinrmTarget) -> (BackendControl, thread::JoinHandle<()>) {
    let password = password_auth(b"synthetic-password".to_vec()).unwrap().into_password().unwrap();
    let (control, backend) = winrm::create(target, password, || {}).unwrap(); (control, thread::spawn(move || backend.run()))
}
// Runs a session to its end, answering the certificate question. Returns the phase, the reason and the certificates seen.
fn finish(target: WinrmTarget, allow: bool) -> (Phase, String, Vec<Vec<u8>>) {
    let (control, worker) = start(target); let start = Instant::now(); let mut seen = Vec::new();
    loop {
        let drain = control.drain();
        if let Some(host) = drain.host {
            assert_eq!(drain.phase, Phase::WaitingTrust); assert_eq!(host.identity.algorithm, "x509"); assert_eq!(host.identity.fingerprint.len(), 64);
            seen.push(host.identity.key); assert!(!control.host_answer("stale", true)); assert!(control.host_answer(&host.request, allow));
        }
        if matches!(drain.phase, Phase::Failed | Phase::Disconnected | Phase::Cancelled) { worker.join().unwrap(); return (drain.phase, control.poll().error, seen); }
        assert!(start.elapsed() < Duration::from_secs(20), "still {:?}", drain.phase); thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_rejected_certificate_receives_nothing() {
    let (port, mut seen) = server(vec![0]);
    let (phase, error, certificates) = finish(target("localhost", port, true), false);
    assert_eq!(phase, Phase::Failed); assert_eq!(error, "The server certificate was not trusted."); assert_eq!(certificates, [bytes(CERTIFICATES[0].0)]);
    assert_eq!(seen.blocking_recv().unwrap().as_deref(), Some(""));
}
#[test]
fn only_the_approved_certificate_can_receive_the_sign_in() {
    // The same certificate again: the sign-in starts. This server offers no NTLM, so it ends there.
    let (port, mut seen) = server(vec![0; 8]);
    let (phase, error, _) = finish(target("localhost", port, true), true);
    assert_eq!(phase, Phase::Failed); assert!(!error.contains("synthetic-password"), "{error}");
    assert_eq!(seen.blocking_recv().unwrap().as_deref(), Some(""));
    let request = loop { if let Some(text) = seen.blocking_recv().unwrap() && !text.is_empty() { break text; } };
    assert!(request.starts_with("POST /wsman") && request.contains("Negotiate TlRMTVNTUA"), "{request}"); assert!(!request.contains("Basic ") && !request.contains("someone") && !request.contains("synthetic-password"));
    // Another certificate on the next connection: nothing is sent to it.
    let (port, mut seen) = server(vec![0, 1, 1, 1]);
    let (phase, error, _) = finish(target("localhost", port, true), true);
    assert_eq!(phase, Phase::Failed); assert!(!error.is_empty());
    assert_eq!(seen.blocking_recv().unwrap().as_deref(), Some("")); assert!(seen.blocking_recv().unwrap().is_none_or(|text| text.is_empty()));
}
#[test]
fn failures_say_what_to_check() {
    let free = { let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); listener.local_addr().unwrap().port() };
    for https in [true, false] {
        let (phase, error, seen) = finish(target("127.0.0.1", free, https), true);
        assert_eq!(phase, Phase::Failed); assert!(seen.is_empty()); assert!(error.contains(&format!("127.0.0.1:{free}")), "{error}");
        assert_eq!(error.contains("The server may only offer HTTP"), https, "{error}");
    }
    // An HTTP server on an HTTPS connection.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); let port = listener.local_addr().unwrap().port();
    thread::spawn(move || { use std::io::{Read, Write}; let (mut socket, _) = listener.accept().unwrap(); let _ = socket.read(&mut [0; 1024]); let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n"); });
    let (_, error, _) = finish(target("127.0.0.1", port, true), true); assert!(error.contains("did not complete an HTTPS connection"), "{error}");
}
#[test]
fn closing_the_tab_ends_a_silent_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); let port = listener.local_addr().unwrap().port();
    for https in [true, false] {
        let (control, worker) = start(target("127.0.0.1", port, https)); let _peer = listener.accept().unwrap();
        let start = Instant::now(); control.stop(); worker.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1)); assert_eq!(control.drain().phase, Phase::Cancelled);
    }
}
#[test]
fn unusable_targets_are_refused_before_connecting() {
    let create = |change: fn(&mut WinrmTarget)| {
        let mut target = target("localhost", 5986, true); change(&mut target);
        winrm::create(target, password_auth(b"synthetic-password".to_vec()).unwrap().into_password().unwrap(), || {}).err()
    };
    assert!(create(|_| {}).is_none());
    assert!(matches!(create(|target| target.username.clear()), Some(Failure::Target))); assert!(matches!(create(|target| target.port = 0), Some(Failure::Target)));
    assert!(matches!(create(|target| target.host = "user@host".into()), Some(Failure::Target))); assert!(matches!(create(|target| target.rows = 0), Some(Failure::TerminalSize)));
}
