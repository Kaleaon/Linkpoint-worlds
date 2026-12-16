//! Avatar datagram codec v1 (ARCHITECTURE §3.2): 48 bytes, little-endian.
//! `pos [f32;3] · rot quat [f32;4] · vel [f32;3] · tick u32 · flags u32`
//! Ephemeral only — never written into the CRDT. Sender authentication comes
//! from the iroh connection; gossip relaying (B3) must bind origin to the
//! gossip sender key, never trust a self-asserted field (D5).

pub const AVATAR_PACKET_LEN: usize = 48;

pub mod flags {
    pub const GROUNDED: u32 = 1 << 0;
    pub const FLYING: u32 = 1 << 1;
    pub const TYPING: u32 = 1 << 2;
    pub const VOICE_ACTIVE: u32 = 1 << 3;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4], // x, y, z, w
    pub vel: [f32; 3],
    pub tick: u32,
    pub flags: u32,
}

impl AvatarPacket {
    pub fn encode(&self) -> [u8; AVATAR_PACKET_LEN] {
        let mut buf = [0u8; AVATAR_PACKET_LEN];
        let mut off = 0;
        for v in self
            .pos
            .iter()
            .chain(self.rot.iter())
            .chain(self.vel.iter())
        {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
            off += 4;
        }
        buf[40..44].copy_from_slice(&self.tick.to_le_bytes());
        buf[44..48].copy_from_slice(&self.flags.to_le_bytes());
        buf
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != AVATAR_PACKET_LEN {
            return None;
        }
        let f = |o: usize| f32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
        let pkt = Self {
            pos: [f(0), f(4), f(8)],
            rot: [f(12), f(16), f(20), f(24)],
            vel: [f(28), f(32), f(36)],
            tick: u32::from_le_bytes(buf[40..44].try_into().unwrap()),
            flags: u32::from_le_bytes(buf[44..48].try_into().unwrap()),
        };
        // Reject non-finite transforms: a hostile/buggy peer must not poison
        // interpolation buffers with NaN/Inf.
        if pkt
            .pos
            .iter()
            .chain(pkt.rot.iter())
            .chain(pkt.vel.iter())
            .any(|v| !v.is_finite())
        {
            return None;
        }
        Some(pkt)
    }
}
