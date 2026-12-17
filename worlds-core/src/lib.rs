//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, host-signed capability
//! ACLs, host-gated signed intents, permissions, Loro undo, bounded
//! [`crdt_worker::CrdtWorker`] actor, iroh ticket host/join transport,
//! the Area-of-Interest (AoI) direct QUIC datagram avatar mesh
//! (`aoi`, `mesh`, `mesh_packet`, `sim`), encrypted blob distribution,
//! per-viewer key envelopes, 3D forensic watermarking, and the hybrid
//! remote-WASM + DID-signed local-fallback script runtime:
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
//! - [`protocol`]: Framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`, `MSG_BUILD_INTENT`, `MSG_INTENT_RESULT`, `MSG_RETURN_NOTICE`, `MSG_SYNC_REQ`).
//! - [`sandbox`]: Fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: Compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: Non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: Hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.
//!
//! Also provides hybrid client prediction with resilient remote WASM
//! fallback, encrypted streaming placeholder loading, bounded BLAKE3
//! ciphertext LRU caching, and proactive session key management
//! (DECISIONS D20; see `docs/HYBRID-WASM-RESILIENCE.md`).

pub mod acl;
pub mod aoi;
pub mod asset_loader;
pub mod authority;
pub mod avatar;
pub mod blake3;
pub mod blob;
pub mod checkpoint;
pub mod crdt;
pub mod crdt_worker;
pub mod datagram;
pub mod encrypted_cache;
pub mod envelope;
pub mod error;
pub mod glb;
pub mod health;
pub mod identity;
pub mod loader;
pub mod manifold;
pub mod mesh;
pub mod mesh_packet;
pub mod net;
pub mod p2p_blobs;
pub mod packet;
pub mod permissions;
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
pub mod undo;
pub mod verify;
pub mod voice;
pub mod wasm_session;
pub mod watermark;
pub mod world_doc;

pub use acl::{AclState, CapabilityToken, Role};
pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
pub use avatar::{AvatarFrame, AvatarPacket};
pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, CrdtError,
    IntoAssetHash, SceneNodeMeta, SpawnObjectParams, WorldCrdt, WorldError, REMOTE_ORIGIN_PREFIX,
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
    decode_did_key, did_to_verifying_key, encode_did_key, verify_did_signature, verify_domain,
    verifying_key_to_did, BuyerReceipt, IdentityError, IdentityKeypair, ViewerSessionKeypair,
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
pub use permissions::{
    ParcelBounds, ParcelRule, PermissionFlags, Role as WorldRole, TerrainEditPolicy, VisitorRules,
    WorldPolicy, PERM_COPY, PERM_DEFAULT_FULL, PERM_LOCKED, PERM_MODIFY, PERM_NONE, PERM_TRANSFER,
};
pub use protocol::{
    AvatarFrame as IntentAvatarFrame, AvatarPacket as IntentAvatarPacket, BuildIntent,
    DelegationScope, DelegationToken, IntentResult, ObjectReturnNotice, ProtocolError,
    RejectionReason, ReturnedObjectRecord, SceneNodeId,
    SignedDiffEnvelope as HostSignedDiffEnvelope, SignedIntentEnvelope, VoxelEdit,
    MAX_DIFF_PAYLOAD_BYTES, MSG_BUILD_INTENT, MSG_INTENT_RESULT, MSG_RETURN_NOTICE,
};
pub use report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use session::{
    read_frame, run_planet_swarm, run_session, write_frame, AbuseReportRequest, ChatFrame,
    DatagramChannel, InMemorySwarmHub, PeerRole, RenderedAvatar, SessionStats, SwarmMessage,
    VoiceFrame, WorldSession,
};
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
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
