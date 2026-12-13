//! Section 7: Hardened multi-peer swarm scaling (`iroh-gossip` for 8+ players).
//!
//! Preserves `PLANET_TOPIC`, message tag constants (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`,
//! `MSG_SYNC_REQ`), 64-byte `AvatarFrame` payload format, and `LoroDoc` schema while adding:
//! - Multi-peer bootstrap tickets and dynamic peer tracking via `Event::NeighborUp` /
//!   `Event::NeighborDown`.
//! - Surfacing outbound `broadcast` errors, `Event::Lagged`, and stream termination through
//!   `SwarmStatus` with bounded exponential-backoff rejoin against surviving peers.
//! - Single-responder delta sync: `MSG_SYNC_REQ` carries the requester `EndpointId`, retry
//!   `attempt`, and Loro `VersionVector`, retrying with backoff until a reply arrives. Only the
//!   elected responder (lowest active `EndpointId` on attempt 0; next active peer on retry)
//!   replies with `ExportMode::updates(&vv)` instead of every peer broadcasting full snapshots.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use iroh::{Endpoint, EndpointId};
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use loro::{ExportMode, LoroDoc, VersionVector};
use n0_future::{Stream, StreamExt};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::sync::{sync_with_fallback, SyncConfig, SyncResult};

pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SYNC_REQ: u8 = 0x03;
/// Deprecated sync request tag (0x03) alias for direct QUIC stream sync callers.
pub const DEPRECATED_MSG_SYNC_REQ: u8 = 0x03;
pub const MSG_SYNC_RESP: u8 = 0x04;

static SYNC_REPLY_NONCE: AtomicU64 = AtomicU64::new(1);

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

/// Wire payload for `MSG_SYNC_REQ`:
/// `[32B requester EndpointId][4B attempt u32 LE][4B vv_len u32 LE][vv_len B VersionVector]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    pub requester: EndpointId,
    pub attempt: u32,
    pub version_vector: VersionVector,
}

impl SyncRequest {
    pub fn encode(&self) -> Bytes {
        let vv_bytes = self.version_vector.encode();
        let mut buf = Vec::with_capacity(1 + 32 + 4 + 4 + vv_bytes.len());
        buf.push(MSG_SYNC_REQ);
        buf.extend_from_slice(self.requester.as_bytes());
        buf.extend_from_slice(&self.attempt.to_le_bytes());
        buf.extend_from_slice(&(vv_bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(&vv_bytes);
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < 40 {
            return None;
        }
        let requester_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let requester = EndpointId::from_bytes(&requester_bytes).ok()?;
        let attempt = u32::from_le_bytes(payload[32..36].try_into().ok()?);
        let vv_len = u32::from_le_bytes(payload[36..40].try_into().ok()?) as usize;
        if payload.len() != 40 + vv_len {
            return None;
        }
        let version_vector = VersionVector::decode(&payload[40..]).ok()?;
        Some(Self {
            requester,
            attempt,
            version_vector,
        })
    }
}

/// Wire payload for `MSG_SYNC_RESP`:
/// `[32B requester EndpointId][4B attempt u32 LE][8B nonce u64 LE][delta bytes]`.
///
/// The unique `(requester, attempt, nonce)` header prevents `iroh-gossip`'s PlumTree
/// deduplication cache from dropping a delta resync reply whose raw Loro delta bytes
/// match a previously broadcast `MSG_CRDT_DIFF` that a lagged peer missed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncResponse {
    pub requester: EndpointId,
    pub attempt: u32,
    pub nonce: u64,
    pub delta: Vec<u8>,
}

impl SyncResponse {
    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(1 + 32 + 4 + 8 + self.delta.len());
        buf.push(MSG_SYNC_RESP);
        buf.extend_from_slice(self.requester.as_bytes());
        buf.extend_from_slice(&self.attempt.to_le_bytes());
        buf.extend_from_slice(&self.nonce.to_le_bytes());
        buf.extend_from_slice(&self.delta);
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < 44 {
            return None;
        }
        let requester_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let requester = EndpointId::from_bytes(&requester_bytes).ok()?;
        let attempt = u32::from_le_bytes(payload[32..36].try_into().ok()?);
        let nonce = u64::from_le_bytes(payload[36..44].try_into().ok()?);
        let delta = payload[44..].to_vec();
        Some(Self {
            requester,
            attempt,
            nonce,
            delta,
        })
    }
}

