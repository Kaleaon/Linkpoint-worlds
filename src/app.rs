//! Playable Bevy 3D viewport integrating:
//! - Deterministic spherical planetoid (`planet`) + Rapier trimesh collider with zero global gravity
//! - `SphericalController` parallel-transport movement & clamped gimbal-free orbit camera
//! - Persistent `WorldCrdt` (`LoroDoc`) primitive prop building (spawn, select, move, delete)
//! - Serverless `iroh` P2P session (`NetHandle`) with 32-byte `AvatarPacket` datagrams

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Context;
use bevy::app::AppExit;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::MouseMotion;
use bevy::input::ButtonState;
use bevy::prelude::*;
use bevy::render::view::screenshot::{save_to_disk, Screenshot};
use bevy::window::WindowCloseRequested;
use bevy_rapier3d::prelude::*;
use loro::TreeID;

use crate::controller::{SphericalController, StepInput};
use crate::crdt::{PeerProfile, PropKind, SceneProp};
use crate::net::{NetEvent, NetHandle, NetMode};
use crate::persistence::current_unix_secs;
use crate::planet::{
    build_planet_mesh_and_collider, surface_radius_at, PlanetParams, DEFAULT_SUBDIVISIONS,
};
use crate::protocol::{
    flags, AvatarPacket, ChatChannel, ChatMessage, EmoteKind, EmotePacket, CHAT_INBOX_CAPACITY,
    EMOTE_FLAG_VOICE_ACTIVE, MAX_CHAT_BODY_BYTES, MAX_PEERS,
};
use crate::settings::{default_screenshots_dir, next_screenshot_path, ClientSettings};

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

/// Returns true when gameplay controls (movement, look, emotes, building) are active.
pub fn gameplay_input_allowed(chat_input_active: bool, settings_open: bool) -> bool {
    !chat_input_active && !settings_open
}

/// Resolves the next `settings_open` state when `KeyCode::Escape` is pressed.
/// Closing active chat takes precedence so Escape never opens settings on the same frame.
pub fn resolve_escape_press(
    chat_input_active: bool,
    escape_consumed_by_chat: bool,
    settings_open: bool,
) -> bool {
    if chat_input_active || escape_consumed_by_chat {
        settings_open
    } else {
        !settings_open
    }
}

/// Computes camera orbit look delta from mouse motion and keyboard look axes using `settings`.
pub fn compute_look_delta(
    raw_mouse: Vec2,
    right_mouse_pressed: bool,
    key_axes: Vec2,
    dt: f32,
    settings: &ClientSettings,
) -> Vec2 {
    let mut look_delta = Vec2::ZERO;
    if right_mouse_pressed {
        look_delta += raw_mouse * settings.mouse_sensitivity;
    }
    look_delta.x += key_axes.x * 1.8 * settings.keyboard_look_scale * dt;
    look_delta.y += key_axes.y * 1.2 * settings.keyboard_look_scale * dt;
    if settings.invert_y {
        look_delta.y = -look_delta.y;
    }
    look_delta
}

/// Launches the playable Bevy 3D window for the given networking mode.
pub fn run_app(mode: NetMode) {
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

    let net_handle = NetHandle::start(mode);
    let initial_params = net_handle
        .crdt
        .world_params()
        .map(|(seed, radius)| PlanetParams { seed, radius })
        .unwrap_or(fallback_params);
    let autosave_enabled = net_handle.world_path().is_some();
    let initial_settings = ClientSettings::load_default();
    let initial_lod0_budget = initial_settings.max_lod0_triangles;

    App::new()
        .insert_resource(ClearColor(Color::srgb(0.03, 0.05, 0.11)))
        .insert_resource(AmbientLight {
            color: Color::srgb(0.75, 0.82, 0.95),
            brightness: 280.0,
        })
        .insert_resource(initial_settings)
        .insert_resource(UiOverlayState::default())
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
            max_lod0_triangles: initial_lod0_budget,
            safe_mode: false,
            local_voice_active: false,
            local_emote: EmoteKind::None,
            local_emote_timer: 0.0,
        })
        .insert_resource(NetResource(net_handle))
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
                (
                    poll_network_events,
                    chat_input_system,
                    settings_menu_toggle_system,
                    settings_menu_interaction_system,
                    apply_client_settings_system,
                    photo_mode_and_screenshot_system,
                    rebuild_planet_if_needed,
                    player_controller_system,
                    emote_and_avatar_input_system,
                    placement_reticle_system,
                    prop_editing_system,
                )
                    .chain(),
                (
                    sync_crdt_props_system,
                    autosave_and_exit_system,
                    sync_remote_avatars_system,
                    sync_remote_avatar_visuals_system,
                    animate_avatars_system,
                    update_remote_nameplates_system,
                    stream_local_avatar_system,
                    update_hud_system,
                    update_chat_hud_system,
                    update_settings_overlay_text_system,
                )
                    .chain(),
            )
                .chain(),
        )
        .run();
}

