/// Exact wire size of an ephemeral avatar movement packet (32 bytes, little-endian).
pub const AVATAR_PACKET_SIZE: usize = 32;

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
}
