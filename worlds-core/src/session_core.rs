//! Unified off-render-thread session core powering both UniFFI (`ffi.rs`) and
//! C ABI (`c_abi.rs`) boundaries (`docs/SUBSYSTEM-SPECS.md` §1).
//!
//! Architecture & Guardrails:
//! - Owns a dedicated process-scoped multi-threaded Tokio runtime
//!   (`"worlds-core-net"`, 2 worker threads) so network I/O, CRDT admission, and
//!   atomic disk persistence never run on UI or Filament render threads.
//! - Render-loop calls (`send_move`, `sample_terrain_height`, `poll_state`,
//!   `drain_events`) use short `parking_lot::RwLock` critical sections and
//!   non-blocking `try_send` — zero blocking on network or disk I/O.
//! - Event and datagram queues are bounded to `MAX_QUEUE_CAPACITY = 256` with
//!   drop-oldest backpressure.
//! - TPV isolation: `state_dir` must be a Worlds-segregated directory and never
//!   shares paths with Second Life credentials or `cache/sl/`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::Hmac;
use iroh::{Endpoint, EndpointId, RelayMap, RelayUrl, SecretKey};
use parking_lot::RwLock;
use pbkdf2::pbkdf2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};
use zeroize::Zeroize;

use crate::acl::{current_unix_secs, AclState, CapabilityToken, Role};
use crate::chat::{sanitize_chat_body, ChatChannel};
use crate::identity::{
    encode_did_key, load_guest_world, load_hosted_world, save_guest_world, save_hosted_world,
    HostedWorldPersister, Identity, IDENTITY_FILE,
};
use crate::manifold::{Manifold, Quatd, Vec3d};
use crate::net::{
    bind_host_with_key, bind_local_join_with_key, bind_local_with_key, bind_relay_with_key,
    HostSession, PeerSession, ReconnectConfig, AVATAR_CHANNEL_CAPACITY, MAX_PEERS,
};
use crate::packet::{flags, AvatarPacket};
use crate::procedural::ProceduralEngine;
use crate::report::{ReportCategory, ReportTargetType, SignedAbuseReport};
use crate::safety::{AvatarOverride, AvatarRenderMode, PeerSafetyStore};
use crate::terrain::{AvatarState, LocalPlanet, MoveInput, PlanetParams};
use crate::voice::{compute_spatial_audio, ListenerPose, SpatialAudioParams, VoiceConfig};
use crate::world_doc::WorldDoc;

/// Bounded capacity for session event queues and outbound datagram channels.
pub const MAX_EVENT_QUEUE: usize = 256;

/// Magic header for encrypted `.lpkey` identity backup payloads.
const LPKEY_MAGIC: &[u8; 8] = b"LPKEY1\0\0";
const LPKEY_PBKDF2_ITERATIONS: u32 = 100_000;

/// Returns the process-scoped multi-threaded Tokio runtime dedicated to
/// `worlds-core` networking, CRDT validation, and disk persistence.
pub fn net_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("worlds-core-net")
            .build()
            .expect("worlds-core-net Tokio runtime")
    })
}

/// Errors returned by [`SessionCore`] operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionCoreError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("TPV isolation violation: {0}")]
    TpvIsolationViolation(String),
    #[error("session not active: {0}")]
    NotActive(String),
    #[error("admission denied: {0}")]
    AdmissionDenied(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("identity backup error: {0}")]
    Backup(String),
    #[error("procedural generation error: {0}")]
    Procedural(String),
    #[error("storage error: {0}")]
    Storage(String),
}

/// Configuration for hosting a multi-peer world (`HostSession`).
#[derive(Debug, Clone)]
pub struct HostWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub world_name: String,
    pub manifold: Manifold,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
    pub relay_urls: Vec<String>,
    pub max_peers: u32,
    /// When true, binds localhost-only (no public N0 relay) for LAN/local tests.
    pub local_only: bool,
}

/// Configuration for joining an existing hosted world (`PeerSession`).
#[derive(Debug, Clone)]
pub struct JoinWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub ticket: String,
    pub relay_urls: Vec<String>,
    /// When true, binds localhost-only (no public N0 relay) for LAN/local tests.
    pub local_only: bool,
}

/// Configuration for opening an offline solo world without networking.
#[derive(Debug, Clone)]
pub struct OfflineWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub world_name: String,
    pub manifold: Manifold,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
}

/// Summary returned when a world session starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub world_id: String,
    pub world_name: String,
    pub local_peer_id: String,
    pub local_did: String,
    pub display_name: String,
    pub ticket: Option<String>,
    pub is_host: bool,
    pub can_edit: bool,
}

/// Camera-relative and world-space snapshot of the local avatar.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LocalAvatarSnapshot {
    pub world_pos: [f64; 3],
    pub rel_pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub cam_pitch: f64,
    pub tick: u32,
    pub flags: u32,
    pub grounded: bool,
}

/// Camera-relative snapshot of a persistent CRDT scene entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySnapshot {
    pub node_id: String,
    pub asset_hash: String,
    pub rel_pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub author: Option<String>,
}

/// Camera-relative snapshot of a remote peer avatar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSnapshot {
    pub peer_id: String,
    pub display_name: String,
    pub rel_pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub tick: u32,
    pub flags: u32,
    pub stale_ms: u32,
    pub render_mode: String,
}

/// Complete non-blocking world snapshot returned by `poll_state(camera_origin)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldStateSnapshot {
    pub world_id: String,
    pub manifold: Manifold,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
    pub local_avatar: LocalAvatarSnapshot,
    pub entities: Vec<EntitySnapshot>,
    pub peers: Vec<PeerSnapshot>,
    pub connected_peers: u32,
    pub is_host: bool,
    pub can_edit: bool,
    pub voice_muted: bool,
    pub voice_deafened: bool,
    pub safe_mode: bool,
}

/// Request to place a new persistent scene object in `WorldDoc`.
#[derive(Debug, Clone)]
pub struct PlaceObjectRequest {
    pub parent_id: Option<String>,
    pub asset_hash: String,
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
}

/// Outcome of a persistent CRDT edit request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditResult {
    pub accepted: bool,
    pub node_id: Option<String>,
    pub reason: String,
}

/// Outcome of a chat send request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSendResult {
    pub accepted: bool,
    pub timestamp_ms: u64,
    pub reason: String,
}

/// Host-attributed ephemeral chat message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub sender_id: String,
    pub display_name: String,
    pub body: String,
    pub timestamp_ms: u64,
    pub local_echo: bool,
}

/// Connection lifecycle state for joined peer sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectionState {
    #[default]
    Connected,
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
    },
    Disconnected {
        reason: String,
    },
}

/// UI-agnostic recovery banner state derived from [`ConnectionState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryBannerState {
    pub visible: bool,
    pub title: String,
    pub detail: String,
    pub can_rejoin: bool,
    pub can_quit: bool,
}

impl ConnectionState {
    /// Returns the recovery banner model for the current connection state.
    pub fn recovery_banner(&self) -> RecoveryBannerState {
        match self {
            ConnectionState::Connected => RecoveryBannerState {
                visible: false,
                title: String::new(),
                detail: String::new(),
                can_rejoin: false,
                can_quit: false,
            },
            ConnectionState::Reconnecting {
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } => RecoveryBannerState {
                visible: true,
                title: "Reconnecting to host...".to_string(),
                detail: format!(
                    "Attempt {attempt}/{max_attempts} in {delay_ms}ms ({reason}). Press Rejoin to retry now or Quit to leave."
                ),
                can_rejoin: true,
                can_quit: true,
            },
            ConnectionState::Disconnected { reason } => RecoveryBannerState {
                visible: true,
                title: "Disconnected from host".to_string(),
                detail: format!(
                    "Connection lost ({reason}). Select Rejoin to reconnect or Quit to leave."
                ),
                can_rejoin: true,
                can_quit: true,
            },
        }
    }
}

/// Bounded session event pushed to listeners and `drain_events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreSessionEvent {
    PeerJoined {
        peer_id: String,
        display_name: String,
    },
    PeerLeft {
        peer_id: String,
    },
    ChatReceived(ChatMessage),
    EditVerdict {
        op_id: String,
        accepted: bool,
        reason: String,
    },
    EditorGrantChanged {
        peer_id: String,
        granted: bool,
    },
    ConnectionStateChanged {
        state: String,
    },
    Error {
        code: i32,
        message: String,
    },
}

/// Encrypted backup bundle for the federated Worlds Ed25519 identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityBackup {
    pub did: String,
    pub peer_id: String,
    pub display_name: String,
    /// Passphrase-encrypted `.lpkey` binary blob (base64url-encoded).
    pub encrypted_lpkey_b64: String,
    /// 24-word BIP-39 mnemonic encoding the 32-byte Ed25519 secret seed.
    pub recovery_phrase_24: String,
}

/// Public identity metadata returned after restoring a backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityInfo {
    pub peer_id: String,
    pub did: String,
    pub display_name: String,
}

/// Deterministic summary of a procedural world generated via `ProceduralEngine`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProceduralSummary {
    pub content_hash_hex: String,
    pub has_terrain_heightmap: bool,
    pub terrain_resolution: u32,
    pub mesh_count: u32,
    pub material_count: u32,
    pub total_vertices: u64,
    pub total_instances: u64,
}

