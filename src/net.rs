//! Serverless `iroh` P2P networking layer for 2-to-8 peers.
//!
//! - Persistent `WorldCrdt` (`LoroDoc`) snapshots and live incremental diffs
//!   travel over reliable bidirectional QUIC streams.
//! - Ephemeral 32-byte `AvatarPacket` updates travel over unreliable QUIC
//!   datagrams at 20 Hz and are never written into `LoroDoc`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey, Signature};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use worlds_identity::crypto::rng::random_bytes;
use worlds_identity::crypto::zeroize_bytes;
use worlds_identity::key_log::{DeviceGrant, DevicePlatform, KeyStateLog};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};

use crate::crdt::WorldCrdt;
use crate::persistence::{
    default_world_path, load_world_snapshot, save_world_snapshot, LocalCheckpointMeta,
    LocalCheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS,
};
use crate::protocol::{
    decode_chat_delivery_frame, decode_chat_request_frame, encode_chat_delivery_frame,
    encode_chat_request_frame, is_chat_frame, sanitize_chat_body, within_chat_range,
    AvatarDatagram, AvatarPacket, ChatChannel, ChatMessage, ChatRateLimiter, EmotePacket, ALPN,
    MAX_PEERS,
};

const ROOT_KEY_REL_PATH: &str = "federated/root.key";
const DEVICE_KEY_FILE: &str = "identity.key";

static ACTIVE_ENDPOINTS: OnceLock<Mutex<HashSet<[u8; 32]>>> = OnceLock::new();
static IDENTITY_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct ActiveEndpointLease {
    key_bytes: [u8; 32],
}

impl ActiveEndpointLease {
    /// Claims `base_secret` for an active in-process `iroh::Endpoint`.
    ///
    /// Normal single-instance launches and restarts always receive the exact
    /// persisted `base_secret`. If another live endpoint in the same process
    /// already holds that key (e.g. parallel integration tests or local
    /// loopback peers), generates a fresh non-colliding ephemeral key until the
    /// lease is dropped so fallback endpoints never reuse an `EndpointId`
    /// recently registered on the relay by another host or joiner.
    fn acquire(base_secret: SecretKey) -> (SecretKey, Self) {
        let set = ACTIVE_ENDPOINTS.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
        let base_bytes = base_secret.to_bytes();
        if guard.insert(base_bytes) {
            return (
                base_secret,
                Self {
                    key_bytes: base_bytes,
                },
            );
        }
        loop {
            let fresh = SecretKey::generate();
            let fresh_bytes = fresh.to_bytes();
            if guard.insert(fresh_bytes) {
                return (
                    fresh,
                    Self {
                        key_bytes: fresh_bytes,
                    },
                );
            }
        }
    }
}

impl Drop for ActiveEndpointLease {
    fn drop(&mut self) {
        if let Some(set) = ACTIVE_ENDPOINTS.get() {
            if let Ok(mut guard) = set.lock() {
                guard.remove(&self.key_bytes);
            }
        }
    }
}

/// Persistent D19 Root DID paired with a segregated delegated device
/// `iroh::SecretKey` (`EndpointId`) and Root-signed `KeyStateLog`.
///
/// Stored strictly under `<state_dir>` (default `~/.linkpoint-worlds`), never
/// touching Second Life credential storage (`cache/sl/`).
#[derive(Clone)]
pub struct PersistentNetIdentity {
    root_did: String,
    device_secret: SecretKey,
    endpoint_id: String,
    key_state_log: KeyStateLog,
}

impl PersistentNetIdentity {
    /// Loads the persisted Root DID and delegated device `SecretKey` from
    /// `state_dir`, creating and persisting them with owner-only (`0600`)
    /// permissions on first launch.
    pub fn load_or_create(state_dir: &Path, device_label: &str) -> Result<Self> {
        let _io_guard = IDENTITY_IO_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(state_dir).context("create identity state directory")?;

        let root_path = state_dir.join(ROOT_KEY_REL_PATH);
        if let Some(parent) = root_path.parent() {
            std::fs::create_dir_all(parent).context("create federated identity directory")?;
        }
        let mut root_entropy = if root_path.exists() {
            let mut raw = std::fs::read(&root_path).context("read persisted root key")?;
            set_owner_only(&root_path)?;
            let arr = decode_root_entropy(&raw).context("parse persisted root key")?;
            zeroize_bytes(&mut raw);
            arr
        } else {
            let entropy = random_bytes::<32>()
                .map_err(|e| anyhow::anyhow!("OS CSPRNG unavailable for root key: {e}"))?;
            let mut tagged = [0u8; 33];
            tagged[0] = 0x00;
            tagged[1..33].copy_from_slice(&entropy);
            write_owner_only(&root_path, &tagged)?;
            zeroize_bytes(&mut tagged);
            entropy
        };

        let wl = Wordlist::official_bip39_english();
        let phrase = RecoveryPhrase::from_entropy(root_entropy, &wl);
        zeroize_bytes(&mut root_entropy);
        let root_kp = phrase.derive_root_keypair("");
        let root_did = root_kp.to_did_key();

        let device_key_path = state_dir.join(DEVICE_KEY_FILE);
        let device_secret = if device_key_path.exists() {
            let mut raw = std::fs::read(&device_key_path).context("read persisted device key")?;
            set_owner_only(&device_key_path)?;
            let mut arr: [u8; 32] = raw
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("persisted device key must be 32 bytes"))?;
            zeroize_bytes(&mut raw);
            let secret = SecretKey::from_bytes(&arr);
            zeroize_bytes(&mut arr);
            secret
        } else {
            let secret = SecretKey::generate();
            let mut secret_bytes = secret.to_bytes();
            write_owner_only(&device_key_path, &secret_bytes)?;
            zeroize_bytes(&mut secret_bytes);
            secret
        };

        let endpoint_id = device_secret.public().to_string();
        let device_pubkey: [u8; 32] = *device_secret.public().as_bytes();
        let key_state_log = KeyStateLog::create_genesis(
            &root_kp,
            DeviceGrant {
                endpoint_id: device_pubkey,
                label: device_label.to_string(),
                platform: DevicePlatform::Desktop,
            },
            0,
        );

