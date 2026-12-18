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
