//! Basic WinRM + PSRP example.
//!
//! Run with:
//!
//! ```bash
//! PSRP_HOST=win-host.lab PSRP_USER=administrator PSRP_PASS=Passw0rd! \
//!   cargo run --example winrm_basic
//! ```
//!
//! Set `PSRP_HTTP=1` to use plain HTTP on port 5985 (NTLM message sealing).

use std::env;

use psrp_rs::{
    AuthMethod, Command, Pipeline, PsValue, RunspacePool, WinrmClient, WinrmConfig,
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
    let mut pool = RunspacePool::open_winrm(&client, &host).await?;

    // Run an ad-hoc script.
    for value in pool
        .run_script("$PSVersionTable.PSVersion.ToString()")
        .await?
    {
        println!("PowerShell version: {value}");
    }

    // Build a typed pipeline with ergonomic `with_param` arguments.
    let pipeline = Pipeline::empty()
        .add_command(Command::new("Get-Process"))
        .add_command(
            Command::new("Select-Object")
                .with_param("First", 5i32)
                .with_param("Property", vec![PsValue::from("Name"), PsValue::from("Id")]),
        );

    let result = pipeline.run_all_streams(&mut pool).await?;
    for row in &result.output {
        println!("{row}");
    }

    pool.close().await?;
    Ok(())
}
