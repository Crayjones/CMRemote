//! Synchronous wrapper around the async API.
//!
//! A single global `current_thread` Tokio runtime is created on demand inside
//! a [`OnceLock`] and reused across calls. Suitable for command-line tools or
//! synchronous contexts where driving an async runtime manually is
//! inconvenient. Note that concurrent calls from multiple OS threads contend
//! on that shared runtime (unlike `reqwest::blocking`, no dedicated worker
//! thread is spawned).
//!
//! # Panics
//!
//! Every function in this module calls `tokio::runtime::Runtime::block_on` on
//! the current thread. Calling any of them from inside an active Tokio runtime
//! (such as a `#[tokio::main]` function or a `tokio::spawn` task) will **panic**
//! because Tokio forbids nested `block_on` calls. Inside async code, use
//! [`RunspacePool`] and [`Pipeline`] directly, or offload to
//! `tokio::task::spawn_blocking`.

use std::sync::OnceLock;

use tokio::runtime::Runtime;
use winrm_rs::WinrmClient;

use crate::clixml::PsValue;
use crate::error::{PsrpError, Result};
use crate::pipeline::{Pipeline, PipelineResult};
use crate::runspace::{ReceiveLimits, RunspacePool, RunspacePoolBuilder};
use crate::transport::{PsrpTransport, WinrmPsrpTransport};

fn runtime() -> Result<&'static Runtime> {
    static RT: OnceLock<Runtime> = OnceLock::new();
    if let Some(rt) = RT.get() {
        return Ok(rt);
    }
    // Only a built runtime is cached. A failed build (threads or file
    // descriptors exhausted) is returned, and the next call tries again, as
    // it did when the failure was a panic that left the cell empty.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            PsrpError::protocol(format!("failed to build the blocking Tokio runtime: {e}"))
        })?;
    // Two first calls may race: the runtime that loses is dropped unused.
    let _ = RT.set(rt);
    RT.get()
        .ok_or_else(|| PsrpError::protocol("the blocking Tokio runtime was not stored"))
}

fn run_on_runtime<R>(fut: impl Future<Output = Result<R>>) -> Result<R> {
    runtime()?.block_on(fut)
}

async fn run_script_on_pool<T: PsrpTransport>(
    mut pool: RunspacePool<T>,
    script: &str,
) -> Result<Vec<PsValue>> {
    let result = pool.run_script(script).await;
    let _ = pool.close().await;
    result
}

async fn run_pipeline_on_pool<T: PsrpTransport>(
    mut pool: RunspacePool<T>,
    pipeline: Pipeline,
) -> Result<PipelineResult> {
    let result = pipeline.run_all_streams(&mut pool).await;
    let _ = pool.close().await;
    result
}

/// Run a single PowerShell script against `host` via a freshly-opened pool.
///
/// `host` is bare, as in [`WinrmPsrpTransport::open`]. The pool is closed
/// cleanly before returning.
///
/// # Panics
///
/// Panics if called from inside an active Tokio runtime (see module docs).
pub fn run_script(client: &WinrmClient, host: &str, script: &str) -> Result<Vec<PsValue>> {
    run_on_runtime(async move {
        let pool = RunspacePool::open_winrm(client, host).await?;
        run_script_on_pool(pool, script).await
    })
}

/// Run a pre-built [`Pipeline`] against `host` via a freshly-opened pool,
/// returning every stream. `host` is bare, as in
/// [`WinrmPsrpTransport::open`].
///
/// # Panics
///
/// Panics if called from inside an active Tokio runtime (see module docs).
pub fn run_pipeline(
    client: &WinrmClient,
    host: &str,
    pipeline: Pipeline,
) -> Result<PipelineResult> {
    run_on_runtime(async move {
        let pool = RunspacePool::open_winrm(client, host).await?;
        run_pipeline_on_pool(pool, pipeline).await
    })
}

/// Run a PowerShell script over SSH. The pool is opened and closed
/// within the call.
///
/// # Panics
///
/// Panics if called from inside an active Tokio runtime (see module docs).
#[cfg(feature = "ssh")]
pub fn run_script_ssh(config: crate::ssh::SshConfig, script: &str) -> Result<Vec<PsValue>> {
    run_on_runtime(async move {
        let pool = RunspacePool::open_ssh(config).await?;
        run_script_on_pool(pool, script).await
    })
}

