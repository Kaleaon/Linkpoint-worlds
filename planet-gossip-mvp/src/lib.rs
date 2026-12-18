use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use loro::{ExportMode, LoroDoc, VersionVector};
use n0_future::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

pub mod acl_swarm;

pub use acl_swarm::{run_authorized_planet_swarm, SwarmCommand, SwarmEvent};

pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

/// ALPN for unicast bidirectional QUIC CRDT version-vector sync.
pub const PLANET_SYNC_ALPN: &[u8] = b"planet-gossip-sync/1";

pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;

/// Explicit maximum message size configured on `Gossip::builder()`.
pub const MAX_GOSSIP_MESSAGE_SIZE: usize = 64 * 1024;

/// Maximum length-prefixed frame size on the unicast QUIC sync stream (4 MiB).
pub const MAX_SYNC_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default capacity for the bounded outbound CRDT diff channel.
pub const DEFAULT_DIFF_CHANNEL_CAPACITY: usize = 64;

/// Default timeout applied to unicast QUIC sync streams.
pub const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of concurrent inbound unicast sync connections served by
/// `PlanetSyncHandler`.
pub const MAX_CONCURRENT_INBOUND_SYNCS: usize = 4;

/// Error returned when a framed sync message exceeds the configured byte cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFrameError {
    TooLarge { len: usize, max: usize },
}

impl fmt::Display for SyncFrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncFrameError::TooLarge { len, max } => {
                write!(f, "sync frame length {len} exceeds cap of {max} bytes")
            }
        }
    }
}

impl std::error::Error for SyncFrameError {}

/// 64-byte avatar frame: `[32B origin EndpointId][12B pos][16B rot][4B tick]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(1 + 64);
        buf.push(MSG_AVATAR_POS);
        buf.extend_from_slice(self.origin.as_bytes());
        for v in self.pos {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.rot {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&self.tick.to_le_bytes());
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != 64 {
            return None;
        }
        let origin_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let origin = EndpointId::from_bytes(&origin_bytes).ok()?;
        let f = |o: usize| f32::from_le_bytes(payload[o..o + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(payload[60..64].try_into().unwrap());
        Some(Self {
            origin,
            pos: [f(32), f(36), f(40)],
            rot: [f(44), f(48), f(52), f(56)],
            tick,
        })
    }
}

/// Configuration for `planet-gossip-mvp` swarm nodes.
#[derive(Debug, Clone)]
pub struct SwarmConfig {
    pub topic: TopicId,
    pub max_gossip_message_size: usize,
    pub max_sync_frame_bytes: usize,
    pub diff_channel_capacity: usize,
    pub anti_entropy_interval: Duration,
    pub sync_retry_backoff: Duration,
    pub sync_timeout: Duration,
    pub avatar_interval: Duration,
    pub enable_avatar_sim: bool,
    pub enable_edit_sim: bool,
    pub edit_sim_interval: Duration,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            topic: PLANET_TOPIC,
            max_gossip_message_size: MAX_GOSSIP_MESSAGE_SIZE,
            max_sync_frame_bytes: MAX_SYNC_FRAME_BYTES,
            diff_channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            anti_entropy_interval: Duration::from_secs(10),
            sync_retry_backoff: Duration::from_millis(250),
            sync_timeout: DEFAULT_SYNC_TIMEOUT,
            avatar_interval: Duration::from_millis(66),
            enable_avatar_sim: true,
            enable_edit_sim: true,
            edit_sim_interval: Duration::from_secs(4),
        }
    }
}

/// Observable counters for swarm sync, gossip error tracking, and anti-entropy.
#[derive(Debug, Default)]
pub struct SwarmMetrics {
    pub unicast_syncs_initiated: AtomicU64,
    pub unicast_syncs_served: AtomicU64,
    pub unicast_sync_failures: AtomicU64,
    pub anti_entropy_syncs: AtomicU64,
    pub lagged_events: AtomicU64,
    pub gossip_broadcast_errors: AtomicU64,
    pub gossip_import_errors: AtomicU64,
    pub sync_oversized_rejected: AtomicU64,
    pub sync_import_errors: AtomicU64,
    pub backpressure_drops: AtomicU64,
}

