use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use iroh::{Endpoint, EndpointId};
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use loro::LoroDoc;
use n0_future::StreamExt;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::safety::PeerSafetyStore;
use crate::sync::{sync_with_fallback, SyncConfig, SyncResult};

/// Default gossip topic for personal planet swarms.
pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

/// Gossip frame tag for live incremental CRDT diffs.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Gossip frame tag for ephemeral avatar transform frames.
pub const MSG_AVATAR_POS: u8 = 0x02;
/// Deprecated sync request tag (0x03). Never broadcast and explicitly ignored on receipt.
pub const DEPRECATED_MSG_SYNC_REQ: u8 = 0x03;
/// Gossip frame tag for chat messages.
pub const MSG_CHAT: u8 = 0x04;
/// Gossip frame tag for WebRTC voice audio/signaling frames.
pub const MSG_VOICE: u8 = 0x05;

/// Chat message frame: `[32B sender EndpointId][8B timestamp_ms LE][UTF-8 text]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFrame {
    pub sender: EndpointId,
    pub timestamp_ms: u64,
    pub text: String,
}

impl ChatFrame {
    pub fn encode(&self) -> Bytes {
        let text_bytes = self.text.as_bytes();
        let mut buf = Vec::with_capacity(1 + 32 + 8 + text_bytes.len());
        buf.push(MSG_CHAT);
        buf.extend_from_slice(self.sender.as_bytes());
        buf.extend_from_slice(&self.timestamp_ms.to_le_bytes());
        buf.extend_from_slice(text_bytes);
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < 40 {
            return None;
        }
        let sender_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let sender = EndpointId::from_bytes(&sender_bytes).ok()?;
        let timestamp_ms = u64::from_le_bytes(payload[32..40].try_into().ok()?);
        let text = String::from_utf8(payload[40..].to_vec()).ok()?;
        Some(Self {
            sender,
            timestamp_ms,
            text,
        })
    }
}

/// WebRTC voice frame: `[32B sender EndpointId][4B seq LE][opus/webrtc payload]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceFrame {
    pub sender: EndpointId,
    pub seq: u32,
    pub data: Vec<u8>,
}

impl VoiceFrame {
    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(1 + 32 + 4 + self.data.len());
        buf.push(MSG_VOICE);
        buf.extend_from_slice(self.sender.as_bytes());
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.extend_from_slice(&self.data);
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < 36 {
            return None;
        }
        let sender_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let sender = EndpointId::from_bytes(&sender_bytes).ok()?;
        let seq = u32::from_le_bytes(payload[32..36].try_into().ok()?);
        Some(Self {
            sender,
            seq,
            data: payload[36..].to_vec(),
        })
    }
}

/// 64-byte avatar frame: `[32B origin EndpointId][12B pos][16B rot][4B tick]`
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

/// Atomic counters for observing gossip swarm traffic and CRDT import counts.
#[derive(Debug, Default)]
pub struct SwarmMetrics {
    pub gossip_crdt_imports: AtomicUsize,
    pub gossip_broadcasts: AtomicUsize,
    pub sync_imports: AtomicUsize,
    pub buffered_diffs_drained: AtomicUsize,
    pub ignored_sync_reqs: AtomicUsize,
    pub avatar_frames_received: AtomicUsize,
    pub avatar_frames_dropped_blocked: AtomicUsize,
    pub chat_frames_received: AtomicUsize,
    pub chat_frames_dropped_muted: AtomicUsize,
    pub voice_frames_received: AtomicUsize,
    pub voice_frames_dropped_muted: AtomicUsize,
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

    pub fn avatar_frames_received(&self) -> usize {
        self.avatar_frames_received.load(Ordering::Relaxed)
    }

    pub fn avatar_frames_dropped_blocked(&self) -> usize {
        self.avatar_frames_dropped_blocked.load(Ordering::Relaxed)
    }

    pub fn chat_frames_received(&self) -> usize {
        self.chat_frames_received.load(Ordering::Relaxed)
    }

    pub fn chat_frames_dropped_muted(&self) -> usize {
        self.chat_frames_dropped_muted.load(Ordering::Relaxed)
    }

    pub fn voice_frames_received(&self) -> usize {
        self.voice_frames_received.load(Ordering::Relaxed)
    }

    pub fn voice_frames_dropped_muted(&self) -> usize {
        self.voice_frames_dropped_muted.load(Ordering::Relaxed)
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
    pub safety: Arc<PeerSafetyStore>,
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
    start_planet_swarm_with_safety(
        role,
        endpoint,
        gossip,
        topic,
        bootstrap_peers,
        doc,
        sync_config,
        Arc::new(PeerSafetyStore::new()),
    )
    .await
}

/// Same as [`start_planet_swarm`], with an explicit [`PeerSafetyStore`] enforced at the
/// gossip ingress boundary for mute/block rules.
#[allow(clippy::too_many_arguments)]
pub async fn start_planet_swarm_with_safety(
    role: SwarmRole,
    endpoint: Endpoint,
    gossip: &Gossip,
    topic: TopicId,
    bootstrap_peers: Vec<EndpointId>,
    doc: Arc<LoroDoc>,
    sync_config: SyncConfig,
    safety: Arc<PeerSafetyStore>,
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
    let recv_safety = Arc::clone(&safety);
    let max_buffered = sync_config.max_buffered_diffs;
    let recv_task = tokio::spawn(async move {
        run_gossip_receive_loop(
            &mut receiver,
            recv_doc,
            recv_metrics,
            recv_safety,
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
        safety,
        sync_result,
        neighbors_rx,
        _local_sub: local_sub,
        crdt_out_task,
        recv_task,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_gossip_receive_loop(
    receiver: &mut GossipReceiver,
    doc: Arc<LoroDoc>,
    metrics: Arc<SwarmMetrics>,
    safety: Arc<PeerSafetyStore>,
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
                                &safety,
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
                        &safety,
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
    safety: &PeerSafetyStore,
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
                        if safety.is_blocked(frame.origin) {
                            metrics
                                .avatar_frames_dropped_blocked
                                .fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        let entry = last_ticks.entry(frame.origin).or_insert(0);
                        if frame.tick > *entry {
                            *entry = frame.tick;
                            metrics
                                .avatar_frames_received
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                MSG_CHAT => {
                    if let Some(chat) = ChatFrame::decode(payload) {
                        if safety.is_chat_or_voice_suppressed(chat.sender) {
                            metrics
                                .chat_frames_dropped_muted
                                .fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        metrics.chat_frames_received.fetch_add(1, Ordering::Relaxed);
                    }
                }
                MSG_VOICE => {
                    if let Some(voice) = VoiceFrame::decode(payload) {
                        if safety.is_chat_or_voice_suppressed(voice.sender) {
                            metrics
                                .voice_frames_dropped_muted
                                .fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        metrics
                            .voice_frames_received
                            .fetch_add(1, Ordering::Relaxed);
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
