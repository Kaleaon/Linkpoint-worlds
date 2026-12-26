//! Serverless `iroh` P2P networking layer for 2-to-8 peers.
//!
//! - Persistent `WorldCrdt` (`LoroDoc`) snapshots and live incremental diffs
//!   travel over reliable bidirectional QUIC streams.
//! - Ephemeral 32-byte `AvatarPacket` updates travel over unreliable QUIC
//!   datagrams at 20 Hz and are never written into `LoroDoc`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey, Signature};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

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
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
    },
    Disconnected {
        reason: String,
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

/// Bounded exponential-backoff configuration for join-mode auto-reconnect.
///
/// Defaults match `DirectConfig` in `worlds-core/src/direct.rs`.
#[derive(Debug, Clone)]
pub struct ReconnectConfig {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub max_reconnect_attempts: u32,
    pub connect_timeout: Duration,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(8),
            max_reconnect_attempts: 6,
            connect_timeout: Duration::from_secs(5),
        }
    }
}

impl ReconnectConfig {
    /// Computes bounded exponential backoff delay for a 1-indexed retry attempt.
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(mult)
            .min(self.max_backoff)
    }
}

/// Handle held by Bevy (or tests) to interact with the background `iroh` session.
pub struct NetHandle {
    pub crdt: WorldCrdt,
    world_path: Option<PathBuf>,
    is_host_or_offline: bool,
    join_ticket: Option<EndpointTicket>,
    checkpoints: Arc<Mutex<LocalCheckpointStore>>,
    restore_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    reconnect_tx: Option<mpsc::UnboundedSender<()>>,
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    offline_event_tx: Option<std::sync::mpsc::Sender<NetEvent>>,
    avatar_tx: watch::Sender<Option<(AvatarPacket, u32)>>,
    emote_tx: mpsc::UnboundedSender<EmotePacket>,
    chat_tx: mpsc::UnboundedSender<(ChatChannel, Option<u8>, String)>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread using
    /// the default `presets::N0` endpoint (relays + NAT traversal for WAN play).
    pub fn start(mode: NetMode) -> Self {
        Self::start_with_options(mode, false, ReconnectConfig::default())
    }

    /// Spawns the networking session using a direct local-only `presets::Minimal`
    /// endpoint (ideal for LAN and deterministic offline/CI integration tests).
    pub fn start_local(mode: NetMode) -> Self {
        Self::start_with_options(mode, true, ReconnectConfig::default())
    }

    /// Spawns a local-only networking session with custom join reconnect backoff settings.
    pub fn start_local_with_reconnect_config(
        mode: NetMode,
        reconnect_config: ReconnectConfig,
    ) -> Self {
        Self::start_with_options(mode, true, reconnect_config)
    }

