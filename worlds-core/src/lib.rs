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

// Core canonical modules (always enabled, even with `default-features = false`).
pub mod build_tools;
pub mod chat;
pub mod compat;
pub mod controller;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod safety;
pub mod terrain;
pub mod world_doc;

// Re-export pinned canonical dependencies so downstream crates share exact versions.
pub use iroh;
pub use iroh_tickets;
pub use loro;

// Canonical networking, packet, chat, compat, build-tools, and world-doc re-exports.
pub use build_tools::{
    apply_rotate_drag, apply_scale_drag, apply_translate_drag, compute_duplicate_position,
    euler_deg_to_quat, gizmo_axes_for_mode, pick_gizmo_axis, quat_to_euler_deg, ray_axis_param,
    ray_plane_hit, snap_scalar, surface_tangent_frame, BuildToolsState, GizmoAxis, GizmoDragState,
    GizmoMode, InspectorField, InspectorUiState, PickRay, COLOR_PALETTE, DEFAULT_SNAP_ANGLE_DEG,
    DEFAULT_SNAP_GRID_M, DEFAULT_SNAP_SCALE_STEP,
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
pub use net::{
    HostAdmissionPolicy, HostSession, InstancePrivacy, ModerationError, PeerInfo, ReconnectConfig,
    ALPN, CLOSE_CODE_BANNED, CLOSE_CODE_BLOCKED, CLOSE_CODE_KICKED, CLOSE_CODE_LOCKED,
    CLOSE_CODE_PRIVACY_DENIED, CLOSE_CODE_WORLD_FULL, DEFAULT_MAX_PEERS, MAX_MAX_PEERS, MAX_PEERS,
    MIN_MAX_PEERS,
};
pub use packet::{AvatarPacket, AVATAR_PACKET_LEN};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use world_doc::{
    clamp_prop_scale, AdmissionError, Landmark, PeerProfile, SceneProp, WorldDoc,
    DEFAULT_PROP_COLOR, MAX_LANDMARKS, MAX_PROP_SCALE, MIN_PROP_SCALE,
};

// Optional feature-gated subsystems.
#[cfg(feature = "extras")]
pub mod abi;
#[cfg(feature = "extras")]
pub mod acl;
#[cfg(feature = "extras")]
pub mod acl_session;
#[cfg(feature = "gossip")]
pub mod acl_swarm;
#[cfg(feature = "extras")]
pub mod aoi;
#[cfg(feature = "extras")]
pub mod asset_loader;
#[cfg(feature = "extras")]
pub mod authority;
#[cfg(feature = "extras")]
pub mod avatar;
#[cfg(feature = "backup")]
pub mod backup;
#[cfg(feature = "extras")]
pub mod blob;
#[cfg(feature = "c-abi")]
pub mod c_abi;
#[cfg(feature = "extras")]
pub mod checkpoint;
#[cfg(feature = "extras")]
pub mod crdt;
#[cfg(feature = "extras")]
pub mod crdt_worker;
#[cfg(feature = "extras")]
pub mod datagram;
#[cfg(feature = "extras")]
pub mod direct;
#[cfg(feature = "extras")]
pub mod directory;
#[cfg(feature = "extras")]
pub mod encrypted_cache;
#[cfg(feature = "extras")]
pub mod envelope;
#[cfg(feature = "extras")]
pub mod error;
#[cfg(feature = "uniffi")]
pub mod ffi;
#[cfg(feature = "extras")]
pub mod glb;
#[cfg(feature = "extras")]
pub mod health;
#[cfg(feature = "extras")]
pub mod history;
#[cfg(feature = "extras")]
pub mod identity;
#[cfg(feature = "extras")]
pub mod inverse_compiler;
#[cfg(feature = "extras")]
pub mod ipc;
#[cfg(feature = "extras")]
pub mod loader;
#[cfg(feature = "extras")]
pub mod manifest;
#[cfg(feature = "gossip")]
pub mod mesh;
#[cfg(feature = "gossip")]
pub mod mesh_packet;
#[cfg(feature = "extras")]
pub mod p2p_blobs;
#[cfg(feature = "extras")]
pub mod permissions;
#[cfg(feature = "extras")]
pub mod prediction;
#[cfg(feature = "extras")]
pub mod primitive_program;
#[cfg(feature = "extras")]
pub mod procedural;
#[cfg(feature = "extras")]
pub mod protocol;
#[cfg(feature = "extras")]
pub mod remote_wasm;
#[cfg(feature = "extras")]
pub mod report;
#[cfg(feature = "wasm")]
pub mod runtime;
#[cfg(feature = "wasm")]
pub mod sandbox;
#[cfg(feature = "full")]
pub mod session;
#[cfg(feature = "full")]
pub mod session_core;
#[cfg(feature = "extras")]
pub mod session_keys;
#[cfg(feature = "extras")]
pub mod settings;
#[cfg(feature = "extras")]
pub mod signed_invite;
#[cfg(feature = "gossip")]
pub mod sim;
#[cfg(feature = "extras")]
pub mod social;
#[cfg(feature = "gossip")]
pub mod swarm;
#[cfg(feature = "extras")]
pub mod transport;
#[cfg(feature = "extras")]
pub mod undo;
#[cfg(feature = "extras")]
pub mod verify;
#[cfg(feature = "extras")]
pub mod voice;
#[cfg(feature = "wasm")]
pub mod wasm_session;
#[cfg(feature = "extras")]
pub mod watermark;
#[cfg(feature = "extras")]
pub mod world;

#[cfg(feature = "extras")]
pub use acl::{AclState, CapabilityToken, Role};
#[cfg(feature = "extras")]
pub use aoi::{AoiAction, AoiConfig, AoiManager, AoiTier, PeerEntry};
#[cfg(feature = "extras")]
pub use asset_loader::{
    AssetFailureReason, AssetRenderState, EncryptedAssetLoader, LoadedAsset, PlaceholderKind,
    UnsupportedGltfExtensionKind,
};
#[cfg(feature = "extras")]
pub use authority::{
    DiffVerifier, HostAuthority, ObjectReturnOutcome, VerifyError, SFU_ESCALATION_THRESHOLD,
};
#[cfg(feature = "extras")]
pub use avatar::AvatarFrame;
#[cfg(feature = "extras")]
pub use blob::{
    AssetFormat, AssetHash, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedBlobHeader,
    PublishedAsset,
};
#[cfg(feature = "extras")]
pub use crdt::{
    peer_id_for_endpoint, AuthorizedWorldCrdt, CheckpointMeta, CheckpointStore, CrdtError,
    IntoAssetHash, SceneNodeMeta, SpawnObjectParams, WorldCrdt, WorldError,
    DEFAULT_MAX_AUTO_CHECKPOINTS, REMOTE_ORIGIN_PREFIX,
};
#[cfg(feature = "extras")]
pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, SyncCoalescer, SyncGuard, TryImportError,
    DEFAULT_COMMAND_CAPACITY, DEFAULT_OUTGOING_DIFF_CAPACITY,
};
#[cfg(feature = "extras")]
pub use datagram::{AvatarDatagram, AvatarFlags, EmoteId, ExpressionState, AVATAR_DATAGRAM_BYTES};
#[cfg(feature = "extras")]
pub use directory::{
    canonical_entry_signing_message, canonical_feed_signing_message, classify_entry_verification,
    fetch_http_bytes, format_ed25519_signature, format_verifying_key, is_entry_blocked,
    parse_ed25519_signature, parse_verifying_key, sign_entry, sign_feed, validate_http_url,
    verify_entry_signature, verify_feed_signature, DirectoryEntry, DirectoryFeed, DirectoryQuery,
    EntryKind, GridRef, HttpFetchError, HttpFetchResponse, ManifoldRef, MaturityRating, PackageRef,
    PlatformSupport, Verification, VerificationState, DEFAULT_DIRECTORY_HTTP_TIMEOUT,
    DIRECTORY_SCHEMA_VERSION, MAX_DIRECTORY_HTTP_BYTES,
};
#[cfg(feature = "extras")]
pub use envelope::{
    DiffKind, LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, SignedDiffEnvelope,
    WatermarkIssuanceRecord, MAX_CRDT_ENVELOPE_FRAME_BYTES, MAX_DIFF_BYTES, MAX_ENVELOPE_BYTES,
    MAX_ENVELOPE_OVERHEAD, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT, MSG_CHECKPOINT_RESTORE,
    MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
#[cfg(feature = "extras")]
pub use error::AssetError;
#[cfg(feature = "extras")]
pub use glb::{
    AlphaMode, EmbeddedTexture, GpuUploadBuffer, MeshSubmesh, PbrMaterial, PbrTextureRef,
    PrimitiveTopology, TextureSampler, VolatileMesh, GLB_MAGIC,
};
#[cfg(feature = "extras")]
pub use health::{
    BadgeSeverity, BlockedActionKind, BlockedActionNotice, HealthStatus, ItemHealthBadge,
    ItemStatusBadge, ReconnectAction,
};
#[cfg(feature = "extras")]
pub use identity::{
    decode_did_key, did_to_verifying_key, encode_did_key, sanitize_profile_text,
    verify_did_signature, verify_domain, verifying_key_to_did, BuyerReceipt, IdentityError,
    IdentityKeypair, PlayerProfile, ViewerSessionKeypair, MAX_PROFILE_BIO_LEN,
    MAX_PROFILE_NAME_LEN, PLAYER_PROFILE_VERSION, PROFILE_JSON_FILE,
};
#[cfg(feature = "extras")]
pub use inverse_compiler::{
    compile_mesh, parse_obj, CompileReport, CompiledProgram, InputMesh, InverseCompileError,
    InverseCompileOptions, InverseCompilerLimits,
};
#[cfg(feature = "extras")]
pub use loader::ClientAssetLoader;
#[cfg(feature = "gossip")]
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
#[cfg(feature = "gossip")]
pub use mesh_packet::{GossipMessage, PresenceHeartbeat, TickFilter, MSG_PRESENCE, QUIC_MIN_MTU};
#[cfg(feature = "extras")]
pub use p2p_blobs::{
    BlobSource, EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm,
    SwarmMetrics as BlobSwarmMetrics, DEFAULT_MAX_CACHE_BYTES,
};
#[cfg(feature = "extras")]
pub use permissions::{
    ParcelBounds, ParcelRule, PermissionFlags, Role as WorldRole, TerrainEditPolicy, VisitorRules,
    WorldPolicy, PERM_COPY, PERM_DEFAULT_FULL, PERM_LOCKED, PERM_MODIFY, PERM_NONE, PERM_TRANSFER,
};
#[cfg(feature = "extras")]
pub use primitive_program::{
    PrimitiveProgram, PrimitiveProgramError, PrimitiveProgramLimits, PrimitiveSign, SignedPrimitive,
};
#[cfg(feature = "extras")]
pub use procedural::{
    derive_node_seed, lookup_operator, lookup_operator_by_name, DeterministicRng, EffectiveBudgets,
    GeneratedWorld, Heightfield, ProceduralBudgets, ProceduralEngine, ProceduralError,
    ProceduralLimits, ProceduralMaterial, ProceduralMesh, ProceduralOperator,
    ProceduralOperatorKind, ProceduralOperatorSpec, ProceduralOutputs, ProceduralParam,
    ProceduralSpec, ProceduralValidationIssue, ProceduralValidationReport, OPERATOR_REGISTRY,
};
#[cfg(feature = "extras")]
pub use protocol::{
    BuildIntent, DelegationScope, DelegationToken, IntentResult, ObjectReturnNotice, ProtocolError,
    RejectionReason, ReturnedObjectRecord, SceneNodeId,
    SignedDiffEnvelope as HostSignedDiffEnvelope, SignedIntentEnvelope, VoxelEdit,
    MAX_DIFF_PAYLOAD_BYTES, MSG_BUILD_INTENT, MSG_INTENT_RESULT, MSG_RETURN_NOTICE,
};
#[cfg(feature = "extras")]
pub use protocol::{CreatorRpcTransport, MSG_SCRIPT_RPC};
#[cfg(feature = "extras")]
pub use report::{
    deliver_report_http, deliver_report_https, deliver_report_https_with_root_certs,
    ReportCategory, ReportTargetType, SignedAbuseReport,
};
#[cfg(feature = "wasm")]
pub use runtime::InteractiveItemRuntime;
#[cfg(feature = "full")]
pub use session::{
    parse_peer_id, read_frame, run_planet_swarm, run_session, write_frame, AbuseReportRequest,
    BlockingSessionError, BlockingWorldSession, ChatFrame, DatagramChannel, InMemorySwarmHub,
    PeerRole, RenderedAvatar, SessionCreatorRpcTransport, SessionStats, SwarmMessage, VoiceFrame,
    WorldSession, DEFAULT_REPORT_ENDPOINT_URL,
};
#[cfg(feature = "full")]
pub use session_core::{ConnectionState, RecoveryBannerState};
#[cfg(feature = "extras")]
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
#[cfg(feature = "extras")]
pub use social::{
    did_to_endpoint_id, endpoint_id_to_did, FriendCode, FriendRecord, FriendView, FriendsStore,
    Joinability, PeerPresence, PendingFriendRequest, PendingInviteRequest, PresenceStatus,
    ReceivedInvite, SignedSocialEnvelope, SocialError, SocialMessage, SocialNode, SocialSnapshot,
    DEFAULT_PRESENCE_TTL_SECS, FRIEND_CODE_PREFIX, MAX_SOCIAL_FRAME_BYTES, SOCIAL_ALPN,
    SOCIAL_PROTOCOL_VERSION,
};
#[cfg(feature = "extras")]
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
#[cfg(feature = "extras")]
pub use verify::{
    verify_and_import_envelope, verify_envelope_for_doc, ImportOutcome, ModerationEvent,
    ModerationReason,
};
#[cfg(feature = "extras")]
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
#[cfg(feature = "extras")]
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};
