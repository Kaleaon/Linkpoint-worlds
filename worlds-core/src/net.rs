//! iroh transport: host/join by ticket, CRDT snapshot+diff over a reliable
//! bidirectional stream, avatar packets over unreliable datagrams.
//! Admission is enforced host-side on every inbound diff, attributed to the
//! authenticated endpoint key of the connection (ARCHITECTURE §3.1).

use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::collections::HashMap;

use iroh::endpoint::{presets, Connection, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, Mutex};

use crate::chat::{
    decode_chat_delivery, decode_chat_request, encode_chat_delivery, encode_chat_request,
    within_chat_range, ChatChannel, ChatMessage, ChatRateLimiter, CHAT_INBOX_CAPACITY,
    STATUS_CHAT_INVALID, STATUS_CHAT_RATE_LIMITED, STATUS_CHAT_RECIPIENT_NOT_FOUND,
};
use crate::packet::{flags, is_newer_tick, AvatarPacket};
use crate::safety::PeerSafetyStore;
use crate::session::WorldSession;
use crate::world_doc::WorldDoc;

/// Bounded capacity of the remote avatar pose stream. Slow consumers drop older
/// poses rather than blocking network receive or growing memory unboundedly.
pub const AVATAR_CHANNEL_CAPACITY: usize = 256;

pub const ALPN: &[u8] = b"linkpoint-worlds/1";

const TAG_SNAPSHOT: u8 = 0x01;
const TAG_DIFF: u8 = 0x02;
const TAG_STATUS: u8 = 0x03;
/// Joiner -> host, first frame: encoded Loro version vector. Host answers
/// TAG_DELTA when it can diff against it, TAG_SNAPSHOT otherwise
/// (version-vector exchange salvaged from Stitch `sync`, D11).
const TAG_VV: u8 = 0x04;
const TAG_DELTA: u8 = 0x05;
/// Host -> joiner, empty first frame: makes the host-opened QUIC stream
/// visible so the joiner can answer with TAG_VV (a stream with no data
/// is invisible to the peer; waiting for VV first would deadlock).
const TAG_HELLO: u8 = 0x06;
/// Joiner -> host: display name (UTF-8). Host records it in the profile
/// map keyed by the connection's authenticated id and fans out
/// `origin\nname` to the other peers; a name is never self-keyed.
const TAG_PROFILE: u8 = 0x07;
/// Bidirectional ephemeral in-world text chat (`docs/SUBSYSTEM-SPECS.md` §1.4).
/// Never written to `WorldDoc` CRDT; host stamps `conn.remote_id()` and UTC
/// `timestamp_ms`, enforces sanitization/length/rate limits, and filters by
/// channel distance or unicast DM recipient.
pub const TAG_CHAT: u8 = crate::chat::TAG_CHAT;

/// Default bound on concurrently hosted peers (B2 host loop).
pub const MAX_PEERS: usize = 16;

/// Relayed avatar datagram: 32 B origin endpoint id (stamped by the host
/// from the sender's authenticated connection, never trusted from the
/// payload — D5) + the 48 B avatar packet.
pub const RELAYED_DATAGRAM_LEN: usize = 32 + crate::packet::AVATAR_PACKET_LEN;

pub fn encode_relayed(origin: &EndpointId, pkt: &AvatarPacket) -> Vec<u8> {
    let mut buf = Vec::with_capacity(RELAYED_DATAGRAM_LEN);
    buf.extend_from_slice(origin.as_bytes());
    buf.extend_from_slice(&pkt.encode());
    buf
}

