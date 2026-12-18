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
use iroh::{Endpoint, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use worlds_identity::crypto::rng::random_bytes;
use worlds_identity::crypto::zeroize_bytes;
use worlds_identity::key_log::{DeviceGrant, DevicePlatform, KeyStateLog};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};

use crate::crdt::WorldCrdt;
use crate::protocol::{AvatarDatagram, AvatarPacket, ALPN, MAX_PEERS};

const ROOT_KEY_REL_PATH: &str = "federated/root.key";
const DEVICE_KEY_FILE: &str = "identity.key";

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
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        set_owner_only(path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)?;
    }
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
    local_root_did: String,
    local_endpoint_id: String,
    event_rx: Mutex<std::sync::mpsc::Receiver<NetEvent>>,
    avatar_tx: watch::Sender<Option<AvatarPacket>>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl NetHandle {
    /// Spawns the networking session on a dedicated Tokio runtime thread using
    /// the default segregated state directory (`~/.linkpoint-worlds` or
    /// `LINKPOINT_WORLDS_STATE_DIR`).
    pub fn start(mode: NetMode) -> Self {
        Self::start_with_state_dir(mode, default_net_state_dir())
    }

    /// Spawns the networking session on a dedicated Tokio runtime thread,
    /// loading or creating the persistent Root DID and delegated device
    /// `iroh::SecretKey` inside `state_dir`.
    pub fn start_with_state_dir(mode: NetMode, state_dir: PathBuf) -> Self {
        let persistent_identity =
            PersistentNetIdentity::load_or_create(&state_dir, "linkpoint-worlds-bevy")
                .expect("load or create persistent federated device identity");
        let local_root_did = persistent_identity.root_did().to_string();
        let local_endpoint_id = persistent_identity.endpoint_id().to_string();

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
            let thread_identity = persistent_identity.clone();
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
                                    thread_identity,
                                    thread_crdt,
                                    event_tx.clone(),
                                    avatar_rx,
                                    shutdown_rx,
                                )
                                .await
                            }
                            NetMode::Join { ticket } => {
                                run_join(
                                    thread_identity,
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
            local_root_did,
            local_endpoint_id,
            event_rx: Mutex::new(event_rx),
            avatar_tx,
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

struct PeerChannels {
    crdt_tx: mpsc::UnboundedSender<Vec<u8>>,
    conn: Connection,
}

type PeerTable = Arc<Mutex<HashMap<u8, PeerChannels>>>;

async fn write_framed(send: &mut SendStream, payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).context("CRDT frame exceeds u32")?;
    send.write_u32(len).await?;
    send.write_all(payload).await?;
    Ok(())
}

async fn read_framed(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let len = recv.read_u32().await?;
    // Cap single frame at 16 MiB to guard against malformed streams.
    anyhow::ensure!(len <= 16 * 1024 * 1024, "CRDT frame too large: {len}");
    let mut buf = vec![0u8; len as usize];
    recv.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn run_host(
    identity: PersistentNetIdentity,
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(identity.device_secret_key())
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
    let (local_diff_tx, mut local_diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _sub = crdt.doc.subscribe_local_update(Box::new(move |diff| {
        let _ = local_diff_tx.send(diff.to_vec());
        true
    }));

    let peers_for_local_diffs = Arc::clone(&peers);
    let local_diff_task = tokio::spawn(async move {
        while let Some(diff) = local_diff_rx.recv().await {
            if let Ok(table) = peers_for_local_diffs.lock() {
                for peer in table.values() {
                    let _ = peer.crdt_tx.send(diff.clone());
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
    write_framed(&mut send, &snapshot).await?;

    let (crdt_tx, mut crdt_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    {
        let mut table = peers.lock().expect("peer table lock");
        table.insert(
            peer_slot,
            PeerChannels {
                crdt_tx,
                conn: conn.clone(),
            },
        );
    }

    let writer_task = tokio::spawn(async move {
        while let Some(diff) = crdt_rx.recv().await {
            if write_framed(&mut send, &diff).await.is_err() {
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
    while let Ok(diff) = read_framed(&mut recv).await {
        if let Err(err) = crdt.import_bytes(&diff) {
            eprintln!("[CRDT] failed importing diff from peer #{peer_slot}: {err}");
            continue;
        }
        let _ = event_tx.send(NetEvent::CrdtUpdated);
        if let Ok(table) = peers.lock() {
            for (&other_slot, other_peer) in table.iter() {
                if other_slot != peer_slot {
                    let _ = other_peer.crdt_tx.send(diff.clone());
                }
            }
        }
    }

    writer_task.abort();
    dgram_task.abort();
    Ok(())
}

async fn run_join(
    identity: PersistentNetIdentity,
    ticket_str: &str,
    crdt: WorldCrdt,
    event_tx: std::sync::mpsc::Sender<NetEvent>,
    avatar_rx: watch::Receiver<Option<AvatarPacket>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str.trim()).context("parse EndpointTicket")?;
    let join_secret = if ticket.endpoint_addr().id == identity.device_secret_key().public() {
        // Joining a host running with the same local state_dir on the same machine:
        // derive a deterministic persistent loopback device subkey so iroh does not
        // reject a self-EndpointId dial.
        let mut derived = identity.device_secret_key().to_bytes();
        for (i, b) in derived.iter_mut().enumerate() {
            *b ^= 0xA5u8.wrapping_add(i as u8);
        }
        SecretKey::from_bytes(&derived)
    } else {
        identity.device_secret_key()
    };
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(join_secret)
        .bind()
        .await
        .context("bind iroh join endpoint")?;

    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await
        .context("connect to host endpoint")?;

    let remote_id = conn.remote_id().to_string();
    println!("[NET] Connected to host: {remote_id}");
    let _ = event_tx.send(NetEvent::ConnectedToHost { remote_id });

    let (mut send, mut recv) = conn.open_bi().await.context("open reliable CRDT stream")?;

    // Send initial snapshot immediately so QUIC materializes the bidirectional stream
    // on the wire and wakes the host's `accept_bi()`.
    let initial_snapshot = crdt.export_snapshot()?;
    write_framed(&mut send, &initial_snapshot).await?;

    let (diff_tx, mut diff_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _sub = crdt.doc.subscribe_local_update(Box::new(move |diff| {
        let _ = diff_tx.send(diff.to_vec());
        true
    }));

    // Send local CRDT diffs reliably to host.
    let writer_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if write_framed(&mut send, &diff).await.is_err() {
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

    // Read host's initial LoroDoc snapshot and all subsequent CRDT diffs.
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            frame = read_framed(&mut recv) => {
                let Ok(bytes) = frame else {
                    break;
                };
                if let Err(err) = crdt.import_bytes(&bytes) {
                    eprintln!("[CRDT] failed importing update from host: {err}");
                    continue;
                }
                let _ = event_tx.send(NetEvent::CrdtUpdated);
            }
        }
    }

    writer_task.abort();
    avatar_send_task.abort();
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
}
