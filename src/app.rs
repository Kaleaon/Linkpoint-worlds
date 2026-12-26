//! Playable Bevy 3D viewport integrating:
//! - Deterministic spherical planetoid (`planet`) + Rapier trimesh collider with zero global gravity
//! - `SphericalController` parallel-transport movement & clamped gimbal-free orbit camera
//! - Persistent `WorldCrdt` (`LoroDoc`) primitive prop building (spawn, select, move, delete)
//! - Serverless `iroh` P2P session (`NetHandle`) with 32-byte `AvatarPacket` datagrams

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use bevy::app::AppExit;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::MouseMotion;
use bevy::input::ButtonState;
use bevy::prelude::*;
use bevy::window::WindowCloseRequested;
use bevy_rapier3d::prelude::*;
use iroh::{EndpointId, SecretKey};
use loro::TreeID;
use worlds_core::identity::{decode_did_key, default_state_dir, IDENTITY_FILE, SAFETY_FILE};
use worlds_core::report::{
    deliver_report_http, deliver_report_https, ReportCategory, ReportTargetType, SignedAbuseReport,
};
use worlds_core::safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};

use crate::controller::{SphericalController, StepInput};
use crate::crdt::{PeerProfile, PropKind, SceneProp, WorldCrdt};
use crate::net::{NetEvent, NetHandle, NetMode};
use crate::planet::{
    build_planet_mesh_and_collider, surface_radius_at, PlanetParams, DEFAULT_SUBDIVISIONS,
};
use crate::protocol::{
    flags, AvatarPacket, ChatChannel, ChatMessage, EmoteKind, EmotePacket, CHAT_INBOX_CAPACITY,
    EMOTE_FLAG_VOICE_ACTIVE, MAX_CHAT_BODY_BYTES, MAX_PEERS,
};

/// Default client LOD0 triangle budget before falling back to `capsule_fallback`.
pub const DEFAULT_MAX_LOD0_TRIANGLES: u32 = 20_000;

/// Duration (in seconds) that a triggered procedural emote animation plays.
const EMOTE_DURATION_SECS: f32 = 2.5;

/// Rig profile matching `AvatarRigProfile` in the Linkpoint Compatibility Contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarRigKind {
    CapsuleFallback,
    HumanoidGltf,
    Vrm1,
}

/// Built-in avatar switcher preset backed by v1 `AvatarManifest` metadata.
#[derive(Debug, Clone, Copy)]
pub struct AvatarPreset {
    pub label: &'static str,
    pub rig_kind: AvatarRigKind,
    pub manifest_hash: Option<&'static str>,
    pub lod0_triangles: u32,
    pub capsule_color: [f32; 4],
}

const AVATAR_PRESETS: &[AvatarPreset] = &[
    AvatarPreset {
        label: "Capsule (Cyan)",
        rig_kind: AvatarRigKind::CapsuleFallback,
        manifest_hash: None,
        lod0_triangles: 0,
        capsule_color: [0.20, 0.75, 0.95, 1.0],
    },
    AvatarPreset {
        label: "Explorer glTF (14.5k tris)",
        rig_kind: AvatarRigKind::HumanoidGltf,
        manifest_hash: Some(
            "blake3:1111111111111111111111111111111111111111111111111111111111111111",
        ),
        lod0_triangles: 14_500,
        capsule_color: [0.25, 0.85, 0.55, 1.0],
    },
    AvatarPreset {
        label: "Showcase VRM (65k tris)",
        rig_kind: AvatarRigKind::Vrm1,
        manifest_hash: Some(
            "blake3:2222222222222222222222222222222222222222222222222222222222222222",
        ),
        lod0_triangles: 65_000,
        capsule_color: [0.92, 0.45, 0.78, 1.0],
    },
];

/// Evaluates whether an [`AvatarPreset`] can render its custom rig or must fall back
/// to `capsule_fallback` under the Avatar Safety Shield and `lod0_triangles` budget.
pub fn preset_uses_custom_rig(
    preset: &AvatarPreset,
    max_lod0_triangles: u32,
    safe_mode: bool,
    trusted: bool,
) -> bool {
    if safe_mode || !trusted {
        return false;
    }
    if preset.rig_kind == AvatarRigKind::CapsuleFallback {
        return false;
    }
    if preset.manifest_hash.is_none() {
        return false;
    }
    preset.lod0_triangles <= max_lod0_triangles
}

/// Computes a smooth distance-based opacity factor (`0.0..=1.0`) for floating nameplates.
pub fn compute_nameplate_alpha(distance_meters: f32) -> f32 {
    if distance_meters <= 15.0 {
        1.0
    } else if distance_meters >= 60.0 {
        0.0
    } else {
        1.0 - (distance_meters - 15.0) / 45.0
    }
}

/// Computes procedural `(translation_offset, rotation_offset, scale)` for a core emote
/// gesture at elapsed time `t` seconds.
pub fn compute_emote_transform(emote: EmoteKind, t: f32) -> (Vec3, Quat, Vec3) {
    match emote {
        EmoteKind::None => (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
        EmoteKind::Wave => {
            let roll = (t * 8.0).sin() * 0.28;
            let bob = (t * 4.0).sin().abs() * 0.08;
            (
                Vec3::new(0.0, bob, 0.0),
                Quat::from_rotation_z(roll),
                Vec3::ONE,
            )
        }
        EmoteKind::Nod => {
            let pitch = (t * 9.0).sin() * 0.25;
            (Vec3::ZERO, Quat::from_rotation_x(pitch), Vec3::ONE)
        }
        EmoteKind::Cheer => {
            let jump = (t * 7.5).sin().abs() * 0.35;
            let stretch = 1.0 + (t * 7.5).sin().abs() * 0.12;
            (
                Vec3::new(0.0, jump, 0.0),
                Quat::IDENTITY,
                Vec3::new(1.0 / stretch.sqrt(), stretch, 1.0 / stretch.sqrt()),
            )
        }
        EmoteKind::Clap => {
            let pulse = 1.0 + (t * 14.0).sin() * 0.10;
            (Vec3::ZERO, Quat::IDENTITY, Vec3::new(pulse, 1.0, pulse))
        }
        EmoteKind::Sit => (
            Vec3::new(0.0, -0.32, 0.0),
            Quat::from_rotation_x(-0.18),
            Vec3::new(1.08, 0.72, 1.08),
        ),
        EmoteKind::Shrug => {
            let lift = (t * 5.0).sin().abs() * 0.12;
            let tilt = (t * 5.0).sin() * 0.16;
            (
                Vec3::new(0.0, lift, 0.0),
                Quat::from_rotation_z(tilt),
                Vec3::new(1.12, 0.94, 1.0),
            )
        }
    }
}

/// Startup configuration for safety vault persistence and signed abuse report delivery.
#[derive(Debug, Clone, Default)]
pub struct AppConfig {
    pub safety_vault_path: Option<PathBuf>,
    pub report_endpoint: Option<String>,
}

const REPORT_CATEGORIES: [ReportCategory; 5] = [
    ReportCategory::Harassment,
    ReportCategory::MisratedContent,
    ReportCategory::MaliciousAsset,
    ReportCategory::Spam,
    ReportCategory::Other,
];

const NO_REPORT_ENDPOINT_ERROR: &str =
    "No moderation report endpoint is configured. Pass --report-endpoint <URL> or set LINKPOINT_REPORT_ENDPOINT to submit signed abuse reports.";

/// Resolves the segregated federated safety vault path from an explicit override or the default state dir.
pub fn resolve_safety_vault_path(explicit: Option<PathBuf>) -> PathBuf {
    explicit.unwrap_or_else(|| default_state_dir().join(SAFETY_FILE))
}

/// Loads `PeerSafetyStore` from the segregated federated vault if present, or initializes an empty store.
pub fn load_or_init_safety_store(vault_path: &Path) -> PeerSafetyStore {
    if vault_path.exists() {
        match PeerSafetyStore::load_from_federated_vault(vault_path) {
            Ok(store) => return store,
            Err(err) => {
                eprintln!(
                    "[SAFETY] failed loading federated vault {}: {err:#}; starting fresh",
                    vault_path.display()
                );
            }
        }
    }
    PeerSafetyStore::new()
}

/// Loads an existing 32-byte Ed25519 `identity.key` beside `vault_path` if available.
fn load_optional_secret_key_for_vault(vault_path: &Path) -> Option<SecretKey> {
    let key_path = vault_path.parent()?.join(IDENTITY_FILE);
    let bytes = std::fs::read(key_path).ok()?;
    let arr: [u8; 32] = bytes.try_into().ok()?;
    Some(SecretKey::from_bytes(&arr))
}

/// Parses a peer identity string in `ed25519:<b64url>`, `did:key:z...`, or raw `EndpointId` format.
pub fn parse_peer_endpoint_id(raw: &str) -> Option<EndpointId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ep) = parse_ed25519_key(trimmed) {
        return Some(ep);
    }
    if let Ok(pk) = decode_did_key(trimmed) {
        if let Ok(ep) = EndpointId::from_bytes(&pk) {
            return Some(ep);
        }
    }
    trimmed.parse::<EndpointId>().ok()
}

/// Cycles a per-peer [`AvatarOverride`] through `Default -> ShowGltf -> ForceCapsule -> Default`.
pub fn cycle_avatar_override(current: Option<AvatarOverride>) -> Option<AvatarOverride> {
    match current {
        None => Some(AvatarOverride::ShowGltf),
        Some(AvatarOverride::ShowGltf) => Some(AvatarOverride::ForceCapsule),
        Some(AvatarOverride::ForceCapsule) => None,
    }
}

fn avatar_override_label(ov: Option<AvatarOverride>) -> &'static str {
    match ov {
        None => "Default",
        Some(AvatarOverride::ShowGltf) => "Show glTF",
        Some(AvatarOverride::ForceCapsule) => "Force Capsule",
    }
}

fn render_mode_label(mode: AvatarRenderMode) -> &'static str {
    match mode {
        AvatarRenderMode::Hidden => "Hidden",
        AvatarRenderMode::SafeCapsule => "Capsule",
        AvatarRenderMode::GltfAvatar => "glTF",
    }
}

fn report_category_label(category: ReportCategory) -> &'static str {
    match category {
        ReportCategory::Harassment => "Harassment",
        ReportCategory::MisratedContent => "Misrated Content",
        ReportCategory::MaliciousAsset => "Malicious Asset",
        ReportCategory::Spam => "Spam",
        ReportCategory::Other => "Other",
    }
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1)
}

/// Toggles mute for `target` in `PeerSafetyStore` and persists to the segregated federated vault.
pub fn toggle_peer_mute(
    safety: &PeerSafetyStore,
    target: EndpointId,
    vault_path: &Path,
) -> Result<bool> {
    let now_muted = !safety.is_muted(target);
    if now_muted {
        safety.mute_peer(target);
    } else {
        safety.unmute_peer(target);
    }
    safety.save_to_federated_vault(vault_path)?;
    Ok(now_muted)
}

/// Toggles block for `target` in `PeerSafetyStore` (rejecting self-blocks) and persists to vault.
pub fn toggle_peer_block(
    safety: &PeerSafetyStore,
    local_id: EndpointId,
    target: EndpointId,
    vault_path: &Path,
) -> Result<bool> {
    if target == local_id {
        bail!("Cannot block your own player identity key.");
    }
    let now_blocked = !safety.is_blocked(target);
    if now_blocked {
        safety.block_peer(target);
        safety.set_trusted(target, false);
    } else {
        safety.unblock_peer(target);
    }
    safety.save_to_federated_vault(vault_path)?;
    Ok(now_blocked)
}

/// Cycles `AvatarOverride` for `target` in `PeerSafetyStore` and persists to vault.
pub fn cycle_peer_avatar_override(
    safety: &PeerSafetyStore,
    target: EndpointId,
    vault_path: &Path,
) -> Result<Option<AvatarOverride>> {
    let next = cycle_avatar_override(safety.avatar_override(target));
    safety.set_avatar_override(target, next);
    safety.save_to_federated_vault(vault_path)?;
    Ok(next)
}

/// Toggles Safe Mode in `PeerSafetyStore` and persists to the segregated federated vault.
pub fn toggle_safe_mode(safety: &PeerSafetyStore, vault_path: &Path) -> Result<bool> {
    let next = !safety.is_safe_mode();
    safety.set_safe_mode(next);
    safety.save_to_federated_vault(vault_path)?;
    Ok(next)
}