pub fn decode_relayed(buf: &[u8]) -> Option<(String, AvatarPacket)> {
    if buf.len() != RELAYED_DATAGRAM_LEN {
        return None;
    }
    let origin = EndpointId::from_bytes(buf[..32].try_into().ok()?).ok()?;
    let pkt = AvatarPacket::decode(&buf[32..])?;
    Some((origin.to_string(), pkt))
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub async fn bind_host() -> Result<Endpoint, BoxError> {
    bind_host_with_key(None).await
}

/// Host bind with a persistent identity key (B2): the endpoint id — and
/// therefore world ownership and tickets — survives restarts.
pub async fn bind_host_with_key(secret: Option<SecretKey>) -> Result<Endpoint, BoxError> {
    let mut builder = Endpoint::builder(presets::N0).alpns(vec![ALPN.to_vec()]);
    if let Some(secret) = secret {
        builder = builder.secret_key(secret);
    }
    let ep = builder.bind().await?;
    ep.online().await;
    Ok(ep)
}

/// Bind without relays/discovery for localhost proofs: the ticket carries
/// direct addresses, so two processes on one machine connect peer-to-peer
/// with no external service involved.
pub async fn bind_local() -> Result<Endpoint, BoxError> {
    bind_local_port(18806, None).await
}

pub async fn bind_local_with_key(secret: Option<SecretKey>) -> Result<Endpoint, BoxError> {
    bind_local_port(18806, secret).await
}

/// Local joiner bind: fixed port 18807 (PORTS.md), so a host and a
/// joiner can run on one machine without colliding on 18806.
pub async fn bind_local_join_with_key(secret: Option<SecretKey>) -> Result<Endpoint, BoxError> {
    bind_local_port(18807, secret).await
}

async fn bind_local_port(port: u16, secret: Option<SecretKey>) -> Result<Endpoint, BoxError> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        // Fixed localhost port (family rule: Track B = 18806) so the ticket
        // carries a concrete direct address; an unspecified bind with no
        // discovery/relay would leave the ticket undialable.
        .bind_addr((std::net::Ipv4Addr::LOCALHOST, port))?;
    if let Some(secret) = secret {
        builder = builder.secret_key(secret);
    }
    let ep = builder.bind().await?;
    Ok(ep)
}

/// Bind relay-only (no direct IP transports): used by the localhost proof,
/// where this VM blocks direct UDP but allows TCP to a local relay on the
/// fixed Track B port 18806. Also the shape for relay-only deployments.
/// `ca_tls` pins trust roots for self-signed local relays (tests); `None`
/// uses the platform roots for public relays.
pub async fn bind_relay(
    relay_map: iroh::RelayMap,
    ca_tls: Option<iroh_relay::tls::CaTlsConfig>,
) -> Result<Endpoint, BoxError> {
    bind_relay_with_key(relay_map, ca_tls, None).await
}

pub async fn bind_relay_with_key(
    relay_map: iroh::RelayMap,
    ca_tls: Option<iroh_relay::tls::CaTlsConfig>,
    secret: Option<SecretKey>,
) -> Result<Endpoint, BoxError> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Custom(relay_map))
        .clear_ip_transports();
    if let Some(secret) = secret {
        builder = builder.secret_key(secret);
    }
    if let Some(ca) = ca_tls {
        builder = builder.ca_tls_config(ca);
    }
    let ep = builder.bind().await?;
    // Bounded: a relay that never answers must not hang the caller forever.
    let _ = tokio::time::timeout(Duration::from_secs(10), ep.online()).await;
    Ok(ep)
}

pub fn ticket_for(endpoint: &Endpoint) -> String {
    EndpointTicket::new(endpoint.addr()).to_string()
}

async fn write_frame(
    send: &mut iroh::endpoint::SendStream,
    tag: u8,
    payload: &[u8],
) -> Result<(), BoxError> {
    send.write_u8(tag).await?;
    send.write_u32(payload.len() as u32).await?;
    send.write_all(payload).await?;
    Ok(())
}

