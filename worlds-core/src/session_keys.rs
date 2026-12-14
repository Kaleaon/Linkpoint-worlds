//! Short-lived session key manager for Encrypted Streaming.
//!
//! Renews decryption keys proactively at **75% of key lifetime** so active
//! encrypted assets continue rendering without visible flicker. If the key
//! server is unreachable, retries with exponential backoff and surfaces
//! plain-language recovery messaging with a manual retry action.

/// A short-lived symmetric decryption key tied to the viewer session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionKey {
    pub key_id: String,
    pub secret: [u8; 32],
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

impl SessionKey {
    /// Total key lifetime in milliseconds.
    pub fn lifetime_ms(&self) -> u64 {
        self.expires_at_ms.saturating_sub(self.issued_at_ms)
    }

    /// Timestamp at which proactive renewal begins (75% of lifetime).
    pub fn renewal_at_ms(&self) -> u64 {
        let lifetime = self.lifetime_ms();
        self.issued_at_ms
            .saturating_add((lifetime.saturating_mul(3)) / 4)
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    pub fn needs_proactive_renewal(&self, now_ms: u64) -> bool {
        now_ms >= self.renewal_at_ms()
    }
}

/// Lifecycle state of the session key manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyManagerState {
    /// Active key is valid and below 75% of its lifetime.
    Valid,
    /// Active key is in `[75%, 100%)` of its lifetime; background renewal is in progress.
    RenewingInBackground,
    /// Renewal failed while current key is still usable; retrying with backoff.
    RenewalRetrying,
    /// Key expired before renewal succeeded; user sees clear recovery banner + manual retry.
    ExpiredAwaitingRetry,
}

/// Plain-language recovery message shown when key renewal fails or expires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRecoveryNotice {
    pub title: String,
    pub detail: String,
    pub can_manual_retry: bool,
    pub next_retry_in_ms: Option<u64>,
    pub key_expired: bool,
}

/// Action returned by [`SessionKeyManager::tick`] telling the runtime whether
/// to issue a background renewal request to the key server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPollAction {
    None,
    RequestRenewal,
}

/// Configuration for session key renewal retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRetryPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for KeyRetryPolicy {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 500,
            max_backoff_ms: 30_000,
        }
    }
}

/// Manages short-lived decryption keys with 75%-lifetime proactive renewal.
#[derive(Clone, Debug)]
pub struct SessionKeyManager {
    current: SessionKey,
    state: KeyManagerState,
    retry_policy: KeyRetryPolicy,
    failed_attempts: u32,
    next_retry_at_ms: Option<u64>,
    last_error: Option<String>,
}

impl SessionKeyManager {
    pub fn new(initial_key: SessionKey, retry_policy: KeyRetryPolicy) -> Self {
        Self {
            current: initial_key,
            state: KeyManagerState::Valid,
            retry_policy,
            failed_attempts: 0,
            next_retry_at_ms: None,
            last_error: None,
        }
    }

    pub fn state(&self) -> KeyManagerState {
        self.state
    }

    pub fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Returns the active usable key if not yet expired, enabling zero-flicker
    /// rendering while background renewal is in flight.
    pub fn active_key(&self, now_ms: u64) -> Option<&SessionKey> {
        if self.current.is_expired(now_ms) {
            None
        } else {
            Some(&self.current)
        }
    }

    /// Advances the key lifecycle clock at `now_ms`.
    /// Triggers `KeyPollAction::RequestRenewal` at 75% of key lifetime or when
    /// a scheduled retry backoff elapses.
    pub fn tick(&mut self, now_ms: u64) -> KeyPollAction {
        let expired = self.current.is_expired(now_ms);
        if expired && self.state != KeyManagerState::ExpiredAwaitingRetry {
            self.state = KeyManagerState::ExpiredAwaitingRetry;
        }

        match self.state {
            KeyManagerState::Valid => {
                if self.current.needs_proactive_renewal(now_ms) {
                    self.state = KeyManagerState::RenewingInBackground;
                    return KeyPollAction::RequestRenewal;
                }
                KeyPollAction::None
            }
            KeyManagerState::RenewingInBackground => KeyPollAction::None,
            KeyManagerState::RenewalRetrying | KeyManagerState::ExpiredAwaitingRetry => {
                if let Some(due_ms) = self.next_retry_at_ms {
                    if now_ms >= due_ms {
                        self.next_retry_at_ms = None;
                        if !expired {
                            self.state = KeyManagerState::RenewingInBackground;
                        }
                        return KeyPollAction::RequestRenewal;
                    }
                }
                KeyPollAction::None
            }
        }
    }

    /// Installs a freshly issued key seamlessly without interrupting rendering.
    pub fn on_renewal_succeeded(&mut self, new_key: SessionKey) {
        self.current = new_key;
        self.state = KeyManagerState::Valid;
        self.failed_attempts = 0;
        self.next_retry_at_ms = None;
        self.last_error = None;
    }

