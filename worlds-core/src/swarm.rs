//! Multi-peer swarm networking (`iroh-gossip`) supporting both direct QUIC
//! stream snapshot sync (`start_planet_swarm`) and bounded [`CrdtWorker`]
//! offloaded gossip loops (`run_planet_swarm`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use iroh::{Endpoint, EndpointId};
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use loro::LoroDoc;
use n0_future::StreamExt;
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::crdt_worker::{CrdtHandle, TryImportError};
use crate::sync::{sync_with_fallback, SyncConfig, SyncResult};

/// Default gossip topic for personal planet swarms.
pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

/// Gossip frame tag for live incremental CRDT diffs.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Gossip frame tag for ephemeral 64-byte [`AvatarFrame`] payloads.
pub const MSG_AVATAR_POS: u8 = 0x02;
/// Wire tag requesting a full CRDT snapshot broadcast from existing peers
/// (used by [`run_planet_swarm`]).
pub const MSG_SYNC_REQ: u8 = 0x03;
/// Deprecated sync request tag (0x03). Never broadcast and explicitly ignored
/// on receipt in [`start_planet_swarm`].
pub const DEPRECATED_MSG_SYNC_REQ: u8 = 0x03;

/// 64-byte avatar frame payload: `[32B origin EndpointId][12B pos][16B rot][4B tick]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    /// Encodes the frame with a leading [`MSG_AVATAR_POS`] tag (65 bytes total).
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

    /// Decodes a 64-byte avatar frame payload (after stripping the tag byte).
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

/// Coalesces overlapping `MSG_SYNC_REQ` bursts so at most one snapshot export
/// and broadcast is in flight at any time, preventing snapshot floods from
/// saturating the bounded [`crate::crdt_worker::CrdtWorker`] channel or worker
/// thread.
#[derive(Clone, Default)]
pub struct SyncCoalescer {
    in_flight: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// RAII guard that releases [`SyncCoalescer`] when an in-flight snapshot
/// operation completes or is cancelled.
pub struct SyncGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

impl SyncCoalescer {
    /// Creates a new [`SyncCoalescer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests a snapshot export. Returns `true` if a new export was scheduled
    /// or `false` if this request was coalesced into an already in-flight
    /// snapshot export.
    pub fn request(&self) -> bool {
        if !self.in_flight.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
            true
        } else {
            false
        }
    }

    /// Waits for the next coalesced sync request and returns an RAII
    /// [`SyncGuard`] that clears the in-flight flag when dropped.
    pub async fn wait_for_request(&self) -> SyncGuard {
        self.notify.notified().await;
        SyncGuard {
            in_flight: Arc::clone(&self.in_flight),
        }
    }
}

