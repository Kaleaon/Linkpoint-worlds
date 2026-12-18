//! Remote WASM Split-Execution resilience state machine and Ed25519-verified
//! read-only local shell descriptors.
//!
//! Enforces explicit latency budgets (`50 ms` target RTT, `150 ms` soft
//! degradation, `500 ms` hard timeout), transitions timed-out interactive
//! items into a signed, read-only local shell mode (preserving rendering,
//! collision bounds, and safe avatar dismount without ever replicating or
//! executing proprietary WASM locally), exposes unified non-blocking
//! plain-language [`ItemStatusBadge`] values, and runs exponential-backoff
//! reconnect + manual retry.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};

use crate::blake3::Hash;
pub use crate::health::{BadgeSeverity, ItemStatusBadge};
use crate::identity::IdentityKeypair;
use crate::manifold::{ManifoldSurface, Vec3d};

/// Compatibility alias for the unified [`ItemStatusBadge`].
pub type StatusBadge = ItemStatusBadge;

/// Explicit latency thresholds for remote WASM Split Execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatencyBudget {
    /// Target healthy round-trip time (default: `50 ms`).
    pub target_rtt_ms: u64,
    /// Soft degradation threshold (default: `150 ms`).
    pub soft_degrade_ms: u64,
    /// Hard timeout threshold triggering local shell fallback (default: `500 ms`).
    pub hard_timeout_ms: u64,
}

impl Default for LatencyBudget {
    fn default() -> Self {
        Self {
            target_rtt_ms: 50,
            soft_degrade_ms: 150,
            hard_timeout_ms: 500,
        }
    }
}

/// Exponential-backoff reconnection policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 500,
            max_backoff_ms: 30_000,
        }
    }
}

/// Axis-aligned collision bounds preserved in read-only local shell mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollisionBounds {
    pub half_extents: Vec3d,
}

/// Signed, read-only local shell descriptor distributed alongside an
/// interactive item. Contains zero proprietary WASM bytecode and is
/// authenticated by a 64-byte Ed25519 creator signature.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalShellDescriptor {
    pub item_id: String,
    pub shell_asset_hash: Hash,
    pub collision_bounds: CollisionBounds,
    /// Safe clearance height along the manifold's local up vector on dismount.
    pub safe_dismount_height_m: f64,
    /// 32-byte Ed25519 public verifying key of the item creator.
    pub creator_key_id: [u8; 32],
    /// 64-byte Ed25519 creator signature over [`Self::canonical_payload`].
    pub signature: [u8; 64],
}

impl LocalShellDescriptor {
    /// Canonical byte payload signed by the creator's Ed25519 keypair.
    pub fn canonical_payload(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"linkpoint.local_shell.v1:");
        buf.extend_from_slice(self.item_id.as_bytes());
        buf.push(0);
        buf.extend_from_slice(self.shell_asset_hash.as_bytes());
        buf.extend_from_slice(&self.collision_bounds.half_extents.x.to_le_bytes());
        buf.extend_from_slice(&self.collision_bounds.half_extents.y.to_le_bytes());
        buf.extend_from_slice(&self.collision_bounds.half_extents.z.to_le_bytes());
        buf.extend_from_slice(&self.safe_dismount_height_m.to_le_bytes());
        buf.extend_from_slice(&self.creator_key_id);
        buf
    }

    /// Creates a validly signed descriptor using the creator's Ed25519
    /// [`IdentityKeypair`].
    pub fn sign(
        item_id: impl Into<String>,
        shell_asset_hash: Hash,
        collision_bounds: CollisionBounds,
        safe_dismount_height_m: f64,
        creator_keypair: &IdentityKeypair,
    ) -> Self {
        let mut desc = Self {
            item_id: item_id.into(),
            shell_asset_hash,
            collision_bounds,
            safe_dismount_height_m: safe_dismount_height_m.max(0.5),
            creator_key_id: creator_keypair.public_key_bytes(),
            signature: [0u8; 64],
        };
        let payload = desc.canonical_payload();
        desc.signature = creator_keypair.sign(&payload);
        desc
    }
}

/// Pluggable signature verifier for [`LocalShellDescriptor`].
pub trait ShellSignatureVerifier {
    fn verify(&self, descriptor: &LocalShellDescriptor) -> bool;
}

/// Default verifier enforcing 64-byte Ed25519 signature verification against
/// `descriptor.creator_key_id`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultShellVerifier;

