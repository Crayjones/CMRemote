//! End-to-end PSRP tests against fixture byte streams.
//!
//! These exercise the full public API (`RunspacePool::open_with_transport`,
//! `run_script`, `Pipeline::run_all_streams`) without any network I/O, by
//! feeding pre-built PSRP messages into a test-only transport.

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

use psrp_rs::fragment::{Reassembler, encode_message};
use psrp_rs::message::{Destination, MessageType, PsrpMessage};
use psrp_rs::pipeline::PipelineState;
use psrp_rs::{
    Command, ConcurrentRunspacePool, Pipeline, PsObject, PsValue, PsrpTransport, RecvChunk, Result,
    RunspacePool, RunspacePoolBuilder, to_clixml,
};
use psrp_rs::{PsrpError, RunspacePoolState};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use uuid::Uuid;

type PipelineResponder = Box<dyn FnOnce(Uuid, Uuid) -> Vec<Vec<u8>> + Send>;

/// A transport backed by two in-memory queues.
#[derive(Clone, Default)]
pub struct VecTransport {
    pub inbox: Arc<Mutex<VecDeque<Vec<u8>>>>,
    pub outbox: Arc<Mutex<Vec<Vec<u8>>>>,
    pub closed: Arc<Mutex<bool>>,
    pub stopped: Arc<Mutex<bool>>,
    responders: Arc<Mutex<VecDeque<PipelineResponder>>>,
    concurrent_wait: Arc<AtomicBool>,
    inbox_notify: Arc<Notify>,
}

impl VecTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, bytes: Vec<u8>) {
        self.inbox.lock().unwrap().push_back(bytes);
        self.inbox_notify.notify_one();
    }

    pub fn push_front(&self, bytes: Vec<u8>) {
        self.inbox.lock().unwrap().push_front(bytes);
        self.inbox_notify.notify_one();
    }

    /// Queue a responder that produces server chunks once the client sends a
    /// `CreatePipeline` fragment, receiving the real `(rpid, pid)` off the wire.
    pub fn on_pipeline<F>(&self, respond: F)
    where
        F: FnOnce(Uuid, Uuid) -> Vec<Vec<u8>> + Send + 'static,
    {
        self.responders.lock().unwrap().push_back(Box::new(respond));
    }

    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.outbox.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl PsrpTransport for VecTransport {
    async fn send_fragment(&self, bytes: &[u8]) -> Result<()> {
        self.outbox.lock().unwrap().push(bytes.to_vec());
        Ok(())
    }

    async fn execute_pipeline(&mut self, fragment_bytes: &[u8], pipeline_id: Uuid) -> Result<()> {
        self.outbox.lock().unwrap().push(fragment_bytes.to_vec());
        let mut reassembler = Reassembler::new();
        let payloads = reassembler.feed(fragment_bytes)?;
        assert_eq!(
            payloads.len(),
            1,
            "expected a single CreatePipeline message"
        );
        let msg = PsrpMessage::decode(&payloads[0])?;
        assert_eq!(msg.message_type, MessageType::CreatePipeline);
        assert_eq!(msg.pid, pipeline_id);

        if let Some(respond) = self.responders.lock().unwrap().pop_front() {
            let mut inbox = self.inbox.lock().unwrap();
            for chunk in respond(msg.rpid, msg.pid) {
                inbox.push_back(chunk);
            }
            drop(inbox);
            self.inbox_notify.notify_waiters();
        }
        Ok(())
    }

    fn set_concurrent_mode(&mut self, enabled: bool) {
        self.concurrent_wait.store(enabled, Ordering::SeqCst);
        self.inbox_notify.notify_waiters();
    }

    async fn recv_next_chunk(&mut self) -> Result<RecvChunk> {
        loop {
            let notified = self.inbox_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(bytes) = self.inbox.lock().unwrap().pop_front() {
                return Ok(RecvChunk::Data {
                    pipeline_id: None,
                    bytes,
                });
            }
            if !self.concurrent_wait.load(Ordering::SeqCst) {
                return Err(PsrpError::Protocol("inbox empty".into()));
            }
            notified.await;
        }
    }

    async fn recv_chunk(&mut self) -> Result<Vec<u8>> {
        self.inbox
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| PsrpError::Protocol("inbox empty".into()))
    }

    async fn signal_stop(&self) -> Result<()> {
        *self.stopped.lock().unwrap() = true;
        Ok(())
    }

    async fn close_shell(&mut self) -> Result<()> {
        *self.closed.lock().unwrap() = true;
        Ok(())
    }
}

fn wire_msg(mt: MessageType, data: String) -> Vec<u8> {
    wire_msg_with(mt, data, Uuid::nil(), Uuid::nil())
}

fn wire_msg_with(mt: MessageType, data: String, rpid: Uuid, pid: Uuid) -> Vec<u8> {
    let msg = PsrpMessage {
        destination: Destination::Client,
        message_type: mt,
        rpid,
        pid,
        data,
    };
    msg.encode()
}