/// Runs the multi-peer planet gossip swarm with all CRDT work offloaded to
/// `crdt`.
///
/// - Incoming `MSG_CRDT_DIFF` messages are submitted via
///   [`CrdtHandle::try_import`]; excess diffs are dropped with a warning if the
///   bounded channel fills so `MSG_AVATAR_POS` decoding never blocks.
/// - Overlapping `MSG_SYNC_REQ` messages are coalesced via [`SyncCoalescer`]
///   and exported asynchronously on a dedicated broadcast task.
/// - Local `edit_sim` mutations route through [`CrdtHandle`].
/// - On shutdown, all spawned tasks are aborted and awaited and `CrdtHandle` is
///   dropped so the blocking worker exits cleanly.
pub async fn run_planet_swarm(
    role: &'static str,
    my_id: EndpointId,
    crdt: CrdtHandle,
    mut diff_rx: mpsc::Receiver<Vec<u8>>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
) -> Result<()> {
    println!("Waiting to join gossip swarm...");
    receiver.joined().await?;
    println!("Joined swarm as {my_id}!");

    if role == "joiner" {
        sender
            .broadcast(Bytes::from_static(&[MSG_SYNC_REQ]))
            .await?;
    }

    let diff_sender = sender.clone();
    let crdt_out_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            let mut framed = Vec::with_capacity(1 + diff.len());
            framed.push(MSG_CRDT_DIFF);
            framed.extend_from_slice(&diff);
            let _ = diff_sender.broadcast(Bytes::from(framed)).await;
        }
    });

    let avatar_sender = sender.clone();
    let avatar_out_task = tokio::spawn(async move {
        let mut tick = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_millis(66));
        loop {
            interval.tick().await;
            let angle = tick as f32 * 0.05;
            let frame = AvatarFrame {
                origin: my_id,
                pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick,
            };
            let _ = avatar_sender.broadcast(frame.encode()).await;
            tick += 1;
        }
    });

    let edit_crdt = crdt.clone();
    let edit_sim = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(4));
        loop {
            interval.tick().await;
            let key = format!("{}_{}", &my_id.to_string()[..6], count);
            if edit_crdt
                .insert_map_i64("props", key, count as i64)
                .await
                .is_err()
            {
                break;
            }
            count += 1;
        }
    });

    let sync_coalescer = SyncCoalescer::new();
    let sync_task_coalescer = sync_coalescer.clone();
    let sync_crdt = crdt.clone();
    let sync_sender = sender.clone();
    let sync_task = tokio::spawn(async move {
        loop {
            let _guard = sync_task_coalescer.wait_for_request().await;
            match sync_crdt.export_snapshot().await {
                Ok(snap) => {
                    let mut framed = Vec::with_capacity(1 + snap.len());
                    framed.push(MSG_CRDT_DIFF);
                    framed.extend_from_slice(&snap);
                    let _ = sync_sender.broadcast(Bytes::from(framed)).await;
                }
                Err(err) => {
                    warn!(error = %err, "snapshot export failed in swarm sync task");
                    break;
                }
            }
        }
    });

    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();

    while let Some(event) = receiver.next().await {
        if let Event::Received(msg) = event? {
            let Some((&tag, payload)) = msg.content.split_first() else {
                continue;
            };

            match tag {
                MSG_CRDT_DIFF => match crdt.try_import(payload.to_vec()) {
                    Ok(()) => {
                        debug!(bytes = payload.len(), "[CRDT] queued gossip diff import");
                    }
                    Err(TryImportError::Full) => {
                        warn!(
                            bytes = payload.len(),
                            "CRDT worker channel full; dropping excess gossip MSG_CRDT_DIFF"
                        );
                    }
                    Err(TryImportError::Closed) => {
                        warn!("CRDT worker closed while receiving gossip MSG_CRDT_DIFF");
                        break;
                    }
                },
                MSG_AVATAR_POS => {
                    if let Some(frame) = AvatarFrame::decode(payload) {
                        let entry = last_ticks.entry(frame.origin).or_insert(0);
                        if frame.tick > *entry {
                            *entry = frame.tick;
                            if frame.tick % 15 == 0 {
                                debug!(
                                    origin = %&frame.origin.to_string()[..6],
                                    tick = frame.tick,
                                    pos = ?frame.pos,
                                    "[AVATAR]"
                                );
                            }
                        }
                    }
                }
                MSG_SYNC_REQ if !sync_coalescer.request() => {
                    debug!("coalesced overlapping MSG_SYNC_REQ into in-flight snapshot export");
                }
                _ => {}
            }
        }
    }

    crdt_out_task.abort();
    avatar_out_task.abort();
    edit_sim.abort();
    sync_task.abort();

    let _ = crdt_out_task.await;
    let _ = avatar_out_task.await;
    let _ = edit_sim.await;
    let _ = sync_task.await;
    drop(crdt);

    Ok(())
}

/// Atomic counters for observing gossip swarm traffic and CRDT import counts.
#[derive(Debug, Default)]
pub struct SwarmMetrics {
    pub gossip_crdt_imports: AtomicUsize,
    pub gossip_broadcasts: AtomicUsize,
    pub sync_imports: AtomicUsize,
    pub buffered_diffs_drained: AtomicUsize,
    pub ignored_sync_reqs: AtomicUsize,
    pub avatar_frames_received: AtomicUsize,
}

impl SwarmMetrics {
    pub fn gossip_crdt_imports(&self) -> usize {
        self.gossip_crdt_imports.load(Ordering::Relaxed)
    }

    pub fn gossip_broadcasts(&self) -> usize {
        self.gossip_broadcasts.load(Ordering::Relaxed)
    }

    pub fn sync_imports(&self) -> usize {
        self.sync_imports.load(Ordering::Relaxed)
    }

    pub fn total_doc_imports(&self) -> usize {
        self.gossip_crdt_imports() + self.sync_imports()
    }

    pub fn buffered_diffs_drained(&self) -> usize {
        self.buffered_diffs_drained.load(Ordering::Relaxed)
    }

    pub fn ignored_sync_reqs(&self) -> usize {
        self.ignored_sync_reqs.load(Ordering::Relaxed)
    }
}

/// Role of a peer in the planet swarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwarmRole {
    Host,
    Joiner,
}

/// Handle to a running planet swarm session.
pub struct SwarmHandle {
    pub sender: GossipSender,
    pub metrics: Arc<SwarmMetrics>,
    pub sync_result: Option<SyncResult>,
    neighbors_rx: watch::Receiver<HashSet<EndpointId>>,
    _local_sub: loro::Subscription,
    crdt_out_task: JoinHandle<()>,
    recv_task: JoinHandle<()>,
}