impl ShellSignatureVerifier for DefaultShellVerifier {
    fn verify(&self, descriptor: &LocalShellDescriptor) -> bool {
        let Ok(verifying_key) = VerifyingKey::from_bytes(&descriptor.creator_key_id) else {
            return false;
        };
        let sig = Signature::from_bytes(&descriptor.signature);
        verifying_key
            .verify(&descriptor.canonical_payload(), &sig)
            .is_ok()
    }
}

/// Active operational state of a Split-Execution interactive item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmSessionState {
    /// Remote WASM channel is responsive (`RTT <= 50 ms` target, `<= 150 ms`).
    Healthy,
    /// Remote WASM channel is slow (`150 ms < RTT < 500 ms`); local prediction
    /// keeps controls responsive with smooth reconciliation.
    DegradedLatency,
    /// Creator/host node timed out (`>= 500 ms`); item is in signed, read-only
    /// local shell mode.
    LocalShellFallback,
    /// Attempting to reconnect to the remote WASM host while staying in safe
    /// local shell mode until authoritative state resumes.
    Reconnecting,
}

/// Result of safely dismounting an avatar from a read-only local shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeDismount {
    pub dismount_position: Vec3d,
    pub local_up: Vec3d,
}

/// Errors when initializing a resilience session or attaching a local shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionInitError {
    InvalidShellSignature,
}

/// Core latency, local-shell fallback, safe dismount, and exponential-backoff
/// state machine embedded inside [`crate::InteractiveItemRuntime`].
#[derive(Clone, Debug)]
pub struct ResilienceStateMachine {
    item_id: String,
    display_name: String,
    budget: LatencyBudget,
    reconnect_policy: ReconnectPolicy,
    shell: Option<LocalShellDescriptor>,
    state: WasmSessionState,
    last_authoritative_ms: u64,
    last_rtt_ms: u64,
    reconnect_attempts: u32,
    next_reconnect_at_ms: Option<u64>,
    avatar_seated: bool,
}

impl ResilienceStateMachine {
    /// Creates a new state machine without a shell descriptor (default
    /// `1.5 m` safe dismount clearance).
    pub fn new(
        item_id: impl Into<String>,
        display_name: impl Into<String>,
        budget: LatencyBudget,
        reconnect_policy: ReconnectPolicy,
        now_ms: u64,
    ) -> Self {
        Self {
            item_id: item_id.into(),
            display_name: display_name.into(),
            budget,
            reconnect_policy,
            shell: None,
            state: WasmSessionState::Healthy,
            last_authoritative_ms: now_ms,
            last_rtt_ms: 0,
            reconnect_attempts: 0,
            next_reconnect_at_ms: None,
            avatar_seated: false,
        }
    }

    /// Creates a new state machine after verifying the creator's Ed25519-signed
    /// local shell descriptor. Rejects unsigned, forged, or tampered descriptors.
    pub fn with_verified_shell(
        shell: LocalShellDescriptor,
        verifier: &dyn ShellSignatureVerifier,
        budget: LatencyBudget,
        reconnect_policy: ReconnectPolicy,
        now_ms: u64,
    ) -> Result<Self, SessionInitError> {
        if !verifier.verify(&shell) {
            return Err(SessionInitError::InvalidShellSignature);
        }
        let item_id = shell.item_id.clone();
        Ok(Self {
            display_name: item_id.clone(),
            item_id,
            budget,
            reconnect_policy,
            shell: Some(shell),
            state: WasmSessionState::Healthy,
            last_authoritative_ms: now_ms,
            last_rtt_ms: 0,
            reconnect_attempts: 0,
            next_reconnect_at_ms: None,
            avatar_seated: false,
        })
    }

    /// Verifies and attaches a [`LocalShellDescriptor`] to this state machine.
    pub fn attach_shell(
        &mut self,
        shell: LocalShellDescriptor,
        verifier: &dyn ShellSignatureVerifier,
    ) -> Result<(), SessionInitError> {
        if !verifier.verify(&shell) {
            return Err(SessionInitError::InvalidShellSignature);
        }
        self.shell = Some(shell);
        Ok(())
    }

    pub fn state(&self) -> WasmSessionState {
        self.state
    }

    pub fn budget(&self) -> LatencyBudget {
        self.budget
    }

    pub fn last_rtt_ms(&self) -> u64 {
        self.last_rtt_ms
    }

    pub fn reconnect_attempts(&self) -> u32 {
        self.reconnect_attempts
    }

    pub fn shell(&self) -> Option<&LocalShellDescriptor> {
        self.shell.as_ref()
    }

    /// Returns true if proprietary remote WASM logic is currently active.
    pub fn is_remote_logic_active(&self) -> bool {
        matches!(
            self.state,
            WasmSessionState::Healthy | WasmSessionState::DegradedLatency
        )
    }

