//! Live integration tests against a real Windows host.
//!
//! Every test in this file is `#[ignore]`-d by default. They only run
//! when the caller explicitly passes `--ignored` **and** provides the
//! required env vars. See [Vagrantfile](../Vagrantfile) for how to
//! spin up a disposable VM.
//!
//! ```bash
//! vagrant.exe up --provider=hyperv
//! vagrant.exe ssh -c "ipconfig"     # grab the VM IP
//! PSRP_INTEGRATION_HOST=<ip> \
//! PSRP_INTEGRATION_USER=vagrant \
//! PSRP_INTEGRATION_PASS=vagrant \
//!   cargo test --test integration_real -- --ignored
//! ```
//!
//! Set `PSRP_INTEGRATION_TLS=1` to use HTTPS on port 5986, or the env var
//! `PSRP_INTEGRATION_PORT` to override the port. `PSRP_INTEGRATION_HOST`
//! is a bare host name or address (no scheme, port or `user@`). Set
//! `PSRP_INTEGRATION_HTTPS_CERT_SHA256` to pin the HTTPS listener certificate
//! instead of enabling `accept_invalid_certs`. The tests authenticate with
//! NTLM by default; `PSRP_INTEGRATION_AUTH` accepts `ntlm`, `negotiate`,
//! `basic`, `credssp` (requires TLS + pin + `--features credssp`), or
//! `kerberos` (`--features kerberos`, with optional `PSRP_INTEGRATION_DOMAIN`,
//! `PSRP_INTEGRATION_KRB_PRINCIPAL`, and `PSRP_INTEGRATION_KRB_PASSWORD_AUTH`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "test code"
)]

use std::env;

use psrp_rs::{
    AuthMethod, Command, EncryptionMode, Pipeline, PipelineState, PsValue, ReceiveLimits,
    RunspacePool, WinrmClient, WinrmConfig, WinrmCredentials, WinrmPsrpTransport,
};

struct LiveConfig {
    host: String,
    user: String,
    pass: String,
    domain: String,
    port: u16,
    tls: bool,
    https_cert_sha256: Option<String>,
    krb_principal: Option<String>,
    krb_password_auth: bool,
}

