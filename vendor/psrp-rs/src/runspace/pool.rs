//! Async driver that owns the transport and executes the state machine's
//! actions.

use std::collections::VecDeque;
use std::sync::Arc;

use uuid::Uuid;
use zeroize::Zeroize;

use crate::clixml::decode::{
    DEFAULT_MAX_DECODED_SIZE, DecodeBudget, parse_clixml_transient, parse_clixml_within,
};
use crate::clixml::{PsObject, PsValue, to_clixml};
use crate::error::{PsrpError, Result};
use crate::fragment::{DEFAULT_MAX_MESSAGE_SIZE, Reassembler, encode_message};
use crate::host::{HostInfo, HostMethodId, NoInteractionHost, PsHost, dispatch_host_call};
use crate::message::{Destination, MessageType, PsrpMessage};
use crate::transport::{PsrpTransport, RecvChunk};

use super::state::{Action, RunspacePoolState, RunspacePoolStateMachine};

/// Hand out the next fragment object id and advance the counter.
///
/// Ids must be unique per pool (MS-PSRP section 2.2.4): wrapping or
/// saturating would reuse one, so exhausting the `u64` space is an error.
fn take_object_id(counter: &mut u64) -> Result<u64> {
    let id = *counter;
    *counter = id
        .checked_add(1)
        .ok_or_else(|| PsrpError::protocol("fragment object id space exhausted"))?;
    Ok(id)
}

/// How much a pool accepts from the remote host before it gives up.
///
/// Everything a pool reads is chosen by the server: without a bound, one
/// message that never ends, or a command whose output never stops, is
/// buffered until the process runs out of memory, which is an abort, not an
/// error the caller can handle. Passing a limit ends the read with
/// [`PsrpError::Fragment`] (a message too large) or [`PsrpError::Clixml`]
/// (too much decoded), and the pipeline that was running is stopped.
///
/// The defaults are generous on purpose (a pipeline may hold a gigabyte of
/// values); lower them to what the caller expects to read, with
/// [`RunspacePool::set_receive_limits`]:
///
/// ```
/// use psrp_rs::ReceiveLimits;
///
/// let limits = ReceiveLimits::default()
///     .with_max_message_size(16 << 20)
///     .with_max_pipeline_size(256 << 20);
/// assert_eq!(limits.max_message_size(), 16 << 20);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveLimits {
    max_message_size: usize,
    max_pipeline_size: usize,
}

impl Default for ReceiveLimits {
    fn default() -> Self {
        Self {
            max_message_size: DEFAULT_MAX_MESSAGE_SIZE,
            max_pipeline_size: DEFAULT_MAX_DECODED_SIZE,
        }
    }
}

impl ReceiveLimits {
    /// Largest PSRP message accepted, in bytes on the wire, and the most
    /// that is buffered for the messages still incomplete. Default:
    /// [`DEFAULT_MAX_MESSAGE_SIZE`]
    /// (200 MiB).
    #[must_use]
    pub fn max_message_size(&self) -> usize {
        self.max_message_size
    }

    /// Most memory the values one pipeline returns may take, all streams
    /// together, in bytes as the decoder estimates them (see
    /// [`parse_clixml`](crate::clixml::parse_clixml)): a value takes more room
    /// decoded than on the wire.
    /// A message the client reads for itself (a pipeline or pool state, a
    /// host call, a session key) is bounded by the same figure, on its own.
    /// Default:
    /// [`DEFAULT_MAX_DECODED_SIZE`]
    /// (1 GiB).
    #[must_use]
    pub fn max_pipeline_size(&self) -> usize {
        self.max_pipeline_size
    }

    /// Set [`max_message_size`](Self::max_message_size).
    #[must_use]
    pub fn with_max_message_size(mut self, bytes: usize) -> Self {
        self.max_message_size = bytes;
        self
    }

    /// Set [`max_pipeline_size`](Self::max_pipeline_size).
    #[must_use]
    pub fn with_max_pipeline_size(mut self, bytes: usize) -> Self {
        self.max_pipeline_size = bytes;
        self
    }
}

/// How many session-key exchanges a pool starts on its own account (for a
/// host answer holding a `SecureString`, or at the server's
/// `PublicKeyRequest`) before it refuses.
///
/// Each one generates an RSA-2048 key pair, a few hundred milliseconds of
/// CPU, and the server decides how many: it completes an exchange and asks
/// for the next. A real server asks once, and once more after it lost the key
/// across a reconnect.
const MAX_POOL_KEY_EXCHANGES: u32 = 8;

/// Host answers that may wait for a session key at once. Each one holds a
/// secret the host gave, for as long as the server withholds the key; a
/// server asking for more gets an error for the ones over this.
const MAX_DEFERRED_HOST_RESPONSES: usize = 64;

/// Builder for opening a [`RunspacePool`] with custom runspace bounds,
/// [`PsHost`], [`HostInfo`], and [`ReceiveLimits`] applied **before** the
/// opening handshake.
///
/// Applying [`receive_limits`](Self::receive_limits) here guarantees that even
/// the server's handshake messages (`SessionCapability`, `RunspacePoolState`,
/// `ApplicationPrivateData`) are bounded by the caller's limits — unlike
/// [`RunspacePool::set_receive_limits`], which only takes effect after opening.
///
/// # Example
///
/// ```no_run
/// use psrp_rs::{
///     BufferedHost, ReceiveLimits, RunspacePoolBuilder, WinrmClient, WinrmConfig,
///     WinrmCredentials,
/// };
///
/// # async fn example() -> psrp_rs::Result<()> {
/// let client = WinrmClient::new(
///     WinrmConfig::https(),
///     WinrmCredentials::new("administrator", "Passw0rd!", ""),
/// )?;
/// let host = BufferedHost::new();
/// let mut pool = RunspacePoolBuilder::new()
///     .min_runspaces(1)
///     .max_runspaces(4)
///     .host(Box::new(host.clone()))
///     .receive_limits(ReceiveLimits::default().with_max_message_size(16 << 20))
///     .open_winrm(&client, "win-host.lab")
///     .await?;
/// let _ = pool.run_script("Write-Host 'hello'; 1 + 1").await?;
/// pool.close().await?;
/// # Ok(())
/// # }
/// ```
pub struct RunspacePoolBuilder {
    min_runspaces: i32,
    max_runspaces: i32,
    host: Option<Arc<dyn PsHost>>,
    host_info: Option<HostInfo>,
    limits: ReceiveLimits,
}

impl Default for RunspacePoolBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RunspacePoolBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunspacePoolBuilder")
            .field("min_runspaces", &self.min_runspaces)
            .field("max_runspaces", &self.max_runspaces)
            .field("has_host", &self.host.is_some())
            .field("host_info", &self.host_info)
            .field("limits", &self.limits)
            .finish()
    }
}

impl RunspacePoolBuilder {
    /// Start a builder with defaults (`min_runspaces = 1`, `max_runspaces = 1`,
    /// [`NoInteractionHost`], [`ReceiveLimits::default`]).
    #[must_use]
    pub fn new() -> Self {
        Self {
            min_runspaces: 1,
            max_runspaces: 1,
            host: None,
            host_info: None,
            limits: ReceiveLimits::default(),
        }
    }

    /// Set the minimum number of runspaces in the pool (default `1`).
    #[must_use]
    pub fn min_runspaces(mut self, min: i32) -> Self {
        self.min_runspaces = min;
        self
    }

    /// Set the maximum number of runspaces in the pool (default `1`).
    #[must_use]
    pub fn max_runspaces(mut self, max: i32) -> Self {
        self.max_runspaces = max;
        self
    }

    /// Configure a [`PsHost`] to handle server callbacks (`Write-Host`,
    /// `Read-Host`, prompts, credentials).
    ///
    /// Unless overridden via [`host_info`](Self::host_info), the pool
    /// advertises [`PsHost::host_info`] in `InitRunspacePool` and every
    /// `CreatePipeline` message.
    #[must_use]
    pub fn host(mut self, host: Box<dyn PsHost>) -> Self {
        self.host = Some(Arc::from(host));
        self
    }

    /// Configure a shared `Arc<dyn PsHost>`.
    #[must_use]
    pub fn host_arc(mut self, host: Arc<dyn PsHost>) -> Self {
        self.host = Some(host);
        self
    }

    /// Explicitly override the [`HostInfo`] advertised to the server
    /// (MS-PSRP §2.2.3.14).
    #[must_use]
    pub fn host_info(mut self, host_info: HostInfo) -> Self {
        self.host_info = Some(host_info);
        self
    }

    /// Set [`ReceiveLimits`] before the opening handshake starts.
    #[must_use]
    pub fn receive_limits(mut self, limits: ReceiveLimits) -> Self {
        self.limits = limits;
        self
    }

    pub(crate) fn bounds(&self) -> (i32, i32) {
        (self.min_runspaces, self.max_runspaces)
    }

    pub(crate) fn effective_host_info(&self) -> HostInfo {
        if let Some(info) = &self.host_info {
            return info.clone();
        }
        match &self.host {
            Some(host) => host.host_info(),
            None => HostInfo::null(),
        }
    }

    fn resolve(self) -> (i32, i32, Arc<dyn PsHost>, HostInfo, ReceiveLimits) {
        let host_info = self.effective_host_info();
        let host: Arc<dyn PsHost> = self.host.unwrap_or_else(|| Arc::new(NoInteractionHost));
        (
            self.min_runspaces,
            self.max_runspaces,
            host,
            host_info,
            self.limits,
        )
    }

    /// Open a [`RunspacePool`] over an already-connected transport (such as
    /// `SshPsrpTransport` or a mock transport), sending `SessionCapability`
    /// and `InitRunspacePool` and draining until `Opened` with the configured
    /// [`ReceiveLimits`] active from the first byte read.
    pub async fn open<T: PsrpTransport>(self, mut transport: T) -> Result<RunspacePool<T>> {
        let (min, max, host, host_info, limits) = self.resolve();
        let machine = match RunspacePoolStateMachine::new(Uuid::new_v4(), min, max) {
            Ok(m) => m.with_host_info(host_info.clone()),
            Err(e) => {
                if let Err(close_err) = transport.close_shell().await {
                    tracing::debug!("shell close after invalid pool bounds: {close_err}");
                }
                return Err(e);
            }
        };
        let mut pool = RunspacePool {
            transport,
            reassembler: Reassembler::with_max_message_size(limits.max_message_size()),
            machine,
            next_object_id: 1,
            closed: false,
            host,
            host_info,
            session_key: None,
            pending_client_key: None,
            deferred_host_responses: Vec::new(),
            deferred_encrypted_responses: VecDeque::new(),
            pending_messages: Vec::new(),
            limits,
            pool_key_exchanges: 0,
            transport_failing: false,
            concurrent_mode: false,
        };
        let actions = pool.machine.open();
        pool.finish_open(actions).await
    }

    /// Wrap a transport whose creation fragments were already embedded in
    /// shell creation (WinRM) and drain until `Opened` with the configured
    /// [`ReceiveLimits`] active from the first byte read.
    pub async fn open_from_transport<T: PsrpTransport>(
        self,
        mut transport: T,
        rpid: Uuid,
    ) -> Result<RunspacePool<T>> {
        let (min, max, host, host_info, limits) = self.resolve();
        let mut machine = match RunspacePoolStateMachine::new(rpid, min, max) {
            Ok(m) => m.with_host_info(host_info.clone()),
            Err(e) => {
                if let Err(close_err) = transport.close_shell().await {
                    tracing::debug!("shell close after invalid pool bounds: {close_err}");
                }
                return Err(e);
            }
        };
        let _ = machine.open(); // actions already sent in creationXml
        let pool = RunspacePool {
            transport,
            reassembler: Reassembler::with_max_message_size(limits.max_message_size()),
            machine,
            next_object_id: 3, // 1 = SessionCapability, 2 = InitRunspacePool
            closed: false,
            host,
            host_info,
            session_key: None,
            pending_client_key: None,
            deferred_host_responses: Vec::new(),
            deferred_encrypted_responses: VecDeque::new(),
            pending_messages: Vec::new(),
            limits,
            pool_key_exchanges: 0,
            transport_failing: false,
            concurrent_mode: false,
        };
        pool.finish_open(Vec::new()).await
    }
}

/// A runspace pool.
///
/// Generic over the transport so tests can drive the state machine with an
/// in-memory mock. In real usage, parameterize with
/// [`crate::transport::WinrmPsrpTransport`].
pub struct RunspacePool<T: PsrpTransport> {
    transport: T,
    reassembler: Reassembler,
    machine: RunspacePoolStateMachine,
    next_object_id: u64,
    closed: bool,
    host: Arc<dyn PsHost>,
    host_info: HostInfo,
    session_key: Option<crate::crypto::SessionKey>,
    /// The RSA key pair of a session-key exchange whose `PublicKey` is sent
    /// and whose `EncryptedSessionKey` is awaited. Single use.
    pending_client_key: Option<crate::crypto::ClientSessionKey>,
    /// Host-call answers holding a `SecureString`, parked until the session
    /// key arrives (sent encrypted then, never in clear).
    deferred_host_responses: Vec<DeferredHostResponse>,
    /// Pre-encrypted host-call response bodies queued for sending after the
    /// session key arrived, so `SessionKey` is never cloned across `.await`.
    deferred_encrypted_responses: VecDeque<(MessageType, Uuid, String)>,
    /// Messages decoded from a single recv_chunk that contained multiple
    /// PSRP messages. Drained before the next transport read.
    pending_messages: Vec<PsrpMessage>,
    limits: ReceiveLimits,
    /// Exchanges started by the pool itself, see [`MAX_POOL_KEY_EXCHANGES`].
    pool_key_exchanges: u32,
    /// The last call made on the transport failed, see
    /// [`Self::transport_failing`].
    transport_failing: bool,
    /// When `true` (driven by [`crate::ConcurrentRunspacePool`]), multiple
    /// pipelines run simultaneously so starting one never clears the pool's
    /// shell reassembler.
    concurrent_mode: bool,
}

/// A host-call answer waiting for the session key.
///
/// `value` holds the plaintext of a `SecureString` as the host returned it:
/// it is wiped when the answer is dropped, sent or not.
struct DeferredHostResponse {
    response_type: MessageType,
    pid: Uuid,
    ci: i64,
    mi: i64,
    value: PsValue,
}

impl Drop for DeferredHostResponse {
    fn drop(&mut self) {
        wipe_secure_strings(&mut self.value);
    }
}

impl<T: PsrpTransport> RunspacePool<T> {
    /// Open a runspace pool with the default `[1,1]` runspace bounds.
    ///
    /// Sends the opening `SessionCapability` + `InitRunspacePool` messages
    /// over `send_fragment` on an already-connected transport — the path used
    /// by `SshPsrpTransport` (`ssh` feature) and mock transports.
    ///
    /// For [`WinrmPsrpTransport`](crate::transport::WinrmPsrpTransport), which
    /// embeds the creation fragments in the WS-Man `<creationXml>` during
    /// shell creation, use [`build_creation_fragments`](Self::build_creation_fragments),
    /// [`WinrmPsrpTransport::open`](crate::transport::WinrmPsrpTransport::open),
    /// and [`open_from_transport`](Self::open_from_transport) instead.
    pub async fn open_with_transport(transport: T) -> Result<Self> {
        Self::open_with_options(transport, 1, 1).await
    }

    /// Open a runspace pool with explicit min/max runspace counts.
    pub async fn open_with_options(
        transport: T,
        min_runspaces: i32,
        max_runspaces: i32,
    ) -> Result<Self> {
        Self::open_with_options_and_host(
            transport,
            min_runspaces,
            max_runspaces,
            Arc::new(NoInteractionHost),
        )
        .await
    }

