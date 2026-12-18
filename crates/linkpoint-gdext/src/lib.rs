//! Godot 4 GDExtension bridge for `linkpoint-core`.
//!
//! Connects Godot 4 + Jolt Physics (including double-precision planetary builds)
//! to the shared Rust manifold math, `LoroDoc` CRDT world state, 32-byte
//! `AvatarPacket` codec, and versioned `Linkpoint-Android` invite links.

use glam::{Vec2, Vec3};
use godot::prelude::*;
use linkpoint_core::{
    AvatarManifest, AvatarPacket, AvatarSafetyPolicy, EmotePacket, ManifoldKind,
    SphericalController, WorldCrdt, WorldInviteLink, EMOTE_FLAG_VOICE_ACTIVE,
};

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
    avatar_safety: AvatarSafetyPolicy,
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
            avatar_safety: AvatarSafetyPolicy::default(),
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

    /// Encodes the current avatar transform into a 32-byte ephemeral datagram packet.
    #[func]
    pub fn encode_avatar_packet(&self, tick: i64) -> PackedByteArray {
        let p = self.controller.position;
        let q = self.controller.orientation;
        let pkt = AvatarPacket::new([p.x, p.y, p.z], [q.x, q.y, q.z, q.w], tick as u32);
        PackedByteArray::from(pkt.to_bytes().as_slice())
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

    /// Writes a peer's `display_name`, optional `avatar_manifest_hash`, and `capsule_color`
    /// into the CRDT `profile` map keyed by the authenticated `peer_key`.
    #[func]
    pub fn set_peer_profile(
        &self,
        peer_key: GString,
        display_name: GString,
        avatar_manifest_hash: GString,
        capsule_color: Color,
    ) -> bool {
        let key = peer_key.to_string();
        let name = display_name.to_string();
        let hash = avatar_manifest_hash.to_string();
        let hash_opt = (!hash.trim().is_empty()).then_some(hash.as_str());
        self.world
            .set_profile(
                &key,
                Some(name.as_str()),
                hash_opt,
                Some([
                    capsule_color.r,
                    capsule_color.g,
                    capsule_color.b,
                    capsule_color.a,
                ]),
            )
            .is_ok()
    }

    /// Reads a peer's CRDT `display_name` (or empty string if unset).
    #[func]
    pub fn get_peer_display_name(&self, peer_key: GString) -> GString {
        match self.world.profile_name(&peer_key.to_string()) {
            Some(name) => GString::from(name.as_str()),
            None => GString::new(),
        }
    }

    /// Reads a peer's CRDT `avatar_manifest_hash` (or empty string if unset).
    #[func]
    pub fn get_peer_avatar_manifest_hash(&self, peer_key: GString) -> GString {
        match self
            .world
            .profile(&peer_key.to_string())
            .and_then(|p| p.avatar_manifest_hash)
        {
            Some(hash) => GString::from(hash.as_str()),
            None => GString::new(),
        }
    }

    /// Reads a peer's CRDT `capsule_color` (defaults to neutral cyan if unset).
    #[func]
    pub fn get_peer_capsule_color(&self, peer_key: GString) -> Color {
        match self
            .world
            .profile(&peer_key.to_string())
            .and_then(|p| p.capsule_color)
        {
            Some([r, g, b, a]) => Color::from_rgba(r, g, b, a),
            None => Color::from_rgba(0.20, 0.75, 0.95, 1.0),
        }
    }

    /// Validates a JSON-encoded v1 `AvatarManifest` against schema rules.
    #[func]
    pub fn validate_avatar_manifest_json(&self, manifest_json: GString) -> bool {
        AvatarManifest::from_json(&manifest_json.to_string()).is_ok()
    }

    /// Enables or disables Avatar Safety Shield Safe Mode without restarting the session.
    #[func]
    pub fn set_safe_mode(&mut self, enabled: bool) {
        self.avatar_safety.safe_mode = enabled;
    }

    /// Returns whether Avatar Safety Shield Safe Mode is currently active.
    #[func]
    pub fn is_safe_mode(&self) -> bool {
        self.avatar_safety.safe_mode
    }

    /// Sets the local maximum `lod0_triangles` budget for custom avatars.
    #[func]
    pub fn set_max_lod0_triangles(&mut self, max_triangles: i64) {
        self.avatar_safety.max_lod0_triangles = max_triangles.max(0) as u32;
    }

    /// Marks or unmarks a remote peer key as trusted for custom glTF/VRM avatar rendering.
    #[func]
    pub fn set_peer_trusted(&mut self, peer_key: GString, trusted: bool) {
        self.avatar_safety
            .set_trusted(&peer_key.to_string(), trusted);
    }

    /// Evaluates an `AvatarManifest` JSON payload against local `lod0_triangles` budget,
    /// trust state, and Safe Mode, returning `"humanoid_gltf"`, `"vrm1"`, or `"capsule_fallback"`.
    #[func]
    pub fn resolve_avatar_rig_profile(
        &self,
        peer_key: GString,
        manifest_json: GString,
        is_local: bool,
    ) -> GString {
        let res = self.avatar_safety.resolve_manifest_json(
            &peer_key.to_string(),
            &manifest_json.to_string(),
            is_local,
        );
        GString::from(res.rig_profile().as_str())
    }

    /// Encodes an ephemeral 8-byte length-tagged `EmotePacket` datagram (never written to CRDT).
    #[func]
    pub fn encode_emote_packet(
        &self,
        emote_id: i32,
        expression_id: i32,
        voice_active: bool,
        tick: i64,
    ) -> PackedByteArray {
        let flags = if voice_active {
            EMOTE_FLAG_VOICE_ACTIVE
        } else {
            0
        };
        let pkt = EmotePacket::new(
            emote_id.clamp(0, 15) as u8,
            expression_id.clamp(0, 15) as u8,
            flags,
            tick as u32,
        );
        PackedByteArray::from(pkt.to_bytes().as_slice())
    }

    /// Decodes an 8-byte length-tagged `EmotePacket` datagram into a Godot `Dictionary`
    /// with keys `valid`, `emote_id`, `expression_id`, `voice_active`, and `tick`.
    #[func]
    pub fn decode_emote_packet(&self, bytes: PackedByteArray) -> VarDictionary {
        let mut dict = VarDictionary::new();
        match EmotePacket::from_bytes(bytes.as_slice()) {
            Some(pkt) => {
                dict.set("valid", true);
                dict.set("emote_id", pkt.emote_id as i32);
                dict.set("expression_id", pkt.expression_id as i32);
                dict.set("voice_active", pkt.is_voice_active());
                dict.set("tick", pkt.tick as i64);
            }
            None => {
                dict.set("valid", false);
            }
        }
        dict
    }
}
