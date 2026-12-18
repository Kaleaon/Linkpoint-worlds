//! Playable Bevy 3D viewport integrating:
//! - Deterministic spherical planetoid (`planet`) + Rapier trimesh collider with zero global gravity
//! - `SphericalController` parallel-transport movement & clamped gimbal-free orbit camera
//! - Persistent `WorldCrdt` (`LoroDoc`) primitive prop building (spawn, select, move, delete)
//! - Serverless `iroh` P2P session (`NetHandle`) with 32-byte `AvatarPacket` datagrams

use std::collections::{HashMap, HashSet, VecDeque};

use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::MouseMotion;
use bevy::input::ButtonState;
use bevy::prelude::*;
use bevy_rapier3d::prelude::*;
use loro::TreeID;

use crate::controller::{SphericalController, StepInput};
use crate::crdt::{PropKind, SceneProp};
use crate::net::{NetEvent, NetHandle, NetMode};
use crate::planet::{
    build_planet_mesh_and_collider, surface_radius_at, PlanetParams, DEFAULT_SUBDIVISIONS,
};
use crate::protocol::{
    flags, AvatarPacket, ChatChannel, ChatMessage, CHAT_INBOX_CAPACITY, MAX_CHAT_BODY_BYTES,
    MAX_PEERS,
};

/// Launches the playable Bevy 3D window for the given networking mode.
pub fn run_app(mode: NetMode) {
    let initial_params = match &mode {
        NetMode::Host { seed, radius } | NetMode::Offline { seed, radius } => PlanetParams {
            seed: *seed,
            radius: *radius,
        },
        NetMode::Join { .. } => PlanetParams::default(),
    };

    let mode_label = match &mode {
        NetMode::Host { .. } => "HOST",
        NetMode::Join { .. } => "JOIN",
        NetMode::Offline { .. } => "OFFLINE",
    };

    let net_handle = NetHandle::start(mode);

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
            avatar_send_timer: Timer::from_seconds(0.05, TimerMode::Repeating),
            crdt_dirty: true,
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
                poll_network_events,
                chat_input_system,
                rebuild_planet_if_needed,
                player_controller_system,
                placement_reticle_system,
                prop_editing_system,
                sync_crdt_props_system,
                sync_remote_avatars_system,
                stream_local_avatar_system,
                update_hud_system,
                update_chat_hud_system,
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
    avatar_send_timer: Timer,
    crdt_dirty: bool,
}

#[derive(Resource, Default)]
struct SyncedProps {
    entities: HashMap<TreeID, (Entity, PropKind)>,
}

#[derive(Resource, Default)]
struct RemoteAvatars {
    targets: HashMap<u8, (Vec3, Quat)>,
    entities: HashMap<u8, Entity>,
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
            // Avatar torso
            parent.spawn((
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

fn poll_network_events(
    net: Res<NetResource>,
    mut world_state: ResMut<WorldState>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut chat_ui: ResMut<ChatUiState>,
) {
    for event in net.0.drain_events() {
        match event {
            NetEvent::Hosting { ticket } => {
                world_state.ticket = Some(ticket);
                world_state.status_line =
                    "Hosting P2P session (ticket printed to terminal)".to_string();
            }
            NetEvent::ConnectedToHost { remote_id } => {
                let short = &remote_id[..remote_id.len().min(10)];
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
                world_state.peer_count = (world_state.peer_count + 1).min(MAX_PEERS);
                world_state.status_line = format!("Peer #{peer_slot} ({short}...) joined");
                if chat_ui.dm_target_slot.is_none() {
                    chat_ui.dm_target_slot = Some(peer_slot);
                }
            }
            NetEvent::PeerLeft { peer_slot } => {
                world_state.peer_count = world_state.peer_count.saturating_sub(1).max(1);
                remote_avatars.targets.remove(&peer_slot);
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
) {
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
    (world_state, chat_ui): (Res<WorldState>, Res<ChatUiState>),
    mut player_q: Query<(&mut LocalPlayer, &mut Transform, &mut Velocity)>,
    mut camera_q: Query<&mut Transform, (With<OrbitCamera>, Without<LocalPlayer>)>,
) {
    let Ok((mut player, mut player_tf, mut velocity)) = player_q.get_single_mut() else {
        return;
    };

    let dt = time.delta_secs().min(0.05);
    let mut move_input = Vec2::ZERO;
    if !chat_ui.input_active {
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
    if !chat_ui.input_active {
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
    let jump_pressed = !chat_ui.input_active && keys.just_pressed(KeyCode::Space);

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
    mut world_state: ResMut<WorldState>,
    player_q: Query<&Transform, With<LocalPlayer>>,
) {
    if chat_ui.input_active {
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
                world_state.status_line = "Deleted selected prop".to_string();
            }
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
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut remote_avatars: ResMut<RemoteAvatars>,
    mut tf_q: Query<(&RemoteAvatarMarker, &mut Transform)>,
) {
    let dt = time.delta_secs().min(0.1);
    let lerp_factor = (dt * 12.0).clamp(0.0, 1.0);

    // Despawn avatars for peers that disconnected.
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
    }

    // Spawn avatars for newly observed peers.
    let to_spawn: Vec<(u8, Vec3, Quat)> = remote_avatars
        .targets
        .iter()
        .filter(|(slot, _)| !remote_avatars.entities.contains_key(slot))
        .map(|(&slot, &(pos, rot))| (slot, pos, rot))
        .collect();

    for (peer_slot, target_pos, target_rot) in to_spawn {
        let hue = ((peer_slot as f32) * 53.0) % 360.0;
        let color = Color::hsl(hue, 0.78, 0.58);
        let entity = commands
            .spawn((
                RemoteAvatarMarker { peer_slot },
                Mesh3d(meshes.add(Capsule3d::new(0.35, 1.1))),
                MeshMaterial3d(materials.add(StandardMaterial {
                    base_color: color,
                    perceptual_roughness: 0.4,
                    ..default()
                })),
                Transform::from_translation(target_pos).with_rotation(target_rot),
            ))
            .id();
        remote_avatars.entities.insert(peer_slot, entity);
    }

    // Smoothly interpolate existing remote avatars toward latest datagram transforms.
    for (marker, mut tf) in &mut tf_q {
        if let Some(&(target_pos, target_rot)) = remote_avatars.targets.get(&marker.peer_slot) {
            tf.translation = tf.translation.lerp(target_pos, lerp_factor);
            tf.rotation = tf.rotation.slerp(target_rot, lerp_factor);
        }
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
    let avatar_flags = if chat_ui.input_active {
        flags::TYPING
    } else {
        0
    };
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

    text.0 = format!(
        "Linkpoint Worlds [{}]  |  Seed: {}  Radius: {:.1}m  |  Peers: {}/{}  Props: {}\n\
         Shape: [1] Cube  [2] Sphere  [3] Pillar  (Active: {})\n\
         Move: WASD + Space  |  Orbit: Right-Drag or Q/E/R/F\n\
         Build: Left-Click/B Place  |  Tab Select  |  M Move  |  X Delete\n\
         Ticket: {}\n\
         Status: {}",
        world_state.mode_label,
        world_state.params.seed,
        world_state.params.radius,
        world_state.peer_count,
        MAX_PEERS,
        synced.entities.len(),
        world_state.selected_kind.label(),
        ticket_preview,
        world_state.status_line,
    );
}
