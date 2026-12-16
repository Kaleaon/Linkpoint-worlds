//! First-run onboarding state machine, world hosting (1-to-1 & iroh-gossip),
//! deep-link joining, non-blocking post-session identity backup prompts, and
//! 1-to-1 P2P session (`iroh` QUIC streams + unreliable datagrams) with all
//! `LoroDoc` operations offloaded to [`CrdtWorker`].

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::backup::{
    commit_verified_restore, decrypt_with_passkey_prf, restore_from_recovery_kit_file,
    restore_from_recovery_phrase, BackupError, PasskeyBackupEnvelope, PlayerAssetState,
    RecoveryKitFile, VerifiedRestore,
};
use crate::crdt_worker::{CrdtHandle, CrdtWorker};
use crate::identity::{ensure_first_launch_identity, DidIdentity, IdentityError, KeychainStore};
use crate::invite::{
    parse_invite_input, InviteBundle, InviteError, InvitePayload, SessionMode,
    DEFAULT_HTTPS_REDIRECT_BASE,
};

/// Active world session details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Starts hosting a 1-to-1 or `iroh-gossip` session and returns `(endpoint_ticket, optional_topic_id)`.
    fn start_host(
        &self,
        host_did: &str,
        mode: SessionMode,
    ) -> Result<(String, Option<String>), InviteError>;

    /// Connects to a hosted world from a decoded `InvitePayload`.
    fn join_session(&self, joiner_did: &str, payload: &InvitePayload) -> Result<(), InviteError>;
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
        host_did: &str,
        mode: SessionMode,
    ) -> Result<(String, Option<String>), InviteError> {
        let mut nonce = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut nonce);
        let hex_nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let short_did = &host_did[host_did.len().saturating_sub(8)..];
        let ticket = format!("iroh1_{short_did}_{hex_nonce}");
        let topic_id = match mode {
            SessionMode::Direct => None,
            SessionMode::GossipSwarm => {
                let mut topic = [0u8; 16];
                rand::thread_rng().fill_bytes(&mut topic);
                let hex_topic: String = topic.iter().map(|b| format!("{b:02x}")).collect();
                Some(format!("gossip_{hex_topic}"))
            }
        };
        Ok((ticket, topic_id))
    }

    fn join_session(&self, _joiner_did: &str, payload: &InvitePayload) -> Result<(), InviteError> {
        payload.validate()?;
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
            completed_sessions: 0,
            active_session: None,
            redirect_base: DEFAULT_HTTPS_REDIRECT_BASE.to_string(),
        })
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

    /// Starts hosting a 1-to-1 or `iroh-gossip` world and returns the "Invite Friends" panel view.
    pub fn host_world(
        &mut self,
        world_name: impl Into<String>,
        mode: SessionMode,
        expires_at: Option<u64>,
        transport: &dyn TransportConnector,
    ) -> Result<InvitePanelView, InviteError> {
        let world_name = world_name.into();
        let (ticket, topic_id) = transport.start_host(self.identity.did(), mode)?;

        let payload = match mode {
            SessionMode::Direct => {
                InvitePayload::new_direct(&world_name, &self.display_name, &ticket, expires_at)
            }
            SessionMode::GossipSwarm => InvitePayload::new_gossip_swarm(
                &world_name,
                &self.display_name,
                &ticket,
                topic_id.ok_or(InviteError::MissingGroupChannel)?,
                expires_at,
            ),
        };

        let bundle = payload.build_bundle(&self.redirect_base)?;
        let panel = InvitePanelView {
            world_name: world_name.clone(),
            mode_label: mode.plain_language_label(),
            copy_invite_link: bundle.https_fragment_url.clone(),
            deep_link: bundle.deep_link.clone(),
            qr_svg: bundle.qr_svg.clone(),
            advanced_raw_ticket: ticket,
            advanced_expanded: false,
        };

        self.active_session = Some(ActiveWorldSession {
            world_name,
            host_name: self.display_name.clone(),
            mode,
            is_host: true,
            invite: Some(bundle),
        });
        self.onboarding_phase = OnboardingPhase::InWorld;
        Ok(panel)
    }

    /// Handles an OS deep link (`linkpoint://join?t=...`), HTTPS fragment URL,
    /// or pasted invite code and joins the target world without CLI arguments.
    pub fn join_from_deep_link(
        &mut self,
        input: &str,
        now_unix: u64,
        transport: &dyn TransportConnector,
    ) -> Result<&ActiveWorldSession, InviteError> {
        let payload = parse_invite_input(input, now_unix)?;
        transport.join_session(self.identity.did(), &payload)?;

        self.active_session = Some(ActiveWorldSession {
            world_name: payload.world_name,
            host_name: payload.host_name,
            mode: payload.mode,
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

    /// Restores identity on the start screen from a 12-word recovery phrase.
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

    /// Restores identity on the start screen from a passphrase-encrypted `.lpkey.json` file.
    pub fn restore_with_recovery_kit<F>(
        &mut self,
        kit: &RecoveryKitFile,
        passphrase: &str,
        load_state_for_did: F,
    ) -> Result<VerifiedRestore, BackupError>
    where
        F: FnOnce(&str) -> Option<PlayerAssetState>,
    {
        let restored_id = restore_from_recovery_kit_file(kit, passphrase)?;
        let verified =
            commit_verified_restore(restored_id, self.keychain.as_ref(), load_state_for_did)?;
        self.identity = verified.identity.clone();
        self.onboarding_phase = OnboardingPhase::IdentityProtected;
        Ok(verified)
    }
}

// ---------------------------------------------------------------------------
// 1-to-1 P2P session (`iroh` QUIC streams + unreliable datagrams) with all
// `LoroDoc` operations offloaded to `CrdtWorker`.
// ---------------------------------------------------------------------------

/// ALPN protocol identifier for 1-to-1 planet sessions.
pub const ALPN: &[u8] = b"planet-mvp/1";

/// 32-byte ephemeral avatar datagram: `[12B pos][16B rot][4B tick]` (little-endian).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    /// Serializes this packet to its 32-byte little-endian wire format.
    pub fn to_bytes(&self) -> [u8; 32] {
        let mut buf = [0u8; 32];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    /// Deserializes a 32-byte little-endian avatar datagram.
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != 32 {
            return None;
        }
        let f = |offset: usize| f32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(buf[28..32].try_into().unwrap());
        Some(Self {
            pos: [f(0), f(4), f(8)],
            rot: [f(12), f(16), f(20), f(24)],
            tick,
        })
    }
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
    let res = run_session("host", conn, crdt, diff_rx, send, recv).await;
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
    let res = run_session("joiner", conn, crdt, diff_rx, send, recv).await;
    let _ = worker_handle.await;
    res
}

/// Runs a 1-to-1 planet session with all CRDT work offloaded to `crdt`.
///
/// - Awaits [`CrdtHandle::export_snapshot`] before sending the initial snapshot
///   on the QUIC stream.
/// - Awaits [`CrdtHandle::import`] in `crdt_reader` so the bounded worker
///   channel applies natural QUIC stream backpressure.
/// - Routes `edit_sim` mutations through [`CrdtHandle`].
/// - Aborts spawned tasks and drops all `CrdtHandle` clones on shutdown so the
///   blocking worker exits cleanly.
pub async fn run_session(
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
            if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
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
        let pkt = AvatarPacket {
            pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        };

        if conn
            .send_datagram(Bytes::copy_from_slice(&pkt.to_bytes()))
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
    fn avatar_packet_round_trip_32_bytes() {
        let pkt = AvatarPacket {
            pos: [12.5, -3.25, 49.0],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 123_456,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32B packet");
        assert_eq!(decoded, pkt);
        assert!(AvatarPacket::from_bytes(&bytes[..31]).is_none());
    }
}
