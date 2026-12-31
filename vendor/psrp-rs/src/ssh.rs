//! SSH transport for MS-PSRP.
//!
//! Gated behind the `ssh` Cargo feature. Connects to a remote host via
//! SSH, opens the `powershell` subsystem and speaks PowerShell's
//! out-of-process protocol over it: the same one `pwsh -sshs` serves.
//!
//! # Wire protocol
//!
//! The protocol is line-based. Every PSRP fragment travels base64-encoded
//! in a `<Data Stream='Default' PSGuid='…'>…</Data>` line, and the client
//! waits for the server's `<DataAck/>` before sending the next line. A
//! pipeline is opened with a `<Command/>` line and closed with `<Close/>`;
//! `signal_stop` sends `<Signal/>`, which really stops the running
//! pipeline. Raw PSRP fragments are never written to the channel.
//!
//! # Server requirements
//!
//! * PowerShell 7 or later on the server.
//! * A subsystem line in `sshd_config`, whose path must hold no space:
//!
//!   ```text
//!   Subsystem powershell /usr/bin/pwsh -sshs -NoLogo
//!   ```
//!
//!   On Windows use the short (8.3) path, for example
//!   `Subsystem powershell C:/PROGRA~1/POWERS~1/7/pwsh.exe -sshs -NoLogo`.
//! * On a Linux host the login shell must write nothing to stdout (no
//!   banner, no `echo` in a profile): any non-XML line there is rejected.
//!
//! # Host-key validation
//!
//! By default the transport validates the server's SSH host key against
//! the user's `~/.ssh/known_hosts` file (see [`HostKeyPolicy::default`]).
//! This is fail-closed: if the host is not present in `known_hosts`, the
//! connection is refused. Other policies are available:
//!
//! * [`HostKeyPolicy::Pinned`] — accept only a key whose SHA-256
//!   fingerprint matches the provided 32-byte value.
//! * [`HostKeyPolicy::KnownHosts`] — point at a custom `known_hosts`
//!   file.
//! * [`HostKeyPolicy::AcceptAny`] — accept any key. **Disables
//!   MITM protection**; only use against ephemeral test hosts where you
//!   have already verified the channel by other means.
//!
//! # Example
//!
//! ```no_run
//! use psrp_rs::ssh::{HostKeyPolicy, SshConfig, SshAuth, SshPsrpTransport};
//! use psrp_rs::RunspacePool;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Host-key validation defaults to ~/.ssh/known_hosts. Override with
//! // `.with_host_key_policy(HostKeyPolicy::Pinned(..) | ::AcceptAny)`.
//! let config = SshConfig::new("linux-host", "admin", SshAuth::Password("s3cret".into()));
//! let transport = SshPsrpTransport::connect(config).await?;
//!
//! let mut pool = RunspacePool::open_with_transport(transport).await?;
//! let out = pool.run_script("Get-Date").await?;
//! let _ = pool.close().await;
//! # Ok(())
//! # }
//! ```

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use russh::ChannelMsg;
use russh::keys::PublicKeyOrCertificate;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::ssh_key::{
    self, HashAlg,
    known_hosts::{Entry, HostPatterns, KnownHosts, Marker},
};
pub use secrecy::{ExposeSecret, SecretString};
use sha1_hmac::Sha1;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::error::{PsrpError, Result};
use crate::out_of_proc::{
    MAX_LINE_BYTES, OutOfProcTransport, Pipe, escape_remote_text, quote_bytes,
};
use crate::transport::PsrpTransport;

/// Host-key validation policy for [`SshPsrpTransport`].
///
/// The default ([`HostKeyPolicy::default`]) consults
/// `~/.ssh/known_hosts` (using `HOME`, or `USERPROFILE` on Windows, and
/// failing closed if neither is an absolute path). To opt out of validation
/// entirely you must explicitly select [`HostKeyPolicy::AcceptAny`] — this
/// is intentional so that misconfiguration cannot silently turn into a MITM
/// hole.
#[derive(Clone, Debug)]
pub enum HostKeyPolicy {
    /// Accept only a key whose SHA-256 fingerprint matches the provided
    /// 32-byte hash. Generate the value with `ssh-keygen -lf <pubkey>`
    /// (the part after `SHA256:` is base64-encoded; decode it to get the
    /// raw bytes).
    Pinned([u8; 32]),
    /// Validate against an OpenSSH `known_hosts`-format file. Both plain
    /// and hashed (`|1|`) entries are supported. Lines marked
    /// `@cert-authority` are ignored (this transport does not currently
    /// implement certificate-authority validation); `@revoked` entries
    /// always cause the connection to be refused. Keys are compared
    /// without their comment, and fields may be separated by any run of
    /// spaces and tabs.
    ///
    /// The host is looked up as ssh(1) does: as `ssh -G` prints it (lower
    /// case, a numeric address in canonical form: `127.1` is `127.0.0.1`)
    /// on port 22, and as `[host]:port` on any other port. So `*` covers
    /// every port, `[host]:*` every port but 22, and `*.example.com` port
    /// 22 only. Unlike ssh(1) in some setups, nothing is retried under the
    /// bare name when no entry matches `[host]:port`: the key is refused.
    KnownHosts(PathBuf),
    /// Accept any host key. **Disables MITM protection.** Only use for
    /// throwaway test environments where you control the network path.
    AcceptAny,
}

/// Resolve the default `known_hosts` path from `HOME` (Unix) or
/// `USERPROFILE` (Windows).
///
/// Returns an empty [`PathBuf`] whenever neither variable is set or the
/// resolved directory is not absolute, so [`HostKeyPolicy::default`] never
/// falls back to a relative `.ssh/known_hosts` in the current working
/// directory.
fn default_known_hosts_path(home: Option<&OsStr>, userprofile: Option<&OsStr>) -> PathBuf {
    for candidate in [home, userprofile].into_iter().flatten() {
        let dir = Path::new(candidate);
        if dir.is_absolute() {
            return dir.join(".ssh").join("known_hosts");
        }
    }
    PathBuf::new()
}

impl Default for HostKeyPolicy {
    fn default() -> Self {
        let home = std::env::var_os("HOME");
        let userprofile = std::env::var_os("USERPROFILE");
        Self::KnownHosts(default_known_hosts_path(
            home.as_deref(),
            userprofile.as_deref(),
        ))
    }
}

/// SSH connection parameters.
///
/// Marked `#[non_exhaustive]`, so it cannot be built with a struct
/// expression from another crate — not even with
/// `..Default::default()`. Use [`SshConfig::new`] and the `with_*`
/// methods:
///
/// ```
/// use psrp_rs::ssh::{HostKeyPolicy, SshAuth, SshConfig};
///
/// let config = SshConfig::new("win-host", "admin", SshAuth::Password("s3cret".into()))
///     .with_port(2222)
///     .with_host_key_policy(HostKeyPolicy::AcceptAny);
/// ```
///
/// [`SshConfig::default`] sets `auth` to [`SshAuth::Agent`], which queries the
/// running SSH agent (`SSH_AUTH_SOCK` on Unix; the OpenSSH named pipe
/// `\\.\pipe\openssh-ssh-agent` with fallback to Pageant on Windows). Pass
/// [`SshAuth::Password`] or [`SshAuth::PrivateKey`] to [`SshConfig::new`] for
/// explicit credentials.
///
/// The fields stay public, so an existing value can still be read and
/// mutated directly. The point of the attribute is that adding a field
/// is no longer a breaking change — which is exactly what
/// `host_key_policy` was in 1.1.0.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SshConfig {
    /// Remote hostname or IP. [`SshPsrpTransport::connect`] refuses a host
    /// that ssh(1) refuses: empty, starting with `-`, or holding
    /// whitespace, a control character or one of ``'`"$\;&<>|(){},``.
    pub host: String,
    /// SSH port (default 22).
    pub port: u16,
    /// Username for SSH authentication.
    pub username: String,
    /// Authentication method.
    pub auth: SshAuth,
    /// SSH subsystem name (default `"powershell"`).
    pub subsystem: String,
    /// Overall connection setup timeout (TCP connect, SSH handshake,
    /// authentication, channel open, and subsystem startup).
    pub connect_timeout: Duration,
    /// How long to wait for `pwsh` to acknowledge a request (default 60 s),
    /// the opening of the runspace pool included: the server acknowledges
    /// the pool's first message only once the pool is built, which a heavy
    /// session configuration, an antivirus scan on a cold start or an
    /// overloaded host can delay. Must not be zero.
    pub ack_timeout: Duration,
    /// Host-key validation policy. Defaults to
    /// [`HostKeyPolicy::default`] which checks `~/.ssh/known_hosts`
    /// (`HOME` or `USERPROFILE`, fail-closed if unset).
    pub host_key_policy: HostKeyPolicy,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: SshAuth::Agent,
            subsystem: "powershell".into(),
            connect_timeout: Duration::from_secs(30),
            ack_timeout: crate::out_of_proc::ACK_TIMEOUT,
            host_key_policy: HostKeyPolicy::default(),
        }
    }
}

impl SshConfig {
    /// Start from the defaults, supplying the three values that have no
    /// sensible default.
    ///
    /// Everything else keeps its default: port 22, the `powershell`
    /// subsystem, a 30-second connect timeout, and
    /// [`HostKeyPolicy::default`] (validate against `~/.ssh/known_hosts`,
    /// fail-closed).
    #[must_use]
    pub fn new(host: impl Into<String>, username: impl Into<String>, auth: SshAuth) -> Self {
        Self {
            host: host.into(),
            username: username.into(),
            auth,
            ..Self::default()
        }
    }

    /// Override the TCP port (default 22).
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Override the SSH subsystem to request (default `powershell`).
    #[must_use]
    pub fn with_subsystem(mut self, subsystem: impl Into<String>) -> Self {
        self.subsystem = subsystem.into();
        self
    }

    /// Override the connect timeout (default 30s).
    #[must_use]
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Override how long to wait for `pwsh` to acknowledge a request
    /// (default 60s). Raise it when opening the runspace is slow; a zero
    /// timeout is refused by [`SshPsrpTransport::connect`].
    #[must_use]
    pub fn with_ack_timeout(mut self, timeout: Duration) -> Self {
        self.ack_timeout = timeout;
        self
    }

    /// Override how the server's host key is validated.
    ///
    /// The default consults `~/.ssh/known_hosts` and refuses an unknown
    /// host. Only [`HostKeyPolicy::AcceptAny`] disables that, and it
    /// disables MITM protection with it.
    #[must_use]
    pub fn with_host_key_policy(mut self, policy: HostKeyPolicy) -> Self {
        self.host_key_policy = policy;
        self
    }
}

/// SSH authentication method.
///
/// The password and the passphrase are [`SecretString`]s: the copy each
/// `SshAuth` (and each clone of it) holds is wiped when it is dropped, and
/// reading one back takes an explicit [`ExposeSecret::expose_secret`].
/// Build them with `.into()` from a `&str` or a `String`. The value you
/// build one from stays yours to wipe; converting a `String` with spare
/// capacity reallocates it and leaves the old buffer as it was. During
/// [`SshPsrpTransport::connect`], russh wipes the copy of the password it
/// sends; the copies its key loader makes are outside this crate's reach.
/// `Debug` never prints them, so a config can be logged safely.
#[derive(Clone)]
pub enum SshAuth {
    /// Password authentication.
    Password(SecretString),
    /// Private key file with optional passphrase.
    PrivateKey {
        /// OpenSSH private key file.
        path: PathBuf,
        /// Passphrase of an encrypted key file; `None` for a plain one.
        passphrase: Option<SecretString>,
    },
    /// Authenticate using the running SSH agent.
    ///
    /// * On Unix, connects to the Unix-domain socket named by `SSH_AUTH_SOCK`.
    /// * On Windows, tries the OpenSSH named pipe `\\.\pipe\openssh-ssh-agent`
    ///   first and falls back to Pageant.
    ///
    /// Identities are tried in the order the agent reports them, negotiating
    /// the server's preferred RSA signature hash (RFC 8332) for RSA keys and
    /// respecting [`SshConfig::connect_timeout`].
    Agent,
}

