use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use loro::{ExportMode, IdSpan, LoroDoc, Subscription, VersionVector};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch, Semaphore};

/// Default bounded capacity for outbound local CRDT update notifications.
pub const DEFAULT_DIFF_CHANNEL_CAPACITY: usize = 64;

/// Default flush interval for coalescing bursty local CRDT commits.
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(16);

/// Default maximum payload size (excluding the 1-byte `MSG_CRDT_DIFF` tag)
/// for `iroh-gossip` broadcasts, derived from `iroh_gossip::DEFAULT_MAX_MESSAGE_SIZE`.
pub const DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES: usize = iroh_gossip::DEFAULT_MAX_MESSAGE_SIZE - 1;

/// Configuration for [`OutboundDiffCoalescer`].
#[derive(Debug, Clone, Copy)]
pub struct CoalescerConfig {
    /// Maximum number of local update buffers retained in the bounded channel
    /// before backpressure collapses them via `VersionVector` catch-up.
    pub channel_capacity: usize,
    /// Interval between flush ticks that drain and coalesce queued commits.
    pub flush_interval: Duration,
    /// Optional per-frame payload byte cap (e.g. `DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES`
    /// for `iroh-gossip`). When `None`, coalesced payloads are not split.
    pub max_payload_bytes: Option<usize>,
}

impl CoalescerConfig {
    /// Preset for reliable 1-to-1 QUIC streams (bounded queue, no small-packet split cap).
    pub fn quic_stream() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: None,
        }
    }

    /// Preset for `iroh-gossip` swarms (bounded queue + message-size splitting).
    pub fn gossip() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: Some(DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES),
        }
    }
}

/// Dedicated ALPN for direct 1-to-1 QUIC stream CRDT snapshot/delta synchronization.
pub const SYNC_ALPN: &[u8] = b"planet-sync/1";

/// Application-level QUIC close codes for sync protocol.
const CLOSE_OK: u32 = 0;
const CLOSE_BUSY: u32 = 1;
const CLOSE_PROTOCOL_ERROR: u32 = 2;

/// Configuration and guardrails for the direct QUIC stream sync protocol.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// Maximum allowed byte size of a snapshot or delta payload frame.
    pub max_payload_bytes: usize,
    /// Maximum allowed byte size of an incoming encoded `VersionVector` frame.
    pub max_vv_bytes: usize,
    /// Timeout applied to connect, stream open/accept, read, write, and close waits.
    pub stream_timeout: Duration,
    /// Maximum number of concurrent outbound sync streams served by a single peer.
    pub max_concurrent_outbound_syncs: usize,
    /// Maximum number of sync attempts across bootstrap peer and gossip neighbors.
    pub max_sync_retries: usize,
    /// How long to wait for a new gossip neighbor when all known peers have failed.
    pub neighbor_wait_timeout: Duration,
    /// Maximum number of `MSG_CRDT_DIFF` frames buffered while initial sync is in flight.
    pub max_buffered_diffs: usize,
    /// Optional artificial delay before writing the outbound sync payload (used in tests).
    pub outbound_delay: Option<Duration>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            max_payload_bytes: 16 * 1024 * 1024, // 16 MiB
            max_vv_bytes: 1024 * 1024,           // 1 MiB
            stream_timeout: Duration::from_secs(10),
            max_concurrent_outbound_syncs: 4,
            max_sync_retries: 5,
            neighbor_wait_timeout: Duration::from_secs(3),
            max_buffered_diffs: 4096,
            outbound_delay: None,
        }
    }
}

/// Bounded outbound CRDT diff coalescer.
///
/// Subscribes to `LoroDoc::subscribe_local_update` using a bounded `mpsc::channel`
/// instead of an unbounded queue. On each flush tick, all pending updates are drained:
/// - If a single commit arrived without backpressure overflow and fits within
///   `max_payload_bytes`, its bytes are forwarded directly.
/// - If multiple commits arrived together (or backpressure caused an overflow),
///   one merged `ExportMode::Updates` payload is exported from the last flushed
///   `VersionVector`.
/// - If `max_payload_bytes` is configured and a payload exceeds the limit, it is
///   split along Loro `IdSpan` boundaries using `ExportMode::UpdatesInRange` so
///   every emitted chunk is a standalone valid Loro update.
pub struct OutboundDiffCoalescer {
    doc: Arc<LoroDoc>,
    rx: mpsc::Receiver<Vec<u8>>,
    overflowed: Arc<AtomicBool>,
    last_sent_vv: Arc<Mutex<VersionVector>>,
    config: CoalescerConfig,
    _subscription: Subscription,
}