        Ok(Self {
            root_did,
            device_secret,
            endpoint_id,
            key_state_log,
        })
    }

    pub fn root_did(&self) -> &str {
        &self.root_did
    }

    pub fn endpoint_id(&self) -> &str {
        &self.endpoint_id
    }

    pub fn device_secret_key(&self) -> SecretKey {
        self.device_secret.clone()
    }

    pub fn key_state_log(&self) -> &KeyStateLog {
        &self.key_state_log
    }
}

fn decode_root_entropy(raw: &[u8]) -> Result<[u8; 32]> {
    match raw.len() {
        33 if raw[0] == 0x00 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw[1..33]);
            Ok(arr)
        }
        32 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(raw);
            Ok(arr)
        }
        other => anyhow::bail!("expected 32 or 33 bytes for root identity key, got {other}"),
    }
}

fn default_net_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("LINKPOINT_WORLDS_STATE_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds")
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<()> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("identity"),
        std::process::id(),
        unique
    );
    let tmp_path = path.with_file_name(tmp_name);

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        set_owner_only(&tmp_path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp_path, bytes)?;
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        if !path.exists() {
            return Err(err.into());
        }
    }
    set_owner_only(path)?;
    Ok(())
}

fn set_owner_only(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Wire message tag for regular Loro snapshots / incremental CRDT diffs.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Wire message tag for host-signed checkpoint rollback snapshots.
pub const MSG_CHECKPOINT_RESTORE: u8 = 0x05;
/// Wire message tag for ephemeral in-world chat frames.
pub const MSG_CHAT: u8 = 0x08;

const RESTORE_DOMAIN: &[u8] = b"linkpoint-worlds:client-checkpoint-restore:v1";

/// Startup mode for the networking layer.
#[derive(Debug, Clone)]
pub enum NetMode {
    Host {
        seed: u64,
        radius: f32,
        world_path: Option<PathBuf>,
        no_save: bool,
    },
    Join {
        ticket: String,
    },
    Offline {
        seed: u64,
        radius: f32,
        world_path: Option<PathBuf>,
        no_save: bool,
    },
}

/// Events emitted from the background `iroh` runtime to the Bevy ECS loop.
#[derive(Debug, Clone)]
pub enum NetEvent {
    LocalIdentity {
        peer_id: String,
    },
    Hosting {
        ticket: String,
    },
    ConnectedToHost {
        remote_id: String,
    },
    PeerJoined {
        peer_slot: u8,
        remote_id: String,
    },
    PeerLeft {
        peer_slot: u8,
    },
    CrdtUpdated,
    CheckpointRestored,
    RemoteAvatar {
        peer_slot: u8,
        packet: AvatarPacket,
        flags: u32,
    },
    RemoteEmote {
        peer_slot: u8,
        packet: EmotePacket,
    },
    ChatReceived(ChatMessage),
    Error(String),
}

/// Handle held by Bevy (or tests) to interact with the background `iroh` session.
pub struct NetHandle {
    pub crdt: WorldCrdt,
    local_root_did: String,
    local_endpoint_id: String,
    world_path: Option<PathBuf>,
    is_host_or_offline: bool,
    checkpoints: Arc<Mutex<LocalCheckpointStore>>,
    restore_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    offline_event_tx: Option<std::sync::mpsc::Sender<NetEvent>>,
    avatar_tx: watch::Sender<Option<(AvatarPacket, u32)>>,
    emote_tx: mpsc::UnboundedSender<EmotePacket>,
    chat_tx: mpsc::UnboundedSender<(ChatChannel, Option<u8>, String)>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread using
    /// the default `presets::N0` endpoint (relays + NAT traversal for WAN play)
    /// and the default segregated state directory (`~/.linkpoint-worlds` or
    /// `LINKPOINT_WORLDS_STATE_DIR`).
    pub fn start(mode: NetMode) -> Self {
        Self::start_with_options(mode, default_net_state_dir(), false)
    }

    /// Spawns the networking session using a direct local-only `presets::Minimal`
    /// endpoint (ideal for LAN and deterministic offline/CI integration tests).
    pub fn start_local(mode: NetMode) -> Self {
        Self::start_with_options(mode, default_net_state_dir(), true)
    }

    /// Spawns the networking session on a dedicated Tokio runtime thread,
    /// loading or creating the persistent Root DID and delegated device
    /// `iroh::SecretKey` inside `state_dir`.
    pub fn start_with_state_dir(mode: NetMode, state_dir: PathBuf) -> Self {
        Self::start_with_options(mode, state_dir, false)
    }

    fn start_with_options(mode: NetMode, state_dir: PathBuf, local_only: bool) -> Self {
        let persistent_identity =
            PersistentNetIdentity::load_or_create(&state_dir, "linkpoint-worlds-bevy")
                .expect("load or create persistent federated device identity");
        let local_root_did = persistent_identity.root_did().to_string();
        let local_endpoint_id = persistent_identity.endpoint_id().to_string();
        let (is_host_or_offline, world_path) = match &mode {
            NetMode::Host {
                world_path,
                no_save,
                ..
            }
            | NetMode::Offline {
                world_path,
                no_save,
                ..
            } => {
                let resolved = if *no_save {
                    None
                } else {
                    Some(world_path.clone().unwrap_or_else(default_world_path))
                };
                (true, resolved)
            }
            NetMode::Join { .. } => (false, None),
        };

        let crdt = match &mode {
            NetMode::Host { seed, radius, .. } | NetMode::Offline { seed, radius, .. } => {
                if let Some(ref path) = world_path {
                    match load_world_snapshot(path) {
                        Ok(Some(loaded)) => loaded,
                        Ok(None) => WorldCrdt::new(*seed, *radius),
                        Err(err) => {
                            eprintln!(
                                "[PERSIST] failed loading {}: {err:#}; starting fresh world",
                                path.display()
                            );
                            WorldCrdt::new(*seed, *radius)
                        }
                    }
                } else {
                    WorldCrdt::new(*seed, *radius)
                }
            }
            NetMode::Join { .. } => WorldCrdt::new_empty(),
        };

        let checkpoints = match &world_path {
            Some(path) => {
                let state_dir = path.parent().unwrap_or_else(|| Path::new("."));
                match LocalCheckpointStore::open(state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS) {
                    Ok(store) => store,
                    Err(err) => {
                        eprintln!("[PERSIST] failed opening checkpoint store: {err:#}");
                        LocalCheckpointStore::in_memory(DEFAULT_MAX_AUTO_CHECKPOINTS)
                    }
                }
            }
            None => LocalCheckpointStore::in_memory(DEFAULT_MAX_AUTO_CHECKPOINTS),
        };
        let checkpoints = Arc::new(Mutex::new(checkpoints));

        let (event_tx, event_rx) = std::sync::mpsc::channel::<NetEvent>();
        let (avatar_tx, avatar_rx) = watch::channel::<Option<(AvatarPacket, u32)>>(None);
        let (emote_tx, emote_rx) = mpsc::unbounded_channel::<EmotePacket>();
        let (chat_tx, chat_rx) = mpsc::unbounded_channel::<(ChatChannel, Option<u8>, String)>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (restore_tx, restore_rx) = if matches!(mode, NetMode::Host { .. }) {
            let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let is_offline = matches!(mode, NetMode::Offline { .. });
        let offline_event_tx = is_offline.then(|| event_tx.clone());

        if is_offline {
            let _ = event_tx.send(NetEvent::LocalIdentity {
                peer_id: "local-offline".to_string(),
            });
        } else {
            let thread_crdt = crdt.clone();
            let thread_identity = persistent_identity.clone();
            std::thread::Builder::new()
                .name("iroh-net-runtime".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .enable_all()
                        .build()
                        .expect("build tokio runtime");
                    rt.block_on(async move {
                        let args = NetRuntimeArgs {
                            identity: thread_identity,
                            crdt: thread_crdt,
                            event_tx: event_tx.clone(),
                            avatar_rx,
                            emote_rx,
                            chat_rx,
                            shutdown_rx,
                            local_only,
                        };
                        let res = match mode {
                            NetMode::Host { .. } => {
                                run_host(args, restore_rx.expect("host restore rx")).await
                            }
                            NetMode::Join { ticket } => run_join(&ticket, args).await,
                            NetMode::Offline { .. } => Ok(()),
                        };
                        if let Err(err) = res {
                            let _ = event_tx.send(NetEvent::Error(format!("{err:#}")));
                        }
                    });
                })
                .expect("spawn iroh runtime thread");
        }

        Self {
            crdt,
            local_root_did,
            local_endpoint_id,
            world_path,
            is_host_or_offline,
            checkpoints,
            restore_tx,
            event_rx: Mutex::new(event_rx),
            offline_event_tx,
            avatar_tx,
            emote_tx,
            chat_tx,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    /// Returns the persistent D19 Root DID (`did:key:z6Mk...`) loaded from local storage.
    pub fn local_root_did(&self) -> &str {
        &self.local_root_did
    }

    /// Returns the persistent delegated device `EndpointId` loaded from local storage.
    pub fn local_endpoint_id(&self) -> &str {
        &self.local_endpoint_id
    }

    /// Returns true when running in Host or Offline mode (eligible for saves and checkpoints).
    pub fn is_host_or_offline(&self) -> bool {
        self.is_host_or_offline
    }

    /// Returns the resolved disk persistence path, if saving is enabled.
    pub fn world_path(&self) -> Option<&Path> {
        self.world_path.as_deref()
    }

    /// Synchronously writes an atomic snapshot of the current world to disk (no-op if disabled).
    pub fn save_snapshot_now(&self) -> Result<()> {
        let Some(ref path) = self.world_path else {
            return Ok(());
        };
        save_world_snapshot(path, &self.crdt)
    }

    /// Spawns a non-blocking background thread to atomically persist `world.loro`.
    pub fn trigger_background_save(&self) {
        let Some(path) = self.world_path.clone() else {
            return;
        };
        let crdt = self.crdt.clone();
        let _ = std::thread::Builder::new()
            .name("world-autosave".into())
            .spawn(move || {
                if let Err(err) = save_world_snapshot(&path, &crdt) {
                    eprintln!("[PERSIST] background autosave failed: {err:#}");
                }
            });
    }

    /// Host/Offline-only: saves a named (or auto-named) checkpoint snapshot.
    pub fn save_checkpoint(
        &self,
        name: Option<&str>,
        automatic: bool,
    ) -> Result<LocalCheckpointMeta> {
        anyhow::ensure!(
            self.is_host_or_offline,
            "Host-only: cannot save checkpoint while joined as a guest"
        );
        let snapshot = self.crdt.export_snapshot()?;
        let mut store = self.checkpoints.lock().expect("checkpoints lock");
        match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(explicit) => store.save_checkpoint(explicit, snapshot, automatic),
            None if automatic => store.save_automatic(snapshot),
            None => store.save_manual_default(snapshot),
        }
    }

    /// Host/Offline-only: lists persisted checkpoints.
    pub fn list_checkpoints(&self) -> Vec<LocalCheckpointMeta> {
        self.checkpoints.lock().expect("checkpoints lock").list()
    }

    /// Host/Offline-only: rolls back to the latest saved checkpoint and broadcasts a
    /// host-signed `MSG_CHECKPOINT_RESTORE` to all connected peers.
    pub fn rollback_checkpoint(&self) -> Result<String> {
        anyhow::ensure!(
            self.is_host_or_offline,
            "Host-only: cannot restore checkpoint while joined as a guest"
        );
        let (name, snapshot) = {
            let store = self.checkpoints.lock().expect("checkpoints lock");
            store
                .latest_checkpoint()
                .ok_or_else(|| anyhow::anyhow!("No checkpoints saved yet"))?
        };
        self.apply_host_restore(name, snapshot)
    }

    /// Host/Offline-only: rolls back to a specific named checkpoint and broadcasts a
    /// host-signed `MSG_CHECKPOINT_RESTORE` to all connected peers.
    pub fn restore_checkpoint_by_name(&self, name: &str) -> Result<String> {
        anyhow::ensure!(
            self.is_host_or_offline,
            "Host-only: cannot restore checkpoint while joined as a guest"
        );
        let snapshot = {
            let store = self.checkpoints.lock().expect("checkpoints lock");
            store
                .get(name)
                .ok_or_else(|| anyhow::anyhow!("Checkpoint '{name}' not found"))?
                .to_vec()
        };
        self.apply_host_restore(name.to_string(), snapshot)
    }

    fn apply_host_restore(&self, name: String, snapshot: Vec<u8>) -> Result<String> {
        self.crdt.replace_from_snapshot(&snapshot)?;
        let _ = self.save_snapshot_now();
        if let Some(ref tx) = self.restore_tx {
            let _ = tx.send(snapshot);
        }
        Ok(name)
    }

    /// Publishes the latest local 32-byte `AvatarPacket` for unreliable datagram streaming.
    pub fn publish_local_avatar(&self, packet: AvatarPacket) {
        self.publish_local_avatar_with_flags(packet, 0);
    }

    /// Publishes the latest local `AvatarPacket` with bitflags (e.g., `flags::TYPING`).
    pub fn publish_local_avatar_with_flags(&self, packet: AvatarPacket, flags: u32) {
        let _ = self.avatar_tx.send(Some((packet, flags)));
    }

    /// Queues an ephemeral `TAG_CHAT` message for transmission without blocking the render thread.
    pub fn send_chat(
        &self,
        channel: ChatChannel,
        recipient_slot: Option<u8>,
        body: impl Into<String>,
    ) {
        let body = body.into();
        if let Some(tx) = &self.offline_event_tx {
            if let Some(sanitized) = sanitize_chat_body(&body) {
                let _ = tx.send(NetEvent::ChatReceived(ChatMessage {
                    channel,
                    sender_slot: 0,
                    sender_id: "local".to_string(),
                    recipient_slot,
                    timestamp_ms: now_utc_ms(),
                    body: sanitized,
                }));
            }
            return;
        }
        let _ = self.chat_tx.send((channel, recipient_slot, body));
    }

    /// Publishes an 8-byte ephemeral `EmotePacket` over unreliable QUIC datagrams.
    /// Never writes to `LoroDoc`.
    pub fn publish_local_emote(&self, packet: EmotePacket) {
        let _ = self.emote_tx.send(packet);
    }

    /// Drains all pending network events without blocking the render thread.
    pub fn drain_events(&self) -> Vec<NetEvent> {
        let mut events = Vec::new();
        if let Ok(rx) = self.event_rx.lock() {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        events
    }

    /// Flushes a final atomic snapshot and signals the background networking runtime to stop.
    pub fn shutdown(&mut self) {
        if self.is_host_or_offline {
            if let Err(err) = self.save_snapshot_now() {
                eprintln!("[PERSIST] final snapshot flush failed: {err:#}");
            }
        }
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
    }
}

impl Drop for NetHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct PeerChannels {
    frame_tx: mpsc::UnboundedSender<(u8, Vec<u8>)>,
    conn: Connection,
    last_pos: Option<[f32; 3]>,
}

type PeerTable = Arc<Mutex<HashMap<u8, PeerChannels>>>;

fn encode_signed_restore(host_secret: &SecretKey, snapshot: &[u8]) -> Vec<u8> {
    let author_id = host_secret.public();
    let mut signing_buf = Vec::with_capacity(RESTORE_DOMAIN.len() + snapshot.len());
    signing_buf.extend_from_slice(RESTORE_DOMAIN);
    signing_buf.extend_from_slice(snapshot);
    let sig = host_secret.sign(&signing_buf);

    let mut payload = Vec::with_capacity(32 + 64 + snapshot.len());
    payload.extend_from_slice(author_id.as_bytes());
    payload.extend_from_slice(&sig.to_bytes());
    payload.extend_from_slice(snapshot);
    payload
}

fn verify_signed_restore<'a>(expected_host: &EndpointId, payload: &'a [u8]) -> Result<&'a [u8]> {
    anyhow::ensure!(payload.len() >= 96, "checkpoint restore envelope truncated");
    let author_bytes: [u8; 32] = payload[..32].try_into().context("author id slice")?;
    let sig_bytes: [u8; 64] = payload[32..96].try_into().context("signature slice")?;
    let snapshot = &payload[96..];

    let author_id = EndpointId::from_bytes(&author_bytes).context("invalid author EndpointId")?;
    anyhow::ensure!(
        author_id == *expected_host,
        "checkpoint restore rejected: signer is not the host"
    );

    let mut signing_buf = Vec::with_capacity(RESTORE_DOMAIN.len() + snapshot.len());
    signing_buf.extend_from_slice(RESTORE_DOMAIN);
    signing_buf.extend_from_slice(snapshot);
    let sig = Signature::from_bytes(&sig_bytes);
    expected_host
        .verify(&signing_buf, &sig)
        .map_err(|_| anyhow::anyhow!("checkpoint restore signature verification failed"))?;
    Ok(snapshot)
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn route_host_chat(
    msg: &ChatMessage,
    peers: &PeerTable,
    host_pos: Option<[f32; 3]>,
    event_tx: &std::sync::mpsc::Sender<NetEvent>,
) {
    let Some(frame) = encode_chat_delivery_frame(msg) else {
        return;
    };

    let sender_pos = if msg.sender_slot == 0 {
        host_pos
    } else {
        peers
            .lock()
            .ok()
            .and_then(|t| t.get(&msg.sender_slot).and_then(|p| p.last_pos))
    };

    match msg.channel {
        ChatChannel::DirectMessage => {
            let Some(recipient_slot) = msg.recipient_slot else {
                return;
            };
            if recipient_slot == 0 || msg.sender_slot == 0 {
                let _ = event_tx.send(NetEvent::ChatReceived(msg.clone()));
            }
            if let Ok(table) = peers.lock() {
                if recipient_slot != 0 {
                    if let Some(rcpt) = table.get(&recipient_slot) {
                        let _ = rcpt.frame_tx.send((MSG_CHAT, frame.clone()));
                    }
                }
                if msg.sender_slot != 0 && msg.sender_slot != recipient_slot {
                    if let Some(sender) = table.get(&msg.sender_slot) {
                        let _ = sender.frame_tx.send((MSG_CHAT, frame));
                    }
                }
            }
        }
        ChatChannel::Whisper | ChatChannel::Say | ChatChannel::Shout => {
            if msg.sender_slot == 0 || within_chat_range(msg.channel, sender_pos, host_pos) {
                let _ = event_tx.send(NetEvent::ChatReceived(msg.clone()));
            }
            if let Ok(table) = peers.lock() {
                for (&slot, peer) in table.iter() {
                    if slot != msg.sender_slot
                        && within_chat_range(msg.channel, sender_pos, peer.last_pos)
                    {
                        let _ = peer.frame_tx.send((MSG_CHAT, frame.clone()));
                    }
                }
            }
        }
    }
}

async fn write_tagged_frame(send: &mut SendStream, tag: u8, payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).context("CRDT frame exceeds u32")?;
    send.write_u8(tag).await?;
    send.write_u32(len).await?;
    send.write_all(payload).await?;
    Ok(())
}

async fn read_tagged_frame(recv: &mut RecvStream) -> Result<(u8, Vec<u8>)> {
    let tag = recv.read_u8().await?;
    let len = recv.read_u32().await?;
    // Cap single frame at 16 MiB to guard against malformed streams.
    anyhow::ensure!(len <= 16 * 1024 * 1024, "CRDT frame too large: {len}");
    let mut buf = vec![0u8; len as usize];
    recv.read_exact(&mut buf).await?;
    Ok((tag, buf))
}

struct NetRuntimeArgs {
    identity: PersistentNetIdentity,
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<(AvatarPacket, u32)>>,
    emote_rx: mpsc::UnboundedReceiver<EmotePacket>,
    chat_rx: mpsc::UnboundedReceiver<(ChatChannel, Option<u8>, String)>,
    shutdown_rx: watch::Receiver<bool>,
    local_only: bool,
}

async fn run_host(
    args: NetRuntimeArgs,
    mut restore_rx: mpsc::UnboundedReceiver<Vec<u8>>,
) -> Result<()> {
    let NetRuntimeArgs {
        identity,
        crdt,
        event_tx,
        avatar_rx,
        mut emote_rx,
        mut chat_rx,
        mut shutdown_rx,
        local_only,
    } = args;
    let (host_secret, _endpoint_lease) = ActiveEndpointLease::acquire(identity.device_secret_key());
    let endpoint = if local_only {
        Endpoint::builder(presets::Minimal)
            .secret_key(host_secret.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .context("bind local iroh host endpoint")?
    } else {
        Endpoint::builder(presets::N0)
            .secret_key(host_secret.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .context("bind iroh host endpoint")?
    };

    let _ = event_tx.send(NetEvent::LocalIdentity {
        peer_id: endpoint.id().to_string(),
    });

    if !local_only {
        // Wait briefly for relay/address discovery, but proceed even in local/offline sandboxes.
        let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.online()).await;
    }

    let host_id = endpoint.id().to_string();
    let ticket = EndpointTicket::new(endpoint.addr()).to_string();
    println!("\n=== Linkpoint Worlds Host ===");
    println!(
        "Share this EndpointTicket with up to {} friends:\n\n{ticket}\n",
        MAX_PEERS - 1
    );
    let _ = event_tx.send(NetEvent::Hosting { ticket });

    let peers: PeerTable = Arc::new(Mutex::new(HashMap::new()));
    let host_pos: Arc<Mutex<Option<[f32; 3]>>> = Arc::new(Mutex::new(None));

    // Subscribe to local WorldCrdt mutations and fan out diffs to all connected peers.
    let mut local_diff_rx = crdt.subscribe_local_updates();

    let peers_for_local_diffs = Arc::clone(&peers);
    let local_diff_task = tokio::spawn(async move {
        while let Some(diff) = local_diff_rx.recv().await {
            if let Ok(table) = peers_for_local_diffs.lock() {
                for peer in table.values() {
                    let _ = peer.frame_tx.send((MSG_CRDT_DIFF, diff.clone()));
                }
            }
        }
    });

    // Fan out host-signed CheckpointRestore envelopes to all connected peers.
    let peers_for_restores = Arc::clone(&peers);
    let restore_secret = host_secret.clone();
    let restore_task = tokio::spawn(async move {
        while let Some(snapshot) = restore_rx.recv().await {
            let signed_payload = encode_signed_restore(&restore_secret, &snapshot);
            if let Ok(table) = peers_for_restores.lock() {
                for peer in table.values() {
                    let _ = peer
                        .frame_tx
                        .send((MSG_CHECKPOINT_RESTORE, signed_payload.clone()));
                }
            }
        }
    });

    // Forward local host chat messages to peers within range or target DM slot.
    let peers_for_chat = Arc::clone(&peers);
    let host_pos_for_chat = Arc::clone(&host_pos);
    let chat_event_tx = event_tx.clone();
    let host_chat_id = host_id.clone();
    let host_chat_task = tokio::spawn(async move {
        while let Some((channel, recipient_slot, body)) = chat_rx.recv().await {
            let Some(sanitized) = sanitize_chat_body(&body) else {
                continue;
            };
            let msg = ChatMessage {
                channel,
                sender_slot: 0,
                sender_id: host_chat_id.clone(),
                recipient_slot,
                timestamp_ms: now_utc_ms(),
                body: sanitized,
            };
            let pos = host_pos_for_chat.lock().ok().and_then(|g| *g);
            route_host_chat(&msg, &peers_for_chat, pos, &chat_event_tx);
        }
    });

    // Stream host's local AvatarPacket (32 B or 36 B when flags != 0) at 20 Hz over datagrams.
    let peers_for_avatar = Arc::clone(&peers);
    let host_pos_for_avatar = Arc::clone(&host_pos);
    let avatar_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut last_sent_tick = 0_u32;
        loop {
            interval.tick().await;
            let maybe_pkt = *avatar_rx.borrow();
            if let Some((pkt, pkt_flags)) = maybe_pkt {
                if let Ok(mut guard) = host_pos_for_avatar.lock() {
                    *guard = Some(pkt.pos);
                }
                if pkt.tick != last_sent_tick {
                    last_sent_tick = pkt.tick;
                    let bytes = if pkt_flags == 0 {
                        Bytes::copy_from_slice(&pkt.to_bytes())
                    } else {
                        Bytes::copy_from_slice(&AvatarDatagram::encode_direct_with_flags(
                            &pkt, pkt_flags,
                        ))
                    };
                    if let Ok(table) = peers_for_avatar.lock() {
                        for peer in table.values() {
                            let _ = peer.conn.send_datagram(bytes.clone());
                        }
                    }
                }
            }
        }
    });

    // Forward host's ephemeral 8-byte EmotePackets immediately over unreliable datagrams.
    let peers_for_emote = Arc::clone(&peers);
    let emote_task = tokio::spawn(async move {
        while let Some(pkt) = emote_rx.recv().await {
            let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
            if let Ok(table) = peers_for_emote.lock() {
                for peer in table.values() {
                    let _ = peer.conn.send_datagram(bytes.clone());
                }
            }
        }
    });

    // Accept up to MAX_PEERS - 1 simultaneous peers.
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[NET] failed accepting incoming peer: {err}");
                        continue;
                    }
                };

                let slot_opt = {
                    let table = peers.lock().expect("peer table lock");
                    (1u8..(MAX_PEERS as u8)).find(|s| !table.contains_key(s))
                };

                let Some(peer_slot) = slot_opt else {
                    eprintln!("[NET] rejecting peer {}: session full ({MAX_PEERS} peers)", conn.remote_id());
                    conn.close(1u32.into(), b"session full");
                    continue;
                };

                let remote_id = conn.remote_id().to_string();
                println!("[NET] Peer #{peer_slot} connected: {remote_id}");
                let _ = event_tx.send(NetEvent::PeerJoined {
                    peer_slot,
                    remote_id: remote_id.clone(),
                });

                let peer_crdt = crdt.clone();
                let peer_table = Arc::clone(&peers);
                let peer_host_pos = Arc::clone(&host_pos);
                let peer_event_tx = event_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_host_peer(
                        peer_slot,
                        remote_id,
                        conn,
                        peer_crdt,
                        Arc::clone(&peer_table),
                        peer_host_pos,
                        peer_event_tx.clone(),
                    )
                    .await
                    {
                        eprintln!("[NET] Peer #{peer_slot} session ended: {err}");
                    }
                    if let Ok(mut table) = peer_table.lock() {
                        table.remove(&peer_slot);
                    }
                    let _ = peer_event_tx.send(NetEvent::PeerLeft { peer_slot });
                });
            }
        }
    }

    local_diff_task.abort();
    restore_task.abort();
    host_chat_task.abort();
    avatar_task.abort();
    emote_task.abort();
    endpoint.close().await;
    Ok(())
}

