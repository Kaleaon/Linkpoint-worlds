//! Onboarding backup verification gate.
//!
//! Prompts players to complete recovery backup verification before their first
//! paid marketplace purchase or first creator asset upload, while allowing free
//! exploration and offline worlds without friction.

use crate::mnemonic::RecoveryPhrase;
use crate::vault::{EncryptedVault, VaultUnlockCredential};
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedAction {
    ExploreFreeWorld,
    PaidMarketplacePurchase,
    CreatorAssetUpload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationMethod {
    RecoveryPhraseChallenge,
    EncryptedVaultRoundTrip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupStatus {
    Unverified,
    Verified {
        verified_at: u64,
        method: VerificationMethod,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupGateError {
    BackupRequired {
        action: ProtectedAction,
        prompt: &'static str,
    },
    ChallengeAnswerMismatch {
        position_1_based: usize,
    },
    VaultVerificationFailed,
}

impl fmt::Display for BackupGateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupGateError::BackupRequired { prompt, .. } => write!(f, "{prompt}"),
            BackupGateError::ChallengeAnswerMismatch { position_1_based } => write!(
                f,
                "Word #{position_1_based} did not match your recovery phrase. Check your written backup at position {position_1_based} and try again."
            ),
            BackupGateError::VaultVerificationFailed => write!(
                f,
                "Could not verify encrypted vault backup. Re-enter your vault passphrase or passkey to confirm backup before continuing."
            ),
        }
    }
}

impl std::error::Error for BackupGateError {}

/// Tracks whether a player has verified their Root DID backup before high-stakes
/// marketplace or creator actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupGate {
    status: BackupStatus,
}

impl Default for BackupGate {
    fn default() -> Self {
        Self::new()
    }
}

impl BackupGate {
    pub fn new() -> Self {
        Self {
            status: BackupStatus::Unverified,
        }
    }

    pub fn status(&self) -> BackupStatus {
        self.status
    }

    pub fn is_verified(&self) -> bool {
        matches!(self.status, BackupStatus::Verified { .. })
    }

    /// Gate check before executing an action.
    pub fn check_action(&self, action: ProtectedAction) -> Result<(), BackupGateError> {
        match action {
            ProtectedAction::ExploreFreeWorld => Ok(()),
            ProtectedAction::PaidMarketplacePurchase if self.is_verified() => Ok(()),
            ProtectedAction::CreatorAssetUpload if self.is_verified() => Ok(()),
            ProtectedAction::PaidMarketplacePurchase => Err(BackupGateError::BackupRequired {
                action,
                prompt: "Back up and verify your recovery phrase or encrypted vault before your first paid marketplace purchase so your receipts can be restored if you lose this device.",
            }),
            ProtectedAction::CreatorAssetUpload => Err(BackupGateError::BackupRequired {
                action,
                prompt: "Back up and verify your recovery phrase or encrypted vault before your first creator asset upload so you can rotate signing keys without losing catalog provenance.",
            }),
        }
    }

    /// Verify backup by confirming 3 requested 1-based word positions from the
    /// player's 24-word recovery phrase.
    pub fn verify_with_phrase_challenge(
        &mut self,
        phrase: &RecoveryPhrase,
        answers: &[(usize, &str); 3],
        now: u64,
    ) -> Result<(), BackupGateError> {
        let words = phrase.words();
        for &(pos_1_based, answer) in answers {
            if pos_1_based == 0 || pos_1_based > 24 {
                return Err(BackupGateError::ChallengeAnswerMismatch {
                    position_1_based: pos_1_based,
                });
            }
            if words[pos_1_based - 1] != answer.trim().to_ascii_lowercase() {
                return Err(BackupGateError::ChallengeAnswerMismatch {
                    position_1_based: pos_1_based,
                });
            }
        }
        self.status = BackupStatus::Verified {
            verified_at: now,
            method: VerificationMethod::RecoveryPhraseChallenge,
        };
        Ok(())
    }

    /// Verify backup by performing a round-trip unlock of the exported encrypted vault.
    pub fn verify_with_vault_unlock(
        &mut self,
        vault: &EncryptedVault,
        credential: VaultUnlockCredential<'_>,
        now: u64,
    ) -> Result<(), BackupGateError> {
        vault
            .unlock(credential)
            .map_err(|_| BackupGateError::VaultVerificationFailed)?;
        self.status = BackupStatus::Verified {
            verified_at: now,
            method: VerificationMethod::EncryptedVaultRoundTrip,
        };
        Ok(())
    }
}
