//! Passkey PRF / OS cloud keychain DID backup and offline local recovery kit
//! (12-word recovery phrase + passphrase-encrypted `.lpkey.json` file).
//!
//! Security invariants:
//! - Unencrypted DID private keys / master seeds are never sent to any server.
//! - Passkey backups derive an AES-256-GCM key via HKDF-SHA256 from a 32-byte
//!   WebAuthn PRF secret (or OS cloud keychain secret) and bind the ciphertext
//!   to the DID via AEAD associated data (AAD).
//! - Every restore path cryptographically verifies the recovered DID before
//!   unlocking avatar, inventory, and purchase receipt state.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bip39::{Language, Mnemonic};
use hkdf::Hkdf;
use hmac::Hmac;
use pbkdf2::pbkdf2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroize;

use crate::identity::{
    DidIdentity, KeychainStore, MasterSeed, FEDERATED_KEYCHAIN_NAMESPACE,
};

const PASSKEY_HKDF_INFO: &[u8] = b"linkpoint-worlds:passkey-backup:v1";
pub const RECOVERY_KIT_FORMAT: &str = "linkpoint-recovery-kit-v1";
pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    EmptyPassphrase,
    InvalidPassphraseOrCorrupted,
    InvalidRecoveryPhrase,
    PasskeyUnlockFailed,
    DidMismatch,
    VerificationFailed,
    UnsupportedFormat,
    KeychainSaveFailed,
}

impl BackupError {
    pub fn plain_language_message(&self) -> &'static str {
        match self {
            BackupError::EmptyPassphrase => {
                "Please choose a passphrase to protect your recovery file."
            }
            BackupError::InvalidPassphraseOrCorrupted => {
                "That passphrase didn't unlock this recovery file. Check your passphrase and try again."
            }
            BackupError::InvalidRecoveryPhrase => {
                "Those 12 recovery words don't match a valid recovery phrase. Check for typos and try again."
            }
            BackupError::PasskeyUnlockFailed => {
                "We couldn't unlock your passkey backup. Try your passkey again or use your local recovery kit."
            }
            BackupError::DidMismatch | BackupError::VerificationFailed => {
                "The recovered identity could not be verified. Please try a different backup."
            }
            BackupError::UnsupportedFormat => {
                "This recovery file format isn't supported by this version of Linkpoint Worlds."
            }
            BackupError::KeychainSaveFailed => {
                "Your identity was verified, but we couldn't save it to this device's secure storage."
            }
        }
    }
}

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.plain_language_message())
    }
}

impl std::error::Error for BackupError {}

/// Encrypted backup envelope produced using a WebAuthn passkey PRF secret
/// or OS cloud keychain secret. Safe to sync across devices via OS cloud storage
/// without exposing the plaintext DID private key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyBackupEnvelope {
    pub version: u8,
    pub did: String,
    pub credential_id: String,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub created_at: u64,
}

/// Offline passphrase-encrypted recovery kit file (`.lpkey.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryKitFile {
    pub format: String,
    pub did: String,
    pub kdf: String,
    pub iterations: u32,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub created_at: u64,
}

/// Player profile, avatar, inventory, and purchase receipt state unlocked only
/// after the restored DID is cryptographically verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerAssetState {
    pub owner_did: String,
    pub display_name: String,
    pub avatar_asset_hash: String,
    pub inventory_items: Vec<String>,
    pub purchase_receipts: Vec<String>,
}

/// Result of a verified identity restore.
#[derive(Debug, Clone)]
pub struct VerifiedRestore {
    pub identity: DidIdentity,
    pub proof_verified: bool,
    pub restored_state: Option<PlayerAssetState>,
}

/// Encrypts the player's DID root seed with a 32-byte WebAuthn passkey PRF secret
/// (or OS cloud keychain secret).
pub fn encrypt_with_passkey_prf(
    identity: &DidIdentity,
    prf_secret: &[u8; 32],
    credential_id: impl Into<String>,
    now_unix: u64,
) -> Result<PasskeyBackupEnvelope, BackupError> {
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce_bytes);

    let hk = Hkdf::<Sha256>::new(Some(&salt), prf_secret);
    let mut key_bytes = [0u8; 32];
    hk.expand(PASSKEY_HKDF_INFO, &mut key_bytes)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    let cipher =
        Aes256Gcm::new_from_slice(&key_bytes).map_err(|_| BackupError::PasskeyUnlockFailed)?;
    key_bytes.zeroize();

    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: identity.master_seed().as_bytes(),
                aad: identity.did().as_bytes(),
            },
        )
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    Ok(PasskeyBackupEnvelope {
        version: 1,
        did: identity.did().to_string(),
        credential_id: credential_id.into(),
        salt_b64: URL_SAFE_NO_PAD.encode(salt),
        nonce_b64: URL_SAFE_NO_PAD.encode(nonce_bytes),
        ciphertext_b64: URL_SAFE_NO_PAD.encode(ciphertext),
        created_at: now_unix,
    })
}