/// Reusable synchronous wrapper around a persistent [`RunspacePool`].
///
/// Unlike the one-shot functions [`run_script`] and [`run_pipeline`], a
/// `BlockingRunspacePool` keeps the remote PowerShell host alive across
/// multiple scripts and pipelines, avoiding repeated handshakes and preserving
/// session state (variables, imported modules) between calls.
///
/// Call [`close`](Self::close) when finished to tear down the remote shell
/// cleanly.
///
/// # Panics
///
/// Every method that performs I/O calls `block_on` on the shared blocking
/// runtime and panics if invoked from inside an active Tokio runtime (see
/// module docs).
pub struct BlockingRunspacePool<T: PsrpTransport> {
    pool: RunspacePool<T>,
}

impl<T: PsrpTransport> std::fmt::Debug for BlockingRunspacePool<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingRunspacePool")
            .field("pool", &self.pool)
            .finish()
    }
}

impl<'c> BlockingRunspacePool<WinrmPsrpTransport<'c>> {
    /// Open a persistent WinRM runspace pool with default `[1, 1]` bounds.
    pub fn open_winrm(client: &'c WinrmClient, host: &str) -> Result<Self> {
        Self::open_winrm_with_builder(RunspacePoolBuilder::new(), client, host)
    }

    /// Open a persistent WinRM runspace pool using a custom
    /// [`RunspacePoolBuilder`].
    pub fn open_winrm_with_builder(
        builder: RunspacePoolBuilder,
        client: &'c WinrmClient,
        host: &str,
    ) -> Result<Self> {
        let pool = run_on_runtime(builder.open_winrm(client, host))?;
        Ok(Self { pool })
    }
}

#[cfg(feature = "ssh")]
impl BlockingRunspacePool<crate::ssh::SshPsrpTransport> {
    /// Open a persistent SSH runspace pool with default `[1, 1]` bounds.
    pub fn open_ssh(config: crate::ssh::SshConfig) -> Result<Self> {
        Self::open_ssh_with_builder(RunspacePoolBuilder::new(), config)
    }

    /// Open a persistent SSH runspace pool using a custom
    /// [`RunspacePoolBuilder`].
    pub fn open_ssh_with_builder(
        builder: RunspacePoolBuilder,
        config: crate::ssh::SshConfig,
    ) -> Result<Self> {
        let pool = run_on_runtime(builder.open_ssh(config))?;
        Ok(Self { pool })
    }
}

impl<T: PsrpTransport> BlockingRunspacePool<T> {
    /// Open a persistent blocking pool over an already-connected transport.
    pub fn open_with_transport(transport: T) -> Result<Self> {
        Self::open_with_builder(RunspacePoolBuilder::new(), transport)
    }

    /// Open a persistent blocking pool over an already-connected transport
    /// using a custom [`RunspacePoolBuilder`].
    pub fn open_with_builder(builder: RunspacePoolBuilder, transport: T) -> Result<Self> {
        let pool = run_on_runtime(builder.open(transport))?;
        Ok(Self { pool })
    }

    /// Execute a PowerShell script and return its `Output` stream.
    pub fn run_script(&mut self, script: &str) -> Result<Vec<PsValue>> {
        run_on_runtime(self.pool.run_script(script))
    }

    /// Execute a pre-built [`Pipeline`] and return every stream.
    pub fn run_pipeline(&mut self, pipeline: Pipeline) -> Result<PipelineResult> {
        run_on_runtime(pipeline.run_all_streams(&mut self.pool))
    }

    /// Current [`ReceiveLimits`] on the underlying pool.
    #[must_use]
    pub fn receive_limits(&self) -> ReceiveLimits {
        self.pool.receive_limits()
    }

    /// Update [`ReceiveLimits`] on the underlying pool.
    pub fn set_receive_limits(&mut self, limits: ReceiveLimits) {
        self.pool.set_receive_limits(limits);
    }

