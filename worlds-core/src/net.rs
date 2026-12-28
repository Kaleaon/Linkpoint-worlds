//! iroh transport: host/join by ticket, CRDT snapshot+diff over a reliable
//! bidirectional stream, avatar packets over unreliable datagrams.
//! Admission is enforced host-side on every inbound diff, attributed to the
//! authenticated endpoint key of the connection (ARCHITECTURE §3.1).

use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::collections::{HashMap, HashSet};
use std::fmt;

use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey, Signature};
use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, watch, Mutex};

use crate::chat::{
    decode_chat_delivery, decode_chat_request, encode_chat_delivery, encode_chat_request,
    sanitize_chat_body, within_chat_range, ChatChannel, ChatMessage, ChatRateLimiter,
    CHAT_INBOX_CAPACITY, STATUS_CHAT_INVALID, STATUS_CHAT_RATE_LIMITED,
    STATUS_CHAT_RECIPIENT_NOT_FOUND,
};
#[cfg(feature = "extras")]
use crate::envelope::{DiffKind, SignedDiffEnvelope};
use crate::packet::{flags, is_newer_tick, AvatarPacket};
use crate::safety::PeerSafetyStore;
#[cfg(feature = "gossip")]
use crate::session::WorldSession;
#[cfg(feature = "extras")]
use crate::voice::{within_voice_range, VoiceConfig, VoiceDatagram};
#[cfg(feature = "extras")]
use crate::world::TopicId;
#[cfg(not(feature = "extras"))]
pub type TopicId = [u8; 32];
use crate::world_doc::WorldDoc;

pub const MIN_MAX_PEERS: usize = 1;
pub const MAX_MAX_PEERS: usize = 64;
pub const DEFAULT_MAX_PEERS: usize = 16;

/// Instance access privacy tier (VRChat-aligned hosting privacy controls).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstancePrivacy {
    Public,
    FriendsPlus,
    Friends,
    #[default]
    InviteOnly,
}

impl InstancePrivacy {
    pub fn as_str(&self) -> &'static str {
        match self {
            InstancePrivacy::Public => "public",
            InstancePrivacy::FriendsPlus => "friends_plus",
            InstancePrivacy::Friends => "friends",
            InstancePrivacy::InviteOnly => "invite_only",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            InstancePrivacy::Public => "Public",
            InstancePrivacy::FriendsPlus => "Friends+",
            InstancePrivacy::Friends => "Friends",
            InstancePrivacy::InviteOnly => "Invite Only",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "public" | "open" => Some(InstancePrivacy::Public),
            "friends_plus" | "friends+" | "friendsplus" | "friends-plus" => {
                Some(InstancePrivacy::FriendsPlus)
            }
            "friends" | "friends_only" | "friends-only" => Some(InstancePrivacy::Friends),
            "invite_only" | "invite-only" | "inviteonly" | "invite" | "private" => {
                Some(InstancePrivacy::InviteOnly)
            }
            _ => None,
        }
    }
}

impl fmt::Display for InstancePrivacy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Hardened 1-to-1 P2P host/join lifecycle re-exported under canonical `net`.
#[cfg(feature = "extras")]
pub mod direct {
    pub use crate::direct::*;
}

/// Bounded capacity of the remote avatar pose stream. Slow consumers drop older
/// poses rather than blocking network receive or growing memory unboundedly.
pub const AVATAR_CHANNEL_CAPACITY: usize = 256;

/// Bounded capacity of the remote voice datagram stream. Slow consumers drop older
/// frames rather than blocking network receive or growing memory unboundedly.
pub const VOICE_CHANNEL_CAPACITY: usize = 256;

pub const ALPN: &[u8] = b"linkpoint-worlds/1";

pub const TAG_SNAPSHOT: u8 = 0x01;
pub const TAG_DIFF: u8 = 0x02;
pub const TAG_STATUS: u8 = 0x03;
/// Joiner -> host, first frame: encoded Loro version vector. Host answers
/// TAG_DELTA when it can diff against it, TAG_SNAPSHOT otherwise
/// (version-vector exchange salvaged from Stitch `sync`, D11).
pub const TAG_VV: u8 = 0x04;
pub const TAG_DELTA: u8 = 0x05;
/// Host -> joiner, empty first frame: makes the host-opened QUIC stream
/// visible so the joiner can answer with TAG_VV (a stream with no data
/// is invisible to the peer; waiting for VV first would deadlock).
pub const TAG_HELLO: u8 = 0x06;
/// Joiner -> host: display name (UTF-8). Host records it in the profile
/// map keyed by the connection's authenticated id and fans out
/// `origin\nname` to the other peers; a name is never self-keyed.
pub const TAG_PROFILE: u8 = 0x07;
/// Bidirectional ephemeral in-world text chat (`docs/SUBSYSTEM-SPECS.md` §1.4).
/// Never written to `WorldDoc` CRDT; host stamps `conn.remote_id()` and UTC
/// `timestamp_ms`, enforces sanitization/length/rate limits, and filters by
/// channel distance or unicast DM recipient.
pub const TAG_CHAT: u8 = crate::chat::TAG_CHAT;
/// Host -> peers: host-signed `SignedDiffEnvelope` with `DiffKind::CheckpointRestore`.
/// Peers verify the host's Ed25519 signature and atomically replace their `WorldDoc`.
const TAG_CHECKPOINT_RESTORE: u8 = 0x09;
/// Optional joiner -> host access-control credentials sent immediately after
/// `TAG_HELLO` and before `TAG_VV` to validate active `topic_id` and explicit
/// host-approved invite tokens when the world is locked or topic-gated.
const TAG_AUTH: u8 = 0x0A;
/// Host -> peers: host-signed raw checkpoint restore frame (`[32B host][64B sig][snapshot]`),
/// available even when `worlds-core` is compiled with `default-features = false`.
const TAG_RAW_CHECKPOINT_RESTORE: u8 = 0x0B;
const RAW_RESTORE_DOMAIN: &[u8] = b"linkpoint-worlds:checkpoint-restore:v1";

fn encode_raw_checkpoint_restore(host_secret: &SecretKey, snapshot: &[u8]) -> Vec<u8> {
    let author_id = host_secret.public();
    let mut signing_buf = Vec::with_capacity(RAW_RESTORE_DOMAIN.len() + snapshot.len());
    signing_buf.extend_from_slice(RAW_RESTORE_DOMAIN);
    signing_buf.extend_from_slice(snapshot);
    let sig = host_secret.sign(&signing_buf);

    let mut payload = Vec::with_capacity(32 + 64 + snapshot.len());
    payload.extend_from_slice(author_id.as_bytes());
    payload.extend_from_slice(&sig.to_bytes());
    payload.extend_from_slice(snapshot);
    payload
}

fn verify_raw_checkpoint_restore<'a>(expected_host: &str, payload: &'a [u8]) -> Option<&'a [u8]> {
    if payload.len() < 96 {
        return None;
    }
    let author_bytes: [u8; 32] = payload[..32].try_into().ok()?;
    let sig_bytes: [u8; 64] = payload[32..96].try_into().ok()?;
    let snapshot = &payload[96..];

    let author_id = EndpointId::from_bytes(&author_bytes).ok()?;
    if author_id.to_string() != expected_host {
        return None;
    }
    let mut signing_buf = Vec::with_capacity(RAW_RESTORE_DOMAIN.len() + snapshot.len());
    signing_buf.extend_from_slice(RAW_RESTORE_DOMAIN);
    signing_buf.extend_from_slice(snapshot);
    let sig = Signature::from_bytes(&sig_bytes);
    author_id.verify(&signing_buf, &sig).ok()?;
    Some(snapshot)
}

/// Tag byte identifying an 8-byte ephemeral emote datagram.
pub const EMOTE_DATAGRAM_TAG: u8 = 0xE1;
/// Wire length of a direct ephemeral emote datagram.
pub const EMOTE_DATAGRAM_LEN: usize = 8;
/// Wire length of a host-relayed emote datagram (`[32B origin EndpointId][8B emote]`).
pub const RELAYED_EMOTE_LEN: usize = 32 + EMOTE_DATAGRAM_LEN;

const MAX_AUTH_TOKEN_BYTES: usize = 512;

/// Access-control credentials presented by a joining peer during the `iroh` handshake.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JoinAuth {
    /// Expected active world topic ID from the signed invite.
    pub topic_id: Option<TopicId>,
    /// Optional explicit host-approved token (for example, an approved invite signature
    /// or local-client host token) permitting entry even when the world is locked.
    pub token: Option<String>,
}

