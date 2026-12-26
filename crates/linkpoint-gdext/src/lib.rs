//! Godot 4 GDExtension bridge for `linkpoint-core` and `worlds-core`.
//!
//! Connects Godot 4 + Jolt Physics (including double-precision planetary builds)
//! to the shared Rust manifold math, `LoroDoc` CRDT world state, 32-byte
//! `AvatarPacket` codec, versioned `Linkpoint-Android` invite links,
//! `WorldSession` peer safety hooks, and `VoiceSession` voice controls.

use std::sync::Arc;
use std::time::Duration;

use glam::{Vec2, Vec3};
use godot::prelude::*;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, SecretKey};
use linkpoint_core::{
    AvatarManifest, AvatarPacket, AvatarSafetyPolicy, ChatChannel, ChatSessionState, EmotePacket,
    ManifoldKind, SphericalController, WorldCrdt, WorldInviteLink, EMOTE_FLAG_VOICE_ACTIVE,
};
use worlds_core::manifold::Manifold;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;
use worlds_core::{
    parse_ed25519_key, AbuseReportRequest, AdmittedPeers, AvatarOverride, PeerSafetyStore,
    ReportCategory, ReportTargetType, VoiceConfig, VoiceSession, WorldSession, VOICE_SIGNAL_ALPN,
};

struct LinkpointWorldsExtension;

#[gdextension]
unsafe impl ExtensionLibrary for LinkpointWorldsExtension {}

fn parse_peer_id(peer_key: &str) -> Option<EndpointId> {
    parse_ed25519_key(peer_key)
        .ok()
        .or_else(|| peer_key.parse::<EndpointId>().ok())
}

fn parse_avatar_override(mode: &str) -> Result<Option<AvatarOverride>, ()> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "default" => Ok(None),
        "show_gltf" | "show" => Ok(Some(AvatarOverride::ShowGltf)),
        "force_capsule" | "hide" | "capsule" => Ok(Some(AvatarOverride::ForceCapsule)),
        _ => Err(()),
    }
}

fn parse_target_type(raw: &str) -> Option<ReportTargetType> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "world" => Some(ReportTargetType::World),
        "peer" => Some(ReportTargetType::Peer),
        _ => None,
    }
}

fn parse_report_category(raw: &str) -> Option<ReportCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "harassment" => Some(ReportCategory::Harassment),
        "misrated_content" => Some(ReportCategory::MisratedContent),
        "malicious_asset" => Some(ReportCategory::MaliciousAsset),
        "spam" => Some(ReportCategory::Spam),
        "other" => Some(ReportCategory::Other),
        _ => None,
    }
}

/// Pure-Rust backing state for `LinkpointWorldBridge`'s safety and voice hooks,
/// running voice/network tasks on a dedicated background Tokio runtime off the Godot render thread.
pub struct GdSessionState {
    runtime: tokio::runtime::Runtime,
    router: Option<Router>,
    session: Arc<WorldSession>,
    voice: Arc<VoiceSession>,
    reporter_secret: SecretKey,
}

impl Drop for GdSessionState {
    fn drop(&mut self) {
        if let Some(router) = self.router.take() {
            let _ = self.runtime.block_on(router.shutdown());
        }
    }
}

impl GdSessionState {
    pub fn new(world_name: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("background tokio runtime for linkpoint-gdext");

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
            .expect("bind minimal iroh endpoint for linkpoint-gdext");

        let safety = Arc::new(PeerSafetyStore::new());
        let admitted = AdmittedPeers::new();
        let (voice, handler) = VoiceSession::new_with_safety(
            endpoint.clone(),
            admitted,
            VoiceConfig::default(),
            Arc::clone(&safety),
        );
        let router = runtime.block_on(async {
            Router::builder(endpoint)
                .accept(VOICE_SIGNAL_ALPN, handler)
                .spawn()
        });
        let voice = Arc::new(voice);

        let world = Arc::new(WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            world_name,
            &reporter_secret.public().to_string(),
        ));
        let session =
            Arc::new(WorldSession::new(world, safety).with_voice_session(Arc::clone(&voice)));

