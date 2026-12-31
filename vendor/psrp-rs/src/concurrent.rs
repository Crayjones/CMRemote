//! Concurrent multi-pipeline execution on a single [`RunspacePool`].
//!
//! Unlike [`SharedRunspacePool`](crate::SharedRunspacePool) (which serialises
//! access behind a mutex so only one pipeline runs at a time),
//! [`ConcurrentRunspacePool`] runs a dedicated driver loop that owns the
//! underlying [`RunspacePool`] and multiplexes up to `max_runspaces`
//! concurrent pipelines over the same session:
//!
//! * **OutOfProc / SSH (`ssh` feature)** — multiple `<Command PSGuid='…'/>`
//!   pipelines stay open simultaneously over the single SSH channel while the
//!   strict stop-and-wait `*Ack` framing is preserved on writes and incoming
//!   messages are demultiplexed by `msg.pid`.
//! * **WinRM** — each pipeline gets its own WS-Man `CommandId`, independent
//!   `Receive` long-poll stream, independent `Reassembler`, and independent
//!   cancellation signal, all polled concurrently alongside the pool's shell
//!   stream. Each concurrent WinRM pipeline keeps one HTTP long-poll `Receive`
//!   open (plus one for the pool shell = `N + 1` concurrent requests against
//!   `winrm-rs`'s 32-connection-per-host default); keep `max_runspaces <= 16`
//!   per WinRM host unless you raise the HTTP pool limit.
//!
//! # Choosing between [`ConcurrentRunspacePool::new`] and [`ConcurrentRunspacePool::scope`]
//!
//! * [`ConcurrentRunspacePool::new`] spawns the driver on the current Tokio
//!   runtime and requires `T: PsrpTransport + 'static` (`SshPsrpTransport`,
//!   `WinrmPsrpTransport<'static>`, mock transports). Handles are `Clone +
//!   Send + Sync + 'static` and can be moved into `tokio::spawn`.
//! * [`ConcurrentRunspacePool::scope`] drives the pool concurrently on the
//!   caller's task with **no `'static` requirement**, so a stack-local
//!   [`WinrmClient`](crate::WinrmClient) (`WinrmPsrpTransport<'c>`) can run
//!   concurrent pipelines via `tokio::join!` / `tokio::try_join!` and closes
//!   the shell cleanly when the scope returns.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll as TaskPoll;

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::clixml::decode::DecodeBudget;
use crate::clixml::{PsObject, PsValue, to_clixml};
use crate::error::{PsrpError, Result};
use crate::fragment::Reassembler;
use crate::host::{HostInfo, dispatch_host_call};
use crate::message::{Destination, MessageType, PsrpMessage};
use crate::metadata::{CommandMetadata, CommandType, build_get_command_metadata_body};
use crate::pipeline::{
    Pipeline, PipelineEvent, PipelineEventState, PipelineResult, PipelineState, completed_output,
    decode_pipeline_message, extract_pipeline_state, file_event,
};
use crate::runspace::pool::wipe_secure_strings;
use crate::runspace::{ReceiveLimits, RunspacePool, RunspacePoolState};
use crate::transport::{PsrpTransport, RecvChunk};

/// Capacity of the client -> driver command channel.
const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// Capacity of each pipeline's driver -> handle delivery channel.
const PIPELINE_CHANNEL_CAPACITY: usize = 64;

/// Maximum number of `PsHost` callbacks executing concurrently inside the driver.
const MAX_CONCURRENT_HOST_CALLS: usize = 64;

/// Shared immutable metadata and fatal-error latch for a [`ConcurrentRunspacePool`].
struct PoolMeta {
    rpid: Uuid,
    min_runspaces: i32,
    max_runspaces: i32,
    host_info: HostInfo,
    limits: ReceiveLimits,
    slots: Arc<Semaphore>,
    fatal_error: Mutex<Option<String>>,
    closed: AtomicBool,
}

impl PoolMeta {
    fn set_fatal(&self, reason: String) {
        let mut guard = self
            .fatal_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(reason);
        }
        self.slots.close();
    }

    fn fatal_error(&self) -> Option<String> {
        self.fatal_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn fatal_error_or_closed(&self) -> PsrpError {
        if let Some(reason) = self.fatal_error() {
            PsrpError::protocol(reason)
        } else if self.closed.load(Ordering::SeqCst) {
            PsrpError::protocol("runspace pool is closed")
        } else {
            PsrpError::protocol("runspace pool driver stopped unexpectedly")
        }
    }
}

/// Owns the spawned driver task handle (if any) so dropping the last pool or
/// pipeline handle aborts an unclosed background driver cleanly.
struct DriverLifecycle {
    join_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    closed: AtomicBool,
}

impl DriverLifecycle {
    fn new(join_handle: Option<tokio::task::JoinHandle<()>>) -> Self {
        Self {
            join_handle: Mutex::new(join_handle),
            closed: AtomicBool::new(false),
        }
    }

    fn take_join_handle(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.join_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl Drop for DriverLifecycle {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::SeqCst)
            && let Some(jh) = self.take_join_handle()
        {
            jh.abort();
            tracing::warn!(
                "ConcurrentRunspacePool dropped without close() — background driver aborted \
                 and server-side shell may leak"
            );
        }
    }
}

/// Message delivered from the background driver to a [`ConcurrentPipelineHandle`].
enum PipelineDelivery {
    Message {
        msg: PsrpMessage,
        charged_bytes: usize,
    },
    Stopped,
    Error(PsrpError),
}

impl PipelineDelivery {
    fn charged_bytes(&self) -> usize {
        match self {
            Self::Message { charged_bytes, .. } => *charged_bytes,
            Self::Stopped | Self::Error(_) => 0,
        }
    }
}

/// Request sent by pool/pipeline handles to the background driver task.
enum DriverCommand {
    StartPipeline {
        pid: Uuid,
        message_type: MessageType,
        body: String,
        permit: OwnedSemaphorePermit,
        reply_tx: oneshot::Sender<Result<PipelineRegistration>>,
    },
    SendPipelineMessage {
        pid: Uuid,
        message_type: MessageType,
        body: String,
        reply_tx: oneshot::Sender<Result<()>>,
    },
    StopPipeline {
        pid: Uuid,
        reply_tx: oneshot::Sender<Result<()>>,
    },
    RequestSessionKey {
        reply_tx: oneshot::Sender<Result<()>>,
    },
    EncryptSecureString {
        plaintext: Zeroizing<String>,
        reply_tx: oneshot::Sender<Result<String>>,
    },
    DecryptSecureString {
        base64_body: String,
        reply_tx: oneshot::Sender<Result<String>>,
    },
    Close {
        force: bool,
        reply_tx: oneshot::Sender<Result<()>>,
    },
}

/// Registration returned by the driver when a pipeline starts.
struct PipelineRegistration {
    rx: mpsc::Receiver<PipelineDelivery>,
    has_overflow: Arc<AtomicBool>,
    queued_wire_bytes: Arc<AtomicUsize>,
}

/// Clone-able handle to a [`RunspacePool`] supporting up to `max_runspaces`
/// concurrent pipelines on one session.
///
/// Handles carry no transport type parameter or lifetime, so WinRM and SSH
/// concurrent pools share the exact same handle type.
pub struct ConcurrentRunspacePool {
    cmd_tx: mpsc::Sender<DriverCommand>,
    abandon_tx: mpsc::UnboundedSender<(Uuid, bool)>,
    drain_notify: Arc<Notify>,
    meta: Arc<PoolMeta>,
    lifecycle: Arc<DriverLifecycle>,
}

impl Clone for ConcurrentRunspacePool {
    fn clone(&self) -> Self {
        Self {
            cmd_tx: self.cmd_tx.clone(),
            abandon_tx: self.abandon_tx.clone(),
            drain_notify: Arc::clone(&self.drain_notify),
            meta: Arc::clone(&self.meta),
            lifecycle: Arc::clone(&self.lifecycle),
        }
    }
}

