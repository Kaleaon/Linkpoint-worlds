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

pub use worlds_core::net::{
    decode_relayed, encode_relayed, ALPN, RELAYED_DATAGRAM_LEN as RELAYED_LEN,
};
pub use worlds_core::packet::{AvatarPacket, AVATAR_PACKET_LEN as AVATAR_PACKET_BYTES};

/// Maximum total peers in a serverless host-star P2P session (host + up to 7 guests).
pub const MAX_PEERS: usize = 8;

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
}
