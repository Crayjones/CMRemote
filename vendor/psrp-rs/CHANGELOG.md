# Changelog

All notable changes to `psrp-rs` are documented in this file. The format
is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [5.1.1] — 2026-12-06

Patch release raising the `winrm-rs` floor to `3.1.0` and fixing three
regressions from `5.1.0` surfaced by live Windows Server 2012 R2 / 2016 /
2025 / AD DC integration testing.

### Changed

- **Bumped `winrm-rs` floor to `3.1.0`** (`Cargo.toml` / `Cargo.lock`),
  inheriting `AuthMethod::Negotiate`, stabilized CredSSP with
  Kerberos-inside-CredSSP (`--features credssp,kerberos`), per-client Kerberos
  principal selection and RFC 5588 password auth
  (`WinrmClientBuilder::kerberos_principal` / `kerberos_password_auth`),
  SOAP/NTLM/CredSSP/Shell security hardening, redacted `Debug` on
  `WinrmClient` / `WinrmClientBuilder` / `Shell`, `PartialEq`/`Eq` on
  `AuthMethod`, and `Eq` on `EncryptionMode`.
- Extended `tests/integration_real.rs` to support `PSRP_INTEGRATION_AUTH`
  values `negotiate`, `credssp`, and `kerberos` alongside `ntlm` and `basic`,
  plus optional `PSRP_INTEGRATION_DOMAIN`, `PSRP_INTEGRATION_HTTPS_CERT_SHA256`
  (pinned HTTPS verification), `PSRP_INTEGRATION_KRB_PRINCIPAL`, and
  `PSRP_INTEGRATION_KRB_PASSWORD_AUTH`.

### Fixed

- **Sequential pipeline cancellation over WinRM (`CommandState/Done` EOF)**:
  `RunspacePool::next_pipeline_message` now stamps synthesized EOF
  `PipelineState(4)` messages with the active pipeline's `pid` (and fails fast
  on EOF mid-fragment), preventing `PipelineHandle::next_event_inner` and
  `get_command_metadata` from dropping EOF under strict PID filtering and
  hanging on the pool stream while still dropping forged `pid == Uuid::nil()`
  messages from the wire.
- **CLIXML decode-limit error messages**: `read_text_bounded` now caps raw
  buffering by the remaining budget while reporting the configured total
  `limit` (`"{limit}-byte limit"`) rather than the arbitrary leftover bytes.
- **Live `PsHost` integration test**: `live_host_write_host_and_read_host` now
  implements both `PsHost::read_line` (`Read-Host`) and `PsHost::prompt`
  (`Read-Host 'prompt'`).

## [5.1.0] — 2026-12-05

