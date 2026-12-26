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
use worlds_core::voice::VoiceConfig;

use crate::crdt::WorldCrdt;
use crate::persistence::{
    default_world_path, load_world_snapshot, save_world_snapshot, LocalCheckpointMeta,
    LocalCheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS,
};
use crate::protocol::{
    decode_chat_delivery_frame, decode_chat_request_frame, encode_chat_delivery_frame,
    encode_chat_request_frame, is_chat_frame, sanitize_chat_body, within_chat_range,
    within_voice_range, AvatarDatagram, AvatarPacket, ChatChannel, ChatMessage, ChatRateLimiter,
    EmotePacket, VoiceDatagram, ALPN, MAX_PEERS,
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
    RemoteVoice {
        peer_slot: u8,
        sequence: u32,
        opus_frame: Vec<u8>,
    },
    ChatReceived(ChatMessage),
    Error(String),
}

/// Handle held by Bevy (or tests) to interact with the background `iroh` session.
pub struct NetHandle {
    pub crdt: WorldCrdt,
    world_path: Option<PathBuf>,
    is_host_or_offline: bool,
    checkpoints: Arc<Mutex<LocalCheckpointStore>>,
    restore_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    offline_event_tx: Option<std::sync::mpsc::Sender<NetEvent>>,
    avatar_tx: watch::Sender<Option<(AvatarPacket, u32)>>,
    emote_tx: mpsc::UnboundedSender<EmotePacket>,
    voice_tx: mpsc::UnboundedSender<(u32, Vec<u8>)>,
    chat_tx: mpsc::UnboundedSender<(ChatChannel, Option<u8>, String)>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread using
    /// the default `presets::N0` endpoint (relays + NAT traversal for WAN play).
    pub fn start(mode: NetMode) -> Self {
        Self::start_with_local_only(mode, false)
    }

    /// Spawns the networking session using a direct local-only `presets::Minimal`
    /// endpoint (ideal for LAN and deterministic offline/CI integration tests).
    pub fn start_local(mode: NetMode) -> Self {
        Self::start_with_local_only(mode, true)
    }

    fn start_with_local_only(mode: NetMode, local_only: bool) -> Self {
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
        let (voice_tx, voice_rx) = mpsc::unbounded_channel::<(u32, Vec<u8>)>();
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
                            voice_rx,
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
            world_path,
            is_host_or_offline,
            checkpoints,
            restore_tx,
            event_rx: Mutex::new(event_rx),
            offline_event_tx,
            avatar_tx,
            emote_tx,
            voice_tx,
            chat_tx,
            shutdown_tx: Some(shutdown_tx),
        }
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

    /// Queues an ephemeral Opus voice frame for unreliable QUIC datagram transmission.
    /// Never writes to `LoroDoc`.
    pub fn send_voice_frame(&self, sequence: u32, opus_frame: Vec<u8>) {
        if !opus_frame.is_empty() {
            let _ = self.voice_tx.send((sequence, opus_frame));
        }
    }

