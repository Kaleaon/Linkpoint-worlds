//! Playable Bevy 3D viewport integrating:
//! - Deterministic spherical planetoid (`planet`) + Rapier trimesh collider with zero global gravity
//! - `SphericalController` parallel-transport movement & clamped gimbal-free orbit camera
//! - Persistent `WorldCrdt` (`LoroDoc`) primitive prop building (spawn, select, move, delete)
//! - Serverless `iroh` P2P session (`NetHandle`) with 32-byte `AvatarPacket` datagrams

use std::collections::{HashMap, HashSet, VecDeque};

use bevy::app::AppExit;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::MouseMotion;
use bevy::input::ButtonState;
use bevy::prelude::*;
use bevy::window::{PrimaryWindow, WindowCloseRequested};
use bevy_rapier3d::prelude::*;
use loro::TreeID;

use crate::build_tools::{
    apply_rotate_drag, apply_scale_drag, apply_translate_drag, compute_duplicate_position,
    gizmo_axes_for_mode, pick_gizmo_axis, ray_axis_param, ray_plane_hit, BuildToolsState,
    GizmoAxis, GizmoDragState, GizmoMode, InspectorField, InspectorUiState, COLOR_PALETTE,
};
use crate::controller::{SphericalController, StepInput};
use crate::crdt::{PeerProfile, PropKind, SceneProp};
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
            safe_mode: false,
            local_voice_active: false,
            local_emote: EmoteKind::None,
            local_emote_timer: 0.0,
        })
        .insert_resource(NetResource(net_handle))
        .insert_resource(SyncedProps::default())
        .insert_resource(RemoteAvatars::default())
        .insert_resource(ChatUiState::default())
        .insert_resource(BuildToolsState::default())
        .insert_resource(InspectorUiState::default())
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
            (
                configure_rapier_zero_gravity,
                setup_scene,
                setup_hud,
                setup_inspector_ui,
            ),
        )
        .add_systems(
            Update,
            (
                (
                    poll_network_events,
                    chat_input_system,
                    inspector_text_input_system,
                    rebuild_planet_if_needed,
                    player_controller_system,
                    emote_and_avatar_input_system,
                    placement_reticle_system,
                    inspector_ui_interaction_system,
                    gizmo_interaction_and_draw_system,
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
                    update_inspector_ui_system,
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

#[derive(Component)]
struct InspectorPanelRoot;

#[derive(Component)]
struct InspectorHeaderText;

#[derive(Component)]
struct InspectorFieldButton {
    field: InspectorField,
}

#[derive(Component)]
struct InspectorFieldValueText {
    field: InspectorField,
}

#[derive(Component)]
struct InspectorNudgeButton {
    field: InspectorField,
    delta_sign: f32,
}

#[derive(Component)]
struct InspectorSwatchButton {
    color: [f32; 4],
}

#[derive(Component)]
struct InspectorModeButton {
    mode: GizmoMode,
}

#[derive(Component)]
struct InspectorSnapButton;

#[derive(Component)]
struct InspectorSnapText;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorAction {
    Duplicate,
    Undo,
    Redo,
    Delete,
}

#[derive(Component)]
struct InspectorActionButton(InspectorAction);

/// Returns `true` whenever world/build keyboard shortcuts must be suppressed because
/// chat input or an Object Inspector numeric field currently has keyboard focus.
pub fn build_shortcuts_blocked(chat_active: bool, inspector_focused: bool) -> bool {
    chat_active || inspector_focused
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
}

fn setup_inspector_ui(mut commands: Commands) {
    commands
        .spawn((
            InspectorPanelRoot,
            Interaction::default(),
            Node {
                position_type: PositionType::Absolute,
                top: Val::Px(12.0),
                right: Val::Px(12.0),
                width: Val::Px(292.0),
                padding: UiRect::all(Val::Px(10.0)),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(4.0),
                ..default()
            },
            BackgroundColor(Color::srgba(0.05, 0.07, 0.14, 0.88)),
            Visibility::Hidden,
        ))
        .with_children(|panel| {
            panel.spawn((
                InspectorHeaderText,
                Text::new("Object Inspector [I]\nNo prop selected"),
                TextFont {
                    font_size: 13.0,
                    ..default()
                },
                TextColor(Color::srgb(0.95, 0.97, 1.0)),
            ));

            // Gizmo mode & snap toggle row.
            panel
                .spawn(Node {
                    flex_direction: FlexDirection::Row,
                    column_gap: Val::Px(4.0),
                    margin: UiRect::vertical(Val::Px(3.0)),
                    ..default()
                })
                .with_children(|row| {
                    for mode in [GizmoMode::Translate, GizmoMode::Rotate, GizmoMode::Scale] {
                        row.spawn((
                            Button,
                            InspectorModeButton { mode },
                            Node {
                                padding: UiRect::axes(Val::Px(6.0), Val::Px(3.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.16, 0.22, 0.34)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                Text::new(mode.short_label()),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::WHITE),
                            ));
                        });
                    }

                    row.spawn((
                        Button,
                        InspectorSnapButton,
                        Node {
                            padding: UiRect::axes(Val::Px(6.0), Val::Px(3.0)),
                            ..default()
                        },
                        BackgroundColor(Color::srgb(0.16, 0.22, 0.34)),
                    ))
                    .with_children(|btn| {
                        btn.spawn((
                            InspectorSnapText,
                            Text::new("Snap: OFF"),
                            TextFont {
                                font_size: 12.0,
                                ..default()
                            },
                            TextColor(Color::WHITE),
                        ));
                    });
                });

            // Numeric fields for Position, Euler Rotation, Scale, and RGBA Color.
            for field in InspectorField::ALL {
                panel
                    .spawn(Node {
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(4.0),
                        ..default()
                    })
                    .with_children(|row| {
                        row.spawn((
                            Text::new(field.label()),
                            Node {
                                width: Val::Px(62.0),
                                ..default()
                            },
                            TextFont {
                                font_size: 12.0,
                                ..default()
                            },
                            TextColor(Color::srgb(0.82, 0.88, 0.96)),
                        ));

                        row.spawn((
                            Button,
                            InspectorNudgeButton {
                                field,
                                delta_sign: -1.0,
                            },
                            Node {
                                width: Val::Px(22.0),
                                justify_content: JustifyContent::Center,
                                padding: UiRect::vertical(Val::Px(2.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.18, 0.22, 0.32)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                Text::new("-"),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::WHITE),
                            ));
                        });

                        row.spawn((
                            Button,
                            InspectorFieldButton { field },
                            Node {
                                flex_grow: 1.0,
                                padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
                                justify_content: JustifyContent::FlexEnd,
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.10, 0.13, 0.22)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                InspectorFieldValueText { field },
                                Text::new("0.00"),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::srgb(0.95, 0.98, 1.0)),
                            ));
                        });

                        row.spawn((
                            Button,
                            InspectorNudgeButton {
                                field,
                                delta_sign: 1.0,
                            },
                            Node {
                                width: Val::Px(22.0),
                                justify_content: JustifyContent::Center,
                                padding: UiRect::vertical(Val::Px(2.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.18, 0.22, 0.32)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                Text::new("+"),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::WHITE),
                            ));
                        });
                    });
            }

            // Color palette swatches row.
            panel
                .spawn(Node {
                    flex_direction: FlexDirection::Row,
                    column_gap: Val::Px(4.0),
                    margin: UiRect::top(Val::Px(4.0)),
                    ..default()
                })
                .with_children(|row| {
                    for &(_, rgba) in COLOR_PALETTE {
                        row.spawn((
                            Button,
                            InspectorSwatchButton { color: rgba },
                            Node {
                                width: Val::Px(28.0),
                                height: Val::Px(22.0),
                                ..default()
                            },
                            BackgroundColor(Color::srgba(rgba[0], rgba[1], rgba[2], rgba[3])),
                        ));
                    }
                });

            // Quick action buttons row.
            panel
                .spawn(Node {
                    flex_direction: FlexDirection::Row,
                    column_gap: Val::Px(4.0),
                    margin: UiRect::top(Val::Px(4.0)),
                    ..default()
                })
                .with_children(|row| {
                    for (action, label) in [
                        (InspectorAction::Duplicate, "Dup"),
                        (InspectorAction::Undo, "Undo"),
                        (InspectorAction::Redo, "Redo"),
                        (InspectorAction::Delete, "Del"),
                    ] {
                        row.spawn((
                            Button,
                            InspectorActionButton(action),
                            Node {
                                flex_grow: 1.0,
                                justify_content: JustifyContent::Center,
                                padding: UiRect::vertical(Val::Px(4.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.18, 0.24, 0.36)),
                        ))
                        .with_children(|btn| {
                            btn.spawn((
                                Text::new(label),
                                TextFont {
                                    font_size: 12.0,
                                    ..default()
                                },
                                TextColor(Color::WHITE),
                            ));
                        });
                    }
                });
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
    inspector_ui: Res<InspectorUiState>,
    mut chat_ui: ResMut<ChatUiState>,
) {
    if inspector_ui.is_text_focused() {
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

fn apply_inspector_field_value(
    net: &NetHandle,
    world_state: &mut WorldState,
    field: InspectorField,
    value: f32,
) {
    if !value.is_finite() {
        world_state.status_line = "Inspector value must be finite".to_string();
        return;
    }
    let Some(id) = world_state.selected_prop else {
        return;
    };
    let Some(prop) = net.crdt.get_prop(id) else {
        world_state.selected_prop = None;
        return;
    };
    let (pos, rot, scale, color) = field.apply_to_prop(&prop, value);
    let res = if field.is_color() {
        net.crdt.recolor_prop(id, color)
    } else {
        net.crdt.transform_prop(id, pos, rot, scale)
    };
    match res {
        Ok(()) => {
            world_state.crdt_dirty = true;
            world_state.mark_autosave_dirty();
            world_state.status_line = format!("Updated {}", field.label());
        }
        Err(err) => {
            world_state.status_line = format!("Inspector update failed: {err}");
        }
    }
}

fn inspector_text_input_system(
    keys: Res<ButtonInput<KeyCode>>,
    mut key_events: EventReader<KeyboardInput>,
    net: Res<NetResource>,
    chat_ui: Res<ChatUiState>,
    mut world_state: ResMut<WorldState>,
    mut inspector_ui: ResMut<InspectorUiState>,
) {
    if chat_ui.input_active || !inspector_ui.is_text_focused() {
        key_events.clear();
        return;
    }

    let Some(field) = inspector_ui.focused_field else {
        key_events.clear();
        return;
    };

    if keys.just_pressed(KeyCode::Escape) {
        inspector_ui.clear_focus();
        key_events.clear();
        return;
    }

    let commit_enter = keys.just_pressed(KeyCode::Enter);
    let commit_tab = keys.just_pressed(KeyCode::Tab);
    if commit_enter || commit_tab {
        if let Ok(parsed) = inspector_ui.edit_buffer.trim().parse::<f32>() {
            apply_inspector_field_value(&net.0, &mut world_state, field, parsed);
        } else {
            world_state.status_line = format!("Invalid number for {}", field.label());
        }
        if commit_tab {
            let next_field = field.next();
            inspector_ui.focused_field = Some(next_field);
            inspector_ui.edit_buffer = world_state
                .selected_prop
                .and_then(|id| net.0.crdt.get_prop(id))
                .map(|p| format!("{:.2}", next_field.read_from_prop(&p)))
                .unwrap_or_default();
        } else {
            inspector_ui.clear_focus();
        }
        key_events.clear();
        return;
    }

    for ev in key_events.read() {
        if ev.state != ButtonState::Pressed {
            continue;
        }
        match &ev.logical_key {
            Key::Backspace => {
                inspector_ui.edit_buffer.pop();
            }
            Key::Character(s) => {
                for ch in s.chars() {
                    if (ch.is_ascii_digit() || ch == '.' || ch == '-')
                        && inspector_ui.edit_buffer.len() < 16
                    {
                        inspector_ui.edit_buffer.push(ch);
                    }
                }
            }
            _ => {}
        }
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
    (world_state, chat_ui, inspector_ui): (
        Res<WorldState>,
        Res<ChatUiState>,
        Res<InspectorUiState>,
    ),
    mut player_q: Query<(&mut LocalPlayer, &mut Transform, &mut Velocity)>,
    mut camera_q: Query<&mut Transform, (With<OrbitCamera>, Without<LocalPlayer>)>,
) {
    let Ok((mut player, mut player_tf, mut velocity)) = player_q.get_single_mut() else {
        return;
    };

    let dt = time.delta_secs().min(0.05);
    let shortcuts_blocked =
        build_shortcuts_blocked(chat_ui.input_active, inspector_ui.is_text_focused());
    let has_selection = world_state.selected_prop.is_some();
    let shift_held = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);

    let mut move_input = Vec2::ZERO;
    if !shortcuts_blocked {
        if keys.pressed(KeyCode::KeyW) || keys.pressed(KeyCode::ArrowUp) {
            move_input.y += 1.0;
        }
        if (!has_selection && keys.pressed(KeyCode::KeyS)) || keys.pressed(KeyCode::ArrowDown) {
            move_input.y -= 1.0;
        }
        if (!(has_selection && shift_held) && keys.pressed(KeyCode::KeyD))
            || keys.pressed(KeyCode::ArrowRight)
        {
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
    // `R` is gated off while a prop is selected so it cleanly switches to Rotate gizmo mode.
    if !shortcuts_blocked {
        if keys.pressed(KeyCode::KeyQ) {
            look_delta.x -= 1.8 * dt;
        }
        if keys.pressed(KeyCode::KeyE) {
            look_delta.x += 1.8 * dt;
        }
        if !has_selection && keys.pressed(KeyCode::KeyR) {
            look_delta.y -= 1.2 * dt;
        }
        if keys.pressed(KeyCode::KeyF) {
            look_delta.y += 1.2 * dt;
        }
    }

    let dir = player_tf.translation.normalize_or(Vec3::Y);
    let ground_r = surface_radius_at(dir, world_state.params.seed, world_state.params.radius);
    let is_grounded = player_tf.translation.length() <= ground_r + 1.35;
    let jump_pressed = !shortcuts_blocked && keys.just_pressed(KeyCode::Space);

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
    (chat_ui, inspector_ui): (Res<ChatUiState>, Res<InspectorUiState>),
    mut world_state: ResMut<WorldState>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    local_visual_q: Query<&MeshMaterial3d<StandardMaterial>, With<LocalAvatarVisual>>,
) {
    if build_shortcuts_blocked(chat_ui.input_active, inspector_ui.is_text_focused()) {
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

fn execute_duplicate_selected(net: &NetHandle, world_state: &mut WorldState) {
    let Some(id) = world_state.selected_prop else {
        return;
    };
    let Some(prop) = net.crdt.get_prop(id) else {
        world_state.selected_prop = None;
        return;
    };
    let new_pos =
        compute_duplicate_position(Vec3::from_array(prop.pos), Vec3::from_array(prop.scale));
    match net.crdt.duplicate_prop(id, new_pos.to_array()) {
        Ok(new_id) => {
            world_state.selected_prop = Some(new_id);
            world_state.crdt_dirty = true;
            world_state.mark_autosave_dirty();
            world_state.status_line = format!("Duplicated {}", prop.kind.label());
        }
        Err(err) => {
            world_state.status_line = format!("Duplicate failed: {err}");
        }
    }
}

fn execute_undo(net: &NetHandle, world_state: &mut WorldState, build_tools: &mut BuildToolsState) {
    build_tools.active_drag = None;
    match net.crdt.undo() {
        Ok(true) => {
            if let Some(id) = world_state.selected_prop {
                if net.crdt.get_prop(id).is_none() {
                    world_state.selected_prop = None;
                }
            }
            world_state.crdt_dirty = true;
            world_state.mark_autosave_dirty();
            world_state.status_line = "Undid last build action".to_string();
        }
        Ok(false) => {
            world_state.status_line = "Nothing to undo".to_string();
        }
        Err(err) => {
            world_state.status_line = format!("Undo failed: {err}");
        }
    }
}

fn execute_redo(net: &NetHandle, world_state: &mut WorldState, build_tools: &mut BuildToolsState) {
    build_tools.active_drag = None;
    match net.crdt.redo() {
        Ok(true) => {
            if let Some(id) = world_state.selected_prop {
                if net.crdt.get_prop(id).is_none() {
                    world_state.selected_prop = None;
                }
            }
            world_state.crdt_dirty = true;
            world_state.mark_autosave_dirty();
            world_state.status_line = "Redid build action".to_string();
        }
        Ok(false) => {
            world_state.status_line = "Nothing to redo".to_string();
        }
        Err(err) => {
            world_state.status_line = format!("Redo failed: {err}");
        }
    }
}

fn execute_delete_selected(
    net: &NetHandle,
    world_state: &mut WorldState,
    build_tools: &mut BuildToolsState,
) {
    build_tools.active_drag = None;
    if let Some(id) = world_state.selected_prop.take() {
        if net.crdt.delete_prop(id).is_ok() {
            world_state.crdt_dirty = true;
            world_state.mark_autosave_dirty();
            world_state.status_line = "Deleted selected prop".to_string();
        }
    }
}

#[allow(clippy::type_complexity)]
fn inspector_ui_interaction_system(
    net: Res<NetResource>,
    (mut world_state, mut build_tools, mut inspector_ui): (
        ResMut<WorldState>,
        ResMut<BuildToolsState>,
        ResMut<InspectorUiState>,
    ),
    panel_q: Query<&Interaction, With<InspectorPanelRoot>>,
    field_btns: Query<(&Interaction, &InspectorFieldButton), Changed<Interaction>>,
    nudge_btns: Query<(&Interaction, &InspectorNudgeButton), Changed<Interaction>>,
    swatch_btns: Query<(&Interaction, &InspectorSwatchButton), Changed<Interaction>>,
    (mode_btns, snap_btns, action_btns, all_btns): (
        Query<(&Interaction, &InspectorModeButton), Changed<Interaction>>,
        Query<&Interaction, (With<InspectorSnapButton>, Changed<Interaction>)>,
        Query<(&Interaction, &InspectorActionButton), Changed<Interaction>>,
        Query<&Interaction, With<Button>>,
    ),
) {
    if !inspector_ui.open {
        inspector_ui.pointer_over_ui = false;
        return;
    }

    let panel_hovered = panel_q
        .get_single()
        .is_ok_and(|i| matches!(i, Interaction::Hovered | Interaction::Pressed));
    let any_btn_hovered = all_btns
        .iter()
        .any(|i| matches!(i, Interaction::Hovered | Interaction::Pressed));
    inspector_ui.pointer_over_ui = panel_hovered || any_btn_hovered;

    for (interaction, btn) in &mode_btns {
        if *interaction == Interaction::Pressed {
            build_tools.gizmo_mode = btn.mode;
            world_state.status_line = format!("Gizmo mode: {}", btn.mode.label());
        }
    }

    for interaction in &snap_btns {
        if *interaction == Interaction::Pressed {
            build_tools.snap_enabled = !build_tools.snap_enabled;
            world_state.status_line = format!(
                "Snap: {}",
                if build_tools.snap_enabled {
                    "ON"
                } else {
                    "OFF"
                }
            );
        }
    }

    for (interaction, btn) in &field_btns {
        if *interaction == Interaction::Pressed {
            if let Some(prop) = world_state
                .selected_prop
                .and_then(|id| net.0.crdt.get_prop(id))
            {
                inspector_ui.focused_field = Some(btn.field);
                inspector_ui.edit_buffer = format!("{:.2}", btn.field.read_from_prop(&prop));
            }
        }
    }

    for (interaction, btn) in &nudge_btns {
        if *interaction == Interaction::Pressed {
            inspector_ui.clear_focus();
            if let Some(prop) = world_state
                .selected_prop
                .and_then(|id| net.0.crdt.get_prop(id))
            {
                let cur = btn.field.read_from_prop(&prop);
                let next = cur + btn.delta_sign * btn.field.nudge_step(build_tools.snap_enabled);
                apply_inspector_field_value(&net.0, &mut world_state, btn.field, next);
            }
        }
    }

    for (interaction, swatch) in &swatch_btns {
        if *interaction == Interaction::Pressed {
            inspector_ui.clear_focus();
            if let Some(id) = world_state.selected_prop {
                if net.0.crdt.recolor_prop(id, swatch.color).is_ok() {
                    world_state.crdt_dirty = true;
                    world_state.mark_autosave_dirty();
                    world_state.status_line = "Updated prop color".to_string();
                }
            }
        }
    }

    for (interaction, btn) in &action_btns {
        if *interaction == Interaction::Pressed {
            inspector_ui.clear_focus();
            match btn.0 {
                InspectorAction::Duplicate => execute_duplicate_selected(&net.0, &mut world_state),
                InspectorAction::Undo => {
                    execute_undo(&net.0, &mut world_state, &mut build_tools);
                }
                InspectorAction::Redo => {
                    execute_redo(&net.0, &mut world_state, &mut build_tools);
                }
                InspectorAction::Delete => {
                    execute_delete_selected(&net.0, &mut world_state, &mut build_tools);
                }
            }
        }
    }
}

fn gizmo_interaction_and_draw_system(
    (keys, mouse_buttons): (Res<ButtonInput<KeyCode>>, Res<ButtonInput<MouseButton>>),
    (net, synced, chat_ui, inspector_ui): (
        Res<NetResource>,
        Res<SyncedProps>,
        Res<ChatUiState>,
        Res<InspectorUiState>,
    ),
    (mut world_state, mut build_tools): (ResMut<WorldState>, ResMut<BuildToolsState>),
    window_q: Query<&Window, With<PrimaryWindow>>,
    camera_q: Query<(&Camera, &GlobalTransform), With<OrbitCamera>>,
    mut tf_q: Query<&mut Transform>,
    mut gizmos: Gizmos,
) {
    let Some(prop_id) = world_state.selected_prop else {
        build_tools.hovered_axis = None;
        build_tools.active_drag = None;
        return;
    };
    let Some(prop) = net.0.crdt.get_prop(prop_id) else {
        world_state.selected_prop = None;
        build_tools.hovered_axis = None;
        build_tools.active_drag = None;
        return;
    };

    let cursor_ray = window_q
        .get_single()
        .ok()
        .and_then(|w| w.cursor_position())
        .and_then(|cursor| {
            camera_q
                .get_single()
                .ok()
                .and_then(|(cam, cam_gtf)| cam.viewport_to_world(cam_gtf, cursor).ok())
        });

    let cam_pos = camera_q
        .get_single()
        .map(|(_, gtf)| gtf.translation())
        .unwrap_or(Vec3::ZERO);

    let (origin, rot, scale) = if let Some(drag) = &build_tools.active_drag {
        if drag.prop_id == prop_id {
            (drag.current_pos, drag.current_rot, drag.current_scale)
        } else {
            (
                Vec3::from_array(prop.pos),
                Quat::from_array(prop.rot).normalize(),
                Vec3::from_array(prop.scale),
            )
        }
    } else {
        (
            Vec3::from_array(prop.pos),
            Quat::from_array(prop.rot).normalize(),
            Vec3::from_array(prop.scale),
        )
    };

    let handle_len = (cam_pos.distance(origin) * 0.14).clamp(1.2, 4.5);
    let axes = gizmo_axes_for_mode(build_tools.gizmo_mode, origin, rot);
    let shift_held = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let snap_active = build_tools.snap_enabled ^ shift_held;
    let blocked = build_shortcuts_blocked(chat_ui.input_active, inspector_ui.is_text_focused());

    if let Some(mut drag) = build_tools.active_drag.take() {
        if keys.just_pressed(KeyCode::Escape) {
            if let Some(&(entity, _)) = synced.entities.get(&drag.prop_id) {
                if let Ok(mut tf) = tf_q.get_mut(entity) {
                    tf.translation = drag.initial_pos;
                    tf.rotation = drag.initial_rot;
                    tf.scale = drag.initial_scale;
                }
            }
            world_state.status_line = "Cancelled gizmo drag".to_string();
        } else if mouse_buttons.pressed(MouseButton::Left) {
            if let Some(ray) = cursor_ray {
                match drag.mode {
                    GizmoMode::Translate => {
                        if let Some(param) = ray_axis_param(ray, drag.initial_pos, drag.axis_dir) {
                            let step = snap_active.then_some(build_tools.snap_grid_m);
                            drag.current_pos = apply_translate_drag(
                                drag.initial_pos,
                                drag.axis_dir,
                                param - drag.start_axis_param,
                                step,
                            );
                        }
                    }
                    GizmoMode::Rotate => {
                        if let Some(hit) = ray_plane_hit(ray, drag.initial_pos, drag.axis_dir) {
                            let cur_vec = (hit - drag.initial_pos).normalize_or_zero();
                            if cur_vec.length_squared() > 0.25 {
                                let sin_a = drag.start_ring_vec.cross(cur_vec).dot(drag.axis_dir);
                                let cos_a = drag.start_ring_vec.dot(cur_vec).clamp(-1.0, 1.0);
                                let delta_rad = sin_a.atan2(cos_a);
                                let step = snap_active.then_some(build_tools.snap_angle_deg);
                                drag.current_rot = apply_rotate_drag(
                                    drag.initial_rot,
                                    drag.axis_dir,
                                    delta_rad,
                                    step,
                                );
                            }
                        }
                    }
                    GizmoMode::Scale => {
                        if let Some(param) = ray_axis_param(ray, drag.initial_pos, drag.axis_dir) {
                            let step = snap_active.then_some(build_tools.snap_scale_step);
                            drag.current_scale = apply_scale_drag(
                                drag.initial_scale,
                                drag.axis,
                                param - drag.start_axis_param,
                                step,
                            );
                        }
                    }
                }
                if let Some(&(entity, _)) = synced.entities.get(&drag.prop_id) {
                    if let Ok(mut tf) = tf_q.get_mut(entity) {
                        tf.translation = drag.current_pos;
                        tf.rotation = drag.current_rot;
                        tf.scale = drag.current_scale;
                    }
                }
            }
            build_tools.active_drag = Some(drag);
        } else {
            // Pointer released: commit one grouped undo entry to WorldCrdt.
            let changed = drag.current_pos.distance_squared(drag.initial_pos) > 1e-6
                || drag.current_rot.angle_between(drag.initial_rot) > 1e-4
                || drag.current_scale.distance_squared(drag.initial_scale) > 1e-6;
            if changed {
                let _ = net.0.crdt.begin_undo_gesture();
                let res = net.0.crdt.transform_prop(
                    drag.prop_id,
                    drag.current_pos.to_array(),
                    drag.current_rot.to_array(),
                    drag.current_scale.to_array(),
                );
                net.0.crdt.end_undo_gesture();
                match res {
                    Ok(()) => {
                        world_state.crdt_dirty = true;
                        world_state.mark_autosave_dirty();
                        world_state.status_line = format!(
                            "Committed {} ({})",
                            drag.mode.short_label(),
                            drag.axis.label()
                        );
                    }
                    Err(err) => {
                        world_state.status_line = format!("Transform commit failed: {err}");
                    }
                }
            }
        }
    } else if !blocked && !inspector_ui.pointer_over_ui {
        build_tools.hovered_axis = cursor_ray
            .and_then(|ray| pick_gizmo_axis(ray, origin, axes, build_tools.gizmo_mode, handle_len));

        if mouse_buttons.just_pressed(MouseButton::Left) {
            if let (Some(axis), Some(ray)) = (build_tools.hovered_axis, cursor_ray) {
                let axis_dir = axes[axis.index()].normalize_or(Vec3::X);
                let start_axis_param = ray_axis_param(ray, origin, axis_dir).unwrap_or(0.0);
                let start_ring_vec = ray_plane_hit(ray, origin, axis_dir)
                    .map(|hit| (hit - origin).normalize_or(Vec3::X))
                    .unwrap_or(Vec3::X);
                build_tools.active_drag = Some(GizmoDragState {
                    prop_id,
                    mode: build_tools.gizmo_mode,
                    axis,
                    axis_dir,
                    initial_pos: origin,
                    initial_rot: rot,
                    initial_scale: scale,
                    current_pos: origin,
                    current_rot: rot,
                    current_scale: scale,
                    start_axis_param,
                    start_ring_vec,
                });
            }
        }
    } else {
        build_tools.hovered_axis = None;
    }

    // Draw selection bounding wireframe and active 3D gizmo handles.
    let (draw_pos, draw_rot, draw_scale) = if let Some(drag) = &build_tools.active_drag {
        (drag.current_pos, drag.current_rot, drag.current_scale)
    } else {
        (origin, rot, scale)
    };
    let draw_axes = gizmo_axes_for_mode(build_tools.gizmo_mode, draw_pos, draw_rot);
    gizmos.cuboid(
        Transform {
            translation: draw_pos,
            rotation: draw_rot,
            scale: draw_scale * 1.06,
        },
        Color::srgba(1.0, 0.92, 0.35, 0.75),
    );

    let active_axis = build_tools
        .active_drag
        .as_ref()
        .map(|d| d.axis)
        .or(build_tools.hovered_axis);

    for axis in GizmoAxis::ALL {
        let dir = draw_axes[axis.index()].normalize_or(Vec3::X);
        let color = if active_axis == Some(axis) {
            Color::srgb(1.0, 0.96, 0.35)
        } else {
            axis.base_color()
        };
        match build_tools.gizmo_mode {
            GizmoMode::Translate => {
                gizmos.arrow(draw_pos, draw_pos + dir * handle_len, color);
            }
            GizmoMode::Rotate => {
                let ring_rot = Quat::from_rotation_arc(Vec3::Z, dir);
                gizmos.circle(Isometry3d::new(draw_pos, ring_rot), handle_len, color);
            }
            GizmoMode::Scale => {
                let tip = draw_pos + dir * handle_len;
                gizmos.line(draw_pos, tip, color);
                gizmos.cuboid(
                    Transform::from_translation(tip)
                        .with_rotation(draw_rot)
                        .with_scale(Vec3::splat(handle_len * 0.12)),
                    color,
                );
            }
        }
    }
}

fn prop_editing_system(
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    net: Res<NetResource>,
    chat_ui: Res<ChatUiState>,
    (mut world_state, mut build_tools, mut inspector_ui): (
        ResMut<WorldState>,
        ResMut<BuildToolsState>,
        ResMut<InspectorUiState>,
    ),
    player_q: Query<&Transform, With<LocalPlayer>>,
) {
    if build_shortcuts_blocked(chat_ui.input_active, inspector_ui.is_text_focused()) {
        return;
    }

    let ctrl_held = keys.pressed(KeyCode::ControlLeft)
        || keys.pressed(KeyCode::ControlRight)
        || keys.pressed(KeyCode::SuperLeft)
        || keys.pressed(KeyCode::SuperRight);
    let shift_held = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);

    // Toggle numeric Object Inspector overlay (`I`).
    if keys.just_pressed(KeyCode::KeyI) && !ctrl_held {
        inspector_ui.open = !inspector_ui.open;
        if !inspector_ui.open {
            inspector_ui.clear_focus();
        }
        world_state.status_line = format!(
            "Object Inspector: {}",
            if inspector_ui.open { "OPEN" } else { "CLOSED" }
        );
    }

    // Toggle persistent grid/angle/scale snapping (`K`).
    if keys.just_pressed(KeyCode::KeyK) && !ctrl_held {
        build_tools.snap_enabled = !build_tools.snap_enabled;
        world_state.status_line = format!(
            "Snap: {}",
            if build_tools.snap_enabled {
                "ON"
            } else {
                "OFF"
            }
        );
    }

    // Undo (`Ctrl+Z`) and Redo (`Ctrl+Y` or `Ctrl+Shift+Z`).
    if ctrl_held && keys.just_pressed(KeyCode::KeyZ) {
        if shift_held {
            execute_redo(&net.0, &mut world_state, &mut build_tools);
        } else {
            execute_undo(&net.0, &mut world_state, &mut build_tools);
        }
        return;
    }
    if ctrl_held && keys.just_pressed(KeyCode::KeyY) {
        execute_redo(&net.0, &mut world_state, &mut build_tools);
        return;
    }

    // Escape deselects the active prop so `R` and `S` return to camera orbit / movement.
    if keys.just_pressed(KeyCode::Escape)
        && build_tools.active_drag.is_none()
        && world_state.selected_prop.is_some()
    {
        world_state.selected_prop = None;
        world_state.status_line = "Deselected prop".to_string();
    }

    // Gizmo mode switching (`G` Translate, `R` Rotate, `S` Scale) gated behind active selection.
    if world_state.selected_prop.is_some() && !ctrl_held {
        if keys.just_pressed(KeyCode::KeyG) {
            build_tools.gizmo_mode = GizmoMode::Translate;
            world_state.status_line = "Gizmo mode: Translate (G)".to_string();
        } else if keys.just_pressed(KeyCode::KeyR) {
            build_tools.gizmo_mode = GizmoMode::Rotate;
            world_state.status_line = "Gizmo mode: Rotate (R)".to_string();
        } else if keys.just_pressed(KeyCode::KeyS) {
            build_tools.gizmo_mode = GizmoMode::Scale;
            world_state.status_line = "Gizmo mode: Scale (S)".to_string();
        }
    }

    // Duplicate selected prop (`Shift+D`).
    if shift_held && keys.just_pressed(KeyCode::KeyD) && world_state.selected_prop.is_some() {
        execute_duplicate_selected(&net.0, &mut world_state);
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

    // Spawn a new primitive prop at the surface reticle (skip left-click if over UI or gizmo).
    let left_click_spawn = mouse_buttons.just_pressed(MouseButton::Left)
        && !inspector_ui.pointer_over_ui
        && build_tools.active_drag.is_none()
        && build_tools.hovered_axis.is_none();
    if keys.just_pressed(KeyCode::KeyB) || left_click_spawn {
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

    // Move selected prop to current reticle (`M`).
    if keys.just_pressed(KeyCode::KeyM) {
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
        execute_delete_selected(&net.0, &mut world_state, &mut build_tools);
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
    (mut meshes, mut materials): (ResMut<Assets<Mesh>>, ResMut<Assets<StandardMaterial>>),
    (net, build_tools): (Res<NetResource>, Res<BuildToolsState>),
    mut world_state: ResMut<WorldState>,
    mut synced: ResMut<SyncedProps>,
    mut prop_q: Query<(&mut Transform, &MeshMaterial3d<StandardMaterial>)>,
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

    // Spawn new props or update transforms and base_color of existing ones.
    let dragged_id = build_tools.active_drag.as_ref().map(|d| d.prop_id);
    for prop in &props {
        let pos = Vec3::from_array(prop.pos);
        let rot = Quat::from_array(prop.rot).normalize();
        let scale = Vec3::from_array(prop.scale);
        let base_color = Color::srgba(prop.color[0], prop.color[1], prop.color[2], prop.color[3]);

        if let Some(&(entity, _)) = synced.entities.get(&prop.id) {
            if let Ok((mut tf, mat_handle)) = prop_q.get_mut(entity) {
                if dragged_id != Some(prop.id) {
                    tf.translation = pos;
                    tf.rotation = rot;
                    tf.scale = scale;
                }
                if let Some(mat) = materials.get_mut(&mat_handle.0) {
                    mat.base_color = base_color;
                }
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
    (world_state, synced, build_tools, inspector_ui): (
        Res<WorldState>,
        Res<SyncedProps>,
        Res<BuildToolsState>,
        Res<InspectorUiState>,
    ),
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
    let snap_label = if build_tools.snap_enabled {
        "ON"
    } else {
        "OFF"
    };
    let inspector_label = if inspector_ui.open { "OPEN" } else { "CLOSED" };

    text.0 = format!(
        "Linkpoint Worlds [{}]  |  Seed: {}  Radius: {:.1}m  |  Peers: {}/{}  Props: {}\n\
         Shape: [1] Cube  [2] Sphere  [3] Pillar  (Active: {})\n\
         Gizmo: {}  |  Snap [K/Shift]: {}  |  Inspector [I]: {}\n\
         Build: Left-Click/B Place  |  Tab Select  |  G/R/S Gizmo  |  M Reticle  |  Shift+D Dup  |  X Del\n\
         Undo/Redo: Ctrl+Z Undo  |  Ctrl+Y Redo  |  Esc Deselect\n\
         Emotes: [4] Wave [5] Nod [6] Cheer [7] Clap [8] Sit [9] Shrug  |  [P] Voice\n\
         Avatar: [C] {}  |  [V] Safe Mode: {}\n\
         Move: WASD + Space  |  Orbit: Right-Drag or Q/E/R/F{}\n\
         Ticket: {}\n\
         Status: {}",
        world_state.mode_label,
        world_state.params.seed,
        world_state.params.radius,
        world_state.peer_count,
        MAX_PEERS,
        synced.entities.len(),
        world_state.selected_kind.label(),
        build_tools.gizmo_mode.label(),
        snap_label,
        inspector_label,
        preset.label,
        safe_label,
        checkpoint_hint,
        ticket_preview,
        world_state.status_line,
    );
}

#[allow(clippy::type_complexity)]
fn update_inspector_ui_system(
    (net, world_state, build_tools, inspector_ui): (
        Res<NetResource>,
        Res<WorldState>,
        Res<BuildToolsState>,
        Res<InspectorUiState>,
    ),
    mut panel_q: Query<&mut Visibility, With<InspectorPanelRoot>>,
    mut header_q: Query<
        &mut Text,
        (
            With<InspectorHeaderText>,
            Without<InspectorFieldValueText>,
            Without<InspectorSnapText>,
        ),
    >,
    mut snap_text_q: Query<
        &mut Text,
        (
            With<InspectorSnapText>,
            Without<InspectorHeaderText>,
            Without<InspectorFieldValueText>,
        ),
    >,
    mut field_text_q: Query<
        (&InspectorFieldValueText, &mut Text),
        (Without<InspectorHeaderText>, Without<InspectorSnapText>),
    >,
    (mut field_bg_q, mut mode_bg_q, mut snap_bg_q): (
        Query<
            (&InspectorFieldButton, &mut BackgroundColor),
            (Without<InspectorModeButton>, Without<InspectorSnapButton>),
        >,
        Query<
            (&InspectorModeButton, &mut BackgroundColor),
            (Without<InspectorFieldButton>, Without<InspectorSnapButton>),
        >,
        Query<
            &mut BackgroundColor,
            (
                With<InspectorSnapButton>,
                Without<InspectorFieldButton>,
                Without<InspectorModeButton>,
            ),
        >,
    ),
) {
    if let Ok(mut vis) = panel_q.get_single_mut() {
        *vis = if inspector_ui.open {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    if !inspector_ui.open {
        return;
    }

    let selected = world_state.selected_prop.and_then(|id| {
        let mut prop = net.0.crdt.get_prop(id)?;
        if let Some(drag) = &build_tools.active_drag {
            if drag.prop_id == id {
                prop.pos = drag.current_pos.to_array();
                prop.rot = drag.current_rot.to_array();
                prop.scale = drag.current_scale.to_array();
            }
        }
        Some(prop)
    });

    if let Ok(mut header) = header_q.get_single_mut() {
        header.0 = match (&selected, inspector_ui.focused_field) {
            (Some(prop), Some(field)) => format!(
                "Object Inspector [I] — {}\nEditing {}: Enter=Apply Esc=Cancel",
                prop.kind.label(),
                field.label()
            ),
            (Some(prop), None) => format!(
                "Object Inspector [I] — {}\nClick any value to edit | Tab=Next",
                prop.kind.label()
            ),
            (None, _) => "Object Inspector [I]\nNo prop selected (press Tab)".to_string(),
        };
    }

    if let Ok(mut snap_text) = snap_text_q.get_single_mut() {
        snap_text.0 = if build_tools.snap_enabled {
            "Snap: ON".to_string()
        } else {
            "Snap: OFF".to_string()
        };
    }

    for (val_comp, mut text) in &mut field_text_q {
        if inspector_ui.focused_field == Some(val_comp.field) {
            text.0 = format!("{}_", inspector_ui.edit_buffer);
        } else if let Some(ref prop) = selected {
            text.0 = format!("{:.2}", val_comp.field.read_from_prop(prop));
        } else {
            text.0 = "--".to_string();
        }
    }

    for (btn, mut bg) in &mut field_bg_q {
        bg.0 = if inspector_ui.focused_field == Some(btn.field) {
            Color::srgb(0.20, 0.38, 0.62)
        } else {
            Color::srgb(0.10, 0.13, 0.22)
        };
    }

    for (btn, mut bg) in &mut mode_bg_q {
        bg.0 = if build_tools.gizmo_mode == btn.mode {
            Color::srgb(0.22, 0.52, 0.78)
        } else {
            Color::srgb(0.16, 0.22, 0.34)
        };
    }

    if let Ok(mut bg) = snap_bg_q.get_single_mut() {
        bg.0 = if build_tools.snap_enabled {
            Color::srgb(0.18, 0.58, 0.36)
        } else {
            Color::srgb(0.16, 0.22, 0.34)
        };
    }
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
    fn chat_or_inspector_focus_blocks_build_shortcuts() {
        assert!(!build_shortcuts_blocked(false, false));
        assert!(build_shortcuts_blocked(true, false));
        assert!(build_shortcuts_blocked(false, true));
        assert!(build_shortcuts_blocked(true, true));
    }
}