impl JoinAuth {
    pub fn encode(&self) -> Vec<u8> {
        let mut flags = 0u8;
        if self.topic_id.is_some() {
            flags |= 0x01;
        }
        if self.token.is_some() {
            flags |= 0x02;
        }
        let mut buf = Vec::with_capacity(
            1 + if self.topic_id.is_some() { 32 } else { 0 }
                + self.token.as_ref().map_or(0, String::len),
        );
        buf.push(flags);
        if let Some(topic) = self.topic_id {
            buf.extend_from_slice(&topic);
        }
        if let Some(token) = &self.token {
            buf.extend_from_slice(token.as_bytes());
        }
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, BoxError> {
        let Some(&flags) = bytes.first() else {
            return Err("empty auth frame".into());
        };
        if flags & !0x03 != 0 {
            return Err("unknown auth frame flags".into());
        }
        let mut offset = 1usize;
        let topic_id = if flags & 0x01 != 0 {
            if bytes.len() < offset + 32 {
                return Err("truncated topic_id in auth frame".into());
            }
            let mut topic = [0u8; 32];
            topic.copy_from_slice(&bytes[offset..offset + 32]);
            offset += 32;
            Some(topic)
        } else {
            None
        };
        let token = if flags & 0x02 != 0 {
            let token_bytes = &bytes[offset..];
            if token_bytes.is_empty() || token_bytes.len() > MAX_AUTH_TOKEN_BYTES {
                return Err("invalid auth token length".into());
            }
            let text = std::str::from_utf8(token_bytes)
                .map_err(|_| -> BoxError { "auth token is not valid UTF-8".into() })?;
            Some(text.to_string())
        } else {
            if offset != bytes.len() {
                return Err("trailing bytes in auth frame".into());
            }
            None
        };
        Ok(Self { topic_id, token })
    }
}

/// Default bound on concurrently hosted peers (B2 host loop).
pub const MAX_PEERS: usize = 16;

/// Upper bound for writing the initial snapshot/delta frame to a joining peer
/// so a stalled reader cannot hang the join handshake indefinitely.
const INITIAL_SYNC_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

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

pub fn encode_relayed_emote(origin: &EndpointId, payload: &[u8; EMOTE_DATAGRAM_LEN]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(RELAYED_EMOTE_LEN);
    buf.extend_from_slice(origin.as_bytes());
    buf.extend_from_slice(payload);
    buf
}

pub fn decode_relayed_emote(buf: &[u8]) -> Option<(String, [u8; EMOTE_DATAGRAM_LEN])> {
    if buf.len() != RELAYED_EMOTE_LEN || buf[32] != EMOTE_DATAGRAM_TAG {
        return None;
    }
    let origin = EndpointId::from_bytes(buf[..32].try_into().ok()?).ok()?;
    let payload: [u8; EMOTE_DATAGRAM_LEN] = buf[32..RELAYED_EMOTE_LEN].try_into().ok()?;
    Some((origin.to_string(), payload))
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

pub async fn write_frame(
    send: &mut iroh::endpoint::SendStream,
    tag: u8,
    payload: &[u8],
) -> Result<(), BoxError> {
    send.write_u8(tag).await?;
    send.write_u32(payload.len() as u32).await?;
    send.write_all(payload).await?;
    Ok(())
}

pub async fn read_frame(recv: &mut iroh::endpoint::RecvStream) -> Result<(u8, Vec<u8>), BoxError> {
    let tag = recv.read_u8().await?;
    let len = recv.read_u32().await? as usize;
    if len > crate::world_doc::MAX_DIFF_BYTES * 8 {
        return Err(format!("frame too large: {len}").into());
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok((tag, buf))
}

async fn host_handshake_with_access(
    conn: &Connection,
    state: &HostState,
    peer: &str,
) -> Result<(SendStream, RecvStream), BoxError> {
    // Host opens the stream: a QUIC bi-stream is invisible to the peer
    // until data flows, so joiner-open + host-accept deadlocks on snapshot.
    let (mut send, mut recv) = conn.open_bi().await?;

    write_frame(&mut send, TAG_HELLO, &[]).await?;

    // Read optional TAG_AUTH followed by TAG_VV (bounded wait; a peer that
    // sends nothing gets a snapshot when unlocked/un-gated, never a hang).
    let (auth, peer_vv) = match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv))
        .await
    {
        Ok(Ok((TAG_AUTH, auth_bytes))) => {
            let parsed = match JoinAuth::decode(&auth_bytes) {
                Ok(a) => a,
                Err(e) => {
                    let _ = write_frame(&mut send, TAG_STATUS, b"invalid auth").await;
                    let _ = send.finish();
                    conn.close(3u32.into(), b"invalid auth");
                    return Err(e);
                }
            };
            let vv = match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv)).await
            {
                Ok(Ok((TAG_VV, bytes))) => Some(bytes),
                _ => None,
            };
            (Some(parsed), vv)
        }
        Ok(Ok((TAG_VV, bytes))) => (None, Some(bytes)),
        _ => (None, None),
    };

    // Enforce live lock and active topic_id policy after reading optional TAG_AUTH.
    let is_invited = state
        .policy
        .lock()
        .await
        .invited_peers
        .contains(&conn.remote_id());
    let rejection: Option<(u32, &'static [u8], &'static str)> = {
        let policy = state.access.lock().unwrap_or_else(|e| e.into_inner());
        let is_allowed_peer =
            peer == state.host_id.to_string() || policy.allowed_peers.contains(peer) || is_invited;
        let has_approved_token = auth
            .as_ref()
            .and_then(|a| a.token.as_deref())
            .map(|t| policy.approved_tokens.contains(t))
            .unwrap_or(false);

        if policy.locked && !is_allowed_peer && !has_approved_token {
            Some((2, b"world locked", "world locked"))
        } else if let Some(expected_topic) = policy.topic_id {
            if !is_allowed_peer && !has_approved_token {
                let presented_topic = auth.as_ref().and_then(|a| a.topic_id);
                if presented_topic != Some(expected_topic) {
                    Some((3, b"topic rotated", "topic rotated"))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some((code, reason, err_msg)) = rejection {
        let _ = write_frame(&mut send, TAG_STATUS, reason).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_millis(50), send.stopped()).await;
        conn.close(code.into(), reason);
        return Err(err_msg.into());
    }

    let (tag, payload) = {
        let w = state.world.lock().await;
        match peer_vv.as_deref().and_then(|vv| w.export_updates_since(vv)) {
            Some(delta) => (TAG_DELTA, delta),
            None => (TAG_SNAPSHOT, w.export_snapshot()),
        }
    };
    tokio::time::timeout(
        INITIAL_SYNC_WRITE_TIMEOUT,
        write_frame(&mut send, tag, &payload),
    )
    .await
    .map_err(|_| -> BoxError { "timed out writing initial sync frame".into() })??;
    Ok((send, recv))
}

async fn host_handshake(
    conn: &Connection,
    world: &Mutex<WorldDoc>,
) -> Result<(SendStream, RecvStream), BoxError> {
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
    let (tag, payload) = {
        let w = world.lock().await;
        match peer_vv.as_deref().and_then(|vv| w.export_updates_since(vv)) {
            Some(delta) => (TAG_DELTA, delta),
            None => (TAG_SNAPSHOT, w.export_snapshot()),
        }
    };
    tokio::time::timeout(
        INITIAL_SYNC_WRITE_TIMEOUT,
        write_frame(&mut send, tag, &payload),
    )
    .await
    .map_err(|_| -> BoxError { "timed out writing initial sync frame".into() })??;
    Ok((send, recv))
}

struct JoinHandshake {
    conn: Connection,
    host: String,
    send: SendStream,
    recv: RecvStream,
    delta: bool,
    initial_bytes: usize,
    snapshot_entities: usize,
}

async fn join_handshake(
    endpoint: &Endpoint,
    ticket: &str,
    doc: &WorldDoc,
) -> Result<JoinHandshake, BoxError> {
    join_handshake_with_auth(endpoint, ticket, doc, None).await
}

async fn join_handshake_with_auth(
    endpoint: &Endpoint,
    ticket: &str,
    doc: &WorldDoc,
    auth: Option<&JoinAuth>,
) -> Result<JoinHandshake, BoxError> {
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
    if let Some(auth) = auth {
        write_frame(&mut send, TAG_AUTH, &auth.encode()).await?;
    }
    write_frame(&mut send, TAG_VV, &doc.version_vector()).await?;
    let (tag, initial) = read_frame(&mut recv).await?;
    if tag == TAG_STATUS {
        let reason = String::from_utf8_lossy(&initial).to_string();
        return Err(reason.into());
    }
    if tag != TAG_SNAPSHOT && tag != TAG_DELTA {
        return Err(format!("expected snapshot/delta frame, got tag {tag}").into());
    }
    let delta = tag == TAG_DELTA;
    let initial_bytes = initial.len();
    doc.import_snapshot_as_guest(&initial)?;
    let snapshot_entities = doc.scene_entity_count();

    Ok(JoinHandshake {
        conn,
        host,
        send,
        recv,
        delta,
        initial_bytes,
        snapshot_entities,
    })
}

/// Stream 30 circular-orbit [`AvatarPacket`] datagrams at ~30 Hz (33 ms interval),
/// passing each packet to `send` and returning the number of successful sends.
pub async fn send_circular_avatar_loop<E>(
    mut send: impl FnMut(&AvatarPacket) -> Result<(), E>,
) -> usize {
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
        if send(&pkt).is_ok() {
            sent += 1;
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }
    sent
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
    let (mut send, mut recv) = host_handshake(&conn, &world).await?;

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
            report.diff_status = {
                let w = world.lock().await;
                match w.import_diff(&peer, &bytes) {
                    Ok(()) => "accepted".to_string(),
                    Err(e) => e.to_string(),
                }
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
    // Fresh guest doc: its (empty) version vector tells the host to send
    // a snapshot. A persisted doc (B2 identity/world cache) sends its
    // real vector here and receives only the delta.
    let guest = WorldDoc::from_doc(loro::LoroDoc::new());
    let JoinHandshake {
        conn,
        host,
        mut send,
        mut recv,
        delta,
        initial_bytes: _,
        snapshot_entities,
    } = join_handshake(endpoint, ticket, &guest).await?;

    // 30 Hz avatar datagrams for ~1 s.
    let sent = send_circular_avatar_loop(|pkt| {
        conn.send_datagram(bytes::Bytes::copy_from_slice(&pkt.encode()))
    })
    .await;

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

/// Non-blocking notification invoked after an admitted mutation commits to the
/// hosted `WorldDoc` and the world mutex has been released.
pub type OnWorldChanged = Arc<dyn Fn() + Send + Sync>;

/// Predicate checking whether a QUIC-authenticated `EndpointId` belongs to a
/// confirmed mutual friend of the host.
pub type FriendChecker = Arc<dyn Fn(EndpointId) -> bool + Send + Sync>;

/// Explicit QUIC application close codes for host admission and moderation.
pub const CLOSE_CODE_WORLD_FULL: u32 = 1;
pub const CLOSE_CODE_BANNED: u32 = 2;
pub const CLOSE_CODE_BLOCKED: u32 = 3;
pub const CLOSE_CODE_LOCKED: u32 = 4;
pub const CLOSE_CODE_PRIVACY_DENIED: u32 = 5;
pub const CLOSE_CODE_KICKED: u32 = 6;

/// Connected peer entry returned by [`HostSession::list_peers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub endpoint_id: String,
    pub display_name: Option<String>,
    pub role: String,
    pub connected_at_ms: u64,
}

/// Errors returned by host moderation methods (`kick_peer`, `ban_peer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModerationError {
    CannotModerateSelf,
}

impl fmt::Display for ModerationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModerationError::CannotModerateSelf => {
                write!(f, "Host cannot kick or ban their own local EndpointId.")
            }
        }
    }
}

