//! End-to-end SSH against the repository's ssh-fixture container (Dockerfile
//! `ssh-fixture`). Ignored unless CMR_SSH_FIXTURE=host:port is set; the password
//! comes from the file in CMR_SSH_PASSWORD_FILE and the key from CMR_SSH_KEY.
use cmremote_terminal::{Appearance, Auth, Screen, SshSession, State};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn fixture() -> Option<(String, u16)> {
    let target = std::env::var("CMR_SSH_FIXTURE").ok()?;
    let (host, port) = target.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

fn run(auth: Auth, label: &str) {
    let Some((host, port)) = fixture() else {
        eprintln!("CMR_SSH_FIXTURE not set; skipped");
        return;
    };
    let (wake_tx, wake) = mpsc::channel::<()>();
    let mut session = SshSession::start(&host, port, "sshfixture", auth, 24, 80, move || {
        let _ = wake_tx.send(());
    })
    .expect("start");
    let mut screen = Screen::new(24, 80, &Appearance::classic()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut sent = false;
    loop {
        assert!(Instant::now() < deadline, "timed out in {:?}: {:?}", session.state(), session.error());
        let _ = wake.recv_timeout(Duration::from_millis(200));
        for packet in session.poll() {
            screen.feed(&packet);
        }
        assert_ne!(session.state(), State::Failed, "{:?}", session.error());
        let text: Vec<String> = (0..24).map(|r| screen.row_text(r)).collect();
        if !sent && text.iter().any(|l| l.contains("owned-ssh>")) {
            let bytes = screen.encode_text("echo parity-$((6*7))", 0);
            session.input(&bytes).unwrap();
            session.input(&screen.encode_key(cmremote_terminal::Key::Enter, 0)).unwrap();
            sent = true;
        }
        if sent && text.iter().any(|l| l.trim() == "parity-42") {
            break;
        }
    }
    session.stop();
}

#[test]
fn password_login_runs_a_command() {
    let Ok(path) = std::env::var("CMR_SSH_PASSWORD_FILE") else { return };
    let password = std::fs::read_to_string(path).unwrap().trim_end().as_bytes().to_vec();
    run(Auth::Password(password), "password");
}

#[test]
fn key_login_runs_a_command() {
    let Ok(path) = std::env::var("CMR_SSH_KEY") else { return };
    run(Auth::PrivateKey { path, passphrase: Vec::new() }, "key");
}
