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
    /// Exact encoded wire size in bytes (48 bytes, little-endian).
    pub const SIZE: usize = AVATAR_PACKET_LEN;

    /// Construct a full 48-byte `AvatarPacket`.
    pub const fn new(pos: [f32; 3], rot: [f32; 4], vel: [f32; 3], tick: u32, flags: u32) -> Self {
        Self {
            pos,
            rot,
            vel,
            tick,
            flags,
        }
    }

    /// Construct a canonical 48-byte `AvatarPacket` from position, orientation, and tick
    /// with zero velocity and empty flags.
    pub const fn from_pose(pos: [f32; 3], rot: [f32; 4], tick: u32) -> Self {
        Self {
            pos,
            rot,
            vel: [0.0; 3],
            tick,
            flags: 0,
        }
    }

    /// Returns `true` if `flags::TYPING` is set on this packet.
    pub fn is_typing(&self) -> bool {
        (self.flags & flags::TYPING) != 0
    }

    /// Returns a copy of this packet with `flags::TYPING` set or cleared.
    pub fn with_typing(mut self, typing: bool) -> Self {
        if typing {
            self.flags |= flags::TYPING;
        } else {
            self.flags &= !flags::TYPING;
        }
        self
    }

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
        // Reject zero or wildly non-unit quaternions.
        let norm_sq = pkt.rot[0] * pkt.rot[0]
            + pkt.rot[1] * pkt.rot[1]
            + pkt.rot[2] * pkt.rot[2]
            + pkt.rot[3] * pkt.rot[3];
        if !norm_sq.is_finite() || (norm_sq - 1.0).abs() > 1e-2 {
            return None;
        }
        Some(pkt)
    }
}

/// Returns `true` if `incoming` is strictly newer than `last_tick` using wraparound-safe
/// 32-bit sequence comparison, dropping duplicate and out-of-order datagrams.
pub fn is_newer_tick(last_tick: Option<u32>, incoming: u32) -> bool {
    match last_tick {
        None => true,
        Some(last) => incoming != last && incoming.wrapping_sub(last) < (u32::MAX / 2),
    }
}