impl std::fmt::Debug for ConcurrentRunspacePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConcurrentRunspacePool")
            .field("rpid", &self.meta.rpid)
            .field("min_runspaces", &self.meta.min_runspaces)
            .field("max_runspaces", &self.meta.max_runspaces)
            .field("active_pipelines", &self.active_pipelines())
            .field("closed", &self.meta.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl ConcurrentRunspacePool {
    /// Wrap an already-opened [`RunspacePool`] in a background-driven
    /// concurrent pool spawned on the current Tokio runtime.
    ///
    /// Works with any `'static` transport (`SshPsrpTransport`,
    /// `WinrmPsrpTransport<'static>`, mock transports). For a stack-local
    /// `WinrmClient` (`WinrmPsrpTransport<'c>`), use [`Self::scope`].
    pub fn new<T: PsrpTransport + 'static>(pool: RunspacePool<T>) -> Result<Self> {
        pool.ensure_state(RunspacePoolState::Opened)?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            PsrpError::protocol(
                "ConcurrentRunspacePool::new requires an active Tokio runtime \
                 (use ConcurrentRunspacePool::scope or call inside a Tokio runtime)",
            )
        })?;
        let (handle, driver) = Self::build_parts(pool);
        let jh = runtime.spawn(driver.run());
        *handle
            .lifecycle
            .join_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(jh);
        Ok(handle)
    }

    /// Drive an already-opened [`RunspacePool`] concurrently for the duration
    /// of `f`, without requiring `T: 'static`.
    ///
    /// This lets a stack-local [`WinrmClient`](crate::WinrmClient)
    /// (`WinrmPsrpTransport<'c>`) run up to `max_runspaces` pipelines
    /// concurrently via `tokio::join!` / `tokio::try_join!`. If `f` does not
    /// explicitly call [`Self::close`], the pool and server-side shell are
    /// closed automatically before `scope` returns (any error from that
    /// best-effort auto-close is logged at `debug` level; call
    /// `pool.close().await?` explicitly inside `f` to observe close errors).
    pub async fn scope<T, F, Fut, R>(pool: RunspacePool<T>, f: F) -> Result<R>
    where
        T: PsrpTransport,
        F: FnOnce(Self) -> Fut,
        Fut: Future<Output = R>,
    {
        pool.ensure_state(RunspacePoolState::Opened)?;
        let (handle, driver) = Self::build_parts(pool);
        let scope_cmd_tx = handle.cmd_tx.clone();
        let lifecycle = Arc::clone(&handle.lifecycle);

        let mut driver_fut = Box::pin(driver.run());
        let user_fut = f(handle);
        tokio::pin!(user_fut);

        let mut driver_done = false;
        let result = tokio::select! {
            res = &mut user_fut => res,
            () = &mut driver_fut => {
                driver_done = true;
                user_fut.await
            }
        };

        if !driver_done {
            if lifecycle.closed.load(Ordering::SeqCst) {
                driver_fut.await;
            } else {
                let (reply_tx, reply_rx) = oneshot::channel();
                let send_and_wait = async {
                    let _ = scope_cmd_tx
                        .send(DriverCommand::Close {
                            force: true,
                            reply_tx,
                        })
                        .await;
                    drop(scope_cmd_tx);
                    reply_rx.await
                };
                let ((), close_res) = tokio::join!(driver_fut, send_and_wait);
                lifecycle.closed.store(true, Ordering::SeqCst);
                if let Ok(Err(e)) = close_res {
                    tracing::debug!("ConcurrentRunspacePool::scope close error: {e}");
                }
            }
        }
        Ok(result)
    }

    fn build_parts<T: PsrpTransport>(mut pool: RunspacePool<T>) -> (Self, PoolDriver<T>) {
        pool.enable_concurrent_mode();
        let max_permits = usize::try_from(pool.max_runspaces()).unwrap_or(1).max(1);
        let slots = Arc::new(Semaphore::new(max_permits));
        let meta = Arc::new(PoolMeta {
            rpid: pool.id(),
            min_runspaces: pool.min_runspaces(),
            max_runspaces: pool.max_runspaces(),
            host_info: pool.host_info().clone(),
            limits: pool.receive_limits(),
            slots,
            fatal_error: Mutex::new(None),
            closed: AtomicBool::new(false),
        });
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (abandon_tx, abandon_rx) = mpsc::unbounded_channel();
        let drain_notify = Arc::new(Notify::new());
        let lifecycle = Arc::new(DriverLifecycle::new(None));

        let handle = Self {
            cmd_tx,
            abandon_tx,
            drain_notify: Arc::clone(&drain_notify),
            meta: Arc::clone(&meta),
            lifecycle: Arc::clone(&lifecycle),
        };
        let driver = PoolDriver::new(pool, cmd_rx, abandon_rx, drain_notify, meta, lifecycle);
        (handle, driver)
    }

    /// Runspace pool UUID.
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.meta.rpid
    }

    /// Configured minimum runspaces.
    #[must_use]
    pub fn min_runspaces(&self) -> i32 {
        self.meta.min_runspaces
    }

    /// Configured maximum runspaces (concurrency limit).
    #[must_use]
    pub fn max_runspaces(&self) -> i32 {
        self.meta.max_runspaces
    }

    /// Host capabilities advertised by this pool.
    #[must_use]
    pub fn host_info(&self) -> &HostInfo {
        &self.meta.host_info
    }

    /// Receive limits enforced on the pool and its pipelines.
    #[must_use]
    pub fn receive_limits(&self) -> ReceiveLimits {
        self.meta.limits
    }

    /// Number of pipeline slots currently held (out of `max_runspaces`).
    #[must_use]
    pub fn active_pipelines(&self) -> usize {
        let max_permits = usize::try_from(self.meta.max_runspaces).unwrap_or(1).max(1);
        max_permits.saturating_sub(self.meta.slots.available_permits())
    }

    /// Start a [`Pipeline`] on a free runspace, waiting if all `max_runspaces`
    /// slots are currently busy.
    ///
    /// Returns an owned [`ConcurrentPipelineHandle`] that streams input/events
    /// independently of other concurrent pipelines on this pool.
    pub async fn start_pipeline(&self, pipeline: Pipeline) -> Result<ConcurrentPipelineHandle> {
        self.start_pipeline_inner(pipeline, None).await
    }

    /// Like [`Self::start_pipeline`], cancelling the wait if `cancel` fires
    /// while waiting for a free runspace slot.
    pub async fn start_pipeline_with_cancel(
        &self,
        pipeline: Pipeline,
        cancel: &CancellationToken,
    ) -> Result<ConcurrentPipelineHandle> {
        self.start_pipeline_inner(pipeline, Some(cancel)).await
    }

    async fn start_pipeline_inner(
        &self,
        pipeline: Pipeline,
        cancel: Option<&CancellationToken>,
    ) -> Result<ConcurrentPipelineHandle> {
        let (pid, body, no_input) = pipeline.prepare_start(&self.meta.host_info)?;
        self.start_raw_pipeline(pid, MessageType::CreatePipeline, body, no_input, cancel)
            .await
    }

    async fn start_raw_pipeline(
        &self,
        pid: Uuid,
        message_type: MessageType,
        body: String,
        input_closed: bool,
        cancel: Option<&CancellationToken>,
    ) -> Result<ConcurrentPipelineHandle> {
        if let Some(reason) = self.meta.fatal_error() {
            return Err(PsrpError::protocol(reason));
        }
        if self.meta.closed.load(Ordering::SeqCst) {
            return Err(PsrpError::protocol("runspace pool is closed"));
        }

        let permit = match cancel {
            Some(token) => {
                if token.is_cancelled() {
                    return Err(PsrpError::Cancelled);
                }
                tokio::select! {
                    biased;
                    () = token.cancelled() => return Err(PsrpError::Cancelled),
                    acquired = Arc::clone(&self.meta.slots).acquire_owned() => {
                        acquired.map_err(|_| self.meta.fatal_error_or_closed())?
                    }
                }
            }
            None => Arc::clone(&self.meta.slots)
                .acquire_owned()
                .await
                .map_err(|_| self.meta.fatal_error_or_closed())?,
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::StartPipeline {
                pid,
                message_type,
                body,
                permit,
                reply_tx,
            })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;

        let registration = reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())??;

        Ok(ConcurrentPipelineHandle {
            pid,
            rpid: self.meta.rpid,
            input_closed,
            rx: registration.rx,
            has_overflow: registration.has_overflow,
            queued_wire_bytes: registration.queued_wire_bytes,
            cmd_tx: self.cmd_tx.clone(),
            abandon_tx: self.abandon_tx.clone(),
            drain_notify: Arc::clone(&self.drain_notify),
            meta: Arc::clone(&self.meta),
            _lifecycle: Arc::clone(&self.lifecycle),
            events: PipelineEventState::new(DecodeBudget::new(
                self.meta.limits.max_pipeline_size(),
            )),
        })
    }

    /// Run a PowerShell script and collect its `Output` stream.
    pub async fn run_script(&self, script: &str) -> Result<Vec<PsValue>> {
        let result = self.run_pipeline(Pipeline::new(script)).await?;
        completed_output(result)
    }

    /// Run a PowerShell script with a cancellation token.
    pub async fn run_script_with_cancel(
        &self,
        script: &str,
        cancel: CancellationToken,
    ) -> Result<Vec<PsValue>> {
        let result = self
            .run_pipeline_with_cancel(Pipeline::new(script), cancel)
            .await?;
        completed_output(result)
    }

    /// Run a pre-built [`Pipeline`] and collect all 7 streams into a
    /// [`PipelineResult`].
    pub async fn run_pipeline(&self, pipeline: Pipeline) -> Result<PipelineResult> {
        let handle = self.start_pipeline(pipeline).await?;
        handle.collect().await
    }

    /// Run a pre-built [`Pipeline`] with cancellation support and collect all
    /// 7 streams into a [`PipelineResult`].
    pub async fn run_pipeline_with_cancel(
        &self,
        pipeline: Pipeline,
        cancel: CancellationToken,
    ) -> Result<PipelineResult> {
        let handle = self.start_pipeline_with_cancel(pipeline, &cancel).await?;
        handle.collect_with_cancel(cancel).await
    }

    /// Request a session key for `SecureString` transport. Concurrent callers
    /// coalesce onto a single RSA key exchange.
    pub async fn request_session_key(&self) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::RequestSessionKey { reply_tx })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;
        reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?
    }

    /// Encrypt a plaintext `SecureString` value using the pool's negotiated
    /// session key, returning base64 ciphertext suitable for a CLIXML `<SS>`
    /// element. Call [`Self::request_session_key`] first.
    pub async fn encrypt_secure_string(&self, plaintext: &str) -> Result<String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::EncryptSecureString {
                plaintext: Zeroizing::new(plaintext.to_owned()),
                reply_tx,
            })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;
        reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?
    }

    /// Decrypt a base64-encoded `<SS>` element body using the pool's
    /// negotiated session key.
    pub async fn decrypt_secure_string(&self, base64_body: &str) -> Result<String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::DecryptSecureString {
                base64_body: base64_body.to_owned(),
                reply_tx,
            })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;
        reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?
    }

    /// Query command metadata (`GetCommandMetadata`) as a concurrent pipeline
    /// on this pool.
    pub async fn get_command_metadata(
        &self,
        patterns: &[&str],
        command_type: CommandType,
    ) -> Result<Vec<CommandMetadata>> {
        let body = build_get_command_metadata_body(patterns, command_type);
        let mut handle = self
            .start_raw_pipeline(
                Uuid::new_v4(),
                MessageType::GetCommandMetadata,
                body,
                true,
                None,
            )
            .await?;
        let mut out = Vec::new();
        while let Some(event) = handle.next_event().await? {
            match event {
                PipelineEvent::Output(v) => {
                    if let Some(meta) = CommandMetadata::from_ps_object(&v) {
                        out.push(meta);
                    }
                }
                PipelineEvent::State(PipelineState::Disconnected) => {
                    return Err(PsrpError::BadState {
                        expected: format!("{:?}", PipelineState::Completed),
                        actual: format!("{:?}", PipelineState::Disconnected),
                    });
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Cleanly close the pool and tear down the server-side shell.
    ///
    /// Fails with [`PsrpError::Protocol`] (without killing running work) if
    /// any pipelines are still active on the pool; finish or cancel them
    /// first, or call [`Self::force_close`].
    pub async fn close(self) -> Result<()> {
        self.close_inner(false).await
    }

    /// Close the pool immediately, stopping and abandoning any pipelines still
    /// in flight before tearing down the transport shell.
    pub async fn force_close(self) -> Result<()> {
        self.close_inner(true).await
    }

    async fn close_inner(self, force: bool) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(DriverCommand::Close { force, reply_tx })
            .await
            .is_err()
        {
            if self.meta.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            return Err(self.meta.fatal_error_or_closed());
        }
        let outcome = match reply_rx.await {
            Ok(res) => res,
            Err(_) => {
                if self.meta.closed.load(Ordering::SeqCst) {
                    return Ok(());
                }
                return Err(self.meta.fatal_error_or_closed());
            }
        };
        // Only mark closed and join the driver if the close was actually accepted
        // (non-force close with active pipelines leaves the driver running).
        if self.meta.closed.load(Ordering::SeqCst) {
            self.lifecycle.closed.store(true, Ordering::SeqCst);
            if let Some(jh) = self.lifecycle.take_join_handle() {
                let _ = jh.await;
            }
        }
        outcome
    }
}

/// Owned handle to a pipeline running on a [`ConcurrentRunspacePool`].
///
/// Mirrors [`PipelineHandle`](crate::PipelineHandle) while allowing multiple
/// pipelines to execute, stream events, write input, and cancel concurrently.
/// Dropping the handle before it reaches a terminal state automatically
/// signals the driver to stop and abandon the remote command and release its
/// runspace slot.
pub struct ConcurrentPipelineHandle {
    pid: Uuid,
    rpid: Uuid,
    input_closed: bool,
    rx: mpsc::Receiver<PipelineDelivery>,
    has_overflow: Arc<AtomicBool>,
    queued_wire_bytes: Arc<AtomicUsize>,
    cmd_tx: mpsc::Sender<DriverCommand>,
    abandon_tx: mpsc::UnboundedSender<(Uuid, bool)>,
    drain_notify: Arc<Notify>,
    meta: Arc<PoolMeta>,
    _lifecycle: Arc<DriverLifecycle>,
    events: PipelineEventState,
}

impl std::fmt::Debug for ConcurrentPipelineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConcurrentPipelineHandle")
            .field("pid", &self.pid)
            .field("rpid", &self.rpid)
            .field("input_closed", &self.input_closed)
            .field("state", &self.events.state)
            .field("finished", &self.events.finished)
            .finish()
    }
}

impl Drop for ConcurrentPipelineHandle {
    fn drop(&mut self) {
        if !self.events.finished {
            let _ = self
                .abandon_tx
                .send((self.pid, self.events.cancel_signalled));
        }
    }
}

impl ConcurrentPipelineHandle {
    /// Pipeline UUID.
    #[must_use]
    pub fn pid(&self) -> Uuid {
        self.pid
    }

    /// Send one input object to the pipeline.
    ///
    /// Errors if the pipeline was configured with `no_input = true` (the
    /// default) — use [`Pipeline::with_input`] (`true`) before starting.
    pub async fn write_input(&mut self, value: PsValue) -> Result<()> {
        if self.input_closed {
            return Err(PsrpError::protocol(
                "pipeline was created with NoInput=true; cannot stream input",
            ));
        }
        let body = to_clixml(&value);
        self.send_pipeline_msg(MessageType::PipelineInput, body)
            .await
    }

    /// Close the input stream with an `EndOfPipelineInput` message.
    pub async fn end_input(&mut self) -> Result<()> {
        if self.input_closed {
            return Ok(());
        }
        self.input_closed = true;
        self.send_pipeline_msg(MessageType::EndOfPipelineInput, String::new())
            .await
    }

