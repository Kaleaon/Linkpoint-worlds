//! Ephemeral 20–30 Hz avatar movement datagrams.
//!
//! Delegates directly to the canonical validated 48-byte [`worlds_core::packet::AvatarPacket`]
//! codec (which enforces finite coordinates and unit quaternion norms on decode) and
//! wrap-safe monotonic tick ordering ([`worlds_core::packet::is_newer_tick`]).

pub use worlds_core::packet::{
    is_newer_tick, AvatarPacket, AVATAR_PACKET_LEN as AVATAR_PACKET_SIZE,
};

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
}
