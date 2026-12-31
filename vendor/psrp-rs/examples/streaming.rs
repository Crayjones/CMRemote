//! Real-time pipeline streaming example using [`PipelineHandle::next_event_with_cancel`].
//!
//! Run with:
//!
//! ```bash
//! PSRP_HOST=win-host.lab PSRP_USER=administrator PSRP_PASS=Passw0rd! \
//!   cargo run --example streaming
//! ```

use std::env;
use std::time::Duration;

use psrp_rs::{
    AuthMethod, BufferedHost, Pipeline, PipelineEvent, PsrpError, ReceiveLimits,
    RunspacePoolBuilder, WinrmClient, WinrmConfig, WinrmCredentials,
};
use tokio_util::sync::CancellationToken;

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
    let ps_host = BufferedHost::new();

    let mut pool = RunspacePoolBuilder::new()
        .host(Box::new(ps_host.clone()))
        .receive_limits(ReceiveLimits::default().with_max_pipeline_size(64 << 20))
        .open_winrm(&client, &host)
        .await?;

    let cancel = CancellationToken::new();
    let stopper = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        stopper.cancel();
    });

    let mut handle = Pipeline::new(
        "1..10 | ForEach-Object { Write-Output $_; Write-Verbose \"step $_\" -Verbose; Start-Sleep -Milliseconds 200 }",
    )
    .start(&mut pool)
    .await?;

    loop {
        match handle.next_event_with_cancel(&cancel).await {
            Ok(Some(event)) => match event {
                PipelineEvent::Output(v) => println!("[out]  {v}"),
                PipelineEvent::Verbose(v) => println!("[verb] {v}"),
                PipelineEvent::Warning(v) => eprintln!("[warn] {v}"),
                PipelineEvent::Error(v) => eprintln!("[err]  {v}"),
                PipelineEvent::Debug(v) => println!("[dbg]  {v}"),
                PipelineEvent::Information(v) => println!("[info] {v}"),
                PipelineEvent::Progress(v) => println!("[prog] {v}"),
                PipelineEvent::State(s) => println!("[state] {s:?}"),
            },
            Ok(None) => break,
            Err(PsrpError::Cancelled) => {
                eprintln!("[cancelled] pipeline stopped by timeout");
                break;
            }
            Err(e) => return Err(e.into()),
        }
    }

    for line in ps_host.lines() {
        println!("[host] {line}");
    }

    drop(handle);
    pool.close().await?;
    Ok(())
}
