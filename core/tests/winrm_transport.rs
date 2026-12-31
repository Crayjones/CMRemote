//! How a WinRM session reaches and trusts its server, on this computer only. Signing in and
//! running commands need Windows: see winrm_live.rs.
use remotemanager_core::ssh::{BackendControl, Failure, ffi::WinrmTarget, password_auth, transport::Phase, winrm};
use std::{sync::Arc, thread, time::{Duration, Instant}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::mpsc};
use tokio_rustls::{TlsAcceptor, rustls::{ServerConfig, crypto::ring, pki_types::{CertificateDer, PrivateKeyDer}}};

// Two self-signed certificates for localhost and their keys, made for these tests.
const CERTIFICATES: [(&str, &str); 2] = [
    ("308201763082011ca00302010202141a8df307db3d298d147732e5c76678bf124c7a17300a06082a8648ce3d04030230153113301106035504030c0a77696e726d2e746573743020170d32\
    36313233313034323535355a180f32313236313230373034323535355a30153113301106035504030c0a77696e726d2e746573743059301306072a8648ce3d020106082a8648ce3d030107\
    03420004fe3807345fba17c564e75c0a3ea1b94cf8850c800c7ca965e94943beff8e28b1cfd30bd77e7e1a9f6c5b7a4269130a952d17920e84f2adffe9da0f3f55144b22a3483046301d06\
    03551d0e041604149a98eeb9596b02b9f218d5042d79fcb7ffdb8d8b300f0603551d130101ff040530030101ff30140603551d11040d300b82096c6f63616c686f7374300a06082a8648ce\
    3d0403020348003045022100ab21321255edf127b0d293a4b3d4a9d3cf9cc94c386da8ca865230ef56328c340220223fb6ed4875f148930bb9de3727e1ec9aa5345b8b3032be40ebed1f68\
    97ecff",
    "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b02010104202a7bd9bad2ff3dd24c8853097f538e40e88446de522671e740ff4937d13b1b0ca14403420004fe\
    3807345fba17c564e75c0a3ea1b94cf8850c800c7ca965e94943beff8e28b1cfd30bd77e7e1a9f6c5b7a4269130a952d17920e84f2adffe9da0f3f55144b22"),
    ("308201773082011ca0030201020214647d6a54c4a3d316b5a54998d59f0d46e3f59acd300a06082a8648ce3d04030230153113301106035504030c0a77696e726d2e746573743020170d32\
    36313233313034323535355a180f32313236313230373034323535355a30153113301106035504030c0a77696e726d2e746573743059301306072a8648ce3d020106082a8648ce3d030107\
    03420004fc86a648951efc737287f180e7ced02cf9fe44e04534be885cfe2b32a21fb9a72088d4adddb0c80b4dd7cf37accf60cc38b121f34a3a99491fd350f402862415a3483046301d06\
    03551d0e0416041457525f80175e9efe583128cd4257b49b2eceee6e300f0603551d130101ff040530030101ff30140603551d11040d300b82096c6f63616c686f7374300a06082a8648ce\
    3d0403020349003046022100ece851566b2a7ec0e88bf7fedd28fbf04686ec10192b0f804a4195550ea31f0a022100ebfc67c268b297b775df11aabbb5eab5731b4913b004cc60a282b5ce\
    f3dc3aa5",
    "308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420b7709e9c8943bae9cdc3475fa2e42ec2bafead452d2cafc160b25c313d203efda14403420004fc\
    86a648951efc737287f180e7ced02cf9fe44e04534be885cfe2b32a21fb9a72088d4adddb0c80b4dd7cf37accf60cc38b121f34a3a99491fd350f402862415"),
];
fn bytes(hex: &str) -> Vec<u8> { (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect() }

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
    WinrmTarget { host: host.into(), port, username: "EXAMPLE\\someone".into(), domain: String::new(), https, rows: 24, columns: 80 }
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
