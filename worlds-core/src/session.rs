//! First-run onboarding state machine, world hosting (1-to-1 & iroh-gossip),
//! deep-link joining, non-blocking post-session identity backup prompts,
//! client-side B2/B3 [`WorldSession`] safety coordinator, 1-to-1 P2P sessions,
//! and multi-peer gossip swarms:
//! - Hardened signed-intent sessions (`run_session`, `run_planet_swarm`) enforcing
//!   host-gated build intents and signature verification before `LoroDoc::import`.
//! - `iroh` QUIC 1-to-1 sessions (`run_host`, `run_join`, `run_iroh_session`,
//!   `run_datagram_loop`) offloading all `LoroDoc` work to [`CrdtWorker`].

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, Mutex};
use tracing::{debug, warn};

use crate::abi::{AsyncWasmResponse, LocalSimSnapshot, LocalTickInput};
use crate::authority::{DiffVerifier, HostAuthority};
use crate::backup::{
    commit_verified_restore, decrypt_with_passkey_prf, import_legacy_recovery_kit,
    restore_from_recovery_phrase, restore_from_vault_bytes, BackupError, BackupGate,
    BackupGateError, PasskeyBackupEnvelope, PlayerAssetState, ProtectedAction, RecoveryKitFile,
    VerifiedRestore,
};
use crate::chat::{ChatChannel, ChatMessage, CHAT_INBOX_CAPACITY};
use crate::crdt_worker::{CrdtHandle, CrdtWorker};
use crate::datagram::{ItemTransformDatagram, WorldHostReconciler};
use crate::health::{BlockedActionNotice, ItemStatusBadge};
use crate::identity::{ensure_first_launch_identity, DidIdentity, IdentityError, KeychainStore};
use crate::manifold::{Manifold, ManifoldSurface, Vec3d};
use crate::packet::AvatarPacket as CanonicalAvatarPacket;
pub use crate::protocol::AvatarPacket;
use crate::protocol::{
    AvatarFrame, CreatorRpcTransport, IntentResult, ObjectReturnNotice, ProtocolError,
    ScriptRpcMessage, SignedIntentEnvelope, WireFrame, MSG_AVATAR_POS, MSG_BUILD_INTENT,
    MSG_CRDT_DIFF, MSG_INTENT_RESULT, MSG_RETURN_NOTICE, MSG_SCRIPT_RPC, MSG_SYNC_REQ,
};
use crate::remote_wasm::RpcBatch;
use crate::report::{
    deliver_report_https, deliver_report_https_with_root_certs, ReportCategory, ReportTargetType,
    SignedAbuseReport,
};
use crate::runtime::InteractiveItemRuntime;
use crate::safety::{parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore};
use crate::signed_invite::{
    now_unix_secs, parse_join_input_at, EndpointTicket as SignedEndpointTicket, InviteBundle,
    InviteError, InvitePayload, JoinInput, SessionMode, DEFAULT_HTTPS_FALLBACK_BASE,
};
use crate::terrain::PlanetParams;
use crate::voice::{AdmittedPeers, VoiceConfig, VoiceSession};
use crate::wasm_session::SafeDismount;
use crate::world::{ManifoldKind, TopicId, WorldConfig, DEFAULT_WORLD_RADIUS_METERS};
use crate::world_doc::{SceneProp, WorldDoc};

/// Active world session details.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveWorldSession {
    pub world_name: String,
    pub host_name: String,
    pub mode: SessionMode,
    pub is_host: bool,
    pub invite: Option<InviteBundle>,
}

/// Tracks onboarding progress so new players always enter a world BEFORE being
/// prompted to back up their identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnboardingPhase {
    /// Player just launched for the first time and hasn't completed a world session yet.
    ReadyToExplore,
    /// Player is currently inside a world.
    InWorld,
    /// Player completed their first world session; show non-blocking backup prompt.
    PromptIdentityBackup,
    /// Player has enabled passkey backup or exported a recovery kit.
    IdentityProtected,
    /// Player dismissed the non-blocking prompt for now (can still back up later).
    BackupDeferred,
}

/// View model for the "Invite Friends" panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePanelView {
    pub world_name: String,
    pub mode_label: &'static str,
    pub copy_invite_link: String,
    pub deep_link: String,
    pub qr_svg: String,
    /// Only revealed when the user explicitly expands the "Advanced" toggle.
    pub advanced_raw_ticket: String,
    pub advanced_expanded: bool,
}

/// Abstraction over the `iroh` P2P transport (1-to-1 QUIC & `iroh-gossip` swarm).
pub trait TransportConnector: Send + Sync {
    /// Starts hosting a 1-to-1 or `iroh-gossip` session and returns `(endpoint_ticket, topic_id)`.
    fn start_host(
        &self,
        host_pubkey: [u8; 32],
        mode: SessionMode,
    ) -> Result<(SignedEndpointTicket, TopicId), InviteError>;

    /// Connects to a hosted world from a verified `JoinInput` (signed invite or raw ticket).
    fn join_session(&self, joiner_did: &str, input: &JoinInput) -> Result<(), InviteError>;
}

/// Local deterministic transport used for offline previews and integration tests.
pub struct LocalSimulatedTransport {
    pub peer_online: bool,
}

impl Default for LocalSimulatedTransport {
    fn default() -> Self {
        Self { peer_online: true }
    }
}

impl TransportConnector for LocalSimulatedTransport {
    fn start_host(
        &self,
        host_pubkey: [u8; 32],
        _mode: SessionMode,
    ) -> Result<(SignedEndpointTicket, TopicId), InviteError> {
        let ticket = SignedEndpointTicket {
            node_id: host_pubkey,
            addrs: vec!["127.0.0.1:4433".to_string()],
            relay_url: Some("https://relay.linkpoint.world".to_string()),
        };
        let mut topic_id = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut topic_id);
        Ok((ticket, topic_id))
    }

    fn join_session(&self, _joiner_did: &str, input: &JoinInput) -> Result<(), InviteError> {
        match input {
            JoinInput::Invite(payload) => {
                payload.decoded_ticket()?;
            }
            JoinInput::LegacyInvite(legacy) => {
                crate::signed_invite::EndpointTicket::decode(&legacy.ticket)?;
            }
            JoinInput::RawTicket(ticket) => {
                if ticket.addrs.is_empty() {
                    return Err(InviteError::MalformedTicket(
                        "endpoint ticket contains no reachable addresses".into(),
                    ));
                }
            }
        }
        if !self.peer_online {
            return Err(InviteError::OfflinePeer);
        }
        Ok(())
    }
}

/// High-level client orchestrating silent DID creation, hosting, deep-link joining,
/// non-blocking backup prompts, and start-screen identity restore.
pub struct WorldClient {
    keychain: Arc<dyn KeychainStore>,
    identity: DidIdentity,
    created_on_launch: bool,
    display_name: String,
    onboarding_phase: OnboardingPhase,
    backup_gate: BackupGate,
    completed_sessions: u32,
    active_session: Option<ActiveWorldSession>,
    redirect_base: String,
}

impl WorldClient {
    /// Launches the client, silently creating a DID keypair in the OS secure keychain
    /// on first run without blocking the player from entering a world.
    pub fn launch(
        keychain: Arc<dyn KeychainStore>,
        display_name: impl Into<String>,
    ) -> Result<Self, IdentityError> {
        let (identity, created_on_launch) = ensure_first_launch_identity(keychain.as_ref())?;
        Ok(Self {
            keychain,
            identity,
            created_on_launch,
            display_name: display_name.into(),
            onboarding_phase: OnboardingPhase::ReadyToExplore,
            backup_gate: BackupGate::new(),
            completed_sessions: 0,
            active_session: None,
            redirect_base: DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
        })
    }