impl std::fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Password(_) => f.debug_tuple("Password").field(&"<redacted>").finish(),
            Self::PrivateKey { path, passphrase } => f
                .debug_struct("PrivateKey")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::Agent => f.write_str("Agent"),
        }
    }
}

/// Client handler for russh that enforces a [`HostKeyPolicy`].
struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
}

impl russh::client::Handler for ClientHandler {
    type Error = russh::Error;

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "signature is fixed by russh::client::Handler"
    )]
    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        // russh >= 0.63 hands us either a bare host key or an OpenSSH
        // host certificate. We have no CA trust store, so a certificate
        // cannot be validated and is refused unless the caller has
        // explicitly opted out of host-key checking altogether.
        let key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(cert) => {
                if matches!(self.policy, HostKeyPolicy::AcceptAny) {
                    return Ok(true);
                }
                warn!(
                    host = %self.host,
                    port = self.port,
                    issuer = %escape_remote_text(cert.key_id(), LOGGED_REMOTE_CHARS),
                    "SSH host certificate rejected: certificate authorities are not supported"
                );
                return Ok(false);
            }
        };
        match verify_host_key(&self.policy, &self.host, self.port, key) {
            Ok(()) => Ok(true),
            Err(reason) => {
                warn!(host = %self.host, port = self.port, %reason, "SSH host-key rejected");
                Ok(false)
            }
        }
    }
}

/// PSRP transport over an SSH subsystem channel.
///
/// Speaks PowerShell's out-of-process protocol (`pwsh -sshs`): PSRP
/// fragments travel base64-encoded in `<Data>` lines, each request is
/// acknowledged before the next is sent, and `signal_stop` stops the
/// running pipeline. The server needs PowerShell 7 or later and a
/// `Subsystem powershell <path without space>/pwsh -sshs -NoLogo` line in
/// `sshd_config` (on Windows, a short 8.3 path); see the module
/// documentation.
pub struct SshPsrpTransport {
    inner: OutOfProcTransport<RusshPipe>,
    handle: russh::client::Handle<ClientHandler>,
    closed: bool,
}

/// The stdin and stdout of the remote `pwsh`, as an SSH channel.
struct RusshPipe {
    read: russh::ChannelReadHalf,
    write: russh::ChannelWriteHalf<russh::client::Msg>,
    /// Stdout received before the subsystem reply.
    pending: Vec<u8>,
    exit_status: Option<u32>,
}

impl RusshPipe {
    /// Ends the channel: `eof()` then `close()`, errors ignored. Never
    /// writes data, so it is safe after a write was abandoned mid-line.
    async fn shutdown(&self) {
        let _ = self.write.eof().await;
        let _ = self.write.close().await;
    }
}

#[async_trait]
impl Pipe for RusshPipe {
    /// Plain `data()`: it may be dropped mid-way (the session then fails
    /// closed and never writes again), and `shutdown` still works after.
    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.write
            .data(bytes)
            .await
            .map_err(|e| PsrpError::protocol(format!("SSH send: {e}")))
    }

    /// Cancel-safe: the russh channel is mpsc-backed and a message is
    /// handled without any `.await` once received.
    async fn read(&mut self) -> Result<Vec<u8>> {
        if !self.pending.is_empty() {
            return Ok(std::mem::take(&mut self.pending));
        }
        loop {
            match self.read.wait().await {
                Some(ChannelMsg::Data { data }) if !data.is_empty() => return Ok(data.to_vec()),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    // stderr: log and skip
                    debug!(stderr = %stderr_log_text(&data), "SSH stderr");
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    self.exit_status = Some(exit_status);
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    let mut msg = String::from("PowerShell closed the SSH channel");
                    if let Some(status) = self.exit_status {
                        let _ = write!(msg, " (exit status {status})");
                    }
                    return Err(PsrpError::protocol(msg));
                }
                Some(_) => {}
            }
        }
    }
}

impl std::fmt::Debug for SshPsrpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshPsrpTransport")
            .field("closed", &self.closed)
            .finish()
    }
}

impl SshPsrpTransport {
    /// Connect to the remote host and open the PowerShell subsystem.
    ///
    /// The host key presented by the server is validated according to
    /// [`SshConfig::host_key_policy`] before authentication is
    /// attempted. A failed validation aborts the connection with a
    /// protocol error and **no credentials are sent**.
    pub async fn connect(config: SshConfig) -> Result<Self> {
        let SshConfig {
            host,
            port,
            username,
            auth,
            subsystem,
            connect_timeout,
            ack_timeout,
            host_key_policy,
        } = config;
        // Refused before any lookup, so such a name never reaches a
        // resolver, a log line or a `known_hosts` lookup.
        if !valid_ssh_host(&host) {
            return Err(PsrpError::protocol(
                "invalid SSH host: empty, starting with '-', or holding whitespace, \
                 a control character or one of '`\"$\\;&<>|(){},",
            ));
        }
        if connect_timeout.is_zero() {
            return Err(PsrpError::protocol(
                "invalid SSH config: connect_timeout must not be zero",
            ));
        }
        if ack_timeout.is_zero() {
            return Err(PsrpError::protocol(
                "invalid SSH config: ack_timeout must not be zero",
            ));
        }
        let deadline = tokio::time::Instant::now()
            .checked_add(connect_timeout)
            .ok_or_else(|| {
                PsrpError::protocol("invalid SSH config: connect_timeout overflows Instant")
            })?;
        let ssh_config = russh::client::Config {
            keepalive_interval: Some(Duration::from_secs(30)),
            ..russh::client::Config::default()
        };
        let target_host = connect_host(&host);
        let addr = format!("{host}:{port}");
        debug!(%addr, "SSH: connecting");

        let handler = ClientHandler {
            host: host.clone(),
            port,
            policy: host_key_policy,
        };
        let mut handle = with_deadline(
            deadline,
            russh::client::connect(Arc::new(ssh_config), (target_host, port), handler),
            || PsrpError::protocol(format!("SSH connect timeout to {addr}")),
        )
        .await?
        .map_err(|e| PsrpError::protocol(format!("SSH connect: {e}")))?;

        // Authenticate by value so `SecretString` credentials are dropped and
        // zeroized immediately after authentication, before channel/subsystem I/O.
        let authenticated = authenticate_ssh(&mut handle, &username, auth, deadline).await?;

        if !authenticated.success() {
            return Err(PsrpError::protocol("SSH authentication failed"));
        }
        debug!("SSH: authenticated");

        // Open channel + request subsystem
        let mut channel = with_deadline(deadline, handle.channel_open_session(), || {
            PsrpError::protocol("SSH channel open timed out")
        })
        .await?
        .map_err(|e| PsrpError::protocol(format!("SSH channel open: {e}")))?;

        with_deadline(
            deadline,
            channel.request_subsystem(true, &subsystem),
            || PsrpError::protocol("SSH subsystem request timed out"),
        )
        .await?
        .map_err(|e| PsrpError::protocol(format!("SSH subsystem request: {e}")))?;

        // `request_subsystem` does not wait for the reply: it arrives as a
        // message on the channel, possibly after the first stdout bytes.
        let mut pending = Vec::new();
        with_deadline(
            deadline,
            async {
                loop {
                    match channel.wait().await {
                        Some(ChannelMsg::Success) => return Ok(()),
                        Some(ChannelMsg::Failure) => {
                            return Err(PsrpError::protocol(format!(
                                "SSH server refused the '{subsystem}' subsystem"
                            )));
                        }
                        Some(ChannelMsg::Data { data }) => {
                            append_pre_reply_output(&mut pending, &data)?;
                        }
                        Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                            return Err(PsrpError::protocol(
                                "SSH channel closed before the subsystem started",
                            ));
                        }
                        Some(_) => {}
                    }
                }
            },
            || PsrpError::protocol("SSH subsystem request timed out"),
        )
        .await??;
        debug!(%subsystem, "SSH: subsystem opened");

        let (read, write) = channel.split();
        let pipe = RusshPipe {
            read,
            write,
            pending,
            exit_status: None,
        };
        Ok(Self {
            inner: OutOfProcTransport::with_ack_timeout(pipe, ack_timeout),
            handle,
            closed: false,
        })
    }
}

#[async_trait]
impl PsrpTransport for SshPsrpTransport {
    async fn send_fragment(&self, bytes: &[u8]) -> Result<()> {
        self.inner.send_fragment(bytes).await
    }

    async fn send_pipeline_fragment(&mut self, bytes: &[u8], pipeline_id: Uuid) -> Result<()> {
        self.inner.send_pipeline_fragment(bytes, pipeline_id).await
    }

    async fn recv_chunk(&mut self) -> Result<Vec<u8>> {
        self.inner.recv_chunk().await
    }

    async fn signal_stop(&self) -> Result<()> {
        self.inner.signal_stop().await
    }

    async fn close_shell(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let result = self.inner.close_session().await;
        // Whatever the session close said, tear the channel and the SSH
        // connection down; a disconnect error never masks `result`.
        self.inner.pipe_mut().shutdown().await;
        if let Err(e) = self
            .handle
            .disconnect(russh::Disconnect::ByApplication, "psrp-rs close", "en")
            .await
        {
            debug!(error = %e, "SSH disconnect failed");
        }
        debug!("SSH: session closed");
        result
    }

    async fn execute_pipeline(&mut self, fragment_bytes: &[u8], pipeline_id: Uuid) -> Result<()> {
        self.inner
            .execute_pipeline(fragment_bytes, pipeline_id)
            .await
    }

    fn pipeline_has_its_own_stream(&self) -> bool {
        self.inner.pipeline_has_its_own_stream()
    }

    fn set_concurrent_mode(&mut self, enabled: bool) {
        self.inner.set_concurrent_mode(enabled);
    }

    async fn recv_next_chunk(&mut self) -> Result<crate::transport::RecvChunk> {
        self.inner.recv_next_chunk().await
    }

    async fn signal_stop_pipeline(&mut self, pipeline_id: Uuid) -> Result<()> {
        self.inner.signal_stop_pipeline(pipeline_id).await
    }

    async fn close_pipeline(&mut self, pipeline_id: Uuid) -> Result<()> {
        self.inner.close_pipeline(pipeline_id).await
    }

    async fn abandon_pipeline_by_id(&mut self, pipeline_id: Uuid) -> bool {
        self.inner.abandon_pipeline_by_id(pipeline_id).await
    }
}

impl Drop for SshPsrpTransport {
    fn drop(&mut self) {
        if !self.closed {
            warn!("SshPsrpTransport dropped without close — SSH session may leak");
        }
    }
}

impl crate::runspace::RunspacePool<SshPsrpTransport> {
    /// Connect over SSH and open a default `[1, 1]` runspace pool in a single
    /// call.
    ///
    /// To customise runspace bounds, [`PsHost`](crate::PsHost), or
    /// [`ReceiveLimits`](crate::ReceiveLimits) before the handshake, use
    /// [`RunspacePoolBuilder::open_ssh`](crate::RunspacePoolBuilder::open_ssh).
    pub async fn open_ssh(config: SshConfig) -> Result<Self> {
        crate::runspace::RunspacePoolBuilder::new()
            .open_ssh(config)
            .await
    }
}