    /// Returns true when the item is operating in read-only local shell mode.
    pub fn is_local_shell_mode(&self) -> bool {
        matches!(
            self.state,
            WasmSessionState::LocalShellFallback | WasmSessionState::Reconnecting
        )
    }

    pub fn set_avatar_seated(&mut self, seated: bool) {
        self.avatar_seated = seated;
    }

    pub fn is_avatar_seated(&self) -> bool {
        self.avatar_seated
    }

    /// Safely dismounts a seated avatar onto the active manifold surface along
    /// the local up vector. Always allowed, including during creator outages.
    pub fn safe_dismount(
        &mut self,
        vehicle_pos: Vec3d,
        manifold: &ManifoldSurface,
    ) -> SafeDismount {
        self.avatar_seated = false;
        let local_up = manifold.local_up(vehicle_pos);
        let (surface_pos, _) = manifold.clamp_to_surface(vehicle_pos);
        let clearance = self
            .shell
            .as_ref()
            .map(|s| s.safe_dismount_height_m)
            .unwrap_or(1.5);
        let dismount_position = surface_pos + local_up * clearance;
        SafeDismount {
            dismount_position,
            local_up,
        }
    }

    /// Records an authoritative response from the creator/host WASM node.
    /// Restores full remote logic if we were degraded, in fallback, or reconnecting.
    pub fn on_authoritative_response(&mut self, now_ms: u64, rtt_ms: u64) {
        self.last_authoritative_ms = now_ms;
        self.last_rtt_ms = rtt_ms;
        self.reconnect_attempts = 0;
        self.next_reconnect_at_ms = None;

        if rtt_ms >= self.budget.hard_timeout_ms {
            self.enter_local_shell(now_ms);
        } else if rtt_ms > self.budget.soft_degrade_ms {
            self.state = WasmSessionState::DegradedLatency;
        } else {
            self.state = WasmSessionState::Healthy;
        }
    }

    /// Explicitly marks a creator node disconnect or failed reconnect attempt.
    pub fn on_reconnect_failed(&mut self, now_ms: u64) {
        self.reconnect_attempts = self.reconnect_attempts.saturating_add(1);
        let backoff = self.compute_backoff_ms(self.reconnect_attempts);
        self.next_reconnect_at_ms = Some(now_ms.saturating_add(backoff));
        self.state = WasmSessionState::LocalShellFallback;
    }

    /// Manual retry triggered by the user from the non-blocking status badge.
    /// Immediately transitions into `Reconnecting` and returns `true` if a
    /// reconnect attempt should be dispatched now.
    pub fn trigger_manual_retry(&mut self, now_ms: u64) -> bool {
        if self.is_local_shell_mode() {
            self.next_reconnect_at_ms = Some(now_ms);
            self.state = WasmSessionState::Reconnecting;
            true
        } else {
            false
        }
    }

    /// Advances the state machine based on active in-flight RPC age (`oldest_in_flight_ms`).
    /// Used by [`crate::InteractiveItemRuntime`] so idle intervals between `<= 2 Hz`
    /// heartbeats never falsely trigger timeouts.
    /// Returns `true` when an automatic reconnect probe should be dispatched now.
    pub fn tick_with_in_flight(
        &mut self,
        now_ms: u64,
        oldest_in_flight_age_ms: Option<u64>,
    ) -> bool {
        match self.state {
            WasmSessionState::Healthy => {
                if let Some(age_ms) = oldest_in_flight_age_ms {
                    if age_ms >= self.budget.hard_timeout_ms {
                        self.enter_local_shell(now_ms);
                    } else if age_ms > self.budget.soft_degrade_ms {
                        self.state = WasmSessionState::DegradedLatency;
                    }
                }
                false
            }
            WasmSessionState::DegradedLatency => {
                if let Some(age_ms) = oldest_in_flight_age_ms {
                    if age_ms >= self.budget.hard_timeout_ms {
                        self.enter_local_shell(now_ms);
                    }
                }
                false
            }
            WasmSessionState::LocalShellFallback => {
                if let Some(due_ms) = self.next_reconnect_at_ms {
                    if now_ms >= due_ms {
                        self.state = WasmSessionState::Reconnecting;
                        return true;
                    }
                }
                false
            }
            WasmSessionState::Reconnecting => false,
        }
    }

    /// Advances the state machine using elapsed silence since `last_authoritative_ms`.
    /// Returns `true` if the caller should dispatch a reconnect attempt now.
    pub fn tick_silence(&mut self, now_ms: u64) -> bool {
        let silence_ms = now_ms.saturating_sub(self.last_authoritative_ms);
        self.tick_with_in_flight(now_ms, Some(silence_ms))
    }