impl SwarmHandle {
    /// Current snapshot of active `iroh-gossip` neighbors.
    pub fn neighbors(&self) -> HashSet<EndpointId> {
        self.neighbors_rx.borrow().clone()
    }

    /// Abort background swarm tasks cleanly.
    pub fn abort(&self) {
        self.crdt_out_task.abort();
        self.recv_task.abort();
    }
}

impl Drop for SwarmHandle {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Subscribe to `topic` over `iroh-gossip`, buffer live `MSG_CRDT_DIFF` frames while
/// running direct 1-to-1 QUIC stream sync (for joiners), import the initial sync payload,
/// drain all buffered diffs, and then transition into normal live diff processing.
///
/// `MSG_SYNC_REQ` is never broadcast and any incoming `0x03` frame on gossip is ignored.
pub async fn start_planet_swarm(
    role: SwarmRole,
    endpoint: Endpoint,
    gossip: &Gossip,
    topic: TopicId,
    bootstrap_peers: Vec<EndpointId>,
    doc: Arc<LoroDoc>,
    sync_config: SyncConfig,
) -> Result<SwarmHandle> {
    let my_id = endpoint.id();
    let metrics = Arc::new(SwarmMetrics::default());

    let (diff_tx, mut diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let local_sub = doc.subscribe_local_update(Box::new(move |diff_bytes| {
        let _ = diff_tx.send(diff_bytes.to_vec());
        true
    }));

    // Requirement 3: Subscribe to the gossip topic BEFORE starting stream sync.
    let (sender, mut receiver) = gossip
        .subscribe(topic, bootstrap_peers.clone())
        .await?
        .split();

    if role == SwarmRole::Joiner {
        receiver.joined().await?;
    }

    let initial_neighbors: HashSet<EndpointId> = receiver.neighbors().collect();
    let (neighbors_tx, neighbors_rx) = watch::channel(initial_neighbors);

    // Outbound live incremental CRDT diff broadcaster (gossip is strictly for small live diffs
    // and ephemeral avatar frames).
    let diff_sender = sender.clone();
    let out_metrics = Arc::clone(&metrics);
    let crdt_out_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            let mut framed = Vec::with_capacity(1 + diff.len());
            framed.push(MSG_CRDT_DIFF);
            framed.extend_from_slice(&diff);
            if diff_sender.broadcast(Bytes::from(framed)).await.is_ok() {
                out_metrics
                    .gossip_broadcasts
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    });

    // If joining, spawn direct QUIC stream sync concurrently while the gossip loop buffers
    // live MSG_CRDT_DIFF frames and tracks live NeighborUp/NeighborDown events.
    let (ready_tx, ready_rx) = oneshot::channel::<Result<Option<SyncResult>>>();
    let sync_result_rx = if role == SwarmRole::Joiner {
        let (tx, rx) = oneshot::channel::<Result<SyncResult>>();
        let local_vv = doc.oplog_vv();
        let mut sync_neighbors_rx = neighbors_rx.clone();
        let sync_endpoint = endpoint.clone();
        let sync_bootstrap = bootstrap_peers.clone();
        let cfg = sync_config.clone();
        tokio::spawn(async move {
            let res = sync_with_fallback(
                &sync_endpoint,
                my_id,
                &local_vv,
                &sync_bootstrap,
                &mut sync_neighbors_rx,
                &cfg,
            )
            .await;
            let _ = tx.send(res);
        });
        Some(rx)
    } else {
        None
    };

    let recv_doc = Arc::clone(&doc);
    let recv_metrics = Arc::clone(&metrics);
    let max_buffered = sync_config.max_buffered_diffs;
    let recv_task = tokio::spawn(async move {
        run_gossip_receive_loop(
            &mut receiver,
            recv_doc,
            recv_metrics,
            neighbors_tx,
            sync_result_rx,
            ready_tx,
            max_buffered,
        )
        .await;
    });

    let sync_result = ready_rx
        .await
        .map_err(|_| anyhow!("gossip receive loop terminated before initial sync completed"))??;

    Ok(SwarmHandle {
        sender,
        metrics,
        sync_result,
        neighbors_rx,
        _local_sub: local_sub,
        crdt_out_task,
        recv_task,
    })
}

async fn run_gossip_receive_loop(
    receiver: &mut GossipReceiver,
    doc: Arc<LoroDoc>,
    metrics: Arc<SwarmMetrics>,
    neighbors_tx: watch::Sender<HashSet<EndpointId>>,
    mut sync_result_rx: Option<oneshot::Receiver<Result<SyncResult>>>,
    ready_tx: oneshot::Sender<Result<Option<SyncResult>>>,
    max_buffered_diffs: usize,
) {
    let mut ready_tx = Some(ready_tx);
    let mut is_synced = sync_result_rx.is_none();
    let mut buffered_diffs: Vec<Vec<u8>> = Vec::new();
    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();
    let mut active_neighbors: HashSet<EndpointId> = neighbors_tx.borrow().clone();

    if is_synced {
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(Ok(None));
        }
    }