    fn start_with_options(
        mode: NetMode,
        local_only: bool,
        reconnect_config: ReconnectConfig,
    ) -> Self {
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
        let (reconnect_tx, reconnect_rx) = if matches!(mode, NetMode::Join { .. }) {
            let (tx, rx) = mpsc::unbounded_channel::<()>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let join_ticket = match &mode {
            NetMode::Join { ticket } => EndpointTicket::from_str(ticket.trim()).ok(),
            NetMode::Host { .. } | NetMode::Offline { .. } => None,
        };

        let is_offline = matches!(mode, NetMode::Offline { .. });
        let offline_event_tx = is_offline.then(|| event_tx.clone());

        if is_offline {
            let _ = event_tx.send(NetEvent::LocalIdentity {
                peer_id: "local-offline".to_string(),
            });
        } else {
            let thread_crdt = crdt.clone();
            let thread_ticket = join_ticket.clone();
            std::thread::Builder::new()
                .name("iroh-net-runtime".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .enable_all()
                        .build()
                        .expect("build tokio runtime");
                    rt.block_on(async move {
                        let args = NetRuntimeArgs {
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
                            NetMode::Join { ticket } => {
                                run_join(
                                    &ticket,
                                    thread_ticket,
                                    args,
                                    reconnect_rx.expect("join reconnect rx"),
                                    reconnect_config,
                                )
                                .await
                            }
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
            world_path,
            is_host_or_offline,
            join_ticket,
            checkpoints,
            restore_tx,
            reconnect_tx,
            event_rx: Mutex::new(event_rx),
            offline_event_tx,
            avatar_tx,
            emote_tx,
            chat_tx,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    /// Returns the parsed join `EndpointTicket` when running in Join mode with a valid ticket.
    pub fn join_ticket(&self) -> Option<&EndpointTicket> {
        self.join_ticket.as_ref()
    }

    /// Requests an immediate manual rejoin attempt when running in Join mode.
    ///
    /// Returns `true` when the signal was queued to the background join runtime.
    pub fn request_reconnect(&self) -> bool {
        self.reconnect_tx
            .as_ref()
            .is_some_and(|tx| tx.send(()).is_ok())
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
        crdt,
        event_tx,
        avatar_rx,
        mut emote_rx,
        mut chat_rx,
        mut shutdown_rx,
        local_only,
    } = args;
    let host_secret = SecretKey::generate();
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

async fn wait_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

enum JoinSessionExit {
    Shutdown,
    Dropped(String),
}

async fn run_join_session(
    conn: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    args: &mut NetRuntimeArgs,
    reconnect_rx: &mut mpsc::UnboundedReceiver<()>,
) -> JoinSessionExit {
    let host_endpoint_id = conn.remote_id();

    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();
    let mut diff_rx = args.crdt.subscribe_local_updates();
    let diff_out_tx = outbound_tx.clone();
    let diff_forward_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if diff_out_tx.send((MSG_CRDT_DIFF, diff)).is_err() {
                break;
            }
        }
    });

    // Send local CRDT diffs and ephemeral chat frames reliably to host.
    let mut writer_task = tokio::spawn(async move {
        while let Some((tag, frame)) = outbound_rx.recv().await {
            write_tagged_frame(&mut send, tag, &frame)
                .await
                .context("write frame to host")?;
        }
        Ok::<(), anyhow::Error>(())
    });

    // Stream local AvatarPacket (32 B or 36 B when flags != 0) at 20 Hz over unreliable datagrams.
    let send_conn = conn.clone();
    let avatar_rx = args.avatar_rx.clone();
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

    // Read unreliable avatar & emote datagrams from host (slot 0) and relayed peers (slots 1..7).
    let recv_conn = conn.clone();
    let dgram_event_tx = args.event_tx.clone();
    let mut avatar_recv_task = tokio::spawn(async move {
        let mut last_ticks: HashMap<u8, u32> = HashMap::new();
        let mut last_emote_ticks: HashMap<u8, u32> = HashMap::new();
        loop {
            let bytes = match recv_conn.read_datagram().await {
                Ok(bytes) => bytes,
                Err(err) => return Err(anyhow::anyhow!("datagram channel closed: {err}")),
            };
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

    // Drain any stale manual reconnect requests queued while connecting.
    while reconnect_rx.try_recv().is_ok() {}

    // Read host's initial LoroDoc snapshot, incremental diffs, signed CheckpointRestore, and chat frames.
    let exit_reason = loop {
        tokio::select! {
            _ = wait_shutdown(&mut args.shutdown_rx) => {
                break JoinSessionExit::Shutdown;
            }
            Some(()) = reconnect_rx.recv() => {
                // Already connected; ignore redundant manual rejoin triggers.
            }
            Some((channel, recipient_slot, body)) = args.chat_rx.recv() => {
                if let Some(frame) = encode_chat_request_frame(channel, recipient_slot, &body) {
                    if outbound_tx.send((MSG_CHAT, frame)).is_err() {
                        break JoinSessionExit::Dropped("stream write channel closed".to_string());
                    }
                }
            }
            Some(pkt) = args.emote_rx.recv() => {
                let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
                let _ = conn.send_datagram(bytes);
            }
            writer_res = &mut writer_task => {
                let reason = match writer_res {
                    Ok(Err(err)) => format!("stream write error: {err}"),
                    Ok(Ok(())) => "stream writer ended unexpectedly".to_string(),
                    Err(err) => format!("stream writer failed: {err}"),
                };
                break JoinSessionExit::Dropped(reason);
            }
            dgram_res = &mut avatar_recv_task => {
                let reason = match dgram_res {
                    Ok(Err(err)) => err.to_string(),
                    Ok(Ok(())) => "datagram stream closed".to_string(),
                    Err(err) => format!("datagram task failed: {err}"),
                };
                break JoinSessionExit::Dropped(reason);
            }
            frame = read_tagged_frame(&mut recv) => {
                let (tag, bytes) = match frame {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        break JoinSessionExit::Dropped(format!("stream read error: {err}"));
                    }
                };
                match tag {
                    MSG_CRDT_DIFF => {
                        if let Err(err) = args.crdt.import_bytes(&bytes) {
                            eprintln!("[CRDT] failed importing update from host: {err}");
                            continue;
                        }
                        let _ = args.event_tx.send(NetEvent::CrdtUpdated);
                    }
                    MSG_CHECKPOINT_RESTORE => {
                        match verify_signed_restore(&host_endpoint_id, &bytes) {
                            Ok(snapshot) => {
                                if let Err(err) = args.crdt.replace_from_snapshot(snapshot) {
                                    eprintln!("[CRDT] failed applying host checkpoint restore: {err}");
                                    continue;
                                }
                                let _ = args.event_tx.send(NetEvent::CheckpointRestored);
                                let _ = args.event_tx.send(NetEvent::CrdtUpdated);
                            }
                            Err(err) => {
                                eprintln!("[MODERATION] dropped invalid checkpoint restore: {err}");
                            }
                        }
                    }
                    MSG_CHAT => {
                        if is_chat_frame(&bytes) {
                            if let Some(msg) = decode_chat_delivery_frame(&bytes) {
                                let _ = args.event_tx.send(NetEvent::ChatReceived(msg));
                            }
                        }
                    }
                    other => {
                        eprintln!("[NET] ignoring unknown frame tag 0x{other:02x} from host");
                    }
                }
            }
        }
    };

    diff_forward_task.abort();
    writer_task.abort();
    avatar_send_task.abort();
    avatar_recv_task.abort();
    conn.close(0u32.into(), b"session ended");
    exit_reason
}

async fn run_join(
    ticket_str: &str,
    parsed_ticket: Option<EndpointTicket>,
    mut args: NetRuntimeArgs,
    mut reconnect_rx: mpsc::UnboundedReceiver<()>,
    reconnect_config: ReconnectConfig,
) -> Result<()> {
    let ticket = match parsed_ticket {
        Some(t) => t,
        None => EndpointTicket::from_str(ticket_str.trim()).context("parse EndpointTicket")?,
    };
    let endpoint = if args.local_only {
        Endpoint::bind(presets::Minimal)
            .await
            .context("bind local iroh join endpoint")?
    } else {
        Endpoint::bind(presets::N0)
            .await
            .context("bind iroh join endpoint")?
    };

    let _ = args.event_tx.send(NetEvent::LocalIdentity {
        peer_id: endpoint.id().to_string(),
    });

    let mut attempt: u32 = 0;

    loop {
        if *args.shutdown_rx.borrow() {
            break;
        }

        let dial_res = tokio::select! {
            _ = wait_shutdown(&mut args.shutdown_rx) => break,
            res = tokio::time::timeout(
                reconnect_config.connect_timeout,
                endpoint.connect(ticket.endpoint_addr().clone(), ALPN),
            ) => res,
        };

        let conn_res: std::result::Result<(Connection, SendStream, RecvStream), String> =
            match dial_res {
                Err(_) => Err(format!(
                    "connection timed out after {}ms",
                    reconnect_config.connect_timeout.as_millis()
                )),
                Ok(Err(err)) => Err(format!("connect failed: {err}")),
                Ok(Ok(conn)) => {
                    let bi_res = tokio::select! {
                        _ = wait_shutdown(&mut args.shutdown_rx) => break,
                        res = tokio::time::timeout(reconnect_config.connect_timeout, conn.open_bi()) => res,
                    };
                    match bi_res {
                        Err(_) => {
                            conn.close(0u32.into(), b"open_bi timeout");
                            Err("timed out opening CRDT stream".to_string())
                        }
                        Ok(Err(err)) => {
                            conn.close(0u32.into(), b"open_bi error");
                            Err(format!("open reliable CRDT stream failed: {err}"))
                        }
                        Ok(Ok((mut send, recv))) => {
                            // Send initial snapshot immediately so QUIC materializes the bidirectional
                            // stream on the wire and wakes the host's `accept_bi()`.
                            let initial_snapshot = args.crdt.export_snapshot()?;
                            let init_res = tokio::select! {
                                _ = wait_shutdown(&mut args.shutdown_rx) => break,
                                res = write_tagged_frame(&mut send, MSG_CRDT_DIFF, &initial_snapshot) => res,
                            };
                            match init_res {
                                Ok(()) => Ok((conn, send, recv)),
                                Err(err) => {
                                    conn.close(0u32.into(), b"initial snapshot error");
                                    Err(format!("initial snapshot write failed: {err}"))
                                }
                            }
                        }
                    }
                }
            };

        let drop_reason = match conn_res {
            Ok((conn, send, recv)) => {
                let remote_id = conn.remote_id().to_string();
                println!("[NET] Connected to host: {remote_id}");
                let _ = args.event_tx.send(NetEvent::ConnectedToHost { remote_id });
                attempt = 0;

                match run_join_session(conn, send, recv, &mut args, &mut reconnect_rx).await {
                    JoinSessionExit::Shutdown => break,
                    JoinSessionExit::Dropped(reason) => reason,
                }
            }
            Err(reason) => reason,
        };

        if *args.shutdown_rx.borrow() {
            break;
        }

        attempt = attempt.saturating_add(1);
        if attempt <= reconnect_config.max_reconnect_attempts {
            let delay = reconnect_config.backoff_for_attempt(attempt);
            let _ = args.event_tx.send(NetEvent::Reconnecting {
                attempt,
                max_attempts: reconnect_config.max_reconnect_attempts,
                delay_ms: delay.as_millis() as u64,
                reason: drop_reason,
            });
            tokio::select! {
                _ = wait_shutdown(&mut args.shutdown_rx) => break,
                req = reconnect_rx.recv() => {
                    if req.is_none() {
                        break;
                    }
                    while reconnect_rx.try_recv().is_ok() {}
                }
                _ = tokio::time::sleep(delay) => {}
            }
            continue;
        }

        let _ = args.event_tx.send(NetEvent::Disconnected {
            reason: drop_reason,
        });

        // Stay alive after retries are exhausted so manual Rejoin works without restarting.
        tokio::select! {
            _ = wait_shutdown(&mut args.shutdown_rx) => break,
            req = reconnect_rx.recv() => {
                if req.is_none() {
                    break;
                }
                while reconnect_rx.try_recv().is_ok() {}
                attempt = 0;
                let _ = args.event_tx.send(NetEvent::Reconnecting {
                    attempt: 1,
                    max_attempts: reconnect_config.max_reconnect_attempts,
                    delay_ms: 0,
                    reason: "manual rejoin requested".to_string(),
                });
            }
        }
    }

    endpoint.close().await;
    Ok(())
}