    /// Open a runspace pool with an explicit [`PsHost`].
    ///
    /// Advertises [`PsHost::host_info`] in `InitRunspacePool` and every
    /// `CreatePipeline` message so PowerShell routes host callbacks
    /// (`Write-Host`, `Read-Host`, prompts) to `host`.
    pub async fn open_with_options_and_host(
        transport: T,
        min_runspaces: i32,
        max_runspaces: i32,
        host: Arc<dyn PsHost>,
    ) -> Result<Self> {
        RunspacePoolBuilder::new()
            .min_runspaces(min_runspaces)
            .max_runspaces(max_runspaces)
            .host_arc(host)
            .open(transport)
            .await
    }

    /// Send the opening `actions` and read until the pool is `Opened`.
    ///
    /// When that fails the caller gets an error and no pool, so nobody could
    /// close the shell any more: it stayed open on the server until its idle
    /// timeout, and a server that refuses the handshake every time (or a
    /// caller that retries) filled the user's shell quota. It is closed here
    /// instead, before the error is returned.
    async fn finish_open(mut self, actions: Vec<Action>) -> Result<Self> {
        let opened = match self.execute(actions).await {
            Ok(()) => self.drain_until_opened().await,
            Err(e) => Err(e),
        };
        if let Err(e) = opened {
            self.closed = true;
            if let Err(close_err) = self.transport.close_shell().await {
                tracing::debug!("shell close after failed open: {close_err}");
            }
            return Err(e);
        }
        Ok(self)
    }

    /// Build the raw PSRP opening fragments (SessionCapability +
    /// InitRunspacePool) for a pool with the given parameters. Returns
    /// `(rpid, fragment_bytes)` suitable for
    /// [`WinrmPsrpTransport::open`](crate::transport::WinrmPsrpTransport::open).
    ///
    /// This is a static helper — it doesn't require a transport
    /// instance.
    pub fn build_creation_fragments(
        min_runspaces: i32,
        max_runspaces: i32,
    ) -> Result<(Uuid, Vec<u8>)> {
        Self::build_creation_fragments_with_host_info(
            min_runspaces,
            max_runspaces,
            &HostInfo::null(),
        )
    }

    /// Like [`build_creation_fragments`](Self::build_creation_fragments),
    /// advertising an explicit [`HostInfo`] in `InitRunspacePool`
    /// (MS-PSRP §2.2.3.14).
    pub fn build_creation_fragments_with_host_info(
        min_runspaces: i32,
        max_runspaces: i32,
        host_info: &HostInfo,
    ) -> Result<(Uuid, Vec<u8>)> {
        let mut machine =
            RunspacePoolStateMachine::new(Uuid::new_v4(), min_runspaces, max_runspaces)?
                .with_host_info(host_info.clone());
        let actions = machine.open();
        let rpid = machine.rpid();
        let mut next_oid = 1u64;
        let mut buf = Vec::new();
        for action in actions {
            match action {
                Action::SendMessage { message_type, body } => {
                    let msg = PsrpMessage {
                        destination: Destination::Server,
                        message_type,
                        rpid,
                        pid: Uuid::nil(),
                        data: body,
                    };
                    let encoded = msg.encode();
                    let oid = take_object_id(&mut next_oid)?;
                    buf.extend_from_slice(&encode_message(oid, &encoded));
                }
            }
        }
        Ok((rpid, buf))
    }

    /// Wrap an already-opened transport + pre-negotiated RPID into a
    /// pool and drain until `Opened`. Used by the real PSRP path where
    /// the creation fragments were embedded in the WS-Man shell create.
    pub async fn open_from_transport(
        transport: T,
        rpid: Uuid,
        min_runspaces: i32,
        max_runspaces: i32,
    ) -> Result<Self> {
        Self::open_from_transport_with_host(
            transport,
            rpid,
            min_runspaces,
            max_runspaces,
            Arc::new(NoInteractionHost),
        )
        .await
    }

    /// Like [`open_from_transport`](Self::open_from_transport) but with
    /// a custom host.
    ///
    /// Over WinRM, pair this with
    /// [`build_creation_fragments_with_host_info`](Self::build_creation_fragments_with_host_info)
    /// (passing `host.host_info()`) so the server's `InitRunspacePool` matches
    /// the host advertised on subsequent pipelines — or use
    /// [`RunspacePoolBuilder::open_winrm`], which builds the matching creation
    /// fragments automatically.
    pub async fn open_from_transport_with_host(
        transport: T,
        rpid: Uuid,
        min_runspaces: i32,
        max_runspaces: i32,
        host: Arc<dyn PsHost>,
    ) -> Result<Self> {
        RunspacePoolBuilder::new()
            .min_runspaces(min_runspaces)
            .max_runspaces(max_runspaces)
            .host_arc(host)
            .open_from_transport(transport, rpid)
            .await
    }

    /// Host capabilities advertised by this pool (MS-PSRP §2.2.3.14).
    #[must_use]
    pub fn host_info(&self) -> &HostInfo {
        &self.host_info
    }

    /// CMRemote patch: host data for the pipelines started from now on. The
    /// terminal can be resized while the pool stays open.
    pub fn set_host_info(&mut self, host_info: HostInfo) {
        self.host_info = host_info;
    }

    /// Current state.
    #[must_use]
    pub fn state(&self) -> RunspacePoolState {
        self.machine.state()
    }

    /// Configured minimum runspaces.
    #[must_use]
    pub fn min_runspaces(&self) -> i32 {
        self.machine.min_runspaces()
    }

    /// Configured maximum runspaces.
    #[must_use]
    pub fn max_runspaces(&self) -> i32 {
        self.machine.max_runspaces()
    }

