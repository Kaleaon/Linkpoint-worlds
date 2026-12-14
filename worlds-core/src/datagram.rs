//! Ephemeral interactive item transform reconciliation over unreliable QUIC
//! datagrams (84 bytes, little-endian).
//!
//! Matches `docs/LOCAL-PREDICTION-ASYNC-WASM.md` §4 and `docs/ARCHITECTURE.md`
//! §3.2:
//! - Ephemeral transforms NEVER enter `LoroDoc` CRDT.
//! - Sender identity is bound to the authenticated QUIC/gossip sender key hash.
//! - Late, duplicate, malformed, or spoofed datagrams are dropped.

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
}