impl LiveConfig {
    fn from_env() -> Option<Self> {
        let host = env::var("PSRP_INTEGRATION_HOST").ok()?;
        let user = env::var("PSRP_INTEGRATION_USER").unwrap_or_else(|_| "vagrant".into());
        let pass = env::var("PSRP_INTEGRATION_PASS").unwrap_or_else(|_| "vagrant".into());
        let domain = env::var("PSRP_INTEGRATION_DOMAIN").unwrap_or_default();
        let tls = env::var("PSRP_INTEGRATION_TLS")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let default_port = if tls { 5986 } else { 5985 };
        let port = env::var("PSRP_INTEGRATION_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(default_port);
        let https_cert_sha256 = env::var("PSRP_INTEGRATION_HTTPS_CERT_SHA256")
            .ok()
            .filter(|v| !v.is_empty());
        let krb_principal = env::var("PSRP_INTEGRATION_KRB_PRINCIPAL")
            .ok()
            .filter(|v| !v.is_empty());
        let krb_password_auth = env::var("PSRP_INTEGRATION_KRB_PASSWORD_AUTH")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Some(Self {
            host,
            user,
            pass,
            domain,
            port,
            tls,
            https_cert_sha256,
            krb_principal,
            krb_password_auth,
        })
    }
}

fn build_client(cfg: &LiveConfig) -> WinrmClient {
    // NTLM by default, over HTTP and HTTPS: it seals the messages on plain
    // HTTP. `PSRP_INTEGRATION_AUTH` selects `ntlm`, `negotiate`, `basic`,
    // `credssp`, or `kerberos`.
    let auth_name = env::var("PSRP_INTEGRATION_AUTH")
        .unwrap_or_else(|_| "ntlm".into())
        .to_ascii_lowercase();
    let pinned = cfg.https_cert_sha256.is_some();
    assert!(
        !pinned || cfg.tls,
        "PSRP_INTEGRATION_HTTPS_CERT_SHA256 requires PSRP_INTEGRATION_TLS=1"
    );
    let (auth_method, encryption) = match auth_name.as_str() {
        "ntlm" => (AuthMethod::Ntlm, EncryptionMode::Auto),
        "negotiate" => (AuthMethod::Negotiate, EncryptionMode::Auto),
        "basic" => {
            assert!(
                !cfg.tls || pinned,
                "PSRP_INTEGRATION_AUTH=basic with PSRP_INTEGRATION_TLS requires \
                 PSRP_INTEGRATION_HTTPS_CERT_SHA256: winrm-rs refuses Basic with \
                 accept_invalid_certs"
            );
            let enc = if cfg.tls {
                EncryptionMode::Auto
            } else {
                EncryptionMode::Never
            };
            (AuthMethod::Basic, enc)
        }
        "credssp" => {
            assert!(
                cfg.tls && pinned,
                "PSRP_INTEGRATION_AUTH=credssp requires PSRP_INTEGRATION_TLS=1 and \
                 PSRP_INTEGRATION_HTTPS_CERT_SHA256"
            );
            (AuthMethod::CredSsp, EncryptionMode::Auto)
        }
        "kerberos" => (AuthMethod::Kerberos, EncryptionMode::Auto),
        other => panic!(
            "PSRP_INTEGRATION_AUTH={other:?}: expected `ntlm`, `negotiate`, `basic`, `credssp`, or `kerberos`"
        ),
    };
    let mut builder = WinrmClient::builder(WinrmConfig {
        auth_method,
        encryption,
        port: Some(cfg.port),
        use_tls: cfg.tls,
        accept_invalid_certs: cfg.tls && !pinned, // eval box, self-signed unless pinned
        operation_timeout_secs: 20,
        ..WinrmConfig::http()
    })
    .credentials(WinrmCredentials::new(
        cfg.user.clone(),
        cfg.pass.clone(),
        cfg.domain.clone(),
    ));
    if let Some(pin) = &cfg.https_cert_sha256 {
        builder = builder.pin_server_certificate_sha256(pin);
    }
    if let Some(principal) = &cfg.krb_principal {
        builder = builder.kerberos_principal(principal);
    }
    if cfg.krb_password_auth {
        builder = builder.kerberos_password_auth(true);
    }
    builder.build().expect("build WinrmClient")
}

async fn open_pool<'c>(
    client: &'c WinrmClient,
    host: &str,
) -> RunspacePool<WinrmPsrpTransport<'c>> {
    let (rpid, creation) = RunspacePool::<WinrmPsrpTransport<'_>>::build_creation_fragments(1, 1)
        .expect("build creation fragments");
    let transport = WinrmPsrpTransport::open(client, host, &creation)
        .await
        .expect("open transport");
    RunspacePool::open_from_transport(transport, rpid, 1, 1)
        .await
        .expect("open runspace pool")
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_smoke_one_plus_one() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool.run_script("1 + 1").await.expect("run_script");
    assert_eq!(out.len(), 1, "expected a single result, got {out:?}");
    assert_eq!(out[0].as_i32(), Some(2), "got {out:?}");

    // Close may fail if the server already tore down the shell after
    // CommandState/Done. This is expected and harmless.
    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_get_date_returns_object() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool.run_script("Get-Date").await.expect("run_script");
    assert!(!out.is_empty(), "Get-Date returned nothing");
    // DateTime is emitted either as <DT> (future) or an Obj containing one.
    // Until we implement <DT>, just assert we got *something* back.
    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_get_process_select_name_id() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool
        .run_script("Get-Process | Select-Object -First 3 Name, Id")
        .await
        .expect("run_script");
    assert_eq!(out.len(), 3, "expected exactly 3 rows, got {}", out.len());
    for row in &out {
        let props = row.properties().expect("row is an Obj with MS");
        assert!(props.get("Name").is_some(), "Name missing");
        assert!(props.get("Id").is_some(), "Id missing");
    }
    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_pipeline_builder_with_parameter() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    // `Write-Output 42` via builder instead of raw script.
    let pipeline = Pipeline::empty()
        .add_command(Command::new("Write-Output").with_parameter("InputObject", PsValue::I32(42)));

    let result = pipeline
        .run_all_streams(&mut pool)
        .await
        .expect("run_all_streams");
    assert_eq!(result.state, PipelineState::Completed);
    assert_eq!(result.output, vec![PsValue::I32(42)]);
    assert!(result.errors.is_empty(), "{:?}", result.errors);

    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_error_stream_is_captured() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    // `Write-Error` sends on the error stream without terminating the pipeline.
    let result = Pipeline::new("Write-Error 'boom' -ErrorAction Continue; 'after'")
        .run_all_streams(&mut pool)
        .await
        .expect("run_all_streams");
    assert_eq!(result.state, PipelineState::Completed);
    assert!(
        !result.errors.is_empty(),
        "expected an ErrorRecord, got {result:?}"
    );
    assert_eq!(result.output, vec![PsValue::String("after".into())]);

    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_warning_stream_is_captured() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let result = Pipeline::new("Write-Warning 'careful'; 'done'")
        .run_all_streams(&mut pool)
        .await
        .expect("run_all_streams");
    assert_eq!(result.state, PipelineState::Completed);
    assert!(
        !result.warnings.is_empty(),
        "expected a warning record, got {result:?}"
    );

    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_disconnect_reconnect_pool() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);

    // Open + run something + disconnect.
    let mut pool = open_pool(&client, &cfg.host).await;
    let pre = pool.run_script("'before'").await.unwrap();
    assert_eq!(pre, vec![PsValue::String("before".into())]);
    let disconnect_result = pool.disconnect().await;
    // The PowerShell provider (pwrshplugin.dll) on some Windows versions
    // does not support disconnect/reconnect for PSRP shells. When the
    // server rejects it, we skip the rest of the test rather than fail.
    let disconnected = match disconnect_result {
        Ok(d) => d,
        Err(e) => {
            eprintln!("disconnect not supported on this server: {e}");
            return;
        }
    };

    // Rebuild the transport with the same shell id and reconnect.
    let transport =
        psrp_rs::WinrmPsrpTransport::reconnect(&client, &cfg.host, disconnected.shell_id())
            .await
            .expect("rebuild transport");
    let mut pool = disconnected.reconnect(transport).await.expect("reconnect");
    let post = pool.run_script("'after'").await.unwrap();
    assert_eq!(post, vec![PsValue::String("after".into())]);
    let _ = pool.close().await;
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_pool_survives_multiple_pipelines() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    for i in 1..=3i32 {
        let out = pool
            .run_script(&format!("{i} * 10"))
            .await
            .expect("run_script");
        assert_eq!(out, vec![PsValue::I32(i * 10)]);
    }

    let _ = pool.close().await;
}