impl crate::runspace::RunspacePoolBuilder {
    /// Connect over SSH and open a [`RunspacePool`](crate::RunspacePool) with
    /// this builder's settings (including [`ReceiveLimits`](crate::ReceiveLimits)
    /// active during the opening handshake).
    pub async fn open_ssh(
        self,
        config: SshConfig,
    ) -> Result<crate::runspace::RunspacePool<SshPsrpTransport>> {
        let (min, max) = self.bounds();
        // Validate runspace bounds before opening any TCP/SSH connection.
        let _ = crate::runspace::RunspacePoolStateMachine::new(Uuid::nil(), min, max)?;
        let transport = SshPsrpTransport::connect(config).await?;
        self.open(transport).await
    }
}

/// Strip outer brackets (`[host]` -> `host`) before passing `(host, port)` to
/// `ToSocketAddrs`, so bracketed and bare IPv6/IPv4 addresses resolve cleanly.
fn connect_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

/// Maximum number of SSH agent identities tried for a single connection.
///
/// Caps authentication round-trips against an agent holding a large keyring
/// so the connection does not exhaust the server's `MaxAuthTries` or hang.
const MAX_AGENT_IDENTITIES: usize = 64;

/// Choose an RSA signature hash algorithm from the server's `EXT_INFO`
/// (`server-sig-algs`) negotiation without ever silently downgrading to legacy
/// `ssh-rsa` (SHA-1).
///
/// * `Some(Some(alg))` — server advertised `rsa-sha2-512` or `rsa-sha2-256`.
/// * `None` — server sent no `EXT_INFO` or listed no RSA algorithm; default to
///   RFC 8332 `rsa-sha2-256` (never SHA-1).
/// * `Some(None)` — server explicitly advertised only legacy `ssh-rsa` (SHA-1);
///   refuse the downgrade.
#[expect(
    clippy::option_option,
    reason = "mirrors russh::client::Handle::best_supported_rsa_hash return type"
)]
fn select_rsa_hash(
    negotiated: Option<Option<HashAlg>>,
) -> std::result::Result<HashAlg, &'static str> {
    match negotiated {
        Some(Some(alg)) => Ok(alg),
        None => Ok(HashAlg::Sha256),
        Some(None) => Err(
            "SSH server only advertises legacy ssh-rsa (SHA-1); refusing insecure RSA signature downgrade",
        ),
    }
}

/// Run `best_supported_rsa_hash()` under `deadline` and enforce SHA-2 via
/// [`select_rsa_hash`].
async fn negotiate_rsa_hash(
    handle: &russh::client::Handle<ClientHandler>,
    deadline: tokio::time::Instant,
) -> Result<std::result::Result<HashAlg, &'static str>> {
    let raw = with_deadline(deadline, handle.best_supported_rsa_hash(), || {
        PsrpError::protocol("SSH RSA hash negotiation timed out")
    })
    .await?
    .map_err(|e| PsrpError::protocol(format!("SSH RSA hash negotiation: {e}")))?;
    Ok(select_rsa_hash(raw))
}

/// Consume `auth` and authenticate `handle` as `username`, so any
/// `SecretString` password or key passphrase is dropped and zeroized as soon
/// as authentication finishes.
async fn authenticate_ssh(
    handle: &mut russh::client::Handle<ClientHandler>,
    username: &str,
    auth: SshAuth,
    deadline: tokio::time::Instant,
) -> Result<russh::client::AuthResult> {
    match auth {
        SshAuth::Password(pw) => with_deadline(
            deadline,
            handle.authenticate_password(username, pw.expose_secret()),
            || PsrpError::protocol("SSH password auth timed out"),
        )
        .await?
        .map_err(|e| PsrpError::protocol(format!("SSH password auth: {e}"))),
        SshAuth::PrivateKey { path, passphrase } => {
            let private_key = {
                let pass = passphrase.as_ref().map(ExposeSecret::expose_secret);
                russh::keys::load_secret_key(&path, pass)
                    .map_err(|e| PsrpError::protocol(format!("SSH key load: {e}")))?
            };
            // Drop & zeroize the passphrase before any network I/O.
            drop(passphrase);
            let hash_alg = if private_key.algorithm().is_rsa() {
                let alg = negotiate_rsa_hash(handle, deadline)
                    .await?
                    .map_err(PsrpError::protocol)?;
                Some(alg)
            } else {
                None
            };
            let key = PrivateKeyWithHashAlg::new(Arc::new(private_key), hash_alg);
            with_deadline(
                deadline,
                handle.authenticate_publickey(username, key),
                || PsrpError::protocol("SSH pubkey auth timed out"),
            )
            .await?
            .map_err(|e| PsrpError::protocol(format!("SSH pubkey auth: {e}")))
        }
        SshAuth::Agent => {
            let mut agent = connect_agent(deadline).await?;
            authenticate_with_agent_client(handle, username, &mut agent, deadline).await
        }
    }
}

type BoxedAgentStream = Box<dyn AgentStream + Send + Unpin>;

#[cfg(unix)]
async fn connect_agent_unix_path(
    path: Option<&OsStr>,
    deadline: tokio::time::Instant,
) -> Result<AgentClient<BoxedAgentStream>> {
    let path = path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| PsrpError::protocol("SSH agent unavailable: SSH_AUTH_SOCK is not set"))?;
    with_deadline(deadline, AgentClient::connect_uds(path), || {
        PsrpError::protocol("SSH agent connect timed out")
    })
    .await?
    .map(AgentClient::dynamic)
    .map_err(|e| PsrpError::protocol(format!("SSH agent connect: {e}")))
}

#[cfg(unix)]
async fn connect_agent(deadline: tokio::time::Instant) -> Result<AgentClient<BoxedAgentStream>> {
    let sock = std::env::var_os("SSH_AUTH_SOCK");
    connect_agent_unix_path(sock.as_deref(), deadline).await
}

#[cfg(windows)]
async fn connect_agent(deadline: tokio::time::Instant) -> Result<AgentClient<BoxedAgentStream>> {
    const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
    match with_deadline(
        deadline,
        AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE),
        || PsrpError::protocol("SSH agent connect timed out"),
    )
    .await?
    {
        Ok(client) => Ok(client.dynamic()),
        Err(pipe_err) => {
            debug!(
                error = %pipe_err,
                "OpenSSH named-pipe agent unavailable; falling back to Pageant"
            );
            with_deadline(deadline, AgentClient::connect_pageant(), || {
                PsrpError::protocol("SSH agent connect timed out")
            })
            .await?
            .map(AgentClient::dynamic)
            .map_err(|pageant_err| {
                PsrpError::protocol(format!(
                    "SSH agent connect failed (named pipe: {pipe_err}; Pageant: {pageant_err})"
                ))
            })
        }
    }
}

#[cfg(not(any(unix, windows)))]
async fn connect_agent(_deadline: tokio::time::Instant) -> Result<AgentClient<BoxedAgentStream>> {
    Err(PsrpError::protocol(
        "SSH agent authentication is not supported on this platform",
    ))
}

/// Authenticate `handle` as `username` using identities held by `agent`,
/// bounded by `deadline`.
///
/// Best-effort binds the session (`session-bind@openssh.com`) when available
/// for destination-constrained keys, caps the number of identities tried at
/// [`MAX_AGENT_IDENTITIES`], negotiates an RFC 8332 RSA-SHA2 hash once for
/// RSA identities (refusing legacy SHA-1 downgrade), and stops immediately if
/// the server removes `publickey` from its allowed authentication methods.
async fn authenticate_with_agent_client<S>(
    handle: &mut russh::client::Handle<ClientHandler>,
    username: &str,
    agent: &mut AgentClient<S>,
    deadline: tokio::time::Instant,
) -> Result<russh::client::AuthResult>
where
    S: AgentStream + Send + Unpin,
{
    if let Some(binding) = handle.agent_session_binding() {
        match with_deadline(deadline, agent.bind_session(binding, false), || {
            PsrpError::protocol("SSH agent session bind timed out")
        })
        .await?
        {
            Ok(()) => {}
            Err(russh::keys::Error::AgentFailure | russh::keys::Error::AgentProtocolError) => {
                debug!(
                    "SSH agent does not support session-bind@openssh.com; continuing without it"
                );
            }
            Err(e) => {
                return Err(PsrpError::protocol(format!("SSH agent bind_session: {e}")));
            }
        }
    }

    let mut identities = with_deadline(deadline, agent.request_identities(), || {
        PsrpError::protocol("SSH agent identity request timed out")
    })
    .await?
    .map_err(|e| PsrpError::protocol(format!("SSH agent request_identities: {e}")))?;

    if identities.is_empty() {
        return Err(PsrpError::protocol("SSH agent holds no identities"));
    }

    if identities.len() > MAX_AGENT_IDENTITIES {
        warn!(
            total = identities.len(),
            limit = MAX_AGENT_IDENTITIES,
            "SSH agent returned more identities than the cap; trying only the first {MAX_AGENT_IDENTITIES}"
        );
        identities.truncate(MAX_AGENT_IDENTITIES);
    }

    let mut negotiated_rsa_hash: Option<std::result::Result<HashAlg, &'static str>> = None;
    let mut last_result = None;
    let mut last_signer_error: Option<String> = None;

    for identity in identities {
        let is_rsa = identity.public_key().algorithm().is_rsa();
        let hash_alg = if is_rsa {
            let decision = match negotiated_rsa_hash {
                Some(cached) => cached,
                None => {
                    let chosen = negotiate_rsa_hash(handle, deadline).await?;
                    negotiated_rsa_hash = Some(chosen);
                    chosen
                }
            };
            match decision {
                Ok(alg) => Some(alg),
                Err(reason) => {
                    warn!("{reason}; skipping RSA identity from SSH agent");
                    last_signer_error = Some(reason.to_string());
                    continue;
                }
            }
        } else {
            None
        };

        let attempt = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                with_deadline(
                    deadline,
                    handle.authenticate_publickey_with(username, key, hash_alg, agent),
                    || PsrpError::protocol("SSH agent auth timed out"),
                )
                .await?
            }
            AgentIdentity::Certificate { certificate, .. } => {
                with_deadline(
                    deadline,
                    handle.authenticate_certificate_with(username, certificate, hash_alg, agent),
                    || PsrpError::protocol("SSH agent certificate auth timed out"),
                )
                .await?
            }
        };

        match attempt {
            Ok(result) if result.success() => return Ok(result),
            Ok(result) => {
                let pubkey_still_allowed = match &result {
                    russh::client::AuthResult::Failure {
                        remaining_methods, ..
                    } => remaining_methods.contains(&russh::MethodKind::PublicKey),
                    russh::client::AuthResult::Success => true,
                };
                last_result = Some(result);
                if !pubkey_still_allowed {
                    debug!(
                        "SSH server no longer accepts publickey authentication; stopping agent iteration"
                    );
                    break;
                }
            }
            Err(russh::AgentAuthError::Send(e)) => {
                return Err(PsrpError::protocol(format!("SSH agent auth: {e}")));
            }
            Err(russh::AgentAuthError::Key(e)) => {
                debug!(
                    error = %e,
                    "SSH agent failed or declined to sign with identity; trying next"
                );
                last_signer_error = Some(e.to_string());
            }
        }
    }

    if let Some(result) = last_result {
        return Ok(result);
    }
    if let Some(err) = last_signer_error {
        return Err(PsrpError::protocol(format!("SSH agent auth: {err}")));
    }
    Ok(russh::client::AuthResult::Failure {
        remaining_methods: russh::MethodSet::empty(),
        partial_success: false,
    })
}

/// Run `fut` bounded by `deadline`.
async fn with_deadline<F, T>(
    deadline: tokio::time::Instant,
    fut: F,
    on_timeout: impl FnOnce() -> PsrpError,
) -> Result<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::time::timeout_at(deadline, fut)
        .await
        .map_err(|_| on_timeout())
}