async fn read_frame(recv: &mut iroh::endpoint::RecvStream) -> Result<(u8, Vec<u8>), BoxError> {
    let tag = recv.read_u8().await?;
    let len = recv.read_u32().await? as usize;
    if len > crate::world_doc::MAX_DIFF_BYTES * 8 {
        return Err(format!("frame too large: {len}").into());
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok((tag, buf))
}

#[derive(Debug, Default)]
pub struct HostReport {
    pub peer: String,
    pub diff_status: String,
    pub datagrams_received: usize,
    pub last_tick: u32,
}

/// Accept one peer, serve the world snapshot, then process one inbound diff
/// through admission and collect avatar datagrams. Bounded so CLI/test runs
/// terminate: waits at most `window` for the diff + datagrams.
pub async fn host_once(
    endpoint: &Endpoint,
    world: Arc<Mutex<WorldDoc>>,
    window: Duration,
) -> Result<HostReport, BoxError> {
    let incoming = endpoint.accept().await.ok_or("endpoint closed")?;
    let conn: Connection = incoming.await?;
    let peer = conn.remote_id().to_string();
    // Host opens the stream: a QUIC bi-stream is invisible to the peer
    // until data flows, so joiner-open + host-accept deadlocks on snapshot.
    let (mut send, mut recv) = conn.open_bi().await?;

    write_frame(&mut send, TAG_HELLO, &[]).await?;
    // Read the joiner's version vector (bounded wait; a peer that sends
    // nothing gets a snapshot, never a hang).
    let peer_vv = match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv)).await {
        Ok(Ok((TAG_VV, bytes))) => Some(bytes),
        _ => None,
    };
    {
        let w = world.lock().await;
        match peer_vv.as_deref().and_then(|vv| w.export_updates_since(vv)) {
            Some(delta) => write_frame(&mut send, TAG_DELTA, &delta).await?,
            None => write_frame(&mut send, TAG_SNAPSHOT, &w.export_snapshot()).await?,
        }
    }

    // Collect datagrams concurrently while waiting for the diff frame.
    let dgram_conn = conn.clone();
    let dgrams = tokio::spawn(async move {
        let mut count = 0usize;
        let mut last_tick: Option<u32> = None;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                if is_newer_tick(last_tick, pkt.tick) {
                    count += 1;
                    last_tick = Some(pkt.tick);
                }
            }
        }
        (count, last_tick.unwrap_or(0))
    });

    let mut report = HostReport {
        peer: peer.clone(),
        ..Default::default()
    };
    match tokio::time::timeout(window, read_frame(&mut recv)).await {
        Ok(Ok((TAG_DIFF, bytes))) => {
            let w = world.lock().await;
            report.diff_status = match w.import_diff(&peer, &bytes) {
                Ok(()) => "accepted".to_string(),
                Err(e) => e.to_string(),
            };
            write_frame(&mut send, TAG_STATUS, report.diff_status.as_bytes()).await?;
        }
        Ok(Ok((tag, _))) => {
            report.diff_status = format!("unexpected frame tag {tag}");
        }
        Ok(Err(e)) => {
            report.diff_status = format!("stream error: {e}");
        }
        Err(_) => {
            report.diff_status = "no diff within window".to_string();
        }
    }
    let _ = send.finish();
    // Give datagrams a brief tail, then close so the collector ends.
    tokio::time::sleep(Duration::from_millis(300)).await;
    conn.close(0u32.into(), b"done");
    if let Ok(Ok((count, last))) = tokio::time::timeout(Duration::from_secs(2), dgrams).await {
        report.datagrams_received = count;
        report.last_tick = last;
    }
    Ok(report)
}

#[derive(Debug, Default)]
pub struct JoinReport {
    pub host: String,
    pub snapshot_entities: usize,
    /// True when the host answered with a version-vector delta.
    pub delta: bool,
    pub diff_status: String,
    pub datagrams_sent: usize,
}

/// Join by ticket: import the host snapshot as guest, stream avatar
/// datagrams at 30 Hz, optionally attempt one CRDT edit diff and report the
/// host's admission verdict.
pub async fn join_once(
    ticket: &str,
    local: bool,
    edit_diff: Option<Vec<u8>>,
) -> Result<JoinReport, BoxError> {
    let ticket = EndpointTicket::from_str(ticket)?;
    let endpoint = if local {
        bind_local_port(18807, None).await?
    } else {
        Endpoint::bind(presets::N0).await?
    };
    join_with_endpoint(&endpoint, &ticket.to_string(), edit_diff).await
}

