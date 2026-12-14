//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, host-signed capability
//! tokens and role-based write ACLs, and iroh ticket host/join transport.
//! The Stitch-merged f32 controller/math, the unauthenticated gossip
//! swarm, and the parallel `planet-sync/1` transport were removed in the
//! Dec 13, 2026 consolidation; their genuinely-ahead ideas
//! (version-vector delta sync, gossip tiering, camera/physics-query
//! controller) are recorded in D11 for B2/B3.

pub mod acl;
pub mod avatar;
pub mod crdt;
pub mod envelope;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod terrain;
pub mod verify;
pub mod world_doc;

pub use acl::{AclState, CapabilityToken, Role};
pub use avatar::{AvatarFrame, AvatarPacket};
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, WorldError,
};
pub use envelope::{
    DiffKind, SignedDiffEnvelope, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT, MSG_CHECKPOINT_RESTORE,
    MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
pub use verify::{verify_and_import_envelope, ImportOutcome, ModerationEvent, ModerationReason};