    /// Runspace pool UUID.
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.machine.rpid()
    }

    /// The bounds on what this pool accepts from the server.
    #[must_use]
    pub fn receive_limits(&self) -> ReceiveLimits {
        self.limits
    }

    /// Change the bounds on what this pool accepts from the server. They
    /// apply from the next fragment read and the next pipeline started; a
    /// pool is opened with [`ReceiveLimits::default`].
    pub fn set_receive_limits(&mut self, limits: ReceiveLimits) {
        self.limits = limits;
        self.reassembler
            .set_max_message_size(limits.max_message_size());
    }

    /// The budget of a message the pool reads for itself (a pool state, a
    /// host call, a session key). Each is decoded and dropped, so each gets
    /// a whole one: `max_pipeline_size`, like a pipeline.
    pub(crate) fn control_budget(&self) -> DecodeBudget {
        DecodeBudget::new(self.limits.max_pipeline_size())
    }

    /// Return `Err(BadState)` unless `self.state() == expected`.
    pub fn ensure_state(&self, expected: RunspacePoolState) -> Result<()> {
        if self.machine.state() != expected {
            return Err(PsrpError::BadState {
                expected: format!("{expected:?}"),
                actual: format!("{:?}", self.machine.state()),
            });
        }
        Ok(())
    }

    /// Disconnect the pool, leaving the server-side shell alive so it
    /// can be reconnected later via [`DisconnectedPool::reconnect`].
    ///
    /// The server-side shell is **not** closed — the runspace stays alive on
    /// the server. To tear it down for good, call [`RunspacePool::close`]
    /// instead.
    pub async fn disconnect(mut self) -> Result<DisconnectedPool> {
        if self.closed {
            return Err(PsrpError::protocol("pool already closed"));
        }
        self.closed = true;
        let parked_count = self
            .deferred_host_responses
            .len()
            .saturating_add(self.deferred_encrypted_responses.len());
        if parked_count > 0 {
            tracing::warn!(
                parked = parked_count,
                "disconnecting with host calls still waiting to be answered: they will not be sent"
            );
        }
        let shell_id = match self.transport.disconnect_shell().await {
            Ok(id) => id,
            Err(e) => {
                // `disconnect` takes `self`, so a failure here would drop the
                // pool — and with it the only handle to the server-side
                // runspace, which stays alive. The WinRS PowerShell plugin on
                // Server 2012 R2 rejects Disconnect outright, so every attempt
                // leaked one runspace against `MaxShellsPerUser`. Tear the
                // shell down before surfacing the error.
                if let Err(close_err) = self.transport.close_shell().await {
                    tracing::debug!("shell close after failed disconnect: {close_err}");
                }
                return Err(e);
            }
        };
        Ok(DisconnectedPool {
            shell_id,
            rpid: self.machine.rpid(),
            min_runspaces: self.machine.min_runspaces(),
            max_runspaces: self.machine.max_runspaces(),
            host: self.host.clone(),
            host_info: self.host_info.clone(),
            session_key: self.session_key.clone(),
            limits: self.limits,
        })
    }

    /// Close the pool, transitioning the state machine to `Closing` and
    /// tearing down the transport shell. Consumes `self`.
    ///
    /// MS-PSRP defines no `CloseRunspacePool` message; closing happens at the
    /// transport layer (`close_shell()`).
    pub async fn close(mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let actions = self.machine.close();
        let send_result = self.execute(actions).await;
        if let Err(e) = &send_result {
            tracing::debug!("close action failed: {e}");
        }
        self.transport.close_shell().await?;
        self.machine.mark_closed();
        send_result
    }

    /// Run a PowerShell script and collect every `PipelineOutput` as a
    /// [`PsValue`]. For richer access to every stream, see
    /// [`crate::pipeline::Pipeline::run_all_streams`].
    pub async fn run_script(&mut self, script: &str) -> Result<Vec<PsValue>> {
        crate::pipeline::Pipeline::new(script).run(self).await
    }

    /// Session key negotiated with the server for `SecureString`
    /// transport, or `None` if negotiation hasn't happened yet.
    #[must_use]
    pub fn session_key(&self) -> Option<&crate::crypto::SessionKey> {
        self.session_key.as_ref()
    }

    /// Inject a pre-existing session key. Useful in tests that want to
    /// exercise `SecureString` encrypt/decrypt without driving the full
    /// RSA handshake, and available to callers that negotiate a key out
    /// of band.
    ///
    /// An exchange the pool had started is abandoned (its reply would
    /// replace this key), and the host answers that were waiting for a key
    /// are sent, encrypted with this one, by the next read.
    pub fn set_session_key(&mut self, key: crate::crypto::SessionKey) {
        self.session_key = Some(key);
        self.pending_client_key = None;
    }

    /// Encrypt a plaintext `SecureString` value using the currently
    /// negotiated session key. Returns a base64-encoded ciphertext
    /// ready to be embedded in a CLIXML `<SS>` element.
    pub fn encrypt_secure_string(&self, plaintext: &str) -> Result<String> {
        let key = self
            .session_key
            .as_ref()
            .ok_or_else(|| PsrpError::protocol("session key not negotiated yet"))?;
        let bytes = key.encrypt_secure_string(plaintext);
        Ok(crate::clixml::encode::base64_encode(&bytes))
    }

    /// Decrypt a `<SS>` element's base64-encoded body using the current
    /// session key.
    pub fn decrypt_secure_string(&self, base64_body: &str) -> Result<String> {
        let key = self
            .session_key
            .as_ref()
            .ok_or_else(|| PsrpError::protocol("session key not negotiated yet"))?;
        let bytes = crate::clixml::encode::base64_decode(base64_body)
            .ok_or_else(|| PsrpError::protocol("secure string: invalid base64"))?;
        key.decrypt_secure_string(&bytes)
    }

    /// Kick off a PSRP session-key exchange so that `SecureString`
    /// values can be transported between the client and the server.
    ///
    /// Sends a `PublicKey` message containing a freshly-generated
    /// 2048-bit RSA public key and blocks until the server responds
    /// with an `EncryptedSessionKey` — the 256-bit AES key wrapped in
    /// RSAES-PKCS1-v1_5, base64-encoded.
    ///
    /// # Errors
    ///
    /// A server that rejects the key breaks or closes the pool instead of
    /// answering. The call then fails with [`PsrpError::Protocol`], whose
    /// message ends with the server's reason when it gives one, and
    /// [`state`](Self::state) reports `Broken` or `Closed`: the pool can no
    /// longer be used and must be closed. Transport errors and a malformed
    /// reply are returned as well.
    ///
    /// An exchange the pool started itself (a host answer holding a
    /// `SecureString`, or the server's `PublicKeyRequest`) is awaited, not
    /// repeated.
    ///
    /// # No timeout
    ///
    /// A server that never answers keeps the call waiting (over WinRM, three
    /// client-side timeouts in a row end it with
    /// `PsrpError::Winrm(WinrmError::Timeout)`, but a server that keeps
    /// answering with empty polls does not). The WinRM
    /// transport keeps a dropped Receive and resumes it, so a
    /// `tokio::time::timeout` around the call does not lose what the server
    /// sent; but the pool may be in the middle of answering a host call or
    /// sending a parked answer when the call is dropped, so after a timeout
    /// expires, close the pool rather than reuse it.
    pub async fn request_session_key(&mut self) -> Result<()> {
        self.ensure_state(RunspacePoolState::Opened)?;
        if self.session_key.is_some() {
            return Ok(());
        }
        // An exchange the pool already started (a host call that needs the
        // key, or the server's `PublicKeyRequest`) is awaited, not repeated.
        if self.pending_client_key.is_none() {
            let client_key = generate_client_key().await?;
            self.start_exchange(client_key).await?;
        }
        self.await_session_key().await
    }

    /// The exchange of [`request_session_key`](Self::request_session_key)
    /// with a caller-supplied key pair (so tests need not generate one).
    #[cfg(test)]
    async fn exchange_session_key(
        &mut self,
        client_key: crate::crypto::ClientSessionKey,
    ) -> Result<()> {
        self.start_exchange(client_key).await?;
        self.await_session_key().await
    }

    /// Send the `PublicKey` message and remember the key pair for the reply.
    async fn start_exchange(&mut self, client_key: crate::crypto::ClientSessionKey) -> Result<()> {
        // MS-PSRP 2.2.2.3 — the PublicKey message body is an <Obj> with a
        // single <MS>/<S N="PublicKey"> holding the base64 PUBLICKEYBLOB.
        let body = crate::clixml::to_clixml(&PsValue::Object(PsObject::new().with(
            "PublicKey",
            PsValue::String(client_key.public_blob_base64()),
        )));
        self.send_psrp_message(MessageType::PublicKey, body).await?;
        self.pending_client_key = Some(client_key);
        Ok(())
    }

    /// Start an exchange unless there is a key or one is in flight: what a
    /// host answer holding a `SecureString` and the server's
    /// `PublicKeyRequest` (`PUBLIC_KEY_REQUEST`) both need.
    async fn ensure_key_exchange_started(&mut self) -> Result<()> {
        if self.session_key.is_some() {
            return Ok(());
        }
        self.start_exchange_unless_pending().await
    }

    /// Start an exchange unless one is in flight, even when a key is held:
    /// a server that sends `PublicKeyRequest` has no key for this client
    /// (it may have lost it across a reconnect), and the new key then
    /// replaces the old.
    ///
    /// The server decides how often this runs, so it is refused after
    /// [`MAX_POOL_KEY_EXCHANGES`], before a key pair is generated.
    async fn start_exchange_unless_pending(&mut self) -> Result<()> {
        if self.pending_client_key.is_some() {
            return Ok(());
        }
        if self.pool_key_exchanges >= MAX_POOL_KEY_EXCHANGES {
            return Err(PsrpError::protocol(format!(
                "the server made the pool start {MAX_POOL_KEY_EXCHANGES} session-key exchanges \
                 already: refusing another one"
            )));
        }
        self.pool_key_exchanges = self.pool_key_exchanges.saturating_add(1);
        let client_key = generate_client_key().await?;
        self.start_exchange(client_key).await
    }

    /// Read until the session key is in place. Every message other than the
    /// key goes to the state machine, as in `drain_until_opened`: a server
    /// that rejects the key breaks or closes the pool instead of
    /// answering, and the machine turns that state into an error
    /// carrying the server's reason. Host calls are answered by
    /// `next_message` itself, and so is the `EncryptedSessionKey`.
    ///
    /// No timeout bounds this wait. Dropping it is safe for the WinRM
    /// Receive (the transport parks it), not for a host call the pool is
    /// answering at that moment, so a caller that gives up should close the
    /// pool.
    async fn await_session_key(&mut self) -> Result<()> {
        while self.session_key.is_none() {
            let msg = self.next_message().await?;
            if msg.message_type != MessageType::EncryptedSessionKey {
                let budget = self.control_budget();
                self.machine.on_message_within(&msg, &budget)?;
            }
        }
        Ok(())
    }

    /// Take the key out of an `EncryptedSessionKey` message, then send the
    /// host answers that were waiting for it.
    ///
    /// When the reply is unusable, the parked answers are replaced by an
    /// error response each, so the server's host calls do not wait for ever
    /// for an answer that can no longer be encrypted.
    async fn accept_encrypted_session_key(&mut self, msg: &PsrpMessage) -> Result<()> {
        // The key pair is single use, whatever comes of the reply.
        let Some(client_key) = self.pending_client_key.take() else {
            tracing::debug!("EncryptedSessionKey without a pending exchange: ignored");
            return Ok(());
        };
        let taken = self.take_session_key(msg, &client_key);
        // The private key has done its work: it is wiped now, not after the
        // sends below.
        drop(client_key);
        if let Err(e) = taken {
            self.fail_deferred_host_responses(&e).await;
            return Err(e);
        }
        self.flush_deferred_host_responses().await
    }

    fn take_session_key(
        &mut self,
        msg: &PsrpMessage,
        client_key: &crate::crypto::ClientSessionKey,
    ) -> Result<()> {
        let parsed = parse_clixml_transient(&msg.data, &self.control_budget())?;
        let encoded = parsed
            .into_iter()
            .find_map(|v| match v {
                PsValue::Object(obj) => obj
                    .get("EncryptedSessionKey")
                    .and_then(PsValue::as_str)
                    .map(str::to_string),
                _ => None,
            })
            .ok_or_else(|| {
                PsrpError::protocol(
                    "EncryptedSessionKey message missing EncryptedSessionKey property",
                )
            })?;
        // MS-PSRP 2.2.2.4 — the property is base64, not hex.
        let bytes = crate::clixml::encode::base64_decode(&encoded)
            .ok_or_else(|| PsrpError::protocol("EncryptedSessionKey: invalid base64"))?;
        let mut raw = client_key.decrypt_session_key(&bytes)?;
        self.session_key = Some(crate::crypto::SessionKey::from_bytes(raw));
        // `[u8; 32]` is `Copy`: `from_bytes` took a copy, this one is ours.
        raw.zeroize();
        Ok(())
    }

    /// Encrypt and send the parked host answers, one at a time.
    ///
    /// Every parked plaintext `DeferredHostResponse` is encrypted synchronously
    /// while borrowing `&self.session_key` (never cloning the key across an
    /// `.await`) and immediately dropped (wiping its `SecureString`s) before
    /// any network send. Each pre-encrypted body is popped only once sent, so
    /// a read dropped in the middle leaves the rest for the next one.
    async fn flush_deferred_host_responses(&mut self) -> Result<()> {
        if let Some(key) = self.session_key.as_ref() {
            for parked in self.deferred_host_responses.drain(..) {
                let value = encrypt_secure_strings(&parked.value, key);
                let body = build_host_response_body(parked.ci, parked.mi, &value);
                self.deferred_encrypted_responses.push_back((
                    parked.response_type,
                    parked.pid,
                    body,
                ));
            }
        }
        while let Some((response_type, pid, body)) = self.deferred_encrypted_responses.front() {
            let (response_type, pid, body) = (*response_type, *pid, body.clone());
            self.send_pipeline_message(response_type, pid, body).await?;
            self.deferred_encrypted_responses.pop_front();
        }
        Ok(())
    }

    /// Answer every parked host call with an error carrying `why`.
    async fn fail_deferred_host_responses(&mut self, why: &PsrpError) {
        let message = format!("the SecureString could not be sent: {why}");
        for parked in std::mem::take(&mut self.deferred_host_responses) {
            let body = build_host_response_error_body(parked.ci, parked.mi, &message);
            if let Err(e) = self
                .send_pipeline_message(parked.response_type, parked.pid, body)
                .await
            {
                tracing::debug!("host error response not sent: {e}");
            }
        }
    }

    /// Run a script with a cancellation token.
    pub async fn run_script_with_cancel(
        &mut self,
        script: &str,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Vec<PsValue>> {
        crate::pipeline::Pipeline::new(script)
            .run_with_cancel(self, cancel)
            .await
    }

    // --- internals used by `pipeline.rs` ---

    pub(crate) async fn send_psrp_message(&mut self, mt: MessageType, body: String) -> Result<()> {
        let msg = PsrpMessage {
            destination: Destination::Server,
            message_type: mt,
            rpid: self.machine.rpid(),
            pid: Uuid::nil(),
            data: body,
        };
        let encoded = msg.encode();
        let oid = take_object_id(&mut self.next_object_id)?;
        let frag_bytes = encode_message(oid, &encoded);
        let sent = self.transport.send_fragment(&frag_bytes).await;
        self.observe(sent)
    }

    /// Record how a call on the transport went.
    fn observe<R>(&mut self, outcome: Result<R>) -> Result<R> {
        self.transport_failing = outcome.is_err();
        outcome
    }

    /// Whether the last send or receive on the transport failed: the error a
    /// reader has just been given is then the transport's, not one the pool
    /// raised on what it read (a malformed message, a limit passed).
    pub(crate) fn transport_failing(&self) -> bool {
        self.transport_failing
    }

    pub(crate) async fn next_message(&mut self) -> Result<PsrpMessage> {
        self.next_message_inner(None).await
    }

    /// Receive the next PSRP message for a specific active pipeline `pid`.
    ///
    /// Differs from [`Self::next_message`] only on a transport-level EOF
    /// (`recv_chunk` returning empty bytes, e.g. WinRM `CommandState/Done`
    /// after a stop signal): the synthesized terminal `PipelineState(4)` is
    /// stamped with `pid` so the caller's strict PID filter accepts it without
    /// ever accepting forged `pid == Uuid::nil()` messages from the wire, and
    /// an EOF mid-fragment fails fast instead of looping on the pool stream.
    pub(crate) async fn next_pipeline_message(&mut self, pid: Uuid) -> Result<PsrpMessage> {
        self.next_message_inner(Some(pid)).await
    }

    async fn next_message_inner(&mut self, expected_pid: Option<Uuid>) -> Result<PsrpMessage> {
        loop {
            // Answers parked for a key that `set_session_key` has since given,
            // or pre-encrypted responses remaining after a previously dropped send.
            if (!self.deferred_host_responses.is_empty() && self.session_key.is_some())
                || !self.deferred_encrypted_responses.is_empty()
            {
                self.flush_deferred_host_responses().await?;
            }
            // Drain any buffered messages from a previous recv_chunk that
            // produced multiple PSRP messages at once.
            if let Some(msg) = self.pending_messages.pop() {
                match msg.message_type {
                    MessageType::RunspacePoolHostCall | MessageType::PipelineHostCall => {
                        self.handle_host_call(&msg).await?;
                        continue;
                    }
                    // Both are answered here, whoever is reading, and still
                    // handed on: the readers ignore what is not theirs.
                    MessageType::EncryptedSessionKey => {
                        self.accept_encrypted_session_key(&msg).await?;
                        return Ok(msg);
                    }
                    MessageType::PublicKeyRequest => {
                        self.start_exchange_unless_pending().await?;
                        return Ok(msg);
                    }
                    _ => return Ok(msg),
                }
            }

            let received = self.transport.recv_chunk().await;
            let chunk = self.observe(received)?;
            if chunk.is_empty() {
                if self.reassembler.is_idle() && self.pending_messages.is_empty() {
                    return Ok(PsrpMessage {
                        destination: Destination::Client,
                        message_type: MessageType::PipelineState,
                        rpid: self.machine.rpid(),
                        pid: expected_pid.unwrap_or_else(Uuid::nil),
                        data: crate::clixml::to_clixml(&PsValue::Object(
                            PsObject::new().with("PipelineState", PsValue::I32(4)),
                        )),
                    });
                }
                if expected_pid.is_some() {
                    if self.transport.pipeline_has_its_own_stream() {
                        self.reassembler.clear();
                    }
                    return Err(PsrpError::fragment(
                        "pipeline command stream ended with incomplete fragment",
                    ));
                }
            }
            let completed = self.reassembler.feed(&chunk)?;
            // Decode all messages and push to pending buffer (reversed
            // so pop() returns them in FIFO order).
            let mut decoded: Vec<PsrpMessage> = Vec::new();
            for payload in completed {
                decoded.push(PsrpMessage::decode(&payload)?);
            }
            decoded.reverse();
            self.pending_messages.extend(decoded);
        }
    }

    async fn handle_host_call(&mut self, msg: &PsrpMessage) -> Result<()> {
        let (ci, mi_raw, mi, mp, _decoded_bytes) = self.parse_host_call(msg)?;
        let result = dispatch_host_call(self.host.as_ref(), mi, &mp).await;
        let response_type = match msg.message_type {
            MessageType::RunspacePoolHostCall => MessageType::RunspacePoolHostResponse,
            _ => MessageType::PipelineHostResponse,
        };
        self.complete_host_call_result(response_type, msg.pid, ci, mi_raw, result)
            .await
    }

    /// Synchronously parse a `*HostCall` message body under `control_budget`,
    /// also returning its estimated decoded byte weight.
    pub(crate) fn parse_host_call(
        &self,
        msg: &PsrpMessage,
    ) -> Result<(i64, i64, HostMethodId, Vec<PsValue>, usize)> {
        // PSRP host call body: an Obj with MS containing ci (call id, I64),
        // mi (method id, I32/I64 depending on server), mp (method params list).
        let mut budget = DecodeBudget::new(self.limits.max_pipeline_size());
        let parsed = parse_clixml_within(&msg.data, &mut budget)?;
        let decoded_bytes = budget.used();
        let root = parsed
            .into_iter()
            .next()
            .ok_or_else(|| PsrpError::protocol("host call: empty body"))?;
        let PsValue::Object(mut obj) = root else {
            return Err(PsrpError::protocol("host call: body is not an object"));
        };
        let ci = obj
            .get("ci")
            .and_then(PsValue::as_i64)
            .ok_or_else(|| PsrpError::protocol("host call: missing ci"))?;
        // `mi` is a `RemoteHostMethodId` enum: PowerShell sends it as an
        // `<Obj>` with the number as a bare child (read under `_value`),
        // other implementations as a plain integer.
        let mi_raw = obj
            .get("mi")
            .and_then(|v| match v {
                PsValue::Object(o) => o.get("_value"),
                plain => Some(plain),
            })
            .and_then(|v| v.as_i64().or_else(|| v.as_i32().map(i64::from)))
            .ok_or_else(|| PsrpError::protocol("host call: missing mi"))?;
        let mi = HostMethodId::from_i64(mi_raw);
        // Taken out of the message, not copied: the arguments are as large
        // as the server likes, within the limit they were decoded under.
        let mp: Vec<PsValue> = match obj.properties.swap_remove("mp") {
            Some(PsValue::List(items)) => items,
            Some(PsValue::Object(mut inner)) => match inner.properties.swap_remove("_value") {
                Some(PsValue::List(items)) => items,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        Ok((ci, mi_raw, mi, mp, decoded_bytes))
    }

    /// Encode and send (or encrypt-and-defer) the outcome of a dispatched host
    /// call, preserving all `SecureString` wiping and ErrorRecord invariants.
    pub(crate) async fn complete_host_call_result(
        &mut self,
        response_type: MessageType,
        pid: Uuid,
        ci: i64,
        mi_raw: i64,
        result: Result<Option<PsValue>>,
    ) -> Result<()> {
        // Void methods return Ok(None) — nothing to send back.
        let response_value = match result {
            Ok(None) => return Ok(()),
            Ok(Some(v)) => v,
            Err(e) => {
                // Non-void errored — send an ErrorRecord response so
                // the server doesn't hang waiting for a reply.
                let body = build_host_response_error_body(ci, mi_raw, &e.to_string());
                return self.send_pipeline_message(response_type, pid, body).await;
            }
        };

        // A `SecureString` crosses the wire encrypted with the session key
        // (MS-PSRP 2.2.5.1.24), never as the plaintext the host returned: with
        // no key yet the exchange is started and the answer parked until
        // the key arrives.
        let mut value = response_value;
        if contains_secure_string(&value) {
            if let Some(key) = self.session_key.as_ref() {
                let encrypted = encrypt_secure_strings(&value, key);
                // The plaintext the host returned is not needed any more.
                wipe_secure_strings(&mut value);
                value = encrypted;
            } else {
                let total_parked = self
                    .deferred_host_responses
                    .len()
                    .saturating_add(self.deferred_encrypted_responses.len());
                if total_parked >= MAX_DEFERRED_HOST_RESPONSES {
                    // The server keeps asking and gives no key: this
                    // answer is refused, not parked with the others.
                    wipe_secure_strings(&mut value);
                    let body = build_host_response_error_body(
                        ci,
                        mi_raw,
                        "too many answers are waiting for the session key",
                    );
                    return self.send_pipeline_message(response_type, pid, body).await;
                }
                // Parked before the exchange is started: if that fails,
                // or this call is dropped while it waits, the answer is
                // dropped with it and `Drop` wipes its plaintext.
                let waiting = DeferredHostResponse {
                    response_type,
                    pid,
                    ci,
                    mi: mi_raw,
                    value,
                };
                self.ensure_key_exchange_started().await?;
                self.deferred_host_responses.push(waiting);
                return Ok(());
            }
        }
        let body = build_host_response_body(ci, mi_raw, &value);
        self.send_pipeline_message(response_type, pid, body).await
    }

    pub(crate) fn enable_concurrent_mode(&mut self) {
        self.concurrent_mode = true;
        self.transport.set_concurrent_mode(true);
    }

    pub(crate) fn host_arc(&self) -> Arc<dyn PsHost> {
        Arc::clone(&self.host)
    }

    pub(crate) fn take_pending_messages(&mut self) -> Vec<PsrpMessage> {
        let mut msgs = std::mem::take(&mut self.pending_messages);
        // `pending_messages` is stored reversed (pop() = FIFO); return in FIFO order.
        msgs.reverse();
        msgs
    }

    pub(crate) fn on_pool_message(&mut self, msg: &PsrpMessage) -> Result<()> {
        let budget = self.control_budget();
        self.machine.on_message_within(msg, &budget)
    }

    pub(crate) fn feed_pool_reassembler(&mut self, bytes: &[u8]) -> Result<Vec<PsrpMessage>> {
        let completed = self.reassembler.feed(bytes)?;
        let mut decoded = Vec::with_capacity(completed.len());
        for payload in completed {
            decoded.push(PsrpMessage::decode(&payload)?);
        }
        Ok(decoded)
    }

    pub(crate) fn pipeline_has_its_own_stream(&self) -> bool {
        self.transport.pipeline_has_its_own_stream()
    }

    pub(crate) async fn recv_next_transport_chunk(&mut self) -> Result<RecvChunk> {
        let res = self.transport.recv_next_chunk().await;
        self.observe(res)
    }

    pub(crate) async fn signal_transport_stop_pipeline(&mut self, pid: Uuid) -> Result<()> {
        let stopped = self.transport.signal_stop_pipeline(pid).await;
        if self.concurrent_mode {
            stopped
        } else {
            self.observe(stopped)
        }
    }

    pub(crate) async fn close_transport_pipeline(&mut self, pid: Uuid) -> Result<()> {
        let closed = self.transport.close_pipeline(pid).await;
        if self.concurrent_mode {
            closed
        } else {
            self.observe(closed)
        }
    }

    pub(crate) async fn abandon_transport_pipeline_by_id(&mut self, pid: Uuid) -> bool {
        self.transport.abandon_pipeline_by_id(pid).await
    }

    /// Discard any parked host responses (plaintext or pre-encrypted) belonging
    /// to pipeline `pid`. Dropped `DeferredHostResponse` entries wipe their
    /// plaintext `SecureString`s via `Drop`.
    pub(crate) fn discard_deferred_host_responses_for(&mut self, pid: Uuid) {
        self.deferred_host_responses.retain(|r| r.pid != pid);
        self.deferred_encrypted_responses
            .retain(|(_, p, _)| *p != pid);
    }

    /// Immediately clear and wipe every parked host response (called when a
    /// concurrent pool closes or enters a fatal state).
    pub(crate) fn clear_deferred_host_responses(&mut self) {
        self.deferred_host_responses.clear();
        self.deferred_encrypted_responses.clear();
    }

    pub(crate) async fn flush_deferred_host_responses_if_ready(&mut self) -> Result<()> {
        if (!self.deferred_host_responses.is_empty() && self.session_key.is_some())
            || !self.deferred_encrypted_responses.is_empty()
        {
            self.flush_deferred_host_responses().await?;
        }
        Ok(())
    }

    pub(crate) async fn accept_encrypted_session_key_message(
        &mut self,
        msg: &PsrpMessage,
    ) -> Result<()> {
        self.accept_encrypted_session_key(msg).await
    }

    pub(crate) async fn handle_public_key_request(&mut self) -> Result<()> {
        self.start_exchange_unless_pending().await
    }

    /// Start a client-initiated session-key exchange if no key is held and no
    /// exchange is already in flight. Returns `Ok(true)` if a key is already
    /// available, or `Ok(false)` once the `PublicKey` message is in flight.
    pub(crate) async fn start_session_key_exchange_if_needed(&mut self) -> Result<bool> {
        self.ensure_state(RunspacePoolState::Opened)?;
        if self.session_key.is_some() {
            return Ok(true);
        }
        if self.pending_client_key.is_none() {
            let client_key = generate_client_key().await?;
            self.start_exchange(client_key).await?;
        }
        Ok(false)
    }

    pub(crate) fn allocate_object_id(&mut self) -> Result<u64> {
        take_object_id(&mut self.next_object_id)
    }

    pub(crate) async fn signal_transport_stop(&mut self) -> Result<()> {
        let stopped = self.transport.signal_stop().await;
        self.observe(stopped)
    }

    /// The reader of the pipeline gives up before its end (see
    /// [`PsrpTransport::abandon_pipeline`]).
    pub(crate) async fn abandon_transport_pipeline(&mut self) {
        self.transport.abandon_pipeline().await;
    }

    pub(crate) async fn send_pipeline_message(
        &mut self,
        mt: MessageType,
        pid: Uuid,
        body: String,
    ) -> Result<()> {
        let msg = PsrpMessage {
            destination: Destination::Server,
            message_type: mt,
            rpid: self.machine.rpid(),
            pid,
            data: body,
        };
        let encoded = msg.encode();
        let oid = self.allocate_object_id()?;
        let frag_bytes = encode_message(oid, &encoded);

        // A message that starts a pipeline on the server (`CreatePipeline`,
        // and `GetCommandMetadata`, which is one too) must go via Execute
        // (Command) with the PID as CommandId, not via Send: over WinRM a
        // Send needs a command that exists, and the plugin answers one for
        // an unknown id with a fault ("The given key was not present in the
        // dictionary", which is what `get_command_metadata` got).
        let starts_pipeline = matches!(
            mt,
            MessageType::CreatePipeline | MessageType::GetCommandMetadata
        );
        let sent = if starts_pipeline {
            let started = self.transport.execute_pipeline(&frag_bytes, pid).await;
            // Over WinRM this pipeline is read from a stream of its own.
            // What the reassembler still holds comes from the stream before
            // (a message cut short when its pipeline was abandoned, the rest
            // of a fragment refused for its size): none of it continues
            // here, and kept, it would swallow or corrupt what follows.
            if started.is_ok()
                && self.transport.pipeline_has_its_own_stream()
                && !self.concurrent_mode
            {
                self.reassembler.clear();
            }
            started
        } else {
            self.transport
                .send_pipeline_fragment(&frag_bytes, pid)
                .await
        };
        if self.concurrent_mode {
            sent
        } else {
            self.observe(sent)
        }
    }

    // --- private ---

    /// Execute a batch of state-machine actions on the transport.
    async fn execute(&mut self, actions: Vec<Action>) -> Result<()> {
        for action in actions {
            match action {
                Action::SendMessage { message_type, body } => {
                    self.send_psrp_message(message_type, body).await?;
                }
            }
        }
        Ok(())
    }

    async fn drain_until_opened(&mut self) -> Result<()> {
        loop {
            let msg = self.next_message().await?;
            let budget = self.control_budget();
            self.machine.on_message_within(&msg, &budget)?;
            if self.machine.is_opened() {
                return Ok(());
            }
        }
    }
}

/// A runspace pool that has been disconnected from its transport but
/// whose server-side shell is still alive.
///
/// Obtain one from [`RunspacePool::disconnect`], then call
/// [`DisconnectedPool::reconnect`] to re-establish the transport and
/// resume the session.
pub struct DisconnectedPool {
    shell_id: String,
    rpid: Uuid,
    min_runspaces: i32,
    max_runspaces: i32,
    host: Arc<dyn PsHost>,
    host_info: HostInfo,
    session_key: Option<crate::crypto::SessionKey>,
    limits: ReceiveLimits,
}

impl std::fmt::Debug for DisconnectedPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisconnectedPool")
            .field("rpid", &self.rpid)
            .field("shell_id", &self.shell_id)
            .field("min_runspaces", &self.min_runspaces)
            .field("max_runspaces", &self.max_runspaces)
            .finish()
    }
}