/// Join using a caller-provided endpoint (relay-only proof, shells with
/// their own endpoint lifecycle).
pub async fn join_with_endpoint(
    endpoint: &Endpoint,
    ticket: &str,
    edit_diff: Option<Vec<u8>>,
) -> Result<JoinReport, BoxError> {
    let ticket = EndpointTicket::from_str(ticket)?;
    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await?;
    let host = conn.remote_id().to_string();
    let (mut send, mut recv) = conn.accept_bi().await?;

    // Fresh guest doc: its (empty) version vector tells the host to send
    // a snapshot. A persisted doc (B2 identity/world cache) sends its
    // real vector here and receives only the delta.
    let guest = WorldDoc::from_doc(loro::LoroDoc::new());
    let (tag, _) = read_frame(&mut recv).await?;
    if tag != TAG_HELLO {
        return Err(format!("expected hello frame, got tag {tag}").into());
    }
    write_frame(&mut send, TAG_VV, &guest.version_vector()).await?;
    let (tag, snapshot) = read_frame(&mut recv).await?;
    if tag != TAG_SNAPSHOT && tag != TAG_DELTA {
        return Err(format!("expected snapshot/delta frame, got tag {tag}").into());
    }
    let delta = tag == TAG_DELTA;
    guest.import_snapshot_as_guest(&snapshot)?;
    let snapshot_entities = guest.scene_entity_count();

    // 30 Hz avatar datagrams for ~1 s.
    let mut sent = 0usize;
    for tick in 1..=30u32 {
        let angle = tick as f32 * 0.05;
        let pkt = AvatarPacket {
            pos: [angle.cos() * 64.0, angle.sin() * 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 6.0, 0.0],
            tick,
            flags: flags::GROUNDED,
        };
        if conn
            .send_datagram(bytes::Bytes::copy_from_slice(&pkt.encode()))
            .is_ok()
        {
            sent += 1;
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }

    let mut diff_status = "no edit attempted".to_string();
    if let Some(diff) = edit_diff {
        write_frame(&mut send, TAG_DIFF, &diff).await?;
        match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv)).await {
            Ok(Ok((TAG_STATUS, bytes))) => {
                diff_status = String::from_utf8_lossy(&bytes).to_string();
            }
            Ok(Ok((tag, _))) => diff_status = format!("unexpected frame tag {tag}"),
            Ok(Err(e)) => diff_status = format!("stream error: {e}"),
            Err(_) => diff_status = "no verdict within window".to_string(),
        }
    }
    let _ = send.finish();
    conn.close(0u32.into(), b"done");
    Ok(JoinReport {
        host,
        snapshot_entities,
        delta,
        diff_status,
        datagrams_sent: sent,
    })
}

// ---- B2: multi-peer host loop + long-lived peer session ----

type OnWorldChanged = Arc<dyn Fn(&WorldDoc) + Send + Sync>;

struct PeerHandle {
    endpoint_id: EndpointId,
    conn: Connection,
    send: Arc<Mutex<SendStream>>,
    last_pos: Option<[f32; 3]>,
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct HostState {
    world: Arc<Mutex<WorldDoc>>,
    peers: Mutex<HashMap<String, PeerHandle>>,
    max_peers: usize,
    on_change: Option<OnWorldChanged>,
}

impl HostState {
    /// Send a frame to every peer except `except` (fan-out of admitted
    /// diffs and profile announcements).
    async fn fan_out(&self, except: &str, tag: u8, payload: &[u8]) {
        let targets: Vec<Arc<Mutex<SendStream>>> = {
            let peers = self.peers.lock().await;
            peers
                .iter()
                .filter(|(id, _)| id.as_str() != except)
                .map(|(_, h)| h.send.clone())
                .collect()
        };
        for send in targets {
            let mut send = send.lock().await;
            let _ = write_frame(&mut send, tag, payload).await;
        }
    }

    /// Relay an avatar datagram to every peer except its sender, stamped
    /// with the sender's authenticated endpoint id.
    async fn relay_datagram(&self, origin: &EndpointId, pkt: &AvatarPacket) {
        let origin_id = origin.to_string();
        let targets: Vec<Connection> = {
            let mut peers = self.peers.lock().await;
            if let Some(sender_handle) = peers.get_mut(&origin_id) {
                sender_handle.last_pos = Some(pkt.pos);
            }
            peers
                .iter()
                .filter(|(id, _)| id.as_str() != origin_id)
                .map(|(_, h)| h.conn.clone())
                .collect()
        };
        let bytes = bytes::Bytes::from(encode_relayed(origin, pkt));
        for conn in targets {
            let _ = conn.send_datagram(bytes.clone());
        }
    }

    /// Route an authenticated `TAG_CHAT` message to either proximity peers within range
    /// (`Whisper`, `Say`, `Shout`) or strictly to the target recipient + sender echo (`DirectMessage`).
    /// Returns `Err(status_message)` when a DM recipient is not connected.
    async fn route_chat(&self, msg: &ChatMessage) -> Result<(), &'static str> {
        let Ok(encoded) = encode_chat_delivery(msg) else {
            return Err(STATUS_CHAT_INVALID);
        };
        let sender_key = msg.sender.to_string();

