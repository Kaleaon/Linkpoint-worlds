//! Ephemeral transform and avatar state datagram codecs over unreliable QUIC
//! datagrams:
//!
//! 1. **84-byte little-endian `ItemTransformDatagram`** (`docs/LOCAL-PREDICTION-ASYNC-WASM.md` §4):
//!    - Ephemeral interactive item transforms NEVER enter `LoroDoc` CRDT.
//!    - Sender identity is bound to the authenticated QUIC/gossip sender key hash.
//!    - Late, duplicate, malformed, or spoofed datagrams are dropped.
//! 2. **48-byte little-endian `AvatarDatagram`** (`docs/ARCHITECTURE.md` §5.2):
//!    - `pos`:   `[f32; 3]` (12 bytes, offset 0..12)
//!    - `rot`:   `[f32; 4]` (16 bytes, offset 12..28) — quaternion `[x, y, z, w]`
//!    - `vel`:   `[f32; 3]` (12 bytes, offset 28..40) — linear velocity for dead reckoning
//!    - `tick`:  `u32`      (4 bytes,  offset 40..44) — monotonically increasing sender tick
//!    - `flags`: `u32`      (4 bytes,  offset 44..48) — [`AvatarFlags`] bitmask

use std::collections::HashMap;

pub const ITEM_DATAGRAM_VERSION: u8 = 1;
pub const ITEM_DATAGRAM_SIZE: usize = 84;

pub const DATAGRAM_KIND_VEHICLE: u8 = 0;
pub const DATAGRAM_KIND_GEAR: u8 = 1;

/// Ephemeral item transform datagram sent over unreliable QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemTransformDatagram {
    pub version: u8,
    pub kind: u8,
    pub flags: u16,
    pub item_id: u64,
    pub sender_key_hash: u64,
    pub tick: u64,
    pub seq: u32,
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramError {
    InvalidLength(usize),
    UnsupportedVersion(u8),
    NonFiniteFloat,
    SenderMismatch,
    StaleFrame,
}

