//! On request only: a real FTP server whose account may write to its start folder.
//!   CMREMOTE_FTP=host:port CMREMOTE_FTP_USER=… CMREMOTE_FTP_PASSWORD=… [CMREMOTE_FTP_SECURITY=explicit|implicit|none]
//!   python3 scripts/env.py cargo test --test files_live -- --ignored --nocapture
mod files_scenario;
use files_scenario::{Session, request, run};
use remotemanager_core::ssh::{self, ffi::{FileAction, FtpTarget, Route}, ftp};
use std::{env, thread, time::Instant};

#[test]
#[ignore = "needs an FTP server"]
fn ftp_does_everything() {
    let endpoint = env::var("CMREMOTE_FTP").expect("CMREMOTE_FTP"); let (host, port) = endpoint.rsplit_once(':').unwrap(); let security = env::var("CMREMOTE_FTP_SECURITY").unwrap_or("explicit".into());
    let target = FtpTarget { host: host.into(), port: port.parse().unwrap(), username: env::var("CMREMOTE_FTP_USER").unwrap(), security, via: Route::direct() };
    let password = ssh::password_auth(env::var("CMREMOTE_FTP_PASSWORD").unwrap().into_bytes()).unwrap().into_password().unwrap();
    let (control, backend) = ftp::create(target, password, || {}).unwrap(); assert!(control.resolved(vec![host.into()])); let worker = thread::spawn(move || backend.run());
    let started = Instant::now(); let mut session = Session::new(Box::new(control)); let start = session.done(request(FileAction::List, "")).path; println!("connected in {:?}, start folder {start}", started.elapsed());
    run(&mut session, &start); session.stop(); worker.join().unwrap(); println!("finished in {:?}", started.elapsed());
}
