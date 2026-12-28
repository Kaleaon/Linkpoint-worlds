//! UniFFI bindings embedded directly in `worlds-core` (`feature = "uniffi"`).
//!
//! Exports `WorldSessionHandle` and canonical `worlds-core` subsystems to
//! Kotlin (`Linkpoint-Android`) and Swift (iOS/macOS) shells as specified in
//! `docs/SUBSYSTEM-SPECS.md` §1.2:
//! - f64 `manifold` + `terrain` locomotion with camera-relative f32 projection
//! - 48-byte `AvatarPacket` wire codec
//! - `world_doc` CRDT admission + `acl` capability tokens
//! - `voice` mute/deafen + tangent-plane 3D spatial audio
//! - `safety` shield + Ed25519 `report` signing
//! - TPV-isolated `backup` export/import
//! - Deterministic `procedural` world synthesis
//! - Versioned `compat` (`SCHEMA_VERSION = 1`) schemas and deep links

use std::sync::Arc;

use crate::compat::{
    AvatarManifest, AvatarRigProfile, CompatError, IdentityMapping, InventoryReceipt,
    LicensePermissions, LinkpointIdentityClaim, WorldInviteLink, SCHEMA_VERSION,
};
use crate::manifold::{Manifold, Quatd, Vec3d};
use crate::packet::{AvatarPacket, AVATAR_PACKET_LEN};
use crate::procedural::ProceduralEngine;
use crate::session_core::{
    ChatMessage, ChatSendResult, CoreSessionEvent, EditResult, EntitySnapshot, HostWorldConfig,
    IdentityBackup, IdentityInfo, JoinWorldConfig, LocalAvatarSnapshot, OfflineWorldConfig,
    PeerSnapshot, PlaceObjectRequest, ProceduralSummary, SessionCore, SessionCoreError,
    SessionInfo, WorldStateSnapshot,
};
use crate::terrain::MoveInput;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum WorldsFfiError {
    #[error("invalid argument: {reason}")]
    InvalidArgument { reason: String },
    #[error("TPV isolation violation: {reason}")]
    TpvIsolationViolation { reason: String },
    #[error("session not active: {reason}")]
    NotActive { reason: String },
    #[error("admission denied: {reason}")]
    AdmissionDenied { reason: String },
    #[error("network error: {reason}")]
    Network { reason: String },
    #[error("identity backup error: {reason}")]
    Backup { reason: String },
    #[error("procedural generation error: {reason}")]
    Procedural { reason: String },
    #[error("storage error: {reason}")]
    Storage { reason: String },
    #[error("compatibility contract error: {reason}")]
    Compat { reason: String },
    #[error("invalid 48-byte avatar packet")]
    InvalidPacket,
    #[error("json error: {reason}")]
    Json { reason: String },
}

impl From<SessionCoreError> for WorldsFfiError {
    fn from(value: SessionCoreError) -> Self {
        match value {
            SessionCoreError::InvalidArgument(reason) => Self::InvalidArgument { reason },
            SessionCoreError::TpvIsolationViolation(reason) => {
                Self::TpvIsolationViolation { reason }
            }
            SessionCoreError::NotActive(reason) => Self::NotActive { reason },
            SessionCoreError::AdmissionDenied(reason) => Self::AdmissionDenied { reason },
            SessionCoreError::Network(reason) => Self::Network { reason },
            SessionCoreError::Backup(reason) => Self::Backup { reason },
            SessionCoreError::Procedural(reason) => Self::Procedural { reason },
            SessionCoreError::Storage(reason) => Self::Storage { reason },
        }
    }
}

