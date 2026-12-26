//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, host-signed capability
//! ACLs, host-gated signed intents, permissions, Loro undo, bounded
//! [`crdt_worker::CrdtWorker`] actor, iroh ticket host/join transport,
//! federated DID identity, deep-link invite, passkey backup primitives,
//! hardened P2P lifecycle ([`direct`]) and multi-peer gossip sync
//! ([`swarm`]) modules, the Area-of-Interest (AoI) direct QUIC datagram avatar
//! mesh (`aoi`, `mesh`, `mesh_packet`, `sim`), encrypted blob distribution,
//! per-viewer key envelopes, 3D forensic watermarking, the hybrid
//! remote-WASM + DID-signed local-fallback script runtime, plus Ed25519
//! invite links, single-instance IPC, and local world history:
//! - [`aoi`]: Tiered Area-of-Interest (AoI) distance hysteresis, direct-link cap, and teardown lifecycle.
//! - [`direct`]: Hardened 1-to-1 P2P host/join lifecycle over `iroh` + `loro`.
//! - [`identity`]: Persistent federated identity, on-disk world state, `did:key` Ed25519 signing, BLAKE3 content verification, ownership receipts, and escrow bundles.
//! - [`manifold`]: Curved-manifold geometry and surface frame math.
//! - [`mesh`]: Direct P2P QUIC datagram avatar mesh with `iroh-gossip` + `LoroDoc` sync.
//! - [`mesh_packet`]: 32 B avatar datagram codec, monotonic `TickFilter`, and gossip presence/CRDT messages.
//! - [`net`]: `iroh` ticket host/join transport.
//! - [`packet`]: 48 B avatar state packet codec.
//! - [`sim`]: Multi-peer swarm bandwidth scaling and lossy-link jitter/HOL simulator.
//! - [`swarm`]: Hardened multi-peer `iroh-gossip` swarm with neighbor tracking, failover rejoin, and single-responder delta sync.
//! - [`terrain`]: Deterministic seeded planetary terrain.
//! - [`world_doc`]: Loro world document with host-side admission.
//! - [`protocol`]: Framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`, `MSG_BUILD_INTENT`, `MSG_INTENT_RESULT`, `MSG_RETURN_NOTICE`, `MSG_SYNC_REQ`).
//! - [`sandbox`]: Fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: Compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: Non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: Hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.
//! - [`backup`], [`signed_invite`], [`session`]: Signed deep-link world invites, passkey PRF / recovery kit backup, and onboarding / P2P session orchestration.
//!
//! Also provides hybrid client prediction with resilient remote WASM
//! fallback, encrypted streaming placeholder loading, bounded BLAKE3
//! ciphertext LRU caching, and proactive session key management
//! (DECISIONS D20; see `docs/HYBRID-WASM-RESILIENCE.md`), as well as deterministic
//! 30–60 Hz local prediction, unreliable QUIC datagram transform
//! reconciliation, and asynchronous rate-limited remote WASM RPC scheduling
//! for interactive UGC items (DECISIONS D21; see `docs/LOCAL-PREDICTION-ASYNC-WASM.md`).
//!
//! Design invariants:
//! - Federated DID keys are isolated from Second Life credentials (TPV isolation).
//! - Raw connection tickets and unencrypted DID private keys are never transmitted to a central server.
//! - HTTPS invite URLs place encoded payloads strictly in the URL fragment (`#...`).
//! - User-facing errors and prompts use plain language without protocol jargon.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