impl ItemTransformDatagram {
    /// Encode into an exact 84-byte little-endian QUIC datagram payload.
    pub fn encode(&self) -> [u8; ITEM_DATAGRAM_SIZE] {
        let mut buf = [0u8; ITEM_DATAGRAM_SIZE];
        buf[0] = self.version;
        buf[1] = self.kind;
        buf[2..4].copy_from_slice(&self.flags.to_le_bytes());
        buf[4..12].copy_from_slice(&self.item_id.to_le_bytes());
        buf[12..20].copy_from_slice(&self.sender_key_hash.to_le_bytes());
        buf[20..28].copy_from_slice(&self.tick.to_le_bytes());
        buf[28..32].copy_from_slice(&self.seq.to_le_bytes());
        for (i, val) in self.pos.iter().enumerate() {
            let off = 32 + i * 8;
            buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
        }
        for (i, val) in self.rot.iter().enumerate() {
            let off = 56 + i * 4;
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        for (i, val) in self.vel.iter().enumerate() {
            let off = 72 + i * 4;
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        buf
    }

    /// Decode an 84-byte little-endian QUIC datagram payload, rejecting
    /// unsupported versions and NaN/infinite floats.
    pub fn decode(bytes: &[u8]) -> Result<Self, DatagramError> {
        if bytes.len() != ITEM_DATAGRAM_SIZE {
            return Err(DatagramError::InvalidLength(bytes.len()));
        }
        let version = bytes[0];
        if version != ITEM_DATAGRAM_VERSION {
            return Err(DatagramError::UnsupportedVersion(version));
        }
        let kind = bytes[1];
        let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
        let item_id = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
        let sender_key_hash = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
        let tick = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
        let seq = u32::from_le_bytes(bytes[28..32].try_into().unwrap());

        let mut pos = [0.0f64; 3];
        for (i, slot) in pos.iter_mut().enumerate() {
            let off = 32 + i * 8;
            *slot = f64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
            if !slot.is_finite() {
                return Err(DatagramError::NonFiniteFloat);
            }
        }
        let mut rot = [0.0f32; 4];
        for (i, slot) in rot.iter_mut().enumerate() {
            let off = 56 + i * 4;
            *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            if !slot.is_finite() {
                return Err(DatagramError::NonFiniteFloat);
            }
        }
        let mut vel = [0.0f32; 3];
        for (i, slot) in vel.iter_mut().enumerate() {
            let off = 72 + i * 4;
            *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            if !slot.is_finite() {
                return Err(DatagramError::NonFiniteFloat);
            }
        }

        Ok(Self {
            version,
            kind,
            flags,
            item_id,
            sender_key_hash,
            tick,
            seq,
            pos,
            rot,
            vel,
        })
    }
}

/// Exact wire size of an encoded v1 avatar datagram in bytes.
pub const AVATAR_DATAGRAM_BYTES: usize = 48;

/// Bitmask flags carried in the `flags` field of [`AvatarDatagram`].
///
/// Bit layout (32 bits total):
/// - bit  0:      `GROUNDED`
/// - bit  1:      `FLYING`
/// - bit  2:      `TYPING`
/// - bit  3:      `VOICE_ACTIVE`
/// - bits 4..=7:  reserved for future boolean status flags
/// - bits 8..=11: 4-bit active emote ID ([`EmoteId`], values `0..=15`)
/// - bits 12..=15: 4-bit facial expression state ([`ExpressionState`], values `0..=15`)
/// - bits 16..=31: reserved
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
    /// Bit shift for the 4-bit active emote ID field.
    pub const EMOTE_SHIFT: u32 = 8;
    /// Bitmask for the 4-bit active emote ID field (bits `8..=11`).
    pub const EMOTE_MASK: u32 = 0x0F << Self::EMOTE_SHIFT;
    /// Bit shift for the 4-bit facial expression state field.
    pub const EXPRESSION_SHIFT: u32 = 12;
    /// Bitmask for the 4-bit facial expression state field (bits `12..=15`).
    pub const EXPRESSION_MASK: u32 = 0x0F << Self::EXPRESSION_SHIFT;

    /// Pack a 4-bit emote ID (`0..=15`) into its flag bit position.
    pub const fn pack_emote(emote_id: u8) -> u32 {
        ((emote_id & 0x0F) as u32) << Self::EMOTE_SHIFT
    }

    /// Unpack the 4-bit emote ID (`0..=15`) from `flags`.
    pub const fn unpack_emote(flags: u32) -> u8 {
        ((flags & Self::EMOTE_MASK) >> Self::EMOTE_SHIFT) as u8
    }

    /// Pack a 4-bit expression state (`0..=15`) into its flag bit position.
    pub const fn pack_expression(expr_id: u8) -> u32 {
        ((expr_id & 0x0F) as u32) << Self::EXPRESSION_SHIFT
    }

    /// Unpack the 4-bit expression state (`0..=15`) from `flags`.
    pub const fn unpack_expression(flags: u32) -> u8 {
        ((flags & Self::EXPRESSION_MASK) >> Self::EXPRESSION_SHIFT) as u8
    }
}

/// 4-bit active emote identifier packed into [`AvatarDatagram::flags`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum EmoteId {
    #[default]
    None = 0,
    Wave = 1,
    Nod = 2,
    Cheer = 3,
    Clap = 4,
    Sit = 5,
    Shrug = 6,
}

impl EmoteId {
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

/// 4-bit facial expression state packed into [`AvatarDatagram::flags`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ExpressionState {
    #[default]
    Neutral = 0,
    Happy = 1,
    Surprised = 2,
    Focused = 3,
    Speaking = 4,
}