/// Deterministic single-responder election.
///
/// Builds the sorted set of active peers (`active_neighbors ∪ {my_id}`) excluding `requester`,
/// and selects `candidates[attempt % candidates.len()]`.
/// - On `attempt == 0`, this is strictly the lowest active `EndpointId`.
/// - If the elected responder drops before answering, the requester's retry increments `attempt`,
///   selecting the next active peer.
pub fn elect_sync_responder(
    my_id: EndpointId,
    active_neighbors: &BTreeSet<EndpointId>,
    requester: EndpointId,
    attempt: u32,
) -> Option<EndpointId> {
    let mut candidates: Vec<EndpointId> = active_neighbors
        .iter()
        .copied()
        .chain(std::iter::once(my_id))
        .filter(|id| *id != requester)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if candidates.is_empty() {
        return None;
    }
    candidates.sort();
    let idx = (attempt as usize) % candidates.len();
    Some(candidates[idx])
}

/// Lifecycle, sync, and error events surfaced by the gossip swarm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwarmStatus {
    Joined {
        self_id: EndpointId,
    },
    NeighborUp {
        peer: EndpointId,
        active_peers: usize,
    },
    NeighborDown {
        peer: EndpointId,
        active_peers: usize,
    },
    Lagged,
    BroadcastError {
        channel: &'static str,
        error: String,
    },
    SyncRequested {
        attempt: u32,
    },
    SyncResponded {
        requester: EndpointId,
        responder: EndpointId,
        bytes: usize,
    },
    SyncCompleted {
        bytes: usize,
    },
    StreamTerminated {
        reason: String,
    },
    Rejoining {
        attempt: u32,
        max_attempts: u32,
        delay: Duration,
        peers: Vec<EndpointId>,
    },
    Failed {
        reason: String,
    },
}

/// Configuration for gossip swarm timing, sync retries, and bounded rejoin.
#[derive(Debug, Clone)]
pub struct SwarmConfig {
    pub topic: TopicId,
    pub avatar_interval: Duration,
    pub edit_interval: Duration,
    pub enable_edit_sim: bool,
    pub enable_avatar_broadcast: bool,
    pub sync_retry_initial_delay: Duration,
    pub sync_retry_max_delay: Duration,
    pub max_sync_attempts: u32,
    pub rejoin_initial_delay: Duration,
    pub rejoin_max_delay: Duration,
    pub max_rejoin_attempts: u32,
    /// Test hook: if true, this peer does not answer `MSG_SYNC_REQ` (simulates responder drop).
    pub suppress_sync_replies: bool,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            topic: PLANET_TOPIC,
            avatar_interval: Duration::from_millis(66),
            edit_interval: Duration::from_secs(4),
            enable_edit_sim: true,
            enable_avatar_broadcast: true,
            sync_retry_initial_delay: Duration::from_millis(300),
            sync_retry_max_delay: Duration::from_secs(4),
            max_sync_attempts: 6,
            rejoin_initial_delay: Duration::from_millis(250),
            rejoin_max_delay: Duration::from_secs(8),
            max_rejoin_attempts: 6,
            suppress_sync_replies: false,
        }
    }
}

impl SwarmConfig {
    fn sync_delay(&self, attempt: u32) -> Duration {
        let shift = attempt.min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.sync_retry_initial_delay
            .saturating_mul(mult)
            .min(self.sync_retry_max_delay)
    }

    fn rejoin_delay(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.rejoin_initial_delay
            .saturating_mul(mult)
            .min(self.rejoin_max_delay)
    }
}

fn emit_status(tx: &Option<mpsc::UnboundedSender<SwarmStatus>>, status: SwarmStatus) {
    if let Some(tx) = tx {
        let _ = tx.send(status);
    }
}