// Canonical public subsystems (DECISIONS D11)
pub mod abi;
pub mod acl;
pub mod aoi;
pub mod asset_loader;
pub mod authority;
pub mod avatar;
pub mod backup;
pub mod blob;
#[cfg(feature = "c-abi")]
pub mod c_abi;
pub mod chat;
pub mod checkpoint;
pub mod compat;
pub mod crdt_worker;
pub mod datagram;
pub mod directory;
pub mod encrypted_cache;
pub mod envelope;
pub mod error;
#[cfg(feature = "uniffi")]
pub mod ffi;
pub mod glb;
pub mod health;
pub mod history;
pub mod identity;
pub mod inverse_compiler;
pub mod ipc;
pub mod loader;
pub mod manifest;
pub mod manifold;
pub mod mesh;
pub mod net;
pub mod p2p_blobs;
pub mod packet;
pub mod prediction;
pub mod primitive_program;
pub mod procedural;
pub mod protocol;
pub mod remote_wasm;
pub mod report;
pub mod runtime;
pub mod safety;
pub mod sandbox;
pub mod session;
pub mod session_core;
pub mod session_keys;
pub mod settings;
pub mod signed_invite;
pub mod sim;
pub mod social;
pub mod swarm;
pub mod terrain;
pub mod transport;
pub mod undo;
pub mod verify;
pub mod voice;
pub mod wasm_session;
pub mod watermark;
pub mod world;
pub mod world_doc;

// Internal/consolidated modules re-exported under their canonical owners
// (`manifold`, `world_doc`, `net::direct`, `mesh`, `acl::permissions`)
pub(crate) mod controller;
pub(crate) mod crdt;
pub(crate) mod direct;
pub(crate) mod mesh_packet;
pub(crate) mod permissions;