/// `SecureString`s in both directions, against PowerShell's own layout
/// (#21): AES-256-CBC with the session key, a zero IV, no IV prefix.
///
/// The codec does not encrypt `<SS>` by itself: the test encrypts and
/// decrypts with the pool's helpers.
async fn secure_string_round_trip<T: psrp_rs::PsrpTransport>(pool: &mut RunspacePool<T>) {
    pool.request_session_key().await.expect("session key");

    // One block, several blocks with a character outside the BMP, and the
    // empty string (one block of padding; `ConvertTo-SecureString` refuses
    // an empty string, hence the constructor). `New-Object`, not `::new`:
    // the scripts must run on PowerShell 4 (Windows Server 2012 R2) too.
    for (secret, make) in [
        ("p@ss", "ConvertTo-SecureString 'p@ss' -AsPlainText -Force"),
        (
            "héllo 🌍 world, long secret",
            "ConvertTo-SecureString 'héllo 🌍 world, long secret' -AsPlainText -Force",
        ),
        ("", "New-Object securestring"),
    ] {
        // Server -> client: PowerShell encrypts the SecureString it outputs.
        let out = pool.run_script(make).await.expect("run_script");
        let [PsValue::SecureString(body)] = out.as_slice() else {
            panic!("expected one SecureString, got {out:?}");
        };
        assert_eq!(
            pool.decrypt_secure_string(body).expect("decrypt"),
            secret,
            "server-encrypted {secret:?}"
        );

        // Client -> server: PowerShell decrypts the `<SS>` we send.
        let sealed = pool.encrypt_secure_string(secret).expect("encrypt");
        let result = Pipeline::empty()
            .add_command(
                Command::script(
                    "param($s) (New-Object System.Net.NetworkCredential('', $s)).Password",
                )
                .with_parameter("s", PsValue::SecureString(sealed)),
            )
            .run_all_streams(pool)
            .await
            .expect("run_all_streams");
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            result.output,
            vec![PsValue::String(secret.into())],
            "client-encrypted {secret:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_secure_string_round_trip() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    secure_string_round_trip(&mut pool).await;

    let _ = pool.close().await;
}

/// An object that appears twice in one graph is serialized once and then
/// referenced by a self-closed `<Ref />`: it used to vanish from a list (the
/// items after it moved up) and read as `Null` in a dictionary.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_shared_object_in_list_and_dict() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let value = |out: &[PsValue]| match out {
        [PsValue::Object(o)] => o.get("_value").cloned().expect("a collection"),
        other => panic!("expected one collection, got {other:?}"),
    };

    let out = pool
        .run_script("$o = [pscustomobject]@{a = 1}; ,@($o, $o, 5)")
        .await
        .expect("list");
    let PsValue::List(items) = value(&out) else {
        panic!("not a list: {out:?}");
    };
    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!(items[0], items[1]);
    assert_ne!(items[0], PsValue::Null);
    assert_eq!(items[2], PsValue::I32(5));

    let out = pool
        .run_script("$o = [pscustomobject]@{a = 1}; ,@{x = $o; y = $o}")
        .await
        .expect("dict");
    let PsValue::Dict(entries) = value(&out) else {
        panic!("not a dict: {out:?}");
    };
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].1, entries[1].1);
    assert_ne!(entries[0].1, PsValue::Null, "{entries:?}");

    let _ = pool.close().await;
}