    pub fn backup_gate(&self) -> &BackupGate {
        &self.backup_gate
    }

    pub fn backup_gate_mut(&mut self) -> &mut BackupGate {
        &mut self.backup_gate
    }

    /// Enforces [`BackupGate`] only for paid marketplace purchases or creator
    /// asset uploads; free world exploration is never blocked.
    pub fn check_backup_gate(&self, action: ProtectedAction) -> Result<(), BackupGateError> {
        self.backup_gate.check_action(action)
    }

    pub fn identity(&self) -> &DidIdentity {
        &self.identity
    }

    pub fn created_on_launch(&self) -> bool {
        self.created_on_launch
    }

    pub fn onboarding_phase(&self) -> OnboardingPhase {
        self.onboarding_phase
    }

    pub fn active_session(&self) -> Option<&ActiveWorldSession> {
        self.active_session.as_ref()
    }

    /// Returns `true` only after the player completes their first world session
    /// and has not yet protected or deferred identity backup.
    pub fn should_show_backup_prompt(&self) -> bool {
        self.onboarding_phase == OnboardingPhase::PromptIdentityBackup
    }

    /// Starts hosting a 1-to-1 or `iroh-gossip` world and returns the "Invite Friends" panel view
    /// backed by an Ed25519-signed `InviteBundle`.
    pub fn host_world(
        &mut self,
        world_name: impl Into<String>,
        mode: SessionMode,
        expires_at: Option<u64>,
        transport: &dyn TransportConnector,
    ) -> Result<InvitePanelView, InviteError> {
        let world_name = world_name.into();
        let host_signing_key = self.identity.signing_key();
        let host_pubkey = host_signing_key.verifying_key().to_bytes();
        let (ticket, topic_id) = transport.start_host(host_pubkey, mode)?;

        let mut world = WorldConfig::new_random(
            &world_name,
            ManifoldKind::Sphere,
            DEFAULT_WORLD_RADIUS_METERS,
            host_pubkey,
        )
        .map_err(|e| InviteError::InvalidMetadata(e.to_string()))?;
        world.topic_id = topic_id;

        let payload = InvitePayload::create_signed_with_expiry(
            &world,
            &ticket,
            host_signing_key,
            now_unix_secs(),
            expires_at,
        );
        let bundle = payload.build_bundle(&self.redirect_base)?;
        let panel = InvitePanelView {
            world_name: world.world_name.clone(),
            mode_label: mode.plain_language_label(),
            copy_invite_link: bundle.https_fragment_url.clone(),
            deep_link: bundle.deep_link.clone(),
            qr_svg: bundle.qr_svg.clone(),
            advanced_raw_ticket: payload.ticket.clone(),
            advanced_expanded: false,
        };

        self.active_session = Some(ActiveWorldSession {
            world_name: world.world_name,
            host_name: self.display_name.clone(),
            mode,
            is_host: true,
            invite: Some(bundle),
        });
        self.onboarding_phase = OnboardingPhase::InWorld;
        Ok(panel)
    }

    /// Handles an OS deep link (`linkpoint://join#<compact>`), HTTPS fragment URL
    /// (`https://linkpoint.world/join#<compact>`), raw `lpticket1_` ticket,
    /// or pasted compact invite code and joins the target world without CLI arguments.
    pub fn join_from_deep_link(
        &mut self,
        input: &str,
        now_unix: u64,
        transport: &dyn TransportConnector,
    ) -> Result<&ActiveWorldSession, InviteError> {
        let join_input = parse_join_input_at(input, now_unix)?;
        transport.join_session(self.identity.did(), &join_input)?;

        let (world_name, host_name, mode) = match join_input {
            JoinInput::Invite(payload) => (
                payload.world_name,
                hex::encode(&payload.host_pubkey[..8]),
                SessionMode::GossipSwarm,
            ),
            JoinInput::LegacyInvite(legacy) => {
                let mode = if legacy.topic_id.is_some() {
                    SessionMode::GossipSwarm
                } else {
                    SessionMode::Direct
                };
                (
                    legacy.world_name,
                    legacy.host_name.unwrap_or_else(|| "Host".to_string()),
                    mode,
                )
            }
            JoinInput::RawTicket(ticket) => (
                "Direct World".to_string(),
                hex::encode(&ticket.node_id[..8]),
                SessionMode::Direct,
            ),
        };

        self.active_session = Some(ActiveWorldSession {
            world_name,
            host_name,
            mode,
            is_host: false,
            invite: None,
        });
        self.onboarding_phase = OnboardingPhase::InWorld;
        Ok(self.active_session.as_ref().expect("just set"))
    }

    /// Leaves the active world session. After the player's first completed world
    /// session, transitions to `PromptIdentityBackup` (non-blocking).
    pub fn leave_world(&mut self) {
        if self.active_session.take().is_some() {
            self.completed_sessions += 1;
            if self.completed_sessions == 1 && self.onboarding_phase == OnboardingPhase::InWorld {
                self.onboarding_phase = OnboardingPhase::PromptIdentityBackup;
            } else if self.onboarding_phase == OnboardingPhase::InWorld {
                self.onboarding_phase = OnboardingPhase::ReadyToExplore;
            }
        }
    }

    /// Marks the player's identity as backed up (passkey or recovery kit).
    pub fn mark_identity_protected(&mut self) {
        self.onboarding_phase = OnboardingPhase::IdentityProtected;
    }

    /// Dismisses the non-blocking "Protect Your Identity" prompt without blocking play.
    pub fn dismiss_backup_prompt(&mut self) {
        if self.onboarding_phase == OnboardingPhase::PromptIdentityBackup {
            self.onboarding_phase = OnboardingPhase::BackupDeferred;
        }
    }

    /// Restores identity on the start screen from a passkey PRF backup envelope,
    /// verifies the DID, saves it to the keychain, and loads player state.
    pub fn restore_with_passkey<F>(
        &mut self,
        envelope: &PasskeyBackupEnvelope,
        prf_secret: &[u8; 32],
        load_state_for_did: F,
    ) -> Result<VerifiedRestore, BackupError>
    where
        F: FnOnce(&str) -> Option<PlayerAssetState>,
    {
        let restored_id = decrypt_with_passkey_prf(envelope, prf_secret)?;
        let verified =
            commit_verified_restore(restored_id, self.keychain.as_ref(), load_state_for_did)?;
        self.identity = verified.identity.clone();
        self.onboarding_phase = OnboardingPhase::IdentityProtected;
        Ok(verified)
    }

    /// Restores identity on the start screen from a 24-word BIP-39 recovery phrase.
    pub fn restore_with_phrase<F>(
        &mut self,
        phrase: &str,
        load_state_for_did: F,
    ) -> Result<VerifiedRestore, BackupError>
    where
        F: FnOnce(&str) -> Option<PlayerAssetState>,
    {
        let restored_id = restore_from_recovery_phrase(phrase)?;
        let verified =
            commit_verified_restore(restored_id, self.keychain.as_ref(), load_state_for_did)?;
        self.identity = verified.identity.clone();
        self.onboarding_phase = OnboardingPhase::IdentityProtected;
        Ok(verified)
    }

    /// Restores identity on the start screen from a canonical `lpvault/v1`
    /// passphrase-encrypted vault blob.
    pub fn restore_with_vault<F>(
        &mut self,
        vault_bytes: &[u8],
        passphrase: &str,
        load_state_for_did: F,
    ) -> Result<VerifiedRestore, BackupError>
    where
        F: FnOnce(&str) -> Option<PlayerAssetState>,
    {
        let (restored_id, _payload) = restore_from_vault_bytes(vault_bytes, passphrase)?;
        let verified =
            commit_verified_restore(restored_id, self.keychain.as_ref(), load_state_for_did)?;
        self.identity = verified.identity.clone();
        self.onboarding_phase = OnboardingPhase::IdentityProtected;
        Ok(verified)
    }

