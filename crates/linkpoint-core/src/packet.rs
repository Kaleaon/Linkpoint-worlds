/// Exact wire size of an ephemeral avatar movement packet (32 bytes, little-endian).
pub const AVATAR_PACKET_SIZE: usize = 32;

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
/// length from 32-byte [`AvatarPacket`] so older v1 clients safely ignore it.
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
            AVATAR_PACKET_SIZE => AvatarPacket::from_bytes(buf).map(Self::Avatar),
            EMOTE_PACKET_SIZE => EmotePacket::from_bytes(buf).map(Self::Emote),
            _ => None,
        }
    }
}

/// Ephemeral 20–30 Hz avatar movement datagram.
///
/// Kept strictly separate from persistent `LoroDoc` world state.
/// Wire layout (32 bytes, little-endian):
/// - bytes `0..12`: `pos: [f32; 3]`
/// - bytes `12..28`: `rot: [f32; 4]` (quaternion `x, y, z, w`)
/// - bytes `28..32`: `tick: u32`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    pub fn new(pos: [f32; 3], rot: [f32; 4], tick: u32) -> Self {
        Self { pos, rot, tick }
    }

    pub fn to_bytes(&self) -> [u8; AVATAR_PACKET_SIZE] {
        let mut buf = [0u8; AVATAR_PACKET_SIZE];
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
        if buf.len() != AVATAR_PACKET_SIZE {
            return None;
        }
        let read_f32 = |offset: usize| -> f32 {
            f32::from_le_bytes(buf[offset..offset + 4].try_into().expect("4 bytes"))
        };
        let tick = u32::from_le_bytes(buf[28..32].try_into().expect("4 bytes"));
        Some(Self {
            pos: [read_f32(0), read_f32(4), read_f32(8)],
            rot: [read_f32(12), read_f32(16), read_f32(20), read_f32(24)],
            tick,
        })
    }
}

/// Filters out-of-order ephemeral avatar packets by monotonic tick number.
#[derive(Debug, Default, Clone, Copy)]
pub struct AvatarPacketFilter {
    last_tick: u32,
}

impl AvatarPacketFilter {
    pub fn new() -> Self {
        Self { last_tick: 0 }
    }

    /// Returns `Some(packet)` only if `packet.tick > last_tick`.
    pub fn accept(&mut self, packet: AvatarPacket) -> Option<AvatarPacket> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_32_byte_packet() {
        let half_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        let pkt = AvatarPacket::new([1.5, -2.25, 64.0], [0.0, half_sqrt2, 0.0, half_sqrt2], 42);
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32-byte packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn rejects_invalid_length() {
        assert!(AvatarPacket::from_bytes(&[0u8; 31]).is_none());
        assert!(AvatarPacket::from_bytes(&[0u8; 33]).is_none());
    }

    #[test]
    fn filter_drops_stale_ticks() {
        let mut filter = AvatarPacketFilter::new();
        let p5 = AvatarPacket::new([0.0; 3], [0.0, 0.0, 0.0, 1.0], 5);
        let p3 = AvatarPacket::new([1.0; 3], [0.0, 0.0, 0.0, 1.0], 3);
        let p6 = AvatarPacket::new([2.0; 3], [0.0, 0.0, 0.0, 1.0], 6);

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
        // Must never decode as a 32-byte AvatarPacket.
        assert!(AvatarPacket::from_bytes(&bytes).is_none());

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
