//! `worlds-core`: P2P networking, Area-of-Interest (AoI) direct QUIC datagram
//! avatar mesh, and `LoroDoc` CRDT state sync for Linkpoint Worlds.

pub mod aoi;
pub mod mesh;
pub mod packet;
pub mod sim;

pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
pub use packet::{
    AvatarPacket, GossipMessage, PresenceHeartbeat, TickFilter, AVATAR_DATAGRAM_ALPN,
    MSG_CRDT_DIFF, MSG_PRESENCE, MSG_SYNC_REQ, QUIC_MIN_MTU,
};