pub use acl::{AclState, CapabilityToken, Role};
pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
pub use asset_loader::{
    AssetFailureReason, AssetRenderState, EncryptedAssetLoader, LoadedAsset, PlaceholderKind,
    UnsupportedGltfExtensionKind,
};
pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
pub use avatar::AvatarFrame;
pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
pub use chat::{
    decode_chat_delivery, decode_chat_request, encode_chat_delivery, encode_chat_request,
    sanitize_chat_body, within_chat_range, ChatChannel, ChatError, ChatMessage, ChatRateLimiter,
    ChatRequest, CHAT_INBOX_CAPACITY, CHAT_PAYLOAD_VERSION, MAX_CHAT_BODY_BYTES, SAY_RANGE_METERS,
    SHOUT_RANGE_METERS, STATUS_CHAT_INVALID, STATUS_CHAT_RATE_LIMITED,
    STATUS_CHAT_RECIPIENT_NOT_FOUND, TAG_CHAT, WHISPER_RANGE_METERS,
};
pub use compat::{
    AvatarManifest, AvatarRigProfile, CompatError, IdentityMapping, InventoryReceipt,
    LicensePermissions, LinkpointIdentityClaim, WorldInviteLink, DEEP_LINK_PREFIX, SCHEMA_VERSION,
};
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, CrdtError,
    IntoAssetHash, SceneNodeMeta, SpawnObjectParams, WorldCrdt, WorldError,
    DEFAULT_MAX_AUTO_CHECKPOINTS, REMOTE_ORIGIN_PREFIX,
};
pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, SyncCoalescer, SyncGuard, TryImportError,
    DEFAULT_COMMAND_CAPACITY, DEFAULT_OUTGOING_DIFF_CAPACITY,
};
pub use datagram::{AvatarDatagram, AvatarFlags, EmoteId, ExpressionState, AVATAR_DATAGRAM_BYTES};
pub use directory::{
    canonical_entry_signing_message, canonical_feed_signing_message, classify_entry_verification,
    fetch_http_bytes, format_ed25519_signature, format_verifying_key, is_entry_blocked,
    parse_ed25519_signature, parse_verifying_key, sign_entry, sign_feed, validate_http_url,
    verify_entry_signature, verify_feed_signature, DirectoryEntry, DirectoryFeed, DirectoryQuery,
    EntryKind, GridRef, HttpFetchError, HttpFetchResponse, ManifoldRef, MaturityRating, PackageRef,
    PlatformSupport, Verification, VerificationState, DEFAULT_DIRECTORY_HTTP_TIMEOUT,
    DIRECTORY_SCHEMA_VERSION, MAX_DIRECTORY_HTTP_BYTES,
};
pub use envelope::{
    DiffKind, LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, SignedDiffEnvelope,
    WatermarkIssuanceRecord, MAX_CRDT_ENVELOPE_FRAME_BYTES, MAX_DIFF_BYTES, MAX_ENVELOPE_BYTES,
    MAX_ENVELOPE_OVERHEAD, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT, MSG_CHECKPOINT_RESTORE,
    MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
pub use error::AssetError;
pub use glb::{
    AlphaMode, EmbeddedTexture, GpuUploadBuffer, MeshSubmesh, PbrMaterial, PbrTextureRef,
    PrimitiveTopology, TextureSampler, VolatileMesh, GLB_MAGIC,
};
pub use health::{
    BadgeSeverity, BlockedActionKind, BlockedActionNotice, HealthStatus, ItemHealthBadge,
    ItemStatusBadge, ReconnectAction,
};
pub use identity::{
    decode_did_key, did_to_verifying_key, encode_did_key, verify_did_signature, verify_domain,
    verifying_key_to_did, BuyerReceipt, IdentityError, IdentityKeypair, ViewerSessionKeypair,
};
pub use inverse_compiler::{
    compile_mesh, parse_obj, CompileReport, CompiledProgram, InputMesh, InverseCompileError,
    InverseCompileOptions, InverseCompilerLimits,
};
pub use loader::ClientAssetLoader;
pub use mesh::{
    AvatarMeshNode, AvatarPacket as MeshAvatarPacket, GossipMessage, LocalAvatarState, MeshConfig,
    MeshStats, MeshStatsSnapshot, PresenceHeartbeat, RemoteAvatarState, TickFilter,
    AVATAR_DATAGRAM_ALPN, DEFAULT_PLANET_TOPIC, MSG_PRESENCE, QUIC_MIN_MTU,
};
pub use p2p_blobs::{
    BlobSource, EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm,
    SwarmMetrics as BlobSwarmMetrics, DEFAULT_MAX_CACHE_BYTES,
};
pub use packet::{AvatarPacket, AVATAR_PACKET_LEN};
pub use permissions::{
    ParcelBounds, ParcelRule, PermissionFlags, Role as WorldRole, TerrainEditPolicy, VisitorRules,
    WorldPolicy, PERM_COPY, PERM_DEFAULT_FULL, PERM_LOCKED, PERM_MODIFY, PERM_NONE, PERM_TRANSFER,
};
pub use primitive_program::{
    PrimitiveProgram, PrimitiveProgramError, PrimitiveProgramLimits, PrimitiveSign, SignedPrimitive,
};
pub use procedural::{
    derive_node_seed, DeterministicRng, EffectiveBudgets, GeneratedWorld, Heightfield,
    ProceduralBudgets, ProceduralEngine, ProceduralError, ProceduralLimits, ProceduralMaterial,
    ProceduralMesh, ProceduralOperator, ProceduralOperatorKind, ProceduralOutputs, ProceduralParam,
    ProceduralSpec,
};
pub use protocol::{
    AvatarFrame as IntentAvatarFrame, AvatarPacket as IntentAvatarPacket, BuildIntent,
    DelegationScope, DelegationToken, IntentResult, ObjectReturnNotice, ProtocolError,
    RejectionReason, ReturnedObjectRecord, SceneNodeId,
    SignedDiffEnvelope as HostSignedDiffEnvelope, SignedIntentEnvelope, VoxelEdit,
    MAX_DIFF_PAYLOAD_BYTES, MSG_BUILD_INTENT, MSG_INTENT_RESULT, MSG_RETURN_NOTICE,
};
pub use protocol::{CreatorRpcTransport, MSG_SCRIPT_RPC};
pub use report::{
    deliver_report_http, deliver_report_https, deliver_report_https_with_root_certs,
    ReportCategory, ReportTargetType, SignedAbuseReport,
};
pub use runtime::InteractiveItemRuntime;
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use session::{
    parse_peer_id, read_frame, run_planet_swarm, run_session, write_frame, AbuseReportRequest,
    BlockingSessionError, BlockingWorldSession, ChatFrame, DatagramChannel, InMemorySwarmHub,
    PeerRole, RenderedAvatar, SessionCreatorRpcTransport, SessionStats, SwarmMessage, VoiceFrame,
    WorldSession, DEFAULT_REPORT_ENDPOINT_URL,
};
pub use settings::{
    compute_look_delta, default_screenshots_dir, default_settings_path, gameplay_input_allowed,
    next_screenshot_path, resolve_escape_press, ClientSettings, UiOverlayState,
    CAMERA_BOOM_DISTANCE_STEP, DEFAULT_CAMERA_BOOM_DISTANCE, DEFAULT_FOV_DEGREES,
    DEFAULT_KEYBOARD_LOOK_SCALE, DEFAULT_MOUSE_SENSITIVITY, FOV_DEGREES_STEP,
    KEYBOARD_LOOK_SCALE_STEP, LOD0_TRIANGLE_PRESETS, MAX_CAMERA_BOOM_DISTANCE, MAX_FOV_DEGREES,
    MAX_KEYBOARD_LOOK_SCALE, MAX_MAX_LOD0_TRIANGLES, MAX_MOUSE_SENSITIVITY,
    MIN_CAMERA_BOOM_DISTANCE, MIN_FOV_DEGREES, MIN_KEYBOARD_LOOK_SCALE, MIN_MAX_LOD0_TRIANGLES,
    MIN_MOUSE_SENSITIVITY, MOUSE_SENSITIVITY_STEP,
};
pub use social::{
    did_to_endpoint_id, endpoint_id_to_did, FriendCode, FriendRecord, FriendView, FriendsStore,
    Joinability, PeerPresence, PendingFriendRequest, PendingInviteRequest, PresenceStatus,
    ReceivedInvite, SignedSocialEnvelope, SocialError, SocialMessage, SocialNode, SocialSnapshot,
    DEFAULT_PRESENCE_TTL_SECS, FRIEND_CODE_PREFIX, MAX_SOCIAL_FRAME_BYTES, SOCIAL_ALPN,
    SOCIAL_PROTOCOL_VERSION,
};
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
pub use verify::{
    verify_and_import_envelope, verify_envelope_for_doc, ImportOutcome, ModerationEvent,
    ModerationReason,
};
pub use voice::{
    compute_rms, compute_spatial_audio, mix_spatial_stereo, read_voice_signal_frame,
    send_voice_signal, send_voice_signals, within_voice_range, AdmittedPeers, IncomingVoiceSignal,
    JitterPop, ListenerPose, LocalMicState, PeerJitterBuffer, PeerVoiceState, SpatialAudioParams,
    VadDetector, VoiceConfig, VoiceConnectionStatus, VoiceDatagram, VoiceSession,
    VoiceSignalPayload, VoiceSignalingHandler, VoiceSignalingMetrics, VoiceState,
    DEFAULT_MAX_SIGNAL_BYTES, DEFAULT_MAX_VOICE_PEERS, JITTER_PREBUFFER_FRAMES, MAX_JITTER_FRAMES,
    MAX_VOICE_OPUS_BYTES, REMOTE_SPEAKING_TIMEOUT, VAD_HANGOVER_FRAMES, VAD_RMS_THRESHOLD,
    VOICE_DATAGRAM_DIRECT_HEADER_BYTES, VOICE_DATAGRAM_MAGIC, VOICE_DATAGRAM_RELAYED_HEADER_BYTES,
    VOICE_FRAME_SAMPLES, VOICE_SAMPLE_RATE, VOICE_SIGNAL_ALPN,
};
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};
pub use world_doc::{AdmissionError, Landmark, PeerProfile, SceneProp, WorldDoc, MAX_LANDMARKS};
