//! Remote WASM Split-Execution resilience state machine.
//!
//! Enforces explicit latency budgets (`50 ms` target RTT, `150 ms` soft
//! degradation, `500 ms` hard timeout), transitions timed-out interactive
//! items into a signed, read-only local shell mode (preserving rendering,
//! collision bounds, and safe avatar dismount without ever replicating or
//! executing proprietary WASM locally), exposes non-blocking plain-language
//! UI status badges, and runs exponential-backoff reconnect + manual retry.

use crate::blake3::{self, Hash};
use crate::manifold::{ManifoldSurface, Vec3d};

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
/// interactive item. Contains zero proprietary WASM bytecode.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalShellDescriptor {
    pub item_id: String,
    pub shell_asset_hash: Hash,
    pub collision_bounds: CollisionBounds,
    /// Safe clearance height along the manifold's local up vector on dismount.
    pub safe_dismount_height_m: f64,
    pub creator_key_id: [u8; 32],
    /// Creator signature over the canonical shell descriptor bytes.
    pub signature: Hash,
}

impl LocalShellDescriptor {
    /// Canonical byte payload signed by the creator.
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

    /// Creates a validly signed descriptor using a creator signing key
    /// (deterministic keyed BLAKE3 authenticator for zero-dep verification;
    /// shells plug in Ed25519 via [`ShellSignatureVerifier`]).
    pub fn sign(
        item_id: impl Into<String>,
        shell_asset_hash: Hash,
        collision_bounds: CollisionBounds,
        safe_dismount_height_m: f64,
        creator_key: &[u8; 32],
    ) -> Self {
        let mut desc = Self {
            item_id: item_id.into(),
            shell_asset_hash,
            collision_bounds,
            safe_dismount_height_m: safe_dismount_height_m.max(0.5),
            creator_key_id: *creator_key,
            signature: Hash([0u8; 32]),
        };
        let payload = desc.canonical_payload();
        desc.signature = blake3::keyed_hash(creator_key, &payload);
        desc
    }
}

/// Pluggable signature verifier for [`LocalShellDescriptor`].
pub trait ShellSignatureVerifier {
    fn verify(&self, descriptor: &LocalShellDescriptor) -> bool;
}

/// Default zero-dependency verifier checking the keyed BLAKE3 signature.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultShellVerifier;

impl ShellSignatureVerifier for DefaultShellVerifier {
    fn verify(&self, descriptor: &LocalShellDescriptor) -> bool {
        let expected =
            blake3::keyed_hash(&descriptor.creator_key_id, &descriptor.canonical_payload());
        expected.ct_eq(&descriptor.signature)
    }
}

/// Active operational state of a Split-Execution interactive item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmSessionState {
    /// Remote WASM channel is responsive (`RTT <= 50 ms` target, `< 150 ms`).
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

/// Non-blocking UI badge severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeSeverity {
    Info,
    Warning,
    Recovery,
}

/// Non-blocking plain-language UI status badge for degraded/offline states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusBadge {
    pub severity: BadgeSeverity,
    pub title: String,
    pub detail: String,
    pub can_manual_retry: bool,
    pub next_retry_in_ms: Option<u64>,
}

/// Result of safely dismounting an avatar from a read-only local shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeDismount {
    pub dismount_position: Vec3d,
    pub local_up: Vec3d,
}

/// Errors when initializing a [`WasmResilienceSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionInitError {
    InvalidShellSignature,
}

/// State machine managing Split-Execution remote WASM latency, signed
/// read-only local shell fallback, safe avatar dismount, and reconnect.
#[derive(Clone, Debug)]
pub struct WasmResilienceSession {
    budget: LatencyBudget,
    reconnect_policy: ReconnectPolicy,
    shell: LocalShellDescriptor,
    state: WasmSessionState,
    last_authoritative_ms: u64,
    last_rtt_ms: u64,
    reconnect_attempts: u32,
    next_reconnect_at_ms: Option<u64>,
    avatar_seated: bool,
}

