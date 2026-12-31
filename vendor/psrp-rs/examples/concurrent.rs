//! Concurrent multi-pipeline execution example using [`ConcurrentRunspacePool::scope`].
//!
//! Runs several PowerShell scripts in parallel on a single WinRM runspace pool
//! (`max_runspaces = 4`) using a stack-local [`WinrmClient`], with no `'static`
//! requirement.
//!
//! Run with:
//!
//! ```bash
//! PSRP_HOST=win-host.lab PSRP_USER=administrator PSRP_PASS=Passw0rd! \
//!   cargo run --example concurrent
//! ```

use std::env;
use std::time::Instant;

use psrp_rs::{
    AuthMethod, ConcurrentRunspacePool, RunspacePoolBuilder, WinrmClient, WinrmConfig,
    WinrmCredentials,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(host) = env::var("PSRP_HOST") else {
        eprintln!("Set PSRP_HOST, PSRP_USER and PSRP_PASS to run this example.");
        return Ok(());
    };
    let user = env::var("PSRP_USER").unwrap_or_else(|_| "administrator".into());
    let pass = env::var("PSRP_PASS").unwrap_or_default();
    let use_http = env::var("PSRP_HTTP").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let config = if use_http {
        WinrmConfig {
            auth_method: AuthMethod::Ntlm,
            ..WinrmConfig::http()
        }
    } else {
        WinrmConfig {
            auth_method: AuthMethod::Ntlm,
            ..WinrmConfig::https()
        }
    };

    let client = WinrmClient::new(config, WinrmCredentials::new(user, pass, ""))?;
    let pool = RunspacePoolBuilder::new()
        .min_runspaces(1)
        .max_runspaces(4)
        .open_winrm(&client, &host)
        .await?;

    let started = Instant::now();
    let (host_out, procs_out, svcs_out, date_out) =
        ConcurrentRunspacePool::scope(pool, |concurrent| async move {
            tokio::try_join!(
                concurrent.run_script("hostname"),
                concurrent.run_script("Get-Process | Select-Object -First 3 Name, Id"),
                concurrent.run_script("Get-Service | Select-Object -First 3 Name, Status"),
                concurrent.run_script("Get-Date"),
            )
        })
        .await??;

    println!("4 concurrent pipelines finished in {:?}", started.elapsed());
    println!("host:  {host_out:?}");
    println!("date:  {date_out:?}");
    println!("procs: {}", procs_out.len());
    println!("svcs:  {}", svcs_out.len());
    Ok(())
}
