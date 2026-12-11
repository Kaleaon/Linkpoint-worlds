//! First-run onboarding state machine, world hosting (1-to-1 & iroh-gossip),
//! deep-link joining, and non-blocking post-session identity backup prompts.

use std::sync::Arc;

use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::backup::{
    commit_verified_restore, decrypt_with_passkey_prf, restore_from_recovery_kit_file,
    restore_from_recovery_phrase, BackupError, PasskeyBackupEnvelope, PlayerAssetState,
    RecoveryKitFile, VerifiedRestore,
};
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
            SessionMode::Direct => InvitePayload::new_direct(
                &world_name,
                &self.display_name,
                &ticket,
                expires_at,
            ),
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
            if self.completed_sessions == 1
                && self.onboarding_phase == OnboardingPhase::InWorld
            {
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