#[derive(Debug, Clone)]
struct CachedEntity {
    node_id: String,
    asset_hash: String,
    world_pos: [f64; 3],
    rot: [f32; 4],
    scale: [f32; 3],
    author: Option<String>,
}

#[derive(Debug, Clone)]
struct RemotePeerState {
    display_name: String,
    world_pos: [f64; 3],
    rot: [f32; 4],
    vel: [f32; 3],
    tick: u32,
    flags: u32,
    last_seen: Instant,
}

enum NetworkHandle {
    None,
    Host {
        shutdown_tx: Option<oneshot::Sender<()>>,
        world_doc: Arc<AsyncMutex<WorldDoc>>,
    },
    Peer {
        shutdown_tx: Option<oneshot::Sender<()>>,
        reconnect_tx: mpsc::UnboundedSender<()>,
        world_doc: Arc<AsyncMutex<WorldDoc>>,
        diff_tx: mpsc::Sender<Vec<u8>>,
        chat_tx: mpsc::Sender<String>,
    },
}

type EventCallback = Arc<dyn Fn(CoreSessionEvent) + Send + Sync>;

struct HotState {
    active: bool,
    is_host: bool,
    can_edit: bool,
    world_id: String,
    world_name: String,
    manifold: Manifold,
    params: PlanetParams,
    local_planet: LocalPlanet,
    local_tick: u32,
    last_vel: [f32; 3],
    local_peer_id: String,
    local_did: String,
    display_name: String,
    state_dir: Option<PathBuf>,
    ticket: Option<String>,
    local_secret: Option<SecretKey>,
    acl_state: Option<AclState>,
    voice_muted: bool,
    voice_deafened: bool,
    voice_config: VoiceConfig,
    entities: Vec<CachedEntity>,
    peers: HashMap<String, RemotePeerState>,
    events: VecDeque<CoreSessionEvent>,
    event_listener: Option<EventCallback>,
    avatar_tx: Option<mpsc::Sender<AvatarPacket>>,
    offline_doc: Option<WorldDoc>,
    connection_state: ConnectionState,
    net_handle: NetworkHandle,
}

impl HotState {
    fn new() -> Self {
        let params = PlanetParams::default();
        Self {
            active: false,
            is_host: false,
            can_edit: false,
            world_id: String::new(),
            world_name: String::new(),
            manifold: Manifold::Sphere,
            params,
            local_planet: LocalPlanet::new(params),
            local_tick: 0,
            last_vel: [0.0; 3],
            local_peer_id: String::new(),
            local_did: String::new(),
            display_name: String::new(),
            state_dir: None,
            ticket: None,
            local_secret: None,
            acl_state: None,
            voice_muted: false,
            voice_deafened: false,
            voice_config: VoiceConfig::default(),
            entities: Vec::new(),
            peers: HashMap::new(),
            events: VecDeque::with_capacity(MAX_EVENT_QUEUE),
            event_listener: None,
            avatar_tx: None,
            offline_doc: None,
            connection_state: ConnectionState::Connected,
            net_handle: NetworkHandle::None,
        }
    }

    fn push_event(&mut self, event: CoreSessionEvent) {
        if self.events.len() >= MAX_EVENT_QUEUE {
            self.events.pop_front();
        }
        self.events.push_back(event.clone());
        if let Some(listener) = &self.event_listener {
            listener(event);
        }
    }

    fn sync_entities_from_doc(&mut self, doc: &WorldDoc, safety: &PeerSafetyStore) {
        let props = doc.visible_objects(safety);
        self.entities = props
            .into_iter()
            .map(|p| CachedEntity {
                node_id: p.node.to_string(),
                asset_hash: p.asset_hash,
                world_pos: p.pos,
                rot: p.rot,
                scale: p.scale,
                author: p.author,
            })
            .collect();
    }

    fn build_local_snapshot(&self, camera_origin: Vec3d) -> LocalAvatarSnapshot {
        let s: AvatarState = self.local_planet.state;
        let rel_pos = s.position.camera_relative_f32(camera_origin);
        let mut pkt_flags = 0u32;
        if s.grounded {
            pkt_flags |= flags::GROUNDED;
        }
        if !self.voice_muted {
            pkt_flags |= flags::VOICE_ACTIVE;
        }
        LocalAvatarSnapshot {
            world_pos: s.position.to_array(),
            rel_pos,
            rot: s.orientation.to_f32_array(),
            vel: self.last_vel,
            cam_pitch: s.cam_pitch,
            tick: self.local_tick,
            flags: pkt_flags,
            grounded: s.grounded,
        }
    }
}

/// Validates that `state_dir` obeys strict TPV isolation (never shares paths with
/// Second Life credentials or `cache/sl/`).
pub fn validate_tpv_isolated_state_dir(state_dir: &str) -> Result<PathBuf, SessionCoreError> {
    let trimmed = state_dir.trim();
    if trimmed.is_empty() {
        return Err(SessionCoreError::InvalidArgument(
            "state_dir must not be empty".to_string(),
        ));
    }
    let normalized = trimmed.replace('\\', "/").to_ascii_lowercase();
    if normalized.contains("cache/sl")
        || normalized.contains("/secondlife")
        || normalized.contains("/second_life")
        || normalized.ends_with("secondlife")
    {
        return Err(SessionCoreError::TpvIsolationViolation(
            "state_dir must be Worlds-segregated and never share Second Life paths".to_string(),
        ));
    }
    Ok(PathBuf::from(trimmed))
}

fn derive_world_id(owner: &str, seed: u64, gen_version: u32) -> String {
    let mut hasher = ::blake3::Hasher::new();
    hasher.update(b"linkpoint-worlds/world-id/v1");
    hasher.update(owner.as_bytes());
    hasher.update(&seed.to_le_bytes());
    hasher.update(&gen_version.to_le_bytes());
    hex::encode(&hasher.finalize().as_bytes()[..16])
}

fn parse_relay_map(relay_urls: &[String]) -> Result<Option<RelayMap>, SessionCoreError> {
    if relay_urls.is_empty() {
        return Ok(None);
    }
    let mut parsed = Vec::with_capacity(relay_urls.len());
    for raw in relay_urls {
        let url: RelayUrl = raw.parse().map_err(|e| {
            SessionCoreError::InvalidArgument(format!("invalid relay URL {raw}: {e}"))
        })?;
        parsed.push(url);
    }
    Ok(Some(RelayMap::from_iter(parsed)))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn render_mode_label(mode: AvatarRenderMode) -> &'static str {
    match mode {
        AvatarRenderMode::Hidden => "hidden",
        AvatarRenderMode::SafeCapsule => "safe_capsule",
        AvatarRenderMode::GltfAvatar => "gltf_avatar",
    }
}

/// Thread-safe unified session core shared by UniFFI and C ABI layers.
pub struct SessionCore {
    hot: Arc<RwLock<HotState>>,
    safety: Arc<PeerSafetyStore>,
}

impl Default for SessionCore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionCore {
    pub fn new() -> Self {
        Self {
            hot: Arc::new(RwLock::new(HotState::new())),
            safety: Arc::new(PeerSafetyStore::new()),
        }
    }

    pub fn set_event_listener(&self, listener: Option<EventCallback>) {
        self.hot.write().event_listener = listener;
    }

    /// Open a solo offline planet without starting any network sockets.
    pub fn open_offline_world(
        &self,
        config: OfflineWorldConfig,
    ) -> Result<SessionInfo, SessionCoreError> {
        self.leave();
        let state_dir = validate_tpv_isolated_state_dir(&config.state_dir)?;
        let display_opt = if config.display_name.trim().is_empty() {
            None
        } else {
            Some(config.display_name.as_str())
        };
        let identity = Identity::load_or_create(&state_dir, display_opt)
            .map_err(|e| SessionCoreError::Storage(e.to_string()))?;
        let secret = identity.secret_key();
        let peer_id = identity.id();
        let did = encode_did_key(secret.public().as_bytes());
        let params = PlanetParams {
            seed: config.seed,
            gen_version: if config.gen_version == 0 {
                1
            } else {
                config.gen_version
            },
            radius: if config.radius.is_finite() && config.radius > 0.0 {
                config.radius
            } else {
                64.0
            },
        };
        let world_name = if config.world_name.trim().is_empty() {
            "Offline World".to_string()
        } else {
            config.world_name
        };
        let doc = match load_hosted_world(&state_dir) {
            Ok(Some(loaded)) => loaded,
            _ => WorldDoc::new(params, config.manifold, &world_name, &peer_id),
        };
        doc.set_profile_name(&peer_id, &identity.display_name);
        let _ = save_hosted_world(&state_dir, &doc);

        let world_id = derive_world_id(&peer_id, params.seed, params.gen_version);
        let acl_state = AclState::new(secret.public());

        let mut hot = self.hot.write();
        hot.active = true;
        hot.is_host = true;
        hot.can_edit = true;
        hot.world_id = world_id.clone();
        hot.world_name = world_name.clone();
        hot.manifold = config.manifold;
        hot.params = params;
        hot.local_planet = LocalPlanet::new(params);
        hot.local_tick = 0;
        hot.last_vel = [0.0; 3];
        hot.local_peer_id = peer_id.clone();
        hot.local_did = did.clone();
        hot.display_name = identity.display_name.clone();
        hot.state_dir = Some(state_dir);
        hot.ticket = None;
        hot.local_secret = Some(secret);
        hot.acl_state = Some(acl_state);
        hot.peers.clear();
        hot.sync_entities_from_doc(&doc, &self.safety);
        hot.offline_doc = Some(doc);
        hot.net_handle = NetworkHandle::None;
        hot.connection_state = ConnectionState::Connected;
        hot.push_event(CoreSessionEvent::ConnectionStateChanged {
            state: "offline".to_string(),
        });

        Ok(SessionInfo {
            world_id,
            world_name,
            local_peer_id: peer_id,
            local_did: did,
            display_name: identity.display_name,
            ticket: None,
            is_host: true,
            can_edit: true,
        })
    }