/// Decrypts a `PasskeyBackupEnvelope` using the 32-byte WebAuthn passkey PRF secret
/// and verifies both DID match and Ed25519 signature ownership.
pub fn decrypt_with_passkey_prf(
    envelope: &PasskeyBackupEnvelope,
    prf_secret: &[u8; 32],
) -> Result<DidIdentity, BackupError> {
    if envelope.version != 1 {
        return Err(BackupError::UnsupportedFormat);
    }
    let salt = URL_SAFE_NO_PAD
        .decode(&envelope.salt_b64)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;
    let nonce_bytes = URL_SAFE_NO_PAD
        .decode(&envelope.nonce_b64)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;
    let ciphertext = URL_SAFE_NO_PAD
        .decode(&envelope.ciphertext_b64)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;
    if nonce_bytes.len() != 12 {
        return Err(BackupError::PasskeyUnlockFailed);
    }

    let hk = Hkdf::<Sha256>::new(Some(&salt), prf_secret);
    let mut key_bytes = [0u8; 32];
    hk.expand(PASSKEY_HKDF_INFO, &mut key_bytes)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    let cipher =
        Aes256Gcm::new_from_slice(&key_bytes).map_err(|_| BackupError::PasskeyUnlockFailed)?;
    key_bytes.zeroize();

    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad: envelope.did.as_bytes(),
            },
        )
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    let seed_bytes: [u8; 16] = plaintext
        .try_into()
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;
    let identity = DidIdentity::from_seed(MasterSeed::from_bytes(seed_bytes));
    if identity.did() != envelope.did {
        return Err(BackupError::DidMismatch);
    }
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok(identity)
}

/// Exports the player's DID root seed as a standard 12-word BIP-39 recovery phrase.
pub fn export_recovery_phrase(identity: &DidIdentity) -> Result<String, BackupError> {
    let mnemonic = Mnemonic::from_entropy_in(Language::English, identity.master_seed().as_bytes())
        .map_err(|_| BackupError::InvalidRecoveryPhrase)?;
    Ok(mnemonic.to_string())
}

/// Restores and verifies the exact `DidIdentity` from a 12-word recovery phrase.
pub fn restore_from_recovery_phrase(phrase: &str) -> Result<DidIdentity, BackupError> {
    let normalized = phrase
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let mnemonic = Mnemonic::parse_in_normalized(Language::English, &normalized)
        .map_err(|_| BackupError::InvalidRecoveryPhrase)?;
    let entropy = mnemonic.to_entropy();
    let seed_bytes: [u8; 16] = entropy
        .try_into()
        .map_err(|_| BackupError::InvalidRecoveryPhrase)?;
    let identity = DidIdentity::from_seed(MasterSeed::from_bytes(seed_bytes));
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok(identity)
}

/// Exports a passphrase-encrypted `.lpkey.json` recovery kit file.
pub fn export_recovery_kit_file(
    identity: &DidIdentity,
    passphrase: &str,
    now_unix: u64,
) -> Result<RecoveryKitFile, BackupError> {
    export_recovery_kit_file_with_iterations(
        identity,
        passphrase,
        DEFAULT_PBKDF2_ITERATIONS,
        now_unix,
    )
}

/// Exports a passphrase-encrypted `.lpkey.json` recovery kit file with custom PBKDF2 iterations.
pub fn export_recovery_kit_file_with_iterations(
    identity: &DidIdentity,
    passphrase: &str,
    iterations: u32,
    now_unix: u64,
) -> Result<RecoveryKitFile, BackupError> {
    if passphrase.trim().is_empty() {
        return Err(BackupError::EmptyPassphrase);
    }
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce_bytes);

    let mut key_bytes = [0u8; 32];
    pbkdf2::<Hmac<Sha256>>(passphrase.as_bytes(), &salt, iterations, &mut key_bytes)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;

    let cipher = Aes256Gcm::new_from_slice(&key_bytes)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    key_bytes.zeroize();

    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: identity.master_seed().as_bytes(),
                aad: identity.did().as_bytes(),
            },
        )
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;

    Ok(RecoveryKitFile {
        format: RECOVERY_KIT_FORMAT.to_string(),
        did: identity.did().to_string(),
        kdf: "pbkdf2-sha256".to_string(),
        iterations,
        salt_b64: URL_SAFE_NO_PAD.encode(salt),
        nonce_b64: URL_SAFE_NO_PAD.encode(nonce_bytes),
        ciphertext_b64: URL_SAFE_NO_PAD.encode(ciphertext),
        created_at: now_unix,
    })
}