/// Builds, signs, and verifies a [`SignedAbuseReport`], rejecting self-reports.
pub fn build_and_verify_abuse_report(
    reporter_secret: &SecretKey,
    target_type: ReportTargetType,
    target_id: &str,
    category: ReportCategory,
    notes: &str,
    timestamp_ms: u64,
) -> Result<SignedAbuseReport> {
    let trimmed_target = target_id.trim();
    if trimmed_target.is_empty() {
        bail!("Report target ID must not be empty.");
    }
    if target_type == ReportTargetType::Peer {
        if let Some(target_ep) = parse_peer_endpoint_id(trimmed_target) {
            if target_ep == reporter_secret.public() {
                bail!("Cannot report your own player identity key.");
            }
        }
    }
    let report = SignedAbuseReport::sign(
        reporter_secret,
        target_type,
        trimmed_target,
        category,
        notes.trim(),
        timestamp_ms,
    )?;
    report.verify()?;
    Ok(report)
}

/// Verifies and delivers a [`SignedAbuseReport`] to the configured HTTP/HTTPS endpoint.
pub async fn deliver_signed_report(
    endpoint_url: Option<&str>,
    report: &SignedAbuseReport,
    timeout: Duration,
) -> Result<u16> {
    let Some(endpoint) = endpoint_url.map(str::trim).filter(|s| !s.is_empty()) else {
        bail!("{NO_REPORT_ENDPOINT_ERROR}");
    };
    report.verify()?;
    if let Some(rest) = endpoint.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if let Ok(addr) = authority.parse::<SocketAddr>() {
            return deliver_report_http(addr, path, report, timeout).await;
        }
    }
    deliver_report_https(endpoint, report, timeout).await
}

/// Launches the playable Bevy 3D window for the given networking mode with default safety config.
pub fn run_app(mode: NetMode) {
    run_app_with_config(mode, AppConfig::default());
}