    /// Restores identity in read-only migration mode from a deprecated
    /// `linkpoint-recovery-kit-v1` (`.lpkey.json`) file, attaching a plain-language
    /// warning guiding immediate upgrade to `lpvault/v1`.
    pub fn restore_with_recovery_kit<F>(
        &mut self,
        kit: &RecoveryKitFile,
        passphrase: &str,
        load_state_for_did: F,
    ) -> Result<VerifiedRestore, BackupError>
    where
        F: FnOnce(&str) -> Option<PlayerAssetState>,
    {
        let migrated = import_legacy_recovery_kit(kit, passphrase)?;
        let mut verified = commit_verified_restore(
            migrated.identity,
            self.keychain.as_ref(),
            load_state_for_did,
        )?;
        verified.migration_warning = Some(migrated.migration_warning);
        self.identity = verified.identity.clone();
        self.onboarding_phase = OnboardingPhase::PromptIdentityBackup;
        Ok(verified)
    }
}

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
    pub packet: CanonicalAvatarPacket,
    pub gltf_asset_hash: Option<String>,
    pub render_mode: AvatarRenderMode,
}

#[derive(Debug, Clone)]
struct PeerAvatarRecord {
    packet: CanonicalAvatarPacket,
    gltf_asset_hash: Option<String>,
}

/// Default HTTPS directory endpoint URL for signed abuse reports.
/// Overridable via `LINKPOINT_REPORT_ENDPOINT_URL`, [`WorldSession::with_report_endpoint_url`],
/// or [`WorldSession::set_report_endpoint_url`].
pub const DEFAULT_REPORT_ENDPOINT_URL: &str = "https://directory.linkpoint.worlds/v1/reports";

/// Framed `MSG_SCRIPT_RPC` transport backed by [`WorldSession`] stream channels.
///
/// Outbound [`RpcBatch`] values are encoded as `WireFrame::ScriptRpc` frames
/// (prefixed with `MSG_SCRIPT_RPC`) and sent without blocking the 30–60 Hz tick
/// loop. Inbound `MSG_SCRIPT_RPC` frames delivered to [`WorldSession::ingest_script_rpc_frame`]
/// are drained non-blockingly on the next tick.
#[derive(Clone)]
pub struct SessionCreatorRpcTransport {
    outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
    inbox: Arc<std::sync::Mutex<VecDeque<AsyncWasmResponse>>>,
}

impl SessionCreatorRpcTransport {
    pub fn new(
        outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
        inbox: Arc<std::sync::Mutex<VecDeque<AsyncWasmResponse>>>,
    ) -> Self {
        Self { outbound_tx, inbox }
    }
}

impl CreatorRpcTransport for SessionCreatorRpcTransport {
    fn submit_batch(&mut self, _endpoint_id: &str, batch: RpcBatch) -> Result<(), ProtocolError> {
        let frame = WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchRequest {
            batch_id: batch.batch_id,
            item_id: batch.item_id,
            sent_at_ms: batch.sent_at_ms,
            envelopes: batch.envelopes,
        })
        .encode()?;
        self.outbound_tx.send(frame).map_err(|_| {
            ProtocolError::Transport("WorldSession MSG_SCRIPT_RPC channel closed".into())
        })
    }

    fn drain_responses(&mut self, _now_ms: u64) -> Vec<AsyncWasmResponse> {
        self.inbox
            .lock()
            .map(|mut guard| guard.drain(..).collect())
            .unwrap_or_default()
    }

    async fn exchange_script_rpc(
        &self,
        _endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError> {
        if frame_bytes.first().copied() != Some(MSG_SCRIPT_RPC) {
            return Err(ProtocolError::Transport(
                "expected MSG_SCRIPT_RPC frame".into(),
            ));
        }
        self.outbound_tx.send(frame_bytes).map_err(|_| {
            ProtocolError::Transport("WorldSession MSG_SCRIPT_RPC channel closed".into())
        })?;
        Ok(Vec::new())
    }
}

/// Client-side B2/B3 session coordinating local safety filtering, Avatar Safety Shield,
/// CRDT prop visibility, optional voice session coupling, interactive item runtimes over
/// `MSG_SCRIPT_RPC`, and HTTPS signed abuse report submission without requiring a central server.
pub struct WorldSession {
    pub safety: Arc<PeerSafetyStore>,
    pub world: Arc<WorldDoc>,
    voice: RwLock<Option<Arc<VoiceSession>>>,
    avatars: RwLock<HashMap<EndpointId, PeerAvatarRecord>>,
    chat_inbox: RwLock<VecDeque<ChatMessage>>,
    voice_inbox: RwLock<Vec<VoiceFrame>>,
    report_endpoint: RwLock<Option<String>>,
    interactive_items: RwLock<HashMap<u64, InteractiveItemRuntime>>,
    item_host_reconciler: RwLock<WorldHostReconciler>,
    script_rpc_inbox: Arc<std::sync::Mutex<VecDeque<AsyncWasmResponse>>>,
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
        let default_url = std::env::var("LINKPOINT_REPORT_ENDPOINT_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_REPORT_ENDPOINT_URL.to_string());
        Self {
            safety,
            world,
            voice: RwLock::new(None),
            avatars: RwLock::new(HashMap::new()),
            chat_inbox: RwLock::new(VecDeque::with_capacity(CHAT_INBOX_CAPACITY)),
            voice_inbox: RwLock::new(Vec::new()),
            report_endpoint: RwLock::new(Some(default_url)),
            interactive_items: RwLock::new(HashMap::new()),
            item_host_reconciler: RwLock::new(WorldHostReconciler::new()),
            script_rpc_inbox: Arc::new(std::sync::Mutex::new(VecDeque::new())),
        }
    }

    /// Registers a unified [`InteractiveItemRuntime`] with this live [`WorldSession`].
    pub fn register_interactive_item(&self, runtime: InteractiveItemRuntime) {
        let item_id = runtime.manifest.item_id;
        self.interactive_items
            .write()
            .unwrap()
            .insert(item_id, runtime);
    }

    /// Removes a previously registered [`InteractiveItemRuntime`] from this session.
    pub fn unregister_interactive_item(&self, item_id: u64) -> Option<InteractiveItemRuntime> {
        self.interactive_items.write().unwrap().remove(&item_id)
    }

    /// Returns the number of active interactive items registered in this session.
    pub fn interactive_item_count(&self) -> usize {
        self.interactive_items.read().unwrap().len()
    }

    /// Creates a [`SessionCreatorRpcTransport`] wired to this session's inbound
    /// `MSG_SCRIPT_RPC` queue and the provided outbound framed stream channel.
    pub fn script_rpc_transport(
        &self,
        outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
    ) -> SessionCreatorRpcTransport {
        SessionCreatorRpcTransport::new(outbound_tx, Arc::clone(&self.script_rpc_inbox))
    }