impl From<CompatError> for WorldsFfiError {
    fn from(value: CompatError) -> Self {
        Self::Compat {
            reason: value.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiManifoldKind {
    Sphere,
    Ring,
    Flat,
}

impl From<FfiManifoldKind> for Manifold {
    fn from(value: FfiManifoldKind) -> Self {
        match value {
            FfiManifoldKind::Sphere => Manifold::Sphere,
            FfiManifoldKind::Ring => Manifold::Ring,
            FfiManifoldKind::Flat => Manifold::Flat,
        }
    }
}

impl From<Manifold> for FfiManifoldKind {
    fn from(value: Manifold) -> Self {
        match value {
            Manifold::Sphere => FfiManifoldKind::Sphere,
            Manifold::Ring => FfiManifoldKind::Ring,
            Manifold::Flat => FfiManifoldKind::Flat,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiVec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiQuatd {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiVec3f {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiQuatf {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Canonical 48-byte ephemeral avatar packet (`worlds_core::packet::AvatarPacket`).
#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiAvatarPacket {
    pub pos: FfiVec3f,
    pub rot: FfiQuatf,
    pub vel: FfiVec3f,
    pub tick: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiHostWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub world_name: String,
    pub manifold: FfiManifoldKind,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
    pub relay_urls: Vec<String>,
    pub max_peers: u32,
    pub local_only: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiJoinWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub ticket: String,
    pub relay_urls: Vec<String>,
    pub local_only: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiOfflineWorldConfig {
    pub state_dir: String,
    pub display_name: String,
    pub world_name: String,
    pub manifold: FfiManifoldKind,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiMoveInput {
    pub strafe: f64,
    pub forward: f64,
    pub yaw_delta: f64,
    pub pitch_delta: f64,
    pub jump: bool,
    pub fly: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSessionInfo {
    pub world_id: String,
    pub world_name: String,
    pub local_peer_id: String,
    pub local_did: String,
    pub display_name: String,
    pub ticket: Option<String>,
    pub is_host: bool,
    pub can_edit: bool,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiLocalAvatarSnapshot {
    pub world_pos: FfiVec3d,
    pub rel_pos: FfiVec3f,
    pub rot: FfiQuatf,
    pub vel: FfiVec3f,
    pub cam_pitch: f64,
    pub tick: u32,
    pub flags: u32,
    pub grounded: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiEntitySnapshot {
    pub node_id: String,
    pub asset_hash: String,
    pub rel_pos: FfiVec3f,
    pub rot: FfiQuatf,
    pub scale: FfiVec3f,
    pub author: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPeerSnapshot {
    pub peer_id: String,
    pub display_name: String,
    pub rel_pos: FfiVec3f,
    pub rot: FfiQuatf,
    pub vel: FfiVec3f,
    pub tick: u32,
    pub flags: u32,
    pub stale_ms: u32,
    pub render_mode: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiWorldState {
    pub world_id: String,
    pub manifold: FfiManifoldKind,
    pub seed: u64,
    pub gen_version: u32,
    pub radius: f64,
    pub local_avatar: FfiLocalAvatarSnapshot,
    pub entities: Vec<FfiEntitySnapshot>,
    pub peers: Vec<FfiPeerSnapshot>,
    pub connected_peers: u32,
    pub is_host: bool,
    pub can_edit: bool,
    pub voice_muted: bool,
    pub voice_deafened: bool,
    pub safe_mode: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPlaceObjectRequest {
    pub parent_id: Option<String>,
    pub asset_hash: String,
    pub pos: FfiVec3d,
    pub rot: FfiQuatf,
    pub scale: FfiVec3f,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiEditResult {
    pub accepted: bool,
    pub node_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiChatSendResult {
    pub accepted: bool,
    pub timestamp_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiChatMessage {
    pub sender_id: String,
    pub display_name: String,
    pub body: String,
    pub timestamp_ms: u64,
    pub local_echo: bool,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum FfiSessionEvent {
    PeerJoined {
        peer_id: String,
        display_name: String,
    },
    PeerLeft {
        peer_id: String,
    },
    ChatReceived {
        message: FfiChatMessage,
    },
    EditVerdict {
        op_id: String,
        accepted: bool,
        reason: String,
    },
    EditorGrantChanged {
        peer_id: String,
        granted: bool,
    },
    ConnectionStateChanged {
        state: String,
    },
    Error {
        code: i32,
        message: String,
    },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiIdentityBackup {
    pub did: String,
    pub peer_id: String,
    pub display_name: String,
    pub encrypted_lpkey_b64: String,
    pub recovery_phrase_24: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiIdentityInfo {
    pub peer_id: String,
    pub did: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct FfiSpatialAudioParams {
    pub distance: f32,
    pub gain: f32,
    pub pan: f32,
    pub local_dir: FfiVec3f,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiProceduralSummary {
    pub content_hash_hex: String,
    pub has_terrain_heightmap: bool,
    pub terrain_resolution: u32,
    pub mesh_count: u32,
    pub material_count: u32,
    pub total_vertices: u64,
    pub total_instances: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiWorldInviteLink {
    pub schema_version: u32,
    pub world_id: String,
    pub world_name: String,
    pub manifold: FfiManifoldKind,
    pub ticket: String,
}

/// Optional push callback interface for Kotlin/Swift event observers.
#[uniffi::export(callback_interface)]
pub trait SessionEventListener: Send + Sync {
    fn on_event(&self, event: FfiSessionEvent);
}

fn map_local_avatar(s: LocalAvatarSnapshot) -> FfiLocalAvatarSnapshot {
    FfiLocalAvatarSnapshot {
        world_pos: FfiVec3d {
            x: s.world_pos[0],
            y: s.world_pos[1],
            z: s.world_pos[2],
        },
        rel_pos: FfiVec3f {
            x: s.rel_pos[0],
            y: s.rel_pos[1],
            z: s.rel_pos[2],
        },
        rot: FfiQuatf {
            x: s.rot[0],
            y: s.rot[1],
            z: s.rot[2],
            w: s.rot[3],
        },
        vel: FfiVec3f {
            x: s.vel[0],
            y: s.vel[1],
            z: s.vel[2],
        },
        cam_pitch: s.cam_pitch,
        tick: s.tick,
        flags: s.flags,
        grounded: s.grounded,
    }
}

fn map_entity(e: EntitySnapshot) -> FfiEntitySnapshot {
    FfiEntitySnapshot {
        node_id: e.node_id,
        asset_hash: e.asset_hash,
        rel_pos: FfiVec3f {
            x: e.rel_pos[0],
            y: e.rel_pos[1],
            z: e.rel_pos[2],
        },
        rot: FfiQuatf {
            x: e.rot[0],
            y: e.rot[1],
            z: e.rot[2],
            w: e.rot[3],
        },
        scale: FfiVec3f {
            x: e.scale[0],
            y: e.scale[1],
            z: e.scale[2],
        },
        author: e.author,
    }
}

fn map_peer(p: PeerSnapshot) -> FfiPeerSnapshot {
    FfiPeerSnapshot {
        peer_id: p.peer_id,
        display_name: p.display_name,
        rel_pos: FfiVec3f {
            x: p.rel_pos[0],
            y: p.rel_pos[1],
            z: p.rel_pos[2],
        },
        rot: FfiQuatf {
            x: p.rot[0],
            y: p.rot[1],
            z: p.rot[2],
            w: p.rot[3],
        },
        vel: FfiVec3f {
            x: p.vel[0],
            y: p.vel[1],
            z: p.vel[2],
        },
        tick: p.tick,
        flags: p.flags,
        stale_ms: p.stale_ms,
        render_mode: p.render_mode,
    }
}

fn map_event(ev: CoreSessionEvent) -> FfiSessionEvent {
    match ev {
        CoreSessionEvent::PeerJoined {
            peer_id,
            display_name,
        } => FfiSessionEvent::PeerJoined {
            peer_id,
            display_name,
        },
        CoreSessionEvent::PeerLeft { peer_id } => FfiSessionEvent::PeerLeft { peer_id },
        CoreSessionEvent::ChatReceived(ChatMessage {
            sender_id,
            display_name,
            body,
            timestamp_ms,
            local_echo,
        }) => FfiSessionEvent::ChatReceived {
            message: FfiChatMessage {
                sender_id,
                display_name,
                body,
                timestamp_ms,
                local_echo,
            },
        },
        CoreSessionEvent::EditVerdict {
            op_id,
            accepted,
            reason,
        } => FfiSessionEvent::EditVerdict {
            op_id,
            accepted,
            reason,
        },
        CoreSessionEvent::EditorGrantChanged { peer_id, granted } => {
            FfiSessionEvent::EditorGrantChanged { peer_id, granted }
        }
        CoreSessionEvent::ConnectionStateChanged { state } => {
            FfiSessionEvent::ConnectionStateChanged { state }
        }
        CoreSessionEvent::Error { code, message } => FfiSessionEvent::Error { code, message },
    }
}

fn map_session_info(info: SessionInfo) -> FfiSessionInfo {
    FfiSessionInfo {
        world_id: info.world_id,
        world_name: info.world_name,
        local_peer_id: info.local_peer_id,
        local_did: info.local_did,
        display_name: info.display_name,
        ticket: info.ticket,
        is_host: info.is_host,
        can_edit: info.can_edit,
    }
}

fn map_edit_result(r: EditResult) -> FfiEditResult {
    FfiEditResult {
        accepted: r.accepted,
        node_id: r.node_id,
        reason: r.reason,
    }
}

fn map_world_state(w: WorldStateSnapshot) -> FfiWorldState {
    FfiWorldState {
        world_id: w.world_id,
        manifold: w.manifold.into(),
        seed: w.seed,
        gen_version: w.gen_version,
        radius: w.radius,
        local_avatar: map_local_avatar(w.local_avatar),
        entities: w.entities.into_iter().map(map_entity).collect(),
        peers: w.peers.into_iter().map(map_peer).collect(),
        connected_peers: w.connected_peers,
        is_host: w.is_host,
        can_edit: w.can_edit,
        voice_muted: w.voice_muted,
        voice_deafened: w.voice_deafened,
        safe_mode: w.safe_mode,
    }
}

/// Canonical UniFFI session handle (`docs/SUBSYSTEM-SPECS.md` §1.2).
#[derive(uniffi::Object)]
pub struct WorldSessionHandle {
    core: SessionCore,
}

impl Default for WorldSessionHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[uniffi::export]
impl WorldSessionHandle {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self {
            core: SessionCore::new(),
        }
    }

    pub fn host_world(&self, config: FfiHostWorldConfig) -> Result<FfiSessionInfo, WorldsFfiError> {
        let info = self.core.host_world(HostWorldConfig {
            state_dir: config.state_dir,
            display_name: config.display_name,
            world_name: config.world_name,
            manifold: config.manifold.into(),
            seed: config.seed,
            gen_version: config.gen_version,
            radius: config.radius,
            relay_urls: config.relay_urls,
            max_peers: config.max_peers,
            local_only: config.local_only,
        })?;
        Ok(map_session_info(info))
    }

    pub fn join_world(&self, config: FfiJoinWorldConfig) -> Result<FfiSessionInfo, WorldsFfiError> {
        let info = self.core.join_world(JoinWorldConfig {
            state_dir: config.state_dir,
            display_name: config.display_name,
            ticket: config.ticket,
            relay_urls: config.relay_urls,
            local_only: config.local_only,
        })?;
        Ok(map_session_info(info))
    }

    pub fn open_offline_world(
        &self,
        config: FfiOfflineWorldConfig,
    ) -> Result<FfiSessionInfo, WorldsFfiError> {
        let info = self.core.open_offline_world(OfflineWorldConfig {
            state_dir: config.state_dir,
            display_name: config.display_name,
            world_name: config.world_name,
            manifold: config.manifold.into(),
            seed: config.seed,
            gen_version: config.gen_version,
            radius: config.radius,
        })?;
        Ok(map_session_info(info))
    }

    pub fn leave(&self) {
        self.core.leave();
    }

    pub fn request_reconnect(&self) -> bool {
        self.core.request_reconnect()
    }

    pub fn send_move(&self, input: FfiMoveInput, dt_seconds: f64) -> FfiLocalAvatarSnapshot {
        let snap = self.core.send_move(
            MoveInput {
                strafe: input.strafe,
                forward: input.forward,
                yaw_delta: input.yaw_delta,
                pitch_delta: input.pitch_delta,
                jump: input.jump,
                fly: input.fly,
            },
            dt_seconds,
        );
        map_local_avatar(snap)
    }

    pub fn sample_terrain_height(&self, dir_x: f64, dir_y: f64, dir_z: f64) -> f64 {
        self.core.sample_terrain_height(dir_x, dir_y, dir_z)
    }

    pub fn place_object(
        &self,
        req: FfiPlaceObjectRequest,
    ) -> Result<FfiEditResult, WorldsFfiError> {
        let res = self.core.place_object(PlaceObjectRequest {
            parent_id: req.parent_id,
            asset_hash: req.asset_hash,
            pos: [req.pos.x, req.pos.y, req.pos.z],
            rot: [req.rot.x, req.rot.y, req.rot.z, req.rot.w],
            scale: [req.scale.x, req.scale.y, req.scale.z],
        })?;
        Ok(map_edit_result(res))
    }

    pub fn remove_object(&self, node_id: String) -> Result<FfiEditResult, WorldsFfiError> {
        Ok(map_edit_result(self.core.remove_object(&node_id)?))
    }

    pub fn reparent_object(
        &self,
        node_id: String,
        new_parent_id: Option<String>,
    ) -> Result<FfiEditResult, WorldsFfiError> {
        Ok(map_edit_result(
            self.core
                .reparent_object(&node_id, new_parent_id.as_deref())?,
        ))
    }

    pub fn import_world_diff(
        &self,
        sender_peer_id: String,
        diff_bytes: Vec<u8>,
    ) -> Result<FfiEditResult, WorldsFfiError> {
        Ok(map_edit_result(
            self.core.import_world_diff(&sender_peer_id, &diff_bytes)?,
        ))
    }

    pub fn send_chat(&self, body: String) -> Result<FfiChatSendResult, WorldsFfiError> {
        let ChatSendResult {
            accepted,
            timestamp_ms,
            reason,
        } = self.core.send_chat(&body)?;
        Ok(FfiChatSendResult {
            accepted,
            timestamp_ms,
            reason,
        })
    }

    pub fn grant_editor(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.grant_editor(&peer_id)?;
        Ok(())
    }

    pub fn revoke_editor(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.revoke_editor(&peer_id)?;
        Ok(())
    }

    pub fn issue_capability_token(
        &self,
        grantee_peer_id: String,
        ttl_seconds: u64,
    ) -> Result<String, WorldsFfiError> {
        Ok(self
            .core
            .issue_capability_token(&grantee_peer_id, ttl_seconds)?)
    }

    pub fn verify_capability_token(
        &self,
        token_json: String,
        now_unix_secs: u64,
    ) -> Result<bool, WorldsFfiError> {
        Ok(self
            .core
            .verify_capability_token(&token_json, now_unix_secs)?)
    }

    pub fn get_peer_role(&self, peer_id: String) -> String {
        self.core.get_peer_role(&peer_id)
    }

    pub fn set_voice_muted(&self, muted: bool) {
        self.core.set_voice_muted(muted);
    }

    pub fn set_voice_deafened(&self, deafened: bool) {
        self.core.set_voice_deafened(deafened);
    }

    pub fn compute_spatial_audio(
        &self,
        listener_pos: FfiVec3d,
        listener_orientation: FfiQuatd,
        listener_up: FfiVec3d,
        speaker_pos: FfiVec3d,
    ) -> FfiSpatialAudioParams {
        let params = self.core.compute_spatial_audio(
            Vec3d::new(listener_pos.x, listener_pos.y, listener_pos.z),
            Quatd::new(
                listener_orientation.x,
                listener_orientation.y,
                listener_orientation.z,
                listener_orientation.w,
            ),
            Vec3d::new(listener_up.x, listener_up.y, listener_up.z),
            Vec3d::new(speaker_pos.x, speaker_pos.y, speaker_pos.z),
        );
        FfiSpatialAudioParams {
            distance: params.distance,
            gain: params.gain,
            pan: params.pan,
            local_dir: FfiVec3f {
                x: params.local_dir[0],
                y: params.local_dir[1],
                z: params.local_dir[2],
            },
        }
    }

    pub fn mute_peer(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.mute_peer(&peer_id)?;
        Ok(())
    }

    pub fn unmute_peer(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.unmute_peer(&peer_id)?;
        Ok(())
    }

    pub fn block_peer(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.block_peer(&peer_id)?;
        Ok(())
    }

    pub fn unblock_peer(&self, peer_id: String) -> Result<(), WorldsFfiError> {
        self.core.unblock_peer(&peer_id)?;
        Ok(())
    }

    pub fn set_safe_mode(&self, enabled: bool) {
        self.core.set_safe_mode(enabled);
    }

    pub fn set_avatar_override(
        &self,
        peer_id: String,
        override_mode: Option<String>,
    ) -> Result<(), WorldsFfiError> {
        self.core
            .set_avatar_override(&peer_id, override_mode.as_deref())?;
        Ok(())
    }

    pub fn get_avatar_render_mode(&self, peer_id: String) -> Result<String, WorldsFfiError> {
        Ok(self.core.get_avatar_render_mode(&peer_id)?)
    }

    pub fn create_signed_abuse_report(
        &self,
        target_type: String,
        target_id: String,
        category: String,
        notes: String,
        timestamp_ms: u64,
    ) -> Result<String, WorldsFfiError> {
        Ok(self.core.create_signed_abuse_report(
            &target_type,
            &target_id,
            &category,
            &notes,
            timestamp_ms,
        )?)
    }

    pub fn export_identity_backup(
        &self,
        passphrase: String,
    ) -> Result<FfiIdentityBackup, WorldsFfiError> {
        let b = self.core.export_identity_backup(&passphrase)?;
        Ok(FfiIdentityBackup {
            did: b.did,
            peer_id: b.peer_id,
            display_name: b.display_name,
            encrypted_lpkey_b64: b.encrypted_lpkey_b64,
            recovery_phrase_24: b.recovery_phrase_24,
        })
    }

    pub fn import_identity_backup(
        &self,
        state_dir: String,
        backup: FfiIdentityBackup,
        passphrase: String,
        overwrite: bool,
    ) -> Result<FfiIdentityInfo, WorldsFfiError> {
        let info: IdentityInfo = self.core.import_identity_backup(
            &state_dir,
            &IdentityBackup {
                did: backup.did,
                peer_id: backup.peer_id,
                display_name: backup.display_name,
                encrypted_lpkey_b64: backup.encrypted_lpkey_b64,
                recovery_phrase_24: backup.recovery_phrase_24,
            },
            &passphrase,
            overwrite,
        )?;
        Ok(FfiIdentityInfo {
            peer_id: info.peer_id,
            did: info.did,
            display_name: info.display_name,
        })
    }

    pub fn poll_state(&self, camera_origin: FfiVec3d) -> FfiWorldState {
        map_world_state(self.core.poll_state(Vec3d::new(
            camera_origin.x,
            camera_origin.y,
            camera_origin.z,
        )))
    }

    pub fn drain_events(&self, max_events: u32) -> Vec<FfiSessionEvent> {
        self.core
            .drain_events(max_events)
            .into_iter()
            .map(map_event)
            .collect()
    }

    pub fn set_event_listener(&self, listener: Option<Box<dyn SessionEventListener>>) {
        match listener {
            Some(cb) => {
                let cb: Arc<dyn SessionEventListener> = Arc::from(cb);
                self.core.set_event_listener(Some(Arc::new(move |ev| {
                    cb.on_event(map_event(ev));
                })));
            }
            None => self.core.set_event_listener(None),
        }
    }
}

// ---- Top-level UniFFI helpers: 48-byte AvatarPacket, Procedural, Compat ----

/// Returns the current Linkpoint Compatibility Contract schema version (`1`).
#[uniffi::export]
pub fn compatibility_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Returns the canonical avatar datagram byte length (`48`).
#[uniffi::export]
pub fn avatar_packet_byte_len() -> u32 {
    AVATAR_PACKET_LEN as u32
}

/// Encodes a canonical 48-byte little-endian `AvatarPacket`.
#[uniffi::export]
pub fn encode_avatar_packet(packet: FfiAvatarPacket) -> Vec<u8> {
    let core = AvatarPacket {
        pos: [packet.pos.x, packet.pos.y, packet.pos.z],
        rot: [packet.rot.x, packet.rot.y, packet.rot.z, packet.rot.w],
        vel: [packet.vel.x, packet.vel.y, packet.vel.z],
        tick: packet.tick,
        flags: packet.flags,
    };
    core.encode().to_vec()
}

/// Decodes and validates a canonical 48-byte little-endian `AvatarPacket`.
#[uniffi::export]
pub fn decode_avatar_packet(bytes: Vec<u8>) -> Result<FfiAvatarPacket, WorldsFfiError> {
    let pkt = AvatarPacket::decode(&bytes).ok_or(WorldsFfiError::InvalidPacket)?;
    Ok(FfiAvatarPacket {
        pos: FfiVec3f {
            x: pkt.pos[0],
            y: pkt.pos[1],
            z: pkt.pos[2],
        },
        rot: FfiQuatf {
            x: pkt.rot[0],
            y: pkt.rot[1],
            z: pkt.rot[2],
            w: pkt.rot[3],
        },
        vel: FfiVec3f {
            x: pkt.vel[0],
            y: pkt.vel[1],
            z: pkt.vel[2],
        },
        tick: pkt.tick,
        flags: pkt.flags,
    })
}

/// Executes a deterministic `.lpworld` procedural recipe JSON via `ProceduralEngine`.
#[uniffi::export]
pub fn generate_procedural_world(
    recipe_json: String,
) -> Result<FfiProceduralSummary, WorldsFfiError> {
    let ProceduralSummary {
        content_hash_hex,
        has_terrain_heightmap,
        terrain_resolution,
        mesh_count,
        material_count,
        total_vertices,
        total_instances,
    } = SessionCore::generate_procedural_world(&recipe_json)?;
    Ok(FfiProceduralSummary {
        content_hash_hex,
        has_terrain_heightmap,
        terrain_resolution,
        mesh_count,
        material_count,
        total_vertices,
        total_instances,
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct FfiProceduralValidationIssue {
    pub code: String,
    pub node_id: Option<String>,
    pub message: String,
    pub remediation: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct FfiProceduralValidationReport {
    pub is_ok: bool,
    pub issues: Vec<FfiProceduralValidationIssue>,
    pub rendered: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct FfiHeightfield {
    pub width: u32,
    pub height: u32,
    pub cell_size: f32,
    pub heights: Vec<f32>,
    /// Little-endian IEEE-754 float32 row-major bytes matching `terrain/heightmap.r32`.
    pub heightmap_r32: Vec<u8>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct FfiProceduralMaterial {
    pub slot: String,
    pub width: u32,
    pub height: u32,
    pub albedo_rgba8: Vec<u8>,
    pub roughness_r8: Vec<u8>,
    pub normal_rgb8: Vec<u8>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, uniffi::Record)]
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
pub fn generate_procedural_world_json(json: String) -> Result<FfiGeneratedWorld, WorldsFfiError> {
    let report = ProceduralEngine::validate_json(&json);
    if !report.is_ok() {
        return Err(WorldsFfiError::Procedural {
            reason: report.render(),
        });
    }
    let world =
        ProceduralEngine::generate_from_json(&json).map_err(|e| WorldsFfiError::Procedural {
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

/// Parses and validates a versioned `linkpoint://world/join?v=1&...` deep link URI.
#[uniffi::export]
pub fn parse_world_invite_deep_link(uri: String) -> Result<FfiWorldInviteLink, WorldsFfiError> {
    let link = WorldInviteLink::from_deep_link_uri(&uri)?;
    Ok(FfiWorldInviteLink {
        schema_version: link.schema_version,
        world_id: link.world_id,
        world_name: link.world_name,
        manifold: link.manifold.into(),
        ticket: link.ticket,
    })
}

/// Builds a versioned `linkpoint://world/join?v=1&...` deep link URI.
#[uniffi::export]
pub fn format_world_invite_deep_link(link: FfiWorldInviteLink) -> Result<String, WorldsFfiError> {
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
pub fn validate_identity_mapping_json(json: String) -> Result<(), WorldsFfiError> {
    let mapping: IdentityMapping =
        serde_json::from_str(&json).map_err(|e| WorldsFfiError::Json {
            reason: e.to_string(),
        })?;
    mapping.validate()?;
    Ok(())
}

/// Validates a JSON-encoded `AvatarManifest` against schema version 1 rules.
#[uniffi::export]
pub fn validate_avatar_manifest_json(json: String) -> Result<(), WorldsFfiError> {
    let manifest: AvatarManifest =
        serde_json::from_str(&json).map_err(|e| WorldsFfiError::Json {
            reason: e.to_string(),
        })?;
    manifest.validate()?;
    Ok(())
}

/// Validates a JSON-encoded `InventoryReceipt` against schema version 1 rules.
#[uniffi::export]
pub fn validate_inventory_receipt_json(json: String) -> Result<(), WorldsFfiError> {
    let receipt: InventoryReceipt =
        serde_json::from_str(&json).map_err(|e| WorldsFfiError::Json {
            reason: e.to_string(),
        })?;
    receipt.validate()?;
    Ok(())
}

/// Helper to construct a validated `IdentityMapping` JSON payload (`SCHEMA_VERSION = 1`).
#[uniffi::export]
pub fn create_identity_mapping_json(
    did: String,
    iroh_endpoint_id: String,
    display_name: String,
    avatar_manifest_hash: Option<String>,
    linkpoint_avatar_uuid: Option<String>,
    linkpoint_signature_hex: Option<String>,
) -> Result<String, WorldsFfiError> {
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
    serde_json::to_string(&mapping).map_err(|e| WorldsFfiError::Json {
        reason: e.to_string(),
    })
}

/// Helper to construct a validated `InventoryReceipt` JSON payload (`SCHEMA_VERSION = 1`).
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
) -> Result<String, WorldsFfiError> {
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
    serde_json::to_string(&receipt).map_err(|e| WorldsFfiError::Json {
        reason: e.to_string(),
    })
}

/// Helper to construct a validated `AvatarManifest` JSON payload (`SCHEMA_VERSION = 1`).
#[uniffi::export]
pub fn create_avatar_manifest_json(
    owner_did: String,
    creator_did: String,
    glb_blake3: String,
    eye_height_meters: f32,
    lod0_triangles: u32,
    creator_signature_hex: String,
) -> Result<String, WorldsFfiError> {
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
    serde_json::to_string(&manifest).map_err(|e| WorldsFfiError::Json {
        reason: e.to_string(),
    })
}