/// Runs the gossip swarm with automatic bounded rejoin on stream termination or broadcast error.
///
/// Tracks `known_peers` from initial `bootstrap_peers` plus `Event::NeighborUp` so rejoining
/// succeeds even after the original host departs.
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm_with_rejoin(
    role: &'static str,
    my_id: EndpointId,
    doc: Arc<LoroDoc>,
    gossip: Gossip,
    bootstrap_peers: Vec<EndpointId>,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<SwarmStatus>>,
    config: SwarmConfig,
) -> Result<()> {
    let mut known_peers: BTreeSet<EndpointId> = bootstrap_peers
        .into_iter()
        .filter(|id| *id != my_id)
        .collect();
    let edit_counter = Arc::new(AtomicU32::new(1));
    let mut rejoin_attempt: u32 = 0;

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }

        let peers_vec: Vec<EndpointId> = known_peers.iter().copied().collect();
        let topic_res = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = gossip.subscribe(config.topic, peers_vec.clone()) => res,
        };

        let topic = match topic_res {
            Ok(t) => t,
            Err(e) => {
                let reason = format!("gossip subscribe failed: {e}");
                emit_status(
                    &status_tx,
                    SwarmStatus::StreamTerminated {
                        reason: reason.clone(),
                    },
                );
                rejoin_attempt += 1;
                if !wait_for_rejoin(
                    rejoin_attempt,
                    &reason,
                    &peers_vec,
                    &config,
                    &shutdown,
                    &status_tx,
                )
                .await?
                {
                    return Ok(());
                }
                continue;
            }
        };

        let (sender, mut receiver) = topic.split();
        println!("Waiting to join gossip swarm...");
        let joined_res = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = receiver.joined() => res,
        };

        if let Err(e) = joined_res {
            let reason = format!("gossip join failed: {e}");
            emit_status(
                &status_tx,
                SwarmStatus::StreamTerminated {
                    reason: reason.clone(),
                },
            );
            rejoin_attempt += 1;
            if !wait_for_rejoin(
                rejoin_attempt,
                &reason,
                &peers_vec,
                &config,
                &shutdown,
                &status_tx,
            )
            .await?
            {
                return Ok(());
            }
            continue;
        }

        rejoin_attempt = 0;
        // `GossipReceiver::joined()` consumes the initial `Event::NeighborUp` event, so seed
        // `active_neighbors` from `receiver.neighbors()` and emit `NeighborUp` for each.
        let initial_neighbors: BTreeSet<EndpointId> = receiver.neighbors().collect();
        for (idx, peer) in initial_neighbors.iter().enumerate() {
            emit_status(
                &status_tx,
                SwarmStatus::NeighborUp {
                    peer: *peer,
                    active_peers: idx + 1,
                },
            );
        }
        let active_neighbors = Arc::new(tokio::sync::RwLock::new(initial_neighbors));

        let res = run_planet_swarm_stream(
            role,
            my_id,
            Arc::clone(&doc),
            sender,
            receiver,
            Arc::clone(&active_neighbors),
            shutdown.child_token(),
            status_tx.clone(),
            config.clone(),
            Arc::clone(&edit_counter),
        )
        .await;

        // Merge discovered live neighbors into known_peers for future rejoin failover.
        {
            let neighbors = active_neighbors.read().await;
            for peer in neighbors.iter() {
                if *peer != my_id {
                    known_peers.insert(*peer);
                }
            }
        }

        match res {
            Ok(()) if shutdown.is_cancelled() => return Ok(()),
            Ok(()) => {
                let reason = "gossip event stream ended".to_string();
                rejoin_attempt += 1;
                let peers_now: Vec<EndpointId> = known_peers.iter().copied().collect();
                if !wait_for_rejoin(
                    rejoin_attempt,
                    &reason,
                    &peers_now,
                    &config,
                    &shutdown,
                    &status_tx,
                )
                .await?
                {
                    return Ok(());
                }
            }
            Err(e) => {
                if shutdown.is_cancelled() {
                    return Ok(());
                }
                let reason = e.to_string();
                rejoin_attempt += 1;
                let peers_now: Vec<EndpointId> = known_peers.iter().copied().collect();
                if !wait_for_rejoin(
                    rejoin_attempt,
                    &reason,
                    &peers_now,
                    &config,
                    &shutdown,
                    &status_tx,
                )
                .await?
                {
                    return Ok(());
                }
            }
        }
    }
}

