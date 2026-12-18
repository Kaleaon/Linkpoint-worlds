//! Compact, safe state checkpointing inside `LoroDoc` item metadata.
//!
//! Enforces the architectural invariant that high-frequency 30 Hz script ticks
//! are NEVER written to `LoroDoc`; only compact, safe checkpoints on explicit
//! lifecycle transitions (mode switch, P2P-to-SFU escalation, spatial cell
//! handoff, reconciliation, or throttled safe milestones) are persisted.

use loro::{ExportMode, LoroDoc, LoroValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

const SCENE_ROOT: &str = "scene";
const CHECKPOINT_KEY: &str = "script_checkpoint";

/// Reason a checkpoint write is being requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointReason {
    /// High-frequency interactive tick — ALWAYS rejected from `LoroDoc`.
    HighFrequencyTick,
    /// Transition between remote, fallback, or escrow execution modes.
    ModeTransition,
    /// Session escalation (e.g., P2P -> SFU when crowd exceeds 30 avatars).
    SessionEscalation,
    /// Spatial cell handoff across world regions/cells.
    SpatialCellHandoff,
    /// Clean state reconciliation after remote creator node recovers.
    ReconciliationCommit,
    /// Explicit safe milestone (throttled by `min_milestone_interval_ms`).
    SafeMilestone,
}

/// Admission policy for `LoroDoc` item checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointPolicy {
    /// Maximum serialized state payload size stored in `LoroDoc` metadata.
    pub max_checkpoint_bytes: usize,
    /// Minimum interval between throttled `SafeMilestone` writes per item.
    pub min_milestone_interval_ms: u64,
}

impl Default for CheckpointPolicy {
    fn default() -> Self {
        Self {
            max_checkpoint_bytes: 4096,
            min_milestone_interval_ms: 2_000,
        }
    }
}

/// Compact item script checkpoint persisted in `LoroDoc` under `scene/<item_id>/script_checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemCheckpoint {
    pub item_id: String,
    pub state_version: u64,
    pub state_bytes: Vec<u8>,
    pub blake3_hash: [u8; 32],
    pub mode_label: String,
    pub cell_id: Option<String>,
    pub updated_at_ms: u64,
}

impl ItemCheckpoint {
    pub fn new(
        item_id: impl Into<String>,
        state_version: u64,
        state_bytes: Vec<u8>,
        mode_label: impl Into<String>,
        cell_id: Option<String>,
        updated_at_ms: u64,
    ) -> Self {
        let blake3_hash = *blake3::hash(&state_bytes).as_bytes();
        Self {
            item_id: item_id.into(),
            state_version,
            state_bytes,
            blake3_hash,
            mode_label: mode_label.into(),
            cell_id,
            updated_at_ms,
        }
    }
}

/// Errors returned while persisting or loading checkpoints from `LoroDoc`.
#[derive(Debug, Error)]
pub enum CheckpointError {
    #[error("checkpoint payload of {actual} bytes exceeds cap of {max} bytes")]
    PayloadTooLarge { actual: usize, max: usize },
    #[error("Loro CRDT operation failed: {0}")]
    Loro(String),
    #[error("checkpoint serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("stored checkpoint integrity hash mismatch for item '{0}'")]
    IntegrityMismatch(String),
}

/// Wrapper around `loro::LoroDoc` managing compact item script checkpoints.
pub struct LoroCheckpointStore {
    doc: LoroDoc,
    policy: CheckpointPolicy,
    last_milestone_write_ms: HashMap<String, u64>,
    total_writes: u64,
}

impl LoroCheckpointStore {
    pub fn new(policy: CheckpointPolicy) -> Self {
        Self {
            doc: LoroDoc::new(),
            policy,
            last_milestone_write_ms: HashMap::new(),
            total_writes: 0,
        }
    }

    /// Creates a store initialized from an exported `LoroDoc` snapshot (e.g., after
    /// P2P-to-SFU escalation or spatial cell handoff).
    pub fn from_snapshot(
        snapshot: &[u8],
        policy: CheckpointPolicy,
    ) -> Result<Self, CheckpointError> {
        let doc = LoroDoc::new();
        doc.import(snapshot)
            .map_err(|e| CheckpointError::Loro(e.to_string()))?;
        Ok(Self {
            doc,
            policy,
            last_milestone_write_ms: HashMap::new(),
            total_writes: 0,
        })
    }

