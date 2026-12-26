//! Direct P2P QUIC datagram avatar mesh layered alongside `iroh-gossip` CRDT sync.
//!
//! Architecture:
//! - `iroh-gossip` (`iroh_gossip::ALPN`): carries only `MSG_CRDT_DIFF` (`LoroDoc`
//!   deltas), single-responder delta sync (`MSG_SYNC_REQ` / `MSG_SYNC_RESP`), and
//!   1–2 Hz `MSG_PRESENCE` heartbeats.
//! - Direct `iroh` QUIC connections (`AVATAR_DATAGRAM_ALPN`): opened on demand
//!   for peers within 50 m (capped at `K`, default 6, with deterministic hysteresis),
//!   sending 32-byte `AvatarPacket` unreliable datagrams at 20–30 Hz (`Close`) or
//!   10 Hz (`Mid`), and closed after a grace period when peers leave 50 m or disconnect.

use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{presets, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode};
use iroh_gossip::{Event, Gossip, GossipReceiver, GossipSender, TopicId};
use iroh_tickets::endpoint::EndpointTicket;
use n0_future::StreamExt;
use tokio::sync::{mpsc, watch, Mutex, Notify, RwLock};
use tokio::task::JoinHandle;

use crate::acl::current_unix_secs;
use crate::aoi::{AoiAction, AoiConfig, AoiManager, AoiTier};
use crate::crdt::AuthorizedWorldCrdt;
use crate::envelope::{DiffKind, SignedDiffEnvelope, MAX_CRDT_ENVELOPE_FRAME_BYTES};
pub use crate::mesh_packet::{
    AvatarPacket, GossipMessage, PresenceHeartbeat, SyncRequest, SyncResponse, TickFilter,
    AVATAR_DATAGRAM_ALPN, MSG_PRESENCE, QUIC_MIN_MTU,
};
use crate::mesh_packet::{MSG_CRDT_DIFF, MSG_SYNC_RESP};
use crate::swarm::elect_sync_responder;
use crate::verify::{verify_and_import_envelope, ModerationEvent, ModerationReason};

/// Fixed byte header size of a `SyncResponse` payload (`requester` + `attempt` + `nonce`).
const SYNC_RESP_HEADER_BYTES: usize = 32 + 4 + 8;
/// Maximum accepted `MSG_SYNC_RESP` payload bytes before decoding.
const MAX_SYNC_RESP_FRAME_BYTES: usize = SYNC_RESP_HEADER_BYTES + MAX_CRDT_ENVELOPE_FRAME_BYTES;

/// Default gossip topic ID for a planetoid swarm.
pub const DEFAULT_PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

const SYNC_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(300);
const SYNC_RETRY_MAX_DELAY: Duration = Duration::from_secs(4);
const MAX_SYNC_ATTEMPTS: u32 = 6;

static SYNC_REPLY_NONCE: AtomicU64 = AtomicU64::new(1);

fn sync_retry_delay(attempt: u32) -> Duration {
    let shift = attempt.min(16);
    let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
    SYNC_RETRY_INITIAL_DELAY
        .saturating_mul(mult)
        .min(SYNC_RETRY_MAX_DELAY)
}

/// Configuration for an `AvatarMeshNode`.
#[derive(Debug, Clone)]
pub struct MeshConfig {
    pub topic: TopicId,
    pub aoi: AoiConfig,
    /// Interval for reconciling AoI tiers, opening new direct links, and closing idle links.
    pub reconcile_interval: Duration,
    /// Whether to enable public `iroh` relays (`RelayMode::Default`) or direct-only
    /// (`RelayMode::Disabled`, useful for offline/LAN and deterministic local tests).
    pub relay_mode: RelayMode,
}

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            topic: DEFAULT_PLANET_TOPIC,
            aoi: AoiConfig::default(),
            reconcile_interval: Duration::from_millis(200),
            relay_mode: RelayMode::Default,
        }
    }
}

