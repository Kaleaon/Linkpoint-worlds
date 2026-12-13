//! Non-blocking UI health badge model for degraded interactive items.

use serde::{Deserialize, Serialize};

/// Cause that triggered local fallback or archival execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FallbackCause {
    RemoteTimeout { elapsed_ms: u64, threshold_ms: u64 },
    RttCeilingExceeded { rtt_ms: u64, ceiling_ms: u64 },
    RemoteDisconnected { reason: String },
    CreatorRetired { reason: String },
    ManualFallback,
}

impl FallbackCause {
    /// Returns clear, user-readable cause text for the non-blocking status badge.
    pub fn cause_text(&self) -> String {
        match self {
            FallbackCause::RemoteTimeout {
                elapsed_ms,
                threshold_ms,
            } => format!(
                "Creator node did not respond within {threshold_ms} ms (waited {elapsed_ms} ms); running signed local fallback."
            ),
            FallbackCause::RttCeilingExceeded { rtt_ms, ceiling_ms } => format!(
                "Remote latency ({rtt_ms} ms) exceeded the {ceiling_ms} ms interactive budget; switched to local controls."
            ),
            FallbackCause::RemoteDisconnected { reason } => format!(
                "Remote creator node disconnected ({reason}); running signed local fallback."
            ),
            FallbackCause::CreatorRetired { reason } => format!(
                "Creator retired remote service ({reason}); running verified archival local module."
            ),
            FallbackCause::ManualFallback => {
                "Local fallback mode enabled manually.".to_string()
            }
        }
    }
}

/// High-level health status rendered by viewer shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Reconciling,
    EscrowLocal,
}

/// Action descriptor exposed to viewer UI shells for manual reconnection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectAction {
    pub item_id: String,
    pub label: String,
    pub enabled: bool,
}

/// Non-blocking status badge for an active interactive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemHealthBadge {
    pub item_id: String,
    pub display_name: String,
    pub status: HealthStatus,
    /// `true` whenever the item is degraded, reconciling, or running in escrow mode.
    pub visible: bool,
    pub badge_label: String,
    pub cause_text: String,
    pub last_rtt_ms: Option<u64>,
    pub next_retry_in_ms: Option<u64>,
    pub reconnect_action: Option<ReconnectAction>,
}

impl ItemHealthBadge {
    pub fn healthy(
        item_id: &str,
        display_name: &str,
        last_rtt_ms: Option<u64>,
    ) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Healthy,
            visible: false,
            badge_label: "Remote Online".to_string(),
            cause_text: "Connected to remote creator runtime.".to_string(),
            last_rtt_ms,
            next_retry_in_ms: None,
            reconnect_action: None,
        }
    }

    pub fn degraded(
        item_id: &str,
        display_name: &str,
        cause: &FallbackCause,
        last_rtt_ms: Option<u64>,
        next_retry_in_ms: Option<u64>,
    ) -> Self {
        let badge_label = match cause {
            FallbackCause::RttCeilingExceeded { .. } => "High Latency · Local Mode",
            _ => "Local Fallback",
        };
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Degraded,
            visible: true,
            badge_label: badge_label.to_string(),
            cause_text: cause.cause_text(),
            last_rtt_ms,
            next_retry_in_ms,
            reconnect_action: Some(ReconnectAction {
                item_id: item_id.to_string(),
                label: "Reconnect".to_string(),
                enabled: true,
            }),
        }
    }

    pub fn reconciling(
        item_id: &str,
        display_name: &str,
        last_rtt_ms: Option<u64>,
    ) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Reconciling,
            visible: true,
            badge_label: "Reconciling…".to_string(),
            cause_text: "Remote node responded; reconciling local state before resuming remote execution.".to_string(),
            last_rtt_ms,
            next_retry_in_ms: None,
            reconnect_action: Some(ReconnectAction {
                item_id: item_id.to_string(),
                label: "Reconnecting…".to_string(),
                enabled: false,
            }),
        }
    }

    pub fn escrow_local(
        item_id: &str,
        display_name: &str,
        reason: &str,
    ) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::EscrowLocal,
            visible: true,
            badge_label: "Archived Local Mode".to_string(),
            cause_text: format!(
                "Running DID-verified archival escrow module locally ({reason})."
            ),
            last_rtt_ms: None,
            next_retry_in_ms: None,
            reconnect_action: None,
        }
    }
}
