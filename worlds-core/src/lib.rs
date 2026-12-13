//! `worlds-core`: Serverless manifold world engine primitives, engine-agnostic
//! manifold locomotion/camera math, Loro CRDT schema, direct QUIC stream sync
//! with `iroh-gossip`, Ed25519 invite links, single-instance IPC, and local
//! world history for Linkpoint Worlds.

pub mod controller;
pub mod crdt;
pub mod crypto;
pub mod history;
pub mod invite;
pub mod ipc;
pub mod json;
pub mod math;
pub mod swarm;
pub mod sync;
pub mod transport;
pub mod world;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::WorldCrdt;
pub use math::{Quat, Vec2, Vec3};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