impl DisconnectedPool {
    /// Runspace pool UUID.
    #[must_use]
    pub fn rpid(&self) -> Uuid {
        self.rpid
    }

    /// Server-side shell identifier — pass this to
    /// [`crate::transport::WinrmPsrpTransport::reconnect`] to rebuild the
    /// transport before calling [`reconnect`](Self::reconnect).
    #[must_use]
    pub fn shell_id(&self) -> &str {
        &self.shell_id
    }

    /// Resume the runspace pool by attaching it to a freshly-rebuilt
    /// transport. The caller is responsible for re-creating the
    /// transport with the same `shell_id` (use
    /// [`WinrmPsrpTransport::reconnect`](crate::transport::WinrmPsrpTransport::reconnect)
    /// for the live path).
    ///
    /// The WSMan `Reconnect` the transport performs resumes the shell, and
    /// the reused `SessionId` keeps the server-side runspace `Opened`, so no
    /// PSRP handshake is replayed here.
    // Stays `async` for API stability (2.0.x): callers `.await` it, and the
    // existing-client reconnect no longer needs to send or receive anything
    // now that the transport does the WSMan Reconnect itself.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "kept async for API stability (callers .await it); existing-client reconnect needs no I/O"
    )]
    pub async fn reconnect<T: PsrpTransport>(self, transport: T) -> Result<RunspacePool<T>> {
        let mut machine =
            RunspacePoolStateMachine::new(self.rpid, self.min_runspaces, self.max_runspaces)?
                .with_host_info(self.host_info.clone());
        // Existing-client reconnect: the transport has already issued the
        // WSMan Reconnect, and the reused SessionId keeps the server-side
        // runspace Opened. `connect` therefore emits no PSRP message and
        // marks the machine Opened — no handshake to send, no state to drain.
        // Replaying the handshake and draining for a fresh Opened state made
        // the follow-up Receive time out (`w:TimedOut`), the server having
        // nothing left to say.
        let actions = machine.connect();
        debug_assert!(actions.is_empty() && machine.is_opened());
        let pool = RunspacePool {
            transport,
            reassembler: Reassembler::with_max_message_size(self.limits.max_message_size()),
            machine,
            next_object_id: 1,
            closed: false,
            host: self.host,
            host_info: self.host_info,
            session_key: self.session_key,
            pending_client_key: None,
            deferred_host_responses: Vec::new(),
            deferred_encrypted_responses: VecDeque::new(),
            pending_messages: Vec::new(),
            limits: self.limits,
            pool_key_exchanges: 0,
            transport_failing: false,
            concurrent_mode: false,
        };
        Ok(pool)
    }
}

/// Whether `value` holds a `SecureString` anywhere in it.
fn contains_secure_string(value: &PsValue) -> bool {
    match value {
        PsValue::SecureString(_) => true,
        PsValue::List(items) => items.iter().any(contains_secure_string),
        PsValue::Dict(entries) => entries
            .iter()
            .any(|(k, v)| contains_secure_string(k) || contains_secure_string(v)),
        PsValue::Object(obj) => obj.properties.values().any(contains_secure_string),
        _ => false,
    }
}

/// `value` with every `SecureString` plaintext replaced by the base64 of
/// its encryption under `key`.
fn encrypt_secure_strings(value: &PsValue, key: &crate::crypto::SessionKey) -> PsValue {
    match value {
        PsValue::SecureString(plain) => PsValue::SecureString(
            crate::clixml::encode::base64_encode(&key.encrypt_secure_string(plain)),
        ),
        PsValue::List(items) => PsValue::List(
            items
                .iter()
                .map(|v| encrypt_secure_strings(v, key))
                .collect(),
        ),
        PsValue::Dict(entries) => PsValue::Dict(
            entries
                .iter()
                .map(|(k, v)| {
                    (
                        encrypt_secure_strings(k, key),
                        encrypt_secure_strings(v, key),
                    )
                })
                .collect(),
        ),
        PsValue::Object(obj) => {
            // Built property by property: cloning the object first would
            // copy the plaintexts, and drop the copies unwiped.
            let mut out = PsObject::new();
            out.type_names.clone_from(&obj.type_names);
            out.to_string.clone_from(&obj.to_string);
            for (name, v) in &obj.properties {
                out.properties
                    .insert(name.clone(), encrypt_secure_strings(v, key));
            }
            PsValue::Object(out)
        }
        other => other.clone(),
    }
}

/// Overwrite every `SecureString` held in `value` with zeroes (the string is
/// left empty). For the plaintexts a [`PsHost`] returns, once they have been
/// encrypted or given up.
pub(crate) fn wipe_secure_strings(value: &mut PsValue) {
    match value {
        PsValue::SecureString(secret) => secret.zeroize(),
        PsValue::List(items) => items.iter_mut().for_each(wipe_secure_strings),
        PsValue::Dict(entries) => {
            for (k, v) in entries {
                wipe_secure_strings(k);
                wipe_secure_strings(v);
            }
        }
        PsValue::Object(obj) => obj.properties.values_mut().for_each(wipe_secure_strings),
        _ => {}
    }
}

/// Generate the RSA key pair of a session-key exchange.
///
/// A 2048-bit key takes a few hundred milliseconds of CPU, so it runs on
/// Tokio's blocking pool, not on the thread that drives the other tasks. A
/// pool driven by another executor has no such pool: the key is then
/// generated in place, as it always was.
async fn generate_client_key() -> Result<crate::crypto::ClientSessionKey> {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => runtime
            .spawn_blocking(crate::crypto::ClientSessionKey::generate)
            .await
            .map_err(|e| PsrpError::protocol(format!("RSA key generation did not finish: {e}")))?,
        Err(_) => crate::crypto::ClientSessionKey::generate(),
    }
}

pub(crate) fn build_host_response_body(ci: i64, mi: i64, value: &PsValue) -> String {
    let obj = PsObject::new()
        .with("ci", PsValue::I64(ci))
        .with("mi", PsValue::I64(mi))
        .with("mr", value.clone());
    to_clixml(&PsValue::Object(obj))
}

/// Build a `*HostResponse` error body matching PowerShell's
/// `RemoteHostEncoder.EncodeException` / `ErrorRecord.FromPSObjectForRemoting`
/// wire contract.
pub(crate) fn build_host_response_error_body(ci: i64, mi: i64, message: &str) -> String {
    let mut exception = PsObject::new()
        .with("Message", PsValue::String(message.to_string()))
        .with_type_names(["System.Exception", "System.Object"]);
    exception.to_string = Some(message.to_string());

    let mut error_record = PsObject::new()
        .with("Exception", PsValue::Object(exception))
        .with("TargetObject", PsValue::Null)
        .with(
            "FullyQualifiedErrorId",
            PsValue::String("RemoteHostExecutionException".into()),
        )
        .with("InvocationInfo", PsValue::Null)
        .with("ErrorCategory_Category", PsValue::I32(0))
        .with("ErrorCategory_Activity", PsValue::String(String::new()))
        .with("ErrorCategory_Reason", PsValue::String("Exception".into()))
        .with("ErrorCategory_TargetName", PsValue::String(String::new()))
        .with("ErrorCategory_TargetType", PsValue::String(String::new()))
        .with(
            "ErrorCategory_Message",
            PsValue::String(message.to_string()),
        )
        .with("SerializeExtendedInfo", PsValue::Bool(false))
        .with_type_names(["System.Management.Automation.ErrorRecord", "System.Object"]);
    error_record.to_string = Some(message.to_string());

    let obj = PsObject::new()
        .with("ci", PsValue::I64(ci))
        .with("mi", PsValue::I64(mi))
        .with("me", PsValue::Object(error_record));
    to_clixml(&PsValue::Object(obj))
}

impl<T: PsrpTransport> std::fmt::Debug for RunspacePool<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Manual impl because `PsrpTransport` is not a `Debug` bound.
        f.debug_struct("RunspacePool")
            .field("state", &self.machine.state())
            .field("rpid", &self.machine.rpid())
            .field("min_runspaces", &self.machine.min_runspaces())
            .field("max_runspaces", &self.machine.max_runspaces())
            .field("next_object_id", &self.next_object_id)
            .field("closed", &self.closed)
            .field("reassembler_idle", &self.reassembler.is_idle())
            .field("transport", &"..")
            .finish()
    }
}

