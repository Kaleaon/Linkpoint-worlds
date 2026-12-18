//! Wire formats for ephemeral avatar datagrams and low-frequency gossip messages.
//!
//! Dual-channel rule:
//! - High-frequency avatar transforms (20–30 Hz close, 10 Hz mid) travel strictly
//!   as 32-byte `AvatarPacket` frames over direct `iroh` QUIC unreliable datagrams.
//! - `iroh-gossip` carries only persistent `LoroDoc` diffs (`MSG_CRDT_DIFF`),
//!   version-vector delta sync requests/responses (`MSG_SYNC_REQ`, `MSG_SYNC_RESP`),
//!   and 1–2 Hz coarse presence heartbeats (`MSG_PRESENCE`).

use bytes::Bytes;
use iroh::EndpointId;

pub use crate::swarm::{SyncRequest, SyncResponse};

/// Dedicated ALPN for direct P2P unreliable avatar datagram links.
pub const AVATAR_DATAGRAM_ALPN: &[u8] = b"linkpoint-worlds/avatar-dgram/1";

/// Minimum QUIC datagram MTU (RFC 9000); avatar packets must stay well below this.
pub const QUIC_MIN_MTU: usize = 1200;

/// Gossip message tag for persistent `LoroDoc` CRDT diffs and snapshots.
pub const MSG_CRDT_DIFF: u8 = 0x01;

/// Gossip message tag for 1–2 Hz coarse presence heartbeats (peer position + EndpointId).
pub const MSG_PRESENCE: u8 = 0x02;

/// Gossip message tag requesting a version-vector delta sync from the elected swarm responder.
pub const MSG_SYNC_REQ: u8 = 0x03;

/// Gossip message tag carrying a targeted version-vector delta sync response.
pub const MSG_SYNC_RESP: u8 = 0x04;

/// Fixed-size 32-byte ephemeral avatar transform packet sent over QUIC datagrams.
///
/// Layout (little-endian):
/// - bytes `0..12`:  `pos: [f32; 3]`
/// - bytes `12..28`: `rot: [f32; 4]` (quaternion `[x, y, z, w]`)
/// - bytes `28..32`: `tick: u32`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    /// Exact encoded wire size in bytes.
    pub const SIZE: usize = 32;

    /// Encodes the packet into a 32-byte little-endian array.
    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    /// Decodes a 32-byte little-endian slice into an `AvatarPacket`.
    /// Returns `None` if `buf.len() != 32` or any float component is non-finite.
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != Self::SIZE {
            return None;
        }
        let read_f32 = |offset: usize| -> Option<f32> {
            let val = f32::from_le_bytes(buf[offset..offset + 4].try_into().ok()?);
            val.is_finite().then_some(val)
        };
        let pos = [read_f32(0)?, read_f32(4)?, read_f32(8)?];
        let rot = [read_f32(12)?, read_f32(16)?, read_f32(20)?, read_f32(24)?];
        let tick = u32::from_le_bytes(buf[28..32].try_into().ok()?);
        Some(Self { pos, rot, tick })
    }
}

/// Monotonic tick filter for a single remote peer's incoming `AvatarPacket` stream.
///
/// Accepts strictly newer ticks (`pkt.tick > last_tick`) and drops stale,
/// duplicate, or out-of-order datagrams (`pkt.tick <= last_tick`) without
/// stalling newer frames.
#[derive(Debug, Clone, Default)]
pub struct TickFilter {
    last_tick: Option<u32>,
    accepted: u64,
    dropped: u64,
}

impl TickFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates an incoming packet. Returns `true` if accepted (`pkt.tick > last_tick`
    /// or first packet), `false` if dropped as stale/out-of-order.
    pub fn accept(&mut self, pkt: &AvatarPacket) -> bool {
        match self.last_tick {
            Some(prev) if pkt.tick <= prev => {
                self.dropped += 1;
                false
            }
            _ => {
                self.last_tick = Some(pkt.tick);
                self.accepted += 1;
                true
            }
        }
    }

    pub fn last_tick(&self) -> Option<u32> {
        self.last_tick
    }

    pub fn accepted_count(&self) -> u64 {
        self.accepted
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped
    }
}

/// Low-frequency (1–2 Hz) coarse presence heartbeat broadcast over `iroh-gossip`.
///
/// Wire layout (49 bytes total including 1-byte `MSG_PRESENCE` tag):
/// - byte  `0`:      `MSG_PRESENCE` (`0x02`)
/// - bytes `1..33`:  `origin: EndpointId` (32-byte Ed25519 public key)
/// - bytes `33..45`: `pos: [f32; 3]` (little-endian)
/// - bytes `45..49`: `seq: u32` (little-endian monotonic heartbeat sequence)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresenceHeartbeat {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub seq: u32,
}

impl PresenceHeartbeat {
    /// Payload size excluding the 1-byte gossip message tag.
    pub const PAYLOAD_SIZE: usize = 48;
    /// Full framed size including the 1-byte gossip message tag.
    pub const FRAMED_SIZE: usize = 1 + Self::PAYLOAD_SIZE;

    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(Self::FRAMED_SIZE);
        buf.push(MSG_PRESENCE);
        buf.extend_from_slice(self.origin.as_bytes());
        for v in self.pos {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&self.seq.to_le_bytes());
        Bytes::from(buf)
    }

    pub fn decode_payload(payload: &[u8]) -> Option<Self> {
        if payload.len() != Self::PAYLOAD_SIZE {
            return None;
        }
        let origin_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let origin = EndpointId::from_bytes(&origin_bytes).ok()?;
        let read_f32 = |offset: usize| -> Option<f32> {
            let val = f32::from_le_bytes(payload[offset..offset + 4].try_into().ok()?);
            val.is_finite().then_some(val)
        };
        let pos = [read_f32(32)?, read_f32(36)?, read_f32(40)?];
        let seq = u32::from_le_bytes(payload[44..48].try_into().ok()?);
        Some(Self { origin, pos, seq })
    }
}