fn opened_state_message() -> Vec<u8> {
    let body = to_clixml(&PsValue::Object(PsObject::new().with(
        "RunspaceState",
        PsValue::I32(RunspacePoolState::Opened as i32),
    )));
    wire_msg(MessageType::RunspacePoolState, body)
}

fn pipeline_state_message(state: PipelineState, rpid: Uuid, pid: Uuid) -> Vec<u8> {
    let body = to_clixml(&PsValue::Object(
        PsObject::new().with("PipelineState", PsValue::I32(state as i32)),
    ));
    wire_msg_with(MessageType::PipelineState, body, rpid, pid)
}

#[tokio::test]
async fn open_pool_and_run_script() {
    let transport = VecTransport::new();
    // Open handshake first; pipeline responses are generated from the real
    // `(rpid, pid)` read out of the `CreatePipeline` fragment.
    transport.push(encode_message(1, &opened_state_message()));
    let mut pool = RunspacePool::open_with_transport(transport.clone())
        .await
        .unwrap();
    assert_eq!(pool.state(), RunspacePoolState::Opened);
    let expected_rpid = pool.id();
    transport.on_pipeline(move |rpid, pid| {
        assert_eq!(rpid, expected_rpid);
        assert_ne!(pid, Uuid::nil());
        vec![
            encode_message(
                10,
                &wire_msg_with(
                    MessageType::PipelineOutput,
                    "<S>hello</S>".into(),
                    rpid,
                    pid,
                ),
            ),
            encode_message(
                11,
                &wire_msg_with(
                    MessageType::PipelineOutput,
                    "<I32>42</I32>".into(),
                    rpid,
                    pid,
                ),
            ),
            encode_message(
                12,
                &pipeline_state_message(PipelineState::Completed, rpid, pid),
            ),
        ]
    });
    let out = Pipeline::new("whatever").run(&mut pool).await.unwrap();
    assert_eq!(out, vec![PsValue::String("hello".into()), PsValue::I32(42)]);
    pool.close().await.unwrap();
    assert!(*transport.closed.lock().unwrap());
    assert!(
        !transport.sent().is_empty(),
        "no messages sent by the transport"
    );
}

#[tokio::test]
async fn pipeline_with_command_builder() {
    let transport = VecTransport::new();
    transport.push(encode_message(1, &opened_state_message()));
    let mut pool = RunspacePool::open_with_transport(transport.clone())
        .await
        .unwrap();
    let expected_rpid = pool.id();
    transport.on_pipeline(move |rpid, pid| {
        assert_eq!(rpid, expected_rpid);
        assert_ne!(pid, Uuid::nil());
        vec![
            encode_message(
                2,
                &wire_msg_with(
                    MessageType::PipelineOutput,
                    to_clixml(&PsValue::Object(
                        PsObject::new()
                            .with("Name", PsValue::String("svchost".into()))
                            .with("Id", PsValue::I32(1234)),
                    )),
                    rpid,
                    pid,
                ),
            ),
            encode_message(
                3,
                &pipeline_state_message(PipelineState::Completed, rpid, pid),
            ),
        ]
    });

    let pipeline = Pipeline::empty()
        .add_command(
            Command::new("Get-Process").with_parameter("Name", PsValue::String("svchost".into())),
        )
        .add_command(Command::new("Select-Object").with_parameter("First", PsValue::I32(1)));

    let result = pipeline.run_all_streams(&mut pool).await.unwrap();
    assert_eq!(result.state, PipelineState::Completed);
    assert_eq!(result.output.len(), 1);
    let props = result.output[0].properties().unwrap();
    assert_eq!(props.get("Name").and_then(PsValue::as_str), Some("svchost"));
    assert_eq!(props.get("Id").and_then(PsValue::as_i32), Some(1234));

    pool.close().await.unwrap();
}

#[tokio::test]
async fn handshake_sends_expected_messages() {
    let transport = VecTransport::new();
    transport.push(encode_message(1, &opened_state_message()));
    let pool = RunspacePool::open_with_transport(transport.clone())
        .await
        .unwrap();
    // We must have sent exactly two fragments: SessionCapability + InitRunspacePool.
    assert_eq!(transport.sent().len(), 2);
    pool.close().await.unwrap();
    // MS-PSRP closes a runspace pool at the transport layer (no CloseRunspacePool message).
    assert_eq!(transport.sent().len(), 2);
    assert!(*transport.closed.lock().unwrap());
}