/// Writes a length-prefixed frame on a QUIC stream, enforcing `max_bytes`.
pub async fn write_sync_frame<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
) -> Result<()> {
    if payload.len() > max_bytes {
        return Err(SyncFrameError::TooLarge {
            len: payload.len(),
            max: max_bytes,
        }
        .into());
    }
    let len = u32::try_from(payload.len()).context("sync frame length exceeds u32::MAX")?;
    writer.write_u32(len).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a length-prefixed frame on a QUIC stream, rejecting lengths above
/// `max_bytes` *before* allocating.
pub async fn read_sync_frame<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if len > max_bytes {
        return Err(SyncFrameError::TooLarge {
            len,
            max: max_bytes,
        }
        .into());
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Protocol handler registered on `Router` alongside `iroh_gossip::ALPN` to
/// serve unicast bidirectional version-vector CRDT delta syncs.
#[derive(Debug, Clone)]
pub struct PlanetSyncHandler {
    doc: Arc<LoroDoc>,
    max_frame_bytes: usize,
    metrics: Arc<SwarmMetrics>,
    sync_timeout: Duration,
    concurrency: Arc<Semaphore>,
}

impl PlanetSyncHandler {
    pub fn new(doc: Arc<LoroDoc>, max_frame_bytes: usize, metrics: Arc<SwarmMetrics>) -> Self {
        Self::with_timeout(doc, max_frame_bytes, metrics, DEFAULT_SYNC_TIMEOUT)
    }

    pub fn with_timeout(
        doc: Arc<LoroDoc>,
        max_frame_bytes: usize,
        metrics: Arc<SwarmMetrics>,
        sync_timeout: Duration,
    ) -> Self {
        Self {
            doc,
            max_frame_bytes,
            metrics,
            sync_timeout,
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_INBOUND_SYNCS)),
        }
    }

    async fn handle_connection(&self, conn: Connection) -> Result<()> {
        let _permit = match Arc::clone(&self.concurrency).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                conn.close(3u32.into(), b"sync-busy");
                return Err(anyhow!("inbound sync concurrency limit reached"));
            }
        };

        let (mut send, mut recv) = tokio::time::timeout(self.sync_timeout, conn.accept_bi())
            .await
            .map_err(|_| anyhow!("timed out waiting for inbound sync stream"))??;

        // 1. Read initiator's version vector.
        let remote_vv_bytes = match tokio::time::timeout(
            self.sync_timeout,
            read_sync_frame(&mut recv, self.max_frame_bytes),
        )
        .await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                if e.downcast_ref::<SyncFrameError>().is_some() {
                    self.metrics
                        .sync_oversized_rejected
                        .fetch_add(1, Ordering::Relaxed);
                }
                let _ = recv.stop(1u32.into());
                return Err(e);
            }
            Err(_) => {
                let _ = recv.stop(1u32.into());
                return Err(anyhow!("timed out reading remote VersionVector"));
            }
        };

        let remote_vv = match VersionVector::decode(&remote_vv_bytes) {
            Ok(vv) => vv,
            Err(e) => {
                self.metrics
                    .sync_import_errors
                    .fetch_add(1, Ordering::Relaxed);
                let _ = recv.stop(2u32.into());
                return Err(anyhow!("invalid remote VersionVector: {e}"));
            }
        };

        // 2. Send responder's version vector + missing updates delta for initiator.
        let local_vv_bytes = self.doc.oplog_vv().encode();
        tokio::time::timeout(
            self.sync_timeout,
            write_sync_frame(&mut send, &local_vv_bytes, self.max_frame_bytes),
        )
        .await
        .map_err(|_| anyhow!("timed out writing local VersionVector"))??;

        let delta_for_remote = self.doc.export(ExportMode::updates(&remote_vv))?;
        tokio::time::timeout(
            self.sync_timeout,
            write_sync_frame(&mut send, &delta_for_remote, self.max_frame_bytes),
        )
        .await
        .map_err(|_| anyhow!("timed out writing delta for remote"))??;

        // 3. Read initiator's delta for responder and import.
        let delta_from_remote = match tokio::time::timeout(
            self.sync_timeout,
            read_sync_frame(&mut recv, self.max_frame_bytes),
        )
        .await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                if e.downcast_ref::<SyncFrameError>().is_some() {
                    self.metrics
                        .sync_oversized_rejected
                        .fetch_add(1, Ordering::Relaxed);
                }
                let _ = recv.stop(1u32.into());
                return Err(e);
            }
            Err(_) => {
                let _ = recv.stop(1u32.into());
                return Err(anyhow!("timed out reading remote delta"));
            }
        };

        if !delta_from_remote.is_empty() {
            if let Err(e) = self.doc.import(&delta_from_remote) {
                self.metrics
                    .sync_import_errors
                    .fetch_add(1, Ordering::Relaxed);
                let _ = recv.stop(2u32.into());
                return Err(anyhow!("failed to import peer delta: {e}"));
            }
        }

        self.metrics
            .unicast_syncs_served
            .fetch_add(1, Ordering::Relaxed);
        let _ = send.finish();
        // Wait briefly for peer to observe FIN before handler returns.
        let fin_timeout = self.sync_timeout.min(Duration::from_secs(2));
        let _ = tokio::time::timeout(fin_timeout, send.stopped()).await;
        Ok(())
    }
}

