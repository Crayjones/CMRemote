//! Basic PSRP-over-SSH example (`pwsh -sshs`).
//!
//! Run with:
//!
//! ```bash
//! PSRP_SSH_HOST=linux-host PSRP_SSH_USER=admin PSRP_SSH_PASS=s3cret \
//!   cargo run --features ssh --example ssh_basic
//! ```
//!
//! Omit `PSRP_SSH_PASS` to authenticate through the running SSH agent
//! (`SshAuth::Agent`).

use std::env;

use psrp_rs::ssh::{SshAuth, SshConfig};
use psrp_rs::{ReceiveLimits, RunspacePoolBuilder};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(host) = env::var("PSRP_SSH_HOST") else {
        eprintln!("Set PSRP_SSH_HOST and PSRP_SSH_USER (and optionally PSRP_SSH_PASS).");
        return Ok(());
    };
    let user = env::var("PSRP_SSH_USER").unwrap_or_else(|_| "root".into());
    let port: u16 = env::var("PSRP_SSH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(22);

    let auth = match env::var("PSRP_SSH_PASS") {
        Ok(pw) if !pw.is_empty() => SshAuth::Password(pw.into()),
        _ => SshAuth::Agent,
    };

    let config = SshConfig::new(host, user, auth).with_port(port);
    let mut pool = RunspacePoolBuilder::new()
        .receive_limits(ReceiveLimits::default().with_max_message_size(32 << 20))
        .open_ssh(config)
        .await?;

    for value in pool.run_script("Get-Date").await? {
        println!("Remote date: {value}");
    }

    pool.close().await?;
    Ok(())
}