/// Framed gossip messages allowed on the `iroh-gossip` topic.
#[derive(Debug, Clone, PartialEq)]
pub enum GossipMessage {
    CrdtDiff(Vec<u8>),
    Presence(PresenceHeartbeat),
    SyncReq(SyncRequest),
    SyncResp(SyncResponse),
}

impl GossipMessage {
    pub fn encode(&self) -> Bytes {
        match self {
            GossipMessage::CrdtDiff(diff) => {
                let mut buf = Vec::with_capacity(1 + diff.len());
                buf.push(MSG_CRDT_DIFF);
                buf.extend_from_slice(diff);
                Bytes::from(buf)
            }
            GossipMessage::Presence(hb) => hb.encode(),
            GossipMessage::SyncReq(req) => req.encode(),
            GossipMessage::SyncResp(resp) => resp.encode(),
        }
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let (&tag, payload) = data.split_first()?;
        match tag {
            MSG_CRDT_DIFF => Some(GossipMessage::CrdtDiff(payload.to_vec())),
            MSG_PRESENCE => PresenceHeartbeat::decode_payload(payload).map(GossipMessage::Presence),
            MSG_SYNC_REQ => SyncRequest::decode(payload).map(GossipMessage::SyncReq),
            MSG_SYNC_RESP => SyncResponse::decode(payload).map(GossipMessage::SyncResp),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[test]
    fn avatar_packet_round_trip_and_mtu() {
        const {
            assert!(AvatarPacket::SIZE == 32);
            assert!(AvatarPacket::SIZE < QUIC_MIN_MTU);
        }

        let pkt = AvatarPacket {
            pos: [12.5, -3.25, 48.0],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 42_001,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32B packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn avatar_packet_rejects_invalid_length_and_nan() {
        assert!(AvatarPacket::from_bytes(&[0u8; 31]).is_none());
        assert!(AvatarPacket::from_bytes(&[0u8; 33]).is_none());

        let mut bad = AvatarPacket {
            pos: [f32::NAN, 0.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 1,
        }
        .to_bytes();
        assert!(AvatarPacket::from_bytes(&bad).is_none());

        bad[0..4].copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(AvatarPacket::from_bytes(&bad).is_none());
    }

    #[test]
    fn tick_filter_drops_stale_and_out_of_order_without_blocking_newer() {
        let mut filter = TickFilter::new();
        let make = |tick| AvatarPacket {
            pos: [tick as f32, 0.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        };

        assert!(filter.accept(&make(1)));
        assert!(filter.accept(&make(5)));
        // Stale / out-of-order / duplicate packets are dropped
        assert!(!filter.accept(&make(5)));
        assert!(!filter.accept(&make(4)));
        assert!(!filter.accept(&make(2)));
        assert!(!filter.accept(&make(0)));
        // Newer packet still accepted immediately without blocking
        assert!(filter.accept(&make(6)));
        assert!(filter.accept(&make(100)));

        assert_eq!(filter.last_tick(), Some(100));
        assert_eq!(filter.accepted_count(), 4);
        assert_eq!(filter.dropped_count(), 4);
    }

    #[test]
    fn gossip_message_round_trip() {
        let id = SecretKey::from_bytes(&[7u8; 32]).public();
        let hb = PresenceHeartbeat {
            origin: id,
            pos: [1.0, 2.0, 3.0],
            seq: 99,
        };
        let encoded = GossipMessage::Presence(hb).encode();
        assert_eq!(encoded.len(), PresenceHeartbeat::FRAMED_SIZE);
        assert_eq!(
            GossipMessage::decode(&encoded),
            Some(GossipMessage::Presence(hb))
        );

        let diff = GossipMessage::CrdtDiff(vec![1, 2, 3, 4]);
        assert_eq!(GossipMessage::decode(&diff.encode()), Some(diff));

        let doc = loro::LoroDoc::new();
        doc.get_map("props").insert("k", 7_i64).unwrap();
        doc.commit();
        let req = GossipMessage::SyncReq(SyncRequest {
            requester: id,
            attempt: 2,
            version_vector: doc.oplog_vv(),
        });
        let req_encoded = req.encode();
        assert_eq!(req_encoded[0], MSG_SYNC_REQ);
        assert_eq!(GossipMessage::decode(&req_encoded), Some(req));

        let resp = GossipMessage::SyncResp(SyncResponse {
            requester: id,
            attempt: 2,
            nonce: 42,
            delta: vec![9, 8, 7, 6],
        });
        let resp_encoded = resp.encode();
        assert_eq!(resp_encoded[0], MSG_SYNC_RESP);
        assert_eq!(GossipMessage::decode(&resp_encoded), Some(resp));

        // Legacy 1-byte SyncReq and truncated SyncResp must be rejected.
        assert_eq!(GossipMessage::decode(&[MSG_SYNC_REQ]), None);
        assert_eq!(GossipMessage::decode(&[MSG_SYNC_RESP, 1, 2, 3]), None);
    }
}
