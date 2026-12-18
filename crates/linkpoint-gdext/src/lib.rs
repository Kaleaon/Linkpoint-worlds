//! Godot 4 GDExtension bridge for `linkpoint-core`.
//!
//! Connects Godot 4 + Jolt Physics (including double-precision planetary builds)
//! to the shared Rust manifold math, `LoroDoc` CRDT world state, 32-byte
//! `AvatarPacket` codec, and versioned `Linkpoint-Android` invite links.

use glam::{Vec2, Vec3};
use godot::prelude::*;
use linkpoint_core::{AvatarPacket, ManifoldKind, SphericalController, WorldCrdt, WorldInviteLink};

struct LinkpointWorldsExtension;

#[gdextension]
unsafe impl ExtensionLibrary for LinkpointWorldsExtension {}

/// Godot 4 node exposing `linkpoint-core` manifold physics, CRDT state,
/// ephemeral 32-byte avatar packets, and `Linkpoint-Android` deep links.
#[derive(GodotClass)]
#[class(base = Node)]
pub struct LinkpointWorldBridge {
    base: Base<Node>,
    controller: SphericalController,
    world: WorldCrdt,
}

#[godot_api]
impl INode for LinkpointWorldBridge {
    fn init(base: Base<Node>) -> Self {
        let controller = SphericalController::new(ManifoldKind::Sphere, Vec3::new(0.0, 64.0, 0.0));
        let world = WorldCrdt::new(42, ManifoldKind::Sphere, 64.0)
            .expect("default spherical world initializes");
        Self {
            base,
            controller,
            world,
        }
    }
}

#[godot_api]
impl LinkpointWorldBridge {
    /// Initializes a deterministic manifold world (`sphere`, `ring`, or `flat`).
    #[func]
    pub fn init_world(&mut self, seed: i64, manifold_name: GString, radius: f32) -> bool {
        let Some(kind) = ManifoldKind::parse(&manifold_name.to_string()) else {
            return false;
        };
        let Ok(crdt) = WorldCrdt::new(seed as u64, kind, radius) else {
            return false;
        };
        let spawn = match kind {
            ManifoldKind::Sphere => Vec3::new(0.0, radius, 0.0),
            ManifoldKind::Ring => Vec3::new(radius, 0.0, 0.0),
            ManifoldKind::Flat => Vec3::new(0.0, 2.0, 0.0),
        };
        self.world = crdt;
        self.controller = SphericalController::new(kind, spawn);
        true
    }

    /// Returns the active deterministic `LoroDoc` world seed.
    #[func]
    pub fn get_world_seed(&self) -> i64 {
        self.world.world_seed().unwrap_or(0) as i64
    }

    /// Returns the active planet/ring radius in meters.
    #[func]
    pub fn get_planet_radius(&self) -> f32 {
        self.world.planet_radius().unwrap_or(64.0)
    }

    /// Advances the parallel-transport manifold controller by `dt` seconds and
    /// returns the updated camera world position for Godot's Camera3D.
    #[allow(clippy::unnecessary_cast)]
    #[func]
    pub fn step_manifold_controller(
        &mut self,
        center: Vector3,
        move_input: Vector2,
        look_delta: Vector2,
        dt: f32,
    ) -> Vector3 {
        let cam = self.controller.update(
            Vec3::new(center.x as f32, center.y as f32, center.z as f32),
            Vec2::new(move_input.x as f32, move_input.y as f32),
            Vec2::new(look_delta.x as f32, look_delta.y as f32),
            dt,
        );
        Vector3::new(
            cam.position.x as real,
            cam.position.y as real,
            cam.position.z as real,
        )
    }

    /// Returns the current character position on the manifold.
    #[func]
    pub fn get_avatar_position(&self) -> Vector3 {
        let p = self.controller.position;
        Vector3::new(p.x as real, p.y as real, p.z as real)
    }

    /// Returns the current parallel-transported character orientation quaternion.
    #[func]
    pub fn get_avatar_orientation(&self) -> Quaternion {
        let q = self.controller.orientation;
        Quaternion::new(q.x as real, q.y as real, q.z as real, q.w as real)
    }

    /// Encodes the current avatar transform into a canonical 48-byte ephemeral datagram packet.
    #[func]
    pub fn encode_avatar_packet(&self, tick: i64) -> PackedByteArray {
        let p = self.controller.position;
        let q = self.controller.orientation;
        let pkt = AvatarPacket::from_pose([p.x, p.y, p.z], [q.x, q.y, q.z, q.w], tick as u32);
        PackedByteArray::from(pkt.encode().as_slice())
    }

    /// Exports the full `LoroDoc` world snapshot for P2P transfer or `.lpworld` saving.
    #[func]
    pub fn export_crdt_snapshot(&self) -> PackedByteArray {
        match self.world.export_snapshot() {
            Ok(bytes) => PackedByteArray::from(bytes.as_slice()),
            Err(_) => PackedByteArray::new(),
        }
    }

    /// Imports a `LoroDoc` snapshot or incremental diff received from a peer.
    #[func]
    pub fn import_crdt_bytes(&self, bytes: PackedByteArray) -> bool {
        self.world.import_bytes(bytes.as_slice()).is_ok()
    }

    /// Parses a versioned `Linkpoint-Android` `linkpoint://world/join?v=1&...` deep link
    /// and returns the embedded `iroh` `EndpointTicket` string (or empty on error).
    #[func]
    pub fn parse_invite_deep_link(&self, uri: GString) -> GString {
        match WorldInviteLink::from_deep_link_uri(&uri.to_string()) {
            Ok(link) => GString::from(link.ticket.as_str()),
            Err(_) => GString::new(),
        }
    }
}