    /// Host a multi-peer world on the dedicated `worlds-core-net` Tokio runtime.
    pub fn host_world(&self, config: HostWorldConfig) -> Result<SessionInfo, SessionCoreError> {
        self.leave();
        let state_dir = validate_tpv_isolated_state_dir(&config.state_dir)?;
        let display_opt = if config.display_name.trim().is_empty() {
            None
        } else {
            Some(config.display_name.as_str())
        };
        let identity = Identity::load_or_create(&state_dir, display_opt)
            .map_err(|e| SessionCoreError::Storage(e.to_string()))?;
        let secret = identity.secret_key();
        let peer_id = identity.id();
        let did = encode_did_key(secret.public().as_bytes());
        let params = PlanetParams {
            seed: config.seed,
            gen_version: if config.gen_version == 0 {
                1
            } else {
                config.gen_version
            },
            radius: if config.radius.is_finite() && config.radius > 0.0 {
                config.radius
            } else {
                64.0
            },
        };
        let world_name = if config.world_name.trim().is_empty() {
            "Hosted World".to_string()
        } else {
            config.world_name
        };
        let max_peers = if config.max_peers == 0 {
            MAX_PEERS
        } else {
            (config.max_peers as usize).min(MAX_PEERS)
        };
        let relay_map = parse_relay_map(&config.relay_urls)?;

        let doc = match load_hosted_world(&state_dir) {
            Ok(Some(loaded)) => loaded,
            _ => WorldDoc::new(params, config.manifold, &world_name, &peer_id),
        };
        doc.set_profile_name(&peer_id, &identity.display_name);
        let _ = save_hosted_world(&state_dir, &doc);

        let rt = net_runtime();
        let endpoint: Endpoint = rt
            .block_on(async {
                if let Some(map) = relay_map {
                    bind_relay_with_key(map, None, Some(secret.clone())).await
                } else if config.local_only {
                    bind_local_with_key(Some(secret.clone())).await
                } else {
                    bind_host_with_key(Some(secret.clone())).await
                }
            })
            .map_err(|e| SessionCoreError::Network(e.to_string()))?;

        let world_doc = Arc::new(AsyncMutex::new(doc));
        let persist_dir = state_dir.clone();

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let host_doc = Arc::clone(&world_doc);
        let ticket = rt.block_on(async {
            let persister = HostedWorldPersister::spawn(persist_dir, Arc::clone(&host_doc));
            let on_change = persister.on_change_callback();
            let session = HostSession::start(endpoint, host_doc, max_peers, Some(on_change));
            let ticket = session.ticket();
            tokio::spawn(async move {
                let _ = shutdown_rx.await;
                session.shutdown().await;
                let _ = persister.flush().await;
            });
            ticket
        });

        let world_id = derive_world_id(&peer_id, params.seed, params.gen_version);
        let acl_state = AclState::new(secret.public());

        let mut hot = self.hot.write();
        hot.active = true;
        hot.is_host = true;
        hot.can_edit = true;
        hot.world_id = world_id.clone();
        hot.world_name = world_name.clone();
        hot.manifold = config.manifold;
        hot.params = params;
        hot.local_planet = LocalPlanet::new(params);
        hot.local_tick = 0;
        hot.last_vel = [0.0; 3];
        hot.local_peer_id = peer_id.clone();
        hot.local_did = did.clone();
        hot.display_name = identity.display_name.clone();
        hot.state_dir = Some(state_dir);
        hot.ticket = Some(ticket.clone());
        hot.local_secret = Some(secret);
        hot.acl_state = Some(acl_state);
        hot.peers.clear();
        if let Ok(guard) = world_doc.try_lock() {
            hot.sync_entities_from_doc(&guard, &self.safety);
        }
        hot.offline_doc = None;
        hot.net_handle = NetworkHandle::Host {
            shutdown_tx: Some(shutdown_tx),
            world_doc,
        };
        hot.connection_state = ConnectionState::Connected;
        hot.push_event(CoreSessionEvent::ConnectionStateChanged {
            state: "hosting".to_string(),
        });

        Ok(SessionInfo {
            world_id,
            world_name,
            local_peer_id: peer_id,
            local_did: did,
            display_name: identity.display_name,
            ticket: Some(ticket),
            is_host: true,
            can_edit: true,
        })
    }

    /// Join an existing hosted world via `EndpointTicket` on the dedicated Tokio runtime.
    pub fn join_world(&self, config: JoinWorldConfig) -> Result<SessionInfo, SessionCoreError> {
        self.join_world_with_reconnect_config(config, ReconnectConfig::default())
    }