/// Local avatar transform updated by the game/viewer loop.
#[derive(Debug, Clone, Copy)]
pub struct LocalAvatarState {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

impl Default for LocalAvatarState {
    fn default() -> Self {
        Self {
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Latest accepted state of a remote avatar received via direct datagram or presence.
#[derive(Debug, Clone)]
pub struct RemoteAvatarState {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub last_tick: Option<u32>,
    pub packets_accepted: u64,
    pub packets_dropped_stale: u64,
    pub last_updated: Instant,
}

/// Runtime counters for observability and test assertions.
#[derive(Debug, Default)]
pub struct MeshStats {
    pub datagrams_sent: AtomicU64,
    pub datagram_bytes_sent: AtomicU64,
    pub datagrams_received: AtomicU64,
    pub datagrams_dropped_stale: AtomicU64,
    pub presence_sent: AtomicU64,
    pub presence_received: AtomicU64,
    pub crdt_diffs_sent: AtomicU64,
    pub crdt_diffs_received: AtomicU64,
    pub crdt_diffs_rejected: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MeshStatsSnapshot {
    pub datagrams_sent: u64,
    pub datagram_bytes_sent: u64,
    pub datagrams_received: u64,
    pub datagrams_dropped_stale: u64,
    pub presence_sent: u64,
    pub presence_received: u64,
    pub crdt_diffs_sent: u64,
    pub crdt_diffs_received: u64,
    pub crdt_diffs_rejected: u64,
}

impl MeshStats {
    pub fn snapshot(&self) -> MeshStatsSnapshot {
        MeshStatsSnapshot {
            datagrams_sent: self.datagrams_sent.load(Ordering::Relaxed),
            datagram_bytes_sent: self.datagram_bytes_sent.load(Ordering::Relaxed),
            datagrams_received: self.datagrams_received.load(Ordering::Relaxed),
            datagrams_dropped_stale: self.datagrams_dropped_stale.load(Ordering::Relaxed),
            presence_sent: self.presence_sent.load(Ordering::Relaxed),
            presence_received: self.presence_received.load(Ordering::Relaxed),
            crdt_diffs_sent: self.crdt_diffs_sent.load(Ordering::Relaxed),
            crdt_diffs_received: self.crdt_diffs_received.load(Ordering::Relaxed),
            crdt_diffs_rejected: self.crdt_diffs_rejected.load(Ordering::Relaxed),
        }
    }
}

struct DirectPeerHandle {
    conn: Connection,
    tier_tx: watch::Sender<AoiTier>,
    send_task: JoinHandle<()>,
    recv_task: JoinHandle<()>,
}

impl DirectPeerHandle {
    fn close(self) {
        self.send_task.abort();
        self.recv_task.abort();
        self.conn.close(0u32.into(), b"aoi-disconnect");
    }
}

/// Shared inner state accessed by background tasks and the `AVATAR_DATAGRAM_ALPN` handler.
struct MeshInner {
    my_id: EndpointId,
    endpoint: Endpoint,
    config: MeshConfig,
    world: Arc<std::sync::Mutex<AuthorizedWorldCrdt>>,
    moderation_events: std::sync::Mutex<Vec<ModerationEvent>>,
    local_state: RwLock<LocalAvatarState>,
    local_tick: AtomicU32,
    aoi: Mutex<AoiManager<EndpointId>>,
    direct_peers: Mutex<HashMap<EndpointId, DirectPeerHandle>>,
    known_addrs: RwLock<HashMap<EndpointId, EndpointAddr>>,
    remote_avatars: RwLock<HashMap<EndpointId, RemoteAvatarState>>,
    active_neighbors: RwLock<BTreeSet<EndpointId>>,
    suppress_sync_replies: AtomicBool,
    last_sync_bytes_received: AtomicU64,
    last_sync_attempt: AtomicU32,
    stats: Arc<MeshStats>,
    gossip_joined_tx: watch::Sender<bool>,
}

impl MeshInner {
    async fn register_connection(
        self: &Arc<Self>,
        peer_id: EndpointId,
        conn: Connection,
        initial_tier: AoiTier,
    ) {
        let mut peers = self.direct_peers.lock().await;
        // If a live connection already exists, keep the existing one to avoid churn
        // during simultaneous bidirectional dials.
        if let Some(existing) = peers.get(&peer_id) {
            if existing.conn.close_reason().is_none() {
                let _ = existing.tier_tx.send(initial_tier);
                return;
            }
            if let Some(old) = peers.remove(&peer_id) {
                old.close();
            }
        }

        let (tier_tx, mut tier_rx) = watch::channel(initial_tier);

        // Sender task: enforces tiered send rate (20–30 Hz Close, 10 Hz Mid)
        let send_conn = conn.clone();
        let send_inner = Arc::clone(self);
        let send_task = tokio::spawn(async move {
            loop {
                let tier = *tier_rx.borrow_and_update();
                let Some(interval_dur) = send_inner.config.aoi.send_interval(tier) else {
                    // Wait for tier upgrade or task abort
                    if tier_rx.changed().await.is_err() {
                        break;
                    }
                    continue;
                };

                tokio::select! {
                    _ = tokio::time::sleep(interval_dur) => {
                        let state = *send_inner.local_state.read().await;
                        let tick = send_inner.local_tick.fetch_add(1, Ordering::Relaxed) + 1;
                        let pkt = AvatarPacket {
                            pos: state.pos,
                            rot: state.rot,
                            tick,
                        };
                        let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
                        if send_conn.send_datagram(bytes).is_err() {
                            break;
                        }
                        send_inner.stats.datagrams_sent.fetch_add(1, Ordering::Relaxed);
                        send_inner
                            .stats
                            .datagram_bytes_sent
                            .fetch_add(AvatarPacket::SIZE as u64, Ordering::Relaxed);
                    }
                    res = tier_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Receiver task: reads 32-byte AvatarPackets and applies monotonic TickFilter
        let recv_conn = conn.clone();
        let recv_inner = Arc::clone(self);
        let recv_task = tokio::spawn(async move {
            let mut filter = TickFilter::new();
            while let Ok(datagram) = recv_conn.read_datagram().await {
                let Some(pkt) = AvatarPacket::from_bytes(&datagram) else {
                    continue;
                };
                if filter.accept(&pkt) {
                    let now = Instant::now();
                    recv_inner
                        .stats
                        .datagrams_received
                        .fetch_add(1, Ordering::Relaxed);

                    {
                        let mut remotes = recv_inner.remote_avatars.write().await;
                        let entry = remotes.entry(peer_id).or_insert_with(|| RemoteAvatarState {
                            pos: pkt.pos,
                            rot: pkt.rot,
                            last_tick: None,
                            packets_accepted: 0,
                            packets_dropped_stale: 0,
                            last_updated: now,
                        });
                        entry.pos = pkt.pos;
                        entry.rot = pkt.rot;
                        entry.last_tick = Some(pkt.tick);
                        entry.packets_accepted = filter.accepted_count();
                        entry.packets_dropped_stale = filter.dropped_count();
                        entry.last_updated = now;
                    }

                    let mut aoi = recv_inner.aoi.lock().await;
                    aoi.update_direct_pos(&peer_id, pkt.pos, now);
                } else {
                    recv_inner
                        .stats
                        .datagrams_dropped_stale
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        });

        peers.insert(
            peer_id,
            DirectPeerHandle {
                conn,
                tier_tx,
                send_task,
                recv_task,
            },
        );
    }

    async fn connect_direct_peer(self: &Arc<Self>, peer_id: EndpointId, tier: AoiTier) {
        {
            let peers = self.direct_peers.lock().await;
            if let Some(existing) = peers.get(&peer_id) {
                if existing.conn.close_reason().is_none() {
                    let _ = existing.tier_tx.send(tier);
                    return;
                }
            }
        }

        let target_addr = {
            let addrs = self.known_addrs.read().await;
            addrs
                .get(&peer_id)
                .cloned()
                .unwrap_or_else(|| EndpointAddr::new(peer_id))
        };

        if let Ok(conn) = self
            .endpoint
            .connect(target_addr, AVATAR_DATAGRAM_ALPN)
            .await
        {
            self.register_connection(peer_id, conn, tier).await;
        }
    }

    async fn disconnect_direct_peer(&self, peer_id: EndpointId) {
        let mut peers = self.direct_peers.lock().await;
        if let Some(handle) = peers.remove(&peer_id) {
            handle.close();
        }
    }
}

/// `iroh` protocol handler accepting incoming `AVATAR_DATAGRAM_ALPN` connections.
#[derive(Clone)]
struct AvatarMeshProtocol {
    inner: Arc<MeshInner>,
}

impl std::fmt::Debug for AvatarMeshProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvatarMeshProtocol").finish()
    }
}

impl ProtocolHandler for AvatarMeshProtocol {
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer_id = connection.remote_id();
        let tier = {
            let aoi = self.inner.aoi.lock().await;
            aoi.peers()
                .get(&peer_id)
                .map(|p| match p.tier {
                    AoiTier::Far => AoiTier::Mid,
                    other => other,
                })
                .unwrap_or(AoiTier::Mid)
        };
        self.inner
            .register_connection(peer_id, connection, tier)
            .await;
        Ok(())
    }
}

/// A live P2P swarm node combining:
/// 1. `iroh-gossip` for persistent `LoroDoc` CRDT sync + 1–2 Hz coarse presence.
/// 2. Direct `iroh` QUIC datagram links for nearby avatars (<=50 m, capped at `K`).
pub struct AvatarMeshNode {
    inner: Arc<MeshInner>,
    router: Router,
    tasks: Vec<JoinHandle<()>>,
    _crdt_sub: loro::Subscription,
}

impl AvatarMeshNode {
    /// Spawns a new `AvatarMeshNode`, binds an `iroh::Endpoint` + `Router` supporting
    /// both `iroh_gossip::ALPN` and `AVATAR_DATAGRAM_ALPN`, and joins the gossip topic.
    pub async fn spawn(
        config: MeshConfig,
        initial_pos: [f32; 3],
        world: Arc<std::sync::Mutex<AuthorizedWorldCrdt>>,
        bootstrap_addrs: Vec<EndpointAddr>,
    ) -> Result<Self> {
        let secret_key = world.lock().unwrap().local_secret();
        let endpoint = if matches!(config.relay_mode, RelayMode::Disabled) {
            Endpoint::builder(presets::Minimal)
                .secret_key(secret_key)
                .relay_mode(RelayMode::Disabled)
                .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?
                .bind()
                .await?
        } else {
            Endpoint::builder(presets::N0)
                .secret_key(secret_key)
                .relay_mode(config.relay_mode.clone())
                .bind()
                .await?
        };

        let my_id = endpoint.id();
        let stats = Arc::new(MeshStats::default());
        let known_addrs_map: HashMap<EndpointId, EndpointAddr> =
            bootstrap_addrs.iter().map(|a| (a.id, a.clone())).collect();

        let (gossip_joined_tx, _gossip_joined_rx) = watch::channel(false);
        let inner = Arc::new(MeshInner {
            my_id,
            endpoint: endpoint.clone(),
            config: config.clone(),
            world: Arc::clone(&world),
            moderation_events: std::sync::Mutex::new(Vec::new()),
            local_state: RwLock::new(LocalAvatarState {
                pos: initial_pos,
                rot: [0.0, 0.0, 0.0, 1.0],
            }),
            local_tick: AtomicU32::new(0),
            aoi: Mutex::new(AoiManager::new(config.aoi.clone(), initial_pos)),
            direct_peers: Mutex::new(HashMap::new()),
            known_addrs: RwLock::new(known_addrs_map),
            remote_avatars: RwLock::new(HashMap::new()),
            active_neighbors: RwLock::new(BTreeSet::new()),
            suppress_sync_replies: AtomicBool::new(false),
            last_sync_bytes_received: AtomicU64::new(0),
            last_sync_attempt: AtomicU32::new(0),
            stats: Arc::clone(&stats),
            gossip_joined_tx,
        });

        let gossip = Gossip::builder().spawn(endpoint.clone());
        let avatar_proto = AvatarMeshProtocol {
            inner: Arc::clone(&inner),
        };
        let router = Router::builder(endpoint.clone())
            .accept(iroh_gossip::ALPN, gossip.clone())
            .accept(AVATAR_DATAGRAM_ALPN, avatar_proto)
            .spawn();

        let mut bootstrap_ids = Vec::with_capacity(bootstrap_addrs.len());
        for addr in &bootstrap_addrs {
            bootstrap_ids.push(addr.id);
        }

        // Subscribe to the gossip topic using bootstrap peers (if any).
        let topic = if bootstrap_addrs.is_empty() {
            gossip.subscribe(config.topic, vec![]).await?
        } else {
            // Ensure endpoint can dial bootstrap addresses directly even when relays are disabled.
            let static_provider = iroh::address_lookup::memory::MemoryLookup::new();
            for addr in &bootstrap_addrs {
                static_provider.add_endpoint_info(addr.clone());
            }
            endpoint.address_lookup()?.add(static_provider);
            gossip.subscribe(config.topic, bootstrap_ids).await?
        };
        let (gossip_sender, gossip_receiver) = topic.split();

        // Subscribe to local LoroDoc updates and forward over gossip as signed MSG_CRDT_DIFF.
        let (diff_tx, diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let crdt_sub = {
            let guard = world.lock().unwrap();
            guard
                .doc
                .subscribe_local_update(Box::new(move |diff_bytes| {
                    let _ = diff_tx.send(diff_bytes.to_vec());
                    true
                }))
        };

        let (sync_trigger_tx, sync_trigger_rx) = mpsc::unbounded_channel::<()>();
        let sync_received = Arc::new(Notify::new());

        let tasks = vec![
            // 1. Outbound CRDT diff broadcaster (gossip, signed envelopes)
            spawn_crdt_sender(Arc::clone(&inner), gossip_sender.clone(), diff_rx),
            // 2. Outbound 1–2 Hz coarse presence heartbeat broadcaster (gossip)
            spawn_presence_sender(Arc::clone(&inner), gossip_sender.clone()),
            // 3. Bounded sync requester with exponential backoff (join + Event::Lagged)
            spawn_sync_requester(
                Arc::clone(&inner),
                gossip_sender.clone(),
                sync_trigger_rx,
                Arc::clone(&sync_received),
            ),
            // 4. Inbound gossip handler (MSG_CRDT_DIFF, MSG_PRESENCE, MSG_SYNC_REQ, MSG_SYNC_RESP)
            spawn_gossip_receiver(
                Arc::clone(&inner),
                gossip_sender.clone(),
                gossip_receiver,
                !bootstrap_addrs.is_empty(),
                sync_trigger_tx,
                sync_received,
            ),
            // 5. Periodic AoI reconciliation loop (direct QUIC connect / tier update / disconnect)
            spawn_aoi_reconciler(Arc::clone(&inner)),
        ];

        Ok(Self {
            inner,
            router,
            tasks,
            _crdt_sub: crdt_sub,
        })
    }

    pub fn id(&self) -> EndpointId {
        self.inner.my_id
    }

    pub fn addr(&self) -> EndpointAddr {
        self.inner.endpoint.addr()
    }

    /// Creates a shareable `EndpointTicket` for inviting other peers to this world.
    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket::new(self.inner.endpoint.addr())
    }

    /// Parses a shareable `EndpointTicket` string into a dialable `EndpointAddr`.
    pub fn parse_ticket(ticket_str: &str) -> Result<EndpointAddr> {
        let ticket: EndpointTicket = ticket_str.parse()?;
        Ok(ticket.endpoint_addr().clone())
    }

    pub fn world(&self) -> &Arc<std::sync::Mutex<AuthorizedWorldCrdt>> {
        &self.inner.world
    }

    /// Returns a snapshot of moderation events recorded when unauthorized or malformed CRDT frames
    /// were dropped before `LoroDoc::import`.
    pub fn moderation_events(&self) -> Vec<ModerationEvent> {
        self.inner.moderation_events.lock().unwrap().clone()
    }

    /// Registers a remote peer's `EndpointAddr` for direct dialing (used when
    /// running without public relays or discovery services).
    pub async fn add_peer_addr(&self, addr: EndpointAddr) {
        let peer_id = addr.id;
        {
            let mut addrs = self.inner.known_addrs.write().await;
            addrs.insert(peer_id, addr.clone());
        }
        if let Ok(lookup) = self.inner.endpoint.address_lookup() {
            let mem = iroh::address_lookup::memory::MemoryLookup::new();
            mem.add_endpoint_info(addr);
            lookup.add(mem);
        }
    }

    /// Updates the local avatar's transform (fed into direct datagrams and coarse presence;
    /// NEVER written into `LoroDoc`).
    pub async fn set_local_transform(&self, pos: [f32; 3], rot: [f32; 4]) {
        {
            let mut state = self.inner.local_state.write().await;
            state.pos = pos;
            state.rot = rot;
        }
        let mut aoi = self.inner.aoi.lock().await;
        aoi.set_local_pos(pos);
    }

    /// Returns the number of currently active direct QUIC datagram peer links.
    pub async fn direct_peer_count(&self) -> usize {
        let peers = self.inner.direct_peers.lock().await;
        peers
            .values()
            .filter(|h| h.conn.close_reason().is_none())
            .count()
    }

    /// Returns a snapshot of the latest remote avatar states.
    pub async fn remote_avatars(&self) -> HashMap<EndpointId, RemoteAvatarState> {
        self.inner.remote_avatars.read().await.clone()
    }

    /// Waits until this node has joined the gossip topic (at least one neighbor up).
    pub async fn wait_gossip_joined(&self) {
        let mut rx = self.inner.gossip_joined_tx.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    /// Returns a snapshot of mesh counters.
    pub fn stats(&self) -> MeshStatsSnapshot {
        self.inner.stats.snapshot()
    }

    /// Returns a snapshot of currently tracked active gossip neighbors.
    pub async fn active_neighbors(&self) -> BTreeSet<EndpointId> {
        self.inner.active_neighbors.read().await.clone()
    }

    /// Configures whether this node suppresses `MSG_SYNC_REQ` replies (useful for failover testing).
    pub fn set_suppress_sync_replies(&self, suppress: bool) {
        self.inner
            .suppress_sync_replies
            .store(suppress, Ordering::Relaxed);
    }

    /// Returns the delta byte size of the most recent `MSG_SYNC_RESP` addressed to this node.
    pub fn last_sync_bytes_received(&self) -> u64 {
        self.inner.last_sync_bytes_received.load(Ordering::Relaxed)
    }

    /// Returns the `attempt` index of the most recent `MSG_SYNC_REQ` sent by this node.
    pub fn last_sync_attempt(&self) -> u32 {
        self.inner.last_sync_attempt.load(Ordering::Relaxed)
    }

    /// Gracefully shuts down all background tasks, direct datagram links, and the `iroh` router.
    pub async fn shutdown(self) -> Result<()> {
        for task in self.tasks {
            task.abort();
        }
        let handles: Vec<DirectPeerHandle> = {
            let mut peers = self.inner.direct_peers.lock().await;
            peers.drain().map(|(_, h)| h).collect()
        };
        for handle in handles {
            handle.close();
        }
        self.router.shutdown().await?;
        Ok(())
    }
}

fn record_moderation(inner: &MeshInner, event: ModerationEvent) {
    eprintln!("{event}");
    inner
        .stats
        .crdt_diffs_rejected
        .fetch_add(1, Ordering::Relaxed);
    inner.moderation_events.lock().unwrap().push(event);
}

fn spawn_crdt_sender(
    inner: Arc<MeshInner>,
    sender: GossipSender,
    mut diff_rx: mpsc::UnboundedReceiver<Vec<u8>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            let encoded_envelope = {
                let guard = inner.world.lock().unwrap();
                match guard.sign_incremental_diff(diff, current_unix_secs()) {
                    Ok(env) => match env.encode() {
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
            let msg = GossipMessage::CrdtDiff(encoded_envelope).encode();
            if sender.broadcast(msg).await.is_ok() {
                inner.stats.crdt_diffs_sent.fetch_add(1, Ordering::Relaxed);
            }
        }
    })
}

fn spawn_presence_sender(inner: Arc<MeshInner>, sender: GossipSender) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut seq = 1_u32;
        let mut interval = tokio::time::interval(inner.config.aoi.presence_interval());
        loop {
            interval.tick().await;
            let state = *inner.local_state.read().await;
            let hb = PresenceHeartbeat {
                origin: inner.my_id,
                pos: state.pos,
                seq,
            };
            if sender.broadcast(hb.encode()).await.is_ok() {
                inner.stats.presence_sent.fetch_add(1, Ordering::Relaxed);
            }
            seq = seq.wrapping_add(1).max(1);
        }
    })
}

fn spawn_sync_requester(
    inner: Arc<MeshInner>,
    sender: GossipSender,
    mut sync_trigger_rx: mpsc::UnboundedReceiver<()>,
    sync_received: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while sync_trigger_rx.recv().await.is_some() {
            // Drain any coalesced triggers before starting a sync round.
            while sync_trigger_rx.try_recv().is_ok() {}

            for attempt in 0..MAX_SYNC_ATTEMPTS {
                // Arm notification before broadcasting so fast replies cannot race past it.
                let notified = sync_received.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                inner.last_sync_attempt.store(attempt, Ordering::Relaxed);
                let version_vector = {
                    let guard = inner.world.lock().unwrap();
                    guard.doc.oplog_vv()
                };
                let req = SyncRequest {
                    requester: inner.my_id,
                    attempt,
                    version_vector,
                };
                let _ = sender.broadcast(GossipMessage::SyncReq(req).encode()).await;

                let wait = sync_retry_delay(attempt);
                tokio::select! {
                    _ = &mut notified => {
                        break;
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
    })
}

fn spawn_gossip_receiver(
    inner: Arc<MeshInner>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
    request_sync_on_join: bool,
    sync_trigger_tx: mpsc::UnboundedSender<()>,
    sync_received: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if receiver.joined().await.is_ok() {
            {
                let mut neighbors = inner.active_neighbors.write().await;
                for peer in receiver.neighbors() {
                    if peer != inner.my_id {
                        neighbors.insert(peer);
                    }
                }
            }
            // Persist joined state even when no waiter has subscribed yet
            // (`watch::Sender::send` drops the update when receiver count is 0).
            inner.gossip_joined_tx.send_replace(true);
            if request_sync_on_join {
                let _ = sync_trigger_tx.send(());
            }
        }

        while let Some(event) = receiver.next().await {
            let Ok(event) = event else {
                continue;
            };
            match event {
                Event::Received(msg) => {
                    if msg.delivered_from != inner.my_id {
                        let mut neighbors = inner.active_neighbors.write().await;
                        neighbors.insert(msg.delivered_from);
                    }
                    // Enforce strict CRDT frame size caps BEFORE decoding.
                    if let Some((&tag, payload)) = msg.content.split_first() {
                        if tag == MSG_CRDT_DIFF && payload.len() > MAX_CRDT_ENVELOPE_FRAME_BYTES {
                            record_moderation(
                                &inner,
                                ModerationEvent {
                                    author_id: msg.delivered_from,
                                    acl_epoch: 0,
                                    kind: DiffKind::IncrementalDiff,
                                    reason: ModerationReason::PayloadTooLarge {
                                        size: payload.len(),
                                        max: MAX_CRDT_ENVELOPE_FRAME_BYTES,
                                    },
                                },
                            );
                            continue;
                        }
                        if tag == MSG_SYNC_RESP && payload.len() > MAX_SYNC_RESP_FRAME_BYTES {
                            record_moderation(
                                &inner,
                                ModerationEvent {
                                    author_id: msg.delivered_from,
                                    acl_epoch: 0,
                                    kind: DiffKind::AuthoritativeSnapshot,
                                    reason: ModerationReason::PayloadTooLarge {
                                        size: payload.len(),
                                        max: MAX_SYNC_RESP_FRAME_BYTES,
                                    },
                                },
                            );
                            continue;
                        }
                    }
                    let Some(parsed) = GossipMessage::decode(&msg.content) else {
                        continue;
                    };
                    match parsed {
                        GossipMessage::CrdtDiff(diff) => match SignedDiffEnvelope::decode(&diff) {
                            Ok(envelope) => {
                                let res = {
                                    let mut guard = inner.world.lock().unwrap();
                                    verify_and_import_envelope(
                                        &mut guard,
                                        &envelope,
                                        current_unix_secs(),
                                    )
                                };
                                match res {
                                    Ok(_outcome) => {
                                        inner
                                            .stats
                                            .crdt_diffs_received
                                            .fetch_add(1, Ordering::Relaxed);
                                    }
                                    Err(mod_event) => {
                                        record_moderation(&inner, mod_event);
                                    }
                                }
                            }
                            Err(_) => {
                                record_moderation(
                                    &inner,
                                    ModerationEvent {
                                        author_id: msg.delivered_from,
                                        acl_epoch: 0,
                                        kind: DiffKind::IncrementalDiff,
                                        reason: ModerationReason::InvalidEnvelopeSignature,
                                    },
                                );
                            }
                        },
                        GossipMessage::Presence(hb) => {
                            if hb.origin == inner.my_id {
                                continue;
                            }
                            let now = Instant::now();
                            inner
                                .stats
                                .presence_received
                                .fetch_add(1, Ordering::Relaxed);
                            let accepted = {
                                let mut aoi = inner.aoi.lock().await;
                                aoi.update_presence(hb.origin, hb.pos, hb.seq, now)
                            };
                            if accepted {
                                let mut remotes = inner.remote_avatars.write().await;
                                remotes
                                    .entry(hb.origin)
                                    .and_modify(|r| {
                                        // Only overwrite pos from coarse presence if we don't
                                        // have a fresher direct datagram update.
                                        if r.last_tick.is_none() {
                                            r.pos = hb.pos;
                                        }
                                        r.last_updated = now;
                                    })
                                    .or_insert_with(|| RemoteAvatarState {
                                        pos: hb.pos,
                                        rot: [0.0, 0.0, 0.0, 1.0],
                                        last_tick: None,
                                        packets_accepted: 0,
                                        packets_dropped_stale: 0,
                                        last_updated: now,
                                    });
                            }
                        }
                        GossipMessage::SyncReq(req) => {
                            if inner.suppress_sync_replies.load(Ordering::Relaxed) {
                                continue;
                            }
                            if req.requester == inner.my_id {
                                continue;
                            }
                            let elected = {
                                let neighbors = inner.active_neighbors.read().await;
                                elect_sync_responder(
                                    inner.my_id,
                                    &neighbors,
                                    req.requester,
                                    req.attempt,
                                )
                            };
                            if elected == Some(inner.my_id) {
                                // Only the authoritative host can sign delta resync responses.
                                let signed_delta = {
                                    let guard = inner.world.lock().unwrap();
                                    if guard.is_host() {
                                        let local_vv = guard.doc.oplog_vv();
                                        let has_new_ops =
                                            local_vv.iter().any(|(peer, &counter)| {
                                                req.version_vector.get(peer).copied().unwrap_or(0)
                                                    < counter
                                            });
                                        if has_new_ops {
                                            guard
                                                .export_authoritative_delta(&req.version_vector)
                                                .ok()
                                                .and_then(|env| env.encode().ok())
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                };
                                if let Some(delta) = signed_delta {
                                    let resp = SyncResponse {
                                        requester: req.requester,
                                        attempt: req.attempt,
                                        nonce: SYNC_REPLY_NONCE.fetch_add(1, Ordering::Relaxed),
                                        delta,
                                    };
                                    let msg = GossipMessage::SyncResp(resp).encode();
                                    if sender.broadcast(msg).await.is_ok() {
                                        inner.stats.crdt_diffs_sent.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        GossipMessage::SyncResp(resp) => {
                            match SignedDiffEnvelope::decode(&resp.delta) {
                                Ok(envelope) => {
                                    let res = {
                                        let mut guard = inner.world.lock().unwrap();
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
                                            let byte_len = envelope.diff_bytes.len() as u64;
                                            inner
                                                .stats
                                                .crdt_diffs_received
                                                .fetch_add(1, Ordering::Relaxed);
                                            if resp.requester == inner.my_id {
                                                inner
                                                    .last_sync_bytes_received
                                                    .store(byte_len, Ordering::Relaxed);
                                                sync_received.notify_waiters();
                                            }
                                        }
                                        Err(mod_event) => {
                                            record_moderation(&inner, mod_event);
                                        }
                                    }
                                }
                                Err(_) => {
                                    record_moderation(
                                        &inner,
                                        ModerationEvent {
                                            author_id: msg.delivered_from,
                                            acl_epoch: 0,
                                            kind: DiffKind::AuthoritativeSnapshot,
                                            reason: ModerationReason::InvalidEnvelopeSignature,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
                Event::NeighborUp(peer_id) => {
                    if peer_id != inner.my_id {
                        let mut neighbors = inner.active_neighbors.write().await;
                        neighbors.insert(peer_id);
                    }
                }
                Event::NeighborDown(peer_id) => {
                    {
                        let mut neighbors = inner.active_neighbors.write().await;
                        neighbors.remove(&peer_id);
                    }
                    let mut aoi = inner.aoi.lock().await;
                    aoi.mark_gossip_disconnected(&peer_id, Instant::now(), false);
                }
                Event::Lagged => {
                    let _ = sync_trigger_tx.send(());
                }
                _ => {}
            }
        }
    })
}

fn spawn_aoi_reconciler(inner: Arc<MeshInner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(inner.config.reconcile_interval);
        loop {
            interval.tick().await;
            let actions = {
                let mut aoi = inner.aoi.lock().await;
                aoi.reconcile(Instant::now())
            };

            for action in actions {
                match action {
                    AoiAction::Connect { peer, tier } => {
                        let inner_clone = Arc::clone(&inner);
                        tokio::spawn(async move {
                            inner_clone.connect_direct_peer(peer, tier).await;
                        });
                    }
                    AoiAction::UpdateTier { peer, tier } => {
                        let peers = inner.direct_peers.lock().await;
                        if let Some(handle) = peers.get(&peer) {
                            let _ = handle.tier_tx.send(tier);
                        }
                    }
                    AoiAction::Disconnect { peer } => {
                        inner.disconnect_direct_peer(peer).await;
                    }
                }
            }
        }
    })
}
