//! Unified interactive item runtime (`InteractiveItemRuntime`) plus the thin
//! `HybridScriptRuntime` compatibility shim.
//!
//! [`InteractiveItemRuntime`] is the single canonical async prediction runtime
//! in `worlds-core`:
//! - Deterministic 30–60 Hz local prediction (`LocalPredictor`) with rollback
//!   replay, visual smoothing, and zero `LoroDoc` writes on the hot loop.
//! - Asynchronous rate-limited (`<= 2.0 Hz`) remote WASM RPC client
//!   (`AsyncWasmClient`) sending framed `MSG_SCRIPT_RPC` batches over any
//!   [`CreatorRpcTransport`] implementation.
//! - Folded [`ResilienceStateMachine`] (`Healthy`, `DegradedLatency`,
//!   `LocalShellFallback`, `Reconnecting`), Ed25519-verified read-only local
//!   shell descriptors, safe avatar dismount, exponential backoff, and manual
//!   retry.
//! - Structured [`BlockedActionNotice`] emission (zero silent drops) and unified
//!   plain-language [`ItemStatusBadge`] reporting.
//! - [`LocalWasmSandbox`] reserved strictly for verified creator-retired
//!   [`EscrowBundle`]s (never executed during normal online play or temporary
//!   outages).

use crate::abi::{self, ItemDegradationMode, LocalSimSnapshot, LocalTickInput};
use crate::checkpoint::{
    CheckpointError, CheckpointPolicy, CheckpointReason, ItemCheckpoint, LoroCheckpointStore,
};
use crate::datagram::{sender_key_hash, ItemTransformDatagram, WorldHostReconciler};
use crate::health::{BlockedActionNotice, FallbackCause, ItemStatusBadge};
use crate::identity::{
    EscrowBundle, IdentityError, InteractiveItemPackage, OwnershipReceipt, WasmModuleKind,
};
use crate::manifest::{ItemManifest, ManifestError, ProvenanceVerifier};
use crate::manifold::{ManifoldSurface, SphereManifold, Vec3d};
use crate::prediction::LocalPredictor;
use crate::protocol::{
    CreatorRpcTransport, ProtocolError, ScriptRpcMessage, ScriptRpcTransport, WireFrame,
};
use crate::remote_wasm::AsyncWasmClient;
use crate::sandbox::{LocalWasmSandbox, SandboxError, SandboxLimits, VerifiedWasmModule};
use crate::wasm_session::{
    LatencyBudget, LocalShellDescriptor, ReconnectPolicy, ResilienceStateMachine, SafeDismount,
    SessionInitError, ShellSignatureVerifier, WasmSessionState,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Network session tier matching the architecture escalation model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkTier {
    Solo,
    P2pDirect,
    SfuRelay,
    SpatialMesh,
}

/// Current execution mode of an active interactive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExecutionMode {
    RemoteOnline,
    LocalFallback { cause: FallbackCause },
    Reconciling,
    EscrowArchived { reason: String },
}

/// Exponential backoff configuration for remote recovery probing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BackoffConfig {
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
    pub multiplier: f64,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            initial_delay_ms: 500,
            max_delay_ms: 30_000,
            multiplier: 2.0,
        }
    }
}

/// Configurable budgets and guardrails for the compatibility script runtime shim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptRuntimeConfig {
    /// Maximum wait for a remote `MSG_SCRIPT_RPC` response before falling back.
    pub rpc_timeout: Duration,
    /// Interactive RTT threshold for soft degradation.
    pub rtt_ceiling: Duration,
    /// Hysteresis RTT threshold required during recovery probes to avoid flapping.
    pub rtt_recovery_threshold: Duration,
    /// Number of consecutive RTT breaches before switching to local mode.
    pub consecutive_rtt_breaches_to_fallback: u32,
    /// Number of consecutive healthy probes required before reconciling back to remote.
    pub consecutive_healthy_probes_to_recover: u32,
    pub backoff: BackoffConfig,
    pub sandbox_limits: SandboxLimits,
    pub checkpoint_policy: CheckpointPolicy,
}

impl Default for ScriptRuntimeConfig {
    fn default() -> Self {
        Self {
            rpc_timeout: Duration::from_millis(500),
            rtt_ceiling: Duration::from_millis(150),
            rtt_recovery_threshold: Duration::from_millis(50),
            consecutive_rtt_breaches_to_fallback: 1,
            consecutive_healthy_probes_to_recover: 1,
            backoff: BackoffConfig::default(),
            sandbox_limits: SandboxLimits::default(),
            checkpoint_policy: CheckpointPolicy::default(),
        }
    }
}

/// Clock abstraction for deterministic backoff, probing, and checkpoint timestamps.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Production wall-clock implementation.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

/// Errors returned by runtime operations and escrow activation.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("item '{0}' is not registered")]
    ItemNotFound(String),
    #[error("identity or package verification failed: {0}")]
    Identity(#[from] IdentityError),
    #[error("escrow sandbox error: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("checkpoint store error: {0}")]
    Checkpoint(#[from] CheckpointError),
    #[error("item '{0}' has no escrow bundle attached")]
    NoEscrowBundle(String),
}

/// Escrow-only sandbox state attached to an [`InteractiveItemRuntime`] ONLY
/// after verifying a creator-retired [`EscrowBundle`].
pub struct EscrowSandboxState {
    pub reason: String,
    pub sandbox: LocalWasmSandbox,
    pub compiled_escrow: VerifiedWasmModule,
    pub checkpoints: LoroCheckpointStore,
    pub state_bytes: Vec<u8>,
    pub state_version: u64,
}

impl std::fmt::Debug for EscrowSandboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EscrowSandboxState")
            .field("reason", &self.reason)
            .field("state_version", &self.state_version)
            .finish()
    }
}

