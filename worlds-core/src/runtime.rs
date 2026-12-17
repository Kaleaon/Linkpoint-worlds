//! Hybrid remote WASM + signed local fallback runtime orchestrator.
//!
//! Coordinates:
//! - Framed `MSG_SCRIPT_RPC` calls with configurable timeout and 30-60 Hz RTT ceiling.
//! - Automatic failover to the `wasmi` local fallback sandbox on timeout, disconnect,
//!   or RTT spike.
//! - Exponential backoff probing and clean state reconciliation when the remote node recovers.
//! - Manual reconnect trigger from the non-blocking `ItemHealthBadge`.
//! - Compact `LoroDoc` checkpoint persistence & restoration across P2P-to-SFU escalation
//!   and spatial cell handoffs (never writing 30 Hz script ticks).
//! - DID-verified escrow archival activation upon permanent creator retirement.

use crate::checkpoint::{
    CheckpointError, CheckpointPolicy, CheckpointReason, ItemCheckpoint, LoroCheckpointStore,
};
use crate::health::{FallbackCause, ItemHealthBadge};
use crate::identity::{EscrowBundle, IdentityError, InteractiveItemPackage, WasmModuleKind};
use crate::protocol::{ProtocolError, ScriptRpcMessage, ScriptRpcTransport, WireFrame};
use crate::sandbox::{LocalWasmSandbox, SandboxError, SandboxLimits, VerifiedWasmModule};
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

/// Configurable budgets and guardrails for the hybrid script runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptRuntimeConfig {
    /// Maximum wait for a remote `MSG_SCRIPT_RPC` response before falling back.
    pub rpc_timeout: Duration,
    /// Interactive RTT ceiling aligned to the 30-60 Hz close-range AoI budget
    /// (default 33 ms for 30 Hz; set to 16 ms for 60 Hz).
    pub rtt_ceiling: Duration,
    /// Hysteresis RTT threshold required during recovery probes to avoid flapping.
    pub rtt_recovery_threshold: Duration,
    /// Number of consecutive RTT breaches before switching to local fallback.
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
            rpc_timeout: Duration::from_millis(150),
            rtt_ceiling: Duration::from_millis(33),
            rtt_recovery_threshold: Duration::from_millis(25),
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

