//! 1-to-1 P2P session (`iroh` QUIC streams + unreliable datagrams) with all
//! `LoroDoc` operations offloaded to [`CrdtWorker`].

use std::str::FromStr;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::crdt_worker::{CrdtHandle, CrdtWorker};

/// ALPN protocol identifier for 1-to-1 planet sessions.
pub const ALPN: &[u8] = b"planet-mvp/1";

/// 32-byte ephemeral avatar datagram: `[12B pos][16B rot][4B tick]` (little-endian).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    /// Serializes this packet to its 32-byte little-endian wire format.
    pub fn to_bytes(&self) -> [u8; 32] {
        let mut buf = [0u8; 32];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    /// Deserializes a 32-byte little-endian avatar datagram.
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != 32 {
            return None;
        }
        let f = |offset: usize| f32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(buf[28..32].try_into().unwrap());
        Some(Self {
            pos: [f(0), f(4), f(8)],
            rot: [f(12), f(16), f(20), f(24)],
            tick,
        })
    }
}

/// Hosts a 1-to-1 planet session, accepting one peer connection over `iroh`.
pub async fn run_host() -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;

    endpoint.online().await;
    let ticket = EndpointTicket::new(endpoint.addr());
    println!("Hosting planet! Share this ticket:\n\n{ticket}\n");

    let (crdt, diff_rx, worker_handle) = CrdtWorker::spawn(LoroDoc::new());
    crdt.apply_edit(|doc| {
        let world = doc.get_map("world");
        world.insert("seed", 42_i64)?;
        world.insert("radius", 50.0_f64)?;
        Ok(())
    })
    .await?;

    let incoming = endpoint.accept().await.expect("endpoint closed");
    let conn = incoming.await?;
    println!("Peer connected: {}", conn.remote_id());

    let (send, recv) = conn.accept_bi().await?;
    let res = run_session("host", conn, crdt, diff_rx, send, recv).await;
    let _ = worker_handle.await;
    res
}

/// Joins a 1-to-1 planet session using an [`EndpointTicket`].
pub async fn run_join(ticket_str: &str) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str)?;
    let endpoint = Endpoint::bind(presets::N0).await?;

    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await?;
    println!("Connected to host: {}", conn.remote_id());

    let (crdt, diff_rx, worker_handle) = CrdtWorker::spawn(LoroDoc::new());
    let (send, recv) = conn.open_bi().await?;
    let res = run_session("joiner", conn, crdt, diff_rx, send, recv).await;
    let _ = worker_handle.await;
    res
}

/// Runs a 1-to-1 planet session with all CRDT work offloaded to `crdt`.
///
/// - Awaits [`CrdtHandle::export_snapshot`] before sending the initial snapshot
///   on the QUIC stream.
/// - Awaits [`CrdtHandle::import`] in `crdt_reader` so the bounded worker
///   channel applies natural QUIC stream backpressure.
/// - Routes `edit_sim` mutations through [`CrdtHandle`].
/// - Aborts spawned tasks and drops all `CrdtHandle` clones on shutdown so the
///   blocking worker exits cleanly.
pub async fn run_session(
    role: &'static str,
    conn: Connection,
    crdt: CrdtHandle,
    mut diff_rx: mpsc::Receiver<Vec<u8>>,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    let snapshot = crdt.export_snapshot().await?;
    send.write_u32(snapshot.len() as u32).await?;
    send.write_all(&snapshot).await?;

    let crdt_writer = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if send.write_u32(diff.len() as u32).await.is_err() {
                break;
            }
            if send.write_all(&diff).await.is_err() {
                break;
            }
            debug!(bytes = diff.len(), "[CRDT SEND]");
        }
    });

    let recv_crdt = crdt.clone();
    let crdt_reader = tokio::spawn(async move {
        while let Ok(len) = recv.read_u32().await {
            let mut buf = vec![0u8; len as usize];
            if recv.read_exact(&mut buf).await.is_err() {
                break;
            }
            if let Err(e) = recv_crdt.import(buf).await {
                warn!(error = %e, bytes = len, "[CRDT ERR] failed to import diff");
            } else {
                debug!(bytes = len, "[CRDT RECV] imported diff");
            }
        }
    });

    let edit_crdt = crdt.clone();
    let edit_sim = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let key = format!("{role}_prop_{count}");
            if edit_crdt
                .insert_map_i64("props", key, count as i64)
                .await
                .is_err()
            {
                break;
            }
            count += 1;
        }
    });

    let res = run_datagram_loop(conn).await;

    crdt_writer.abort();
    crdt_reader.abort();
    edit_sim.abort();

    let _ = crdt_writer.await;
    let _ = crdt_reader.await;
    let _ = edit_sim.await;
    drop(crdt);

    res
}

/// Runs the 20 Hz unreliable avatar datagram send/receive loop.
pub async fn run_datagram_loop(conn: Connection) -> Result<()> {
    let recv_conn = conn.clone();

    let recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(bytes) = recv_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
                if pkt.tick > last_tick {
                    last_tick = pkt.tick;
                    if pkt.tick % 20 == 0 {
                        debug!(tick = pkt.tick, pos = ?pkt.pos, "[AVATAR]");
                    }
                }
            }
        }
    });

    let mut tick = 1_u32;
    let mut interval = tokio::time::interval(Duration::from_millis(50));
    loop {
        interval.tick().await;
        let angle = tick as f32 * 0.05;
        let pkt = AvatarPacket {
            pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        };

        if conn
            .send_datagram(Bytes::copy_from_slice(&pkt.to_bytes()))
            .is_err()
        {
            break;
        }
        tick += 1;
    }

    recv_task.abort();
    let _ = recv_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_round_trip_32_bytes() {
        let pkt = AvatarPacket {
            pos: [12.5, -3.25, 49.0],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 123_456,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32B packet");
        assert_eq!(decoded, pkt);
        assert!(AvatarPacket::from_bytes(&bytes[..31]).is_none());
    }
}