/// Canonical end-to-end interactive item runtime binding a verified two-layer
/// `ItemManifest` to:
/// - deterministic 30–60 Hz local prediction (`LocalPredictor`),
/// - rate-limited (`<= 2.0 Hz`) async remote WASM RPC scheduling (`AsyncWasmClient`),
/// - latency/backoff resilience state machine (`ResilienceStateMachine`) with
///   Ed25519-verified read-only local shell fallback & safe avatar dismount,
/// - plain-language [`ItemStatusBadge`] and [`BlockedActionNotice`] reporting,
/// - and optional creator-retired escrow execution (`LocalWasmSandbox`).
#[derive(Debug)]
pub struct InteractiveItemRuntime {
    pub manifest: ItemManifest,
    pub sender_hash: u64,
    pub predictor: LocalPredictor,
    pub wasm_client: AsyncWasmClient,
    resilience: ResilienceStateMachine,
    escrow: Option<EscrowSandboxState>,
}

impl InteractiveItemRuntime {
    /// Validate Signed Provenance, Federated Licensing, and rate-cap guardrails
    /// before instantiating the canonical interactive item runtime.
    pub fn load<V: ProvenanceVerifier>(
        manifest: ItemManifest,
        verifier: &V,
        active_buyer_key: &[u8; 32],
        now_unix_ms: u64,
        manifold: SphereManifold,
        initial_currency: u32,
    ) -> Result<Self, ManifestError> {
        manifest.validate(verifier, active_buyer_key, now_unix_ms)?;

        let predictor = LocalPredictor::new(
            manifest.item_id,
            manifest.local_behavior.kind,
            manifold,
            manifest.local_behavior.vehicle,
            manifest.local_behavior.hud,
            initial_currency,
        );
        let wasm_client = AsyncWasmClient::new(manifest.item_id, &manifest.remote_wasm);
        let sender_hash = sender_key_hash(active_buyer_key);
        let item_id_str = manifest.item_id.to_string();
        let resilience = ResilienceStateMachine::new(
            item_id_str.clone(),
            format!("Item #{item_id_str}"),
            LatencyBudget::default(),
            ReconnectPolicy::default(),
            0,
        );

        Ok(Self {
            manifest,
            sender_hash,
            predictor,
            wasm_client,
            resilience,
            escrow: None,
        })
    }

    /// Configures a custom latency budget and exponential backoff policy.
    pub fn with_resilience_config(
        mut self,
        display_name: impl Into<String>,
        budget: LatencyBudget,
        reconnect_policy: ReconnectPolicy,
        now_ms: u64,
    ) -> Self {
        self.resilience = ResilienceStateMachine::new(
            self.manifest.item_id.to_string(),
            display_name,
            budget,
            reconnect_policy,
            now_ms,
        );
        self
    }

    /// Verifies (via Ed25519) and attaches a read-only [`LocalShellDescriptor`].
    pub fn attach_local_shell(
        &mut self,
        shell: LocalShellDescriptor,
        verifier: &dyn ShellSignatureVerifier,
    ) -> Result<(), SessionInitError> {
        self.resilience.attach_shell(shell, verifier)
    }

    pub fn resilience_state(&self) -> WasmSessionState {
        self.resilience.state()
    }

    pub fn set_avatar_seated(&mut self, seated: bool) {
        self.resilience.set_avatar_seated(seated);
    }

    pub fn is_avatar_seated(&self) -> bool {
        self.resilience.is_avatar_seated()
    }

    /// Safely dismounts a seated avatar onto the active manifold surface along
    /// the local up vector. Always allowed, including during creator outages.
    pub fn safe_dismount(
        &mut self,
        vehicle_pos: Vec3d,
        manifold: &ManifoldSurface,
    ) -> SafeDismount {
        self.resilience.safe_dismount(vehicle_pos, manifold)
    }

    /// Returns the unified plain-language [`ItemStatusBadge`] for viewer bindings.
    pub fn status_badge(&self, now_ms: u64) -> ItemStatusBadge {
        if self.escrow.is_some() {
            let id = self.manifest.item_id.to_string();
            return ItemStatusBadge::escrow_local(&id, &format!("Item #{id}"));
        }
        self.resilience.full_status_badge(now_ms)
    }

    /// Returns the non-blocking [`ItemStatusBadge`] only when visible (degraded,
    /// offline, reconnecting, or archive mode).
    pub fn visible_status_badge(&self, now_ms: u64) -> Option<ItemStatusBadge> {
        let badge = self.status_badge(now_ms);
        badge.visible.then_some(badge)
    }

    /// Drains all structured [`BlockedActionNotice`] events emitted when commerce
    /// or progression actions were blocked while offline.
    pub fn drain_blocked_actions(&mut self) -> Vec<BlockedActionNotice> {
        self.wasm_client.drain_blocked_notices()
    }

    /// Manual retry triggered by the user from the status badge or blocked-action
    /// notice. Immediately overrides exponential backoff and schedules a probe on
    /// the next tick.
    pub fn trigger_manual_retry(&mut self, now_ms: u64) -> bool {
        if self.resilience.trigger_manual_retry(now_ms) {
            self.wasm_client
                .queue_reconnect_probe(self.predictor.current_tick, true);
            true
        } else {
            false
        }
    }

    /// Activates a DID-verified creator-retired [`EscrowBundle`] for permanent
    /// local execution inside [`LocalWasmSandbox`].
    ///
    /// `LocalWasmSandbox` is strictly reserved for verified creator-retired escrow
    /// bundles and is never used during normal online play or temporary outages.
    pub fn activate_escrow_bundle(
        &mut self,
        item_id_str: &str,
        creator_did: &str,
        bundle: &EscrowBundle,
        ownership_receipt: Option<&OwnershipReceipt>,
        limits: SandboxLimits,
        now_ms: u64,
    ) -> Result<(), RuntimeError> {
        bundle.verify(item_id_str, creator_did, ownership_receipt, now_ms)?;
        let sandbox = LocalWasmSandbox::new(limits);
        let compiled_escrow = sandbox.compile_verified(
            &bundle.archival_module,
            item_id_str,
            creator_did,
            WasmModuleKind::EscrowArchival,
        )?;
        let mut checkpoints = LoroCheckpointStore::new(CheckpointPolicy::default());
        let cp = ItemCheckpoint::new(item_id_str, 0, Vec::new(), "escrow_archived", None, now_ms);
        checkpoints.maybe_save_checkpoint(&cp, CheckpointReason::ModeTransition)?;
        self.escrow = Some(EscrowSandboxState {
            reason: bundle.retirement_grant.reason.clone(),
            sandbox,
            compiled_escrow,
            checkpoints,
            state_bytes: Vec::new(),
            state_version: 0,
        });
        Ok(())
    }

