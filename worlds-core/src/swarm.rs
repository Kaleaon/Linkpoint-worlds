//! Multi-peer swarm networking (`iroh-gossip`) with bounded [`CrdtWorker`]
//! offloaded gossip loops (`run_planet_swarm`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::EndpointId;
use iroh_gossip::{Event, GossipReceiver, GossipSender, TopicId};
use n0_future::StreamExt;
use tokio::sync::{mpsc, Notify};
use tracing::{debug, warn};

use crate::crdt_worker::{CrdtHandle, TryImportError};

/// Default gossip topic for personal planet swarms.
pub const PLANET_TOPIC: TopicId = TopicId::from_bytes([7u8; 32]);

/// Gossip frame tag for live incremental CRDT diffs.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Gossip frame tag for ephemeral 64-byte [`AvatarFrame`] payloads.
pub const MSG_AVATAR_POS: u8 = 0x02;
/// Wire tag requesting a full CRDT snapshot broadcast from existing peers
/// (used by [`run_planet_swarm`]).
pub const MSG_SYNC_REQ: u8 = 0x03;

/// 64-byte avatar frame payload: `[32B origin EndpointId][12B pos][16B rot][4B tick]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    /// Encodes the frame with a leading [`MSG_AVATAR_POS`] tag (65 bytes total).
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

    /// Decodes a 64-byte avatar frame payload (after stripping the tag byte).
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

/// Coalesces overlapping `MSG_SYNC_REQ` bursts so at most one snapshot export
/// and broadcast is in flight at any time, preventing snapshot floods from
/// saturating the bounded [`crate::crdt_worker::CrdtWorker`] channel or worker
/// thread.
#[derive(Clone, Default)]
pub struct SyncCoalescer {
    in_flight: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// RAII guard that releases [`SyncCoalescer`] when an in-flight snapshot
/// operation completes or is cancelled.
pub struct SyncGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

impl SyncCoalescer {
    /// Creates a new [`SyncCoalescer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests a snapshot export. Returns `true` if a new export was scheduled
    /// or `false` if this request was coalesced into an already in-flight
    /// snapshot export.
    pub fn request(&self) -> bool {
        if !self.in_flight.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
            true
        } else {
            false
        }
    }

    /// Waits for the next coalesced sync request and returns an RAII
    /// [`SyncGuard`] that clears the in-flight flag when dropped.
    pub async fn wait_for_request(&self) -> SyncGuard {
        self.notify.notified().await;
        SyncGuard {
            in_flight: Arc::clone(&self.in_flight),
        }
    }
}

/// Runs the multi-peer planet gossip swarm with all CRDT work offloaded to
/// `crdt`.
///
/// - Incoming `MSG_CRDT_DIFF` messages are submitted via
///   [`CrdtHandle::try_import`]; excess diffs are dropped with a warning if the
///   bounded channel fills so `MSG_AVATAR_POS` decoding never blocks.
/// - Overlapping `MSG_SYNC_REQ` messages are coalesced via [`SyncCoalescer`]
///   and exported asynchronously on a dedicated broadcast task.
/// - Local `edit_sim` mutations route through [`CrdtHandle`].
/// - On shutdown, all spawned tasks are aborted and awaited and `CrdtHandle` is
///   dropped so the blocking worker exits cleanly.
pub async fn run_planet_swarm(
    role: &'static str,
    my_id: EndpointId,
    crdt: CrdtHandle,
    mut diff_rx: mpsc::Receiver<Vec<u8>>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
) -> Result<()> {
    println!("Waiting to join gossip swarm...");
    receiver.joined().await?;
    println!("Joined swarm as {my_id}!");

    if role == "joiner" {
        sender
            .broadcast(Bytes::from_static(&[MSG_SYNC_REQ]))
            .await?;
    }

    let diff_sender = sender.clone();
    let crdt_out_task = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            let mut framed = Vec::with_capacity(1 + diff.len());
            framed.push(MSG_CRDT_DIFF);
            framed.extend_from_slice(&diff);
            let _ = diff_sender.broadcast(Bytes::from(framed)).await;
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

    let edit_crdt = crdt.clone();
    let edit_sim = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(4));
        loop {
            interval.tick().await;
            let key = format!("{}_{}", &my_id.to_string()[..6], count);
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

    let sync_coalescer = SyncCoalescer::new();
    let sync_task_coalescer = sync_coalescer.clone();
    let sync_crdt = crdt.clone();
    let sync_sender = sender.clone();
    let sync_task = tokio::spawn(async move {
        loop {
            let _guard = sync_task_coalescer.wait_for_request().await;
            match sync_crdt.export_snapshot().await {
                Ok(snap) => {
                    let mut framed = Vec::with_capacity(1 + snap.len());
                    framed.push(MSG_CRDT_DIFF);
                    framed.extend_from_slice(&snap);
                    let _ = sync_sender.broadcast(Bytes::from(framed)).await;
                }
                Err(err) => {
                    warn!(error = %err, "snapshot export failed in swarm sync task");
                    break;
                }
            }
        }
    });

    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();

    while let Some(event) = receiver.next().await {
        if let Event::Received(msg) = event? {
            let Some((&tag, payload)) = msg.content.split_first() else {
                continue;
            };

            match tag {
                MSG_CRDT_DIFF => match crdt.try_import(payload.to_vec()) {
                    Ok(()) => {
                        debug!(bytes = payload.len(), "[CRDT] queued gossip diff import");
                    }
                    Err(TryImportError::Full) => {
                        warn!(
                            bytes = payload.len(),
                            "CRDT worker channel full; dropping excess gossip MSG_CRDT_DIFF"
                        );
                    }
                    Err(TryImportError::Closed) => {
                        warn!("CRDT worker closed while receiving gossip MSG_CRDT_DIFF");
                        break;
                    }
                },
                MSG_AVATAR_POS => {
                    if let Some(frame) = AvatarFrame::decode(payload) {
                        let entry = last_ticks.entry(frame.origin).or_insert(0);
                        if frame.tick > *entry {
                            *entry = frame.tick;
                            if frame.tick % 15 == 0 {
                                debug!(
                                    origin = %&frame.origin.to_string()[..6],
                                    tick = frame.tick,
                                    pos = ?frame.pos,
                                    "[AVATAR]"
                                );
                            }
                        }
                    }
                }
                MSG_SYNC_REQ if !sync_coalescer.request() => {
                    debug!("coalesced overlapping MSG_SYNC_REQ into in-flight snapshot export");
                }
                _ => {}
            }
        }
    }

    crdt_out_task.abort();
    avatar_out_task.abort();
    edit_sim.abort();
    sync_task.abort();

    let _ = crdt_out_task.await;
    let _ = avatar_out_task.await;
    let _ = edit_sim.await;
    let _ = sync_task.await;
    drop(crdt);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_frame_round_trip_65_bytes() {
        let secret = iroh::SecretKey::from_bytes(&[42u8; 32]);
        let origin = secret.public();
        let frame = AvatarFrame {
            origin,
            pos: [1.0, 2.0, 3.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 65);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        let decoded = AvatarFrame::decode(&encoded[1..]).expect("valid 64B payload");
        assert_eq!(decoded, frame);
        assert!(AvatarFrame::decode(&encoded[1..64]).is_none());
    }
}