/// Decrypts and verifies a `.lpkey.json` recovery kit file using the user's passphrase.
pub fn restore_from_recovery_kit_file(
    kit: &RecoveryKitFile,
    passphrase: &str,
) -> Result<DidIdentity, BackupError> {
    if kit.format != RECOVERY_KIT_FORMAT || kit.kdf != "pbkdf2-sha256" {
        return Err(BackupError::UnsupportedFormat);
    }
    if passphrase.trim().is_empty() {
        return Err(BackupError::EmptyPassphrase);
    }
    let salt = URL_SAFE_NO_PAD
        .decode(&kit.salt_b64)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    let nonce_bytes = URL_SAFE_NO_PAD
        .decode(&kit.nonce_b64)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    let ciphertext = URL_SAFE_NO_PAD
        .decode(&kit.ciphertext_b64)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    if nonce_bytes.len() != 12 {
        return Err(BackupError::InvalidPassphraseOrCorrupted);
    }

    let mut key_bytes = [0u8; 32];
    pbkdf2::<Hmac<Sha256>>(passphrase.as_bytes(), &salt, kit.iterations, &mut key_bytes)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;

    let cipher = Aes256Gcm::new_from_slice(&key_bytes)
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    key_bytes.zeroize();

    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad: kit.did.as_bytes(),
            },
        )
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;

    let seed_bytes: [u8; 16] = plaintext
        .try_into()
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    let identity = DidIdentity::from_seed(MasterSeed::from_bytes(seed_bytes));
    if identity.did() != kit.did {
        return Err(BackupError::DidMismatch);
    }
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok(identity)
}

/// Verifies a restored DID, persists it into the device's segregated federated
/// keychain, and unlocks matching avatar, inventory, and purchase receipt state.
pub fn commit_verified_restore<F>(
    identity: DidIdentity,
    keychain: &dyn KeychainStore,
    load_state_for_did: F,
) -> Result<VerifiedRestore, BackupError>
where
    F: FnOnce(&str) -> Option<PlayerAssetState>,
{
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    keychain
        .store_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE, identity.master_seed())
        .map_err(|_| BackupError::KeychainSaveFailed)?;

    let restored_state = load_state_for_did(identity.did())
        .filter(|state| state.owner_did == identity.did());

    Ok(VerifiedRestore {
        identity,
        proof_verified: true,
        restored_state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::MemoryKeychain;

    #[test]
    fn passkey_backup_wipe_and_restore_exact_did() {
        let original = DidIdentity::generate();
        let prf_secret = [0xABu8; 32];

        let envelope =
            encrypt_with_passkey_prf(&original, &prf_secret, "cred-passkey-1", 1_700_000_000)
                .unwrap();

        // Wrong PRF secret fails cleanly
        let wrong_secret = [0xCDu8; 32];
        assert_eq!(
            decrypt_with_passkey_prf(&envelope, &wrong_secret).unwrap_err(),
            BackupError::PasskeyUnlockFailed
        );

        // Correct PRF secret restores exact same DID and keypair
        let restored = decrypt_with_passkey_prf(&envelope, &prf_secret).unwrap();
        assert_eq!(original.did(), restored.did());
        assert_eq!(original.public_key_bytes(), restored.public_key_bytes());
    }

    #[test]
    fn twelve_word_recovery_phrase_roundtrip() {
        let original = DidIdentity::generate();
        let phrase = export_recovery_phrase(&original).unwrap();
        assert_eq!(phrase.split_whitespace().count(), 12);

        let restored = restore_from_recovery_phrase(&phrase).unwrap();
        assert_eq!(original.did(), restored.did());
        assert_eq!(original.public_key_bytes(), restored.public_key_bytes());

        // Typo fails checksum
        let bad_phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon zoo";
        assert_eq!(
            restore_from_recovery_phrase(bad_phrase).unwrap_err(),
            BackupError::InvalidRecoveryPhrase
        );
    }

    #[test]
    fn recovery_kit_file_roundtrip_and_verified_state_unlock() {
        let original = DidIdentity::generate();
        let kit = export_recovery_kit_file_with_iterations(
            &original,
            "correct horse battery staple",
            1_000,
            1_700_000_000,
        )
        .unwrap();

        assert_eq!(
            restore_from_recovery_kit_file(&kit, "wrong passphrase").unwrap_err(),
            BackupError::InvalidPassphraseOrCorrupted
        );

        let restored_id =
            restore_from_recovery_kit_file(&kit, "correct horse battery staple").unwrap();
        assert_eq!(restored_id.did(), original.did());

        let clean_keychain = MemoryKeychain::new();
        let expected_did = original.did().to_string();
        let verified = commit_verified_restore(restored_id, &clean_keychain, |did| {
            Some(PlayerAssetState {
                owner_did: did.to_string(),
                display_name: "Explorer".into(),
                avatar_asset_hash: "blake3:avatar_01".into(),
                inventory_items: vec!["Lantern".into(), "Glider".into()],
                purchase_receipts: vec!["receipt_creator_signed_001".into()],
            })
        })
        .unwrap();

        assert!(verified.proof_verified);
        assert_eq!(verified.identity.did(), expected_did);
        let state = verified.restored_state.unwrap();
        assert_eq!(state.inventory_items.len(), 2);
        assert_eq!(state.purchase_receipts.len(), 1);
    }
}