/// Errors returned by `HybridScriptRuntime`.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("item '{0}' is not registered")]
    ItemNotFound(String),
    #[error("identity or package verification failed: {0}")]
    Identity(#[from] IdentityError),
    #[error("local fallback sandbox error: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("checkpoint store error: {0}")]
    Checkpoint(#[from] CheckpointError),
    #[error("item '{0}' has no escrow bundle attached")]
    NoEscrowBundle(String),
}

/// Outcome of executing an interactive action on an item.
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
    compiled_fallback: VerifiedWasmModule,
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

/// Core hybrid remote-WASM + signed local-fallback runtime.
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
    /// Rejects packages without a verified DID-signed local fallback WASM module
    /// or with invalid WASM bytecode.
    /// If a checkpoint already exists in `LoroDoc` for this item (e.g., after
    /// escalation or spatial cell handoff), restores the saved state automatically.
    pub fn register_item(&mut self, package: InteractiveItemPackage) -> Result<(), RuntimeError> {
        let fallback_module = package.validate()?;
        let compiled_fallback = self.sandbox.compile_verified(
            fallback_module,
            &package.item_id,
            &package.creator_did,
            WasmModuleKind::LocalFallback,
        )?;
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
                compiled_fallback,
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

    /// Returns the current execution mode for `item_id`.
    pub fn item_mode(&self, item_id: &str) -> Result<ExecutionMode, RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        Ok(item.mode.clone())
    }

    /// Returns the current in-memory item state bytes.
    pub fn item_state(&self, item_id: &str) -> Result<(&[u8], u64), RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        Ok((&item.state_bytes, item.state_version))
    }

    /// Returns the non-blocking UI health badge for `item_id`.
    pub fn health_badge(&self, item_id: &str) -> Result<ItemHealthBadge, RuntimeError> {
        let item = self
            .items
            .get(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;
        let now_ms = self.clock.now_ms();
        let badge = match &item.mode {
            ExecutionMode::RemoteOnline => ItemHealthBadge::healthy(
                &item.package.item_id,
                &item.package.display_name,
                item.last_rtt_ms,
            ),
            ExecutionMode::LocalFallback { cause } => ItemHealthBadge::degraded(
                &item.package.item_id,
                &item.package.display_name,
                cause,
                item.last_rtt_ms,
                item.backoff.as_ref().map(|b| b.remaining_ms(now_ms)),
            ),
            ExecutionMode::Reconciling => ItemHealthBadge::reconciling(
                &item.package.item_id,
                &item.package.display_name,
                item.last_rtt_ms,
            ),
            ExecutionMode::EscrowArchived { reason } => ItemHealthBadge::escrow_local(
                &item.package.item_id,
                &item.package.display_name,
                reason,
            ),
        };
        Ok(badge)
    }

    /// Executes a user action (e.g., vehicle steering or HUD button) on `item_id`.
    ///
    /// - In `RemoteOnline`: sends framed `MSG_SCRIPT_RPC` `InvokeRequest` within
    ///   `rpc_timeout`. On timeout, disconnect, or RTT ceiling breach, switches
    ///   automatically to `LocalFallback` and executes locally so the user never stalls.
    /// - In `LocalFallback` / `Reconciling`: runs the DID-verified local fallback WASM
    ///   module inside the fuel- and memory-limited `wasmi` sandbox.
    /// - In `EscrowArchived`: runs the DID-verified archival WASM bundle locally.
    ///
    /// High-frequency tick results are NEVER written into `LoroDoc`.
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
                        Ok(Ok(resp_bytes)) => {
                            match WireFrame::decode(&resp_bytes) {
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
                                        // Execute locally on this frame so steering stays responsive
                                        // and does not rubber-band on stale high-RTT responses.
                                        return self.execute_local_fallback(
                                            item_id,
                                            action,
                                            payload,
                                            Some(elapsed_ms),
                                        );
                                    }

                                    let item = self.items.get_mut(item_id).unwrap();
                                    item.state_bytes = state_patch;
                                    item.state_version = remote_ver;

                                    // Guard checkpoint allocation/hashing for high-frequency ticks
                                    // (policy guarantees 0 LoroDoc writes).
                                    if LoroCheckpointStore::should_checkpoint(
                                        CheckpointReason::HighFrequencyTick,
                                    ) {
                                        let cp = ItemCheckpoint::new(
                                            item_id,
                                            item.state_version,
                                            item.state_bytes.clone(),
                                            "remote_online",
                                            item.active_cell_id.clone(),
                                            self.clock.now_ms(),
                                        );
                                        let _ = self.checkpoints.maybe_save_checkpoint(
                                            &cp,
                                            CheckpointReason::HighFrequencyTick,
                                        )?;
                                    }

                                    Ok(ActionResult {
                                        item_id: item_id.to_string(),
                                        output,
                                        state_version: item.state_version,
                                        executed_locally: false,
                                        mode: ExecutionMode::RemoteOnline,
                                        rtt_ms: Some(elapsed_ms),
                                    })
                                }
                                Ok(WireFrame::ScriptRpc(
                                    ScriptRpcMessage::CreatorRetiredNotice { reason, .. },
                                )) => {
                                    if self.try_activate_escrow_internal(item_id).is_ok() {
                                        return self.execute_escrow_local(item_id, action, payload);
                                    }
                                    self.transition_to_local_fallback(
                                        item_id,
                                        FallbackCause::CreatorRetired { reason },
                                    )?;
                                    self.execute_local_fallback(
                                        item_id,
                                        action,
                                        payload,
                                        Some(elapsed_ms),
                                    )
                                }
                                Ok(_) => {
                                    self.transition_to_local_fallback(
                                        item_id,
                                        FallbackCause::RemoteDisconnected {
                                            reason: "unexpected wire frame on script RPC channel"
                                                .to_string(),
                                        },
                                    )?;
                                    self.execute_local_fallback(
                                        item_id,
                                        action,
                                        payload,
                                        Some(elapsed_ms),
                                    )
                                }
                                Err(e) => {
                                    self.transition_to_local_fallback(
                                        item_id,
                                        FallbackCause::RemoteDisconnected {
                                            reason: e.to_string(),
                                        },
                                    )?;
                                    self.execute_local_fallback(
                                        item_id,
                                        action,
                                        payload,
                                        Some(elapsed_ms),
                                    )
                                }
                            }
                        }
                        Ok(Err(transport_err)) => {
                            self.transition_to_local_fallback(
                                item_id,
                                FallbackCause::RemoteDisconnected {
                                    reason: transport_err.to_string(),
                                },
                            )?;
                            self.execute_local_fallback(item_id, action, payload, None)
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
                            self.execute_local_fallback(item_id, action, payload, None)
                        }
                    }
                } else {
                    self.execute_local_fallback(item_id, action, payload, None)
                }
            }
            ExecutionMode::LocalFallback { .. } | ExecutionMode::Reconciling => {
                self.execute_local_fallback(item_id, action, payload, None)
            }
            ExecutionMode::EscrowArchived { .. } => {
                self.execute_escrow_local(item_id, action, payload)
            }
        }
    }

    /// Probes the remote creator endpoint if exponential backoff has elapsed,
    /// and reconciles local state cleanly if healthy.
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

    /// Triggered by the user clicking the "Reconnect" control on a degraded item's
    /// health badge. Immediately resets backoff and probes the remote endpoint.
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

    /// Handles session escalation (e.g., P2P -> SFU when crowd exceeds 30 avatars).
    /// Persists compact checkpoints for all active items into `LoroDoc` without
    /// resetting item state.
    pub fn on_session_escalation(
        &mut self,
        new_tier: NetworkTier,
    ) -> Result<Vec<u8>, RuntimeError> {
        self.network_tier = new_tier;
        self.persist_all_checkpoints(CheckpointReason::SessionEscalation)?;
        self.export_loro_snapshot()
    }

    /// Handles spatial cell handoffs by persisting compact checkpoints into `LoroDoc`
    /// tagged with the new cell ID so continuity is preserved across cell boundaries.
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
    /// (e.g., when the creator retires).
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

                    // Enter Reconciling and send local state checkpoint to remote node.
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

    fn execute_local_fallback(
        &mut self,
        item_id: &str,
        action: &str,
        payload: &[u8],
        rtt_ms: Option<u64>,
    ) -> Result<ActionResult, RuntimeError> {
        let mut combined_input = Vec::with_capacity(action.len() + 1 + payload.len());
        combined_input.extend_from_slice(action.as_bytes());
        combined_input.push(b':');
        combined_input.extend_from_slice(payload);

        let item = self
            .items
            .get_mut(item_id)
            .ok_or_else(|| RuntimeError::ItemNotFound(item_id.to_string()))?;

        let out = self.sandbox.execute_compiled(
            &item.compiled_fallback,
            &combined_input,
            &item.state_bytes,
        )?;

        item.state_bytes = out.new_state;
        item.state_version += 1;

        // Guard checkpoint allocation/hashing for 30 Hz fallback ticks
        // (policy guarantees 0 LoroDoc writes).
        if LoroCheckpointStore::should_checkpoint(CheckpointReason::HighFrequencyTick) {
            let cp = ItemCheckpoint::new(
                item_id,
                item.state_version,
                item.state_bytes.clone(),
                "local_fallback",
                item.active_cell_id.clone(),
                self.clock.now_ms(),
            );
            let _ = self
                .checkpoints
                .maybe_save_checkpoint(&cp, CheckpointReason::HighFrequencyTick)?;
        }

        Ok(ActionResult {
            item_id: item_id.to_string(),
            output: out.output,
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