    /// Transitions into `LocalShellFallback` and schedules the next exponential backoff probe.
    pub fn enter_local_shell(&mut self, now_ms: u64) {
        self.state = WasmSessionState::LocalShellFallback;
        if self.next_reconnect_at_ms.is_none() {
            let backoff = self.compute_backoff_ms(self.reconnect_attempts.max(1));
            self.next_reconnect_at_ms = Some(now_ms.saturating_add(backoff));
        }
    }

    /// Returns the unified plain-language [`ItemStatusBadge`] for the current state.
    pub fn full_status_badge(&self, now_ms: u64) -> ItemStatusBadge {
        match self.state {
            WasmSessionState::Healthy => {
                ItemStatusBadge::healthy(&self.item_id, &self.display_name)
            }
            WasmSessionState::DegradedLatency => {
                ItemStatusBadge::slow_connection(&self.item_id, &self.display_name)
            }
            WasmSessionState::LocalShellFallback => {
                let remaining = self
                    .next_reconnect_at_ms
                    .map(|due| due.saturating_sub(now_ms));
                ItemStatusBadge::offline_local(&self.item_id, &self.display_name, remaining)
            }
            WasmSessionState::Reconnecting => {
                ItemStatusBadge::reconnecting(&self.item_id, &self.display_name)
            }
        }
    }

    /// Returns the current non-blocking plain-language UI status badge, or
    /// `None` when operating in `Healthy` mode.
    pub fn status_badge(&self, now_ms: u64) -> Option<ItemStatusBadge> {
        let badge = self.full_status_badge(now_ms);
        badge.visible.then_some(badge)
    }

    fn compute_backoff_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(16);
        let factor = 1u64 << shift;
        self.reconnect_policy
            .initial_backoff_ms
            .saturating_mul(factor)
            .min(self.reconnect_policy.max_backoff_ms)
    }
}

/// Thin compatibility shim delegating to [`ResilienceStateMachine`] (which is
/// folded into the canonical [`crate::InteractiveItemRuntime`]).
#[derive(Clone, Debug)]
pub struct WasmResilienceSession {
    inner: ResilienceStateMachine,
}

impl WasmResilienceSession {
    /// Creates a new session after verifying the creator's Ed25519-signed local
    /// shell descriptor. Rejects unsigned, forged, or tampered descriptors.
    pub fn new(
        shell: LocalShellDescriptor,
        verifier: &dyn ShellSignatureVerifier,
        budget: LatencyBudget,
        reconnect_policy: ReconnectPolicy,
        now_ms: u64,
    ) -> Result<Self, SessionInitError> {
        let inner = ResilienceStateMachine::with_verified_shell(
            shell,
            verifier,
            budget,
            reconnect_policy,
            now_ms,
        )?;
        Ok(Self { inner })
    }

    pub fn state(&self) -> WasmSessionState {
        self.inner.state()
    }

    pub fn last_rtt_ms(&self) -> u64 {
        self.inner.last_rtt_ms()
    }

    pub fn reconnect_attempts(&self) -> u32 {
        self.inner.reconnect_attempts()
    }

    pub fn shell(&self) -> &LocalShellDescriptor {
        self.inner
            .shell()
            .expect("WasmResilienceSession always holds a verified shell")
    }

    pub fn is_remote_logic_active(&self) -> bool {
        self.inner.is_remote_logic_active()
    }

    pub fn is_local_shell_mode(&self) -> bool {
        self.inner.is_local_shell_mode()
    }

    pub fn set_avatar_seated(&mut self, seated: bool) {
        self.inner.set_avatar_seated(seated);
    }

    pub fn is_avatar_seated(&self) -> bool {
        self.inner.is_avatar_seated()
    }

    pub fn safe_dismount(
        &mut self,
        vehicle_pos: Vec3d,
        manifold: &ManifoldSurface,
    ) -> SafeDismount {
        self.inner.safe_dismount(vehicle_pos, manifold)
    }

    pub fn on_authoritative_response(&mut self, now_ms: u64, rtt_ms: u64) {
        self.inner.on_authoritative_response(now_ms, rtt_ms);
    }

    pub fn on_reconnect_failed(&mut self, now_ms: u64) {
        self.inner.on_reconnect_failed(now_ms);
    }