    /// Ask the server to stop this pipeline without affecting sibling
    /// pipelines on the same pool.
    pub async fn stop(&mut self) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::StopPipeline {
                pid: self.pid,
                reply_tx,
            })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;
        reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?
    }

    /// Receive the next [`PipelineEvent`] from this pipeline in real time.
    ///
    /// Returns `Ok(None)` once the pipeline has reached a terminal state.
    pub async fn next_event(&mut self) -> Result<Option<PipelineEvent>> {
        self.next_event_inner(None).await
    }

    /// Like [`Self::next_event`], with cooperative cancellation scoped to
    /// this pipeline only (sibling pipelines keep running undisturbed).
    pub async fn next_event_with_cancel(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<PipelineEvent>> {
        self.next_event_inner(Some(cancel)).await
    }

    /// Drain every remaining event into a [`PipelineResult`].
    pub async fn collect(mut self) -> Result<PipelineResult> {
        self.end_input().await?;
        self.drain_to_result(CancellationToken::new()).await
    }

    /// Drain every remaining event with cancellation support.
    pub async fn collect_with_cancel(
        mut self,
        cancel: CancellationToken,
    ) -> Result<PipelineResult> {
        self.end_input().await?;
        self.drain_to_result(cancel).await
    }

    async fn send_pipeline_msg(&self, message_type: MessageType, body: String) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCommand::SendPipelineMessage {
                pid: self.pid,
                message_type,
                body,
                reply_tx,
            })
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?;
        reply_rx
            .await
            .map_err(|_| self.meta.fatal_error_or_closed())?
    }

    async fn recv_delivery(&mut self) -> Option<PipelineDelivery> {
        let item = self.rx.recv().await;
        if let Some(ref delivery) = item {
            let cost = delivery.charged_bytes();
            if cost > 0 {
                let _ =
                    self.queued_wire_bytes
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                            Some(cur.saturating_sub(cost))
                        });
            }
        }
        if self.has_overflow.load(Ordering::SeqCst) {
            self.drain_notify.notify_one();
        }
        item
    }

    async fn next_event_inner(
        &mut self,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<PipelineEvent>> {
        if self.events.finished {
            return Ok(None);
        }

        loop {
            if !self.events.cancel_signalled && cancel.is_some_and(CancellationToken::is_cancelled)
            {
                if let Err(e) = self.stop().await {
                    let _ = self.abandon_tx.send((self.pid, false));
                    self.events.finished = true;
                    return Err(e);
                }
                self.events.mark_cancel_signalled();
            }

            if let Some(event) = self.events.pop_pending() {
                return Ok(Some(event));
            }

            let delivery = match cancel {
                Some(token) if !self.events.cancel_signalled => {
                    tokio::select! {
                        biased;
                        () = token.cancelled() => {
                            if let Err(e) = self.stop().await {
                                let _ = self.abandon_tx.send((self.pid, false));
                                self.events.finished = true;
                                return Err(e);
                            }
                            self.events.mark_cancel_signalled();
                            continue;
                        }
                        item = self.recv_delivery() => item,
                    }
                }
                _ => self.recv_delivery().await,
            };

            let msg = match delivery {
                Some(PipelineDelivery::Message { msg, .. }) => msg,
                Some(PipelineDelivery::Stopped) => {
                    self.events.finished = true;
                    if self.events.cancel_signalled {
                        return Err(PsrpError::Cancelled);
                    }
                    return Err(PsrpError::Stopped);
                }
                Some(PipelineDelivery::Error(e)) => {
                    self.events.finished = true;
                    return Err(e);
                }
                None => {
                    self.events.finished = true;
                    if self.events.cancel_signalled && self.meta.fatal_error().is_none() {
                        return Err(PsrpError::Cancelled);
                    }
                    return Err(self.meta.fatal_error_or_closed());
                }
            };

            let decoded = match decode_pipeline_message(
                &msg,
                &mut self.events.budget,
                self.events.cancel_signalled,
            ) {
                Ok(decoded) => decoded,
                Err(e) => {
                    let _ = self
                        .abandon_tx
                        .send((self.pid, self.events.cancel_signalled));
                    self.events.finished = true;
                    return Err(e);
                }
            };

            if let Some(event) = self.events.apply_decoded(decoded, &msg.data)? {
                return Ok(Some(event));
            }
        }
    }

    async fn drain_to_result(mut self, cancel: CancellationToken) -> Result<PipelineResult> {
        let mut result = self.events.initial_result();
        while let Some(event) = self.next_event_with_cancel(&cancel).await? {
            file_event(event, &mut result);
        }
        Ok(result)
    }
}

// ============================================================================
// Background Driver
// ============================================================================

struct ActivePipeline {
    tx: mpsc::Sender<PipelineDelivery>,
    overflow: VecDeque<PipelineDelivery>,
    has_overflow: Arc<AtomicBool>,
    queued_wire_bytes: Arc<AtomicUsize>,
    reassembler: Option<Reassembler>,
    /// Held for the lifetime of the server-side pipeline (and shared with
    /// `DrainingOverflow` / `draining_permits` if either remains active) so
    /// the semaphore slot is freed only once both remote teardown and local
    /// overflow draining have completed.
    permit: Arc<OwnedSemaphorePermit>,
}

/// Tail buffer of an already-finished pipeline whose server command has closed,
/// retaining its semaphore permit until the caller drains or drops the handle
/// so pool-wide draining memory remains bounded by `max_runspaces`.
struct DrainingOverflow {
    tx: mpsc::Sender<PipelineDelivery>,
    overflow: VecDeque<PipelineDelivery>,
    has_overflow: Arc<AtomicBool>,
    _permit: Arc<OwnedSemaphorePermit>,
}

struct CompletedHostCall {
    response_type: MessageType,
    pid: Uuid,
    ci: i64,
    mi_raw: i64,
    mp_bytes: usize,
    result: Result<Option<PsValue>>,
}

type HostCallFuture = Pin<Box<dyn Future<Output = CompletedHostCall> + Send>>;

struct PoolDriver<T: PsrpTransport> {
    pool: RunspacePool<T>,
    cmd_rx: mpsc::Receiver<DriverCommand>,
    abandon_rx: mpsc::UnboundedReceiver<(Uuid, bool)>,
    drain_notify: Arc<Notify>,
    meta: Arc<PoolMeta>,
    lifecycle: Arc<DriverLifecycle>,
    pipelines: HashMap<Uuid, ActivePipeline>,
    draining: Vec<DrainingOverflow>,
    /// Permits of abandoned pipelines whose remote command is still draining
    /// asynchronously in the transport (WinRM), released upon
    /// [`RecvChunk::PipelineDrained`].
    draining_permits: HashMap<Uuid, Arc<OwnedSemaphorePermit>>,
    in_flight_host_calls: Vec<HostCallFuture>,
    in_flight_host_bytes: usize,
    session_key_waiters: Vec<oneshot::Sender<Result<()>>>,
}

impl<T: PsrpTransport> PoolDriver<T> {
    fn new(
        pool: RunspacePool<T>,
        cmd_rx: mpsc::Receiver<DriverCommand>,
        abandon_rx: mpsc::UnboundedReceiver<(Uuid, bool)>,
        drain_notify: Arc<Notify>,
        meta: Arc<PoolMeta>,
        lifecycle: Arc<DriverLifecycle>,
    ) -> Self {
        Self {
            pool,
            cmd_rx,
            abandon_rx,
            drain_notify,
            meta,
            lifecycle,
            pipelines: HashMap::new(),
            draining: Vec::new(),
            draining_permits: HashMap::new(),
            in_flight_host_calls: Vec::new(),
            in_flight_host_bytes: 0,
            session_key_waiters: Vec::new(),
        }
    }