    /// Join an existing hosted world with an explicit [`ReconnectConfig`] for bounded
    /// exponential-backoff retries on disconnect.
    pub fn join_world_with_reconnect_config(
        &self,
        config: JoinWorldConfig,
        reconnect_config: ReconnectConfig,
    ) -> Result<SessionInfo, SessionCoreError> {
        self.leave();
        let state_dir = validate_tpv_isolated_state_dir(&config.state_dir)?;
        let display_opt = if config.display_name.trim().is_empty() {
            None
        } else {
            Some(config.display_name.as_str())
        };
        let identity = Identity::load_or_create(&state_dir, display_opt)
            .map_err(|e| SessionCoreError::Storage(e.to_string()))?;
        let secret = identity.secret_key();
        let peer_id = identity.id();
        let did = encode_did_key(secret.public().as_bytes());
        let relay_map = parse_relay_map(&config.relay_urls)?;

        let cached_doc = load_guest_world(&state_dir)
            .ok()
            .flatten()
            .unwrap_or_else(|| WorldDoc::from_doc(loro::LoroDoc::new()));

        let rt = net_runtime();
        let safety = Arc::clone(&self.safety);
        let ticket_str = config.ticket.clone();
        let display_name_str = identity.display_name.clone();

        let (endpoint, peer_session) = rt
            .block_on(async {
                let endpoint = if let Some(map) = relay_map {
                    bind_relay_with_key(map, None, Some(secret.clone())).await?
                } else if config.local_only {
                    bind_local_join_with_key(Some(secret.clone())).await?
                } else {
                    bind_host_with_key(Some(secret.clone())).await?
                };
                let session = PeerSession::join_with_safety(
                    &endpoint,
                    &ticket_str,
                    cached_doc,
                    Some(&display_name_str),
                    Some(safety),
                )
                .await?;
                Ok::<(Endpoint, PeerSession), crate::net::BoxError>((endpoint, session))
            })
            .map_err(|e| SessionCoreError::Network(e.to_string()))?;

        let world_doc = Arc::clone(&peer_session.doc);
        let host_id = peer_session.host.clone();
        let (seed, gen_version, radius, manifold, world_name) = rt.block_on(async {
            let d = world_doc.lock().await;
            let _ = save_guest_world(&state_dir, &d);
            let wmap = d.doc().get_map("world");
            let seed = match wmap.get("seed") {
                Some(loro::ValueOrContainer::Value(loro::LoroValue::String(s))) => {
                    s.parse::<u64>().unwrap_or(42)
                }
                _ => 42,
            };
            let gen_version = match wmap.get("gen_version") {
                Some(loro::ValueOrContainer::Value(loro::LoroValue::I64(v))) => v as u32,
                _ => 1,
            };
            let radius = match wmap.get("radius") {
                Some(loro::ValueOrContainer::Value(loro::LoroValue::Double(r))) => r,
                _ => 64.0,
            };
            let manifold = match wmap.get("manifold") {
                Some(loro::ValueOrContainer::Value(loro::LoroValue::String(m))) => {
                    Manifold::parse(&m).unwrap_or(Manifold::Sphere)
                }
                _ => Manifold::Sphere,
            };
            let world_name = match wmap.get("name") {
                Some(loro::ValueOrContainer::Value(loro::LoroValue::String(n))) => n.to_string(),
                _ => "Joined World".to_string(),
            };
            (seed, gen_version, radius, manifold, world_name)
        });

        let params = PlanetParams {
            seed,
            gen_version,
            radius,
        };
        let world_id = derive_world_id(&host_id, seed, gen_version);

        let (avatar_tx, mut avatar_rx) = mpsc::channel::<AvatarPacket>(AVATAR_CHANNEL_CAPACITY);
        let (diff_tx, mut diff_rx) = mpsc::channel::<Vec<u8>>(64);
        let (chat_tx, mut chat_rx) = mpsc::channel::<String>(64);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (reconnect_tx, mut reconnect_rx) = mpsc::unbounded_channel::<()>();

        let hot_bg = Arc::clone(&self.hot);
        let safety_bg = Arc::clone(&self.safety);
        let bg_doc = Arc::clone(&world_doc);
        let persist_dir = state_dir.clone();

        rt.spawn(async move {
            let mut sync_tick = tokio::time::interval(Duration::from_millis(200));
            let mut active_session = Some(peer_session);
            let mut pending_reason = String::new();

            loop {
                if let Some(session) = active_session.take() {
                    let mut incoming_avatars = session.subscribe_avatars();
                    let mut incoming_chat = session.subscribe_chat();
                    let disconnect_reason = loop {
                        tokio::select! {
                            _ = &mut shutdown_rx => {
                                session.close().await;
                                endpoint.close().await;
                                return;
                            }
                            reason = session.wait_disconnected() => {
                                break reason;
                            }
                            req = reconnect_rx.recv() => {
                                if req.is_none() {
                                    session.close().await;
                                    endpoint.close().await;
                                    return;
                                }
                                while reconnect_rx.try_recv().is_ok() {}
                                break "manual rejoin requested".to_string();
                            }
                            Some(pkt) = avatar_rx.recv() => {
                                let _ = session.send_avatar(&pkt);
                            }
                            Some(diff) = diff_rx.recv() => {
                                match session.send_diff(&diff).await {
                                    Ok(status) => {
                                        let accepted = status == "accepted";
                                        hot_bg.write().push_event(CoreSessionEvent::EditVerdict {
                                            op_id: "diff".to_string(),
                                            accepted,
                                            reason: status,
                                        });
                                    }
                                    Err(e) => {
                                        let msg = e.to_string();
                                        hot_bg.write().push_event(CoreSessionEvent::Error {
                                            code: -2,
                                            message: msg.clone(),
                                        });
                                        break format!("host diff stream failed: {msg}");
                                    }
                                }
                            }
                            Some(body) = chat_rx.recv() => {
                                if let Err(e) = session.send_chat(ChatChannel::Say, None, &body).await {
                                    let msg = e.to_string();
                                    hot_bg.write().push_event(CoreSessionEvent::Error {
                                        code: -3,
                                        message: msg.clone(),
                                    });
                                    break format!("host chat stream failed: {msg}");
                                }
                            }
                            Ok((origin, pkt)) = incoming_avatars.recv() => {
                                let mut hot = hot_bg.write();
                                let is_new = !hot.peers.contains_key(&origin);
                                let display = hot.peers.get(&origin)
                                    .map(|p| p.display_name.clone())
                                    .unwrap_or_else(|| origin.chars().take(8).collect());
                                hot.peers.insert(origin.clone(), RemotePeerState {
                                    display_name: display.clone(),
                                    world_pos: [pkt.pos[0] as f64, pkt.pos[1] as f64, pkt.pos[2] as f64],
                                    rot: pkt.rot,
                                    vel: pkt.vel,
                                    tick: pkt.tick,
                                    flags: pkt.flags,
                                    last_seen: Instant::now(),
                                });
                                if is_new {
                                    hot.push_event(CoreSessionEvent::PeerJoined {
                                        peer_id: origin,
                                        display_name: display,
                                    });
                                }
                            }
                            Ok(incoming) = incoming_chat.recv() => {
                                let sender_id = incoming.sender.to_string();
                                let mut hot = hot_bg.write();
                                let display_name = hot.peers.get(&sender_id)
                                    .map(|p| p.display_name.clone())
                                    .unwrap_or_else(|| sender_id.chars().take(8).collect());
                                hot.push_event(CoreSessionEvent::ChatReceived(ChatMessage {
                                    sender_id,
                                    display_name,
                                    body: incoming.text,
                                    timestamp_ms: incoming.timestamp_ms,
                                    local_echo: false,
                                }));
                            }
                            _ = sync_tick.tick() => {
                                if let Ok(d) = bg_doc.try_lock() {
                                    let _ = save_guest_world(&persist_dir, &d);
                                    hot_bg.write().sync_entities_from_doc(&d, &safety_bg);
                                }
                            }
                        }
                    };

                    session.close().await;
                    {
                        let mut hot = hot_bg.write();
                        let stale_peers: Vec<String> = hot.peers.keys().cloned().collect();
                        hot.peers.clear();
                        for stale_id in stale_peers {
                            hot.push_event(CoreSessionEvent::PeerLeft { peer_id: stale_id });
                        }
                    }
                    pending_reason = disconnect_reason;
                }

                let mut last_reason = pending_reason.clone();
                let mut reconnected = None;
                for attempt in 1..=reconnect_config.max_reconnect_attempts {
                    let delay = reconnect_config.backoff_for_attempt(attempt);
                    {
                        let mut hot = hot_bg.write();
                        hot.connection_state = ConnectionState::Reconnecting {
                            attempt,
                            max_attempts: reconnect_config.max_reconnect_attempts,
                            delay_ms: delay.as_millis() as u64,
                            reason: last_reason.clone(),
                        };
                        hot.push_event(CoreSessionEvent::ConnectionStateChanged {
                            state: "reconnecting".to_string(),
                        });
                    }

                    let sleep = tokio::time::sleep(delay);
                    tokio::pin!(sleep);
                    tokio::select! {
                        _ = &mut shutdown_rx => {
                            endpoint.close().await;
                            return;
                        }
                        req = reconnect_rx.recv() => {
                            if req.is_none() {
                                endpoint.close().await;
                                return;
                            }
                            while reconnect_rx.try_recv().is_ok() {}
                        }
                        _ = &mut sleep => {}
                    }

                    let doc_handle = {
                        let d = bg_doc.lock().await;
                        WorldDoc::from_doc(d.doc().clone())
                    };
                    let join_fut = tokio::time::timeout(
                        reconnect_config.connect_timeout,
                        PeerSession::join_with_safety(
                            &endpoint,
                            &ticket_str,
                            doc_handle,
                            Some(&display_name_str),
                            Some(Arc::clone(&safety_bg)),
                        ),
                    );
                    tokio::select! {
                        _ = &mut shutdown_rx => {
                            endpoint.close().await;
                            return;
                        }
                        res = join_fut => {
                            match res {
                                Ok(Ok(new_session)) => {
                                    reconnected = Some(new_session);
                                    break;
                                }
                                Ok(Err(e)) => {
                                    last_reason = e.to_string();
                                }
                                Err(_) => {
                                    last_reason = format!(
                                        "reconnect attempt {attempt} timed out after {}ms",
                                        reconnect_config.connect_timeout.as_millis()
                                    );
                                }
                            }
                        }
                    }
                }

                if let Some(new_session) = reconnected {
                    {
                        let d = bg_doc.lock().await;
                        let _ = save_guest_world(&persist_dir, &d);
                        hot_bg.write().sync_entities_from_doc(&d, &safety_bg);
                    }
                    {
                        let mut hot = hot_bg.write();
                        hot.connection_state = ConnectionState::Connected;
                        hot.push_event(CoreSessionEvent::ConnectionStateChanged {
                            state: "connected".to_string(),
                        });
                    }
                    active_session = Some(new_session);
                    continue;
                }

                {
                    let mut hot = hot_bg.write();
                    hot.connection_state = ConnectionState::Disconnected {
                        reason: last_reason.clone(),
                    };
                    hot.push_event(CoreSessionEvent::ConnectionStateChanged {
                        state: "disconnected".to_string(),
                    });
                }

                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => {
                            endpoint.close().await;
                            return;
                        }
                        req = reconnect_rx.recv() => {
                            if req.is_none() {
                                endpoint.close().await;
                                return;
                            }
                            while reconnect_rx.try_recv().is_ok() {}
                            pending_reason = "manual rejoin requested".to_string();
                            break;
                        }
                        Some(_) = avatar_rx.recv() => {}
                        Some(_) = diff_rx.recv() => {}
                        Some(_) = chat_rx.recv() => {}
                    }
                }
            }
        });

        let mut hot = self.hot.write();
        hot.active = true;
        hot.is_host = false;
        hot.can_edit = false;
        hot.world_id = world_id.clone();
        hot.world_name = world_name.clone();
        hot.manifold = manifold;
        hot.params = params;
        hot.local_planet = LocalPlanet::new(params);
        hot.local_tick = 0;
        hot.last_vel = [0.0; 3];
        hot.local_peer_id = peer_id.clone();
        hot.local_did = did.clone();
        hot.display_name = identity.display_name.clone();
        hot.state_dir = Some(state_dir);
        hot.ticket = Some(config.ticket);
        hot.local_secret = Some(secret);
        hot.acl_state = None;
        hot.peers.clear();
        hot.avatar_tx = Some(avatar_tx);
        if let Ok(d) = world_doc.try_lock() {
            hot.sync_entities_from_doc(&d, &self.safety);
        }
        hot.offline_doc = None;
        hot.connection_state = ConnectionState::Connected;
        hot.net_handle = NetworkHandle::Peer {
            shutdown_tx: Some(shutdown_tx),
            reconnect_tx,
            world_doc,
            diff_tx,
            chat_tx,
        };
        hot.push_event(CoreSessionEvent::ConnectionStateChanged {
            state: "connected".to_string(),
        });

        Ok(SessionInfo {
            world_id,
            world_name,
            local_peer_id: peer_id,
            local_did: did,
            display_name: identity.display_name,
            ticket: hot.ticket.clone(),
            is_host: false,
            can_edit: false,
        })
    }

    /// Returns the current connection lifecycle state of the session.
    pub fn connection_state(&self) -> ConnectionState {
        self.hot.read().connection_state.clone()
    }

    /// Returns the derived recovery banner UI state for the current connection state.
    pub fn recovery_banner(&self) -> RecoveryBannerState {
        self.hot.read().connection_state.recovery_banner()
    }

    /// Triggers an immediate manual reconnect attempt on an active joined peer session.
    ///
    /// Returns `true` if a joined peer session received the signal, or `false` if no
    /// joined peer session is active.
    pub fn request_reconnect(&self) -> bool {
        let hot = self.hot.read();
        if let NetworkHandle::Peer { reconnect_tx, .. } = &hot.net_handle {
            reconnect_tx.send(()).is_ok()
        } else {
            false
        }
    }

    /// Cleanly shut down any active session and release network resources.
    pub fn leave(&self) {
        let mut hot = self.hot.write();
        let prev = std::mem::replace(&mut hot.net_handle, NetworkHandle::None);
        match prev {
            NetworkHandle::None => {}
            NetworkHandle::Host {
                mut shutdown_tx, ..
            }
            | NetworkHandle::Peer {
                mut shutdown_tx, ..
            } => {
                if let Some(tx) = shutdown_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
        hot.avatar_tx = None;
        hot.offline_doc = None;
        hot.peers.clear();
        hot.entities.clear();
        if hot.active {
            hot.active = false;
            hot.connection_state = ConnectionState::Disconnected {
                reason: "left world".to_string(),
            };
            hot.push_event(CoreSessionEvent::ConnectionStateChanged {
                state: "disconnected".to_string(),
            });
        }
    }

    /// Strictly non-blocking f64 locomotion tick (`LocalPlanet::tick`), emitting a
    /// canonical 48-byte `AvatarPacket` over the bounded datagram channel.
    pub fn send_move(&self, input: MoveInput, dt_seconds: f64) -> LocalAvatarSnapshot {
        let mut hot = self.hot.write();
        let prev_pos = hot.local_planet.state.position;
        let next = hot.local_planet.tick(input, dt_seconds);
        let dt = dt_seconds.clamp(1e-6, 0.1);
        let vel = [
            ((next.position.x - prev_pos.x) / dt) as f32,
            ((next.position.y - prev_pos.y) / dt) as f32,
            ((next.position.z - prev_pos.z) / dt) as f32,
        ];
        hot.last_vel = vel;
        hot.local_tick = hot.local_tick.wrapping_add(1);

        let mut pkt_flags = 0u32;
        if next.grounded {
            pkt_flags |= flags::GROUNDED;
        }
        if input.fly {
            pkt_flags |= flags::FLYING;
        }
        if !hot.voice_muted {
            pkt_flags |= flags::VOICE_ACTIVE;
        }

        let pkt = AvatarPacket {
            pos: [
                next.position.x as f32,
                next.position.y as f32,
                next.position.z as f32,
            ],
            rot: next.orientation.to_f32_array(),
            vel,
            tick: hot.local_tick,
            flags: pkt_flags,
        };
        if let Some(tx) = &hot.avatar_tx {
            // Non-blocking: drop frame if channel is saturated (backpressure).
            let _ = tx.try_send(pkt);
        }

        LocalAvatarSnapshot {
            world_pos: next.position.to_array(),
            rel_pos: [0.0, 0.0, 0.0],
            rot: next.orientation.to_f32_array(),
            vel,
            cam_pitch: next.cam_pitch,
            tick: hot.local_tick,
            flags: pkt_flags,
            grounded: next.grounded,
        }
    }

    /// Deterministic f64 terrain height query (`PlanetParams::height_at`).
    pub fn sample_terrain_height(&self, dir_x: f64, dir_y: f64, dir_z: f64) -> f64 {
        let hot = self.hot.read();
        hot.params.height_at(Vec3d::new(dir_x, dir_y, dir_z))
    }

    /// Strictly non-blocking state poll. Subtracts `camera_origin` in `f64` before
    /// narrowing entity and peer coordinates to `[f32; 3]` for Filament upload.
    pub fn poll_state(&self, camera_origin: Vec3d) -> WorldStateSnapshot {
        let hot = self.hot.read();
        let now = Instant::now();
        let local_avatar = hot.build_local_snapshot(camera_origin);

        let entities = hot
            .entities
            .iter()
            .filter(|e| {
                e.author
                    .as_deref()
                    .map(|a| !self.safety.is_blocked_key_str(a))
                    .unwrap_or(true)
            })
            .map(|e| {
                let wp = Vec3d::from_array(e.world_pos);
                EntitySnapshot {
                    node_id: e.node_id.clone(),
                    asset_hash: e.asset_hash.clone(),
                    rel_pos: wp.camera_relative_f32(camera_origin),
                    rot: e.rot,
                    scale: e.scale,
                    author: e.author.clone(),
                }
            })
            .collect();

        let peers: Vec<PeerSnapshot> = hot
            .peers
            .iter()
            .filter(|(peer_id, _)| !self.safety.is_blocked_key_str(peer_id))
            .map(|(peer_id, p)| {
                let wp = Vec3d::from_array(p.world_pos);
                let render_mode = peer_id
                    .parse::<EndpointId>()
                    .map(|ep| render_mode_label(self.safety.resolve_avatar_render_mode(ep)))
                    .unwrap_or("safe_capsule")
                    .to_string();
                PeerSnapshot {
                    peer_id: peer_id.clone(),
                    display_name: p.display_name.clone(),
                    rel_pos: wp.camera_relative_f32(camera_origin),
                    rot: p.rot,
                    vel: p.vel,
                    tick: p.tick,
                    flags: p.flags,
                    stale_ms: now.duration_since(p.last_seen).as_millis() as u32,
                    render_mode,
                }
            })
            .collect();

        WorldStateSnapshot {
            world_id: hot.world_id.clone(),
            manifold: hot.manifold,
            seed: hot.params.seed,
            gen_version: hot.params.gen_version,
            radius: hot.params.radius,
            local_avatar,
            entities,
            connected_peers: peers.len() as u32,
            peers,
            is_host: hot.is_host,
            can_edit: hot.can_edit,
            voice_muted: hot.voice_muted,
            voice_deafened: hot.voice_deafened,
            safe_mode: self.safety.is_safe_mode(),
        }
    }

    /// Non-blocking drain of up to `max_events` from the bounded 256-entry queue.
    pub fn drain_events(&self, max_events: u32) -> Vec<CoreSessionEvent> {
        let mut hot = self.hot.write();
        let count = (max_events as usize).min(hot.events.len());
        hot.events.drain(..count).collect()
    }

    /// Place a persistent scene object through `WorldDoc` admission.
    pub fn place_object(&self, req: PlaceObjectRequest) -> Result<EditResult, SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active {
            return Err(SessionCoreError::NotActive(
                "no active world session".to_string(),
            ));
        }
        let author = hot.local_peer_id.clone();
        if !hot.can_edit && !hot.is_host {
            let reason = "refused: local peer is read-only visitor".to_string();
            hot.push_event(CoreSessionEvent::EditVerdict {
                op_id: "place_object".to_string(),
                accepted: false,
                reason: reason.clone(),
            });
            return Ok(EditResult {
                accepted: false,
                node_id: None,
                reason,
            });
        }

        if let Some(doc) = &hot.offline_doc {
            let parent = req
                .parent_id
                .as_deref()
                .and_then(|id| doc.find_node_by_id(id));
            return match doc.spawn_object(
                parent,
                &req.asset_hash,
                req.pos,
                req.rot,
                req.scale,
                &author,
            ) {
                Ok(node) => {
                    let node_id = node.to_string();
                    if let Some(dir) = &hot.state_dir {
                        let _ = save_hosted_world(dir, doc);
                    }
                    let doc_clone = WorldDoc::from_doc(doc.doc().clone());
                    hot.sync_entities_from_doc(&doc_clone, &self.safety);
                    hot.push_event(CoreSessionEvent::EditVerdict {
                        op_id: node_id.clone(),
                        accepted: true,
                        reason: "accepted".to_string(),
                    });
                    Ok(EditResult {
                        accepted: true,
                        node_id: Some(node_id),
                        reason: "accepted".to_string(),
                    })
                }
                Err(e) => Ok(EditResult {
                    accepted: false,
                    node_id: None,
                    reason: e.to_string(),
                }),
            };
        }

        let state_dir = hot.state_dir.clone();
        match &hot.net_handle {
            NetworkHandle::Host { world_doc, .. } => {
                let wd = Arc::clone(world_doc);
                let result = net_runtime().block_on(async {
                    let doc = wd.lock().await;
                    let parent = req
                        .parent_id
                        .as_deref()
                        .and_then(|id| doc.find_node_by_id(id));
                    let res = doc.spawn_object(
                        parent,
                        &req.asset_hash,
                        req.pos,
                        req.rot,
                        req.scale,
                        &author,
                    );
                    if res.is_ok() {
                        if let Some(dir) = &state_dir {
                            let _ = save_hosted_world(dir, &doc);
                        }
                    }
                    let snapshot_doc = WorldDoc::from_doc(doc.doc().clone());
                    (res, snapshot_doc)
                });
                match result.0 {
                    Ok(node) => {
                        let node_id = node.to_string();
                        hot.sync_entities_from_doc(&result.1, &self.safety);
                        Ok(EditResult {
                            accepted: true,
                            node_id: Some(node_id),
                            reason: "accepted".to_string(),
                        })
                    }
                    Err(e) => Ok(EditResult {
                        accepted: false,
                        node_id: None,
                        reason: e.to_string(),
                    }),
                }
            }
            NetworkHandle::Peer {
                world_doc, diff_tx, ..
            } => {
                let wd = Arc::clone(world_doc);
                let dtx = diff_tx.clone();
                let res = net_runtime().block_on(async {
                    let doc = wd.lock().await;
                    let vv = doc.version_vector();
                    let parent = req
                        .parent_id
                        .as_deref()
                        .and_then(|id| doc.find_node_by_id(id));
                    match doc.spawn_object(
                        parent,
                        &req.asset_hash,
                        req.pos,
                        req.rot,
                        req.scale,
                        &author,
                    ) {
                        Ok(node) => {
                            if let Some(diff) = doc.export_updates_since(&vv) {
                                let _ = dtx.try_send(diff);
                            }
                            Ok(node.to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    }
                });
                match res {
                    Ok(node_id) => Ok(EditResult {
                        accepted: true,
                        node_id: Some(node_id),
                        reason: "submitted".to_string(),
                    }),
                    Err(reason) => Ok(EditResult {
                        accepted: false,
                        node_id: None,
                        reason,
                    }),
                }
            }
            NetworkHandle::None => Err(SessionCoreError::NotActive(
                "no active world document".to_string(),
            )),
        }
    }

    /// Remove a persistent scene object by `TreeID` string.
    pub fn remove_object(&self, node_id: &str) -> Result<EditResult, SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active {
            return Err(SessionCoreError::NotActive(
                "no active world session".to_string(),
            ));
        }
        if !hot.can_edit && !hot.is_host {
            return Ok(EditResult {
                accepted: false,
                node_id: None,
                reason: "refused: local peer is read-only visitor".to_string(),
            });
        }
        if let Some(doc) = &hot.offline_doc {
            let Some(node) = doc.find_node_by_id(node_id) else {
                return Ok(EditResult {
                    accepted: false,
                    node_id: None,
                    reason: format!("node not found: {node_id}"),
                });
            };
            let removed = doc.remove_object(node);
            if removed {
                if let Some(dir) = &hot.state_dir {
                    let _ = save_hosted_world(dir, doc);
                }
                let snap = WorldDoc::from_doc(doc.doc().clone());
                hot.sync_entities_from_doc(&snap, &self.safety);
            }
            return Ok(EditResult {
                accepted: removed,
                node_id: Some(node_id.to_string()),
                reason: if removed { "accepted" } else { "delete failed" }.to_string(),
            });
        }
        if let NetworkHandle::Host { world_doc, .. } = &hot.net_handle {
            let wd = Arc::clone(world_doc);
            let state_dir = hot.state_dir.clone();
            let (removed, snap) = net_runtime().block_on(async {
                let doc = wd.lock().await;
                let removed = doc
                    .find_node_by_id(node_id)
                    .map(|n| doc.remove_object(n))
                    .unwrap_or(false);
                if removed {
                    if let Some(dir) = &state_dir {
                        let _ = save_hosted_world(dir, &doc);
                    }
                }
                (removed, WorldDoc::from_doc(doc.doc().clone()))
            });
            if removed {
                hot.sync_entities_from_doc(&snap, &self.safety);
            }
            return Ok(EditResult {
                accepted: removed,
                node_id: Some(node_id.to_string()),
                reason: if removed {
                    "accepted"
                } else {
                    "node not found"
                }
                .to_string(),
            });
        }
        Ok(EditResult {
            accepted: false,
            node_id: None,
            reason: "host-side removal required".to_string(),
        })
    }

    /// Reparent an existing scene object.
    pub fn reparent_object(
        &self,
        node_id: &str,
        new_parent_id: Option<&str>,
    ) -> Result<EditResult, SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active {
            return Err(SessionCoreError::NotActive(
                "no active world session".to_string(),
            ));
        }
        if !hot.can_edit && !hot.is_host {
            return Ok(EditResult {
                accepted: false,
                node_id: None,
                reason: "refused: local peer is read-only visitor".to_string(),
            });
        }
        if let Some(doc) = &hot.offline_doc {
            let Some(node) = doc.find_node_by_id(node_id) else {
                return Ok(EditResult {
                    accepted: false,
                    node_id: None,
                    reason: format!("node not found: {node_id}"),
                });
            };
            let parent = new_parent_id.and_then(|pid| doc.find_node_by_id(pid));
            doc.reparent_object(node, parent);
            if let Some(dir) = &hot.state_dir {
                let _ = save_hosted_world(dir, doc);
            }
            let snap = WorldDoc::from_doc(doc.doc().clone());
            hot.sync_entities_from_doc(&snap, &self.safety);
            return Ok(EditResult {
                accepted: true,
                node_id: Some(node_id.to_string()),
                reason: "accepted".to_string(),
            });
        }
        Ok(EditResult {
            accepted: false,
            node_id: None,
            reason: "reparenting requires host or offline world".to_string(),
        })
    }

    /// Host-side CRDT diff admission (`WorldDoc::import_diff`).
    pub fn import_world_diff(
        &self,
        sender_peer_id: &str,
        diff_bytes: &[u8],
    ) -> Result<EditResult, SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active {
            return Err(SessionCoreError::NotActive(
                "no active world session".to_string(),
            ));
        }
        if let Some(doc) = &hot.offline_doc {
            return match doc.import_diff(sender_peer_id, diff_bytes) {
                Ok(()) => {
                    let snap = WorldDoc::from_doc(doc.doc().clone());
                    hot.sync_entities_from_doc(&snap, &self.safety);
                    Ok(EditResult {
                        accepted: true,
                        node_id: None,
                        reason: "accepted".to_string(),
                    })
                }
                Err(e) => Ok(EditResult {
                    accepted: false,
                    node_id: None,
                    reason: e.to_string(),
                }),
            };
        }
        if let NetworkHandle::Host { world_doc, .. } = &hot.net_handle {
            let wd = Arc::clone(world_doc);
            let (res, snap) = net_runtime().block_on(async {
                let doc = wd.lock().await;
                let res = doc.import_diff(sender_peer_id, diff_bytes);
                let snap = WorldDoc::from_doc(doc.doc().clone());
                (res, snap)
            });
            return match res {
                Ok(()) => {
                    hot.sync_entities_from_doc(&snap, &self.safety);
                    Ok(EditResult {
                        accepted: true,
                        node_id: None,
                        reason: "accepted".to_string(),
                    })
                }
                Err(e) => Ok(EditResult {
                    accepted: false,
                    node_id: None,
                    reason: e.to_string(),
                }),
            };
        }
        Err(SessionCoreError::AdmissionDenied(
            "only host can run diff admission".to_string(),
        ))
    }

    /// Send an ephemeral chat message (`TAG_CHAT = 0x08`).
    pub fn send_chat(&self, body: &str) -> Result<ChatSendResult, SessionCoreError> {
        let Ok(sanitized) = sanitize_chat_body(body) else {
            return Ok(ChatSendResult {
                accepted: false,
                timestamp_ms: now_unix_ms(),
                reason: "chat message invalid or too long".to_string(),
            });
        };
        let mut hot = self.hot.write();
        if !hot.active {
            return Err(SessionCoreError::NotActive(
                "no active world session".to_string(),
            ));
        }
        let ts = now_unix_ms();
        if let NetworkHandle::Peer { chat_tx, .. } = &hot.net_handle {
            let _ = chat_tx.try_send(sanitized.clone());
        }
        let msg = ChatMessage {
            sender_id: hot.local_peer_id.clone(),
            display_name: hot.display_name.clone(),
            body: sanitized,
            timestamp_ms: ts,
            local_echo: true,
        };
        hot.push_event(CoreSessionEvent::ChatReceived(msg));
        Ok(ChatSendResult {
            accepted: true,
            timestamp_ms: ts,
            reason: "sent".to_string(),
        })
    }

    /// Grant editor / builder permissions to `peer_id` (host-only).
    pub fn grant_editor(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active || !hot.is_host {
            return Err(SessionCoreError::AdmissionDenied(
                "only world host can grant editor permissions".to_string(),
            ));
        }
        let state_dir = hot.state_dir.clone();
        if let Some(doc) = &mut hot.offline_doc {
            doc.grant_editor(peer_id);
            if let Some(dir) = &state_dir {
                let _ = save_hosted_world(dir, doc);
            }
        } else if let NetworkHandle::Host { world_doc, .. } = &hot.net_handle {
            let wd = Arc::clone(world_doc);
            let dir = hot.state_dir.clone();
            let pid = peer_id.to_string();
            net_runtime().block_on(async {
                let mut doc = wd.lock().await;
                doc.grant_editor(&pid);
                if let Some(d) = dir {
                    let _ = save_hosted_world(&d, &doc);
                }
            });
        }
        if let (Some(acl), Ok(ep)) = (&mut hot.acl_state, peer_id.parse::<EndpointId>()) {
            acl.roles.insert(ep, Role::Builder);
        }
        hot.push_event(CoreSessionEvent::EditorGrantChanged {
            peer_id: peer_id.to_string(),
            granted: true,
        });
        Ok(())
    }

    /// Revoke editor / builder permissions from `peer_id` and bump ACL epoch (host-only).
    pub fn revoke_editor(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let mut hot = self.hot.write();
        if !hot.active || !hot.is_host {
            return Err(SessionCoreError::AdmissionDenied(
                "only world host can revoke editor permissions".to_string(),
            ));
        }
        let state_dir = hot.state_dir.clone();
        if let Some(doc) = &mut hot.offline_doc {
            doc.revoke_editor(peer_id);
            if let Some(dir) = &state_dir {
                let _ = save_hosted_world(dir, doc);
            }
        } else if let NetworkHandle::Host { world_doc, .. } = &hot.net_handle {
            let wd = Arc::clone(world_doc);
            let dir = hot.state_dir.clone();
            let pid = peer_id.to_string();
            net_runtime().block_on(async {
                let mut doc = wd.lock().await;
                doc.revoke_editor(&pid);
                if let Some(d) = dir {
                    let _ = save_hosted_world(&d, &doc);
                }
            });
        }
        if let (Some(acl), Ok(ep)) = (&mut hot.acl_state, peer_id.parse::<EndpointId>()) {
            acl.roles.remove(&ep);
            acl.acl_epoch = acl.acl_epoch.saturating_add(1);
        }
        hot.push_event(CoreSessionEvent::EditorGrantChanged {
            peer_id: peer_id.to_string(),
            granted: false,
        });
        Ok(())
    }

    /// Issue a host-signed `acl::CapabilityToken` JSON string for `grantee_peer_id`.
    pub fn issue_capability_token(
        &self,
        grantee_peer_id: &str,
        ttl_seconds: u64,
    ) -> Result<String, SessionCoreError> {
        let hot = self.hot.read();
        if !hot.active || !hot.is_host {
            return Err(SessionCoreError::AdmissionDenied(
                "only world host can issue capability tokens".to_string(),
            ));
        }
        let secret = hot
            .local_secret
            .as_ref()
            .ok_or_else(|| SessionCoreError::NotActive("missing host key".to_string()))?;
        let grantee: EndpointId = grantee_peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        let epoch = hot.acl_state.as_ref().map(|a| a.acl_epoch).unwrap_or(1);
        let expires = current_unix_secs().saturating_add(ttl_seconds.max(60));
        let token = CapabilityToken::issue(secret, grantee, Role::Builder, epoch, expires);
        serde_json::to_string(&token).map_err(|e| SessionCoreError::InvalidArgument(e.to_string()))
    }

    /// Verify a host-signed `acl::CapabilityToken` JSON against the active host ACL epoch.
    pub fn verify_capability_token(
        &self,
        token_json: &str,
        now_unix_secs: u64,
    ) -> Result<bool, SessionCoreError> {
        let hot = self.hot.read();
        let token: CapabilityToken = serde_json::from_str(token_json)
            .map_err(|e| SessionCoreError::InvalidArgument(e.to_string()))?;
        let (host_id, min_epoch) = if let Some(acl) = &hot.acl_state {
            (acl.host_id, acl.acl_epoch)
        } else {
            (token.host_id, 0)
        };
        Ok(token
            .verify(&host_id, &token.grantee_id, min_epoch, now_unix_secs)
            .is_ok())
    }

    /// Query a peer's role label (`"Host"`, `"Builder"`, or `"Visitor"`).
    pub fn get_peer_role(&self, peer_id: &str) -> String {
        let hot = self.hot.read();
        if peer_id == hot.local_peer_id && hot.is_host {
            return Role::Owner.display_label().to_string();
        }
        if let (Some(acl), Ok(ep)) = (&hot.acl_state, peer_id.parse::<EndpointId>()) {
            return acl.role_of(&ep).display_label().to_string();
        }
        if let Some(doc) = &hot.offline_doc {
            if doc.can_write(peer_id) {
                return Role::Builder.display_label().to_string();
            }
        }
        Role::Visitor.display_label().to_string()
    }

    // ---- Voice ----

    pub fn set_voice_muted(&self, muted: bool) {
        self.hot.write().voice_muted = muted;
    }

    pub fn set_voice_deafened(&self, deafened: bool) {
        self.hot.write().voice_deafened = deafened;
    }

    /// Compute tangent-plane 3D spatial audio parameters for a speaker in `f64` world space.
    pub fn compute_spatial_audio(
        &self,
        listener_pos: Vec3d,
        listener_orientation: Quatd,
        listener_up: Vec3d,
        speaker_pos: Vec3d,
    ) -> SpatialAudioParams {
        let hot = self.hot.read();
        let rel_speaker = speaker_pos.camera_relative_f32(listener_pos);
        let listener = ListenerPose {
            position: [0.0, 0.0, 0.0],
            orientation: listener_orientation.to_f32_array(),
            up: [
                listener_up.x as f32,
                listener_up.y as f32,
                listener_up.z as f32,
            ],
        };
        compute_spatial_audio(
            listener,
            rel_speaker,
            &hot.voice_config,
            1.0,
            hot.voice_deafened,
        )
    }

    // ---- Safety & Abuse Reporting ----

    pub fn mute_peer(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        self.safety.mute_peer(ep);
        Ok(())
    }

    pub fn unmute_peer(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        self.safety.unmute_peer(ep);
        Ok(())
    }

    pub fn block_peer(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        self.safety.block_peer(ep);
        Ok(())
    }

    pub fn unblock_peer(&self, peer_id: &str) -> Result<(), SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        self.safety.unblock_peer(ep);
        Ok(())
    }

    pub fn set_safe_mode(&self, enabled: bool) {
        self.safety.set_safe_mode(enabled);
    }

    pub fn set_avatar_override(
        &self,
        peer_id: &str,
        override_mode: Option<&str>,
    ) -> Result<(), SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        let parsed = match override_mode {
            None | Some("") => None,
            Some("show_gltf") => Some(AvatarOverride::ShowGltf),
            Some("force_capsule") => Some(AvatarOverride::ForceCapsule),
            Some(other) => {
                return Err(SessionCoreError::InvalidArgument(format!(
                    "unknown avatar override: {other}"
                )))
            }
        };
        self.safety.set_avatar_override(ep, parsed);
        Ok(())
    }

    pub fn get_avatar_render_mode(&self, peer_id: &str) -> Result<String, SessionCoreError> {
        let ep: EndpointId = peer_id
            .parse()
            .map_err(|e| SessionCoreError::InvalidArgument(format!("invalid peer_id: {e}")))?;
        Ok(render_mode_label(self.safety.resolve_avatar_render_mode(ep)).to_string())
    }

    /// Create and Ed25519-sign an abuse report JSON payload using the local federated key.
    pub fn create_signed_abuse_report(
        &self,
        target_type: &str,
        target_id: &str,
        category: &str,
        notes: &str,
        timestamp_ms: u64,
    ) -> Result<String, SessionCoreError> {
        let hot = self.hot.read();
        let secret = hot
            .local_secret
            .as_ref()
            .ok_or_else(|| SessionCoreError::NotActive("no active identity key".to_string()))?;
        let ttype = match target_type {
            "world" => ReportTargetType::World,
            "peer" => ReportTargetType::Peer,
            other => {
                return Err(SessionCoreError::InvalidArgument(format!(
                    "invalid target_type: {other}"
                )))
            }
        };
        let cat = match category {
            "harassment" => ReportCategory::Harassment,
            "misrated_content" => ReportCategory::MisratedContent,
            "malicious_asset" => ReportCategory::MaliciousAsset,
            "spam" => ReportCategory::Spam,
            "other" => ReportCategory::Other,
            other => {
                return Err(SessionCoreError::InvalidArgument(format!(
                    "invalid category: {other}"
                )))
            }
        };
        let report = SignedAbuseReport::sign(secret, ttype, target_id, cat, notes, timestamp_ms)
            .map_err(|e| SessionCoreError::InvalidArgument(e.to_string()))?;
        report
            .to_json_string()
            .map_err(|e| SessionCoreError::InvalidArgument(e.to_string()))
    }

    // ---- TPV-Isolated Identity Backup & Restore ----

    /// Export the active federated Worlds Ed25519 identity as both an encrypted
    /// `.lpkey` blob and a 24-word BIP-39 recovery phrase.
    pub fn export_identity_backup(
        &self,
        passphrase: &str,
    ) -> Result<IdentityBackup, SessionCoreError> {
        if passphrase.trim().is_empty() {
            return Err(SessionCoreError::Backup(
                "passphrase must not be empty".to_string(),
            ));
        }
        let hot = self.hot.read();
        let secret = hot
            .local_secret
            .as_ref()
            .ok_or_else(|| SessionCoreError::NotActive("no active identity".to_string()))?;
        let mut raw_seed = secret.to_bytes();
        let did = encode_did_key(secret.public().as_bytes());
        let peer_id = secret.public().to_string();
        let display_name = hot.display_name.clone();

        let wordlist = Wordlist::official_bip39_english();
        let recovery_phrase_24 =
            RecoveryPhrase::from_entropy(raw_seed, &wordlist).to_phrase_string();

        let mut salt = [0u8; 16];
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut salt);
        rand::thread_rng().fill_bytes(&mut nonce_bytes);

        let mut key_bytes = [0u8; 32];
        pbkdf2::<Hmac<Sha256>>(
            passphrase.as_bytes(),
            &salt,
            LPKEY_PBKDF2_ITERATIONS,
            &mut key_bytes,
        )
        .map_err(|_| SessionCoreError::Backup("KDF failed".to_string()))?;

        let cipher = Aes256Gcm::new_from_slice(&key_bytes)
            .map_err(|_| SessionCoreError::Backup("cipher init failed".to_string()))?;
        key_bytes.zeroize();

        let mut plaintext = Vec::with_capacity(32 + display_name.len());
        plaintext.extend_from_slice(&raw_seed);
        plaintext.extend_from_slice(display_name.as_bytes());
        raw_seed.zeroize();

        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &plaintext,
                    aad: did.as_bytes(),
                },
            )
            .map_err(|_| SessionCoreError::Backup("encryption failed".to_string()))?;
        plaintext.zeroize();

        let mut blob = Vec::with_capacity(8 + 16 + 12 + ciphertext.len());
        blob.extend_from_slice(LPKEY_MAGIC);
        blob.extend_from_slice(&salt);
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);

        Ok(IdentityBackup {
            did,
            peer_id,
            display_name,
            encrypted_lpkey_b64: URL_SAFE_NO_PAD.encode(&blob),
            recovery_phrase_24,
        })
    }

    /// Restore a federated Worlds Ed25519 identity into a TPV-isolated `state_dir`.
    /// Refuses to overwrite an existing `identity.key` unless `overwrite == true`.
    pub fn import_identity_backup(
        &self,
        state_dir: &str,
        backup: &IdentityBackup,
        passphrase: &str,
        overwrite: bool,
    ) -> Result<IdentityInfo, SessionCoreError> {
        let dir = validate_tpv_isolated_state_dir(state_dir)?;
        let key_path = dir.join(IDENTITY_FILE);
        if key_path.exists() && !overwrite {
            return Err(SessionCoreError::Backup(
                "identity.key already exists; pass overwrite=true to replace".to_string(),
            ));
        }

        let (mut seed_bytes, restored_name) = if !backup.encrypted_lpkey_b64.trim().is_empty() {
            if passphrase.trim().is_empty() {
                return Err(SessionCoreError::Backup(
                    "passphrase required to decrypt .lpkey backup".to_string(),
                ));
            }
            let raw = URL_SAFE_NO_PAD
                .decode(backup.encrypted_lpkey_b64.trim())
                .map_err(|_| SessionCoreError::Backup("invalid base64url backup".to_string()))?;
            if raw.len() < 8 + 16 + 12 + 32 || &raw[..8] != LPKEY_MAGIC {
                return Err(SessionCoreError::Backup(
                    "invalid .lpkey magic or truncated payload".to_string(),
                ));
            }
            let salt = &raw[8..24];
            let nonce_bytes = &raw[24..36];
            let ciphertext = &raw[36..];

            let mut key_bytes = [0u8; 32];
            pbkdf2::<Hmac<Sha256>>(
                passphrase.as_bytes(),
                salt,
                LPKEY_PBKDF2_ITERATIONS,
                &mut key_bytes,
            )
            .map_err(|_| SessionCoreError::Backup("KDF failed".to_string()))?;
            let cipher = Aes256Gcm::new_from_slice(&key_bytes)
                .map_err(|_| SessionCoreError::Backup("cipher init failed".to_string()))?;
            key_bytes.zeroize();

            let mut plaintext = cipher
                .decrypt(
                    Nonce::from_slice(nonce_bytes),
                    Payload {
                        msg: ciphertext,
                        aad: backup.did.as_bytes(),
                    },
                )
                .map_err(|_| {
                    SessionCoreError::Backup(
                        "decryption failed (wrong passphrase or corrupted backup)".to_string(),
                    )
                })?;
            if plaintext.len() < 32 {
                plaintext.zeroize();
                return Err(SessionCoreError::Backup(
                    "decrypted seed truncated".to_string(),
                ));
            }
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&plaintext[..32]);
            let name = String::from_utf8(plaintext[32..].to_vec())
                .unwrap_or_else(|_| backup.display_name.clone());
            plaintext.zeroize();
            (seed, name)
        } else if !backup.recovery_phrase_24.trim().is_empty() {
            let normalized = backup
                .recovery_phrase_24
                .split_whitespace()
                .map(|w| w.to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            let wordlist = Wordlist::official_bip39_english();
            let phrase = RecoveryPhrase::parse(&normalized, &wordlist)
                .map_err(|_| SessionCoreError::Backup("invalid 24-word mnemonic".to_string()))?;
            let seed: [u8; 32] = *phrase.entropy();
            (seed, backup.display_name.clone())
        } else {
            return Err(SessionCoreError::Backup(
                "backup contains neither encrypted .lpkey nor recovery phrase".to_string(),
            ));
        };

        let secret = SecretKey::from_bytes(&seed_bytes);
        let did = encode_did_key(secret.public().as_bytes());
        if !backup.did.is_empty() && did != backup.did {
            seed_bytes.zeroize();
            return Err(SessionCoreError::Backup(
                "recovered DID does not match backup DID".to_string(),
            ));
        }

        std::fs::create_dir_all(&dir).map_err(|e| SessionCoreError::Storage(e.to_string()))?;
        write_owner_only_key(&key_path, &seed_bytes)?;
        seed_bytes.zeroize();

        let peer_id = secret.public().to_string();
        let display_name = if restored_name.trim().is_empty() {
            format!("traveler-{}", &peer_id[..8])
        } else {
            restored_name
        };
        let _ = std::fs::write(dir.join("profile.name"), format!("{display_name}\n"));

        Ok(IdentityInfo {
            peer_id,
            did,
            display_name,
        })
    }

    // ---- Procedural Generation ----

    /// Validate and execute a `.lpworld` procedural JSON recipe via `ProceduralEngine`.
    pub fn generate_procedural_world(
        recipe_json: &str,
    ) -> Result<ProceduralSummary, SessionCoreError> {
        let generated = ProceduralEngine::generate_from_json(recipe_json)
            .map_err(|e| SessionCoreError::Procedural(e.to_string()))?;
        let hash = generated.content_hash();
        let terrain_resolution = generated
            .terrain_heightmap
            .as_ref()
            .map(|h| h.width)
            .unwrap_or(0);
        Ok(ProceduralSummary {
            content_hash_hex: hex::encode(hash),
            has_terrain_heightmap: generated.terrain_heightmap.is_some(),
            terrain_resolution,
            mesh_count: generated.architecture_meshes.len() as u32,
            material_count: generated.materials.len() as u32,
            total_vertices: generated.total_vertices as u64,
            total_instances: generated.total_instances as u64,
        })
    }
}

