//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, direct QUIC stream sync with iroh-gossip, hybrid client prediction
//! with resilient remote WASM fallback, encrypted streaming placeholder loader,
//! bounded BLAKE3 ciphertext LRU cache, and proactive session key management
//! for Linkpoint Worlds.
//!
//! See `docs/HYBRID-WASM-RESILIENCE.md` for the hybrid prediction & resilience specification.

pub mod asset_loader;
pub mod blake3;
pub mod controller;
pub mod crdt;
pub mod encrypted_cache;
pub mod manifold;
pub mod math;
pub mod prediction;
pub mod session_keys;
pub mod swarm;
pub mod sync;
pub mod wasm_session;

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