    pub fn is_escrow_active(&self) -> bool {
        self.escrow.is_some()
    }

    pub fn escrow_state(&self) -> Option<&EscrowSandboxState> {
        self.escrow.as_ref()
    }

    /// Executes an action against an activated creator-retired escrow bundle
    /// inside [`LocalWasmSandbox`]. Never writes to `LoroDoc` on high-frequency ticks.
    pub fn execute_escrow_action(
        &mut self,
        action: &str,
        payload: &[u8],
    ) -> Result<Vec<u8>, RuntimeError> {
        let escrow = self
            .escrow
            .as_mut()
            .ok_or_else(|| RuntimeError::NoEscrowBundle(self.manifest.item_id.to_string()))?;
        let mut combined_input = Vec::with_capacity(action.len() + 1 + payload.len());
        combined_input.extend_from_slice(action.as_bytes());
        combined_input.push(b':');
        combined_input.extend_from_slice(payload);
        let out = escrow.sandbox.execute_compiled(
            &escrow.compiled_escrow,
            &combined_input,
            &escrow.state_bytes,
        )?;
        escrow.state_bytes = out.new_state;
        escrow.state_version += 1;
        Ok(out.output)
    }

    /// Execute a single non-blocking 30–60 Hz client tick over any
    /// [`CreatorRpcTransport`] implementation:
    /// 1. Drain any ready async remote WASM responses (never blocks) and update
    ///    the latency state machine.
    /// 2. If any response rejected/overrode prediction, deterministically roll
    ///    back, smooth visually, and flag host reconciliation.
    /// 3. Step local 30–60 Hz vehicle kinematics & HUD visuals (zero `LoroDoc` writes).
    /// 4. Emit an unreliable QUIC transform datagram to the world host.
    /// 5. Enqueue low-frequency events onto the rate-limited/batched async
    ///    `MSG_SCRIPT_RPC` stream (emitting [`BlockedActionNotice`]s if offline).
    pub fn tick<T: CreatorRpcTransport + ?Sized>(
        &mut self,
        input: LocalTickInput,
        now_ms: u64,
        host: &mut WorldHostReconciler,
        transport: &mut T,
    ) -> (LocalSimSnapshot, ItemTransformDatagram) {
        // 1. Non-blocking drain of arrived async remote WASM responses.
        let mut rolled_back = false;
        for resp in transport.drain_responses(now_ms) {
            if let Some((r, kind, payload_u32, rtt_ms)) = self.wasm_client.on_response(resp, now_ms)
            {
                self.resilience.on_authoritative_response(now_ms, rtt_ms);
                if self.predictor.apply_async_response(r, kind, payload_u32) {
                    rolled_back = true;
                }
            }
        }

        // Advance latency/backoff state machine using oldest in-flight RPC age.
        let oldest_in_flight_age = self.wasm_client.oldest_in_flight_age_ms(now_ms);
        if self
            .resilience
            .tick_with_in_flight(now_ms, oldest_in_flight_age)
        {
            self.wasm_client.queue_reconnect_probe(input.tick, true);
        }

        // Keep degradation mode synchronized between circuit breaker and resilience state.
        if self.resilience.is_local_shell_mode()
            || self.wasm_client.mode == ItemDegradationMode::OfflineLocal
        {
            self.wasm_client.mode = ItemDegradationMode::OfflineLocal;
        }
        self.predictor.set_mode(self.wasm_client.mode);

        // 2. Execute deterministic local 30–60 Hz tick (zero network blocking, zero CRDT writes).
        let (mut snap, events) = self.predictor.step(input);
        for (origin_tick, blocked_kind) in self.predictor.drain_blocked_offline_actions() {
            self.wasm_client
                .record_blocked_action(origin_tick, blocked_kind);
        }
        if rolled_back {
            snap.flags |= abi::FLAG_ROLLBACK_CORRECTION;
        }

        // 3. Reconcile transform with active world host over unreliable QUIC datagram.
        let dgram = self.predictor.build_datagram(self.sender_hash, rolled_back);
        let encoded = dgram.encode();
        let _ = host.ingest_datagram(self.sender_hash, &encoded);

        // 4. Queue low-frequency events (emitting BlockedActionNotices if offline)
        //    and poll rate-limited/batched async RPC flush.
        for ev in events {
            let _ = self.wasm_client.enqueue_event(ev);
        }
        let allow_heartbeat_probe = self.resilience.is_remote_logic_active()
            || self.resilience.state() == WasmSessionState::Reconnecting;
        let poll =
            self.wasm_client
                .poll_outbound_detailed(now_ms, input.tick, allow_heartbeat_probe);

        if poll.timed_out_count > 0 {
            if self.resilience.state() == WasmSessionState::Reconnecting {
                self.resilience.on_reconnect_failed(now_ms);
            } else {
                self.resilience.enter_local_shell(now_ms);
            }
        }

        if let Some(batch) = poll.batch {
            if transport
                .submit_batch(&self.manifest.remote_wasm.endpoint_id, batch)
                .is_err()
            {
                self.wasm_client.mode = ItemDegradationMode::OfflineLocal;
                if self.resilience.state() == WasmSessionState::Reconnecting {
                    self.resilience.on_reconnect_failed(now_ms);
                } else {
                    self.resilience.enter_local_shell(now_ms);
                }
            }
        }

        // Re-sync mode in case poll_outbound detected a timeout on this tick.
        if self.wasm_client.mode != self.predictor.mode {
            self.predictor.set_mode(self.wasm_client.mode);
            snap = self.predictor.snapshot(rolled_back);
        }

        (snap, dgram)
    }
}