async fn wait_for_rejoin(
    attempt: u32,
    reason: &str,
    peers: &[EndpointId],
    config: &SwarmConfig,
    shutdown: &CancellationToken,
    status_tx: &Option<mpsc::UnboundedSender<SwarmStatus>>,
) -> Result<bool> {
    if attempt > config.max_rejoin_attempts {
        let msg = format!(
            "exceeded max swarm rejoin attempts ({}): {reason}",
            config.max_rejoin_attempts
        );
        emit_status(
            status_tx,
            SwarmStatus::Failed {
                reason: msg.clone(),
            },
        );
        return Err(anyhow!(msg));
    }

    let delay = config.rejoin_delay(attempt);
    emit_status(
        status_tx,
        SwarmStatus::Rejoining {
            attempt,
            max_attempts: config.max_rejoin_attempts,
            delay,
            peers: peers.to_vec(),
        },
    );

    tokio::select! {
        _ = shutdown.cancelled() => Ok(false),
        _ = tokio::time::sleep(delay) => Ok(true),
    }
}

/// Runs a single joined gossip swarm session over a `GossipReceiver`.
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm(
    role: &'static str,
    my_id: EndpointId,
    doc: Arc<LoroDoc>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<SwarmStatus>>,
    config: SwarmConfig,
) -> Result<()> {
    println!("Waiting to join gossip swarm...");
    tokio::select! {
        _ = shutdown.cancelled() => return Ok(()),
        res = receiver.joined() => res?,
    }
    let initial_neighbors: BTreeSet<EndpointId> = receiver.neighbors().collect();
    for (idx, peer) in initial_neighbors.iter().enumerate() {
        emit_status(
            &status_tx,
            SwarmStatus::NeighborUp {
                peer: *peer,
                active_peers: idx + 1,
            },
        );
    }
    let active_neighbors = Arc::new(tokio::sync::RwLock::new(initial_neighbors));
    run_planet_swarm_stream(
        role,
        my_id,
        doc,
        sender,
        receiver,
        active_neighbors,
        shutdown,
        status_tx,
        config,
        Arc::new(AtomicU32::new(1)),
    )
    .await
}