impl OutboundDiffCoalescer {
    /// Attach a bounded coalescer to `doc`, initialized at `doc.oplog_vv()`.
    pub fn attach(doc: Arc<LoroDoc>, config: CoalescerConfig) -> Self {
        let capacity = config.channel_capacity.max(1);
        let (tx, rx) = mpsc::channel::<Vec<u8>>(capacity);
        let overflowed = Arc::new(AtomicBool::new(false));
        let overflow_flag = Arc::clone(&overflowed);
        let initial_vv = doc.oplog_vv();

        let subscription = doc.subscribe_local_update(Box::new(move |diff_bytes| {
            match tx.try_send(diff_bytes.to_vec()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    overflow_flag.store(true, Ordering::Release);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return false;
                }
            }
            true
        }));

        Self {
            doc,
            rx,
            overflowed,
            last_sent_vv: Arc::new(Mutex::new(initial_vv)),
            config,
            _subscription: subscription,
        }
    }

    /// Record remote operations already present in `doc` (e.g. after `doc.import`)
    /// so subsequent coalesced exports do not redundantly re-send remote ops.
    pub fn advance_remote_vv(&self, vv: &VersionVector) {
        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(vv);
    }

    /// Returns a clone of the shared `last_sent_vv` handle for reader tasks that
    /// call `doc.import` concurrently.
    pub fn shared_last_sent_vv(&self) -> Arc<Mutex<VersionVector>> {
        Arc::clone(&self.last_sent_vv)
    }

    /// Configured flush interval.
    pub fn flush_interval(&self) -> Duration {
        self.config.flush_interval
    }

    /// Wait for the next flush tick or at least one queued update, then drain
    /// all currently queued updates and produce 0..N outbound CRDT payloads.
    ///
    /// Returns `Ok(None)` when the channel is closed and no pending overflow remains.
    pub async fn next_batch(&mut self) -> Result<Option<Vec<Vec<u8>>>> {
        // Wait for either the first queued update or a periodic flush check when
        // backpressure overflowed the channel.
        let first = if self.overflowed.load(Ordering::Acquire) {
            self.rx.try_recv().ok()
        } else {
            match self.rx.recv().await {
                Some(first) => Some(first),
                None => {
                    if !self.overflowed.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    None
                }
            }
        };

        // Allow bursty commits within the same flush window to accumulate before
        // draining, if a non-zero flush interval is configured.
        if !self.config.flush_interval.is_zero() {
            tokio::time::sleep(self.config.flush_interval).await;
        }

        self.drain_and_coalesce(first)
    }

    /// Synchronously drain all currently queued updates and produce coalesced payloads.
    pub fn flush_now(&mut self) -> Result<Vec<Vec<u8>>> {
        let first = self.rx.try_recv().ok();
        Ok(self.drain_and_coalesce(first)?.unwrap_or_default())
    }

    fn drain_and_coalesce(&mut self, first: Option<Vec<u8>>) -> Result<Option<Vec<Vec<u8>>>> {
        let mut drained_count = 0usize;
        let mut single_diff = None;

        if let Some(buf) = first {
            drained_count = 1;
            single_diff = Some(buf);
        }

        while let Ok(buf) = self.rx.try_recv() {
            drained_count += 1;
            // Once we have >1 update we will export one merged `ExportMode::Updates`.
            single_diff = None;
            let _ = buf;
        }

        let did_overflow = self.overflowed.swap(false, Ordering::AcqRel);
        if drained_count == 0 && !did_overflow {
            return Ok(Some(Vec::new()));
        }

        let from_vv = self.last_sent_vv.lock().unwrap().clone();
        let current_vv = self.doc.oplog_vv();

        let payloads = if drained_count == 1 && !did_overflow {
            let diff = single_diff.expect("single_diff set when drained_count == 1");
            match self.config.max_payload_bytes {
                Some(limit) if diff.len() > limit => {
                    export_coalesced_updates(&self.doc, &from_vv, &current_vv, Some(limit))?
                }
                _ => vec![diff],
            }
        } else {
            export_coalesced_updates(
                &self.doc,
                &from_vv,
                &current_vv,
                self.config.max_payload_bytes,
            )?
        };

        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(&current_vv);

        Ok(Some(payloads))
    }
}