// ---------------------------------------------------------------------------
// Thin compatibility shim: `HybridScriptRuntime`
// ---------------------------------------------------------------------------

/// Outcome of executing an interactive action on an item via [`HybridScriptRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResult {
    pub item_id: String,
    pub output: Vec<u8>,
    pub state_version: u64,
    pub executed_locally: bool,
    pub mode: ExecutionMode,
    pub rtt_ms: Option<u64>,
}

/// Outcome of probing or manually reconnecting a degraded item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    NotDegraded,
    BackoffNotElapsed {
        retry_in_ms: u64,
    },
    StillUnreachable {
        next_retry_in_ms: u64,
        reason: String,
    },
    LatencyStillHigh {
        rtt_ms: u64,
        next_retry_in_ms: u64,
    },
    HealthyProbeRecorded {
        consecutive_healthy: u32,
        needed: u32,
    },
    ReconciledAndResumed {
        new_state_version: u64,
        rtt_ms: u64,
    },
    ReconcileRejected {
        reason: String,
        next_retry_in_ms: u64,
    },
    EscrowActivated {
        reason: String,
    },
}

#[derive(Debug, Clone)]
struct BackoffState {
    attempt: u32,
    next_probe_at_ms: u64,
}

impl BackoffState {
    fn new(now_ms: u64, cfg: &BackoffConfig) -> Self {
        Self {
            attempt: 0,
            next_probe_at_ms: now_ms.saturating_add(cfg.initial_delay_ms),
        }
    }

    fn current_delay_ms(&self, cfg: &BackoffConfig) -> u64 {
        let factor = cfg.multiplier.powi(self.attempt as i32);
        let raw = (cfg.initial_delay_ms as f64 * factor).round() as u64;
        raw.min(cfg.max_delay_ms)
    }

    fn record_failure(&mut self, now_ms: u64, cfg: &BackoffConfig) -> u64 {
        self.attempt = self.attempt.saturating_add(1);
        let delay = self.current_delay_ms(cfg);
        self.next_probe_at_ms = now_ms.saturating_add(delay);
        delay
    }

    fn reset_immediate(&mut self, now_ms: u64) {
        self.attempt = 0;
        self.next_probe_at_ms = now_ms;
    }

    fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.next_probe_at_ms.saturating_sub(now_ms)
    }
}

struct ActiveItem {
    package: InteractiveItemPackage,
    compiled_escrow: Option<VerifiedWasmModule>,
    mode: ExecutionMode,
    state_bytes: Vec<u8>,
    state_version: u64,
    last_rtt_ms: Option<u64>,
    consecutive_rtt_breaches: u32,
    consecutive_healthy_probes: u32,
    backoff: Option<BackoffState>,
    tick_counter: u64,
    active_cell_id: Option<String>,
}

/// Thin compatibility shim delegating badge generation, checkpointing, and
/// escrow-only [`LocalWasmSandbox`] execution to the unified runtime policy.
///
/// New code should use [`InteractiveItemRuntime`] directly. During temporary
/// outages (`LocalFallback`), this shim never executes proprietary or fallback
/// WASM bytecode locally — [`LocalWasmSandbox`] is reserved strictly for
/// verified creator-retired [`EscrowBundle`]s.
pub struct HybridScriptRuntime<T: ScriptRpcTransport> {
    config: ScriptRuntimeConfig,
    transport: Arc<T>,
    sandbox: LocalWasmSandbox,
    checkpoints: LoroCheckpointStore,
    clock: Arc<dyn Clock>,
    items: HashMap<String, ActiveItem>,
    network_tier: NetworkTier,
    current_cell_id: Option<String>,
    next_request_id: u64,
}

impl<T: ScriptRpcTransport> HybridScriptRuntime<T> {
    pub fn new(config: ScriptRuntimeConfig, transport: Arc<T>, clock: Arc<dyn Clock>) -> Self {
        let sandbox = LocalWasmSandbox::new(config.sandbox_limits);
        let checkpoints = LoroCheckpointStore::new(config.checkpoint_policy);
        Self {
            config,
            transport,
            sandbox,
            checkpoints,
            clock,
            items: HashMap::new(),
            network_tier: NetworkTier::P2pDirect,
            current_cell_id: None,
            next_request_id: 1,
        }
    }

    /// Creates a runtime initialized from a `LoroDoc` snapshot (e.g., after
    /// P2P-to-SFU escalation or spatial cell handoff).
    pub fn from_loro_snapshot(
        config: ScriptRuntimeConfig,
        transport: Arc<T>,
        clock: Arc<dyn Clock>,
        snapshot: &[u8],
        network_tier: NetworkTier,
        cell_id: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let sandbox = LocalWasmSandbox::new(config.sandbox_limits);
        let checkpoints = LoroCheckpointStore::from_snapshot(snapshot, config.checkpoint_policy)?;
        Ok(Self {
            config,
            transport,
            sandbox,
            checkpoints,
            clock,
            items: HashMap::new(),
            network_tier,
            current_cell_id: cell_id,
            next_request_id: 1,
        })
    }

    pub fn network_tier(&self) -> NetworkTier {
        self.network_tier
    }

    pub fn current_cell_id(&self) -> Option<&str> {
        self.current_cell_id.as_deref()
    }

    pub fn checkpoint_store(&self) -> &LoroCheckpointStore {
        &self.checkpoints
    }

    pub fn sandbox(&self) -> &LocalWasmSandbox {
        &self.sandbox
    }

    pub fn export_loro_snapshot(&self) -> Result<Vec<u8>, RuntimeError> {
        Ok(self.checkpoints.export_snapshot()?)
    }