        let targets: Vec<Arc<Mutex<SendStream>>> = match msg.channel {
            ChatChannel::DirectMessage => {
                let Some(recipient_id) = msg.recipient else {
                    return Err(STATUS_CHAT_INVALID);
                };
                let recipient_key = recipient_id.to_string();
                let peers = self.peers.lock().await;
                let Some(recipient_handle) = peers.get(&recipient_key) else {
                    return Err(STATUS_CHAT_RECIPIENT_NOT_FOUND);
                };
                let mut list = vec![recipient_handle.send.clone()];
                if recipient_id != msg.sender {
                    if let Some(sender_handle) = peers.get(&sender_key) {
                        list.push(sender_handle.send.clone());
                    }
                }
                list
            }
            ChatChannel::Whisper | ChatChannel::Say | ChatChannel::Shout => {
                let peers = self.peers.lock().await;
                let sender_pos = peers.get(&sender_key).and_then(|h| h.last_pos);
                peers
                    .iter()
                    .filter(|(id, h)| {
                        id.as_str() != sender_key
                            && h.endpoint_id != msg.sender
                            && within_chat_range(msg.channel, sender_pos, h.last_pos)
                    })
                    .map(|(_, h)| h.send.clone())
                    .collect()
            }
        };

        for send in targets {
            let mut send = send.lock().await;
            let _ = write_frame(&mut send, TAG_CHAT, &encoded).await;
        }
        Ok(())
    }
}

/// Long-lived multi-peer host (B2): accepts up to `max_peers` concurrent
/// joiners, enforces admission per sender on every diff, fans admitted
/// diffs out to the other peers, and relays avatar datagrams with the
/// origin stamped from the authenticated connection.
pub struct HostSession {
    endpoint: Endpoint,
    state: Arc<HostState>,
    task: tokio::task::JoinHandle<()>,
}

impl HostSession {
    pub fn start(
        endpoint: Endpoint,
        world: Arc<Mutex<WorldDoc>>,
        max_peers: usize,
        on_change: Option<OnWorldChanged>,
    ) -> Self {
        let state = Arc::new(HostState {
            world,
            peers: Mutex::new(HashMap::new()),
            max_peers,
            on_change,
        });
        let accept_ep = endpoint.clone();
        let accept_state = state.clone();
        let task = tokio::spawn(async move {
            while let Some(incoming) = accept_ep.accept().await {
                let state = accept_state.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        handle_peer(conn, state).await;
                    }
                });
            }
        });
        Self {
            endpoint,
            state,
            task,
        }
    }

    pub fn ticket(&self) -> String {
        ticket_for(&self.endpoint)
    }

    pub async fn peer_count(&self) -> usize {
        self.state.peers.lock().await.len()
    }

    pub async fn shutdown(self) {
        self.endpoint.close().await;
        let _ = self.task.await;
    }
}

