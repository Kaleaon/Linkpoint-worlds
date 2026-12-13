//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, hardened 1-to-1 P2P networking, and direct QUIC stream sync with
//! `iroh-gossip` for Linkpoint Worlds.
//!
//! - [`controller`]: Engine-agnostic spherical manifold locomotion and camera controller.
//! - [`crdt`]: Section 5 `WorldCrdt` schema (`world`, `scene`, `terrain`).
//! - [`direct`]: Section 6 1-to-1 P2P networking (`iroh` + `loro` live CRDT diffs + avatar
//!   datagrams) with reconnecting host accept loop, bounded exponential-backoff joiner, and
//!   coordinated `CancellationToken` task teardown.
//! - [`math`]: Core vector and quaternion math primitives.
//! - [`swarm`]: Section 7 multi-peer `iroh-gossip` swarm with both direct QUIC stream initial sync
//!   (`start_planet_swarm`) and hardened lifecycle/rejoin + single-responder delta sync
//!   (`run_planet_swarm_with_rejoin`).
//! - [`sync`]: Direct 1-to-1 QUIC stream CRDT snapshot/delta sync (`planet-sync/1`).

pub mod controller;
pub mod crdt;
pub mod direct;
pub mod math;
pub mod swarm;
pub mod sync;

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