/// Export all operations between `from_vv` and `to_vv` as a single merged
/// `ExportMode::Updates` payload, splitting via `ExportMode::UpdatesInRange`
/// if `max_payload_bytes` is exceeded.
pub fn export_coalesced_updates(
    doc: &LoroDoc,
    from_vv: &VersionVector,
    to_vv: &VersionVector,
    max_payload_bytes: Option<usize>,
) -> Result<Vec<Vec<u8>>> {
    let spans = delta_spans(from_vv, to_vv);
    if spans.is_empty() {
        return Ok(Vec::new());
    }

    let merged = doc.export(ExportMode::updates(from_vv))?;
    match max_payload_bytes {
        None => Ok(vec![merged]),
        Some(limit) if merged.len() <= limit => Ok(vec![merged]),
        Some(limit) => {
            let mut out = Vec::new();
            for span in spans {
                split_span_into_chunks(doc, span, limit, &mut out)?;
            }
            Ok(out)
        }
    }
}

fn delta_spans(from_vv: &VersionVector, to_vv: &VersionVector) -> Vec<IdSpan> {
    let mut spans = Vec::new();
    for (&peer, &to_counter) in to_vv.iter() {
        let from_counter = from_vv.get(&peer).copied().unwrap_or(0);
        if to_counter > from_counter {
            spans.push(IdSpan::new(peer, from_counter, to_counter));
        }
    }
    spans
}