    /// Ingests an inbound framed `MSG_SCRIPT_RPC` wire frame received from the
    /// session stream, queuing any [`AsyncWasmResponse`] entries for non-blocking
    /// consumption on the next 30–60 Hz tick.
    pub fn ingest_script_rpc_frame(&self, frame_bytes: &[u8]) -> Result<usize, ProtocolError> {
        match WireFrame::decode(frame_bytes)? {
            WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchResponse { responses, .. }) => {
                let count = responses.len();
                self.script_rpc_inbox.lock().unwrap().extend(responses);
                Ok(count)
            }
            WireFrame::ScriptRpc(_) => Ok(0),
            _ => Err(ProtocolError::Transport(
                "expected MSG_SCRIPT_RPC wire frame".into(),
            )),
        }
    }

    /// Steps a registered [`InteractiveItemRuntime`] at 30–60 Hz over any
    /// [`CreatorRpcTransport`] without blocking on remote RPC round trips.
    pub fn tick_interactive_item<T: CreatorRpcTransport + ?Sized>(
        &self,
        item_id: u64,
        input: LocalTickInput,
        now_ms: u64,
        transport: &mut T,
    ) -> Option<(LocalSimSnapshot, ItemTransformDatagram)> {
        let mut items = self.interactive_items.write().unwrap();
        let runtime = items.get_mut(&item_id)?;
        let mut host = self.item_host_reconciler.write().unwrap();
        Some(runtime.tick(input, now_ms, &mut host, transport))
    }

    /// Returns the unified plain-language [`ItemStatusBadge`] for a registered item.
    pub fn item_status_badge(&self, item_id: u64, now_ms: u64) -> Option<ItemStatusBadge> {
        let items = self.interactive_items.read().unwrap();
        items.get(&item_id).map(|rt| rt.status_badge(now_ms))
    }

    /// Drains any [`BlockedActionNotice`] events emitted by a registered item.
    pub fn drain_item_blocked_actions(&self, item_id: u64) -> Vec<BlockedActionNotice> {
        let mut items = self.interactive_items.write().unwrap();
        items
            .get_mut(&item_id)
            .map(InteractiveItemRuntime::drain_blocked_actions)
            .unwrap_or_default()
    }

    /// Triggers a manual retry on a registered offline item.
    pub fn trigger_item_manual_retry(&self, item_id: u64, now_ms: u64) -> bool {
        let mut items = self.interactive_items.write().unwrap();
        items
            .get_mut(&item_id)
            .map(|rt| rt.trigger_manual_retry(now_ms))
            .unwrap_or(false)
    }

    /// Safely dismounts a seated avatar from a registered interactive item.
    pub fn safe_dismount_item(
        &self,
        item_id: u64,
        vehicle_pos: Vec3d,
        manifold: &ManifoldSurface,
    ) -> Option<SafeDismount> {
        let mut items = self.interactive_items.write().unwrap();
        items
            .get_mut(&item_id)
            .map(|rt| rt.safe_dismount(vehicle_pos, manifold))
    }

    /// Attach a [`VoiceSession`] so local mute/unmute/block/unblock actions synchronize
    /// spatial voice muting and signaling admission immediately.
    pub fn with_voice_session(self, voice: Arc<VoiceSession>) -> Self {
        *self.voice.write().unwrap() = Some(voice);
        self
    }

    /// Attach or replace the [`VoiceSession`] on an existing [`WorldSession`] (for example,
    /// after asynchronous QUIC `Endpoint::bind` completes off the UI thread).
    pub fn attach_voice_session(&self, voice: Arc<VoiceSession>) {
        *self.voice.write().unwrap() = Some(voice);
    }

    /// Returns the attached [`VoiceSession`], if any.
    pub fn voice_session(&self) -> Option<Arc<VoiceSession>> {
        self.voice.read().unwrap().as_ref().map(Arc::clone)
    }

    /// Configure a full HTTPS (or loopback HTTP) abuse report endpoint URL.
    pub fn with_report_endpoint_url(self, url: impl Into<String>) -> Self {
        *self.report_endpoint.write().unwrap() = Some(url.into());
        self
    }

    /// Update the configured abuse report endpoint URL at runtime.
    pub fn set_report_endpoint_url(&self, url: impl Into<String>) {
        *self.report_endpoint.write().unwrap() = Some(url.into());
    }

    /// Returns the currently configured abuse report endpoint URL, if any.
    pub fn report_endpoint_url(&self) -> Option<String> {
        self.report_endpoint.read().unwrap().clone()
    }

    /// Backward-compatible helper for configuring a loopback `SocketAddr` + path endpoint.
    pub fn with_report_endpoint(self, addr: SocketAddr, path: impl Into<String>) -> Self {
        let path = path.into();
        let normalized_path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        self.with_report_endpoint_url(format!("http://{addr}{normalized_path}"))
    }

    /// Mute a peer locally: suppresses incoming chat and voice within one frame,
    /// and synchronizes `VoiceSession::set_peer_muted` without holding `PeerSafetyStore` locks.
    pub fn mute_peer(&self, peer: EndpointId) {
        self.safety.mute_peer(peer);
        if let Some(voice) = self.voice_session() {
            voice.set_peer_muted(peer, true);
        }
    }

    pub fn unmute_peer(&self, peer: EndpointId) {
        self.safety.unmute_peer(peer);
        let still_blocked = self.safety.is_blocked(peer);
        if let Some(voice) = self.voice_session() {
            voice.set_peer_muted(peer, still_blocked);
        }
    }

    /// Block a peer locally: drops avatar datagrams, suppresses chat and voice,
    /// evicts their active avatar, hides scene props authored by that key,
    /// and revokes `VoiceSession` signaling admission.
    pub fn block_peer(&self, peer: EndpointId) {
        self.safety.block_peer(peer);
        self.avatars.write().unwrap().remove(&peer);
        if let Some(voice) = self.voice_session() {
            voice.revoke_peer(&peer);
        }
    }

    pub fn unblock_peer(&self, peer: EndpointId) {
        self.safety.unblock_peer(peer);
        let still_muted = self.safety.is_muted(peer);
        if let Some(voice) = self.voice_session() {
            if !still_muted {
                voice.set_peer_muted(peer, false);
            }
        }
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
        packet: CanonicalAvatarPacket,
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
    ///
    /// Bounded to [`CHAT_INBOX_CAPACITY`] (256) entries with drop-oldest backpressure.
    pub fn ingest_chat(&self, msg: ChatFrame) -> bool {
        self.ingest_chat_message(ChatMessage {
            channel: ChatChannel::Say,
            sender: msg.sender,
            recipient: None,
            timestamp_ms: msg.timestamp_ms,
            text: msg.text,
        })
    }

    /// Ingress boundary for full channel-scoped `TAG_CHAT` messages.
    /// Returns `false` if suppressed due to mute or block.
    ///
    /// Bounded to [`CHAT_INBOX_CAPACITY`] (256) entries with drop-oldest backpressure.
    pub fn ingest_chat_message(&self, msg: ChatMessage) -> bool {
        if self.safety.is_chat_or_voice_suppressed(msg.sender) {
            return false;
        }
        let mut inbox = self.chat_inbox.write().unwrap();
        if inbox.len() >= CHAT_INBOX_CAPACITY {
            inbox.pop_front();
        }
        inbox.push_back(msg);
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
        self.chat_inbox
            .write()
            .unwrap()
            .drain(..)
            .map(|msg| ChatFrame {
                sender: msg.sender,
                timestamp_ms: msg.timestamp_ms,
                text: msg.text,
            })
            .collect()
    }

    /// Drains all buffered `TAG_CHAT` messages (with channel and optional recipient) without blocking.
    pub fn drain_chat_messages(&self) -> Vec<ChatMessage> {
        self.chat_inbox.write().unwrap().drain(..).collect()
    }

    pub fn drain_voice(&self) -> Vec<VoiceFrame> {
        std::mem::take(&mut *self.voice_inbox.write().unwrap())
    }

    /// Sign and deliver an abuse report over HTTPS to the configured directory or world host endpoint.
    pub async fn submit_abuse_report(
        &self,
        reporter_secret: &SecretKey,
        request: AbuseReportRequest,
        timeout: Duration,
    ) -> Result<(SignedAbuseReport, u16)> {
        let url = self
            .report_endpoint
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no report endpoint configured on WorldSession"))?;
        let report = SignedAbuseReport::sign(
            reporter_secret,
            request.target_type,
            request.target_id,
            request.category,
            request.notes,
            request.timestamp_ms,
        )?;
        let status = deliver_report_https(&url, &report, timeout).await?;
        Ok((report, status))
    }

    /// Sign and deliver an abuse report over HTTPS using custom root certificates
    /// (for private/enterprise CAs and local TLS integration tests).
    pub async fn submit_abuse_report_with_root_certs(
        &self,
        reporter_secret: &SecretKey,
        request: AbuseReportRequest,
        timeout: Duration,
        custom_roots: rustls::RootCertStore,
    ) -> Result<(SignedAbuseReport, u16)> {
        let url = self
            .report_endpoint
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no report endpoint configured on WorldSession"))?;
        let report = SignedAbuseReport::sign(
            reporter_secret,
            request.target_type,
            request.target_id,
            request.category,
            request.notes,
            request.timestamp_ms,
        )?;
        let status =
            deliver_report_https_with_root_certs(&url, &report, timeout, Some(custom_roots))
                .await?;
        Ok((report, status))
    }
}

