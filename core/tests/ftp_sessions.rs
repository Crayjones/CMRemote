//! FTP sessions against the server in ftp_server. See files_live.rs for real ones.
#![cfg(unix)]
mod files_scenario;
mod ftp_server;
use files_scenario::{Folder, Session, request, run};
use ftp_server::{CERTIFICATES, PASSWORD, Server, Tls, USER, bytes};
use remotemanager_core::ssh::{self, BackendControl, Failure, ffi::{FileAction, FileRequest, FtpTarget, Route}, ftp, transport::Phase};
use std::{thread, time::{Duration, Instant}};

fn target(port: u16, security: &str) -> FtpTarget { FtpTarget { host: "localhost".into(), port, username: USER.into(), security: security.into(), via: Route::direct() } }
fn start(target: FtpTarget, password: &str) -> (BackendControl, thread::JoinHandle<()>) {
    let (control, backend) = ftp::create(target, ssh::password_auth(password.as_bytes().to_vec()).unwrap().into_password().unwrap(), || {}).unwrap();
    assert!(control.resolved(vec!["127.0.0.1".into()])); (control, thread::spawn(move || backend.run()))
}
fn everything(server: Server, security: &str) -> Vec<String> {
    let (control, worker) = start(target(server.start(), security), PASSWORD); let mut session = Session::new(Box::new(control)); let base = server.root.to_str().unwrap();
    assert_eq!(session.done(request(FileAction::List, "")).path, base); run(&mut session, base);
    // More uploads than a server hands out TLS tickets for.
    let file = server.root.join("one"); std::fs::write(&file, "1").unwrap();
    for index in 0..6 { session.done(FileRequest { target: format!("{base}/copy {index}"), ..request(FileAction::Upload, file.to_str().unwrap()) }); }
    session.stop(); worker.join().unwrap(); server.commands()
}
/// Runs a session that cannot connect. Returns the reason and the certificates that were judged.
fn failure(target: FtpTarget, password: &str, allow: bool) -> (String, Vec<Vec<u8>>) {
    let (control, worker) = start(target, password); let started = Instant::now(); let mut seen = Vec::new();
    loop {
        let drain = control.drain(); if let Some(host) = drain.host { assert_eq!(host.identity.algorithm, "x509"); seen.push(host.identity.key); assert!(control.host_answer(&host.request, allow)); }
        if drain.phase == Phase::Failed { worker.join().unwrap(); return (control.poll().error, seen); }
        assert!(started.elapsed() < Duration::from_secs(20) && drain.phase != Phase::Connected, "{:?}", drain.phase); thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn explicit_encryption_resumes_the_session_for_every_transfer() {
    let home = Folder::new("ftp-explicit"); let commands = everything(Server::new(&home.0, Tls::Explicit), "explicit"); assert_eq!(commands[0], "AUTH TLS"); assert!(commands.iter().all(|command| command != "PASV"));
}
#[test]
fn implicit_encryption_also_protects_the_data() { let home = Folder::new("ftp-implicit"); let commands = everything(Server::new(&home.0, Tls::Implicit), "implicit"); assert!(commands.iter().any(|command| command == "PROT P")); }
#[test]
fn a_server_with_only_the_newest_encryption_works() { let home = Folder::new("ftp-newest"); everything(Server { newest: true, ..Server::new(&home.0, Tls::Explicit) }, "explicit"); }
#[test]
fn an_old_server_that_allows_one_connection_works() {
    let home = Folder::new("ftp-old"); let commands = everything(Server { modern: false, limit: 1, ..Server::new(&home.0, Tls::None) }, "none");
    assert_eq!(commands.iter().filter(|command| *command == "EPSV").count(), 1, "asked once"); assert!(commands.iter().any(|command| command == "LIST"));
}
#[test]
fn nothing_private_is_sent_before_the_certificate_is_trusted() {
    let home = Folder::new("ftp-trust"); let server = Server::new(&home.0, Tls::Explicit); let (error, seen) = failure(target(server.start(), "explicit"), PASSWORD, false);
    assert_eq!(error, "The server certificate was not trusted."); assert_eq!(seen, [bytes(CERTIFICATES[0].0)]); assert!(server.commands().iter().all(|command| !command.starts_with("USER") && !command.starts_with("PASS")), "{:?}", server.commands());
    // Encryption that the server does not offer is never given up silently.
    let server = Server::new(&home.0, Tls::None); let (error, seen) = failure(target(server.start(), "explicit"), PASSWORD, true);
    assert!(error.contains("does not offer encryption"), "{error}"); assert!(seen.is_empty()); assert_eq!(server.commands(), ["AUTH TLS"]);
}
#[test]
fn the_second_connection_accepts_only_the_trusted_certificate() {
    // The transfer then uses the first connection.
    let home = Folder::new("ftp-swap"); let server = Server { certificates: vec![0, 1], ..Server::new(&home.0, Tls::Explicit) }; let (control, worker) = start(target(server.start(), "explicit"), PASSWORD); let mut session = Session::new(Box::new(control));
    let file = home.0.join("one"); std::fs::write(&file, "1").unwrap(); session.done(FileRequest { target: format!("{}/two", home.0.display()), ..request(FileAction::Upload, file.to_str().unwrap()) });
    session.stop(); worker.join().unwrap(); assert_eq!(server.commands().iter().filter(|command| command.starts_with("PASS")).count(), 1); assert_eq!(std::fs::read(home.0.join("two")).unwrap(), b"1");
}
#[test]
fn failures_say_what_to_check() {
    let home = Folder::new("ftp-failures"); let (error, _) = failure(target(Server::new(&home.0, Tls::Explicit).start(), "explicit"), "wrong", true); assert_eq!(error, "The server did not accept the user name and password: Login incorrect.");
    let (error, _) = failure(target(Server { limit: 0, ..Server::new(&home.0, Tls::None) }.start(), "none"), PASSWORD, true); assert_eq!(error, "The server does not accept connections now: Too many connections.");
    let (error, _) = failure(target(Server::new(&home.0, Tls::None).start(), "implicit"), PASSWORD, true); assert!(error.contains("Most servers use explicit encryption"), "{error}");
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); assert_eq!(failure(target(free, "none"), PASSWORD, true).0, "The server could not be reached.");
}
#[test]
fn unusable_targets_are_refused_before_connecting() {
    let create = |change: fn(&mut FtpTarget)| { let mut target = target(21, "explicit"); change(&mut target); ftp::create(target, ssh::password_auth(b"x".to_vec()).unwrap().into_password().unwrap(), || {}).err() };
    assert!(create(|_| {}).is_none());
    let changes: [fn(&mut FtpTarget); 5] = [|target| target.port = 0, |target| target.username.clear(), |target| target.username = "a\r\nDELE b".into(), |target| target.host = "user@host".into(), |target| target.security = "tls".into()];
    for change in changes { assert!(matches!(create(change), Some(Failure::Target))); }
}
