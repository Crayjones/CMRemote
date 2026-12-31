//! OutOfProc session engine: one request in flight, and its acknowledgement
//! read before anything else is written.
//!
//! [`OutOfProcSession`] turns the transport operations (send PSRP fragment
//! bytes, receive, stop the pipeline, close) into the request / `*Ack`
//! exchanges `pwsh -sshs` expects, over any [`Pipe`]. Every `<Data>` the
//! server sends while a request waits for its acknowledgement is kept for
//! [`OutOfProcSession::recv`].
//!
//! Cancellation. [`Pipe::read`] is cancel-safe and the chunk it returns is
//! processed without any `.await`, so a future dropped at any point loses no
//! received byte. A request dropped after its line was written leaves its
//! acknowledgement awaited: the next operation reads it before deciding
//! anything, and the command state only changes when an acknowledgement is
//! read, so it always matches what the server confirmed.
//!
//! A request dropped *while* its line is being written may have put a prefix
//! of the line on the wire, which would corrupt the next line and kill
//! `pwsh`. The session then fails closed: the next operation breaks it ("a
//! request was abandoned while its line was being written") and writes
//! nothing. A send of more than [`MAX_DATA_PAYLOAD`] bytes (several `<Data>`
//! lines) dropped before its last line was acknowledged may leave part of a
//! PSRP fragment in `pwsh`'s byte-level reassembler, which would then read
//! every later byte at a shifted offset: the next operation likewise breaks
//! the session ("a send was abandoned between two Data lines") and writes
//! nothing.
//!
//! Every wait for an acknowledgement is bounded by the session's
//! acknowledgement timeout ([`ACK_TIMEOUT`] unless configured); expiry,
//! end of stream, a server error line or a malformed line break the session
//! for good. Every later request then fails at once with the same reason,
//! without writing anything.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use super::packet::{LineSplitter, MAX_DATA_PAYLOAD, Packet, Stream, parse_line};
use crate::error::{PsrpError, Result};
use crate::fragment::FRAGMENT_HEADER_LEN;

const FLAG_START: u8 = 0x01;
const FLAG_END: u8 = 0x02;

/// Bound on every request: writing its line, then waiting for its
/// acknowledgement. PowerShell's own client waits 60 s for `SignalAck` and
/// for the session `CloseAck`.
pub(crate) const ACK_TIMEOUT: Duration = Duration::from_secs(60);

/// Received `<Data>` bytes not yet taken by [`OutOfProcSession::recv`],
/// [`QUEUE_ENTRY_OVERHEAD`] included, beyond which the session is broken.
pub(crate) const MAX_QUEUED_BYTES: usize = 64 << 20;

/// What one queued payload costs beyond its bytes: its `Vec` header in the
/// queue and its heap allocation. Without it, a flood of one-byte `<Data>`
/// lines would let [`MAX_QUEUED_BYTES`] of payload mean gigabytes of heap.
const QUEUE_ENTRY_OVERHEAD: usize = 64;

/// Why the session breaks when a request was dropped in the middle of [`Pipe::write`].
const ABANDONED_WRITE: &str = "a request was abandoned while its line was being written";

/// Why the session breaks when a send was dropped before the last `<Data>`
/// line of its payload.
const ABANDONED_PAYLOAD: &str = "a send was abandoned between two Data lines";

/// The byte channel to a `pwsh -sshs` process: its stdin and its stdout.
#[async_trait]
pub(crate) trait Pipe: Send {
    /// Writes every byte to the remote stdin.
    ///
    /// Need not be cancel-safe. The future may be dropped mid-way, when the
    /// caller's operation is cancelled, possibly after part of the bytes
    /// went out. The session then never writes again (it breaks itself), so
    /// the pipe need not resume nor roll back a partial write; it must only
    /// tolerate being dropped at any await point, and still be torn down
    /// afterwards.
    async fn write(&mut self, bytes: &[u8]) -> Result<()>;
    /// Next non-empty chunk of remote stdout; `Err` once the remote end is
    /// gone. Must be cancel-safe: dropping the future loses no byte.
    async fn read(&mut self) -> Result<Vec<u8>>;
}

/// The client side of one OutOfProc session, that is one runspace pool.
pub(crate) struct OutOfProcSession<P: Pipe> {
    /// The channel to `pwsh`.
    pipe: P,
    /// Cuts the server's stdout into lines.
    lines: LineSplitter,
    /// `<Data>` payloads received and not yet handed out by `recv`, each a
    /// complete PSRP fragment framed per `PSGuid` alongside its originating
    /// pipeline id (`None` for the pool stream `Uuid::nil()`).
    inbound: VecDeque<(Option<Uuid>, Vec<u8>)>,
    /// Per-`PSGuid` buffer of bytes that have not yet completed a 21-byte-header
    /// PSRP fragment, preventing mid-fragment interleaving across `PSGuid`s.
    partial_fragments: HashMap<Uuid, Vec<u8>>,
    /// Active multi-fragment `(PSGuid, server_object_id) -> local_object_id`
    /// mapping so concurrent multi-fragment messages on different `PSGuid`s
    /// cannot collide on `ObjectId` in the shared downstream `Reassembler`.
    object_ids: HashMap<(Uuid, u64), u64>,
    /// Next local `ObjectId` handed to the downstream `Reassembler`.
    next_object_id: u64,
    /// What `inbound`, `partial_fragments` and `object_ids` cost together:
    /// buffered bytes plus [`QUEUE_ENTRY_OVERHEAD`] per entry.
    inbound_bytes: usize,
    /// Limit on `inbound_bytes`: [`MAX_QUEUED_BYTES`] outside tests.
    max_queued_bytes: usize,
    /// Bound on every request, [`ACK_TIMEOUT`] unless configured.
    ack_timeout: Duration,
    /// The acknowledgement the request in flight waits for.
    awaiting: Option<Packet>,
    /// Set for the duration of [`Pipe::write`]: still set afterwards means
    /// the write was abandoned, maybe with part of the line sent. Implies
    /// `awaiting`, which only a `pump` (which checks this first) clears.
    write_in_progress: bool,
    /// Set while a payload of several `<Data>` lines is being sent: still
    /// set when the next operation starts means the send was dropped with
    /// part of a PSRP fragment on the server.
    payload_in_progress: bool,
    /// Pipelines whose `<Command>` was acknowledged and not yet closed,
    /// in opening order.
    open_commands: Vec<Uuid>,
    /// When `true`, multiple commands may stay open simultaneously and the
    /// caller closes each explicitly via [`Self::close_command`]. When `false`
    /// (sequential mode), sending on a new pipeline closes any previously open
    /// command first.
    concurrent: bool,
    /// Why the session is unusable, once it is.
    broken: Option<String>,
}