    async fn run(mut self) {
        // Process any messages already decoded during the opening handshake.
        let initial = self.pool.take_pending_messages();
        for msg in initial {
            if let Err(e) = self.route_message(msg, None).await {
                self.enter_fatal_state(e).await;
                return;
            }
        }

        loop {
            // Drain pending abandon notices before handling commands or reads
            // so a dropped handle releases its slot before a subsequent `close`.
            while let Ok((pid, stop_already_signalled)) = self.abandon_rx.try_recv() {
                self.handle_abandon(pid, stop_already_signalled).await;
            }

            let dropped_pids = self.flush_all_overflow();
            for pid in dropped_pids {
                self.handle_abandon(pid, false).await;
            }

            if let Err(e) = self.pool.flush_deferred_host_responses_if_ready().await {
                self.enter_fatal_state(e).await;
                return;
            }

            // Fair (non-biased) select prevents sustained `write_input` bursts
            // from starving `recv_next_transport_chunk`.
            tokio::select! {
                Some((pid, stop_already_signalled)) = self.abandon_rx.recv() => {
                    self.handle_abandon(pid, stop_already_signalled).await;
                }

                done = next_host_call(&mut self.in_flight_host_calls) => {
                    if let Err(e) = self.handle_completed_host_call(done).await {
                        self.enter_fatal_state(e).await;
                        return;
                    }
                }

                cmd = self.cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        // All handles dropped without `close()`.
                        return;
                    };
                    if let Some(close_reply) = self.handle_command(cmd).await {
                        let res = self.pool.close().await;
                        let _ = close_reply.send(res);
                        return;
                    }
                }

                () = self.drain_notify.notified(), if self.has_any_overflow() => {
                    let dropped_pids = self.flush_all_overflow();
                    for pid in dropped_pids {
                        self.handle_abandon(pid, false).await;
                    }
                }

                chunk = self.pool.recv_next_transport_chunk() => {
                    match chunk {
                        Ok(chunk) => {
                            if let Err(e) = self.handle_chunk(chunk).await {
                                self.enter_fatal_state(e).await;
                                return;
                            }
                        }
                        Err(e) => {
                            self.enter_fatal_state(e).await;
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Returns `Some(reply_tx)` when the driver accepted `Close` and the caller
    /// (`run`) should consume `self.pool.close().await` and exit.
    async fn handle_command(&mut self, cmd: DriverCommand) -> Option<oneshot::Sender<Result<()>>> {
        match cmd {
            DriverCommand::StartPipeline {
                pid,
                message_type,
                body,
                permit,
                reply_tx,
            } => {
                // Caller was cancelled/dropped before we even started the command:
                // drop `permit` immediately without touching the transport.
                if reply_tx.is_closed() {
                    return None;
                }
                if let Err(e) = self.pool.ensure_state(RunspacePoolState::Opened) {
                    let _ = reply_tx.send(Err(e));
                    return None;
                }
                let (tx, rx) = mpsc::channel(PIPELINE_CHANNEL_CAPACITY);
                let has_overflow = Arc::new(AtomicBool::new(false));
                let queued_wire_bytes = Arc::new(AtomicUsize::new(0));
                let reassembler = self.pool.pipeline_has_its_own_stream().then(|| {
                    Reassembler::with_max_message_size(self.meta.limits.max_message_size())
                });
                self.pipelines.insert(
                    pid,
                    ActivePipeline {
                        tx,
                        overflow: VecDeque::new(),
                        has_overflow: Arc::clone(&has_overflow),
                        queued_wire_bytes: Arc::clone(&queued_wire_bytes),
                        reassembler,
                        permit: Arc::new(permit),
                    },
                );
                match self
                    .pool
                    .send_pipeline_message(message_type, pid, body)
                    .await
                {
                    Ok(()) => {
                        if reply_tx
                            .send(Ok(PipelineRegistration {
                                rx,
                                has_overflow,
                                queued_wire_bytes,
                            }))
                            .is_err()
                        {
                            // Caller dropped while `send_pipeline_message` was in
                            // flight: stop & abandon the orphaned command right away.
                            self.handle_abandon(pid, false).await;
                        }
                    }
                    Err(e) => {
                        self.pipelines.remove(&pid);
                        let _ = reply_tx.send(Err(e));
                    }
                }
                None
            }
            DriverCommand::SendPipelineMessage {
                pid,
                message_type,
                body,
                reply_tx,
            } => {
                let res = if self.pipelines.contains_key(&pid) {
                    self.pool
                        .send_pipeline_message(message_type, pid, body)
                        .await
                } else {
                    Err(PsrpError::protocol("pipeline is no longer active"))
                };
                let _ = reply_tx.send(res);
                None
            }
            DriverCommand::StopPipeline { pid, reply_tx } => {
                let res = if self.pipelines.contains_key(&pid) {
                    self.pool.signal_transport_stop_pipeline(pid).await
                } else {
                    Ok(())
                };
                let _ = reply_tx.send(res);
                None
            }
            DriverCommand::RequestSessionKey { reply_tx } => {
                match self.pool.start_session_key_exchange_if_needed().await {
                    Ok(true) => {
                        let _ = reply_tx.send(Ok(()));
                    }
                    Ok(false) => {
                        self.session_key_waiters.push(reply_tx);
                    }
                    Err(e) => {
                        let _ = reply_tx.send(Err(e));
                    }
                }
                None
            }
            DriverCommand::EncryptSecureString {
                plaintext,
                reply_tx,
            } => {
                let res = self.pool.encrypt_secure_string(&plaintext);
                let _ = reply_tx.send(res);
                None
            }
            DriverCommand::DecryptSecureString {
                base64_body,
                reply_tx,
            } => {
                let res = self.pool.decrypt_secure_string(&base64_body);
                let _ = reply_tx.send(res);
                None
            }
            DriverCommand::Close { force, reply_tx } => {
                let busy = self
                    .pipelines
                    .len()
                    .saturating_add(self.draining.len())
                    .saturating_add(self.draining_permits.len());
                if !force && busy > 0 {
                    let _ = reply_tx.send(Err(PsrpError::protocol(format!(
                        "cannot close ConcurrentRunspacePool: {busy} pipeline(s) still active"
                    ))));
                    return None;
                }
                if !force {
                    // Flush any still-finishing host callbacks (for example a
                    // trailing void `Write-Host` sent in the same chunk as
                    // `PipelineState::Completed`) before tearing down the shell.
                    while !self.in_flight_host_calls.is_empty() {
                        let done = next_host_call(&mut self.in_flight_host_calls).await;
                        if let Err(e) = self.handle_completed_host_call(done).await {
                            tracing::debug!(
                                "host call completion during graceful close failed: {e}"
                            );
                        }
                    }
                }
                self.meta.closed.store(true, Ordering::SeqCst);
                self.meta.slots.close();
                self.lifecycle.closed.store(true, Ordering::SeqCst);
                self.pool.clear_deferred_host_responses();

                // Best-effort stop + close each active command without waiting
                // 5s per command: `self.pool.close().await` tears down the whole
                // server shell immediately afterwards.
                let active_pids: Vec<Uuid> = self.pipelines.keys().copied().collect();
                for pid in active_pids {
                    let _ = self.pipelines.remove(&pid);
                    if self.meta.fatal_error().is_none() {
                        let _ = self.pool.signal_transport_stop_pipeline(pid).await;
                        let _ = self.pool.close_transport_pipeline(pid).await;
                    }
                }
                self.draining.clear();
                self.draining_permits.clear();
                self.in_flight_host_calls.clear();
                self.in_flight_host_bytes = 0;
                for waiter in self.session_key_waiters.drain(..) {
                    let _ = waiter.send(Err(PsrpError::protocol("runspace pool closed")));
                }

                Some(reply_tx)
            }
        }
    }

    async fn handle_abandon(&mut self, pid: Uuid, stop_already_signalled: bool) {
        self.pool.discard_deferred_host_responses_for(pid);
        let Some(removed) = self.pipelines.remove(&pid) else {
            return;
        };
        if self.meta.fatal_error().is_none() {
            if !stop_already_signalled
                && let Err(e) = self.pool.signal_transport_stop_pipeline(pid).await
            {
                tracing::debug!(%pid, "stop signal for abandoned concurrent pipeline failed: {e}");
            }
            if self.pool.abandon_transport_pipeline_by_id(pid).await {
                // Keep the semaphore permit reserved while the transport drains
                // this command asynchronously, without blocking sibling streams.
                self.draining_permits.insert(pid, removed.permit);
            }
        }
    }

    async fn handle_pipeline_stream_ended(&mut self, pid: Uuid) -> Result<()> {
        let Some(active) = self.pipelines.get(&pid) else {
            return Ok(());
        };
        let is_idle = active.reassembler.as_ref().is_none_or(Reassembler::is_idle);
        if is_idle {
            let synth = PsrpMessage {
                destination: Destination::Client,
                message_type: MessageType::PipelineState,
                rpid: self.meta.rpid,
                pid,
                data: to_clixml(&PsValue::Object(
                    PsObject::new().with("PipelineState", PsValue::I32(4)),
                )),
            };
            self.deliver_pipeline_message(pid, synth).await?;
        } else {
            self.fail_single_pipeline(
                pid,
                PsrpError::fragment("pipeline command stream ended with incomplete fragment"),
                true,
            )
            .await;
        }
        Ok(())
    }

    async fn handle_chunk(&mut self, chunk: RecvChunk) -> Result<()> {
        match chunk {
            RecvChunk::Data {
                pipeline_id: None,
                bytes,
            } => {
                if bytes.is_empty() {
                    return Ok(());
                }
                let messages = self.pool.feed_pool_reassembler(&bytes)?;
                for msg in messages {
                    self.route_message(msg, None).await?;
                }
                Ok(())
            }
            RecvChunk::Data {
                pipeline_id: Some(pid),
                bytes,
            } => {
                if bytes.is_empty() {
                    return self.handle_pipeline_stream_ended(pid).await;
                }

                let decoded = {
                    let Some(active) = self.pipelines.get_mut(&pid) else {
                        return Ok(());
                    };
                    if let Some(reassembler) = active.reassembler.as_mut() {
                        match reassembler.feed(&bytes) {
                            Ok(payloads) => {
                                let mut msgs = Vec::with_capacity(payloads.len());
                                let mut decode_err = None;
                                for payload in payloads {
                                    match PsrpMessage::decode(&payload) {
                                        Ok(m) => msgs.push(m),
                                        Err(e) => {
                                            decode_err = Some(e);
                                            break;
                                        }
                                    }
                                }
                                match decode_err {
                                    Some(e) => Err(e),
                                    None => Ok(msgs),
                                }
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        self.pool.feed_pool_reassembler(&bytes)
                    }
                };

                match decoded {
                    Ok(messages) => {
                        for msg in messages {
                            self.route_message(msg, Some(pid)).await?;
                        }
                    }
                    Err(e) => {
                        self.fail_single_pipeline(pid, e, false).await;
                    }
                }
                Ok(())
            }
            RecvChunk::PipelineStreamEnded(pid) => self.handle_pipeline_stream_ended(pid).await,
            RecvChunk::PipelineStopped(pid) => {
                self.deliver_terminal_control(pid, PipelineDelivery::Stopped)
                    .await;
                Ok(())
            }
            RecvChunk::PipelineDrained(pid) => {
                let _ = self.draining_permits.remove(&pid);
                Ok(())
            }
            RecvChunk::PipelineError { pipeline_id, error } => {
                self.fail_single_pipeline(pipeline_id, error, true).await;
                Ok(())
            }
        }
    }

    async fn route_message(&mut self, msg: PsrpMessage, stream_pid: Option<Uuid>) -> Result<()> {
        match msg.message_type {
            MessageType::RunspacePoolHostCall => {
                // MS-PSRP §2.2.2.15: RunspacePoolHostCall belongs strictly on
                // the pool stream with `pid == Guid.Empty`.
                if stream_pid.is_some()
                    || !msg.pid.is_nil()
                    || (!msg.rpid.is_nil() && msg.rpid != self.meta.rpid)
                {
                    tracing::debug!(
                        expected_rpid = %self.meta.rpid,
                        got_rpid = %msg.rpid,
                        got_pid = %msg.pid,
                        ?stream_pid,
                        "dropping RunspacePoolHostCall with invalid stream/rpid/pid"
                    );
                    return Ok(());
                }
                self.spawn_host_call(&msg).await?;
                Ok(())
            }
            MessageType::PipelineHostCall => {
                // MS-PSRP §2.2.2.15: PipelineHostCall must target a currently
                // active non-nil pipeline matching `rpid` and `stream_pid`.
                if msg.rpid != self.meta.rpid
                    || msg.pid.is_nil()
                    || stream_pid.is_some_and(|expected| msg.pid != expected)
                    || !self.pipelines.contains_key(&msg.pid)
                {
                    tracing::debug!(
                        expected_rpid = %self.meta.rpid,
                        got_rpid = %msg.rpid,
                        got_pid = %msg.pid,
                        ?stream_pid,
                        "dropping PipelineHostCall for inactive or mismatched pipeline"
                    );
                    return Ok(());
                }
                self.spawn_host_call(&msg).await?;
                Ok(())
            }
            MessageType::EncryptedSessionKey => {
                let res = self.pool.accept_encrypted_session_key_message(&msg).await;
                match res {
                    Ok(()) => {
                        for waiter in self.session_key_waiters.drain(..) {
                            let _ = waiter.send(Ok(()));
                        }
                        Ok(())
                    }
                    Err(e) => {
                        let text = e.to_string();
                        for waiter in self.session_key_waiters.drain(..) {
                            let _ = waiter.send(Err(PsrpError::protocol(text.clone())));
                        }
                        Err(e)
                    }
                }
            }
            MessageType::PublicKeyRequest => self.pool.handle_public_key_request().await,
            MessageType::RunspacePoolState
            | MessageType::SessionCapability
            | MessageType::ApplicationPrivateData => self.pool.on_pool_message(&msg),
            _ => {
                // Pipeline-scoped message: enforce strict rpid + pid matching
                // (and stream_pid matching on per-command WinRM/OutOfProc streams).
                if msg.rpid != self.meta.rpid {
                    tracing::debug!(
                        expected_rpid = %self.meta.rpid,
                        got_rpid = %msg.rpid,
                        mt = ?msg.message_type,
                        "dropping pipeline message with mismatched rpid"
                    );
                    return Ok(());
                }
                if let Some(expected) = stream_pid
                    && msg.pid != expected
                {
                    tracing::debug!(
                        expected_pid = %expected,
                        got_pid = %msg.pid,
                        mt = ?msg.message_type,
                        "dropping pipeline message with mismatched stream pid"
                    );
                    return Ok(());
                }
                let pid = msg.pid;
                self.deliver_pipeline_message(pid, msg).await
            }
        }
    }

    async fn spawn_host_call(&mut self, msg: &PsrpMessage) -> Result<()> {
        let (ci, mi_raw, mi, mp, mp_bytes) = self.pool.parse_host_call(msg)?;
        let response_type = match msg.message_type {
            MessageType::RunspacePoolHostCall => MessageType::RunspacePoolHostResponse,
            _ => MessageType::PipelineHostResponse,
        };
        let max_host_bytes = self.meta.limits.max_pipeline_size();
        if self.in_flight_host_calls.len() >= MAX_CONCURRENT_HOST_CALLS
            || self.in_flight_host_bytes.saturating_add(mp_bytes) > max_host_bytes
        {
            drop(mp);
            if !mi.is_void() {
                self.pool
                    .complete_host_call_result(
                        response_type,
                        msg.pid,
                        ci,
                        mi_raw,
                        Err(PsrpError::protocol(
                            "too many concurrent host callbacks or arguments in flight",
                        )),
                    )
                    .await?;
            }
            return Ok(());
        }
        self.in_flight_host_bytes = self.in_flight_host_bytes.saturating_add(mp_bytes);
        let host = self.pool.host_arc();
        let pid = msg.pid;
        self.in_flight_host_calls.push(Box::pin(async move {
            let result = dispatch_host_call(host.as_ref(), mi, &mp).await;
            CompletedHostCall {
                response_type,
                pid,
                ci,
                mi_raw,
                mp_bytes,
                result,
            }
        }));
        Ok(())
    }

    async fn handle_completed_host_call(&mut self, done: CompletedHostCall) -> Result<()> {
        self.in_flight_host_bytes = self.in_flight_host_bytes.saturating_sub(done.mp_bytes);
        // If a pipeline host call finished after its pipeline was already
        // closed/abandoned, wipe any plaintext SecureString and drop the reply.
        if done.response_type == MessageType::PipelineHostResponse
            && !self.pipelines.contains_key(&done.pid)
        {
            if let Ok(Some(mut value)) = done.result {
                wipe_secure_strings(&mut value);
            }
            return Ok(());
        }
        self.pool
            .complete_host_call_result(
                done.response_type,
                done.pid,
                done.ci,
                done.mi_raw,
                done.result,
            )
            .await
    }

    async fn deliver_pipeline_message(&mut self, pid: Uuid, msg: PsrpMessage) -> Result<()> {
        if !self.pipelines.contains_key(&pid) {
            tracing::debug!(
                %pid,
                mt = ?msg.message_type,
                "dropping message for unknown or finished pipeline"
            );
            return Ok(());
        }

        let is_terminal = msg.message_type == MessageType::PipelineState
            && extract_pipeline_state(&msg.data, &self.pool.control_budget())
                .is_ok_and(|state| state.is_terminal());

        let outcome = if is_terminal {
            self.enqueue_terminal_for_pipeline(
                pid,
                PipelineDelivery::Message {
                    msg,
                    charged_bytes: 0,
                },
            )
        } else {
            self.enqueue_data_for_pipeline(pid, msg)
        };
        match outcome {
            EnqueueOutcome::Delivered => {
                if is_terminal {
                    self.finish_pipeline_normally(pid).await?;
                }
            }
            EnqueueOutcome::ReceiverDropped => {
                self.handle_abandon(pid, false).await;
            }
            EnqueueOutcome::OverflowExceeded => {
                let limit = self.meta.limits.max_pipeline_size();
                self.fail_single_pipeline(
                    pid,
                    PsrpError::Clixml(format!(
                        "buffered pipeline messages exceeded the {limit}-byte limit"
                    )),
                    false,
                )
                .await;
            }
        }
        Ok(())
    }

    /// Push a terminal control item (`Stopped` / `Error`) to `pid`, close its
    /// transport command, and move any remaining overflow into `self.draining`.
    async fn deliver_terminal_control(&mut self, pid: Uuid, item: PipelineDelivery) {
        if !self.pipelines.contains_key(&pid) {
            return;
        }
        self.pool.discard_deferred_host_responses_for(pid);
        let _ = self.enqueue_terminal_for_pipeline(pid, item);
        let _ = self.pool.close_transport_pipeline(pid).await;
        if let Some(active) = self.pipelines.remove(&pid)
            && !active.overflow.is_empty()
        {
            self.draining.push(DrainingOverflow {
                tx: active.tx,
                overflow: active.overflow,
                has_overflow: active.has_overflow,
                _permit: active.permit,
            });
        }
    }

    async fn finish_pipeline_normally(&mut self, pid: Uuid) -> Result<()> {
        self.pool.discard_deferred_host_responses_for(pid);
        // Close the command on the transport first so OutOfProc sends
        // `<Close PSGuid='pid'/>` before another pipeline claims the slot.
        self.pool.close_transport_pipeline(pid).await?;
        if let Some(active) = self.pipelines.remove(&pid)
            && !active.overflow.is_empty()
        {
            self.draining.push(DrainingOverflow {
                tx: active.tx,
                overflow: active.overflow,
                has_overflow: active.has_overflow,
                _permit: active.permit,
            });
        }
        Ok(())
    }

    async fn fail_single_pipeline(
        &mut self,
        pid: Uuid,
        err: PsrpError,
        already_ended_on_wire: bool,
    ) {
        self.pool.discard_deferred_host_responses_for(pid);
        if let Some(active) = self.pipelines.get_mut(&pid) {
            // Clear buffered overflow and credit back its charged wire bytes,
            // then push the terminal error unconditionally so the handle never
            // loses the real error even under tight `max_pipeline_size`.
            let mut freed = 0usize;
            for evicted in active.overflow.drain(..) {
                freed = freed.saturating_add(evicted.charged_bytes());
            }
            if freed > 0 {
                let _ = active.queued_wire_bytes.try_update(
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                    |cur| Some(cur.saturating_sub(freed)),
                );
            }
            active.has_overflow.store(false, Ordering::SeqCst);
            let _ = self.enqueue_terminal_for_pipeline(pid, PipelineDelivery::Error(err));
        }
        let draining_remote = if !already_ended_on_wire && self.meta.fatal_error().is_none() {
            let _ = self.pool.signal_transport_stop_pipeline(pid).await;
            self.pool.abandon_transport_pipeline_by_id(pid).await
        } else {
            let _ = self.pool.close_transport_pipeline(pid).await;
            false
        };
        if let Some(active) = self.pipelines.remove(&pid) {
            if !active.overflow.is_empty() {
                self.draining.push(DrainingOverflow {
                    tx: active.tx,
                    overflow: active.overflow,
                    has_overflow: active.has_overflow,
                    _permit: Arc::clone(&active.permit),
                });
            }
            if draining_remote {
                self.draining_permits.insert(pid, active.permit);
            }
        }
    }

    fn enqueue_data_for_pipeline(&mut self, pid: Uuid, msg: PsrpMessage) -> EnqueueOutcome {
        let max_bytes = self.meta.limits.max_pipeline_size();
        let Some(active) = self.pipelines.get_mut(&pid) else {
            return EnqueueOutcome::ReceiverDropped;
        };
        let cost = msg.data.len().saturating_add(64);
        let current = active.queued_wire_bytes.load(Ordering::SeqCst);
        if current.saturating_add(cost) > max_bytes {
            return EnqueueOutcome::OverflowExceeded;
        }
        active.queued_wire_bytes.fetch_add(cost, Ordering::SeqCst);
        let item = PipelineDelivery::Message {
            msg,
            charged_bytes: cost,
        };
        if active.overflow.is_empty() {
            match active.tx.try_send(item) {
                Ok(()) => return EnqueueOutcome::Delivered,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    let _ = active.queued_wire_bytes.try_update(
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                        |cur| Some(cur.saturating_sub(cost)),
                    );
                    return EnqueueOutcome::ReceiverDropped;
                }
                Err(mpsc::error::TrySendError::Full(item)) => {
                    active.overflow.push_back(item);
                    active.has_overflow.store(true, Ordering::SeqCst);
                    return EnqueueOutcome::Delivered;
                }
            }
        }
        active.overflow.push_back(item);
        active.has_overflow.store(true, Ordering::SeqCst);
        EnqueueOutcome::Delivered
    }

    /// Push a single terminal control delivery (`PipelineState`, `Stopped`, or
    /// `Error`), bypassing `max_pipeline_size` so termination is never silently
    /// dropped.
    fn enqueue_terminal_for_pipeline(
        &mut self,
        pid: Uuid,
        item: PipelineDelivery,
    ) -> EnqueueOutcome {
        let Some(active) = self.pipelines.get_mut(&pid) else {
            return EnqueueOutcome::ReceiverDropped;
        };
        if active.overflow.is_empty() {
            match active.tx.try_send(item) {
                Ok(()) => return EnqueueOutcome::Delivered,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return EnqueueOutcome::ReceiverDropped;
                }
                Err(mpsc::error::TrySendError::Full(item)) => {
                    active.overflow.push_back(item);
                    active.has_overflow.store(true, Ordering::SeqCst);
                    return EnqueueOutcome::Delivered;
                }
            }
        }
        active.overflow.push_back(item);
        active.has_overflow.store(true, Ordering::SeqCst);
        EnqueueOutcome::Delivered
    }

    fn has_any_overflow(&self) -> bool {
        !self.draining.is_empty() || self.pipelines.values().any(|p| !p.overflow.is_empty())
    }

    fn flush_all_overflow(&mut self) -> Vec<Uuid> {
        let mut closed_pids = Vec::new();
        for (&pid, active) in &mut self.pipelines {
            while let Some(front) = active.overflow.pop_front() {
                match active.tx.try_send(front) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(item)) => {
                        active.overflow.push_front(item);
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        active.overflow.clear();
                        active.queued_wire_bytes.store(0, Ordering::SeqCst);
                        closed_pids.push(pid);
                        break;
                    }
                }
            }
            active
                .has_overflow
                .store(!active.overflow.is_empty(), Ordering::SeqCst);
        }

        self.draining.retain_mut(|entry| {
            while let Some(front) = entry.overflow.pop_front() {
                match entry.tx.try_send(front) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(item)) => {
                        entry.overflow.push_front(item);
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        entry.overflow.clear();
                        entry.has_overflow.store(false, Ordering::SeqCst);
                        return false;
                    }
                }
            }
            let keep = !entry.overflow.is_empty();
            entry.has_overflow.store(keep, Ordering::SeqCst);
            keep
        });
        closed_pids
    }