async fn handle_peer(conn: Connection, state: Arc<HostState>) {
    let peer_id = conn.remote_id();
    let peer = peer_id.to_string();
    if state.peers.lock().await.len() >= state.max_peers {
        conn.close(1u32.into(), b"world full");
        return;
    }
    let Ok((mut send, mut recv)) = conn.open_bi().await else {
        return;
    };
    if write_frame(&mut send, TAG_HELLO, &[]).await.is_err() {
        return;
    }
    let peer_vv = match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv)).await {
        Ok(Ok((TAG_VV, bytes))) => Some(bytes),
        _ => None,
    };
    {
        let w = state.world.lock().await;
        let (tag, payload) = match peer_vv.as_deref().and_then(|vv| w.export_updates_since(vv)) {
            Some(delta) => (TAG_DELTA, delta),
            None => (TAG_SNAPSHOT, w.export_snapshot()),
        };
        if write_frame(&mut send, tag, &payload).await.is_err() {
            return;
        }
    }
    let send = Arc::new(Mutex::new(send));
    state.peers.lock().await.insert(
        peer.clone(),
        PeerHandle {
            endpoint_id: peer_id,
            conn: conn.clone(),
            send: send.clone(),
            last_pos: None,
        },
    );

    // Avatar datagrams: validate finite/quaternion norm and monotonic tick,
    // then relay origin-stamped from the authenticated connection.
    let dgram_state = state.clone();
    let dgram_conn = conn.clone();
    let dgrams = tokio::spawn(async move {
        let mut last_tick: Option<u32> = None;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                if is_newer_tick(last_tick, pkt.tick) {
                    last_tick = Some(pkt.tick);
                    dgram_state.relay_datagram(&peer_id, &pkt).await;
                }
            }
        }
    });

    let mut chat_rate_limiter = ChatRateLimiter::new(Instant::now());

    // Frame loop until the peer leaves or the stream breaks.
    while let Ok((tag, payload)) = read_frame(&mut recv).await {
        match tag {
            TAG_DIFF => {
                let status = {
                    let w = state.world.lock().await;
                    match w.import_diff(&peer, &payload) {
                        Ok(()) => {
                            if let Some(on_change) = &state.on_change {
                                on_change(&w);
                            }
                            "accepted".to_string()
                        }
                        Err(e) => e.to_string(),
                    }
                };
                let accepted = status == "accepted";
                {
                    let mut s = send.lock().await;
                    let _ = write_frame(&mut s, TAG_STATUS, status.as_bytes()).await;
                }
                if accepted {
                    state.fan_out(&peer, TAG_DIFF, &payload).await;
                }
            }
            TAG_PROFILE => {
                if let Ok(name) = std::str::from_utf8(&payload) {
                    let name = name.trim();
                    if !name.is_empty() && name.len() <= 128 {
                        {
                            let w = state.world.lock().await;
                            w.set_profile_name(&peer, name);
                            if let Some(on_change) = &state.on_change {
                                on_change(&w);
                            }
                        }
                        let announcement = format!("{peer}\n{name}");
                        state
                            .fan_out(&peer, TAG_PROFILE, announcement.as_bytes())
                            .await;
                    }
                }
            }
            TAG_CHAT => {
                let req = match decode_chat_request(&payload) {
                    Ok(req) => req,
                    Err(_) => {
                        let mut s = send.lock().await;
                        let _ =
                            write_frame(&mut s, TAG_STATUS, STATUS_CHAT_INVALID.as_bytes()).await;
                        continue;
                    }
                };
                if !chat_rate_limiter.try_acquire(Instant::now()) {
                    let mut s = send.lock().await;
                    let _ =
                        write_frame(&mut s, TAG_STATUS, STATUS_CHAT_RATE_LIMITED.as_bytes()).await;
                    continue;
                }
                let delivery = ChatMessage {
                    channel: req.channel,
                    sender: peer_id,
                    recipient: req.recipient,
                    timestamp_ms: now_utc_ms(),
                    text: req.body,
                };
                if let Err(err_status) = state.route_chat(&delivery).await {
                    let mut s = send.lock().await;
                    let _ = write_frame(&mut s, TAG_STATUS, err_status.as_bytes()).await;
                }
            }
            _ => break,
        }
    }
    state.peers.lock().await.remove(&peer);
    dgrams.abort();
    conn.close(0u32.into(), b"bye");
}

/// Long-lived joiner session (B2): holds the (possibly persisted) world
/// document, applies host-fanned diffs as they arrive, and exchanges
/// avatar datagrams. Rejoining with a persisted document syncs by
/// version-vector delta (`delta == true`, `initial_bytes` is the delta
/// size) instead of a full snapshot.
pub struct PeerSession {
    pub host: String,
    pub delta: bool,
    pub initial_bytes: usize,
    pub snapshot_entities: usize,
    pub doc: Arc<Mutex<WorldDoc>>,
    world_session: Arc<WorldSession>,
    conn: Connection,
    send: Arc<Mutex<SendStream>>,
    status_rx: Mutex<mpsc::Receiver<String>>,
    chat_tx: broadcast::Sender<ChatMessage>,
    chat_rx: Mutex<broadcast::Receiver<ChatMessage>>,
    avatar_tx: broadcast::Sender<(String, AvatarPacket)>,
    avatar_rx: Mutex<broadcast::Receiver<(String, AvatarPacket)>>,
}

impl PeerSession {
    pub async fn join(
        endpoint: &Endpoint,
        ticket: &str,
        doc: WorldDoc,
        display_name: Option<&str>,
    ) -> Result<Self, BoxError> {
        Self::join_with_safety(endpoint, ticket, doc, display_name, None).await
    }