    /// Returns a cloneable sender so the off-render-thread audio worker can submit
    /// Opus voice frames directly to the networking runtime without touching Bevy.
    pub fn voice_sender(&self) -> mpsc::UnboundedSender<(u32, Vec<u8>)> {
        self.voice_tx.clone()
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
    voice_rx: mpsc::UnboundedReceiver<(u32, Vec<u8>)>,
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
        mut voice_rx,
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

    // Forward host's ephemeral Opus voice frames over unreliable datagrams to in-range peers.
    let voice_max_distance = VoiceConfig::default().max_distance;
    let peers_for_voice = Arc::clone(&peers);
    let host_pos_for_voice = Arc::clone(&host_pos);
    let voice_task = tokio::spawn(async move {
        while let Some((sequence, opus_frame)) = voice_rx.recv().await {
            let Some(encoded) = VoiceDatagram::encode_direct(sequence, &opus_frame) else {
                continue;
            };
            let bytes = Bytes::from(encoded);
            let current_host_pos = host_pos_for_voice.lock().ok().and_then(|g| *g);
            if let Ok(table) = peers_for_voice.lock() {
                for peer in table.values() {
                    if within_voice_range(current_host_pos, peer.last_pos, voice_max_distance) {
                        let _ = peer.conn.send_datagram(bytes.clone());
                    }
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
    voice_task.abort();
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

    // Datagram receiver: read VoiceDatagrams, AvatarPackets (with optional flags), and 8-byte
    // EmotePackets from this peer, emit to Bevy, track position for chat/voice distance filtering,
    // and relay to other connected peers (3-8 peer sessions).
    let dgram_conn = conn.clone();
    let dgram_peers = Arc::clone(&peers);
    let dgram_host_pos = Arc::clone(&host_pos);
    let dgram_event_tx = event_tx.clone();
    let voice_max_distance = VoiceConfig::default().max_distance;
    let dgram_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        let mut last_emote_tick = 0_u32;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            if let Some(VoiceDatagram::Direct {
                sequence,
                opus_frame,
            }) = VoiceDatagram::decode(&bytes)
            {
                let current_host_pos = dgram_host_pos.lock().ok().and_then(|g| *g);
                let sender_pos = dgram_peers
                    .lock()
                    .ok()
                    .and_then(|t| t.get(&peer_slot).and_then(|p| p.last_pos));
                if within_voice_range(sender_pos, current_host_pos, voice_max_distance) {
                    let _ = dgram_event_tx.send(NetEvent::RemoteVoice {
                        peer_slot,
                        sequence,
                        opus_frame: opus_frame.clone(),
                    });
                }
                if let Some(relayed_raw) =
                    VoiceDatagram::encode_relayed(peer_slot, sequence, &opus_frame)
                {
                    let relayed = Bytes::from(relayed_raw);
                    if let Ok(table) = dgram_peers.lock() {
                        for (&other_slot, other_peer) in table.iter() {
                            if other_slot != peer_slot
                                && within_voice_range(
                                    sender_pos,
                                    other_peer.last_pos,
                                    voice_max_distance,
                                )
                            {
                                let _ = other_peer.conn.send_datagram(relayed.clone());
                            }
                        }
                    }
                }
                continue;
            }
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
        crdt,
        event_tx,
        avatar_rx,
        mut emote_rx,
        mut voice_rx,
        mut chat_rx,
        mut shutdown_rx,
        local_only,
    } = args;
    let ticket = EndpointTicket::from_str(ticket_str.trim()).context("parse EndpointTicket")?;
    let endpoint = if local_only {
        Endpoint::bind(presets::Minimal)
            .await
            .context("bind local iroh join endpoint")?
    } else {
        Endpoint::bind(presets::N0)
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

    // Send local ephemeral Opus voice frames immediately over unreliable QUIC datagrams.
    let voice_send_conn = conn.clone();
    let voice_send_task = tokio::spawn(async move {
        while let Some((sequence, opus_frame)) = voice_rx.recv().await {
            if let Some(encoded) = VoiceDatagram::encode_direct(sequence, &opus_frame) {
                let _ = voice_send_conn.send_datagram(Bytes::from(encoded));
            }
        }
    });

    // Read unreliable voice, avatar & emote datagrams from host (slot 0) and relayed peers (slots 1..7).
    let recv_conn = conn.clone();
    let dgram_event_tx = event_tx.clone();
    let avatar_recv_task = tokio::spawn(async move {
        let mut last_ticks: HashMap<u8, u32> = HashMap::new();
        let mut last_emote_ticks: HashMap<u8, u32> = HashMap::new();
        while let Ok(bytes) = recv_conn.read_datagram().await {
            if let Some(voice) = VoiceDatagram::decode(&bytes) {
                match voice {
                    VoiceDatagram::Direct {
                        sequence,
                        opus_frame,
                    } => {
                        let _ = dgram_event_tx.send(NetEvent::RemoteVoice {
                            peer_slot: 0,
                            sequence,
                            opus_frame,
                        });
                    }
                    VoiceDatagram::Relayed {
                        peer_slot,
                        sequence,
                        opus_frame,
                    } => {
                        let _ = dgram_event_tx.send(NetEvent::RemoteVoice {
                            peer_slot,
                            sequence,
                            opus_frame,
                        });
                    }
                }
                continue;
            }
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
    voice_send_task.abort();
    avatar_recv_task.abort();
    endpoint.close().await;
    Ok(())
}