impl WasmResilienceSession {
    /// Creates a new session after verifying the creator's signed local shell
    /// descriptor. Rejects unsigned or tampered descriptors.
    pub fn new(
        shell: LocalShellDescriptor,
        verifier: &dyn ShellSignatureVerifier,
        budget: LatencyBudget,
        reconnect_policy: ReconnectPolicy,
        now_ms: u64,
    ) -> Result<Self, SessionInitError> {
        if !verifier.verify(&shell) {
            return Err(SessionInitError::InvalidShellSignature);
        }
        Ok(Self {
            budget,
            reconnect_policy,
            shell,
            state: WasmSessionState::Healthy,
            last_authoritative_ms: now_ms,
            last_rtt_ms: 0,
            reconnect_attempts: 0,
            next_reconnect_at_ms: None,
            avatar_seated: false,
        })
    }

    pub fn state(&self) -> WasmSessionState {
        self.state
    }

    pub fn last_rtt_ms(&self) -> u64 {
        self.last_rtt_ms
    }

    pub fn reconnect_attempts(&self) -> u32 {
        self.reconnect_attempts
    }

    pub fn shell(&self) -> &LocalShellDescriptor {
        &self.shell
    }

    /// Returns true if proprietary remote WASM logic is currently active.
    /// In `LocalShellFallback` or `Reconnecting`, only read-only local shell
    /// rendering, collision, and safe dismount are allowed.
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
        let dismount_position = surface_pos + local_up * self.shell.safe_dismount_height_m;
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

    /// Advances the state machine at `now_ms`.
    /// Returns `true` if the caller should dispatch a reconnect attempt now.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let silence_ms = now_ms.saturating_sub(self.last_authoritative_ms);

        match self.state {
            WasmSessionState::Healthy => {
                if silence_ms >= self.budget.hard_timeout_ms {
                    self.enter_local_shell(now_ms);
                } else if silence_ms > self.budget.soft_degrade_ms {
                    self.state = WasmSessionState::DegradedLatency;
                }
                false
            }
            WasmSessionState::DegradedLatency => {
                if silence_ms >= self.budget.hard_timeout_ms {
                    self.enter_local_shell(now_ms);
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

    /// Returns the current non-blocking plain-language UI status badge, or
    /// `None` when operating in `Healthy` mode.
    pub fn status_badge(&self, now_ms: u64) -> Option<StatusBadge> {
        match self.state {
            WasmSessionState::Healthy => None,
            WasmSessionState::DegradedLatency => Some(StatusBadge {
                severity: BadgeSeverity::Warning,
                title: "Connection slow — steering locally".to_string(),
                detail: format!(
                    "Creator host latency is {} ms. Local motion prediction is active.",
                    self.last_rtt_ms
                        .max(now_ms.saturating_sub(self.last_authoritative_ms))
                ),
                can_manual_retry: false,
                next_retry_in_ms: None,
            }),
            WasmSessionState::LocalShellFallback => {
                let remaining = self
                    .next_reconnect_at_ms
                    .map(|due| due.saturating_sub(now_ms));
                Some(StatusBadge {
                    severity: BadgeSeverity::Recovery,
                    title: "Creator host offline — safe local mode".to_string(),
                    detail: "Basic rendering, collision, and safe dismount remain active while reconnecting.".to_string(),
                    can_manual_retry: true,
                    next_retry_in_ms: remaining,
                })
            }
            WasmSessionState::Reconnecting => Some(StatusBadge {
                severity: BadgeSeverity::Info,
                title: "Reconnecting to creator host…".to_string(),
                detail: "Safe local shell remains active until full item logic resumes."
                    .to_string(),
                can_manual_retry: false,
                next_retry_in_ms: Some(0),
            }),
        }
    }

    fn enter_local_shell(&mut self, now_ms: u64) {
        self.state = WasmSessionState::LocalShellFallback;
        if self.next_reconnect_at_ms.is_none() {
            let backoff = self.compute_backoff_ms(self.reconnect_attempts.max(1));
            self.next_reconnect_at_ms = Some(now_ms.saturating_add(backoff));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_shell() -> LocalShellDescriptor {
        let creator_key = [7u8; 32];
        LocalShellDescriptor::sign(
            "hover-bike-01",
            blake3::hash(b"encrypted-shell-ciphertext"),
            CollisionBounds {
                half_extents: Vec3d::new(1.0, 0.8, 2.2),
            },
            1.5,
            &creator_key,
        )
    }

    #[test]
    fn tampered_shell_descriptor_is_rejected() {
        let mut shell = signed_shell();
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
    fn timeout_triggers_local_shell_backoff_and_manual_retry() {
        let mut session = WasmResilienceSession::new(
            signed_shell(),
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
