//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, direct QUIC stream sync with iroh-gossip, encrypted blob distribution,
//! per-viewer key envelopes, and 3D forensic watermarking for Linkpoint Worlds.

pub mod blob;
pub mod controller;
pub mod crdt;
pub mod envelope;
pub mod error;
pub mod glb;
pub mod identity;
pub mod loader;
pub mod math;
pub mod p2p_blobs;
pub mod swarm;
pub mod sync;
pub mod watermark;

pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::{IntoAssetHash, WorldCrdt};
pub use envelope::{
    LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, WatermarkIssuanceRecord,
    MAX_ENVELOPE_BYTES,
};
pub use error::AssetError;
pub use glb::{GpuUploadBuffer, VolatileMesh, GLB_MAGIC};
pub use identity::{
    decode_did_key, encode_did_key, verify_did_signature, BuyerReceipt, IdentityKeypair,
    ViewerSessionKeypair,
};
pub use loader::{ClientAssetLoader, LoadedAsset};
pub use math::{Quat, Vec2, Vec3};
pub use p2p_blobs::{
    EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm, SwarmMetrics as BlobSwarmMetrics,
};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};
