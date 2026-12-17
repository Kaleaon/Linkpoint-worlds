//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, host-signed capability
//! ACLs, bounded [`crdt_worker::CrdtWorker`] actor, iroh ticket host/join
//! transport, the Area-of-Interest (AoI) direct QUIC datagram avatar mesh
//! (`aoi`, `mesh`, `mesh_packet`, `sim`), encrypted blob distribution,
//! per-viewer key envelopes, 3D forensic watermarking, deep-link world
//! invites, passkey DID backup primitives, and the hybrid remote-WASM +
//! DID-signed local-fallback script runtime:
//! - [`aoi`]: Tiered Area-of-Interest (AoI) distance hysteresis, direct-link cap, and teardown lifecycle.
//! - [`identity`]: Persistent federated identity, on-disk world state, `did:key` Ed25519 signing, BLAKE3 content verification, ownership receipts, and escrow bundles.
//! - [`manifold`]: Curved-manifold geometry and surface frame math.
//! - [`mesh`]: Direct P2P QUIC datagram avatar mesh with `iroh-gossip` + `LoroDoc` sync.
//! - [`mesh_packet`]: 32 B avatar datagram codec, monotonic `TickFilter`, and gossip presence/CRDT messages.
//! - [`net`]: `iroh` ticket host/join transport.
//! - [`packet`]: 48 B avatar state packet codec.
//! - [`sim`]: Multi-peer swarm bandwidth scaling and lossy-link jitter/HOL simulator.
//! - [`terrain`]: Deterministic seeded planetary terrain.
//! - [`world_doc`]: Loro world document with host-side admission.
//! - [`protocol`]: Framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`).
//! - [`sandbox`]: Fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: Compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: Non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: Hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.
//! - [`backup`], [`deeplink`], [`invite`], [`session`]: Deep-link world invites, passkey PRF / recovery kit backup, and onboarding / P2P session orchestration.
//!
//! Also provides hybrid client prediction with resilient remote WASM
//! fallback, encrypted streaming placeholder loading, bounded BLAKE3
//! ciphertext LRU caching, and proactive session key management
//! (DECISIONS D20; see `docs/HYBRID-WASM-RESILIENCE.md`).
//!
//! Design invariants:
//! - Federated DID keys are isolated from Second Life credentials (TPV isolation).
//! - Raw connection tickets and unencrypted DID private keys are never transmitted to a central server.
//! - HTTPS invite URLs place encoded payloads strictly in the URL fragment (`#...`).
//! - User-facing errors and prompts use plain language without protocol jargon.

pub mod acl;
pub mod aoi;
pub mod asset_loader;
pub mod avatar;
pub mod backup;
pub mod blake3;
pub mod blob;
pub mod checkpoint;
pub mod crdt;
pub mod crdt_worker;
pub mod datagram;
pub mod deeplink;
pub mod encrypted_cache;
pub mod envelope;
pub mod error;
pub mod glb;
pub mod health;
pub mod identity;
pub mod invite;
pub mod loader;
pub mod manifold;
pub mod mesh;
pub mod mesh_packet;
pub mod net;
pub mod p2p_blobs;
pub mod packet;
pub mod prediction;
pub mod protocol;
pub mod report;
pub mod runtime;
pub mod safety;
pub mod sandbox;
pub mod session;
pub mod session_keys;
pub mod sim;
pub mod terrain;
pub mod verify;
pub mod voice;
pub mod wasm_session;
pub mod watermark;
pub mod world_doc;

pub use acl::{AclState, CapabilityToken, Role};
pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use avatar::{AvatarFrame, AvatarPacket};
pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, IntoAssetHash,
    WorldCrdt, WorldError,
};
pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, SyncCoalescer, SyncGuard, TryImportError,
    DEFAULT_COMMAND_CAPACITY, DEFAULT_OUTGOING_DIFF_CAPACITY,
};
pub use datagram::{AvatarDatagram, AvatarFlags, AVATAR_DATAGRAM_BYTES};
pub use envelope::{
    DiffKind, LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, SignedDiffEnvelope,
    WatermarkIssuanceRecord, MAX_ENVELOPE_BYTES, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT,
    MSG_CHECKPOINT_RESTORE, MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
pub use error::AssetError;
pub use glb::{GpuUploadBuffer, VolatileMesh, GLB_MAGIC};
pub use identity::{
    decode_did_key, encode_did_key, verify_did_signature, BuyerReceipt, IdentityKeypair,
    ViewerSessionKeypair,
};
pub use loader::{ClientAssetLoader, LoadedAsset};
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
pub use mesh_packet::{
    AvatarPacket as MeshAvatarPacket, GossipMessage, PresenceHeartbeat, TickFilter,
    AVATAR_DATAGRAM_ALPN, MSG_PRESENCE, QUIC_MIN_MTU,
};
pub use p2p_blobs::{
    EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm, SwarmMetrics as BlobSwarmMetrics,
};
pub use report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use session::{AbuseReportRequest, ChatFrame, RenderedAvatar, VoiceFrame, WorldSession};
pub use verify::{verify_and_import_envelope, ImportOutcome, ModerationEvent, ModerationReason};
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
pub use world_doc::SceneProp;