/// `"😀".ToCharArray()` is two `<C>` of surrogates: they used to fail the whole
/// pipeline; now each is U+FFFD. A `[char]` sent from a non-BMP `char` goes out
/// as U+FFFD too (PowerShell rejects `<C>128512</C>`).
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_char_surrogates_and_non_bmp() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool
        .run_script("(-join [char[]](0xD83D,0xDE00)).ToCharArray()")
        .await
        .expect("a surrogate half must not fail the pipeline");
    assert_eq!(
        out,
        vec![PsValue::Char('\u{FFFD}'), PsValue::Char('\u{FFFD}')]
    );

    let pipeline = Pipeline::empty().add_command(
        Command::script("param($c) [int]$c").with_argument(PsValue::Char('\u{1F600}')),
    );
    let result = pipeline.run_all_streams(&mut pool).await.expect("run");
    assert_eq!(result.output, vec![PsValue::I32(0xFFFD)]);

    let _ = pool.close().await;
}

/// A terminating error (`throw`, a failed `-ErrorAction Stop`) is reported
/// in the `PipelineState` message only: `PipelineFailed` used to say
/// "unknown error", and the message of an error-stream `ErrorRecord` was a
/// dump of the whole record.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_failed_pipeline_reports_its_reason() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    for (script, expected) in [
        ("throw 'boom'", "boom"),
        ("1/0", "divide by zero"),
        ("Write-Error 'first'; throw 'second'", "second"),
    ] {
        let err = pool
            .run_script(script)
            .await
            .expect_err("the pipeline must fail");
        let psrp_rs::PsrpError::PipelineFailed(message) = &err else {
            panic!("{script}: {err:?}");
        };
        assert!(message.contains(expected), "{script}: {message:?}");
        assert!(!message.contains("PsObject"), "{script}: {message:?}");
        assert!(message.len() < 1200, "{script}: {} bytes", message.len());
    }

    let _ = pool.close().await;
}

/// A .NET enum is an `<Obj>` whose number is a nameless child: it used to be
/// dropped, so every enum came back as an empty object.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_enum_value_is_decoded() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool
        .run_script("[DayOfWeek]::Friday, [System.IO.FileAttributes]'ReadOnly, Hidden'")
        .await
        .expect("run_script");
    let values: Vec<_> = out
        .iter()
        .map(|v| match v {
            PsValue::Object(o) => (o.type_names.first().cloned(), o.get("_value").cloned()),
            other => panic!("not an object: {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![
            (Some("System.DayOfWeek".to_string()), Some(PsValue::I32(5))),
            (
                Some("System.IO.FileAttributes".to_string()),
                Some(PsValue::I32(3))
            ),
        ]
    );

    let _ = pool.close().await;
}

/// Cancelling a running pipeline over WinRM: the stop signal must reach the
/// PowerShell `ResourceURI` with the PSRP code (winrm-rs 1.4.1), the Receive in
/// flight must survive the dropped `select!` branch, and the pool must be
/// usable afterwards. Before, the signal faulted with "shell not found".
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_cancel_then_reuse() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    for round in 1..=2 {
        let token = tokio_util::sync::CancellationToken::new();
        let canceller = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let res = Pipeline::new("Start-Sleep -Seconds 60")
            .run_with_cancel(&mut pool, token)
            .await;
        let elapsed = started.elapsed();
        assert!(
            matches!(res, Err(psrp_rs::PsrpError::Cancelled)),
            "round {round}: expected Cancelled, got {res:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "round {round}: cancel took {elapsed:?}"
        );

        let out = pool.run_script("7").await.expect("pool reusable");
        assert_eq!(out, vec![PsValue::I32(7)]);
    }

    let _ = pool.close().await;
}

