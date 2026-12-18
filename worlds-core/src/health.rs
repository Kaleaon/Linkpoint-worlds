//! Non-blocking plain-language UI status badge and blocked-action notice models
//! for interactive items.
//!
//! Merges the legacy `ItemHealthBadge` and `StatusBadge` models into one
//! serializable [`ItemStatusBadge`] suitable for both Godot (`linkpoint-gdext`)
//! and UniFFI (`linkpoint-uniffi`) viewer bindings, with zero internal
//! engineering jargon in user-facing copy.

use serde::{Deserialize, Serialize};

/// Cause that triggered local mode or offline archive execution.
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
    /// Returns plain-language cause text for the non-blocking status badge,
    /// without exposing internal latency thresholds or protocol jargon.
    pub fn cause_text(&self) -> String {
        match self {
            FallbackCause::RemoteTimeout { .. } => {
                "The item server took too long to respond. Basic movement and safe dismount still work, while purchases and progress are paused until reconnected."
                    .to_string()
            }
            FallbackCause::RttCeilingExceeded { .. } => {
                "The connection to the item server is slow right now. Controls are running locally to keep movement smooth."
                    .to_string()
            }
            FallbackCause::RemoteDisconnected { .. } => {
                "Lost connection to the item server. Basic movement and safe dismount still work, while purchases and progress are paused until reconnected."
                    .to_string()
            }
            FallbackCause::CreatorRetired { .. } => {
                "This item's creator retired its online service. You can keep using the saved local version."
                    .to_string()
            }
            FallbackCause::ManualFallback => {
                "This item is currently in local mode. Purchases and progress are paused until reconnected."
                    .to_string()
            }
        }
    }
}

/// Non-blocking UI badge severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeSeverity {
    Info,
    Warning,
    Recovery,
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

/// Category of commerce or progression action blocked while an item server is offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedActionKind {
    UnlockBoost,
    AuthorizeDrop,
    SpendCurrency,
}

/// Structured user-facing notice emitted whenever a commerce or progression
/// action is blocked because the item server is offline or unreachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedActionNotice {
    pub item_id: u64,
    pub origin_tick: u64,
    pub action_kind: BlockedActionKind,
    /// Short plain-language heading for the toast or inline notice.
    pub title: String,
    /// Plain-language explanation confirming the player was not charged.
    pub message: String,
    /// Whether the user can trigger an immediate manual retry.
    pub can_manual_retry: bool,
}

impl BlockedActionNotice {
    pub fn offline(item_id: u64, origin_tick: u64, action_kind: BlockedActionKind) -> Self {
        let (title, message) = match action_kind {
            BlockedActionKind::SpendCurrency => (
                "Purchase unavailable offline".to_string(),
                "Your purchase was not charged because the item server is offline. Retry once you're reconnected."
                    .to_string(),
            ),
            BlockedActionKind::UnlockBoost => (
                "Boost unavailable offline".to_string(),
                "Boost could not be activated and was not charged because the item server is offline. Retry once you're reconnected."
                    .to_string(),
            ),
            BlockedActionKind::AuthorizeDrop => (
                "Action unavailable offline".to_string(),
                "This item action could not be completed and was not charged because the item server is offline. Retry once you're reconnected."
                    .to_string(),
            ),
        };
        Self {
            item_id,
            origin_tick,
            action_kind,
            title,
            message,
            can_manual_retry: true,
        }
    }
}

/// Unified, serializable non-blocking plain-language status badge for an active
/// interactive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemStatusBadge {
    pub item_id: String,
    pub display_name: String,
    pub status: HealthStatus,
    pub severity: BadgeSeverity,
    /// `true` whenever the item is degraded, offline, reconnecting, or in archive mode.
    pub visible: bool,
    /// Short plain-language status title.
    pub title: String,
    /// Plain-language explanation of what works and what is paused.
    pub detail: String,
    /// Whether the viewer should present an active manual "Retry" button.
    pub can_manual_retry: bool,
    /// Optional countdown in milliseconds until the next automatic retry.
    pub next_retry_in_ms: Option<u64>,
    /// Optional structured retry action descriptor for viewer UI bindings.
    pub reconnect_action: Option<ReconnectAction>,
}

/// Compatibility alias for [`ItemStatusBadge`].
pub type ItemHealthBadge = ItemStatusBadge;