async fn handle_host_peer(
    peer_slot: u8,
    remote_id: String,
    conn: Connection,
    crdt: WorldCrdt,
    peers: PeerTable,
    host_pos: Arc<Mutex<Option<[f32; 3]>>>,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
) -> Result<()> {
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .context("accept reliable CRDT stream")?;

    // Immediately send the latest LoroDoc snapshot so newly joining or reconnecting peers
    // receive all world parameters and previously placed props in their exact transforms.
    let snapshot = crdt.export_snapshot()?;
    write_tagged_frame(&mut send, MSG_CRDT_DIFF, &snapshot).await?;

    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();
    {
        let mut table = peers.lock().expect("peer table lock");
        table.insert(
            peer_slot,
            PeerChannels {
                frame_tx,
                conn: conn.clone(),
                last_pos: None,
            },
        );
    }

    let writer_task = tokio::spawn(async move {
        while let Some((tag, payload)) = frame_rx.recv().await {
            if write_tagged_frame(&mut send, tag, &payload).await.is_err() {
                break;
            }
        }
    });

    // Datagram receiver: read AvatarPackets (with optional flags) and 8-byte EmotePackets
    // from this peer, emit to Bevy, track position for chat distance filtering, and relay
    // to other connected peers (3-8 peer sessions).
    let dgram_conn = conn.clone();
    let dgram_peers = Arc::clone(&peers);
    let dgram_event_tx = event_tx.clone();
    let dgram_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        let mut last_emote_tick = 0_u32;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            match AvatarDatagram::decode(&bytes) {
                Some(AvatarDatagram::Direct(pkt)) => {
                    if pkt.tick >= last_tick {
                        last_tick = pkt.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot,
                            packet: pkt,
                            flags: 0,
                        });
                        let relayed = Bytes::copy_from_slice(&AvatarDatagram::encode_relayed(
                            peer_slot, &pkt,
                        ));
                        if let Ok(mut table) = dgram_peers.lock() {
                            if let Some(entry) = table.get_mut(&peer_slot) {
                                entry.last_pos = Some(pkt.pos);
                            }
                            for (&other_slot, other_peer) in table.iter() {
                                if other_slot != peer_slot {
                                    let _ = other_peer.conn.send_datagram(relayed.clone());
                                }
                            }
                        }
                    }
                }
                Some(AvatarDatagram::DirectWithFlags {
                    packet: pkt,
                    flags: pkt_flags,
                }) => {
                    if pkt.tick >= last_tick {
                        last_tick = pkt.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot,
                            packet: pkt,
                            flags: pkt_flags,
                        });
                        let relayed = if pkt_flags == 0 {
                            Bytes::copy_from_slice(&AvatarDatagram::encode_relayed(peer_slot, &pkt))
                        } else {
                            Bytes::copy_from_slice(&AvatarDatagram::encode_relayed_with_flags(
                                peer_slot, &pkt, pkt_flags,
                            ))
                        };
                        if let Ok(mut table) = dgram_peers.lock() {
                            if let Some(entry) = table.get_mut(&peer_slot) {
                                entry.last_pos = Some(pkt.pos);
                            }
                            for (&other_slot, other_peer) in table.iter() {
                                if other_slot != peer_slot {
                                    let _ = other_peer.conn.send_datagram(relayed.clone());
                                }
                            }
                        }
                    }
                }
                Some(AvatarDatagram::DirectEmote(pkt)) if pkt.tick >= last_emote_tick => {
                    last_emote_tick = pkt.tick;
                    let _ = dgram_event_tx.send(NetEvent::RemoteEmote {
                        peer_slot,
                        packet: pkt,
                    });
                    let relayed = Bytes::copy_from_slice(&AvatarDatagram::encode_relayed_emote(
                        peer_slot, &pkt,
                    ));
                    if let Ok(table) = dgram_peers.lock() {
                        for (&other_slot, other_peer) in table.iter() {
                            if other_slot != peer_slot {
                                let _ = other_peer.conn.send_datagram(relayed.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    });

    let mut chat_rate_limiter = ChatRateLimiter::new(Instant::now());

    // Reliable stream reader: handle ephemeral chat frames, import incoming CRDT diffs
    // and forward to other peers, and reject host-only MSG_CHECKPOINT_RESTORE from peers.
    while let Ok((tag, payload)) = read_tagged_frame(&mut recv).await {
        match tag {
            MSG_CRDT_DIFF => {
                if let Err(err) = crdt.import_bytes(&payload) {
                    eprintln!("[CRDT] failed importing diff from peer #{peer_slot}: {err}");
                    continue;
                }
                let _ = event_tx.send(NetEvent::CrdtUpdated);
                if let Ok(table) = peers.lock() {
                    for (&other_slot, other_peer) in table.iter() {
                        if other_slot != peer_slot {
                            let _ = other_peer.frame_tx.send((MSG_CRDT_DIFF, payload.clone()));
                        }
                    }
                }
            }
            MSG_CHAT => {
                if is_chat_frame(&payload) {
                    if let Some(req) = decode_chat_request_frame(&payload) {
                        if chat_rate_limiter.try_acquire(Instant::now()) {
                            let msg = ChatMessage {
                                channel: req.channel,
                                sender_slot: peer_slot,
                                sender_id: remote_id.clone(),
                                recipient_slot: req.recipient_slot,
                                timestamp_ms: now_utc_ms(),
                                body: req.body,
                            };
                            let current_host_pos = host_pos.lock().ok().and_then(|g| *g);
                            route_host_chat(&msg, &peers, current_host_pos, &event_tx);
                        }
                    }
                }
            }
            MSG_CHECKPOINT_RESTORE => {
                eprintln!(
                    "[MODERATION] dropped host-only MSG_CHECKPOINT_RESTORE from peer #{peer_slot}"
                );
            }
            other => {
                eprintln!("[NET] ignoring unknown frame tag 0x{other:02x} from peer #{peer_slot}");
            }
        }
    }

    writer_task.abort();
    dgram_task.abort();
    Ok(())
}

async fn run_join(ticket_str: &str, args: NetRuntimeArgs) -> Result<()> {
    let NetRuntimeArgs {
        identity,
        crdt,
        event_tx,
        avatar_rx,
        mut emote_rx,
        mut chat_rx,
        mut shutdown_rx,
        local_only,
    } = args;
    let ticket = EndpointTicket::from_str(ticket_str.trim()).context("parse EndpointTicket")?;
    let join_secret = if ticket.endpoint_addr().id == identity.device_secret_key().public() {
        // Joining a host running with the same local state_dir on the same machine:
        // use a fresh non-colliding loopback device key so iroh does not reject a
        // self-EndpointId dial or collide with a recently disconnected peer on the relay.
        SecretKey::generate()
    } else {
        identity.device_secret_key()
    };
    let (join_secret, _endpoint_lease) = ActiveEndpointLease::acquire(join_secret);
    let endpoint = if local_only {
        Endpoint::builder(presets::Minimal)
            .secret_key(join_secret)
            .bind()
            .await
            .context("bind local iroh join endpoint")?
    } else {
        Endpoint::builder(presets::N0)
            .secret_key(join_secret)
            .bind()
            .await
            .context("bind iroh join endpoint")?
    };

    let _ = event_tx.send(NetEvent::LocalIdentity {
        peer_id: endpoint.id().to_string(),
    });

    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await
        .context("connect to host endpoint")?;

    let host_endpoint_id = conn.remote_id();
    let remote_id = host_endpoint_id.to_string();
    println!("[NET] Connected to host: {remote_id}");
    let _ = event_tx.send(NetEvent::ConnectedToHost { remote_id });

    let (mut send, mut recv) = conn.open_bi().await.context("open reliable CRDT stream")?;

    // Send initial snapshot immediately so QUIC materializes the bidirectional stream
    // on the wire and wakes the host's `accept_bi()`.
    let initial_snapshot = crdt.export_snapshot()?;
    write_tagged_frame(&mut send, MSG_CRDT_DIFF, &initial_snapshot).await?;

    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();
    let mut diff_rx = crdt.subscribe_local_updates();
    let diff_out_tx = outbound_tx.clone();
    let diff_forward_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if diff_out_tx.send((MSG_CRDT_DIFF, diff)).is_err() {
                break;
            }
        }
    });

    let chat_out_tx = outbound_tx.clone();
    let chat_forward_task = tokio::spawn(async move {
        while let Some((channel, recipient_slot, body)) = chat_rx.recv().await {
            if let Some(frame) = encode_chat_request_frame(channel, recipient_slot, &body) {
                let _ = chat_out_tx.send((MSG_CHAT, frame));
            }
        }
    });

    // Send local CRDT diffs and ephemeral chat frames reliably to host.
    let writer_task = tokio::spawn(async move {
        while let Some((tag, frame)) = outbound_rx.recv().await {
            if write_tagged_frame(&mut send, tag, &frame).await.is_err() {
                break;
            }
        }
    });

    // Stream local AvatarPacket (32 B or 36 B when flags != 0) at 20 Hz over unreliable datagrams.
    let send_conn = conn.clone();
    let avatar_send_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut last_sent_tick = 0_u32;
        loop {
            interval.tick().await;
            let maybe_pkt = *avatar_rx.borrow();
            if let Some((pkt, pkt_flags)) = maybe_pkt {
                if pkt.tick != last_sent_tick {
                    last_sent_tick = pkt.tick;
                    let bytes = if pkt_flags == 0 {
                        Bytes::copy_from_slice(&pkt.to_bytes())
                    } else {
                        Bytes::copy_from_slice(&AvatarDatagram::encode_direct_with_flags(
                            &pkt, pkt_flags,
                        ))
                    };
                    let _ = send_conn.send_datagram(bytes);
                }
            }
        }
    });

    // Send local 8-byte EmotePackets immediately over unreliable QUIC datagrams.
    let emote_send_conn = conn.clone();
    let emote_send_task = tokio::spawn(async move {
        while let Some(pkt) = emote_rx.recv().await {
            let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
            let _ = emote_send_conn.send_datagram(bytes);
        }
    });

    // Read unreliable avatar & emote datagrams from host (slot 0) and relayed peers (slots 1..7).
    let recv_conn = conn.clone();
    let dgram_event_tx = event_tx.clone();
    let avatar_recv_task = tokio::spawn(async move {
        let mut last_ticks: HashMap<u8, u32> = HashMap::new();
        let mut last_emote_ticks: HashMap<u8, u32> = HashMap::new();
        while let Ok(bytes) = recv_conn.read_datagram().await {
            let Some(decoded) = AvatarDatagram::decode(&bytes) else {
                continue;
            };
            match decoded {
                AvatarDatagram::Direct(packet) => {
                    let entry = last_ticks.entry(0u8).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot: 0,
                            packet,
                            flags: 0,
                        });
                    }
                }
                AvatarDatagram::Relayed { peer_slot, packet } => {
                    let entry = last_ticks.entry(peer_slot).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot,
                            packet,
                            flags: 0,
                        });
                    }
                }
                AvatarDatagram::DirectWithFlags { packet, flags } => {
                    let entry = last_ticks.entry(0u8).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot: 0,
                            packet,
                            flags,
                        });
                    }
                }
                AvatarDatagram::RelayedWithFlags {
                    peer_slot,
                    packet,
                    flags,
                } => {
                    let entry = last_ticks.entry(peer_slot).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                            peer_slot,
                            packet,
                            flags,
                        });
                    }
                }
                AvatarDatagram::DirectEmote(packet) => {
                    let entry = last_emote_ticks.entry(0u8).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteEmote {
                            peer_slot: 0,
                            packet,
                        });
                    }
                }
                AvatarDatagram::RelayedEmote { peer_slot, packet } => {
                    let entry = last_emote_ticks.entry(peer_slot).or_insert(0);
                    if packet.tick >= *entry {
                        *entry = packet.tick;
                        let _ = dgram_event_tx.send(NetEvent::RemoteEmote { peer_slot, packet });
                    }
                }
            }
        }
    });

    // Read host's initial LoroDoc snapshot, incremental diffs, signed CheckpointRestore, and chat frames.
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            frame = read_tagged_frame(&mut recv) => {
                let Ok((tag, bytes)) = frame else {
                    break;
                };
                match tag {
                    MSG_CRDT_DIFF => {
                        if let Err(err) = crdt.import_bytes(&bytes) {
                            eprintln!("[CRDT] failed importing update from host: {err}");
                            continue;
                        }
                        let _ = event_tx.send(NetEvent::CrdtUpdated);
                    }
                    MSG_CHECKPOINT_RESTORE => {
                        match verify_signed_restore(&host_endpoint_id, &bytes) {
                            Ok(snapshot) => {
                                if let Err(err) = crdt.replace_from_snapshot(snapshot) {
                                    eprintln!("[CRDT] failed applying host checkpoint restore: {err}");
                                    continue;
                                }
                                let _ = event_tx.send(NetEvent::CheckpointRestored);
                                let _ = event_tx.send(NetEvent::CrdtUpdated);
                            }
                            Err(err) => {
                                eprintln!("[MODERATION] dropped invalid checkpoint restore: {err}");
                            }
                        }
                    }
                    MSG_CHAT => {
                        if is_chat_frame(&bytes) {
                            if let Some(msg) = decode_chat_delivery_frame(&bytes) {
                                let _ = event_tx.send(NetEvent::ChatReceived(msg));
                            }
                        }
                    }
                    other => {
                        eprintln!("[NET] ignoring unknown frame tag 0x{other:02x} from host");
                    }
                }
            }
        }
    }

    diff_forward_task.abort();
    chat_forward_task.abort();
    writer_task.abort();
    avatar_send_task.abort();
    emote_send_task.abort();
    avatar_recv_task.abort();
    endpoint.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn persistent_net_identity_preserves_did_and_endpoint_id_across_restarts() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linkpoint-worlds-net-identity-test-{}-{unique}",
            std::process::id()
        ));

        let first = PersistentNetIdentity::load_or_create(&dir, "test-desktop")
            .expect("first load_or_create should succeed");
        let second = PersistentNetIdentity::load_or_create(&dir, "test-desktop")
            .expect("second load_or_create should reload persisted identity");

        assert_eq!(first.root_did, second.root_did);
        assert!(first.root_did.starts_with("did:key:z6Mk"));
        assert_eq!(
            first.device_secret_key().public(),
            second.device_secret_key().public()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let root_mode = fs::metadata(dir.join("federated").join("root.key"))
                .expect("root.key metadata")
                .permissions()
                .mode()
                & 0o777;
            let device_mode = fs::metadata(dir.join("identity.key"))
                .expect("identity.key metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(root_mode, 0o600, "federated/root.key must be 0600");
            assert_eq!(device_mode, 0o600, "identity.key must be 0600");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistent_net_identity_concurrent_first_launch_converges_without_race() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linkpoint-worlds-net-identity-concurrent-{}-{unique}",
            std::process::id()
        ));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let dir_clone = dir.clone();
            handles.push(std::thread::spawn(move || {
                PersistentNetIdentity::load_or_create(&dir_clone, "test-desktop")
                    .expect("concurrent load_or_create must succeed")
            }));
        }

        let results: Vec<PersistentNetIdentity> = handles
            .into_iter()
            .map(|h| h.join().expect("thread join"))
            .collect();
        let first_did = results[0].root_did().to_string();
        let first_ep = results[0].endpoint_id().to_string();
        for item in &results[1..] {
            assert_eq!(item.root_did(), first_did);
            assert_eq!(item.endpoint_id(), first_ep);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