/// Output in bulk, as a real server frames it: one string of several
/// megabytes (hundreds of fragments, over many Receive responses) and twenty
/// thousand small objects (many messages per response). Both must come back
/// whole, and the pool must take another pipeline afterwards.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_large_output() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let out = pool
        .run_script("'x' * 3000000")
        .await
        .expect("one large string");
    let [PsValue::String(text)] = out.as_slice() else {
        panic!("expected one string, got {} values", out.len());
    };
    assert_eq!(text.len(), 3_000_000);
    assert!(text.bytes().all(|b| b == b'x'));

    let out = pool
        .run_script("1..20000")
        .await
        .expect("many small objects");
    assert_eq!(out.len(), 20_000);
    let sum: i64 = out
        .iter()
        .map(|v| i64::from(v.as_i32().expect("an Int32")))
        .sum();
    assert_eq!(sum, 200_010_000);

    let out = pool.run_script("7").await.expect("pool reusable");
    assert_eq!(out, vec![PsValue::I32(7)]);

    let _ = pool.close().await;
}

/// `ReceiveLimits::max_pipeline_size` against a command whose output never
/// ends: the read is given up with an error, the command is stopped on the
/// server and the pool takes the next pipeline. The pool has a single
/// runspace: a command left running would keep it, and the pipeline after it
/// would wait for it.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_pipeline_over_the_limit_is_stopped() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    pool.set_receive_limits(ReceiveLimits::default().with_max_pipeline_size(256 * 1024));
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        pool.run_script("while ($true) { 'x' * 1000 }"),
    )
    .await
    .expect("the limit must end the read")
    .expect_err("the output never ends");
    assert!(
        matches!(&err, psrp_rs::PsrpError::Clixml(m) if m.contains("262144-byte limit")),
        "{err:?}"
    );

    pool.set_receive_limits(ReceiveLimits::default());
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), pool.run_script("7"))
        .await
        .expect("the runspace must be free again")
        .expect("pool reusable");
    assert_eq!(out, vec![PsValue::I32(7)]);

    let _ = pool.close().await;
}

/// `ReceiveLimits::max_message_size` against one object larger than it: the
/// message is refused while it is reassembled, the command is stopped, and
/// the same pool reads the same object once the limit allows it (what the
/// reassembler held of the refused message must not leak into the next
/// pipeline's stream).
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_message_over_the_limit_is_refused() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    pool.set_receive_limits(ReceiveLimits::default().with_max_message_size(64 * 1024));
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        pool.run_script("'x' * 500000"),
    )
    .await
    .expect("the limit must end the read")
    .expect_err("a 500 kB object does not fit in 64 KiB");
    assert!(
        matches!(&err, psrp_rs::PsrpError::Fragment(m) if m.contains("message limit")),
        "{err:?}"
    );

    pool.set_receive_limits(ReceiveLimits::default());
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        pool.run_script("'x' * 500000"),
    )
    .await
    .expect("the runspace must be free again")
    .expect("the same object under the default limit");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].as_str().map(str::len), Some(500_000));

    let _ = pool.close().await;
}

/// `GetCommandMetadata` over WinRM: only the answers to this request are
/// read (pipeline and pool ids), and the pool runs pipelines and another
/// request afterwards.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_command_metadata() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let mut pool = open_pool(&client, &cfg.host).await;

    let meta = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        pool.get_command_metadata(&["Get-Date"], psrp_rs::CommandType::CMDLET),
    )
    .await
    .expect("the request must be answered")
    .expect("get_command_metadata");
    assert!(
        meta.iter().any(|m| m.name == "Get-Date"),
        "Get-Date not in the metadata list: {meta:?}"
    );

    let out = pool.run_script("7").await.expect("pool reusable");
    assert_eq!(out, vec![PsValue::I32(7)]);

    let meta = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        pool.get_command_metadata(&["Get-Item", "Get-ChildItem"], psrp_rs::CommandType::CMDLET),
    )
    .await
    .expect("the second request must be answered")
    .expect("get_command_metadata after a pipeline");
    for name in ["Get-Item", "Get-ChildItem"] {
        assert!(meta.iter().any(|m| m.name == name), "{name}: {meta:?}");
    }

    let out = pool.run_script("8").await.expect("pool reusable");
    assert_eq!(out, vec![PsValue::I32(8)]);

    let _ = pool.close().await;
}