/// Launches the playable Bevy 3D window with explicit safety vault and abuse report configuration.
pub fn run_app_with_config(mode: NetMode, config: AppConfig) {
    let fallback_params = match &mode {
        NetMode::Host { seed, radius, .. } | NetMode::Offline { seed, radius, .. } => {
            PlanetParams {
                seed: *seed,
                radius: *radius,
            }
        }
        NetMode::Join { .. } => PlanetParams::default(),
    };

    let mode_label = match &mode {
        NetMode::Host { .. } => "HOST",
        NetMode::Join { .. } => "JOIN",
        NetMode::Offline { .. } => "OFFLINE",
    };

    let vault_path = resolve_safety_vault_path(config.safety_vault_path);
    let safety_store = Arc::new(load_or_init_safety_store(&vault_path));
    let initial_safe_mode = safety_store.is_safe_mode();
    let persisted_secret = load_optional_secret_key_for_vault(&vault_path);

    let net_handle = NetHandle::start_with_secret(mode, persisted_secret);
    let local_endpoint_id = net_handle.local_endpoint_id();
    let initial_params = net_handle
        .crdt
        .world_params()
        .map(|(seed, radius)| PlanetParams { seed, radius })
        .unwrap_or(fallback_params);
    let autosave_enabled = net_handle.world_path().is_some();

    App::new()
        .insert_resource(ClearColor(Color::srgb(0.03, 0.05, 0.11)))
        .insert_resource(AmbientLight {
            color: Color::srgb(0.75, 0.82, 0.95),
            brightness: 280.0,
        })
        .insert_resource(WorldState {
            params: initial_params,
            planet_built_for: None,
            mode_label,
            ticket: None,
            peer_count: 1,
            status_line: "Initializing...".to_string(),
            selected_kind: PropKind::Cube,
            selected_prop: None,
            avatar_tick: 1,
            emote_tick: 1,
            avatar_send_timer: Timer::from_seconds(0.05, TimerMode::Repeating),
            crdt_dirty: true,
            autosave_enabled,
            autosave_pending: false,
            autosave_timer: Timer::from_seconds(2.0, TimerMode::Once),
            local_peer_id: None,
            local_display_name: format!("Player ({mode_label})"),
            avatar_preset_idx: 0,
            max_lod0_triangles: DEFAULT_MAX_LOD0_TRIANGLES,
            safe_mode: initial_safe_mode,
            local_voice_active: false,
            local_emote: EmoteKind::None,
            local_emote_timer: 0.0,
        })
        .insert_resource(NetResource(net_handle))
        .insert_resource(PeerSafetyResource {
            store: safety_store,
            vault_path,
            report_endpoint: config.report_endpoint,
            local_endpoint_id,
        })
        .insert_resource(SafetyOverlayState::default())
        .insert_resource(SyncedProps::default())
        .insert_resource(RemoteAvatars::default())
        .insert_resource(ChatUiState::default())
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: format!("Linkpoint Worlds — Spherical Vertical Slice ({mode_label})"),
                resolution: (1280.0_f32, 720.0_f32).into(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins(RapierPhysicsPlugin::<NoUserData>::default())
        .add_systems(
            Startup,
            (configure_rapier_zero_gravity, setup_scene, setup_hud),
        )
        .add_systems(
            Update,
            (
                poll_network_events,
                chat_input_system,
                safety_overlay_input_system,
                safety_overlay_button_system,
                rebuild_planet_if_needed,
                player_controller_system,
                emote_and_avatar_input_system,
                placement_reticle_system,
                prop_editing_system,
                sync_crdt_props_system,
                autosave_and_exit_system,
                sync_remote_avatars_system,
                sync_remote_avatar_visuals_system,
                animate_avatars_system,
                update_remote_nameplates_system,
                stream_local_avatar_system,
                update_hud_system,
                update_chat_hud_system,
                update_safety_overlay_system,
            )
                .chain(),
        )
        .run();
}

#[derive(Resource)]
struct NetResource(NetHandle);

#[derive(Resource)]
struct PeerSafetyResource {
    store: Arc<PeerSafetyStore>,
    vault_path: PathBuf,
    report_endpoint: Option<String>,
    local_endpoint_id: EndpointId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SafetyAction {
    PrevPeer,
    NextPeer,
    ToggleMute,
    ToggleBlock,
    CycleOverride,
    ReportPeer,
    ReportWorld,
    CycleCategory,
    SubmitReport,
    CloseOverlay,
}

#[derive(Resource)]
struct SafetyOverlayState {
    open: bool,
    selected_slot: Option<u8>,
    report_mode: bool,
    report_target_type: ReportTargetType,
    report_category_idx: usize,
    report_notes: String,
    feedback: Option<String>,
    report_result_rx: Option<Mutex<std::sync::mpsc::Receiver<std::result::Result<String, String>>>>,
}

impl Default for SafetyOverlayState {
    fn default() -> Self {
        Self {
            open: false,
            selected_slot: None,
            report_mode: false,
            report_target_type: ReportTargetType::Peer,
            report_category_idx: 0,
            report_notes: String::new(),
            feedback: None,
            report_result_rx: None,
        }
    }
}

impl SafetyOverlayState {
    fn selected_category(&self) -> ReportCategory {
        REPORT_CATEGORIES[self.report_category_idx % REPORT_CATEGORIES.len()]
    }

    fn sync_selected_slot(&mut self, remote_avatars: &RemoteAvatars) {
        let mut slots: Vec<u8> = remote_avatars.peer_ids.keys().copied().collect();
        slots.sort_unstable();
        if slots.is_empty() {
            self.selected_slot = None;
            return;
        }
        if self.selected_slot.is_none_or(|slot| !slots.contains(&slot)) {
            self.selected_slot = Some(slots[0]);
        }
    }

    fn step_selection(&mut self, remote_avatars: &RemoteAvatars, delta: isize) {
        let mut slots: Vec<u8> = remote_avatars.peer_ids.keys().copied().collect();
        slots.sort_unstable();
        if slots.is_empty() {
            self.selected_slot = None;
            return;
        }
        let current_idx = self
            .selected_slot
            .and_then(|s| slots.iter().position(|&x| x == s))
            .unwrap_or(0) as isize;
        let len = slots.len() as isize;
        let next_idx = (current_idx + delta).rem_euclid(len) as usize;
        self.selected_slot = Some(slots[next_idx]);
    }
}

#[derive(Resource)]
struct WorldState {
    params: PlanetParams,
    planet_built_for: Option<PlanetParams>,
    mode_label: &'static str,
    ticket: Option<String>,
    peer_count: usize,
    status_line: String,
    selected_kind: PropKind,
    selected_prop: Option<TreeID>,
    avatar_tick: u32,
    emote_tick: u32,
    avatar_send_timer: Timer,
    crdt_dirty: bool,
    autosave_enabled: bool,
    autosave_pending: bool,
    autosave_timer: Timer,
    local_peer_id: Option<String>,
    local_display_name: String,
    avatar_preset_idx: usize,
    max_lod0_triangles: u32,
    safe_mode: bool,
    local_voice_active: bool,
    local_emote: EmoteKind,
    local_emote_timer: f32,
}

impl WorldState {
    fn mark_autosave_dirty(&mut self) {
        if self.autosave_enabled {
            self.autosave_pending = true;
            self.autosave_timer.reset();
        }
    }
}

#[derive(Resource, Default)]
struct SyncedProps {
    entities: HashMap<TreeID, (Entity, PropKind)>,
}

#[derive(Default, Clone)]
struct RemotePeerSocialState {
    emote: EmoteKind,
    emote_timer: f32,
    voice_active: bool,
}

#[derive(Resource, Default)]
struct RemoteAvatars {
    targets: HashMap<u8, (Vec3, Quat)>,
    entities: HashMap<u8, Entity>,
    peer_ids: HashMap<u8, String>,
    social: HashMap<u8, RemotePeerSocialState>,
    nameplates: HashMap<u8, (Entity, Entity)>,
}

#[derive(Resource)]
struct ChatUiState {
    messages: VecDeque<ChatMessage>,
    input_active: bool,
    input_buffer: String,
    channel: ChatChannel,
    dm_target_slot: Option<u8>,
    typing_peers: HashSet<u8>,
}

impl Default for ChatUiState {
    fn default() -> Self {
        Self {
            messages: VecDeque::with_capacity(CHAT_INBOX_CAPACITY),
            input_active: false,
            input_buffer: String::new(),
            channel: ChatChannel::Say,
            dm_target_slot: None,
            typing_peers: HashSet::new(),
        }
    }
}

impl ChatUiState {
    fn push_message(&mut self, msg: ChatMessage) {
        if self.messages.len() >= CHAT_INBOX_CAPACITY {
            self.messages.pop_front();
        }
        self.messages.push_back(msg);
    }
}

#[derive(Component)]
struct PlanetMarker;

#[derive(Component)]
struct LocalPlayer {
    controller: SphericalController,
}

#[derive(Component)]
struct LocalAvatarVisual;

#[derive(Component)]
struct OrbitCamera;

#[derive(Component)]
struct PlacementReticle;

#[derive(Component)]
struct HudText;

#[derive(Component)]
struct ChatHudText;

#[derive(Component)]
struct SafetyOverlayRoot;

#[derive(Component)]
struct SafetyOverlayText;

#[derive(Component)]
struct SafetyActionButton(SafetyAction);

#[derive(Component)]
struct RemoteAvatarMarker {
    peer_slot: u8,
}

#[derive(Component)]
struct RemoteAvatarVisual {
    peer_slot: u8,
}

#[derive(Component)]
struct VoiceHaloMarker {
    peer_slot: u8,
}

#[derive(Component)]
struct RemoteNameplate {
    peer_slot: u8,
}

#[derive(Component)]
struct RemoteNameplateText {
    peer_slot: u8,
}

fn configure_rapier_zero_gravity(mut rapier_cfg: Query<&mut RapierConfiguration>) {
    for mut cfg in &mut rapier_cfg {
        cfg.gravity = Vec3::ZERO;
    }
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    world_state: Res<WorldState>,
) {
    // Primary sunlight.
    commands.spawn((
        DirectionalLight {
            illuminance: 14_000.0,
            shadows_enabled: true,
            ..default()
        },
        Transform::from_xyz(60.0, 90.0, 50.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Secondary rim light so the dark side of the planet remains readable.
    commands.spawn((
        DirectionalLight {
            illuminance: 2_500.0,
            color: Color::srgb(0.55, 0.72, 1.0),
            shadows_enabled: false,
            ..default()
        },
        Transform::from_xyz(-70.0, -40.0, -60.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Spawn player above the North Pole / equator start point.
    let spawn_dir = Vec3::new(0.0, 0.25, 1.0).normalize();
    let surface_r = surface_radius_at(
        spawn_dir,
        world_state.params.seed,
        world_state.params.radius,
    );
    let start_pos = spawn_dir * (surface_r + 2.0);
    let controller = SphericalController::new_for_sphere(start_pos, Vec3::ZERO);
    let initial_rot = controller.orientation;

    // Local player dynamic body (Rapier handles trimesh collisions; global gravity is zero).
    commands
        .spawn((
            LocalPlayer { controller },
            Transform::from_translation(start_pos).with_rotation(initial_rot),
            Visibility::default(),
            RigidBody::Dynamic,
            Collider::capsule_y(0.55, 0.35),
            Velocity::zero(),
            LockedAxes::ROTATION_LOCKED,
            Damping {
                linear_damping: 0.2,
                angular_damping: 1.0,
            },
            Friction::coefficient(0.0),
            Restitution::coefficient(0.0),
            Ccd::enabled(),
        ))
        .with_children(|parent| {
            // Avatar torso (animated by local emote hotkeys and updated by avatar switcher)
            parent.spawn((
                LocalAvatarVisual,
                Mesh3d(meshes.add(Capsule3d::new(0.35, 1.1))),
                MeshMaterial3d(materials.add(StandardMaterial {
                    base_color: Color::srgb(0.20, 0.75, 0.95),
                    perceptual_roughness: 0.45,
                    ..default()
                })),
            ));
            // Forward-facing visor so orientation is immediately clear
            parent.spawn((
                Mesh3d(meshes.add(Cuboid::new(0.45, 0.18, 0.2))),
                MeshMaterial3d(materials.add(StandardMaterial {
                    base_color: Color::srgb(0.98, 0.85, 0.25),
                    emissive: LinearRgba::new(0.6, 0.5, 0.1, 1.0),
                    ..default()
                })),
                Transform::from_xyz(0.0, 0.45, -0.32),
            ));
        });

    // Gimbal-free third-person orbit camera.
    commands.spawn((
        OrbitCamera,
        Camera3d::default(),
        Transform::from_translation(start_pos + Vec3::new(0.0, 3.0, 6.0))
            .looking_at(start_pos, Vec3::Y),
    ));

    // Placement reticle indicator on the surface in front of the player.
    commands.spawn((
        PlacementReticle,
        Mesh3d(meshes.add(Torus::new(0.55, 0.68))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgba(0.3, 1.0, 0.65, 0.85),
            emissive: LinearRgba::new(0.15, 0.8, 0.45, 1.0),
            alpha_mode: AlphaMode::Blend,
            ..default()
        })),
        Transform::from_translation(start_pos),
    ));
}

fn setup_hud(mut commands: Commands) {
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: Val::Px(12.0),
                left: Val::Px(12.0),
                padding: UiRect::all(Val::Px(10.0)),
                max_width: Val::Px(560.0),
                ..default()
            },
            BackgroundColor(Color::srgba(0.04, 0.06, 0.12, 0.78)),
        ))
        .with_children(|parent| {
            parent.spawn((
                HudText,
                Text::new("Linkpoint Worlds — Loading..."),
                TextFont {
                    font_size: 14.0,
                    ..default()
                },
                TextColor(Color::srgb(0.92, 0.96, 1.0)),
            ));
        });

    // Compact bottom-left chat HUD and input bar.
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                bottom: Val::Px(12.0),
                left: Val::Px(12.0),
                padding: UiRect::all(Val::Px(10.0)),
                max_width: Val::Px(540.0),
                min_width: Val::Px(360.0),
                ..default()
            },
            BackgroundColor(Color::srgba(0.04, 0.06, 0.12, 0.80)),
        ))
        .with_children(|parent| {
            parent.spawn((
                ChatHudText,
                Text::new("Chat: Press [Enter] or [T] to type"),
                TextFont {
                    font_size: 13.0,
                    ..default()
                },
                TextColor(Color::srgb(0.90, 0.95, 1.0)),
            ));
        });

    // Toggleable top-right Peer Safety & Abuse Reporting overlay (`[U]` or `[F2]`).
    commands
        .spawn((
            SafetyOverlayRoot,
            Node {
                position_type: PositionType::Absolute,
                top: Val::Px(12.0),
                right: Val::Px(12.0),
                padding: UiRect::all(Val::Px(12.0)),
                max_width: Val::Px(460.0),
                min_width: Val::Px(340.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(8.0),
                ..default()
            },
            BackgroundColor(Color::srgba(0.05, 0.07, 0.15, 0.92)),
            Visibility::Hidden,
        ))
        .with_children(|parent| {
            parent.spawn((
                SafetyOverlayText,
                Text::new("Peer Safety & Reporting ([U] to close)"),
                TextFont {
                    font_size: 13.0,
                    ..default()
                },
                TextColor(Color::srgb(0.93, 0.96, 1.0)),
            ));

            parent
                .spawn(Node {
                    flex_direction: FlexDirection::Row,
                    flex_wrap: FlexWrap::Wrap,
                    column_gap: Val::Px(6.0),
                    row_gap: Val::Px(6.0),
                    ..default()
                })
                .with_children(|row| {
                    let buttons = [
                        ("Prev [[]", SafetyAction::PrevPeer),
                        ("Next []]", SafetyAction::NextPeer),
                        ("Mute [K]", SafetyAction::ToggleMute),
                        ("Block [L]", SafetyAction::ToggleBlock),
                        ("Avatar [O]", SafetyAction::CycleOverride),
                        ("Report Peer [J]", SafetyAction::ReportPeer),
                        ("Report World [H]", SafetyAction::ReportWorld),
                        ("Category [Tab]", SafetyAction::CycleCategory),
                        ("Submit [Enter]", SafetyAction::SubmitReport),
                        ("Close [U]", SafetyAction::CloseOverlay),
                    ];
                    for (label, action) in buttons {
                        row.spawn((
                            Button,
                            SafetyActionButton(action),
                            Node {
                                padding: UiRect::axes(Val::Px(8.0), Val::Px(4.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgba(0.16, 0.24, 0.42, 0.95)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                Text::new(label),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::srgb(0.95, 0.98, 1.0)),
                            ));
                        });
                    }
                });
        });
}

fn resolve_slot_endpoint_id(remote_avatars: &RemoteAvatars, peer_slot: u8) -> Option<EndpointId> {
    remote_avatars
        .peer_ids
        .get(&peer_slot)
        .and_then(|raw| parse_peer_endpoint_id(raw))
}

fn apply_network_event(
    event: NetEvent,
    crdt: &WorldCrdt,
    is_host_or_offline: bool,
    world_state: &mut WorldState,
    remote_avatars: &mut RemoteAvatars,
    chat_ui: &mut ChatUiState,
    safety: &PeerSafetyStore,
) {
    match event {
        NetEvent::LocalIdentity { peer_id } => {
            world_state.local_peer_id = Some(peer_id.clone());
            let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
            let _ = crdt.set_profile(
                &peer_id,
                &PeerProfile {
                    display_name: world_state.local_display_name.clone(),
                    avatar_manifest_hash: preset.manifest_hash.map(str::to_string),
                    capsule_color: preset.capsule_color,
                },
            );
        }
        NetEvent::Hosting { ticket } => {
            world_state.ticket = Some(ticket);
            world_state.status_line =
                "Hosting P2P session (ticket printed to terminal)".to_string();
        }
        NetEvent::ConnectedToHost { remote_id } => {
            let short = &remote_id[..remote_id.len().min(10)];
            remote_avatars.peer_ids.insert(0, remote_id.clone());
            world_state.status_line = format!("Connected to host {short}...");
            world_state.peer_count = world_state.peer_count.max(2);
            world_state.crdt_dirty = true;
            if chat_ui.dm_target_slot.is_none() {
                chat_ui.dm_target_slot = Some(0);
            }
        }
        NetEvent::PeerJoined {
            peer_slot,
            remote_id,
        } => {
            let short = &remote_id[..remote_id.len().min(10)];
            remote_avatars.peer_ids.insert(peer_slot, remote_id.clone());
            world_state.peer_count = (world_state.peer_count + 1).min(MAX_PEERS);
            world_state.status_line = format!("Peer #{peer_slot} ({short}...) joined");
            if chat_ui.dm_target_slot.is_none() {
                chat_ui.dm_target_slot = Some(peer_slot);
            }
        }
        NetEvent::PeerLeft { peer_slot } => {
            world_state.peer_count = world_state.peer_count.saturating_sub(1).max(1);
            remote_avatars.targets.remove(&peer_slot);
            remote_avatars.peer_ids.remove(&peer_slot);
            remote_avatars.social.remove(&peer_slot);
            chat_ui.typing_peers.remove(&peer_slot);
            if chat_ui.dm_target_slot == Some(peer_slot) {
                chat_ui.dm_target_slot = remote_avatars.targets.keys().next().copied();
            }
            world_state.status_line = format!("Peer #{peer_slot} disconnected");
        }
        NetEvent::CrdtUpdated => {
            if let Some((seed, radius)) = crdt.world_params() {
                world_state.params = PlanetParams { seed, radius };
            }
            world_state.crdt_dirty = true;
            if is_host_or_offline {
                world_state.mark_autosave_dirty();
            }
        }
        NetEvent::CheckpointRestored => {
            world_state.selected_prop = None;
            world_state.crdt_dirty = true;
            world_state.status_line = "World restored by host checkpoint".to_string();
        }
        NetEvent::RemoteAvatar {
            peer_slot,
            packet,
            flags: avatar_flags,
        } => {
            let peer_ep = resolve_slot_endpoint_id(remote_avatars, peer_slot);
            if peer_ep
                .is_some_and(|ep| safety.resolve_avatar_render_mode(ep) == AvatarRenderMode::Hidden)
            {
                remote_avatars.targets.remove(&peer_slot);
                chat_ui.typing_peers.remove(&peer_slot);
                return;
            }
            let pos = Vec3::from_array(packet.pos);
            let rot = Quat::from_array(packet.rot).normalize();
            if pos.is_finite() && rot.is_finite() {
                remote_avatars.targets.insert(peer_slot, (pos, rot));
            }
            let suppressed = peer_ep.is_some_and(|ep| safety.is_chat_or_voice_suppressed(ep));
            if !suppressed && (avatar_flags & flags::TYPING) != 0 {
                chat_ui.typing_peers.insert(peer_slot);
            } else {
                chat_ui.typing_peers.remove(&peer_slot);
            }
        }
        NetEvent::ChatReceived(msg) => {
            let sender_ep = parse_peer_endpoint_id(&msg.sender_id)
                .or_else(|| resolve_slot_endpoint_id(remote_avatars, msg.sender_slot));
            if sender_ep.is_some_and(|ep| safety.is_chat_or_voice_suppressed(ep)) {
                return;
            }
            chat_ui.push_message(msg);
        }
        NetEvent::RemoteEmote { peer_slot, packet } => {
            let peer_ep = resolve_slot_endpoint_id(remote_avatars, peer_slot);
            if peer_ep.is_some_and(|ep| safety.is_blocked(ep)) {
                remote_avatars.social.remove(&peer_slot);
                return;
            }
            let suppressed = peer_ep.is_some_and(|ep| safety.is_chat_or_voice_suppressed(ep));
            let entry = remote_avatars.social.entry(peer_slot).or_default();
            entry.voice_active = if suppressed {
                false
            } else {
                packet.is_voice_active()
            };
            let emote = packet.emote();
            if emote != EmoteKind::None {
                entry.emote = emote;
                entry.emote_timer = EMOTE_DURATION_SECS;
            }
        }
        NetEvent::Error(msg) => {
            world_state.status_line = format!("Network error: {msg}");
        }
    }
}

fn poll_network_events(
    net: Res<NetResource>,
    safety: Res<PeerSafetyResource>,
    mut world_state: ResMut<WorldState>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut chat_ui: ResMut<ChatUiState>,
) {
    let is_host_or_offline = net.0.is_host_or_offline();
    for event in net.0.drain_events() {
        apply_network_event(
            event,
            &net.0.crdt,
            is_host_or_offline,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety.store,
        );
    }
}

fn chat_input_system(
    keys: Res<ButtonInput<KeyCode>>,
    mut key_events: EventReader<KeyboardInput>,
    net: Res<NetResource>,
    (remote_avatars, safety_ui): (Res<RemoteAvatars>, Res<SafetyOverlayState>),
    mut chat_ui: ResMut<ChatUiState>,
) {
    if safety_ui.report_mode {
        return;
    }
    if !chat_ui.input_active {
        // Drain stale key events while chat is unfocused.
        key_events.clear();
        if keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::KeyT) {
            chat_ui.input_active = true;
        }
        return;
    }

    if keys.just_pressed(KeyCode::Escape) {
        chat_ui.input_buffer.clear();
        chat_ui.input_active = false;
        key_events.clear();
        return;
    }

    if keys.just_pressed(KeyCode::Tab) {
        chat_ui.channel = chat_ui.channel.next();
        if chat_ui.channel == ChatChannel::DirectMessage && chat_ui.dm_target_slot.is_none() {
            chat_ui.dm_target_slot = remote_avatars.targets.keys().next().copied().or(Some(0));
        }
    }

    if keys.just_pressed(KeyCode::Enter) {
        let body = std::mem::take(&mut chat_ui.input_buffer);
        if !body.trim().is_empty() {
            let recipient = if chat_ui.channel == ChatChannel::DirectMessage {
                chat_ui.dm_target_slot.or(Some(0))
            } else {
                None
            };
            net.0.send_chat(chat_ui.channel, recipient, body);
        }
        chat_ui.input_active = false;
        key_events.clear();
        return;
    }

    for ev in key_events.read() {
        if ev.state != ButtonState::Pressed {
            continue;
        }
        match &ev.logical_key {
            Key::Backspace => {
                chat_ui.input_buffer.pop();
            }
            Key::Space => {
                if chat_ui.input_buffer.len() < MAX_CHAT_BODY_BYTES {
                    chat_ui.input_buffer.push(' ');
                }
            }
            Key::Character(s) => {
                for ch in s.chars() {
                    if !ch.is_control()
                        && chat_ui.input_buffer.len() + ch.len_utf8() <= MAX_CHAT_BODY_BYTES
                    {
                        chat_ui.input_buffer.push(ch);
                    }
                }
            }
            _ => {}
        }
    }
}