impl std::error::Error for ModerationError {}

/// Shared host-side admission policy enforced on every incoming QUIC connection
/// in `handle_peer` before `host_handshake` sends any world snapshot.
#[derive(Clone)]
pub struct HostAdmissionPolicy {
    pub privacy: InstancePrivacy,
    pub max_peers: usize,
    pub locked: bool,
    pub safety: Option<Arc<PeerSafetyStore>>,
    pub friend_checker: Option<FriendChecker>,
    pub banned_peers: HashSet<EndpointId>,
    pub invited_peers: HashSet<EndpointId>,
}

impl HostAdmissionPolicy {
    pub fn new(privacy: InstancePrivacy, max_peers: usize) -> Self {
        Self {
            privacy,
            max_peers: max_peers.clamp(MIN_MAX_PEERS, MAX_MAX_PEERS),
            locked: false,
            safety: None,
            friend_checker: None,
            banned_peers: HashSet::new(),
            invited_peers: HashSet::new(),
        }
    }

    pub fn with_safety(mut self, safety: Arc<PeerSafetyStore>) -> Self {
        self.safety = Some(safety);
        self
    }

    pub fn with_friend_checker(mut self, checker: FriendChecker) -> Self {
        self.friend_checker = Some(checker);
        self
    }

    pub fn with_locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    fn is_friend(&self, peer_id: EndpointId) -> bool {
        self.friend_checker
            .as_ref()
            .map(|check| check(peer_id))
            .unwrap_or(false)
    }
}

struct PeerHandle {
    endpoint_id: EndpointId,
    conn: Connection,
    send: Arc<Mutex<SendStream>>,
    last_pos: Option<[f32; 3]>,
    connected_at_ms: u64,
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lifecycle events emitted by [`HostSession`] for interactive host shells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    PeerJoined(String),
    PeerLeft(String),
    DiffAdmitted(String),
}

#[derive(Debug, Default)]
struct HostAccessPolicy {
    locked: bool,
    topic_id: Option<TopicId>,
    allowed_peers: HashSet<String>,
    approved_tokens: HashSet<String>,
}

struct HostState {
    host_id: EndpointId,
    world: Arc<Mutex<WorldDoc>>,
    peers: Mutex<HashMap<String, PeerHandle>>,
    pending_peers: Mutex<usize>,
    policy: Mutex<HostAdmissionPolicy>,
    host_pos: Mutex<Option<[f32; 3]>>,
    on_change: Option<OnWorldChanged>,
    avatar_tx: broadcast::Sender<(String, AvatarPacket)>,
    emote_tx: broadcast::Sender<(String, [u8; EMOTE_DATAGRAM_LEN])>,
    chat_tx: broadcast::Sender<ChatMessage>,
    event_tx: broadcast::Sender<HostEvent>,
    access: std::sync::Mutex<HostAccessPolicy>,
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
        if *origin == self.host_id {
            *self.host_pos.lock().await = Some(pkt.pos);
        }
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

    /// Relay an 8-byte emote datagram to every peer except its sender, stamped
    /// with the sender's authenticated endpoint id.
    async fn relay_emote(&self, origin: &EndpointId, payload: &[u8; EMOTE_DATAGRAM_LEN]) {
        let origin_id = origin.to_string();
        let targets: Vec<Connection> = {
            let peers = self.peers.lock().await;
            peers
                .iter()
                .filter(|(id, _)| id.as_str() != origin_id)
                .map(|(_, h)| h.conn.clone())
                .collect()
        };
        let bytes = bytes::Bytes::from(encode_relayed_emote(origin, payload));
        for conn in targets {
            let _ = conn.send_datagram(bytes.clone());
        }
    }