// ---- SSH transport tests ----

/// Build the SSH config from `PSRP_INTEGRATION_SSH_{HOST,PORT,USER,PASS}`.
/// `None` when no host is configured, so the tests are no-ops by default.
#[cfg(feature = "ssh")]
async fn ssh_config() -> Option<psrp_rs::SshConfig> {
    let host = std::env::var("PSRP_INTEGRATION_SSH_HOST").ok()?;
    let user = std::env::var("PSRP_INTEGRATION_SSH_USER").unwrap_or_else(|_| "vagrant".into());
    let pass = std::env::var("PSRP_INTEGRATION_SSH_PASS").unwrap_or_else(|_| "vagrant".into());
    let port: u16 = std::env::var("PSRP_INTEGRATION_SSH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(22);
    Some(
        psrp_rs::SshConfig::new(host, user, psrp_rs::SshAuth::Password(pass.into()))
            .with_port(port),
    )
}

/// Connect over SSH and open a runspace pool, or `None` when unconfigured.
#[cfg(feature = "ssh")]
async fn ssh_pool() -> Option<RunspacePool<psrp_rs::SshPsrpTransport>> {
    let config = ssh_config().await?;
    let transport = psrp_rs::SshPsrpTransport::connect(config)
        .await
        .expect("SSH connect");
    Some(
        RunspacePool::open_with_transport(transport)
            .await
            .expect("open pool over SSH"),
    )
}

/// `pwsh` acknowledges the pool's first message only once the pool is built
/// (about a second): a 1 ms bound fails there, with a message that names the
/// setting, and the default (60 s) is what every other test uses.
#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_short_ack_timeout_is_reported() {
    let Some(config) = ssh_config().await else {
        return;
    };
    let transport = psrp_rs::SshPsrpTransport::connect(
        config.with_ack_timeout(std::time::Duration::from_millis(1)),
    )
    .await
    .expect("SSH connect");
    let err = RunspacePool::open_with_transport(transport)
        .await
        .map(|_| ())
        .expect_err("opening the pool cannot be acknowledged within 1 ms");
    let message = err.to_string();
    assert!(message.contains("did not acknowledge"), "{message}");
    assert!(message.contains("with_ack_timeout"), "{message}");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_one_plus_one() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let out = pool.run_script("1 + 1").await.expect("run_script");
    assert_eq!(out, vec![PsValue::I32(2)]);
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_multiple_scripts() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    for i in 1..=3i32 {
        let out = pool
            .run_script(&format!("{i} * 10"))
            .await
            .expect("run_script");
        assert_eq!(out, vec![PsValue::I32(i * 10)]);
    }
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_large_output() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let out = pool.run_script("'x' * 200000").await.expect("run_script");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].as_str().map(str::len), Some(200_000));
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_large_script() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let script = format!("$a = '{}'; $a.Length", "y".repeat(100_000));
    let out = pool.run_script(&script).await.expect("run_script");
    assert_eq!(out, vec![PsValue::I32(100_000)]);
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_pipeline_input() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let mut handle = Pipeline::new("$input | ForEach-Object { $_ * 2 }")
        .with_input(true)
        .start(&mut pool)
        .await
        .expect("start");
    for i in 1..=3i32 {
        handle
            .write_input(PsValue::I32(i))
            .await
            .expect("write_input");
    }
    handle.end_input().await.expect("end_input");
    let result = handle.collect().await.expect("collect");
    assert_eq!(
        result.output,
        vec![PsValue::I32(2), PsValue::I32(4), PsValue::I32(6)]
    );
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_cancel_then_reuse() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let token = tokio_util::sync::CancellationToken::new();
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        canceller.cancel();
    });
    let started = std::time::Instant::now();
    let res = Pipeline::new("Start-Sleep -Seconds 60")
        .run_with_cancel(&mut pool, token)
        .await;
    let elapsed = started.elapsed();
    eprintln!("cancel took {elapsed:?}");
    assert!(
        matches!(res, Err(psrp_rs::PsrpError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "cancel took {elapsed:?}"
    );

    let out = pool.run_script("7").await.expect("pool reusable");
    assert_eq!(out, vec![PsValue::I32(7)]);
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_command_metadata() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let meta = pool
        .get_command_metadata(&["Get-Date"], psrp_rs::CommandType::CMDLET)
        .await
        .expect("get_command_metadata");
    // `any` below also proves the list is non-empty.
    assert!(
        meta.iter().any(|m| m.name == "Get-Date"),
        "Get-Date not in non-empty metadata list: {meta:?}"
    );
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_session_key() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    pool.request_session_key().await.expect("session key");
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_secure_string_round_trip() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    secure_string_round_trip(&mut pool).await;
    pool.close().await.expect("close");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_refused_subsystem() {
    let Some(config) = ssh_config().await else {
        return;
    };
    let err =
        psrp_rs::SshPsrpTransport::connect(config.with_subsystem("psrp-rs-no-such-subsystem"))
            .await
            .expect_err("connect must fail for an unknown subsystem");
    assert!(err.to_string().contains("refused"), "{err}");
}

#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_server_exit_is_an_error() {
    let Some(mut pool) = ssh_pool().await else {
        return;
    };
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        pool.run_script("[Environment]::Exit(7)"),
    )
    .await
    .expect("run_script must not hang when the server exits");
    assert!(res.is_err(), "expected an error, got {res:?}");
}

