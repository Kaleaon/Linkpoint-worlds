//! `worlds-core`: P2P networking, Area-of-Interest (AoI) direct QUIC datagram
//! avatar mesh, `LoroDoc` CRDT schema, and direct QUIC stream sync for Linkpoint Worlds.

pub mod aoi;
pub mod crdt;
pub mod mesh;
pub mod packet;
pub mod sim;
pub mod swarm;
pub mod sync;

pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use crdt::WorldCrdt;
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
pub use packet::{
    AvatarPacket, GossipMessage, PresenceHeartbeat, TickFilter, AVATAR_DATAGRAM_ALPN,
    MSG_CRDT_DIFF, MSG_PRESENCE, MSG_SYNC_REQ, QUIC_MIN_MTU,
};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