Backwards-compatible minor release on the `winrm-rs` 3.x line (Rust 1.100).
Adds concurrent pipelines (`ConcurrentRunspacePool`, `max_runspaces > 1`),
real-time pipeline event streaming (`PipelineHandle::next_event` /
`PipelineEvent`), real PowerShell `PsHost` callbacks (`HostInfo`, #52),
ergonomic builders and synchronous pool reuse (`RunspacePoolBuilder`,
`BlockingRunspacePool`, `PsValue` conversions), SSH agent authentication
(`SshAuth::Agent`), an opt-in `<Ref>`-preserving CLIXML graph codec
(`ClixmlGraph`), and opt-in `kerberos` and `credssp` Cargo features forwarded
directly to `winrm-rs`.

### Added

- **Opt-in `kerberos` and `credssp` WinRM authentication features**:
  - Added Cargo features `kerberos = ["winrm-rs/kerberos"]` and
    `credssp = ["winrm-rs/credssp"]` so callers can enable Kerberos
    (`cross-krb5` / system `libkrb5`) or CredSSP double-hop delegation
    (`openssl` / system `libssl`, verified HTTPS only) directly on `psrp-rs`
    without adding a direct `winrm-rs` dependency.
  - Default, `ssh`, and `serde` builds remain free of system C libraries
    (only transitive `ring`) and free of `aws-lc-sys`.
- **Opt-in `<Ref>`-preserving CLIXML graph codec (`ClixmlGraph`)**:
  - New types `ClixmlGraph`, `NodeId`, `GraphObject`, and `GraphValue`
    (`#[non_exhaustive]`, redacting `SecureString` in `Debug`), plus
    `parse_clixml_graph`, `parse_clixml_graph_with_limit`, and `to_clixml_graph`
    in `psrp_rs::clixml` (all re-exported at crate root), leaving the default
    tree-based `PsValue` / `parse_clixml` / `to_clixml` API unchanged.
  - Allocates one arena `NodeId` per `<Obj>` before decoding its body,
    preserving both shared DAG diamonds (`[Ref(0), Ref(0)]`) and true cycles
    (`0 -> 0`, `0 -> 1 -> 0`) in `O(V + E)` memory under `MAX_NESTING_DEPTH`,
    `DEFAULT_MAX_DECODED_SIZE`, and `<TNRef>` budgets.
  - Iterative heap-stack encoder (`to_clixml_graph`) emits `<Ref RefId="…"/>`
    for shared and cyclic edges and `<TNRef RefId="…"/>` for repeated type-name
    hierarchies with zero recursion.
  - Graph inspection and conversion helpers: `has_cycles`, `has_shared_refs`,
    `ref_count`, `from_ps_value` / `from_ps_values`, and budget-bounded
    `to_ps_values` / `to_ps_values_with_limit`.
- **Concurrent pipelines (`max_runspaces > 1`)**:
  - New `ConcurrentRunspacePool` and `ConcurrentPipelineHandle` in
    `psrp_rs::concurrent` (re-exported at crate root), multiplexing up to
    `max_runspaces` concurrent pipelines over a single WinRM or SSH session
    while leaving `SharedRunspacePool` untouched for full backwards
    compatibility.
  - `ConcurrentRunspacePool::new` spawns a background driver on Tokio for any
    `'static` transport (`SshPsrpTransport`, `WinrmPsrpTransport<'static>`), and
    `ConcurrentRunspacePool::scope` drives a pool on the caller's task with no
    `'static` bound (supporting stack-local `WinrmClient` / `WinrmPsrpTransport<'c>`)
    and closes the server-side shell automatically on exit.
  - Enforces `max_runspaces` via a cancellable semaphore (`start_pipeline_with_cancel`),
    supports per-pipeline input streaming (`write_input` / `end_input`), real-time
    event streaming (`next_event` / `next_event_with_cancel`), independent
    single-pipeline cancellation, non-blocking concurrent `PsHost` callbacks,
    coalesced `request_session_key`, `encrypt_secure_string` /
    `decrypt_secure_string`, concurrent `get_command_metadata`, and
    per-pipeline channel + overflow buffering bounded by
    `ReceiveLimits::max_pipeline_size` to prevent head-of-line deadlocks.
  - Multi-command transport support: `WinrmPsrpTransport` manages per-command
    WS-Man `CommandId`s, independent `Receive` long-poll streams, independent
    `Reassembler`s, asynchronous background draining of abandoned commands, and
    per-command stop signals polled concurrently alongside the pool shell
    stream; `OutOfProcTransport` / `SshPsrpTransport` keep multiple
    `<Command PSGuid='…'/>` commands open over one SSH channel with per-pipeline
    `Reassembler` fault isolation while preserving strict stop-and-wait `*Ack`
    framing and per-command `<Signal>` / `<Close>`.
  - Backwards-compatible defaulted `PsrpTransport` hooks (`set_concurrent_mode`,
    `recv_next_chunk`, `signal_stop_pipeline`, `close_pipeline`,
    `abandon_pipeline_by_id`) and `#[non_exhaustive]` `RecvChunk` enum.
  - Added executable example `examples/concurrent.rs` and `#[ignore]` live
    integration tests `live_winrm_concurrent_pipelines` and
    `live_ssh_concurrent_pipelines`.
- **Real PowerShell `PsHost` callbacks (`HostInfo`, MS-PSRP §2.2.3.14, #52)**:
  - New types `HostInfo`, `HostDefaultData`, `Coordinates`, `Size`, and
    `ConsoleColor` in `psrp_rs::host` (re-exported at crate root), and
    `clixml::ps_host_info`.
  - `PsHost::host_info` defaults to `HostInfo::interactive()` (with
    `_isHostNull = false`, `_isHostUINull = false`, `_isHostRawUINull = false`,
    `_useRunspaceHost = false`, and `_hostDefaultData` carrying all 10 raw-UI
    entries); `NoInteractionHost` overrides it to `HostInfo::null()`, keeping
    existing pools that configure no custom host byte-for-byte unchanged.
  - `InitRunspacePool` and `CreatePipeline` emit the pool's `HostInfo`, and
    `RunspacePool::build_creation_fragments_with_host_info` /
    `RunspacePoolStateMachine::with_host_info` expose it on the lower-level
    APIs.
  - Added the `live_host_write_host_and_read_host` `#[ignore]` integration test
    in `tests/integration_real.rs`.
- **Real-time pipeline output streaming**:
  - New `PipelineEvent` enum (`Output`, `Error`, `Warning`, `Verbose`, `Debug`,
    `Information`, `Progress`, `State`).
  - `PipelineHandle::next_event` and `PipelineHandle::next_event_with_cancel`
    yield stream values and state transitions incrementally as they arrive,
    dispatching `PsHost` callbacks and enforcing `ReceiveLimits::max_pipeline_size`
    throughout. `Pipeline::run_all_streams*` and `PipelineHandle::collect*` are
    rebased on the same receive loop.
- **Non-breaking API ergonomics**:
  - `RunspacePool::open_winrm(&client, host)` and `RunspacePool::open_ssh(config)`
    (`ssh` feature) open a default pool in one call without turbofish.
  - `RunspacePoolBuilder` configures `min_runspaces`, `max_runspaces`,
    `host(Box<dyn PsHost>)`, `host_arc`, `host_info`, and `receive_limits(...)`
    applied **before** the opening handshake starts.
  - `PsValue` implements `From<T>` for `&str`, `String`, `bool`, `char`,
    `i8`/`i16`/`i32`/`i64`, `u8`/`u16`/`u32`/`u64`, `f32`/`f64`, `Vec<u8>`,
    `&[u8]`, `Uuid`, `PsObject`, and `Vec<PsValue>`; `Display` (always rendering
    `PsValue::SecureString` as `<SecureString>`); and accessors `is_null`,
    `as_u32`, `as_u64`, `as_f64`, `as_list`, `as_dict`, and `as_object`.
  - `Command::with_param` and `Command::with_arg` accept any `impl Into<PsValue>`.
  - `BlockingRunspacePool` (`psrp_rs::blocking::BlockingRunspacePool`, also
    re-exported at crate root) keeps a synchronous runspace pool alive across
    multiple `run_script` / `run_pipeline` calls (`open_winrm`, `open_ssh`,
    `open_with_transport`, `open_with_builder`, `close`).
  - `BufferedHost::with_max_bytes` caps captured host output (default 16 MiB,
    `BufferedHost::DEFAULT_MAX_BYTES`) so a chatty server cannot exhaust client
    memory via `Write-Host`.
  - Executable examples: `examples/winrm_basic.rs`, `examples/ssh_basic.rs`
    (`--features ssh`), and `examples/streaming.rs`.
- **SSH agent authentication (`SshAuth::Agent`, `ssh` feature)**:
  - Connects via `SSH_AUTH_SOCK` on Unix and the OpenSSH named pipe
    (`\\.\pipe\openssh-ssh-agent`) with fallback to Pageant on Windows.
  - Performs best-effort `session-bind@openssh.com` for destination-constrained
    keys, caps agent identities tried at 64, iterates both public keys and
    OpenSSH certificates, negotiates RFC 8332 RSA-SHA2 once for RSA identities
    (refusing silent downgrade to legacy `ssh-rsa` SHA-1), stops early when the
    server disallows `publickey`, and enforces a finite non-zero
    `SshConfig::connect_timeout` across every step.

### Changed

- Upgraded `rsa` to `0.10.0` (`pkcs1v15`, eliminating `RUSTSEC-2023-0071`),
  `rand` to `0.10`, and `russh` to `0.65.4` (keeping `ring`, zero
  `aws-lc-sys`).
- Wired public `cargo-vet` audit registries (`mozilla`, `bytecode-alliance`,
  `isrg`, `google`) and made the CI `cargo vet` check blocking alongside the
  85 % `--all-features` line-coverage gate.

### Fixed / Security

- **SSH transport hardening**: `HostKeyPolicy::default()` fails closed when
  neither `HOME` nor `USERPROFILE` resolves to an absolute path and rejects
  empty `known_hosts` paths; `connect_timeout` is enforced as a single shared
  deadline across TCP connect, SSH handshake, authentication, and subsystem
  startup with 30 s keepalives; outer IPv6 brackets are stripped before dialing
  via `russh::client::connect`; RSA private-key auth negotiates RFC 8332
  RSA-SHA2 via `best_supported_rsa_hash()`; hashed `known_hosts` verification
  uses `hmac::Mac::verify_slice` and `black_box`-hardened constant-time
  comparison.
- **MS-PSRP protocol, CLIXML, parser, and transport alignment**:
  - Corrected MS-PSRP §2.2.1 message type codes for `ConnectRunspacePool`
    (`0x0001_0008`), `RunspacePoolInitData` (`0x0002_100B`), and
    `ResetRunspaceState` (`0x0002_100C`), stopped emitting the non-standard
    `CloseRunspacePool` wire message from `close()` (retaining the enum variant
    for SemVer), and validated pool state preconditions before transitions and
    pipeline/metadata calls.
  - CLIXML codec now decodes `<ToString>`, unwraps `<Objs>` roots, preserves
    `<MS>`/`<Props>` alongside `<LST>`/`<DCT>`, handles self-closing elements
    and `<Ref/>`, emits XSD/MS-PSRP `INF`/`-INF` for floats, rejects signed hex
    in `_xHHHH_` escapes, and bounds debug stack usage on deeply nested input.
  - Tracked WinRM command IDs per pipeline, escaped SOAP fault fields in logs,
    demultiplexed OutOfProc `<Data>` payloads per `PSGuid`, parsed
    `CommandMetadata` parameters from both `Dict` and `List`, unwrapped
    `ProgressRecord` `<Record>` envelopes, and extracted `FieldDescription`
    names in `HostMethodId::Prompt`.
- `*HostResponse` error responses (`me`) now serialize the full PowerShell
  `ErrorRecord` wire shape expected by `RemoteHostEncoder.DecodeException` /
  `ErrorRecord.FromPSObjectForRemoting` so rejecting interactive host calls
  (e.g. `Read-Host` on `BufferedHost`) surfaces a normal `RemoteException`
  instead of a deserialization fault.
- Enabled `aes`'s `zeroize` feature directly so expanded AES-256 round keys are
  wiped on drop in WinRM-only default builds as well as `--features ssh`.
- Eliminated `SessionKey` clones across `.await` points in `RunspacePool`
  deferred host response flushing and dropped `SshAuth` secrets before channel
  and subsystem setup in `SshPsrpTransport::connect`.
- `RunspacePoolBuilder::open` and `open_from_transport` now close the transport
  shell if runspace bounds validation fails.
- Cancellation racing against natural `Completed` / `Disconnected` delivery in
  `PipelineHandle::next_event_with_cancel` now consistently returns
  `Err(PsrpError::Cancelled)` instead of silently truncated output, and
  post-cancel drain messages no longer deplete the cumulative pipeline decode
  budget.

## [5.0.0] — 2026-11-15

`winrm-rs` 3.0.0 or later is now required. The `AuthMethod`,
`EncryptionMode`, `WinrmClient`, `WinrmConfig`, `WinrmCredentials` and
`WinrmError` that psrp-rs re-exports are the `winrm-rs` 3 types, so this is
a major release. It also bounds what a pool accepts from the server and
stops the commands the client gives up on (*Security*), and fixes, over
WinRM, the cancellation of a pipeline that is writing output and
`get_command_metadata` (*Fixed*). Read *Upgrading from 4.x* first, then the
*Upgrading from 2.x* section of the [`winrm-rs` 3.0.0
changelog](https://github.com/muchiny/winrm-rs/blob/main/CHANGELOG.md).

### Upgrading from 4.x

- A crate that imports `winrm_rs` itself must depend on `winrm-rs = "3"`;
  with `"2"` it gets a second, distinct `WinrmClient` that
  `WinrmPsrpTransport::open` does not take.
- `WinrmError`, which `PsrpError::Winrm` holds, says what failed by its
  variant, and `WinrmError::AuthFailed` is gone. What it was for a psrp-rs
  caller is now: `AuthRejected` for credentials or a method the server
  refused (HTTP 401); `Config` for a client that cannot be built as
  configured (Basic over plain HTTP without `EncryptionMode::Never`, ...)
  and for a host that is not bare and canonical, both before any request;
  `HttpStatus { status, .. }` for an HTTP status that is neither a SOAP
  fault nor a 401; `Connection` for an authenticated connection the server
  closed; `Authentication`, `Protocol` and `Internal` for the rest. The
  `winrm-rs` changelog has the table. Code that only shows the error or
  passes it on with `?` compiles as it is; code that matched `AuthFailed`
  no longer compiles, which shows each place that has to choose.
- `WinrmError`, `AuthMethod` and `EncryptionMode` are `#[non_exhaustive]`:
  a `match` on one of them needs a wildcard arm. So is the
  `SoapError::Fault` variant: a pattern on it ends with `..`, and only
  `winrm-rs` can build one. A test that handed one to its own code has to
  get it from a server's answer read by a `WinrmClient`.
- The messages follow the variants (`WinRM authentication rejected: …`,
  `WinRM configuration error: …`), and no `winrm-rs` error has a
  `source()`: what it wraps is in its message. Match the variant, not the
  text.
- Rust 1.100 is required.

### Added

- **`ReceiveLimits`**, with `RunspacePool::receive_limits` and
  `set_receive_limits`: how much a pool accepts from the server before it
  gives up. `max_message_size` (default 200 MiB, the default of PowerShell's
  own `MaximumReceivedObjectSize`) bounds one PSRP message and what is
  buffered for the messages still incomplete; `max_pipeline_size` (default
  1 GiB) bounds the memory taken by the values one pipeline returns, all
  streams together. A `DisconnectedPool` keeps them across a reconnect. See
  *Security* below.
- `Reassembler::with_max_message_size`, `max_message_size`,
  `set_max_message_size` and `clear`, and the constants
  `fragment::DEFAULT_MAX_MESSAGE_SIZE` and `clixml::DEFAULT_MAX_DECODED_SIZE`.
- `PsrpTransport::pipeline_has_its_own_stream`, false by default and true
  for `WinrmPsrpTransport`: whether the bytes read after `execute_pipeline`
  come from a stream of their own. A transport that wraps another one must
  forward it, like `send_pipeline_fragment`.
- `PsrpTransport::abandon_pipeline`, which does nothing by default: the pool
  calls it when the reader of a pipeline gives up before its end, after the
  stop signal. `WinrmPsrpTransport` uses it to read the stopped command to
  its end (see *Fixed*). A transport that wraps another one must forward it.

### Changed

- **`winrm-rs` 3.0.0 is required** (from `"2.0.1"`), **and the MSRV is
  1.100** (from 1.98), which `winrm-rs` 3.0 needs. `winrm-rs` ships security
  fixes for its latest minor only, so its 2.x line gets none any more. See
  *Upgrading from 4.x* for what the new major changes in the types psrp-rs
  re-exports. psrp-rs itself changes one thing for it: a SOAP fault that
  ends a Receive is passed on as `winrm-rs` returned it, where it was
  rebuilt from its code and reason.
- **What a pool inherits from `winrm-rs` 3.0**, with no change in psrp-rs:
  a server's SOAP answers are read with an XML parser, so an answer that
  is not a well-formed document is refused (`SoapError::ParseError`) where
  it was searched for tag-shaped text, and an id or a fault code is the
  text XML decodes to. This holds for every operation: the answer to a
  Send, a Signal, a Disconnect or a Delete was taken for a success when no
  fault was found in it, and is now refused if it is not a document (the
  server may still have carried the request out); a Create refused this
  way leaves its shell on the host until the server ends it for being
  idle. With NTLM or
  Kerberos sealing, an error status the server did not seal (a 503 while
  the WinRM service restarts) is `WinrmError::HttpStatus` with its status;
  a pinned certificate that does not match is never retried. The NTLM
  session key is read from the operating system's random source, which
  keeps no state a later read of the process memory could recompute it
  from. The full list is in the `winrm-rs` 3.0.0 changelog.

- **A `Disconnected` pipeline is an error for the calls that return the
  output alone.** `Pipeline::run`, `Pipeline::run_with_cancel` and
  `RunspacePool::run_script` / `run_script_with_cancel` returned the output
  read so far as if the pipeline had completed; they now fail with
  `PsrpError::BadState { expected: "Completed", actual: "Disconnected" }`.
  `run_all_streams*` and `PipelineHandle::collect*` still return `Ok`, with
  `PipelineResult::state` saying `Disconnected`.
- **`get_command_metadata` returns a list only for a pipeline that
  completed.** `Stopped` is now `PsrpError::Stopped` and `Disconnected` a
  `PsrpError::BadState`; both used to return the list read so far.
- **`Debug` for `PsValue` no longer prints the content of a `SecureString`**:
  it reads `SecureString(<redacted>)`. Every other variant prints as before.

### Fixed

- **docs.rs documents the `ssh` and `serde` features.** The pages were built
  with the default features only, so the whole `psrp_rs::ssh` module
  (`SshConfig`, `SshAuth`, `SshPsrpTransport`, the host-key policies) was
  missing from them and the README link to it was dead.
- **README and crate-level documentation brought back in line with the
  code.** The roadmap still listed pipeline input streaming and
  disconnect/reconnect as planned; both have shipped. The host-call feature
  now says that a real server does not call a `PsHost` yet (#52). The
  shared-pool example moved its handles into `tokio::spawn`, which does not
  compile for a pool over WinRM (it borrows its `WinrmClient`); it now joins
  them in one task and says when spawning works. The link to
  `MAX_NESTING_DEPTH` was dead, the pypsrp column of the comparison was
  wrong on host callbacks and SSH, and the SSH integration-test variables
  were not listed.
- **Stopping a pipeline that still has output to deliver, over WinRM.**
  Windows answers the stop signal once the pipeline has stopped, and a
  pipeline whose output is waiting for a Receive stops only when one takes
  it. `WinrmPsrpTransport::signal_stop` waited for the answer without
  reading: after `operation_timeout_secs` the server gave up, so
  `run_with_cancel` on a command that was writing output (`while ($true) {
  'x' }`) returned a `w:TimedOut` fault instead of `Cancelled`, 20 s late,
  and the pool could not run another pipeline for about a minute (the old
  one kept its runspace). The signal is now left in flight after 500 ms and
  finished by the Receives that follow; measured against Windows Server 2025
  and 2012 R2, the cancellation takes half a second and the next pipeline
  starts at once. A failure of the signal that arrives while the pipeline is
  still being read is the error of that read, as it was the error of the
  cancellation: a refusal, or the server's `w:TimedOut` for a pipeline that
  does not stop within `operation_timeout_secs` (a cmdlet that cannot be
  interrupted), which is returned after the same delay as before.
  When the reader leaves before the end (see *A command the client gives up
  on is stopped* below), the stopped command is read to its end, for at most
  5 s: at once when the reader gives up on a message, before the next
  command starts when it was dropped.
- **`get_command_metadata` works over WinRM.** `GetCommandMetadata` starts
  a pipeline on the server, like `CreatePipeline`, but was sent as a WS-Man
  Send to a command that did not exist: a real server answered with the
  fault "The given key was not present in the dictionary", every time. It
  now goes out as a WS-Man Command under its own id
  (`PsrpTransport::execute_pipeline`). Nothing changes over SSH, where the
  two calls are the same. A transport of your own that overrides
  `send_pipeline_fragment` must override `execute_pipeline` too, as it
  already had to for `CreatePipeline`: the request no longer goes through
  the former.
- **Host method ids follow MS-PSRP 2.2.3.17.** `HostMethodId` numbered the
  writes 11 to 18 and the reads 51 to 56, which is no version of the
  protocol: a real server's `Read-Host` (11) would have been taken for a
  write and never answered, leaving the remote script waiting for ever, and
  its `Write-Host` (16) for a progress record. (No real server makes a host
  call yet, see #52, so only a server written against psrp-rs's own numbers
  is affected.) `from_i64` / `to_i64` now use the
  protocol's numbers (`ReadLine` 11, `ReadLineAsSecureString` 12,
  `WriteLine1`-`3` 15-17, `WriteErrorLine` 18, `WriteDebugLine` 19,
  `WriteProgress` 20, `WriteVerboseLine` 21, `WriteWarningLine` 22, `Prompt`
  23, `PromptForCredential` 24, `PromptForChoice` 26), and `is_void` follows
  the protocol's table for all 56 methods: one that returns nothing is never
  answered (it used to get an error response when psrp-rs did not know it),
  every other one always is. `Write1` (13) and `Write2` (14) reach
  `PsHost::write`, and `PromptForCredential2` (25) reaches
  `PsHost::get_credential`; they still decode to `HostMethodId::Other`, as
  a variant of their own would break exhaustive matches. Code that compared
  `to_i64()` with the old numbers must use the new ones.

### Security

Everything a pool reads is chosen by the remote host. These fixes close the
ways a hostile or broken server could exhaust the client's memory or CPU,
keep it busy for ever, or leave resources behind. Found by an audit of the
crate; none was reachable without controlling the server (or the connection
to it, where TLS is not used).

- **`<TNRef>` copies were not counted.** A list of type names stored once
  and named by many objects was copied into each of them with nothing
  charged: 45 KiB of CLIXML decoded to two million strings (+107 MiB), 90 KiB
  to eight million. The copies are now charged before they are made, to a
  budget in proportion to the length of the document.
- **What a document decodes to is bounded.** Decoding amplifies (a `<Nil/>`
  is six bytes of XML and one `PsValue` in memory, about twenty times more),
  and the copy of a `<Ref>` was made before it was charged. The decoder now
  counts every value, property, type name and copy as it builds it, and
  stops at `DEFAULT_MAX_DECODED_SIZE` (1 GiB) for one `parse_clixml`
  document, or at `ReceiveLimits::max_pipeline_size` for a pipeline. A
  message the client reads for itself (a pipeline or pool state, a host
  call, a session key) is bounded by the same figure, on its own.
- **A message and a pipeline are bounded.** The reassembler buffered a
  message until its last fragment, however long (one fragment may announce
  4 GiB), and a pipeline held whatever the command returned: both grew until
  the process ran out of memory, which is an abort, not an error. They now
  end with `PsrpError::Fragment` or `PsrpError::Clixml` at the
  `ReceiveLimits`. A fragment that announces more than the limit leaves is
  refused on its header, and skipped as it arrives instead of buffered.
- **Reassembly is linear.** `Reassembler::feed` shifted its buffer once per
  fragment, so a chunk of 37 000 empty fragments took nine times longer than
  the same fragments fed one by one. It also kept the id of every message it
  ever completed.
- **A pipeline over WinRM starts from a clean reassembler.** Each one is
  read from a WS-Man command of its own, but the pool fed them all to one
  reassembler: a message cut short when a pipeline was abandoned stayed in
  it for the life of the pool and counted against the message limit, and
  what was left to skip of a fragment refused for its size would have been
  taken out of the next pipeline's stream. The pool now forgets what it
  holds half received when a transport that says so
  (`pipeline_has_its_own_stream`) starts a pipeline.
- **Repeated XML attributes are not checked one against all.** quick-xml
  checks each attribute name of a tag against the earlier ones, and a
  repeated name costs a scan of all of them: 20 000 names followed by
  20 000 copies of the last took seconds, 20 MB of them hours, inside one
  call that nothing can interrupt. The decoder reads the first attribute of
  the name it wants, as before, without the check.
- **The ids that `<Ref>`s point to are counted.** They were collected as
  text before anything was charged, from a document that may be nothing but
  `<Ref>`s: several times the size of the message, outside every limit.
  They are kept as hashes now, and charged like the copies they stand for,
  as are the ids those copies are kept under.
- **The server cannot make the client generate RSA keys without end.** Each
  `PublicKeyRequest` that found no exchange in flight generated a 2048-bit
  key pair, on the thread that drives the other tasks. A pool now refuses
  after 8 exchanges it started on its own account, and generates the pair on
  Tokio's blocking pool.
- **Empty Receives answered at once are paced.** `WinrmPsrpTransport` sent
  the next Receive immediately, for ever, to a server that answered each one
  with nothing. The third quick empty poll in a row is now followed by
  50 ms, doubling up to one second (the pace `winrm-rs` documents for
  callers of `Shell::receive_next`).
- **A failed open closes the shell.** When the handshake failed,
  `RunspacePool::open_*` returned the error and dropped the only handle on
  the shell, which stayed open on the server until its idle timeout and
  counted against the user's shell quota.
- **A command the client gives up on is stopped.** When a message did not
  decode, or passed a limit, the read returned the error and the command
  went on running on the server. The server is now asked to stop it first
  (not after a transport error: the signal would go down the transport that
  just failed). Best effort: the error of the read is returned whatever
  becomes of the signal, at most half a second later over WinRM, where a
  request that could not leave in that time is given up. Over WinRM a
  command that was writing output stops once that output is taken: the
  transport reads it, and drops it, for at most 5 s (closing the pool ends
  the command either way).
- **`get_command_metadata` reads its own pipeline only.** It took the
  output and the terminal state of any pipeline, so a message with another
  id, or a forged one, ended up in its result or ended it. It also follows
  the `ReceiveLimits` now.
- **Host answers waiting for a session key are bounded.** While the server
  withheld the key, each host call answered with a `SecureString` parked one
  more secret, without limit, and sending them took a time quadratic in
  their number. Past 64 waiting answers a call gets an error response.
- **Secrets a `PsHost` returns are wiped.** The plaintext of
  `read_line_as_secure_string` and `get_credential` stayed in memory after
  it was encrypted, in the answer parked for a session key, in a copy made
  to encrypt an object, and in the buffers of `encrypt_secure_string` /
  `decrypt_secure_string`; the unwrapped session key stayed on the stack.
  All are now zeroed once used, and `Debug` no longer prints a
  `SecureString`.

## [4.0.0] — 2026-11-01

`winrm-rs` 2.0.1 or later is now required. The `AuthMethod`,
`WinrmClient`, `WinrmConfig`, `WinrmCredentials` and `WinrmError` that
psrp-rs re-exports are the `winrm-rs` 2 types, so this is a major release,
and it carries the secure defaults of `winrm-rs` 2: HTTPS with the
certificate validated, environment proxies opt-in, Basic refused where it
would cross in clear by accident. A client-side timeout no longer makes
`recv_chunk` retry forever. Read *Upgrading from 3.x* first, then the
*Upgrading from 1.x* section of the [`winrm-rs` 2.0.0
changelog](https://github.com/muchiny/winrm-rs/blob/main/CHANGELOG.md).

### Upgrading from 3.x

- A crate that imports `winrm_rs` itself must depend on `winrm-rs = "2"`;
  with `"1"` it gets a second, distinct `WinrmClient` that
  `WinrmPsrpTransport::open` does not take. Code that only uses the
  `psrp_rs` re-exports needs no `winrm-rs` dependency for the common
  settings; `TlsProvider`, `ProxySessionAuth` and the builder's typestate
  markers still come from `winrm-rs` itself.
- `WinrmConfig::default()` is now HTTPS on port 5986 with the server
  certificate validated. A host with only the stock `Enable-PSRemoting`
  listener needs `WinrmConfig::http()` (the 3.x default: plain HTTP on
  5985), as a value or under `..WinrmConfig::http()` in a struct literal.
- `WinrmConfig::port` is an `Option<u16>`: write `Some(5985)`, or leave
  `None` (5986 with TLS, 5985 without) and read `effective_port()`. A
  struct literal on `..WinrmConfig::http()` that sets `use_tls: true` must
  set `port` too, or it keeps 5985.
- Proxies from the environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
  `NO_PROXY`) are read only by a client built with
  `WinrmClient::builder(config).credentials(creds).use_env_proxy(true).build()`;
  the operating system's proxy settings are never read. An explicit
  `WinrmConfig::proxy` is now a `SecretString`.
- Basic is refused where it would send the password and every SOAP body in
  clear by accident: over plain HTTP unless `encryption:
  EncryptionMode::Never` says so, and over HTTPS with
  `accept_invalid_certs`. Prefer NTLM, which works on the same stock
  listener and seals the messages, or Basic over HTTPS with a validated or
  pinned certificate. `EncryptionMode::Always` with Basic, Certificate or
  CredSSP is refused too. Each fails when the client is built
  (`WinrmError::AuthFailed`), where 3.x only warned.
- The host given to `WinrmPsrpTransport::open`, `WinrmPsrpTransport::reconnect`
  and `blocking::run_script` / `run_pipeline` must be bare and canonical: a
  host name, a dotted-quad IPv4 address, or a bracketed IPv6 literal in
  RFC 5952 form. A `host:port`, a URL, a `user@host` or a shortened IPv4
  form (`10.1`) now fails with `PsrpError::Winrm(WinrmError::AuthFailed)`
  before any request, where `winrm-rs` 1.x stripped or accepted it.
- `WinrmClient::new` no longer installs `ring` as the process-wide rustls
  provider. An application that built other rustls clients and relied on
  that side effect must install a provider itself; the WinRM client uses
  the provider the application installed, or a private `ring` one
  (`WinrmClientBuilder::tls_provider` chooses; its `TlsProvider` takes a
  direct `winrm-rs = "2"` dependency).
- `WinrmPsrpTransport::recv_chunk` returns the third `WinrmError::Timeout`
  in a row instead of retrying it (see Fixed).

### Added

- **More `winrm-rs` types are re-exported**: `WinrmClientBuilder`,
  `EncryptionMode` and `SecretString`, next to the five already there.
  They are what the common `winrm-rs` 2 settings need: the builder for
  `use_env_proxy`, `platform_roots`, `add_root_certificates_pem` and
  `pin_server_certificate_sha256`, `EncryptionMode` for Basic over HTTP,
  `SecretString` for `WinrmConfig::proxy`.
- **`SshConfig::with_ack_timeout`** sets how long to wait for `pwsh` to
  acknowledge a request over SSH (default 60 s, as before). `pwsh`
  acknowledges the runspace pool's first message only once the pool is
  built, which a heavy session configuration, an antivirus scan on a cold
  start or an overloaded host can delay past 60 s; the error for that
  request now names the setting. A zero timeout is refused by
  `SshPsrpTransport::connect`.

### Changed

- **`winrm-rs` requirement raised to `"2.0.1"`** (from `"1.3.0"`). Besides
  the defaults listed under *Upgrading from 3.x*, psrp-rs users inherit
  from `winrm-rs` 2: SOAP bodies are no longer traced by default (they can
  hold `SecureString` and `PSCredential` fragments; `log_soap_bodies(true)`
  on the builder restores them, under the target `winrm_rs::wire`), NTLM
  over plain HTTP logs a WARN (target `winrm_rs::ntlm_over_http`), and the
  sealed-connection race noted under *Known* in 3.0.0 is fixed. See the
  `winrm-rs` 2.0.0 changelog for the full list; psrp-rs uses none of the
  file-transfer or `run_powershell` changes.
- **`sha1` 0.10 and `rsa`'s `sha1` feature are gone from the dependency
  tree.** The session-key exchange has been RSAES-PKCS1-v1_5 since 3.0.0,
  which takes no hash, so `psrp-rs` no longer needed them. The tree also
  loses `block-buffer` 0.10 and `cpufeatures` 0.2. No API or behaviour
  change; the `ssh` feature keeps `sha1` 0.11 for hashed `known_hosts`
  entries.
- **The library code is held to the restriction lints.** `Cargo.toml` sets
  `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`,
  `indexing_slicing`, `arithmetic_side_effects` and `as_conversions` to
  `warn`, and CI denies warnings, so a hidden panic or a silent overflow or
  truncation in library code fails the build. The parsers of server input
  (fragment and message headers, CLIXML, the session-key blob, the
  SecureString padding, `known_hosts`) now read by checked slices and
  conversions; the two exceptions are `#[expect]`ed with the invariant that
  makes them safe. No API change, and the bytes on the wire are unchanged.
- **`russh` 0.65** (from 0.64), under the `ssh` feature, for its client-side
  fixes against a hostile server: unbounded `EXT_INFO` messages
  (GHSA-4p9f-7p9m-5vfg), a zero maximum packet size that stalled the channel
  (GHSA-fw5c-8223-6h42), nested host certificates that exhausted the stack
  (GHSA-3hm4-p7h4-rvwp). No psrp-rs API exposes a `russh` type, so nothing
  changes for callers.

### Fixed

- **The crate's `repository` and `homepage` name the right GitHub
  account.** They pointed at `github.com/muchini/psrp-rs`, an account that
  has nothing to do with this project, so the links on crates.io and docs.rs
  led to someone else's namespace; they now point at
  `github.com/muchiny/psrp-rs`. The pages of the versions already published
  keep the old link.
- **`blocking::run_script`, `run_pipeline` and `run_script_ssh` no longer
  panic when the Tokio runtime cannot be built** (threads or file
  descriptors exhausted): they return `PsrpError::Protocol`, and the next
  call tries again.
- **`BufferedHost` survives a panic in a thread that held its lock.** A
  poisoned lock made every later `lines`, `warnings` or `errors` call panic;
  the recorded output is now read as it was.
- **Counters that only overflow after 2³² or 2⁶⁴ steps no longer panic in
  debug builds or wrap in release.** A fragment id past `u64::MAX` is a
  `PsrpError::Fragment`, an exhausted object id a `PsrpError::Protocol`, and
  `RefIdAllocator::next` stays at `u32::MAX`. None is reachable in practice.
- **`recv_chunk` no longer retries a client-side timeout forever.**
  `WinrmPsrpTransport::recv_chunk` read every `WinrmError::Timeout` as an
  empty long poll and asked again, with no limit. `winrm-rs` raises it when
  the request budget (`operation_timeout_secs` plus 10 s) runs out: from 2.0
  also during an authentication handshake and while waiting for a Kerberos
  KDC, so an unreachable KDC or a handshake that never completes made
  `RunspacePool` calls and `blocking::run_script` hang. The third
  `Timeout` in a row is now returned as `PsrpError::Winrm`, after at most
  3 × (`operation_timeout_secs` + 10 s), 210 s with the defaults; the first
  two are logged at WARN. Any answer from the server, an empty long poll
  included, starts the count over, and the server's own long-poll timeout
  (`w:TimedOut`) is still retried without limit. A client that runs more
  long polls at once against one host than winrm-rs has connection slots
  for (32 per host, 128 per client) can now see a slot wait fail after that
  time, where it used to wait.
- **Cancelling a pipeline over WinRM no longer loses the server's reply.** A
  WS-Man Receive is a long poll, and dropping it (which `run_with_cancel`
  does when the token fires) closes the connection and discards whatever
  the server had produced for it. `WinrmPsrpTransport` now keeps the Receive
  in flight and resumes it on the next read, so a cancelled `recv_chunk`
  loses nothing. Once the stop signal has been accepted, the server deletes
  the command and answers that Receive with `InvalidSelectors` instead of a
  final `Stopped` (the same fault also means "the shell is gone", which the
  next command then reports); it is now read as the end of the stop, and
  `run_with_cancel` returns `Cancelled` with the pool usable, instead of a
  SOAP error. The stop signal itself needed `winrm-rs` 1.4.1 (1.4.0 and
  earlier addressed a PSRP shell with the `cmd` `ResourceURI` and code, so
  the server refused it, #35); the `winrm-rs` 2 requirement includes it.
- **The value of a .NET enum is no longer dropped.** PowerShell writes an
  enum as an `<Obj>` with its type names, a `<ToString>` and the number as
  a nameless child (`<I32>1</I32>`); the decoder skipped that child, so every
  enum in a result (`[DayOfWeek]::Friday`, a `PriorityClass`, the
  `CommandOrigin` of an `InvocationInfo`) arrived as an object with no value.
  The number is now under the `_value` property, as a bare `<LST>` or
  `<DCT>` already was. The method id of a host call is an enum, so a host
  call whose `mi` came this way failed with `host call: missing mi`; it is
  read from `_value` now.
- **`PipelineFailed` says why the pipeline failed.** A terminating error
  (`throw`, a cmdlet run with `-ErrorAction Stop`, `1/0`) is reported in the
  `PipelineState` message, which was never read, so the error was always
  "unknown error". It now carries the exception message the server
  attached. When the error stream also held `ErrorRecord`s, their text was
  a dump of the whole record several KiB long; it is now the exception
  message. What the server wrote is escaped (control and bidi characters)
  and bounded: 1024 characters per error, at most 8 errors quoted and the
  rest counted, and the same goes for the text of every CLIXML parse error,
  which can quote the document.
- **`RunspacePoolStateMachine::open` is accepted from `BeforeOpen` only.**
  It refused a closed or broken pool, but from `Closing`, `Opened` or
  `Disconnected` it reset the machine to `NegotiationSent` and sent the
  handshake again, so `close` then `open` let the server drive the pool back
  to `Opened`. PowerShell refuses it too (`CannotOpenAgain`). `RunspacePool`
  was not affected (it opens a fresh machine); only code driving the public
  state machine directly was.
- **Base64 is read the way .NET reads it, and malformed input is refused.**
  The decoder behind `<BA>`, the public key, the encrypted session key and
  the SSH `<Data>` packets cut the text at the first `=`, accepted a missing
  or incomplete padding, a length that is not a multiple of four and any
  Unicode whitespace, so `AA==!!junk` and `Zg` decoded to `[0]` and `[102]`
  where `Convert.FromBase64String` throws. It now accepts exactly what .NET
  does: only space, tab, CR and LF are skipped, the length is a multiple of
  four, and at most two `=` close the text. A payload that PowerShell would
  refuse is an error instead of being silently truncated; PowerShell writes
  canonical base64, so nothing it sends changes.
- **A `SecureString` answered to a host call is encrypted, never sent as
  plaintext.** What a `PsHost` returns for `Read-Host -AsSecureString` or
  `Get-Credential` crossed the wire as `<SS>plaintext</SS>`, which
  PowerShell cannot decrypt, and the password travelled in clear at the PSRP
  layer. The host still returns the plaintext; the pool now encrypts it with
  the session key (AES-256-CBC, base64, as `encrypt_secure_string`). With no
  key yet it starts the key exchange itself and sends the answer when the
  key arrives (or answers the host call with an error if the key cannot be
  taken), and it answers the server's `PublicKeyRequest`, which used to be
  ignored. The `EncryptedSessionKey` is now taken
  by whichever call reads it, not only by `request_session_key`, so a key
  that arrives while a pipeline runs is no longer lost. Host calls still
  waiting for a key are not carried over `disconnect`/`reconnect`. Not yet
  reachable against PowerShell: psrp-rs declares a null host and its
  host-method ids do not match PowerShell's, so a real server does not make
  these calls yet (tracked in #52); the encryption and the key handling are
  tested against the mock transport.

## [3.1.0] — 2026-10-23

Eight defects of the CLIXML codec and the session-key exchange, each found
by comparing psrp-rs with PowerShell's own serializer (most of them live,
on Windows Server 2025 and pwsh 7.6.7). Some change what goes on the wire:
a carriage return is now escaped, a script block is `<SBK>`, and a
SecureString is encrypted with a zero IV and no prefix, so a SecureString
ciphertext written by 3.0.0 or earlier no longer decrypts correctly.

### Fixed

- **A `[char]` that is half of a surrogate pair no longer fails the whole
  pipeline.** PowerShell sends a `[char]` as its UTF-16 unit, so
  `"😀".ToCharArray()` is `<C>55357</C><C>56832</C>`; the decoder rejected a
  surrogate and the error discarded everything collected so far. Each one is
  now `PsValue::Char('\u{FFFD}')`. In the other direction a `PsValue::Char`
  outside the Basic Multilingual Plane was written as `<C>128512</C>`, which
  PowerShell refuses (the whole message fails); it is now written as
  U+FFFD. A `<C>` above 65535, which only older psrp-rs wrote, is still read
  as that character. `PsValue::Char` keeps its type; use a string to carry
  text.
- **`RunspacePool::request_session_key` no longer waits forever when the
  server breaks the pool.** The exchange skipped every message except
  `EncryptedSessionKey`, including a `RunspacePoolState` saying `Broken` or
  `Closed`, so a server that rejected the key left the call polling (about
  40 s, then a timeout, over WinRM). It now fails at once with a
  `PsrpError::Protocol`, and the terminal-state error, here and when a
  server breaks a pool that is opening, carries the server's reason (the
  exception message of the state message's error record), truncated to 1024
  characters with control and bidi characters escaped. There is still no
  timeout on the exchange: over WinRM a receive cannot be cancelled safely,
  so close the pool after giving up on it.
- **A carriage return in a string sent to PowerShell is no longer turned
  into a line feed.** PowerShell's XML reader normalises line endings in
  element text, so `"a\r\nb"` arrived as `"a\nb"`. The encoder now writes
  a CR in element text as `_x000D_`, as PowerShell's own serializer does
  (tab and line feed stay literal in text). A script read from a CRLF file
  now reaches PowerShell with its CRs, and each CR costs 7 bytes more on
  the wire.
- **Characters outside the Basic Multilingual Plane come back as one
  character.** PowerShell writes them as two escapes of their UTF-16
  surrogates (`_xD83D__xDE00_` for an emoji); the decoder left that text
  literal. A pair now decodes to the character, and a lone surrogate to
  U+FFFD.
- **Script blocks use the tag PowerShell uses, `<SBK>`.** psrp-rs wrote and
  read `<SCT>`, which PowerShell does not know: a script block in a server's
  output was dropped without any error (a property missing, a list item
  gone, shifting the ones after it), and one sent to a server made it
  reject the whole message. It now writes `<SBK>` and reads both tags. The
  server receives the body as a plain string (remoting never turns it back
  into a script block), so a `[scriptblock]` parameter needs
  `[scriptblock]::Create($s)`.
- **An empty string or script block written self-closed is no longer
  lost.** PowerShell normally writes an empty value as `<S N="x" />`; in an
  object's properties it was dropped (so `get("x")` was `None`) and in a
  dictionary it was read as `Null`. It is now an empty string.
- **SecureStrings use PowerShell's zero IV.** `encrypt_secure_string` put a
  random IV in front of the ciphertext and `decrypt_secure_string` took the
  first 16 bytes for the IV, but PowerShell uses a zero IV and no prefix: a
  server decrypting our SecureString got 8 garbage characters before the
  text, and we lost the first 8 characters of the server's (a one-block
  secret was rejected as malformed). Both directions now match PowerShell
  (checked live against pwsh 7.6.7 over SSH and Windows PowerShell 5.1 over
  WinRM). The ciphertext is now deterministic for a given session key, as
  the protocol requires, and a ciphertext written by an older psrp-rs (with
  its IV prefix) no longer decrypts correctly. The codec still does not
  encrypt a `PsValue::SecureString` by itself, and the SecureStrings that a
  `PsHost` answers to `Read-Host -AsSecureString` and `Get-Credential` still
  travel in clear (tracked in #36).
- **A repeated object is no longer lost from a list or a dictionary.**
  PowerShell writes the second occurrence of an object in one graph
  (`@($o, $o)`, `@{a=$o; b=$o}`) as a self-closed `<Ref RefId="…" />`. The
  decoder dropped it from a list, so the items after it moved up, and read
  it as `Null` in a dictionary. It is now resolved wherever it appears (list
  item, dictionary key or value, property, top level). A reference to an
  object that is not decoded yet (dangling, or back to an object still being
  built) is `Null` in its place, as it already was in a property. The copies
  a document may make are bounded, by a budget that grows with its size: a
  server could chain objects that each hold two references to the previous
  one, and ~1 KiB of XML expanded to 2^n values and aborted the process out
  of memory (properties already took that path). Going over the budget, or
  a reference that would nest deeper than `MAX_NESTING_DEPTH`, is now a
  parse error. Only objects that a `<Ref>` points to are kept for it.

## [3.0.0] — 2026-10-23

SSH host-key checks now follow OpenSSH: several `known_hosts` lines that
OpenSSH applies, revocations among them, were ignored. The SSH password
and key passphrase are kept in `SecretString`s, which breaks code that
builds `SshAuth` from a `String`; `ClientSessionKey::public_blob_hex` is
deprecated. The SSH transport did not work against PowerShell: it wrote raw
PSRP fragments to the `powershell` subsystem, which `pwsh -sshs` does not
read that way. It now speaks PowerShell's out-of-process protocol. The
`SecureString` session-key exchange used hex and RSA-OAEP where MS-PSRP
specifies base64 and RSAES-PKCS1-v1_5; it now follows the specification.
`winrm-rs` 1.3.0 or later is now required.

### Upgrading from 2.x

- `SshAuth::Password` and `SshAuth::PrivateKey::passphrase` take a
  `SecretString`: pass a `String` with `.into()` (a `&str` literal with
  `.into()` already compiles), and read one back with `expose_secret()`
  (`ExposeSecret` is re-exported from `psrp_rs::ssh`).
- `SshPsrpTransport::connect` refuses a host ssh(1) refuses (see
  Security), before any network access.
- The SSH server needs PowerShell 7 or later and a
  `Subsystem powershell <path without space>/pwsh -sshs -NoLogo` line in
  `sshd_config` (on Windows, the short 8.3 path); see the `psrp_rs::ssh`
  documentation.
- `ClientSessionKey::public_blob_hex` is deprecated: use
  `public_blob_base64`. `ClientSessionKey::decrypt_session_key` now takes
  the base64-decoded `SIMPLEBLOB` of the `EncryptedSessionKey` message,
  not a bare RSA ciphertext. `RunspacePool::request_session_key` needs no
  change.
- A hand-written `[host]:22` line in `known_hosts` no longer matches;
  write `host`.
- Through `winrm-rs` 1.3: NTLM over HTTP now seals every message and
  fails closed (`WinrmError::Ntlm`, the pool has to be reopened), and
  Kerberos under `EncryptionMode::Auto` seals over HTTP (a realm with RC4
  keys only needs `EncryptionMode::Never`).
- A `PsrpTransport` that wraps or forwards to another one must forward the
  new `send_pipeline_fragment` too: its default goes through
  `send_fragment`, to the pool, so around `SshPsrpTransport` every pipeline
  message would go out on `Guid.Empty`.

### Changed

- **`winrm-rs` requirement raised to `"1.3.0"`** (from `"1.2.2"`). Under
  1.2.x, NTLM message sealing never worked: with the default
  `EncryptionMode::Auto` over HTTP, the first SOAP body rode on the
  handshake in plaintext and every later one, refused by the server once
  sealed, was re-sent in plaintext. 1.3.0 seals every request and fails
  closed. It also builds TLS on `ring` only, so `aws-lc-sys` and its CMake
  build are gone from the tree. No `psrp-rs` code changed; the PSRP shell
  calls (`open_psrp_shell`, `reconnect_shell`, the SOAP envelopes) are
  identical. What callers can see through `psrp-rs` (the `winrm-rs` 1.3.0
  changelog has the full list):
  - an HTTP 401 or an unsealed answer to a sealed NTLM request is
    `WinrmError::Ntlm`; the request is not re-sent and the pool has to be
    reopened;
  - with the `winrm-rs` `kerberos` feature, `EncryptionMode::Auto` now seals
    over HTTP; a realm that only has RC4 keys needs `EncryptionMode::Never`;
  - `AuthMethod::Certificate` with `use_tls = false` fails when the
    `WinrmClient` is built;
  - a response body over `4 * max(max_envelope_size, 512 KiB)` (2 MiB by
    default) is `SoapError::ParseError`.
- **`russh` 0.63 → 0.64** (`ssh` feature), built with
  `default-features = false, features = ["ring", "rsa", "flate2"]`: the
  features of russh's default set, with `ring` in place of `aws-lc-rs`, so
  the `ssh` feature brings no `aws-lc-sys` either. **`hmac` 0.12 → 0.13**;
  the HMAC-SHA1 of hashed `known_hosts` entries now runs on `sha1` 0.11
  (renamed `sha1_hmac` in `Cargo.toml`). No API change. The `sha1` 0.10
  dependency and the `sha1` feature of `rsa` were only there for the
  RSA-OAEP session-key exchange; that exchange is RSAES-PKCS1-v1_5 now
  (see Fixed), no code in `psrp-rs` uses either any more, and a follow-up
  will remove them.
- **`PsrpTransport::send_pipeline_fragment`** is a new method, with a
  default implementation that forwards to `send_fragment`: existing
  implementations compile and behave as before. The runspace pool calls it
  for every message addressed to a pipeline, passing the pipeline id, so a
  transport that multiplexes by pipeline (the SSH one) can route it.
- **`ClientSessionKey::decrypt_session_key`** unwraps the RSA block with a
  blinded operation, and reports every failure after the `SIMPLEBLOB`
  checks (bad padding, wrong key length) with the one message
  `session key unwrap failed`, so the error does not tell a padding
  failure from a length failure.
- **`RunspacePool::close` over SSH returns the error when the session had
  already broken** (the server died, an acknowledgement timed out), where
  it used to return `Ok`. The SSH channel and connection are torn down
  either way.
- **Over SSH, a request abandoned mid-write or between two `<Data>` lines
  breaks the session.** A future dropped (by a timeout or `select!`) while
  a line was being written, or before the last `<Data>` line of a message
  above 32 KiB was acknowledged, could leave a partial line or a partial
  PSRP fragment on the server: the next operation now fails with a
  protocol error and writes nothing, and the pool has to be reopened.
  `signal_stop` after such a drop (as `Pipeline::run_with_cancel` sends
  it) may then report that protocol error instead of `Cancelled`.

### Added

- `ClientSessionKey::public_blob` (the raw `PUBLICKEYBLOB` bytes) and
  `ClientSessionKey::public_blob_base64` (the `PublicKey` text MS-PSRP
  2.2.2.3 sends).
- The `out_of_proc_lines` fuzz target (seventeen targets now) for the
  line codec of the out-of-process protocol, with a seed corpus and a
  dictionary.

### Fixed

- **The SSH transport did not work against PowerShell.** It wrote raw PSRP
  fragments to the `powershell` subsystem, while `pwsh -sshs` speaks the
  out-of-process protocol: one XML element per line, PSRP fragments
  base64-encoded in `<Data>` lines. The transport now speaks it, with an
  acknowledgement awaited for every packet before the next is sent and a
  `<Command/>` for each pipeline. Checked against Windows Server 2025 with
  PowerShell 7.6.7.
- **`signal_stop` over SSH stops the pipeline.** It used to log a warning
  and do nothing; it now sends `<Signal/>`.
- **A closed SSH channel or a dead `pwsh` is an error, not a hang.** The
  error carries the message the server wrote
  (`__NamedPipeError__:<message>`) when there is one.
- **`SshPsrpTransport::connect` reports a refused subsystem** ("SSH server
  refused the 'powershell' subsystem"), and a channel closed before the
  subsystem started, as errors; it did not wait for the server's reply.
- **`get_command_metadata` works over SSH.**
- **The `SecureString` session-key exchange never completed against a real
  server.** `RunspacePool::request_session_key` sent the public key as hex
  and expected the session key as hex wrapped with RSA-OAEP. MS-PSRP
  (2.2.2.3 and 2.2.2.4) specifies base64 in both directions, and the
  server's answer is a CryptoAPI `SIMPLEBLOB` (a 12-byte header and the
  AES key under RSAES-PKCS1-v1_5, little-endian). A real server answered
  `Invalid public key data.` over SSH, and the WinRM call timed out. The
  exchange now follows the specification and works over SSH and WinRM.
- **A broken or closed runspace pool could be brought back to `Opened`.**
  `RunspacePoolStateMachine::close` overwrote a terminal `Broken` or
  `Closed` state with `Closing`, so a later `open` restarted the handshake
  and a server message could reopen the pool. `close` now leaves a terminal
  pool untouched and sends no `CloseRunspacePool`.
  Found by the nightly `runspace_state_machine` fuzz run.
- **The CLIXML encoder corrupted some strings on the wire.** It left a `_`
  literal unless a complete `_xHHHH_` followed, but the escape it wrote for
  the next character could itself complete a false sequence: a property
  name `_x0041` followed by a carriage return arrived as `"Ax000D_"`, and a
  literal `_X0041_` arrived as `"A"` on a real PowerShell server. Every `_`
  followed by `x` or `X` is now written `_x005F_`, which is exactly what
  PowerShell's own serializer does (`InternalSerializer.EncodeString`), so
  text such as `$my_xml` is sent as `$my_x005F_xml`. Found by the nightly
  `clixml_roundtrip` fuzz run.

### Security

- **`known_hosts` lookups did not follow OpenSSH, and most of the
  differences let a revoked key through** (`ssh` feature,
  `HostKeyPolicy::KnownHosts`). ssh(1) looks a host up under one name (the
  host as `ssh -G` prints it on port 22, `[host]:port` on any other port),
  matches every pattern, plain or hashed, against that name, and compares
  keys without their comment. `psrp-rs` instead:
  - compared keys with their comment, so a line copied from a `.pub` file
    (`@revoked * KEY user@host`) revoked nothing, and a trusted line with a
    comment trusted nothing;
  - skipped as malformed any line whose fields were separated by a tab,
    several spaces or leading spaces, `@revoked` lines included;
  - compared hashed entries (`|1|salt|hash`, what `ssh-keygen -H` and
    `HashKnownHosts yes` write) with the bare host name whatever the port:
    an entry recorded for port 22 was trusted on every port of the host,
    one recorded for another port never matched, and an `@revoked` hashed
    line for another port was never applied;
  - matched a pattern without a port on port 22 only, so `@revoked * KEY`
    (the sshd(8) example) revoked nothing on any other port, and
    `[host]:*` never matched;
  - hashed the host name as given, so `Host.Example.COM` missed the hashed
    entries for `host.example.com`, `@revoked` lines included, while plain
    patterns ignored case;
  - looked numeric addresses up as written, so a connection to `127.1` or
    `2001:db8:0:0::1` missed `@revoked 127.0.0.1` or `@revoked 2001:db8::1`
    (now canonical, `inet_aton` forms included: `0x7f.1`, `017.0.0.1`);
  - honoured a hashed entry whose salt is not 20 bytes, a line OpenSSH
    refuses.

  Lookups now follow OpenSSH 10.0, checked against lines produced by
  `ssh-keygen -H` and the host names `ssh -G` prints. One visible
  tightening: a hand-written `[host]:22` entry no longer matches, since
  ssh(1) never looks that name up; write `host` instead. Two differences
  remain, on purpose: nothing is retried under the bare name when no entry
  matches `[host]:port` (ssh(1) does in some setups; refusing is the safe
  side), and a pattern of 1023 bytes or more is honoured (OpenSSH ignores
  the whole line, `@revoked` included). The `known_hosts_match` fuzz
  target now drives the whole lookup, with keys stripped of their comment
  as a server presents them, and asserts that `@revoked * KEY comment`
  revokes the key for any host and port and that the verdict depends
  neither on the case of the host name nor on how fields are spaced. The
  comment and spacing assertions were checked the other way round: each
  fails within a minute once its fix is undone.
- **`SshPsrpTransport::connect` refuses a host ssh(1) refuses**: empty,
  starting with `-`, or holding whitespace, a control character or one of
  ``'`"$\;&<>|(){},`` (what `ssh -G` reports as "hostname contains invalid
  characters"). Such a host used to reach the resolver and the logs, where
  a newline in it could forge a log line, and a `known_hosts` lookup,
  where `,` is the list separator.
- **Breaking: `SshAuth` keeps the SSH password and key passphrase in
  `SecretString`s.** `SshAuth::Password` and
  `SshAuth::PrivateKey::passphrase` now hold a `SecretString` (from
  `secrecy` 0.10, as in `winrm-rs`'s credentials, and re-exported with
  `ExposeSecret` as `psrp_rs::ssh::{SecretString, ExposeSecret}`) instead
  of a `String`. The copy each `SshAuth` and each of its clones holds is
  zeroized when dropped; before, every copy stayed in freed memory. Not
  covered: the value the caller builds it from (converting a `String` with
  spare capacity reallocates it and leaves the old buffer as it was), and
  the copies russh's key loader makes; russh wipes the copy of the
  password it sends. `SshAuth::Password("…".into())` still compiles; a
  `String` now takes `.into()`, and reading a secret back takes
  `expose_secret()`.
- **`SshAuth`'s `Debug` printed the password and the key passphrase**, and
  so did `SshConfig`'s, which derives `Debug`: logging a configuration with
  `{:?}` leaked the secret. Both now show `<redacted>`; the key path is
  still printed.
- **The SSH transport bounds what a hostile server can cost.** A line
  trickled in one byte per packet, an element with ~100k attributes or a
  flood of one-byte `<Data>` lines costs linear CPU and bounded memory;
  `connect` buffers at most 1 MiB of output before the subsystem reply,
  then fails with "SSH server sent unexpected output before the subsystem
  replied"; and the text the server controls (its `__NamedPipeError__:`
  message, sshd's stderr in the debug log, a host certificate's key id in
  a warning) is truncated, its control and bidi characters escaped.

### Known

- `psrp_rs::blocking` drives the pool on a current-thread Tokio runtime.
  `winrm-rs` 1.3.0 documents a race on its dedicated sealed connections
  (NTLM or Kerberos over HTTP, measured against a server with
  `AllowUnencrypted = false`) that it mitigates on such a runtime but does
  not close. When it hits, the call fails with an HTTP 401 error; the
  request is never re-sent in plaintext. Not reproduced with `psrp-rs`.

## [2.0.2] — 2026-09-04

Disconnect/reconnect now works against a live server. It never did before —
the path was only ever exercised by `MockTransport`. Requires `winrm-rs`
1.2.2, which makes the underlying WinRM shell disconnectable.

### Fixed

- **Reconnect replayed the PSRP handshake and then timed out.**
  `DisconnectedPool::reconnect` re-sent `SessionCapability` +
  `ConnectRunspacePool` and waited for a fresh `RunspacePoolState=Opened`,
  but after an existing-client WSMan `Reconnect` — same `SessionId`, so the
  server keeps the runspace `Opened` — there was nothing more for the server
  to send, and the follow-up Receive died with `w:TimedOut`. Reconnect now
  resumes straight to `Opened` with no PSRP message, matching pypsrp's
  `_connect_existing_client`. The state machine only resumes a genuinely
  resumable pool (`BeforeOpen` or `Disconnected`); a fuzz run caught the
  first cut resurrecting a closed pool into `Opened`, so the guard is now
  explicit. Verified live on Server 2025: open, run, disconnect, reconnect,
  run again, close. (`src/runspace/pool.rs`, `src/runspace/state.rs`)

## [2.0.1] — 2026-09-04

A shell-lifecycle leak, found by running the crate against live Windows
hosts — Server 2012 R2 and Server 2025 — rather than by reading it. It pairs
with the two leaks fixed in `winrm-rs` 1.2.1, which this release now
requires: without that one, closing a PSRP pool addressed the Delete to the
`cmd` plugin, the server answered `InvalidSelectors: the shell was not
found`, and the runspace kept running.

### Fixed

- **A failed `RunspacePool::disconnect` abandoned the runspace.**
  `disconnect` takes `self`, so an error from the transport destroyed the
  pool — and with it the caller's only handle to a runspace that was still
  live on the server. The WinRS PowerShell plugin rejects Disconnect on both
  Server 2012 R2 and Server 2025, so every attempt leaked one runspace
  against `MaxShellsPerUser` (30 by default), after which every new pool
  failed to open with `InternalError`. The shell is now closed through the
  transport before the original error is surfaced.
  (`src/runspace/pool.rs`)

### Changed

- **`winrm-rs` requirement raised to `"1.2.1"`** (from `"1.2"`). 1.2.1 is
  what makes `Shell::close` address Delete under the shell's own
  ResourceURI, which is the other half of the leak above.

### Known

- `live_disconnect_reconnect_pool` still exercises nothing on a real server.
  Server 2025 refuses the Disconnect with `This WinRS shell instance does not
  support disconnect and reconnect operations because it was created by an
  older WinRS client`, so the shells created through `WinrmPsrpTransport` are
  not marked disconnect-capable on any Windows tested. The whole
  disconnect/reconnect path remains covered by `MockTransport` only.

## [2.0.0] — 2026-09-03

Also ships everything listed under [1.1.0](#110--2026-06-03), which was
**never released** — it was only ever a version number in `Cargo.toml`,
with no tag and nothing published. 1.0.0 was the last release, so
upgrading from it picks up the SSH transport and host-key verification
as well as everything below.

### Breaking changes

- **`SshConfig` is now `#[non_exhaustive]`, and gains a builder**
  (`ssh` feature). The 1.1.0 work added a `host_key_policy` field to a
  struct that could be built with an exhaustive literal, which
  `cargo semver-checks` correctly flags as a major-version break. Rather
  than repeat that on the next field, the struct is now non-exhaustive —
  which means a struct expression from another crate is rejected
  outright, *including* `..SshConfig::default()`. Construct one with
  `SshConfig::new(host, username, auth)` plus `with_port`,
  `with_subsystem`, `with_connect_timeout` and `with_host_key_policy`:

  ```rust
  // before
  SshConfig { host: "h".into(), port: 2222, username: "u".into(),
              auth: SshAuth::Agent, ..Default::default() }
  // after
  SshConfig::new("h", "u", SshAuth::Agent).with_port(2222)
  ```

  The fields stay public, so an existing value can still be read and
  mutated in place.
- **MSRV raised to 1.98** (from 1.94).
- **`winrm-rs` requirement raised to `"1.2"`** (from `"1.0"`), so the
  fixed SOAP envelope builder cannot be resolved away. See below.

### Security

- **Remote denial of service in the CLIXML parser.** `parse_clixml` is
  recursive and the document comes from the remote host; with no depth
  limit, roughly 10 KiB of nested `<Obj><MS>` overflowed the stack and
  **aborted the process** (a stack overflow is not a catchable panic, so
  `#![forbid(unsafe_code)]` offered no protection). Nesting is now capped
  by the new public constant `MAX_NESTING_DEPTH` (64) and an over-deep
  document returns a structured error. Found by fuzzing.
- **Denial of service in SSH host-key verification.** The `known_hosts`
  glob matcher was recursive and explored every way of distributing the
  hostname across `*` wildcards, so a pattern such as `*a*a*a*a*b`
  against a long hostname hung the trust decision itself. Replaced with
  an iterative single-backtrack matcher: `O(n*m)`, no recursion, same
  semantics. Found by the `known_hosts_match` fuzz target.
- OpenSSH host **certificates** are now refused under every
  `HostKeyPolicy` except `AcceptAny`, since the crate carries no CA
  trust store. (russh 0.63 started surfacing them.)
- **A closed or broken runspace pool could be re-opened by the client.**
  `RunspacePoolStateMachine::open` / `connect` overwrote the state
  unconditionally, so a terminal machine could be driven back through
  the handshake into `Opened` — the very resurrection
  `is_legal_server_transition` already refused on the server side. Both
  now refuse once the machine is terminal, exposed as `is_terminal()`.
  Found by the `runspace_state_machine` fuzz target.

### Fixed

- **CLIXML attribute values were never XML-unescaped.** A property name
  containing `&`, `<`, `>`, `"` or `'` came back still escaped, and the
  encoder escaped it again on the next hop, so `&lt;` grew into
  `&amp;lt;` and onwards without bound. Attribute values are now
  normalised and `_xHHHH_`-decoded, mirroring the encoder exactly.
- **Tabs, CRs and LFs inside a property name were folded to spaces** by
  XML attribute-value normalisation. The encoder now emits them as
  `_xHHHH_` in attribute position (element text is unaffected).
- **A list or dictionary stored under the synthetic `_value` property
  did not round-trip.** The encoder wrote `<Obj><Obj><LST/></Obj></Obj>`;
  the decoder skips the inner `<Obj>` as an unknown element, silently
  dropping the container. The bare `<LST>` / `<DCT>` is now emitted.

### Added

- **Sixteen fuzz targets** (up from three), in five layers: raw wire
  decoders, structure-aware round-trips, the typed record/metadata/host
  decoders, the runspace state machine and the real async pool over a
  mock transport, and the small hand-rolled codecs. Beyond panic-freedom
  they assert protocol properties — reassembly is independent of byte
  chunking, the .NET mixed-endian GUIDs survive the header, the CLIXML
  codec reaches a fixed point, a closed or broken pool never returns to
  `Opened`, and the wrong session key never yields the right plaintext.
- Fuzzing infrastructure: `Arbitrary` value generators and round-trip
  semantics in `fuzz/src/lib.rs`, libFuzzer dictionaries for CLIXML /
  PSRP / `known_hosts`, a version-controlled seed corpus under
  `fuzz/seeds/`, a rewritten `fuzz/run.sh` (target auto-discovery,
  dictionaries, corpus seeding, `smoke` / `cmin` / `list` modes) and a
  new `fuzz/coverage.sh`.
- `MAX_NESTING_DEPTH` is re-exported at the crate root.
- GitHub Actions: a `CI` workflow (test matrix over the feature flags,
  fmt/clippy/docs, an **MSRV job that builds with exactly the declared
  `rust-version`**, and `cargo-deny`) and a `Fuzz` workflow (target build
  + seed-freshness check, a 60s smoke pass per target on pull requests,
  and a nightly 15-minute deep run with a persistent corpus cache).
- `deny.toml`, documenting why RUSTSEC-2023-0071 (`rsa`, no fixed
  release upstream) is accepted and what the exposure actually is.

### Changed

- **MSRV raised to 1.98** (`rust-version = "1.98"`), plus a
  `rust-toolchain.toml` pinning the `stable` channel with `clippy` and
  `rustfmt` for day-to-day work.
- **`quick-xml` 0.41 → 0.42.** The 0.42 event API is `str`-based instead
  of `[u8]`-based: `QName::as_ref`, `Attribute::key`/`value`,
  `BytesText`, `BytesCData` and `BytesRef` all yield `str` now.
  `clixml/decode.rs` was ported accordingly — behaviour is unchanged.
- **`russh` 0.62 → 0.63** (`ssh` feature). `Handler::check_server_key`
  now receives a `PublicKeyOrCertificate`. OpenSSH host *certificates*
  are refused (fail-closed) under every policy except
  `HostKeyPolicy::AcceptAny`, because the crate has no CA trust store.
- **`winrm-rs` 1.1.2 → 1.2.0, and the requirement raised from `"1.0"` to
  `"1.2"`.** 1.2.0 fixes an XML injection in the SOAP `ResourceURI`
  header and raises its own MSRV to 1.98 to match ours. `psrp-rs` passes
  a constant resource URI, so its own API does not reach the injection,
  but every request it makes goes through that envelope builder — and
  leaving the requirement at `"1.0"` would let a consumer resolve the
  unfixed version. Also pulls in `base64` 0.23.
- Routine bumps: `tokio` 1.53, `tokio-util` 0.7.19, `uuid` 1.26,
  `thiserror` 2.0.20, `indexmap` 2.14.1, `serde` 1.0.229, `aes` 0.9.3,
  `async-trait` 0.1.92.
- `hmac`, `rand` and `sha1` deliberately stay on the pre-`digest 0.11`
  generation (0.12 / 0.8 / 0.10): `rsa` 0.9 — the only stable release —
  pins `digest 0.10` and `rand_core 0.6`. Moving them would require
  `rsa 0.10.0-rc`, a pre-release that carries the *same* open advisory
  (RUSTSEC-2023-0071) and therefore buys no security.

## [1.1.0] — 2026-06-03

> **Never released.** This version number was set in `Cargo.toml` but
> never tagged and never published to crates.io; its contents ship as
> part of 2.0.0. Kept as its own section so the history stays readable.

### Added

- **SSH transport host-key verification**: new `HostKeyPolicy` enum on
  `SshConfig` with three modes — `KnownHosts` (default, consults
  `~/.ssh/known_hosts`), `Pinned` (accept only a key matching a given
  SHA-256 fingerprint), and `AcceptAny` (disables verification,
  opt-in only). Includes a `known_hosts` parser with glob host-pattern
  matching, hashed-host support, and constant-time key comparison.
- **Runspace pool state-machine validation**: `is_legal_server_transition`
  rejects illegal server-driven `RunspacePoolState` transitions
  (skipping negotiation, resurrecting a closed pool, etc.).

### Changed

- **CreatePipeline CLIXML construction** moved out of `pipeline.rs` into
  `clixml/encode.rs`, consolidating CLIXML fragment building in one place.

### Security

- Key material in `crypto` and `shared` is now wrapped with
  `ZeroizeOnDrop` and explicitly `zeroize()`d after use, so session and
  exchange keys are scrubbed from memory on drop.

### Dependencies

- Added `zeroize` (with `zeroize_derive`); added `hmac` under the `ssh`
  feature for hashed `known_hosts` entry matching.

## [1.0.0] — 2026-04-12

### Added

- **CLIXML primitives**: `<DT>`, `<TS>`, `<G>`, `<BA>`, `<C>`, `<By>`,
  `<SB>`, `<I16>`, `<U16>`, `<U32>`, `<U64>`, `<Sg>`, `<D>`, `<URI>`,
  `<Version>`, `<XD>`, `<SCT>`, `<SS>`. `PsValue` now carries each as a
  distinct variant so round-tripping through PowerShell preserves the
  tag.
- **`RefIdAllocator`**: monotonic ref-id numbering for CLIXML
  encoders. `escape` is now public so callers building CLIXML fragments
  outside the library can reuse the same escaping rules.
- **`PsObject::with_type_names`** and `PsObject.to_string` for full
  object fidelity.
- **Command positional arguments + switches**: `Command::with_argument`
  and `Command::with_switch`. The `Argument` enum is now public.
- **Error-stream merging**: `Command::merging_errors_to_output()` sets
  `MergeMyResult=Error` / `MergeToResult=Output` in the `CreatePipeline`
  body.
- **Pipeline input streaming**: `Pipeline::start` returns a
  `PipelineHandle` that exposes `write_input` / `end_input` / `stop` /
  `collect`. `Pipeline::with_input(true)` flips the `NoInput` flag off.
- **Stop / cancel**: every `run_*` method on `RunspacePool` and
  `Pipeline` has a `*_with_cancel` variant taking a
  `tokio_util::sync::CancellationToken`. Cancellation triggers
  `signal_ctrl_c` and returns `PsrpError::Cancelled` once the server
  ACKs `Stopped`.
- **Typed record accessors**: `records` module with `ErrorRecord`,
  `WarningRecord`, `InformationRecord`, `ProgressRecord`, `TraceRecord`,
  `ExceptionInfo`, `ErrorCategoryInfo`, `InvocationInfo`, plus
  `FromPsObject` trait. `PipelineResult::typed_errors()`,
  `typed_warnings()`, `typed_information()`, `typed_progress()`,
  `typed_verbose()`, `typed_debug()`.
- **Host call dispatch**: `host` module with `PsHost` trait,
  `NoInteractionHost` (default, safe for non-interactive), and
  `BufferedHost` (captures writes). `RunspacePool::open_with_options_and_host`
  plugs a custom host into the runspace. The receive loop intercepts
  `RunspacePoolHostCall` / `PipelineHostCall` messages and replies with
  the matching `*HostResponse`. `HostMethodId` enumerates the MS-PSRP
  §2.2.6 method ids.
- **Session-key cryptography**: `crypto` module with `ClientSessionKey`
  (pure-Rust RSA 2048 keygen + Windows `PUBLICKEYBLOB` format) and
  `SessionKey` (AES-256-CBC with PKCS#7 padding, UTF-16LE plaintext).
  `RunspacePool::request_session_key` drives the
  `PublicKey` → `EncryptedSessionKey` exchange.
  `RunspacePool::{encrypt,decrypt}_secure_string` give callers direct
  access to the negotiated key.
- **Concurrent pipelines**: `SharedRunspacePool<T>` wraps a pool in an
  `Arc<tokio::sync::Mutex<_>>` so multiple clones can submit scripts
  against the same long-lived pool. True wire-level concurrency is
  still serialised at the transport layer; concurrent API ergonomics
  are supported.
- **`get_command_metadata`**: a new pipeline kind used by implicit
  remoting. `CommandType` bitflags, `CommandMetadata` and
  `ParameterMetadata` structs expose the server's response.
- **`disconnect` / `DisconnectedPool::reconnect`** placeholders —
  return `PsrpError::Protocol` until `winrm-rs` exposes
  `Shell::disconnect` / `Shell::reconnect` upstream.
- **Fuzz targets** (`fuzz/fuzz_targets/`): `fragment_reassembler`,
  `clixml_decoder`, `message_decode`. Each ships a seed corpus
  generated by `examples/generate_fuzz_corpus.rs` and a wrapper
  `fuzz/run.sh` runner that drives them via the nightly toolchain.
- **`serde` feature** (optional): enable `Serialize` / `Deserialize`
  derives on `PsValue` / `PsObject` for JSON interop.
- **Integration test VM**: `Vagrantfile` for a Windows Server 2025
  Standard Eval Hyper-V box pre-provisioned with WinRM + PSRP enabled.
- **Live tests**: `tests/integration_real.rs` runs 7 scenarios
  (`1+1`, `Get-Date`, `Get-Process`, pipeline builder, Error stream,
  Warning stream, multi-pipeline) against the Vagrant box. All gated
  by `PSRP_INTEGRATION_HOST` env var.

### Changed

- `PsValue::as_str` now returns a match for every string-like variant
  (`String`, `Version`, `Uri`, `Xml`, `ScriptBlock`, `Decimal`,
  `DateTime`, `Duration`, `SecureString`).
- `PsValue::as_i32` narrows from any signed or unsigned integer variant
  that fits; `PsValue::as_i64` widens the same set.
- `runspace/` is now a module directory with a pure sync state machine
  in `state.rs` and the async driver in `pool.rs`.

### Fixed

- `PsrpMessage::decode` now succeeds on exactly-40-byte inputs (empty
  body). The off-by-one check previously rejected the boundary case.
- `escape` no longer escapes U+0020 (space) — only characters strictly
  below `0x20` are emitted as `_xHHHH_`.

## [0.1.0] — Initial skeleton

- Fragment layer, message header, basic CLIXML primitives, runspace
  pool, pipeline builder, transport trait, live Vagrant integration.

[Unreleased]: https://github.com/muchiny/psrp-rs/compare/v5.1.0...HEAD
[5.1.0]: https://github.com/muchiny/psrp-rs/compare/v5.0.0...v5.1.0
[5.0.0]: https://github.com/muchiny/psrp-rs/compare/v4.0.0...v5.0.0
[4.0.0]: https://github.com/muchiny/psrp-rs/compare/v3.1.0...v4.0.0
[3.1.0]: https://github.com/muchiny/psrp-rs/compare/v3.0.0...v3.1.0
[3.0.0]: https://github.com/muchiny/psrp-rs/compare/v2.0.2...v3.0.0
[2.0.2]: https://github.com/muchiny/psrp-rs/compare/v2.0.1...v2.0.2
[2.0.1]: https://github.com/muchiny/psrp-rs/compare/v2.0.0...v2.0.1
[2.0.0]: https://github.com/muchiny/psrp-rs/compare/v1.0.0...v2.0.0
[1.0.0]: https://github.com/muchiny/psrp-rs/releases/tag/v1.0.0