/// Typed error returned by [`BlockingWorldSession`] and [`parse_peer_id`].
#[derive(Debug, thiserror::Error)]
pub enum BlockingSessionError {
    #[error("failed to build background runtime: {0}")]
    RuntimeInit(String),
    #[error("failed to bind iroh voice endpoint: {0}")]
    EndpointBind(String),
    #[error("invalid peer key '{peer_key}': {reason}")]
    InvalidPeerKey { peer_key: String, reason: String },
    #[error("{0}")]
    AbuseReport(String),
    #[error("{0}")]
    SafetyVault(String),
}

type BlockingResult<T> = std::result::Result<T, BlockingSessionError>;

/// Parses a peer key in either `ed25519:<hex>` format or raw `iroh::EndpointId` format.
pub fn parse_peer_id(peer_key: &str) -> BlockingResult<EndpointId> {
    parse_ed25519_key(peer_key).or_else(|_| {
        peer_key
            .parse::<EndpointId>()
            .map_err(|e| BlockingSessionError::InvalidPeerKey {
                peer_key: peer_key.to_string(),
                reason: e.to_string(),
            })
    })
}

/// Blocking FFI facade wrapping a 2-worker Tokio runtime, [`WorldSession`], and [`VoiceSession`].
pub struct BlockingWorldSession {
    runtime: tokio::runtime::Runtime,
    session: Arc<WorldSession>,
    voice: Arc<VoiceSession>,
    reporter_secret: SecretKey,
}

impl BlockingWorldSession {
    pub fn new(world_name: &str, report_endpoint_url: Option<&str>) -> BlockingResult<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| BlockingSessionError::RuntimeInit(e.to_string()))?;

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
            .map_err(|e| BlockingSessionError::EndpointBind(e.to_string()))?;

        let safety = Arc::new(PeerSafetyStore::new());
        let (voice, _handler) = VoiceSession::new_with_safety(
            endpoint,
            AdmittedPeers::new(),
            VoiceConfig::default(),
            Arc::clone(&safety),
        );
        let voice = Arc::new(voice);
        let world = Arc::new(WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            world_name,
            &reporter_secret.public().to_string(),
        ));
        let mut session = WorldSession::new(world, safety).with_voice_session(Arc::clone(&voice));
        if let Some(url) = report_endpoint_url {
            session = session.with_report_endpoint_url(url);
        }
        Ok(Self {
            runtime,
            session: Arc::new(session),
            voice,
            reporter_secret,
        })
    }

    pub fn mute_peer(&self, peer_key: &str) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.session.mute_peer(p))
    }
    pub fn unmute_peer(&self, peer_key: &str) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.session.unmute_peer(p))
    }
    pub fn block_peer(&self, peer_key: &str) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.session.block_peer(p))
    }
    pub fn unblock_peer(&self, peer_key: &str) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.session.unblock_peer(p))
    }
    pub fn is_peer_muted(&self, peer_key: &str) -> BlockingResult<bool> {
        parse_peer_id(peer_key).map(|p| self.session.safety.is_muted(p))
    }
    pub fn is_peer_blocked(&self, peer_key: &str) -> BlockingResult<bool> {
        parse_peer_id(peer_key).map(|p| self.session.safety.is_blocked(p))
    }
    pub fn set_avatar_override(
        &self,
        peer_key: &str,
        override_: Option<AvatarOverride>,
    ) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.session.set_avatar_override(p, override_))
    }
    pub fn set_safe_mode(&self, enabled: bool) {
        self.session.set_safe_mode(enabled);
    }
    pub fn is_safe_mode(&self) -> bool {
        self.session.safety.is_safe_mode()
    }
    pub fn set_report_endpoint_url(&self, url: impl Into<String>) {
        self.session.set_report_endpoint_url(url);
    }
    pub fn submit_abuse_report(
        &self,
        request: AbuseReportRequest,
    ) -> BlockingResult<(SignedAbuseReport, u16)> {
        self.runtime
            .block_on(self.session.submit_abuse_report(
                &self.reporter_secret,
                request,
                Duration::from_secs(10),
            ))
            .map_err(|e| BlockingSessionError::AbuseReport(e.to_string()))
    }
    pub fn save_safety_vault(&self, path: &Path) -> BlockingResult<()> {
        self.session
            .safety
            .save_to_federated_vault(path)
            .map_err(|e| BlockingSessionError::SafetyVault(e.to_string()))
    }
    pub fn load_safety_vault(&self, path: &Path) -> BlockingResult<()> {
        let loaded = PeerSafetyStore::load_from_federated_vault(path)
            .map_err(|e| BlockingSessionError::SafetyVault(e.to_string()))?;
        for peer in loaded.muted_peers() {
            self.session.mute_peer(peer);
        }
        for peer in loaded.blocked_peers() {
            self.session.block_peer(peer);
        }
        self.session.set_safe_mode(loaded.is_safe_mode());
        Ok(())
    }
    pub fn set_voice_enabled(&self, enabled: bool) {
        self.voice.set_voice_enabled(enabled);
    }
    pub fn set_muted(&self, muted: bool) {
        self.voice.set_muted(muted);
    }
    pub fn toggle_mute(&self) -> bool {
        self.voice.toggle_mute()
    }
    pub fn set_deafened(&self, deafened: bool) {
        self.voice.set_deafened(deafened);
    }
    pub fn toggle_deafen(&self) -> bool {
        self.voice.toggle_deafen()
    }
    pub fn set_peer_volume(&self, peer_key: &str, volume: f32) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.voice.set_peer_volume(p, volume))
    }
    pub fn set_peer_muted(&self, peer_key: &str, muted: bool) -> BlockingResult<()> {
        parse_peer_id(peer_key).map(|p| self.voice.set_peer_muted(p, muted))
    }
    pub fn is_voice_enabled(&self) -> bool {
        self.voice.state().local_mic.voice_enabled
    }
    pub fn is_local_muted(&self) -> bool {
        self.voice.state().local_mic.muted
    }
    pub fn is_local_deafened(&self) -> bool {
        self.voice.state().local_mic.deafened
    }
}

// ---------------------------------------------------------------------------
// 1-to-1 P2P session (`iroh` QUIC streams + unreliable datagrams) with all
// `LoroDoc` operations offloaded to `CrdtWorker`.
// ---------------------------------------------------------------------------

/// Canonical ALPN protocol identifier for 1-to-1 planet sessions.
pub use crate::net::ALPN;