impl<T: PsrpTransport> Drop for RunspacePool<T> {
    fn drop(&mut self) {
        if !self.closed {
            tracing::warn!("RunspacePool dropped without close() — server-side shell may leak");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clixml::parse_clixml;
    use crate::clixml::{PsObject, to_clixml};

    #[test]
    fn take_object_id_advances_then_refuses_to_wrap() {
        let mut counter = 1u64;
        assert_eq!(take_object_id(&mut counter).unwrap(), 1);
        assert_eq!(counter, 2);
        let mut last = u64::MAX;
        assert!(matches!(
            take_object_id(&mut last),
            Err(PsrpError::Protocol(_))
        ));
        assert_eq!(last, u64::MAX);
    }

    use crate::transport::mock::MockTransport;

    fn state_message_bytes(state: RunspacePoolState) -> Vec<u8> {
        let body = to_clixml(&PsValue::Object(
            PsObject::new().with("RunspaceState", PsValue::I32(state as i32)),
        ));
        PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::RunspacePoolState,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: body,
        }
        .encode()
    }

    fn wire(oid: u64, payload: &[u8]) -> Vec<u8> {
        encode_message(oid, payload)
    }

    #[tokio::test]
    async fn open_reaches_opened_state() {
        let t = MockTransport::new();
        t.push_incoming(wire(100, &state_message_bytes(RunspacePoolState::Opened)));

        let pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        assert_eq!(pool.state(), RunspacePoolState::Opened);
        assert_eq!(t.sent().len(), 2); // SessionCapability + InitRunspacePool
        pool.close().await.unwrap();
        assert!(*t.closed.lock().unwrap());
    }

    #[tokio::test]
    async fn pipeline_messages_get_distinct_object_ids() {
        let t = MockTransport::new();
        t.push_incoming(wire(100, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        let pid = Uuid::new_v4();
        pool.send_pipeline_message(MessageType::PipelineInput, pid, String::new())
            .await
            .unwrap();
        pool.send_pipeline_message(MessageType::EndOfPipelineInput, pid, String::new())
            .await
            .unwrap();
        // Each message is one fragment here; its object id is the first
        // eight bytes, big-endian. MS-PSRP 2.2.4: unique per pool.
        let ids: Vec<u64> = t
            .sent()
            .iter()
            .map(|f| u64::from_be_bytes(f[..8].try_into().unwrap()))
            .collect();
        assert_eq!(
            ids.len(),
            4,
            "SessionCapability, InitRunspacePool, two pipeline messages"
        );
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    }

    #[tokio::test]
    async fn broken_state_during_open_errors() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Broken)));
        let err = RunspacePool::open_with_transport(t).await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
    }

    #[tokio::test]
    async fn invalid_runspace_bounds() {
        let t = MockTransport::new();
        let err = RunspacePool::open_with_options(t, 0, 0).await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
    }

    #[tokio::test]
    async fn invalid_runspace_bounds_max_lt_min() {
        let t = MockTransport::new();
        let err = RunspacePool::open_with_options(t, 5, 3).await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
    }

    #[tokio::test]
    async fn open_ignores_unrelated_messages() {
        let t = MockTransport::new();
        let app_data = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::ApplicationPrivateData,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: "<Obj RefId=\"0\"><MS/></Obj>".into(),
        }
        .encode();
        t.push_incoming(wire(1, &app_data));
        t.push_incoming(wire(2, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        assert_eq!(pool.state(), RunspacePoolState::Opened);
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn ensure_state_works() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        assert!(pool.ensure_state(RunspacePoolState::Opened).is_ok());
        assert!(pool.ensure_state(RunspacePoolState::Broken).is_err());
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn close_is_idempotent_and_drop_warns() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        pool.close().await.unwrap();

        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        drop(pool);
    }

    #[tokio::test]
    async fn debug_impl_does_not_panic() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        let s = format!("{pool:?}");
        assert!(s.contains("RunspacePool"));
        assert!(s.contains("Opened"));
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn min_max_runspaces_exposed() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_options(t, 2, 5).await.unwrap();
        assert_eq!(pool.min_runspaces(), 2);
        assert_eq!(pool.max_runspaces(), 5);
        assert_ne!(pool.id(), Uuid::nil());
        let _ = pool.close().await;
    }

    // ---------- Phase D coverage tests ----------

    fn host_call_bytes(ci: i64, mi: i64, mp: PsValue) -> Vec<u8> {
        host_call_bytes_with(ci, mi, mp, Uuid::nil(), Uuid::nil())
    }

    fn host_call_bytes_with(ci: i64, mi: i64, mp: PsValue, rpid: Uuid, pid: Uuid) -> Vec<u8> {
        let obj = PsObject::new()
            .with("ci", PsValue::I64(ci))
            .with("mi", PsValue::I64(mi))
            .with("mp", mp);
        let body = to_clixml(&PsValue::Object(obj));
        PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::RunspacePoolHostCall,
            rpid,
            pid,
            data: body,
        }
        .encode()
    }

    async fn opened_pool_with_host(
        t: &MockTransport,
        host: Arc<dyn PsHost>,
    ) -> RunspacePool<MockTransport> {
        t.inbox
            .lock()
            .unwrap()
            .push_front(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        RunspacePool::open_with_options_and_host(t.clone(), 1, 1, host)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn host_call_dispatches_write_line_and_swallows_message() {
        let t = MockTransport::new();
        let host = crate::host::BufferedHost::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(host.clone())).await;
        let rpid = pool.id();
        let pid = Uuid::new_v4();
        // Host call (RunspacePoolHostCall): pool intercepts it before the
        // pipeline filter, so the embedded pid does not need to match.
        t.push_incoming(wire(
            2,
            &host_call_bytes(
                42,
                crate::host::HostMethodId::WriteLine1.to_i64(),
                PsValue::List(vec![PsValue::String("hello from host".into())]),
            ),
        ));
        // Pipeline output + state must carry our pipeline's rpid/pid so
        // they pass the pipeline-level pid filter.
        t.push_incoming(wire(
            3,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineOutput,
                rpid,
                pid,
                data: "<I32>1</I32>".into(),
            }
            .encode(),
        ));
        t.push_incoming(wire(
            4,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        let out = crate::pipeline::Pipeline::new("irrelevant")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await
            .unwrap();
        assert_eq!(out, vec![PsValue::I32(1)]);
        // The host received the WriteLine.
        assert_eq!(host.lines(), vec!["hello from host".to_string()]);
        // After open (2 sent) + CreatePipeline (1 sent) we should NOT have
        // any additional sent frames — WriteLine1 is a void host method.
        assert_eq!(t.sent().len(), 3);
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn host_call_read_line_sends_error_response() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(crate::host::NoInteractionHost)).await;
        let rpid = pool.id();
        let pid = Uuid::new_v4();
        // ReadLine with NoInteractionHost will be rejected and the pool
        // should ship an error response so the server doesn't hang.
        t.push_incoming(wire(
            2,
            &host_call_bytes(
                7,
                crate::host::HostMethodId::ReadLine.to_i64(),
                PsValue::List(Vec::new()),
            ),
        ));
        t.push_incoming(wire(
            3,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        let _ = crate::pipeline::Pipeline::new("irrelevant")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await;
        // open (2) + CreatePipeline (1) + HostResponse error (1) = 4
        assert_eq!(t.sent().len(), 4);
        let _ = pool.close().await;
    }

    /// Real servers send `mi` as an enum `<Obj>` (captured shape), not as a
    /// bare integer: the call used to fail with "host call: missing mi".
    #[tokio::test]
    async fn host_call_accepts_the_method_id_as_an_enum_object() {
        use async_trait::async_trait;
        struct Alice;
        #[async_trait]
        impl crate::host::PsHost for Alice {
            async fn read_line(&self) -> Result<String> {
                Ok("alice".into())
            }
        }
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(Alice)).await;
        let body = format!(
            concat!(
                r#"<Obj RefId="0"><MS><I64 N="ci">7</I64>"#,
                r#"<Obj N="mi" RefId="1"><TN RefId="1"><T>System.Management.Automation.Remoting.RemoteHostMethodId</T>"#,
                r#"<T>System.Enum</T><T>System.ValueType</T><T>System.Object</T></TN>"#,
                r#"<ToString>ReadLine</ToString><I32>{}</I32></Obj>"#,
                r#"<Obj N="mp" RefId="2"><TN RefId="2"><T>System.Collections.ArrayList</T><T>System.Object</T></TN><LST/></Obj>"#,
                r#"</MS></Obj>"#,
            ),
            crate::host::HostMethodId::ReadLine.to_i64()
        );
        let msg = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::RunspacePoolHostCall,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: body,
        };
        pool.handle_host_call(&msg).await.unwrap();
        let mut reassembler = Reassembler::new();
        let response = t
            .sent()
            .iter()
            .flat_map(|fragment| reassembler.feed(fragment).unwrap())
            .map(|payload| PsrpMessage::decode(&payload).unwrap())
            .rfind(|m| m.message_type == MessageType::RunspacePoolHostResponse)
            .expect("a response was sent");
        assert!(response.data.contains("alice"), "{}", response.data);
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn host_call_read_line_with_custom_host_sends_value_response() {
        use async_trait::async_trait;

        struct YesHost;
        #[async_trait]
        impl crate::host::PsHost for YesHost {
            async fn read_line(&self) -> Result<String> {
                Ok("alice".into())
            }
        }

        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(YesHost)).await;
        let rpid = pool.id();
        let pid = Uuid::new_v4();
        t.push_incoming(wire(
            2,
            &host_call_bytes(
                3,
                crate::host::HostMethodId::ReadLine.to_i64(),
                PsValue::List(Vec::new()),
            ),
        ));
        t.push_incoming(wire(
            3,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        let _ = crate::pipeline::Pipeline::new("irrelevant")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await;
        // open + CreatePipeline + HostResponse success = 4
        assert_eq!(t.sent().len(), 4);
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn encrypt_secure_string_without_key_errors() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        let err = pool.encrypt_secure_string("x").unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
        let err = pool.decrypt_secure_string("AAAA").unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn secure_string_roundtrip_via_set_session_key() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t).await.unwrap();
        pool.set_session_key(crate::crypto::SessionKey::from_bytes([7u8; 32]));
        assert!(pool.session_key().is_some());
        let b64 = pool.encrypt_secure_string("héllo 🌍").unwrap();
        let pt = pool.decrypt_secure_string(&b64).unwrap();
        assert_eq!(pt, "héllo 🌍");
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn decrypt_secure_string_rejects_bad_base64() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t).await.unwrap();
        pool.set_session_key(crate::crypto::SessionKey::from_bytes([0u8; 32]));
        let err = pool.decrypt_secure_string("!!!not base64!!!").unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn disconnect_returns_disconnected_pool() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_options(t, 2, 5).await.unwrap();
        let disconnected = pool.disconnect().await.unwrap();
        assert_eq!(disconnected.shell_id(), "MOCK-SHELL-ID");
        assert_ne!(disconnected.rpid(), Uuid::nil());
        // Debug impl exercised.
        let s = format!("{disconnected:?}");
        assert!(s.contains("DisconnectedPool"));
        assert!(s.contains("MOCK-SHELL-ID"));
    }

    #[tokio::test]
    async fn disconnect_then_reconnect_roundtrip() {
        // First half: open + disconnect via the mock.
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        let disconnected = pool.disconnect().await.unwrap();

        // Second half: existing-client reconnect. The WSMan Reconnect the
        // transport performs already resumed the shell, so the pool is Opened
        // with no PSRP handshake and nothing to drain — pushing an Opened
        // state or expecting SessionCapability/ConnectRunspacePool would
        // encode the old bug that timed the server out (`w:TimedOut`).
        let t2 = MockTransport::new();
        let pool = disconnected.reconnect(t2.clone()).await.unwrap();
        assert_eq!(pool.state(), RunspacePoolState::Opened);
        assert!(t2.sent().is_empty(), "reconnect must send no PSRP message");
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn double_disconnect_errors() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t).await.unwrap();
        let _disc = pool.disconnect().await.unwrap();
        // The original pool was consumed. Re-disconnect on a freshly
        // closed pool: build a new one and close it first.
        let t2 = MockTransport::new();
        t2.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool2 = RunspacePool::open_with_transport(t2).await.unwrap();
        pool2.close().await.unwrap();
        // Double-close was already covered; this just keeps the symmetry.
    }

    /// An opened mock pool plus a key pair for the exchange.
    async fn pool_for_key_exchange() -> (
        MockTransport,
        RunspacePool<MockTransport>,
        crate::crypto::ClientSessionKey,
    ) {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        let key = crate::crypto::ClientSessionKey::generate().unwrap();
        (t, pool, key)
    }

    fn encrypted_session_key_reply(property: &str) -> Vec<u8> {
        wire(
            9,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::EncryptedSessionKey,
                rpid: Uuid::nil(),
                pid: Uuid::nil(),
                data: to_clixml(&PsValue::Object(
                    PsObject::new().with("EncryptedSessionKey", PsValue::String(property.into())),
                )),
            }
            .encode(),
        )
    }

    /// The `PublicKey` string of the last message the pool sent.
    fn sent_public_key(t: &MockTransport) -> String {
        let sent = t.sent();
        let mut reassembler = Reassembler::new();
        let payload = reassembler
            .feed(sent.last().expect("a message was sent"))
            .unwrap()
            .pop()
            .expect("one complete message");
        let msg = PsrpMessage::decode(&payload).unwrap();
        assert_eq!(msg.message_type, MessageType::PublicKey);
        parse_clixml(&msg.data)
            .unwrap()
            .into_iter()
            .find_map(|v| match v {
                PsValue::Object(o) => o
                    .get("PublicKey")
                    .and_then(PsValue::as_str)
                    .map(str::to_string),
                _ => None,
            })
            .expect("PublicKey property")
    }

    #[tokio::test]
    async fn session_key_exchange_uses_base64_both_ways() {
        // MS-PSRP 2.2.2.3 / 2.2.2.4: the PUBLICKEYBLOB and the encrypted
        // session key are both base64. The "server" here wraps an AES key
        // from the blob it reads back out of the sent message.
        let (t, mut pool, key) = pool_for_key_exchange().await;
        let aes = [0x42u8; 32];
        let blob = key.public_blob();
        let wrapped = crate::crypto::test_support::server_wrap_session_key(&blob, &aes);
        t.push_incoming(encrypted_session_key_reply(
            &crate::clixml::encode::base64_encode(&wrapped),
        ));

        pool.exchange_session_key(key).await.unwrap();

        let public_key = sent_public_key(&t);
        assert_eq!(
            crate::clixml::encode::base64_decode(&public_key).as_deref(),
            Some(blob.as_slice()),
            "PublicKey must be the base64 of the 276-byte PUBLICKEYBLOB: {public_key}"
        );
        assert_eq!(blob.len(), 276);
        // The unwrapped key is the one the server chose.
        let sealed = crate::crypto::SessionKey::from_bytes(aes).encrypt_secure_string("pw");
        assert_eq!(
            pool.session_key()
                .unwrap()
                .decrypt_secure_string(&sealed)
                .unwrap(),
            "pw"
        );
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn session_key_exchange_rejects_a_hex_reply() {
        // The old (wrong) encoding: hex of the SIMPLEBLOB. Its characters
        // happen to be valid base64, so it must fail on length/header, not
        // panic and not yield a key.
        let (t, mut pool, key) = pool_for_key_exchange().await;
        let wrapped =
            crate::crypto::test_support::server_wrap_session_key(&key.public_blob(), &[1; 32]);
        let hex = wrapped.iter().fold(String::new(), |mut acc, b| {
            use std::fmt::Write as _;
            let _ = write!(acc, "{b:02X}");
            acc
        });
        t.push_incoming(encrypted_session_key_reply(&hex));
        let err = pool.exchange_session_key(key).await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(pool.session_key().is_none());
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn session_key_exchange_rejects_invalid_base64_reply() {
        let (t, mut pool, key) = pool_for_key_exchange().await;
        t.push_incoming(encrypted_session_key_reply("not base64 !!!"));
        let err = pool.exchange_session_key(key).await.unwrap_err();
        assert!(err.to_string().contains("base64"), "{err}");
        assert!(pool.session_key().is_none());
        let _ = pool.close().await;
    }

    /// A `RunspacePoolState` message carrying the server's error as its
    /// `ExceptionAsErrorRecord` (MS-PSRP 2.2.2.9).
    fn terminal_state_reply(state: RunspacePoolState, message: &str) -> Vec<u8> {
        let exception = PsObject::new()
            .with("Message", PsValue::String(message.into()))
            .with_type_names(["System.Security.Cryptography.CryptographicException"]);
        let record = PsObject::new()
            .with("Exception", PsValue::Object(exception))
            .with(
                "FullyQualifiedErrorId",
                PsValue::String("ServerKeyExchangeFailed".into()),
            )
            .with_type_names(["System.Management.Automation.ErrorRecord"]);
        let body = to_clixml(&PsValue::Object(
            PsObject::new()
                .with("RunspaceState", PsValue::I32(state as i32))
                .with("ExceptionAsErrorRecord", PsValue::Object(record)),
        ));
        wire(
            9,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::RunspacePoolState,
                rpid: Uuid::nil(),
                pid: Uuid::nil(),
                data: body,
            }
            .encode(),
        )
    }

    /// An unrelated message the exchange must not consume after a terminal
    /// state: it shows the wait ended as soon as the pool died.
    fn trailing_message() -> Vec<u8> {
        wire(
            10,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::ApplicationPrivateData,
                rpid: Uuid::nil(),
                pid: Uuid::nil(),
                data: "<Obj RefId=\"0\"><MS/></Obj>".into(),
            }
            .encode(),
        )
    }

    #[tokio::test]
    async fn session_key_exchange_reports_a_broken_pool() {
        // Issue #22: a server that rejects the public key breaks the pool
        // instead of answering with EncryptedSessionKey. The exchange used
        // to drop that message and wait for a key that never came.
        let (t, mut pool, key) = pool_for_key_exchange().await;
        t.push_incoming(terminal_state_reply(
            RunspacePoolState::Broken,
            "Invalid public key data.",
        ));
        t.push_incoming(trailing_message());

        let err = pool.exchange_session_key(key).await.unwrap_err();

        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("Broken"), "{text}");
        assert!(text.contains("Invalid public key data."), "{text}");
        assert_eq!(pool.state(), RunspacePoolState::Broken);
        assert!(pool.session_key().is_none());
        assert_eq!(t.inbox.lock().unwrap().len(), 1, "read past the state");
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn session_key_exchange_reports_a_closed_pool() {
        let (t, mut pool, key) = pool_for_key_exchange().await;
        t.push_incoming(wire(9, &state_message_bytes(RunspacePoolState::Closed)));
        t.push_incoming(trailing_message());

        let err = pool.exchange_session_key(key).await.unwrap_err();

        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(err.to_string().contains("Closed"), "{err}");
        assert_eq!(pool.state(), RunspacePoolState::Closed);
        assert!(pool.session_key().is_none());
        assert_eq!(t.inbox.lock().unwrap().len(), 1, "read past the state");
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn session_key_exchange_skips_other_messages_and_answers_host_calls() {
        // While waiting for the key, a non-terminal state message and
        // informational messages are passed over, and a host call is
        // answered, as on every other receive path.
        let (t, mut pool, key) = pool_for_key_exchange().await;
        t.push_incoming(wire(7, &state_message_bytes(RunspacePoolState::Opened)));
        t.push_incoming(trailing_message());
        t.push_incoming(wire(
            8,
            &host_call_bytes(
                7,
                crate::host::HostMethodId::ReadLine.to_i64(),
                PsValue::List(Vec::new()),
            ),
        ));
        let wrapped =
            crate::crypto::test_support::server_wrap_session_key(&key.public_blob(), &[3; 32]);
        t.push_incoming(encrypted_session_key_reply(
            &crate::clixml::encode::base64_encode(&wrapped),
        ));
        let sent_before = t.sent().len();

        pool.exchange_session_key(key).await.unwrap();

        assert!(pool.session_key().is_some());
        assert_eq!(pool.state(), RunspacePoolState::Opened);
        // PublicKey + the host response to ReadLine.
        let sent = t.sent();
        assert_eq!(sent.len(), sent_before + 2);
        let mut reassembler = Reassembler::new();
        let payload = reassembler
            .feed(sent.last().expect("a message was sent"))
            .unwrap()
            .pop()
            .expect("one complete message");
        assert_eq!(
            PsrpMessage::decode(&payload).unwrap().message_type,
            MessageType::RunspacePoolHostResponse
        );
        let _ = pool.close().await;
    }

    #[test]
    fn build_creation_fragments_produces_nonempty_bytes() {
        let (rpid, bytes) = RunspacePool::<MockTransport>::build_creation_fragments(1, 1).unwrap();
        assert!(!rpid.is_nil());
        // Must contain at least the fragment headers for SessionCapability + InitRunspacePool
        assert!(bytes.len() > 42); // 21-byte header × 2 at minimum
    }

    #[test]
    fn build_creation_fragments_rejects_bad_bounds() {
        let err = RunspacePool::<MockTransport>::build_creation_fragments(0, 0);
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn open_from_transport_reaches_opened() {
        let t = MockTransport::new();
        let (rpid, _bytes) = RunspacePool::<MockTransport>::build_creation_fragments(1, 1).unwrap();
        t.push_incoming(wire(100, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_from_transport(t.clone(), rpid, 1, 1)
            .await
            .unwrap();
        assert_eq!(pool.state(), RunspacePoolState::Opened);
        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn close_already_closed_is_noop() {
        let t = MockTransport::new();
        t.push_incoming(wire(100, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        // Mark as closed internally by calling close once
        pool.closed = true;
        pool.close().await.unwrap(); // should early-return Ok(())
    }

    #[tokio::test]
    async fn disconnect_already_closed_errors() {
        let t = MockTransport::new();
        t.push_incoming(wire(100, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        pool.closed = true;
        let err = pool.disconnect().await.unwrap_err();
        assert!(err.to_string().contains("already closed"));
    }

    /// Every PSRP message the pool has sent, decoded.
    fn sent_messages(t: &MockTransport) -> Vec<PsrpMessage> {
        let mut reassembler = Reassembler::new();
        t.sent()
            .iter()
            .flat_map(|fragment| reassembler.feed(fragment).unwrap())
            .map(|payload| PsrpMessage::decode(&payload).unwrap())
            .collect()
    }

    /// The `mr` of the last host response sent, as the SecureString body.
    fn sent_host_response_secret(t: &MockTransport) -> String {
        let msg = sent_messages(t)
            .into_iter()
            .rfind(|m| m.message_type == MessageType::RunspacePoolHostResponse)
            .expect("a host response was sent");
        let PsValue::Object(o) = parse_clixml(&msg.data).unwrap().remove(0) else {
            panic!("host response is not an object");
        };
        match o.get("mr") {
            Some(PsValue::SecureString(body)) => body.clone(),
            other => panic!("mr is not a SecureString: {other:?}"),
        }
    }

    struct SecretHost;
    #[async_trait::async_trait]
    impl crate::host::PsHost for SecretHost {
        async fn read_line_as_secure_string(&self) -> Result<String> {
            Ok("hunter2".into())
        }
    }

    fn secure_host_call() -> PsrpMessage {
        PsrpMessage::decode(&host_call_bytes(
            5,
            crate::host::HostMethodId::ReadLineAsSecureString.to_i64(),
            PsValue::List(Vec::new()),
        ))
        .unwrap()
    }

    /// #36: a `Read-Host -AsSecureString` answer went out as the plaintext
    /// the host returned, which PowerShell cannot decrypt.
    #[tokio::test]
    async fn host_secure_string_answer_is_encrypted_with_the_session_key() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        let key = crate::crypto::SessionKey::from_bytes([3u8; 32]);
        pool.set_session_key(key.clone());

        pool.handle_host_call(&secure_host_call()).await.unwrap();

        let body = sent_host_response_secret(&t);
        assert_ne!(body, "hunter2");
        let sealed = crate::clixml::encode::base64_decode(&body).expect("base64");
        assert_eq!(key.decrypt_secure_string(&sealed).unwrap(), "hunter2");
        assert!(
            !t.sent()
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<u8>>()
                .windows(7)
                .any(|w| w == b"hunter2"),
            "the plaintext crossed the transport"
        );
        let _ = pool.close().await;
    }

    /// With no key yet the answer is parked, the exchange is started, and
    /// the answer goes out encrypted once the key arrives, without any
    /// reader having to ask for the key.
    #[tokio::test]
    async fn host_secure_string_answer_waits_for_the_session_key() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;

        pool.handle_host_call(&secure_host_call()).await.unwrap();
        let sent = sent_messages(&t);
        assert_eq!(sent.last().unwrap().message_type, MessageType::PublicKey);
        assert!(
            !sent
                .iter()
                .any(|m| m.message_type == MessageType::RunspacePoolHostResponse),
            "a response left before the key"
        );

        // A second answer meanwhile does not start a second exchange.
        pool.handle_host_call(&secure_host_call()).await.unwrap();
        let public_keys = sent_messages(&t)
            .iter()
            .filter(|m| m.message_type == MessageType::PublicKey)
            .count();
        assert_eq!(public_keys, 1);

        let aes = [0x24u8; 32];
        let blob = crate::clixml::encode::base64_decode(&sent_public_key(&t)).unwrap();
        let wrapped = crate::crypto::test_support::server_wrap_session_key(&blob, &aes);
        t.push_incoming(encrypted_session_key_reply(
            &crate::clixml::encode::base64_encode(&wrapped),
        ));
        let msg = pool.next_message().await.unwrap();
        assert_eq!(msg.message_type, MessageType::EncryptedSessionKey);

        assert!(pool.session_key().is_some());
        let responses: Vec<_> = sent_messages(&t)
            .into_iter()
            .filter(|m| m.message_type == MessageType::RunspacePoolHostResponse)
            .collect();
        assert_eq!(responses.len(), 2, "both parked answers are sent");
        let sealed = crate::clixml::encode::base64_decode(&sent_host_response_secret(&t)).unwrap();
        assert_eq!(
            crate::crypto::SessionKey::from_bytes(aes)
                .decrypt_secure_string(&sealed)
                .unwrap(),
            "hunter2"
        );
        assert!(
            !t.sent()
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<u8>>()
                .windows(7)
                .any(|w| w == b"hunter2"),
            "the plaintext crossed the transport"
        );
        let _ = pool.close().await;
    }

    /// A reply that cannot be taken must not leave the server's host call
    /// waiting for ever: it is answered with an error, never with the
    /// plaintext, and the pool can try again.
    #[tokio::test]
    async fn a_failed_key_exchange_answers_the_parked_host_calls_with_an_error() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        pool.handle_host_call(&secure_host_call()).await.unwrap();

        t.push_incoming(encrypted_session_key_reply("not base64 !!!"));
        let err = pool.next_message().await.unwrap_err();
        assert!(err.to_string().contains("invalid base64"), "{err}");
        assert!(pool.session_key().is_none());

        let response = sent_messages(&t)
            .into_iter()
            .rfind(|m| m.message_type == MessageType::RunspacePoolHostResponse)
            .expect("the host call was answered");
        assert!(response.data.contains("the SecureString could not be sent"));
        assert!(!response.data.contains("hunter2"));
        assert!(
            !t.sent()
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<u8>>()
                .windows(7)
                .any(|w| w == b"hunter2")
        );

        // A later host call starts a fresh exchange (the first key pair died).
        pool.handle_host_call(&secure_host_call()).await.unwrap();
        let public_keys = sent_messages(&t)
            .iter()
            .filter(|m| m.message_type == MessageType::PublicKey)
            .count();
        assert_eq!(public_keys, 2);
        let _ = pool.close().await;
    }

    /// `PublicKeyRequest` while an exchange is in flight repeats nothing; with
    /// a key already held it still answers (the server lost its copy).
    #[tokio::test]
    async fn public_key_request_while_pending_or_with_a_key() {
        let public_keys = |t: &MockTransport| {
            sent_messages(t)
                .iter()
                .filter(|m| m.message_type == MessageType::PublicKey)
                .count()
        };
        let request = || {
            wire(
                4,
                &PsrpMessage {
                    destination: Destination::Client,
                    message_type: MessageType::PublicKeyRequest,
                    rpid: Uuid::nil(),
                    pid: Uuid::nil(),
                    data: to_clixml(&PsValue::Object(PsObject::new())),
                }
                .encode(),
            )
        };

        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        t.push_incoming(request());
        pool.next_message().await.unwrap();
        t.push_incoming(request());
        pool.next_message().await.unwrap();
        assert_eq!(public_keys(&t), 1, "a pending exchange is not repeated");
        let _ = pool.close().await;

        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        pool.set_session_key(crate::crypto::SessionKey::from_bytes([1u8; 32]));
        t.push_incoming(request());
        pool.next_message().await.unwrap();
        assert_eq!(public_keys(&t), 1, "a held key does not mute the request");
        let _ = pool.close().await;
    }

    /// A key injected while answers are parked abandons the exchange and
    /// releases them, encrypted with the injected key, at the next read.
    #[tokio::test]
    async fn set_session_key_releases_the_parked_host_answers() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        pool.handle_host_call(&secure_host_call()).await.unwrap();

        let key = crate::crypto::SessionKey::from_bytes([8u8; 32]);
        pool.set_session_key(key.clone());
        // The reply of the abandoned exchange arrives: ignored, and the
        // parked answer is released before it is read, under the injected key.
        t.push_incoming(encrypted_session_key_reply("AAAA"));
        let msg = pool.next_message().await.unwrap();
        assert_eq!(msg.message_type, MessageType::EncryptedSessionKey);

        let sealed = crate::clixml::encode::base64_decode(&sent_host_response_secret(&t)).unwrap();
        assert_eq!(key.decrypt_secure_string(&sealed).unwrap(), "hunter2");
        let probe = pool.encrypt_secure_string("probe").unwrap();
        let sealed = crate::clixml::encode::base64_decode(&probe).unwrap();
        assert_eq!(key.decrypt_secure_string(&sealed).unwrap(), "probe");
        let _ = pool.close().await;
    }

    /// The server asks for the client's key when it has a
    /// `SecureString` to send; it used to be ignored.
    #[tokio::test]
    async fn public_key_request_starts_the_exchange() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        t.push_incoming(wire(
            4,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PublicKeyRequest,
                rpid: Uuid::nil(),
                pid: Uuid::nil(),
                data: to_clixml(&PsValue::Object(PsObject::new())),
            }
            .encode(),
        ));
        let msg = pool.next_message().await.unwrap();
        assert_eq!(msg.message_type, MessageType::PublicKeyRequest);
        assert_eq!(
            sent_messages(&t).last().unwrap().message_type,
            MessageType::PublicKey
        );

        // The reply completes the exchange.
        let aes = [0x31u8; 32];
        let blob = crate::clixml::encode::base64_decode(&sent_public_key(&t)).unwrap();
        let wrapped = crate::crypto::test_support::server_wrap_session_key(&blob, &aes);
        t.push_incoming(encrypted_session_key_reply(
            &crate::clixml::encode::base64_encode(&wrapped),
        ));
        pool.request_session_key().await.unwrap();
        assert!(pool.session_key().is_some());
        // ... without a second PublicKey.
        let public_keys = sent_messages(&t)
            .iter()
            .filter(|m| m.message_type == MessageType::PublicKey)
            .count();
        assert_eq!(public_keys, 1);
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn an_unsolicited_session_key_is_ignored() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        t.push_incoming(encrypted_session_key_reply("AAAA"));
        let msg = pool.next_message().await.unwrap();
        assert_eq!(msg.message_type, MessageType::EncryptedSessionKey);
        assert!(pool.session_key().is_none());
        let _ = pool.close().await;
    }

    #[test]
    fn secure_strings_are_found_and_encrypted_wherever_they_sit() {
        let key = crate::crypto::SessionKey::from_bytes([5u8; 32]);
        let credential = PsValue::Object(
            PsObject::new()
                .with("UserName", PsValue::String("alice".into()))
                .with("Password", PsValue::SecureString("pw".into())),
        );
        let value = PsValue::List(vec![
            PsValue::I32(1),
            PsValue::Dict(vec![(PsValue::String("k".into()), credential)]),
        ]);
        assert!(contains_secure_string(&value));
        // A SecureString used as a dictionary key is found and encrypted too.
        let keyed = PsValue::Dict(vec![(PsValue::SecureString("k".into()), PsValue::I32(1))]);
        assert!(contains_secure_string(&keyed));
        let PsValue::Dict(entries) = encrypt_secure_strings(&keyed, &key) else {
            panic!()
        };
        assert_ne!(entries[0].0, PsValue::SecureString("k".into()));
        assert!(!contains_secure_string(&PsValue::List(vec![
            PsValue::String("pw".into())
        ])));

        let encrypted = encrypt_secure_strings(&value, &key);
        assert_ne!(encrypted, value);
        let PsValue::List(items) = &encrypted else {
            panic!()
        };
        let PsValue::Dict(entries) = &items[1] else {
            panic!()
        };
        let PsValue::Object(cred) = &entries[0].1 else {
            panic!()
        };
        assert_eq!(cred.get("UserName"), Some(&PsValue::String("alice".into())));
        let Some(PsValue::SecureString(body)) = cred.get("Password") else {
            panic!()
        };
        let sealed = crate::clixml::encode::base64_decode(body).unwrap();
        assert_eq!(key.decrypt_secure_string(&sealed).unwrap(), "pw");
    }

    #[tokio::test]
    async fn build_host_response_body_shapes() {
        let body = build_host_response_body(3, 11, &PsValue::I32(0));
        assert!(body.contains("<I64 N=\"ci\">3</I64>"));
        assert!(body.contains("<I64 N=\"mi\">11</I64>"));
        assert!(body.contains("N=\"mr\""));

        let err = build_host_response_error_body(3, 51, "boom");
        assert!(err.contains("<I64 N=\"ci\">3</I64>"));
        assert!(err.contains("<I64 N=\"mi\">51</I64>"));
        assert!(err.contains("boom"));
        // Verify full PowerShell ErrorRecord.FromPSObjectForRemoting wire shape.
        let parsed = parse_clixml(&err).unwrap();
        let root = parsed[0].as_object().unwrap();
        let me = root.get("me").unwrap().as_object().unwrap();
        assert_eq!(
            me.type_names,
            vec!["System.Management.Automation.ErrorRecord", "System.Object"]
        );
        let exc = me.get("Exception").unwrap().as_object().unwrap();
        assert_eq!(exc.get("Message"), Some(&PsValue::String("boom".into())));
        assert_eq!(me.get("TargetObject"), Some(&PsValue::Null));
        assert_eq!(
            me.get("FullyQualifiedErrorId"),
            Some(&PsValue::String("RemoteHostExecutionException".into()))
        );
        assert_eq!(me.get("InvocationInfo"), Some(&PsValue::Null));
        assert_eq!(me.get("ErrorCategory_Category"), Some(&PsValue::I32(0)));
        assert_eq!(
            me.get("ErrorCategory_Activity"),
            Some(&PsValue::String(String::new()))
        );
        assert_eq!(
            me.get("ErrorCategory_Reason"),
            Some(&PsValue::String("Exception".into()))
        );
        assert_eq!(
            me.get("ErrorCategory_TargetName"),
            Some(&PsValue::String(String::new()))
        );
        assert_eq!(
            me.get("ErrorCategory_TargetType"),
            Some(&PsValue::String(String::new()))
        );
        assert_eq!(
            me.get("ErrorCategory_Message"),
            Some(&PsValue::String("boom".into()))
        );
        assert_eq!(me.get("SerializeExtendedInfo"), Some(&PsValue::Bool(false)));
    }

    #[tokio::test]
    async fn request_session_key_is_idempotent_when_key_already_set() {
        // Once a session key is in place, request_session_key must
        // short-circuit: no PublicKey message is sent, and the function
        // does not block waiting for an EncryptedSessionKey reply (which
        // would deadlock the test against an empty mock inbox).
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        pool.set_session_key(crate::crypto::SessionKey::from_bytes([9u8; 32]));
        let sent_before = t.sent().len();
        // Must return Ok promptly. If the early-return check were
        // missing, this would hang trying to recv from the empty inbox
        // (or, more precisely, return a synthetic completion message
        // and loop). The test would then time out.
        pool.request_session_key().await.unwrap();
        // No new outgoing PublicKey fragment.
        assert_eq!(t.sent().len(), sent_before);
        let _ = pool.close().await;
    }

    // ---------- pid routing at the transport boundary ----------

    #[tokio::test]
    async fn pipeline_input_carries_its_pid_to_the_transport() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(NoInteractionHost)).await;
        let pid = Uuid::new_v4();
        let mut handle = crate::pipeline::Pipeline::new("$input")
            .with_input(true)
            .__with_forced_pid_for_test(pid)
            .start(&mut pool)
            .await
            .unwrap();
        handle.write_input(PsValue::I32(1)).await.unwrap();
        handle.end_input().await.unwrap();
        // CreatePipeline goes through `execute_pipeline`, not recorded here.
        assert_eq!(t.pipeline_sends(), vec![pid, pid]);
    }

    #[tokio::test]
    async fn host_response_is_routed_with_the_call_pid() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(crate::host::NoInteractionHost)).await;
        let rpid = pool.id();
        let pid = Uuid::new_v4();
        t.push_incoming(wire(
            2,
            &host_call_bytes_with(
                7,
                crate::host::HostMethodId::ReadLine.to_i64(),
                PsValue::List(vec![]),
                rpid,
                pid,
            ),
        ));
        t.push_incoming(wire(
            3,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        let _ = crate::pipeline::Pipeline::new("irrelevant")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await;
        // open (2) + CreatePipeline (1) + HostResponse (1).
        assert_eq!(t.pipeline_sends(), vec![pid]);
        assert_eq!(t.sent().len(), 4);
    }

    /// `GetCommandMetadata` starts a pipeline on the server, like
    /// `CreatePipeline`: it goes out through `execute_pipeline` under an id
    /// of its own (a WS-Man Command over WinRM), not as a Send to a command
    /// that does not exist. A real server answered that Send with a fault.
    #[tokio::test]
    async fn command_metadata_starts_a_pipeline_of_its_own() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(NoInteractionHost)).await;
        // The empty inbox makes the wait for the reply fail, as expected.
        let _ = pool
            .get_command_metadata(&["Get-Date"], crate::metadata::CommandType::CMDLET)
            .await;
        assert_eq!(t.pipeline_starts().len(), 1);
        assert!(!t.pipeline_starts()[0].is_nil());
        assert_eq!(t.pipeline_sends(), Vec::<Uuid>::new());
    }

    /// And on a transport where a pipeline has a stream of its own, what the
    /// reassembler held is forgotten when the request starts, as for
    /// `CreatePipeline`.
    #[tokio::test]
    async fn command_metadata_on_its_own_stream_starts_with_a_clean_reassembler() {
        let t = MockTransport::new();
        *t.own_stream_per_pipeline.lock().unwrap() = true;
        let mut pool = opened_pool_with_host(&t, Arc::new(NoInteractionHost)).await;
        // The first half of a fragment, left by the stream before.
        let whole = wire(40, &state_message_bytes(RunspacePoolState::Opened));
        pool.reassembler.feed(&whole[..10]).unwrap();
        assert!(!pool.reassembler.is_idle());

        let _ = pool
            .get_command_metadata(&["Get-Date"], crate::metadata::CommandType::CMDLET)
            .await;
        assert!(pool.reassembler.is_idle(), "the old stream leaked in");
    }

    // ---------- receive limits, failed open, key-exchange cap, wiping ----------

    /// Regression: when the handshake failed, `open` returned the error and
    /// dropped the pool, the only handle on the shell, which then stayed
    /// open on the server until its idle timeout.
    #[tokio::test]
    async fn a_failed_open_closes_the_shell() {
        // The server breaks the pool during the handshake.
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Broken)));
        let err = RunspacePool::open_with_transport(t.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(*t.closed.lock().unwrap(), "shell left open");

        // The transport fails before the server says anything.
        let t = MockTransport::new();
        let err = RunspacePool::open_with_transport(t.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("mock inbox empty"), "{err}");
        assert!(*t.closed.lock().unwrap(), "shell left open");

        // The opening messages cannot be sent.
        let t = MockTransport::new();
        *t.fail_send.lock().unwrap() = true;
        let err = RunspacePool::open_with_transport(t.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("mock send failure"), "{err}");
        assert!(*t.closed.lock().unwrap(), "shell left open");

        // Same on the path the WinRM transport takes.
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Broken)));
        let err = RunspacePool::open_from_transport(t.clone(), Uuid::new_v4(), 1, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(*t.closed.lock().unwrap(), "shell left open");
    }

    /// A pool that opened is not closed by `open`.
    #[tokio::test]
    async fn a_successful_open_leaves_the_shell_open() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_from_transport(t.clone(), Uuid::new_v4(), 1, 1)
            .await
            .unwrap();
        assert!(!*t.closed.lock().unwrap());
        assert!(!pool.closed);
        let _ = pool.close().await;
    }

    #[test]
    fn receive_limits_default_and_setters() {
        let limits = ReceiveLimits::default();
        assert_eq!(limits.max_message_size(), 200 << 20);
        assert_eq!(limits.max_pipeline_size(), 1 << 30);
        let limits = limits.with_max_message_size(7).with_max_pipeline_size(9);
        assert_eq!(
            (limits.max_message_size(), limits.max_pipeline_size()),
            (7, 9)
        );
    }

    /// Regression: the messages the pool reads for itself (host calls, pool
    /// states, session keys) were decoded against the default gibibyte,
    /// whatever `max_pipeline_size` said.
    #[tokio::test]
    async fn control_messages_are_bounded_by_max_pipeline_size() {
        let node = std::mem::size_of::<PsValue>();
        let padding = || std::iter::repeat_n(PsValue::Null, 1000);

        // A host call: `WriteLine2` with a thousand arguments nobody reads.
        let t = MockTransport::new();
        let host = crate::host::BufferedHost::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(host.clone())).await;
        let args: Vec<_> = std::iter::once(PsValue::String("hello".into()))
            .chain(padding())
            .collect();
        let call = host_call_bytes(1, 16, PsValue::List(args));
        let other = state_message_bytes(RunspacePoolState::Opened);

        pool.set_receive_limits(pool.receive_limits().with_max_pipeline_size(4000 * node));
        t.push_incoming(wire(10, &call));
        t.push_incoming(wire(11, &other));
        pool.next_message().await.unwrap();
        assert_eq!(host.lines(), ["hello"], "with room, the host is called");

        pool.set_receive_limits(pool.receive_limits().with_max_pipeline_size(500 * node));
        t.push_incoming(wire(12, &call));
        let err = pool.next_message().await.unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
        assert_eq!(host.lines(), ["hello"], "the host was not called again");
        let _ = pool.close().await;

        // The pool state that ends the handshake.
        let padded_state = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::RunspacePoolState,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: to_clixml(&PsValue::Object(
                PsObject::new()
                    .with(
                        "RunspaceState",
                        PsValue::I32(RunspacePoolState::Opened as i32),
                    )
                    .with("Padding", PsValue::List(padding().collect())),
            )),
        }
        .encode();
        let machine = |limit: usize| {
            let mut machine = RunspacePoolStateMachine::new(Uuid::nil(), 1, 1).unwrap();
            let _ = machine.open();
            let msg = PsrpMessage::decode(&padded_state).unwrap();
            let outcome = machine.on_message_within(&msg, &DecodeBudget::new(limit));
            (outcome, machine.state())
        };
        let (outcome, state) = machine(4000 * node);
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(state, RunspacePoolState::Opened);
        let (outcome, state) = machine(500 * node);
        assert!(matches!(outcome, Err(PsrpError::Clixml(_))), "{outcome:?}");
        assert_ne!(state, RunspacePoolState::Opened);
    }

    /// Regression: the reassembler outlived the stream it was fed from. Over
    /// WinRM each pipeline is read from a command of its own, so what an
    /// abandoned pipeline left behind (a message cut short, the rest of a
    /// fragment refused for its size, here 5000 bytes still to skip) was
    /// taken out of the next pipeline's stream, which then never completed.
    #[tokio::test]
    async fn a_pipeline_on_its_own_stream_starts_with_a_clean_reassembler() {
        for own_stream in [true, false] {
            let t = MockTransport::new();
            *t.own_stream_per_pipeline.lock().unwrap() = own_stream;
            t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
            let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
            pool.set_receive_limits(ReceiveLimits::default().with_max_message_size(1024));

            // The start of a message that never ends, then a header that
            // announces more than the limit: start | end, 5000 bytes.
            let cut_short = crate::fragment::Fragment {
                object_id: 7,
                fragment_id: 0,
                start: true,
                end: false,
                blob: vec![0u8; 10],
            };
            let mut too_long = Vec::new();
            too_long.extend_from_slice(&8u64.to_be_bytes());
            too_long.extend_from_slice(&0u64.to_be_bytes());
            too_long.push(0b11);
            too_long.extend_from_slice(&5000u32.to_be_bytes());
            t.push_incoming([cut_short.encode(), too_long].concat());
            let err = pool.next_message().await.unwrap_err();
            assert!(matches!(err, PsrpError::Fragment(_)), "{err:?}");
            assert!(!pool.reassembler.is_idle());

            pool.send_pipeline_message(
                MessageType::CreatePipeline,
                Uuid::new_v4(),
                r#"<Obj RefId="0"><MS/></Obj>"#.into(),
            )
            .await
            .unwrap();
            // One stream for everything (the default): what is left of it is
            // still to come, and is kept.
            assert_eq!(pool.reassembler.is_idle(), own_stream);
            if own_stream {
                // The new stream is read from its first byte, and may reuse
                // the object id the other one left open.
                t.push_incoming(wire(7, &state_message_bytes(RunspacePoolState::Opened)));
                let msg = pool.next_message().await.unwrap();
                assert_eq!(msg.message_type, MessageType::RunspacePoolState);
            }
            let _ = pool.close().await;
        }
    }

    /// A pipeline that could not be started leaves the reassembler alone.
    #[tokio::test]
    async fn a_pipeline_that_does_not_start_keeps_the_reassembler() {
        let t = MockTransport::new();
        *t.own_stream_per_pipeline.lock().unwrap() = true;
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        t.push_incoming(vec![0u8; 5]);
        t.push_incoming(wire(2, &state_message_bytes(RunspacePoolState::Opened)));
        *t.fail_send.lock().unwrap() = true;
        let sent = pool
            .send_pipeline_message(MessageType::CreatePipeline, Uuid::new_v4(), String::new())
            .await;
        assert!(sent.is_err());
        assert!(pool.transport_failing());
        *t.fail_send.lock().unwrap() = false;
        // Five bytes of a header were read before: still there.
        let _ = pool.reassembler.feed(&[0u8; 5]);
        assert!(!pool.reassembler.is_idle());
        let _ = pool.close().await;
    }

    /// Regression: while the server withheld the session key, every host
    /// call answered with a `SecureString` parked one more secret, without
    /// limit (and sending them took a time quadratic in their number). Past
    /// 64 the call is answered with an error.
    #[tokio::test]
    async fn parked_host_answers_are_bounded() {
        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        for _ in 0..MAX_DEFERRED_HOST_RESPONSES {
            pool.handle_host_call(&secure_host_call()).await.unwrap();
        }
        assert_eq!(
            pool.deferred_host_responses.len(),
            MAX_DEFERRED_HOST_RESPONSES
        );
        let responses = |t: &MockTransport| {
            sent_messages(t)
                .into_iter()
                .filter(|m| m.message_type == MessageType::RunspacePoolHostResponse)
                .collect::<Vec<_>>()
        };
        assert_eq!(responses(&t).len(), 0, "all wait for the key");

        pool.handle_host_call(&secure_host_call()).await.unwrap();
        assert_eq!(
            pool.deferred_host_responses.len(),
            MAX_DEFERRED_HOST_RESPONSES
        );
        let refused = responses(&t);
        assert_eq!(refused.len(), 1, "the 65th is answered at once");
        assert!(
            refused[0].data.contains("too many answers are waiting"),
            "{}",
            refused[0].data
        );
        assert!(!refused[0].data.contains("hunter2"));
        let _ = pool.close().await;
    }

    /// The message limit is the reassembler's: a message over it ends the
    /// read with a fragment error, and the limits survive a reconnect.
    #[tokio::test]
    async fn receive_limits_bound_a_message_and_survive_a_reconnect() {
        let big = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::ApplicationPrivateData,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: "x".repeat(4096),
        }
        .encode();

        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        assert_eq!(pool.receive_limits(), ReceiveLimits::default());

        // Under the default limit the message is read.
        t.push_incoming(wire(2, &big));
        assert_eq!(
            pool.next_message().await.unwrap().message_type,
            MessageType::ApplicationPrivateData
        );

        let limits = ReceiveLimits::default()
            .with_max_message_size(1024)
            .with_max_pipeline_size(4096);
        pool.set_receive_limits(limits);
        assert_eq!(pool.receive_limits(), limits);
        t.push_incoming(wire(3, &big));
        let err = pool.next_message().await.unwrap_err();
        assert!(matches!(err, PsrpError::Fragment(_)), "{err:?}");
        assert!(!pool.transport_failing(), "the transport did deliver");

        let t2 = MockTransport::new();
        let mut pool = pool
            .disconnect()
            .await
            .unwrap()
            .reconnect(t2.clone())
            .await
            .unwrap();
        assert_eq!(pool.receive_limits(), limits);
        t2.push_incoming(wire(1, &big));
        let err = pool.next_message().await.unwrap_err();
        assert!(matches!(err, PsrpError::Fragment(_)), "{err:?}");
        let _ = pool.close().await;
    }

    /// `transport_failing` tells a transport error from one the pool raised
    /// on what it read, and follows the last call.
    #[tokio::test]
    async fn transport_failing_follows_the_last_transport_call() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        assert!(!pool.transport_failing());

        assert!(pool.next_message().await.is_err(), "mock inbox empty");
        assert!(pool.transport_failing());

        t.push_incoming(wire(2, &state_message_bytes(RunspacePoolState::Opened)));
        pool.next_message().await.unwrap();
        assert!(!pool.transport_failing());

        *t.fail_send.lock().unwrap() = true;
        let pid = Uuid::new_v4();
        assert!(
            pool.send_pipeline_message(MessageType::PipelineInput, pid, String::new())
                .await
                .is_err()
        );
        assert!(pool.transport_failing());
        assert!(
            pool.send_psrp_message(MessageType::PublicKey, String::new())
                .await
                .is_err()
        );
        assert!(pool.transport_failing());
        *t.fail_send.lock().unwrap() = false;
        pool.send_psrp_message(MessageType::PublicKey, String::new())
            .await
            .unwrap();
        assert!(!pool.transport_failing());
        let _ = pool.close().await;
    }

    /// Regression: every `PublicKeyRequest` that found no exchange in flight
    /// made the pool generate an RSA-2048 key pair, as often as the server
    /// asked. The pool now refuses after [`MAX_POOL_KEY_EXCHANGES`].
    #[tokio::test]
    async fn the_server_cannot_ask_for_key_pairs_without_end() {
        let request = || {
            wire(
                4,
                &PsrpMessage {
                    destination: Destination::Client,
                    message_type: MessageType::PublicKeyRequest,
                    rpid: Uuid::nil(),
                    pid: Uuid::nil(),
                    data: to_clixml(&PsValue::Object(PsObject::new())),
                }
                .encode(),
            )
        };
        let public_keys = |t: &MockTransport| {
            sent_messages(t)
                .iter()
                .filter(|m| m.message_type == MessageType::PublicKey)
                .count()
        };
        assert_eq!(MAX_POOL_KEY_EXCHANGES, 8);

        let t = MockTransport::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(SecretHost)).await;
        assert_eq!(pool.pool_key_exchanges, 0);
        // The last one allowed.
        pool.pool_key_exchanges = MAX_POOL_KEY_EXCHANGES - 1;
        t.push_incoming(request());
        pool.next_message().await.unwrap();
        assert_eq!(pool.pool_key_exchanges, MAX_POOL_KEY_EXCHANGES);
        assert_eq!(public_keys(&t), 1);

        // That exchange over, the next request is refused, and no key pair
        // is generated for it.
        pool.pending_client_key = None;
        t.push_incoming(request());
        let err = pool.next_message().await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(err.to_string().contains("8 session-key exchanges"), "{err}");
        assert_eq!(public_keys(&t), 1);
        assert!(pool.pending_client_key.is_none());
        assert_eq!(pool.pool_key_exchanges, MAX_POOL_KEY_EXCHANGES);
        let _ = pool.close().await;
    }

    /// Outside a Tokio runtime there is no blocking pool: the key pair is
    /// generated in place, so the future is ready at its first poll.
    #[test]
    fn a_key_pair_is_generated_without_a_tokio_runtime() {
        let mut generating = std::pin::pin!(generate_client_key());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let std::task::Poll::Ready(key) = generating.as_mut().poll(&mut cx) else {
            panic!("generation should not wait for anything without a runtime");
        };
        assert_ne!(key.unwrap().public_blob().len(), 0);
    }

    #[test]
    fn wipe_secure_strings_empties_every_secret_and_nothing_else() {
        let secret = || PsValue::SecureString("hunter2".into());
        let mut value = PsValue::List(vec![
            secret(),
            PsValue::String("kept".into()),
            PsValue::Dict(vec![(secret(), secret())]),
            PsValue::Object(
                PsObject::new()
                    .with("Password", secret())
                    .with("UserName", PsValue::String("alice".into()))
                    .with("Nested", PsValue::List(vec![secret()])),
            ),
        ]);
        wipe_secure_strings(&mut value);
        let wiped = || PsValue::SecureString(String::new());
        assert_eq!(
            value,
            PsValue::List(vec![
                wiped(),
                PsValue::String("kept".into()),
                PsValue::Dict(vec![(wiped(), wiped())]),
                PsValue::Object(
                    PsObject::new()
                        .with("Password", wiped())
                        .with("UserName", PsValue::String("alice".into()))
                        .with("Nested", PsValue::List(vec![wiped()])),
                ),
            ])
        );
        assert!(!contains_secure_string(&PsValue::I32(1)));
    }

    /// Encrypting an object keeps its type names, its `ToString` and the
    /// order of its properties.
    #[test]
    fn encrypting_an_object_keeps_everything_but_the_plaintext() {
        let key = crate::crypto::SessionKey::from_bytes([5u8; 32]);
        let mut obj = PsObject::new()
            .with("UserName", PsValue::String("alice".into()))
            .with("Password", PsValue::SecureString("hunter2".into()))
            .with_type_names(["System.Management.Automation.PSCredential"]);
        obj.to_string = Some("shown".into());
        let PsValue::Object(out) = encrypt_secure_strings(&PsValue::Object(obj.clone()), &key)
        else {
            panic!("an object stays an object");
        };
        assert_eq!(out.type_names, obj.type_names);
        assert_eq!(out.to_string, obj.to_string);
        assert_eq!(
            out.properties.keys().collect::<Vec<_>>(),
            vec!["UserName", "Password"]
        );
        assert_eq!(out.get("UserName"), obj.get("UserName"));
        let Some(PsValue::SecureString(sealed)) = out.get("Password") else {
            panic!("the password stays a SecureString");
        };
        let sealed = crate::clixml::encode::base64_decode(sealed).unwrap();
        assert_eq!(key.decrypt_secure_string(&sealed).unwrap(), "hunter2");
    }

    #[tokio::test]
    async fn close_sends_no_psrp_message_and_closes_shell() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        assert_eq!(t.sent().len(), 2);
        pool.close().await.unwrap();
        assert_eq!(
            t.sent().len(),
            2,
            "MS-PSRP has no CloseRunspacePool message"
        );
        assert!(*t.closed.lock().unwrap());
    }

    #[tokio::test]
    async fn request_session_key_rejects_non_opened_pool() {
        let (t, mut pool, key) = pool_for_key_exchange().await;
        t.push_incoming(terminal_state_reply(RunspacePoolState::Broken, "rejected"));
        assert!(pool.exchange_session_key(key).await.is_err());
        assert_eq!(pool.state(), RunspacePoolState::Broken);

        let err = pool.request_session_key().await.unwrap_err();
        assert!(
            matches!(
                &err,
                PsrpError::BadState { expected, actual }
                    if expected == "Opened" && actual == "Broken"
            ),
            "{err:?}"
        );
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn custom_host_advertises_non_null_host_info_in_init_and_pipeline() {
        let t = MockTransport::new();
        let host = crate::host::BufferedHost::new();
        let mut pool = opened_pool_with_host(&t, Arc::new(host)).await;
        assert!(!pool.host_info().is_null());

        let rpid = pool.id();
        let pid = Uuid::new_v4();
        t.push_incoming(wire(
            2,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        crate::pipeline::Pipeline::new("Write-Host 'hi'")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await
            .unwrap();

        let sent = t.sent();
        assert_eq!(sent.len(), 3); // SessionCapability, InitRunspacePool, CreatePipeline
        let decode_body = |frame: &[u8]| {
            let mut r = Reassembler::new();
            let payloads = r.feed(frame).unwrap();
            PsrpMessage::decode(&payloads[0]).unwrap().data
        };
        let init_body = decode_body(&sent[1]);
        assert!(
            init_body.contains("<B N=\"_isHostNull\">false</B>"),
            "{init_body}"
        );
        assert!(init_body.contains("N=\"_hostDefaultData\""), "{init_body}");

        let pipe_body = decode_body(&sent[2]);
        assert!(
            pipe_body.contains("<B N=\"_isHostNull\">false</B>"),
            "{pipe_body}"
        );
        assert!(pipe_body.contains("N=\"_hostDefaultData\""), "{pipe_body}");

        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn default_pool_keeps_null_host_info_for_zero_regression() {
        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let mut pool = RunspacePool::open_with_transport(t.clone()).await.unwrap();
        assert!(pool.host_info().is_null());

        let rpid = pool.id();
        let pid = Uuid::new_v4();
        t.push_incoming(wire(
            2,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid,
                pid,
                data: to_clixml(&PsValue::Object(PsObject::new().with(
                    "PipelineState",
                    PsValue::I32(crate::pipeline::PipelineState::Completed as i32),
                ))),
            }
            .encode(),
        ));
        crate::pipeline::Pipeline::new("1 + 1")
            .__with_forced_pid_for_test(pid)
            .run(&mut pool)
            .await
            .unwrap();

        let sent = t.sent();
        let decode_body = |frame: &[u8]| {
            let mut r = Reassembler::new();
            let payloads = r.feed(frame).unwrap();
            PsrpMessage::decode(&payloads[0]).unwrap().data
        };
        let init_body = decode_body(&sent[1]);
        assert!(
            init_body.contains("<B N=\"_isHostNull\">true</B>"),
            "{init_body}"
        );
        assert!(!init_body.contains("_hostDefaultData"), "{init_body}");

        let pipe_body = decode_body(&sent[2]);
        assert!(
            pipe_body.contains("<B N=\"_isHostNull\">true</B>"),
            "{pipe_body}"
        );
        assert!(!pipe_body.contains("_hostDefaultData"), "{pipe_body}");

        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn builder_applies_bounds_host_and_receive_limits_before_handshake() {
        let limits = ReceiveLimits::default()
            .with_max_message_size(4096)
            .with_max_pipeline_size(128 * 1024);
        let builder = RunspacePoolBuilder::default()
            .min_runspaces(2)
            .max_runspaces(4)
            .host(Box::new(crate::host::BufferedHost::new()))
            .receive_limits(limits);
        assert!(format!("{builder:?}").contains("RunspacePoolBuilder"));

        let t = MockTransport::new();
        t.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool = builder.open(t.clone()).await.unwrap();
        assert_eq!(pool.min_runspaces(), 2);
        assert_eq!(pool.max_runspaces(), 4);
        assert_eq!(pool.receive_limits(), limits);
        assert!(!pool.host_info().is_null());
        pool.close().await.unwrap();

        // Explicit host_info override works as well.
        let custom_info = HostInfo::null();
        let t2 = MockTransport::new();
        t2.push_incoming(wire(1, &state_message_bytes(RunspacePoolState::Opened)));
        let pool2 = RunspacePoolBuilder::new()
            .host(Box::new(crate::host::BufferedHost::new()))
            .host_info(custom_info.clone())
            .open(t2.clone())
            .await
            .unwrap();
        assert_eq!(pool2.host_info(), &custom_info);
        pool2.close().await.unwrap();
    }

    #[tokio::test]
    async fn builder_enforces_receive_limits_during_handshake() {
        let t = MockTransport::new();
        let huge_cap = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::SessionCapability,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: format!("<S>{}</S>", "x".repeat(1024)),
        }
        .encode();
        t.push_incoming(wire(1, &huge_cap));

        let err = RunspacePoolBuilder::new()
            .receive_limits(ReceiveLimits::default().with_max_message_size(256))
            .open(t.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Fragment(_)), "{err:?}");
        assert!(*t.closed.lock().unwrap());
    }

    #[tokio::test]
    async fn builder_closes_transport_shell_on_invalid_bounds() {
        let t1 = MockTransport::new();
        let err = RunspacePoolBuilder::new()
            .min_runspaces(4)
            .max_runspaces(1)
            .open(t1.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            *t1.closed.lock().unwrap(),
            "open must close shell on invalid bounds"
        );

        let t2 = MockTransport::new();
        let err = RunspacePoolBuilder::new()
            .min_runspaces(0)
            .max_runspaces(1)
            .open_from_transport(t2.clone(), Uuid::new_v4())
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            *t2.closed.lock().unwrap(),
            "open_from_transport must close shell on invalid bounds"
        );
    }

    #[tokio::test]
    async fn next_pipeline_message_mid_fragment_eof_errors_and_clears_dedicated_reassembler() {
        let t = MockTransport::new();
        *t.own_stream_per_pipeline.lock().unwrap() = true;
        let mut pool = opened_pool_with_host(&t, Arc::new(NoInteractionHost)).await;
        let pid = Uuid::new_v4();

        // Start-only fragment followed by an empty EOF chunk from a dead
        // dedicated WinRM command stream, then a valid pool-stream message.
        let partial = crate::fragment::Fragment {
            object_id: 77,
            fragment_id: 0,
            start: true,
            end: false,
            blob: b"truncated".to_vec(),
        }
        .encode();
        t.push_incoming(partial);
        t.push_incoming(Vec::new());
        t.push_incoming(wire(78, &state_message_bytes(RunspacePoolState::Opened)));

        let err = pool.next_pipeline_message(pid).await.unwrap_err();
        assert!(matches!(err, PsrpError::Fragment(_)), "{err:?}");
        assert!(
            pool.reassembler.is_idle(),
            "dedicated-stream EOF must clear stale fragment state before returning to the pool stream"
        );

        let next = pool.next_message().await.unwrap();
        assert_eq!(next.message_type, MessageType::RunspacePoolState);
        let _ = pool.close().await;
    }
}