impl ExpressionState {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw & 0x0F {
            1 => Self::Happy,
            2 => Self::Surprised,
            3 => Self::Focused,
            4 => Self::Speaking,
            _ => Self::Neutral,
        }
    }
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
    /// Returns `true` if the `typing` bit (`AvatarFlags::TYPING`) is set.
    pub fn is_typing(&self) -> bool {
        (self.flags & AvatarFlags::TYPING) != 0
    }

    /// Returns a copy of this datagram with the `typing` bit set or cleared.
    pub fn with_typing(mut self, typing: bool) -> Self {
        if typing {
            self.flags |= AvatarFlags::TYPING;
        } else {
            self.flags &= !AvatarFlags::TYPING;
        }
        self
    }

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

    /// Returns the raw 4-bit active emote ID (`0..=15`) packed in `flags`.
    pub fn emote_id(&self) -> u8 {
        AvatarFlags::unpack_emote(self.flags)
    }

    /// Returns the decoded [`EmoteId`] packed in `flags`.
    pub fn emote(&self) -> EmoteId {
        EmoteId::from_u8(self.emote_id())
    }

    /// Returns a copy of this datagram with the 4-bit emote ID updated without
    /// modifying status flags or expression bits.
    pub fn with_emote_raw(mut self, emote_id: u8) -> Self {
        self.flags = (self.flags & !AvatarFlags::EMOTE_MASK) | AvatarFlags::pack_emote(emote_id);
        self
    }

    /// Returns a copy of this datagram with the active [`EmoteId`] set.
    pub fn with_emote(self, emote: EmoteId) -> Self {
        self.with_emote_raw(emote.as_u8())
    }

    /// Returns the raw 4-bit expression state (`0..=15`) packed in `flags`.
    pub fn expression_id(&self) -> u8 {
        AvatarFlags::unpack_expression(self.flags)
    }

    /// Returns the decoded [`ExpressionState`] packed in `flags`.
    pub fn expression(&self) -> ExpressionState {
        ExpressionState::from_u8(self.expression_id())
    }

    /// Returns a copy of this datagram with the 4-bit expression state updated
    /// without modifying status flags or emote bits.
    pub fn with_expression_raw(mut self, expr_id: u8) -> Self {
        self.flags =
            (self.flags & !AvatarFlags::EXPRESSION_MASK) | AvatarFlags::pack_expression(expr_id);
        self
    }

    /// Returns a copy of this datagram with the [`ExpressionState`] set.
    pub fn with_expression(self, expr: ExpressionState) -> Self {
        self.with_expression_raw(expr.as_u8())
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

/// Authoritative transform record held in ephemeral memory on the active world
/// host or spatial cell server (never persisted into `LoroDoc`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostItemState {
    pub item_id: u64,
    pub owner_sender_hash: u64,
    pub last_tick: u64,
    pub last_seq: u32,
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub flags: u16,
    pub rollback_corrections_applied: u64,
}

/// Active world host / spatial cell server reconciler for ephemeral QUIC
/// datagrams.
#[derive(Debug, Default)]
pub struct WorldHostReconciler {
    items: HashMap<u64, HostItemState>,
    pub accepted_datagrams: u64,
    pub dropped_datagrams: u64,
    /// Invariant: ephemeral datagram reconciliation MUST NEVER write to LoroDoc.
    pub crdt_writes: u64,
    pub connected_clients: u64,
}

impl WorldHostReconciler {
    pub fn new() -> Self {
        Self {
            items: HashMap::new(),
            accepted_datagrams: 0,
            dropped_datagrams: 0,
            crdt_writes: 0,
            connected_clients: 1,
        }
    }

    /// Ingest an unreliable QUIC datagram from an authenticated connection
    /// (`authenticated_sender_hash`).
    pub fn ingest_datagram(
        &mut self,
        authenticated_sender_hash: u64,
        raw: &[u8],
    ) -> Result<HostItemState, DatagramError> {
        let pkt = match ItemTransformDatagram::decode(raw) {
            Ok(p) => p,
            Err(e) => {
                self.dropped_datagrams += 1;
                return Err(e);
            }
        };

        if pkt.sender_key_hash != authenticated_sender_hash {
            self.dropped_datagrams += 1;
            return Err(DatagramError::SenderMismatch);
        }

        let is_rollback_correction =
            (pkt.flags & (crate::abi::FLAG_ROLLBACK_CORRECTION as u16)) != 0;

        if let Some(existing) = self.items.get_mut(&pkt.item_id) {
            if existing.owner_sender_hash != authenticated_sender_hash {
                self.dropped_datagrams += 1;
                return Err(DatagramError::SenderMismatch);
            }
            if pkt.seq <= existing.last_seq
                || (pkt.tick < existing.last_tick && !is_rollback_correction)
            {
                self.dropped_datagrams += 1;
                return Err(DatagramError::StaleFrame);
            }
            existing.last_tick = pkt.tick;
            existing.last_seq = pkt.seq;
            existing.pos = pkt.pos;
            existing.rot = pkt.rot;
            existing.vel = pkt.vel;
            existing.flags = pkt.flags;
            if is_rollback_correction {
                existing.rollback_corrections_applied += 1;
            }
            self.accepted_datagrams += 1;
            return Ok(*existing);
        }

        let state = HostItemState {
            item_id: pkt.item_id,
            owner_sender_hash: authenticated_sender_hash,
            last_tick: pkt.tick,
            last_seq: pkt.seq,
            pos: pkt.pos,
            rot: pkt.rot,
            vel: pkt.vel,
            flags: pkt.flags,
            rollback_corrections_applied: u64::from(is_rollback_correction),
        };
        self.items.insert(pkt.item_id, state);
        self.accepted_datagrams += 1;
        Ok(state)
    }

