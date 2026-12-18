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
use std::time::Duration;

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
use crate::protocol::{AvatarDatagram, AvatarPacket, ALPN, MAX_PEERS};

/// Wire message tag for regular Loro snapshots / incremental CRDT diffs.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Wire message tag for host-signed checkpoint rollback snapshots.
pub const MSG_CHECKPOINT_RESTORE: u8 = 0x05;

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
    Hosting { ticket: String },
    ConnectedToHost { remote_id: String },
    PeerJoined { peer_slot: u8, remote_id: String },
    PeerLeft { peer_slot: u8 },
    CrdtUpdated,
    CheckpointRestored,
    RemoteAvatar { peer_slot: u8, packet: AvatarPacket },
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
    avatar_tx: watch::Sender<Option<AvatarPacket>>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread.
    pub fn start(mode: NetMode) -> Self {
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
        let (avatar_tx, avatar_rx) = watch::channel::<Option<AvatarPacket>>(None);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (restore_tx, restore_rx) = if matches!(mode, NetMode::Host { .. }) {
            let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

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
                                run_host(
                                    thread_crdt,
                                    event_tx.clone(),
                                    avatar_rx,
                                    restore_rx.expect("host restore rx"),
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
            world_path,
            is_host_or_offline,
            checkpoints,
            restore_tx,
            event_rx: Mutex::new(event_rx),
            avatar_tx,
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

async fn run_host(
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut restore_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let host_secret = SecretKey::generate();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(host_secret.clone())
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .context("bind iroh host endpoint")?;

    // Wait briefly for relay/address discovery, but proceed even in local/offline sandboxes.
    let _ = tokio::time::timeout(Duration::from_secs(2), endpoint.online()).await;

    let ticket = EndpointTicket::new(endpoint.addr()).to_string();
    println!("\n=== Linkpoint Worlds Host ===");
    println!(
        "Share this EndpointTicket with up to {} friends:\n\n{ticket}\n",
        MAX_PEERS - 1
    );
    let _ = event_tx.send(NetEvent::Hosting { ticket });

    let peers: PeerTable = Arc::new(Mutex::new(HashMap::new()));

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

    // Stream host's local 32-byte AvatarPacket at 20 Hz over unreliable datagrams to all peers.
    let peers_for_avatar = Arc::clone(&peers);
    let avatar_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut last_sent_tick = 0_u32;
        loop {
            interval.tick().await;
            let maybe_pkt = *avatar_rx.borrow();
            if let Some(pkt) = maybe_pkt {
                if pkt.tick != last_sent_tick {
                    last_sent_tick = pkt.tick;
                    let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
                    if let Ok(table) = peers_for_avatar.lock() {
                        for peer in table.values() {
                            let _ = peer.conn.send_datagram(bytes.clone());
                        }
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
                let _ = event_tx.send(NetEvent::PeerJoined { peer_slot, remote_id });

                let peer_crdt = crdt.clone();
                let peer_table = Arc::clone(&peers);
                let peer_event_tx = event_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_host_peer(
                        peer_slot,
                        conn,
                        peer_crdt,
                        Arc::clone(&peer_table),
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
    avatar_task.abort();
    endpoint.close().await;
    Ok(())
}

async fn handle_host_peer(
    peer_slot: u8,
    conn: Connection,
    crdt: WorldCrdt,
    peers: PeerTable,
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

    // Datagram receiver: read 32-byte AvatarPackets from this peer, emit to Bevy,
    // and relay to any other connected peers (3-8 peer sessions).
    let dgram_conn = conn.clone();
    let dgram_peers = Arc::clone(&peers);
    let dgram_event_tx = event_tx.clone();
    let dgram_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
                if pkt.tick >= last_tick {
                    last_tick = pkt.tick;
                    let _ = dgram_event_tx.send(NetEvent::RemoteAvatar {
                        peer_slot,
                        packet: pkt,
                    });
                    let relayed =
                        Bytes::copy_from_slice(&AvatarDatagram::encode_relayed(peer_slot, &pkt));
                    if let Ok(table) = dgram_peers.lock() {
                        for (&other_slot, other_peer) in table.iter() {
                            if other_slot != peer_slot {
                                let _ = other_peer.conn.send_datagram(relayed.clone());
                            }
                        }
                    }
                }
            }
        }
    });

    // Reliable stream reader: import incoming CRDT diffs and forward to other peers.
    // Non-host peers are NEVER permitted to submit MSG_CHECKPOINT_RESTORE.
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

async fn run_join(
    ticket_str: &str,
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str.trim()).context("parse EndpointTicket")?;
    let endpoint = Endpoint::bind(presets::N0)
        .await
        .context("bind iroh join endpoint")?;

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

    let mut diff_rx = crdt.subscribe_local_updates();

    // Send local CRDT diffs reliably to host.
    let writer_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if write_tagged_frame(&mut send, MSG_CRDT_DIFF, &diff)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // Stream local 32-byte AvatarPacket at 20 Hz over unreliable datagrams.
    let send_conn = conn.clone();
    let avatar_send_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut last_sent_tick = 0_u32;
        loop {
            interval.tick().await;
            let maybe_pkt = *avatar_rx.borrow();
            if let Some(pkt) = maybe_pkt {
                if pkt.tick != last_sent_tick {
                    last_sent_tick = pkt.tick;
                    let bytes = Bytes::copy_from_slice(&pkt.to_bytes());
                    let _ = send_conn.send_datagram(bytes);
                }
            }
        }
    });

    // Read unreliable avatar datagrams from host (slot 0) and relayed peers (slots 1..7).
    let recv_conn = conn.clone();
    let dgram_event_tx = event_tx.clone();
    let avatar_recv_task = tokio::spawn(async move {
        let mut last_ticks: HashMap<u8, u32> = HashMap::new();
        while let Ok(bytes) = recv_conn.read_datagram().await {
            let Some(decoded) = AvatarDatagram::decode(&bytes) else {
                continue;
            };
            let (peer_slot, packet) = match decoded {
                AvatarDatagram::Direct(pkt) => (0u8, pkt),
                AvatarDatagram::Relayed { peer_slot, packet } => (peer_slot, packet),
            };
            let entry = last_ticks.entry(peer_slot).or_insert(0);
            if packet.tick >= *entry {
                *entry = packet.tick;
                let _ = dgram_event_tx.send(NetEvent::RemoteAvatar { peer_slot, packet });
            }
        }
    });

    // Read host's initial LoroDoc snapshot, incremental diffs, and signed CheckpointRestore frames.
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
                    other => {
                        eprintln!("[NET] ignoring unknown frame tag 0x{other:02x} from host");
                    }
                }
            }
        }
    }

    writer_task.abort();
    avatar_send_task.abort();
    avatar_recv_task.abort();
    endpoint.close().await;
    Ok(())
}