/// Generic event-stream driver for the gossip swarm.
///
/// Accepts any `Stream<Item = Result<Event, E>>` (including `GossipReceiver` directly, or wrapped
/// streams in tests that inject `Event::Lagged` or stream termination on a live gossip swarm).
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm_stream<S, E>(
    role: &'static str,
    my_id: EndpointId,
    doc: Arc<LoroDoc>,
    sender: GossipSender,
    event_stream: S,
    active_neighbors: Arc<tokio::sync::RwLock<BTreeSet<EndpointId>>>,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<SwarmStatus>>,
    config: SwarmConfig,
    edit_counter: Arc<AtomicU32>,
) -> Result<()>
where
    S: Stream<Item = std::result::Result<Event, E>> + Unpin,
    E: std::fmt::Display,
{
    let session_token = shutdown.child_token();
    let (diff_tx, mut diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let sub = doc.subscribe_local_update(Box::new(move |diff_bytes| {
        let _ = diff_tx.send(diff_bytes.to_vec());
        true
    }));

    println!("Joined swarm as {my_id}!");
    emit_status(&status_tx, SwarmStatus::Joined { self_id: my_id });

    // Sync coordination: trigger initial sync for joiners and re-trigger on Event::Lagged.
    let (sync_trigger_tx, mut sync_trigger_rx) = mpsc::unbounded_channel::<()>();
    let sync_received = Arc::new(Notify::new());
    if role == "joiner" {
        let _ = sync_trigger_tx.send(());
    }

    // Task 1: Sync request retry loop with bounded backoff.
    let sync_sender = sender.clone();
    let sync_doc = Arc::clone(&doc);
    let sync_token = session_token.clone();
    let sync_status = status_tx.clone();
    let sync_cfg = config.clone();
    let sync_notify = Arc::clone(&sync_received);
    let sync_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sync_token.cancelled() => return Ok(()),
                maybe_trig = sync_trigger_rx.recv() => {
                    if maybe_trig.is_none() {
                        return Ok(());
                    }
                }
            }

            // Drain any coalesced triggers.
            while sync_trigger_rx.try_recv().is_ok() {}

            for attempt in 0..sync_cfg.max_sync_attempts {
                if sync_token.is_cancelled() {
                    return Ok(());
                }

                let req = SyncRequest {
                    requester: my_id,
                    attempt,
                    version_vector: sync_doc.oplog_vv(),
                };
                emit_status(&sync_status, SwarmStatus::SyncRequested { attempt });

                if let Err(e) = sync_sender.broadcast(req.encode()).await {
                    let err_str = e.to_string();
                    emit_status(
                        &sync_status,
                        SwarmStatus::BroadcastError {
                            channel: "sync_req",
                            error: err_str.clone(),
                        },
                    );
                    sync_token.cancel();
                    return Err(anyhow!("sync_req broadcast failed: {err_str}"));
                }

                let wait = sync_cfg.sync_delay(attempt);
                tokio::select! {
                    _ = sync_token.cancelled() => return Ok(()),
                    _ = sync_notify.notified() => {
                        // Sync reply arrived; stop retrying this sync round.
                        break;
                    }
                    _ = tokio::time::sleep(wait) => {
                        // Timeout; retry with incremented attempt to elect next peer.
                    }
                }
            }
        }
    });

    // Task 2: Outbound CRDT diff broadcaster (surfaces errors instead of swallowing).
    let diff_sender = sender.clone();
    let diff_token = session_token.clone();
    let diff_status = status_tx.clone();
    let crdt_out_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = diff_token.cancelled() => return Ok(()),
                maybe_diff = diff_rx.recv() => {
                    let Some(diff) = maybe_diff else {
                        return Ok(());
                    };
                    let mut framed = Vec::with_capacity(1 + diff.len());
                    framed.push(MSG_CRDT_DIFF);
                    framed.extend_from_slice(&diff);
                    if let Err(e) = diff_sender.broadcast(Bytes::from(framed)).await {
                        let err_str = e.to_string();
                        emit_status(
                            &diff_status,
                            SwarmStatus::BroadcastError {
                                channel: "crdt_diff",
                                error: err_str.clone(),
                            },
                        );
                        diff_token.cancel();
                        return Err(anyhow!("crdt_diff broadcast failed: {err_str}"));
                    }
                }
            }
        }
    });

    // Task 3: Outbound avatar frame broadcaster (surfaces errors instead of swallowing).
    let avatar_sender = sender.clone();
    let avatar_token = session_token.clone();
    let avatar_status = status_tx.clone();
    let avatar_interval = config.avatar_interval;
    let enable_avatar = config.enable_avatar_broadcast;
    let avatar_out_task = tokio::spawn(async move {
        if !enable_avatar {
            avatar_token.cancelled().await;
            return Ok(());
        }
        let mut tick = 1_u32;
        let mut interval = tokio::time::interval(avatar_interval);
        loop {
            tokio::select! {
                _ = avatar_token.cancelled() => return Ok(()),
                _ = interval.tick() => {
                    let angle = tick as f32 * 0.05;
                    let frame = AvatarFrame {
                        origin: my_id,
                        pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                        rot: [0.0, 0.0, 0.0, 1.0],
                        tick,
                    };
                    if let Err(e) = avatar_sender.broadcast(frame.encode()).await {
                        let err_str = e.to_string();
                        emit_status(
                            &avatar_status,
                            SwarmStatus::BroadcastError {
                                channel: "avatar_pos",
                                error: err_str.clone(),
                            },
                        );
                        avatar_token.cancel();
                        return Err(anyhow!("avatar_pos broadcast failed: {err_str}"));
                    }
                    tick = tick.wrapping_add(1);
                }
            }
        }
    });

    // Task 4: Local edit simulator (cancels cleanly on session teardown).
    let edit_doc = Arc::clone(&doc);
    let edit_token = session_token.clone();
    let edit_interval = config.edit_interval;
    let enable_edit_sim = config.enable_edit_sim;
    let edit_sim = tokio::spawn(async move {
        if !enable_edit_sim {
            edit_token.cancelled().await;
            return Ok(());
        }
        let mut interval = tokio::time::interval(edit_interval);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = edit_token.cancelled() => return Ok(()),
                _ = interval.tick() => {
                    let count = edit_counter.fetch_add(1, Ordering::Relaxed);
                    let props = edit_doc.get_map("props");
                    let key = format!("{}_{}", &my_id.to_string()[..6], count);
                    let _ = props.insert(&key, count as i64);
                    edit_doc.commit();
                }
            }
        }
    });

    // Main event loop: handle Received, NeighborUp, NeighborDown, Lagged, and stream termination.
    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();
    let mut event_stream = event_stream;
    let loop_result: Result<()> = loop {
        let next_item = tokio::select! {
            _ = session_token.cancelled() => break Ok(()),
            item = event_stream.next() => item,
        };

        let Some(event_res) = next_item else {
            let reason = "gossip receiver stream terminated".to_string();
            emit_status(
                &status_tx,
                SwarmStatus::StreamTerminated {
                    reason: reason.clone(),
                },
            );
            break Err(anyhow!(reason));
        };

        let event = match event_res {
            Ok(ev) => ev,
            Err(e) => {
                let reason = format!("gossip receiver error: {e}");
                emit_status(
                    &status_tx,
                    SwarmStatus::StreamTerminated {
                        reason: reason.clone(),
                    },
                );
                break Err(anyhow!(reason));
            }
        };

        match event {
            Event::NeighborUp(peer) => {
                let count = {
                    let mut neighbors = active_neighbors.write().await;
                    neighbors.insert(peer);
                    neighbors.len()
                };
                emit_status(
                    &status_tx,
                    SwarmStatus::NeighborUp {
                        peer,
                        active_peers: count,
                    },
                );
            }
            Event::NeighborDown(peer) => {
                let count = {
                    let mut neighbors = active_neighbors.write().await;
                    neighbors.remove(&peer);
                    neighbors.len()
                };
                emit_status(
                    &status_tx,
                    SwarmStatus::NeighborDown {
                        peer,
                        active_peers: count,
                    },
                );
            }
            Event::Lagged => {
                emit_status(&status_tx, SwarmStatus::Lagged);
                // Trigger delta resync to recover any dropped CRDT diffs.
                let _ = sync_trigger_tx.send(());
            }
            Event::Received(msg) => {
                // Record message sender as a known active neighbor if not already present.
                {
                    let mut neighbors = active_neighbors.write().await;
                    if msg.delivered_from != my_id && neighbors.insert(msg.delivered_from) {
                        let count = neighbors.len();
                        emit_status(
                            &status_tx,
                            SwarmStatus::NeighborUp {
                                peer: msg.delivered_from,
                                active_peers: count,
                            },
                        );
                    }
                }

                let Some((&tag, payload)) = msg.content.split_first() else {
                    continue;
                };

                match tag {
                    MSG_CRDT_DIFF => {
                        if doc.import(payload).is_ok() {
                            sync_received.notify_waiters();
                            emit_status(
                                &status_tx,
                                SwarmStatus::SyncCompleted {
                                    bytes: payload.len(),
                                },
                            );
                            println!(
                                "[CRDT] merged {}B diff -> props: {:?}",
                                payload.len(),
                                doc.get_map("props").get_deep_value()
                            );
                        }
                    }
                    MSG_AVATAR_POS => {
                        if let Some(frame) = AvatarFrame::decode(payload) {
                            let entry = last_ticks.entry(frame.origin).or_insert(0);
                            if frame.tick > *entry {
                                *entry = frame.tick;
                                if frame.tick % 15 == 0 {
                                    println!(
                                        "[AVATAR {} tick={}] pos={:?}",
                                        &frame.origin.to_string()[..6],
                                        frame.tick,
                                        frame.pos
                                    );
                                }
                            }
                        }
                    }
                    MSG_SYNC_REQ => {
                        if config.suppress_sync_replies {
                            continue;
                        }
                        let Some(req) = SyncRequest::decode(payload) else {
                            continue;
                        };
                        if req.requester == my_id {
                            continue;
                        }

                        let elected = {
                            let neighbors = active_neighbors.read().await;
                            elect_sync_responder(my_id, &neighbors, req.requester, req.attempt)
                        };

                        if elected == Some(my_id) {
                            if let Ok(delta) = doc.export(ExportMode::updates(&req.version_vector))
                            {
                                let byte_len = delta.len();
                                let resp = SyncResponse {
                                    requester: req.requester,
                                    attempt: req.attempt,
                                    nonce: SYNC_REPLY_NONCE.fetch_add(1, Ordering::Relaxed),
                                    delta,
                                };
                                if let Err(e) = sender.broadcast(resp.encode()).await {
                                    let err_str = e.to_string();
                                    emit_status(
                                        &status_tx,
                                        SwarmStatus::BroadcastError {
                                            channel: "sync_reply",
                                            error: err_str.clone(),
                                        },
                                    );
                                    break Err(anyhow!("sync_reply broadcast failed: {err_str}"));
                                }
                                emit_status(
                                    &status_tx,
                                    SwarmStatus::SyncResponded {
                                        requester: req.requester,
                                        responder: my_id,
                                        bytes: byte_len,
                                    },
                                );
                            }
                        }
                    }
                    MSG_SYNC_RESP => {
                        if let Some(resp) = SyncResponse::decode(payload) {
                            let byte_len = resp.delta.len();
                            if doc.import(&resp.delta).is_ok() {
                                if resp.requester == my_id {
                                    sync_received.notify_waiters();
                                }
                                emit_status(
                                    &status_tx,
                                    SwarmStatus::SyncCompleted { bytes: byte_len },
                                );
                                println!(
                                    "[CRDT] merged {}B sync delta -> props: {:?}",
                                    byte_len,
                                    doc.get_map("props").get_deep_value()
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    };

    // Cleanly cancel and join all sibling tasks so zero zombie tasks remain.
    session_token.cancel();
    drop(sub);

    let mut final_err = loop_result.err();
    for (name, handle) in [
        ("sync_task", sync_task),
        ("crdt_out_task", crdt_out_task),
        ("avatar_out_task", avatar_out_task),
        ("edit_sim", edit_sim),
    ] {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if final_err.is_none() {
                    final_err = Some(e);
                }
            }
            Err(e) => {
                if final_err.is_none() {
                    final_err = Some(anyhow!("task {name} failed: {e}"));
                }
            }
        }
    }

    if let Some(err) = final_err {
        Err(err)
    } else {
        Ok(())
    }
}

// ============================================================================
// Direct QUIC stream initial sync swarm API (start_planet_swarm)
// ============================================================================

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
    use iroh::SecretKey;

    fn random_id(seed: u8) -> EndpointId {
        SecretKey::from_bytes(&[seed; 32]).public()
    }

    #[test]
    fn avatar_frame_roundtrip_64_byte_payload() {
        let id = random_id(1);
        let frame = AvatarFrame {
            origin: id,
            pos: [10.0, 20.0, 30.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 65);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        let decoded = AvatarFrame::decode(&encoded[1..]).expect("valid 64-byte frame");
        assert_eq!(decoded, frame);
    }

    #[test]
    fn sync_request_roundtrip_with_version_vector() {
        let doc = LoroDoc::new();
        doc.get_map("world").insert("seed", 42_i64).unwrap();
        doc.commit();
        let req = SyncRequest {
            requester: random_id(2),
            attempt: 3,
            version_vector: doc.oplog_vv(),
        };
        let encoded = req.encode();
        assert_eq!(encoded[0], MSG_SYNC_REQ);
        let decoded = SyncRequest::decode(&encoded[1..]).expect("valid sync request");
        assert_eq!(decoded, req);
    }

    #[test]
    fn elect_sync_responder_picks_lowest_and_rotates_on_retry() {
        let mut ids = [random_id(10), random_id(20), random_id(30)];
        ids.sort();
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        let requester = random_id(40);

        let mut neighbors_of_a = BTreeSet::from([b, c, requester]);
        assert_eq!(
            elect_sync_responder(a, &neighbors_of_a, requester, 0),
            Some(a)
        );
        assert_eq!(
            elect_sync_responder(a, &neighbors_of_a, requester, 1),
            Some(b)
        );
        assert_eq!(
            elect_sync_responder(a, &neighbors_of_a, requester, 2),
            Some(c)
        );

        // After `a` drops (NeighborDown), `b` becomes the lowest active responder on attempt 0.
        neighbors_of_a.remove(&a);
        assert_eq!(
            elect_sync_responder(b, &BTreeSet::from([c, requester]), requester, 0),
            Some(b)
        );
    }
}