    /// Exports the full `LoroDoc` snapshot for sync across SFU/cell handoffs.
    pub fn export_snapshot(&self) -> Result<Vec<u8>, CheckpointError> {
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|e| CheckpointError::Loro(e.to_string()))
    }

    /// Imports a `LoroDoc` update or snapshot received over `MSG_CRDT_DIFF`.
    pub fn import_bytes(&mut self, bytes: &[u8]) -> Result<(), CheckpointError> {
        self.doc
            .import(bytes)
            .map_err(|e| CheckpointError::Loro(e.to_string()))?;
        Ok(())
    }

    /// Total number of checkpoint writes actually committed to `LoroDoc`.
    pub fn total_writes(&self) -> u64 {
        self.total_writes
    }

    /// Returns `true` if a checkpoint for `reason` is eligible to be persisted
    /// into `LoroDoc`, or `false` if policy always suppresses it.
    pub fn should_checkpoint(reason: CheckpointReason) -> bool {
        reason != CheckpointReason::HighFrequencyTick
    }

    /// Attempts to persist a compact checkpoint into `LoroDoc` item metadata.
    ///
    /// Returns `Ok(true)` if written, or `Ok(false)` if suppressed by policy
    /// (for example, `HighFrequencyTick` is ALWAYS suppressed so 30 Hz script
    /// ticks never pollute `LoroDoc`).
    pub fn maybe_save_checkpoint(
        &mut self,
        checkpoint: &ItemCheckpoint,
        reason: CheckpointReason,
    ) -> Result<bool, CheckpointError> {
        // Hard guardrail: NEVER write 30 Hz ticks into LoroDoc.
        if !Self::should_checkpoint(reason) {
            return Ok(false);
        }

        if checkpoint.state_bytes.len() > self.policy.max_checkpoint_bytes {
            return Err(CheckpointError::PayloadTooLarge {
                actual: checkpoint.state_bytes.len(),
                max: self.policy.max_checkpoint_bytes,
            });
        }

        if reason == CheckpointReason::SafeMilestone {
            if let Some(&last_ms) = self.last_milestone_write_ms.get(&checkpoint.item_id) {
                if checkpoint.updated_at_ms.saturating_sub(last_ms)
                    < self.policy.min_milestone_interval_ms
                {
                    return Ok(false);
                }
            }
            self.last_milestone_write_ms
                .insert(checkpoint.item_id.clone(), checkpoint.updated_at_ms);
        }

        let encoded = serde_json::to_vec(checkpoint)?;
        let scene = self.doc.get_map(SCENE_ROOT);
        let item_map = scene
            .ensure_mergeable_map(&checkpoint.item_id)
            .map_err(|e| CheckpointError::Loro(e.to_string()))?;
        item_map
            .insert(CHECKPOINT_KEY, encoded)
            .map_err(|e| CheckpointError::Loro(e.to_string()))?;
        self.doc.commit();
        self.total_writes += 1;
        Ok(true)
    }

    /// Reads and integrity-checks the last checkpoint for `item_id` from `LoroDoc`.
    pub fn load_checkpoint(
        &self,
        item_id: &str,
    ) -> Result<Option<ItemCheckpoint>, CheckpointError> {
        let scene = self.doc.get_map(SCENE_ROOT);
        let Some(item_container) = scene.get(item_id) else {
            return Ok(None);
        };
        let Some(item_map) = item_container
            .into_container()
            .ok()
            .and_then(|c| c.into_map().ok())
        else {
            return Ok(None);
        };
        let Some(raw) = item_map.get(CHECKPOINT_KEY) else {
            return Ok(None);
        };
        let bytes = match raw.into_value() {
            Ok(LoroValue::Binary(b)) => b.to_vec(),
            _ => return Ok(None),
        };
        let checkpoint: ItemCheckpoint = serde_json::from_slice(&bytes)?;
        let computed = *blake3::hash(&checkpoint.state_bytes).as_bytes();
        if computed != checkpoint.blake3_hash {
            return Err(CheckpointError::IntegrityMismatch(item_id.to_string()));
        }
        Ok(Some(checkpoint))
    }
}