fn execute_safety_action(
    action: SafetyAction,
    net: &NetHandle,
    safety: &PeerSafetyResource,
    world_state: &mut WorldState,
    remote_avatars: &mut RemoteAvatars,
    chat_ui: &mut ChatUiState,
    safety_ui: &mut SafetyOverlayState,
) {
    safety_ui.sync_selected_slot(remote_avatars);
    match action {
        SafetyAction::CloseOverlay => {
            safety_ui.open = false;
            safety_ui.report_mode = false;
            safety_ui.report_notes.clear();
        }
        SafetyAction::PrevPeer => {
            safety_ui.step_selection(remote_avatars, -1);
        }
        SafetyAction::NextPeer => {
            safety_ui.step_selection(remote_avatars, 1);
        }
        SafetyAction::ToggleMute => {
            let Some(slot) = safety_ui.selected_slot else {
                safety_ui.feedback = Some("No connected peer selected to mute.".to_string());
                return;
            };
            let Some(peer_ep) = resolve_slot_endpoint_id(remote_avatars, slot) else {
                safety_ui.feedback = Some(format!("Peer #{slot} has no valid Ed25519 key."));
                return;
            };
            match toggle_peer_mute(&safety.store, peer_ep, &safety.vault_path) {
                Ok(muted) => {
                    if muted {
                        if let Some(social) = remote_avatars.social.get_mut(&slot) {
                            social.voice_active = false;
                        }
                        chat_ui.typing_peers.remove(&slot);
                    }
                    let msg = if muted {
                        format!("Muted Peer #{slot} (saved to federated safety vault)")
                    } else {
                        format!("Unmuted Peer #{slot} (saved to federated safety vault)")
                    };
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
                Err(err) => {
                    let msg = format!("Mute update failed: {err}");
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
            }
        }
        SafetyAction::ToggleBlock => {
            let Some(slot) = safety_ui.selected_slot else {
                safety_ui.feedback = Some("No connected peer selected to block.".to_string());
                return;
            };
            let Some(peer_ep) = resolve_slot_endpoint_id(remote_avatars, slot) else {
                safety_ui.feedback = Some(format!("Peer #{slot} has no valid Ed25519 key."));
                return;
            };
            match toggle_peer_block(
                &safety.store,
                safety.local_endpoint_id,
                peer_ep,
                &safety.vault_path,
            ) {
                Ok(blocked) => {
                    if blocked {
                        remote_avatars.targets.remove(&slot);
                        remote_avatars.social.remove(&slot);
                        chat_ui.typing_peers.remove(&slot);
                    }
                    let msg = if blocked {
                        format!("Blocked Peer #{slot} (avatar hidden & saved to vault)")
                    } else {
                        format!("Unblocked Peer #{slot} (saved to federated safety vault)")
                    };
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
                Err(err) => {
                    let msg = format!("Block update failed: {err}");
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
            }
        }
        SafetyAction::CycleOverride => {
            let Some(slot) = safety_ui.selected_slot else {
                safety_ui.feedback = Some("No connected peer selected.".to_string());
                return;
            };
            let Some(peer_ep) = resolve_slot_endpoint_id(remote_avatars, slot) else {
                safety_ui.feedback = Some(format!("Peer #{slot} has no valid Ed25519 key."));
                return;
            };
            match cycle_peer_avatar_override(&safety.store, peer_ep, &safety.vault_path) {
                Ok(ov) => {
                    let msg = format!(
                        "Peer #{slot} avatar override: {} (saved)",
                        avatar_override_label(ov)
                    );
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
                Err(err) => {
                    let msg = format!("Avatar override failed: {err}");
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
            }
        }
        SafetyAction::ReportPeer => {
            if safety_ui.selected_slot.is_none() {
                safety_ui.feedback =
                    Some("No connected peer selected; use Report World [H] instead.".to_string());
                return;
            }
            safety_ui.report_mode = true;
            safety_ui.report_target_type = ReportTargetType::Peer;
            safety_ui.report_notes.clear();
            safety_ui.feedback =
                Some("Type optional notes, [Tab] category, [Enter] to submit report.".to_string());
        }
        SafetyAction::ReportWorld => {
            safety_ui.report_mode = true;
            safety_ui.report_target_type = ReportTargetType::World;
            safety_ui.report_notes.clear();
            safety_ui.feedback =
                Some("Reporting active world: [Tab] category, [Enter] to submit.".to_string());
        }
        SafetyAction::CycleCategory => {
            safety_ui.report_category_idx =
                (safety_ui.report_category_idx + 1) % REPORT_CATEGORIES.len();
        }
        SafetyAction::SubmitReport => {
            if !safety_ui.report_mode {
                safety_ui.feedback =
                    Some("Select Report Peer [J] or Report World [H] first.".to_string());
                return;
            }
            let target_id = match safety_ui.report_target_type {
                ReportTargetType::Peer => {
                    let Some(slot) = safety_ui.selected_slot else {
                        safety_ui.feedback = Some("No peer selected for abuse report.".to_string());
                        return;
                    };
                    let Some(ep) = resolve_slot_endpoint_id(remote_avatars, slot) else {
                        safety_ui.feedback =
                            Some(format!("Peer #{slot} has no valid Ed25519 key."));
                        return;
                    };
                    format_ed25519_key(ep)
                }
                ReportTargetType::World => {
                    format!(
                        "world:seed-{}:radius-{:.1}",
                        world_state.params.seed, world_state.params.radius
                    )
                }
            };
            let Some(endpoint_url) = safety
                .report_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                let msg = NO_REPORT_ENDPOINT_ERROR.to_string();
                safety_ui.feedback = Some(msg.clone());
                world_state.status_line = msg;
                return;
            };
            let secret = net.local_secret_key();
            let category = safety_ui.selected_category();
            let notes = std::mem::take(&mut safety_ui.report_notes);
            match build_and_verify_abuse_report(
                &secret,
                safety_ui.report_target_type,
                &target_id,
                category,
                &notes,
                now_utc_ms(),
            ) {
                Ok(report) => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    safety_ui.report_result_rx = Some(Mutex::new(rx));
                    safety_ui.report_mode = false;
                    let pending_msg = format!(
                        "Sending signed {} report for {}...",
                        report_category_label(category),
                        target_id
                    );
                    safety_ui.feedback = Some(pending_msg.clone());
                    world_state.status_line = pending_msg;
                    let _ = std::thread::Builder::new()
                        .name("abuse-report-delivery".into())
                        .spawn(move || {
                            let res = match tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                            {
                                Ok(rt) => rt.block_on(deliver_signed_report(
                                    Some(&endpoint_url),
                                    &report,
                                    Duration::from_secs(10),
                                )),
                                Err(err) => Err(anyhow::anyhow!("runtime init failed: {err}")),
                            };
                            let msg = match res {
                                Ok(code) => {
                                    Ok(format!("Signed abuse report delivered (HTTP {code})."))
                                }
                                Err(err) => Err(format!("Abuse report delivery failed: {err}")),
                            };
                            let _ = tx.send(msg);
                        });
                }
                Err(err) => {
                    let msg = format!("Could not sign abuse report: {err}");
                    safety_ui.feedback = Some(msg.clone());
                    world_state.status_line = msg;
                }
            }
        }
    }
}

fn safety_overlay_input_system(
    keys: Res<ButtonInput<KeyCode>>,
    mut key_events: EventReader<KeyboardInput>,
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    (mut world_state, mut remote_avatars): (ResMut<WorldState>, ResMut<RemoteAvatars>),
    (mut chat_ui, mut safety_ui): (ResMut<ChatUiState>, ResMut<SafetyOverlayState>),
) {
    // Poll background abuse report delivery completion.
    let completed = safety_ui
        .report_result_rx
        .as_ref()
        .and_then(|rx| rx.lock().ok().and_then(|g| g.try_recv().ok()));
    if let Some(outcome) = completed {
        safety_ui.report_result_rx = None;
        let msg = match outcome {
            Ok(ok_msg) => ok_msg,
            Err(err_msg) => err_msg,
        };
        safety_ui.feedback = Some(msg.clone());
        world_state.status_line = msg;
    }

    if chat_ui.input_active {
        key_events.clear();
        return;
    }

    if !safety_ui.report_mode
        && (keys.just_pressed(KeyCode::KeyU) || keys.just_pressed(KeyCode::F2))
    {
        safety_ui.open = !safety_ui.open;
        if safety_ui.open {
            safety_ui.sync_selected_slot(&remote_avatars);
        }
        key_events.clear();
        return;
    }

    if !safety_ui.open {
        key_events.clear();
        return;
    }

    if safety_ui.report_mode {
        if keys.just_pressed(KeyCode::Escape) {
            safety_ui.report_mode = false;
            safety_ui.report_notes.clear();
            safety_ui.feedback = Some("Abuse report canceled.".to_string());
            key_events.clear();
            return;
        }
        if keys.just_pressed(KeyCode::Tab) {
            execute_safety_action(
                SafetyAction::CycleCategory,
                &net.0,
                &safety,
                &mut world_state,
                &mut remote_avatars,
                &mut chat_ui,
                &mut safety_ui,
            );
            key_events.clear();
            return;
        }
        if keys.just_pressed(KeyCode::F3) {
            safety_ui.report_target_type = match safety_ui.report_target_type {
                ReportTargetType::Peer => ReportTargetType::World,
                ReportTargetType::World => ReportTargetType::Peer,
            };
            key_events.clear();
            return;
        }
        if keys.just_pressed(KeyCode::Enter) {
            execute_safety_action(
                SafetyAction::SubmitReport,
                &net.0,
                &safety,
                &mut world_state,
                &mut remote_avatars,
                &mut chat_ui,
                &mut safety_ui,
            );
            key_events.clear();
            return;
        }
        for ev in key_events.read() {
            if ev.state != ButtonState::Pressed {
                continue;
            }
            match &ev.logical_key {
                Key::Backspace => {
                    safety_ui.report_notes.pop();
                }
                Key::Space => {
                    if safety_ui.report_notes.len() < 240 {
                        safety_ui.report_notes.push(' ');
                    }
                }
                Key::Character(s) => {
                    for ch in s.chars() {
                        if !ch.is_control() && safety_ui.report_notes.len() + ch.len_utf8() <= 240 {
                            safety_ui.report_notes.push(ch);
                        }
                    }
                }
                _ => {}
            }
        }
        return;
    }

    key_events.clear();
    let action = if keys.just_pressed(KeyCode::Escape) {
        Some(SafetyAction::CloseOverlay)
    } else if keys.just_pressed(KeyCode::BracketLeft) {
        Some(SafetyAction::PrevPeer)
    } else if keys.just_pressed(KeyCode::BracketRight) {
        Some(SafetyAction::NextPeer)
    } else if keys.just_pressed(KeyCode::KeyK) {
        Some(SafetyAction::ToggleMute)
    } else if keys.just_pressed(KeyCode::KeyL) {
        Some(SafetyAction::ToggleBlock)
    } else if keys.just_pressed(KeyCode::KeyO) {
        Some(SafetyAction::CycleOverride)
    } else if keys.just_pressed(KeyCode::KeyJ) {
        Some(SafetyAction::ReportPeer)
    } else if keys.just_pressed(KeyCode::KeyH) {
        Some(SafetyAction::ReportWorld)
    } else {
        None
    };

    if let Some(act) = action {
        execute_safety_action(
            act,
            &net.0,
            &safety,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &mut safety_ui,
        );
    }
}

fn safety_overlay_button_system(
    mut interactions: Query<
        (&Interaction, &SafetyActionButton, &mut BackgroundColor),
        Changed<Interaction>,
    >,
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    (mut world_state, mut remote_avatars): (ResMut<WorldState>, ResMut<RemoteAvatars>),
    (mut chat_ui, mut safety_ui): (ResMut<ChatUiState>, ResMut<SafetyOverlayState>),
) {
    for (interaction, btn, mut bg) in &mut interactions {
        match *interaction {
            Interaction::Pressed => {
                bg.0 = Color::srgba(0.28, 0.45, 0.78, 0.98);
                if safety_ui.open {
                    execute_safety_action(
                        btn.0,
                        &net.0,
                        &safety,
                        &mut world_state,
                        &mut remote_avatars,
                        &mut chat_ui,
                        &mut safety_ui,
                    );
                }
            }
            Interaction::Hovered => {
                bg.0 = Color::srgba(0.22, 0.34, 0.58, 0.98);
            }
            Interaction::None => {
                bg.0 = Color::srgba(0.16, 0.24, 0.42, 0.95);
            }
        }
    }
}

fn update_safety_overlay_system(
    (net, safety, world_state, remote_avatars): (
        Res<NetResource>,
        Res<PeerSafetyResource>,
        Res<WorldState>,
        Res<RemoteAvatars>,
    ),
    mut safety_ui: ResMut<SafetyOverlayState>,
    mut root_q: Query<&mut Visibility, With<SafetyOverlayRoot>>,
    mut text_q: Query<&mut Text, With<SafetyOverlayText>>,
) {
    let Ok(mut root_vis) = root_q.get_single_mut() else {
        return;
    };
    if !safety_ui.open {
        *root_vis = Visibility::Hidden;
        return;
    }
    *root_vis = Visibility::Visible;
    safety_ui.sync_selected_slot(&remote_avatars);

    let Ok(mut text) = text_q.get_single_mut() else {
        return;
    };

    let mut lines = Vec::new();
    let safe_str = if safety.store.is_safe_mode() {
        "ON"
    } else {
        "OFF"
    };
    lines.push(format!(
        "Peer Safety & Reporting  |  Safe Mode [V]: {safe_str}"
    ));

    let mut slots: Vec<u8> = remote_avatars.peer_ids.keys().copied().collect();
    slots.sort_unstable();
    if slots.is_empty() {
        lines.push("Connected peers: (none)".to_string());
    } else {
        lines.push(format!("Connected peers ({}):", slots.len()));
        for slot in slots {
            let cursor = if safety_ui.selected_slot == Some(slot) {
                ">"
            } else {
                " "
            };
            let raw_id = remote_avatars
                .peer_ids
                .get(&slot)
                .map(String::as_str)
                .unwrap_or("");
            let display_name = net
                .0
                .crdt
                .get_profile(raw_id)
                .filter(|p| !p.display_name.trim().is_empty())
                .map(|p| p.display_name)
                .unwrap_or_else(|| format!("Peer #{slot}"));
            let status_tags = if let Some(ep) = parse_peer_endpoint_id(raw_id) {
                let muted = if safety.store.is_muted(ep) {
                    " MUTED"
                } else {
                    ""
                };
                let blocked = if safety.store.is_blocked(ep) {
                    " BLOCKED"
                } else {
                    ""
                };
                let ov = avatar_override_label(safety.store.avatar_override(ep));
                let mode = render_mode_label(safety.store.resolve_avatar_render_mode(ep));
                let short_key = format_ed25519_key(ep);
                let preview = &short_key[..short_key.len().min(18)];
                format!("{preview}...{muted}{blocked} | Ov:{ov} -> {mode}")
            } else {
                "invalid key".to_string()
            };
            lines.push(format!("{cursor} #{slot} {display_name} [{status_tags}]"));
        }
    }

    if safety_ui.report_mode {
        let target_desc = match safety_ui.report_target_type {
            ReportTargetType::Peer => safety_ui
                .selected_slot
                .map(|s| format!("Peer #{s}"))
                .unwrap_or_else(|| "None".to_string()),
            ReportTargetType::World => format!(
                "World (seed={}, r={:.1}m)",
                world_state.params.seed, world_state.params.radius
            ),
        };
        let cat = report_category_label(safety_ui.selected_category());
        lines.push(format!(
            "REPORT [F3 Target: {target_desc}] [Tab Category: {cat}]"
        ));
        lines.push(format!("Notes: {}_", safety_ui.report_notes));
        lines.push("Press [Enter] to sign & send, [Esc] to cancel.".to_string());
    } else {
        lines.push(
            "Keys: [[]/[]] Peer | [K] Mute | [L] Block | [O] Avatar | [J] Report Peer | [H] Report World"
                .to_string(),
        );
    }

    if let Some(fb) = &safety_ui.feedback {
        lines.push(format!("Status: {fb}"));
    }

    text.0 = lines.join("\n");
}

fn rebuild_planet_if_needed(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut world_state: ResMut<WorldState>,
    existing_planets: Query<Entity, With<PlanetMarker>>,
    mut player_q: Query<&mut Transform, With<LocalPlayer>>,
) {
    if world_state.planet_built_for == Some(world_state.params) {
        return;
    }

    for entity in &existing_planets {
        commands.entity(entity).despawn_recursive();
    }

    let params = world_state.params;
    let (mesh, collider) =
        build_planet_mesh_and_collider(params.seed, params.radius, DEFAULT_SUBDIVISIONS);

    commands.spawn((
        PlanetMarker,
        Mesh3d(meshes.add(mesh)),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::WHITE,
            perceptual_roughness: 0.85,
            metallic: 0.05,
            ..default()
        })),
        Transform::IDENTITY,
        RigidBody::Fixed,
        collider,
    ));

    // Ensure player is safely above the newly generated planet surface.
    if let Ok(mut tf) = player_q.get_single_mut() {
        let dir = tf.translation.normalize_or(Vec3::Z);
        let min_r = surface_radius_at(dir, params.seed, params.radius) + 2.0;
        if tf.translation.length() < min_r {
            tf.translation = dir * min_r;
        }
    }

    world_state.planet_built_for = Some(params);
    if world_state.status_line == "Initializing..." {
        world_state.status_line = format!(
            "Planet ready (seed={}, radius={:.1}m)",
            params.seed, params.radius
        );
    }
}

fn player_controller_system(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut mouse_motion: EventReader<MouseMotion>,
    (world_state, chat_ui, safety_ui): (Res<WorldState>, Res<ChatUiState>, Res<SafetyOverlayState>),
    mut player_q: Query<(&mut LocalPlayer, &mut Transform, &mut Velocity)>,
    mut camera_q: Query<&mut Transform, (With<OrbitCamera>, Without<LocalPlayer>)>,
) {
    let Ok((mut player, mut player_tf, mut velocity)) = player_q.get_single_mut() else {
        return;
    };

    let text_input_active = chat_ui.input_active || safety_ui.report_mode;
    let dt = time.delta_secs().min(0.05);
    let mut move_input = Vec2::ZERO;
    if !text_input_active {
        if keys.pressed(KeyCode::KeyW) || keys.pressed(KeyCode::ArrowUp) {
            move_input.y += 1.0;
        }
        if keys.pressed(KeyCode::KeyS) || keys.pressed(KeyCode::ArrowDown) {
            move_input.y -= 1.0;
        }
        if keys.pressed(KeyCode::KeyD) || keys.pressed(KeyCode::ArrowRight) {
            move_input.x += 1.0;
        }
        if keys.pressed(KeyCode::KeyA) || keys.pressed(KeyCode::ArrowLeft) {
            move_input.x -= 1.0;
        }
    }

    let mut look_delta = Vec2::ZERO;
    let mut raw_mouse = Vec2::ZERO;
    for ev in mouse_motion.read() {
        raw_mouse += ev.delta;
    }
    if mouse_buttons.pressed(MouseButton::Right) {
        look_delta = raw_mouse * 0.005;
    }
    // Keyboard camera orbit fallback for trackpads/testing.
    if !text_input_active {
        if keys.pressed(KeyCode::KeyQ) {
            look_delta.x -= 1.8 * dt;
        }
        if keys.pressed(KeyCode::KeyE) {
            look_delta.x += 1.8 * dt;
        }
        if keys.pressed(KeyCode::KeyR) {
            look_delta.y -= 1.2 * dt;
        }
        if keys.pressed(KeyCode::KeyF) {
            look_delta.y += 1.2 * dt;
        }
    }

    let dir = player_tf.translation.normalize_or(Vec3::Y);
    let ground_r = surface_radius_at(dir, world_state.params.seed, world_state.params.radius);
    let is_grounded = player_tf.translation.length() <= ground_r + 1.35;
    let jump_pressed = !text_input_active && keys.just_pressed(KeyCode::Space);

    let (new_vel, cam_pos, cam_rot) = player.controller.compute_step_velocity(StepInput {
        planet_center: Vec3::ZERO,
        current_pos: player_tf.translation,
        current_vel: velocity.linvel,
        move_input,
        look_delta,
        jump_pressed,
        is_grounded,
        dt,
    });

    velocity.linvel = new_vel;
    player_tf.rotation = player.controller.orientation;

    if let Ok(mut cam_tf) = camera_q.get_single_mut() {
        cam_tf.translation = cam_pos;
        cam_tf.rotation = cam_rot;
    }
}

/// Handles quick-action emote hotkeys (`4..9`), avatar preset switching (`C`),
/// Safe Mode toggle (`V`), and `VOICE_ACTIVE` speaking indicator toggle (`P`).
fn emote_and_avatar_input_system(
    keys: Res<ButtonInput<KeyCode>>,
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    (chat_ui, safety_ui): (Res<ChatUiState>, Res<SafetyOverlayState>),
    mut world_state: ResMut<WorldState>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    local_visual_q: Query<&MeshMaterial3d<StandardMaterial>, With<LocalAvatarVisual>>,
) {
    if chat_ui.input_active || safety_ui.report_mode {
        return;
    }
    let triggered_emote = if keys.just_pressed(KeyCode::Digit4) {
        Some(EmoteKind::Wave)
    } else if keys.just_pressed(KeyCode::Digit5) {
        Some(EmoteKind::Nod)
    } else if keys.just_pressed(KeyCode::Digit6) {
        Some(EmoteKind::Cheer)
    } else if keys.just_pressed(KeyCode::Digit7) {
        Some(EmoteKind::Clap)
    } else if keys.just_pressed(KeyCode::Digit8) {
        Some(EmoteKind::Sit)
    } else if keys.just_pressed(KeyCode::Digit9) {
        Some(EmoteKind::Shrug)
    } else {
        None
    };

    if let Some(emote) = triggered_emote {
        world_state.local_emote = emote;
        world_state.local_emote_timer = EMOTE_DURATION_SECS;
        let flags = if world_state.local_voice_active {
            EMOTE_FLAG_VOICE_ACTIVE
        } else {
            0
        };
        let tick = world_state.emote_tick;
        world_state.emote_tick = world_state.emote_tick.wrapping_add(1);
        net.0
            .publish_local_emote(EmotePacket::new(emote, 1, flags, tick));
        world_state.status_line = format!("Emote: {}", emote.label());
    }

    if keys.just_pressed(KeyCode::KeyP) {
        world_state.local_voice_active = !world_state.local_voice_active;
        let flags = if world_state.local_voice_active {
            EMOTE_FLAG_VOICE_ACTIVE
        } else {
            0
        };
        let tick = world_state.emote_tick;
        world_state.emote_tick = world_state.emote_tick.wrapping_add(1);
        net.0.publish_local_emote(EmotePacket::new(
            EmoteKind::None,
            u8::from(world_state.local_voice_active) * 4,
            flags,
            tick,
        ));
        world_state.status_line = if world_state.local_voice_active {
            "Voice active indicator: ON".to_string()
        } else {
            "Voice active indicator: OFF".to_string()
        };
    }

    let mut avatar_changed = false;
    if keys.just_pressed(KeyCode::KeyC) {
        world_state.avatar_preset_idx = (world_state.avatar_preset_idx + 1) % AVATAR_PRESETS.len();
        avatar_changed = true;
    }
    if keys.just_pressed(KeyCode::KeyV) {
        match toggle_safe_mode(&safety.store, &safety.vault_path) {
            Ok(enabled) => {
                world_state.safe_mode = enabled;
            }
            Err(err) => {
                let enabled = !safety.store.is_safe_mode();
                safety.store.set_safe_mode(enabled);
                world_state.safe_mode = enabled;
                eprintln!("[SAFETY] failed persisting safe mode: {err:#}");
            }
        }
        avatar_changed = true;
    }

    if avatar_changed {
        let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
        let custom_rig = preset_uses_custom_rig(
            &preset,
            world_state.max_lod0_triangles,
            world_state.safe_mode,
            true,
        );
        if let Some(peer_id) = world_state.local_peer_id.as_deref() {
            let _ = net.0.crdt.set_profile(
                peer_id,
                &PeerProfile {
                    display_name: world_state.local_display_name.clone(),
                    avatar_manifest_hash: preset.manifest_hash.map(str::to_string),
                    capsule_color: preset.capsule_color,
                },
            );
        }
        if let Ok(mat_handle) = local_visual_q.get_single() {
            if let Some(mat) = materials.get_mut(&mat_handle.0) {
                let c = preset.capsule_color;
                mat.base_color = Color::srgba(c[0], c[1], c[2], c[3]);
                mat.metallic = if custom_rig { 0.35 } else { 0.0 };
            }
        }
        world_state.status_line = if custom_rig {
            format!("Avatar: {} (custom rig active)", preset.label)
        } else if world_state.safe_mode {
            format!(
                "Safe Mode ON — rendering capsule_fallback ({})",
                preset.label
            )
        } else if preset.lod0_triangles > world_state.max_lod0_triangles {
            format!(
                "Avatar {} ({} tris > {} budget) -> capsule_fallback",
                preset.label, preset.lod0_triangles, world_state.max_lod0_triangles
            )
        } else {
            format!("Avatar: {} (capsule_fallback)", preset.label)
        };
    }
}

/// Computes the surface-aligned placement transform directly in front of the player.
fn compute_placement_transform(player_tf: &Transform, params: PlanetParams) -> (Vec3, Quat) {
    let forward = player_tf.rotation * Vec3::NEG_Z;
    let target_approx = player_tf.translation + forward * 3.5;
    let dir = target_approx.normalize_or(Vec3::Y);
    let surface_r = surface_radius_at(dir, params.seed, params.radius);
    let pos = dir * (surface_r + 0.55);
    let align = Quat::from_rotation_arc(Vec3::Y, dir);
    let rot = (align * Quat::IDENTITY).normalize();
    (pos, rot)
}

fn placement_reticle_system(
    world_state: Res<WorldState>,
    player_q: Query<&Transform, With<LocalPlayer>>,
    mut reticle_q: Query<&mut Transform, (With<PlacementReticle>, Without<LocalPlayer>)>,
) {
    let (Ok(player_tf), Ok(mut reticle_tf)) = (player_q.get_single(), reticle_q.get_single_mut())
    else {
        return;
    };
    let (pos, rot) = compute_placement_transform(player_tf, world_state.params);
    reticle_tf.translation = pos;
    reticle_tf.rotation = rot;
}

fn prop_editing_system(
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    net: Res<NetResource>,
    (chat_ui, safety_ui): (Res<ChatUiState>, Res<SafetyOverlayState>),
    mut world_state: ResMut<WorldState>,
    player_q: Query<&Transform, With<LocalPlayer>>,
) {
    if chat_ui.input_active || safety_ui.report_mode {
        return;
    }
    if keys.just_pressed(KeyCode::Digit1) {
        world_state.selected_kind = PropKind::Cube;
    }
    if keys.just_pressed(KeyCode::Digit2) {
        world_state.selected_kind = PropKind::Sphere;
    }
    if keys.just_pressed(KeyCode::Digit3) {
        world_state.selected_kind = PropKind::Cylinder;
    }

    let Ok(player_tf) = player_q.get_single() else {
        return;
    };

    // Spawn a new primitive prop at the surface reticle.
    if keys.just_pressed(KeyCode::KeyB) || mouse_buttons.just_pressed(MouseButton::Left) {
        let (pos, rot) = compute_placement_transform(player_tf, world_state.params);
        let kind = world_state.selected_kind;
        match net.0.crdt.spawn_prop(
            kind,
            pos.to_array(),
            rot.to_array(),
            [1.0, 1.0, 1.0],
            kind.default_color(),
        ) {
            Ok(id) => {
                world_state.selected_prop = Some(id);
                world_state.crdt_dirty = true;
                world_state.mark_autosave_dirty();
                world_state.status_line = format!("Placed {}", kind.label());
            }
            Err(err) => {
                world_state.status_line = format!("Spawn failed: {err}");
            }
        }
    }

    // Select nearest prop to player (`Tab` or `N`).
    if keys.just_pressed(KeyCode::Tab) || keys.just_pressed(KeyCode::KeyN) {
        let props = net.0.crdt.list_props();
        let nearest = props.iter().min_by(|a, b| {
            let da = Vec3::from_array(a.pos).distance_squared(player_tf.translation);
            let db = Vec3::from_array(b.pos).distance_squared(player_tf.translation);
            da.total_cmp(&db)
        });
        world_state.selected_prop = nearest.map(|p| p.id);
        world_state.crdt_dirty = true;
        if nearest.is_some() {
            world_state.status_line = "Selected nearest prop".to_string();
        }
    }

    // Move selected prop to current reticle (`M` or `G`).
    if keys.just_pressed(KeyCode::KeyM) || keys.just_pressed(KeyCode::KeyG) {
        if let Some(id) = world_state.selected_prop {
            let (pos, rot) = compute_placement_transform(player_tf, world_state.params);
            if net
                .0
                .crdt
                .move_prop(id, pos.to_array(), rot.to_array())
                .is_ok()
            {
                world_state.crdt_dirty = true;
                world_state.mark_autosave_dirty();
                world_state.status_line = "Moved selected prop".to_string();
            }
        }
    }

    // Delete selected prop (`X`, `Delete`, or `Backspace`).
    if keys.just_pressed(KeyCode::KeyX)
        || keys.just_pressed(KeyCode::Delete)
        || keys.just_pressed(KeyCode::Backspace)
    {
        if let Some(id) = world_state.selected_prop.take() {
            if net.0.crdt.delete_prop(id).is_ok() {
                world_state.crdt_dirty = true;
                world_state.mark_autosave_dirty();
                world_state.status_line = "Deleted selected prop".to_string();
            }
        }
    }

    // Host/Offline-only hotkey: F5 saves a manual checkpoint snapshot.
    if keys.just_pressed(KeyCode::F5) {
        if !net.0.is_host_or_offline() {
            world_state.status_line = "Host-only: cannot save checkpoint".to_string();
        } else {
            match net.0.save_checkpoint(None, false) {
                Ok(meta) => {
                    world_state.status_line = format!(
                        "Saved checkpoint '{}' ({} B)",
                        meta.name, meta.snapshot_bytes_len
                    );
                }
                Err(err) => {
                    world_state.status_line = format!("Checkpoint save failed: {err}");
                }
            }
        }
    }

    // Host/Offline-only hotkey: F9 rolls back to the previous saved checkpoint.
    if keys.just_pressed(KeyCode::F9) {
        if !net.0.is_host_or_offline() {
            world_state.status_line = "Host-only: cannot restore checkpoint".to_string();
        } else {
            match net.0.rollback_checkpoint() {
                Ok(name) => {
                    world_state.selected_prop = None;
                    if let Some((seed, radius)) = net.0.crdt.world_params() {
                        world_state.params = PlanetParams { seed, radius };
                    }
                    world_state.crdt_dirty = true;
                    world_state.autosave_pending = false;
                    world_state.status_line = format!("Restored checkpoint '{name}'");
                }
                Err(err) => {
                    world_state.status_line = format!("Checkpoint rollback failed: {err}");
                }
            }
        }
    }
}

fn autosave_and_exit_system(
    time: Res<Time>,
    net: Res<NetResource>,
    mut world_state: ResMut<WorldState>,
    mut exit_events: EventReader<AppExit>,
    mut close_events: EventReader<WindowCloseRequested>,
) {
    let exiting = !exit_events.is_empty() || !close_events.is_empty();
    exit_events.clear();
    close_events.clear();

    if exiting && world_state.autosave_enabled {
        world_state.autosave_pending = false;
        if let Err(err) = net.0.save_snapshot_now() {
            eprintln!("[PERSIST] exit snapshot flush failed: {err:#}");
        }
        return;
    }

    if world_state.autosave_enabled && world_state.autosave_pending {
        world_state.autosave_timer.tick(time.delta());
        if world_state.autosave_timer.just_finished() {
            world_state.autosave_pending = false;
            net.0.trigger_background_save();
        }
    }
}

fn sync_crdt_props_system(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    net: Res<NetResource>,
    mut world_state: ResMut<WorldState>,
    mut synced: ResMut<SyncedProps>,
    mut tf_q: Query<&mut Transform>,
) {
    if !world_state.crdt_dirty {
        return;
    }
    world_state.crdt_dirty = false;

    let props: Vec<SceneProp> = net.0.crdt.list_props();
    let active_ids: HashMap<TreeID, &SceneProp> = props.iter().map(|p| (p.id, p)).collect();

    // Despawn deleted props.
    let to_remove: Vec<TreeID> = synced
        .entities
        .keys()
        .copied()
        .filter(|id| !active_ids.contains_key(id))
        .collect();
    for id in to_remove {
        if let Some((entity, _)) = synced.entities.remove(&id) {
            commands.entity(entity).despawn_recursive();
        }
    }

    // Spawn new props or update transforms of existing ones.
    for prop in &props {
        let pos = Vec3::from_array(prop.pos);
        let rot = Quat::from_array(prop.rot).normalize();
        let scale = Vec3::from_array(prop.scale);
        let is_selected = world_state.selected_prop == Some(prop.id);

        if let Some(&(entity, _)) = synced.entities.get(&prop.id) {
            if let Ok(mut tf) = tf_q.get_mut(entity) {
                tf.translation = pos;
                tf.rotation = rot;
                tf.scale = if is_selected { scale * 1.12 } else { scale };
            }
        } else {
            let (mesh, collider) = match prop.kind {
                PropKind::Cube => (
                    meshes.add(Cuboid::new(1.0, 1.0, 1.0)),
                    Collider::cuboid(0.5, 0.5, 0.5),
                ),
                PropKind::Sphere => (meshes.add(Sphere::new(0.55)), Collider::ball(0.55)),
                PropKind::Cylinder => (
                    meshes.add(Cylinder::new(0.35, 1.4)),
                    Collider::cylinder(0.7, 0.35),
                ),
            };

            let base_color =
                Color::srgba(prop.color[0], prop.color[1], prop.color[2], prop.color[3]);
            let entity = commands
                .spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(materials.add(StandardMaterial {
                        base_color,
                        perceptual_roughness: 0.55,
                        ..default()
                    })),
                    Transform {
                        translation: pos,
                        rotation: rot,
                        scale,
                    },
                    RigidBody::Fixed,
                    collider,
                ))
                .id();
            synced.entities.insert(prop.id, (entity, prop.kind));
        }
    }
}