    /// Propagate a pool-wide fatal transport/protocol error to every active
    /// pipeline and waiter, then wait for `Close` (or all handles dropping) so
    /// the caller can still tear down the shell cleanly.
    async fn enter_fatal_state(mut self, err: PsrpError) {
        let reason = err.to_string();
        self.meta.set_fatal(reason.clone());
        self.pool.clear_deferred_host_responses();
        for (_, active) in self.pipelines.drain() {
            let _ = active
                .tx
                .try_send(PipelineDelivery::Error(PsrpError::protocol(reason.clone())));
        }
        self.draining.clear();
        self.draining_permits.clear();
        self.in_flight_host_calls.clear();
        self.in_flight_host_bytes = 0;
        for waiter in self.session_key_waiters.drain(..) {
            let _ = waiter.send(Err(PsrpError::protocol(reason.clone())));
        }

        while let Some(cmd) = self.cmd_rx.recv().await {
            match cmd {
                DriverCommand::StartPipeline { reply_tx, .. } => {
                    let _ = reply_tx.send(Err(PsrpError::protocol(reason.clone())));
                }
                DriverCommand::SendPipelineMessage { reply_tx, .. }
                | DriverCommand::StopPipeline { reply_tx, .. }
                | DriverCommand::RequestSessionKey { reply_tx } => {
                    let _ = reply_tx.send(Err(PsrpError::protocol(reason.clone())));
                }
                DriverCommand::EncryptSecureString { reply_tx, .. }
                | DriverCommand::DecryptSecureString { reply_tx, .. } => {
                    let _ = reply_tx.send(Err(PsrpError::protocol(reason.clone())));
                }
                DriverCommand::Close { reply_tx, .. } => {
                    self.meta.closed.store(true, Ordering::SeqCst);
                    self.lifecycle.closed.store(true, Ordering::SeqCst);
                    let res = self.pool.close().await;
                    let _ = reply_tx.send(res);
                    return;
                }
            }
        }
    }
}

enum EnqueueOutcome {
    Delivered,
    ReceiverDropped,
    OverflowExceeded,
}