    /// Join a hosted world with an optional local [`PeerSafetyStore`].
    /// When provided, relayed avatar datagrams from locally blocked peers
    /// are dropped at ingress before reaching the session consumer.
    pub async fn join_with_safety(
        endpoint: &Endpoint,
        ticket: &str,
        doc: WorldDoc,
        display_name: Option<&str>,
        safety: Option<Arc<crate::safety::PeerSafetyStore>>,
    ) -> Result<Self, BoxError> {
        let ticket = EndpointTicket::from_str(ticket)?;
        let conn = endpoint
            .connect(ticket.endpoint_addr().clone(), ALPN)
            .await?;
        let host = conn.remote_id().to_string();
        let (mut send, mut recv) = conn.accept_bi().await?;
        let (tag, _) = read_frame(&mut recv).await?;
        if tag != TAG_HELLO {
            return Err(format!("expected hello frame, got tag {tag}").into());
        }
        write_frame(&mut send, TAG_VV, &doc.version_vector()).await?;
        let (tag, initial) = read_frame(&mut recv).await?;
        if tag != TAG_SNAPSHOT && tag != TAG_DELTA {
            return Err(format!("expected snapshot/delta frame, got tag {tag}").into());
        }
        let delta = tag == TAG_DELTA;
        let initial_bytes = initial.len();
        doc.import_snapshot_as_guest(&initial)?;
        let snapshot_entities = doc.scene_entity_count();
        // Re-wrap so owner reflects the imported document.
        let shared_world = Arc::new(WorldDoc::from_doc(doc.doc().clone()));
        let safety_store = safety
            .clone()
            .unwrap_or_else(|| Arc::new(PeerSafetyStore::new()));
        let world_session = Arc::new(WorldSession::new(shared_world, safety_store));
        let doc = Arc::new(Mutex::new(WorldDoc::from_doc(doc.doc().clone())));
        if let Some(name) = display_name {
            write_frame(&mut send, TAG_PROFILE, name.as_bytes()).await?;
        }
        let send = Arc::new(Mutex::new(send));

        let (status_tx, status_rx) = mpsc::channel::<String>(32);
        let (chat_tx, chat_rx) = broadcast::channel::<ChatMessage>(CHAT_INBOX_CAPACITY);
        let reader_doc = doc.clone();
        let reader_session = world_session.clone();
        let reader_chat_tx = chat_tx.clone();
        tokio::spawn(async move {
            while let Ok((tag, payload)) = read_frame(&mut recv).await {
                match tag {
                    // Host already ran admission on the sender; guests
                    // apply admitted state, they do not re-adjudicate it.
                    TAG_DIFF => {
                        let d = reader_doc.lock().await;
                        let _ = d.import_snapshot_as_guest(&payload);
                    }
                    TAG_STATUS => {
                        let _ = status_tx
                            .send(String::from_utf8_lossy(&payload).to_string())
                            .await;
                    }
                    TAG_PROFILE => {
                        if let Ok(text) = std::str::from_utf8(&payload) {
                            if let Some((origin, name)) = text.split_once('\n') {
                                let d = reader_doc.lock().await;
                                d.set_profile_name(origin, name);
                            }
                        }
                    }
                    TAG_CHAT => {
                        if let Ok(msg) = decode_chat_delivery(&payload) {
                            if reader_session.ingest_chat_message(msg.clone()) {
                                let _ = reader_chat_tx.send(msg);
                            }
                        }
                    }
                    _ => break,
                }
            }
        });

        let (avatar_tx, avatar_rx) =
            broadcast::channel::<(String, AvatarPacket)>(AVATAR_CHANNEL_CAPACITY);
        let dgram_tx = avatar_tx.clone();
        let dgram_conn = conn.clone();
        tokio::spawn(async move {
            let mut last_ticks: HashMap<String, u32> = HashMap::new();
            while let Ok(bytes) = dgram_conn.read_datagram().await {
                if let Some((origin, pkt)) = decode_relayed(&bytes) {
                    if let Some(store) = &safety {
                        if store.is_blocked_key_str(&origin) {
                            continue;
                        }
                    }
                    let prev = last_ticks.get(&origin).copied();
                    if is_newer_tick(prev, pkt.tick) {
                        last_ticks.insert(origin.clone(), pkt.tick);
                        // Bounded broadcast never blocks; slow consumers lag and drop oldest poses.
                        let _ = dgram_tx.send((origin, pkt));
                    }
                }
            }
        });

        Ok(Self {
            host,
            delta,
            initial_bytes,
            snapshot_entities,
            doc,
            world_session,
            conn,
            send,
            status_rx: Mutex::new(status_rx),
            chat_tx,
            chat_rx: Mutex::new(chat_rx),
            avatar_tx,
            avatar_rx: Mutex::new(avatar_rx),
        })
    }