fn sync_remote_avatars_system(
    time: Res<Time>,
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    mut commands: Commands,
    (mut meshes, mut materials): (ResMut<Assets<Mesh>>, ResMut<Assets<StandardMaterial>>),
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut tf_q: Query<(&RemoteAvatarMarker, &mut Transform)>,
) {
    let dt = time.delta_secs().min(0.1);
    let lerp_factor = (dt * 12.0).clamp(0.0, 1.0);

    // Despawn avatars and floating nameplates for peers that disconnected or are blocked (`Hidden`).
    let stale_slots: Vec<u8> = remote_avatars
        .entities
        .keys()
        .copied()
        .filter(|slot| {
            let hidden = resolve_slot_endpoint_id(&remote_avatars, *slot).is_some_and(|ep| {
                safety.store.resolve_avatar_render_mode(ep) == AvatarRenderMode::Hidden
            });
            hidden || !remote_avatars.targets.contains_key(slot)
        })
        .collect();
    for slot in stale_slots {
        if let Some(entity) = remote_avatars.entities.remove(&slot) {
            commands.entity(entity).despawn_recursive();
        }
        if let Some((plate_entity, _)) = remote_avatars.nameplates.remove(&slot) {
            commands.entity(plate_entity).despawn_recursive();
        }
    }

    // Spawn avatars + floating nameplates for newly observed non-blocked peers.
    let to_spawn: Vec<(u8, Vec3, Quat)> = remote_avatars
        .targets
        .iter()
        .filter(|(slot, _)| {
            !remote_avatars.entities.contains_key(slot)
                && !resolve_slot_endpoint_id(&remote_avatars, **slot).is_some_and(|ep| {
                    safety.store.resolve_avatar_render_mode(ep) == AvatarRenderMode::Hidden
                })
        })
        .map(|(&slot, &(pos, rot))| (slot, pos, rot))
        .collect();

    for (peer_slot, target_pos, target_rot) in to_spawn {
        let profile = remote_avatars
            .peer_ids
            .get(&peer_slot)
            .and_then(|id| net.0.crdt.get_profile(id));
        let color = match &profile {
            Some(p) => Color::srgba(
                p.capsule_color[0],
                p.capsule_color[1],
                p.capsule_color[2],
                p.capsule_color[3],
            ),
            None => {
                let hue = ((peer_slot as f32) * 53.0) % 360.0;
                Color::hsl(hue, 0.78, 0.58)
            }
        };
        let display_name = profile
            .as_ref()
            .filter(|p| !p.display_name.trim().is_empty())
            .map(|p| p.display_name.clone())
            .unwrap_or_else(|| format!("Peer #{peer_slot}"));

        let entity = commands
            .spawn((
                RemoteAvatarMarker { peer_slot },
                Transform::from_translation(target_pos).with_rotation(target_rot),
                Visibility::default(),
            ))
            .with_children(|parent| {
                parent.spawn((
                    RemoteAvatarVisual { peer_slot },
                    Mesh3d(meshes.add(Capsule3d::new(0.35, 1.1))),
                    MeshMaterial3d(materials.add(StandardMaterial {
                        base_color: color,
                        perceptual_roughness: 0.4,
                        ..default()
                    })),
                ));
                parent.spawn((
                    VoiceHaloMarker { peer_slot },
                    Mesh3d(meshes.add(Torus::new(0.38, 0.45))),
                    MeshMaterial3d(materials.add(StandardMaterial {
                        base_color: Color::srgba(0.25, 1.0, 0.45, 0.9),
                        emissive: LinearRgba::new(0.2, 1.4, 0.45, 1.0),
                        ..default()
                    })),
                    Transform::from_xyz(0.0, 1.05, 0.0),
                    Visibility::Hidden,
                ));
            })
            .id();
        remote_avatars.entities.insert(peer_slot, entity);

        // Billboarded floating screen-space nameplate anchored to the peer's head.
        let mut text_entity = Entity::PLACEHOLDER;
        let plate_entity = commands
            .spawn((
                RemoteNameplate { peer_slot },
                Node {
                    position_type: PositionType::Absolute,
                    padding: UiRect::axes(Val::Px(8.0), Val::Px(3.0)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.04, 0.06, 0.12, 0.80)),
                Visibility::Hidden,
            ))
            .with_children(|parent| {
                text_entity = parent
                    .spawn((
                        RemoteNameplateText { peer_slot },
                        Text::new(display_name),
                        TextFont {
                            font_size: 13.0,
                            ..default()
                        },
                        TextColor(Color::srgb(0.95, 0.97, 1.0)),
                    ))
                    .id();
            })
            .id();
        remote_avatars
            .nameplates
            .insert(peer_slot, (plate_entity, text_entity));
    }

    // Smoothly interpolate existing remote avatars toward latest datagram transforms.
    for (marker, mut tf) in &mut tf_q {
        if let Some(&(target_pos, target_rot)) = remote_avatars.targets.get(&marker.peer_slot) {
            tf.translation = tf.translation.lerp(target_pos, lerp_factor);
            tf.rotation = tf.rotation.slerp(target_rot, lerp_factor);
        }
    }
}