        Self {
            runtime,
            router: Some(router),
            session,
            voice,
            reporter_secret,
        }
    }

    pub fn endpoint_addr(&self) -> Option<iroh::EndpointAddr> {
        self.router.as_ref().map(|r| r.endpoint().addr())
    }

    pub fn mute_peer(&self, peer_key: &str) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.session.mute_peer(peer);
        true
    }

    pub fn unmute_peer(&self, peer_key: &str) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.session.unmute_peer(peer);
        true
    }

    pub fn block_peer(&self, peer_key: &str) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.session.block_peer(peer);
        true
    }

    pub fn unblock_peer(&self, peer_key: &str) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.session.unblock_peer(peer);
        true
    }

    pub fn set_avatar_override(&self, peer_key: &str, mode: &str) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        let Ok(override_) = parse_avatar_override(mode) else {
            return false;
        };
        self.session.set_avatar_override(peer, override_);
        true
    }

    pub fn set_safe_mode(&self, enabled: bool) {
        self.session.set_safe_mode(enabled);
    }

    pub fn is_safe_mode(&self) -> bool {
        self.session.safety.is_safe_mode()
    }

    pub fn set_report_endpoint_url(&self, url: &str) {
        self.session.set_report_endpoint_url(url);
    }

    pub fn submit_abuse_report(
        &self,
        target_type: &str,
        target_id: &str,
        category: &str,
        notes: &str,
        timestamp_ms: u64,
    ) -> Result<u16, String> {
        let target_type = parse_target_type(target_type)
            .ok_or_else(|| format!("invalid target_type '{target_type}'"))?;
        let category = parse_report_category(category)
            .ok_or_else(|| format!("invalid category '{category}'"))?;
        let request = AbuseReportRequest {
            target_type,
            target_id: target_id.to_string(),
            category,
            notes: notes.to_string(),
            timestamp_ms,
        };
        let session = Arc::clone(&self.session);
        let secret = self.reporter_secret.clone();
        self.runtime
            .block_on(session.submit_abuse_report(&secret, request, Duration::from_secs(10)))
            .map(|(_, status)| status)
            .map_err(|e| e.to_string())
    }

    pub fn set_voice_enabled(&self, enabled: bool) {
        self.voice.set_voice_enabled(enabled);
    }

    pub fn set_muted(&self, muted: bool) {
        self.voice.set_muted(muted);
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.voice.set_deafened(deafened);
    }

    pub fn set_peer_volume(&self, peer_key: &str, volume: f32) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.voice.set_peer_volume(peer, volume);
        true
    }

    pub fn set_peer_muted(&self, peer_key: &str, muted: bool) -> bool {
        let Some(peer) = parse_peer_id(peer_key) else {
            return false;
        };
        self.voice.set_peer_muted(peer, muted);
        true
    }
}

/// Godot 4 node exposing `linkpoint-core` manifold physics, CRDT state,
/// ephemeral 32-byte avatar packets, `Linkpoint-Android` deep links,
/// `WorldSession` safety hooks, and `VoiceSession` controls.
#[derive(GodotClass)]
#[class(base = Node)]
pub struct LinkpointWorldBridge {
    base: Base<Node>,
    controller: SphericalController,
    world: WorldCrdt,
    session_state: GdSessionState,
    avatar_safety: AvatarSafetyPolicy,
    chat: ChatSessionState,
}

