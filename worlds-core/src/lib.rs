//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, bounded [`crdt_worker::CrdtWorker`] actor, and direct QUIC stream
//! sync with iroh-gossip for Linkpoint Worlds.
//!
//! All `LoroDoc` import, export, and commit operations in [`session`] and
//! [`swarm::run_planet_swarm`] are offloaded to a bounded
//! [`crdt_worker::CrdtWorker`] actor running on a dedicated blocking thread so
//! QUIC I/O, gossip polling, and 15–30 Hz avatar frame loops remain responsive
//! during large snapshot operations.

pub mod controller;
pub mod crdt;
pub mod crdt_worker;
pub mod math;
pub mod session;
pub mod swarm;
pub mod sync;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::WorldCrdt;
pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, TryImportError, DEFAULT_COMMAND_CAPACITY,
    DEFAULT_OUTGOING_DIFF_CAPACITY,
};
pub use math::{Quat, Vec2, Vec3};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
