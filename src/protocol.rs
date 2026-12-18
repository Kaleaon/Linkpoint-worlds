//! Wire protocol constants and canonical 48-byte ephemeral `AvatarPacket` codec.
//!
//! Delegates directly to `worlds-core`:
//! - `ALPN = b"linkpoint-worlds/1"`
//! - `AvatarPacket` (48-byte little-endian validated datagram)
//! - `encode_relayed` / `decode_relayed` (origin-stamped relayed datagrams)
//!
//! Persistent world state (`WorldCrdt` / `LoroDoc`) travels exclusively over
//! reliable bidirectional QUIC streams using `worlds-core`'s tagged framing
//! with D5 host-side admission control.
//!
//! Ephemeral avatar movement (20-30 Hz) travels exclusively over unreliable
//! QUIC datagrams and is NEVER written into `LoroDoc`.

pub use worlds_core::chat::{
    sanitize_chat_body, within_chat_range, ChatChannel, ChatRateLimiter, CHAT_INBOX_CAPACITY,
    CHAT_PAYLOAD_VERSION, MAX_CHAT_BODY_BYTES,
};
pub use worlds_core::net::{
    decode_relayed, decode_relayed_emote, encode_relayed, encode_relayed_emote, ALPN,
    EMOTE_DATAGRAM_LEN as EMOTE_PACKET_BYTES, EMOTE_DATAGRAM_TAG as EMOTE_PACKET_TAG,
    RELAYED_DATAGRAM_LEN as RELAYED_LEN, RELAYED_EMOTE_LEN, TAG_CHAT,
};
pub use worlds_core::packet::{flags, AvatarPacket, AVATAR_PACKET_LEN as AVATAR_PACKET_BYTES};

/// Maximum total peers in a serverless host-star P2P session (host + up to 7 guests).
pub const MAX_PEERS: usize = 8;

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
/// Distinct in length from 48-byte [`AvatarPacket`] so older clients safely ignore it,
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

/// Authenticated, host-stamped chat message delivered to Bevy clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub channel: ChatChannel,
    pub sender_slot: u8,
    pub sender_id: String,
    pub recipient_slot: Option<u8>,
    pub timestamp_ms: u64,
    pub body: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_round_trips_exact_48_bytes() {
        let pkt = AvatarPacket::from_pose(
            [1.5, -32.25, 4.75],
            [0.0, 0.70710677, 0.0, 0.70710677],
            123456,
        );
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), AVATAR_PACKET_BYTES);
        assert_eq!(bytes.len(), 48);
        let decoded = AvatarPacket::decode(&bytes).expect("valid 48-byte packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn avatar_packet_rejects_wrong_length_and_invalid_values() {
        assert!(AvatarPacket::decode(&[0u8; 32]).is_none());
        assert!(AvatarPacket::decode(&[0u8; 47]).is_none());
        assert!(AvatarPacket::decode(&[0u8; 49]).is_none());
        assert!(AvatarPacket::decode(&[]).is_none());

        let nan_pkt = AvatarPacket::from_pose([f32::NAN, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], 1);
        assert!(AvatarPacket::decode(&nan_pkt.encode()).is_none());
    }

    #[test]
    fn relayed_datagram_round_trips() {
        let secret = worlds_core::iroh::SecretKey::from_bytes(&[7u8; 32]);
        let origin = secret.public();
        let pkt = AvatarPacket::from_pose([10.0, 20.0, 30.0], [0.0, 0.0, 0.0, 1.0], 99);
        let bytes = encode_relayed(&origin, &pkt);
        assert_eq!(bytes.len(), RELAYED_LEN);
        let (decoded_origin, decoded_pkt) = decode_relayed(&bytes).expect("valid relayed datagram");
        assert_eq!(decoded_origin, origin.to_string());
        assert_eq!(decoded_pkt, pkt);
    }

    #[test]
    fn emote_datagram_direct_and_relayed_round_trip() {
        let secret = worlds_core::iroh::SecretKey::from_bytes(&[9u8; 32]);
        let origin = secret.public();
        let emote = EmotePacket::new(EmoteKind::Cheer, 1, EMOTE_FLAG_VOICE_ACTIVE, 42);
        let direct_bytes = emote.to_bytes();
        assert_eq!(direct_bytes.len(), EMOTE_PACKET_BYTES);
        assert!(AvatarPacket::decode(&direct_bytes).is_none());
        assert_eq!(EmotePacket::from_bytes(&direct_bytes), Some(emote));

        let relayed_bytes = encode_relayed_emote(&origin, &direct_bytes);
        assert_eq!(relayed_bytes.len(), RELAYED_EMOTE_LEN);
        let (decoded_origin, decoded_payload) =
            decode_relayed_emote(&relayed_bytes).expect("valid relayed emote");
        assert_eq!(decoded_origin, origin.to_string());
        assert_eq!(EmotePacket::from_bytes(&decoded_payload), Some(emote));
    }
}