    /// Validates and registers an interactive item package.
    ///
    /// Restores any existing `LoroDoc` checkpoint automatically. Does not
    /// compile or execute local WASM bytecode until a verified creator-retired
    /// [`EscrowBundle`] is activated.
    pub fn register_item(&mut self, package: InteractiveItemPackage) -> Result<(), RuntimeError> {
        let _ = package.validate()?;
        let restored = self.checkpoints.load_checkpoint(&package.item_id)?;
        let (state_bytes, state_version, restored_cell) = match restored {
            Some(cp) => (cp.state_bytes, cp.state_version, cp.cell_id),
            None => (Vec::new(), 0, self.current_cell_id.clone()),
        };

        let initial_mode = if package.remote_endpoint_id.is_some() {
            ExecutionMode::RemoteOnline
        } else {
            ExecutionMode::LocalFallback {
                cause: FallbackCause::ManualFallback,
            }
        };

        let item_id = package.item_id.clone();
        self.items.insert(
            item_id,
            ActiveItem {
                package,
                compiled_escrow: None,
                mode: initial_mode,
                state_bytes,
                state_version,
                last_rtt_ms: None,
                consecutive_rtt_breaches: 0,
                consecutive_healthy_probes: 0,
                backoff: None,
                tick_counter: 0,
                active_cell_id: restored_cell.or_else(|| self.current_cell_id.clone()),
            },
        );
        Ok(())
    }

