//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, iroh ticket host/join
//! transport, plus host-gated signed intents, permissions, and Loro undo.

pub mod authority;
pub mod crdt;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod permissions;
pub mod protocol;
pub mod session;
pub mod terrain;
pub mod undo;
pub mod world_doc;

pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
pub use crdt::{CrdtError, SceneNodeMeta, SpawnObjectParams, WorldCrdt, REMOTE_ORIGIN_PREFIX};
pub use identity::{
    did_to_verifying_key, verify_domain, verifying_key_to_did, IdentityError, IdentityKeypair,
};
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
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