    /// Access the client-side [`WorldSession`] coordinating `PeerSafetyStore` filtering
    /// and the bounded 256-entry chat inbox.
    pub fn world_session(&self) -> &Arc<WorldSession> {
        &self.world_session
    }

    /// Sends an ephemeral `TAG_CHAT` message over the reliable QUIC stream.
    ///
    /// For [`ChatChannel::DirectMessage`], `recipient` must be `Some(target_endpoint_id)`.
    /// For proximity channels (`Whisper`, `Say`, `Shout`), `recipient` must be `None`.
    pub async fn send_chat(
        &self,
        channel: ChatChannel,
        recipient: Option<EndpointId>,
        body: &str,
    ) -> Result<(), BoxError> {
        let payload = encode_chat_request(channel, recipient, body)?;
        self.send_raw_chat_frame(&payload).await
    }

    /// Sends a raw `TAG_CHAT` payload frame (useful for testing host validation/rejection).
    pub async fn send_raw_chat_frame(&self, payload: &[u8]) -> Result<(), BoxError> {
        let mut send = self.send.lock().await;
        write_frame(&mut send, TAG_CHAT, payload).await?;
        Ok(())
    }

    /// Non-blocking drain of all accepted `TAG_CHAT` messages from `WorldSession`.
    /// Messages from muted or blocked senders are already dropped at ingress.
    pub fn drain_chat(&self) -> Vec<ChatMessage> {
        self.world_session.drain_chat_messages()
    }

    /// Subscribe to the bounded async stream of accepted `TAG_CHAT` messages.
    pub fn subscribe_chat(&self) -> broadcast::Receiver<ChatMessage> {
        self.chat_tx.subscribe()
    }

    /// Waits up to `window` for the next accepted `TAG_CHAT` message.
    pub async fn recv_chat(&self, window: Duration) -> Option<ChatMessage> {
        let mut rx = self.chat_rx.lock().await;
        let deadline = tokio::time::Instant::now() + window;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(msg)) => return Some(msg),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return None,
            }
        }
    }

    /// Waits up to `window` for a host `TAG_STATUS` frame (for example, chat validation
    /// or rate-limit rejection errors).
    pub async fn recv_status(&self, window: Duration) -> Option<String> {
        let mut rx = self.status_rx.lock().await;
        match tokio::time::timeout(window, rx.recv()).await {
            Ok(Some(status)) => Some(status),
            _ => None,
        }
    }

    /// Send a CRDT diff for host admission; returns the host's verdict.
    pub async fn send_diff(&self, diff: &[u8]) -> Result<String, BoxError> {
        {
            let mut send = self.send.lock().await;
            write_frame(&mut send, TAG_DIFF, diff).await?;
        }
        let mut rx = self.status_rx.lock().await;
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(status)) => Ok(status),
            _ => Err("no admission verdict within window".into()),
        }
    }

    pub fn send_avatar(&self, pkt: &AvatarPacket) -> Result<(), BoxError> {
        self.conn
            .send_datagram(bytes::Bytes::copy_from_slice(&pkt.encode()))?;
        Ok(())
    }

    /// Subscribe to the bounded async stream of decoded, tick-ordered remote avatar poses.
    /// Slow subscribers drop older poses (`RecvError::Lagged`) rather than growing memory.
    pub fn subscribe_avatars(&self) -> broadcast::Receiver<(String, AvatarPacket)> {
        self.avatar_tx.subscribe()
    }

    /// Next relayed avatar datagram: (origin endpoint id, packet). The
    /// origin was stamped by the host from the sender's connection.
    /// If the consumer lagged behind the bounded channel, skips dropped older poses
    /// and returns the freshest available pose.
    pub async fn recv_avatar(&self, window: Duration) -> Option<(String, AvatarPacket)> {
        let mut rx = self.avatar_rx.lock().await;
        let deadline = tokio::time::Instant::now() + window;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(pose)) => return Some(pose),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return None,
            }
        }
    }

    pub async fn close(self) {
        {
            let mut send = self.send.lock().await;
            let _ = send.finish();
        }
        self.conn.close(0u32.into(), b"done");
    }
}
