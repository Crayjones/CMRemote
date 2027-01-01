//! SFTP sessions against OpenSSH's own sftp-server, behind an SSH server in this process.
#![cfg(unix)]
mod files_scenario;
use files_scenario::{Folder, Session, request, run};
use remotemanager_core::ssh::{self, ffi::{BackendTarget, FileAction, FileRequest, Route}, transport};
use russh::{Channel, ChannelId, keys::ssh_key::{PrivateKey, private::Ed25519Keypair}, server};
use std::{os::fd::OwnedFd, path::{Path, PathBuf}, process::{Command, Stdio}, sync::Arc, thread};

const SERVERS: [&str; 3] = ["/usr/libexec/sftp-server", "/usr/lib/openssh/sftp-server", "/usr/libexec/openssh/sftp-server"];
struct Files { program: Option<&'static str>, home: PathBuf, channel: Option<Channel<server::Msg>> }
impl server::Handler for Files {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> { Ok(server::Auth::Accept) }
    async fn channel_open_session(&mut self, channel: Channel<server::Msg>, reply: server::ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> { self.channel = Some(channel); reply.accept().await; Ok(()) }
    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut server::Session) -> Result<(), Self::Error> {
        let Some(program) = self.program else { session.channel_failure(id)?; return Ok(()); }; assert_eq!(name, "sftp"); session.channel_success(id)?;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap(); ours.set_nonblocking(true).unwrap(); let theirs = OwnedFd::from(theirs);
        let mut child = Command::new(program).current_dir(&self.home).stdin(Stdio::from(theirs.try_clone().unwrap())).stdout(Stdio::from(theirs)).spawn().unwrap();
        let (mut channel, mut process) = (self.channel.take().unwrap().into_stream(), tokio::net::UnixStream::from_std(ours).unwrap());
        tokio::spawn(async move { let _ = tokio::io::copy_bidirectional(&mut channel, &mut process).await; drop(process); let _ = child.wait(); }); Ok(())
    }
}
fn serve(program: Option<&'static str>, home: &Path) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); let port = listener.local_addr().unwrap().port(); listener.set_nonblocking(true).unwrap(); let home = home.to_owned();
    thread::spawn(move || tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async move {
        let config = Arc::new(server::Config { keys: vec![PrivateKey::new(Ed25519Keypair::from_seed(&[72; 32]).into(), "").unwrap()], ..Default::default() });
        let (socket, _) = tokio::net::TcpListener::from_std(listener).unwrap().accept().await.unwrap();
        let _ = server::run_stream(config, socket, Files { program, home, channel: None }).await.unwrap().await;
    }));
    port
}
fn connect(port: u16) -> (Box<transport::BackendControl>, thread::JoinHandle<()>) {
    let target = BackendTarget { host: "localhost".into(), port, username: "someone".into(), auth: "password".into(), key_path: String::new(), rows: 24, columns: 80, command: String::new(), tunnel: false, files: true, via: Route::direct() };
    let (control, backend) = transport::create(target, ssh::password_auth(b"synthetic".to_vec()).unwrap(), || {}).unwrap();
    assert!(control.resolved(vec!["127.0.0.1".into()])); (Box::new(control), thread::spawn(move || backend.run()))
}

#[test]
fn sftp_does_everything_with_openssh() {
    let Some(program) = SERVERS.into_iter().find(|path| Path::new(path).exists()) else { println!("skipped: this system has no sftp-server"); return; };
    let home = Folder::new("sftp-home"); let (control, worker) = connect(serve(Some(program), &home.0)); let mut session = Session::new(control);
    let start = session.done(request(FileAction::List, "")); assert_eq!(start.path, home.0.to_str().unwrap()); let base = start.path; run(&mut session, &base);
    // Links: shown for what they lead to, downloaded only as files, and removed without what they lead to.
    let (tree, outside) = (home.0.join("tree"), home.0.join("outside")); for folder in [&tree, &outside] { std::fs::create_dir(folder).unwrap(); }
    std::fs::write(outside.join("precious"), "x").unwrap(); let link = |to: &Path, name: &str| std::os::unix::fs::symlink(to, tree.join(name)).unwrap();
    link(&outside, "folder"); link(&outside.join("precious"), "file"); link(&tree, "loop"); link(Path::new("gone"), "broken");
    let entries = session.list(&format!("{base}/tree")); assert!(entries["folder"].folder && entries["folder"].link && entries["file"].link && !entries["file"].folder && entries["file"].size == 1 && !entries["broken"].folder);
    let local = Folder::new("sftp-links"); let copy = local.0.join("copy"); std::fs::remove_file(tree.join("broken")).unwrap();
    let copied = session.done(FileRequest { folder: true, target: copy.to_str().unwrap().into(), ..request(FileAction::Download, &format!("{base}/tree")) });
    assert!(copied.text.starts_with("2 items were not downloaded"), "{}", copied.text); assert_eq!(std::fs::read_dir(&copy).unwrap().count(), 1);
    session.done(FileRequest { folder: true, ..request(FileAction::Delete, &format!("{base}/tree")) }); assert!(!tree.exists() && outside.join("precious").exists());
    session.stop(); worker.join().unwrap();
}

#[test]
fn a_server_without_sftp_is_explained() {
    let home = Folder::new("sftp-none"); let (control, worker) = connect(serve(None, &home.0)); let mut error = String::new();
    while error.is_empty() { let event = control.poll(); if event.host_pending { control.host_answer(&event.host_request, true); } error = event.error; thread::sleep(std::time::Duration::from_millis(5)); }
    assert_eq!(error, "The server does not offer SFTP to this account."); worker.join().unwrap();
}
