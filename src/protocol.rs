//! Wire protocol constants and 32-byte ephemeral AvatarPacket codec.
//!
//! Persistent world state (`WorldCrdt` / `LoroDoc`) travels exclusively over
//! reliable bidirectional QUIC streams as length-prefixed (`u32` big-endian)
//! snapshots and incremental diffs.
//!
//! Ephemeral avatar movement (20-30 Hz) travels exclusively over unreliable
//! QUIC datagrams and is NEVER written into `LoroDoc`.

/// Application-Layer Protocol Negotiation identifier for the vertical slice.
pub const ALPN: &[u8] = b"linkpoint-worlds/mvp/1";

/// Maximum total peers in a serverless host-star P2P session (host + up to 7 guests).
pub const MAX_PEERS: usize = 8;

/// Exact byte size of an ephemeral `AvatarPacket`.
pub const AVATAR_PACKET_BYTES: usize = 32;

/// Exact byte size of a length-tagged ephemeral `EmotePacket`.
pub const EMOTE_PACKET_BYTES: usize = 8;

/// Magic tag byte identifying an [`EmotePacket`] datagram payload.
pub const EMOTE_PACKET_TAG: u8 = 0xE1;

/// Flag bit inside [`EmotePacket::flags`] indicating active voice transmission (`VOICE_ACTIVE`).
pub const EMOTE_FLAG_VOICE_ACTIVE: u8 = 1 << 0;

/// Flag bit inside [`EmotePacket::flags`] indicating the peer is typing in chat.
pub const EMOTE_FLAG_TYPING: u8 = 1 << 1;

/// Core non-verbal emote gestures exchanged over unreliable QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum EmoteKind {
    #[default]
    None = 0,
    Wave = 1,
    Nod = 2,
    Cheer = 3,
    Clap = 4,
    Sit = 5,
    Shrug = 6,
}

impl EmoteKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw & 0x0F {
            1 => Self::Wave,
            2 => Self::Nod,
            3 => Self::Cheer,
            4 => Self::Clap,
            5 => Self::Sit,
            6 => Self::Shrug,
            _ => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Wave => "Wave",
            Self::Nod => "Nod",
            Self::Cheer => "Cheer",
            Self::Clap => "Clap",
            Self::Sit => "Sit",
            Self::Shrug => "Shrug",
        }
    }
}

/// Ephemeral 8-byte length-tagged emote & presence-flag datagram.
///
/// Distinct in length from 32-byte [`AvatarPacket`] so v1 clients safely ignore it,
/// and never written into `LoroDoc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmotePacket {
    pub emote_id: u8,
    pub expression_id: u8,
    pub flags: u8,
    pub tick: u32,
}

impl EmotePacket {
    pub fn new(emote: EmoteKind, expression_id: u8, flags: u8, tick: u32) -> Self {
        Self {
            emote_id: emote.as_u8(),
            expression_id: expression_id & 0x0F,
            flags,
            tick,
        }
    }

    pub fn emote(&self) -> EmoteKind {
        EmoteKind::from_u8(self.emote_id)
    }

    pub fn is_voice_active(&self) -> bool {
        (self.flags & EMOTE_FLAG_VOICE_ACTIVE) != 0
    }

    pub fn to_bytes(&self) -> [u8; EMOTE_PACKET_BYTES] {
        let mut buf = [0u8; EMOTE_PACKET_BYTES];
        buf[0] = EMOTE_PACKET_TAG;
        buf[1] = self.emote_id & 0x0F;
        buf[2] = self.expression_id & 0x0F;
        buf[3] = self.flags;
        buf[4..8].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != EMOTE_PACKET_BYTES || buf[0] != EMOTE_PACKET_TAG {
            return None;
        }
        if buf[1] > 0x0F || buf[2] > 0x0F {
            return None;
        }
        let tick = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        Some(Self {
            emote_id: buf[1],
            expression_id: buf[2],
            flags: buf[3],
            tick,
        })
    }
}

/// Ephemeral 32-byte avatar state packet streamed over unreliable QUIC datagrams.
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
    pub fn to_bytes(&self) -> [u8; AVATAR_PACKET_BYTES] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != AVATAR_PACKET_BYTES {
            return None;
        }
        let read_f32 =
            |offset: usize| f32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(buf[28..32].try_into().unwrap());
        Some(Self {
            pos: [read_f32(0), read_f32(4), read_f32(8)],
            rot: [read_f32(12), read_f32(16), read_f32(20), read_f32(24)],
            tick,
        })
    }
}

