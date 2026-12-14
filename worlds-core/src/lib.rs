//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, and iroh ticket
//! host/join transport, alongside the Area-of-Interest (AoI) direct
//! P2P QUIC datagram avatar mesh (`aoi`, `mesh`, `mesh_packet`, `sim`).

pub mod aoi;
pub mod identity;
pub mod manifold;
pub mod mesh;
pub mod mesh_packet;
pub mod net;
pub mod packet;
pub mod sim;
pub mod terrain;
pub mod world_doc;

pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
pub use mesh_packet::{
    AvatarPacket as MeshAvatarPacket, GossipMessage, PresenceHeartbeat, TickFilter,
    AVATAR_DATAGRAM_ALPN, MSG_CRDT_DIFF, MSG_PRESENCE, MSG_SYNC_REQ, QUIC_MIN_MTU,
};