impl ItemStatusBadge {
    pub fn healthy(item_id: &str, display_name: &str) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Healthy,
            severity: BadgeSeverity::Info,
            visible: false,
            title: "Online".to_string(),
            detail: "Item is connected and all features are available.".to_string(),
            can_manual_retry: false,
            next_retry_in_ms: None,
            reconnect_action: None,
        }
    }

    pub fn slow_connection(item_id: &str, display_name: &str) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Degraded,
            severity: BadgeSeverity::Warning,
            visible: true,
            title: "Slow connection — using local controls".to_string(),
            detail: "The item server is responding slowly. Steering and basic controls stay responsive locally."
                .to_string(),
            can_manual_retry: false,
            next_retry_in_ms: None,
            reconnect_action: None,
        }
    }

    pub fn offline_local(item_id: &str, display_name: &str, next_retry_in_ms: Option<u64>) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Degraded,
            severity: BadgeSeverity::Recovery,
            visible: true,
            title: "Item server offline — local mode".to_string(),
            detail: "Basic movement and safe dismount still work. Purchases and progress are paused until reconnected."
                .to_string(),
            can_manual_retry: true,
            next_retry_in_ms,
            reconnect_action: Some(ReconnectAction {
                item_id: item_id.to_string(),
                label: "Retry".to_string(),
                enabled: true,
            }),
        }
    }

    pub fn degraded(
        item_id: &str,
        display_name: &str,
        cause: &FallbackCause,
        next_retry_in_ms: Option<u64>,
    ) -> Self {
        match cause {
            FallbackCause::RttCeilingExceeded { .. } => {
                let mut badge = Self::slow_connection(item_id, display_name);
                badge.next_retry_in_ms = next_retry_in_ms;
                badge.can_manual_retry = true;
                badge.reconnect_action = Some(ReconnectAction {
                    item_id: item_id.to_string(),
                    label: "Retry".to_string(),
                    enabled: true,
                });
                badge
            }
            FallbackCause::CreatorRetired { .. } => Self::escrow_local(item_id, display_name),
            _ => {
                let mut badge = Self::offline_local(item_id, display_name, next_retry_in_ms);
                badge.detail = cause.cause_text();
                badge
            }
        }
    }

    pub fn reconnecting(item_id: &str, display_name: &str) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::Reconciling,
            severity: BadgeSeverity::Info,
            visible: true,
            title: "Reconnecting to item server…".to_string(),
            detail: "Local controls stay active while reconnecting. Purchases and progress will resume automatically."
                .to_string(),
            can_manual_retry: false,
            next_retry_in_ms: Some(0),
            reconnect_action: Some(ReconnectAction {
                item_id: item_id.to_string(),
                label: "Reconnecting…".to_string(),
                enabled: false,
            }),
        }
    }

    pub fn escrow_local(item_id: &str, display_name: &str) -> Self {
        Self {
            item_id: item_id.to_string(),
            display_name: display_name.to_string(),
            status: HealthStatus::EscrowLocal,
            severity: BadgeSeverity::Info,
            visible: true,
            title: "Offline archive mode".to_string(),
            detail: "This item's creator retired its online service. You can keep using the saved local version."
                .to_string(),
            can_manual_retry: false,
            next_retry_in_ms: None,
            reconnect_action: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_no_internal_jargon(text: &str) {
        let lower = text.to_lowercase();
        for forbidden in [
            "rtt ceiling",
            "interactive budget",
            "did-verified",
            "archival escrow",
            "wasm",
            "ms)",
        ] {
            assert!(
                !lower.contains(forbidden),
                "badge copy should not contain internal jargon '{forbidden}': {text}"
            );
        }
    }

    #[test]
    fn badges_are_plain_language_and_serializable() {
        let badges = [
            ItemStatusBadge::healthy("item-1", "Hover Bike"),
            ItemStatusBadge::slow_connection("item-1", "Hover Bike"),
            ItemStatusBadge::offline_local("item-1", "Hover Bike", Some(1_000)),
            ItemStatusBadge::reconnecting("item-1", "Hover Bike"),
            ItemStatusBadge::escrow_local("item-1", "Hover Bike"),
        ];

        for badge in badges {
            assert_no_internal_jargon(&badge.title);
            assert_no_internal_jargon(&badge.detail);
            let json = serde_json::to_string(&badge).expect("serialize badge");
            let roundtrip: ItemStatusBadge =
                serde_json::from_str(&json).expect("deserialize badge");
            assert_eq!(roundtrip, badge);
        }

        let causes = [
            FallbackCause::RemoteTimeout {
                elapsed_ms: 500,
                threshold_ms: 500,
            },
            FallbackCause::RttCeilingExceeded {
                rtt_ms: 180,
                ceiling_ms: 33,
            },
            FallbackCause::RemoteDisconnected {
                reason: "reset".into(),
            },
            FallbackCause::CreatorRetired {
                reason: "retired".into(),
            },
            FallbackCause::ManualFallback,
        ];
        for cause in causes {
            assert_no_internal_jargon(&cause.cause_text());
        }
    }

    #[test]
    fn blocked_action_notice_confirms_no_charge_and_retry() {
        let notice = BlockedActionNotice::offline(42, 120, BlockedActionKind::SpendCurrency);
        assert!(notice.message.to_lowercase().contains("not charged"));
        assert!(notice.message.to_lowercase().contains("offline"));
        assert!(notice.can_manual_retry);
        let json = serde_json::to_string(&notice).expect("serialize notice");
        let roundtrip: BlockedActionNotice =
            serde_json::from_str(&json).expect("deserialize notice");
        assert_eq!(roundtrip, notice);
    }
}