/// Statistics collected by `run_session` and `run_planet_swarm` for observability and testing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionStats {
    pub verified_diffs_imported: usize,
    pub forged_diffs_dropped: usize,
    pub intents_accepted: usize,
    pub intents_rejected: usize,
    pub return_notices_verified: usize,
    pub avatar_frames_received: usize,
}

/// Role configuration for `run_session` and `run_planet_swarm`.
pub enum PeerRole {
    Host {
        authority: Arc<Mutex<HostAuthority>>,
    },
    Guest {
        expected_host_did: String,
    },
}

/// Ephemeral datagram channel for 20–30 Hz `AvatarPacket` traffic in 1-to-1 sessions,
/// kept completely outside `WorldCrdt` and intent signing.
pub struct DatagramChannel {
    pub tx: mpsc::UnboundedSender<Bytes>,
    pub rx: mpsc::UnboundedReceiver<Bytes>,
}

impl DatagramChannel {
    /// Creates a connected pair of in-memory unreliable datagram channels for 1-to-1 sessions.
    pub fn pair() -> (Self, Self) {
        let (a_tx, b_rx) = mpsc::unbounded_channel();
        let (b_tx, a_rx) = mpsc::unbounded_channel();
        (Self { tx: a_tx, rx: a_rx }, Self { tx: b_tx, rx: b_rx })
    }
}

/// Writes a length-prefixed framed message to a reliable stream.
pub async fn write_frame<W: AsyncWrite + Unpin>(
    send: &mut W,
    framed: &[u8],
) -> std::io::Result<()> {
    send.write_u32(framed.len() as u32).await?;
    send.write_all(framed).await?;
    send.flush().await
}