async fn next_host_call(in_flight: &mut Vec<HostCallFuture>) -> CompletedHostCall {
    if in_flight.is_empty() {
        return std::future::pending().await;
    }
    std::future::poll_fn(|cx| {
        for i in 0..in_flight.len() {
            if let Some(fut) = in_flight.get_mut(i)
                && let TaskPoll::Ready(done) = fut.as_mut().poll(cx)
            {
                drop(in_flight.remove(i));
                return TaskPoll::Ready(done);
            }
        }
        TaskPoll::Pending
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use async_trait::async_trait;

    use super::*;
    use crate::fragment::{Fragment, encode_message};
    use crate::host::{HostMethodId, PsHost};
    use crate::runspace::RunspacePoolBuilder;
    use crate::transport::mock::MockTransport;

    fn pool_state_frame(oid: u64, state: RunspacePoolState) -> Vec<u8> {
        let body = to_clixml(&PsValue::Object(
            PsObject::new().with("RunspaceState", PsValue::I32(state as i32)),
        ));
        let msg = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::RunspacePoolState,
            rpid: Uuid::nil(),
            pid: Uuid::nil(),
            data: body,
        }
        .encode();
        encode_message(oid, &msg)
    }

    fn pipeline_msg_frame(
        oid: u64,
        mt: MessageType,
        rpid: Uuid,
        pid: Uuid,
        data: String,
    ) -> Vec<u8> {
        let msg = PsrpMessage {
            destination: Destination::Client,
            message_type: mt,
            rpid,
            pid,
            data,
        }
        .encode();
        encode_message(oid, &msg)
    }

    fn pipeline_state_frame(oid: u64, rpid: Uuid, pid: Uuid, state: PipelineState) -> Vec<u8> {
        let body = to_clixml(&PsValue::Object(
            PsObject::new().with("PipelineState", PsValue::I32(state as i32)),
        ));
        pipeline_msg_frame(oid, MessageType::PipelineState, rpid, pid, body)
    }

    async fn open_concurrent_mock(
        max_runspaces: i32,
        limits: ReceiveLimits,
    ) -> (MockTransport, ConcurrentRunspacePool, Uuid) {
        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let pool = RunspacePoolBuilder::new()
            .min_runspaces(1)
            .max_runspaces(max_runspaces)
            .receive_limits(limits)
            .open(t.clone())
            .await
            .unwrap();
        let rpid = pool.id();
        let concurrent = ConcurrentRunspacePool::new(pool).unwrap();
        (t, concurrent, rpid)
    }

    #[tokio::test]
    async fn concurrent_four_pipelines_interleaved_on_mock_transport() {
        let (t, pool, rpid) = open_concurrent_mock(4, ReceiveLimits::default()).await;
        assert_eq!(pool.id(), rpid);
        assert_eq!(pool.min_runspaces(), 1);
        assert_eq!(pool.max_runspaces(), 4);
        assert!(format!("{pool:?}").contains("ConcurrentRunspacePool"));

        let pids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];

        let mut handles = Vec::new();
        for (idx, &pid) in pids.iter().enumerate() {
            let h = pool
                .start_pipeline(
                    Pipeline::new(format!("script-{idx}")).__with_forced_pid_for_test(pid),
                )
                .await
                .unwrap();
            assert_eq!(h.pid(), pid);
            assert!(format!("{h:?}").contains("ConcurrentPipelineHandle"));
            handles.push(h);
        }
        assert_eq!(pool.active_pipelines(), 4);

        // Server interleaves output, warnings, and completions out of order across all 4 PIDs.
        let mut oid = 10u64;
        for round in 0..3i32 {
            for (idx, &pid) in pids.iter().enumerate() {
                let val = (idx as i32) * 100 + round;
                t.push_incoming(pipeline_msg_frame(
                    oid,
                    MessageType::PipelineOutput,
                    rpid,
                    pid,
                    format!("<I32>{val}</I32>"),
                ));
                oid += 1;
            }
        }
        // Send a warning only to pipeline 2 and an error record only to pipeline 3.
        t.push_incoming(pipeline_msg_frame(
            oid,
            MessageType::WarningRecord,
            rpid,
            pids[2],
            "<S>warn-2</S>".into(),
        ));
        oid += 1;
        t.push_incoming(pipeline_msg_frame(
            oid,
            MessageType::ErrorRecord,
            rpid,
            pids[3],
            "<S>err-3</S>".into(),
        ));
        oid += 1;
        // Complete in reverse order: 3, 1, 0, 2.
        for &pid in &[pids[3], pids[1], pids[0], pids[2]] {
            t.push_incoming(pipeline_state_frame(
                oid,
                rpid,
                pid,
                PipelineState::Completed,
            ));
            oid += 1;
        }

        let [h0, h1, h2, h3]: [ConcurrentPipelineHandle; 4] = handles.try_into().unwrap();
        let (r0, r1, r2, r3) =
            tokio::try_join!(h0.collect(), h1.collect(), h2.collect(), h3.collect(),).unwrap();

        assert_eq!(
            r0.output,
            vec![PsValue::I32(0), PsValue::I32(1), PsValue::I32(2)]
        );
        assert_eq!(
            r1.output,
            vec![PsValue::I32(100), PsValue::I32(101), PsValue::I32(102)]
        );
        assert_eq!(
            r2.output,
            vec![PsValue::I32(200), PsValue::I32(201), PsValue::I32(202)]
        );
        assert_eq!(r2.warnings, vec![PsValue::String("warn-2".into())]);
        assert_eq!(
            r3.output,
            vec![PsValue::I32(300), PsValue::I32(301), PsValue::I32(302)]
        );
        assert_eq!(r3.errors, vec![PsValue::String("err-3".into())]);
        assert_eq!(pool.active_pipelines(), 0);

        pool.close().await.unwrap();
        assert!(*t.closed.lock().unwrap());
    }

    #[tokio::test]
    async fn concurrent_cancel_one_pipeline_leaves_siblings_healthy() {
        let (t, pool, rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        let mut h1 = pool
            .start_pipeline(Pipeline::new("slow").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let mut h2 = pool
            .start_pipeline(Pipeline::new("healthy").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        let c1 = CancellationToken::new();
        let c2 = CancellationToken::new();

        // Deliver initial output for both.
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineOutput,
            rpid,
            p1,
            "<S>p1-first</S>".into(),
        ));
        t.push_incoming(pipeline_msg_frame(
            11,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<S>p2-first</S>".into(),
        ));

        assert_eq!(
            h1.next_event_with_cancel(&c1).await.unwrap(),
            Some(PipelineEvent::Output(PsValue::String("p1-first".into())))
        );
        assert_eq!(
            h2.next_event_with_cancel(&c2).await.unwrap(),
            Some(PipelineEvent::Output(PsValue::String("p2-first".into())))
        );

        // Cancel ONLY p1; server ACKs Stopped for p1 only after receiving the
        // stop signal, while continuing p2.
        c1.cancel();
        let t_ack = t.clone();
        let ack_task = tokio::spawn(async move {
            while !t_ack.stopped_pipelines().contains(&p1) {
                tokio::task::yield_now().await;
            }
            t_ack.push_incoming(pipeline_state_frame(12, rpid, p1, PipelineState::Stopped));
        });
        let err = h1.next_event_with_cancel(&c1).await.unwrap_err();
        ack_task.await.unwrap();
        assert!(matches!(err, PsrpError::Cancelled), "{err:?}");
        assert_eq!(t.stopped_pipelines(), vec![p1]);

        // p2 keeps working undisturbed.
        t.push_incoming(pipeline_msg_frame(
            13,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<S>p2-second</S>".into(),
        ));
        t.push_incoming(pipeline_state_frame(14, rpid, p2, PipelineState::Completed));
        assert_eq!(
            h2.next_event_with_cancel(&c2).await.unwrap(),
            Some(PipelineEvent::Output(PsValue::String("p2-second".into())))
        );
        assert_eq!(
            h2.next_event_with_cancel(&c2).await.unwrap(),
            Some(PipelineEvent::State(PipelineState::Completed))
        );
        assert_eq!(h2.next_event_with_cancel(&c2).await.unwrap(), None);

        drop((h1, h2));
        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_respects_max_runspaces_semaphore_and_cancellable_wait() {
        let (t, pool, rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let p3 = Uuid::new_v4();
        let p4 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("1").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("2").__with_forced_pid_for_test(p2))
            .await
            .unwrap();
        assert_eq!(pool.active_pipelines(), 2);

        // p4 waits for a permit with a cancel token — cancelling it must fail
        // immediately without ever sending CreatePipeline for p4.
        let c4 = CancellationToken::new();
        let pool_c4 = pool.clone();
        let c4_clone = c4.clone();
        let task4 = tokio::spawn(async move {
            pool_c4
                .start_pipeline_with_cancel(
                    Pipeline::new("4").__with_forced_pid_for_test(p4),
                    &c4_clone,
                )
                .await
        });

        // p3 waits for a permit until p1 completes.
        let pool_c3 = pool.clone();
        let task3 = tokio::spawn(async move {
            pool_c3
                .start_pipeline(Pipeline::new("3").__with_forced_pid_for_test(p3))
                .await
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !task3.is_finished(),
            "p3 must wait while 2/2 runspaces are busy"
        );
        assert!(!t.pipeline_starts().contains(&p3));

        c4.cancel();
        let err4 = task4.await.unwrap().unwrap_err();
        assert!(matches!(err4, PsrpError::Cancelled), "{err4:?}");
        assert!(!t.pipeline_starts().contains(&p4));

        // Finish p1: frees one slot so p3 immediately starts.
        t.push_incoming(pipeline_state_frame(10, rpid, p1, PipelineState::Completed));
        h1.collect().await.unwrap();

        let h3 = tokio::time::timeout(Duration::from_secs(2), task3)
            .await
            .expect("p3 must wake once p1 releases its slot")
            .unwrap()
            .unwrap();
        assert!(t.pipeline_starts().contains(&p3));
        assert_eq!(pool.active_pipelines(), 2);

        t.push_incoming(pipeline_state_frame(11, rpid, p2, PipelineState::Completed));
        t.push_incoming(pipeline_state_frame(12, rpid, p3, PipelineState::Completed));
        h2.collect().await.unwrap();
        h3.collect().await.unwrap();

        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_transport_error_propagates_to_all_in_flight_pipelines_and_waiters() {
        let (t, pool, _rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let p3 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("1").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("2").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        let pool_waiter = pool.clone();
        let waiter = tokio::spawn(async move {
            pool_waiter
                .start_pipeline(Pipeline::new("3").__with_forced_pid_for_test(p3))
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Trigger a fatal transport error: every running pipeline AND the
        // semaphore waiter must fail immediately with the reason.
        t.push_fail_recv(PsrpError::protocol("connection reset by peer"));

        let (e1, e2, e3) = tokio::time::timeout(Duration::from_secs(2), async {
            let r1 = h1.collect().await.unwrap_err();
            let r2 = h2.collect().await.unwrap_err();
            let r3 = waiter.await.unwrap().unwrap_err();
            (r1, r2, r3)
        })
        .await
        .expect("fatal transport error must not hang any task");

        for err in [e1, e2, e3] {
            assert!(
                err.to_string().contains("connection reset by peer"),
                "{err}"
            );
        }

        // Subsequent calls fail immediately too, and close() still closes shell.
        let after = pool.run_script("1").await.unwrap_err();
        assert!(
            after.to_string().contains("connection reset by peer"),
            "{after}"
        );
        pool.close().await.unwrap();
        assert!(*t.closed.lock().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_head_of_line_overflow_buffer_prevents_deadlock() {
        let (t, pool, rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("chatty").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("fast").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // Push 100 messages + Completed for p1 (exceeding PIPELINE_CHANNEL_CAPACITY=64),
        // then 1 message + Completed for p2 — without reading h1 yet.
        let mut oid = 10u64;
        for i in 0..100i32 {
            t.push_incoming(pipeline_msg_frame(
                oid,
                MessageType::PipelineOutput,
                rpid,
                p1,
                format!("<I32>{i}</I32>"),
            ));
            oid += 1;
        }
        t.push_incoming(pipeline_state_frame(
            oid,
            rpid,
            p1,
            PipelineState::Completed,
        ));
        oid += 1;
        t.push_incoming(pipeline_msg_frame(
            oid,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<S>done-p2</S>".into(),
        ));
        oid += 1;
        t.push_incoming(pipeline_state_frame(
            oid,
            rpid,
            p2,
            PipelineState::Completed,
        ));

        // Drain h2 FIRST: must not deadlock even though h1's channel filled up!
        let r2 = tokio::time::timeout(Duration::from_secs(2), h2.collect())
            .await
            .expect("h2 must not be head-of-line blocked by h1")
            .unwrap();
        assert_eq!(r2.output, vec![PsValue::String("done-p2".into())]);

        // Now drain h1: all 100 messages must arrive in exact FIFO order from overflow!
        let r1 = tokio::time::timeout(Duration::from_secs(2), h1.collect())
            .await
            .expect("h1 overflow drain must not hang")
            .unwrap();
        let nums: Vec<i32> = r1.output.iter().map(|v| v.as_i32().unwrap()).collect();
        assert_eq!(nums, (0..100).collect::<Vec<i32>>());

        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_unpolled_pipeline_overflow_enforces_max_pipeline_size() {
        let limits = ReceiveLimits::default().with_max_pipeline_size(512);
        let (t, pool, rpid) = open_concurrent_mock(2, limits).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("flood").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("small").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // Fill h1's 64-slot channel and overflow past its 512-byte limit.
        let mut oid = 10u64;
        for _ in 0..75 {
            t.push_incoming(pipeline_msg_frame(
                oid,
                MessageType::PipelineOutput,
                rpid,
                p1,
                format!("<S>{}</S>", "x".repeat(120)),
            ));
            oid += 1;
        }
        t.push_incoming(pipeline_msg_frame(
            oid,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<I32>9</I32>".into(),
        ));
        oid += 1;
        t.push_incoming(pipeline_state_frame(
            oid,
            rpid,
            p2,
            PipelineState::Completed,
        ));

        let r2 = h2.collect().await.unwrap();
        assert_eq!(r2.output, vec![PsValue::I32(9)]);

        let e1 = h1.collect().await.unwrap_err();
        assert!(matches!(e1, PsrpError::Clixml(_)), "{e1:?}");
        assert!(t.stopped_pipelines().contains(&p1));
        assert!(t.abandoned_pipelines().contains(&p1));

        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_dropped_handle_abandons_pipeline_and_releases_slot() {
        let (t, pool, rpid) = open_concurrent_mock(1, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("abandoned").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        assert_eq!(pool.active_pipelines(), 1);
        drop(h1);

        // Starting p2 on a max_runspaces=1 pool succeeds once the driver processes
        // p1's abandon notice and releases its permit.
        let h2 = tokio::time::timeout(
            Duration::from_secs(2),
            pool.start_pipeline(Pipeline::new("second").__with_forced_pid_for_test(p2)),
        )
        .await
        .expect("dropped handle must release slot")
        .unwrap();
        assert!(t.stopped_pipelines().contains(&p1));
        assert!(t.abandoned_pipelines().contains(&p1));

        t.push_incoming(pipeline_state_frame(20, rpid, p2, PipelineState::Completed));
        h2.collect().await.unwrap();
        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_close_rejects_active_pipelines_and_force_close_tears_down() {
        let (t, pool, _rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("active").__with_forced_pid_for_test(p1))
            .await
            .unwrap();

        let err = pool.clone().close().await.unwrap_err();
        assert!(
            err.to_string().contains("1 pipeline(s) still active"),
            "{err}"
        );
        assert!(!*t.closed.lock().unwrap());

        // force_close stops p1 and closes the transport shell cleanly.
        pool.force_close().await.unwrap();
        assert!(*t.closed.lock().unwrap());
        assert!(t.stopped_pipelines().contains(&p1));
        assert!(h1.collect().await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_host_callback_on_one_pipeline_does_not_block_sibling() {
        struct BlockingReadHost {
            gate: Arc<Notify>,
            entered: Arc<Notify>,
            calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl PsHost for BlockingReadHost {
            async fn read_line(&self) -> Result<String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                self.gate.notified().await;
                Ok("from-user".into())
            }
        }

        let gate = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let host = BlockingReadHost {
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
            calls: Arc::clone(&calls),
        };

        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw_pool = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .host(Box::new(host))
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw_pool.id();
        let pool = ConcurrentRunspacePool::new(raw_pool).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("Read-Host").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("fast").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // Trigger ReadLine host call on p1.
        let host_call_body = to_clixml(&PsValue::Object(
            PsObject::new()
                .with("ci", PsValue::I64(7))
                .with("mi", PsValue::I64(HostMethodId::ReadLine.to_i64()))
                .with("mp", PsValue::List(Vec::new())),
        ));
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            host_call_body,
        ));
        entered.notified().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // While p1 is blocked inside PsHost::read_line(), p2 completes freely!
        t.push_incoming(pipeline_msg_frame(
            11,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<I32>77</I32>".into(),
        ));
        t.push_incoming(pipeline_state_frame(12, rpid, p2, PipelineState::Completed));
        let r2 = tokio::time::timeout(Duration::from_secs(2), h2.collect())
            .await
            .expect("p2 must not block on p1's host callback")
            .unwrap();
        assert_eq!(r2.output, vec![PsValue::I32(77)]);

        // Now release p1's ReadLine callback, wait for the PipelineHostResponse
        // to be sent on the wire (as a real PowerShell server would before
        // advancing the script), and then complete p1.
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !t.pipeline_sends().contains(&p1) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("PipelineHostResponse must be sent after ReadLine unblocks");
        t.push_incoming(pipeline_state_frame(13, rpid, p1, PipelineState::Completed));
        h1.collect().await.unwrap();
        assert!(t.pipeline_sends().contains(&p1));

        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_per_pipeline_stream_isolation_and_stopped_event() {
        let t = MockTransport::new();
        *t.own_stream_per_pipeline.lock().unwrap() = true;
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("1").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("2").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // Both WinRM command streams use the EXACT same ObjectId = 1, split
        // across 2 fragments interleaved on the wire: per-pipeline Reassemblers
        // must keep them completely isolated!
        let msg1 = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::PipelineOutput,
            rpid,
            pid: p1,
            data: "<S>from-p1</S>".into(),
        }
        .encode();
        let msg2 = PsrpMessage {
            destination: Destination::Client,
            message_type: MessageType::PipelineOutput,
            rpid,
            pid: p2,
            data: "<S>from-p2</S>".into(),
        }
        .encode();
        let mid1 = msg1.len() / 2;
        let mid2 = msg2.len() / 2;
        let f1_a = Fragment {
            object_id: 1,
            fragment_id: 0,
            start: true,
            end: false,
            blob: msg1[..mid1].to_vec(),
        }
        .encode();
        let f1_b = Fragment {
            object_id: 1,
            fragment_id: 1,
            start: false,
            end: true,
            blob: msg1[mid1..].to_vec(),
        }
        .encode();
        let f2_a = Fragment {
            object_id: 1,
            fragment_id: 0,
            start: true,
            end: false,
            blob: msg2[..mid2].to_vec(),
        }
        .encode();
        let f2_b = Fragment {
            object_id: 1,
            fragment_id: 1,
            start: false,
            end: true,
            blob: msg2[mid2..].to_vec(),
        }
        .encode();

        t.push_incoming_for(p1, f1_a);
        t.push_incoming_for(p2, f2_a);
        // Spoofed message on p1's stream claiming to belong to p2 must be dropped.
        t.push_incoming_for(
            p1,
            pipeline_msg_frame(
                99,
                MessageType::PipelineOutput,
                rpid,
                p2,
                "<S>spoof</S>".into(),
            ),
        );
        t.push_incoming_for(p2, f2_b);
        t.push_incoming_for(p1, f1_b);
        // Stop only p1 via WinRM PipelineStopped; p2 completes via empty chunk.
        t.push_pipeline_stopped(p1);
        t.push_incoming_for(p2, Vec::new());

        let (r1, r2) = tokio::join!(h1.collect(), h2.collect());
        assert!(matches!(r1, Err(PsrpError::Stopped)), "{r1:?}");
        let r2 = r2.unwrap();
        assert_eq!(r2.output, vec![PsValue::String("from-p2".into())]);

        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_scope_runs_without_static_and_auto_closes_shell() {
        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let t_feed = t.clone();

        // Do not call `close()` inside the closure: `scope` must auto-close.
        let (a, b) = ConcurrentRunspacePool::scope(raw, |pool| async move {
            let h1 = pool
                .start_pipeline(Pipeline::new("a").__with_forced_pid_for_test(p1))
                .await?;
            let h2 = pool
                .start_pipeline(Pipeline::new("b").__with_forced_pid_for_test(p2))
                .await?;
            t_feed.push_incoming(pipeline_msg_frame(
                10,
                MessageType::PipelineOutput,
                rpid,
                p1,
                "<I32>11</I32>".into(),
            ));
            t_feed.push_incoming(pipeline_msg_frame(
                11,
                MessageType::PipelineOutput,
                rpid,
                p2,
                "<I32>22</I32>".into(),
            ));
            t_feed.push_incoming(pipeline_state_frame(12, rpid, p1, PipelineState::Completed));
            t_feed.push_incoming(pipeline_state_frame(13, rpid, p2, PipelineState::Completed));
            tokio::try_join!(h1.collect(), h2.collect())
        })
        .await
        .unwrap()
        .unwrap();

        assert_eq!(a.output, vec![PsValue::I32(11)]);
        assert_eq!(b.output, vec![PsValue::I32(22)]);
        assert!(*t.closed.lock().unwrap(), "scope must close shell on exit");
    }

    #[tokio::test]
    async fn concurrent_input_streaming_and_metadata_query() {
        let (t, pool, rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let pid = Uuid::new_v4();

        let mut h = pool
            .start_pipeline(
                Pipeline::new("$input")
                    .with_input(true)
                    .__with_forced_pid_for_test(pid),
            )
            .await
            .unwrap();
        h.write_input(PsValue::from("hello")).await.unwrap();
        h.end_input().await.unwrap();
        assert!(h.write_input(PsValue::from("late")).await.is_err());

        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineOutput,
            rpid,
            pid,
            "<S>echo:hello</S>".into(),
        ));
        t.push_incoming(pipeline_state_frame(
            11,
            rpid,
            pid,
            PipelineState::Completed,
        ));
        let res = h.collect().await.unwrap();
        assert_eq!(res.output, vec![PsValue::String("echo:hello".into())]);
        assert_eq!(t.pipeline_sends(), vec![pid, pid]);

        // Also exercise get_command_metadata on a concurrent pool.
        let pool_meta = pool.clone();
        let meta_task = tokio::spawn(async move {
            pool_meta
                .get_command_metadata(&["Get-Date"], CommandType::CMDLET)
                .await
        });
        // Wait briefly for GetCommandMetadata to be sent so we know its pid.
        let meta_pid = loop {
            if let Some(&last) = t.pipeline_starts().last()
                && last != pid
            {
                break last;
            }
            tokio::task::yield_now().await;
        };
        let meta_obj = PsObject::new().with("Name", PsValue::String("Get-Date".into()));
        t.push_incoming(pipeline_msg_frame(
            20,
            MessageType::PipelineOutput,
            rpid,
            meta_pid,
            to_clixml(&PsValue::Object(meta_obj)),
        ));
        t.push_incoming(pipeline_state_frame(
            21,
            rpid,
            meta_pid,
            PipelineState::Completed,
        ));
        let meta = meta_task.await.unwrap().unwrap();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].name, "Get-Date");

        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_session_key_exchange_coalesces_callers() {
        use crate::clixml::decode::parse_clixml;
        use crate::clixml::encode::{base64_decode, base64_encode};
        use crate::crypto::test_support::server_wrap_session_key;

        let (t, pool, rpid) = open_concurrent_mock(2, ReceiveLimits::default()).await;
        let sent_before = t.sent().len();

        let p_a = pool.clone();
        let p_b = pool.clone();
        let t_a = tokio::spawn(async move { p_a.request_session_key().await });
        let t_b = tokio::spawn(async move { p_b.request_session_key().await });

        // Wait until the single PublicKey message is sent on the wire.
        let pubkey_b64 = loop {
            let sent = t.sent();
            if sent.len() > sent_before {
                let mut reasm = Reassembler::new();
                let mut found = None;
                for frame in &sent[sent_before..] {
                    for payload in reasm.feed(frame).unwrap() {
                        let msg = PsrpMessage::decode(&payload).unwrap();
                        if msg.message_type == MessageType::PublicKey {
                            let vals = parse_clixml(&msg.data).unwrap();
                            found = vals[0]
                                .as_object()
                                .and_then(|o| o.get("PublicKey"))
                                .and_then(PsValue::as_str)
                                .map(str::to_string);
                        }
                    }
                }
                if let Some(pk) = found {
                    break pk;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        // Encrypt a 32-byte AES-256 session key under the client's RSA public blob.
        let public_blob = base64_decode(&pubkey_b64).unwrap();
        let encrypted_key = server_wrap_session_key(&public_blob, &[0x42u8; 32]);
        let reply_body = to_clixml(&PsValue::Object(PsObject::new().with(
            "EncryptedSessionKey",
            PsValue::String(base64_encode(&encrypted_key)),
        )));
        t.push_incoming(pipeline_msg_frame(
            50,
            MessageType::EncryptedSessionKey,
            rpid,
            Uuid::nil(),
            reply_body,
        ));

        t_a.await.unwrap().unwrap();
        t_b.await.unwrap().unwrap();

        // Only ONE PublicKey message was sent despite two concurrent callers.
        let mut pk_count = 0usize;
        let mut reasm = Reassembler::new();
        for frame in &t.sent()[sent_before..] {
            for payload in reasm.feed(frame).unwrap() {
                if PsrpMessage::decode(&payload).unwrap().message_type == MessageType::PublicKey {
                    pk_count += 1;
                }
            }
        }
        assert_eq!(pk_count, 1);

        // Subsequent call short-circuits immediately with no extra PublicKey.
        pool.request_session_key().await.unwrap();
        assert_eq!(t.sent().len(), sent_before + 1);

        // Encrypt & decrypt SecureString roundtrip on ConcurrentRunspacePool.
        let cipher = pool.encrypt_secure_string("TopSecret!").await.unwrap();
        assert_eq!(
            pool.decrypt_secure_string(&cipher).await.unwrap(),
            "TopSecret!"
        );

        pool.close().await.unwrap();
    }

    #[test]
    fn concurrent_types_are_send_sync_static() {
        fn assert_send_sync_static<T: Send + Sync + 'static>() {}
        fn assert_send_static<T: Send + 'static>() {}

        assert_send_sync_static::<ConcurrentRunspacePool>();
        assert_send_static::<ConcurrentPipelineHandle>();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_dropped_start_pipeline_before_reply_releases_slot() {
        let (t, pool, rpid) = open_concurrent_mock(1, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        // Start p1 inside a future that gets dropped immediately once queued
        // (simulating `tokio::try_join!` sibling failure before `reply_rx` resolves).
        {
            let p1_pool = pool.clone();
            let start_fut =
                p1_pool.start_pipeline(Pipeline::new("1").__with_forced_pid_for_test(p1));
            tokio::pin!(start_fut);
            // Poll once so `acquire_owned` + `cmd_tx.send` complete, then drop before `reply_rx`.
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let _ = start_fut.as_mut().poll(&mut cx);
        }

        // Now p2 on a `max_runspaces = 1` pool MUST acquire the slot promptly
        // rather than deadlocking on an orphaned permit from p1.
        let h2 = tokio::time::timeout(
            Duration::from_secs(2),
            pool.start_pipeline(Pipeline::new("2").__with_forced_pid_for_test(p2)),
        )
        .await
        .expect("dropped start_pipeline must not leak semaphore permit")
        .unwrap();
        t.push_incoming(pipeline_state_frame(10, rpid, p2, PipelineState::Completed));
        h2.collect().await.unwrap();
        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_failed_stop_signal_still_abandons_and_releases_slot() {
        let (t, pool, rpid) = open_concurrent_mock(1, ReceiveLimits::default()).await;
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();

        let mut h1 = pool
            .start_pipeline(Pipeline::new("slow").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        // Inject a one-shot failure on `signal_stop_pipeline`.
        *t.fail_stop_pipeline.lock().unwrap() = Some(PsrpError::protocol("injected stop failure"));
        let cancel = CancellationToken::new();
        cancel.cancel();

        let err = h1.next_event_with_cancel(&cancel).await.unwrap_err();
        assert!(err.to_string().contains("injected stop failure"), "{err}");
        drop(h1);

        // Even though `stop()` errored and set `finished = true`, `next_event_inner`
        // must have notified `abandon_tx` so `p1` is abandoned and `p2` can run!
        let h2 = tokio::time::timeout(
            Duration::from_secs(2),
            pool.start_pipeline(Pipeline::new("next").__with_forced_pid_for_test(p2)),
        )
        .await
        .expect("failed stop must still abandon pipeline and release slot")
        .unwrap();
        assert!(t.abandoned_pipelines().contains(&p1));
        t.push_incoming(pipeline_state_frame(20, rpid, p2, PipelineState::Completed));
        h2.collect().await.unwrap();
        pool.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_abandoned_pipeline_purges_parked_secure_string_host_response() {
        use crate::clixml::decode::parse_clixml;
        use crate::clixml::encode::{base64_decode, base64_encode};
        use crate::crypto::test_support::server_wrap_session_key;

        struct SecretPromptHost;

        #[async_trait]
        impl PsHost for SecretPromptHost {
            async fn read_line_as_secure_string(&self) -> Result<String> {
                Ok("secret-for-abandoned-p1".into())
            }
        }

        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .host(Box::new(SecretPromptHost))
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("p1").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("p2").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        let sent_before = t.sent().len();
        // Trigger ReadLineAsSecureString on p1 while no session key exists yet:
        // host returns plaintext secret -> pool sends PublicKey and parks DeferredHostResponse(p1).
        let host_call_body = to_clixml(&PsValue::Object(
            PsObject::new()
                .with("ci", PsValue::I64(42))
                .with(
                    "mi",
                    PsValue::I64(HostMethodId::ReadLineAsSecureString.to_i64()),
                )
                .with("mp", PsValue::List(Vec::new())),
        ));
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            host_call_body,
        ));

        // Wait until the driver sends `PublicKey` (proving DeferredHostResponse(p1) is parked).
        let pubkey_b64 = loop {
            let sent = t.sent();
            if sent.len() > sent_before {
                let mut reasm = Reassembler::new();
                let mut found = None;
                for frame in &sent[sent_before..] {
                    for payload in reasm.feed(frame).unwrap() {
                        let msg = PsrpMessage::decode(&payload).unwrap();
                        if msg.message_type == MessageType::PublicKey {
                            let vals = parse_clixml(&msg.data).unwrap();
                            found = vals[0]
                                .as_object()
                                .and_then(|o| o.get("PublicKey"))
                                .and_then(PsValue::as_str)
                                .map(str::to_string);
                        }
                    }
                }
                if let Some(pk) = found {
                    break pk;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        // Abandon p1 BEFORE EncryptedSessionKey arrives!
        drop(h1);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(t.abandoned_pipelines().contains(&p1));

        // Now deliver EncryptedSessionKey: driver must NOT try to send a stale
        // PipelineHostResponse for the abandoned p1, and sibling p2 must stay healthy!
        let public_blob = base64_decode(&pubkey_b64).unwrap();
        let encrypted_key = server_wrap_session_key(&public_blob, &[0x55u8; 32]);
        let reply_body = to_clixml(&PsValue::Object(PsObject::new().with(
            "EncryptedSessionKey",
            PsValue::String(base64_encode(&encrypted_key)),
        )));
        t.push_incoming(pipeline_msg_frame(
            50,
            MessageType::EncryptedSessionKey,
            rpid,
            Uuid::nil(),
            reply_body,
        ));
        t.push_incoming(pipeline_msg_frame(
            51,
            MessageType::PipelineOutput,
            rpid,
            p2,
            "<S>p2-still-alive</S>".into(),
        ));
        t.push_incoming(pipeline_state_frame(52, rpid, p2, PipelineState::Completed));

        let res2 = h2.collect().await.unwrap();
        assert_eq!(res2.output, vec![PsValue::String("p2-still-alive".into())]);
        assert!(
            !t.pipeline_sends().contains(&p1),
            "stale deferred host response for abandoned p1 must have been purged"
        );
        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_stream_ended_handles_partial_fragment_and_non_empty_final_chunk() {
        let t = MockTransport::new();
        *t.own_stream_per_pipeline.lock().unwrap() = true;
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("trunc").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("done-no-state").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // p1 gets a start-only fragment then PipelineStreamEnded -> must fail
        // immediately with PsrpError::Fragment and release its slot (never hang!).
        let partial = Fragment {
            object_id: 1,
            fragment_id: 0,
            start: true,
            end: false,
            blob: b"incomplete".to_vec(),
        }
        .encode();
        t.push_incoming_for(p1, partial);
        t.push_pipeline_stream_ended(p1);

        // p2 gets output with no PipelineState followed by PipelineStreamEnded
        // -> must synthesize Completed after delivering output!
        t.push_incoming_for(
            p2,
            pipeline_msg_frame(
                1,
                MessageType::PipelineOutput,
                rpid,
                p2,
                "<S>final-chunk</S>".into(),
            ),
        );
        t.push_pipeline_stream_ended(p2);

        let (r1, r2) = tokio::join!(h1.collect(), h2.collect());
        assert!(matches!(r1, Err(PsrpError::Fragment(_))), "{r1:?}");
        let r2 = r2.unwrap();
        assert_eq!(r2.output, vec![PsValue::String("final-chunk".into())]);
        assert_eq!(pool.active_pipelines(), 0);
        pool.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_tx_channel_is_charged_and_terminal_deliveries_never_drop() {
        // Open with default limits, then tighten to 32 bytes (< 64): terminal
        // Error must STILL be delivered instead of being rejected by the cap!
        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let mut raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .open(t.clone())
            .await
            .unwrap();
        raw.set_receive_limits(ReceiveLimits::default().with_max_pipeline_size(32));
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();
        let p1 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("tiny").__with_forced_pid_for_test(p1))
            .await
            .unwrap();

        // A single message exceeds the 32-byte limit immediately (inside tx, well
        // before the 64-slot channel fills!).
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineOutput,
            rpid,
            p1,
            "<S>too-big-for-32-bytes</S>".into(),
        ));
        let err = h1.collect().await.unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
        pool.close().await.unwrap();

        // Also test PipelineStopped near the limit does not get dropped.
        let t2 = MockTransport::new();
        t2.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let mut raw2 = RunspacePoolBuilder::new()
            .max_runspaces(1)
            .open(t2.clone())
            .await
            .unwrap();
        raw2.set_receive_limits(ReceiveLimits::default().with_max_pipeline_size(300));
        let rpid2 = raw2.id();
        let pool2 = ConcurrentRunspacePool::new(raw2).unwrap();
        let p2 = Uuid::new_v4();
        let h2 = pool2
            .start_pipeline(Pipeline::new("near-cap").__with_forced_pid_for_test(p2))
            .await
            .unwrap();
        // Push 2 messages (~270 bytes charged), leaving < 64 bytes of headroom,
        // then push PipelineStopped.
        for oid in 10..12u64 {
            t2.push_incoming(pipeline_msg_frame(
                oid,
                MessageType::PipelineOutput,
                rpid2,
                p2,
                format!("<S>{}</S>", "a".repeat(60)),
            ));
        }
        t2.push_pipeline_stopped(p2);
        let err2 = h2.collect().await.unwrap_err();
        assert!(matches!(err2, PsrpError::Stopped), "{err2:?}");
        pool2.close().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_host_call_validates_pids_and_preserves_fifo_order() {
        use crate::host::BufferedHost;

        let host = BufferedHost::new();
        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(2)
            .host(Box::new(host.clone()))
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let unknown = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("write").__with_forced_pid_for_test(p1))
            .await
            .unwrap();

        let write_line_body = |ci: i64, text: &str| {
            to_clixml(&PsValue::Object(
                PsObject::new()
                    .with("ci", PsValue::I64(ci))
                    .with("mi", PsValue::I64(HostMethodId::WriteLine2.to_i64()))
                    .with("mp", PsValue::List(vec![PsValue::String(text.into())])),
            ))
        };

        // Invalid host calls must be dropped before touching PsHost:
        // 1. RunspacePoolHostCall with non-nil pid.
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::RunspacePoolHostCall,
            rpid,
            unknown,
            write_line_body(1, "spoof-pool"),
        ));
        // 2. PipelineHostCall with nil pid.
        t.push_incoming(pipeline_msg_frame(
            11,
            MessageType::PipelineHostCall,
            rpid,
            Uuid::nil(),
            write_line_body(2, "spoof-nil"),
        ));
        // 3. PipelineHostCall with unknown pid.
        t.push_incoming(pipeline_msg_frame(
            12,
            MessageType::PipelineHostCall,
            rpid,
            unknown,
            write_line_body(3, "spoof-unknown"),
        ));

        // 3 valid batched WriteLine calls for p1 must execute in exact FIFO order!
        let mut batch = Vec::new();
        batch.extend(pipeline_msg_frame(
            13,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            write_line_body(4, "first"),
        ));
        batch.extend(pipeline_msg_frame(
            14,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            write_line_body(5, "second"),
        ));
        batch.extend(pipeline_msg_frame(
            15,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            write_line_body(6, "third"),
        ));
        t.push_incoming(batch);
        t.push_incoming(pipeline_state_frame(16, rpid, p1, PipelineState::Completed));

        h1.collect().await.unwrap();
        // Wait briefly for in-flight host calls to flush.
        pool.close().await.unwrap();
        assert_eq!(host.lines(), vec!["first", "second", "third"]);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_in_flight_host_calls_enforce_aggregate_byte_budget() {
        struct GateHost {
            gate: Arc<Notify>,
            entered: Arc<Notify>,
            calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl PsHost for GateHost {
            async fn write_line(&self, _text: &str) {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                self.gate.notified().await;
            }
        }

        let gate = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let host = GateHost {
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
            calls: Arc::clone(&calls),
        };

        let t = MockTransport::new();
        t.push_incoming(pool_state_frame(1, RunspacePoolState::Opened));
        let raw = RunspacePoolBuilder::new()
            .max_runspaces(1)
            .receive_limits(ReceiveLimits::default().with_max_pipeline_size(2048))
            .host(Box::new(host))
            .open(t.clone())
            .await
            .unwrap();
        let rpid = raw.id();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("host").__with_forced_pid_for_test(p1))
            .await
            .unwrap();

        // Each call decodes to ~1300 bytes (< 2048 individually, > 2048 together):
        // first is spawned and parks on `gate`, second is rejected by aggregate budget!
        let big_body = |ci: i64| {
            to_clixml(&PsValue::Object(
                PsObject::new()
                    .with("ci", PsValue::I64(ci))
                    .with("mi", PsValue::I64(HostMethodId::WriteLine2.to_i64()))
                    .with("mp", PsValue::List(vec![PsValue::String("z".repeat(800))])),
            ))
        };
        t.push_incoming(pipeline_msg_frame(
            10,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            big_body(1),
        ));
        entered.notified().await;
        t.push_incoming(pipeline_msg_frame(
            11,
            MessageType::PipelineHostCall,
            rpid,
            p1,
            big_body(2),
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "second blocking host call must be rejected when aggregate budget is full"
        );

        gate.notify_waiters();
        t.push_incoming(pipeline_state_frame(12, rpid, p1, PipelineState::Completed));
        h1.collect().await.unwrap();
        pool.close().await.unwrap();
    }

    #[cfg(feature = "ssh")]
    #[tokio::test(start_paused = true)]
    async fn concurrent_out_of_proc_single_pipeline_message_limit_leaves_sibling_healthy() {
        use crate::out_of_proc::OutOfProcTransport;
        use crate::out_of_proc::fake::FakePwsh;

        let (fake, handle) = FakePwsh::new();
        handle.set_pipelines_run_forever(true);

        let raw = RunspacePoolBuilder::new()
            .min_runspaces(1)
            .max_runspaces(2)
            .receive_limits(ReceiveLimits::default().with_max_message_size(512))
            .open(OutOfProcTransport::new(fake))
            .await
            .unwrap();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let h1 = pool
            .start_pipeline(Pipeline::new("big").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let h2 = pool
            .start_pipeline(Pipeline::new("small").__with_forced_pid_for_test(p2))
            .await
            .unwrap();

        // p1 exceeds max_message_size (512 bytes): must fail ONLY p1 while p2 succeeds!
        handle.emit_pipeline_output(p1, PsValue::String("x".repeat(2000)));
        handle.emit_pipeline_output(p2, PsValue::String("p2-ok".into()));
        handle.emit_pipeline_state(p2, PipelineState::Completed);

        let (r1, r2) = tokio::join!(h1.collect(), h2.collect());
        assert!(matches!(r1, Err(PsrpError::Fragment(_))), "{r1:?}");
        let r2 = r2.unwrap();
        assert_eq!(r2.output, vec![PsValue::String("p2-ok".into())]);

        pool.close().await.unwrap();
        assert!(
            handle.violations().is_empty(),
            "FakePwsh violations: {:?}",
            handle.violations()
        );
    }

    #[cfg(feature = "ssh")]
    #[tokio::test(start_paused = true)]
    async fn concurrent_out_of_proc_multiple_pipelines_and_cancel_on_fake_pwsh() {
        use crate::out_of_proc::OutOfProcTransport;
        use crate::out_of_proc::fake::FakePwsh;

        let (fake, handle) = FakePwsh::new();
        handle.set_pipelines_run_forever(true);

        let raw = RunspacePoolBuilder::new()
            .min_runspaces(1)
            .max_runspaces(3)
            .open(OutOfProcTransport::new(fake))
            .await
            .unwrap();
        let pool = ConcurrentRunspacePool::new(raw).unwrap();

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let p3 = Uuid::new_v4();

        let h1 = pool
            .start_pipeline(Pipeline::new("one").__with_forced_pid_for_test(p1))
            .await
            .unwrap();
        let mut h2 = pool
            .start_pipeline(Pipeline::new("two").__with_forced_pid_for_test(p2))
            .await
            .unwrap();
        let h3 = pool
            .start_pipeline(Pipeline::new("three").__with_forced_pid_for_test(p3))
            .await
            .unwrap();

        // All 3 commands are simultaneously open on FakePwsh!
        let open = handle.open_pipelines();
        assert_eq!(open.len(), 3, "{open:?}");
        assert!(open.contains(&p1) && open.contains(&p2) && open.contains(&p3));

        // Interleave outputs across all 3 open OutOfProc commands.
        handle.emit_pipeline_output(p3, PsValue::String("p3-a".into()));
        handle.emit_pipeline_output(p1, PsValue::String("p1-a".into()));
        handle.emit_pipeline_output(p2, PsValue::String("p2-a".into()));
        handle.emit_pipeline_output(p1, PsValue::String("p1-b".into()));
        handle.emit_pipeline_output(p3, PsValue::String("p3-b".into()));

        // Read first event from p2, then cancel ONLY p2.
        let c2 = CancellationToken::new();
        assert_eq!(
            h2.next_event_with_cancel(&c2).await.unwrap(),
            Some(PipelineEvent::Output(PsValue::String("p2-a".into())))
        );
        c2.cancel();
        let err2 = h2.next_event_with_cancel(&c2).await.unwrap_err();
        assert!(matches!(err2, PsrpError::Cancelled), "{err2:?}");

        // Complete p3 and p1 in reverse order.
        handle.emit_pipeline_state(p3, PipelineState::Completed);
        handle.emit_pipeline_state(p1, PipelineState::Completed);
        let (r1, r3) = tokio::try_join!(h1.collect(), h3.collect()).unwrap();
        assert_eq!(
            r1.output,
            vec![
                PsValue::String("p1-a".into()),
                PsValue::String("p1-b".into())
            ]
        );
        assert_eq!(
            r3.output,
            vec![
                PsValue::String("p3-a".into()),
                PsValue::String("p3-b".into())
            ]
        );

        drop(h2);
        pool.close().await.unwrap();
        assert!(
            handle.violations().is_empty(),
            "FakePwsh recorded protocol violations: {:?}",
            handle.violations()
        );
    }
}