#[tokio::test]
async fn concurrent_runspace_pool_runs_two_pipelines_interleaved() {
    let transport = VecTransport::new();
    transport.push(encode_message(1, &opened_state_message()));
    let pool = RunspacePoolBuilder::new()
        .min_runspaces(1)
        .max_runspaces(2)
        .open(transport.clone())
        .await
        .unwrap();

    transport.on_pipeline(|rpid, pid| {
        vec![
            encode_message(
                10,
                &wire_msg_with(
                    MessageType::PipelineOutput,
                    "<S>first</S>".into(),
                    rpid,
                    pid,
                ),
            ),
            encode_message(
                11,
                &pipeline_state_message(PipelineState::Completed, rpid, pid),
            ),
        ]
    });
    transport.on_pipeline(|rpid, pid| {
        vec![
            encode_message(
                20,
                &wire_msg_with(
                    MessageType::PipelineOutput,
                    "<S>second</S>".into(),
                    rpid,
                    pid,
                ),
            ),
            encode_message(
                21,
                &pipeline_state_message(PipelineState::Completed, rpid, pid),
            ),
        ]
    });

    let concurrent = ConcurrentRunspacePool::new(pool).unwrap();
    let (a, b) =
        tokio::try_join!(concurrent.run_script("one"), concurrent.run_script("two"),).unwrap();
    let mut got = vec![
        a[0].as_str().unwrap().to_string(),
        b[0].as_str().unwrap().to_string(),
    ];
    got.sort();
    assert_eq!(got, vec!["first", "second"]);

    concurrent.close().await.unwrap();
    assert!(*transport.closed.lock().unwrap());
}

#[test]
fn clixml_graph_preserves_shared_refs_and_cycles_through_public_api() {
    use psrp_rs::{ClixmlGraph, GraphObject, GraphValue, parse_clixml_graph, to_clixml_graph};

    let mut graph = ClixmlGraph::new();
    let shared = graph.add_object(
        GraphObject::new()
            .with_type_names(["Demo.Item", "System.Object"])
            .with("Name", "shared"),
    );
    let container = graph.add_object(
        GraphObject::new()
            .with("Left", shared)
            .with("Right", shared),
    );
    graph
        .get_mut(shared)
        .unwrap()
        .properties
        .insert("Owner".into(), GraphValue::Ref(container));
    graph.add_root(container);

    assert!(graph.has_shared_refs());
    assert!(graph.has_cycles());

    let xml = to_clixml_graph(&graph);
    assert!(xml.contains(r#"<Ref N="Right" RefId="1"/>"#), "{xml}");
    assert!(xml.contains(r#"<Ref N="Owner" RefId="0"/>"#), "{xml}");

    let decoded = parse_clixml_graph(&xml).unwrap();
    assert!(decoded.has_shared_refs());
    assert!(decoded.has_cycles());
    let root_id = decoded.roots()[0].as_ref().unwrap();
    let root_obj = decoded.get(root_id).unwrap();
    let left = root_obj.get("Left").and_then(GraphValue::as_ref).unwrap();
    let right = root_obj.get("Right").and_then(GraphValue::as_ref).unwrap();
    assert_eq!(left, right);
    let shared_obj = decoded.get(left).unwrap();
    assert_eq!(
        shared_obj.get("Name").and_then(GraphValue::as_str),
        Some("shared")
    );
    assert_eq!(shared_obj.type_names, ["Demo.Item", "System.Object"]);
    assert_eq!(
        shared_obj.get("Owner").and_then(GraphValue::as_ref),
        Some(root_id)
    );
    // Re-encoding the decoded graph reaches an exact fixed point.
    let reencoded = to_clixml_graph(&decoded);
    assert_eq!(reencoded, xml);
    assert_eq!(parse_clixml_graph(&reencoded).unwrap(), decoded);
}

/// Live integration test against a real Windows host. Gated by env vars
/// so it never runs in CI by default.
#[tokio::test]
#[ignore = "requires a live Windows host; enable with PSRP_INTEGRATION_HOST"]
async fn live_run_get_date() {
    let host = match std::env::var("PSRP_INTEGRATION_HOST") {
        Ok(h) => h,
        Err(_) => return,
    };
    let user = std::env::var("PSRP_INTEGRATION_USER").expect("PSRP_INTEGRATION_USER");
    let pass = std::env::var("PSRP_INTEGRATION_PASS").expect("PSRP_INTEGRATION_PASS");
    let port: u16 = std::env::var("PSRP_INTEGRATION_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(5985);

    let client = psrp_rs::WinrmClient::new(
        // Plain HTTP: the Vagrant box only has the stock 5985 listener.
        // `WinrmConfig::default()` is HTTPS since winrm-rs 2.
        psrp_rs::WinrmConfig {
            auth_method: psrp_rs::AuthMethod::Ntlm,
            port: Some(port),
            ..psrp_rs::WinrmConfig::http()
        },
        psrp_rs::WinrmCredentials::new(user, pass, ""),
    )
    .unwrap();
    let (rpid, creation) =
        RunspacePool::<psrp_rs::WinrmPsrpTransport<'_>>::build_creation_fragments(1, 1).unwrap();
    let transport = psrp_rs::WinrmPsrpTransport::open(&client, &host, &creation)
        .await
        .unwrap();
    let mut pool = RunspacePool::open_from_transport(transport, rpid, 1, 1)
        .await
        .unwrap();
    let out = pool.run_script("Get-Date").await.unwrap();
    println!("live output: {out:?}");
    pool.close().await.unwrap();
}