/// Reads a length-prefixed framed message from a reliable stream.
pub async fn read_frame<R: AsyncRead + Unpin>(recv: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let len = match recv.read_u32().await {
        Ok(l) => l as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

/// Hardened 1-to-1 P2P session (`run_session`):
/// - Reliable stream carries framed messages (`MSG_CRDT_DIFF`, `MSG_BUILD_INTENT`, `MSG_INTENT_RESULT`, `MSG_SYNC_REQ`, `MSG_RETURN_NOTICE`).
/// - Every peer verifies the host (or delegated SFU) signature on `MSG_CRDT_DIFF` BEFORE calling `recv_doc.import`.
/// - Non-host peers send signed `MSG_BUILD_INTENT` envelopes instead of raw diffs.
/// - Ephemeral `AvatarPacket` datagrams flow over `datagrams` completely outside `WorldCrdt` and intent signing.
#[allow(clippy::too_many_arguments)]
pub async fn run_session<W, R>(
    role: PeerRole,
    recv_doc: Arc<LoroDoc>,
    mut send: W,
    mut recv: R,
    mut outbound_frames: mpsc::UnboundedReceiver<Vec<u8>>,
    mut datagrams: DatagramChannel,
    mut outbound_avatars: mpsc::UnboundedReceiver<AvatarPacket>,
    mut shutdown_rx: mpsc::Receiver<()>,
    intent_results_tx: Option<mpsc::UnboundedSender<IntentResult>>,
    return_notices_tx: Option<mpsc::UnboundedSender<ObjectReturnNotice>>,
    now_ms_fn: Arc<dyn Fn() -> u64 + Send + Sync>,
) -> SessionStats
where
    W: AsyncWrite + Unpin + Send + 'static,
    R: AsyncRead + Unpin + Send + 'static,
{
    let stats = Arc::new(Mutex::new(SessionStats::default()));
    let (internal_out_tx, mut internal_out_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    // If host, send initial host-signed snapshot immediately.
    if let PeerRole::Host { authority } = &role {
        if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
            if let Ok(framed) = snap.to_framed_bytes() {
                let _ = internal_out_tx.send(framed);
            }
        }
    }

    // Writer task for reliable CRDT/intent stream.
    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(frame) = internal_out_rx.recv() => {
                    if write_frame(&mut send, &frame).await.is_err() {
                        break;
                    }
                }
                Some(frame) = outbound_frames.recv() => {
                    if write_frame(&mut send, &frame).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    // Ephemeral avatar datagram loop (completely outside WorldCrdt and intent signing).
    let avatar_stats = Arc::clone(&stats);
    let avatar_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        loop {
            tokio::select! {
                Some(pkt) = outbound_avatars.recv() => {
                    let _ = datagrams.tx.send(Bytes::copy_from_slice(&pkt.encode()));
                }
                Some(bytes) = datagrams.rx.recv() => {
                    if let Some(pkt) = AvatarPacket::decode(&bytes) {
                        if pkt.tick > last_tick {
                            last_tick = pkt.tick;
                            avatar_stats.lock().await.avatar_frames_received += 1;
                        }
                    }
                }
                else => break,
            }
        }
    });

    // Reader loop for reliable stream with mandatory host-signature verification before `recv_doc.import`.
    loop {
        let frame = tokio::select! {
            _ = shutdown_rx.recv() => break,
            res = read_frame(&mut recv) => match res {
                Ok(Some(f)) => f,
                _ => break,
            }
        };
        let Some((&tag, payload)) = frame.split_first() else {
            continue;
        };

        match tag {
            MSG_CRDT_DIFF => match &role {
                PeerRole::Guest { expected_host_did } => {
                    let now_ms = now_ms_fn();
                    match DiffVerifier::verify_and_import(
                        &recv_doc,
                        payload,
                        expected_host_did,
                        now_ms,
                    ) {
                        Ok(_) => {
                            stats.lock().await.verified_diffs_imported += 1;
                        }
                        Err(_) => {
                            // Drop forged, unsigned, or non-host CRDT diffs without mutating WorldCrdt.
                            stats.lock().await.forged_diffs_dropped += 1;
                        }
                    }
                }
                PeerRole::Host { .. } => {
                    // Host is authoritative and NEVER imports raw/unsolicited MSG_CRDT_DIFF from guests.
                    stats.lock().await.forged_diffs_dropped += 1;
                }
            },
            MSG_SCRIPT_RPC => {
                // Validate framed MSG_SCRIPT_RPC payload; interactive item responses are
                // routed via SessionCreatorRpcTransport / WorldSession::ingest_script_rpc_frame.
                let _ = WireFrame::decode(&frame);
            }
            MSG_BUILD_INTENT => {
                if let PeerRole::Host { authority } = &role {
                    if let Ok(intent_env) = SignedIntentEnvelope::from_payload(payload) {
                        let (result, maybe_diff) =
                            authority.lock().await.process_intent(&intent_env);
                        match &result {
                            IntentResult::Accepted { .. } => {
                                stats.lock().await.intents_accepted += 1;
                            }
                            IntentResult::Rejected { .. } => {
                                stats.lock().await.intents_rejected += 1;
                            }
                        }
                        if let Ok(res_frame) = result.to_framed_bytes() {
                            let _ = internal_out_tx.send(res_frame);
                        }
                        if let Some(diff) = maybe_diff {
                            if let Ok(diff_frame) = diff.to_framed_bytes() {
                                let _ = internal_out_tx.send(diff_frame);
                            }
                        }
                    }
                }
            }
            MSG_SYNC_REQ => {
                if let PeerRole::Host { authority } = &role {
                    if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
                        if let Ok(framed) = snap.to_framed_bytes() {
                            let _ = internal_out_tx.send(framed);
                        }
                    }
                }
            }
            MSG_INTENT_RESULT => {
                if let Ok(res) = IntentResult::from_payload(payload) {
                    if let Some(tx) = &intent_results_tx {
                        let _ = tx.send(res);
                    }
                }
            }
            MSG_RETURN_NOTICE => {
                if let PeerRole::Guest { expected_host_did } = &role {
                    if let Ok(notice) = ObjectReturnNotice::from_payload(payload) {
                        if notice.verify(expected_host_did).is_ok() {
                            stats.lock().await.return_notices_verified += 1;
                            if let Some(tx) = &return_notices_tx {
                                let _ = tx.send(notice);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    drop(internal_out_tx);
    writer_task.abort();
    avatar_task.abort();
    let final_stats = stats.lock().await.clone();
    final_stats
}

/// Envelope delivered over a multi-peer gossip swarm bus.
#[derive(Debug, Clone)]
pub struct SwarmMessage {
    pub sender_id: [u8; 32],
    pub content: Bytes,
}

/// In-memory broadcast hub modelling an `iroh-gossip` topic for deterministic multi-peer tests.
#[derive(Clone)]
pub struct InMemorySwarmHub {
    tx: broadcast::Sender<SwarmMessage>,
}

impl InMemorySwarmHub {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn subscribe(
        &self,
    ) -> (
        broadcast::Sender<SwarmMessage>,
        broadcast::Receiver<SwarmMessage>,
    ) {
        (self.tx.clone(), self.tx.subscribe())
    }

    pub fn broadcast(&self, sender_id: [u8; 32], content: Bytes) {
        let _ = self.tx.send(SwarmMessage { sender_id, content });
    }
}

/// Hardened multi-peer gossip swarm loop (`run_planet_swarm`):
/// - Every peer verifies the host (or SFU-delegated) signature on incoming `MSG_CRDT_DIFF` payloads
///   BEFORE calling `doc.import`; forged or non-host diffs are dropped without mutating `WorldCrdt`.
/// - Non-host peers send signed `MSG_BUILD_INTENT` frames rather than broadcasting raw `MSG_CRDT_DIFF`.
/// - Only the host (or delegated SFU node) processes `MSG_BUILD_INTENT` and `MSG_SYNC_REQ`, broadcasting
///   host-signed `MSG_CRDT_DIFF` and `MSG_INTENT_RESULT`.
/// - Ephemeral `MSG_AVATAR_POS` (`AvatarFrame`) bypasses `WorldCrdt` and intent signing completely.
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm(
    my_id: [u8; 32],
    role: PeerRole,
    doc: Arc<LoroDoc>,
    swarm_tx: broadcast::Sender<SwarmMessage>,
    mut swarm_rx: broadcast::Receiver<SwarmMessage>,
    mut shutdown_rx: mpsc::Receiver<()>,
    intent_results_tx: Option<mpsc::UnboundedSender<IntentResult>>,
    return_notices_tx: Option<mpsc::UnboundedSender<ObjectReturnNotice>>,
    now_ms_fn: Arc<dyn Fn() -> u64 + Send + Sync>,
) -> SessionStats {
    let mut stats = SessionStats::default();
    let mut last_ticks: HashMap<[u8; 32], u32> = HashMap::new();

    // Joiners request a host-signed snapshot upon joining the swarm.
    if matches!(role, PeerRole::Guest { .. }) {
        let _ = swarm_tx.send(SwarmMessage {
            sender_id: my_id,
            content: Bytes::from_static(&[MSG_SYNC_REQ]),
        });
    }

    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            recv_res = swarm_rx.recv() => {
                let msg = match recv_res {
                    Ok(m) => m,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                // Ignore self-echoed messages.
                if msg.sender_id == my_id {
                    continue;
                }
                let Some((&tag, payload)) = msg.content.split_first() else {
                    continue;
                };

                match tag {
                    MSG_CRDT_DIFF => match &role {
                        PeerRole::Guest { expected_host_did } => {
                            let now_ms = now_ms_fn();
                            match DiffVerifier::verify_and_import(
                                &doc,
                                payload,
                                expected_host_did,
                                now_ms,
                            ) {
                                Ok(_) => stats.verified_diffs_imported += 1,
                                Err(_) => stats.forged_diffs_dropped += 1,
                            }
                        }
                        PeerRole::Host { .. } => {
                            // Host never accepts unsolicited CRDT diffs from peers.
                            stats.forged_diffs_dropped += 1;
                        }
                    },
                    MSG_BUILD_INTENT => {
                        if let PeerRole::Host { authority } = &role {
                            if let Ok(intent_env) = SignedIntentEnvelope::from_payload(payload) {
                                let (result, maybe_diff) =
                                    authority.lock().await.process_intent(&intent_env);
                                match &result {
                                    IntentResult::Accepted { .. } => stats.intents_accepted += 1,
                                    IntentResult::Rejected { .. } => stats.intents_rejected += 1,
                                }
                                if let Ok(res_frame) = result.to_framed_bytes() {
                                    let _ = swarm_tx.send(SwarmMessage {
                                        sender_id: my_id,
                                        content: Bytes::from(res_frame),
                                    });
                                }
                                if let Some(diff) = maybe_diff {
                                    if let Ok(diff_frame) = diff.to_framed_bytes() {
                                        let _ = swarm_tx.send(SwarmMessage {
                                            sender_id: my_id,
                                            content: Bytes::from(diff_frame),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    MSG_AVATAR_POS => {
                        // Dual-channel split: ephemeral avatar frames bypass CRDT & intent signing.
                        // Also bind origin to gossip sender_id (ARCHITECTURE.md D5).
                        if let Some(frame) = AvatarFrame::decode(payload) {
                            if frame.origin.as_bytes() == &msg.sender_id {
                                let entry = last_ticks.entry(*frame.origin.as_bytes()).or_insert(0);
                                if frame.packet.tick > *entry {
                                    *entry = frame.packet.tick;
                                    stats.avatar_frames_received += 1;
                                }
                            }
                        }
                    }
                    MSG_SYNC_REQ => {
                        if let PeerRole::Host { authority } = &role {
                            if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
                                if let Ok(framed) = snap.to_framed_bytes() {
                                    let _ = swarm_tx.send(SwarmMessage {
                                        sender_id: my_id,
                                        content: Bytes::from(framed),
                                    });
                                }
                            }
                        }
                    }
                    MSG_INTENT_RESULT => {
                        if let Ok(res) = IntentResult::from_payload(payload) {
                            if let Some(tx) = &intent_results_tx {
                                let _ = tx.send(res);
                            }
                        }
                    }
                    MSG_RETURN_NOTICE => {
                        if let PeerRole::Guest { expected_host_did } = &role {
                            if let Ok(notice) = ObjectReturnNotice::from_payload(payload) {
                                if notice.verify(expected_host_did).is_ok() {
                                    stats.return_notices_verified += 1;
                                    if let Some(tx) = &return_notices_tx {
                                        let _ = tx.send(notice);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    stats
}

/// Hosts a 1-to-1 planet session, accepting one peer connection over `iroh`.
pub async fn run_host() -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;

    endpoint.online().await;
    let ticket = EndpointTicket::new(endpoint.addr());
    println!("Hosting planet! Share this ticket:\n\n{ticket}\n");

    let (crdt, diff_rx, worker_handle) = CrdtWorker::spawn(LoroDoc::new());
    crdt.apply_edit(|doc| {
        let world = doc.get_map("world");
        world.insert("seed", 42_i64)?;
        world.insert("radius", 50.0_f64)?;
        Ok(())
    })
    .await?;

    let incoming = endpoint.accept().await.expect("endpoint closed");
    let conn = incoming.await?;
    println!("Peer connected: {}", conn.remote_id());

    let (send, recv) = conn.accept_bi().await?;
    let res = run_iroh_session("host", conn, crdt, diff_rx, send, recv).await;
    let _ = worker_handle.await;
    res
}

/// Joins a 1-to-1 planet session using an [`EndpointTicket`].
pub async fn run_join(ticket_str: &str) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str)?;
    let endpoint = Endpoint::bind(presets::N0).await?;

    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await?;
    println!("Connected to host: {}", conn.remote_id());

    let (crdt, diff_rx, worker_handle) = CrdtWorker::spawn(LoroDoc::new());
    let (send, recv) = conn.open_bi().await?;
    let res = run_iroh_session("joiner", conn, crdt, diff_rx, send, recv).await;
    let _ = worker_handle.await;
    res
}

/// Runs a 1-to-1 `iroh` planet session with all CRDT work offloaded to `crdt`.
///
/// - Awaits [`CrdtHandle::export_snapshot`] before sending the initial snapshot
///   on the QUIC stream.
/// - Awaits [`CrdtHandle::import`] in `crdt_reader` so the bounded worker
///   channel applies natural QUIC stream backpressure.
/// - Routes `edit_sim` mutations through [`CrdtHandle`].
/// - Aborts spawned tasks and drops all `CrdtHandle` clones on shutdown so the
///   blocking worker exits cleanly.
pub async fn run_iroh_session(
    role: &'static str,
    conn: Connection,
    crdt: CrdtHandle,
    mut diff_rx: mpsc::Receiver<Vec<u8>>,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    let snapshot = crdt.export_snapshot().await?;
    send.write_u32(snapshot.len() as u32).await?;
    send.write_all(&snapshot).await?;

    let crdt_writer = tokio::spawn(async move {
        while let Some(diff) = diff_rx.recv().await {
            if send.write_u32(diff.len() as u32).await.is_err() {
                break;
            }
            if send.write_all(&diff).await.is_err() {
                break;
            }
            debug!(bytes = diff.len(), "[CRDT SEND]");
        }
    });

    let recv_crdt = crdt.clone();
    let crdt_reader = tokio::spawn(async move {
        while let Ok(len) = recv.read_u32().await {
            let mut buf = vec![0u8; len as usize];
            if recv.read_exact(&mut buf).await.is_err() {
                break;
            }
            if let Err(e) = recv_crdt.import(buf).await {
                warn!(error = %e, bytes = len, "[CRDT ERR] failed to import diff");
            } else {
                debug!(bytes = len, "[CRDT RECV] imported diff");
            }
        }
    });

    let edit_crdt = crdt.clone();
    let edit_sim = tokio::spawn(async move {
        let mut count = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let key = format!("{role}_prop_{count}");
            if edit_crdt
                .insert_map_i64("props", key, count as i64)
                .await
                .is_err()
            {
                break;
            }
            count += 1;
        }
    });

    let res = run_datagram_loop(conn).await;

    crdt_writer.abort();
    crdt_reader.abort();
    edit_sim.abort();

    let _ = crdt_writer.await;
    let _ = crdt_reader.await;
    let _ = edit_sim.await;
    drop(crdt);

    res
}

/// Runs the 20 Hz unreliable avatar datagram send/receive loop.
pub async fn run_datagram_loop(conn: Connection) -> Result<()> {
    let recv_conn = conn.clone();

    let recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(bytes) = recv_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                if pkt.tick > last_tick {
                    last_tick = pkt.tick;
                    if pkt.tick % 20 == 0 {
                        debug!(tick = pkt.tick, pos = ?pkt.pos, "[AVATAR]");
                    }
                }
            }
        }
    });

    let mut tick = 1_u32;
    let mut interval = tokio::time::interval(Duration::from_millis(50));
    loop {
        interval.tick().await;
        let angle = tick as f32 * 0.05;
        let pkt = AvatarPacket::from_pose(
            [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            tick,
        );

        if conn
            .send_datagram(Bytes::copy_from_slice(&pkt.encode()))
            .is_err()
        {
            break;
        }
        tick += 1;
    }

    recv_task.abort();
    let _ = recv_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_round_trip_48_bytes() {
        let pkt = AvatarPacket::from_pose(
            [12.5, -3.25, 49.0],
            [0.0, 0.70710677, 0.0, 0.70710677],
            123_456,
        );
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), 48);
        let decoded = AvatarPacket::decode(&bytes).expect("valid 48B packet");
        assert_eq!(decoded, pkt);
        assert!(AvatarPacket::decode(&bytes[..47]).is_none());
    }

    #[test]
    fn parse_peer_id_accepts_ed25519_and_raw_endpoint_id() {
        let peer_id = SecretKey::from_bytes(&[9u8; 32]).public();
        assert_eq!(
            parse_peer_id(&crate::safety::format_ed25519_key(peer_id)).unwrap(),
            peer_id
        );
        assert_eq!(parse_peer_id(&peer_id.to_string()).unwrap(), peer_id);
        assert!(matches!(
            parse_peer_id("not-a-peer-key"),
            Err(BlockingSessionError::InvalidPeerKey { ref peer_key, .. }) if peer_key == "not-a-peer-key"
        ));
    }

    #[test]
    fn blocking_session_safety_vault_voice_and_abuse_report() {
        let peer_id = SecretKey::from_bytes(&[13u8; 32]).public();
        let peer_key = crate::safety::format_ed25519_key(peer_id);

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (port, server_handle) = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let parsed = SignedAbuseReport::from_json_str(body).expect("valid report JSON");
                parsed.verify().expect("valid Ed25519 signature");
                socket
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await
                    .unwrap();
                parsed
            });
            (port, handle)
        });

        let url = format!("http://127.0.0.1:{port}/v1/reports");
        let session = BlockingWorldSession::new("Shared Safety World", Some(&url)).unwrap();
        session.mute_peer(&peer_key).unwrap();
        assert!(session.is_peer_muted(&peer_key).unwrap());
        session.set_peer_muted(&peer_key, true).unwrap();
        session.set_peer_volume(&peer_key, 0.75).unwrap();
        session.set_safe_mode(true);
        assert!(session.is_safe_mode());
        session
            .set_avatar_override(&peer_key, Some(AvatarOverride::ForceCapsule))
            .unwrap();
        session.set_voice_enabled(true);
        assert!(session.is_voice_enabled());
        session.set_muted(false);
        assert!(!session.is_local_muted() && session.toggle_mute() && session.is_local_muted());
        session.set_deafened(true);
        assert!(session.is_local_deafened() && !session.toggle_deafen());
        session.block_peer(&peer_key).unwrap();
        assert!(session.is_peer_blocked(&peer_key).unwrap());

        let tmp = tempfile::tempdir().unwrap();
        let vault_path = tmp.path().join("safety_vault.json");
        session.save_safety_vault(&vault_path).unwrap();
        let restored = BlockingWorldSession::new("Restored", None).unwrap();
        restored.load_safety_vault(&vault_path).unwrap();
        assert!(
            restored.is_peer_muted(&peer_key).unwrap()
                && restored.is_peer_blocked(&peer_key).unwrap()
                && restored.is_safe_mode()
        );
        restored.unmute_peer(&peer_key).unwrap();
        restored.unblock_peer(&peer_key).unwrap();
        assert!(
            !restored.is_peer_muted(&peer_key).unwrap()
                && !restored.is_peer_blocked(&peer_key).unwrap()
        );

        let (report, status) = session
            .submit_abuse_report(AbuseReportRequest {
                target_type: ReportTargetType::Peer,
                target_id: peer_key,
                category: ReportCategory::Harassment,
                notes: "Shared facade abuse report test".to_string(),
                timestamp_ms: 1_734_123_456_900,
            })
            .unwrap();
        assert_eq!(status, 202);
        assert_eq!(report.notes, "Shared facade abuse report test");
        assert_eq!(
            rt.block_on(server_handle).unwrap().notes,
            "Shared facade abuse report test"
        );
    }
}