fn write_owner_only_key(path: &Path, bytes: &[u8]) -> Result<(), SessionCoreError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| SessionCoreError::Storage(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| SessionCoreError::Storage(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| SessionCoreError::Storage(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_config_backoff_matches_direct_config_bounds() {
        let cfg = ReconnectConfig::default();
        assert_eq!(cfg.initial_backoff, Duration::from_millis(250));
        assert_eq!(cfg.max_backoff, Duration::from_secs(8));
        assert_eq!(cfg.max_reconnect_attempts, 6);
        assert_eq!(cfg.backoff_for_attempt(1), Duration::from_millis(250));
        assert_eq!(cfg.backoff_for_attempt(2), Duration::from_millis(500));
        assert_eq!(cfg.backoff_for_attempt(3), Duration::from_millis(1000));
        assert_eq!(cfg.backoff_for_attempt(4), Duration::from_millis(2000));
        assert_eq!(cfg.backoff_for_attempt(5), Duration::from_millis(4000));
        assert_eq!(cfg.backoff_for_attempt(6), Duration::from_secs(8));
        assert_eq!(cfg.backoff_for_attempt(10), Duration::from_secs(8));
    }

    #[test]
    fn recovery_banner_transitions_across_connection_states() {
        let connected = ConnectionState::Connected.recovery_banner();
        assert!(!connected.visible);
        assert!(!connected.can_rejoin);
        assert!(!connected.can_quit);

        let reconnecting = ConnectionState::Reconnecting {
            attempt: 2,
            max_attempts: 6,
            delay_ms: 500,
            reason: "host stream closed".to_string(),
        }
        .recovery_banner();
        assert!(reconnecting.visible);
        assert!(reconnecting.can_rejoin);
        assert!(reconnecting.can_quit);
        assert!(reconnecting.title.contains("Reconnecting"));
        assert!(reconnecting.detail.contains("2/6"));
        assert!(reconnecting.detail.contains("500ms"));

        let disconnected = ConnectionState::Disconnected {
            reason: "timed out".to_string(),
        }
        .recovery_banner();
        assert!(disconnected.visible);
        assert!(disconnected.can_rejoin);
        assert!(disconnected.can_quit);
        assert!(disconnected.title.contains("Disconnected"));
        assert!(disconnected.detail.contains("timed out"));
    }

    #[test]
    fn request_reconnect_returns_false_when_not_joined() {
        let session = SessionCore::new();
        assert!(!session.request_reconnect());
        assert_eq!(session.connection_state(), ConnectionState::Connected);
        assert!(!session.recovery_banner().visible);
    }
}