#[derive(Resource)]
struct NetResource(NetHandle);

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

#[derive(Resource, Default, Debug, Clone, PartialEq, Eq)]
pub struct UiOverlayState {
    pub settings_open: bool,
    pub photo_mode: bool,
    pub escape_consumed_by_chat: bool,
    pub screenshot_seq: u32,
}

#[derive(Component)]
struct PlanetMarker;

#[derive(Component)]
struct PhotoModeHideable;

#[derive(Component)]
struct SettingsOverlayRoot;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsAction {
    DecMouseSensitivity,
    IncMouseSensitivity,
    DecKeyboardLook,
    IncKeyboardLook,
    ToggleInvertY,
    DecFov,
    IncFov,
    DecBoomDistance,
    IncBoomDistance,
    DecLod0Budget,
    IncLod0Budget,
    ToggleSafeMode,
    ResetDefaults,
    Resume,
    LeaveWorld,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsValueText {
    MouseSensitivity,
    KeyboardLookScale,
    InvertY,
    Fov,
    BoomDistance,
    Lod0Budget,
    SafeMode,
}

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
    settings: Res<ClientSettings>,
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
    let mut controller = SphericalController::new_for_sphere(start_pos, Vec3::ZERO);
    controller.boom_distance = settings.camera_boom_distance;
    controller.current_boom_distance = settings.camera_boom_distance;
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
        Projection::Perspective(PerspectiveProjection {
            fov: settings.fov_degrees.to_radians(),
            ..default()
        }),
        Transform::from_translation(start_pos + Vec3::new(0.0, 3.0, 6.0))
            .looking_at(start_pos, Vec3::Y),
    ));

    // Placement reticle indicator on the surface in front of the player.
    commands.spawn((
        PlacementReticle,
        PhotoModeHideable,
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
            PhotoModeHideable,
            Node {
                position_type: PositionType::Absolute,
                top: Val::Px(12.0),
                left: Val::Px(12.0),
                padding: UiRect::all(Val::Px(10.0)),
                max_width: Val::Px(580.0),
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
            PhotoModeHideable,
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

    spawn_settings_overlay(&mut commands);
}

const SETTINGS_BUTTON_BG: Color = Color::srgba(0.16, 0.22, 0.34, 0.95);
const SETTINGS_BUTTON_HOVER_BG: Color = Color::srgba(0.24, 0.33, 0.50, 0.98);
const SETTINGS_BUTTON_PRESSED_BG: Color = Color::srgba(0.10, 0.15, 0.24, 0.98);

fn spawn_settings_overlay(commands: &mut Commands) {
    commands
        .spawn((
            SettingsOverlayRoot,
            GlobalZIndex(20),
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(Color::srgba(0.02, 0.03, 0.07, 0.68)),
            Visibility::Hidden,
        ))
        .with_children(|backdrop| {
            backdrop
                .spawn((
                    Node {
                        width: Val::Px(470.0),
                        padding: UiRect::all(Val::Px(20.0)),
                        flex_direction: FlexDirection::Column,
                        row_gap: Val::Px(10.0),
                        ..default()
                    },
                    BackgroundColor(Color::srgba(0.06, 0.09, 0.16, 0.96)),
                ))
                .with_children(|card| {
                    card.spawn((
                        Text::new("Settings & Pause"),
                        TextFont {
                            font_size: 20.0,
                            ..default()
                        },
                        TextColor(Color::srgb(0.96, 0.98, 1.0)),
                    ));
                    card.spawn((
                        Text::new("Changes save automatically. Press [Esc] to resume."),
                        TextFont {
                            font_size: 12.0,
                            ..default()
                        },
                        TextColor(Color::srgb(0.68, 0.76, 0.88)),
                    ));

                    spawn_stepper_row(
                        card,
                        "Mouse Sensitivity",
                        SettingsAction::DecMouseSensitivity,
                        SettingsAction::IncMouseSensitivity,
                        SettingsValueText::MouseSensitivity,
                    );
                    spawn_stepper_row(
                        card,
                        "Keyboard Look Scale",
                        SettingsAction::DecKeyboardLook,
                        SettingsAction::IncKeyboardLook,
                        SettingsValueText::KeyboardLookScale,
                    );
                    spawn_toggle_row(
                        card,
                        "Invert Y-Axis",
                        SettingsAction::ToggleInvertY,
                        SettingsValueText::InvertY,
                    );
                    spawn_stepper_row(
                        card,
                        "Field of View (FOV)",
                        SettingsAction::DecFov,
                        SettingsAction::IncFov,
                        SettingsValueText::Fov,
                    );
                    spawn_stepper_row(
                        card,
                        "Camera Distance",
                        SettingsAction::DecBoomDistance,
                        SettingsAction::IncBoomDistance,
                        SettingsValueText::BoomDistance,
                    );
                    spawn_stepper_row(
                        card,
                        "Avatar LOD0 Budget",
                        SettingsAction::DecLod0Budget,
                        SettingsAction::IncLod0Budget,
                        SettingsValueText::Lod0Budget,
                    );
                    spawn_toggle_row(
                        card,
                        "Avatar Safe Mode",
                        SettingsAction::ToggleSafeMode,
                        SettingsValueText::SafeMode,
                    );

                    card.spawn(Node {
                        margin: UiRect::top(Val::Px(8.0)),
                        justify_content: JustifyContent::SpaceBetween,
                        column_gap: Val::Px(8.0),
                        ..default()
                    })
                    .with_children(|footer| {
                        spawn_action_button(
                            footer,
                            "Reset Defaults",
                            SettingsAction::ResetDefaults,
                        );
                        spawn_action_button(footer, "Resume", SettingsAction::Resume);
                        spawn_action_button(footer, "Leave World", SettingsAction::LeaveWorld);
                    });
                });
        });
}

fn spawn_stepper_row(
    parent: &mut ChildBuilder,
    label: &str,
    dec_action: SettingsAction,
    inc_action: SettingsAction,
    value_marker: SettingsValueText,
) {
    parent
        .spawn(Node {
            width: Val::Percent(100.0),
            justify_content: JustifyContent::SpaceBetween,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|row| {
            row.spawn((
                Text::new(label),
                TextFont {
                    font_size: 14.0,
                    ..default()
                },
                TextColor(Color::srgb(0.90, 0.94, 1.0)),
            ));
            row.spawn(Node {
                align_items: AlignItems::Center,
                column_gap: Val::Px(8.0),
                ..default()
            })
            .with_children(|controls| {
                spawn_action_button(controls, "-", dec_action);
                controls.spawn((
                    value_marker,
                    Node {
                        min_width: Val::Px(96.0),
                        justify_content: JustifyContent::Center,
                        ..default()
                    },
                    Text::new("--"),
                    TextFont {
                        font_size: 14.0,
                        ..default()
                    },
                    TextColor(Color::srgb(0.96, 0.98, 1.0)),
                ));
                spawn_action_button(controls, "+", inc_action);
            });
        });
}

fn spawn_toggle_row(
    parent: &mut ChildBuilder,
    label: &str,
    action: SettingsAction,
    value_marker: SettingsValueText,
) {
    parent
        .spawn(Node {
            width: Val::Percent(100.0),
            justify_content: JustifyContent::SpaceBetween,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|row| {
            row.spawn((
                Text::new(label),
                TextFont {
                    font_size: 14.0,
                    ..default()
                },
                TextColor(Color::srgb(0.90, 0.94, 1.0)),
            ));
            row.spawn((
                Button,
                action,
                Node {
                    min_width: Val::Px(88.0),
                    padding: UiRect::axes(Val::Px(12.0), Val::Px(5.0)),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    ..default()
                },
                BackgroundColor(SETTINGS_BUTTON_BG),
            ))
            .with_children(|btn| {
                btn.spawn((
                    value_marker,
                    Text::new("OFF"),
                    TextFont {
                        font_size: 14.0,
                        ..default()
                    },
                    TextColor(Color::srgb(0.96, 0.98, 1.0)),
                ));
            });
        });
}

fn spawn_action_button(parent: &mut ChildBuilder, label: &str, action: SettingsAction) {
    parent
        .spawn((
            Button,
            action,
            Node {
                padding: UiRect::axes(Val::Px(12.0), Val::Px(6.0)),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(SETTINGS_BUTTON_BG),
        ))
        .with_children(|btn| {
            btn.spawn((
                Text::new(label),
                TextFont {
                    font_size: 13.0,
                    ..default()
                },
                TextColor(Color::srgb(0.96, 0.98, 1.0)),
            ));
        });
}

fn poll_network_events(
    net: Res<NetResource>,
    mut world_state: ResMut<WorldState>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut chat_ui: ResMut<ChatUiState>,
) {
    for event in net.0.drain_events() {
        match event {
            NetEvent::LocalIdentity { peer_id } => {
                world_state.local_peer_id = Some(peer_id.clone());
                let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
                let _ = net.0.crdt.set_profile(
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
                if let Some((seed, radius)) = net.0.crdt.world_params() {
                    world_state.params = PlanetParams { seed, radius };
                }
                world_state.crdt_dirty = true;
                if net.0.is_host_or_offline() {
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
                let pos = Vec3::from_array(packet.pos);
                let rot = Quat::from_array(packet.rot).normalize();
                if pos.is_finite() && rot.is_finite() {
                    remote_avatars.targets.insert(peer_slot, (pos, rot));
                }
                if (avatar_flags & flags::TYPING) != 0 {
                    chat_ui.typing_peers.insert(peer_slot);
                } else {
                    chat_ui.typing_peers.remove(&peer_slot);
                }
            }
            NetEvent::ChatReceived(msg) => {
                chat_ui.push_message(msg);
            }
            NetEvent::RemoteEmote { peer_slot, packet } => {
                let entry = remote_avatars.social.entry(peer_slot).or_default();
                entry.voice_active = packet.is_voice_active();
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
}

fn chat_input_system(
    keys: Res<ButtonInput<KeyCode>>,
    mut key_events: EventReader<KeyboardInput>,
    net: Res<NetResource>,
    remote_avatars: Res<RemoteAvatars>,
    mut chat_ui: ResMut<ChatUiState>,
    mut overlay_state: ResMut<UiOverlayState>,
) {
    overlay_state.escape_consumed_by_chat = false;
    if overlay_state.settings_open {
        key_events.clear();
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
        overlay_state.escape_consumed_by_chat = true;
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

fn settings_menu_toggle_system(
    keys: Res<ButtonInput<KeyCode>>,
    chat_ui: Res<ChatUiState>,
    mut overlay_state: ResMut<UiOverlayState>,
    mut settings_root_q: Query<&mut Visibility, With<SettingsOverlayRoot>>,
) {
    if keys.just_pressed(KeyCode::Escape) {
        overlay_state.settings_open = resolve_escape_press(
            chat_ui.input_active,
            overlay_state.escape_consumed_by_chat,
            overlay_state.settings_open,
        );
    }

    if let Ok(mut vis) = settings_root_q.get_single_mut() {
        *vis = if overlay_state.settings_open {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

fn settings_menu_interaction_system(
    mut settings: ResMut<ClientSettings>,
    mut world_state: ResMut<WorldState>,
    mut overlay_state: ResMut<UiOverlayState>,
    mut exit_writer: EventWriter<AppExit>,
    mut button_q: Query<
        (&Interaction, &SettingsAction, &mut BackgroundColor),
        Changed<Interaction>,
    >,
) {
    if !overlay_state.settings_open {
        return;
    }

    let mut settings_dirty = false;
    for (interaction, action, mut bg) in &mut button_q {
        match interaction {
            Interaction::Pressed => {
                bg.0 = SETTINGS_BUTTON_PRESSED_BG;
                match action {
                    SettingsAction::DecMouseSensitivity => {
                        settings.step_mouse_sensitivity(-1);
                        settings_dirty = true;
                    }
                    SettingsAction::IncMouseSensitivity => {
                        settings.step_mouse_sensitivity(1);
                        settings_dirty = true;
                    }
                    SettingsAction::DecKeyboardLook => {
                        settings.step_keyboard_look_scale(-1);
                        settings_dirty = true;
                    }
                    SettingsAction::IncKeyboardLook => {
                        settings.step_keyboard_look_scale(1);
                        settings_dirty = true;
                    }
                    SettingsAction::ToggleInvertY => {
                        settings.invert_y = !settings.invert_y;
                        settings_dirty = true;
                    }
                    SettingsAction::DecFov => {
                        settings.step_fov_degrees(-1);
                        settings_dirty = true;
                    }
                    SettingsAction::IncFov => {
                        settings.step_fov_degrees(1);
                        settings_dirty = true;
                    }
                    SettingsAction::DecBoomDistance => {
                        settings.step_camera_boom_distance(-1);
                        settings_dirty = true;
                    }
                    SettingsAction::IncBoomDistance => {
                        settings.step_camera_boom_distance(1);
                        settings_dirty = true;
                    }
                    SettingsAction::DecLod0Budget => {
                        settings.step_lod0_budget(-1);
                        settings_dirty = true;
                    }
                    SettingsAction::IncLod0Budget => {
                        settings.step_lod0_budget(1);
                        settings_dirty = true;
                    }
                    SettingsAction::ToggleSafeMode => {
                        world_state.safe_mode = !world_state.safe_mode;
                        world_state.status_line = if world_state.safe_mode {
                            "Safe Mode ON".to_string()
                        } else {
                            "Safe Mode OFF".to_string()
                        };
                    }
                    SettingsAction::ResetDefaults => {
                        *settings = ClientSettings::default();
                        world_state.safe_mode = false;
                        settings_dirty = true;
                    }
                    SettingsAction::Resume => {
                        overlay_state.settings_open = false;
                    }
                    SettingsAction::LeaveWorld => {
                        exit_writer.send(AppExit::Success);
                    }
                }
            }
            Interaction::Hovered => {
                bg.0 = SETTINGS_BUTTON_HOVER_BG;
            }
            Interaction::None => {
                bg.0 = SETTINGS_BUTTON_BG;
            }
        }
    }

    if settings_dirty {
        match settings.save_default() {
            Ok(_) => {
                world_state.status_line = "Saved client settings".to_string();
            }
            Err(err) => {
                world_state.status_line = format!("Settings save failed: {err}");
            }
        }
    }
}

fn apply_local_avatar_visual(
    preset: &AvatarPreset,
    max_lod0_triangles: u32,
    safe_mode: bool,
    materials: &mut Assets<StandardMaterial>,
    local_visual_q: &Query<&MeshMaterial3d<StandardMaterial>, With<LocalAvatarVisual>>,
) -> bool {
    let custom_rig = preset_uses_custom_rig(preset, max_lod0_triangles, safe_mode, true);
    if let Ok(mat_handle) = local_visual_q.get_single() {
        if let Some(mat) = materials.get_mut(&mat_handle.0) {
            let c = preset.capsule_color;
            mat.base_color = Color::srgba(c[0], c[1], c[2], c[3]);
            mat.metallic = if custom_rig { 0.35 } else { 0.0 };
        }
    }
    custom_rig
}

fn apply_client_settings_system(
    settings: Res<ClientSettings>,
    mut world_state: ResMut<WorldState>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut player_q: Query<&mut LocalPlayer>,
    mut camera_q: Query<&mut Projection, With<OrbitCamera>>,
    local_visual_q: Query<&MeshMaterial3d<StandardMaterial>, With<LocalAvatarVisual>>,
) {
    if !settings.is_changed() && !world_state.is_changed() {
        return;
    }

    if let Ok(mut projection) = camera_q.get_single_mut() {
        if let Projection::Perspective(ref mut perspective) = *projection {
            perspective.fov = settings.fov_degrees.to_radians();
        }
    }

    if let Ok(mut player) = player_q.get_single_mut() {
        if (player.controller.boom_distance - settings.camera_boom_distance).abs() > f32::EPSILON {
            player.controller.boom_distance = settings.camera_boom_distance;
            player.controller.current_boom_distance = settings.camera_boom_distance;
        }
    }

    world_state.max_lod0_triangles = settings.max_lod0_triangles;
    let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
    apply_local_avatar_visual(
        &preset,
        world_state.max_lod0_triangles,
        world_state.safe_mode,
        &mut materials,
        &local_visual_q,
    );
}

fn prepare_screenshot_path(dir: &std::path::Path, seq: u32) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("create screenshots directory {}", dir.display()))?;
    Ok(next_screenshot_path(dir, current_unix_secs(), seq))
}

fn photo_mode_and_screenshot_system(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    chat_ui: Res<ChatUiState>,
    mut overlay_state: ResMut<UiOverlayState>,
    mut world_state: ResMut<WorldState>,
    mut hideable_q: Query<&mut Visibility, With<PhotoModeHideable>>,
) {
    if chat_ui.input_active {
        return;
    }

    if keys.just_pressed(KeyCode::F2) {
        overlay_state.photo_mode = !overlay_state.photo_mode;
        let vis = if overlay_state.photo_mode {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        for mut entity_vis in &mut hideable_q {
            *entity_vis = vis;
        }
        world_state.status_line = if overlay_state.photo_mode {
            "Photo Mode ON (HUD hidden; F2 to restore)".to_string()
        } else {
            "Photo Mode OFF".to_string()
        };
    }

    if keys.just_pressed(KeyCode::F12) {
        let dir = default_screenshots_dir();
        let seq = overlay_state.screenshot_seq;
        overlay_state.screenshot_seq = overlay_state.screenshot_seq.wrapping_add(1);
        match prepare_screenshot_path(&dir, seq) {
            Ok(path) => {
                commands
                    .spawn(Screenshot::primary_window())
                    .observe(save_to_disk(path.clone()));
                world_state.status_line = format!("Saved screenshot: {}", path.display());
            }
            Err(err) => {
                world_state.status_line = format!("Screenshot failed: {err}");
            }
        }
    }
}

fn update_settings_overlay_text_system(
    settings: Res<ClientSettings>,
    world_state: Res<WorldState>,
    overlay_state: Res<UiOverlayState>,
    mut text_q: Query<(&SettingsValueText, &mut Text)>,
) {
    if !overlay_state.settings_open {
        return;
    }
    for (field, mut text) in &mut text_q {
        text.0 = match field {
            SettingsValueText::MouseSensitivity => format!("{:.3}", settings.mouse_sensitivity),
            SettingsValueText::KeyboardLookScale => format!("{:.2}x", settings.keyboard_look_scale),
            SettingsValueText::InvertY => {
                if settings.invert_y {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                }
            }
            SettingsValueText::Fov => format!("{:.0} deg", settings.fov_degrees),
            SettingsValueText::BoomDistance => format!("{:.1} m", settings.camera_boom_distance),
            SettingsValueText::Lod0Budget => format!("{} tris", settings.max_lod0_triangles),
            SettingsValueText::SafeMode => {
                if world_state.safe_mode {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                }
            }
        };
    }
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
    (world_state, chat_ui, overlay_state, settings): (
        Res<WorldState>,
        Res<ChatUiState>,
        Res<UiOverlayState>,
        Res<ClientSettings>,
    ),
    mut player_q: Query<(&mut LocalPlayer, &mut Transform, &mut Velocity)>,
    mut camera_q: Query<&mut Transform, (With<OrbitCamera>, Without<LocalPlayer>)>,
) {
    let mut raw_mouse = Vec2::ZERO;
    for ev in mouse_motion.read() {
        raw_mouse += ev.delta;
    }

    let Ok((mut player, mut player_tf, mut velocity)) = player_q.get_single_mut() else {
        return;
    };

    let dt = time.delta_secs().min(0.05);
    let input_allowed = gameplay_input_allowed(chat_ui.input_active, overlay_state.settings_open);
    let mut move_input = Vec2::ZERO;
    let mut key_look_axes = Vec2::ZERO;
    if input_allowed {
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
        if keys.pressed(KeyCode::KeyQ) {
            key_look_axes.x -= 1.0;
        }
        if keys.pressed(KeyCode::KeyE) {
            key_look_axes.x += 1.0;
        }
        if keys.pressed(KeyCode::KeyR) {
            key_look_axes.y -= 1.0;
        }
        if keys.pressed(KeyCode::KeyF) {
            key_look_axes.y += 1.0;
        }
    }

    let right_drag = input_allowed && mouse_buttons.pressed(MouseButton::Right);
    let look_delta = compute_look_delta(raw_mouse, right_drag, key_look_axes, dt, &settings);

    let dir = player_tf.translation.normalize_or(Vec3::Y);
    let ground_r = surface_radius_at(dir, world_state.params.seed, world_state.params.radius);
    let is_grounded = player_tf.translation.length() <= ground_r + 1.35;
    let jump_pressed = input_allowed && keys.just_pressed(KeyCode::Space);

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
    net: Res<NetResource>,
    chat_ui: Res<ChatUiState>,
    overlay_state: Res<UiOverlayState>,
    mut world_state: ResMut<WorldState>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    local_visual_q: Query<&MeshMaterial3d<StandardMaterial>, With<LocalAvatarVisual>>,
) {
    if !gameplay_input_allowed(chat_ui.input_active, overlay_state.settings_open) {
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
        world_state.safe_mode = !world_state.safe_mode;
        avatar_changed = true;
    }

    if avatar_changed {
        let preset = AVATAR_PRESETS[world_state.avatar_preset_idx];
        let custom_rig = apply_local_avatar_visual(
            &preset,
            world_state.max_lod0_triangles,
            world_state.safe_mode,
            &mut materials,
            &local_visual_q,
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
    chat_ui: Res<ChatUiState>,
    overlay_state: Res<UiOverlayState>,
    mut world_state: ResMut<WorldState>,
    player_q: Query<&Transform, With<LocalPlayer>>,
) {
    if !gameplay_input_allowed(chat_ui.input_active, overlay_state.settings_open) {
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
    net: Res<NetResource>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut tf_q: Query<(&RemoteAvatarMarker, &mut Transform)>,
) {
    let dt = time.delta_secs().min(0.1);
    let lerp_factor = (dt * 12.0).clamp(0.0, 1.0);

    // Despawn avatars and floating nameplates for peers that disconnected.
    let stale_slots: Vec<u8> = remote_avatars
        .entities
        .keys()
        .copied()
        .filter(|slot| !remote_avatars.targets.contains_key(slot))
        .collect();
    for slot in stale_slots {
        if let Some(entity) = remote_avatars.entities.remove(&slot) {
            commands.entity(entity).despawn_recursive();
        }
        if let Some((plate_entity, _)) = remote_avatars.nameplates.remove(&slot) {
            commands.entity(plate_entity).despawn_recursive();
        }
    }

    // Spawn avatars + floating nameplates for newly observed peers.
    let to_spawn: Vec<(u8, Vec3, Quat)> = remote_avatars
        .targets
        .iter()
        .filter(|(slot, _)| !remote_avatars.entities.contains_key(slot))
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

/// Syncs CRDT `capsule_color` updates and `VOICE_ACTIVE` 3D halo visibility on remote avatars.
fn sync_remote_avatar_visuals_system(
    net: Res<NetResource>,
    remote_avatars: Res<RemoteAvatars>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    visual_q: Query<(&RemoteAvatarVisual, &MeshMaterial3d<StandardMaterial>)>,
    mut halo_q: Query<(&VoiceHaloMarker, &mut Visibility)>,
) {
    for (visual, mat_handle) in &visual_q {
        if let Some(profile) = remote_avatars
            .peer_ids
            .get(&visual.peer_slot)
            .and_then(|id| net.0.crdt.get_profile(id))
        {
            if let Some(mat) = materials.get_mut(&mat_handle.0) {
                let c = profile.capsule_color;
                mat.base_color = Color::srgba(c[0], c[1], c[2], c[3]);
            }
        }
    }

    for (halo, mut vis) in &mut halo_q {
        let speaking = remote_avatars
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
    net: Res<NetResource>,
    remote_avatars: Res<RemoteAvatars>,
    overlay_state: Res<UiOverlayState>,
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
    if overlay_state.photo_mode {
        for (_, _, _, mut vis) in &mut plate_q {
            *vis = Visibility::Hidden;
        }
        return;
    }

    let Ok((camera, camera_gtf)) = camera_q.get_single() else {
        return;
    };
    let cam_pos = camera_gtf.translation();

    let mut positions: HashMap<u8, (Vec3, Quat)> = HashMap::new();
    for (marker, tf) in &avatar_q {
        positions.insert(marker.peer_slot, (tf.translation, tf.rotation));
    }

    for (plate, mut node, mut bg, mut vis) in &mut plate_q {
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
            let speaking = remote_avatars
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
        let display_name = remote_avatars
            .peer_ids
            .get(&plate_text.peer_slot)
            .and_then(|id| net.0.crdt.get_profile(id))
            .filter(|p| !p.display_name.trim().is_empty())
            .map(|p| p.display_name)
            .unwrap_or_else(|| format!("Peer #{}", plate_text.peer_slot));

        let (speaking, emote) = remote_avatars
            .social
            .get(&plate_text.peer_slot)
            .map(|s| (s.voice_active, s.emote))
            .unwrap_or((false, EmoteKind::None));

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
         Avatar: [C] {}  |  [V] Safe Mode: {}  |  LOD0: {}\n\
         Move: WASD + Space  |  Orbit: Right-Drag or Q/E/R/F\n\
         Build: Left-Click/B Place  |  Tab Select  |  M Move  |  X Delete{}\n\
         Menu: [Esc] Settings  |  [F2] Photo Mode  |  [F12] Screenshot\n\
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
        world_state.max_lod0_triangles,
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

    #[test]
    fn look_delta_applies_sensitivity_keyboard_scale_and_invert_y() {
        let mut settings = ClientSettings {
            mouse_sensitivity: 0.01,
            keyboard_look_scale: 2.0,
            invert_y: false,
            ..ClientSettings::default()
        };

        let normal = compute_look_delta(
            Vec2::new(10.0, -20.0),
            true,
            Vec2::new(1.0, 1.0),
            0.5,
            &settings,
        );
        assert!((normal.x - (0.1 + 1.8)).abs() < 1e-5);
        assert!((normal.y - (-0.2 + 1.2)).abs() < 1e-5);

        settings.invert_y = true;
        let inverted = compute_look_delta(
            Vec2::new(10.0, -20.0),
            true,
            Vec2::new(1.0, 1.0),
            0.5,
            &settings,
        );
        assert!((inverted.x - normal.x).abs() < 1e-5);
        assert!((inverted.y + normal.y).abs() < 1e-5);

        let no_drag =
            compute_look_delta(Vec2::new(100.0, 100.0), false, Vec2::ZERO, 0.5, &settings);
        assert_eq!(no_drag, Vec2::ZERO);
    }

    #[test]
    fn escape_precedence_closes_chat_without_opening_settings() {
        // Active chat or chat-consumed Escape must not toggle settings on the same frame.
        assert!(!resolve_escape_press(true, false, false));
        assert!(!resolve_escape_press(false, true, false));
        // When chat is inactive and did not consume Escape, settings toggles cleanly.
        assert!(resolve_escape_press(false, false, false));
        assert!(!resolve_escape_press(false, false, true));

        assert!(gameplay_input_allowed(false, false));
        assert!(!gameplay_input_allowed(true, false));
        assert!(!gameplay_input_allowed(false, true));
    }

    #[test]
    fn lod0_budget_updates_control_custom_rig_eligibility() {
        let explorer = AVATAR_PRESETS[1]; // 14,500 tris
        let showcase = AVATAR_PRESETS[2]; // 65,000 tris

        let mut settings = ClientSettings::default(); // 20,000 tris
        assert!(preset_uses_custom_rig(
            &explorer,
            settings.max_lod0_triangles,
            false,
            true
        ));
        assert!(!preset_uses_custom_rig(
            &showcase,
            settings.max_lod0_triangles,
            false,
            true
        ));

        // Raising budget to 70,000 enables the 65k Showcase VRM preset.
        settings.step_lod0_budget(1); // 35,000
        settings.step_lod0_budget(1); // 70,000
        assert!(preset_uses_custom_rig(
            &showcase,
            settings.max_lod0_triangles,
            false,
            true
        ));

        // Lowering budget to 10,000 forces the 14.5k Explorer glTF into capsule_fallback.
        settings.max_lod0_triangles = 10_000;
        assert!(!preset_uses_custom_rig(
            &explorer,
            settings.max_lod0_triangles,
            false,
            true
        ));
    }

    #[test]
    fn settings_toggle_and_photo_mode_systems_update_visibility() {
        let mut app = App::new();
        app.insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(ChatUiState::default())
            .insert_resource(UiOverlayState::default())
            .insert_resource(WorldState {
                params: PlanetParams::default(),
                planet_built_for: None,
                mode_label: "OFFLINE",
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
                local_display_name: "Test".to_string(),
                avatar_preset_idx: 2, // Showcase VRM (65k tris)
                max_lod0_triangles: DEFAULT_MAX_LOD0_TRIANGLES,
                safe_mode: false,
                local_voice_active: false,
                local_emote: EmoteKind::None,
                local_emote_timer: 0.0,
            })
            .insert_resource(ClientSettings::default())
            .insert_resource(Assets::<StandardMaterial>::default())
            .add_systems(
                Update,
                (
                    settings_menu_toggle_system,
                    apply_client_settings_system,
                    photo_mode_and_screenshot_system,
                )
                    .chain(),
            );

        let settings_root = app
            .world_mut()
            .spawn((SettingsOverlayRoot, Visibility::Hidden))
            .id();
        let hud_entity = app
            .world_mut()
            .spawn((PhotoModeHideable, Visibility::Inherited))
            .id();
        let cam_entity = app
            .world_mut()
            .spawn((
                OrbitCamera,
                Projection::Perspective(PerspectiveProjection::default()),
            ))
            .id();
        let player_entity = app
            .world_mut()
            .spawn(LocalPlayer {
                controller: SphericalController::new_for_sphere(
                    Vec3::new(0.0, 34.0, 0.0),
                    Vec3::ZERO,
                ),
            })
            .id();
        let mat_handle = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        app.world_mut()
            .spawn((LocalAvatarVisual, MeshMaterial3d(mat_handle.clone())));

        // 1. Escape consumed by chat does not open settings.
        app.world_mut()
            .resource_mut::<UiOverlayState>()
            .escape_consumed_by_chat = true;
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Escape);
        app.update();
        assert!(!app.world().resource::<UiOverlayState>().settings_open);
        assert_eq!(
            *app.world().get::<Visibility>(settings_root).unwrap(),
            Visibility::Hidden
        );

        // 2. Escape when chat is inactive opens settings.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut()
            .resource_mut::<UiOverlayState>()
            .escape_consumed_by_chat = false;
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Escape);
        app.update();
        assert!(app.world().resource::<UiOverlayState>().settings_open);
        assert_eq!(
            *app.world().get::<Visibility>(settings_root).unwrap(),
            Visibility::Visible
        );

        // 3. Updating ClientSettings syncs FOV, boom distance, LOD0 budget, and avatar material.
        {
            let mut settings = app.world_mut().resource_mut::<ClientSettings>();
            settings.fov_degrees = 85.0;
            settings.camera_boom_distance = 9.5;
            settings.max_lod0_triangles = 70_000;
        }
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.update();
        let Projection::Perspective(proj) = app.world().get::<Projection>(cam_entity).unwrap()
        else {
            panic!("expected perspective projection");
        };
        assert!((proj.fov - 85.0_f32.to_radians()).abs() < 1e-5);
        let player = app.world().get::<LocalPlayer>(player_entity).unwrap();
        assert!((player.controller.boom_distance - 9.5).abs() < 1e-5);
        assert_eq!(
            app.world().resource::<WorldState>().max_lod0_triangles,
            70_000
        );
        let mat = app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(&mat_handle)
            .unwrap();
        assert!((mat.metallic - 0.35).abs() < 1e-5);

        // 4. F2 toggles PhotoModeHideable visibility cleanly.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::F2);
        app.update();
        assert!(app.world().resource::<UiOverlayState>().photo_mode);
        assert_eq!(
            *app.world().get::<Visibility>(hud_entity).unwrap(),
            Visibility::Hidden
        );

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::F2);
        app.update();
        assert!(!app.world().resource::<UiOverlayState>().photo_mode);
        assert_eq!(
            *app.world().get::<Visibility>(hud_entity).unwrap(),
            Visibility::Inherited
        );
    }
}