/// Decoded unreliable datagram payload.
///
/// - A 32-byte datagram is a direct `AvatarPacket` from the connection's remote peer
///   (host slot `0` when received by a guest, or the sending guest when received by the host).
/// - A 33-byte datagram (`[peer_slot: u8][32B AvatarPacket]`) is a host-relayed
///   avatar update for another peer in a 3-to-8 peer session.
/// - An 8-byte datagram (`[0xE1][emote][expr][flags][tick]`) is a direct `EmotePacket`.
/// - A 9-byte datagram (`[peer_slot: u8][8B EmotePacket]`) is a host-relayed emote update.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AvatarDatagram {
    Direct(AvatarPacket),
    Relayed { peer_slot: u8, packet: AvatarPacket },
    DirectEmote(EmotePacket),
    RelayedEmote { peer_slot: u8, packet: EmotePacket },
}

impl AvatarDatagram {
    pub fn encode_relayed(peer_slot: u8, packet: &AvatarPacket) -> [u8; AVATAR_PACKET_BYTES + 1] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES + 1];
        buf[0] = peer_slot;
        buf[1..].copy_from_slice(&packet.to_bytes());
        buf
    }

    pub fn encode_relayed_emote(
        peer_slot: u8,
        packet: &EmotePacket,
    ) -> [u8; EMOTE_PACKET_BYTES + 1] {
        let mut buf = [0u8; EMOTE_PACKET_BYTES + 1];
        buf[0] = peer_slot;
        buf[1..].copy_from_slice(&packet.to_bytes());
        buf
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        match buf.len() {
            AVATAR_PACKET_BYTES => AvatarPacket::from_bytes(buf).map(Self::Direct),
            len if len == AVATAR_PACKET_BYTES + 1 => {
                let peer_slot = buf[0];
                AvatarPacket::from_bytes(&buf[1..])
                    .map(|packet| Self::Relayed { peer_slot, packet })
            }
            EMOTE_PACKET_BYTES => EmotePacket::from_bytes(buf).map(Self::DirectEmote),
            len if len == EMOTE_PACKET_BYTES + 1 => {
                let peer_slot = buf[0];
                EmotePacket::from_bytes(&buf[1..])
                    .map(|packet| Self::RelayedEmote { peer_slot, packet })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_round_trips_exact_32_bytes() {
        let pkt = AvatarPacket {
            pos: [1.5, -32.25, 4.75],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 123456,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32-byte packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn avatar_packet_rejects_wrong_length() {
        assert!(AvatarPacket::from_bytes(&[0u8; 31]).is_none());
        assert!(AvatarPacket::from_bytes(&[0u8; 33]).is_none());
        assert!(AvatarPacket::from_bytes(&[]).is_none());
    }

    #[test]
    fn relayed_datagram_round_trips() {
        let pkt = AvatarPacket {
            pos: [10.0, 20.0, 30.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let bytes = AvatarDatagram::encode_relayed(3, &pkt);
        assert_eq!(bytes.len(), 33);
        assert_eq!(
            AvatarDatagram::decode(&bytes),
            Some(AvatarDatagram::Relayed {
                peer_slot: 3,
                packet: pkt,
            })
        );
    }

    #[test]
    fn emote_datagram_direct_and_relayed_round_trip() {
        let emote = EmotePacket::new(EmoteKind::Cheer, 1, EMOTE_FLAG_VOICE_ACTIVE, 42);
        let direct_bytes = emote.to_bytes();
        assert_eq!(direct_bytes.len(), 8);
        assert!(AvatarPacket::from_bytes(&direct_bytes).is_none());
        assert_eq!(
            AvatarDatagram::decode(&direct_bytes),
            Some(AvatarDatagram::DirectEmote(emote))
        );

        let relayed_bytes = AvatarDatagram::encode_relayed_emote(2, &emote);
        assert_eq!(relayed_bytes.len(), 9);
        assert_eq!(
            AvatarDatagram::decode(&relayed_bytes),
            Some(AvatarDatagram::RelayedEmote {
                peer_slot: 2,
                packet: emote,
            })
        );
    }
}
