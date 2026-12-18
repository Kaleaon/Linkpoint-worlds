//! Godot 4 GDExtension bridge for `linkpoint-core`.
//!
//! Connects Godot 4 + Jolt Physics (including double-precision planetary builds)
//! to the shared Rust manifold math, `LoroDoc` CRDT world state, 32-byte
//! `AvatarPacket` codec, and versioned `Linkpoint-Android` invite links.

use glam::{Vec2, Vec3};
use godot::prelude::*;
use linkpoint_core::{
    AvatarPacket, ChatChannel, ChatSessionState, ManifoldKind, SphericalController, WorldCrdt,
    WorldInviteLink,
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
    chat: ChatSessionState,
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
            chat: ChatSessionState::new(),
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

    /// Validates, sanitizes, and encodes an outbound `TAG_CHAT = 0x08` payload for
    /// channel (`say`, `whisper`, `shout`, or `dm`) and optional `recipient_id`.
    /// Returns an empty `PackedByteArray` if validation fails.
    #[func]
    pub fn send_chat(
        &mut self,
        channel: GString,
        recipient_id: GString,
        body: GString,
    ) -> PackedByteArray {
        let Some(ch) = ChatChannel::parse(&channel.to_string()) else {
            return PackedByteArray::new();
        };
        let rcpt_str = recipient_id.to_string();
        let rcpt = (!rcpt_str.trim().is_empty()).then_some(rcpt_str.as_str());
        match self.chat.send_chat(ch, rcpt, &body.to_string()) {
            Ok(bytes) => PackedByteArray::from(bytes.as_slice()),
            Err(_) => PackedByteArray::new(),
        }
    }

    /// Ingests a host-stamped `TAG_CHAT` delivery payload into the 256-entry bounded inbox.
    /// Returns `true` if accepted, `false` if malformed or suppressed by mute/block.
    #[func]
    pub fn ingest_chat_frame(&mut self, bytes: PackedByteArray) -> bool {
        self.chat
            .ingest_chat_frame(bytes.as_slice())
            .unwrap_or(false)
    }

    /// Non-blocking drain of all buffered inbound chat messages as Godot dictionaries
    /// (`channel`, `sender_id`, `recipient_id`, `timestamp_ms`, `body`).
    #[func]
    pub fn drain_chat(&mut self) -> Array<VarDictionary> {
        let mut out = Array::new();
        for msg in self.chat.drain_chat() {
            let mut dict = VarDictionary::new();
            dict.set("channel", msg.channel.as_str());
            dict.set("sender_id", msg.sender.to_string());
            dict.set(
                "recipient_id",
                msg.recipient.map(|id| id.to_string()).unwrap_or_default(),
            );
            dict.set("timestamp_ms", msg.timestamp_ms as i64);
            dict.set("body", msg.text);
            out.push(&dict);
        }
        out
    }

    /// Suppresses or restores incoming chat from a peer locally.
    #[func]
    pub fn set_peer_muted(&mut self, peer_id: GString, muted: bool) {
        self.chat.set_peer_muted(&peer_id.to_string(), muted);
    }

    /// Sets whether the local player is currently typing in the chat input bar.
    #[func]
    pub fn set_typing(&mut self, typing: bool) {
        self.chat.set_typing(typing);
    }

    /// Returns whether the local player is currently typing.
    #[func]
    pub fn is_typing(&self) -> bool {
        self.chat.is_typing()
    }

    /// Returns the avatar flag bitmask (`1 << 2` when typing).
    #[func]
    pub fn get_avatar_flags(&self) -> i64 {
        self.chat.avatar_flags() as i64
    }

    /// Updates typing indicator state for a remote peer.
    #[func]
    pub fn set_peer_typing(&mut self, peer_id: GString, typing: bool) {
        self.chat.set_peer_typing(&peer_id.to_string(), typing);
    }

    /// Returns the sorted list of remote peer IDs currently typing.
    #[func]
    pub fn get_typing_peers(&self) -> PackedStringArray {
        let mut arr = PackedStringArray::new();
        for peer in self.chat.typing_peers() {
            arr.push(peer.as_str());
        }
        arr
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use linkpoint_core::{encode_chat_delivery, ChatMessage, AVATAR_FLAG_TYPING};

    #[test]
    fn gdext_chat_state_send_drain_and_typing() {
        let sender = iroh::SecretKey::from_bytes(&[11u8; 32]).public();
        let recipient = iroh::SecretKey::from_bytes(&[12u8; 32]).public();
        let mut chat = ChatSessionState::new();

        assert!(!chat.is_typing());
        chat.set_typing(true);
        assert!(chat.is_typing());
        assert_eq!(chat.avatar_flags(), AVATAR_FLAG_TYPING);

        let dm_bytes = chat
            .send_chat(
                ChatChannel::parse("dm").unwrap(),
                Some(&recipient.to_string()),
                "hello godot",
            )
            .expect("send dm");
        assert!(!dm_bytes.is_empty());

        let delivery = encode_chat_delivery(&ChatMessage {
            channel: ChatChannel::Shout,
            sender,
            recipient: None,
            timestamp_ms: 999,
            text: "planet shout".into(),
        })
        .unwrap();
        assert!(chat.ingest_chat_frame(&delivery).unwrap());
        let drained = chat.drain_chat();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].channel, ChatChannel::Shout);
        assert_eq!(drained[0].text, "planet shout");

        chat.set_peer_typing("peer-godot", true);
        assert_eq!(chat.typing_peers(), vec!["peer-godot".to_string()]);
    }
}