impl ProtocolHandler for PlanetSyncHandler {
    async fn accept(&self, conn: Connection) -> std::result::Result<(), AcceptError> {
        if let Err(e) = self.handle_connection(conn).await {
            eprintln!("[SYNC SERVE ERR] {e}");
        }
        Ok(())
    }
}

/// Opens a single bidirectional QUIC stream on `PLANET_SYNC_ALPN` to `peer`,
/// exchanges `LoroDoc::oplog_vv()` version vectors, and streams only the
/// missing `ExportMode::updates` deltas with strict byte caps.
pub async fn sync_with_peer(
    endpoint: &Endpoint,
    peer: impl Into<EndpointAddr>,
    doc: &LoroDoc,
    max_frame_bytes: usize,
    metrics: &SwarmMetrics,
) -> Result<()> {
    let conn = endpoint.connect(peer, PLANET_SYNC_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;

    // 1. Send our version vector.
    let local_vv_bytes = doc.oplog_vv().encode();
    write_sync_frame(&mut send, &local_vv_bytes, max_frame_bytes).await?;

    // 2. Read peer's version vector.
    let peer_vv_bytes = match read_sync_frame(&mut recv, max_frame_bytes).await {
        Ok(b) => b,
        Err(e) => {
            if e.downcast_ref::<SyncFrameError>().is_some() {
                metrics
                    .sync_oversized_rejected
                    .fetch_add(1, Ordering::Relaxed);
            }
            let _ = recv.stop(1u32.into());
            return Err(e);
        }
    };
    let peer_vv = match VersionVector::decode(&peer_vv_bytes) {
        Ok(vv) => vv,
        Err(e) => {
            metrics.sync_import_errors.fetch_add(1, Ordering::Relaxed);
            let _ = recv.stop(2u32.into());
            return Err(anyhow!("invalid peer VersionVector: {e}"));
        }
    };

    // 3. Read peer's delta for us and import.
    let delta_from_peer = match read_sync_frame(&mut recv, max_frame_bytes).await {
        Ok(b) => b,
        Err(e) => {
            if e.downcast_ref::<SyncFrameError>().is_some() {
                metrics
                    .sync_oversized_rejected
                    .fetch_add(1, Ordering::Relaxed);
            }
            let _ = recv.stop(1u32.into());
            return Err(e);
        }
    };
    if !delta_from_peer.is_empty() {
        if let Err(e) = doc.import(&delta_from_peer) {
            metrics.sync_import_errors.fetch_add(1, Ordering::Relaxed);
            let _ = recv.stop(2u32.into());
            return Err(anyhow!("failed to import peer delta: {e}"));
        }
    }

    // 4. Send our missing delta for peer.
    let delta_for_peer = doc.export(ExportMode::updates(&peer_vv))?;
    write_sync_frame(&mut send, &delta_for_peer, max_frame_bytes).await?;
    let _ = send.finish();

    // Wait for responder's FIN so we know it imported our delta before closing the connection.
    let _ = recv.read_to_end(0).await;
    conn.close(0u32.into(), b"sync-done");

    metrics
        .unicast_syncs_initiated
        .fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Initializes a host `LoroDoc` with the default planet seed and radius.
pub fn init_host_doc() -> Result<Arc<LoroDoc>> {
    let doc = Arc::new(LoroDoc::new());
    let world = doc.get_map("world");
    world.insert("seed", 42_i64)?;
    world.insert("radius", 50.0_f64)?;
    doc.commit();
    Ok(doc)
}

/// Spawns `Gossip` with an explicit `max_message_size` and registers both
/// `iroh_gossip::ALPN` and `PLANET_SYNC_ALPN` on a `Router`.
pub fn spawn_gossip_and_router(
    endpoint: Endpoint,
    doc: Arc<LoroDoc>,
    config: &SwarmConfig,
    metrics: Arc<SwarmMetrics>,
) -> (Gossip, Router) {
    let gossip = Gossip::builder()
        .max_message_size(config.max_gossip_message_size)
        .spawn(endpoint.clone());
    let sync_handler = PlanetSyncHandler::with_timeout(
        doc,
        config.max_sync_frame_bytes,
        metrics,
        config.sync_timeout,
    );
    let router = Router::builder(endpoint)
        .accept(iroh_gossip::ALPN, gossip.clone())
        .accept(PLANET_SYNC_ALPN, sync_handler)
        .spawn();
    (gossip, router)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncKind {
    Bootstrap,
    NeighborFallback,
    LagRecovery,
    AntiEntropy,
    Retry,
    BackpressureRecovery,
}

struct SyncOutcome {
    kind: SyncKind,
    peer_id: EndpointId,
    result: Result<()>,
}

#[allow(clippy::too_many_arguments)]
fn spawn_outbound_sync(
    kind: SyncKind,
    peer_id: EndpointId,
    endpoint: &Endpoint,
    doc: &Arc<LoroDoc>,
    max_sync_frame_bytes: usize,
    sync_timeout: Duration,
    metrics: &Arc<SwarmMetrics>,
    sync_result_tx: &mpsc::Sender<SyncOutcome>,
) -> tokio::task::JoinHandle<()> {
    let endpoint = endpoint.clone();
    let doc = Arc::clone(doc);
    let metrics = Arc::clone(metrics);
    let tx = sync_result_tx.clone();
    tokio::spawn(async move {
        let result = match tokio::time::timeout(
            sync_timeout,
            sync_with_peer(&endpoint, peer_id, &doc, max_sync_frame_bytes, &metrics),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(anyhow!(
                "unicast sync with {peer_id} timed out after {sync_timeout:?}"
            )),
        };
        let _ = tx
            .send(SyncOutcome {
                kind,
                peer_id,
                result,
            })
            .await;
    })
}

/// Runs the planet gossip swarm loop with unicast QUIC initial sync, bounded
/// outbound diff channel, explicit broadcast/import error tracking, `Event::Lagged`
/// recovery, and periodic anti-entropy reconciliation.
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm(
    role: &'static str,
    endpoint: Endpoint,
    bootstrap_peers: Vec<EndpointId>,
    doc: Arc<LoroDoc>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
    config: SwarmConfig,
    metrics: Arc<SwarmMetrics>,
    shutdown: CancellationToken,
) -> Result<()> {
    let my_id = endpoint.id();
    let (diff_tx, mut diff_rx) = mpsc::channel::<Vec<u8>>(config.diff_channel_capacity.max(1));
    let sync_notify = Arc::new(Notify::new());

    let sub_metrics = Arc::clone(&metrics);
    let sub_notify = Arc::clone(&sync_notify);
    let _sub = doc.subscribe_local_update(Box::new(move |diff_bytes| {
        match diff_tx.try_send(diff_bytes.to_vec()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                sub_metrics
                    .backpressure_drops
                    .fetch_add(1, Ordering::Relaxed);
                sub_notify.notify_one();
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }));

    println!("[SWARM {my_id}] waiting to join gossip swarm...");
    tokio::select! {
        _ = shutdown.cancelled() => return Ok(()),
        res = receiver.joined() => { res?; }
    }
    println!("[SWARM {my_id}] joined swarm as {role}");

    // Unicast initial sync with bootstrap peer runs on a background task so
    // receiver.next() begins polling immediately without blocking on QUIC sync.
    let (sync_result_tx, mut sync_result_rx) = mpsc::channel::<SyncOutcome>(4);
    let mut active_sync_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut pending_resync: Option<SyncKind> = None;
    let mut initial_sync_pending = false;
    let mut active_neighbors: HashSet<EndpointId> = HashSet::new();
    for &peer in &bootstrap_peers {
        if peer != my_id {
            active_neighbors.insert(peer);
        }
    }
    let bootstrap_target = if role == "joiner" {
        bootstrap_peers.first().copied()
    } else {
        None
    };
    if let Some(bootstrap_id) = bootstrap_target {
        active_sync_task = Some(spawn_outbound_sync(
            SyncKind::Bootstrap,
            bootstrap_id,
            &endpoint,
            &doc,
            config.max_sync_frame_bytes,
            config.sync_timeout,
            &metrics,
            &sync_result_tx,
        ));
    }

    let diff_sender = sender.clone();
    let out_metrics = Arc::clone(&metrics);
    let out_notify = Arc::clone(&sync_notify);
    let max_gossip_size = config.max_gossip_message_size;
    let crdt_out_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if 1 + diff.len() > max_gossip_size {
                out_metrics
                    .gossip_broadcast_errors
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[GOSSIP ERR] CRDT diff ({}B) exceeds max_message_size ({}B); triggering anti-entropy",
                    1 + diff.len(),
                    max_gossip_size
                );
                out_notify.notify_one();
                continue;
            }
            let mut framed = Vec::with_capacity(1 + diff.len());
            framed.push(MSG_CRDT_DIFF);
            framed.extend_from_slice(&diff);
            if let Err(e) = diff_sender.broadcast(Bytes::from(framed)).await {
                out_metrics
                    .gossip_broadcast_errors
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!("[GOSSIP ERR] failed to broadcast CRDT diff: {e}");
                out_notify.notify_one();
            }
        }
    });

    let avatar_out_task = if config.enable_avatar_sim {
        let avatar_sender = sender.clone();
        let avatar_interval = config.avatar_interval;
        Some(tokio::spawn(async move {
            let mut tick = 1_u32;
            let mut interval = tokio::time::interval(avatar_interval);
            loop {
                interval.tick().await;
                let angle = tick as f32 * 0.05;
                let frame = AvatarFrame {
                    origin: my_id,
                    pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick,
                };
                if let Err(e) = avatar_sender.broadcast(frame.encode()).await {
                    eprintln!("[GOSSIP ERR] failed to broadcast avatar frame: {e}");
                }
                tick = tick.wrapping_add(1);
            }
        }))
    } else {
        None
    };

    let edit_sim = if config.enable_edit_sim {
        let edit_doc = Arc::clone(&doc);
        let edit_interval = config.edit_sim_interval;
        Some(tokio::spawn(async move {
            let mut count = 1_u32;
            let mut interval = tokio::time::interval(edit_interval);
            loop {
                interval.tick().await;
                let props = edit_doc.get_map("props");
                let key = format!("{}_{}", &my_id.to_string()[..6], count);
                let _ = props.insert(&key, count as i64);
                edit_doc.commit();
                count += 1;
            }
        }))
    } else {
        None
    };

    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();
    let mut neighbor_cursor: usize = 0;

    let mut anti_entropy_timer = tokio::time::interval(config.anti_entropy_interval);
    anti_entropy_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so anti-entropy runs after the configured interval.
    anti_entropy_timer.tick().await;

    let max_retry_backoff = config
        .sync_retry_backoff
        .saturating_mul(16)
        .max(Duration::from_secs(5));
    let mut current_retry_backoff = config.sync_retry_backoff;
    let retry_sleep = tokio::time::sleep(current_retry_backoff);
    tokio::pin!(retry_sleep);

    let pick_neighbor =
        |neighbors: &HashSet<EndpointId>, cursor: &mut usize| -> Option<EndpointId> {
            if neighbors.is_empty() {
                return None;
            }
            let mut sorted: Vec<EndpointId> = neighbors.iter().copied().collect();
            sorted.sort();
            let idx = *cursor % sorted.len();
            *cursor = cursor.wrapping_add(1);
            Some(sorted[idx])
        };

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                break;
            }
            Some(outcome) = sync_result_rx.recv() => {
                active_sync_task = None;
                match (outcome.kind, outcome.result) {
                    (SyncKind::Bootstrap, Ok(())) => {
                        if outcome.peer_id != my_id {
                            active_neighbors.insert(outcome.peer_id);
                        }
                    }
                    (SyncKind::Bootstrap, Err(e)) => {
                        eprintln!(
                            "[SYNC] bootstrap sync with {} failed ({e}); will retry with NeighborUp peer",
                            outcome.peer_id
                        );
                        metrics
                            .unicast_sync_failures
                            .fetch_add(1, Ordering::Relaxed);
                        initial_sync_pending = true;
                        retry_sleep
                            .as_mut()
                            .reset(tokio::time::Instant::now() + current_retry_backoff);
                        // If a live neighbor (other than the failed bootstrap peer) is
                        // already recorded, drop the failed bootstrap peer and immediately
                        // fall back to the live neighbor.
                        let fallback_peer = active_neighbors
                            .iter()
                            .copied()
                            .filter(|&p| p != outcome.peer_id)
                            .min();
                        if let Some(peer_id) = fallback_peer {
                            active_neighbors.remove(&outcome.peer_id);
                            active_sync_task = Some(spawn_outbound_sync(
                                SyncKind::NeighborFallback,
                                peer_id,
                                &endpoint,
                                &doc,
                                config.max_sync_frame_bytes,
                                config.sync_timeout,
                                &metrics,
                                &sync_result_tx,
                            ));
                        }
                    }
                    (SyncKind::NeighborFallback, Ok(())) => {
                        initial_sync_pending = false;
                    }
                    (SyncKind::NeighborFallback, Err(e)) => {
                        metrics
                            .unicast_sync_failures
                            .fetch_add(1, Ordering::Relaxed);
                        eprintln!("[SYNC] fallback sync with {} failed: {e}", outcome.peer_id);
                    }
                    (SyncKind::LagRecovery, Ok(())) => {
                        metrics.anti_entropy_syncs.fetch_add(1, Ordering::Relaxed);
                    }
                    (SyncKind::LagRecovery, Err(e)) => {
                        metrics.unicast_sync_failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!(
                            "[SYNC] lag recovery sync with {} failed: {e}",
                            outcome.peer_id
                        );
                    }
                    (SyncKind::AntiEntropy, Ok(())) => {
                        metrics.anti_entropy_syncs.fetch_add(1, Ordering::Relaxed);
                        initial_sync_pending = false;
                    }
                    (SyncKind::AntiEntropy, Err(e)) => {
                        metrics.unicast_sync_failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!(
                            "[SYNC] anti-entropy sync with {} failed: {e}",
                            outcome.peer_id
                        );
                    }
                    (SyncKind::Retry, Ok(())) => {
                        initial_sync_pending = false;
                        current_retry_backoff = config.sync_retry_backoff;
                    }
                    (SyncKind::Retry, Err(e)) => {
                        metrics.unicast_sync_failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!("[SYNC] retry sync with {} failed: {e}", outcome.peer_id);
                        current_retry_backoff =
                            (current_retry_backoff * 2).min(max_retry_backoff);
                        retry_sleep
                            .as_mut()
                            .reset(tokio::time::Instant::now() + current_retry_backoff);
                    }
                    (SyncKind::BackpressureRecovery, Ok(())) => {
                        metrics.anti_entropy_syncs.fetch_add(1, Ordering::Relaxed);
                    }
                    (SyncKind::BackpressureRecovery, Err(e)) => {
                        metrics.unicast_sync_failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!(
                            "[SYNC] backpressure/error recovery sync with {} failed: {e}",
                            outcome.peer_id
                        );
                    }
                }
                if active_sync_task.is_none() {
                    if let Some(resync_kind) = pending_resync.take() {
                        if let Some(peer_id) = pick_neighbor(&active_neighbors, &mut neighbor_cursor)
                        {
                            active_sync_task = Some(spawn_outbound_sync(
                                resync_kind,
                                peer_id,
                                &endpoint,
                                &doc,
                                config.max_sync_frame_bytes,
                                config.sync_timeout,
                                &metrics,
                                &sync_result_tx,
                            ));
                        }
                    }
                }
            }
            maybe_event = receiver.next() => {
                let Some(event_res) = maybe_event else {
                    break;
                };
                match event_res {
                    Ok(Event::Received(msg)) => {
                        let Some((&tag, payload)) = msg.content.split_first() else {
                            continue;
                        };
                        match tag {
                            MSG_CRDT_DIFF => {
                                if let Err(e) = doc.import(payload) {
                                    metrics.gossip_import_errors.fetch_add(1, Ordering::Relaxed);
                                    eprintln!("[CRDT ERR] failed to import gossip diff: {e}");
                                }
                            }
                            MSG_AVATAR_POS => {
                                if let Some(frame) = AvatarFrame::decode(payload) {
                                    let entry = last_ticks.entry(frame.origin).or_insert(0);
                                    if frame.tick > *entry {
                                        *entry = frame.tick;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(Event::NeighborUp(peer_id)) => {
                        if peer_id != my_id {
                            active_neighbors.insert(peer_id);
                            if initial_sync_pending && active_sync_task.is_none() {
                                active_sync_task = Some(spawn_outbound_sync(
                                    SyncKind::NeighborFallback,
                                    peer_id,
                                    &endpoint,
                                    &doc,
                                    config.max_sync_frame_bytes,
                                    config.sync_timeout,
                                    &metrics,
                                    &sync_result_tx,
                                ));
                            }
                        }
                    }
                    Ok(Event::NeighborDown(peer_id)) => {
                        active_neighbors.remove(&peer_id);
                    }
                    Ok(Event::Lagged) => {
                        metrics.lagged_events.fetch_add(1, Ordering::Relaxed);
                        eprintln!("[GOSSIP] receiver lagged; running unicast version-vector reconciliation");
                        if active_sync_task.is_none() {
                            if let Some(peer_id) = pick_neighbor(&active_neighbors, &mut neighbor_cursor) {
                                active_sync_task = Some(spawn_outbound_sync(
                                    SyncKind::LagRecovery,
                                    peer_id,
                                    &endpoint,
                                    &doc,
                                    config.max_sync_frame_bytes,
                                    config.sync_timeout,
                                    &metrics,
                                    &sync_result_tx,
                                ));
                            }
                        } else {
                            pending_resync.get_or_insert(SyncKind::LagRecovery);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!("[GOSSIP ERR] receiver stream error: {e}");
                        break;
                    }
                }
            }
            _ = anti_entropy_timer.tick() => {
                if active_sync_task.is_none() {
                    if let Some(peer_id) = pick_neighbor(&active_neighbors, &mut neighbor_cursor) {
                        active_sync_task = Some(spawn_outbound_sync(
                            SyncKind::AntiEntropy,
                            peer_id,
                            &endpoint,
                            &doc,
                            config.max_sync_frame_bytes,
                            config.sync_timeout,
                            &metrics,
                            &sync_result_tx,
                        ));
                    }
                }
            }
            _ = &mut retry_sleep, if initial_sync_pending && active_sync_task.is_none() => {
                if let Some(peer_id) = pick_neighbor(&active_neighbors, &mut neighbor_cursor) {
                    active_sync_task = Some(spawn_outbound_sync(
                        SyncKind::Retry,
                        peer_id,
                        &endpoint,
                        &doc,
                        config.max_sync_frame_bytes,
                        config.sync_timeout,
                        &metrics,
                        &sync_result_tx,
                    ));
                } else {
                    current_retry_backoff = (current_retry_backoff * 2).min(max_retry_backoff);
                    retry_sleep.as_mut().reset(tokio::time::Instant::now() + current_retry_backoff);
                }
            }
            _ = sync_notify.notified() => {
                if active_sync_task.is_none() {
                    if let Some(peer_id) = pick_neighbor(&active_neighbors, &mut neighbor_cursor) {
                        active_sync_task = Some(spawn_outbound_sync(
                            SyncKind::BackpressureRecovery,
                            peer_id,
                            &endpoint,
                            &doc,
                            config.max_sync_frame_bytes,
                            config.sync_timeout,
                            &metrics,
                            &sync_result_tx,
                        ));
                    }
                } else {
                    pending_resync.get_or_insert(SyncKind::BackpressureRecovery);
                }
            }
        }
    }

    if let Some(t) = active_sync_task.take() {
        t.abort();
    }
    crdt_out_task.abort();
    if let Some(t) = avatar_out_task {
        t.abort();
    }
    if let Some(t) = edit_sim {
        t.abort();
    }
    Ok(())
}
