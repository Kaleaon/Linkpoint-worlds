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
//! - [`backup`], [`deeplink`], [`invite`], [`session`]: Deep-link world invites, passkey PRF / recovery kit backup, and onboarding / P2P session orchestration.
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

// Core canonical modules (always enabled, even with `default-features = false`).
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

// Canonical networking, packet, and world-doc re-exports.
pub use net::ALPN;
pub use packet::{AvatarPacket, AVATAR_PACKET_LEN};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use world_doc::SceneProp;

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
pub mod blake3;
#[cfg(feature = "extras")]
pub mod blob;
#[cfg(feature = "extras")]
pub mod checkpoint;
#[cfg(feature = "extras")]
pub mod crdt;
#[cfg(feature = "extras")]
pub mod crdt_worker;
#[cfg(feature = "extras")]
pub mod crypto;
#[cfg(feature = "extras")]
pub mod datagram;
#[cfg(feature = "extras")]
pub mod deeplink;
#[cfg(feature = "extras")]
pub mod direct;
#[cfg(feature = "extras")]
pub mod encrypted_cache;
#[cfg(feature = "extras")]
pub mod envelope;
#[cfg(feature = "extras")]
pub mod error;
#[cfg(feature = "extras")]
pub mod glb;
#[cfg(feature = "extras")]
pub mod health;
#[cfg(feature = "extras")]
pub mod history;
#[cfg(feature = "extras")]
pub mod identity;
#[cfg(feature = "extras")]
pub mod invite;
#[cfg(feature = "extras")]
pub mod ipc;
#[cfg(feature = "extras")]
pub mod json;
#[cfg(feature = "extras")]
pub mod loader;
#[cfg(feature = "extras")]
pub mod manifest;
#[cfg(feature = "gossip")]
pub mod mesh;
#[cfg(feature = "extras")]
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
#[cfg(feature = "gossip")]
pub mod session;
#[cfg(feature = "extras")]
pub mod session_keys;
#[cfg(feature = "extras")]
pub mod signed_invite;
#[cfg(feature = "extras")]
pub mod sim;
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
    IntoAssetHash, SceneNodeMeta, SpawnObjectParams, WorldCrdt, WorldError, REMOTE_ORIGIN_PREFIX,
};
#[cfg(feature = "extras")]
pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, SyncCoalescer, SyncGuard, TryImportError,
    DEFAULT_COMMAND_CAPACITY, DEFAULT_OUTGOING_DIFF_CAPACITY,
};
#[cfg(feature = "extras")]
pub use datagram::{AvatarDatagram, AvatarFlags, AVATAR_DATAGRAM_BYTES};
#[cfg(feature = "extras")]
pub use envelope::{
    DiffKind, LicenseAuthority, LicenseEnvelope, LicenseEnvelopePayload, SignedDiffEnvelope,
    WatermarkIssuanceRecord, MAX_ENVELOPE_BYTES, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT,
    MSG_CHECKPOINT_RESTORE, MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
#[cfg(feature = "extras")]
pub use error::AssetError;
#[cfg(feature = "extras")]
pub use glb::{GpuUploadBuffer, VolatileMesh, GLB_MAGIC};
#[cfg(feature = "extras")]
pub use identity::{
    decode_did_key, did_to_verifying_key, encode_did_key, verify_did_signature, verify_domain,
    verifying_key_to_did, BuyerReceipt, IdentityError, IdentityKeypair, ViewerSessionKeypair,
};
#[cfg(feature = "extras")]
pub use loader::{ClientAssetLoader, LoadedAsset};
#[cfg(feature = "gossip")]
pub use mesh::{
    AvatarMeshNode, LocalAvatarState, MeshConfig, MeshStats, MeshStatsSnapshot, RemoteAvatarState,
    DEFAULT_PLANET_TOPIC,
};
#[cfg(feature = "extras")]
pub use mesh_packet::{GossipMessage, PresenceHeartbeat, TickFilter, MSG_PRESENCE, QUIC_MIN_MTU};
#[cfg(feature = "extras")]
pub use p2p_blobs::{
    EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm, SwarmMetrics as BlobSwarmMetrics,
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
    derive_node_seed, DeterministicRng, EffectiveBudgets, GeneratedWorld, Heightfield,
    ProceduralBudgets, ProceduralEngine, ProceduralError, ProceduralLimits, ProceduralMaterial,
    ProceduralMesh, ProceduralOperator, ProceduralOperatorKind, ProceduralOutputs, ProceduralParam,
    ProceduralSpec,
};
#[cfg(feature = "extras")]
pub use protocol::{
    BuildIntent, DelegationScope, DelegationToken, IntentResult, ObjectReturnNotice, ProtocolError,
    RejectionReason, ReturnedObjectRecord, SceneNodeId,
    SignedDiffEnvelope as HostSignedDiffEnvelope, SignedIntentEnvelope, VoxelEdit,
    MAX_DIFF_PAYLOAD_BYTES, MSG_BUILD_INTENT, MSG_INTENT_RESULT, MSG_RETURN_NOTICE,
};
#[cfg(feature = "extras")]
pub use report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
#[cfg(feature = "gossip")]
pub use session::{
    read_frame, run_planet_swarm, run_session, write_frame, AbuseReportRequest, ChatFrame,
    DatagramChannel, InMemorySwarmHub, PeerRole, RenderedAvatar, SessionStats, SwarmMessage,
    VoiceFrame, WorldSession,
};
#[cfg(feature = "extras")]
pub use undo::{BuildUndoController, ClientBuildSession, UndoError};
#[cfg(feature = "extras")]
pub use verify::{verify_and_import_envelope, ImportOutcome, ModerationEvent, ModerationReason};
#[cfg(feature = "extras")]
pub use voice::{
    compute_spatial_audio, read_voice_signal_frame, send_voice_signal, send_voice_signals,
    AdmittedPeers, IncomingVoiceSignal, ListenerPose, LocalMicState, PeerVoiceState,
    SpatialAudioParams, VoiceConfig, VoiceConnectionStatus, VoiceSession, VoiceSignalPayload,
    VoiceSignalingHandler, VoiceSignalingMetrics, VoiceState, DEFAULT_MAX_SIGNAL_BYTES,
    DEFAULT_MAX_VOICE_PEERS, VOICE_SIGNAL_ALPN,
};
#[cfg(feature = "extras")]
pub use watermark::{
    apply_watermark_in_ram, compute_perceptual_3d_hash, extract_watermark, ExtractedWatermark,
    WatermarkPatch, WATERMARK_TOTAL_BITS,
};

#[cfg(feature = "extras")]
use abi::{LocalSimSnapshot, LocalTickInput};
#[cfg(feature = "extras")]
use datagram::{sender_key_hash, ItemTransformDatagram, WorldHostReconciler};
#[cfg(feature = "extras")]
use manifest::{ItemManifest, ManifestError, ProvenanceVerifier};
#[cfg(feature = "extras")]
use manifold::SphereManifold;
#[cfg(feature = "extras")]
use prediction::LocalPredictor;
#[cfg(feature = "extras")]
use remote_wasm::{AsyncWasmClient, SimulatedCreatorNode};

/// End-to-end runtime binding a verified two-layer `ItemManifest` to its
/// local 30–60 Hz predictor and asynchronous remote WASM RPC client.
#[cfg(feature = "extras")]
#[derive(Debug)]
pub struct InteractiveItemRuntime {
    pub manifest: ItemManifest,
    pub sender_hash: u64,
    pub predictor: LocalPredictor,
    pub wasm_client: AsyncWasmClient,
}

#[cfg(feature = "extras")]
impl InteractiveItemRuntime {
    /// Validate Signed Provenance, Federated Licensing, and rate-cap guardrails
    /// before instantiating the local predictor and async RPC client.
    pub fn load<V: ProvenanceVerifier>(
        manifest: ItemManifest,
        verifier: &V,
        active_buyer_key: &[u8; 32],
        now_unix_ms: u64,
        manifold: SphereManifold,
        initial_currency: u32,
    ) -> Result<Self, ManifestError> {
        manifest.validate(verifier, active_buyer_key, now_unix_ms)?;

        let predictor = LocalPredictor::new(
            manifest.item_id,
            manifest.local_behavior.kind,
            manifold,
            manifest.local_behavior.vehicle,
            manifest.local_behavior.hud,
            initial_currency,
        );
        let wasm_client = AsyncWasmClient::new(manifest.item_id, &manifest.remote_wasm);
        let sender_hash = sender_key_hash(active_buyer_key);

        Ok(Self {
            manifest,
            sender_hash,
            predictor,
            wasm_client,
        })
    }

    /// Execute a single non-blocking 30–60 Hz client tick:
    /// 1. Drain any ready async remote WASM responses (never blocks).
    /// 2. If any response rejected/overrode prediction, deterministically roll
    ///    back, smooth visually, and flag host reconciliation.
    /// 3. Step local 30–60 Hz vehicle kinematics & HUD visuals.
    /// 4. Emit an unreliable QUIC transform datagram to the world host.
    /// 5. Enqueue low-frequency events onto the rate-limited/batched async
    ///    remote WASM stream.
    pub fn tick(
        &mut self,
        input: LocalTickInput,
        now_ms: u64,
        host: &mut WorldHostReconciler,
        creator_node: &mut SimulatedCreatorNode,
    ) -> (LocalSimSnapshot, ItemTransformDatagram) {
        // 1. Non-blocking drain of arrived async remote WASM responses.
        let mut rolled_back = false;
        for resp in creator_node.drain_ready(now_ms) {
            if let Some((r, kind, payload_u32)) = self.wasm_client.on_response(resp) {
                if self.predictor.apply_async_response(r, kind, payload_u32) {
                    rolled_back = true;
                }
            }
        }

        // Sync degradation mode from circuit breaker into local predictor.
        self.predictor.set_mode(self.wasm_client.mode);

        // 2. Execute deterministic local 30–60 Hz tick (zero network blocking).
        let (mut snap, events) = self.predictor.step(input);
        if rolled_back {
            snap.flags |= abi::FLAG_ROLLBACK_CORRECTION;
        }

        // 3. Reconcile transform with active world host over unreliable QUIC datagram.
        let dgram = self.predictor.build_datagram(self.sender_hash, rolled_back);
        let encoded = dgram.encode();
        let _ = host.ingest_datagram(self.sender_hash, &encoded);

        // 4. Queue low-frequency events and poll rate-limited/batched async RPC flush.
        for ev in events {
            self.wasm_client.enqueue_event(ev);
        }
        if let Some(batch) = self.wasm_client.poll_outbound(now_ms, input.tick) {
            creator_node.submit_batch(batch);
        }

        // Re-sync mode in case poll_outbound detected a timeout on this tick.
        if self.wasm_client.mode != self.predictor.mode {
            self.predictor.set_mode(self.wasm_client.mode);
            snap = self.predictor.snapshot(rolled_back);
        }

        (snap, dgram)
    }
}
