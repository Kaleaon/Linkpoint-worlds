//! UniFFI bindings exporting `linkpoint-core` to Kotlin for `Linkpoint-Android`.
//!
//! Guarantees that `Linkpoint-Android` and Godot 4 clients share the exact same
//! versioned identity mapping, avatar manifest validation, inventory receipts,
//! `EndpointTicket` deep links, `LoroDoc` CRDT world state, and 32-byte
//! `AvatarPacket` wire codec.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use glam::{Vec2, Vec3};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId, SecretKey};
use linkpoint_core::{
    AvatarManifest, AvatarPacket, AvatarRigProfile, ChatChannel, ChatError, ChatSessionState,
    CompatError, IdentityMapping, InventoryReceipt, LicensePermissions, LinkpointIdentityClaim,
    ManifoldKind, SphericalController, WorldCrdt, WorldInviteLink, SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use worlds_core::manifold::Manifold;
use worlds_core::procedural::ProceduralEngine;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;
use worlds_core::{
    parse_ed25519_key, AbuseReportRequest, AdmittedPeers, AvatarOverride, PeerSafetyStore,
    ReportCategory, ReportTargetType, VoiceConfig, VoiceSession, WorldSession,
};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum LinkpointFfiError {
    #[error("compatibility contract error: {reason}")]
    Compat { reason: String },
    #[error("crdt error: {reason}")]
    Crdt { reason: String },
    #[error("invalid packet bytes (expected 32 bytes)")]
    InvalidPacket,
    #[error("json serialization error: {reason}")]
    Json { reason: String },
    #[error("procedural generation error: {reason}")]
    Procedural { reason: String },
    #[error("safety or voice session error: {reason}")]
    Session { reason: String },
    #[error("invalid peer key '{peer_key}': {reason}")]
    InvalidPeerKey { peer_key: String, reason: String },
    #[error("chat error: {reason}")]
    Chat { reason: String },
}

impl From<ChatError> for LinkpointFfiError {
    fn from(value: ChatError) -> Self {
        Self::Chat {
            reason: value.to_string(),
        }
    }
}

impl From<CompatError> for LinkpointFfiError {
    fn from(value: CompatError) -> Self {
        Self::Compat {
            reason: value.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum FfiManifoldKind {
    Sphere,
    Ring,
    Flat,
}

impl From<FfiManifoldKind> for ManifoldKind {
    fn from(value: FfiManifoldKind) -> Self {
        match value {
            FfiManifoldKind::Sphere => ManifoldKind::Sphere,
            FfiManifoldKind::Ring => ManifoldKind::Ring,
            FfiManifoldKind::Flat => ManifoldKind::Flat,
        }
    }
}

impl From<ManifoldKind> for FfiManifoldKind {
    fn from(value: ManifoldKind) -> Self {
        match value {
            ManifoldKind::Sphere => FfiManifoldKind::Sphere,
            ManifoldKind::Ring => FfiManifoldKind::Ring,
            ManifoldKind::Flat => FfiManifoldKind::Flat,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiVec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiQuat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiAvatarPacket {
    pub pos: FfiVec3,
    pub rot: FfiQuat,
    pub tick: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiWorldInviteLink {
    pub schema_version: u32,
    pub world_id: String,
    pub world_name: String,
    pub manifold: FfiManifoldKind,
    pub ticket: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiChatChannel {
    Say,
    Whisper,
    Shout,
    DirectMessage,
}

impl From<FfiChatChannel> for ChatChannel {
    fn from(value: FfiChatChannel) -> Self {
        match value {
            FfiChatChannel::Say => ChatChannel::Say,
            FfiChatChannel::Whisper => ChatChannel::Whisper,
            FfiChatChannel::Shout => ChatChannel::Shout,
            FfiChatChannel::DirectMessage => ChatChannel::DirectMessage,
        }
    }
}

impl From<ChatChannel> for FfiChatChannel {
    fn from(value: ChatChannel) -> Self {
        match value {
            ChatChannel::Say => FfiChatChannel::Say,
            ChatChannel::Whisper => FfiChatChannel::Whisper,
            ChatChannel::Shout => FfiChatChannel::Shout,
            ChatChannel::DirectMessage => FfiChatChannel::DirectMessage,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiChatMessage {
    pub channel: FfiChatChannel,
    pub sender_id: String,
    pub recipient_id: Option<String>,
    pub timestamp_ms: u64,
    pub body: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiStepResult {
    pub avatar_pos: FfiVec3,
    pub avatar_rot: FfiQuat,
    pub camera_pos: FfiVec3,
    pub camera_rot: FfiQuat,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiProceduralValidationIssue {
    pub code: String,
    pub node_id: Option<String>,
    pub message: String,
    pub remediation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiProceduralValidationReport {
    pub is_ok: bool,
    pub issues: Vec<FfiProceduralValidationIssue>,
    pub rendered: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiHeightfield {
    pub width: u32,
    pub height: u32,
    pub cell_size: f32,
    pub heights: Vec<f32>,
    /// Little-endian IEEE-754 float32 row-major bytes matching `terrain/heightmap.r32`.
    pub heightmap_r32: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiProceduralMaterial {
    pub slot: String,
    pub width: u32,
    pub height: u32,
    pub albedo_rgba8: Vec<u8>,
    pub roughness_r8: Vec<u8>,
    pub normal_rgb8: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiProceduralMesh {
    pub id: String,
    /// Flat xyz vertex positions (length = vertex_count * 3).
    pub positions: Vec<f32>,
    /// Flat xyz vertex normals (length = vertex_count * 3).
    pub normals: Vec<f32>,
    /// Flat uv vertex coordinates (length = vertex_count * 2).
    pub uvs: Vec<f32>,
    pub indices: Vec<u32>,
    pub material_slot: Option<String>,
    pub instance_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, uniffi::Record)]
pub struct FfiGeneratedWorld {
    pub content_hash_hex: String,
    pub terrain_heightmap: Option<FfiHeightfield>,
    pub architecture_meshes: Vec<FfiProceduralMesh>,
    pub materials: Vec<FfiProceduralMaterial>,
    pub total_vertices: u64,
    pub total_instances: u64,
}

/// Validates a JSON-encoded `ProceduralSpec` and returns all collected issues
/// with plain-language remediation steps.
#[uniffi::export]
pub fn validate_procedural_spec_json(json: String) -> FfiProceduralValidationReport {
    let report = ProceduralEngine::validate_json(&json);
    let rendered = report.render();
    let is_ok = report.is_ok();
    let issues = report
        .issues
        .into_iter()
        .map(|i| FfiProceduralValidationIssue {
            code: i.code,
            node_id: i.node_id,
            message: i.message,
            remediation: i.remediation,
        })
        .collect();
    FfiProceduralValidationReport {
        is_ok,
        issues,
        rendered,
    }
}

/// Evaluates a JSON-encoded `ProceduralSpec` via `worlds_core::ProceduralEngine::generate`
/// and returns deterministic synthesized terrain, architecture meshes, PBR materials,
/// and the BLAKE3 `content_hash_hex`.
#[uniffi::export]
pub fn generate_procedural_world_json(
    json: String,
) -> Result<FfiGeneratedWorld, LinkpointFfiError> {
    let report = ProceduralEngine::validate_json(&json);
    if !report.is_ok() {
        return Err(LinkpointFfiError::Procedural {
            reason: report.render(),
        });
    }
    let world =
        ProceduralEngine::generate_from_json(&json).map_err(|e| LinkpointFfiError::Procedural {
            reason: e.to_string(),
        })?;
    let content_hash_hex = world.content_hash_hex();
    let terrain_heightmap = world.terrain_heightmap.map(|hf| {
        let mut heightmap_r32 = Vec::with_capacity(hf.heights.len() * 4);
        for &h in &hf.heights {
            heightmap_r32.extend_from_slice(&h.to_le_bytes());
        }
        FfiHeightfield {
            width: hf.width,
            height: hf.height,
            cell_size: hf.cell_size,
            heights: hf.heights,
            heightmap_r32,
        }
    });
    let architecture_meshes = world
        .architecture_meshes
        .into_iter()
        .map(|(id, mesh)| {
            let mut positions = Vec::with_capacity(mesh.positions.len() * 3);
            for p in &mesh.positions {
                positions.extend_from_slice(p);
            }
            let mut normals = Vec::with_capacity(mesh.normals.len() * 3);
            for n in &mesh.normals {
                normals.extend_from_slice(n);
            }
            let mut uvs = Vec::with_capacity(mesh.uvs.len() * 2);
            for uv in &mesh.uvs {
                uvs.extend_from_slice(uv);
            }
            FfiProceduralMesh {
                id,
                positions,
                normals,
                uvs,
                indices: mesh.indices,
                material_slot: mesh.material_slot,
                instance_count: mesh.instance_count as u64,
            }
        })
        .collect();
    let materials = world
        .materials
        .into_iter()
        .map(|(slot, mat)| FfiProceduralMaterial {
            slot,
            width: mat.width,
            height: mat.height,
            albedo_rgba8: mat.albedo_rgba8,
            roughness_r8: mat.roughness_r8,
            normal_rgb8: mat.normal_rgb8,
        })
        .collect();
    Ok(FfiGeneratedWorld {
        content_hash_hex,
        terrain_heightmap,
        architecture_meshes,
        materials,
        total_vertices: world.total_vertices as u64,
        total_instances: world.total_instances as u64,
    })
}

/// Returns the current Linkpoint Compatibility Contract schema version (`1`).
#[uniffi::export]
pub fn compatibility_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Encodes an `FfiAvatarPacket` into its exact 32-byte little-endian datagram payload.
#[uniffi::export]
pub fn encode_avatar_packet(packet: FfiAvatarPacket) -> Vec<u8> {
    let core = AvatarPacket::new(
        [packet.pos.x, packet.pos.y, packet.pos.z],
        [packet.rot.x, packet.rot.y, packet.rot.z, packet.rot.w],
        packet.tick,
    );
    core.to_bytes().to_vec()
}

/// Decodes a 32-byte little-endian datagram payload into an `FfiAvatarPacket`.
#[uniffi::export]
pub fn decode_avatar_packet(bytes: Vec<u8>) -> Result<FfiAvatarPacket, LinkpointFfiError> {
    let pkt = AvatarPacket::from_bytes(&bytes).ok_or(LinkpointFfiError::InvalidPacket)?;
    Ok(FfiAvatarPacket {
        pos: FfiVec3 {
            x: pkt.pos[0],
            y: pkt.pos[1],
            z: pkt.pos[2],
        },
        rot: FfiQuat {
            x: pkt.rot[0],
            y: pkt.rot[1],
            z: pkt.rot[2],
            w: pkt.rot[3],
        },
        tick: pkt.tick,
    })
}

/// Parses and validates a versioned `linkpoint://world/join?v=1&...` deep link URI.
#[uniffi::export]
pub fn parse_world_invite_deep_link(uri: String) -> Result<FfiWorldInviteLink, LinkpointFfiError> {
    let link = WorldInviteLink::from_deep_link_uri(&uri)?;
    Ok(FfiWorldInviteLink {
        schema_version: link.schema_version,
        world_id: link.world_id,
        world_name: link.world_name,
        manifold: link.manifold.into(),
        ticket: link.ticket,
    })
}

/// Builds a versioned `linkpoint://world/join?v=1&...` deep link URI from fields.
#[uniffi::export]
pub fn format_world_invite_deep_link(
    link: FfiWorldInviteLink,
) -> Result<String, LinkpointFfiError> {
    let core = WorldInviteLink {
        schema_version: link.schema_version,
        world_id: link.world_id,
        world_name: link.world_name,
        manifold: link.manifold.into(),
        ticket: link.ticket,
    };
    Ok(core.to_deep_link_uri()?)
}

/// Validates a JSON-encoded `IdentityMapping` against schema version 1 rules.
#[uniffi::export]
pub fn validate_identity_mapping_json(json: String) -> Result<(), LinkpointFfiError> {
    let mapping: IdentityMapping =
        serde_json::from_str(&json).map_err(|e| LinkpointFfiError::Json {
            reason: e.to_string(),
        })?;
    mapping.validate()?;
    Ok(())
}

/// Validates a JSON-encoded `AvatarManifest` against schema version 1 rules.
#[uniffi::export]
pub fn validate_avatar_manifest_json(json: String) -> Result<(), LinkpointFfiError> {
    let manifest: AvatarManifest =
        serde_json::from_str(&json).map_err(|e| LinkpointFfiError::Json {
            reason: e.to_string(),
        })?;
    manifest.validate()?;
    Ok(())
}

/// Validates a JSON-encoded `InventoryReceipt` against schema version 1 rules.
#[uniffi::export]
pub fn validate_inventory_receipt_json(json: String) -> Result<(), LinkpointFfiError> {
    let receipt: InventoryReceipt =
        serde_json::from_str(&json).map_err(|e| LinkpointFfiError::Json {
            reason: e.to_string(),
        })?;
    receipt.validate()?;
    Ok(())
}

/// Helper to construct a versioned `IdentityMapping` JSON payload from Android.
#[uniffi::export]
pub fn create_identity_mapping_json(
    did: String,
    iroh_endpoint_id: String,
    display_name: String,
    avatar_manifest_hash: Option<String>,
    linkpoint_avatar_uuid: Option<String>,
    linkpoint_signature_hex: Option<String>,
) -> Result<String, LinkpointFfiError> {
    let linkpoint_claim = match (linkpoint_avatar_uuid, linkpoint_signature_hex) {
        (Some(uuid), Some(sig)) => Some(LinkpointIdentityClaim {
            schema_version: SCHEMA_VERSION,
            linkpoint_grid_key: "linkpoint".into(),
            linkpoint_avatar_uuid: uuid,
            display_name: display_name.clone(),
            issued_at_unix: 0,
            signature_hex: sig,
        }),
        _ => None,
    };
    let mapping = IdentityMapping {
        schema_version: SCHEMA_VERSION,
        did,
        iroh_endpoint_id,
        display_name,
        avatar_manifest_hash,
        linkpoint_claim,
    };
    mapping.validate()?;
    serde_json::to_string(&mapping).map_err(|e| LinkpointFfiError::Json {
        reason: e.to_string(),
    })
}

/// Helper to construct a versioned `InventoryReceipt` JSON payload.
#[allow(clippy::too_many_arguments)]
#[uniffi::export]
pub fn create_inventory_receipt_json(
    receipt_id: String,
    asset_blake3: String,
    creator_did: String,
    owner_did: String,
    can_copy: bool,
    can_modify: bool,
    can_transfer: bool,
    creator_signature_hex: String,
) -> Result<String, LinkpointFfiError> {
    let receipt = InventoryReceipt {
        schema_version: SCHEMA_VERSION,
        receipt_id,
        asset_blake3,
        creator_did,
        owner_did,
        issued_at_unix: 0,
        permissions: LicensePermissions {
            can_copy,
            can_modify,
            can_transfer,
        },
        creator_signature_hex,
    };
    receipt.validate()?;
    serde_json::to_string(&receipt).map_err(|e| LinkpointFfiError::Json {
        reason: e.to_string(),
    })
}

/// Helper to construct a versioned `AvatarManifest` JSON payload.
#[uniffi::export]
pub fn create_avatar_manifest_json(
    owner_did: String,
    creator_did: String,
    glb_blake3: String,
    eye_height_meters: f32,
    lod0_triangles: u32,
    creator_signature_hex: String,
) -> Result<String, LinkpointFfiError> {
    let manifest = AvatarManifest {
        schema_version: SCHEMA_VERSION,
        owner_did,
        creator_did,
        glb_blake3,
        rig_profile: AvatarRigProfile::HumanoidGltf,
        eye_height_meters,
        lod0_triangles,
        creator_signature_hex,
    };
    manifest.validate()?;
    serde_json::to_string(&manifest).map_err(|e| LinkpointFfiError::Json {
        reason: e.to_string(),
    })
}

/// Thread-safe UniFFI handle wrapping `WorldCrdt` for `Linkpoint-Android`.
#[derive(uniffi::Object)]
pub struct FfiWorldCrdt {
    inner: Mutex<WorldCrdt>,
}

#[uniffi::export]
impl FfiWorldCrdt {
    #[uniffi::constructor]
    pub fn new(
        seed: u64,
        manifold: FfiManifoldKind,
        radius: f32,
    ) -> Result<Self, LinkpointFfiError> {
        let crdt =
            WorldCrdt::new(seed, manifold.into(), radius).map_err(|e| LinkpointFfiError::Crdt {
                reason: e.to_string(),
            })?;
        Ok(Self {
            inner: Mutex::new(crdt),
        })
    }

    #[uniffi::constructor]
    pub fn empty() -> Self {
        Self {
            inner: Mutex::new(WorldCrdt::empty()),
        }
    }

    pub fn world_seed(&self) -> Option<u64> {
        self.inner.lock().expect("crdt lock").world_seed()
    }

    pub fn planet_radius(&self) -> Option<f32> {
        self.inner.lock().expect("crdt lock").planet_radius()
    }

    pub fn scene_object_count(&self) -> u64 {
        self.inner.lock().expect("crdt lock").scene_object_count() as u64
    }

    pub fn spawn_object(
        &self,
        asset_hash: String,
        pos: FfiVec3,
        rot: FfiQuat,
        scale: FfiVec3,
    ) -> Result<(), LinkpointFfiError> {
        self.inner
            .lock()
            .expect("crdt lock")
            .spawn_object(
                None,
                &asset_hash,
                [pos.x, pos.y, pos.z],
                [rot.x, rot.y, rot.z, rot.w],
                [scale.x, scale.y, scale.z],
            )
            .map(|_| ())
            .map_err(|e| LinkpointFfiError::Crdt {
                reason: e.to_string(),
            })
    }

    pub fn export_snapshot(&self) -> Result<Vec<u8>, LinkpointFfiError> {
        self.inner
            .lock()
            .expect("crdt lock")
            .export_snapshot()
            .map_err(|e| LinkpointFfiError::Crdt {
                reason: e.to_string(),
            })
    }

    pub fn import_bytes(&self, bytes: Vec<u8>) -> Result<(), LinkpointFfiError> {
        self.inner
            .lock()
            .expect("crdt lock")
            .import_bytes(&bytes)
            .map_err(|e| LinkpointFfiError::Crdt {
                reason: e.to_string(),
            })
    }
}

/// Thread-safe UniFFI handle wrapping `SphericalController` for `Linkpoint-Android`.
#[derive(uniffi::Object)]
pub struct FfiManifoldController {
    inner: Mutex<SphericalController>,
}

#[uniffi::export]
impl FfiManifoldController {
    #[uniffi::constructor]
    pub fn new(manifold: FfiManifoldKind, spawn: FfiVec3) -> Self {
        Self {
            inner: Mutex::new(SphericalController::new(
                manifold.into(),
                Vec3::new(spawn.x, spawn.y, spawn.z),
            )),
        }
    }

    pub fn step(
        &self,
        center: FfiVec3,
        strafe: f32,
        forward: f32,
        yaw_delta: f32,
        pitch_delta: f32,
        dt: f32,
    ) -> FfiStepResult {
        let mut ctrl = self.inner.lock().expect("controller lock");
        let cam = ctrl.update(
            Vec3::new(center.x, center.y, center.z),
            Vec2::new(strafe, forward),
            Vec2::new(yaw_delta, pitch_delta),
            dt,
        );
        FfiStepResult {
            avatar_pos: FfiVec3 {
                x: ctrl.position.x,
                y: ctrl.position.y,
                z: ctrl.position.z,
            },
            avatar_rot: FfiQuat {
                x: ctrl.orientation.x,
                y: ctrl.orientation.y,
                z: ctrl.orientation.z,
                w: ctrl.orientation.w,
            },
            camera_pos: FfiVec3 {
                x: cam.position.x,
                y: cam.position.y,
                z: cam.position.z,
            },
            camera_rot: FfiQuat {
                x: cam.rotation.x,
                y: cam.rotation.y,
                z: cam.rotation.z,
                w: cam.rotation.w,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum FfiAvatarOverride {
    ShowGltf,
    ForceCapsule,
}

impl From<FfiAvatarOverride> for AvatarOverride {
    fn from(value: FfiAvatarOverride) -> Self {
        match value {
            FfiAvatarOverride::ShowGltf => AvatarOverride::ShowGltf,
            FfiAvatarOverride::ForceCapsule => AvatarOverride::ForceCapsule,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum FfiReportTargetType {
    World,
    Peer,
}

impl From<FfiReportTargetType> for ReportTargetType {
    fn from(value: FfiReportTargetType) -> Self {
        match value {
            FfiReportTargetType::World => ReportTargetType::World,
            FfiReportTargetType::Peer => ReportTargetType::Peer,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum FfiReportCategory {
    Harassment,
    MisratedContent,
    MaliciousAsset,
    Spam,
    Other,
}

impl From<FfiReportCategory> for ReportCategory {
    fn from(value: FfiReportCategory) -> Self {
        match value {
            FfiReportCategory::Harassment => ReportCategory::Harassment,
            FfiReportCategory::MisratedContent => ReportCategory::MisratedContent,
            FfiReportCategory::MaliciousAsset => ReportCategory::MaliciousAsset,
            FfiReportCategory::Spam => ReportCategory::Spam,
            FfiReportCategory::Other => ReportCategory::Other,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiAbuseReportResult {
    pub report_json: String,
    pub status_code: u16,
}

fn parse_peer_id(peer_key: &str) -> Result<EndpointId, LinkpointFfiError> {
    if let Ok(id) = parse_ed25519_key(peer_key) {
        return Ok(id);
    }
    peer_key
        .parse::<EndpointId>()
        .map_err(|e| LinkpointFfiError::InvalidPeerKey {
            peer_key: peer_key.to_string(),
            reason: e.to_string(),
        })
}

/// Thread-safe UniFFI handle wrapping `WorldSession`, `VoiceSession`, and `PeerSafetyStore`
/// for `Linkpoint-Android`.
///
/// Voice signaling and HTTPS abuse report delivery run on an internal background Tokio runtime
/// off the client render thread, and `PeerSafetyStore` persistence stays strictly inside the
/// segregated federated vault to preserve Second Life TPV isolation.
#[derive(uniffi::Object)]
pub struct FfiWorldSession {
    runtime: tokio::runtime::Runtime,
    session: Arc<WorldSession>,
    voice: Arc<VoiceSession>,
    reporter_secret: SecretKey,
}

#[uniffi::export]
impl FfiWorldSession {
    #[uniffi::constructor]
    pub fn new(
        world_name: String,
        report_endpoint_url: Option<String>,
    ) -> Result<Self, LinkpointFfiError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| LinkpointFfiError::Session {
                reason: format!("failed to build background runtime: {e}"),
            })?;

        let mut key_bytes = [0u8; 32];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        key_bytes[..16].copy_from_slice(&now.to_le_bytes());
        key_bytes[16..].copy_from_slice(&(std::process::id() as u128).to_le_bytes());
        let reporter_secret = SecretKey::from_bytes(&key_bytes);
        let endpoint = runtime
            .block_on(async {
                Endpoint::builder(presets::Minimal)
                    .secret_key(reporter_secret.clone())
                    .bind()
                    .await
            })
            .map_err(|e| LinkpointFfiError::Session {
                reason: format!("failed to bind iroh voice endpoint: {e}"),
            })?;

        let safety = Arc::new(PeerSafetyStore::new());
        let admitted = AdmittedPeers::new();
        let (voice, _handler) = VoiceSession::new_with_safety(
            endpoint,
            admitted,
            VoiceConfig::default(),
            Arc::clone(&safety),
        );
        let voice = Arc::new(voice);

        let world = Arc::new(WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            &world_name,
            &reporter_secret.public().to_string(),
        ));
        let mut session = WorldSession::new(world, safety).with_voice_session(Arc::clone(&voice));
        if let Some(url) = report_endpoint_url {
            session = session.with_report_endpoint_url(url);
        }

        Ok(Self {
            runtime,
            session: Arc::new(session),
            voice,
            reporter_secret,
        })
    }

    pub fn mute_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.session.mute_peer(peer);
        Ok(())
    }

    pub fn unmute_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.session.unmute_peer(peer);
        Ok(())
    }

    pub fn block_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.session.block_peer(peer);
        Ok(())
    }

    pub fn unblock_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.session.unblock_peer(peer);
        Ok(())
    }

    pub fn is_peer_muted(&self, peer_key: String) -> Result<bool, LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        Ok(self.session.safety.is_muted(peer))
    }

    pub fn is_peer_blocked(&self, peer_key: String) -> Result<bool, LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        Ok(self.session.safety.is_blocked(peer))
    }

    pub fn set_avatar_override(
        &self,
        peer_key: String,
        override_: Option<FfiAvatarOverride>,
    ) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.session
            .set_avatar_override(peer, override_.map(Into::into));
        Ok(())
    }

    pub fn set_safe_mode(&self, enabled: bool) {
        self.session.set_safe_mode(enabled);
    }

    pub fn is_safe_mode(&self) -> bool {
        self.session.safety.is_safe_mode()
    }

    pub fn set_report_endpoint_url(&self, url: String) {
        self.session.set_report_endpoint_url(url);
    }

    pub fn submit_abuse_report(
        &self,
        target_type: FfiReportTargetType,
        target_id: String,
        category: FfiReportCategory,
        notes: String,
        timestamp_ms: u64,
    ) -> Result<FfiAbuseReportResult, LinkpointFfiError> {
        let session = Arc::clone(&self.session);
        let secret = self.reporter_secret.clone();
        let request = AbuseReportRequest {
            target_type: target_type.into(),
            target_id,
            category: category.into(),
            notes,
            timestamp_ms,
        };
        let (report, status_code) = self
            .runtime
            .block_on(session.submit_abuse_report(&secret, request, Duration::from_secs(10)))
            .map_err(|e| LinkpointFfiError::Session {
                reason: e.to_string(),
            })?;
        let report_json = report
            .to_json_string()
            .map_err(|e| LinkpointFfiError::Json {
                reason: e.to_string(),
            })?;
        Ok(FfiAbuseReportResult {
            report_json,
            status_code,
        })
    }

    pub fn save_safety_vault(&self, path: String) -> Result<(), LinkpointFfiError> {
        self.session
            .safety
            .save_to_federated_vault(Path::new(&path))
            .map_err(|e| LinkpointFfiError::Session {
                reason: e.to_string(),
            })
    }

    pub fn load_safety_vault(&self, path: String) -> Result<(), LinkpointFfiError> {
        let loaded = PeerSafetyStore::load_from_federated_vault(Path::new(&path)).map_err(|e| {
            LinkpointFfiError::Session {
                reason: e.to_string(),
            }
        })?;
        for peer in loaded.muted_peers() {
            self.session.mute_peer(peer);
        }
        for peer in loaded.blocked_peers() {
            self.session.block_peer(peer);
        }
        self.session.set_safe_mode(loaded.is_safe_mode());
        Ok(())
    }

    pub fn set_voice_enabled(&self, enabled: bool) {
        self.voice.set_voice_enabled(enabled);
    }

    pub fn set_muted(&self, muted: bool) {
        self.voice.set_muted(muted);
    }

    pub fn toggle_mute(&self) -> bool {
        self.voice.toggle_mute()
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.voice.set_deafened(deafened);
    }

    pub fn toggle_deafen(&self) -> bool {
        self.voice.toggle_deafen()
    }

    pub fn set_peer_volume(&self, peer_key: String, volume: f32) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.voice.set_peer_volume(peer, volume);
        Ok(())
    }

    pub fn set_peer_muted(&self, peer_key: String, muted: bool) -> Result<(), LinkpointFfiError> {
        let peer = parse_peer_id(&peer_key)?;
        self.voice.set_peer_muted(peer, muted);
        Ok(())
    }

    pub fn is_voice_enabled(&self) -> bool {
        self.voice.state().local_mic.voice_enabled
    }

    pub fn is_local_muted(&self) -> bool {
        self.voice.state().local_mic.muted
    }

    pub fn is_local_deafened(&self) -> bool {
        self.voice.state().local_mic.deafened
    }
}

/// Thread-safe, non-blocking UniFFI handle for `TAG_CHAT = 0x08` send/drain and typing state.
#[derive(uniffi::Object)]
pub struct FfiChatSession {
    inner: Mutex<ChatSessionState>,
}

#[uniffi::export]
impl FfiChatSession {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ChatSessionState::new()),
        }
    }

    /// Validates, sanitizes, and encodes an outbound `TAG_CHAT` request payload.
    pub fn send_chat(
        &self,
        channel: FfiChatChannel,
        recipient_id: Option<String>,
        body: String,
    ) -> Result<Vec<u8>, LinkpointFfiError> {
        let mut guard = self.inner.lock().expect("chat lock");
        Ok(guard.send_chat(channel.into(), recipient_id.as_deref(), &body)?)
    }

    /// Ingests a host-stamped `TAG_CHAT` delivery payload into the 256-entry bounded inbox.
    /// Returns `false` if suppressed due to local mute/block.
    pub fn ingest_chat_frame(&self, bytes: Vec<u8>) -> Result<bool, LinkpointFfiError> {
        let mut guard = self.inner.lock().expect("chat lock");
        Ok(guard.ingest_chat_frame(&bytes)?)
    }

    /// Non-blocking drain of all buffered inbound chat messages for the render thread.
    pub fn drain_chat(&self) -> Vec<FfiChatMessage> {
        self.inner
            .lock()
            .expect("chat lock")
            .drain_chat()
            .into_iter()
            .map(|msg| FfiChatMessage {
                channel: msg.channel.into(),
                sender_id: msg.sender.to_string(),
                recipient_id: msg.recipient.map(|id| id.to_string()),
                timestamp_ms: msg.timestamp_ms,
                body: msg.text,
            })
            .collect()
    }

    /// Suppresses or restores incoming chat from a peer locally.
    pub fn set_peer_muted(&self, peer_id: String, muted: bool) {
        self.inner
            .lock()
            .expect("chat lock")
            .set_peer_muted(&peer_id, muted);
    }

    /// Sets whether the local user is currently typing in the chat input bar.
    pub fn set_typing(&self, typing: bool) {
        self.inner.lock().expect("chat lock").set_typing(typing);
    }

    /// Returns whether the local user is currently typing.
    pub fn is_typing(&self) -> bool {
        self.inner.lock().expect("chat lock").is_typing()
    }

    /// Returns the avatar flag bitmask (sets `1 << 2` when typing).
    pub fn avatar_flags(&self) -> u32 {
        self.inner.lock().expect("chat lock").avatar_flags()
    }

    /// Updates typing indicator state for a remote peer.
    pub fn set_peer_typing(&self, peer_id: String, typing: bool) {
        self.inner
            .lock()
            .expect("chat lock")
            .set_peer_typing(&peer_id, typing);
    }

    /// Returns the sorted list of remote peers currently typing.
    pub fn typing_peers(&self) -> Vec<String> {
        self.inner.lock().expect("chat lock").typing_peers()
    }
}

impl Default for FfiChatSession {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use linkpoint_core::{encode_chat_delivery, ChatMessage, AVATAR_FLAG_TYPING};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use worlds_core::{format_ed25519_key, SignedAbuseReport};

    #[test]
    fn ffi_chat_send_drain_and_typing_state() {
        let sender = iroh::SecretKey::from_bytes(&[3u8; 32]).public();
        let recipient = iroh::SecretKey::from_bytes(&[4u8; 32]).public();

        let chat = FfiChatSession::new();
        assert!(!chat.is_typing());
        assert_eq!(chat.avatar_flags(), 0);
        chat.set_typing(true);
        assert!(chat.is_typing());
        assert_eq!(chat.avatar_flags(), AVATAR_FLAG_TYPING);

        let payload = chat
            .send_chat(
                FfiChatChannel::DirectMessage,
                Some(recipient.to_string()),
                "hello\x00\nandroid".to_string(),
            )
            .expect("send dm");
        assert!(!payload.is_empty());
        assert!(chat
            .send_chat(FfiChatChannel::Say, None, "   ".to_string())
            .is_err());

        let delivery = encode_chat_delivery(&ChatMessage {
            channel: ChatChannel::Say,
            sender,
            recipient: None,
            timestamp_ms: 42_000,
            text: "hi from host".into(),
        })
        .unwrap();
        assert!(chat.ingest_chat_frame(delivery.clone()).unwrap());
        let drained = chat.drain_chat();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].channel, FfiChatChannel::Say);
        assert_eq!(drained[0].sender_id, sender.to_string());
        assert_eq!(drained[0].body, "hi from host");
        assert!(chat.drain_chat().is_empty());

        chat.set_peer_muted(sender.to_string(), true);
        assert!(!chat.ingest_chat_frame(delivery).unwrap());
        assert!(chat.drain_chat().is_empty());

        chat.set_peer_typing("peer-1".into(), true);
        assert_eq!(chat.typing_peers(), vec!["peer-1".to_string()]);
    }

    #[test]
    fn ffi_packet_and_crdt_roundtrip() {
        let pkt = FfiAvatarPacket {
            pos: FfiVec3 {
                x: 1.0,
                y: 64.0,
                z: -2.0,
            },
            rot: FfiQuat {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            },
            tick: 7,
        };
        let bytes = encode_avatar_packet(pkt);
        assert_eq!(bytes.len(), 32);
        let decoded = decode_avatar_packet(bytes).unwrap();
        assert_eq!(decoded.tick, 7);

        let a = FfiWorldCrdt::new(99, FfiManifoldKind::Sphere, 64.0).unwrap();
        let snap = a.export_snapshot().unwrap();
        let b = FfiWorldCrdt::empty();
        b.import_bytes(snap).unwrap();
        assert_eq!(b.world_seed(), Some(99));
    }

    #[test]
    fn ffi_procedural_generate_and_validate_roundtrip() {
        let recipe = r#"{
            "version": 1,
            "seed": "4294967297",
            "operators": [
                { "id": "base", "kind": "terrain", "op": "fbm_heightfield", "inputs": [], "params": { "resolution": 32 } },
                { "id": "eroded", "kind": "terrain", "op": "hydraulic_erosion", "inputs": ["base"], "params": { "iterations": 200 } },
                { "id": "stone", "kind": "material", "op": "cellular_stone", "inputs": [], "params": { "resolution": 32 } },
                { "id": "keep", "kind": "architecture", "op": "modular_bastion", "inputs": ["eroded", "stone"], "params": { "floors": 2 } }
            ],
            "outputs": {
                "terrainHeightmap": "eroded",
                "architectureMeshes": ["keep"],
                "materials": { "slot_stone": "stone" }
            }
        }"#;

        let report = validate_procedural_spec_json(recipe.to_string());
        assert!(
            report.is_ok,
            "expected valid recipe, got {}",
            report.rendered
        );

        let w1 = generate_procedural_world_json(recipe.to_string()).expect("generate w1");
        let w2 = generate_procedural_world_json(recipe.to_string()).expect("generate w2");
        assert_eq!(w1.content_hash_hex, w2.content_hash_hex);
        assert_eq!(w1.content_hash_hex.len(), 64);

        let hf = w1.terrain_heightmap.expect("terrain heightmap");
        assert_eq!(hf.width, 32);
        assert_eq!(hf.heightmap_r32.len(), 32 * 32 * 4);
        assert_eq!(w1.architecture_meshes.len(), 1);
        assert_eq!(w1.materials.len(), 1);

        let bad_recipe = r#"{
            "version": 1,
            "seed": "1",
            "operators": [
                { "id": "s", "kind": "architecture", "op": "stair_flight", "inputs": [] },
                { "id": "e", "kind": "terrain", "op": "hydraulic_erosion", "inputs": [], "params": { "iterations": 200000 } }
            ]
        }"#;
        let bad_report = validate_procedural_spec_json(bad_recipe.to_string());
        assert!(!bad_report.is_ok);
        assert!(bad_report.issues.len() >= 3);
        assert!(generate_procedural_world_json(bad_recipe.to_string()).is_err());
    }

    #[test]
    fn ffi_world_session_safety_voice_and_abuse_report() {
        let peer_secret = SecretKey::from_bytes(&[7u8; 32]);
        let peer_key = format_ed25519_key(peer_secret.public());

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (port, server_handle) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let parsed = SignedAbuseReport::from_json_str(&body).expect("valid report JSON");
                parsed.verify().expect("valid Ed25519 signature");
                let resp =
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                socket.write_all(resp.as_bytes()).await.unwrap();
                parsed
            });
            (port, handle)
        });

        let session = FfiWorldSession::new(
            "UniFFI Safety World".to_string(),
            Some(format!("http://127.0.0.1:{port}/v1/reports")),
        )
        .expect("FfiWorldSession initializes");

        session.mute_peer(peer_key.clone()).unwrap();
        assert!(session.is_peer_muted(peer_key.clone()).unwrap());
        session.set_peer_muted(peer_key.clone(), true).unwrap();
        session.set_peer_volume(peer_key.clone(), 0.5).unwrap();

        session.set_safe_mode(true);
        assert!(session.is_safe_mode());
        session
            .set_avatar_override(peer_key.clone(), Some(FfiAvatarOverride::ForceCapsule))
            .unwrap();

        session.set_voice_enabled(true);
        assert!(session.is_voice_enabled());
        session.set_muted(false);
        assert!(!session.is_local_muted());
        session.set_deafened(true);
        assert!(session.is_local_deafened());

        session.block_peer(peer_key.clone()).unwrap();
        assert!(session.is_peer_blocked(peer_key.clone()).unwrap());

        let result = session
            .submit_abuse_report(
                FfiReportTargetType::Peer,
                peer_key,
                FfiReportCategory::Harassment,
                "UniFFI abuse report test".to_string(),
                1_734_123_456_800,
            )
            .expect("submit_abuse_report succeeds");
        assert_eq!(result.status_code, 202);
        let server_report = rt.block_on(server_handle).unwrap();
        assert_eq!(server_report.notes, "UniFFI abuse report test");
    }
}