    /// Relay an ephemeral Opus voice datagram to connected peers within
    /// `VoiceConfig::default().max_distance`, stamped with the sender's
    /// authenticated endpoint id. Never touches `WorldDoc`.
    #[cfg(feature = "extras")]
    async fn relay_voice_datagram(&self, origin: &EndpointId, sequence: u32, opus_frame: &[u8]) {
        let Some(encoded) = VoiceDatagram::encode_relayed(origin, sequence, opus_frame) else {
            return;
        };
        let origin_id = origin.to_string();
        let max_distance = VoiceConfig::default().max_distance;
        let targets: Vec<Connection> = {
            let peers = self.peers.lock().await;
            let sender_pos = peers.get(&origin_id).and_then(|h| h.last_pos);
            peers
                .iter()
                .filter(|(id, h)| {
                    id.as_str() != origin_id
                        && within_voice_range(sender_pos, h.last_pos, max_distance)
                })
                .map(|(_, h)| h.conn.clone())
                .collect()
        };
        let bytes = bytes::Bytes::from(encoded);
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
        let host_pos = *self.host_pos.lock().await;

        let targets: Vec<Arc<Mutex<SendStream>>> = match msg.channel {
            ChatChannel::DirectMessage => {
                let Some(recipient_id) = msg.recipient else {
                    return Err(STATUS_CHAT_INVALID);
                };
                if recipient_id == self.host_id || msg.sender == self.host_id {
                    let _ = self.chat_tx.send(msg.clone());
                }
                let recipient_key = recipient_id.to_string();
                let peers = self.peers.lock().await;
                let mut list = Vec::new();
                if recipient_id != self.host_id {
                    let Some(recipient_handle) = peers.get(&recipient_key) else {
                        return Err(STATUS_CHAT_RECIPIENT_NOT_FOUND);
                    };
                    list.push(recipient_handle.send.clone());
                }
                if recipient_id != msg.sender && msg.sender != self.host_id {
                    if let Some(sender_handle) = peers.get(&sender_key) {
                        list.push(sender_handle.send.clone());
                    }
                }
                list
            }
            ChatChannel::Whisper | ChatChannel::Say | ChatChannel::Shout => {
                let peers = self.peers.lock().await;
                let sender_pos = if msg.sender == self.host_id {
                    host_pos
                } else {
                    peers.get(&sender_key).and_then(|h| h.last_pos)
                };
                if msg.sender == self.host_id
                    || within_chat_range(msg.channel, sender_pos, host_pos)
                {
                    let _ = self.chat_tx.send(msg.clone());
                }
                peers
                    .iter()
                    .filter(|(id, h)| {
                        id.as_str() == sender_key
                            || h.endpoint_id == msg.sender
                            || within_chat_range(msg.channel, sender_pos, h.last_pos)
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
    /// Start a multi-peer host session with default `Public` privacy and `max_peers` capacity.
    pub fn start(
        endpoint: Endpoint,
        world: Arc<Mutex<WorldDoc>>,
        max_peers: usize,
        on_change: Option<OnWorldChanged>,
    ) -> Self {
        Self::start_with_policy(
            endpoint,
            world,
            HostAdmissionPolicy::new(InstancePrivacy::Public, max_peers),
            on_change,
        )
    }

    /// Start a multi-peer host session enforcing the supplied [`HostAdmissionPolicy`]
    /// (privacy mode, capacity, `PeerSafetyStore` block list, session ban set, and lock state)
    /// on every incoming QUIC-authenticated peer before `host_handshake`.
    pub fn start_with_policy(
        endpoint: Endpoint,
        world: Arc<Mutex<WorldDoc>>,
        mut policy: HostAdmissionPolicy,
        on_change: Option<OnWorldChanged>,
    ) -> Self {
        policy.max_peers = policy.max_peers.clamp(MIN_MAX_PEERS, MAX_MAX_PEERS);
        let initial_locked = policy.locked;
        let (avatar_tx, _) = broadcast::channel::<(String, AvatarPacket)>(AVATAR_CHANNEL_CAPACITY);
        let (emote_tx, _) =
            broadcast::channel::<(String, [u8; EMOTE_DATAGRAM_LEN])>(AVATAR_CHANNEL_CAPACITY);
        let (chat_tx, _) = broadcast::channel::<ChatMessage>(CHAT_INBOX_CAPACITY);
        let (event_tx, _) = broadcast::channel::<HostEvent>(64);
        let state = Arc::new(HostState {
            host_id: endpoint.id(),
            world,
            peers: Mutex::new(HashMap::new()),
            pending_peers: Mutex::new(0),
            policy: Mutex::new(policy),
            host_pos: Mutex::new(None),
            on_change,
            avatar_tx,
            emote_tx,
            chat_tx,
            event_tx,
            access: std::sync::Mutex::new(HostAccessPolicy {
                locked: initial_locked,
                ..HostAccessPolicy::default()
            }),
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

    pub fn local_endpoint_id(&self) -> EndpointId {
        self.state.host_id
    }

    pub fn ticket(&self) -> String {
        ticket_for(&self.endpoint)
    }

    pub async fn peer_count(&self) -> usize {
        self.state.peers.lock().await.len()
    }

    /// Return the live roster of connected visitors with their authenticated
    /// `EndpointId`, `WorldDoc::profile_name`, and role (`owner` / `editor` / `visitor`).
    pub async fn list_peers(&self) -> Vec<PeerInfo> {
        let handles: Vec<(String, u64)> = {
            let peers = self.state.peers.lock().await;
            peers
                .iter()
                .map(|(id, h)| (id.clone(), h.connected_at_ms))
                .collect()
        };
        let world = self.state.world.lock().await;
        let mut list: Vec<PeerInfo> = handles
            .into_iter()
            .map(|(endpoint_id, connected_at_ms)| {
                let display_name = world.profile_name(&endpoint_id);
                let role = if endpoint_id == world.owner() {
                    "owner"
                } else if world.can_write(&endpoint_id) {
                    "editor"
                } else {
                    "visitor"
                }
                .to_string();
                PeerInfo {
                    endpoint_id,
                    display_name,
                    role,
                    connected_at_ms,
                }
            })
            .collect();
        list.sort_by(|a, b| {
            a.connected_at_ms
                .cmp(&b.connected_at_ms)
                .then_with(|| a.endpoint_id.cmp(&b.endpoint_id))
        });
        list
    }

    /// Immediately disconnect `peer_id` without affecting other visitors.
    /// Returns `Ok(true)` if the peer was connected and disconnected, or `Ok(false)` if not connected.
    pub async fn kick_peer(&self, peer_id: EndpointId) -> Result<bool, ModerationError> {
        if peer_id == self.state.host_id {
            return Err(ModerationError::CannotModerateSelf);
        }
        let key = peer_id.to_string();
        let removed = self.state.peers.lock().await.remove(&key);
        if let Some(handle) = removed {
            handle
                .conn
                .close(CLOSE_CODE_KICKED.into(), b"kicked by host");
            let _ = self.state.event_tx.send(HostEvent::PeerLeft(key));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Add `peer_id` to the per-session ban set and immediately disconnect them if connected.
    /// Returns `Ok(true)` if the peer was currently connected and disconnected.
    pub async fn ban_peer(&self, peer_id: EndpointId) -> Result<bool, ModerationError> {
        if peer_id == self.state.host_id {
            return Err(ModerationError::CannotModerateSelf);
        }
        {
            let mut policy = self.state.policy.lock().await;
            policy.banned_peers.insert(peer_id);
            policy.invited_peers.remove(&peer_id);
        }
        let key = peer_id.to_string();
        let removed = self.state.peers.lock().await.remove(&key);
        if let Some(handle) = removed {
            handle
                .conn
                .close(CLOSE_CODE_BANNED.into(), b"banned from session");
            let _ = self.state.event_tx.send(HostEvent::PeerLeft(key));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Remove `peer_id` from the per-session ban set. Returns `true` if they were banned.
    pub async fn unban_peer(&self, peer_id: EndpointId) -> bool {
        self.state.policy.lock().await.banned_peers.remove(&peer_id)
    }

    /// Return all `EndpointId`s currently banned for this session.
    pub async fn banned_peers(&self) -> Vec<EndpointId> {
        let mut peers: Vec<EndpointId> = self
            .state
            .policy
            .lock()
            .await
            .banned_peers
            .iter()
            .copied()
            .collect();
        peers.sort_by_key(|id| id.to_string());
        peers
    }

    /// Update the live [`InstancePrivacy`] admission rule for future joins.
    pub async fn set_privacy(&self, privacy: InstancePrivacy) {
        self.state.policy.lock().await.privacy = privacy;
    }

    pub async fn privacy(&self) -> InstancePrivacy {
        self.state.policy.lock().await.privacy
    }

    /// Explicitly allow a peer (e.g. after host approves an invite request) to join
    /// even when the instance is `InviteOnly` or locked.
    pub async fn allow_invited_peer(&self, peer_id: EndpointId) {
        self.state.policy.lock().await.invited_peers.insert(peer_id);
    }

    /// Clear all per-session explicit invite allowances (e.g. on topic rotation).
    pub async fn clear_invited_peers(&self) {
        self.state.policy.lock().await.invited_peers.clear();
    }

    /// Subscribe to validated 48-byte avatar datagrams received from connected guests.
    pub fn subscribe_avatars(&self) -> broadcast::Receiver<(String, AvatarPacket)> {
        self.state.avatar_tx.subscribe()
    }

    /// Subscribe to 8-byte ephemeral emote datagrams received from connected guests.
    pub fn subscribe_emotes(&self) -> broadcast::Receiver<(String, [u8; EMOTE_DATAGRAM_LEN])> {
        self.state.emote_tx.subscribe()
    }

    /// Subscribe to authenticated `TAG_CHAT` messages visible to the host.
    pub fn subscribe_chat(&self) -> broadcast::Receiver<ChatMessage> {
        self.state.chat_tx.subscribe()
    }

    /// Subscribe to peer join/leave and admitted diff events on this host.
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.state.event_tx.subscribe()
    }

    /// Broadcast the host's own 48-byte avatar packet to all connected guests,
    /// stamped with the host's authenticated `EndpointId`.
    pub async fn broadcast_avatar(&self, pkt: &AvatarPacket) {
        self.state.relay_datagram(&self.state.host_id, pkt).await;
    }

    /// Broadcast the host's own 8-byte ephemeral emote datagram to all connected guests,
    /// stamped with the host's authenticated `EndpointId`.
    pub async fn broadcast_emote(&self, payload: &[u8; EMOTE_DATAGRAM_LEN]) {
        self.state.relay_emote(&self.state.host_id, payload).await;
    }

    /// Send an authenticated `TAG_CHAT` message originating from the host.
    pub async fn send_chat(
        &self,
        channel: ChatChannel,
        recipient: Option<EndpointId>,
        body: &str,
    ) -> Result<(), BoxError> {
        let text = sanitize_chat_body(body)?;
        let msg = ChatMessage {
            channel,
            sender: self.state.host_id,
            recipient,
            timestamp_ms: now_utc_ms(),
            text,
        };
        self.state
            .route_chat(&msg)
            .await
            .map_err(|status| -> BoxError { status.into() })
    }

    /// Fan out a local host CRDT diff to all connected guests.
    pub async fn broadcast_diff(&self, diff: &[u8]) {
        self.state.fan_out("", TAG_DIFF, diff).await;
    }

    /// Grant editor privileges to `peer` on the host's `WorldDoc` (D5 admission).
    pub async fn grant_editor(&self, peer: &str) {
        self.state.world.lock().await.grant_editor(peer);
    }

    /// Host-only: replace the hosted `WorldDoc` with `fresh_doc` (preserving `owner`
    /// and `editors`), persist via `on_change`, and broadcast a host-signed checkpoint
    /// restore frame to all connected peers. Works without the `extras` feature.
    pub async fn restore_checkpoint_with_doc(
        &self,
        host_secret: &SecretKey,
        fresh_doc: loro::LoroDoc,
    ) -> Result<(), BoxError> {
        let authoritative_bytes = {
            let mut w = self.state.world.lock().await;
            w.replace_doc(fresh_doc);
            w.export_snapshot()
        };
        if let Some(on_change) = &self.state.on_change {
            on_change();
        }
        let payload = encode_raw_checkpoint_restore(host_secret, &authoritative_bytes);
        self.state
            .fan_out("", TAG_RAW_CHECKPOINT_RESTORE, &payload)
            .await;
        Ok(())
    }

    /// Lock or unlock the hosted world. When locked, new unapproved connections
    /// are rejected during the `iroh` handshake while the host's own identity
    /// key and explicitly allowed peers/tokens remain permitted.
    pub fn set_locked(&self, locked: bool) {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked = locked;
    }

    pub fn is_locked(&self) -> bool {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked
    }

    /// Set or clear the active invite `topic_id` enforced on incoming connections.
    pub fn set_topic_id(&self, topic_id: Option<TopicId>) {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .topic_id = topic_id;
    }

    pub fn topic_id(&self) -> Option<TopicId> {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .topic_id
    }

    /// Rotate the active `topic_id` to `next_topic` and clear any previously
    /// approved invite tokens so older invite links are immediately rejected.
    pub fn rotate_topic(&self, next_topic: TopicId) {
        let mut policy = self.state.access.lock().unwrap_or_else(|e| e.into_inner());
        policy.topic_id = Some(next_topic);
        policy.approved_tokens.clear();
    }

    /// Authorize a specific peer endpoint ID (e.g. a local 3D client identity)
    /// to connect even when the world is locked or topic-gated.
    pub fn allow_peer(&self, peer_id: impl Into<String>) {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .allowed_peers
            .insert(peer_id.into());
    }

    /// Register an explicit host-approved token (e.g. an approved invite
    /// signature or local client token) that bypasses the lock gate until
    /// `rotate_topic` is called.
    pub fn approve_token(&self, token: impl Into<String>) {
        self.state
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .approved_tokens
            .insert(token.into());
    }

    /// Access the live `LoroWorldDoc` managed by this host session.
    pub fn world(&self) -> &Arc<Mutex<WorldDoc>> {
        &self.state.world
    }

    /// Export a full `LoroWorldDoc` binary snapshot from the live hosted world.
    pub async fn export_snapshot(&self) -> Vec<u8> {
        self.state.world.lock().await.export_snapshot()
    }

    /// Host-only: atomically restore the hosted world from `snapshot_bytes` while
    /// preserving current editor grants/revocations, persist via `on_change`, and
    /// broadcast a host-signed `DiffKind::CheckpointRestore` envelope to all connected peers.
    #[cfg(feature = "extras")]
    pub async fn restore_checkpoint(
        &self,
        host_secret: &SecretKey,
        snapshot_bytes: &[u8],
        acl_epoch: u64,
    ) -> Result<SignedDiffEnvelope, BoxError> {
        let authoritative_bytes = {
            let mut w = self.state.world.lock().await;
            w.replace_from_checkpoint_snapshot(snapshot_bytes)?;
            w.export_snapshot()
        };
        if let Some(on_change) = &self.state.on_change {
            on_change();
        }

        let envelope = SignedDiffEnvelope::sign(
            host_secret,
            DiffKind::CheckpointRestore,
            acl_epoch,
            None,
            authoritative_bytes,
        );
        let encoded = envelope.encode()?;
        self.state
            .fan_out("", TAG_CHECKPOINT_RESTORE, &encoded)
            .await;
        Ok(envelope)
    }

    pub async fn shutdown(self) {
        self.endpoint.close().await;
        let _ = self.task.await;
    }
}

async fn handle_peer(conn: Connection, state: Arc<HostState>) {
    let peer_id = conn.remote_id();
    let peer = peer_id.to_string();

    // Enforce all admission checks against the QUIC-authenticated EndpointId
    // BEFORE calling host_handshake (so rejected peers never receive a world snapshot).
    let reject_reason: Option<(u32, &'static [u8])> = {
        let policy = state.policy.lock().await;
        let peers = state.peers.lock().await;
        let mut pending = state.pending_peers.lock().await;
        let (access_locked, access_allowed_peer, has_approved_tokens) = {
            let access = state.access.lock().unwrap_or_else(|e| e.into_inner());
            (
                access.locked,
                access.allowed_peers.contains(&peer),
                !access.approved_tokens.is_empty(),
            )
        };

        let is_self = peer_id == state.host_id;
        let is_privileged = is_self || access_allowed_peer;
        let is_invited = policy.invited_peers.contains(&peer_id);

        if !is_privileged && policy.banned_peers.contains(&peer_id) {
            Some((CLOSE_CODE_BANNED, b"banned from session"))
        } else if !is_privileged
            && policy
                .safety
                .as_ref()
                .map(|s| s.is_blocked(peer_id))
                .unwrap_or(false)
        {
            Some((CLOSE_CODE_BLOCKED, b"blocked by host"))
        } else if !is_privileged && access_locked && !is_invited && !has_approved_tokens {
            Some((CLOSE_CODE_LOCKED, b"world locked"))
        } else if !is_privileged {
            let privacy_allowed = match policy.privacy {
                InstancePrivacy::Public => true,
                InstancePrivacy::Friends => policy.is_friend(peer_id),
                InstancePrivacy::FriendsPlus => {
                    policy.is_friend(peer_id)
                        || is_invited
                        || peers.values().any(|h| policy.is_friend(h.endpoint_id))
                }
                InstancePrivacy::InviteOnly => is_invited,
            };
            if !privacy_allowed {
                let reason: &'static [u8] = match policy.privacy {
                    InstancePrivacy::Friends | InstancePrivacy::FriendsPlus => b"friends only",
                    InstancePrivacy::InviteOnly => b"invite only",
                    InstancePrivacy::Public => b"admission denied",
                };
                Some((CLOSE_CODE_PRIVACY_DENIED, reason))
            } else if peers.len() + *pending >= policy.max_peers {
                Some((CLOSE_CODE_WORLD_FULL, b"world full"))
            } else {
                *pending += 1;
                None
            }
        } else if peers.len() + *pending >= policy.max_peers {
            Some((CLOSE_CODE_WORLD_FULL, b"world full"))
        } else {
            *pending += 1;
            None
        }
    };

    if let Some((code, reason)) = reject_reason {
        conn.close(code.into(), reason);
        return;
    }
    let Ok((send, mut recv)) = host_handshake_with_access(&conn, &state, &peer).await else {
        let mut pending = state.pending_peers.lock().await;
        *pending = pending.saturating_sub(1);
        return;
    };
    let send = Arc::new(Mutex::new(send));
    let conn_stable_id = conn.stable_id();
    {
        let mut peers = state.peers.lock().await;
        let mut pending = state.pending_peers.lock().await;
        *pending = pending.saturating_sub(1);
        peers.insert(
            peer.clone(),
            PeerHandle {
                endpoint_id: peer_id,
                conn: conn.clone(),
                send: send.clone(),
                last_pos: None,
                connected_at_ms: now_utc_ms(),
            },
        );
    }
    let _ = state.event_tx.send(HostEvent::PeerJoined(peer.clone()));

    // Avatar & emote datagrams: validate finite/quaternion norm and monotonic tick,
    // then relay origin-stamped from the authenticated connection and notify host subscribers.
    let dgram_state = state.clone();
    let dgram_conn = conn.clone();
    let dgrams = tokio::spawn(async move {
        let mut last_tick: Option<u32> = None;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            #[cfg(feature = "extras")]
            if VoiceDatagram::is_voice_datagram(&bytes) {
                if let Some(VoiceDatagram::Direct {
                    sequence,
                    opus_frame,
                }) = VoiceDatagram::decode(&bytes)
                {
                    dgram_state
                        .relay_voice_datagram(&peer_id, sequence, &opus_frame)
                        .await;
                }
                continue;
            }
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                if is_newer_tick(last_tick, pkt.tick) {
                    last_tick = Some(pkt.tick);
                    let _ = dgram_state.avatar_tx.send((peer_id.to_string(), pkt));
                    dgram_state.relay_datagram(&peer_id, &pkt).await;
                }
            } else if bytes.len() == EMOTE_DATAGRAM_LEN && bytes[0] == EMOTE_DATAGRAM_TAG {
                if let Ok(payload) = <[u8; EMOTE_DATAGRAM_LEN]>::try_from(bytes.as_ref()) {
                    let _ = dgram_state.emote_tx.send((peer_id.to_string(), payload));
                    dgram_state.relay_emote(&peer_id, &payload).await;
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
                        Ok(()) => "accepted".to_string(),
                        Err(e) => e.to_string(),
                    }
                };
                let accepted = status == "accepted";
                if accepted {
                    if let Some(on_change) = &state.on_change {
                        on_change();
                    }
                }
                {
                    let mut s = send.lock().await;
                    let _ = write_frame(&mut s, TAG_STATUS, status.as_bytes()).await;
                }
                if accepted {
                    let _ = state.event_tx.send(HostEvent::DiffAdmitted(peer.clone()));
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
                        }
                        if let Some(on_change) = &state.on_change {
                            on_change();
                        }
                        let announcement = format!("{peer}\n{name}");
                        state
                            .fan_out(&peer, TAG_PROFILE, announcement.as_bytes())
                            .await;
                    }
                }
            }
            TAG_CHECKPOINT_RESTORE | TAG_RAW_CHECKPOINT_RESTORE => {
                // Host-only operation: reject any checkpoint restore attempt from non-host peers.
                let mut s = send.lock().await;
                let _ = write_frame(
                    &mut s,
                    TAG_STATUS,
                    b"host-only: checkpoint restore rejected",
                )
                .await;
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
    let removed_self = {
        let mut peers = state.peers.lock().await;
        if peers
            .get(&peer)
            .map(|h| h.conn.stable_id() == conn_stable_id)
            .unwrap_or(false)
        {
            peers.remove(&peer);
            true
        } else {
            false
        }
    };
    if removed_self {
        let _ = state.event_tx.send(HostEvent::PeerLeft(peer));
    }
    dgrams.abort();
    conn.close(0u32.into(), b"bye");
}

/// Configuration for bounded exponential-backoff reconnects on joined peer sessions.
///
/// Defaults match `DirectConfig`: `250ms` initial backoff, `8s` maximum backoff,
/// `6` automatic attempts, and a `5s` per-attempt connect timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    #[cfg(feature = "gossip")]
    world_session: Arc<WorldSession>,
    #[cfg(not(feature = "gossip"))]
    chat_inbox: Arc<std::sync::Mutex<std::collections::VecDeque<ChatMessage>>>,
    conn: Connection,
    send: Arc<Mutex<SendStream>>,
    status_rx: Mutex<mpsc::Receiver<String>>,
    diff_tx: broadcast::Sender<()>,
    restore_tx: broadcast::Sender<loro::LoroDoc>,
    chat_tx: broadcast::Sender<ChatMessage>,
    chat_rx: Mutex<broadcast::Receiver<ChatMessage>>,
    avatar_tx: broadcast::Sender<(String, AvatarPacket)>,
    avatar_rx: Mutex<broadcast::Receiver<(String, AvatarPacket)>>,
    emote_tx: broadcast::Sender<(String, [u8; EMOTE_DATAGRAM_LEN])>,
    #[cfg(feature = "extras")]
    voice_tx: broadcast::Sender<(String, u32, Vec<u8>)>,
    #[cfg(feature = "extras")]
    voice_rx: Mutex<broadcast::Receiver<(String, u32, Vec<u8>)>>,
    disconnect_rx: watch::Receiver<Option<String>>,
    reader_task: tokio::task::JoinHandle<()>,
    dgram_task: tokio::task::JoinHandle<()>,
}

impl PeerSession {
    pub async fn join(
        endpoint: &Endpoint,
        ticket: &str,
        doc: WorldDoc,
        display_name: Option<&str>,
    ) -> Result<Self, BoxError> {
        Self::join_with_safety_and_auth(endpoint, ticket, doc, display_name, None, None).await
    }

    /// Join a hosted world presenting explicit access-control credentials
    /// (active `topic_id` and/or host-approved token) during the `iroh` handshake.
    pub async fn join_with_auth(
        endpoint: &Endpoint,
        ticket: &str,
        doc: WorldDoc,
        display_name: Option<&str>,
        auth: Option<JoinAuth>,
    ) -> Result<Self, BoxError> {
        Self::join_with_safety_and_auth(endpoint, ticket, doc, display_name, None, auth).await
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
        Self::join_with_safety_and_auth(endpoint, ticket, doc, display_name, safety, None).await
    }

    /// Join a hosted world with both an optional [`PeerSafetyStore`] and
    /// optional [`JoinAuth`] credentials.
    pub async fn join_with_safety_and_auth(
        endpoint: &Endpoint,
        ticket: &str,
        doc: WorldDoc,
        display_name: Option<&str>,
        safety: Option<Arc<crate::safety::PeerSafetyStore>>,
        auth: Option<JoinAuth>,
    ) -> Result<Self, BoxError> {
        let JoinHandshake {
            conn,
            host,
            mut send,
            mut recv,
            delta,
            initial_bytes,
            snapshot_entities,
        } = join_handshake_with_auth(endpoint, ticket, &doc, auth.as_ref()).await?;
        // Re-wrap so owner reflects the imported document.
        let safety_store = safety
            .clone()
            .unwrap_or_else(|| Arc::new(PeerSafetyStore::new()));
        #[cfg(feature = "gossip")]
        let world_session = {
            let shared_world = Arc::new(WorldDoc::from_doc(doc.doc().clone()));
            Arc::new(WorldSession::new(shared_world, safety_store.clone()))
        };
        #[cfg(not(feature = "gossip"))]
        let chat_inbox = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let doc = Arc::new(Mutex::new(WorldDoc::from_doc(doc.doc().clone())));
        if let Some(name) = display_name {
            write_frame(&mut send, TAG_PROFILE, name.as_bytes()).await?;
        }
        let send = Arc::new(Mutex::new(send));

        let (status_tx, status_rx) = mpsc::channel::<String>(32);
        let (diff_tx, _) = broadcast::channel::<()>(64);
        let (restore_tx, _) = broadcast::channel::<loro::LoroDoc>(16);
        let (chat_tx, chat_rx) = broadcast::channel::<ChatMessage>(CHAT_INBOX_CAPACITY);
        let (disconnect_tx, disconnect_rx) = watch::channel::<Option<String>>(None);
        let reader_doc = doc.clone();
        let reader_diff_tx = diff_tx.clone();
        let reader_restore_tx = restore_tx.clone();
        let expected_host = host.clone();
        #[cfg(feature = "gossip")]
        let reader_session = world_session.clone();
        #[cfg(not(feature = "gossip"))]
        let reader_chat_inbox = chat_inbox.clone();
        #[cfg(not(feature = "gossip"))]
        let reader_safety = safety_store.clone();
        let reader_chat_tx = chat_tx.clone();
        let reader_disconnect_tx = disconnect_tx.clone();
        let reader_task = tokio::spawn(async move {
            let reason = loop {
                match read_frame(&mut recv).await {
                    Ok((tag, payload)) => match tag {
                        // Host already ran admission on the sender; guests
                        // apply admitted state, they do not re-adjudicate it.
                        TAG_DIFF => {
                            let d = reader_doc.lock().await;
                            if d.import_snapshot_as_guest(&payload).is_ok() {
                                let _ = reader_diff_tx.send(());
                            }
                        }
                        #[cfg(feature = "extras")]
                        TAG_CHECKPOINT_RESTORE => {
                            if let Ok(envelope) = SignedDiffEnvelope::decode(&payload) {
                                if envelope.kind == DiffKind::CheckpointRestore
                                    && envelope.author_id.to_string() == expected_host
                                    && envelope.verify_signature().is_ok()
                                {
                                    let mut d = reader_doc.lock().await;
                                    if d.replace_from_checkpoint_snapshot(&envelope.diff_bytes)
                                        .is_ok()
                                    {
                                        let _ = reader_restore_tx.send(d.doc().clone());
                                    }
                                }
                            }
                        }
                        TAG_RAW_CHECKPOINT_RESTORE => {
                            if let Some(snapshot) =
                                verify_raw_checkpoint_restore(&expected_host, &payload)
                            {
                                let mut d = reader_doc.lock().await;
                                if d.replace_from_checkpoint_snapshot(snapshot).is_ok() {
                                    let _ = reader_restore_tx.send(d.doc().clone());
                                }
                            }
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
                                #[cfg(feature = "gossip")]
                                let accepted = reader_session.ingest_chat_message(msg.clone());
                                #[cfg(not(feature = "gossip"))]
                                let accepted = {
                                    if reader_safety.is_blocked(msg.sender)
                                        || reader_safety.is_muted(msg.sender)
                                    {
                                        false
                                    } else {
                                        if let Ok(mut inbox) = reader_chat_inbox.lock() {
                                            if inbox.len() >= CHAT_INBOX_CAPACITY {
                                                inbox.pop_front();
                                            }
                                            inbox.push_back(msg.clone());
                                        }
                                        true
                                    }
                                };
                                if accepted {
                                    let _ = reader_chat_tx.send(msg);
                                }
                            }
                        }
                        _ => break format!("unexpected frame tag 0x{tag:02x} from host"),
                    },
                    Err(e) => break format!("host stream closed: {e}"),
                }
            };
            let _ = reader_disconnect_tx.send_if_modified(|slot| {
                if slot.is_none() {
                    *slot = Some(reason);
                    true
                } else {
                    false
                }
            });
        });

        let (avatar_tx, avatar_rx) =
            broadcast::channel::<(String, AvatarPacket)>(AVATAR_CHANNEL_CAPACITY);
        let (emote_tx, _) =
            broadcast::channel::<(String, [u8; EMOTE_DATAGRAM_LEN])>(AVATAR_CHANNEL_CAPACITY);
        #[cfg(feature = "extras")]
        let (voice_tx, voice_rx) =
            broadcast::channel::<(String, u32, Vec<u8>)>(VOICE_CHANNEL_CAPACITY);
        let dgram_tx = avatar_tx.clone();
        let dgram_emote_tx = emote_tx.clone();
        #[cfg(feature = "extras")]
        let voice_dgram_tx = voice_tx.clone();
        let dgram_conn = conn.clone();
        let dgram_disconnect_tx = disconnect_tx;
        let dgram_task = tokio::spawn(async move {
            let mut last_ticks: HashMap<String, u32> = HashMap::new();
            let reason = loop {
                match dgram_conn.read_datagram().await {
                    Ok(bytes) => {
                        #[cfg(feature = "extras")]
                        if VoiceDatagram::is_voice_datagram(&bytes) {
                            if let Some(VoiceDatagram::Relayed {
                                origin,
                                sequence,
                                opus_frame,
                            }) = VoiceDatagram::decode(&bytes)
                            {
                                if let Some(store) = &safety {
                                    if store.is_chat_or_voice_suppressed(origin) {
                                        continue;
                                    }
                                }
                                let _ =
                                    voice_dgram_tx.send((origin.to_string(), sequence, opus_frame));
                            }
                            continue;
                        }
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
                        } else if let Some((origin, payload)) = decode_relayed_emote(&bytes) {
                            if let Some(store) = &safety {
                                if store.is_blocked_key_str(&origin) {
                                    continue;
                                }
                            }
                            let _ = dgram_emote_tx.send((origin, payload));
                        }
                    }
                    Err(e) => break format!("host datagram channel closed: {e}"),
                }
            };
            let _ = dgram_disconnect_tx.send_if_modified(|slot| {
                if slot.is_none() {
                    *slot = Some(reason);
                    true
                } else {
                    false
                }
            });
        });

        Ok(Self {
            host,
            delta,
            initial_bytes,
            snapshot_entities,
            doc,
            #[cfg(feature = "gossip")]
            world_session,
            #[cfg(not(feature = "gossip"))]
            chat_inbox,
            conn,
            send,
            status_rx: Mutex::new(status_rx),
            diff_tx,
            restore_tx,
            chat_tx,
            chat_rx: Mutex::new(chat_rx),
            avatar_tx,
            avatar_rx: Mutex::new(avatar_rx),
            emote_tx,
            #[cfg(feature = "extras")]
            voice_tx,
            #[cfg(feature = "extras")]
            voice_rx: Mutex::new(voice_rx),
            disconnect_rx,
            reader_task,
            dgram_task,
        })
    }

    /// Subscribe to notifications whenever the host fans out an admitted CRDT diff.
    pub fn subscribe_diffs(&self) -> broadcast::Receiver<()> {
        self.diff_tx.subscribe()
    }

    /// Subscribe to host-signed checkpoint rollback replacements.
    pub fn subscribe_checkpoint_restores(&self) -> broadcast::Receiver<loro::LoroDoc> {
        self.restore_tx.subscribe()
    }

    /// Subscribe to relayed 8-byte ephemeral emote datagrams from host and other peers.
    pub fn subscribe_emotes(&self) -> broadcast::Receiver<(String, [u8; EMOTE_DATAGRAM_LEN])> {
        self.emote_tx.subscribe()
    }

    /// Send an 8-byte ephemeral emote datagram to the host for relay.
    pub fn send_emote(&self, payload: &[u8; EMOTE_DATAGRAM_LEN]) -> Result<(), BoxError> {
        self.conn
            .send_datagram(bytes::Bytes::copy_from_slice(payload))?;
        Ok(())
    }

    /// Access the client-side [`WorldSession`] coordinating `PeerSafetyStore` filtering
    /// and the bounded 256-entry chat inbox.
    #[cfg(feature = "gossip")]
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
        #[cfg(feature = "gossip")]
        {
            self.world_session.drain_chat_messages()
        }
        #[cfg(not(feature = "gossip"))]
        {
            self.chat_inbox
                .lock()
                .map(|mut inbox| inbox.drain(..).collect())
                .unwrap_or_default()
        }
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

    /// Sends an ephemeral Opus voice frame over the unreliable QUIC datagram channel.
    /// Rejects empty or oversized (`> MAX_VOICE_OPUS_BYTES`) frames.
    #[cfg(feature = "extras")]
    pub fn send_voice_frame(&self, sequence: u32, opus_frame: &[u8]) -> Result<(), BoxError> {
        let encoded = VoiceDatagram::encode_direct(sequence, opus_frame)
            .ok_or("voice frame empty or exceeds MAX_VOICE_OPUS_BYTES")?;
        self.conn.send_datagram(bytes::Bytes::from(encoded))?;
        Ok(())
    }

    /// Subscribe to the bounded async stream of decoded, host-origin-stamped remote voice frames.
    /// Slow subscribers drop older frames (`RecvError::Lagged`) rather than growing memory.
    #[cfg(feature = "extras")]
    pub fn subscribe_voice(&self) -> broadcast::Receiver<(String, u32, Vec<u8>)> {
        self.voice_tx.subscribe()
    }

    /// Next relayed voice datagram: `(origin endpoint id, sequence, opus_frame)`.
    /// Frames from muted or blocked peers (when a `PeerSafetyStore` was supplied)
    /// are suppressed at ingress.
    #[cfg(feature = "extras")]
    pub async fn recv_voice(&self, window: Duration) -> Option<(String, u32, Vec<u8>)> {
        let mut rx = self.voice_rx.lock().await;
        let deadline = tokio::time::Instant::now() + window;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(frame)) => return Some(frame),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return None,
            }
        }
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

    /// Waits until the underlying host stream, datagram channel, or QUIC connection closes,
    /// returning a human-readable reason for the disconnect.
    pub async fn wait_disconnected(&self) -> String {
        let mut rx = self.disconnect_rx.clone();
        if let Some(reason) = rx.borrow().clone() {
            return reason;
        }
        tokio::select! {
            changed = rx.changed() => {
                match changed {
                    Ok(()) => rx
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| "host connection closed".to_string()),
                    Err(_) => "host connection closed".to_string(),
                }
            }
            err = self.conn.closed() => {
                format!("host connection closed: {err}")
            }
        }
    }

    pub async fn close(self) {
        self.reader_task.abort();
        self.dgram_task.abort();
        {
            let mut send = self.send.lock().await;
            let _ = send.finish();
        }
        self.conn.close(0u32.into(), b"done");
    }
}

impl Drop for PeerSession {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.dgram_task.abort();
    }
}

// ---- Framed MSG_SCRIPT_RPC transport over iroh bi-streams ----

/// ALPN protocol identifier for creator-hosted `MSG_SCRIPT_RPC` streams.
#[cfg(feature = "extras")]
pub const SCRIPT_RPC_ALPN: &[u8] = b"linkpoint-script-rpc/1";

/// Writes a length-prefixed `WireFrame` (starting with `MSG_SCRIPT_RPC`) to an `iroh` stream.
#[cfg(feature = "extras")]
pub async fn write_script_rpc_frame(
    send: &mut SendStream,
    frame_bytes: &[u8],
) -> Result<(), crate::protocol::ProtocolError> {
    if frame_bytes.first().copied() != Some(crate::protocol::MSG_SCRIPT_RPC) {
        return Err(crate::protocol::ProtocolError::Transport(
            "expected MSG_SCRIPT_RPC wire frame".into(),
        ));
    }
    if frame_bytes.len() > crate::protocol::MAX_FRAME_BYTES + 5 {
        return Err(crate::protocol::ProtocolError::FrameTooLarge {
            actual: frame_bytes.len(),
            max: crate::protocol::MAX_FRAME_BYTES,
        });
    }
    send.write_u32(frame_bytes.len() as u32)
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
    send.write_all(frame_bytes)
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
    let _ = send.finish();
    Ok(())
}

/// Reads a length-prefixed `MSG_SCRIPT_RPC` `WireFrame` from an `iroh` receive stream.
#[cfg(feature = "extras")]
pub async fn read_script_rpc_frame(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<Vec<u8>, crate::protocol::ProtocolError> {
    let len = recv
        .read_u32()
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?
        as usize;
    if len > crate::protocol::MAX_FRAME_BYTES + 5 {
        return Err(crate::protocol::ProtocolError::FrameTooLarge {
            actual: len,
            max: crate::protocol::MAX_FRAME_BYTES,
        });
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
    if buf.first().copied() != Some(crate::protocol::MSG_SCRIPT_RPC) {
        return Err(crate::protocol::ProtocolError::Transport(
            "expected MSG_SCRIPT_RPC wire frame".into(),
        ));
    }
    Ok(buf)
}

/// Serves a single incoming `SCRIPT_RPC_ALPN` connection on a creator node endpoint,
/// decoding the `WireFrame::ScriptRpc` request, invoking `handler`, and writing the
/// framed `MSG_SCRIPT_RPC` response back over the bi-stream.
#[cfg(feature = "extras")]
pub async fn serve_script_rpc_once<F>(
    endpoint: &Endpoint,
    handler: F,
) -> Result<(), crate::protocol::ProtocolError>
where
    F: FnOnce(crate::protocol::ScriptRpcMessage) -> crate::protocol::ScriptRpcMessage,
{
    let incoming = endpoint
        .accept()
        .await
        .ok_or_else(|| crate::protocol::ProtocolError::Transport("endpoint closed".into()))?;
    let conn = incoming
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
    let req_bytes = read_script_rpc_frame(&mut recv).await?;
    let crate::protocol::WireFrame::ScriptRpc(req_msg) =
        crate::protocol::WireFrame::decode(&req_bytes)?
    else {
        return Err(crate::protocol::ProtocolError::Transport(
            "expected ScriptRpc wire frame".into(),
        ));
    };
    let resp_msg = handler(req_msg);
    let resp_bytes = crate::protocol::WireFrame::ScriptRpc(resp_msg).encode()?;
    write_script_rpc_frame(&mut send, &resp_bytes).await?;
    // Allow the client to finish reading the framed response and close the connection
    // before dropping `conn` on the server side.
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    Ok(())
}

/// Real `iroh` QUIC implementation of [`crate::protocol::CreatorRpcTransport`]
/// sending framed `MSG_SCRIPT_RPC` messages over `SCRIPT_RPC_ALPN` bi-streams.
///
/// `submit_batch` spawns an asynchronous task onto the active Tokio runtime and
/// deposits decoded [`crate::abi::AsyncWasmResponse`] values into a non-blocking
/// inbox so the 30–60 Hz local prediction loop never blocks.
#[cfg(feature = "extras")]
#[derive(Clone)]
pub struct IrohCreatorRpcTransport {
    endpoint: Endpoint,
    timeout: Duration,
    inbox: Arc<std::sync::Mutex<std::collections::VecDeque<crate::abi::AsyncWasmResponse>>>,
}

#[cfg(feature = "extras")]
impl IrohCreatorRpcTransport {
    pub fn new(endpoint: Endpoint, timeout: Duration) -> Self {
        Self {
            endpoint,
            timeout,
            inbox: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
}

#[cfg(feature = "extras")]
impl crate::protocol::CreatorRpcTransport for IrohCreatorRpcTransport {
    fn submit_batch(
        &mut self,
        endpoint_id: &str,
        batch: crate::remote_wasm::RpcBatch,
    ) -> Result<(), crate::protocol::ProtocolError> {
        let frame_bytes = crate::protocol::WireFrame::ScriptRpc(
            crate::protocol::ScriptRpcMessage::AsyncBatchRequest {
                batch_id: batch.batch_id,
                item_id: batch.item_id,
                sent_at_ms: batch.sent_at_ms,
                envelopes: batch.envelopes,
            },
        )
        .encode()?;
        let this = self.clone();
        let target = endpoint_id.to_string();
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            crate::protocol::ProtocolError::Transport(
                "no active Tokio runtime for async MSG_SCRIPT_RPC dispatch".into(),
            )
        })?;
        handle.spawn(async move {
            if let Ok(resp_bytes) = this.exchange_script_rpc(&target, frame_bytes).await {
                if let Ok(crate::protocol::WireFrame::ScriptRpc(
                    crate::protocol::ScriptRpcMessage::AsyncBatchResponse { responses, .. },
                )) = crate::protocol::WireFrame::decode(&resp_bytes)
                {
                    if let Ok(mut guard) = this.inbox.lock() {
                        guard.extend(responses);
                    }
                }
            }
        });
        Ok(())
    }

    fn drain_responses(&mut self, _now_ms: u64) -> Vec<crate::abi::AsyncWasmResponse> {
        self.inbox
            .lock()
            .map(|mut guard| guard.drain(..).collect())
            .unwrap_or_default()
    }

    async fn exchange_script_rpc(
        &self,
        endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, crate::protocol::ProtocolError> {
        let ticket = EndpointTicket::from_str(endpoint_id)
            .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;
        let conn = tokio::time::timeout(
            self.timeout,
            self.endpoint
                .connect(ticket.endpoint_addr().clone(), SCRIPT_RPC_ALPN),
        )
        .await
        .map_err(|_| crate::protocol::ProtocolError::Transport("iroh connect timed out".into()))?
        .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;

        let (mut send, mut recv) = tokio::time::timeout(self.timeout, conn.open_bi())
            .await
            .map_err(|_| {
                crate::protocol::ProtocolError::Transport("iroh open_bi timed out".into())
            })?
            .map_err(|e| crate::protocol::ProtocolError::Transport(e.to_string()))?;

        write_script_rpc_frame(&mut send, &frame_bytes).await?;
        let resp = tokio::time::timeout(self.timeout, read_script_rpc_frame(&mut recv))
            .await
            .map_err(|_| {
                crate::protocol::ProtocolError::Transport(
                    "MSG_SCRIPT_RPC response timed out".into(),
                )
            })??;
        conn.close(0u32.into(), b"rpc-done");
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn circular_avatar_loop_emits_30_packets_along_circle() {
        let mut packets = Vec::new();
        let sent = send_circular_avatar_loop(|pkt| -> Result<(), ()> {
            packets.push(*pkt);
            Ok(())
        })
        .await;

        assert_eq!(sent, 30);
        assert_eq!(packets.len(), 30);
        for (idx, pkt) in packets.iter().enumerate() {
            let tick = (idx + 1) as u32;
            let angle = tick as f32 * 0.05;
            assert_eq!(pkt.tick, tick);
            assert!((pkt.pos[0] - angle.cos() * 64.0).abs() < 1e-5);
            assert!((pkt.pos[1] - angle.sin() * 64.0).abs() < 1e-5);
            assert_eq!(pkt.pos[2], 0.0);
            assert_eq!(pkt.rot, [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(pkt.vel, [0.0, 6.0, 0.0]);
            assert_eq!(pkt.flags, flags::GROUNDED);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn circular_avatar_loop_counts_only_successful_sends() {
        let mut calls = 0usize;
        let sent = send_circular_avatar_loop(|pkt| {
            calls += 1;
            if pkt.tick % 2 == 0 {
                Ok(())
            } else {
                Err("send failed")
            }
        })
        .await;

        assert_eq!(calls, 30);
        assert_eq!(sent, 15);
    }
}
