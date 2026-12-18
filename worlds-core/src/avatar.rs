use bytes::Bytes;
use iroh::EndpointId;

use crate::envelope::MSG_AVATAR_POS;

/// 32-byte unreliable avatar movement datagram for 1-to-1 `planet-mvp` sessions.
/// Intentionally free of CRDT capability verification overhead so 20-30 Hz movement stays smooth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    /// Exact encoded wire size in bytes.
    pub const SIZE: usize = 32;
    /// Alias for the exact encoded wire size in bytes.
    pub const WIRE_LEN: usize = Self::SIZE;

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

/// 64-byte gossip avatar frame: `[32B origin EndpointId][12B pos][16B rot][4B tick]`.
/// Intentionally free of CRDT capability verification overhead so 20-30 Hz movement stays smooth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: EndpointId,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    pub const PAYLOAD_LEN: usize = 64;

    pub fn encode(&self) -> Bytes {
        let pkt = AvatarPacket {
            pos: self.pos,
            rot: self.rot,
            tick: self.tick,
        };
        let mut buf = Vec::with_capacity(1 + Self::PAYLOAD_LEN);
        buf.push(MSG_AVATAR_POS);
        buf.extend_from_slice(self.origin.as_bytes());
        buf.extend_from_slice(&pkt.to_bytes());
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != Self::PAYLOAD_LEN {
            return None;
        }
        let origin_bytes: [u8; 32] = payload[0..32].try_into().ok()?;
        let origin = EndpointId::from_bytes(&origin_bytes).ok()?;
        let pkt = AvatarPacket::from_bytes(&payload[32..64])?;
        Some(Self {
            origin,
            pos: pkt.pos,
            rot: pkt.rot,
            tick: pkt.tick,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[test]
    fn avatar_packet_round_trip_and_constants() {
        const {
            assert!(AvatarPacket::SIZE == 32);
            assert!(AvatarPacket::WIRE_LEN == 32);
        }

        let pkt = AvatarPacket {
            pos: [12.5, -3.25, 48.0],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 42_001,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), AvatarPacket::SIZE);
        assert_eq!(AvatarPacket::from_bytes(&bytes), Some(pkt));
        assert!(AvatarPacket::from_bytes(&bytes[..31]).is_none());
        assert!(AvatarPacket::from_bytes(&[0u8; 33]).is_none());
    }

    #[test]
    fn avatar_packet_rejects_non_finite_floats() {
        let base = AvatarPacket {
            pos: [1.0, 2.0, 3.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 7,
        };

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for i in 0..3 {
                let mut pkt = base;
                pkt.pos[i] = non_finite;
                assert!(AvatarPacket::from_bytes(&pkt.to_bytes()).is_none());
            }
            for i in 0..4 {
                let mut pkt = base;
                pkt.rot[i] = non_finite;
                assert!(AvatarPacket::from_bytes(&pkt.to_bytes()).is_none());
            }
        }
    }

    #[test]
    fn avatar_frame_round_trip_and_rejects_non_finite_floats() {
        const {
            assert!(AvatarFrame::PAYLOAD_LEN == 64);
        }

        let origin = SecretKey::from_bytes(&[9u8; 32]).public();
        let frame = AvatarFrame {
            origin,
            pos: [10.0, -20.5, 30.25],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 1 + AvatarFrame::PAYLOAD_LEN);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        assert_eq!(AvatarFrame::decode(&encoded[1..]), Some(frame));
        assert!(AvatarFrame::decode(&encoded[1..64]).is_none());
        assert!(AvatarFrame::decode(&[0u8; 65]).is_none());

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let bad_pos = AvatarFrame {
                pos: [non_finite, 0.0, 0.0],
                ..frame
            };
            assert!(AvatarFrame::decode(&bad_pos.encode()[1..]).is_none());

            let bad_rot = AvatarFrame {
                rot: [0.0, 0.0, 0.0, non_finite],
                ..frame
            };
            assert!(AvatarFrame::decode(&bad_rot.encode()[1..]).is_none());
        }
    }
}