    loop {
        if !is_synced {
            let rx = sync_result_rx
                .as_mut()
                .expect("sync_result_rx present while !is_synced");
            tokio::select! {
                sync_outcome = rx => {
                    sync_result_rx = None;
                    match sync_outcome {
                        Ok(Ok(sync_res)) => {
                            if let Err(err) = doc.import(&sync_res.payload) {
                                if let Some(tx) = ready_tx.take() {
                                    let _ = tx.send(Err(anyhow!("failed to import initial sync payload: {err}")));
                                }
                                return;
                            }
                            metrics.sync_imports.fetch_add(1, Ordering::Relaxed);

                            // Requirement 6: Drain and import all buffered MSG_CRDT_DIFF frames
                            // before switching to normal live diff processing.
                            for diff in buffered_diffs.drain(..) {
                                if doc.import(&diff).is_ok() {
                                    metrics.gossip_crdt_imports.fetch_add(1, Ordering::Relaxed);
                                    metrics.buffered_diffs_drained.fetch_add(1, Ordering::Relaxed);
                                }
                            }

                            is_synced = true;
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(Ok(Some(sync_res)));
                            }
                        }
                        Ok(Err(err)) => {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(Err(err));
                            }
                            return;
                        }
                        Err(_) => {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(Err(anyhow!("sync task dropped before completing")));
                            }
                            return;
                        }
                    }
                }
                event = receiver.next() => {
                    match event {
                        Some(Ok(ev)) => {
                            handle_gossip_event(
                                ev,
                                false,
                                &doc,
                                &metrics,
                                &mut active_neighbors,
                                &neighbors_tx,
                                &mut buffered_diffs,
                                max_buffered_diffs,
                                &mut last_ticks,
                            );
                        }
                        Some(Err(_)) | None => {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(Err(anyhow!("gossip receiver closed during sync")));
                            }
                            return;
                        }
                    }
                }
            }
        } else {
            match receiver.next().await {
                Some(Ok(ev)) => {
                    handle_gossip_event(
                        ev,
                        true,
                        &doc,
                        &metrics,
                        &mut active_neighbors,
                        &neighbors_tx,
                        &mut buffered_diffs,
                        max_buffered_diffs,
                        &mut last_ticks,
                    );
                }
                Some(Err(_)) | None => return,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_gossip_event(
    event: Event,
    is_synced: bool,
    doc: &LoroDoc,
    metrics: &SwarmMetrics,
    active_neighbors: &mut HashSet<EndpointId>,
    neighbors_tx: &watch::Sender<HashSet<EndpointId>>,
    buffered_diffs: &mut Vec<Vec<u8>>,
    max_buffered_diffs: usize,
    last_ticks: &mut HashMap<EndpointId, u32>,
) {
    match event {
        Event::NeighborUp(peer_id) => {
            if active_neighbors.insert(peer_id) {
                let _ = neighbors_tx.send(active_neighbors.clone());
            }
        }
        Event::NeighborDown(peer_id) => {
            if active_neighbors.remove(&peer_id) {
                let _ = neighbors_tx.send(active_neighbors.clone());
            }
        }
        Event::Received(msg) => {
            let Some((&tag, payload)) = msg.content.split_first() else {
                return;
            };

            match tag {
                MSG_CRDT_DIFF => {
                    if is_synced {
                        if doc.import(payload).is_ok() {
                            metrics.gossip_crdt_imports.fetch_add(1, Ordering::Relaxed);
                        }
                    } else if buffered_diffs.len() < max_buffered_diffs {
                        buffered_diffs.push(payload.to_vec());
                    }
                }
                MSG_AVATAR_POS => {
                    if let Some(frame) = AvatarFrame::decode(payload) {
                        let entry = last_ticks.entry(frame.origin).or_insert(0);
                        if frame.tick > *entry {
                            *entry = frame.tick;
                            metrics
                                .avatar_frames_received
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                DEPRECATED_MSG_SYNC_REQ => {
                    // Requirement 2: MSG_SYNC_REQ must NEVER trigger snapshot broadcasts.
                    metrics.ignored_sync_reqs.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_frame_round_trip_65_bytes() {
        let secret = iroh::SecretKey::from_bytes(&[42u8; 32]);
        let origin = secret.public();
        let frame = AvatarFrame {
            origin,
            pos: [1.0, 2.0, 3.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 65);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        let decoded = AvatarFrame::decode(&encoded[1..]).expect("valid 64B payload");
        assert_eq!(decoded, frame);
        assert!(AvatarFrame::decode(&encoded[1..64]).is_none());
    }
}