    pub fn trigger_manual_retry(&mut self, now_ms: u64) -> bool {
        self.inner.trigger_manual_retry(now_ms)
    }

    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.inner.tick_silence(now_ms)
    }

    pub fn status_badge(&self, now_ms: u64) -> Option<StatusBadge> {
        self.inner.status_badge(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blake3;

    fn signed_shell() -> (IdentityKeypair, LocalShellDescriptor) {
        let creator = IdentityKeypair::from_seed([7u8; 32]);
        let shell = LocalShellDescriptor::sign(
            "hover-bike-01",
            blake3::hash(b"encrypted-shell-ciphertext"),
            CollisionBounds {
                half_extents: Vec3d::new(1.0, 0.8, 2.2),
            },
            1.5,
            &creator,
        );
        (creator, shell)
    }

    #[test]
    fn tampered_shell_descriptor_is_rejected() {
        let (_creator, mut shell) = signed_shell();
        shell.safe_dismount_height_m = 999.0; // tamper without re-signing
        let res = WasmResilienceSession::new(
            shell,
            &DefaultShellVerifier,
            LatencyBudget::default(),
            ReconnectPolicy::default(),
            0,
        );
        assert_eq!(res.unwrap_err(), SessionInitError::InvalidShellSignature);
    }

    #[test]
    fn forged_signature_using_only_public_creator_key_id_fails_ed25519_verification() {
        let (creator, legitimate) = signed_shell();
        assert!(DefaultShellVerifier.verify(&legitimate));

        // Attacker only knows the public `creator_key_id` and attempts to forge a signature
        // using the old keyed-BLAKE3 scheme or an attacker keypair.
        let mut forged = LocalShellDescriptor {
            item_id: "hover-bike-01".to_string(),
            shell_asset_hash: blake3::hash(b"malicious-shell"),
            collision_bounds: CollisionBounds {
                half_extents: Vec3d::new(10.0, 10.0, 10.0),
            },
            safe_dismount_height_m: 1.5,
            creator_key_id: creator.public_key_bytes(),
            signature: [0u8; 64],
        };
        let mac = blake3::keyed_hash(&forged.creator_key_id, &forged.canonical_payload());
        forged.signature[..32].copy_from_slice(mac.as_bytes());
        forged.signature[32..].copy_from_slice(mac.as_bytes());
        assert!(
            !DefaultShellVerifier.verify(&forged),
            "BLAKE3 MAC forged with public creator_key_id must fail Ed25519 verification"
        );

        // Signing with a different Ed25519 keypair while keeping the victim's creator_key_id also fails.
        let attacker = IdentityKeypair::from_seed([99u8; 32]);
        forged.signature = attacker.sign(&forged.canonical_payload());
        assert!(
            !DefaultShellVerifier.verify(&forged),
            "signature from attacker keypair must fail verification against creator_key_id"
        );

        let res = WasmResilienceSession::new(
            forged,
            &DefaultShellVerifier,
            LatencyBudget::default(),
            ReconnectPolicy::default(),
            0,
        );
        assert_eq!(res.unwrap_err(), SessionInitError::InvalidShellSignature);
    }

    #[test]
    fn timeout_triggers_local_shell_backoff_and_manual_retry() {
        let (_creator, shell) = signed_shell();
        let mut session = WasmResilienceSession::new(
            shell,
            &DefaultShellVerifier,
            LatencyBudget::default(),
            ReconnectPolicy::default(),
            1_000,
        )
        .unwrap();

        // 160 ms silence -> soft degraded
        session.tick(1_160);
        assert_eq!(session.state(), WasmSessionState::DegradedLatency);
        assert!(session.status_badge(1_160).is_some());

        // 500 ms silence -> local shell fallback
        session.tick(1_500);
        assert_eq!(session.state(), WasmSessionState::LocalShellFallback);
        assert!(session.is_local_shell_mode());
        let badge = session.status_badge(1_500).unwrap();
        assert!(badge.can_manual_retry);
        assert_eq!(badge.next_retry_in_ms, Some(500));

        // Automatic retry fires at +500 ms
        assert!(session.tick(2_000));
        assert_eq!(session.state(), WasmSessionState::Reconnecting);

        // Failed reconnect backs off to 1000 ms (attempt 2 -> 500 * 2^1 = 1000)
        session.on_reconnect_failed(2_000);
        session.on_reconnect_failed(2_000);
        assert_eq!(
            session.status_badge(2_000).unwrap().next_retry_in_ms,
            Some(1_000)
        );

        // Manual retry overrides backoff immediately
        assert!(session.trigger_manual_retry(2_100));
        assert_eq!(session.state(), WasmSessionState::Reconnecting);

        // Authoritative response restores Healthy state
        session.on_authoritative_response(2_140, 40);
        assert_eq!(session.state(), WasmSessionState::Healthy);
        assert!(session.status_badge(2_140).is_none());
    }
}
