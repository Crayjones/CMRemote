# psrp-rs

Async [PowerShell Remoting Protocol (MS-PSRP)](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-psrp/) client for Rust.

[![Crates.io](https://img.shields.io/crates/v/psrp-rs.svg)](https://crates.io/crates/psrp-rs)
[![docs.rs](https://img.shields.io/docsrs/psrp-rs)](https://docs.rs/psrp-rs)
[![License](https://img.shields.io/crates/l/psrp-rs.svg)](LICENSE-MIT)
[![MSRV](https://img.shields.io/badge/MSRV-1.100-blue.svg)](https://blog.rust-lang.org/)

```rust
use psrp_rs::{RunspacePool, WinrmClient, WinrmConfig, WinrmCredentials};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // HTTPS on 5986, server certificate validated. A host with only the
    // stock `Enable-PSRemoting` listener needs `WinrmConfig::http()`
    // (plain HTTP, trusted networks only).
    let client = WinrmClient::new(
        WinrmConfig::https(),
        WinrmCredentials::new("administrator", "secret", ""),
    )?;

    let mut pool = RunspacePool::open_winrm(&client, "win-server").await?;

    let objects = pool.run_script("Get-Process | Select-Object -First 5 Name, Id").await?;
    for obj in objects {
        println!("{obj}");
    }

    pool.close().await?;
    Ok(())
}
```

## Features

- **Typed PowerShell objects & `<Ref>` graphs** -- Output stream returns `PsValue` / `PsObject` with properties, not raw strings; opt-in `ClixmlGraph` (`parse_clixml_graph` / `to_clixml_graph`) preserves shared `<Ref>` object identity and cycles in `O(V + E)` memory
- **All 7 PSRP streams & real-time streaming** -- Output, Error, Warning, Verbose, Debug, Information, Progress, each isolated, collected into `PipelineResult` or streamed incrementally via `PipelineHandle::next_event` / `PipelineEvent`
- **Pipeline builder** -- compose multi-command pipelines with named parameters (`Command::with_param`), positional arguments, and switches
- **Pipeline input** -- stream objects into a running pipeline (`Pipeline::with_input`, `PipelineHandle::write_input`)
- **Persistent runspace pool** -- keeps the remote PowerShell host process alive across many pipelines (`wsmprovhost.exe` over WinRM, `pwsh` over SSH), configurable via `RunspacePoolBuilder` (`ReceiveLimits` enforced from the handshake)
- **Disconnect / reconnect** -- over WinRM, `RunspacePool::disconnect` leaves the runspace alive on the server and `DisconnectedPool::reconnect` resumes it
- **Cancellation** -- `CancellationToken`-based abort for long-running scripts and event streams
- **Session-key cryptography** -- RSA key exchange + AES-256-CBC for `SecureString` encrypt/decrypt
- **Host call dispatch** -- pluggable `PsHost` trait advertising MS-PSRP §2.2.3.14 `HostInfo` / `HostDefaultData` for real `Write-Host`, `Read-Host`, prompt, and credential callbacks ([#52](https://github.com/muchiny/psrp-rs/issues/52))
- **Command metadata** -- `Get-Command` introspection via `get_command_metadata`
- **Bounded input** -- what the server sends is capped (`ReceiveLimits`: message size, memory per pipeline; CLIXML nesting and reference expansion), so a hostile or broken host gets an error, not the client's memory
- **Concurrent pipelines (`max_runspaces > 1`)** -- `ConcurrentRunspacePool` runs up to `max_runspaces` pipelines simultaneously on one WinRM or SSH session (`ConcurrentRunspacePool::scope` for stack-local `WinrmClient`, `ConcurrentRunspacePool::new` for `'static` / SSH pools) with per-pipeline streaming, cancellation, and non-blocking host callbacks
- **Shared pool** -- `SharedRunspacePool` for serialized multi-task access behind `Arc<Mutex<_>>`
- **Blocking wrapper** -- one-shot helpers and reusable `BlockingRunspacePool` for synchronous CLI tools and scripts
- **SSH transport** -- feature-gated (`--features ssh`) alternative to WinRM via `russh` (password, private key, and SSH agent authentication)
- **Pure Rust default build** -- `#![forbid(unsafe_code)]`, no C code of its own; default, `ssh`, and `serde` builds carry only transitive `ring` (needs a C compiler, no system library). Opt-in `kerberos` (`cross-krb5` / system `libkrb5`) and `credssp` (`openssl` / system `libssl`) forward directly to `winrm-rs`

## Installation

```sh
cargo add psrp-rs

# For SSH transport:
cargo add psrp-rs --features ssh

# For serde support on PsValue/PsObject/ClixmlGraph:
cargo add psrp-rs --features serde

# For Kerberos authentication over WinRM (requires system libkrb5 headers at build time):
cargo add psrp-rs --features kerberos

# For CredSSP double-hop delegation over WinRM (requires system OpenSSL headers + verified HTTPS):
cargo add psrp-rs --features credssp
```

`psrp-rs` re-exports the `winrm-rs` types it takes (`WinrmClient`,
`WinrmConfig`, `WinrmClientBuilder`, `AuthMethod`, ...), so the common
settings — including Kerberos (`--features kerberos`) and CredSSP
(`--features credssp`) — need no direct dependency on `winrm-rs`. A crate
that imports `winrm_rs` itself (for `TlsProvider` or `ProxySessionAuth`)
must use the same major: `winrm-rs = "3"` for `psrp-rs` 5, `"2"` for
`psrp-rs` 4.

### Upgrading to 5.0

`psrp-rs` 5.0 moves to `winrm-rs` 3. The changes callers meet, all from
`winrm-rs`:

- `WinrmError`, which `PsrpError::Winrm` holds, says what failed by its
  variant. `AuthFailed` is gone: refused credentials are `AuthRejected`, a
  client or a host that cannot be used as configured is `Config`, an HTTP
  status that is neither a SOAP fault nor a 401 is `HttpStatus`, and so on.
  Code that only shows the error or passes it on with `?` compiles as it
  is.
- `WinrmError`, `AuthMethod` and `EncryptionMode` are `#[non_exhaustive]`:
  a `match` on one of them needs a wildcard arm.
- Rust 1.100 is required.

The full list is in [CHANGELOG.md](CHANGELOG.md) (*Upgrading from 4.x*) and
in the `winrm-rs` 3.0.0 changelog (*Upgrading from 2.x*).

### Upgrading to 4.0

`psrp-rs` 4.0 moves to `winrm-rs` 2. The main changes callers meet, all
from `winrm-rs`:

- `WinrmConfig::default()` is HTTPS on port 5986 with the certificate
  validated. `WinrmConfig::http()` is the old default (plain HTTP on 5985).
- `WinrmConfig::port` is an `Option<u16>`.
- Proxies from the environment are read only when asked for
  (`WinrmClient::builder(config).credentials(creds).use_env_proxy(true).build()`);
  the operating system's proxy settings are never read.
- Basic is refused where it would send the password in clear by accident:
  over plain HTTP unless `encryption: EncryptionMode::Never` says so, and
  with `accept_invalid_certs`. NTLM works on the same stock listener and
  seals the messages.
- The host passed to `WinrmPsrpTransport::open` and `blocking::run_*` must
  be bare and canonical: no scheme, port or `user@`, a dotted-quad IPv4
  address, an IPv6 literal in brackets and RFC 5952 form.

The full list is in [CHANGELOG.md](CHANGELOG.md) (*Upgrading from 3.x*) and
in the `winrm-rs` 2.0.0 changelog (*Upgrading from 1.x*).

## Usage

### Run a script and collect output

```rust
use psrp_rs::{AuthMethod, RunspacePool, WinrmClient, WinrmConfig, WinrmCredentials};

let client = WinrmClient::new(
    WinrmConfig {
        auth_method: AuthMethod::Ntlm,
        ..WinrmConfig::https()
    },
    WinrmCredentials::new("administrator", "Passw0rd!", "MYDOMAIN"),
)?;

let mut pool = RunspacePool::open_winrm(&client, "win-server").await?;

let objects = pool
    .run_script("Get-Process | Select-Object -First 5 Name, Id")
    .await?;

for obj in objects {
    println!("{obj}");
}

pool.close().await?;
```

To configure runspace bounds, a custom `PsHost`, or `ReceiveLimits` **before**
the opening handshake starts, use `RunspacePoolBuilder`:

```rust
use psrp_rs::{BufferedHost, ReceiveLimits, RunspacePoolBuilder};

let host = BufferedHost::new();
let mut pool = RunspacePoolBuilder::new()
    .min_runspaces(1)
    .max_runspaces(4)
    .host(Box::new(host.clone()))
    .receive_limits(
        ReceiveLimits::default()
            .with_max_message_size(16 << 20)
            .with_max_pipeline_size(256 << 20),
    )
    .open_winrm(&client, "win-server")
    .await?;
```

### Pipeline builder with parameters

```rust
use psrp_rs::{Command, Pipeline, PsValue};

let result = Pipeline::empty()
    .add_command(Command::new("Get-Service").with_param("Name", "WinRM"))
    .add_command(Command::new("Select-Object").with_param(
        "Property",
        vec![PsValue::from("Status"), PsValue::from("Name"), PsValue::from("DisplayName")],
    ))
    .run_all_streams(&mut pool)
    .await?;

for obj in &result.output {
    println!("{obj}");
}
for err in result.typed_errors() {
    eprintln!("ERROR: {:?}", err.exception);
}
for warn in result.typed_warnings() {
    eprintln!("WARN: {}", warn.message);
}
```

### Stream events in real time

```rust
use psrp_rs::{Pipeline, PipelineEvent};
use tokio_util::sync::CancellationToken;

let cancel = CancellationToken::new();
let mut handle = Pipeline::new("1..5 | ForEach-Object { $_; Start-Sleep -Milliseconds 200 }")
    .start(&mut pool)
    .await?;

while let Some(event) = handle.next_event_with_cancel(&cancel).await? {
    match event {
        PipelineEvent::Output(v) => println!("[out] {v}"),
        PipelineEvent::Verbose(v) => println!("[verbose] {v}"),
        PipelineEvent::State(s) => println!("[state] {s:?}"),
        _ => {}
    }
}
```

### Capture all streams

```rust
use psrp_rs::Pipeline;

let result = Pipeline::new("Write-Warning 'careful'; Write-Output 42")
    .run_all_streams(&mut pool)
    .await?;

println!("Output:   {:?}", result.output);
println!("Warnings: {:?}", result.warnings);
println!("Errors:   {:?}", result.errors);
println!("Verbose:  {:?}", result.verbose);
println!("Debug:    {:?}", result.debug);
println!("Info:     {:?}", result.information);
println!("Progress: {:?}", result.progress);
```

### Cancel a long-running script

```rust
use tokio_util::sync::CancellationToken;
use psrp_rs::PsrpError;

let cancel = CancellationToken::new();
let token = cancel.clone();

tokio::spawn(async move {
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    token.cancel();
});

match pool.run_script_with_cancel("Start-Sleep -Seconds 300", cancel).await {
    Err(PsrpError::Cancelled) => println!("Script was cancelled"),
    other => println!("{other:?}"),
}
```

### Blocking API

```rust
use psrp_rs::{BlockingRunspacePool, WinrmClient, WinrmConfig, WinrmCredentials, blocking};

let client = WinrmClient::new(
    WinrmConfig::https(),
    WinrmCredentials::new("admin", "password", ""),
)?;

// One-shot helper:
let objects = blocking::run_script(&client, "win-server", "hostname")?;
println!("{objects:?}");

// Or keep a pool alive across multiple scripts:
let mut pool = BlockingRunspacePool::open_winrm(&client, "win-server")?;
let a = pool.run_script("hostname")?;
let b = pool.run_script("Get-Date")?;
pool.close()?;
```

### SSH transport

```rust
// Requires: cargo add psrp-rs --features ssh
use psrp_rs::{RunspacePool, SshAuth, SshConfig};

// Host-key validation defaults to ~/.ssh/known_hosts (fail-closed).
// Use SshAuth::Agent (SSH_AUTH_SOCK / Windows OpenSSH agent / Pageant),
// SshAuth::PrivateKey, or SshAuth::Password.
let config = SshConfig::new("win-server", "admin", SshAuth::Agent).with_port(22);
let mut pool = RunspacePool::open_ssh(config).await?;
let result = pool.run_script("$PSVersionTable").await?;
pool.close().await?;
```

The transport speaks PowerShell's out-of-process protocol over the SSH
`powershell` subsystem, the one `pwsh -sshs` serves. The server needs:

- PowerShell 7 or later;
- a subsystem line in `sshd_config`, with a path that holds no space:

  ```text
  Subsystem powershell /usr/bin/pwsh -sshs -NoLogo
  ```

  On Windows use the short (8.3) path of `pwsh.exe`, for example
  `Subsystem powershell C:/PROGRA~1/POWERS~1/7/pwsh.exe -sshs -NoLogo`;
- on Linux, a login shell that writes nothing to stdout (no banner, no
  `echo` in a profile): any non-XML line there is rejected.

See the [`psrp_rs::ssh` documentation](https://docs.rs/psrp-rs/latest/psrp_rs/ssh/index.html)
for the protocol and the host-key policies.

### Concurrent pipelines (`max_runspaces > 1`)

To run multiple PowerShell pipelines in parallel on a single runspace pool,
open the pool with `max_runspaces > 1` and wrap it in
`ConcurrentRunspacePool`:

```rust
use psrp_rs::{ConcurrentRunspacePool, RunspacePoolBuilder};

// Stack-local WinrmClient (`WinrmPsrpTransport<'_>`) — use `scope` (no `'static` needed):
let pool = RunspacePoolBuilder::new()
    .min_runspaces(1)
    .max_runspaces(4)
    .open_winrm(&client, "win-server")
    .await?;

let (procs, svcs, host) = ConcurrentRunspacePool::scope(pool, |concurrent| async move {
    tokio::try_join!(
        concurrent.run_script("Get-Process | Select-Object -First 5 Name"),
        concurrent.run_script("Get-Service | Select-Object -First 5 Name"),
        concurrent.run_script("hostname"),
    )
})
.await??;
// `scope` closes the runspace pool and server-side shell automatically on exit.
```

For `'static` transports such as `SshPsrpTransport` (or a `'static`
`WinrmClient`), `ConcurrentRunspacePool::new` spawns the driver on the Tokio
runtime and returns a `Clone + Send + Sync + 'static` handle that can move into
`tokio::spawn` tasks:

```rust
use psrp_rs::{ConcurrentRunspacePool, RunspacePoolBuilder, SshAuth, SshConfig};

let pool = RunspacePoolBuilder::new()
    .min_runspaces(1)
    .max_runspaces(4)
    .open_ssh(SshConfig::new("win-server", "admin", SshAuth::Agent))
    .await?;

let concurrent = ConcurrentRunspacePool::new(pool)?;
let p1 = concurrent.clone();
let p2 = concurrent.clone();
let t1 = tokio::spawn(async move { p1.run_script("Get-Date").await });
let t2 = tokio::spawn(async move { p2.run_script("hostname").await });
let (date, host) = (t1.await??, t2.await??);

concurrent.close().await?;
```

Each pipeline acquires one runspace slot (bounded by `max_runspaces`), owns an
independent `ConcurrentPipelineHandle` (`next_event*`, `write_input`,
`collect*`), and cancels independently without disturbing sibling pipelines.

### Shared pool (serialized multi-task access)

```rust
use psrp_rs::SharedRunspacePool;

let shared = SharedRunspacePool::new(pool);

// A handle is a cheap clone; each call takes the pool's lock in turn.
let (s1, s2) = (shared.clone(), shared.clone());
let (date, host) = tokio::join!(
    async move { s1.run_script("Get-Date").await },
    async move { s2.run_script("hostname").await },
);

// Only the last handle can close the pool.
shared.close().await?;
```

The handles can also move into `tokio::spawn` tasks when the pool is
`'static`. A pool over the SSH transport is: `SshPsrpTransport` owns its
connection. A pool over WinRM borrows its `WinrmClient`
(`WinrmPsrpTransport<'_>`), so it can only be spawned if the client lives
in a `static` (a `OnceLock`, or `Box::leak`); otherwise join the handles in
one task, as above. Either way the pipelines run one after the other:
the wrapper is a mutex around the pool, not concurrent execution.

### Preserving shared `<Ref>` identity and cycles (`ClixmlGraph`)

The default `parse_clixml` / `to_clixml` API produces simple owned `PsValue`
trees (resolving `<Ref>` by copying and breaking cycles to `Null`). When you
need to preserve shared object identity or round-trip cyclic graphs with
`<Ref RefId="…"/>` edges, use the opt-in `ClixmlGraph` arena API:

```rust
use psrp_rs::{ClixmlGraph, GraphObject, GraphValue, parse_clixml_graph, to_clixml_graph};

let mut graph = ClixmlGraph::new();
let shared = graph.add_object(GraphObject::new().with("Name", "item"));
let root = graph.add_object(GraphObject::new().with("A", shared).with("B", shared));
graph.add_root(root);

let xml = to_clixml_graph(&graph); // emits `<Ref N="B" RefId="1"/>`
let decoded = parse_clixml_graph(&xml)?;
assert!(decoded.has_shared_refs());
assert!(!decoded.has_cycles());

// Materialize acyclic graphs back into plain `PsValue` trees when needed:
let values = decoded.to_ps_values()?;
```

## Configuration

`psrp-rs` reuses [`WinrmConfig`](https://docs.rs/winrm-rs/3/winrm_rs/struct.WinrmConfig.html)
from `winrm-rs` 3 for transport-level settings (auth method, TLS, timeouts, proxy).
See the [winrm-rs documentation](https://docs.rs/winrm-rs/3) for the full list of config fields.
The defaults that matter most:

- **TLS.** `WinrmConfig::default()` and `WinrmConfig::https()` connect over
  HTTPS on 5986 and validate the server certificate against the built-in
  Mozilla roots, which a listener certificate issued by an internal CA (AD
  CS, the usual case for WinRM) does not chain to. Build the client with
  `WinrmClient::builder(config).credentials(creds)`, then
  `.platform_roots(true)` (the operating system's store),
  `.add_root_certificates_pem(..)` or `.pin_server_certificate_sha256(..)`,
  and `.build()`. `accept_invalid_certs` is for disposable test hosts only.
  `WinrmConfig::http()` is plain HTTP on 5985: NTLM still seals the
  messages there, but its handshake can be relayed, or recorded to guess
  the password offline; trusted networks only.
- **Port.** `port: None` means 5986 with TLS and 5985 without;
  `effective_port()` returns the port in use.
- **Proxy.** Proxies from the environment are read only by a client built
  with `.use_env_proxy(true)`; the operating system's proxy settings are
  never read. An explicit `proxy` is a `SecretString`.
- **Basic.** Over plain HTTP it needs `encryption: EncryptionMode::Never`, and
  the password and every SOAP body then cross in clear; with
  `accept_invalid_certs` it is refused. Prefer NTLM, or Basic over HTTPS
  with a validated or pinned certificate.
- **Limits.** `WinrmConfig::max_output_bytes` does not bound PSRP: a
  pipeline's output is collected by psrp-rs, not by winrm-rs's
  `run_command`. psrp-rs has its own bounds, `ReceiveLimits`, below.

Pool-level parameters:

| Parameter | Default | Description |
|---|---|---|
| `min_runspaces` | `1` | Minimum number of runspaces the server should maintain |
| `max_runspaces` | `1` | Maximum concurrent runspaces (controls server-side parallelism) |

Set via `RunspacePoolBuilder::new().min_runspaces(min).max_runspaces(max)`,
`RunspacePool::open_with_options(transport, min, max)`, or
`build_creation_fragments(min, max)` + `open_from_transport(...)`.

What a pool accepts from the server is bounded by
[`ReceiveLimits`](https://docs.rs/psrp-rs/latest/psrp_rs/struct.ReceiveLimits.html):

| Limit | Default | Description |
|---|---|---|
| `max_message_size` | 200 MiB | Largest PSRP message, and the most that is buffered for messages still incomplete (the default of PowerShell's `MaximumReceivedObjectSize`) |
| `max_pipeline_size` | 1 GiB | Memory taken by the values one pipeline returns, all streams together, as the decoder estimates it (a value takes more room decoded than on the wire). A state message or a host call is bounded by the same figure, on its own |

The defaults are generous; lower them to what you expect to read:

```rust,ignore
pool.set_receive_limits(
    ReceiveLimits::default()
        .with_max_message_size(16 << 20)
        .with_max_pipeline_size(256 << 20),
);
```

Passing a limit ends the read with `PsrpError::Fragment` or
`PsrpError::Clixml`, after the server has been asked to stop the command.

## Roadmap

Everything under [Features](#features) is released;
[CHANGELOG.md](CHANGELOG.md) has the detail per version.
Pipeline input streaming, pool disconnect/reconnect, concurrent pipelines
(`max_runspaces > 1`), and opt-in `<Ref>`-preserving `ClixmlGraph`
round-tripping — all once listed here as planned — have shipped.

## Comparison

| | **psrp-rs** | **pypsrp** (Python) | **PowerShell SDK** (.NET) |
|---|---|---|---|
| Language | Rust | Python | C# |
| Async | native async/await | no | `Task`-based |
| Typed output | `PsValue` / `PsObject` | dict-based | `PSObject` |
| All 7 streams | yes (collected & streaming) | yes | yes |
| Pipeline builder | yes | yes | yes |
| Host callbacks | `PsHost` trait + MS-PSRP `HostInfo` | `PSHost` class | `PSHost` |
| Session-key crypto | RSA + AES (pure Rust) | yes | built-in |
| SSH transport | `russh` (feature-gated) | no (WSMan only) | built-in |
| Auth methods | NTLMv2, Negotiate, Basic, Certificate; opt-in Kerberos (`--features kerberos`) and CredSSP (`--features credssp`) via `winrm-rs` | NTLM, Basic, Kerberos, CredSSP | all |
| TLS backend | rustls (`ring`, private to the client unless the application installed a provider) | OpenSSL | SChannel / OpenSSL |
| Binary size | single static binary | interpreter | runtime |
| C dependencies | `ring` only in default / `ssh` / `serde` (no system library); system `libkrb5` with `kerberos`, system OpenSSL with `credssp` | OpenSSL | CLR |

## Contributing

Contributions are welcome. Please open an issue to discuss larger changes before submitting a PR.

```sh
cargo test --all-features      # unit + end-to-end tests (no network)
cargo clippy --all-targets --all-features -- -D warnings   # as CI: the hardened lints are warnings
cargo fmt --all --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo deny check               # advisories + licences
MODE=smoke ./fuzz/run.sh       # quick pass over every fuzz target
```

## Integration tests

Unit tests and end-to-end tests run against a mock transport and need no
external setup. The file [`tests/integration_real.rs`](tests/integration_real.rs)
targets a real Windows host and is ignored by default. To run it, set the
following environment variables and use `--ignored`:

| Variable | Required | Default | Description |
|---|---|---|---|
| `PSRP_INTEGRATION_HOST` | yes | -- | Bare hostname or IP of the target Windows box (no scheme, port or `user@`) |
| `PSRP_INTEGRATION_USER` | no | `vagrant` | Username |
| `PSRP_INTEGRATION_PASS` | no | `vagrant` | Password |
| `PSRP_INTEGRATION_DOMAIN` | no | *(empty)* | Domain / realm for NTLM, CredSSP, or Kerberos |
| `PSRP_INTEGRATION_TLS` | no | off | `1` or `true` for HTTPS on 5986 (self-signed accepted unless pinned below) |
| `PSRP_INTEGRATION_HTTPS_CERT_SHA256` | for pinned HTTPS / CredSSP | -- | SHA-256 fingerprint (`AA:BB:...`) to pin the HTTPS listener certificate instead of `accept_invalid_certs` |
| `PSRP_INTEGRATION_PORT` | no | 5985, or 5986 with TLS | Port override |
| `PSRP_INTEGRATION_AUTH` | no | `ntlm` | `ntlm`, `negotiate`, `basic` (plain HTTP, or TLS + pin), `credssp` (requires TLS + pin + `--features credssp`), or `kerberos` (`--features kerberos`) |
| `PSRP_INTEGRATION_KRB_PRINCIPAL` | no | -- | Explicit Kerberos client principal (`user@REALM`) passed to `WinrmClientBuilder::kerberos_principal` |
| `PSRP_INTEGRATION_KRB_PASSWORD_AUTH` | no | off | `1` or `true` to enable RFC 5588 direct password auth (`WinrmClientBuilder::kerberos_password_auth`, Unix + `--features kerberos`) |
| `PSRP_INTEGRATION_SSH_HOST` | for the SSH tests | -- | Host with the `powershell` SSH subsystem; the SSH tests (built with `--features ssh`) do nothing without it |
| `PSRP_INTEGRATION_SSH_PORT` | no | `22` | SSH port |
| `PSRP_INTEGRATION_SSH_USER` | no | `vagrant` | SSH username |
| `PSRP_INTEGRATION_SSH_PASS` | no | `vagrant` | SSH password |

A [`Vagrantfile`](Vagrantfile) is provided to spin up a disposable Windows
Server 2025 Hyper-V VM with WinRM + PSRP pre-configured:

```sh
vagrant.exe up --provider=hyperv
vagrant.exe ssh -c "ipconfig"     # grab the VM IP

PSRP_INTEGRATION_HOST=<ip> \
PSRP_INTEGRATION_USER=vagrant \
PSRP_INTEGRATION_PASS=vagrant \
  cargo test --test integration_real -- --ignored
```

The SSH tests need a host that serves the `powershell` subsystem (see
[SSH transport](#ssh-transport)) and whose key is in `~/.ssh/known_hosts`;
the Vagrant box does not set one up.

```sh
PSRP_INTEGRATION_SSH_HOST=<host> \
  cargo test --features ssh --test integration_real -- --ignored live_ssh
```

## Fuzzing

Everything this crate parses comes from the remote host, so the decoders are
fuzzed continuously. Seventeen [`cargo-fuzz`](https://github.com/rust-fuzz/cargo-fuzz)
targets live under [`fuzz/fuzz_targets/`](fuzz/fuzz_targets/), covering the
fragment reassembler, the PSRP message header, the CLIXML parser and encoder,
the typed record decoders, the host-call dispatcher, the session-key crypto,
the runspace state machine, the async pool driven over a mock transport, the
SSH `known_hosts` matcher and the SSH OutOfProc line codec.

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
# CI pins the nightly (FUZZ_TOOLCHAIN in .github/workflows/fuzz.yml);
# both scripts take the same variable, e.g. FUZZ_TOOLCHAIN=nightly-2026-11-05

./fuzz/run.sh                           # every target, 60s each
DURATION=900 ./fuzz/run.sh              # 15 minutes per target
TARGETS="clixml_decoder" ./fuzz/run.sh  # just one
./fuzz/coverage.sh                      # what the corpora actually reach
```

Beyond "does not panic", the round-trip targets assert real protocol
properties: reassembly must not depend on how the bytes were chunked, the
.NET mixed-endian GUIDs must survive the header, the CLIXML codec must reach a
fixed point, a closed or broken runspace pool must never return to `Opened`,
and decrypting with the wrong session key must never yield the right
plaintext.

This work found and fixed nine defects, including two remote denials of
service. The CLIXML parser was recursive with no depth limit, so about 10 KiB
of nested `<Obj>` from a hostile server overflowed the stack and aborted the
process — parsing depth is now capped by
[`MAX_NESTING_DEPTH`](https://docs.rs/psrp-rs/latest/psrp_rs/clixml/constant.MAX_NESTING_DEPTH.html).
And the SSH `known_hosts` glob matcher backtracked exponentially, so a pattern
such as `*a*a*a*a*b` against a long hostname hung host-key verification
itself; it is now an iterative `O(n*m)` matcher.

## Cargo features

| Feature | Default | Description |
|---|---|---|
| *(default)* | -- | WinRM transport with NTLMv2/Negotiate/Basic/Certificate auth (via `winrm-rs`); pure Rust + transitive `ring` only |
| `ssh` | no | SSH transport via `russh`, speaking PowerShell's out-of-process protocol (`pwsh -sshs`, PowerShell 7+) |
| `serde` | no | `Serialize`/`Deserialize` derives on `PsValue` / `PsObject` and `ClixmlGraph` / `GraphObject` / `GraphValue` / `NodeId` |
| `kerberos` | no | Forwards `winrm-rs/kerberos` (`cross-krb5` + Unix `libgssapi`; requires system Kerberos/GSS-API headers at build time; ticket cache, `kerberos_principal`, or Unix `kerberos_password_auth`) |
| `credssp` | no | Forwards `winrm-rs/credssp` (double-hop delegation, using Kerberos inside SPNEGO when combined with `kerberos` and a ticket is available, else NTLMv2; links system OpenSSL via `openssl-sys`, requires verified HTTPS, delegates cleartext password — use only toward trusted hosts) |

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT License](LICENSE-MIT) at your option.