impl<P: Pipe> OutOfProcSession<P> {
    pub(crate) fn new(pipe: P) -> Self {
        Self {
            pipe,
            lines: LineSplitter::new(),
            inbound: VecDeque::new(),
            partial_fragments: HashMap::new(),
            object_ids: HashMap::new(),
            next_object_id: 1,
            inbound_bytes: 0,
            max_queued_bytes: MAX_QUEUED_BYTES,
            ack_timeout: ACK_TIMEOUT,
            awaiting: None,
            write_in_progress: false,
            payload_in_progress: false,
            open_commands: Vec::new(),
            concurrent: false,
            broken: None,
        }
    }

    pub(crate) fn set_concurrent_mode(&mut self, enabled: bool) {
        self.concurrent = enabled;
    }

    pub(crate) fn is_concurrent(&self) -> bool {
        self.concurrent
    }

    pub(crate) fn is_command_open(&self, pid: Uuid) -> bool {
        self.open_commands.contains(&pid)
    }

    /// Bound every request by `timeout` instead of [`ACK_TIMEOUT`].
    pub(crate) fn with_ack_timeout(mut self, timeout: Duration) -> Self {
        self.ack_timeout = timeout;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_max_queued_bytes(mut self, n: usize) -> Self {
        self.max_queued_bytes = n;
        self
    }

    /// Sends PSRP fragment bytes to the pool (`Uuid::nil()`) or to pipeline `guid`.
    ///
    /// A pipeline other than the open one first closes the open one, then
    /// opens its own `<Command>`. The bytes go out in `<Data>` lines of at
    /// most [`MAX_DATA_PAYLOAD`] bytes, each acknowledged before the next.
    /// An empty payload writes nothing.
    pub(crate) async fn send(&mut self, guid: Uuid, payload: &[u8]) -> Result<()> {
        if payload.is_empty() {
            return Ok(());
        }
        self.ready()?;
        if !guid.is_nil() {
            // A request dropped mid-flight may have opened or closed a
            // command: read its acknowledgement before looking.
            self.settle_bounded().await?;
            if !self.open_commands.contains(&guid) {
                if !self.concurrent {
                    while let Some(prev) = self.open_commands.last().copied() {
                        self.request(Packet::Close(prev), Packet::CloseAck(prev))
                            .await?;
                    }
                }
                self.request(Packet::Command(guid), Packet::CommandAck(guid))
                    .await?;
            }
        }
        // pwsh reassembles PSRP fragments byte by byte across `<Data>`
        // lines: a payload cut short would shift every later byte.
        self.payload_in_progress = payload.len() > MAX_DATA_PAYLOAD;
        for chunk in payload.chunks(MAX_DATA_PAYLOAD) {
            let data = Packet::Data {
                stream: Stream::Default,
                guid,
                payload: chunk.to_vec(),
            };
            self.request(data, Packet::DataAck(guid)).await?;
        }
        self.payload_in_progress = false;
        Ok(())
    }

    /// The next `<Data>` payload from the server, in arrival order; never empty.
    ///
    /// What is already queued is handed out even after the session broke, so
    /// that the pool can still see a terminal state; then comes the error.
    /// That includes the `<Data>` queued by the very chunk that broke it.
    pub(crate) async fn recv(&mut self) -> Result<Vec<u8>> {
        self.recv_with_guid().await.map(|(_, payload)| payload)
    }

    /// Like [`Self::recv`], also returning the originating pipeline UUID
    /// (`None` for `Uuid::nil()` pool-level `<Data>` lines).
    pub(crate) async fn recv_with_guid(&mut self) -> Result<(Option<Uuid>, Vec<u8>)> {
        loop {
            if let Some(item) = self.dequeue() {
                return Ok(item);
            }
            self.ready()?;
            if let Err(e) = self.pump().await {
                // The error is sticky: the next `recv` reports it again.
                return self.dequeue().ok_or(e);
            }
        }
    }

    /// The oldest queued non-empty payload and its originating pipeline id.
    fn dequeue(&mut self) -> Option<(Option<Uuid>, Vec<u8>)> {
        while let Some((guid, payload)) = self.inbound.pop_front() {
            self.inbound_bytes = self.inbound_bytes.saturating_sub(queue_cost(&payload));
            if !payload.is_empty() {
                return Some((guid, payload));
            }
        }
        None
    }

    /// Stops the most recently opened pipeline with `<Signal>`. Without one,
    /// writes nothing.
    pub(crate) async fn signal(&mut self) -> Result<()> {
        self.ready()?;
        self.settle_bounded().await?;
        match self.open_commands.last().copied() {
            Some(pid) => {
                self.request(Packet::Signal(pid), Packet::SignalAck(pid))
                    .await
            }
            None => Ok(()),
        }
    }

    /// Stops a specific open pipeline `pid` with `<Signal>`. If `pid` is not
    /// currently open, writes nothing.
    pub(crate) async fn signal_command(&mut self, pid: Uuid) -> Result<()> {
        self.ready()?;
        self.settle_bounded().await?;
        if !pid.is_nil() && self.open_commands.contains(&pid) {
            self.request(Packet::Signal(pid), Packet::SignalAck(pid))
                .await
        } else {
            Ok(())
        }
    }

    /// Closes a specific open pipeline `pid` with `<Close>` and waits for its
    /// `<CloseAck>`. If `pid` is not currently open, writes nothing.
    pub(crate) async fn close_command(&mut self, pid: Uuid) -> Result<()> {
        self.ready()?;
        self.settle_bounded().await?;
        if !pid.is_nil() && self.open_commands.contains(&pid) {
            self.request(Packet::Close(pid), Packet::CloseAck(pid))
                .await
        } else {
            Ok(())
        }
    }

    /// Closes every open command, if any, then the session.
    ///
    /// `pwsh` never acknowledges the session `<Close>` while any command is
    /// open, hence the order.
    pub(crate) async fn close(&mut self) -> Result<()> {
        self.ready()?;
        self.settle_bounded().await?;
        while let Some(pid) = self.open_commands.last().copied() {
            self.request(Packet::Close(pid), Packet::CloseAck(pid))
                .await?;
        }
        let nil = Uuid::nil();
        self.request(Packet::Close(nil), Packet::CloseAck(nil))
            .await
    }

    pub(crate) fn pipe_mut(&mut self) -> &mut P {
        &mut self.pipe
    }

    /// One request: write `packet`, then read until `ack`, within the acknowledgement timeout.
    ///
    /// Fails at once, writing nothing, on a broken session.
    async fn request(&mut self, packet: Packet, ack: Packet) -> Result<()> {
        self.usable()?;
        let line = packet.to_line();
        let fallback = ack.clone();
        match tokio::time::timeout(self.ack_timeout, self.exchange(line.as_bytes(), ack)).await {
            Ok(result) => result,
            Err(_elapsed) => Err(self.timed_out(&fallback)),
        }
    }

    async fn exchange(&mut self, line: &[u8], ack: Packet) -> Result<()> {
        self.settle().await?;
        self.awaiting = Some(ack);
        self.write_in_progress = true;
        let written = self.pipe.write(line).await;
        self.write_in_progress = false;
        if let Err(e) = written {
            return Err(self.fail(e));
        }
        self.settle().await
    }

    /// Reads until no acknowledgement is awaited.
    async fn settle(&mut self) -> Result<()> {
        while self.awaiting.is_some() {
            self.pump().await?;
        }
        Ok(())
    }

    /// [`Self::settle`] within the acknowledgement timeout, for an acknowledgement left
    /// awaited by a dropped request.
    async fn settle_bounded(&mut self) -> Result<()> {
        let Some(pending) = self.awaiting.clone() else {
            return Ok(());
        };
        match tokio::time::timeout(self.ack_timeout, self.settle()).await {
            Ok(result) => result,
            Err(_elapsed) => Err(self.timed_out(&pending)),
        }
    }

    /// Breaks the session after the acknowledgement timeout elapsed writing a line or
    /// waiting for an acknowledgement (the awaited one, else `fallback`).
    fn timed_out(&mut self, fallback: &Packet) -> PsrpError {
        let (element, guid) = request_element(self.awaiting.as_ref().unwrap_or(fallback));
        let limit = describe_duration(self.ack_timeout);
        let reason = if self.write_in_progress {
            format!(
                "PowerShell did not accept {element} for {guid} within {limit}: the write did not complete"
            )
        } else if element == "Data" && guid.is_nil() {
            // The first request of a session is the runspace pool's own
            // `Data`, acknowledged only once the pool is built.
            format!(
                "PowerShell did not acknowledge {element} for {guid} within {limit}: a runspace \
                 that starts slowly needs a longer `SshConfig::with_ack_timeout`"
            )
        } else {
            format!("PowerShell did not acknowledge {element} for {guid} within {limit}")
        };
        self.fail(PsrpError::protocol(reason))
    }

    /// Reads one chunk and processes every line it completes.
    ///
    /// The read is the only `.await`: the processing that follows is
    /// synchronous, so a dropped future loses nothing.
    async fn pump(&mut self) -> Result<()> {
        self.usable()?;
        let read = self.pipe.read().await;
        let processed = read.and_then(|chunk| self.process(&chunk));
        processed.map_err(|e| self.fail(e))
    }

    /// Handles every line `chunk` completes, in order, and only then the
    /// splitter's error: the first error wins, so a `__NamedPipeError__:`
    /// line is reported even when a bad line follows it in the same chunk,
    /// and the `<Data>` before a bad line is still queued.
    fn process(&mut self, chunk: &[u8]) -> Result<()> {
        let (lines, split_error) = self.lines.push(chunk);
        for line in &lines {
            self.on_line(line)?;
        }
        split_error.map_or(Ok(()), Err)
    }

    fn on_line(&mut self, line: &str) -> Result<()> {
        let Some(packet) = parse_line(line)? else {
            return Ok(());
        };
        match packet {
            Packet::Data { guid, payload, .. } => self.queue(guid, payload),
            Packet::DataAck(_)
            | Packet::CommandAck(_)
            | Packet::SignalAck(_)
            | Packet::CloseAck(_) => {
                if self.awaiting.as_ref() == Some(&packet) {
                    self.awaiting = None;
                    self.acknowledged(&packet);
                } else {
                    // PowerShell's client ignores them too.
                    tracing::debug!(?packet, "ignoring an unexpected OutOfProc acknowledgement");
                }
                Ok(())
            }
            Packet::Command(_) | Packet::Signal(_) | Packet::Close(_) => {
                Err(PsrpError::protocol(format!(
                    "PowerShell sent a packet only a client may send: {}",
                    packet.to_line().trim_end()
                )))
            }
        }
    }

    fn queue(&mut self, guid: Uuid, mut payload: Vec<u8>) -> Result<()> {
        if payload.is_empty() {
            return Ok(());
        }
        // In concurrent mode, drop `<Data>` carrying an unknown or already
        // closed non-nil `PSGuid` before allocating in `partial_fragments`,
        // `object_ids`, or `inbound`.
        if self.concurrent && !guid.is_nil() && !self.open_commands.contains(&guid) {
            tracing::debug!(%guid, "dropping OutOfProc <Data> for non-open concurrent command");
            return Ok(());
        }
        let tag = (!guid.is_nil()).then_some(guid);
        // Fast path: no buffered bytes for `guid` and `payload` is a single
        // complete PSRP fragment. Avoids copying or touching `partial_fragments`.
        if !self.partial_fragments.contains_key(&guid)
            && let Some(frag_len) = peek_fragment_len(&payload, self.max_queued_bytes)?
            && frag_len == payload.len()
        {
            self.charge_inbound(queue_cost(&payload))?;
            self.remap_object_id(guid, &mut payload)?;
            self.inbound.push_back((tag, payload));
            return Ok(());
        }

        let had_partial = self.partial_fragments.contains_key(&guid);
        let incoming_cost = if had_partial {
            payload.len()
        } else {
            queue_cost(&payload)
        };
        self.charge_inbound(incoming_cost)?;

        let mut buf = self.partial_fragments.remove(&guid).unwrap_or_default();
        buf.extend_from_slice(&payload);

        let mut consumed = 0usize;
        while let Some(pending) = buf.get(consumed..) {
            let Some(frag_len) = peek_fragment_len(pending, self.max_queued_bytes)? else {
                break;
            };
            let Some(slice) = pending.get(..frag_len) else {
                break;
            };
            let mut frag = slice.to_vec();
            consumed = consumed.saturating_add(frag_len);
            // If bytes remain in `buf` after this fragment, `partial_fragments`
            // stays alive so this queued entry needs its own overhead; if this
            // fragment drains `buf` completely, `partial_fragments`'s entry
            // overhead transfers directly to the queued entry.
            if consumed < buf.len() {
                self.charge_inbound(QUEUE_ENTRY_OVERHEAD)?;
            }
            self.remap_object_id(guid, &mut frag)?;
            self.inbound.push_back((tag, frag));
        }

        if consumed < buf.len() {
            buf.drain(..consumed);
            self.partial_fragments.insert(guid, buf);
        }
        Ok(())
    }

    fn charge_inbound(&mut self, bytes: usize) -> Result<()> {
        let total = self.inbound_bytes.saturating_add(bytes);
        if total > self.max_queued_bytes {
            return Err(queue_limit_error(self.max_queued_bytes));
        }
        self.inbound_bytes = total;
        Ok(())
    }

    fn alloc_object_id(&mut self) -> Result<u64> {
        let id = self.next_object_id;
        self.next_object_id = id
            .checked_add(1)
            .ok_or_else(|| PsrpError::protocol("OutOfProc fragment object id space exhausted"))?;
        Ok(id)
    }

    /// Rewrite a complete fragment's 8-byte `ObjectId` from the server's
    /// per-`PSGuid` namespace into a session-wide unique id so concurrent
    /// multi-fragment messages on different `PSGuid`s cannot collide in the
    /// shared downstream `Reassembler`.
    fn remap_object_id(&mut self, guid: Uuid, frag: &mut [u8]) -> Result<()> {
        let Some((oid_slot, rest)) = frag.split_first_chunk_mut::<8>() else {
            return Ok(());
        };
        let Some((fid_slot, rest)) = rest.split_first_chunk_mut::<8>() else {
            return Ok(());
        };
        let Some((flags_slot, _)) = rest.split_first_chunk_mut::<1>() else {
            return Ok(());
        };
        let [flags] = *flags_slot;
        let server_oid = u64::from_be_bytes(*oid_slot);
        let fragment_id = u64::from_be_bytes(*fid_slot);
        let start = flags & FLAG_START != 0;
        let end = flags & FLAG_END != 0;
        let local_oid = match (start, end) {
            (true, true) => {
                if let Some(&existing) = self.object_ids.get(&(guid, server_oid)) {
                    existing
                } else {
                    self.alloc_object_id()?
                }
            }
            (true, false) => {
                if let Some(&existing) = self.object_ids.get(&(guid, server_oid)) {
                    existing
                } else if fragment_id == 0 {
                    self.charge_inbound(QUEUE_ENTRY_OVERHEAD)?;
                    let id = self.alloc_object_id()?;
                    self.object_ids.insert((guid, server_oid), id);
                    id
                } else {
                    // Downstream `Reassembler` rejects a start fragment with
                    // non-zero `fragment_id` without tracking it.
                    self.alloc_object_id()?
                }
            }
            (false, true) => {
                if let Some(existing) = self.object_ids.remove(&(guid, server_oid)) {
                    self.inbound_bytes = self.inbound_bytes.saturating_sub(QUEUE_ENTRY_OVERHEAD);
                    existing
                } else {
                    self.alloc_object_id()?
                }
            }
            (false, false) => {
                if let Some(&existing) = self.object_ids.get(&(guid, server_oid)) {
                    existing
                } else {
                    self.alloc_object_id()?
                }
            }
        };
        *oid_slot = local_oid.to_be_bytes();
        Ok(())
    }

    fn drop_guid_state(&mut self, guid: Uuid) {
        if let Some(buf) = self.partial_fragments.remove(&guid) {
            self.inbound_bytes = self.inbound_bytes.saturating_sub(queue_cost(&buf));
        }
        let before = self.object_ids.len();
        self.object_ids.retain(|(g, _), _| *g != guid);
        let removed = before.saturating_sub(self.object_ids.len());
        self.inbound_bytes = self
            .inbound_bytes
            .saturating_sub(removed.saturating_mul(QUEUE_ENTRY_OVERHEAD));
    }

    /// Records what the request acknowledged by `ack` changed on the server.
    fn acknowledged(&mut self, ack: &Packet) {
        match ack {
            Packet::CommandAck(pid) => {
                if !self.open_commands.contains(pid) {
                    self.open_commands.push(*pid);
                }
            }
            Packet::CloseAck(pid) => {
                if let Some(pos) = self.open_commands.iter().position(|p| p == pid) {
                    self.open_commands.remove(pos);
                    self.drop_guid_state(*pid);
                }
            }
            _ => {}
        }
    }

    /// `Err` on a broken session; breaks it first if a write was abandoned.
    fn usable(&mut self) -> Result<()> {
        if let Some(reason) = &self.broken {
            return Err(PsrpError::Protocol(reason.clone()));
        }
        if self.write_in_progress {
            return Err(self.fail(PsrpError::protocol(ABANDONED_WRITE)));
        }
        Ok(())
    }

    /// [`Self::usable`] at the start of an operation: also breaks the session
    /// if a send was dropped between two `<Data>` lines of one payload.
    ///
    /// Not part of `usable`, which the requests of that very send go through.
    fn ready(&mut self) -> Result<()> {
        self.usable()?;
        if self.payload_in_progress {
            return Err(self.fail(PsrpError::protocol(ABANDONED_PAYLOAD)));
        }
        Ok(())
    }

    /// Breaks the session; returns the reason as a protocol error.
    ///
    /// The first reason sticks: every later operation reports it.
    fn fail(&mut self, err: PsrpError) -> PsrpError {
        let reason = match err {
            PsrpError::Protocol(reason) => reason,
            other => other.to_string(),
        };
        PsrpError::Protocol(self.broken.get_or_insert(reason).clone())
    }
}

fn queue_limit_error(max_queued_bytes: usize) -> PsrpError {
    PsrpError::protocol(format!(
        "PowerShell sent more than {max_queued_bytes} bytes of data that were not received"
    ))
}

/// What `len` bytes count for against [`MAX_QUEUED_BYTES`] as one queued entry.
fn queue_cost_len(len: usize) -> usize {
    len.saturating_add(QUEUE_ENTRY_OVERHEAD)
}

/// What `payload` counts for against [`MAX_QUEUED_BYTES`] while queued.
fn queue_cost(payload: &[u8]) -> usize {
    queue_cost_len(payload.len())
}

/// Total wire length (`FRAGMENT_HEADER_LEN + blob_len`) of the PSRP fragment
/// starting at `buf`, or `Ok(None)` if fewer than 21 bytes have arrived yet.
///
/// Fails closed immediately if the announced fragment alone would exceed
/// `max_queued_bytes` so a hostile header cannot stall or blow up the buffer.
fn peek_fragment_len(buf: &[u8], max_queued_bytes: usize) -> Result<Option<usize>> {
    let Some((_, rest)) = buf.split_first_chunk::<17>() else {
        return Ok(None);
    };
    let Some((len_bytes, _)) = rest.split_first_chunk::<4>() else {
        return Ok(None);
    };
    let blob_len = usize::try_from(u32::from_be_bytes(*len_bytes))
        .map_err(|_| queue_limit_error(max_queued_bytes))?;
    let total = FRAGMENT_HEADER_LEN
        .checked_add(blob_len)
        .ok_or_else(|| queue_limit_error(max_queued_bytes))?;
    if queue_cost_len(total) > max_queued_bytes {
        return Err(queue_limit_error(max_queued_bytes));
    }
    Ok(Some(total))
}

/// The element of the request that `ack` acknowledges, and its `PSGuid`.
/// `60 s`, `1.5 s`: a duration as the timeout messages print it.
fn describe_duration(d: Duration) -> String {
    if d.subsec_nanos() == 0 {
        format!("{} s", d.as_secs())
    } else {
        format!("{:.3} s", d.as_secs_f64())
    }
}

fn request_element(ack: &Packet) -> (&'static str, Uuid) {
    match ack {
        Packet::Data { guid, .. } | Packet::DataAck(guid) => ("Data", *guid),
        Packet::Command(g) | Packet::CommandAck(g) => ("Command", *g),
        Packet::Signal(g) | Packet::SignalAck(g) => ("Signal", *g),
        Packet::Close(g) | Packet::CloseAck(g) => ("Close", *g),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{Fragment, Reassembler, encode_message};
    use crate::message::{MessageType, PsrpMessage};
    use crate::out_of_proc::fake::{FakeHandle, FakePwsh};
    use crate::pipeline::{PipelineState, extract_pipeline_state};
    use tokio::time::timeout;

    const P1: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
    const P2: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);
    const G: Uuid = Uuid::from_u128(0x0a1b_2c3d_4e5f_4071_8293_a4b5_c6d7_e8f9);
    const RPID: Uuid = Uuid::from_u128(0x3333_3333_3333_4333_8333_3333_3333_3333);
    const NIL: &str = "00000000-0000-0000-0000-000000000000";

    fn session() -> (OutOfProcSession<FakePwsh>, FakeHandle) {
        let (fake, handle) = FakePwsh::new();
        (OutOfProcSession::new(fake), handle)
    }

    fn data(guid: Uuid, payload: &[u8]) -> Packet {
        Packet::Data {
            stream: Stream::Default,
            guid,
            payload: payload.to_vec(),
        }
    }

    /// A packet as the client writes it, as `written()` reports it (no `\n`).
    fn line(packet: &Packet) -> String {
        packet.to_line().trim_end_matches('\n').to_owned()
    }

    /// A packet as `pwsh` on Windows writes it, CRLF-terminated.
    fn server_line(packet: &Packet) -> String {
        format!("{}\r\n", line(packet))
    }

    /// Wrap `payload` in a single complete PSRP fragment (`object_id = 1`).
    fn frag(payload: &[u8]) -> Vec<u8> {
        encode_message(1, payload)
    }

    #[tokio::test]
    async fn send_on_the_pool_writes_one_data_line_and_waits_for_its_ack() -> Result<()> {
        let (mut s, h) = session();
        s.send(Uuid::nil(), b"abc").await?;
        assert_eq!(
            h.written(),
            [format!("<Data Stream='Default' PSGuid='{NIL}'>YWJj</Data>")]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn first_send_on_a_pipeline_opens_its_command() -> Result<()> {
        let (mut s, h) = session();
        s.send(P1, b"x").await?;
        assert_eq!(
            h.written(),
            [line(&Packet::Command(P1)), line(&data(P1, b"x"))]
        );
        assert_eq!(
            line(&data(P1, b"x")),
            format!("<Data Stream='Default' PSGuid='{P1}'>eA==</Data>")
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn a_new_pipeline_closes_the_previous_command_first() -> Result<()> {
        let (mut s, h) = session();
        s.send(P1, b"x").await?;
        s.send(P2, b"y").await?;
        assert_eq!(
            h.written(),
            [
                line(&Packet::Command(P1)),
                line(&data(P1, b"x")),
                line(&Packet::Close(P1)),
                line(&Packet::Command(P2)),
                line(&data(P2, b"y")),
            ]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn large_payloads_are_split_at_32_kib() -> Result<()> {
        let (mut s, h) = session();
        let input = vec![7u8; 70_000];
        s.send(Uuid::nil(), &input).await?;
        let mut sizes = Vec::new();
        let mut joined = Vec::new();
        for l in h.written() {
            match parse_line(&l)? {
                Some(Packet::Data {
                    guid,
                    payload,
                    stream: Stream::Default,
                }) if guid.is_nil() => {
                    sizes.push(payload.len());
                    joined.extend(payload);
                }
                other => panic!("not a Data line on the pool: {other:?}"),
            }
        }
        assert_eq!(sizes, [32_768, 32_768, 4_464]);
        assert_eq!(joined, input);
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn empty_payload_writes_nothing() -> Result<()> {
        let (mut s, h) = session();
        s.send(P1, b"").await?;
        assert!(h.written().is_empty(), "{:?}", h.written());
        Ok(())
    }

    #[tokio::test]
    async fn data_received_while_waiting_for_an_ack_is_kept_for_recv() -> Result<()> {
        let (mut s, h) = session();
        let early = frag(b"early");
        h.inject(&server_line(&data(Uuid::nil(), &early)));
        s.send(Uuid::nil(), b"a").await?;
        assert_eq!(s.recv().await?, early);
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn signal_targets_the_open_command() -> Result<()> {
        let (mut s, h) = session();
        h.set_pipelines_run_forever(true);
        let create = PsrpMessage::to_server(
            MessageType::CreatePipeline,
            RPID,
            P1,
            "<Obj RefId=\"0\"><MS /></Obj>".to_owned(),
        )
        .encode();
        s.send(P1, &encode_message(1, &create)).await?;

        s.signal().await?;

        assert_eq!(h.written().last(), Some(&line(&Packet::Signal(P1))));
        let mut reassembler = Reassembler::new();
        let messages = loop {
            let done = reassembler.feed(&s.recv().await?)?;
            if !done.is_empty() {
                break done;
            }
        };
        let msg = PsrpMessage::decode(&messages[0])?;
        assert_eq!(msg.message_type, MessageType::PipelineState);
        assert_eq!(msg.pid, P1);
        let budget = crate::clixml::decode::DecodeBudget::default();
        assert_eq!(
            extract_pipeline_state(&msg.data, &budget)?,
            PipelineState::Stopped
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn signal_without_a_command_writes_nothing() -> Result<()> {
        let (mut s, h) = session();
        s.signal().await?;
        assert!(h.written().is_empty(), "{:?}", h.written());
        s.send(Uuid::nil(), b"a").await?;
        s.signal().await?;
        assert_eq!(h.written(), [line(&data(Uuid::nil(), b"a"))]);
        Ok(())
    }

    #[tokio::test]
    async fn close_closes_the_open_command_before_the_session() -> Result<()> {
        let (mut s, h) = session();
        s.send(P1, b"x").await?;
        s.close().await?;
        let written = h.written();
        assert_eq!(
            written[written.len() - 2..],
            [line(&Packet::Close(P1)), line(&Packet::Close(Uuid::nil()))]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn eof_is_an_error_and_breaks_the_session() {
        let (mut s, h) = session();
        h.hang_up();
        let first = s.recv().await.unwrap_err();
        assert!(matches!(first, PsrpError::Protocol(_)), "{first:?}");
        let before = h.written();

        let second = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(matches!(second, PsrpError::Protocol(_)), "{second:?}");
        assert_eq!(second.to_string(), first.to_string());
        assert_eq!(h.written(), before);
    }

    #[tokio::test]
    async fn server_error_line_is_reported_and_breaks_the_session() {
        let (mut s, h) = session();
        h.inject("__NamedPipeError__:boom\r\n   at Foo()\r\n");
        let err = s.recv().await.unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
        assert!(s.send(Uuid::nil(), b"a").await.is_err());
    }

    #[tokio::test]
    async fn a_server_error_line_wins_over_a_bad_line_in_the_same_chunk() {
        let (mut s, h) = session();
        h.set_chunk_size(4096);
        // What pwsh writes as it dies: its message, then a stack line that
        // may be in the console code page rather than UTF-8.
        h.inject_bytes(b"__NamedPipeError__:pwsh-said-this\r\n   at Foo\xe9()\r\n");
        let err = s.recv().await.unwrap_err();
        assert!(
            err.to_string()
                .contains("PowerShell reported a protocol error: pwsh-said-this"),
            "{err}"
        );
        // The first reason sticks.
        let again = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert_eq!(again.to_string(), err.to_string());
        assert!(h.written().is_empty(), "{:?}", h.written());
    }

    #[tokio::test]
    async fn lines_before_a_bad_line_in_the_same_chunk_are_processed() -> Result<()> {
        let (mut s, h) = session();
        h.set_chunk_size(4096);
        let kept = frag(b"kept");
        let mut chunk = server_line(&data(Uuid::nil(), &kept)).into_bytes();
        chunk.extend_from_slice(b"\xff\r\n");
        h.inject_bytes(&chunk);
        assert_eq!(s.recv().await?, kept);
        let err = s.recv().await.unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
        Ok(())
    }

    #[tokio::test]
    async fn unexpected_ack_is_ignored() -> Result<()> {
        let (mut s, h) = session();
        h.inject(&server_line(&Packet::CloseAck(G)));
        s.send(Uuid::nil(), b"a").await?;
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn server_may_not_send_client_packets() {
        let (mut s, h) = session();
        h.inject(&server_line(&Packet::Command(G)));
        let err = s.recv().await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            err.to_string().contains(
                "PowerShell sent a packet only a client may send: \
                 <Command PSGuid='0a1b2c3d-4e5f-4071-8293-a4b5c6d7e8f9' />"
            ),
            "{err}"
        );
        // The session is broken: a later request fails the same way and
        // writes nothing.
        let again = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert_eq!(again.to_string(), err.to_string());
        assert!(h.written().is_empty(), "{:?}", h.written());
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_send_is_settled_before_the_next_request() -> Result<()> {
        let (mut s, h) = session();
        h.hold_replies(true);
        assert!(
            timeout(Duration::from_secs(1), s.send(Uuid::nil(), b"a"))
                .await
                .is_err()
        );
        h.hold_replies(false);

        s.send(Uuid::nil(), b"b").await?;

        assert_eq!(
            h.written(),
            [
                line(&data(Uuid::nil(), b"a")),
                line(&data(Uuid::nil(), b"b"))
            ]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_dropped_while_opening_a_command_does_not_reopen_it() -> Result<()> {
        let (mut s, h) = session();
        h.hold_replies(true);
        assert!(
            timeout(Duration::from_secs(1), s.send(P1, b"x"))
                .await
                .is_err()
        );
        h.hold_replies(false);

        s.send(P1, b"y").await?;

        assert_eq!(
            h.written(),
            [line(&Packet::Command(P1)), line(&data(P1, b"y"))]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_close_dropped_after_closing_the_command_does_not_close_it_twice() -> Result<()> {
        let (mut s, h) = session();
        s.send(P1, b"x").await?;
        h.hold_replies(true);
        assert!(timeout(Duration::from_secs(1), s.close()).await.is_err());
        h.hold_replies(false);

        s.close().await?;

        let written = h.written();
        assert_eq!(
            written[2..],
            [line(&Packet::Close(P1)), line(&Packet::Close(Uuid::nil()))]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_dropped_while_its_line_is_written_breaks_the_session() -> Result<()> {
        let (mut s, h) = session();
        let early = frag(b"early");
        h.inject(&server_line(&data(Uuid::nil(), &early)));
        s.send(Uuid::nil(), b"a").await?;
        let before = h.written();
        h.stall_writes(true);
        assert!(
            timeout(Duration::from_secs(1), s.send(Uuid::nil(), b"b"))
                .await
                .is_err()
        );
        h.stall_writes(false);

        let err = s.send(Uuid::nil(), b"c").await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            err.to_string()
                .contains("a request was abandoned while its line was being written"),
            "{err}"
        );
        assert_eq!(s.signal().await.unwrap_err().to_string(), err.to_string());
        assert_eq!(s.close().await.unwrap_err().to_string(), err.to_string());
        // What was already received is still handed out, then the error.
        assert_eq!(s.recv().await?, early);
        assert_eq!(s.recv().await.unwrap_err().to_string(), err.to_string());
        // Nothing after the half-written line: it would have been corrupted.
        assert_eq!(h.written(), before);
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_dropped_between_two_data_lines_breaks_the_session() -> Result<()> {
        let (mut s, h) = session();
        let early = frag(b"early");
        h.inject(&server_line(&data(Uuid::nil(), &early)));
        // The first Data line of the payload is acknowledged, the second
        // one's acknowledgement is held: the send is dropped between them,
        // a partial PSRP fragment left in pwsh's reassembler.
        h.hold_replies_after_writes(1);
        assert!(
            timeout(
                Duration::from_secs(1),
                s.send(Uuid::nil(), &vec![7u8; 70_000])
            )
            .await
            .is_err()
        );
        assert_eq!(h.written().len(), 2, "{:?}", h.written());
        h.hold_replies(false);
        let before = h.written();

        let err = s.send(Uuid::nil(), b"c").await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            err.to_string()
                .contains("a send was abandoned between two Data lines"),
            "{err}"
        );
        assert_eq!(s.signal().await.unwrap_err().to_string(), err.to_string());
        assert_eq!(s.close().await.unwrap_err().to_string(), err.to_string());
        // What was already received is still handed out, then the error.
        assert_eq!(s.recv().await?, early);
        assert_eq!(s.recv().await.unwrap_err().to_string(), err.to_string());
        // Nothing after the partial payload.
        assert_eq!(h.written(), before);
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn a_completed_multi_line_send_leaves_the_session_usable() -> Result<()> {
        let (mut s, h) = session();
        s.send(Uuid::nil(), &vec![7u8; 70_000]).await?;
        s.send(P1, b"x").await?;
        s.signal().await?;
        s.close().await?;
        assert_eq!(
            h.written()[3..],
            [
                line(&Packet::Command(P1)),
                line(&data(P1, b"x")),
                line(&Packet::Signal(P1)),
                line(&Packet::Close(P1)),
                line(&Packet::Close(Uuid::nil())),
            ]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_stuck_past_the_timeout_is_reported_as_such() {
        let (mut s, h) = session();
        h.stall_writes(true);

        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&format!(
                "PowerShell did not accept Data for {NIL} within 60 s: the write did not complete"
            )),
            "{msg}"
        );
        assert!(!msg.contains("acknowledge"), "{msg}");

        let again = s.send(Uuid::nil(), b"b").await.unwrap_err();
        assert_eq!(again.to_string(), msg);
        assert!(h.written().is_empty(), "{:?}", h.written());
    }

    /// The bound is configurable (#23): the request fails after the
    /// configured time, which the message states, not after 60 s.
    #[tokio::test(start_paused = true)]
    async fn the_acknowledgement_timeout_is_configurable() {
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_ack_timeout(Duration::from_secs(5));
        h.hold_replies(true);

        let started = tokio::time::Instant::now();
        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        let waited = started.elapsed();
        assert!(waited >= Duration::from_secs(5), "{waited:?}");
        assert!(waited < Duration::from_secs(60), "{waited:?}");
        assert!(err.to_string().contains("within 5 s"), "{err}");

        // A sub-second bound is printed as such, not as "0 s".
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_ack_timeout(Duration::from_millis(1500));
        h.hold_replies(true);
        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(err.to_string().contains("within 1.500 s"), "{err}");
    }

    /// The pool's own `Data` is acknowledged once the pool is built: its
    /// timeout says so, and names the knob.
    #[tokio::test(start_paused = true)]
    async fn a_timeout_on_the_pool_data_names_the_setting() {
        let (mut s, h) = session();
        h.hold_replies(true);
        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("SshConfig::with_ack_timeout"), "{msg}");
        assert!(msg.contains(&format!("did not acknowledge Data for {NIL} within 60 s")));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unacknowledged_request_times_out_and_breaks_the_session() {
        let (mut s, h) = session();
        h.hold_replies(true);

        let first = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(
            first.to_string().contains(&format!(
                "PowerShell did not acknowledge Data for {NIL} within 60 s"
            )),
            "{first}"
        );

        let second = s.send(Uuid::nil(), b"b").await.unwrap_err();
        assert!(matches!(second, PsrpError::Protocol(_)), "{second:?}");
        assert_eq!(second.to_string(), first.to_string());
        assert_eq!(h.written().len(), 1, "{:?}", h.written());
    }

    #[tokio::test]
    async fn flooding_without_ack_breaks_the_session() {
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let chunk = frag(&[1u8; 600 - FRAGMENT_HEADER_LEN]);
        h.hold_replies(true);
        for _ in 0..3 {
            h.inject(&server_line(&data(Uuid::nil(), &chunk)));
        }
        h.hold_replies(false);

        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            err.to_string()
                .contains("PowerShell sent more than 1024 bytes of data that were not received"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn many_tiny_data_lines_count_their_overhead_against_the_queue_limit() {
        // 20 tiny fragments (440 bytes of wire data), but each queued entry
        // costs QUEUE_ENTRY_OVERHEAD beyond its bytes.
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let tiny = frag(&[1u8]);
        for _ in 0..20 {
            h.inject(&server_line(&data(Uuid::nil(), &tiny)));
        }

        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(
            err.to_string()
                .contains("PowerShell sent more than 1024 bytes of data that were not received"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn received_data_frees_its_whole_cost_in_the_queue() -> Result<()> {
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let tiny = frag(&[1u8]);
        let mut reassembler = Reassembler::new();
        // 11 * (22 + 64) = 946 <= 1024 each round; any cost not given back on
        // `recv` would exceed 1024 on round 2.
        for _ in 0..3 {
            for _ in 0..11 {
                h.inject(&server_line(&data(Uuid::nil(), &tiny)));
            }
            s.send(Uuid::nil(), b"a").await?;
            for _ in 0..11 {
                let chunk = s.recv().await?;
                assert_eq!(reassembler.feed(&chunk)?, vec![vec![1u8]]);
            }
        }
        assert_eq!(s.inbound_bytes, 0);
        Ok(())
    }

    #[tokio::test]
    async fn byte_at_a_time_crlf_stdout_is_reassembled() -> Result<()> {
        let (mut s, h) = session();
        h.set_chunk_size(1);
        s.send(P1, b"x").await?;

        let payload = frag(b"\x00\x01\r\n<Data>\xff");
        h.inject(&server_line(&data(P1, &payload)));
        assert_eq!(s.recv().await?, payload);
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn a_payload_of_exactly_the_queue_limit_is_accepted_and_one_byte_more_is_not()
    -> Result<()> {
        // An entry costs its bytes plus QUEUE_ENTRY_OVERHEAD: 960 + 64 = 1024.
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let fits = frag(&vec![
            1u8;
            1024 - QUEUE_ENTRY_OVERHEAD - FRAGMENT_HEADER_LEN
        ]);
        assert_eq!(fits.len(), 1024 - QUEUE_ENTRY_OVERHEAD);
        h.inject(&server_line(&data(Uuid::nil(), &fits)));
        s.send(Uuid::nil(), b"a").await?;
        assert_eq!(s.recv().await?, fits);

        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let too_big = frag(&vec![
            1u8;
            1024 - QUEUE_ENTRY_OVERHEAD - FRAGMENT_HEADER_LEN + 1
        ]);
        h.inject(&server_line(&data(Uuid::nil(), &too_big)));
        let err = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert!(
            err.to_string()
                .contains("PowerShell sent more than 1024 bytes of data that were not received"),
            "{err}"
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_send_of_exactly_one_data_line_leaves_the_session_usable() -> Result<()> {
        // A payload of MAX_DATA_PAYLOAD bytes is a single <Data> line: dropping
        // it leaves no partial PSRP fragment on the server, unlike a payload of
        // several lines.
        let (mut s, h) = session();
        h.hold_replies(true);
        assert!(
            timeout(
                Duration::from_secs(1),
                s.send(Uuid::nil(), &vec![7u8; MAX_DATA_PAYLOAD])
            )
            .await
            .is_err()
        );
        h.hold_replies(false);

        s.send(Uuid::nil(), b"b").await?;

        let written = h.written();
        assert_eq!(written.len(), 2, "{written:?}");
        assert_eq!(written[1], line(&data(Uuid::nil(), b"b")));
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[test]
    fn only_the_ack_of_the_open_command_closes_it() {
        // Through `send` / `close` a `<Close>` is only ever awaited for the
        // open command (or the session), so this guard cannot be reached from
        // outside; pin its contract directly.
        let (mut s, _h) = session();
        s.acknowledged(&Packet::CommandAck(P1));
        assert_eq!(s.open_commands, vec![P1]);
        s.acknowledged(&Packet::CloseAck(P2));
        assert_eq!(s.open_commands, vec![P1]);
        s.acknowledged(&Packet::CloseAck(Uuid::nil()));
        assert_eq!(s.open_commands, vec![P1]);
        s.acknowledged(&Packet::CloseAck(P1));
        assert_eq!(s.open_commands, Vec::<Uuid>::new());
    }

    #[tokio::test]
    async fn interleaved_mid_fragment_data_across_psguids_does_not_corrupt() -> Result<()> {
        let (mut s, h) = session();
        let p1_frag = encode_message(1, b"pipeline-one-payload-0123456789");
        let pool_frag = encode_message(1, b"pool-payload");

        // Interleave both streams mid-header and mid-blob.
        h.inject(&server_line(&data(P1, &p1_frag[..10])));
        h.inject(&server_line(&data(Uuid::nil(), &pool_frag[..15])));
        h.inject(&server_line(&data(P1, &p1_frag[10..30])));
        h.inject(&server_line(&data(Uuid::nil(), &pool_frag[15..])));
        h.inject(&server_line(&data(P1, &p1_frag[30..])));

        let mut reassembler = Reassembler::new();
        let first = reassembler.feed(&s.recv().await?)?;
        let second = reassembler.feed(&s.recv().await?)?;
        assert_eq!(first, vec![b"pool-payload".to_vec()]);
        assert_eq!(second, vec![b"pipeline-one-payload-0123456789".to_vec()]);
        assert!(reassembler.is_idle());
        assert!(s.partial_fragments.is_empty());
        assert_eq!(s.inbound_bytes, 0);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_multi_fragment_messages_with_same_object_id_across_psguids_do_not_collide()
    -> Result<()> {
        let (mut s, h) = session();
        let p1_start = Fragment {
            object_id: 7,
            fragment_id: 0,
            start: true,
            end: false,
            blob: b"p1-part1-".to_vec(),
        }
        .encode();
        let pool_start = Fragment {
            object_id: 7,
            fragment_id: 0,
            start: true,
            end: false,
            blob: b"pool-part1-".to_vec(),
        }
        .encode();
        let p1_end = Fragment {
            object_id: 7,
            fragment_id: 1,
            start: false,
            end: true,
            blob: b"p1-part2".to_vec(),
        }
        .encode();
        let pool_end = Fragment {
            object_id: 7,
            fragment_id: 1,
            start: false,
            end: true,
            blob: b"pool-part2".to_vec(),
        }
        .encode();

        // Both streams reuse ObjectId = 7 concurrently; remapping prevents a
        // duplicate-start collision in the shared downstream Reassembler.
        h.inject(&server_line(&data(P1, &p1_start)));
        h.inject(&server_line(&data(Uuid::nil(), &pool_start)));
        h.inject(&server_line(&data(P1, &p1_end)));
        h.inject(&server_line(&data(Uuid::nil(), &pool_end)));

        let mut reassembler = Reassembler::new();
        let mut completed = Vec::new();
        for _ in 0..4 {
            completed.extend(reassembler.feed(&s.recv().await?)?);
        }
        assert_eq!(
            completed,
            vec![
                b"p1-part1-p1-part2".to_vec(),
                b"pool-part1-pool-part2".to_vec(),
            ]
        );
        assert!(reassembler.is_idle());
        assert!(s.object_ids.is_empty());
        assert_eq!(s.inbound_bytes, 0);
        Ok(())
    }

    #[tokio::test]
    async fn hostile_fragment_header_announcing_over_limit_fails_closed_immediately() {
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        let mut hostile = Vec::with_capacity(FRAGMENT_HEADER_LEN + 3);
        hostile.extend_from_slice(&1u64.to_be_bytes());
        hostile.extend_from_slice(&0u64.to_be_bytes());
        hostile.push(FLAG_START | FLAG_END);
        hostile.extend_from_slice(&5_000u32.to_be_bytes());
        hostile.extend_from_slice(b"abc");

        h.inject(&server_line(&data(Uuid::nil(), &hostile)));
        let err = s.recv().await.unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)), "{err:?}");
        assert!(
            err.to_string()
                .contains("PowerShell sent more than 1024 bytes of data that were not received"),
            "{err}"
        );
        let again = s.send(Uuid::nil(), b"a").await.unwrap_err();
        assert_eq!(again.to_string(), err.to_string());
    }

    #[tokio::test]
    async fn partial_fragment_bytes_count_against_queue_limit_and_are_freed_on_close_ack()
    -> Result<()> {
        let (fake, h) = FakePwsh::new();
        let mut s = OutOfProcSession::new(fake).with_max_queued_bytes(1024);
        s.send(P1, b"x").await?;

        let start_only = Fragment {
            object_id: 9,
            fragment_id: 0,
            start: true,
            end: false,
            blob: b"hi".to_vec(),
        }
        .encode();
        h.inject(&server_line(&data(P1, &start_only)));
        let _ = s.recv().await?;
        assert!(s.object_ids.contains_key(&(P1, 9)));
        assert_eq!(s.inbound_bytes, QUEUE_ENTRY_OVERHEAD);

        h.inject(&server_line(&data(P1, &[0xAAu8; 15])));
        s.send(P1, b"y").await?;
        assert!(s.partial_fragments.contains_key(&P1));
        assert_eq!(s.inbound_bytes, 15 + 2 * QUEUE_ENTRY_OVERHEAD);

        // Switching to P2 closes P1; CloseAck(P1) releases P1's partial buffer
        // and in-flight object-id mapping.
        s.send(P2, b"z").await?;
        assert!(!s.partial_fragments.contains_key(&P1));
        assert!(!s.object_ids.contains_key(&(P1, 9)));
        assert_eq!(s.inbound_bytes, 0);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_mode_keeps_multiple_commands_open_signals_and_closes_individually()
    -> Result<()> {
        let (mut s, h) = session();
        s.set_concurrent_mode(true);
        h.set_pipelines_run_forever(true);

        s.send(P1, b"p1").await?;
        s.send(P2, b"p2").await?;
        assert_eq!(s.open_commands, vec![P1, P2]);
        assert!(h.open_pipelines().contains(&P1));
        assert!(h.open_pipelines().contains(&P2));

        // Signal only P1 and close only P1: P2 stays open on the server.
        s.signal_command(P1).await?;
        s.close_command(P1).await?;
        assert_eq!(s.open_commands, vec![P2]);
        assert!(!h.open_pipelines().contains(&P1));
        assert!(h.open_pipelines().contains(&P2));

        // Re-closing an already-closed command is a no-op.
        s.close_command(P1).await?;
        s.signal_command(P1).await?;

        s.close_command(P2).await?;
        assert_eq!(s.open_commands, Vec::<Uuid>::new());
        s.close().await?;
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }

    #[tokio::test]
    async fn close_session_closes_all_open_concurrent_commands_before_pool_close() -> Result<()> {
        let (mut s, h) = session();
        s.set_concurrent_mode(true);
        s.send(P1, b"a").await?;
        s.send(P2, b"b").await?;
        assert_eq!(s.open_commands, vec![P1, P2]);

        s.close().await?;
        assert_eq!(s.open_commands, Vec::<Uuid>::new());
        let written = h.written();
        assert_eq!(
            written[written.len() - 3..],
            [
                line(&Packet::Close(P2)),
                line(&Packet::Close(P1)),
                line(&Packet::Close(Uuid::nil())),
            ]
        );
        assert!(h.violations().is_empty(), "{:?}", h.violations());
        Ok(())
    }
}