    pub fn item_mode(&self, item_id: &str) -> Result<ExecutionMode, RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        Ok(item.mode.clone())
    }

    pub fn item_state(&self, item_id: &str) -> Result<(&[u8], u64), RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        Ok((&item.state_bytes, item.state_version))
    }

    /// Returns the unified plain-language [`ItemStatusBadge`] for `item_id`.
    pub fn health_badge(&self, item_id: &str) -> Result<ItemStatusBadge, RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        let now_ms = self.clock.now_ms();
        let badge = match &item.mode {
            ExecutionMode::RemoteOnline => {
                ItemStatusBadge::healthy(&item.package.item_id, &item.package.display_name)
            }
            ExecutionMode::LocalFallback { cause } => ItemStatusBadge::degraded(
                &item.package.item_id,
                &item.package.display_name,
                cause,
                item.backoff.as_ref().map(|b| b.remaining_ms(now_ms)),
            ),
            ExecutionMode::Reconciling => {
                ItemStatusBadge::reconnecting(&item.package.item_id, &item.package.display_name)
            }
            ExecutionMode::EscrowArchived { .. } => {
                ItemStatusBadge::escrow_local(&item.package.item_id, &item.package.display_name)
            }
        };
        Ok(badge)
    }

    /// Executes an action on `item_id`.
    ///
    /// - `RemoteOnline`: sends framed `MSG_SCRIPT_RPC` `InvokeRequest`. On
    ///   timeout, disconnect, or RTT breach, switches to read-only local mode
    ///   without executing any local WASM bytecode.
    /// - `LocalFallback` / `Reconciling`: preserves read-only local state
    ///   without running WASM locally.
    /// - `EscrowArchived`: executes the verified creator-retired escrow bundle
    ///   inside [`LocalWasmSandbox`].
    pub async fn execute_action(
        &mut self,
        item_id: &str,
        action: &str,
        payload: &[u8],
    ) -> Result<ActionResult, RuntimeError> {
        let (mode, endpoint_opt, client_tick, state_version) = {
            let item = self
                .items
                .get_mut(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            item.tick_counter += 1;
            (
                item.mode.clone(),
                item.package.remote_endpoint_id.clone(),
                item.tick_counter,
                item.state_version,
            )
        };

        match mode {
            ExecutionMode::RemoteOnline => {
                if let Some(endpoint_id) = endpoint_opt {
                    let req_id = self.alloc_request_id();
                    let frame = WireFrame::ScriptRpc(ScriptRpcMessage::InvokeRequest {
                        request_id: req_id,
                        item_id: item_id.to_string(),
                        action: action.to_string(),
                        payload: payload.to_vec(),
                        client_tick,
                        state_version,
                    });
                    let encoded = frame.encode()?;

                    let started = Instant::now();
                    let rpc_result = tokio::time::timeout(
                        self.config.rpc_timeout,
                        self.transport.exchange_frame(&endpoint_id, encoded),
                    )
                    .await;
                    let elapsed_ms = started.elapsed().as_millis() as u64;

                    match rpc_result {
                        Ok(Ok(resp_bytes)) => match WireFrame::decode(&resp_bytes) {
                            Ok(WireFrame::ScriptRpc(ScriptRpcMessage::InvokeResponse {
                                output,
                                state_patch,
                                state_version: remote_ver,
                                ..
                            })) => {
                                let rtt_ceiling_ms = self.config.rtt_ceiling.as_millis() as u64;
                                let switched_due_to_rtt = {
                                    let item = self.items.get_mut(item_id).unwrap();
                                    item.last_rtt_ms = Some(elapsed_ms);
                                    if elapsed_ms > rtt_ceiling_ms {
                                        item.consecutive_rtt_breaches += 1;
                                        item.consecutive_rtt_breaches
                                            >= self.config.consecutive_rtt_breaches_to_fallback
                                    } else {
                                        item.consecutive_rtt_breaches = 0;
                                        false
                                    }
                                };

                                if switched_due_to_rtt {
                                    let cause = FallbackCause::RttCeilingExceeded {
                                        rtt_ms: elapsed_ms,
                                        ceiling_ms: rtt_ceiling_ms,
                                    };
                                    self.transition_to_local_fallback(item_id, cause)?;
                                    return self.execute_local_readonly(item_id, Some(elapsed_ms));
                                }

                                let item = self.items.get_mut(item_id).unwrap();
                                item.state_bytes = state_patch;
                                item.state_version = remote_ver;

                                Ok(ActionResult {
                                    item_id: item_id.to_string(),
                                    output,
                                    state_version: item.state_version,
                                    executed_locally: false,
                                    mode: ExecutionMode::RemoteOnline,
                                    rtt_ms: Some(elapsed_ms),
                                })
                            }
                            Ok(WireFrame::ScriptRpc(ScriptRpcMessage::CreatorRetiredNotice {
                                reason,
                                ..
                            })) => {
                                if self.try_activate_escrow_internal(item_id).is_ok() {
                                    return self.execute_escrow_local(item_id, action, payload);
                                }
                                self.transition_to_local_fallback(
                                    item_id,
                                    FallbackCause::CreatorRetired { reason },
                                )?;
                                self.execute_local_readonly(item_id, Some(elapsed_ms))
                            }
                            Ok(_) => {
                                self.transition_to_local_fallback(
                                    item_id,
                                    FallbackCause::RemoteDisconnected {
                                        reason: "unexpected wire frame on script RPC channel"
                                            .to_string(),
                                    },
                                )?;
                                self.execute_local_readonly(item_id, Some(elapsed_ms))
                            }
                            Err(e) => {
                                self.transition_to_local_fallback(
                                    item_id,
                                    FallbackCause::RemoteDisconnected {
                                        reason: e.to_string(),
                                    },
                                )?;
                                self.execute_local_readonly(item_id, Some(elapsed_ms))
                            }
                        },
                        Ok(Err(transport_err)) => {
                            self.transition_to_local_fallback(
                                item_id,
                                FallbackCause::RemoteDisconnected {
                                    reason: transport_err.to_string(),
                                },
                            )?;
                            self.execute_local_readonly(item_id, None)
                        }
                        Err(_elapsed) => {
                            let threshold_ms = self.config.rpc_timeout.as_millis() as u64;
                            self.transition_to_local_fallback(
                                item_id,
                                FallbackCause::RemoteTimeout {
                                    elapsed_ms: elapsed_ms.max(threshold_ms),
                                    threshold_ms,
                                },
                            )?;
                            self.execute_local_readonly(item_id, None)
                        }
                    }
                } else {
                    self.execute_local_readonly(item_id, None)
                }
            }
            ExecutionMode::LocalFallback { .. } | ExecutionMode::Reconciling => {
                self.execute_local_readonly(item_id, None)
            }
            ExecutionMode::EscrowArchived { .. } => {
                self.execute_escrow_local(item_id, action, payload)
            }
        }
    }

    pub async fn probe_if_due(&mut self, item_id: &str) -> Result<RecoveryOutcome, RuntimeError> {
        let now_ms = self.clock.now_ms();
        {
            let item = self
                .items
                .get(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            if !matches!(item.mode, ExecutionMode::LocalFallback { .. }) {
                return Ok(RecoveryOutcome::NotDegraded);
            }
            if let Some(backoff) = &item.backoff {
                let remaining = backoff.remaining_ms(now_ms);
                if remaining > 0 {
                    return Ok(RecoveryOutcome::BackoffNotElapsed {
                        retry_in_ms: remaining,
                    });
                }
            }
        }
        self.probe_and_reconcile(item_id).await
    }

    pub async fn manual_reconnect(
        &mut self,
        item_id: &str,
    ) -> Result<RecoveryOutcome, RuntimeError> {
        let now_ms = self.clock.now_ms();
        {
            let item = self
                .items
                .get_mut(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            if !matches!(item.mode, ExecutionMode::LocalFallback { .. }) {
                return Ok(RecoveryOutcome::NotDegraded);
            }
            if let Some(backoff) = &mut item.backoff {
                backoff.reset_immediate(now_ms);
            }
            item.consecutive_healthy_probes = 0;
        }
        self.probe_and_reconcile(item_id).await
    }

    pub fn on_session_escalation(
        &mut self,
        new_tier: NetworkTier,
    ) -> Result<Vec<u8>, RuntimeError> {
        self.network_tier = new_tier;
        self.persist_all_checkpoints(CheckpointReason::SessionEscalation)?;
        self.export_loro_snapshot()
    }

    pub fn on_spatial_cell_handoff(
        &mut self,
        new_cell_id: impl Into<String>,
    ) -> Result<Vec<u8>, RuntimeError> {
        let new_cell_id = new_cell_id.into();
        self.current_cell_id = Some(new_cell_id.clone());
        for item in self.items.values_mut() {
            item.active_cell_id = Some(new_cell_id.clone());
        }
        self.persist_all_checkpoints(CheckpointReason::SpatialCellHandoff)?;
        self.export_loro_snapshot()
    }

    /// Activates a DID-verified archival escrow bundle for permanent local execution
    /// inside [`LocalWasmSandbox`] when the creator permanently retires.
    pub fn activate_escrow_bundle(
        &mut self,
        item_id: &str,
        escrow_bundle: Option<EscrowBundle>,
    ) -> Result<(), RuntimeError> {
        if let Some(bundle) = escrow_bundle {
            let item = self
                .items
                .get_mut(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            item.package.escrow_bundle = Some(bundle);
        }
        self.try_activate_escrow_internal(item_id)
    }

    fn try_activate_escrow_internal(&mut self, item_id: &str) -> Result<(), RuntimeError> {
        let now_ms = self.clock.now_ms();
        let (reason, compiled_escrow) = {
            let item = self
                .items
                .get(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            let bundle = item
                .package
                .escrow_bundle
                .as_ref()
                .ok_or_else(|| RuntimeError::NoEscrowBundle(item_id.to_string()))?;
            bundle.verify(
                &item.package.item_id,
                &item.package.creator_did,
                item.package.ownership_receipt.as_ref(),
                now_ms,
            )?;
            let compiled = self.sandbox.compile_verified(
                &bundle.archival_module,
                &item.package.item_id,
                &item.package.creator_did,
                WasmModuleKind::EscrowArchival,
            )?;
            (bundle.retirement_grant.reason.clone(), compiled)
        };

        let cp = {
            let item = self.items.get_mut(item_id).unwrap();
            item.compiled_escrow = Some(compiled_escrow);
            item.mode = ExecutionMode::EscrowArchived {
                reason: reason.clone(),
            };
            item.backoff = None;
            ItemCheckpoint::new(
                item_id,
                item.state_version,
                item.state_bytes.clone(),
                "escrow_archived",
                item.active_cell_id.clone(),
                now_ms,
            )
        };
        self.checkpoints
            .maybe_save_checkpoint(&cp, CheckpointReason::ModeTransition)?;
        Ok(())
    }

    async fn probe_and_reconcile(
        &mut self,
        item_id: &str,
    ) -> Result<RecoveryOutcome, RuntimeError> {
        let now_ms = self.clock.now_ms();
        let endpoint_id = {
            let item = self
                .items
                .get(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            match &item.package.remote_endpoint_id {
                Some(ep) => ep.clone(),
                None => {
                    return Ok(RecoveryOutcome::NotDegraded);
                }
            }
        };

        let probe_id = self.alloc_request_id();
        let ping_frame = WireFrame::ScriptRpc(ScriptRpcMessage::HeartbeatPing {
            probe_id,
            item_id: item_id.to_string(),
            sent_at_ms: now_ms,
        })
        .encode()?;

        let started = Instant::now();
        let ping_res = tokio::time::timeout(
            self.config.rpc_timeout,
            self.transport.exchange_frame(&endpoint_id, ping_frame),
        )
        .await;
        let rtt_ms = started.elapsed().as_millis() as u64;

        match ping_res {
            Ok(Ok(bytes)) => match WireFrame::decode(&bytes) {
                Ok(WireFrame::ScriptRpc(ScriptRpcMessage::HeartbeatPong { .. })) => {
                    let recovery_threshold_ms =
                        self.config.rtt_recovery_threshold.as_millis() as u64;
                    if rtt_ms > recovery_threshold_ms {
                        let next_delay = self.record_probe_failure(item_id, Some(rtt_ms));
                        return Ok(RecoveryOutcome::LatencyStillHigh {
                            rtt_ms,
                            next_retry_in_ms: next_delay,
                        });
                    }

                    let (healthy_count, needed) = {
                        let item = self.items.get_mut(item_id).unwrap();
                        item.last_rtt_ms = Some(rtt_ms);
                        item.consecutive_healthy_probes += 1;
                        (
                            item.consecutive_healthy_probes,
                            self.config.consecutive_healthy_probes_to_recover,
                        )
                    };

                    if healthy_count < needed {
                        return Ok(RecoveryOutcome::HealthyProbeRecorded {
                            consecutive_healthy: healthy_count,
                            needed,
                        });
                    }

                    let (local_state, local_version) = {
                        let item = self.items.get_mut(item_id).unwrap();
                        item.mode = ExecutionMode::Reconciling;
                        (item.state_bytes.clone(), item.state_version)
                    };
                    let checkpoint_hash = *blake3::hash(&local_state).as_bytes();
                    let req_id = self.alloc_request_id();
                    let reconcile_frame =
                        WireFrame::ScriptRpc(ScriptRpcMessage::ReconcileRequest {
                            request_id: req_id,
                            item_id: item_id.to_string(),
                            local_state,
                            state_version: local_version,
                            checkpoint_hash,
                        })
                        .encode()?;

                    let rec_res = tokio::time::timeout(
                        self.config.rpc_timeout,
                        self.transport.exchange_frame(&endpoint_id, reconcile_frame),
                    )
                    .await;

                    match rec_res {
                        Ok(Ok(rec_bytes)) => match WireFrame::decode(&rec_bytes) {
                            Ok(WireFrame::ScriptRpc(ScriptRpcMessage::ReconcileResponse {
                                accepted: true,
                                reconciled_state,
                                new_state_version,
                                ..
                            })) => {
                                let cp = {
                                    let item = self.items.get_mut(item_id).unwrap();
                                    item.state_bytes = reconciled_state;
                                    item.state_version = new_state_version;
                                    item.mode = ExecutionMode::RemoteOnline;
                                    item.backoff = None;
                                    item.consecutive_rtt_breaches = 0;
                                    item.consecutive_healthy_probes = 0;
                                    item.last_rtt_ms = Some(rtt_ms);
                                    ItemCheckpoint::new(
                                        item_id,
                                        item.state_version,
                                        item.state_bytes.clone(),
                                        "remote_online",
                                        item.active_cell_id.clone(),
                                        self.clock.now_ms(),
                                    )
                                };
                                self.checkpoints.maybe_save_checkpoint(
                                    &cp,
                                    CheckpointReason::ReconciliationCommit,
                                )?;
                                Ok(RecoveryOutcome::ReconciledAndResumed {
                                    new_state_version,
                                    rtt_ms,
                                })
                            }
                            Ok(WireFrame::ScriptRpc(ScriptRpcMessage::ReconcileResponse {
                                accepted: false,
                                reason,
                                ..
                            })) => {
                                let msg =
                                    reason.unwrap_or_else(|| "reconciliation rejected".into());
                                self.restore_degraded_after_failed_reconcile(
                                    item_id,
                                    FallbackCause::RemoteDisconnected {
                                        reason: msg.clone(),
                                    },
                                );
                                let next_delay = self.record_probe_failure(item_id, Some(rtt_ms));
                                Ok(RecoveryOutcome::ReconcileRejected {
                                    reason: msg,
                                    next_retry_in_ms: next_delay,
                                })
                            }
                            _ => {
                                self.restore_degraded_after_failed_reconcile(
                                    item_id,
                                    FallbackCause::RemoteDisconnected {
                                        reason: "invalid reconcile response".into(),
                                    },
                                );
                                let next_delay = self.record_probe_failure(item_id, Some(rtt_ms));
                                Ok(RecoveryOutcome::StillUnreachable {
                                    next_retry_in_ms: next_delay,
                                    reason: "invalid reconcile response".into(),
                                })
                            }
                        },
                        _ => {
                            self.restore_degraded_after_failed_reconcile(
                                item_id,
                                FallbackCause::RemoteTimeout {
                                    elapsed_ms: self.config.rpc_timeout.as_millis() as u64,
                                    threshold_ms: self.config.rpc_timeout.as_millis() as u64,
                                },
                            );
                            let next_delay = self.record_probe_failure(item_id, None);
                            Ok(RecoveryOutcome::StillUnreachable {
                                next_retry_in_ms: next_delay,
                                reason: "reconcile request timed out".into(),
                            })
                        }
                    }
                }
                Ok(WireFrame::ScriptRpc(ScriptRpcMessage::CreatorRetiredNotice {
                    reason, ..
                })) => {
                    if self.try_activate_escrow_internal(item_id).is_ok() {
                        return Ok(RecoveryOutcome::EscrowActivated { reason });
                    }
                    let next_delay = self.record_probe_failure(item_id, None);
                    Ok(RecoveryOutcome::StillUnreachable {
                        next_retry_in_ms: next_delay,
                        reason,
                    })
                }
                _ => {
                    let next_delay = self.record_probe_failure(item_id, None);
                    Ok(RecoveryOutcome::StillUnreachable {
                        next_retry_in_ms: next_delay,
                        reason: "unexpected probe response".into(),
                    })
                }
            },
            Ok(Err(e)) => {
                let next_delay = self.record_probe_failure(item_id, None);
                Ok(RecoveryOutcome::StillUnreachable {
                    next_retry_in_ms: next_delay,
                    reason: e.to_string(),
                })
            }
            Err(_) => {
                let next_delay = self.record_probe_failure(item_id, None);
                Ok(RecoveryOutcome::StillUnreachable {
                    next_retry_in_ms: next_delay,
                    reason: "heartbeat probe timed out".into(),
                })
            }
        }
    }

    fn execute_local_readonly(
        &mut self,
        item_id: &str,
        rtt_ms: Option<u64>,
    ) -> Result<ActionResult, RuntimeError> {
        let item = self
            .items
            .get_mut(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;

        // Read-only local mode: never executes proprietary or fallback WASM
        // bytecode on temporary outages, and never writes to LoroDoc on high-frequency ticks.
        Ok(ActionResult {
            item_id: item_id.to_string(),
            output: item.state_bytes.clone(),
            state_version: item.state_version,
            executed_locally: true,
            mode: item.mode.clone(),
            rtt_ms,
        })
    }

    fn execute_escrow_local(
        &mut self,
        item_id: &str,
        action: &str,
        payload: &[u8],
    ) -> Result<ActionResult, RuntimeError> {
        let mut combined_input = Vec::with_capacity(action.len() + 1 + payload.len());
        combined_input.extend_from_slice(action.as_bytes());
        combined_input.push(b':');
        combined_input.extend_from_slice(payload);

        let item = self
            .items
            .get_mut(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        let compiled_escrow = item
            .compiled_escrow
            .as_ref()
            .ok_or_else(|| RuntimeError::NoEscrowBundle(item_id.to_string()))?;

        let out =
            self.sandbox
                .execute_compiled(compiled_escrow, &combined_input, &item.state_bytes)?;

        item.state_bytes = out.new_state;
        item.state_version += 1;

        Ok(ActionResult {
            item_id: item_id.to_string(),
            output: out.output,
            state_version: item.state_version,
            executed_locally: true,
            mode: item.mode.clone(),
            rtt_ms: None,
        })
    }

    fn transition_to_local_fallback(
        &mut self,
        item_id: &str,
        cause: FallbackCause,
    ) -> Result<(), RuntimeError> {
        let now_ms = self.clock.now_ms();
        let cp = {
            let item = self
                .items
                .get_mut(item_id)
                .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
            item.mode = ExecutionMode::LocalFallback { cause };
            item.backoff = Some(BackoffState::new(now_ms, &self.config.backoff));
            item.consecutive_healthy_probes = 0;
            ItemCheckpoint::new(
                item_id,
                item.state_version,
                item.state_bytes.clone(),
                "local_fallback",
                item.active_cell_id.clone(),
                now_ms,
            )
        };
        self.checkpoints
            .maybe_save_checkpoint(&cp, CheckpointReason::ModeTransition)?;
        Ok(())
    }

    fn restore_degraded_after_failed_reconcile(&mut self, item_id: &str, cause: FallbackCause) {
        if let Some(item) = self.items.get_mut(item_id) {
            item.mode = ExecutionMode::LocalFallback { cause };
            item.consecutive_healthy_probes = 0;
        }
    }

    fn record_probe_failure(&mut self, item_id: &str, rtt_ms: Option<u64>) -> u64 {
        let now_ms = self.clock.now_ms();
        let item = self.items.get_mut(item_id).unwrap();
        item.consecutive_healthy_probes = 0;
        if let Some(rtt) = rtt_ms {
            item.last_rtt_ms = Some(rtt);
        }
        let backoff = item
            .backoff
            .get_or_insert_with(|| BackoffState::new(now_ms, &self.config.backoff));
        backoff.record_failure(now_ms, &self.config.backoff)
    }

    fn persist_all_checkpoints(&mut self, reason: CheckpointReason) -> Result<(), RuntimeError> {
        let now_ms = self.clock.now_ms();
        let checkpoints: Vec<ItemCheckpoint> = self
            .items
            .values()
            .map(|item| {
                let mode_label = match &item.mode {
                    ExecutionMode::RemoteOnline => "remote_online",
                    ExecutionMode::LocalFallback { .. } => "local_fallback",
                    ExecutionMode::Reconciling => "reconciling",
                    ExecutionMode::EscrowArchived { .. } => "escrow_archived",
                };
                ItemCheckpoint::new(
                    &item.package.item_id,
                    item.state_version,
                    item.state_bytes.clone(),
                    mode_label,
                    item.active_cell_id.clone(),
                    now_ms,
                )
            })
            .collect();
        for cp in &checkpoints {
            self.checkpoints.maybe_save_checkpoint(cp, reason)?;
        }
        Ok(())
    }

    fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        id
    }
}