fn split_span_into_chunks(
    doc: &LoroDoc,
    span: IdSpan,
    max_payload_bytes: usize,
    out: &mut Vec<Vec<u8>>,
) -> Result<()> {
    let bytes = doc.export(ExportMode::UpdatesInRange {
        spans: Cow::Borrowed(&[span]),
    })?;

    let len = span.counter.end - span.counter.start;
    if bytes.len() <= max_payload_bytes || len <= 1 {
        out.push(bytes);
        return Ok(());
    }

    let mid = span.counter.start + len / 2;
    let left = IdSpan::new(span.peer, span.counter.start, mid);
    let right = IdSpan::new(span.peer, mid, span.counter.end);
    split_span_into_chunks(doc, left, max_payload_bytes, out)?;
    split_span_into_chunks(doc, right, max_payload_bytes, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::{VoxelEdit, WorldCrdt};

    #[test]
    fn coalesces_multiple_commits_into_single_payload() {
        let world = WorldCrdt::new(1, 64.0);
        let doc = Arc::new(world.doc);
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let props = doc.get_map("props");
        for i in 0..10 {
            props.insert(&format!("k{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(
            payloads.len(),
            1,
            "10 queued commits should coalesce into 1 frame"
        );

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn bounded_channel_overflow_recovers_all_commits() {
        let world = WorldCrdt::new(2, 64.0);
        let doc = Arc::new(world.doc);
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 2,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let props = doc.get_map("props");
        for i in 0..25 {
            props.insert(&format!("item_{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(
            payloads.len(),
            1,
            "overflowed bounded queue must coalesce into 1 catch-up frame"
        );

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn splits_large_coalesced_payload_for_gossip_limit() {
        let world = WorldCrdt::new(3, 64.0);
        let doc = Arc::new(world.doc);
        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let limit = 1024;
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: Some(limit),
            },
        );

        // Write enough voxels in one batch so the diff exceeds 1024 bytes.
        let mut edits = Vec::new();
        for x in 0..16u8 {
            for y in 0..16u8 {
                edits.push(VoxelEdit::new([0, 0, 0], [x, y, 0], (x as u16) + 1, 500));
            }
        }
        WorldCrdt::set_voxels_batch_on_doc(&doc, &edits);

        let payloads = coalescer.flush_now().unwrap();
        assert!(
            payloads.len() > 1,
            "large payload should be split into multiple gossip frames"
        );
        for chunk in &payloads {
            assert!(
                chunk.len() <= limit,
                "split chunk {} bytes exceeded limit {} bytes",
                chunk.len(),
                limit
            );
            remote.import(chunk).unwrap();
        }

        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }
}

/// Atomic counters for observing sync handler behavior and verifying acceptance criteria.
#[derive(Debug, Default)]
pub struct SyncMetrics {
    pub snapshots_served: AtomicUsize,
    pub deltas_served: AtomicUsize,
    pub bytes_sent: AtomicUsize,
    pub rejected_concurrency: AtomicUsize,
    pub rejected_invalid: AtomicUsize,
    pub active_outbound: AtomicUsize,
    pub peak_concurrent_outbound: AtomicUsize,
}

impl SyncMetrics {
    pub fn snapshots_served(&self) -> usize {
        self.snapshots_served.load(Ordering::Relaxed)
    }

    pub fn deltas_served(&self) -> usize {
        self.deltas_served.load(Ordering::Relaxed)
    }

    pub fn total_syncs_served(&self) -> usize {
        self.snapshots_served() + self.deltas_served()
    }

    pub fn bytes_sent(&self) -> usize {
        self.bytes_sent.load(Ordering::Relaxed)
    }

    pub fn rejected_concurrency(&self) -> usize {
        self.rejected_concurrency.load(Ordering::Relaxed)
    }

    pub fn rejected_invalid(&self) -> usize {
        self.rejected_invalid.load(Ordering::Relaxed)
    }

    pub fn peak_concurrent_outbound(&self) -> usize {
        self.peak_concurrent_outbound.load(Ordering::Relaxed)
    }

    fn record_active_enter(&self) {
        let current = self.active_outbound.fetch_add(1, Ordering::SeqCst) + 1;
        let mut peak = self.peak_concurrent_outbound.load(Ordering::SeqCst);
        while current > peak {
            match self.peak_concurrent_outbound.compare_exchange_weak(
                peak,
                current,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }
    }

    fn record_active_exit(&self) {
        self.active_outbound.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ActiveOutboundGuard {
    metrics: Arc<SyncMetrics>,
}

impl Drop for ActiveOutboundGuard {
    fn drop(&mut self) {
        self.metrics.record_active_exit();
    }
}

/// Write a length-prefixed frame (`u32` big-endian length + payload), matching Section 6 framing,
/// while enforcing `max_bytes` and `timeout`.
pub async fn write_framed<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
    timeout: Duration,
) -> Result<()> {
    if payload.len() > max_bytes {
        bail!(
            "outbound frame size {} exceeds limit {}",
            payload.len(),
            max_bytes
        );
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| anyhow!("frame size {} exceeds u32::MAX", payload.len()))?;

    tokio::time::timeout(timeout, async {
        writer.write_u32(len).await?;
        if !payload.is_empty() {
            writer.write_all(payload).await?;
        }
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| anyhow!("timed out writing framed payload ({} bytes)", payload.len()))??;

    Ok(())
}

/// Read a length-prefixed frame (`u32` big-endian length + payload), enforcing `max_bytes`
/// before allocation and bounding reads with `timeout`.
pub async fn read_framed<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let len = tokio::time::timeout(timeout, reader.read_u32())
        .await
        .map_err(|_| anyhow!("timed out reading frame length prefix"))?? as usize;

    if len > max_bytes {
        bail!("incoming frame size {len} exceeds limit {max_bytes}");
    }

    let mut buf = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(timeout, reader.read_exact(&mut buf))
            .await
            .map_err(|_| anyhow!("timed out reading framed payload ({len} bytes)"))??;
    }

    Ok(buf)
}

/// Direct QUIC stream sync responder registered on `iroh::protocol::Router` under [`SYNC_ALPN`].
#[derive(Debug, Clone)]
pub struct SyncProtocolHandler {
    doc: Arc<LoroDoc>,
    config: SyncConfig,
    outbound_permits: Arc<Semaphore>,
    metrics: Arc<SyncMetrics>,
}

impl SyncProtocolHandler {
    pub fn new(doc: Arc<LoroDoc>, config: SyncConfig) -> Self {
        let permits = config.max_concurrent_outbound_syncs.max(1);
        Self {
            doc,
            config,
            outbound_permits: Arc::new(Semaphore::new(permits)),
            metrics: Arc::new(SyncMetrics::default()),
        }
    }

    pub fn metrics(&self) -> Arc<SyncMetrics> {
        Arc::clone(&self.metrics)
    }

    async fn handle_connection(&self, connection: Connection) -> Result<()> {
        let _permit = match self.outbound_permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.metrics
                    .rejected_concurrency
                    .fetch_add(1, Ordering::Relaxed);
                connection.close(CLOSE_BUSY.into(), b"sync-concurrency-limit");
                bail!("outbound sync concurrency limit reached");
            }
        };

        self.metrics.record_active_enter();
        let _active_guard = ActiveOutboundGuard {
            metrics: Arc::clone(&self.metrics),
        };

        let (mut send, mut recv) =
            tokio::time::timeout(self.config.stream_timeout, connection.accept_bi())
                .await
                .map_err(|_| anyhow!("timed out accepting sync bi-stream"))??;

        let vv_bytes = match read_framed(
            &mut recv,
            self.config.max_vv_bytes,
            self.config.stream_timeout,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(err) => {
                self.metrics
                    .rejected_invalid
                    .fetch_add(1, Ordering::Relaxed);
                connection.close(CLOSE_PROTOCOL_ERROR.into(), b"invalid-vv-frame");
                return Err(err);
            }
        };

        let (payload, is_snapshot) = if vv_bytes.is_empty() {
            (
                self.doc
                    .export(ExportMode::Snapshot)
                    .context("failed to export Loro snapshot")?,
                true,
            )
        } else {
            let vv = match VersionVector::decode(&vv_bytes) {
                Ok(vv) => vv,
                Err(err) => {
                    self.metrics
                        .rejected_invalid
                        .fetch_add(1, Ordering::Relaxed);
                    connection.close(CLOSE_PROTOCOL_ERROR.into(), b"invalid-vv");
                    bail!("failed to decode peer VersionVector: {err}");
                }
            };
            if vv.is_empty() {
                (
                    self.doc
                        .export(ExportMode::Snapshot)
                        .context("failed to export Loro snapshot")?,
                    true,
                )
            } else {
                (
                    self.doc
                        .export(ExportMode::updates(&vv))
                        .context("failed to export Loro incremental updates")?,
                    false,
                )
            }
        };

        if let Some(delay) = self.config.outbound_delay {
            tokio::time::sleep(delay).await;
        }

        if let Err(err) = write_framed(
            &mut send,
            &payload,
            self.config.max_payload_bytes,
            self.config.stream_timeout,
        )
        .await
        {
            self.metrics
                .rejected_invalid
                .fetch_add(1, Ordering::Relaxed);
            connection.close(CLOSE_PROTOCOL_ERROR.into(), b"payload-write-failed");
            return Err(err);
        }

        send.finish()?;

        if is_snapshot {
            self.metrics
                .snapshots_served
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.metrics.deltas_served.fetch_add(1, Ordering::Relaxed);
        }
        self.metrics
            .bytes_sent
            .fetch_add(payload.len(), Ordering::Relaxed);

        // Wait for the peer to finish reading and close the connection so the last
        // QUIC STREAM frames are never racing with a premature CONNECTION_CLOSE.
        let _ = tokio::time::timeout(self.config.stream_timeout, connection.closed()).await;
        Ok(())
    }
}

impl ProtocolHandler for SyncProtocolHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        if let Err(_err) = self.handle_connection(connection).await {
            // Connection has already been closed with an application error code or dropped.
        }
        Ok(())
    }
}

/// Outcome of a successful direct QUIC stream sync.
#[derive(Debug, Clone)]
pub struct SyncResult {
    pub peer: EndpointId,
    pub payload: Vec<u8>,
    pub attempts: usize,
    pub sent_empty_vv: bool,
}

/// Perform a single direct 1-to-1 QUIC stream sync request to `peer_id`.
pub async fn fetch_sync_from_peer(
    endpoint: &Endpoint,
    peer_id: EndpointId,
    local_vv: &VersionVector,
    config: &SyncConfig,
) -> Result<Vec<u8>> {
    let conn = tokio::time::timeout(config.stream_timeout, endpoint.connect(peer_id, SYNC_ALPN))
        .await
        .map_err(|_| anyhow!("timed out connecting to sync peer {peer_id}"))??;

    let (mut send, mut recv) = tokio::time::timeout(config.stream_timeout, conn.open_bi())
        .await
        .map_err(|_| anyhow!("timed out opening sync bi-stream to {peer_id}"))??;

    let vv_bytes = if local_vv.is_empty() {
        Vec::new()
    } else {
        local_vv.encode()
    };

    write_framed(
        &mut send,
        &vv_bytes,
        config.max_vv_bytes,
        config.stream_timeout,
    )
    .await?;
    send.finish()?;

    let payload = read_framed(&mut recv, config.max_payload_bytes, config.stream_timeout).await?;
    conn.close(CLOSE_OK.into(), b"sync-done");
    Ok(payload)
}

/// Fetch initial world state (snapshot or incremental delta) over a direct QUIC stream,
/// trying `bootstrap_peers` first and falling back to active `iroh-gossip` neighbors
/// with bounded retries.
pub async fn sync_with_fallback(
    endpoint: &Endpoint,
    my_id: EndpointId,
    local_vv: &VersionVector,
    bootstrap_peers: &[EndpointId],
    neighbors_rx: &mut watch::Receiver<HashSet<EndpointId>>,
    config: &SyncConfig,
) -> Result<SyncResult> {
    let sent_empty_vv = local_vv.is_empty();
    let max_retries = config.max_sync_retries.max(1);
    let mut failed_peers: HashSet<EndpointId> = HashSet::new();
    let mut last_error: Option<anyhow::Error> = None;

    for attempt in 1..=max_retries {
        let candidate = pick_next_candidate(
            my_id,
            bootstrap_peers,
            neighbors_rx,
            &failed_peers,
            config.neighbor_wait_timeout,
        )
        .await;

        let Some(peer_id) = candidate else {
            break;
        };

        match fetch_sync_from_peer(endpoint, peer_id, local_vv, config).await {
            Ok(payload) => {
                return Ok(SyncResult {
                    peer: peer_id,
                    payload,
                    attempts: attempt,
                    sent_empty_vv,
                });
            }
            Err(err) => {
                failed_peers.insert(peer_id);
                last_error = Some(err);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow!("no sync peers available after retries")))
}

async fn pick_next_candidate(
    my_id: EndpointId,
    bootstrap_peers: &[EndpointId],
    neighbors_rx: &mut watch::Receiver<HashSet<EndpointId>>,
    failed_peers: &HashSet<EndpointId>,
    wait_timeout: Duration,
) -> Option<EndpointId> {
    // 1. Prefer an untried bootstrap peer first.
    if let Some(&peer) = bootstrap_peers
        .iter()
        .find(|&&p| p != my_id && !failed_peers.contains(&p))
    {
        return Some(peer);
    }

    // 2. Otherwise pick an untried active gossip neighbor.
    if let Some(peer) = neighbors_rx
        .borrow()
        .iter()
        .copied()
        .find(|&p| p != my_id && !failed_peers.contains(&p))
    {
        return Some(peer);
    }

    // 3. Wait bounded time for a new gossip neighbor to come up.
    let deadline = tokio::time::Instant::now() + wait_timeout;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, neighbors_rx.changed()).await {
            Ok(Ok(())) => {
                if let Some(peer) = neighbors_rx
                    .borrow()
                    .iter()
                    .copied()
                    .find(|&p| p != my_id && !failed_peers.contains(&p))
                {
                    return Some(peer);
                }
            }
            _ => break,
        }
    }

    // 4. As a final fallback if all known peers were tried once, retry an active neighbor or bootstrap peer.
    neighbors_rx
        .borrow()
        .iter()
        .copied()
        .find(|&p| p != my_id)
        .or_else(|| bootstrap_peers.iter().copied().find(|&p| p != my_id))
}
