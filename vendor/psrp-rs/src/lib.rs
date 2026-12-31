//! Async [MS-PSRP] client for Rust, built on top of [`winrm-rs`].
//!
//! `psrp-rs` implements the PowerShell Remoting Protocol on top of
//! WS-Management. It reuses `winrm-rs` for transport, authentication and
//! SOAP envelope handling, and layers the PSRP fragment/CLIXML protocol on
//! top to deliver:
//!
//! - typed PowerShell objects on the `Output` stream;
//! - isolated `Error`, `Warning`, `Verbose`, `Debug`, `Information` and
//!   `Progress` streams;
//! - a persistent [`RunspacePool`] that keeps the remote PowerShell host
//!   process alive across many pipelines (`wsmprovhost.exe` over WinRM,
//!   `pwsh` over SSH);
//! - a builder-style [`Pipeline`] API.
//!
//! [MS-PSRP]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-psrp/
//! [`winrm-rs`]: https://docs.rs/winrm-rs
//!
//! # Example
//!
//! ```no_run
//! use psrp_rs::{AuthMethod, RunspacePool, WinrmClient, WinrmConfig, WinrmCredentials};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // HTTPS on 5986 with the server certificate validated (the default).
//! // A host with only the stock `Enable-PSRemoting` listener needs
//! // `WinrmConfig::http()` (plain HTTP on 5985, trusted networks only).
//! let client = WinrmClient::new(
//!     WinrmConfig {
//!         auth_method: AuthMethod::Ntlm,
//!         ..WinrmConfig::https()
//!     },
//!     WinrmCredentials::new("administrator", "Passw0rd!", ""),
//! )?;
//!
//! let mut pool = RunspacePool::open_winrm(&client, "win-host.lab").await?;
//!
//! let objects = pool
//!     .run_script("Get-Process | Select-Object -First 5 Name, Id")
//!     .await?;
//! for obj in objects {
//!     println!("{obj}");
//! }
//!
//! pool.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Scope
//!
//! Covered: the fragment and CLIXML codecs (both tree-based [`parse_clixml`] /
//! [`to_clixml`] and opt-in `<Ref>`-preserving [`ClixmlGraph`] via
//! [`parse_clixml_graph`] / [`to_clixml_graph`]), opening a pool
//! ([`RunspacePool::open_winrm`], [`RunspacePoolBuilder`]), running scripts or
//! [`Pipeline`]s sequentially or concurrently up to `max_runspaces` on one
//! session ([`ConcurrentRunspacePool`], [`ConcurrentPipelineHandle`]), every
//! standard stream collected or streamed in real time
//! ([`PipelineHandle::next_event`], [`PipelineEvent`]), pipeline input
//! streaming ([`Pipeline::with_input`], [`PipelineHandle::write_input`]),
//! real PowerShell host callbacks ([`PsHost`], [`HostInfo`]), cancellation,
//! disconnect and reconnect over WinRM ([`RunspacePool::disconnect`],
//! [`DisconnectedPool::reconnect`]), the session-key exchange for
//! `SecureString`, and synchronous wrappers in the [`blocking`] module
//! ([`BlockingRunspacePool`]).
//!
//! # Cargo features
//!
//! - **`ssh`** -- SSH transport (`pwsh -sshs`, PowerShell 7+) via `russh`
//!   (password, private key, and SSH agent authentication).
//! - **`serde`** -- `Serialize` / `Deserialize` derives on [`PsValue`],
//!   [`PsObject`], [`ClixmlGraph`], [`GraphObject`], [`GraphValue`], and
//!   [`NodeId`].
//! - **`kerberos`** -- Opt-in Kerberos authentication over WinRM, forwarded
//!   to `winrm-rs/kerberos` (`cross-krb5` and, on Unix, `libgssapi`; requires
//!   system Kerberos/GSS-API development headers at build time, using either a
//!   ticket cache via `kinit` / [`WinrmClientBuilder::kerberos_principal`] or
//!   direct Unix password auth via [`WinrmClientBuilder::kerberos_password_auth`]).
//! - **`credssp`** -- Opt-in CredSSP double-hop delegation over WinRM,
//!   forwarded to `winrm-rs/credssp` (uses Kerberos inside SPNEGO when combined
//!   with `kerberos` and a local ticket is available, otherwise NTLMv2; links
//!   system OpenSSL via `openssl-sys`, requires verified HTTPS, and delegates
//!   cleartext credentials — use only toward trusted hosts).
//!
//! Default, `ssh`, and `serde` builds have no system C library dependencies
//! (only transitive `ring`).

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
// Test builds only: the plain library build still holds production code to
// these lints (Cargo.toml). `clippy.toml` exempts `#[test]` functions and
// `#[cfg(test)]` modules from some of them, not from `as` or arithmetic, and
// not modules gated on `cfg(all(test, ...))`.
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        reason = "test code"
    )
)]

