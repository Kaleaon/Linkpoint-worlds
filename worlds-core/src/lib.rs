//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, iroh ticket host/join
//! transport, host-gated signed intents, permissions, Loro undo, encrypted
//! blob distribution, per-viewer key envelopes, and 3D forensic watermarking.

pub mod authority;
pub mod blob;
pub mod crdt;
pub mod envelope;
pub mod error;
pub mod glb;
pub mod identity;
pub mod loader;
pub mod manifold;
pub mod net;
pub mod p2p_blobs;
pub mod packet;
pub mod permissions;
pub mod protocol;
pub mod session;
pub mod terrain;
pub mod undo;
pub mod watermark;
pub mod world_doc;

pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use crdt::{
    CrdtError, IntoAssetHash, SceneNodeMeta, SpawnObjectParams, WorldCrdt, REMOTE_ORIGIN_PREFIX,
};
pub use envelope::{
    LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, WatermarkIssuanceRecord,
    MAX_ENVELOPE_BYTES,
};
pub use error::AssetError;
pub use glb::{GpuUploadBuffer, VolatileMesh, GLB_MAGIC};
pub use identity::{
    decode_did_key, did_to_verifying_key, encode_did_key, verify_did_signature, verify_domain,
    verifying_key_to_did, BuyerReceipt, IdentityError, IdentityKeypair, ViewerSessionKeypair,
};
pub use loader::{ClientAssetLoader, LoadedAsset};
pub use p2p_blobs::{
    EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm, SwarmMetrics as BlobSwarmMetrics,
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
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};
