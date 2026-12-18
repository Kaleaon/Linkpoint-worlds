//! Ephemeral 20–30 Hz avatar movement datagrams.
//!
//! Delegates directly to the canonical validated 48-byte [`worlds_core::packet::AvatarPacket`]
//! codec (which enforces finite coordinates and unit quaternion norms on decode) and
//! wrap-safe monotonic tick ordering ([`worlds_core::packet::is_newer_tick`]).

pub use worlds_core::packet::{
    is_newer_tick, AvatarPacket, AVATAR_PACKET_LEN as AVATAR_PACKET_SIZE,
};

/// Exact wire size of a length-tagged ephemeral emote datagram (8 bytes, little-endian).
pub const EMOTE_PACKET_SIZE: usize = 8;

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
}

/// Length-tagged 8-byte ephemeral emote & presence-flag datagram.
///
/// Kept strictly separate from persistent `LoroDoc` world state and distinct in
/// length from 48-byte [`AvatarPacket`] so older v1 clients safely ignore it.
///
/// Wire layout (8 bytes, little-endian):
/// - byte  `0`:    `tag: u8` (`0xE1`)
/// - byte  `1`:    `emote_id: u8` (4-bit emote ID `0..=15`)
/// - byte  `2`:    `expression_id: u8` (4-bit expression state `0..=15`)
/// - byte  `3`:    `flags: u8` (`EMOTE_FLAG_VOICE_ACTIVE`, `EMOTE_FLAG_TYPING`)
/// - bytes `4..8`: `tick: u32` (monotonic sender tick)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmotePacket {
    pub emote_id: u8,
    pub expression_id: u8,
    pub flags: u8,
    pub tick: u32,
}

impl EmotePacket {
    pub fn new(emote_id: u8, expression_id: u8, flags: u8, tick: u32) -> Self {
        Self {
            emote_id: emote_id & 0x0F,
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

    pub fn to_bytes(&self) -> [u8; EMOTE_PACKET_SIZE] {
        let mut buf = [0u8; EMOTE_PACKET_SIZE];
        buf[0] = EMOTE_PACKET_TAG;
        buf[1] = self.emote_id & 0x0F;
        buf[2] = self.expression_id & 0x0F;
        buf[3] = self.flags;
        buf[4..8].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != EMOTE_PACKET_SIZE || buf[0] != EMOTE_PACKET_TAG {
            return None;
        }
        if buf[1] > 0x0F || buf[2] > 0x0F {
            return None;
        }
        let tick = u32::from_le_bytes(buf[4..8].try_into().expect("4 bytes"));
        Some(Self {
            emote_id: buf[1],
            expression_id: buf[2],
            flags: buf[3],
            tick,
        })
    }
}

/// Filters out-of-order ephemeral emote packets by monotonic tick number.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmotePacketFilter {
    last_tick: u32,
}

impl EmotePacketFilter {
    pub fn new() -> Self {
        Self { last_tick: 0 }
    }

    /// Returns `Some(packet)` only if `packet.tick > last_tick`.
    pub fn accept(&mut self, packet: EmotePacket) -> Option<EmotePacket> {
        if packet.tick > self.last_tick {
            self.last_tick = packet.tick;
            Some(packet)
        } else {
            None
        }
    }

    pub fn last_tick(&self) -> u32 {
        self.last_tick
    }
}

/// Length-dispatched ephemeral QUIC datagram payload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WorldDatagram {
    Avatar(AvatarPacket),
    Emote(EmotePacket),
}

impl WorldDatagram {
    pub fn decode(buf: &[u8]) -> Option<Self> {
        match buf.len() {
            AVATAR_PACKET_SIZE => AvatarPacket::decode(buf).map(Self::Avatar),
            EMOTE_PACKET_SIZE => EmotePacket::from_bytes(buf).map(Self::Emote),
            _ => None,
        }
    }
}

/// Filters out-of-order ephemeral avatar packets using wrap-safe monotonic tick ordering.
#[derive(Debug, Default, Clone, Copy)]
pub struct AvatarPacketFilter {
    last_tick: Option<u32>,
}

