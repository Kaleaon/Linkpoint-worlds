use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use loro::{ExportMode, LoroDoc, VersionVector};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{watch, Semaphore};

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