/// How much remote-controlled text one log line carries, in characters.
const LOGGED_REMOTE_CHARS: usize = 1024;

/// Remote stderr bytes as they are logged: decoded lossily, truncated to
/// [`LOGGED_REMOTE_CHARS`] and with control and bidi characters escaped,
/// so that sshd's stderr cannot forge or rewrite a log line.
fn stderr_log_text(data: &[u8]) -> String {
    // Enough bytes for one character more than is logged, so the
    // truncation mark still shows.
    let head = data.get(..(LOGGED_REMOTE_CHARS + 1) * 4).unwrap_or(data);
    escape_remote_text(&String::from_utf8_lossy(head), LOGGED_REMOTE_CHARS)
}

/// Most stdout accepted before the subsystem reply.
///
/// `pwsh -sshs` writes nothing before it reads a line, and no line is sent
/// before `connect` returns, so such bytes come from a chatty login shell
/// and the session rejects them at the first line, quoting it. The cap is
/// the longest line the session accepts: below it nothing changes (the
/// first line still reaches the session and its error), and the server
/// cannot make `connect` buffer more than one line's worth, while russh
/// keeps refilling the window until `connect_timeout`.
const MAX_PRE_REPLY_BYTES: usize = MAX_LINE_BYTES;

/// Appends stdout received before the subsystem reply to `pending`; `Err`,
/// appending nothing, once that would exceed [`MAX_PRE_REPLY_BYTES`].
fn append_pre_reply_output(pending: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    if pending.len().saturating_add(data.len()) > MAX_PRE_REPLY_BYTES {
        let head: Vec<u8> = pending.iter().chain(data).take(1024).copied().collect();
        return Err(PsrpError::protocol(format!(
            "SSH server sent unexpected output before the subsystem replied \
             (over {MAX_PRE_REPLY_BYTES} bytes): {}",
            quote_bytes(&head)
        )));
    }
    pending.extend_from_slice(data);
    Ok(())
}

/// Apply the policy. Returns `Ok(())` if the key should be accepted, or
/// an error describing the rejection reason for logging.
fn verify_host_key(
    policy: &HostKeyPolicy,
    host: &str,
    port: u16,
    key: &ssh_key::PublicKey,
) -> std::result::Result<(), String> {
    match policy {
        HostKeyPolicy::AcceptAny => Ok(()),
        HostKeyPolicy::Pinned(expected) => {
            let fp = key.fingerprint(HashAlg::Sha256);
            let actual = fp
                .sha256()
                .ok_or_else(|| "computed fingerprint was not SHA-256".to_string())?;
            if constant_time_eq(&actual, expected) {
                Ok(())
            } else {
                Err("pinned SHA-256 fingerprint does not match".to_string())
            }
        }
        HostKeyPolicy::KnownHosts(path) => verify_against_known_hosts(path, host, port, key),
    }
}

fn verify_against_known_hosts(
    path: &Path,
    host: &str,
    port: u16,
    key: &ssh_key::PublicKey,
) -> std::result::Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(
            "HOME/USERPROFILE not set; configure HostKeyPolicy::KnownHosts explicitly".to_string(),
        );
    }
    let contents = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read known_hosts file {}: {e}", path.display()))?;
    match known_hosts_verdict(&contents, host, port, key) {
        KnownHostsVerdict::Trusted => Ok(()),
        KnownHostsVerdict::Revoked => Err(format!(
            "host key for {host}:{port} explicitly revoked in {}",
            path.display()
        )),
        KnownHostsVerdict::NotTrusted => Err(format!(
            "no matching entry for {host}:{port} in {} — host key not trusted",
            path.display()
        )),
    }
}

/// What a `known_hosts` file says about one host key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KnownHostsVerdict {
    /// An unmarked entry for the host lists the key.
    Trusted,
    /// An `@revoked` entry for the host lists the key.
    Revoked,
    /// No entry vouches for the key.
    NotTrusted,
}

/// Look `key` up for `host:port` in the text of a `known_hosts` file the
/// way ssh(1) does: every entry, plain or hashed, is matched against the
/// one name from [`known_hosts_lookup_name`], keys are compared without
/// their comment, and a revocation wins over any entry that trusts the
/// key.
pub(crate) fn known_hosts_verdict(
    contents: &str,
    host: &str,
    port: u16,
    key: &ssh_key::PublicKey,
) -> KnownHostsVerdict {
    let lookup = known_hosts_lookup_name(host, port);
    let contents = normalize_known_hosts(contents);
    let mut trusted = false;
    for entry in KnownHosts::new(&contents) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // malformed line — skip silently like ssh(1)
        };
        if !host_matches_entry(&entry, &lookup) {
            continue;
        }
        // `PublicKey`'s `==` also compares the comment, which a line
        // copied from a `.pub` file carries and the server's key never does.
        let same_key = entry.public_key().key_data() == key.key_data();
        match entry.marker() {
            Some(Marker::Revoked) if same_key => return KnownHostsVerdict::Revoked,
            Some(Marker::Revoked) => continue,
            // Cert-authority entries are not currently honored — see
            // module docs. Treat them as non-matches.
            Some(Marker::CertAuthority) => continue,
            None => trusted |= same_key,
        }
    }
    if trusted {
        KnownHostsVerdict::Trusted
    } else {
        KnownHostsVerdict::NotTrusted
    }
}

/// ssh(1) splits a `known_hosts` line on any run of spaces and tabs; the
/// `ssh-key` parser wants exactly one space between fields and skips any
/// other line as malformed, an `@revoked` one included. Rewrite every
/// line with single spaces first.
fn normalize_known_hosts(contents: &str) -> String {
    contents
        .lines()
        .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The name ssh(1) looks a host up under in `known_hosts`: the host for
/// port 22, `[host]:port` for any other port, with the host as `ssh -G`
/// prints it (see [`canonical_host`]). It is also the name `ssh-keygen -H`
/// hashes.
pub(crate) fn known_hosts_lookup_name(host: &str, port: u16) -> String {
    let host = canonical_host(host);
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// A numeric address in its canonical form (`127.1` is `127.0.0.1`,
/// `[2001:DB8:0::1]` is `2001:db8::1`), as the resolver reads it and
/// ssh(1) rewrites it; any other host in lower case.
fn canonical_host(host: &str) -> String {
    let unbracketed = connect_host(host);
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        return ip.to_string();
    }
    if let Some(ip) = parse_inet_aton(host) {
        return ip.to_string();
    }
    host.to_ascii_lowercase()
}

/// The IPv4 forms `inet_aton(3)` accepts, which the system resolver and
/// so ssh(1) take as addresses: one to four dot-separated numbers, each
/// decimal, octal (leading `0`) or hexadecimal (`0x`), the last one
/// filling every byte the others leave.
fn parse_inet_aton(s: &str) -> Option<std::net::Ipv4Addr> {
    let mut parts = Vec::with_capacity(4);
    for part in s.split('.') {
        let (digits, radix) =
            if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
                (hex, 16)
            } else if part.len() > 1
                && let Some(octal) = part.strip_prefix('0')
            {
                (octal, 8)
            } else {
                (part, 10)
            };
        // `from_str_radix` would also take a sign.
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return None;
        }
        parts.push(u32::from_str_radix(digits, radix).ok()?);
        if parts.len() > 4 {
            return None;
        }
    }
    let (last, leading) = parts.split_last()?;
    if leading.iter().any(|&p| p > 0xff) {
        return None;
    }
    // Bits left for the last number: 32, 24, 16 or 8.
    let free_bits: u32 = match leading.len() {
        0 => 32,
        1 => 24,
        2 => 16,
        3 => 8,
        _ => return None,
    };
    if free_bits < 32 && last.checked_shr(free_bits)? != 0 {
        return None;
    }
    let high = leading
        .iter()
        .zip([24u32, 16, 8])
        .fold(0u32, |acc, (&p, shift)| acc | (p << shift));
    Some(std::net::Ipv4Addr::from(high | last))
}

/// ssh(1)'s own check on a host name (`ssh -G` refuses these with
/// "hostname contains invalid characters"): not empty, no leading `-`,
/// no whitespace or control character, none of ``'`"$\;&<>|(){}`` nor
/// the `known_hosts` list separator `,`.
fn valid_ssh_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "'`\"$\\;&<>|(){},".contains(c))
}

fn host_matches_entry(entry: &Entry, lookup: &str) -> bool {
    match entry.host_patterns() {
        HostPatterns::Patterns(patterns) => host_matches_patterns(patterns, lookup),
        HostPatterns::HashedName { salt, hash } => host_matches_hashed(salt, hash, lookup),
    }
}

/// OpenSSH-style host pattern matching against a name from
/// [`known_hosts_lookup_name`].
///
/// Supports:
/// * literal names (`example.com`, `[example.com]:2222`)
/// * glob wildcards `*` and `?`, which also cover the port
///   (`*` matches every host on every port, `[example.com]:*` every
///   non-default port of one host)
/// * `!pattern` negation — a single negation wins over any positive
///   match on the same line, mirroring ssh(1) behaviour
pub(crate) fn host_matches_patterns(patterns: &[String], lookup: &str) -> bool {
    let mut positive = false;
    for raw in patterns {
        let (negate, pattern) = match raw.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, raw.as_str()),
        };
        if !glob_match(pattern, lookup) {
            continue;
        }
        if negate {
            return false;
        }
        positive = true;
    }
    positive
}

pub(crate) fn glob_match(pattern: &str, target: &str) -> bool {
    glob_match_bytes(pattern.as_bytes(), target.as_bytes())
}

/// Iterative wildcard match with a single backtrack point.
///
/// The obvious recursive formulation ("on `*`, try every split") is
/// exponential: `*a*a*a*a*b` against a long run of `a`s explores every
/// way of distributing the target across the stars, and it recurses once
/// per target byte on top of that. Since patterns come from a
/// `known_hosts` file and the host name comes from the connection being
/// validated, that turns host-key verification into a denial of service
/// — the connection hangs instead of being accepted or refused.
///
/// This version keeps one backtrack position (the most recent `*` and
/// how much of the target it had consumed), which is enough for a
/// pattern language with only `*` and `?`. Worst case is `O(n * m)`
/// with no recursion at all.
fn glob_match_bytes(pattern: &[u8], target: &[u8]) -> bool {
    let mut pat = pattern;
    let mut tgt = target;
    // The pattern just past the last `*` seen, and the target from where
    // that star started consuming.
    let mut star: Option<(&[u8], &[u8])> = None;

    while let Some((&byte, tgt_rest)) = tgt.split_first() {
        match pat.split_first() {
            Some((b'*', rest)) => {
                pat = rest;
                star = Some((rest, tgt));
            }
            Some((b'?', rest)) => {
                pat = rest;
                tgt = tgt_rest;
            }
            Some((c, rest)) if c.eq_ignore_ascii_case(&byte) => {
                pat = rest;
                tgt = tgt_rest;
            }
            // Mismatch: let the last `*` swallow one more target byte.
            _ => match star.and_then(|(resume, from)| Some((resume, from.get(1..)?))) {
                Some((resume, after)) => {
                    pat = resume;
                    tgt = after;
                    star = Some((resume, after));
                }
                None => return false,
            },
        }
    }

    // The target is exhausted; only trailing `*`s may remain.
    pat.iter().all(|&c| c == b'*')
}