/// Real `PsHost` callbacks against a live PowerShell server (#52):
/// `Write-Host` reaches `PsHost::write_line` / `write`, `Read-Host` (without a
/// prompt) reaches `PsHost::read_line`, and `Read-Host 'prompt'` reaches
/// `PsHost::prompt`, returning both answers to the remote script.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_host_write_host_and_read_host() {
    use std::sync::{Arc, Mutex};

    struct LiveTestHost {
        written: Mutex<Vec<String>>,
        read_line_reply: String,
        prompt_reply: String,
    }

    #[async_trait::async_trait]
    impl psrp_rs::PsHost for LiveTestHost {
        async fn write_line(&self, text: &str) {
            self.written.lock().unwrap().push(text.to_string());
        }

        async fn write(&self, text: &str) {
            self.written.lock().unwrap().push(text.to_string());
        }

        async fn read_line(&self) -> psrp_rs::Result<String> {
            Ok(self.read_line_reply.clone())
        }

        async fn prompt(
            &self,
            _caption: &str,
            _message: &str,
            fields: &[String],
        ) -> psrp_rs::Result<Vec<PsValue>> {
            Ok(fields
                .iter()
                .map(|_| PsValue::String(self.prompt_reply.clone()))
                .collect())
        }
    }

    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let host = Arc::new(LiveTestHost {
        written: Mutex::new(Vec::new()),
        read_line_reply: "from-readline".to_string(),
        prompt_reply: "from-prompt".to_string(),
    });
    let host_info = psrp_rs::PsHost::host_info(host.as_ref());
    let (rpid, creation) =
        RunspacePool::<WinrmPsrpTransport<'_>>::build_creation_fragments_with_host_info(
            1, 1, &host_info,
        )
        .expect("build creation fragments");
    let transport = WinrmPsrpTransport::open(&client, &cfg.host, &creation)
        .await
        .expect("open transport");
    let mut pool = RunspacePool::open_from_transport_with_host(transport, rpid, 1, 1, host.clone())
        .await
        .expect("open runspace pool");

    let out = pool
        .run_script(
            "Write-Host 'hello-from-server'; $a = Read-Host; $b = Read-Host 'prompt'; \"got:$a|$b\"",
        )
        .await
        .expect("run_script with host callbacks");
    assert_eq!(
        out,
        vec![PsValue::String("got:from-readline|from-prompt".into())]
    );
    let joined = host.written.lock().unwrap().join("");
    assert!(
        joined.contains("hello-from-server"),
        "expected Write-Host text in host buffer, got {joined:?}"
    );

    let _ = pool.close().await;
}

/// A partial host (`BufferedHost`) rejects `Read-Host` with a PowerShell-valid
/// `ErrorRecord` response (`me`), so the server surfaces the error cleanly and
/// keeps the runspace pool alive for subsequent pipelines.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_host_buffered_rejects_read_host_cleanly() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let host = psrp_rs::BufferedHost::new();
    let mut pool = psrp_rs::RunspacePoolBuilder::new()
        .host(Box::new(host.clone()))
        .open_winrm(&client, &cfg.host)
        .await
        .expect("open runspace pool with BufferedHost");

    let res = Pipeline::new("Write-Host 'before-read'; Read-Host 'prompt'")
        .run_all_streams(&mut pool)
        .await;
    // Either the pipeline fails or reports an error on the error stream,
    // without breaking the runspace pool.
    let errored = res.is_err() || res.as_ref().is_ok_and(|r| !r.errors.is_empty());
    assert!(errored, "expected Read-Host rejection, got {res:?}");
    assert!(
        host.lines().iter().any(|l| l.contains("before-read")),
        "expected Write-Host line before Read-Host, got {:?}",
        host.lines()
    );

    // Pool must remain healthy and usable afterwards.
    let out = pool
        .run_script("42")
        .await
        .expect("pool reusable after host error response");
    assert_eq!(out, vec![PsValue::I32(42)]);

    let _ = pool.close().await;
}

