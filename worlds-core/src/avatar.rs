//! Ephemeral avatar frame helpers delegating to the canonical 48-byte
//! [`crate::packet::AvatarPacket`] codec.

use bytes::Bytes;
use iroh::EndpointId;

use crate::envelope::MSG_AVATAR_POS;
pub use crate::packet::{AvatarPacket, AVATAR_PACKET_LEN};

/// 80-byte gossip avatar frame payload: `[32B origin EndpointId][48B AvatarPacket]`.
/// Intentionally free of CRDT capability verification overhead so 20-30 Hz movement stays smooth.
/// Delegates payload encoding and finite/unit-quaternion validation to [`AvatarPacket`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub packet: AvatarPacket,
}

impl AvatarFrame {
    /// Exact payload length excluding the 1-byte `MSG_AVATAR_POS` tag (`32 + 48 = 80` bytes).
    pub const PAYLOAD_LEN: usize = 32 + AVATAR_PACKET_LEN;

    pub const fn new(origin: EndpointId, packet: AvatarPacket) -> Self {
        Self { origin, packet }
    }

    pub fn encode(&self) -> Bytes {
        let mut buf = Vec::with_capacity(1 + Self::PAYLOAD_LEN);
        buf.push(MSG_AVATAR_POS);
        buf.extend_from_slice(self.origin.as_bytes());
        buf.extend_from_slice(&self.packet.encode());
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != Self::PAYLOAD_LEN {
            return None;
        }
        let origin_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let origin = EndpointId::from_bytes(&origin_bytes).ok()?;
        let packet = AvatarPacket::decode(&payload[32..])?;
        Some(Self { origin, packet })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[test]
    fn avatar_packet_round_trip_and_constants() {
        const {
            assert!(AvatarPacket::SIZE == 48);
            assert!(AVATAR_PACKET_LEN == 48);
        }

        let pkt = AvatarPacket::from_pose(
            [12.5, -3.25, 48.0],
            [0.0, 0.70710677, 0.0, 0.70710677],
            42_001,
        );
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), AvatarPacket::SIZE);
        assert_eq!(AvatarPacket::decode(&bytes), Some(pkt));
        assert!(AvatarPacket::decode(&bytes[..47]).is_none());
        assert!(AvatarPacket::decode(&[0u8; 49]).is_none());
    }

    #[test]
    fn avatar_packet_rejects_non_finite_floats() {
        let base = AvatarPacket::from_pose([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 7);

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for i in 0..3 {
                let mut pkt = base;
                pkt.pos[i] = non_finite;
                assert!(AvatarPacket::decode(&pkt.encode()).is_none());
            }
            for i in 0..4 {
                let mut pkt = base;
                pkt.rot[i] = non_finite;
                assert!(AvatarPacket::decode(&pkt.encode()).is_none());
            }
        }
    }

    #[test]
    fn avatar_frame_round_trip_and_rejects_non_finite_floats() {
        const {
            assert!(AvatarFrame::PAYLOAD_LEN == 80);
        }

        let origin = SecretKey::from_bytes(&[9u8; 32]).public();
        let frame = AvatarFrame::new(
            origin,
            AvatarPacket::from_pose([10.0, -20.5, 30.25], [0.0, 0.0, 0.0, 1.0], 99),
        );
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 1 + AvatarFrame::PAYLOAD_LEN);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        assert_eq!(AvatarFrame::decode(&encoded[1..]), Some(frame));
        assert!(AvatarFrame::decode(&encoded[1..80]).is_none());
        assert!(AvatarFrame::decode(&[0u8; 81]).is_none());

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut bad_pos = frame;
            bad_pos.packet.pos = [non_finite, 0.0, 0.0];
            assert!(AvatarFrame::decode(&bad_pos.encode()[1..]).is_none());

            let mut bad_rot = frame;
            bad_rot.packet.rot = [0.0, 0.0, 0.0, non_finite];
            assert!(AvatarFrame::decode(&bad_rot.encode()[1..]).is_none());
        }
    }
}