pub(crate) fn host_matches_hashed(salt: &[u8], expected: &[u8; 20], host: &str) -> bool {
    // OpenSSH refuses a line whose salt is not exactly one SHA-1 digest
    // long, so it never trusts what that line names.
    if salt.len() != expected.len() {
        return false;
    }
    let mut mac = match Hmac::<Sha1>::new_from_slice(salt) {
        Ok(m) => m,
        Err(_) => return false,
    };
    mac.update(host.as_bytes());
    mac.verify_slice(expected).is_ok()
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xor = std::hint::black_box(x) ^ std::hint::black_box(y);
        diff = std::hint::black_box(diff | xor);
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_config_builder_sets_every_field() {
        let cfg = SshConfig::new("host.example", "admin", SshAuth::Agent)
            .with_port(2222)
            .with_subsystem("pwsh")
            .with_connect_timeout(Duration::from_secs(5))
            .with_ack_timeout(Duration::from_secs(120))
            .with_host_key_policy(HostKeyPolicy::AcceptAny);

        assert_eq!(cfg.host, "host.example");
        assert_eq!(cfg.username, "admin");
        assert!(matches!(cfg.auth, SshAuth::Agent));
        assert_eq!(cfg.port, 2222);
        assert_eq!(cfg.subsystem, "pwsh");
        assert_eq!(cfg.connect_timeout, Duration::from_secs(5));
        assert_eq!(cfg.ack_timeout, Duration::from_secs(120));
        assert!(matches!(cfg.host_key_policy, HostKeyPolicy::AcceptAny));
    }

    #[test]
    fn ack_timeout_defaults_to_sixty_seconds() {
        let cfg = SshConfig::new("host.example", "admin", SshAuth::Agent);
        assert_eq!(cfg.ack_timeout, Duration::from_secs(60));
    }

    #[tokio::test]
    async fn connect_refuses_a_zero_ack_timeout_before_any_network() {
        let config = SshConfig::new("host.example", "u", SshAuth::Agent)
            .with_connect_timeout(Duration::from_secs(2))
            .with_ack_timeout(Duration::ZERO);
        let err = SshPsrpTransport::connect(config).await.unwrap_err();
        assert!(err.to_string().contains("ack_timeout"), "{err}");
    }

    #[test]
    fn ssh_config_new_keeps_the_safe_defaults() {
        let cfg = SshConfig::new("h", "u", SshAuth::Agent);
        let defaults = SshConfig::default();
        assert_eq!(cfg.port, defaults.port);
        assert_eq!(cfg.subsystem, defaults.subsystem);
        assert_eq!(cfg.connect_timeout, defaults.connect_timeout);
        // Host-key checking must not be weakened by using the builder.
        assert!(matches!(cfg.host_key_policy, HostKeyPolicy::KnownHosts(_)));
    }

    #[test]
    fn ssh_config_defaults() {
        let cfg = SshConfig::default();
        assert_eq!(cfg.port, 22);
        assert_eq!(cfg.subsystem, "powershell");
        assert_eq!(cfg.connect_timeout, Duration::from_secs(30));
        assert!(matches!(cfg.host_key_policy, HostKeyPolicy::KnownHosts(_)));
    }

    #[test]
    fn ssh_auth_variants() {
        let _pw = SshAuth::Password("secret".into());
        let _key = SshAuth::PrivateKey {
            path: PathBuf::from("/home/user/.ssh/id_rsa"),
            passphrase: None,
        };
        let _agent = SshAuth::Agent;
    }

    #[test]
    fn debug_format() {
        let s = format!(
            "{:?}",
            SshConfig {
                host: "test".into(),
                ..SshConfig::default()
            }
        );
        assert!(s.contains("test"));
    }

    #[test]
    fn glob_matches_literal_and_wildcards() {
        assert!(glob_match("example.com", "example.com"));
        assert!(glob_match("EXAMPLE.com", "example.com")); // case-insensitive
        assert!(!glob_match("example.com", "other.com"));
        assert!(glob_match("*.example.com", "host.example.com"));
        assert!(!glob_match("*.example.com", "example.com"));
        assert!(glob_match("h?st", "host"));
        assert!(!glob_match("h?st", "hoost"));
    }

    #[test]
    fn glob_matches_star_edge_cases() {
        assert!(glob_match("*", ""));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("**", "anything"));
        assert!(glob_match("a*", "a"));
        assert!(glob_match("*a", "a"));
        assert!(glob_match("a*b*c", "abc"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
        assert!(!glob_match("*?", ""));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "x"));
        // A `*` must still be able to consume nothing at the very end.
        assert!(glob_match("host*", "host"));
    }

    #[test]
    fn glob_backtracks_to_the_last_star() {
        assert!(glob_match("*ab*c", "aabxabc"));
        assert!(!glob_match("*ab*c", "aabxab"));
        assert!(glob_match("a*?b", "axxyb"));
        assert!(!glob_match("a*?b", "ab"));
    }

    #[test]
    fn inet_aton_rejects_overflowing_last_part() {
        assert_eq!(parse_inet_aton("1.2.3.256"), None);
        assert_eq!(parse_inet_aton("1.16777216"), None);
        assert_eq!(parse_inet_aton("4294967296"), None);
        assert_eq!(parse_inet_aton("1.2.3.4.5"), None);
        assert_eq!(
            parse_inet_aton("1.65535"),
            Some(std::net::Ipv4Addr::new(1, 0, 255, 255))
        );
    }

    #[test]
    fn inet_aton_accepts_one_and_three_parts() {
        use std::net::Ipv4Addr;
        // One number fills all 32 bits.
        assert_eq!(parse_inet_aton("2130706433"), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(parse_inet_aton("0x7f000001"), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(parse_inet_aton("4294967295"), Some(Ipv4Addr::BROADCAST));
        // Three numbers: the last one fills the low 16 bits.
        assert_eq!(
            parse_inet_aton("1.2.65535"),
            Some(Ipv4Addr::new(1, 2, 255, 255))
        );
        assert_eq!(parse_inet_aton("1.2.65536"), None);
        assert_eq!(parse_inet_aton("127.0.1"), Some(Ipv4Addr::LOCALHOST));
    }

    /// Regression: the previous recursive matcher explored every way of
    /// splitting the target across the stars, so this pattern took
    /// exponential time and hung host-key verification. Found by the
    /// `known_hosts_match` fuzz target.
    #[test]
    fn glob_match_is_not_exponential() {
        let pattern = "*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let target = "a".repeat(256);
        let start = std::time::Instant::now();
        assert!(!glob_match(pattern, &target));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "glob_match took {:?} — backtracking blew up again",
            start.elapsed()
        );
    }

    fn patterns_match(patterns: &[&str], host: &str, port: u16) -> bool {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_string()).collect();
        host_matches_patterns(&patterns, &known_hosts_lookup_name(host, port))
    }

    fn entry_matches(entry: &Entry, host: &str, port: u16) -> bool {
        host_matches_entry(entry, &known_hosts_lookup_name(host, port))
    }

    #[test]
    fn pattern_match_respects_port_brackets() {
        assert!(patterns_match(&["[example.com]:2222"], "example.com", 2222));
        assert!(!patterns_match(&["[example.com]:2222"], "example.com", 22));
        // bare pattern matches default port only
        assert!(patterns_match(&["example.com"], "example.com", 22));
        assert!(!patterns_match(&["example.com"], "example.com", 2222));
    }

    #[test]
    fn pattern_negation_overrides_positive_match() {
        let patterns = ["*.example.com", "!evil.example.com"];
        assert!(patterns_match(&patterns, "good.example.com", 22));
        assert!(!patterns_match(&patterns, "evil.example.com", 22));
    }

    #[test]
    fn hashed_host_match_via_hmac_sha1() {
        // Reproduce ssh-keygen's hashed-host derivation for `host.example.com`.
        let host = "host.example.com";
        let salt =
            b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\x11\x12\x13\x14";
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(host.as_bytes());
        let expected: [u8; 20] = mac.finalize().into_bytes().into();
        assert!(host_matches_hashed(salt, &expected, host));
        // A different host must not match.
        assert!(!host_matches_hashed(salt, &expected, "other.example.com"));
    }

    /// The `|1|salt|hash` form `ssh-keygen -H` writes for `name`.
    fn hashed_name(name: &str) -> String {
        let salt: Vec<u8> = (1u8..=20).collect();
        hashed_name_with_salt(name, &salt)
    }

    fn hashed_name_with_salt(name: &str, salt: &[u8]) -> String {
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(name.as_bytes());
        let hash: [u8; 20] = mac.finalize().into_bytes().into();
        HostPatterns::HashedName {
            salt: salt.to_vec(),
            hash,
        }
        .to_string()
    }

    fn hashed_entry(name: &str) -> Entry {
        format!("{} {KEY}", hashed_name(name)).parse().unwrap()
    }

    #[test]
    fn hashed_entry_for_default_port_does_not_match_other_port() {
        let entry = hashed_entry("host.example.com");
        assert!(entry_matches(&entry, "host.example.com", 22));
        assert!(!entry_matches(&entry, "host.example.com", 2222));
    }

    #[test]
    fn hashed_entry_for_non_default_port_uses_bracketed_form() {
        // OpenSSH hashes `[host]:port` when the port is not 22.
        let entry = hashed_entry("[host.example.com]:2222");
        assert!(entry_matches(&entry, "host.example.com", 2222));
        assert!(!entry_matches(&entry, "host.example.com", 22));
        assert!(!entry_matches(&entry, "host.example.com", 2223));
    }

    #[test]
    fn ssh_auth_debug_redacts_secrets() {
        let pw = format!("{:?}", SshAuth::Password("hunter2".into()));
        assert!(!pw.contains("hunter2"), "{pw}");
        let key = format!(
            "{:?}",
            SshAuth::PrivateKey {
                path: PathBuf::from("/k"),
                passphrase: Some("hunter2".into()),
            }
        );
        assert!(!key.contains("hunter2"), "{key}");
        assert!(key.contains("/k"), "{key}");
        let cfg = SshConfig::new("h", "u", SshAuth::Password("hunter2".into()));
        assert!(!format!("{cfg:?}").contains("hunter2"));
    }

    #[test]
    fn ssh_auth_keeps_secrets_in_secret_strings() {
        // Compiles only while the fields are `SecretString`s (a `String`
        // has no `expose_secret`), the type that wipes them on drop.
        let SshAuth::Password(pw) = SshAuth::Password("hunter2".into()) else {
            unreachable!()
        };
        assert_eq!(pw.expose_secret(), "hunter2");
        let key = SshAuth::PrivateKey {
            path: PathBuf::from("/k"),
            passphrase: Some("hunter2".into()),
        };
        let SshAuth::PrivateKey { passphrase, .. } = key else {
            unreachable!()
        };
        assert_eq!(
            passphrase.as_ref().map(ExposeSecret::expose_secret),
            Some("hunter2")
        );
    }

    // Lines produced by `ssh-keygen -H` (OpenSSH) from a plain known_hosts
    // file; unlike the tests above they do not reuse our own HMAC, so a
    // regression in the derivation cannot cancel itself out.
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
    // `ssh-keygen -F host.example.com` finds this line.
    const OPENSSH_HASHED_PORT_22: &str =
        "|1|lYwLrkkXUy8VYdhIoABoFOAIbjw=|mkD0YR/iu/f+3KCw7RERu6gNQ2Y=";
    // `ssh-keygen -F '[host.example.com]:2222'` finds this line.
    const OPENSSH_HASHED_PORT_2222: &str =
        "|1|cozVwoXi94RwYGBCGJ9g1AW6EFc=|Vv+J4nPh4vRAM5fgFqPFI0TlKS8=";

    #[test]
    fn openssh_generated_hashed_entries_match() {
        let e22: Entry = format!("{OPENSSH_HASHED_PORT_22} {KEY}").parse().unwrap();
        assert!(entry_matches(&e22, "host.example.com", 22));
        assert!(!entry_matches(&e22, "host.example.com", 2222));
        assert!(!entry_matches(&e22, "other.example.com", 22));
        let e2222: Entry = format!("{OPENSSH_HASHED_PORT_2222} {KEY}").parse().unwrap();
        assert!(entry_matches(&e2222, "host.example.com", 2222));
        assert!(!entry_matches(&e2222, "host.example.com", 22));
        assert!(!entry_matches(&e2222, "other.example.com", 2222));
    }

    #[test]
    fn constant_time_eq_basic() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn known_hosts_rejects_when_file_missing() {
        let dummy_key: ssh_key::PublicKey =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio"
                .parse()
                .unwrap();
        let policy = HostKeyPolicy::KnownHosts("/this/path/does/not/exist".into());
        let err = verify_host_key(&policy, "example.com", 22, &dummy_key).unwrap_err();
        assert!(err.contains("known_hosts"));
    }

    #[test]
    fn known_hosts_accepts_matching_plain_entry() {
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let tmp = std::env::temp_dir().join(format!("psrp_known_hosts_{}", std::process::id()));
        std::fs::write(&tmp, format!("example.com {key_str}\n")).unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        verify_host_key(&policy, "example.com", 22, &key).unwrap();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_rejects_non_matching_host() {
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let tmp = std::env::temp_dir().join(format!("psrp_known_hosts_no_{}", std::process::id()));
        std::fs::write(&tmp, format!("example.com {key_str}\n")).unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        let err = verify_host_key(&policy, "different.com", 22, &key).unwrap_err();
        assert!(err.contains("no matching entry"));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn pinned_fingerprint_matches() {
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let fp = key.fingerprint(HashAlg::Sha256);
        let raw = fp.sha256().unwrap();
        let policy = HostKeyPolicy::Pinned(raw);
        verify_host_key(&policy, "irrelevant", 22, &key).unwrap();
        // Mutate a byte to force a mismatch.
        let mut bad = raw;
        bad[0] ^= 0xff;
        let policy_bad = HostKeyPolicy::Pinned(bad);
        assert!(verify_host_key(&policy_bad, "irrelevant", 22, &key).is_err());
    }

    #[test]
    fn accept_any_returns_ok() {
        let key: ssh_key::PublicKey =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio"
                .parse()
                .unwrap();
        verify_host_key(&HostKeyPolicy::AcceptAny, "x", 22, &key).unwrap();
    }

    /// Build a uniquely-named temp file path keyed on the test name and
    /// pid. Avoids collisions when tests run in parallel.
    fn tmp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "psrp_known_hosts_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn known_hosts_revoked_entry_blocks_matching_key() {
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let tmp = tmp_path("revoked");
        std::fs::write(&tmp, format!("@revoked example.com {key_str}\n")).unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        let err = verify_host_key(&policy, "example.com", 22, &key).unwrap_err();
        assert!(
            err.contains("revoked"),
            "expected revoked rejection, got: {err}"
        );
        // Both rejections name the host and the port.
        assert!(err.contains("example.com:22"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_revoked_entry_with_different_key_does_not_falsely_block() {
        // @revoked applies only to the listed key. A different key for
        // the same host must still be evaluated against the rest of the
        // file rather than blanket-rejected.
        let revoked_key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let trusted_key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILRzpKj+f5Lzt8O6XsBRSJZNwZpRm9rA0kRNH4yp1ZxN";
        let trusted: ssh_key::PublicKey = trusted_key_str.parse().unwrap();
        let tmp = tmp_path("revoked_other_key");
        std::fs::write(
            &tmp,
            format!("@revoked example.com {revoked_key}\nexample.com {trusted_key_str}\n"),
        )
        .unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        verify_host_key(&policy, "example.com", 22, &trusted).unwrap();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_cert_authority_entry_does_not_grant_trust() {
        // @cert-authority is currently unsupported — the key it lists
        // must not be treated as a directly-trusted host key.
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let tmp = tmp_path("cert_authority");
        std::fs::write(&tmp, format!("@cert-authority *.example.com {key_str}\n")).unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        let err = verify_host_key(&policy, "host.example.com", 22, &key).unwrap_err();
        assert!(
            err.contains("no matching entry"),
            "@cert-authority must not grant direct trust, got: {err}"
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_hashed_entry_full_file_roundtrip() {
        use ssh_key::known_hosts::{Entry, HostPatterns};
        // Build a real hashed entry using HMAC-SHA1, render it via the
        // ssh-key HostPatterns serializer (which handles the base64
        // encoding), write it to a file, then verify end-to-end through
        // verify_host_key.
        let host = "secret.example.com";
        let salt: Vec<u8> =
            b"\x21\x22\x23\x24\x25\x26\x27\x28\x29\x2a\x2b\x2c\x2d\x2e\x2f\x30\x31\x32\x33\x34"
                .to_vec();
        let mut mac = Hmac::<Sha1>::new_from_slice(&salt).unwrap();
        mac.update(host.as_bytes());
        let hash: [u8; 20] = mac.finalize().into_bytes().into();
        let patterns = HostPatterns::HashedName {
            salt: salt.clone(),
            hash,
        };
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let line = format!("{} {key_str}", patterns.to_string());
        // Sanity: the line we just built is a parseable Entry.
        line.parse::<Entry>().unwrap();
        let tmp = tmp_path("hashed");
        std::fs::write(&tmp, format!("{line}\n")).unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        verify_host_key(&policy, host, 22, &key).unwrap();
        // Different hostname does not match the same hashed entry.
        let err = verify_host_key(&policy, "other.example.com", 22, &key).unwrap_err();
        assert!(err.contains("no matching entry"));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_iterates_through_multiple_entries() {
        let trusted_key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let other_key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILRzpKj+f5Lzt8O6XsBRSJZNwZpRm9rA0kRNH4yp1ZxN";
        let trusted: ssh_key::PublicKey = trusted_key_str.parse().unwrap();
        let tmp = tmp_path("multi");
        // Match buried at line 4 of 5.
        std::fs::write(
            &tmp,
            format!(
                "github.com {other_key_str}\n\
                 gitlab.example {other_key_str}\n\
                 # comment line followed by blank\n\
                 \n\
                 example.com {trusted_key_str}\n\
                 backup.example.com {other_key_str}\n",
            ),
        )
        .unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        verify_host_key(&policy, "example.com", 22, &trusted).unwrap();
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn known_hosts_skips_malformed_lines_and_still_accepts_valid_entry() {
        let key_str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB9dG4kjRhQTtWTVzd2t27+t0DEHBPW7iOD23TUiYLio";
        let key: ssh_key::PublicKey = key_str.parse().unwrap();
        let tmp = tmp_path("malformed");
        std::fs::write(
            &tmp,
            format!(
                "this is not a valid known_hosts entry at all\n\
                 |1|incomplete-hashed-host-line\n\
                 example.com {key_str}\n\
                 @nonsense-marker example.com {key_str}\n",
            ),
        )
        .unwrap();
        let policy = HostKeyPolicy::KnownHosts(tmp.clone());
        verify_host_key(&policy, "example.com", 22, &key).unwrap();
        let _ = std::fs::remove_file(&tmp);
    }

    /// The verdict of `contents` on `KEY` as russh hands it over: key data
    /// only, no comment.
    fn verdict(contents: &str, host: &str, port: u16) -> KnownHostsVerdict {
        let key: ssh_key::PublicKey = KEY.parse().unwrap();
        let key = ssh_key::PublicKey::from(key.key_data().clone());
        known_hosts_verdict(contents, host, port, &key)
    }

    #[test]
    fn revoked_wildcard_applies_on_every_port() {
        // The sshd(8) manual's own example. OpenSSH looks `[host]:2222`
        // up for port 2222, and `*` matches that too.
        let file = format!("@revoked * {KEY}\n[host.example.com]:2222 {KEY}\n");
        assert_eq!(
            verdict(&file, "host.example.com", 2222),
            KnownHostsVerdict::Revoked
        );
    }

    #[test]
    fn port_wildcard_pattern_matches_any_non_default_port() {
        let file = format!("[host.example.com]:* {KEY}\n");
        assert_eq!(
            verdict(&file, "host.example.com", 2222),
            KnownHostsVerdict::Trusted
        );
        // Port 22 is looked up as the bare name, which has no brackets.
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::NotTrusted
        );
    }

    #[test]
    fn bracketed_default_port_is_not_the_openssh_lookup_name() {
        // ssh(1) never writes `[host]:22` and never looks it up.
        let file = format!("[host.example.com]:22 {KEY}\n");
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::NotTrusted
        );
    }

    #[test]
    fn hashed_entry_matches_whatever_the_host_name_case() {
        let file = format!("{} {KEY}\n", hashed_name("host.example.com"));
        assert_eq!(
            verdict(&file, "Host.Example.COM", 22),
            KnownHostsVerdict::Trusted
        );
    }

    #[test]
    fn hashed_revocation_applies_whatever_the_host_name_case() {
        let file = format!(
            "@revoked {} {KEY}\n[*.example.com]:2222 {KEY}\n",
            hashed_name("[host.example.com]:2222")
        );
        assert_eq!(
            verdict(&file, "Host.Example.COM", 2222),
            KnownHostsVerdict::Revoked
        );
    }

    #[test]
    fn trust_line_with_a_key_comment_still_trusts() {
        let file = format!("host.example.com {KEY} admin@laptop\n");
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::Trusted
        );
    }

    #[test]
    fn revocation_with_a_key_comment_still_revokes() {
        // A line copied from a `.pub` file carries the key's comment; the
        // server's key never does.
        let file = format!("@revoked * {KEY} compromised\nhost.example.com {KEY}\n");
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::Revoked
        );
    }

    #[test]
    fn revocation_written_with_tabs_or_extra_spaces_still_revokes() {
        // ssh(1) splits fields on any run of spaces and tabs.
        let tabbed = KEY.replace(' ', "\t");
        for revoked in [
            format!("@revoked\t*\t{tabbed}"),
            format!("@revoked  * {KEY}"),
            format!("  @revoked * {KEY}"),
            format!("@revoked * {KEY}  \r"),
        ] {
            let file = format!("{revoked}\nhost.example.com {KEY}\n");
            assert_eq!(
                verdict(&file, "host.example.com", 22),
                KnownHostsVerdict::Revoked,
                "{revoked:?}"
            );
        }
    }

    #[test]
    fn trust_line_written_with_tabs_trusts() {
        let file = format!("host.example.com\t{}\n", KEY.replace(' ', "\t"));
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::Trusted
        );
    }

    #[test]
    fn numeric_hosts_are_looked_up_in_canonical_form() {
        // What `ssh -G <host>` prints as `hostname` (OpenSSH 10.0), except
        // the bracketed row: ssh(1) takes the port apart and the address
        // bare, whereas `SshConfig::host` may carry the brackets the
        // `host:port` connect string needs, so `[addr]` is read as `addr`.
        for (host, port, lookup) in [
            ("127.1", 22, "127.0.0.1"),
            ("0x7f.1", 22, "127.0.0.1"),
            ("017.0.0.1", 22, "15.0.0.1"),
            ("2001:DB8:0:0::1", 22, "2001:db8::1"),
            ("[2001:db8:0::1]", 2222, "[2001:db8::1]:2222"),
            ("Host.Example.COM", 2222, "[host.example.com]:2222"),
            // Not addresses: kept as written, in lower case.
            ("1.2.3.256", 22, "1.2.3.256"),
            ("256.1", 22, "256.1"),
            ("1.16777216", 22, "1.16777216"),
            ("+1", 22, "+1"),
            ("1.2.3.4.", 22, "1.2.3.4."),
        ] {
            assert_eq!(known_hosts_lookup_name(host, port), lookup, "{host}");
        }
    }

    #[test]
    fn revocation_of_an_address_applies_to_its_short_form() {
        let file = format!("@revoked 127.0.0.1 {KEY}\n127.* {KEY}\n");
        assert_eq!(verdict(&file, "127.1", 22), KnownHostsVerdict::Revoked);
    }

    #[test]
    fn hashed_entry_with_a_salt_that_is_not_20_bytes_is_ignored() {
        // OpenSSH refuses such a line: the salt is an HMAC-SHA1 key of
        // exactly the digest's length.
        let name = hashed_name_with_salt("host.example.com", &[7u8; 16]);
        let file = format!("{name} {KEY}\n");
        assert_eq!(
            verdict(&file, "host.example.com", 22),
            KnownHostsVerdict::NotTrusted
        );
    }

    #[test]
    fn hosts_ssh_refuses_are_refused() {
        for host in [
            "", "-x", "a b", "a\tb", "a\nb", "a\u{1}b", "a,b", "a;b", "a'b", "a`b", "a\"b", "a$b",
            "a\\b", "a&b", "a<b", "a>b", "a|b", "a(b", "a)b", "a{b", "a}b",
        ] {
            assert!(!valid_ssh_host(host), "{host:?} accepted");
        }
        for host in [
            "host.example.com",
            "a-b",
            "a*b",
            "[2001:db8::1]",
            "2001:db8::1",
            "fe80::1%eth0",
            "Host_1",
        ] {
            assert!(valid_ssh_host(host), "{host:?} refused");
        }
    }

    #[test]
    fn remote_stderr_is_logged_escaped_and_truncated() {
        let text = stderr_log_text(b"sshd: \x1b[2Jfake\r\x07\xe2\x80\xae \"ok\" \xff");
        assert_eq!(
            text,
            "sshd: \\u{1b}[2Jfake\\r\\u{7}\\u{202e} \"ok\" \u{FFFD}"
        );

        let long = stderr_log_text(&[b'e'; 5000]);
        assert_eq!(long, format!("{}…", "e".repeat(1024)));
    }

    #[test]
    fn output_before_the_subsystem_reply_is_capped() {
        let mut pending = Vec::new();
        append_pre_reply_output(&mut pending, b"hello from .bashrc\n").unwrap();
        assert_eq!(pending, b"hello from .bashrc\n");

        // Exactly at the cap: accepted.
        let fill = vec![b'x'; MAX_PRE_REPLY_BYTES - pending.len()];
        append_pre_reply_output(&mut pending, &fill).unwrap();
        assert_eq!(pending.len(), MAX_PRE_REPLY_BYTES);

        // One byte over: refused, quoting the start of the output, and
        // nothing more is buffered.
        let err = append_pre_reply_output(&mut pending, b"x").unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("SSH server sent unexpected output before the subsystem replied"),
            "{msg}"
        );
        assert!(msg.contains("\"hello from .bashrc\\nxxx"), "{msg}");
        assert_eq!(pending.len(), MAX_PRE_REPLY_BYTES);

        // One chunk over the cap on its own is refused too.
        let mut empty = Vec::new();
        assert!(append_pre_reply_output(&mut empty, &vec![0; MAX_PRE_REPLY_BYTES + 1]).is_err());
        assert_eq!(empty, Vec::<u8>::new());
    }

    #[tokio::test]
    async fn connect_refuses_an_invalid_host_before_any_network() {
        let config =
            SshConfig::new("a,b", "u", SshAuth::Agent).with_connect_timeout(Duration::from_secs(2));
        let err = SshPsrpTransport::connect(config).await.unwrap_err();
        assert!(err.to_string().contains("invalid SSH host"), "{err}");
    }

    #[test]
    fn default_known_hosts_path_never_falls_back_to_relative() {
        let home = std::env::temp_dir().join("psrp_home");
        let profile = std::env::temp_dir().join("psrp_profile");
        assert!(home.is_absolute());
        assert!(profile.is_absolute());

        // Prefer HOME when it is absolute.
        assert_eq!(
            default_known_hosts_path(Some(home.as_os_str()), Some(profile.as_os_str())),
            home.join(".ssh").join("known_hosts")
        );
        // Fall back to USERPROFILE when HOME is unset, empty, or relative.
        for bad_home in [None, Some(OsStr::new("")), Some(OsStr::new("relative/dir"))] {
            assert_eq!(
                default_known_hosts_path(bad_home, Some(profile.as_os_str())),
                profile.join(".ssh").join("known_hosts")
            );
        }
        // Never produce a relative `.ssh/known_hosts` when neither is usable.
        for (h, p) in [
            (None, None),
            (Some(OsStr::new("")), Some(OsStr::new(""))),
            (Some(OsStr::new("rel")), None),
            (None, Some(OsStr::new("rel"))),
        ] {
            let resolved = default_known_hosts_path(h, p);
            assert!(resolved.as_os_str().is_empty(), "got {resolved:?}");
        }
    }

    #[test]
    fn known_hosts_empty_path_fails_closed_with_clear_error() {
        let key: ssh_key::PublicKey = KEY.parse().unwrap();
        let policy = HostKeyPolicy::KnownHosts(PathBuf::new());
        let err = verify_host_key(&policy, "example.com", 22, &key).unwrap_err();
        assert!(err.contains("HOME/USERPROFILE"), "{err}");
        assert!(err.contains("HostKeyPolicy::KnownHosts"), "{err}");
    }

    #[test]
    fn connect_host_strips_outer_brackets() {
        assert_eq!(connect_host("example.com"), "example.com");
        assert_eq!(connect_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(connect_host("[127.0.0.1]"), "127.0.0.1");
        assert_eq!(connect_host("2001:db8::1"), "2001:db8::1");
        assert_eq!(connect_host("[2001:db8::1]"), "2001:db8::1");
        assert_eq!(connect_host("[fe80::1%eth0]"), "fe80::1%eth0");
        assert_eq!(connect_host("[unclosed"), "[unclosed");
        assert_eq!(connect_host("unopened]"), "unopened]");
    }

    #[test]
    fn host_matches_hashed_rejects_tampered_digest() {
        let host = "host.example.com";
        let salt = [0x42u8; 20];
        let mut mac = Hmac::<Sha1>::new_from_slice(&salt).unwrap();
        mac.update(host.as_bytes());
        let expected: [u8; 20] = mac.finalize().into_bytes().into();
        assert!(host_matches_hashed(&salt, &expected, host));
        for i in 0..expected.len() {
            let mut tampered = expected;
            tampered[i] ^= 0x01;
            assert!(!host_matches_hashed(&salt, &tampered, host), "byte {i}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn with_deadline_times_out_pending_future() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let err = with_deadline(deadline, std::future::pending::<()>(), || {
            PsrpError::protocol("timed out")
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");

        let val = with_deadline(deadline, async { 42u8 }, || {
            PsrpError::protocol("unexpected")
        })
        .await
        .unwrap();
        assert_eq!(val, 42);
    }

    #[tokio::test]
    async fn connect_refuses_zero_and_overflow_connect_timeout() {
        let zero =
            SshConfig::new("example.com", "u", SshAuth::Agent).with_connect_timeout(Duration::ZERO);
        let err = SshPsrpTransport::connect(zero).await.unwrap_err();
        assert!(err.to_string().contains("connect_timeout"), "{err}");

        let huge =
            SshConfig::new("example.com", "u", SshAuth::Agent).with_connect_timeout(Duration::MAX);
        let err = SshPsrpTransport::connect(huge).await.unwrap_err();
        assert!(err.to_string().contains("connect_timeout"), "{err}");
    }

    #[test]
    fn select_rsa_hash_refuses_legacy_sha1_only_and_defaults_to_sha256() {
        assert_eq!(
            select_rsa_hash(Some(Some(HashAlg::Sha512))),
            Ok(HashAlg::Sha512)
        );
        assert_eq!(
            select_rsa_hash(Some(Some(HashAlg::Sha256))),
            Ok(HashAlg::Sha256)
        );
        assert_eq!(select_rsa_hash(None), Ok(HashAlg::Sha256));
        let err = select_rsa_hash(Some(None)).unwrap_err();
        assert!(err.contains("SHA-1"), "{err}");
    }

    // ---------- Lot 1C: SSH agent authentication tests ----------

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_connect_reports_missing_or_bad_socket() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let err = connect_agent_unix_path(None, deadline).await.err().unwrap();
        assert!(err.to_string().contains("SSH_AUTH_SOCK"), "{err}");

        let err = connect_agent_unix_path(Some(OsStr::new("")), deadline)
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("SSH_AUTH_SOCK"), "{err}");

        let missing = std::env::temp_dir().join(format!("psrp-rs-no-agent-{}", Uuid::new_v4()));
        let err = connect_agent_unix_path(Some(missing.as_os_str()), deadline)
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("SSH agent connect"), "{err}");
    }

    /// Minimal in-process SSH server for testing `SshAuth::Agent` over an
    /// in-memory `tokio::io::DuplexStream` (zero TCP sockets).
    struct TestSshServerHandler {
        accepted_key: Option<ssh_key::PublicKey>,
        accepted_cert_key_id: Option<String>,
        reject_methods: Option<russh::MethodSet>,
        attempts: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl russh::server::Handler for TestSshServerHandler {
        type Error = russh::Error;

        #[expect(
            clippy::unused_async_trait_impl,
            reason = "signature is fixed by russh::server::Handler"
        )]
        async fn auth_publickey(
            &mut self,
            _user: &str,
            key: russh::server::VerifiedPublicKey<'_>,
        ) -> std::result::Result<russh::server::Auth, Self::Error> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let matches = self
                .accepted_key
                .as_ref()
                .is_some_and(|expected| expected.key_data() == key.public_key.key_data());
            if matches {
                Ok(russh::server::Auth::Accept)
            } else {
                Ok(russh::server::Auth::Reject {
                    proceed_with_methods: self.reject_methods.clone(),
                    partial_success: false,
                })
            }
        }

        #[expect(
            clippy::unused_async_trait_impl,
            reason = "signature is fixed by russh::server::Handler"
        )]
        async fn auth_openssh_certificate(
            &mut self,
            _user: &str,
            cert: &ssh_key::Certificate,
        ) -> std::result::Result<russh::server::Auth, Self::Error> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let matches = self
                .accepted_cert_key_id
                .as_deref()
                .is_some_and(|expected| expected == cert.key_id());
            if matches {
                Ok(russh::server::Auth::Accept)
            } else {
                Ok(russh::server::Auth::Reject {
                    proceed_with_methods: self.reject_methods.clone(),
                    partial_success: false,
                })
            }
        }
    }

    /// Connect an in-memory SSH client handle to a local `russh::server`.
    async fn spawn_in_memory_ssh_handle_with(
        accepted_key: Option<ssh_key::PublicKey>,
        accepted_cert_key_id: Option<String>,
        reject_methods: Option<russh::MethodSet>,
    ) -> (
        russh::client::Handle<ClientHandler>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let host_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let server_cfg = Arc::new(russh::server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::from_millis(0),
            auth_rejection_time_initial: Some(Duration::from_millis(0)),
            max_auth_attempts: MAX_AGENT_IDENTITIES + 16,
            ..russh::server::Config::default()
        });
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_attempts = Arc::clone(&attempts);
        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let handler = TestSshServerHandler {
                accepted_key,
                accepted_cert_key_id,
                reject_methods,
                attempts: server_attempts,
            };
            let _ = russh::server::run_stream(server_cfg, server_io, handler).await;
        });

        let client_cfg = Arc::new(russh::client::Config::default());
        let handler = ClientHandler {
            host: "in-memory".into(),
            port: 22,
            policy: HostKeyPolicy::AcceptAny,
        };
        let handle = russh::client::connect_stream(client_cfg, client_io, handler)
            .await
            .expect("in-memory SSH handshake");
        (handle, attempts)
    }

    async fn spawn_in_memory_ssh_handle(
        accepted_key: Option<ssh_key::PublicKey>,
    ) -> russh::client::Handle<ClientHandler> {
        spawn_in_memory_ssh_handle_with(accepted_key, None, None)
            .await
            .0
    }

    struct MockAgentEntry {
        blob: Vec<u8>,
        signer: russh::keys::PrivateKey,
    }

    /// Spawn a minimal in-memory SSH agent over `tokio::io::DuplexStream`
    /// holding `entries` (public keys and/or OpenSSH certificates). Records
    /// every `SIGN_REQUEST` flags value and whether `session-bind@openssh.com`
    /// was received.
    fn spawn_mock_agent_entries(
        entries: Vec<MockAgentEntry>,
        hang: bool,
        decline_first: bool,
        support_session_bind: bool,
    ) -> (
        AgentClient<tokio::io::DuplexStream>,
        Arc<std::sync::Mutex<Vec<u32>>>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        use russh::keys::signature::Signer as _;
        use russh::keys::ssh_encoding::{Decode, Encode};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const SSH_AGENT_FAILURE: u8 = 5;
        const SSH_AGENT_SUCCESS: u8 = 6;
        const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
        const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
        const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
        const SSH_AGENT_SIGN_RESPONSE: u8 = 14;
        const SSH_AGENTC_EXTENSION: u8 = 27;
        const SSH_AGENT_RSA_SHA2_256: u32 = 2;
        const SSH_AGENT_RSA_SHA2_512: u32 = 4;

        let seen_flags = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flags_log = Arc::clone(&seen_flags);
        let saw_bind = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bind_flag = Arc::clone(&saw_bind);
        let (mut server, client) = tokio::io::duplex(64 * 1024);

        tokio::spawn(async move {
            let mut declined_once = false;
            loop {
                let mut len_buf = [0u8; 4];
                if server.read_exact(&mut len_buf).await.is_err() {
                    break;
                }
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut body = vec![0u8; len];
                if server.read_exact(&mut body).await.is_err() {
                    break;
                }
                if hang {
                    std::future::pending::<()>().await;
                }
                let mut reply = Vec::new();
                match body.first().copied() {
                    Some(SSH_AGENTC_EXTENSION) => {
                        let mut reader = &body[1..];
                        let ext = String::decode(&mut reader).unwrap_or_default();
                        if ext == "session-bind@openssh.com" {
                            bind_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        reply.push(if support_session_bind {
                            SSH_AGENT_SUCCESS
                        } else {
                            SSH_AGENT_FAILURE
                        });
                    }
                    Some(SSH_AGENTC_REQUEST_IDENTITIES) => {
                        reply.push(SSH_AGENT_IDENTITIES_ANSWER);
                        (entries.len() as u32).encode(&mut reply).unwrap();
                        for entry in &entries {
                            entry.blob.encode(&mut reply).unwrap();
                            "test-key".encode(&mut reply).unwrap();
                        }
                    }
                    Some(SSH_AGENTC_SIGN_REQUEST) => {
                        let mut reader = &body[1..];
                        let blob = Vec::<u8>::decode(&mut reader).unwrap();
                        let data = Vec::<u8>::decode(&mut reader).unwrap();
                        let flags = u32::decode(&mut reader).unwrap();
                        flags_log.lock().unwrap().push(flags);

                        if decline_first && !declined_once {
                            declined_once = true;
                            reply.push(SSH_AGENT_FAILURE);
                        } else if let Some(entry) = entries.iter().find(|e| e.blob == blob) {
                            let sig = match entry.signer.key_data() {
                                ssh_key::private::KeypairData::Rsa(rsa_kp) => {
                                    let hash = if flags & SSH_AGENT_RSA_SHA2_512 != 0 {
                                        Some(HashAlg::Sha512)
                                    } else if flags & SSH_AGENT_RSA_SHA2_256 != 0 {
                                        Some(HashAlg::Sha256)
                                    } else {
                                        None
                                    };
                                    (rsa_kp, hash).try_sign(&data).unwrap()
                                }
                                other => other.try_sign(&data).unwrap(),
                            };
                            let mut sig_bytes = Vec::new();
                            sig.encode(&mut sig_bytes).unwrap();
                            reply.push(SSH_AGENT_SIGN_RESPONSE);
                            sig_bytes.encode(&mut reply).unwrap();
                        } else {
                            reply.push(SSH_AGENT_FAILURE);
                        }
                    }
                    _ => reply.push(SSH_AGENT_FAILURE),
                }
                let frame_len = (reply.len() as u32).to_be_bytes();
                if server.write_all(&frame_len).await.is_err()
                    || server.write_all(&reply).await.is_err()
                {
                    break;
                }
            }
        });

        (AgentClient::connect(client), seen_flags, saw_bind)
    }

    fn spawn_mock_agent(
        keys: Vec<russh::keys::PrivateKey>,
        hang: bool,
        decline_first: bool,
    ) -> (
        AgentClient<tokio::io::DuplexStream>,
        Arc<std::sync::Mutex<Vec<u32>>>,
    ) {
        let entries = keys
            .into_iter()
            .map(|signer| MockAgentEntry {
                blob: signer.public_key().to_bytes().unwrap(),
                signer,
            })
            .collect();
        let (agent, flags, _) = spawn_mock_agent_entries(entries, hang, decline_first, false);
        (agent, flags)
    }

    fn build_test_user_cert(
        ca_key: &russh::keys::PrivateKey,
        user_key: &russh::keys::PrivateKey,
        key_id: &str,
    ) -> ssh_key::Certificate {
        let mut builder = ssh_key::certificate::Builder::new_with_random_nonce(
            &mut rand::rng(),
            user_key.public_key(),
            0,
            u64::MAX,
        )
        .unwrap();
        builder.serial(1).unwrap();
        builder.key_id(key_id).unwrap();
        builder
            .cert_type(ssh_key::certificate::CertType::User)
            .unwrap();
        builder.valid_principal("alice").unwrap();
        builder.sign(ca_key).unwrap()
    }

    #[tokio::test]
    async fn agent_auth_rejects_empty_agent() {
        let mut handle = spawn_in_memory_ssh_handle(None).await;
        let (mut agent, _) = spawn_mock_agent(Vec::new(), false, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let err = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no identities"), "{err}");
    }

    #[tokio::test]
    async fn agent_auth_succeeds_with_ed25519_and_falls_back_past_rejected_key() {
        let wrong_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let right_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();

        let mut handle = spawn_in_memory_ssh_handle(Some(right_key.public_key().clone())).await;
        let (mut agent, _) = spawn_mock_agent(vec![wrong_key, right_key], false, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(result.success(), "expected auth success, got {result:?}");
    }

    #[tokio::test]
    async fn agent_auth_negotiates_rsa_sha2_and_authenticates() {
        let rsa_key = russh::keys::PrivateKey::random(
            &mut rand::rng(),
            ssh_key::Algorithm::Rsa { hash: None },
        )
        .unwrap();
        let mut handle = spawn_in_memory_ssh_handle(Some(rsa_key.public_key().clone())).await;
        let (mut agent, seen_flags) = spawn_mock_agent(vec![rsa_key], false, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(
            result.success(),
            "expected RSA agent auth success, got {result:?}"
        );

        let flags = seen_flags.lock().unwrap().clone();
        assert_eq!(flags.len(), 1, "expected one sign request, got {flags:?}");
        // RFC 8332: RSA-SHA2-256 (2) or RSA-SHA2-512 (4) must have been negotiated.
        assert!(
            flags[0] & (2 | 4) != 0,
            "expected RSA-SHA2 negotiation flag, got flags={}",
            flags[0]
        );
    }

    #[tokio::test]
    async fn agent_auth_authenticates_ed25519_and_rsa_certificates_and_binds_session() {
        let ca_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();

        // 1. Ed25519 OpenSSH user certificate + agent supporting session-bind@openssh.com.
        let ed_user =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let ed_cert = build_test_user_cert(&ca_key, &ed_user, "ed-cert");
        let (mut handle, _) =
            spawn_in_memory_ssh_handle_with(None, Some("ed-cert".into()), None).await;
        let (mut agent, _, saw_bind) = spawn_mock_agent_entries(
            vec![MockAgentEntry {
                blob: ed_cert.to_bytes().unwrap(),
                signer: ed_user,
            }],
            false,
            false,
            true,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(
            result.success(),
            "expected Ed25519 cert auth success: {result:?}"
        );
        assert!(
            saw_bind.load(std::sync::atomic::Ordering::SeqCst),
            "expected session-bind@openssh.com to be attempted"
        );

        // 2. RSA OpenSSH user certificate: must negotiate RSA-SHA2 flags.
        let rsa_user = russh::keys::PrivateKey::random(
            &mut rand::rng(),
            ssh_key::Algorithm::Rsa { hash: None },
        )
        .unwrap();
        let rsa_cert = build_test_user_cert(&ca_key, &rsa_user, "rsa-cert");
        let (mut handle, _) =
            spawn_in_memory_ssh_handle_with(None, Some("rsa-cert".into()), None).await;
        let (mut agent, seen_flags, _) = spawn_mock_agent_entries(
            vec![MockAgentEntry {
                blob: rsa_cert.to_bytes().unwrap(),
                signer: rsa_user,
            }],
            false,
            false,
            false,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(
            result.success(),
            "expected RSA cert auth success: {result:?}"
        );
        let flags = seen_flags.lock().unwrap().clone();
        assert_eq!(flags.len(), 1);
        assert!(
            flags[0] & (2 | 4) != 0,
            "expected RSA-SHA2 flag for RSA cert, got flags={}",
            flags[0]
        );
    }

    #[tokio::test]
    async fn agent_auth_stops_early_when_server_disallows_publickey() {
        let k1 =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let k2 =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let k3 =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();

        let password_only = russh::MethodSet::from(&[russh::MethodKind::Password][..]);
        let (mut handle, attempts) =
            spawn_in_memory_ssh_handle_with(None, None, Some(password_only)).await;
        let (mut agent, _) = spawn_mock_agent(vec![k1, k2, k3], false, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(!result.success());
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "must stop after server removes publickey from remaining_methods"
        );
    }

    #[tokio::test]
    async fn agent_auth_caps_identities_at_max_limit() {
        let accepted =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let dummy =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        // Put MAX_AGENT_IDENTITIES rejected keys before the accepted key: the
        // cap must prevent reaching the key beyond MAX_AGENT_IDENTITIES.
        let mut keys = vec![dummy; MAX_AGENT_IDENTITIES];
        keys.push(accepted.clone());

        let (mut handle, attempts) =
            spawn_in_memory_ssh_handle_with(Some(accepted.public_key().clone()), None, None).await;
        let (mut agent, _) = spawn_mock_agent(keys, false, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(
            !result.success(),
            "key past MAX_AGENT_IDENTITIES must not be tried"
        );
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            MAX_AGENT_IDENTITIES
        );
    }

    #[tokio::test]
    async fn agent_auth_continues_when_agent_declines_first_key_and_fails_cleanly_if_none_accepted()
    {
        let declined_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
        let fallback_key =
            russh::keys::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();

        // First key is accepted by the server so the agent is asked to sign,
        // declines it, and auth continues to the second key which is rejected.
        let mut handle = spawn_in_memory_ssh_handle(Some(declined_key.public_key().clone())).await;
        let (mut agent, _) = spawn_mock_agent(vec![declined_key, fallback_key], false, true);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let result = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap();
        assert!(!result.success(), "expected auth failure, got {result:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn agent_auth_respects_connect_timeout_deadline() {
        let mut handle = spawn_in_memory_ssh_handle(None).await;
        let (mut agent, _) = spawn_mock_agent(Vec::new(), true, false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);

        let err = authenticate_with_agent_client(&mut handle, "alice", &mut agent, deadline)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
    }
}
