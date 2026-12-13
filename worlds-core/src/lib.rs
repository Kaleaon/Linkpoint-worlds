//! `worlds-core`: host-gated signed intents, engine-agnostic manifold
//! locomotion/camera math, Loro CRDT schema, permissions, undo, dual-channel
//! networking, and direct QUIC stream sync with iroh-gossip for Linkpoint Worlds.

pub mod authority;
pub mod controller;
pub mod crdt;
pub mod identity;
pub mod math;
pub mod permissions;
pub mod protocol;
pub mod session;
pub mod swarm;
pub mod sync;
pub mod undo;

pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::{CrdtError, SceneNodeMeta, SpawnObjectParams, WorldCrdt, REMOTE_ORIGIN_PREFIX};
pub use identity::{
    did_to_verifying_key, verify_domain, verifying_key_to_did, IdentityError, IdentityKeypair,
};
pub use math::{Quat, Vec2, Vec3};
pub use permissions::{
    ParcelBounds, ParcelRule, PermissionFlags, Role, TerrainEditPolicy, VisitorRules, WorldPolicy,
    PERM_COPY, PERM_DEFAULT_FULL, PERM_LOCKED, PERM_MODIFY, PERM_NONE, PERM_TRANSFER,
};
pub use protocol::{
    AvatarFrame, AvatarPacket, BuildIntent, DelegationScope, DelegationToken, IntentResult,
    ObjectReturnNotice, ProtocolError, RejectionReason, ReturnedObjectRecord, SceneNodeId,
    SignedDiffEnvelope, SignedIntentEnvelope, VoxelEdit, MAX_DIFF_PAYLOAD_BYTES, MSG_AVATAR_POS,
    MSG_BUILD_INTENT, MSG_CRDT_DIFF, MSG_INTENT_RESULT, MSG_RETURN_NOTICE, MSG_SYNC_REQ,
};
pub use session::{
    read_frame, run_planet_swarm, run_session, write_frame, DatagramChannel, InMemorySwarmHub,
    PeerRole, SessionStats, SwarmMessage,
};
pub use swarm::{
    start_planet_swarm, AvatarFrame as SwarmAvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole,
    DEPRECATED_MSG_SYNC_REQ, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
