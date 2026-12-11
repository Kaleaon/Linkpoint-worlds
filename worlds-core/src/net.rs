use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::EndpointId;
use iroh_gossip::{Event, GossipReceiver, GossipSender};
use loro::{ExportMode, LoroDoc};
use n0_future::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::sync::{CoalescerConfig, OutboundDiffCoalescer};

pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SYNC_REQ: u8 = 0x03;

/// 32-byte ephemeral avatar datagram for 1-to-1 QUIC sessions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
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

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 32 {
            return None;
        }
        let f = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
        Some(Self {
            pos: [f(0), f(4), f(8)],
            rot: [f(12), f(16), f(20), f(24)],
            tick,
        })
    }
}

/// 64-byte avatar frame for `iroh-gossip` swarms:
/// `[32B origin EndpointId][12B pos][16B rot][4B tick]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(1 + 64);
        buf.push(MSG_AVATAR_POS);
        buf.extend_from_slice(self.origin.as_bytes());
        for v in self.pos {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.rot {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&self.tick.to_le_bytes());
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != 64 {
            return None;
        }
        let origin_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let origin = EndpointId::from_bytes(&origin_bytes).ok()?;
        let f = |o: usize| f32::from_le_bytes(payload[o..o + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(payload[60..64].try_into().unwrap());
        Some(Self {
            origin,
            pos: [f(32), f(36), f(40)],
            rot: [f(44), f(48), f(52), f(56)],
            tick,
        })
    }
}

/// 1-to-1 QUIC session using a bounded, coalescing outbound CRDT diff queue.
pub async fn run_session(
    role: &'static str,
    conn: Connection,
    doc: Arc<LoroDoc>,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    let mut coalescer = OutboundDiffCoalescer::attach(
        Arc::clone(&doc),
        CoalescerConfig::quic_stream(),
    );
    let shared_vv = coalescer.shared_last_sent_vv();

    let snapshot = doc.export(ExportMode::Snapshot)?;
    send.write_u32(snapshot.len() as u32).await?;
    send.write_all(&snapshot).await?;

    let crdt_writer = tokio::spawn(async move {
        while let Ok(Some(payloads)) = coalescer.next_batch().await {
            for diff in payloads {
                if send.write_u32(diff.len() as u32).await.is_err() {
                    return;
                }
                if send.write_all(&diff).await.is_err() {
                    return;
                }
                println!("[CRDT SEND] {} bytes", diff.len());
            }
        }
    });

    let recv_doc = Arc::clone(&doc);
    let crdt_reader = tokio::spawn(async move {
        while let Ok(len) = recv.read_u32().await {
            let mut buf = vec![0u8; len as usize];
            if recv.read_exact(&mut buf).await.is_err() {
                break;
            }
            if let Err(e) = recv_doc.import(&buf) {
                eprintln!("[CRDT ERR] failed to import diff: {e}");
            } else {
                let vv = recv_doc.oplog_vv();
                shared_vv.lock().unwrap().merge(&vv);
                println!(
                    "[CRDT RECV] {} bytes -> scene props: {:?}",
                    len,
                    recv_doc.get_map("props").get_deep_value()
                );
            }
        }
    });

    let edit_doc = Arc::clone(&doc);
    let edit_task = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let props = edit_doc.get_map("props");
            let key = format!("{role}_{count}");
            let _ = props.insert(&key, count as i64);
            edit_doc.commit();
            count += 1;
        }
    });

    let recv_conn = conn.clone();
    let recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(dgram) = recv_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::from_bytes(&dgram) {
                if pkt.tick > last_tick {
                    last_tick = pkt.tick;
                    if pkt.tick % 20 == 0 {
                        println!("[AVATAR RECV tick={}] pos={:?}", pkt.tick, pkt.pos);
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

    crdt_writer.abort();
    crdt_reader.abort();
    edit_task.abort();
    recv_task.abort();
    Ok(())
}

/// Multi-peer `iroh-gossip` swarm using a bounded, coalescing, size-splitting
/// outbound CRDT diff queue.
pub async fn run_planet_swarm(
    role: &'static str,
    my_id: EndpointId,
    doc: Arc<LoroDoc>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
) -> Result<()> {
    let mut coalescer = OutboundDiffCoalescer::attach(
        Arc::clone(&doc),
        CoalescerConfig::gossip(),
    );
    let shared_vv = coalescer.shared_last_sent_vv();

    println!("Waiting to join gossip swarm...");
    receiver.joined().await?;
    println!("Joined swarm as {my_id}!");

    if role == "joiner" {
        sender.broadcast(Bytes::from_static(&[MSG_SYNC_REQ])).await?;
    }

    let diff_sender = sender.clone();
    let crdt_out_task = tokio::spawn(async move {
        while let Ok(Some(payloads)) = coalescer.next_batch().await {
            for diff in payloads {
                let mut framed = Vec::with_capacity(1 + diff.len());
                framed.push(MSG_CRDT_DIFF);
                framed.extend_from_slice(&diff);
                if diff_sender.broadcast(Bytes::from(framed)).await.is_err() {
                    return;
                }
            }
        }
    });

    let avatar_sender = sender.clone();
    let avatar_out_task = tokio::spawn(async move {
        let mut tick = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_millis(66));
        loop {
            interval.tick().await;
            let angle = tick as f32 * 0.05;
            let frame = AvatarFrame {
                origin: my_id,
                pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick,
            };
            let _ = avatar_sender.broadcast(frame.encode()).await;
            tick += 1;
        }
    });

    let edit_doc = Arc::clone(&doc);
    let edit_sim = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(4));
        loop {
            interval.tick().await;
            let props = edit_doc.get_map("props");
            let key = format!("{}_{}", &my_id.to_string()[..6], count);
            let _ = props.insert(&key, count as i64);
            edit_doc.commit();
            count += 1;
        }
    });

    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();

    while let Some(event) = receiver.next().await {
        if let Event::Received(msg) = event? {
            let Some((&tag, payload)) = msg.content.split_first() else {
                continue;
            };

            match tag {
                MSG_CRDT_DIFF => {
                    if doc.import(payload).is_ok() {
                        let vv = doc.oplog_vv();
                        shared_vv.lock().unwrap().merge(&vv);
                        println!(
                            "[CRDT] merged {}B diff -> props: {:?}",
                            payload.len(),
                            doc.get_map("props").get_deep_value()
                        );
                    }
                }
                MSG_AVATAR_POS => {
                    if let Some(frame) = AvatarFrame::decode(payload) {
                        let entry = last_ticks.entry(frame.origin).or_insert(0);
                        if frame.tick > *entry {
                            *entry = frame.tick;
                            if frame.tick % 15 == 0 {
                                println!(
                                    "[AVATAR {} tick={}] pos={:?}",
                                    &frame.origin.to_string()[..6],
                                    frame.tick,
                                    frame.pos
                                );
                            }
                        }
                    }
                }
                MSG_SYNC_REQ => {
                    if let Ok(snap) = doc.export(ExportMode::Snapshot) {
                        let mut framed = Vec::with_capacity(1 + snap.len());
                        framed.push(MSG_CRDT_DIFF);
                        framed.extend_from_slice(&snap);
                        let _ = sender.broadcast(Bytes::from(framed)).await;
                    }
                }
                _ => {}
            }
        }
    }

    crdt_out_task.abort();
    avatar_out_task.abort();
    edit_sim.abort();
    Ok(())
}
