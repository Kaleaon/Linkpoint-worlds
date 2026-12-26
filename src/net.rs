//! Serverless `iroh` P2P networking layer for 2-to-8 peers, delegating to
//! canonical [`worlds_core::net`] (`ALPN = b"linkpoint-worlds/1"`, tagged
//! handshake with D5 host-side CRDT admission, ephemeral `TAG_CHAT`, 8-byte
//! emote datagrams, and validated 48-byte `AvatarPacket` datagrams).
//!
//! - Persistent `WorldCrdt` (`LoroDoc`) snapshots and live incremental diffs
//!   travel over reliable bidirectional QUIC streams.
//! - Ephemeral 48-byte `AvatarPacket` and 8-byte `EmotePacket` updates travel
//!   over unreliable QUIC datagrams and are never written into `LoroDoc`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use worlds_core::iroh::endpoint::presets;
use worlds_core::iroh::{Endpoint, EndpointId, SecretKey};
use worlds_core::loro::LoroDoc;
use worlds_core::net::{HostEvent, HostSession, PeerSession};

use crate::crdt::WorldCrdt;
use crate::persistence::{
    default_world_path, load_world_snapshot, save_world_snapshot, LocalCheckpointMeta,
    LocalCheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS,
};
use crate::protocol::{
    sanitize_chat_body, AvatarPacket, ChatChannel, ChatMessage, EmotePacket, ALPN, MAX_PEERS,
};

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
    world_path: Option<PathBuf>,
    is_host_or_offline: bool,
    checkpoints: Arc<Mutex<LocalCheckpointStore>>,
    restore_tx: Option<mpsc::UnboundedSender<LoroDoc>>,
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
        let (chat_tx, chat_rx) = mpsc::unbounded_channel::<(ChatChannel, Option<u8>, String)>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (restore_tx, restore_rx) = if matches!(mode, NetMode::Host { .. }) {
            let (tx, rx) = mpsc::unbounded_channel::<LoroDoc>();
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
    /// host-signed checkpoint restore frame to all connected peers.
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
    /// host-signed checkpoint restore frame to all connected peers.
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
            let _ = tx.send(self.crdt.cloned_doc());
        }
        Ok(name)
    }

    /// Publishes the latest local 48-byte `AvatarPacket` for unreliable datagram streaming.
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
            if let Ok(sanitized) = sanitize_chat_body(&body) {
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

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn slot_for_peer(peer_slots: &mut HashMap<String, u8>, remote_id: &str) -> u8 {
    if let Some(&slot) = peer_slots.get(remote_id) {
        slot
    } else {
        let slot = (1u8..(MAX_PEERS as u8))
            .find(|s| !peer_slots.values().any(|existing| existing == s))
            .unwrap_or(1);
        peer_slots.insert(remote_id.to_string(), slot);
        slot
    }
}

fn map_chat_message(
    msg: worlds_core::chat::ChatMessage,
    host_id: &str,
    peer_slots: &mut HashMap<String, u8>,
) -> ChatMessage {
    let sender_id = msg.sender.to_string();
    let sender_slot = if sender_id == host_id {
        0
    } else {
        slot_for_peer(peer_slots, &sender_id)
    };
    let recipient_slot = msg.recipient.map(|r| {
        let rid = r.to_string();
        if rid == host_id {
            0
        } else {
            slot_for_peer(peer_slots, &rid)
        }
    });
    ChatMessage {
        channel: msg.channel,
        sender_slot,
        sender_id,
        recipient_slot,
        timestamp_ms: msg.timestamp_ms,
        body: msg.text,
    }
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
    mut restore_rx: mpsc::UnboundedReceiver<LoroDoc>,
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
            .map_err(|e| anyhow!("bind local iroh host endpoint: {e}"))?
    } else {
        Endpoint::builder(presets::N0)
            .secret_key(host_secret.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| anyhow!("bind iroh host endpoint: {e}"))?
    };

    let owner = endpoint.id().to_string();
    let _ = event_tx.send(NetEvent::LocalIdentity {
        peer_id: owner.clone(),
    });

    if !local_only {
        // Wait briefly for relay/address discovery, but proceed even in local/offline sandboxes.
        let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.online()).await;
    }

    let world_doc = Arc::new(AsyncMutex::new(crdt.into_host_world_doc(&owner)));
    let session = Arc::new(HostSession::start(
        endpoint,
        world_doc,
        MAX_PEERS.saturating_sub(1),
        None,
    ));

    let ticket = session.ticket();
    println!("\n=== Linkpoint Worlds Host ===");
    println!(
        "Share this EndpointTicket with up to {} friends:\n\n{ticket}\n",
        MAX_PEERS - 1
    );
    let _ = event_tx.send(NetEvent::Hosting { ticket });

    // Subscribe to local WorldCrdt mutations and fan out diffs to all connected peers.
    let mut local_diff_rx = crdt.subscribe_local_updates();

    let mut host_events = session.subscribe_events();
    let mut host_avatars = session.subscribe_avatars();
    let mut host_emotes = session.subscribe_emotes();
    let mut host_chat = session.subscribe_chat();
    let mut peer_slots: HashMap<String, u8> = HashMap::new();
    let mut avatar_interval = tokio::time::interval(Duration::from_millis(50));
    let mut last_sent_tick: Option<u32> = None;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Some(diff) = local_diff_rx.recv() => {
                session.broadcast_diff(&diff).await;
            }
            Some(fresh_doc) = restore_rx.recv() => {
                if let Err(err) = session
                    .restore_checkpoint_with_doc(&host_secret, fresh_doc)
                    .await
                {
                    eprintln!("[PERSIST] failed broadcasting host checkpoint restore: {err}");
                }
            }
            _ = avatar_interval.tick() => {
                if let Some((mut pkt, pkt_flags)) = *avatar_rx.borrow() {
                    if last_sent_tick != Some(pkt.tick) {
                        last_sent_tick = Some(pkt.tick);
                        pkt.flags |= pkt_flags;
                        session.broadcast_avatar(&pkt).await;
                    }
                }
            }
            Some(pkt) = emote_rx.recv() => {
                session.broadcast_emote(&pkt.to_bytes()).await;
            }
            Some((channel, recipient_slot, body)) = chat_rx.recv() => {
                let recipient = recipient_slot.and_then(|slot| {
                    if slot == 0 {
                        EndpointId::from_str(&owner).ok()
                    } else {
                        peer_slots
                            .iter()
                            .find_map(|(id, &s)| (s == slot).then(|| EndpointId::from_str(id).ok()))
                            .flatten()
                    }
                });
                let _ = session.send_chat(channel, recipient, &body).await;
            }
            Ok(ev) = host_events.recv() => {
                match ev {
                    HostEvent::PeerJoined(remote_id) => {
                        // Collaborative vertical slice grants editor role to authenticated joining peers
                        // while still enforcing D5 admission (size/entity/schema checks) in worlds-core.
                        session.grant_editor(&remote_id).await;
                        let slot = slot_for_peer(&mut peer_slots, &remote_id);
                        println!("[NET] Peer #{slot} connected: {remote_id}");
                        let _ = event_tx.send(NetEvent::PeerJoined {
                            peer_slot: slot,
                            remote_id,
                        });
                    }
                    HostEvent::PeerLeft(remote_id) => {
                        if let Some(peer_slot) = peer_slots.remove(&remote_id) {
                            let _ = event_tx.send(NetEvent::PeerLeft { peer_slot });
                        }
                    }
                    HostEvent::DiffAdmitted(_peer) => {
                        let _ = event_tx.send(NetEvent::CrdtUpdated);
                    }
                }
            }
            Ok((remote_id, packet)) = host_avatars.recv() => {
                let peer_slot = slot_for_peer(&mut peer_slots, &remote_id);
                let _ = event_tx.send(NetEvent::RemoteAvatar {
                    peer_slot,
                    packet,
                    flags: packet.flags,
                });
            }
            Ok((remote_id, payload)) = host_emotes.recv() => {
                if let Some(packet) = EmotePacket::from_bytes(&payload) {
                    let peer_slot = slot_for_peer(&mut peer_slots, &remote_id);
                    let _ = event_tx.send(NetEvent::RemoteEmote { peer_slot, packet });
                }
            }
            Ok(msg) = host_chat.recv() => {
                let mapped = map_chat_message(msg, &owner, &mut peer_slots);
                let _ = event_tx.send(NetEvent::ChatReceived(mapped));
            }
        }
    }

    if let Ok(owned) = Arc::try_unwrap(session) {
        owned.shutdown().await;
    }
    Ok(())
}