/// Concurrent pipelines over WinRM via `ConcurrentRunspacePool::scope`:
/// 4 `Start-Sleep -Seconds 2` pipelines finish in parallel (well under 8s),
/// and cancelling one slow pipeline leaves its sibling healthy.
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_HOST"]
async fn live_winrm_concurrent_pipelines() {
    let Some(cfg) = LiveConfig::from_env() else {
        return;
    };
    let client = build_client(&cfg);
    let pool = psrp_rs::RunspacePoolBuilder::new()
        .min_runspaces(1)
        .max_runspaces(4)
        .open_winrm(&client, &cfg.host)
        .await
        .expect("open 4-runspace WinRM pool");

    let started = std::time::Instant::now();
    let results = psrp_rs::ConcurrentRunspacePool::scope(pool, |concurrent| async move {
        let (r1, r2, r3, r4) = tokio::try_join!(
            concurrent.run_script("Start-Sleep -Seconds 2; 1"),
            concurrent.run_script("Start-Sleep -Seconds 2; 2"),
            concurrent.run_script("Start-Sleep -Seconds 2; 3"),
            concurrent.run_script("Start-Sleep -Seconds 2; 4"),
        )?;

        // Cancel one slow pipeline while a fast sibling runs alongside it.
        let token = tokio_util::sync::CancellationToken::new();
        let cancel_trigger = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            cancel_trigger.cancel();
        });
        let (slow, fast) = tokio::join!(
            concurrent.run_script_with_cancel("Start-Sleep -Seconds 60", token),
            concurrent.run_script("99"),
        );
        assert!(
            matches!(slow, Err(psrp_rs::PsrpError::Cancelled)),
            "expected Cancelled, got {slow:?}"
        );
        assert_eq!(fast?, vec![PsValue::I32(99)]);

        Ok::<_, psrp_rs::PsrpError>((r1, r2, r3, r4))
    })
    .await
    .expect("scope")
    .expect("concurrent scripts");

    assert_eq!(results.0, vec![PsValue::I32(1)]);
    assert_eq!(results.1, vec![PsValue::I32(2)]);
    assert_eq!(results.2, vec![PsValue::I32(3)]);
    assert_eq!(results.3, vec![PsValue::I32(4)]);
    eprintln!(
        "live_winrm_concurrent_pipelines took {:?}",
        started.elapsed()
    );
}

/// Concurrent pipelines over SSH (`pwsh -s powershell`) via
/// `ConcurrentRunspacePool::new`: 3 pipelines run in parallel on spawned tasks.
#[cfg(feature = "ssh")]
#[tokio::test]
#[ignore = "requires PSRP_INTEGRATION_SSH_HOST"]
async fn live_ssh_concurrent_pipelines() {
    let Some(config) = ssh_config().await else {
        return;
    };
    let transport = psrp_rs::SshPsrpTransport::connect(config)
        .await
        .expect("SSH connect");
    let pool = psrp_rs::RunspacePoolBuilder::new()
        .min_runspaces(1)
        .max_runspaces(3)
        .open(transport)
        .await
        .expect("open 3-runspace SSH pool");

    let concurrent = psrp_rs::ConcurrentRunspacePool::new(pool).expect("concurrent pool");
    let mut tasks = Vec::new();
    for i in 1..=3i32 {
        let p = concurrent.clone();
        tasks.push(tokio::spawn(async move {
            p.run_script(&format!("Start-Sleep -Seconds 2; {i}")).await
        }));
    }
    let mut got = Vec::new();
    for task in tasks {
        let vals = task.await.expect("join").expect("run_script");
        got.push(vals[0].as_i32().expect("i32"));
    }
    got.sort_unstable();
    assert_eq!(got, vec![1, 2, 3]);
    concurrent.close().await.expect("close");
}