/// Syncs CRDT `capsule_color` updates, `PeerSafetyStore` avatar render mode,
/// and `VOICE_ACTIVE` 3D halo visibility on remote avatars.
fn sync_remote_avatar_visuals_system(
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    remote_avatars: Res<RemoteAvatars>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    visual_q: Query<(&RemoteAvatarVisual, &MeshMaterial3d<StandardMaterial>)>,
    mut halo_q: Query<(&VoiceHaloMarker, &mut Visibility)>,
) {
    for (visual, mat_handle) in &visual_q {
        let render_mode = resolve_slot_endpoint_id(&remote_avatars, visual.peer_slot)
            .map(|ep| safety.store.resolve_avatar_render_mode(ep))
            .unwrap_or(AvatarRenderMode::SafeCapsule);
        if let Some(mat) = materials.get_mut(&mat_handle.0) {
            if let Some(profile) = remote_avatars
                .peer_ids
                .get(&visual.peer_slot)
                .and_then(|id| net.0.crdt.get_profile(id))
            {
                let c = profile.capsule_color;
                mat.base_color = Color::srgba(c[0], c[1], c[2], c[3]);
            }
            mat.metallic = match render_mode {
                AvatarRenderMode::GltfAvatar => 0.35,
                AvatarRenderMode::SafeCapsule | AvatarRenderMode::Hidden => 0.0,
            };
        }
    }

    for (halo, mut vis) in &mut halo_q {
        let suppressed = resolve_slot_endpoint_id(&remote_avatars, halo.peer_slot)
            .is_some_and(|ep| safety.store.is_chat_or_voice_suppressed(ep));
        let speaking = !suppressed
            && remote_avatars
                .social
                .get(&halo.peer_slot)
                .is_some_and(|s| s.voice_active);
        *vis = if speaking {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

/// Steps procedural emote animations on local and remote avatar meshes.
fn animate_avatars_system(
    time: Res<Time>,
    mut world_state: ResMut<WorldState>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut local_q: Query<&mut Transform, With<LocalAvatarVisual>>,
    mut remote_q: Query<(&RemoteAvatarVisual, &mut Transform), Without<LocalAvatarVisual>>,
) {
    let dt = time.delta_secs();
    if world_state.local_emote_timer > 0.0 {
        world_state.local_emote_timer = (world_state.local_emote_timer - dt).max(0.0);
        if world_state.local_emote_timer == 0.0 {
            world_state.local_emote = EmoteKind::None;
        }
    }
    if let Ok(mut tf) = local_q.get_single_mut() {
        let elapsed = EMOTE_DURATION_SECS - world_state.local_emote_timer;
        let (pos, rot, scale) = compute_emote_transform(world_state.local_emote, elapsed);
        tf.translation = pos;
        tf.rotation = rot;
        tf.scale = scale;
    }

    for state in remote_avatars.social.values_mut() {
        if state.emote_timer > 0.0 {
            state.emote_timer = (state.emote_timer - dt).max(0.0);
            if state.emote_timer == 0.0 {
                state.emote = EmoteKind::None;
            }
        }
    }
    for (visual, mut tf) in &mut remote_q {
        let (emote, elapsed) = remote_avatars
            .social
            .get(&visual.peer_slot)
            .map(|s| (s.emote, EMOTE_DURATION_SECS - s.emote_timer))
            .unwrap_or((EmoteKind::None, 0.0));
        let (pos, rot, scale) = compute_emote_transform(emote, elapsed);
        tf.translation = pos;
        tf.rotation = rot;
        tf.scale = scale;
    }
}

/// Projects each remote peer's head position into screen space to position billboarded
/// floating nameplates, showing CRDT `display_name`, `VOICE_ACTIVE` highlights, active
/// emote badges, and distance-based fade.
fn update_remote_nameplates_system(
    (net, safety): (Res<NetResource>, Res<PeerSafetyResource>),
    remote_avatars: Res<RemoteAvatars>,
    camera_q: Query<(&Camera, &GlobalTransform), With<OrbitCamera>>,
    avatar_q: Query<(&RemoteAvatarMarker, &Transform)>,
    mut plate_q: Query<(
        &RemoteNameplate,
        &mut Node,
        &mut BackgroundColor,
        &mut Visibility,
    )>,
    mut text_q: Query<(&RemoteNameplateText, &mut Text, &mut TextColor)>,
) {
    let Ok((camera, camera_gtf)) = camera_q.get_single() else {
        return;
    };
    let cam_pos = camera_gtf.translation();

    let mut positions: HashMap<u8, (Vec3, Quat)> = HashMap::new();
    for (marker, tf) in &avatar_q {
        positions.insert(marker.peer_slot, (tf.translation, tf.rotation));
    }

    for (plate, mut node, mut bg, mut vis) in &mut plate_q {
        let peer_ep = resolve_slot_endpoint_id(&remote_avatars, plate.peer_slot);
        if peer_ep.is_some_and(|ep| {
            safety.store.resolve_avatar_render_mode(ep) == AvatarRenderMode::Hidden
        }) {
            *vis = Visibility::Hidden;
            continue;
        }
        let Some(&(avatar_pos, avatar_rot)) = positions.get(&plate.peer_slot) else {
            *vis = Visibility::Hidden;
            continue;
        };
        let up = avatar_rot * Vec3::Y;
        let head_world = avatar_pos + up * 1.45;
        let dist = cam_pos.distance(head_world);
        let alpha = compute_nameplate_alpha(dist);
        if alpha <= 0.02 {
            *vis = Visibility::Hidden;
            continue;
        }
        if let Ok(screen_pos) = camera.world_to_viewport(camera_gtf, head_world) {
            node.left = Val::Px(screen_pos.x - 48.0);
            node.top = Val::Px(screen_pos.y - 26.0);
            let suppressed = peer_ep.is_some_and(|ep| safety.store.is_chat_or_voice_suppressed(ep));
            let speaking = !suppressed
                && remote_avatars
                    .social
                    .get(&plate.peer_slot)
                    .is_some_and(|s| s.voice_active);
            bg.0 = if speaking {
                Color::srgba(0.08, 0.34, 0.16, 0.88 * alpha)
            } else {
                Color::srgba(0.04, 0.06, 0.12, 0.78 * alpha)
            };
            *vis = Visibility::Visible;
        } else {
            *vis = Visibility::Hidden;
        }
    }

    for (plate_text, mut text, mut color) in &mut text_q {
        let peer_ep = resolve_slot_endpoint_id(&remote_avatars, plate_text.peer_slot);
        let suppressed = peer_ep.is_some_and(|ep| safety.store.is_chat_or_voice_suppressed(ep));
        let display_name = remote_avatars
            .peer_ids
            .get(&plate_text.peer_slot)
            .and_then(|id| net.0.crdt.get_profile(id))
            .filter(|p| !p.display_name.trim().is_empty())
            .map(|p| p.display_name)
            .unwrap_or_else(|| format!("Peer #{}", plate_text.peer_slot));

        let (raw_speaking, emote) = remote_avatars
            .social
            .get(&plate_text.peer_slot)
            .map(|s| (s.voice_active, s.emote))
            .unwrap_or((false, EmoteKind::None));
        let speaking = raw_speaking && !suppressed;

        let mut label = display_name;
        if speaking {
            label.push_str(" [SPEAKING]");
        }
        if emote != EmoteKind::None {
            label.push_str(&format!(" [{}]", emote.label()));
        }
        text.0 = label;

        let alpha = positions
            .get(&plate_text.peer_slot)
            .map(|(pos, rot)| {
                compute_nameplate_alpha(cam_pos.distance(*pos + (*rot * Vec3::Y) * 1.45))
            })
            .unwrap_or(1.0);
        color.0 = if speaking {
            Color::srgba(0.55, 1.0, 0.65, alpha)
        } else {
            Color::srgba(0.95, 0.97, 1.0, alpha)
        };
    }
}

fn stream_local_avatar_system(
    time: Res<Time>,
    net: Res<NetResource>,
    chat_ui: Res<ChatUiState>,
    mut world_state: ResMut<WorldState>,
    player_q: Query<&Transform, With<LocalPlayer>>,
) {
    world_state.avatar_send_timer.tick(time.delta());
    if !world_state.avatar_send_timer.just_finished() {
        return;
    }
    let Ok(player_tf) = player_q.get_single() else {
        return;
    };
    let pkt = AvatarPacket {
        pos: player_tf.translation.to_array(),
        rot: player_tf.rotation.to_array(),
        tick: world_state.avatar_tick,
    };
    world_state.avatar_tick = world_state.avatar_tick.wrapping_add(1);
    let mut avatar_flags = 0u32;
    if chat_ui.input_active {
        avatar_flags |= flags::TYPING;
    }
    if world_state.local_voice_active {
        avatar_flags |= flags::VOICE_ACTIVE;
    }
    net.0.publish_local_avatar_with_flags(pkt, avatar_flags);
}

fn update_chat_hud_system(
    chat_ui: Res<ChatUiState>,
    mut chat_q: Query<&mut Text, With<ChatHudText>>,
) {
    let Ok(mut text) = chat_q.get_single_mut() else {
        return;
    };

    let mut lines = Vec::new();
    let start = chat_ui.messages.len().saturating_sub(6);
    for msg in chat_ui.messages.iter().skip(start) {
        let short_id = &msg.sender_id[..msg.sender_id.len().min(8)];
        let ch = msg.channel.label();
        lines.push(format!("[{ch}] {short_id}: {}", msg.body));
    }

    if !chat_ui.typing_peers.is_empty() {
        let mut slots: Vec<u8> = chat_ui.typing_peers.iter().copied().collect();
        slots.sort_unstable();
        let labels: Vec<String> = slots
            .into_iter()
            .map(|s| {
                if s == 0 {
                    "Host".to_string()
                } else {
                    format!("Peer #{s}")
                }
            })
            .collect();
        lines.push(format!("... {} typing", labels.join(", ")));
    }

    if chat_ui.input_active {
        let ch_label = match chat_ui.channel {
            ChatChannel::DirectMessage => format!("DM->#{}", chat_ui.dm_target_slot.unwrap_or(0)),
            other => other.label().to_string(),
        };
        lines.push(format!(
            "[{ch_label}] (Tab: channel, Esc: cancel) > {}_",
            chat_ui.input_buffer
        ));
    } else {
        lines.push("Chat: Press [Enter] or [T] to type".to_string());
    }

    text.0 = lines.join("\n");
}

fn update_hud_system(
    world_state: Res<WorldState>,
    synced: Res<SyncedProps>,
    mut hud_q: Query<&mut Text, With<HudText>>,
) {
    let Ok(mut text) = hud_q.get_single_mut() else {
        return;
    };

    let ticket_preview = match &world_state.ticket {
        Some(t) if t.len() > 38 => format!(
            "{}...{} (full ticket in stdout)",
            &t[..22],
            &t[t.len() - 10..]
        ),
        Some(t) => t.clone(),
        None => "n/a".to_string(),
    };

    let checkpoint_hint = if world_state.mode_label == "JOIN" {
        ""
    } else {
        "\n         Checkpoints: F5 Save  |  F9 Rollback"
    };
    let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
    let safe_label = if world_state.safe_mode { "ON" } else { "OFF" };

    text.0 = format!(
        "Linkpoint Worlds [{}]  |  Seed: {}  Radius: {:.1}m  |  Peers: {}/{}  Props: {}\n\
         Shape: [1] Cube  [2] Sphere  [3] Pillar  (Active: {})\n\
         Emotes: [4] Wave [5] Nod [6] Cheer [7] Clap [8] Sit [9] Shrug  |  [P] Voice\n\
         Avatar: [C] {}  |  [V] Safe Mode: {}  |  [U] Peer Safety & Report\n\
         Move: WASD + Space  |  Orbit: Right-Drag or Q/E/R/F\n\
         Build: Left-Click/B Place  |  Tab Select  |  M Move  |  X Delete{}\n\
         Ticket: {}\n\
         Status: {}",
        world_state.mode_label,
        world_state.params.seed,
        world_state.params.radius,
        world_state.peer_count,
        MAX_PEERS,
        synced.entities.len(),
        world_state.selected_kind.label(),
        preset.label,
        safe_label,
        checkpoint_hint,
        ticket_preview,
        world_state.status_line,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_switcher_enforces_lod0_budget_safe_mode_and_trust() {
        let capsule = AVATAR_PRESETS[0];
        let explorer = AVATAR_PRESETS[1];
        let showcase = AVATAR_PRESETS[2];

        assert!(!preset_uses_custom_rig(
            &capsule,
            DEFAULT_MAX_LOD0_TRIANGLES,
            false,
            true
        ));
        assert!(preset_uses_custom_rig(
            &explorer,
            DEFAULT_MAX_LOD0_TRIANGLES,
            false,
            true
        ));
        // Over-budget manifest falls back to capsule_fallback.
        assert!(!preset_uses_custom_rig(
            &showcase,
            DEFAULT_MAX_LOD0_TRIANGLES,
            false,
            true
        ));
        // Safe Mode or untrusted peer falls back to capsule_fallback.
        assert!(!preset_uses_custom_rig(
            &explorer,
            DEFAULT_MAX_LOD0_TRIANGLES,
            true,
            true
        ));
        assert!(!preset_uses_custom_rig(
            &explorer,
            DEFAULT_MAX_LOD0_TRIANGLES,
            false,
            false
        ));
    }

    #[test]
    fn emote_animations_and_nameplate_distance_fade_are_well_behaved() {
        for emote in [
            EmoteKind::Wave,
            EmoteKind::Nod,
            EmoteKind::Cheer,
            EmoteKind::Clap,
            EmoteKind::Sit,
            EmoteKind::Shrug,
        ] {
            let (pos, rot, scale) = compute_emote_transform(emote, 0.25);
            assert!(pos.is_finite() && rot.is_finite() && scale.is_finite());
            assert!(
                pos != Vec3::ZERO || rot != Quat::IDENTITY || scale != Vec3::ONE,
                "emote {emote:?} should produce a visible procedural transform"
            );
        }

        assert_eq!(compute_nameplate_alpha(5.0), 1.0);
        assert!(compute_nameplate_alpha(30.0) > 0.0 && compute_nameplate_alpha(30.0) < 1.0);
        assert_eq!(compute_nameplate_alpha(65.0), 0.0);
    }

    fn test_world_state() -> WorldState {
        WorldState {
            params: PlanetParams::default(),
            planet_built_for: None,
            mode_label: "HOST",
            ticket: None,
            peer_count: 1,
            status_line: String::new(),
            selected_kind: PropKind::Cube,
            selected_prop: None,
            avatar_tick: 1,
            emote_tick: 1,
            avatar_send_timer: Timer::from_seconds(0.05, TimerMode::Repeating),
            crdt_dirty: false,
            autosave_enabled: false,
            autosave_pending: false,
            autosave_timer: Timer::from_seconds(2.0, TimerMode::Once),
            local_peer_id: None,
            local_display_name: "Tester".to_string(),
            avatar_preset_idx: 0,
            max_lod0_triangles: DEFAULT_MAX_LOD0_TRIANGLES,
            safe_mode: false,
            local_voice_active: false,
            local_emote: EmoteKind::None,
            local_emote_timer: 0.0,
        }
    }

    fn unique_temp_vault(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "lpw-app-safety-{label}-{}-{nanos}",
                std::process::id()
            ))
            .join("safety.json")
    }

    #[test]
    fn safety_store_filters_muted_chat_voice_and_blocked_avatars() {
        let crdt = WorldCrdt::new(42, 32.0);
        let mut world_state = test_world_state();
        let mut remote_avatars = RemoteAvatars::default();
        let mut chat_ui = ChatUiState::default();
        let safety = PeerSafetyStore::new();

        let peer_secret = SecretKey::generate();
        let peer_ep = peer_secret.public();
        let peer_id_str = peer_ep.to_string();

        // Peer joins slot 1.
        apply_network_event(
            NetEvent::PeerJoined {
                peer_slot: 1,
                remote_id: peer_id_str.clone(),
            },
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert_eq!(remote_avatars.peer_ids.get(&1), Some(&peer_id_str));

        // Unmuted peer: chat, voice, and avatar updates pass through.
        apply_network_event(
            NetEvent::ChatReceived(ChatMessage {
                channel: ChatChannel::Say,
                sender_slot: 1,
                sender_id: peer_id_str.clone(),
                recipient_slot: None,
                timestamp_ms: 1000,
                body: "hello world".to_string(),
            }),
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert_eq!(chat_ui.messages.len(), 1);

        apply_network_event(
            NetEvent::RemoteEmote {
                peer_slot: 1,
                packet: EmotePacket::new(EmoteKind::Wave, 4, EMOTE_FLAG_VOICE_ACTIVE, 1),
            },
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert!(remote_avatars
            .social
            .get(&1)
            .is_some_and(|s| s.voice_active));

        // Mute peer: subsequent chat is dropped and voice indicator is suppressed, avatar remains.
        safety.mute_peer(peer_ep);
        apply_network_event(
            NetEvent::ChatReceived(ChatMessage {
                channel: ChatChannel::Say,
                sender_slot: 1,
                sender_id: peer_id_str.clone(),
                recipient_slot: None,
                timestamp_ms: 2000,
                body: "spam message".to_string(),
            }),
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert_eq!(chat_ui.messages.len(), 1, "muted peer chat must be dropped");

        apply_network_event(
            NetEvent::RemoteEmote {
                peer_slot: 1,
                packet: EmotePacket::new(EmoteKind::Cheer, 4, EMOTE_FLAG_VOICE_ACTIVE, 2),
            },
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert!(
            !remote_avatars
                .social
                .get(&1)
                .is_some_and(|s| s.voice_active),
            "muted peer voice halo must be suppressed"
        );

        apply_network_event(
            NetEvent::RemoteAvatar {
                peer_slot: 1,
                packet: AvatarPacket {
                    pos: [0.0, 34.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick: 1,
                },
                flags: flags::TYPING,
            },
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert!(remote_avatars.targets.contains_key(&1));
        assert!(!chat_ui.typing_peers.contains(&1));

        // Block peer: avatar updates are dropped and targets/social are cleared.
        safety.block_peer(peer_ep);
        assert_eq!(
            safety.resolve_avatar_render_mode(peer_ep),
            AvatarRenderMode::Hidden
        );
        apply_network_event(
            NetEvent::RemoteAvatar {
                peer_slot: 1,
                packet: AvatarPacket {
                    pos: [1.0, 34.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick: 2,
                },
                flags: 0,
            },
            &crdt,
            true,
            &mut world_state,
            &mut remote_avatars,
            &mut chat_ui,
            &safety,
        );
        assert!(
            !remote_avatars.targets.contains_key(&1),
            "blocked peer avatar target must be removed"
        );
    }

    #[test]
    fn safety_mutations_persist_to_vault_and_guard_self_block_and_self_report() {
        let vault_path = unique_temp_vault("persist");
        let local_secret = SecretKey::generate();
        let local_ep = local_secret.public();
        let remote_ep = SecretKey::generate().public();

        let store = PeerSafetyStore::new();
        assert!(
            toggle_peer_block(&store, local_ep, local_ep, &vault_path).is_err(),
            "blocking local identity key must be rejected"
        );
        assert!(
            build_and_verify_abuse_report(
                &local_secret,
                ReportTargetType::Peer,
                &format_ed25519_key(local_ep),
                ReportCategory::Harassment,
                "self",
                1_700_000_000_000,
            )
            .is_err(),
            "reporting local identity key must be rejected"
        );

        assert!(toggle_peer_mute(&store, remote_ep, &vault_path).unwrap());
        assert_eq!(
            cycle_peer_avatar_override(&store, remote_ep, &vault_path).unwrap(),
            Some(AvatarOverride::ShowGltf)
        );
        assert_eq!(
            store.resolve_avatar_render_mode(remote_ep),
            AvatarRenderMode::GltfAvatar
        );
        assert!(toggle_safe_mode(&store, &vault_path).unwrap());
        assert_eq!(
            store.resolve_avatar_render_mode(remote_ep),
            AvatarRenderMode::SafeCapsule,
            "Safe Mode must override untrusted ShowGltf to SafeCapsule"
        );

        // Reload from federated vault and confirm persistence across restarts.
        let reloaded = load_or_init_safety_store(&vault_path);
        assert!(reloaded.is_muted(remote_ep));
        assert!(reloaded.is_safe_mode());
        assert_eq!(
            reloaded.avatar_override(remote_ep),
            Some(AvatarOverride::ShowGltf)
        );

        if let Some(parent) = vault_path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn abuse_report_requires_endpoint_and_delivers_verified_ed25519_report() {
        let reporter = SecretKey::generate();
        let target = SecretKey::generate().public();
        let report = build_and_verify_abuse_report(
            &reporter,
            ReportTargetType::Peer,
            &format_ed25519_key(target),
            ReportCategory::Harassment,
            "disruptive spam in world",
            1_700_000_123_456,
        )
        .expect("sign and verify report");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Missing endpoint must produce an actionable error.
        let missing_err = rt
            .block_on(deliver_signed_report(None, &report, Duration::from_secs(2)))
            .unwrap_err()
            .to_string();
        assert!(missing_err.contains("LINKPOINT_REPORT_ENDPOINT"));

        // Spin up a local loopback HTTP server to receive and verify the signed report.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_thread = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = stream.write_all(
                b"HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
            let _ = stream.flush();
            raw
        });

        let endpoint = format!("http://{addr}/reports");
        let status = rt
            .block_on(deliver_signed_report(
                Some(&endpoint),
                &report,
                Duration::from_secs(5),
            ))
            .expect("deliver report");
        assert_eq!(status, 202);

        let raw_req = server_thread.join().unwrap();
        let body = raw_req.split("\r\n\r\n").nth(1).expect("HTTP request body");
        let received = SignedAbuseReport::from_json_str(body).expect("parse report JSON");
        received.verify().expect("valid Ed25519 signature");
        assert_eq!(received.target_type, ReportTargetType::Peer);
        assert_eq!(received.category, ReportCategory::Harassment);
        assert_eq!(received.notes, "disruptive spam in world");
    }
}
