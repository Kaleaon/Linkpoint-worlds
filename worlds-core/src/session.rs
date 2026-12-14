use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use iroh::{EndpointId, SecretKey};

use crate::packet::AvatarPacket;
use crate::report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
use crate::safety::{AvatarOverride, AvatarRenderMode, PeerSafetyStore};
use crate::world_doc::{SceneProp, WorldDoc};

/// Ephemeral chat message attributed to an authenticated sender key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFrame {
    pub sender: EndpointId,
    pub timestamp_ms: u64,
    pub text: String,
}

/// Ephemeral voice frame attributed to an authenticated sender key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceFrame {
    pub sender: EndpointId,
    pub seq: u32,
    pub data: Vec<u8>,
}

/// Peer avatar state tracked inside `WorldSession` for `PlanetRenderer`.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedAvatar {
    pub peer: EndpointId,
    pub packet: AvatarPacket,
    pub gltf_asset_hash: Option<String>,
    pub render_mode: AvatarRenderMode,
}

#[derive(Debug, Clone)]
struct PeerAvatarRecord {
    packet: AvatarPacket,
    gltf_asset_hash: Option<String>,
}

/// Client-side B2/B3 session coordinating local safety filtering, Avatar Safety Shield,
/// CRDT prop visibility, and signed abuse report submission without requiring a central server.
pub struct WorldSession {
    pub safety: Arc<PeerSafetyStore>,
    pub world: Arc<WorldDoc>,
    avatars: RwLock<HashMap<EndpointId, PeerAvatarRecord>>,
    chat_inbox: RwLock<Vec<ChatFrame>>,
    voice_inbox: RwLock<Vec<VoiceFrame>>,
    report_endpoint: Option<(SocketAddr, String)>,
}

/// Input fields for signing and submitting an abuse report via [`WorldSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbuseReportRequest {
    pub target_type: ReportTargetType,
    pub target_id: String,
    pub category: ReportCategory,
    pub notes: String,
    pub timestamp_ms: u64,
}

impl WorldSession {
    pub fn new(world: Arc<WorldDoc>, safety: Arc<PeerSafetyStore>) -> Self {
        Self {
            safety,
            world,
            avatars: RwLock::new(HashMap::new()),
            chat_inbox: RwLock::new(Vec::new()),
            voice_inbox: RwLock::new(Vec::new()),
            report_endpoint: None,
        }
    }

    pub fn with_report_endpoint(mut self, addr: SocketAddr, path: impl Into<String>) -> Self {
        self.report_endpoint = Some((addr, path.into()));
        self
    }

    /// Mute a peer locally: suppresses incoming chat and voice within one frame.
    pub fn mute_peer(&self, peer: EndpointId) {
        self.safety.mute_peer(peer);
    }

    pub fn unmute_peer(&self, peer: EndpointId) {
        self.safety.unmute_peer(peer);
    }

    /// Block a peer locally: drops avatar datagrams, suppresses chat and voice,
    /// evicts their active avatar, and hides scene props authored by that key.
    pub fn block_peer(&self, peer: EndpointId) {
        self.safety.block_peer(peer);
        self.avatars.write().unwrap().remove(&peer);
    }

    pub fn unblock_peer(&self, peer: EndpointId) {
        self.safety.unblock_peer(peer);
    }

    /// Register or update a peer's B3 glTF avatar asset hash.
    pub fn set_peer_avatar_asset(&self, peer: EndpointId, gltf_asset_hash: Option<String>) {
        if self.safety.is_blocked(peer) {
            return;
        }
        if let Some(rec) = self.avatars.write().unwrap().get_mut(&peer) {
            rec.gltf_asset_hash = gltf_asset_hash;
        }
    }

    /// Per-peer Avatar Safety Shield show/hide override.
    pub fn set_avatar_override(&self, peer: EndpointId, override_: Option<AvatarOverride>) {
        self.safety.set_avatar_override(peer, override_);
    }

    /// One-tap Safe Mode toggle: takes effect immediately on the next `visible_avatars()` read
    /// without restarting `WorldSession`.
    pub fn set_safe_mode(&self, enabled: bool) {
        self.safety.set_safe_mode(enabled);
    }

    /// Ingress boundary for ephemeral avatar datagrams. Returns `false` if dropped due to block.
    pub fn ingest_avatar_packet(
        &self,
        origin: EndpointId,
        packet: AvatarPacket,
        gltf_asset_hash: Option<String>,
    ) -> bool {
        if self.safety.is_blocked(origin) {
            return false;
        }
        let mut guard = self.avatars.write().unwrap();
        let entry = guard.entry(origin).or_insert_with(|| PeerAvatarRecord {
            packet,
            gltf_asset_hash: gltf_asset_hash.clone(),
        });
        if packet.tick >= entry.packet.tick {
            entry.packet = packet;
        }
        if gltf_asset_hash.is_some() {
            entry.gltf_asset_hash = gltf_asset_hash;
        }
        true
    }

    /// Ingress boundary for chat messages. Returns `false` if suppressed due to mute or block.
    pub fn ingest_chat(&self, msg: ChatFrame) -> bool {
        if self.safety.is_chat_or_voice_suppressed(msg.sender) {
            return false;
        }
        self.chat_inbox.write().unwrap().push(msg);
        true
    }

    /// Ingress boundary for WebRTC voice frames. Returns `false` if suppressed due to mute or block.
    pub fn ingest_voice(&self, frame: VoiceFrame) -> bool {
        if self.safety.is_chat_or_voice_suppressed(frame.sender) {
            return false;
        }
        self.voice_inbox.write().unwrap().push(frame);
        true
    }

    /// Snapshot of currently visible avatars for `PlanetRenderer`, with Avatar Safety Shield
    /// render modes computed live from `PeerSafetyStore`.
    pub fn visible_avatars(&self) -> Vec<RenderedAvatar> {
        let guard = self.avatars.read().unwrap();
        guard
            .iter()
            .filter_map(|(&peer, rec)| {
                let mode = self.safety.resolve_avatar_render_mode(peer);
                if mode == AvatarRenderMode::Hidden {
                    None
                } else {
                    Some(RenderedAvatar {
                        peer,
                        packet: rec.packet,
                        gltf_asset_hash: rec.gltf_asset_hash.clone(),
                        render_mode: mode,
                    })
                }
            })
            .collect()
    }

    /// Snapshot of scene props from the CRDT, locally hiding any props authored by blocked peers.
    pub fn visible_props(&self) -> Vec<SceneProp> {
        self.world.visible_objects(&self.safety)
    }

    pub fn drain_chat(&self) -> Vec<ChatFrame> {
        std::mem::take(&mut *self.chat_inbox.write().unwrap())
    }

    pub fn drain_voice(&self) -> Vec<VoiceFrame> {
        std::mem::take(&mut *self.voice_inbox.write().unwrap())
    }

    /// Sign and deliver an abuse report to the configured directory or world host endpoint.
    pub async fn submit_abuse_report(
        &self,
        reporter_secret: &SecretKey,
        request: AbuseReportRequest,
        timeout: Duration,
    ) -> Result<(SignedAbuseReport, u16)> {
        let (addr, path) = self
            .report_endpoint
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no report endpoint configured on WorldSession"))?;
        let report = SignedAbuseReport::sign(
            reporter_secret,
            request.target_type,
            request.target_id,
            request.category,
            request.notes,
            request.timestamp_ms,
        )?;
        let status = deliver_report_http(*addr, path, &report, timeout).await?;
        Ok((report, status))
    }
}