    /// Records a failed renewal attempt and schedules exponential backoff.
    pub fn on_renewal_failed(&mut self, now_ms: u64, reason: impl Into<String>) {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        self.last_error = Some(reason.into());
        let shift = self.failed_attempts.saturating_sub(1).min(16);
        let backoff = self
            .retry_policy
            .initial_backoff_ms
            .saturating_mul(1u64 << shift)
            .min(self.retry_policy.max_backoff_ms);
        self.next_retry_at_ms = Some(now_ms.saturating_add(backoff));

        if self.current.is_expired(now_ms) {
            self.state = KeyManagerState::ExpiredAwaitingRetry;
        } else {
            self.state = KeyManagerState::RenewalRetrying;
        }
    }

    /// User-triggered manual retry action from the recovery banner.
    pub fn trigger_manual_retry(&mut self, now_ms: u64) -> KeyPollAction {
        self.next_retry_at_ms = None;
        if !self.current.is_expired(now_ms) {
            self.state = KeyManagerState::RenewingInBackground;
        }
        KeyPollAction::RequestRenewal
    }

    /// Returns a plain-language recovery notice when renewal is failing or
    /// the key has expired; `None` during normal valid or silent background
    /// renewal so there is zero visual flicker.
    pub fn recovery_notice(&self, now_ms: u64) -> Option<KeyRecoveryNotice> {
        let expired = self.current.is_expired(now_ms);
        match self.state {
            KeyManagerState::Valid | KeyManagerState::RenewingInBackground if !expired => None,
            KeyManagerState::RenewalRetrying => Some(KeyRecoveryNotice {
                title: "Refreshing asset decryption key…".to_string(),
                detail: format!(
                    "Key server unreachable ({}). Current items stay visible while retrying.",
                    self.last_error.as_deref().unwrap_or("network error")
                ),
                can_manual_retry: true,
                next_retry_in_ms: self.next_retry_at_ms.map(|d| d.saturating_sub(now_ms)),
                key_expired: false,
            }),
            _ => Some(KeyRecoveryNotice {
                title: "Asset key expired — key server unreachable".to_string(),
                detail: format!(
                    "Unable to renew decryption key ({}). Retry to restore encrypted items.",
                    self.last_error.as_deref().unwrap_or("key server offline")
                ),
                can_manual_retry: true,
                next_retry_in_ms: self.next_retry_at_ms.map(|d| d.saturating_sub(now_ms)),
                key_expired: true,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str, issued: u64, expires: u64, fill: u8) -> SessionKey {
        SessionKey {
            key_id: id.to_string(),
            secret: [fill; 32],
            issued_at_ms: issued,
            expires_at_ms: expires,
        }
    }

    #[test]
    fn renews_proactively_at_75_percent_without_flicker() {
        let mut mgr = SessionKeyManager::new(key("k1", 0, 10_000, 1), KeyRetryPolicy::default());
        assert_eq!(mgr.tick(7_499), KeyPollAction::None);
        assert_eq!(mgr.state(), KeyManagerState::Valid);

        // Exactly at 75% (7500 ms), background renewal triggers while k1 remains usable.
        assert_eq!(mgr.tick(7_500), KeyPollAction::RequestRenewal);
        assert_eq!(mgr.state(), KeyManagerState::RenewingInBackground);
        assert!(mgr.active_key(7_500).is_some());
        assert!(mgr.recovery_notice(7_500).is_none());

        // Renewal completes before expiry -> seamless swap.
        mgr.on_renewal_succeeded(key("k2", 7_600, 17_600, 2));
        assert_eq!(mgr.state(), KeyManagerState::Valid);
        assert_eq!(mgr.active_key(7_600).unwrap().key_id, "k2");
    }

    #[test]
    fn failed_renewal_and_expiry_surface_retry_action() {
        let mut mgr = SessionKeyManager::new(key("k1", 0, 1_000, 1), KeyRetryPolicy::default());
        assert_eq!(mgr.tick(750), KeyPollAction::RequestRenewal);
        mgr.on_renewal_failed(760, "503 unavailable");
        assert_eq!(mgr.state(), KeyManagerState::RenewalRetrying);
        assert!(mgr.recovery_notice(760).unwrap().can_manual_retry);

        // Pass expiry while key server stays down.
        let _ = mgr.tick(1_050);
        assert_eq!(mgr.state(), KeyManagerState::ExpiredAwaitingRetry);
        assert!(mgr.active_key(1_050).is_none());
        let notice = mgr.recovery_notice(1_050).unwrap();
        assert!(notice.key_expired);
        assert!(notice.can_manual_retry);

        // Manual retry triggers immediate request.
        assert_eq!(
            mgr.trigger_manual_retry(1_100),
            KeyPollAction::RequestRenewal
        );
    }
}