async fn run_join(ticket_str: &str, args: NetRuntimeArgs) -> Result<()> {
    let NetRuntimeArgs {
        crdt,
        event_tx,
        avatar_rx,
        mut emote_rx,
        mut chat_rx,
        mut shutdown_rx,
        local_only,
    } = args;
    let endpoint = if local_only {
        Endpoint::bind(presets::Minimal)
            .await
            .map_err(|e| anyhow!("bind local iroh join endpoint: {e}"))?
    } else {
        Endpoint::bind(presets::N0)
            .await
            .map_err(|e| anyhow!("bind iroh join endpoint: {e}"))?
    };

    let _ = event_tx.send(NetEvent::LocalIdentity {
        peer_id: endpoint.id().to_string(),
    });

    let session = PeerSession::join(
        &endpoint,
        ticket_str.trim(),
        crdt.as_guest_world_doc(),
        None,
    )
    .await
    .map_err(|e| anyhow!("join host via worlds-core: {e}"))?;

    let host_id = session.host.clone();
    println!("[NET] Connected to host: {host_id}");
    let _ = event_tx.send(NetEvent::ConnectedToHost {
        remote_id: host_id.clone(),
    });
    let _ = event_tx.send(NetEvent::CrdtUpdated);

    // Subscribe to local WorldCrdt mutations after initial snapshot import.
    let mut diff_rx = crdt.subscribe_local_updates();

    let mut diff_notifications = session.subscribe_diffs();
    let mut restore_notifications = session.subscribe_checkpoint_restores();
    let mut avatar_notifications = session.subscribe_avatars();
    let mut emote_notifications = session.subscribe_emotes();
    let mut chat_notifications = session.subscribe_chat();
    let mut remote_slots: HashMap<String, u8> = HashMap::new();
    let mut avatar_interval = tokio::time::interval(Duration::from_millis(50));
    let mut last_sent_tick: Option<u32> = None;
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Some(diff) = diff_rx.recv() => {
                // Retry briefly if the host's PeerJoined editor grant is still racing initial join.
                for attempt in 0..5u8 {
                    match session.send_diff(&diff).await {
                        Ok(verdict) if verdict == "accepted" => break,
                        Ok(_) if attempt < 4 => {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                        Ok(verdict) => {
                            eprintln!("[CRDT] host rejected diff: {verdict}");
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            Ok(()) = diff_notifications.recv() => {
                let _ = event_tx.send(NetEvent::CrdtUpdated);
            }
            Ok(fresh_doc) = restore_notifications.recv() => {
                crdt.replace_with_doc(fresh_doc);
                let _ = event_tx.send(NetEvent::CheckpointRestored);
                let _ = event_tx.send(NetEvent::CrdtUpdated);
            }
            _ = avatar_interval.tick() => {
                if let Some((mut pkt, pkt_flags)) = *avatar_rx.borrow() {
                    if last_sent_tick != Some(pkt.tick) {
                        last_sent_tick = Some(pkt.tick);
                        pkt.flags |= pkt_flags;
                        let _ = session.send_avatar(&pkt);
                    }
                }
            }
            Some(pkt) = emote_rx.recv() => {
                let _ = session.send_emote(&pkt.to_bytes());
            }
            Some((channel, recipient_slot, body)) = chat_rx.recv() => {
                let recipient = recipient_slot.and_then(|slot| {
                    if slot == 0 {
                        EndpointId::from_str(&host_id).ok()
                    } else {
                        remote_slots
                            .iter()
                            .find_map(|(id, &s)| (s == slot).then(|| EndpointId::from_str(id).ok()))
                            .flatten()
                    }
                });
                let _ = session.send_chat(channel, recipient, &body).await;
            }
            Ok((origin, packet)) = avatar_notifications.recv() => {
                let peer_slot = if origin == host_id {
                    0u8
                } else {
                    slot_for_peer(&mut remote_slots, &origin)
                };
                let _ = event_tx.send(NetEvent::RemoteAvatar {
                    peer_slot,
                    packet,
                    flags: packet.flags,
                });
            }
            Ok((origin, payload)) = emote_notifications.recv() => {
                if let Some(packet) = EmotePacket::from_bytes(&payload) {
                    let peer_slot = if origin == host_id {
                        0u8
                    } else {
                        slot_for_peer(&mut remote_slots, &origin)
                    };
                    let _ = event_tx.send(NetEvent::RemoteEmote { peer_slot, packet });
                }
            }
            Ok(msg) = chat_notifications.recv() => {
                let mapped = map_chat_message(msg, &host_id, &mut remote_slots);
                let _ = event_tx.send(NetEvent::ChatReceived(mapped));
            }
        }
    }

    session.close().await;
    endpoint.close().await;
    Ok(())
}
