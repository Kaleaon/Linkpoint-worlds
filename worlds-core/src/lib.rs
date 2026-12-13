//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, host-signed capability ACLs, and direct QUIC stream sync with
//! iroh-gossip for Linkpoint Worlds.

pub mod acl;
pub mod avatar;
pub mod controller;
pub mod crdt;
pub mod envelope;
pub mod math;
pub mod swarm;
pub mod sync;
pub mod verify;

pub use acl::{AclState, CapabilityToken, Role};
pub use avatar::{AvatarFrame, AvatarPacket};
pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, WorldCrdt,
    WorldError,
};
pub use envelope::{
    DiffKind, SignedDiffEnvelope, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT, MSG_CHECKPOINT_RESTORE,
    MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
pub use math::{Quat, Vec2, Vec3};
pub use swarm::{
    start_planet_swarm, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
pub use verify::{verify_and_import_envelope, ImportOutcome, ModerationEvent, ModerationReason};
