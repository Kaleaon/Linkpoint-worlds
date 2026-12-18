//! Serverless `iroh` P2P networking layer for 2-to-8 peers, delegating to
//! canonical [`worlds_core::net`] (`ALPN = b"linkpoint-worlds/1"`, tagged
//! handshake with D5 host-side CRDT admission, and validated 48-byte
//! `AvatarPacket` datagrams).
//!
//! - Persistent `WorldCrdt` (`LoroDoc`) snapshots and live incremental diffs
//!   travel over reliable bidirectional QUIC streams.
//! - Ephemeral 48-byte `AvatarPacket` updates travel over unreliable QUIC
//!   datagrams at 20 Hz and are never written into `LoroDoc`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use worlds_core::iroh::endpoint::presets;
use worlds_core::iroh::Endpoint;
use worlds_core::net::{HostEvent, HostSession, PeerSession};

use crate::crdt::WorldCrdt;
use crate::protocol::{AvatarPacket, ALPN, MAX_PEERS};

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
    Hosting { ticket: String },
    ConnectedToHost { remote_id: String },
    PeerJoined { peer_slot: u8, remote_id: String },
    PeerLeft { peer_slot: u8 },
    CrdtUpdated,
    RemoteAvatar { peer_slot: u8, packet: AvatarPacket },
    Error(String),
}

/// Handle held by Bevy (or tests) to interact with the background `iroh` session.
pub struct NetHandle {
    pub crdt: WorldCrdt,
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    avatar_tx: watch::Sender<Option<AvatarPacket>>,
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
        let (avatar_tx, avatar_rx) = watch::channel::<Option<AvatarPacket>>(None);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        if !matches!(mode, NetMode::Offline { .. }) {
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
                                run_host(thread_crdt, event_tx.clone(), avatar_rx, shutdown_rx)
                                    .await
                            }
                            NetMode::Join { ticket } => {
                                run_join(
                                    &ticket,
                                    thread_crdt,
                                    event_tx.clone(),
                                    avatar_rx,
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
            avatar_tx,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    /// Publishes the latest local 48-byte `AvatarPacket` for unreliable datagram streaming.
    pub fn publish_local_avatar(&self, packet: AvatarPacket) {
        let _ = self.avatar_tx.send(Some(packet));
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

async fn run_host(
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(|e| anyhow!("bind iroh host endpoint: {e}"))?;

    // Wait briefly for relay/address discovery, but proceed even in local/offline sandboxes.
    let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.online()).await;

    let owner = endpoint.id().to_string();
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
                if let Some(pkt) = *avatar_rx.borrow() {
                    if last_sent_tick != Some(pkt.tick) {
                        last_sent_tick = Some(pkt.tick);
                        session.broadcast_avatar(&pkt).await;
                    }
                }
            }
            Ok(ev) = host_events.recv() => {
                match ev {
                    HostEvent::PeerJoined(remote_id) => {
                        // Collaborative vertical slice grants editor role to authenticated joining peers
                        // while still enforcing D5 admission (size/entity/schema checks) in worlds-core.
                        session.grant_editor(&remote_id).await;
                        let slot = (1u8..(MAX_PEERS as u8))
                            .find(|s| !peer_slots.values().any(|existing| existing == s))
                            .unwrap_or(1);
                        peer_slots.insert(remote_id.clone(), slot);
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
                let peer_slot = if let Some(&slot) = peer_slots.get(&remote_id) {
                    slot
                } else {
                    let slot = (1u8..(MAX_PEERS as u8))
                        .find(|s| !peer_slots.values().any(|existing| existing == s))
                        .unwrap_or(1);
                    peer_slots.insert(remote_id, slot);
                    slot
                };
                let _ = event_tx.send(NetEvent::RemoteAvatar { peer_slot, packet });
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
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let endpoint = Endpoint::bind(presets::N0)
        .await
        .map_err(|e| anyhow!("bind iroh join endpoint: {e}"))?;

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
                if let Some(pkt) = *avatar_rx.borrow() {
                    if last_sent_tick != Some(pkt.tick) {
                        last_sent_tick = Some(pkt.tick);
                        let _ = session.send_avatar(&pkt);
                    }
                }
            }
            Ok((origin, packet)) = avatar_notifications.recv() => {
                let peer_slot = if origin == host_id {
                    0u8
                } else if let Some(&slot) = remote_slots.get(&origin) {
                    slot
                } else {
                    let slot = (1u8..(MAX_PEERS as u8))
                        .find(|s| !remote_slots.values().any(|existing| existing == s))
                        .unwrap_or(1);
                    remote_slots.insert(origin, slot);
                    slot
                };
                let _ = event_tx.send(NetEvent::RemoteAvatar { peer_slot, packet });
            }
        }
    }

    session.close().await;
    endpoint.close().await;
    Ok(())
}
