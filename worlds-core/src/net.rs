//! iroh transport: host/join by ticket, CRDT snapshot+diff over a reliable
//! bidirectional stream, avatar packets over unreliable datagrams.
//! Admission is enforced host-side on every inbound diff, attributed to the
//! authenticated endpoint key of the connection (ARCHITECTURE §3.1).

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{presets, Connection};
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::packet::{flags, AvatarPacket};
use crate::world_doc::WorldDoc;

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

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub async fn bind_host() -> Result<Endpoint, BoxError> {
    let ep = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    ep.online().await;
    Ok(ep)
}

/// Bind without relays/discovery for localhost proofs: the ticket carries
/// direct addresses, so two processes on one machine connect peer-to-peer
/// with no external service involved.
pub async fn bind_local() -> Result<Endpoint, BoxError> {
    bind_local_port(18806).await
}

async fn bind_local_port(port: u16) -> Result<Endpoint, BoxError> {
    let ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        // Fixed localhost port (family rule: Track B = 18806) so the ticket
        // carries a concrete direct address; an unspecified bind with no
        // discovery/relay would leave the ticket undialable.
        .bind_addr((std::net::Ipv4Addr::LOCALHOST, port))?
        .bind()
        .await?;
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
    let mut builder = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Custom(relay_map))
        .clear_ip_transports();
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
        let mut last_tick = 0u32;
        while let Ok(bytes) = dgram_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                count += 1;
                last_tick = pkt.tick;
            }
        }
        (count, last_tick)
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
        bind_local_port(18807).await?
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
