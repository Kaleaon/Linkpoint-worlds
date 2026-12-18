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
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use worlds_core::iroh::endpoint::presets;
use worlds_core::iroh::{Endpoint, EndpointId};
use worlds_core::net::{HostEvent, HostSession, PeerSession};

use crate::crdt::WorldCrdt;
use crate::protocol::{
    sanitize_chat_body, AvatarPacket, ChatChannel, ChatMessage, EmotePacket, ALPN, MAX_PEERS,
};

/// Startup mode for the networking layer.
#[derive(Debug, Clone)]
pub enum NetMode {
    Host { seed: u64, radius: f32 },
    Join { ticket: String },
    Offline { seed: u64, radius: f32 },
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
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    offline_event_tx: Option<std::sync::mpsc::Sender<NetEvent>>,
    avatar_tx: watch::Sender<Option<(AvatarPacket, u32)>>,
    emote_tx: mpsc::UnboundedSender<EmotePacket>,
    chat_tx: mpsc::UnboundedSender<(ChatChannel, Option<u8>, String)>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread.
    pub fn start(mode: NetMode) -> Self {
        let crdt = match &mode {
            NetMode::Host { seed, radius } | NetMode::Offline { seed, radius } => {
                WorldCrdt::new(*seed, *radius)
            }
            NetMode::Join { .. } => WorldCrdt::new_empty(),
        };

        let (event_tx, event_rx) = std::sync::mpsc::channel::<NetEvent>();
        let (avatar_tx, avatar_rx) = watch::channel::<Option<(AvatarPacket, u32)>>(None);
        let (emote_tx, emote_rx) = mpsc::unbounded_channel::<EmotePacket>();
        let (chat_tx, chat_rx) = mpsc::unbounded_channel::<(ChatChannel, Option<u8>, String)>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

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
                        let res = match mode {
                            NetMode::Host { .. } => {
                                run_host(
                                    thread_crdt,
                                    event_tx.clone(),
                                    avatar_rx,
                                    emote_rx,
                                    chat_rx,
                                    shutdown_rx,
                                )
                                .await
                            }
                            NetMode::Join { ticket } => {
                                run_join(
                                    &ticket,
                                    thread_crdt,
                                    event_tx.clone(),
                                    avatar_rx,
                                    emote_rx,
                                    chat_rx,
                                    shutdown_rx,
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
            event_rx: Mutex::new(event_rx),
            offline_event_tx,
            avatar_tx,
            emote_tx,
            chat_tx,
            shutdown_tx: Some(shutdown_tx),
        }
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

    /// Signals the background networking runtime to shut down cleanly.
    pub fn shutdown(&mut self) {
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

async fn run_host(
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<(AvatarPacket, u32)>>,
    mut emote_rx: mpsc::UnboundedReceiver<EmotePacket>,
    mut chat_rx: mpsc::UnboundedReceiver<(ChatChannel, Option<u8>, String)>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(|e| anyhow!("bind iroh host endpoint: {e}"))?;

    let owner = endpoint.id().to_string();
    let _ = event_tx.send(NetEvent::LocalIdentity {
        peer_id: owner.clone(),
    });

    // Wait briefly for relay/address discovery, but proceed even in local/offline sandboxes.
    let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.online()).await;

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
    let (local_diff_tx, mut local_diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _sub = crdt.doc.subscribe_local_update(Box::new(move |diff| {
        let _ = local_diff_tx.send(diff.to_vec());
        true
    }));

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

async fn run_join(
    ticket_str: &str,
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<(AvatarPacket, u32)>>,
    mut emote_rx: mpsc::UnboundedReceiver<EmotePacket>,
    mut chat_rx: mpsc::UnboundedReceiver<(ChatChannel, Option<u8>, String)>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let endpoint = Endpoint::bind(presets::N0)
        .await
        .map_err(|e| anyhow!("bind iroh join endpoint: {e}"))?;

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
    let (diff_tx, mut diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _sub = crdt.doc.subscribe_local_update(Box::new(move |diff| {
        let _ = diff_tx.send(diff.to_vec());
        true
    }));

    let mut diff_notifications = session.subscribe_diffs();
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
