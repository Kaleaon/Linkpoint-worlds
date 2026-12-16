//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, iroh ticket host/join
//! transport, encrypted blob distribution, per-viewer key envelopes, and
//! 3D forensic watermarking.

pub mod blob;
pub mod crdt;
pub mod datagram;
pub mod envelope;
pub mod error;
pub mod glb;
pub mod identity;
pub mod loader;
pub mod manifold;
pub mod net;
pub mod p2p_blobs;
pub mod packet;
pub mod terrain;
pub mod voice;
pub mod watermark;
pub mod world_doc;

pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use crdt::{IntoAssetHash, WorldCrdt};
pub use datagram::{AvatarDatagram, AvatarFlags, AVATAR_DATAGRAM_BYTES};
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
pub use p2p_blobs::{
    EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm, SwarmMetrics as BlobSwarmMetrics,
};
pub use voice::{
    compute_spatial_audio, read_voice_signal_frame, send_voice_signal, send_voice_signals,
    AdmittedPeers, IncomingVoiceSignal, ListenerPose, LocalMicState, PeerVoiceState,
    SpatialAudioParams, VoiceConfig, VoiceConnectionStatus, VoiceSession, VoiceSignalPayload,
    VoiceSignalingHandler, VoiceSignalingMetrics, VoiceState, DEFAULT_MAX_SIGNAL_BYTES,
    DEFAULT_MAX_VOICE_PEERS, VOICE_SIGNAL_ALPN,
};
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};
