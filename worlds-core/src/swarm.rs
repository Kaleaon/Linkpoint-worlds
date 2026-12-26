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

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use iroh::EndpointId;
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use loro::VersionVector;
use n0_future::{Stream, StreamExt};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::acl::current_unix_secs;
use crate::crdt::AuthorizedWorldCrdt;
use crate::envelope::{DiffKind, SignedDiffEnvelope, MAX_CRDT_ENVELOPE_FRAME_BYTES};
use crate::verify::{verify_and_import_envelope, ModerationEvent, ModerationReason};

/// Fixed byte header size of a `SyncResponse` payload (`requester` + `attempt` + `nonce`).
const SYNC_RESP_HEADER_BYTES: usize = 32 + 4 + 8;
/// Maximum accepted `MSG_SYNC_RESP` payload bytes before decoding.
const MAX_SYNC_RESP_FRAME_BYTES: usize = SYNC_RESP_HEADER_BYTES + MAX_CRDT_ENVELOPE_FRAME_BYTES;

pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SYNC_REQ: u8 = 0x03;
pub const MSG_SYNC_RESP: u8 = 0x04;

static SYNC_REPLY_NONCE: AtomicU64 = AtomicU64::new(1);

pub use crate::avatar::AvatarFrame;
use crate::packet::AvatarPacket;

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
    Moderation(ModerationEvent),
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
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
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
            Arc::clone(&world),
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
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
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
        world,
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
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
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
    let sub = {
        let guard = world.lock().unwrap();
        guard
            .doc
            .subscribe_local_update(Box::new(move |diff_bytes| {
                let _ = diff_tx.send(diff_bytes.to_vec());
                true
            }))
    };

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
    let sync_world = Arc::clone(&world);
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

                let version_vector = {
                    let guard = sync_world.lock().unwrap();
                    guard.doc.oplog_vv()
                };
                let req = SyncRequest {
                    requester: my_id,
                    attempt,
                    version_vector,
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

    // Task 2: Outbound CRDT diff broadcaster (wraps local diffs in SignedDiffEnvelope).
    let diff_sender = sender.clone();
    let diff_world = Arc::clone(&world);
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
                    let framed = {
                        let guard = diff_world.lock().unwrap();
                        match guard.sign_incremental_diff(diff, current_unix_secs()) {
                            Ok(env) => match env.encode_framed() {
                                Ok(bytes) => bytes,
                                Err(e) => {
                                    eprintln!("[CRDT ERR] failed to encode signed diff envelope: {e}");
                                    continue;
                                }
                            },
                            Err(e) => {
                                eprintln!("[EDIT BLOCKED] {e}");
                                continue;
                            }
                        }
                    };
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
                    let frame = AvatarFrame::new(
                        my_id,
                        AvatarPacket::from_pose(
                            [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                            [0.0, 0.0, 0.0, 1.0],
                            tick,
                        ),
                    );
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
    let edit_world = Arc::clone(&world);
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
                    let guard = edit_world.lock().unwrap();
                    if guard.local_role().can_write() {
                        let count = edit_counter.fetch_add(1, Ordering::Relaxed);
                        let props = guard.doc.get_map("props");
                        let key = format!("{}_{}", &my_id.to_string()[..6], count);
                        let _ = props.insert(&key, count as i64);
                        guard.doc.commit();
                    }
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
                        if payload.len() > MAX_CRDT_ENVELOPE_FRAME_BYTES {
                            let mod_event = ModerationEvent {
                                author_id: msg.delivered_from,
                                acl_epoch: 0,
                                kind: DiffKind::IncrementalDiff,
                                reason: ModerationReason::PayloadTooLarge {
                                    size: payload.len(),
                                    max: MAX_CRDT_ENVELOPE_FRAME_BYTES,
                                },
                            };
                            eprintln!("{mod_event}");
                            emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
                            continue;
                        }

                        match SignedDiffEnvelope::decode(payload) {
                            Ok(envelope) => {
                                let res = {
                                    let mut guard = world.lock().unwrap();
                                    verify_and_import_envelope(
                                        &mut guard,
                                        &envelope,
                                        current_unix_secs(),
                                    )
                                };
                                match res {
                                    Ok(_outcome) => {
                                        sync_received.notify_waiters();
                                        let bytes = envelope.diff_bytes.len();
                                        emit_status(
                                            &status_tx,
                                            SwarmStatus::SyncCompleted { bytes },
                                        );
                                        let props_val = {
                                            let guard = world.lock().unwrap();
                                            guard.doc.get_map("props").get_deep_value()
                                        };
                                        println!(
                                            "[CRDT] verified & merged {bytes}B diff -> props: {props_val:?}"
                                        );
                                    }
                                    Err(mod_event) => {
                                        eprintln!("{mod_event}");
                                        emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
                                    }
                                }
                            }
                            Err(_) => {
                                let mod_event = ModerationEvent {
                                    author_id: msg.delivered_from,
                                    acl_epoch: 0,
                                    kind: DiffKind::IncrementalDiff,
                                    reason: ModerationReason::InvalidEnvelopeSignature,
                                };
                                eprintln!(
                                    "[MODERATION] dropped unsigned or malformed MSG_CRDT_DIFF ({} bytes) before LoroDoc::import",
                                    payload.len()
                                );
                                emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
                            }
                        }
                    }
                    MSG_AVATAR_POS => {
                        if let Some(frame) = AvatarFrame::decode(payload) {
                            let entry = last_ticks.entry(frame.origin).or_insert(0);
                            if frame.packet.tick > *entry {
                                *entry = frame.packet.tick;
                                if frame.packet.tick % 15 == 0 {
                                    println!(
                                        "[AVATAR {} tick={}] pos={:?}",
                                        &frame.origin.to_string()[..6],
                                        frame.packet.tick,
                                        frame.packet.pos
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
                            // Only the authoritative host can sign delta resync responses.
                            let signed_delta = {
                                let guard = world.lock().unwrap();
                                if guard.is_host() {
                                    guard
                                        .export_authoritative_delta(&req.version_vector)
                                        .ok()
                                        .and_then(|env| {
                                            let diff_len = env.diff_bytes.len();
                                            env.encode().ok().map(|encoded| (encoded, diff_len))
                                        })
                                } else {
                                    None
                                }
                            };
                            if let Some((delta, byte_len)) = signed_delta {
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
                        if payload.len() > MAX_SYNC_RESP_FRAME_BYTES {
                            let mod_event = ModerationEvent {
                                author_id: msg.delivered_from,
                                acl_epoch: 0,
                                kind: DiffKind::AuthoritativeSnapshot,
                                reason: ModerationReason::PayloadTooLarge {
                                    size: payload.len(),
                                    max: MAX_SYNC_RESP_FRAME_BYTES,
                                },
                            };
                            eprintln!("{mod_event}");
                            emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
                            continue;
                        }

                        let Some(resp) = SyncResponse::decode(payload) else {
                            continue;
                        };
                        match SignedDiffEnvelope::decode(&resp.delta) {
                            Ok(envelope) => {
                                let res = {
                                    let mut guard = world.lock().unwrap();
                                    if envelope.author_id != guard.host_id() {
                                        Err(ModerationEvent {
                                            author_id: envelope.author_id,
                                            acl_epoch: envelope.acl_epoch,
                                            kind: envelope.kind,
                                            reason: ModerationReason::HostOnlyOperation {
                                                kind: DiffKind::AuthoritativeSnapshot,
                                            },
                                        })
                                    } else {
                                        verify_and_import_envelope(
                                            &mut guard,
                                            &envelope,
                                            current_unix_secs(),
                                        )
                                    }
                                };
                                match res {
                                    Ok(_outcome) => {
                                        let byte_len = envelope.diff_bytes.len();
                                        if resp.requester == my_id {
                                            sync_received.notify_waiters();
                                        }
                                        emit_status(
                                            &status_tx,
                                            SwarmStatus::SyncCompleted { bytes: byte_len },
                                        );
                                        let props_val = {
                                            let guard = world.lock().unwrap();
                                            guard.doc.get_map("props").get_deep_value()
                                        };
                                        println!(
                                            "[CRDT] verified & merged {byte_len}B host sync delta -> props: {props_val:?}"
                                        );
                                    }
                                    Err(mod_event) => {
                                        eprintln!("{mod_event}");
                                        emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
                                    }
                                }
                            }
                            Err(_) => {
                                let mod_event = ModerationEvent {
                                    author_id: msg.delivered_from,
                                    acl_epoch: 0,
                                    kind: DiffKind::AuthoritativeSnapshot,
                                    reason: ModerationReason::InvalidEnvelopeSignature,
                                };
                                eprintln!(
                                    "[MODERATION] dropped unsigned or malformed MSG_SYNC_RESP ({} bytes) before LoroDoc::import",
                                    resp.delta.len()
                                );
                                emit_status(&status_tx, SwarmStatus::Moderation(mod_event));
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

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use loro::LoroDoc;

    fn random_id(seed: u8) -> EndpointId {
        SecretKey::from_bytes(&[seed; 32]).public()
    }

    #[test]
    fn avatar_frame_roundtrip_80_byte_payload() {
        let id = random_id(1);
        let frame = AvatarFrame::new(
            id,
            AvatarPacket::from_pose([10.0, 20.0, 30.0], [0.0, 0.0, 0.0, 1.0], 99),
        );
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 1 + AvatarFrame::PAYLOAD_LEN);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        let decoded = AvatarFrame::decode(&encoded[1..]).expect("valid 80-byte frame");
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