pub mod blocking;
pub mod clixml;
pub mod concurrent;
pub mod crypto;
pub mod error;
pub mod fragment;
pub mod host;
#[cfg(feature = "__internal")]
#[doc(hidden)]
pub mod internal;
pub mod message;
pub mod metadata;
#[cfg(feature = "ssh")]
mod out_of_proc;
pub mod pipeline;
pub mod records;
pub mod runspace;
pub mod shared;
#[cfg(feature = "ssh")]
pub mod ssh;
#[cfg(feature = "ssh")]
pub use ssh::{SshAuth, SshConfig, SshPsrpTransport};
pub mod transport;

pub use blocking::BlockingRunspacePool;
pub use clixml::{
    ClixmlGraph, GraphObject, GraphValue, MAX_NESTING_DEPTH, NodeId, PsObject, PsValue,
    RefIdAllocator, parse_clixml, parse_clixml_graph, parse_clixml_graph_with_limit, ps_host_info,
    to_clixml, to_clixml_graph,
};
pub use concurrent::{ConcurrentPipelineHandle, ConcurrentRunspacePool};
pub use crypto::{ClientSessionKey, SessionKey};
pub use error::{PsrpError, Result};
pub use host::{
    BufferedHost, ConsoleColor, Coordinates, HostCallKind, HostDefaultData, HostInfo, HostMethodId,
    NoInteractionHost, PsHost, Size,
};
pub use metadata::{CommandMetadata, CommandType, ParameterMetadata};
pub use pipeline::{
    Argument, Command, Pipeline, PipelineEvent, PipelineHandle, PipelineResult, PipelineState,
};
pub use records::{
    ErrorCategoryInfo, ErrorRecord, ExceptionInfo, FromPsObject, InformationRecord, InvocationInfo,
    ProgressRecord, TraceRecord, WarningRecord,
};
pub use runspace::{
    DisconnectedPool, PROTOCOL_VERSION, ReceiveLimits, RunspacePool, RunspacePoolBuilder,
    RunspacePoolState, RunspacePoolStateMachine,
};
pub use shared::SharedRunspacePool;
pub use transport::{PsrpTransport, RecvChunk, WinrmPsrpTransport};

// Re-export the `winrm-rs` types commonly needed by callers so they
// don't have to depend on `winrm-rs` directly: the client, its
// configuration and credentials, and what the common settings need
// (the builder for proxies and trusted certificates, `EncryptionMode` for
// Basic over HTTP, `SecretString` for `WinrmConfig::proxy`). The rarer ones
// (`TlsProvider`, `ProxySessionAuth`, the builder's typestate markers) stay
// in `winrm-rs`. They are the `winrm-rs` 3.x types; a caller that also
// imports `winrm_rs` itself must depend on `winrm-rs = "3"`, or it gets a
// second, distinct set of types.
pub use winrm_rs::{
    AuthMethod, EncryptionMode, SecretString, WinrmClient, WinrmClientBuilder, WinrmConfig,
    WinrmCredentials, WinrmError,
};