impl AvatarPacketFilter {
    pub fn new() -> Self {
        Self { last_tick: None }
    }

    /// Returns `Some(packet)` only if `packet.tick` is strictly newer than `last_tick`.
    pub fn accept(&mut self, packet: AvatarPacket) -> Option<AvatarPacket> {
        if is_newer_tick(self.last_tick, packet.tick) {
            self.last_tick = Some(packet.tick);
            Some(packet)
        } else {
            None
        }
    }

    pub fn last_tick(&self) -> u32 {
        self.last_tick.unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_48_byte_packet() {
        let half_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        let pkt =
            AvatarPacket::from_pose([1.5, -2.25, 64.0], [0.0, half_sqrt2, 0.0, half_sqrt2], 42);
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), AVATAR_PACKET_SIZE);
        assert_eq!(bytes.len(), 48);
        let decoded = AvatarPacket::decode(&bytes).expect("valid 48-byte packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn rejects_invalid_length_and_malformed_pose() {
        assert!(AvatarPacket::decode(&[0u8; 32]).is_none());
        assert!(AvatarPacket::decode(&[0u8; 47]).is_none());
        assert!(AvatarPacket::decode(&[0u8; 49]).is_none());

        // Non-finite position and zero quaternion must be rejected by canonical decode.
        let nan_pkt = AvatarPacket::from_pose([f32::NAN, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], 1);
        assert!(AvatarPacket::decode(&nan_pkt.encode()).is_none());

        let zero_q = AvatarPacket::from_pose([0.0; 3], [0.0; 4], 2);
        assert!(AvatarPacket::decode(&zero_q.encode()).is_none());
    }

    #[test]
    fn filter_drops_stale_ticks() {
        let mut filter = AvatarPacketFilter::new();
        let p5 = AvatarPacket::from_pose([0.0; 3], [0.0, 0.0, 0.0, 1.0], 5);
        let p3 = AvatarPacket::from_pose([1.0; 3], [0.0, 0.0, 0.0, 1.0], 3);
        let p6 = AvatarPacket::from_pose([2.0; 3], [0.0, 0.0, 0.0, 1.0], 6);

        assert_eq!(filter.accept(p5), Some(p5));
        assert_eq!(filter.accept(p3), None);
        assert_eq!(filter.accept(p5), None);
        assert_eq!(filter.accept(p6), Some(p6));
        assert_eq!(filter.last_tick(), 6);
    }

    #[test]
    fn roundtrip_8_byte_emote_packet_without_breaking_avatar_packet() {
        let emote = EmotePacket::new(EmoteKind::Wave.as_u8(), 2, EMOTE_FLAG_VOICE_ACTIVE, 15);
        let bytes = emote.to_bytes();
        assert_eq!(bytes.len(), EMOTE_PACKET_SIZE);
        // Must never decode as a 48-byte AvatarPacket.
        assert!(AvatarPacket::decode(&bytes).is_none());

        let decoded = EmotePacket::from_bytes(&bytes).expect("valid 8-byte emote packet");
        assert_eq!(decoded, emote);
        assert_eq!(decoded.emote(), EmoteKind::Wave);
        assert!(decoded.is_voice_active());

        assert_eq!(
            WorldDatagram::decode(&bytes),
            Some(WorldDatagram::Emote(emote))
        );

        // Bad tag or out-of-range nibbles rejected.
        let mut bad_tag = bytes;
        bad_tag[0] = 0x00;
        assert!(EmotePacket::from_bytes(&bad_tag).is_none());
        let mut bad_emote = bytes;
        bad_emote[1] = 0x10;
        assert!(EmotePacket::from_bytes(&bad_emote).is_none());

        // Monotonic tick filtering.
        let mut filter = EmotePacketFilter::new();
        assert_eq!(filter.accept(emote), Some(emote));
        assert_eq!(filter.accept(emote), None);
        let next = EmotePacket::new(EmoteKind::Cheer.as_u8(), 1, 0, 16);
        assert_eq!(filter.accept(next), Some(next));
    }
}
