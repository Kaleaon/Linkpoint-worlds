//! `worlds-core`: Linkpoint Worlds Rust core runtime.
//!
//! Provides engine-agnostic manifold locomotion/camera math, the Loro CRDT schema,
//! direct QUIC stream sync with `iroh-gossip`, and the hybrid remote-WASM + DID-signed
//! local-fallback script runtime:
//! - [`controller`]: Engine-agnostic spherical/curved-manifold locomotion and camera controller.
//! - [`math`]: Core math primitives (`Vec2`, `Vec3`, `Quat`).
//! - [`crdt`]: Section 5 `WorldCrdt` schema (`world`, `scene`, `terrain`).
//! - [`swarm`]: `iroh-gossip` personal planet swarm and avatar frames.
//! - [`sync`]: Direct QUIC stream CRDT snapshot/delta sync with version vectors.
//! - [`protocol`]: Framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`).
//! - [`identity`]: `did:key` Ed25519 signing, BLAKE3 content verification, ownership receipts, and escrow bundles.
//! - [`sandbox`]: Fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: Compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: Non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: Hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.

pub mod checkpoint;
pub mod controller;
pub mod crdt;
pub mod health;
pub mod identity;
pub mod math;
pub mod protocol;
pub mod runtime;
pub mod sandbox;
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
