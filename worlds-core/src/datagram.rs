//! 48-byte little-endian avatar datagram codec (`docs/ARCHITECTURE.md` §5.2).
//!
//! Wire layout (v1, 48 bytes total):
//! - `pos`:   `[f32; 3]` (12 bytes, offset 0..12)
//! - `rot`:   `[f32; 4]` (16 bytes, offset 12..28) — quaternion `[x, y, z, w]`
//! - `vel`:   `[f32; 3]` (12 bytes, offset 28..40) — linear velocity for dead reckoning
//! - `tick`:  `u32`      (4 bytes,  offset 40..44) — monotonically increasing sender tick
//! - `flags`: `u32`      (4 bytes,  offset 44..48) — [`AvatarFlags`] bitmask

/// Exact wire size of an encoded v1 avatar datagram in bytes.
pub const AVATAR_DATAGRAM_BYTES: usize = 48;

/// Bitmask flags carried in the `flags` field of [`AvatarDatagram`].
pub struct AvatarFlags;

impl AvatarFlags {
    /// Avatar is grounded on a manifold surface.
    pub const GROUNDED: u32 = 1 << 0;
    /// Avatar is in flight mode.
    pub const FLYING: u32 = 1 << 1;
    /// Avatar user is currently typing in chat.
    pub const TYPING: u32 = 1 << 2;
    /// Local voice activity detection triggered while voice transmission is active.
    pub const VOICE_ACTIVE: u32 = 1 << 3;
}

/// Ephemeral 48-byte avatar state datagram (20–30 Hz over unreliable QUIC datagrams).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarDatagram {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub tick: u32,
    pub flags: u32,
}

impl AvatarDatagram {
    /// Returns `true` if the `voice-active` bit (`AvatarFlags::VOICE_ACTIVE`) is set.
    pub fn is_voice_active(&self) -> bool {
        (self.flags & AvatarFlags::VOICE_ACTIVE) != 0
    }

    /// Returns a copy of this datagram with the `voice-active` bit set or cleared.
    pub fn with_voice_active(mut self, active: bool) -> Self {
        if active {
            self.flags |= AvatarFlags::VOICE_ACTIVE;
        } else {
            self.flags &= !AvatarFlags::VOICE_ACTIVE;
        }
        self
    }

    /// Encode this datagram into the exact 48-byte little-endian v1 wire representation.
    pub fn encode(&self) -> [u8; AVATAR_DATAGRAM_BYTES] {
        let mut buf = [0u8; AVATAR_DATAGRAM_BYTES];
        let mut offset = 0usize;

        for v in self.pos {
            buf[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        for v in self.rot {
            buf[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        for v in self.vel {
            buf[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        buf[offset..offset + 4].copy_from_slice(&self.tick.to_le_bytes());
        offset += 4;
        buf[offset..offset + 4].copy_from_slice(&self.flags.to_le_bytes());

        buf
    }

    /// Decode a 48-byte little-endian v1 avatar datagram.
    ///
    /// Returns `None` if `bytes.len() != 48` or any floating-point component is non-finite.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != AVATAR_DATAGRAM_BYTES {
            return None;
        }

        let f = |o: usize| -> Option<f32> {
            let val = f32::from_le_bytes(bytes[o..o + 4].try_into().ok()?);
            val.is_finite().then_some(val)
        };

        let pos = [f(0)?, f(4)?, f(8)?];
        let rot = [f(12)?, f(16)?, f(20)?, f(24)?];
        let vel = [f(28)?, f(32)?, f(36)?];
        let tick = u32::from_le_bytes(bytes[40..44].try_into().ok()?);
        let flags = u32::from_le_bytes(bytes[44..48].try_into().ok()?);

        Some(Self {
            pos,
            rot,
            vel,
            tick,
            flags,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_48_byte_avatar_datagram() {
        let dgram = AvatarDatagram {
            pos: [1.5, 64.0, -3.25],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            vel: [2.0, 0.0, -1.0],
            tick: 4242,
            flags: AvatarFlags::GROUNDED | AvatarFlags::VOICE_ACTIVE,
        };

        let encoded = dgram.encode();
        assert_eq!(encoded.len(), AVATAR_DATAGRAM_BYTES);

        let decoded = AvatarDatagram::decode(&encoded).expect("decode valid 48B datagram");
        assert_eq!(decoded, dgram);
        assert!(decoded.is_voice_active());

        let muted = decoded.with_voice_active(false);
        assert!(!muted.is_voice_active());
        assert_eq!(muted.flags, AvatarFlags::GROUNDED);
    }

    #[test]
    fn rejects_invalid_length_and_non_finite_values() {
        assert!(AvatarDatagram::decode(&[0u8; 47]).is_none());
        assert!(AvatarDatagram::decode(&[0u8; 49]).is_none());

        let nan_dgram = AvatarDatagram {
            pos: [f32::NAN, 0.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick: 1,
            flags: 0,
        };
        assert!(AvatarDatagram::decode(&nan_dgram.encode()).is_none());
    }
}