    pub fn get_item(&self, item_id: u64) -> Option<&HostItemState> {
        self.items.get(&item_id)
    }
}

/// Derive the 64-bit sender key hash from a 32-byte Ed25519 public key.
pub fn sender_key_hash(key: &[u8; 32]) -> u64 {
    u64::from_le_bytes(key[0..8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagram_roundtrip_and_spoof_rejection() {
        let pkt = ItemTransformDatagram {
            version: ITEM_DATAGRAM_VERSION,
            kind: DATAGRAM_KIND_VEHICLE,
            flags: 1,
            item_id: 42,
            sender_key_hash: 0xDEAD_BEEF_CAFE_BABE,
            tick: 10,
            seq: 1,
            pos: [1.5, 64.65, -2.25],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [3.0, 0.0, 1.0],
        };
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), ITEM_DATAGRAM_SIZE);
        let decoded = ItemTransformDatagram::decode(&bytes).unwrap();
        assert_eq!(decoded, pkt);

        let mut host = WorldHostReconciler::new();
        assert_eq!(
            host.ingest_datagram(0x1111, &bytes),
            Err(DatagramError::SenderMismatch)
        );
        assert!(host.ingest_datagram(0xDEAD_BEEF_CAFE_BABE, &bytes).is_ok());
        assert_eq!(host.crdt_writes, 0);
    }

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

        assert!(!muted.is_typing());
        let typing = muted.with_typing(true);
        assert!(typing.is_typing());
        assert_eq!(typing.flags, AvatarFlags::GROUNDED | AvatarFlags::TYPING);
        let roundtripped = AvatarDatagram::decode(&typing.encode()).unwrap();
        assert!(roundtripped.is_typing());
        assert!(!roundtripped.with_typing(false).is_typing());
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

    #[test]
    fn packs_and_unpacks_emote_and_expression_bits_in_48_byte_wire_format() {
        let base = AvatarDatagram {
            pos: [3.0, 64.5, -1.25],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.5, 0.0, 0.5],
            tick: 77,
            flags: AvatarFlags::GROUNDED | AvatarFlags::VOICE_ACTIVE,
        };

        let with_social = base
            .with_emote(EmoteId::Cheer)
            .with_expression(ExpressionState::Happy);

        let wire = with_social.encode();
        assert_eq!(wire.len(), 48);

        let decoded = AvatarDatagram::decode(&wire).expect("decode valid 48B datagram");
        assert_eq!(decoded, with_social);
        assert_eq!(decoded.emote(), EmoteId::Cheer);
        assert_eq!(decoded.emote_id(), 3);
        assert_eq!(decoded.expression(), ExpressionState::Happy);
        assert_eq!(decoded.expression_id(), 1);
        assert!(decoded.is_voice_active());
        assert_ne!(decoded.flags & AvatarFlags::GROUNDED, 0);
        assert_eq!(decoded.flags & AvatarFlags::FLYING, 0);

        // Overwriting emote/expression with 4-bit max values must not bleed into adjacent bits.
        let maxed = decoded.with_emote_raw(0xFF).with_expression_raw(0xFF);
        assert_eq!(maxed.emote_id(), 0x0F);
        assert_eq!(maxed.expression_id(), 0x0F);
        assert!(maxed.is_voice_active());
        assert_ne!(maxed.flags & AvatarFlags::GROUNDED, 0);
        assert_eq!(maxed.flags & AvatarFlags::TYPING, 0);

        // Clearing emote/expression restores the exact base flags.
        let cleared = maxed
            .with_emote(EmoteId::None)
            .with_expression(ExpressionState::Neutral);
        assert_eq!(cleared.flags, base.flags);
    }
}
