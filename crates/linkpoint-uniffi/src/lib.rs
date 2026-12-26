//! UniFFI bindings exporting `linkpoint-core` to Kotlin for `Linkpoint-Android`.
//!
//! Guarantees that `Linkpoint-Android` and Godot 4 clients share the exact same
//! versioned identity mapping, avatar manifest validation, inventory receipts,
//! `EndpointTicket` deep links, `LoroDoc` CRDT world state, and 32-byte
//! `AvatarPacket` wire codec.

use std::path::Path;
use std::sync::Mutex;

use glam::{Vec2, Vec3};
use linkpoint_core::{
    AvatarManifest, AvatarPacket, AvatarRigProfile, ChatChannel, ChatError, ChatSessionState,
    CompatError, IdentityMapping, InventoryReceipt, LicensePermissions, LinkpointIdentityClaim,
    ManifoldKind, SphericalController, WorldCrdt, WorldInviteLink, SCHEMA_VERSION,
};
use worlds_core::{
    AbuseReportRequest, AvatarOverride, BlockingSessionError, BlockingWorldSession, ReportCategory,
    ReportTargetType,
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

impl From<BlockingSessionError> for LinkpointFfiError {
    fn from(value: BlockingSessionError) -> Self {
        match value {
            BlockingSessionError::InvalidPeerKey { peer_key, reason } => {
                Self::InvalidPeerKey { peer_key, reason }
            }
            other => Self::Session {
                reason: other.to_string(),
            },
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

/// Thread-safe UniFFI handle wrapping `WorldSession`, `VoiceSession`, and `PeerSafetyStore`
/// for `Linkpoint-Android`.
///
/// Voice signaling and HTTPS abuse report delivery run on an internal background Tokio runtime
/// off the client render thread, and `PeerSafetyStore` persistence stays strictly inside the
/// segregated federated vault to preserve Second Life TPV isolation.
#[derive(uniffi::Object)]
pub struct FfiWorldSession {
    inner: BlockingWorldSession,
}

#[uniffi::export]
impl FfiWorldSession {
    #[uniffi::constructor]
    pub fn new(
        world_name: String,
        report_endpoint_url: Option<String>,
    ) -> Result<Self, LinkpointFfiError> {
        Ok(Self {
            inner: BlockingWorldSession::new(&world_name, report_endpoint_url.as_deref())?,
        })
    }

    pub fn mute_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.mute_peer(&peer_key)?)
    }
    pub fn unmute_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.unmute_peer(&peer_key)?)
    }
    pub fn block_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.block_peer(&peer_key)?)
    }
    pub fn unblock_peer(&self, peer_key: String) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.unblock_peer(&peer_key)?)
    }
    pub fn is_peer_muted(&self, peer_key: String) -> Result<bool, LinkpointFfiError> {
        Ok(self.inner.is_peer_muted(&peer_key)?)
    }
    pub fn is_peer_blocked(&self, peer_key: String) -> Result<bool, LinkpointFfiError> {
        Ok(self.inner.is_peer_blocked(&peer_key)?)
    }
    pub fn set_avatar_override(
        &self,
        peer_key: String,
        override_: Option<FfiAvatarOverride>,
    ) -> Result<(), LinkpointFfiError> {
        Ok(self
            .inner
            .set_avatar_override(&peer_key, override_.map(Into::into))?)
    }
    pub fn set_safe_mode(&self, enabled: bool) {
        self.inner.set_safe_mode(enabled);
    }
    pub fn is_safe_mode(&self) -> bool {
        self.inner.is_safe_mode()
    }
    pub fn set_report_endpoint_url(&self, url: String) {
        self.inner.set_report_endpoint_url(url);
    }
    pub fn submit_abuse_report(
        &self,
        target_type: FfiReportTargetType,
        target_id: String,
        category: FfiReportCategory,
        notes: String,
        timestamp_ms: u64,
    ) -> Result<FfiAbuseReportResult, LinkpointFfiError> {
        let request = AbuseReportRequest {
            target_type: target_type.into(),
            target_id,
            category: category.into(),
            notes,
            timestamp_ms,
        };
        let (report, status_code) = self.inner.submit_abuse_report(request)?;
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
        Ok(self.inner.save_safety_vault(Path::new(&path))?)
    }
    pub fn load_safety_vault(&self, path: String) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.load_safety_vault(Path::new(&path))?)
    }
    pub fn set_voice_enabled(&self, enabled: bool) {
        self.inner.set_voice_enabled(enabled);
    }
    pub fn set_muted(&self, muted: bool) {
        self.inner.set_muted(muted);
    }
    pub fn toggle_mute(&self) -> bool {
        self.inner.toggle_mute()
    }
    pub fn set_deafened(&self, deafened: bool) {
        self.inner.set_deafened(deafened);
    }
    pub fn toggle_deafen(&self) -> bool {
        self.inner.toggle_deafen()
    }
    pub fn set_peer_volume(&self, peer_key: String, volume: f32) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.set_peer_volume(&peer_key, volume)?)
    }
    pub fn set_peer_muted(&self, peer_key: String, muted: bool) -> Result<(), LinkpointFfiError> {
        Ok(self.inner.set_peer_muted(&peer_key, muted)?)
    }
    pub fn is_voice_enabled(&self) -> bool {
        self.inner.is_voice_enabled()
    }
    pub fn is_local_muted(&self) -> bool {
        self.inner.is_local_muted()
    }
    pub fn is_local_deafened(&self) -> bool {
        self.inner.is_local_deafened()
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
    use worlds_core::format_ed25519_key;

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
    fn ffi_world_session_adapter_conversions_and_errors() {
        let peer_key = format_ed25519_key(iroh::SecretKey::from_bytes(&[7u8; 32]).public());
        let session = FfiWorldSession::new("UniFFI Safety World".to_string(), None).unwrap();

        session.mute_peer(peer_key.clone()).unwrap();
        assert!(session.is_peer_muted(peer_key.clone()).unwrap());
        session
            .set_avatar_override(peer_key.clone(), Some(FfiAvatarOverride::ForceCapsule))
            .unwrap();
        session.set_safe_mode(true);
        session.set_voice_enabled(true);
        session.set_deafened(true);
        assert!(
            session.is_safe_mode() && session.is_voice_enabled() && session.is_local_deafened()
        );
        session.block_peer(peer_key.clone()).unwrap();
        assert!(session.is_peer_blocked(peer_key).unwrap());
        assert!(matches!(
            session.mute_peer("bad-peer-key".to_string()),
            Err(LinkpointFfiError::InvalidPeerKey { ref peer_key, .. }) if peer_key == "bad-peer-key"
        ));
        assert!(matches!(
            session.load_safety_vault("/nonexistent/linkpoint/vault.json".to_string()),
            Err(LinkpointFfiError::Session { .. })
        ));
        assert_eq!(
            ReportTargetType::from(FfiReportTargetType::Peer),
            ReportTargetType::Peer
        );
        assert_eq!(
            ReportCategory::from(FfiReportCategory::Harassment),
            ReportCategory::Harassment
        );
    }
}
