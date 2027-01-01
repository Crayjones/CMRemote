//! On request only: a real Telnet server on this computer that opens a shell without a login.
//!   docker run --rm -p 127.0.0.1:2323:23 busybox telnetd -F -l /bin/sh
//!   CMREMOTE_TELNET_PORT=2323 python3 scripts/env.py cargo test --test telnet_live -- --ignored
use remotemanager_core::ssh::{ffi::TelnetTarget, telnet, transport::Phase};
use std::{thread, time::{Duration, Instant}};

#[test]
#[ignore = "needs a Telnet server"]
fn interactive_session() {
    let port = std::env::var("CMREMOTE_TELNET_PORT").expect("CMREMOTE_TELNET_PORT").parse().unwrap();
    let (control, backend) = telnet::create(TelnetTarget { host: "localhost".into(), port, raw: false, local_echo: true, rows: 24, columns: 80, via: remotemanager_core::ssh::ffi::Route::direct() }, || {}).unwrap();
    assert!(control.resolved(vec!["127.0.0.1".into()])); let worker = thread::spawn(move || backend.run());
    let mut screen = String::new();
    let mut until = |text: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !screen.contains(text) { assert!(Instant::now() < deadline, "no {text:?} in {screen:?}"); screen += &String::from_utf8_lossy(&control.drain().stream.packets.concat()); thread::sleep(Duration::from_millis(5)); }
        std::mem::take(&mut screen)
    };
    until("# "); control.resize(41, 133).unwrap();
    // The echoed command does not contain the answer, and the server echoes it exactly once.
    control.input(b"stty size; echo $((6*7))\r").unwrap(); let shown = until("42"); assert!(shown.contains("41 133"), "{shown:?}"); assert_eq!(shown.matches("stty size").count(), 1, "{shown:?}");
    control.input(b"sleep 60\r").unwrap(); until("sleep 60"); thread::sleep(Duration::from_millis(300)); control.input(b"\x03").unwrap(); until("# ");
    control.input(b"exit\r").unwrap(); let deadline = Instant::now() + Duration::from_secs(10);
    while !control.drain().stream.ended { assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(5)); }
    worker.join().unwrap(); assert_eq!(control.drain().phase, Phase::Disconnected);
}