    /// Close the remote runspace pool and tear down the transport.
    pub fn close(self) -> Result<()> {
        run_on_runtime(self.pool.close())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use uuid::Uuid;

    use super::*;
    use crate::clixml::{PsObject, to_clixml};
    use crate::fragment::{Reassembler, encode_message};
    use crate::message::{Destination, MessageType, PsrpMessage};
    use crate::pipeline::PipelineState;
    use crate::runspace::RunspacePoolState;
    use crate::transport::mock::MockTransport;

    fn runspace_state_frame(oid: u64, state: RunspacePoolState) -> Vec<u8> {
        let body = to_clixml(&PsValue::Object(
            PsObject::new().with("RunspaceState", PsValue::I32(state as i32)),
        ));
        encode_message(
            oid,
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

    fn pipeline_frame(oid: u64, mt: MessageType, rpid: Uuid, pid: Uuid, data: String) -> Vec<u8> {
        encode_message(
            oid,
            &PsrpMessage {
                destination: Destination::Client,
                message_type: mt,
                rpid,
                pid,
                data,
            }
            .encode(),
        )
    }

    fn pipeline_state_body(state: PipelineState) -> String {
        to_clixml(&PsValue::Object(
            PsObject::new().with("PipelineState", PsValue::I32(state as i32)),
        ))
    }

    /// Minimal in-memory transport that captures the RPID/PID of each
    /// `CreatePipeline` fragment and answers with canned output + completion.
    #[derive(Clone, Default)]
    struct AutoReplyTransport {
        inbox: Arc<Mutex<VecDeque<Vec<u8>>>>,
        closed: Arc<Mutex<bool>>,
        reply_output: Arc<Mutex<Vec<String>>>,
        reply_state: Arc<Mutex<PipelineState>>,
    }

    impl AutoReplyTransport {
        fn answering(output: Vec<String>, state: PipelineState) -> Self {
            let t = Self {
                inbox: Arc::new(Mutex::new(VecDeque::new())),
                closed: Arc::new(Mutex::new(false)),
                reply_output: Arc::new(Mutex::new(output)),
                reply_state: Arc::new(Mutex::new(state)),
            };
            t.inbox
                .lock()
                .unwrap()
                .push_back(runspace_state_frame(1, RunspacePoolState::Opened));
            t
        }
    }

    #[async_trait]
    impl PsrpTransport for AutoReplyTransport {
        async fn send_fragment(&self, _bytes: &[u8]) -> Result<()> {
            Ok(())
        }

        async fn execute_pipeline(
            &mut self,
            fragment_bytes: &[u8],
            pipeline_id: Uuid,
        ) -> Result<()> {
            let mut reassembler = Reassembler::new();
            let payload = reassembler
                .feed(fragment_bytes)
                .unwrap()
                .pop()
                .expect("complete CreatePipeline message");
            let msg = PsrpMessage::decode(&payload).unwrap();
            let mut inbox = self.inbox.lock().unwrap();
            let mut oid = 10u64;
            let items = self.reply_output.lock().unwrap().clone();
            for item in items {
                inbox.push_back(pipeline_frame(
                    oid,
                    MessageType::PipelineOutput,
                    msg.rpid,
                    pipeline_id,
                    item,
                ));
                oid += 1;
            }
            let state = *self.reply_state.lock().unwrap();
            inbox.push_back(pipeline_frame(
                oid,
                MessageType::PipelineState,
                msg.rpid,
                pipeline_id,
                pipeline_state_body(state),
            ));
            Ok(())
        }

        async fn recv_chunk(&mut self) -> Result<Vec<u8>> {
            self.inbox
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| PsrpError::protocol("auto-reply inbox empty"))
        }

        async fn signal_stop(&self) -> Result<()> {
            Ok(())
        }

        async fn close_shell(&mut self) -> Result<()> {
            *self.closed.lock().unwrap() = true;
            Ok(())
        }
    }

    #[test]
    fn runtime_is_reusable() {
        // Touch the runtime twice to exercise the OnceLock fast path.
        let rt1 = std::ptr::from_ref(runtime().unwrap());
        let rt2 = std::ptr::from_ref(runtime().unwrap());
        assert_eq!(rt1, rt2);
        runtime().unwrap().block_on(async { 1 + 1 });
    }

    #[test]
    fn blocking_run_script_collects_output_and_closes_pool() {
        let t = AutoReplyTransport::answering(
            vec!["<I32>42</I32>".into(), "<S>ok</S>".into()],
            PipelineState::Completed,
        );
        let values = run_on_runtime({
            let t = t.clone();
            async move {
                let pool = RunspacePool::open_with_transport(t).await?;
                run_script_on_pool(pool, "42; 'ok'").await
            }
        })
        .unwrap();
        assert_eq!(values, vec![PsValue::I32(42), PsValue::String("ok".into())]);
        assert!(*t.closed.lock().unwrap());
    }

    #[test]
    fn blocking_run_pipeline_collects_streams_and_closes_pool() {
        let t = MockTransport::new();
        t.push_incoming(runspace_state_frame(1, RunspacePoolState::Opened));
        let pid = Uuid::new_v4();

        let result = run_on_runtime({
            let t = t.clone();
            async move {
                let pool = RunspacePool::open_with_transport(t.clone()).await?;
                let rpid = pool.id();
                t.push_incoming(pipeline_frame(
                    10,
                    MessageType::PipelineOutput,
                    rpid,
                    pid,
                    "<S>out</S>".into(),
                ));
                t.push_incoming(pipeline_frame(
                    11,
                    MessageType::WarningRecord,
                    rpid,
                    pid,
                    "<S>careful</S>".into(),
                ));
                t.push_incoming(pipeline_frame(
                    12,
                    MessageType::PipelineState,
                    rpid,
                    pid,
                    pipeline_state_body(PipelineState::Completed),
                ));
                let pipeline =
                    Pipeline::new("Write-Warning 'careful'; 'out'").__with_forced_pid_for_test(pid);
                run_pipeline_on_pool(pool, pipeline).await
            }
        })
        .unwrap();

        assert_eq!(result.state, PipelineState::Completed);
        assert_eq!(result.output, vec![PsValue::String("out".into())]);
        assert_eq!(result.warnings, vec![PsValue::String("careful".into())]);
        assert!(*t.closed.lock().unwrap());
    }

    #[test]
    fn blocking_propagates_pipeline_and_open_errors_and_closes_pool() {
        // Pipeline failure still closes the pool before surfacing the error.
        let t = AutoReplyTransport::answering(Vec::new(), PipelineState::Failed);
        let err = run_on_runtime({
            let t = t.clone();
            async move {
                let pool = RunspacePool::open_with_transport(t).await?;
                run_script_on_pool(pool, "throw 'boom'").await
            }
        })
        .unwrap_err();
        assert!(matches!(err, PsrpError::PipelineFailed(_)), "{err:?}");
        assert!(*t.closed.lock().unwrap());

        // Handshake failure propagates and tears down the transport shell.
        let t = MockTransport::new();
        t.push_incoming(runspace_state_frame(1, RunspacePoolState::Broken));
        let err = run_on_runtime({
            let t = t.clone();
            async move {
                let pool = RunspacePool::open_with_transport(t).await?;
                run_script_on_pool(pool, "hostname").await
            }
        })
        .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(*t.closed.lock().unwrap());
    }

    #[test]
    fn blocking_inside_active_tokio_runtime_panics() {
        // Run on a separate OS thread so the nested-runtime panic cannot affect
        // any other test thread.
        let panicked = std::thread::spawn(|| {
            let outer = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            outer.block_on(async {
                std::panic::catch_unwind(|| {
                    let _ = run_on_runtime(async { Ok(()) });
                })
                .is_err()
            })
        })
        .join()
        .unwrap();
        assert!(panicked);
    }

    #[test]
    fn blocking_runspace_pool_reuses_session_and_closes() {
        let t =
            AutoReplyTransport::answering(vec!["<I32>10</I32>".into()], PipelineState::Completed);
        let mut pool = BlockingRunspacePool::open_with_builder(
            RunspacePoolBuilder::new()
                .receive_limits(ReceiveLimits::default().with_max_message_size(1024 * 1024)),
            t.clone(),
        )
        .unwrap();
        assert!(format!("{pool:?}").contains("BlockingRunspacePool"));
        assert_eq!(pool.receive_limits().max_message_size(), 1024 * 1024);

        let first = pool.run_script("10").unwrap();
        assert_eq!(first, vec![PsValue::I32(10)]);
        assert!(!*t.closed.lock().unwrap(), "pool stays open between calls");

        pool.set_receive_limits(ReceiveLimits::default().with_max_message_size(2 * 1024 * 1024));
        assert_eq!(pool.receive_limits().max_message_size(), 2 * 1024 * 1024);

        let second = pool.run_pipeline(Pipeline::new("10")).unwrap();
        assert_eq!(second.state, PipelineState::Completed);
        assert_eq!(second.output, vec![PsValue::I32(10)]);
        assert!(!*t.closed.lock().unwrap());

        pool.close().unwrap();
        assert!(*t.closed.lock().unwrap());
    }

    #[test]
    fn blocking_runspace_pool_open_with_transport_works() {
        let t = AutoReplyTransport::answering(vec!["<S>ok</S>".into()], PipelineState::Completed);
        let mut pool = BlockingRunspacePool::open_with_transport(t.clone()).unwrap();
        assert_eq!(
            pool.run_script("'ok'").unwrap(),
            vec![PsValue::String("ok".into())]
        );
        pool.close().unwrap();
        assert!(*t.closed.lock().unwrap());
    }
}
