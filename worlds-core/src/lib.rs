//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, and direct QUIC stream sync with iroh-gossip for Linkpoint Worlds.

pub mod controller;
pub mod crdt;
pub mod math;
pub mod net;
pub mod swarm;
pub mod sync;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::{ChunkKeyBuf, VoxelEdit, WorldCrdt, CHUNK_VOXEL_COUNT, VOXEL_KEYS};
pub use math::{Quat, Vec2, Vec3};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    export_coalesced_updates, fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed,
    CoalescerConfig, OutboundDiffCoalescer, SyncConfig, SyncMetrics, SyncProtocolHandler,
    SyncResult, DEFAULT_DIFF_CHANNEL_CAPACITY, DEFAULT_FLUSH_INTERVAL,
    DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES, SYNC_ALPN,
};