#[godot_api]
impl INode for LinkpointWorldBridge {
    fn init(base: Base<Node>) -> Self {
        let controller = SphericalController::new(ManifoldKind::Sphere, Vec3::new(0.0, 64.0, 0.0));
        let world = WorldCrdt::new(42, ManifoldKind::Sphere, 64.0)
            .expect("default spherical world initializes");
        let session_state = GdSessionState::new("Godot World");
        Self {
            base,
            controller,
            world,
            session_state,
            avatar_safety: AvatarSafetyPolicy::default(),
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

    // ---- WorldSession safety hooks -----------------------------------------

    #[func]
    pub fn mute_peer(&mut self, peer_key: GString) -> bool {
        let key = peer_key.to_string();
        self.chat.set_peer_muted(&key, true);
        self.session_state.mute_peer(&key)
    }

    #[func]
    pub fn unmute_peer(&mut self, peer_key: GString) -> bool {
        let key = peer_key.to_string();
        self.chat.set_peer_muted(&key, false);
        self.session_state.unmute_peer(&key)
    }

    #[func]
    pub fn block_peer(&mut self, peer_key: GString) -> bool {
        let key = peer_key.to_string();
        self.chat.set_peer_muted(&key, true);
        self.session_state.block_peer(&key)
    }

    #[func]
    pub fn unblock_peer(&mut self, peer_key: GString) -> bool {
        let key = peer_key.to_string();
        self.chat.set_peer_muted(&key, false);
        self.session_state.unblock_peer(&key)
    }

    #[func]
    pub fn set_avatar_override(&self, peer_key: GString, mode: GString) -> bool {
        self.session_state
            .set_avatar_override(&peer_key.to_string(), &mode.to_string())
    }

    /// Enables or disables Avatar Safety Shield Safe Mode without restarting the session.
    #[func]
    pub fn set_safe_mode(&mut self, enabled: bool) {
        self.avatar_safety.safe_mode = enabled;
        self.session_state.set_safe_mode(enabled);
    }

    /// Returns whether Avatar Safety Shield Safe Mode is currently active.
    #[func]
    pub fn is_safe_mode(&self) -> bool {
        self.avatar_safety.safe_mode || self.session_state.is_safe_mode()
    }

    #[func]
    pub fn set_report_endpoint_url(&self, url: GString) {
        self.session_state.set_report_endpoint_url(&url.to_string());
    }

    /// Signs and delivers an abuse report over HTTPS; returns HTTP status code or `-1` on error.
    #[func]
    pub fn submit_abuse_report(
        &self,
        target_type: GString,
        target_id: GString,
        category: GString,
        notes: GString,
        timestamp_ms: i64,
    ) -> i32 {
        if timestamp_ms <= 0 {
            return -1;
        }
        match self.session_state.submit_abuse_report(
            &target_type.to_string(),
            &target_id.to_string(),
            &category.to_string(),
            &notes.to_string(),
            timestamp_ms as u64,
        ) {
            Ok(status) => i32::from(status),
            Err(_) => -1,
        }
    }

    // ---- VoiceSession controls ---------------------------------------------

    #[func]
    pub fn set_voice_enabled(&self, enabled: bool) {
        self.session_state.set_voice_enabled(enabled);
    }

    #[func]
    pub fn set_muted(&self, muted: bool) {
        self.session_state.set_muted(muted);
    }

    #[func]
    pub fn set_deafened(&self, deafened: bool) {
        self.session_state.set_deafened(deafened);
    }

    #[func]
    pub fn set_peer_volume(&self, peer_key: GString, volume: f32) -> bool {
        self.session_state
            .set_peer_volume(&peer_key.to_string(), volume)
    }

    /// Suppresses or restores incoming voice and chat from a peer locally.
    #[func]
    pub fn set_peer_muted(&mut self, peer_key: GString, muted: bool) -> bool {
        let key = peer_key.to_string();
        self.chat.set_peer_muted(&key, muted);
        self.session_state.set_peer_muted(&key, muted)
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use worlds_core::{format_ed25519_key, SignedAbuseReport};

    #[test]
    fn gdext_session_safety_voice_and_abuse_report() {
        let peer_secret = SecretKey::from_bytes(&[13u8; 32]);
        let peer_id = peer_secret.public();
        let peer_key = format_ed25519_key(peer_id);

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

        let state = GdSessionState::new("GDExt Safety World");
        state.set_report_endpoint_url(&format!("http://127.0.0.1:{port}/v1/reports"));

        assert!(state.mute_peer(&peer_key));
        assert!(state.session.safety.is_muted(peer_id));
        assert!(state.set_peer_muted(&peer_key, true));
        assert!(state.set_peer_volume(&peer_key, 0.75));

        state.set_safe_mode(true);
        assert!(state.is_safe_mode());
        assert!(state.set_avatar_override(&peer_key, "force_capsule"));

        state.set_voice_enabled(true);
        state.set_muted(false);
        state.set_deafened(true);
        assert!(state.voice.state().local_mic.deafened);

        assert!(state.block_peer(&peer_key));
        assert!(state.session.safety.is_blocked(peer_id));

        let status = state
            .submit_abuse_report(
                "peer",
                &peer_key,
                "harassment",
                "GDExt abuse report test",
                1_734_123_456_900,
            )
            .expect("submit_abuse_report succeeds");
        assert_eq!(status, 202);
        let received = rt.block_on(server_handle).unwrap();
        assert_eq!(received.notes, "GDExt abuse report test");
    }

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

    #[test]
    fn gdext_registers_voice_signaling_handler_on_router_and_enforces_safety() {
        use iroh::address_lookup::memory::MemoryLookup;
        use worlds_core::{send_voice_signal, VoiceSignalPayload};

        let state = GdSessionState::new("GDExt Voice Router World");
        let server_addr = state
            .endpoint_addr()
            .expect("voice signaling router active");
        let server_id = server_addr.id;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let lookup = MemoryLookup::new();
            lookup.add_endpoint_info(server_addr);
            let client = Endpoint::builder(presets::Minimal)
                .address_lookup(lookup)
                .bind()
                .await
                .expect("bind client endpoint");
            let client_id = client.id();
            let offer = VoiceSignalPayload::SdpOffer {
                sdp: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n".to_string(),
            };
            let cfg = VoiceConfig::default();

            // 1. Unadmitted peer is rejected by VoiceSignalingHandler.
            assert!(send_voice_signal(&client, server_id, &offer, &cfg)
                .await
                .is_err());
            assert!(state.voice.metrics().rejected_unauthorized() >= 1);

            // 2. Admitted peer succeeds over VOICE_SIGNAL_ALPN.
            state.voice.admit_peer(client_id);
            send_voice_signal(&client, server_id, &offer, &cfg)
                .await
                .expect("admitted peer voice signal accepted");
            assert_eq!(state.voice.metrics().signals_received(), 1);

            // 3. Blocking the peer via PeerSafetyStore immediately rejects further signals.
            assert!(state.block_peer(&format_ed25519_key(client_id)));
            assert!(send_voice_signal(&client, server_id, &offer, &cfg)
                .await
                .is_err());
            assert!(state.voice.metrics().rejected_unauthorized() >= 2);

            client.close().await;
        });
    }
}
