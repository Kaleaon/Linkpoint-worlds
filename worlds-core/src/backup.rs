//! Canonical D19 identity backup & recovery adapters backed by `worlds-identity`
//! (24-word BIP-39 recovery phrases, `lpvault/v1` Argon2id / Passkey PRF +
//! XChaCha20-Poly1305 vaults, `KeyStateLog`, and `BackupGate`), plus a read-only
//! legacy importer for pre-D19 `.lpkey.json` (`linkpoint-recovery-kit-v1`) files.
//!
//! Security invariants:
//! - Plaintext private keys, 24-word recovery phrases, and passphrases never
//!   leave the client or touch Second Life credential storage (`cache/sl/`).
//! - New backups are ALWAYS written as canonical D19 24-word BIP-39 phrases or
//!   `lpvault/v1` encrypted vaults. Legacy `.lpkey.json` files are accepted only
//!   in read-only migration mode and never written.
//! - Every restore path cryptographically verifies the recovered DID via a fresh
//!   Ed25519 challenge-response before unlocking avatar, inventory, and receipt state.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::Hmac;
use pbkdf2::pbkdf2;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroize;

pub use worlds_identity::backup_gate::{
    BackupGate, BackupGateError, BackupStatus, ProtectedAction, VerificationMethod,
};
pub use worlds_identity::crypto::argon2id::Argon2idParams;
pub use worlds_identity::key_log::{
    CreatorKeyGrant, DeviceGrant, DevicePlatform, KeyLogError, KeyStateEvent, KeyStateLog,
    RevocationReason,
};
pub use worlds_identity::mnemonic::{MnemonicError, RecoveryPhrase, Wordlist};
pub use worlds_identity::vault::{
    AvatarProfile, EncryptedVault, SocialContact, StoredReceipt, VaultError, VaultKdf,
    VaultPayload, VaultUnlockCredential,
};

use crate::identity::{
    derive_legacy_ed25519_root_seed, DidIdentity, KeychainStore, MasterSeed,
    FEDERATED_KEYCHAIN_NAMESPACE,
};

/// Canonical D19 vault format identifier (`lpvault/v1`).
pub const VAULT_FORMAT: &str = "lpvault/v1";
/// Deprecated pre-D19 `.lpkey.json` header, accepted strictly in read-only migration mode.
pub const LEGACY_RECOVERY_KIT_FORMAT: &str = "linkpoint-recovery-kit-v1";
/// Backwards-compatible alias for [`LEGACY_RECOVERY_KIT_FORMAT`].
pub const RECOVERY_KIT_FORMAT: &str = LEGACY_RECOVERY_KIT_FORMAT;
/// Plain-language warning emitted when importing a deprecated `.lpkey.json` file.
pub const LEGACY_MIGRATION_WARNING: &str = "This .lpkey.json recovery file uses a deprecated format (linkpoint-recovery-kit-v1). Your identity was imported in read-only migration mode. Please seal a new lpvault/v1 backup immediately so your identity can be restored across all Linkpoint Worlds clients.";

const DEFAULT_PASSKEY_RP_ID: &str = "worlds.linkpoint.app";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    EmptyPassphrase,
    InvalidPassphraseOrCorrupted,
    InvalidRecoveryPhrase,
    RecoveryPhraseUnavailable,
    PasskeyUnlockFailed,
    DidMismatch,
    VerificationFailed,
    UnsupportedFormat,
    KeychainSaveFailed,
    VaultIoFailed,
}

impl BackupError {
    pub fn plain_language_message(&self) -> &'static str {
        match self {
            BackupError::EmptyPassphrase => {
                "Please choose a passphrase to protect your recovery vault."
            }
            BackupError::InvalidPassphraseOrCorrupted => {
                "That passphrase didn't unlock this recovery backup. Check your passphrase and try again."
            }
            BackupError::InvalidRecoveryPhrase => {
                "Those 24 recovery words don't match a valid BIP-39 recovery phrase. Check for typos and try again."
            }
            BackupError::RecoveryPhraseUnavailable => {
                "This identity was restored from an encrypted vault and does not have raw recovery words cached on this device. Export a new lpvault/v1 backup instead."
            }
            BackupError::PasskeyUnlockFailed => {
                "We couldn't unlock your passkey backup. Try your passkey again or use your 24-word recovery phrase or lpvault/v1 vault."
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
            BackupError::VaultIoFailed => {
                "Could not seal or parse the lpvault/v1 encrypted backup. Please try again."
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

/// Encrypted passkey backup envelope backed by a canonical `lpvault/v1` binary vault
/// (Passkey PRF -> HKDF-SHA256 -> XChaCha20-Poly1305).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyBackupEnvelope {
    pub format: String,
    pub version: u8,
    pub did: String,
    pub credential_id: String,
    pub vault_b64: String,
    pub created_at: u64,
}

/// Deprecated offline passphrase-encrypted recovery kit file (`.lpkey.json`).
///
/// **Read-only migration format**: `worlds-core` never writes new `.lpkey.json`
/// files; use [`export_vault_with_passphrase`] to seal canonical `lpvault/v1`
/// backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyRecoveryKitFile {
    pub format: String,
    pub did: String,
    pub kdf: String,
    pub iterations: u32,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub created_at: u64,
}

/// Backwards-compatible alias for [`LegacyRecoveryKitFile`].
pub type RecoveryKitFile = LegacyRecoveryKitFile;

/// Result of importing a deprecated `linkpoint-recovery-kit-v1` (`.lpkey.json`)
/// file in read-only migration mode.
#[derive(Debug, Clone)]
pub struct LegacyMigrationResult {
    pub identity: DidIdentity,
    pub deprecated_format: &'static str,
    pub migration_warning: String,
    pub requires_vault_upgrade: bool,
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
    pub migration_warning: Option<String>,
}

/// Builds a canonical `worlds-identity` [`VaultPayload`] from a [`DidIdentity`].
#[allow(clippy::too_many_arguments)]
pub fn build_vault_payload(
    identity: &DidIdentity,
    display_name: impl Into<String>,
    avatar_asset_hash: [u8; 32],
    contacts: Vec<SocialContact>,
    receipts: Vec<StoredReceipt>,
    latest_log_head_hash: [u8; 32],
    backup_verified: bool,
    updated_at: u64,
) -> VaultPayload {
    let root_kp = identity.to_worlds_identity_keypair();
    VaultPayload::from_root_keypair(
        &root_kp,
        AvatarProfile {
            display_name: display_name.into(),
            avatar_asset_hash,
        },
        contacts,
        receipts,
        latest_log_head_hash,
        backup_verified,
        updated_at,
    )
}

/// Seals the player's Root DID into a canonical `lpvault/v1` Passkey PRF vault
/// using `worlds-identity` (HKDF-SHA256 + XChaCha20-Poly1305).
pub fn encrypt_with_passkey_prf(
    identity: &DidIdentity,
    prf_secret: &[u8; 32],
    credential_id: impl Into<String>,
    now_unix: u64,
) -> Result<PasskeyBackupEnvelope, BackupError> {
    let cred_id = credential_id.into();
    let payload = build_vault_payload(
        identity,
        "Explorer",
        [0u8; 32],
        Vec::new(),
        Vec::new(),
        [0u8; 32],
        true,
        now_unix,
    );
    let vault = EncryptedVault::seal_with_passkey_prf(
        &payload,
        cred_id.as_bytes().to_vec(),
        DEFAULT_PASSKEY_RP_ID.to_string(),
        prf_secret,
    )
    .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    Ok(PasskeyBackupEnvelope {
        format: VAULT_FORMAT.to_string(),
        version: vault.version,
        did: vault.root_did.clone(),
        credential_id: cred_id,
        vault_b64: URL_SAFE_NO_PAD.encode(vault.to_bytes()),
        created_at: now_unix,
    })
}

/// Unlocks a canonical `lpvault/v1` [`PasskeyBackupEnvelope`] using the 32-byte
/// WebAuthn passkey PRF secret and verifies both DID match and Ed25519 ownership.
pub fn decrypt_with_passkey_prf(
    envelope: &PasskeyBackupEnvelope,
    prf_secret: &[u8; 32],
) -> Result<DidIdentity, BackupError> {
    if envelope.format != VAULT_FORMAT || envelope.version != 1 {
        return Err(BackupError::UnsupportedFormat);
    }
    let vault_bytes = URL_SAFE_NO_PAD
        .decode(&envelope.vault_b64)
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;
    let vault = EncryptedVault::from_bytes(&vault_bytes).map_err(|e| match e {
        VaultError::UnsupportedVersion(_) | VaultError::InvalidMagic => {
            BackupError::UnsupportedFormat
        }
        _ => BackupError::PasskeyUnlockFailed,
    })?;
    let payload = vault
        .unlock(VaultUnlockCredential::PasskeyPrfOutput(prf_secret))
        .map_err(|_| BackupError::PasskeyUnlockFailed)?;

    let identity = DidIdentity::from_root_seed(payload.root_seed);
    if identity.did() != envelope.did || identity.did() != vault.root_did {
        return Err(BackupError::DidMismatch);
    }
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok(identity)
}

/// Exports the player's Root DID entropy as a canonical D19 24-word official
/// BIP-39 English recovery phrase backed by `worlds-identity`.
pub fn export_recovery_phrase(identity: &DidIdentity) -> Result<String, BackupError> {
    let entropy = identity
        .bip39_entropy()
        .ok_or(BackupError::RecoveryPhraseUnavailable)?;
    let wordlist = Wordlist::official_bip39_english();
    let phrase = RecoveryPhrase::from_entropy(*entropy, &wordlist);
    Ok(phrase.to_phrase_string())
}

/// Restores and cryptographically verifies the exact [`DidIdentity`] from a
/// canonical D19 24-word official BIP-39 recovery phrase.
pub fn restore_from_recovery_phrase(phrase: &str) -> Result<DidIdentity, BackupError> {
    let wordlist = Wordlist::official_bip39_english();
    let parsed =
        RecoveryPhrase::parse(phrase, &wordlist).map_err(|_| BackupError::InvalidRecoveryPhrase)?;
    let identity = DidIdentity::from_seed(MasterSeed::from_bytes(*parsed.entropy()));
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok(identity)
}

/// Seals the player's Root DID and profile metadata into a canonical `lpvault/v1`
/// binary blob using production Argon2id (`64 MiB`, `3` iterations, `4` lanes)
/// and XChaCha20-Poly1305.
pub fn export_vault_with_passphrase(
    identity: &DidIdentity,
    passphrase: &str,
    display_name: impl Into<String>,
    now_unix: u64,
) -> Result<Vec<u8>, BackupError> {
    export_vault_with_passphrase_params(
        identity,
        passphrase,
        display_name,
        Argon2idParams::PRODUCTION,
        now_unix,
    )
}

/// Seals the player's Root DID and profile metadata into a canonical `lpvault/v1`
/// binary blob with explicit [`Argon2idParams`] (for example, [`Argon2idParams::TEST_FAST`]
/// in automated tests).
pub fn export_vault_with_passphrase_params(
    identity: &DidIdentity,
    passphrase: &str,
    display_name: impl Into<String>,
    params: Argon2idParams,
    now_unix: u64,
) -> Result<Vec<u8>, BackupError> {
    if passphrase.trim().is_empty() {
        return Err(BackupError::EmptyPassphrase);
    }
    let payload = build_vault_payload(
        identity,
        display_name,
        [0u8; 32],
        Vec::new(),
        Vec::new(),
        [0u8; 32],
        true,
        now_unix,
    );
    let vault = EncryptedVault::seal_with_passphrase(&payload, passphrase, params).map_err(
        |e| match e {
            VaultError::EmptyPassphrase => BackupError::EmptyPassphrase,
            _ => BackupError::VaultIoFailed,
        },
    )?;
    Ok(vault.to_bytes())
}

/// Unlocks and cryptographically verifies a canonical `lpvault/v1` binary vault
/// protected by a user passphrase.
pub fn restore_from_vault_bytes(
    vault_bytes: &[u8],
    passphrase: &str,
) -> Result<(DidIdentity, VaultPayload), BackupError> {
    if passphrase.trim().is_empty() {
        return Err(BackupError::EmptyPassphrase);
    }
    let vault = EncryptedVault::from_bytes(vault_bytes).map_err(|e| match e {
        VaultError::InvalidMagic | VaultError::UnsupportedVersion(_) => {
            BackupError::UnsupportedFormat
        }
        _ => BackupError::InvalidPassphraseOrCorrupted,
    })?;
    let payload = vault
        .unlock(VaultUnlockCredential::Passphrase(passphrase))
        .map_err(|e| match e {
            VaultError::EmptyPassphrase => BackupError::EmptyPassphrase,
            VaultError::UnsupportedVersion(_) => BackupError::UnsupportedFormat,
            _ => BackupError::InvalidPassphraseOrCorrupted,
        })?;
    let identity = DidIdentity::from_root_seed(payload.root_seed);
    if identity.did() != vault.root_did {
        return Err(BackupError::DidMismatch);
    }
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;
    Ok((identity, payload))
}

/// Read-only legacy importer for pre-D19 `linkpoint-recovery-kit-v1` (`.lpkey.json`)
/// files.
///
/// Decrypts the legacy PBKDF2-HMAC-SHA256 + AES-256-GCM recovery kit, reconstructs
/// the exact legacy Ed25519 Root DID, verifies ownership, and returns a
/// [`LegacyMigrationResult`] warning the player to seal a new `lpvault/v1` backup
/// immediately.
pub fn import_legacy_recovery_kit(
    kit: &LegacyRecoveryKitFile,
    passphrase: &str,
) -> Result<LegacyMigrationResult, BackupError> {
    if kit.format != LEGACY_RECOVERY_KIT_FORMAT || kit.kdf != "pbkdf2-sha256" {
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

    let mut plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad: kit.did.as_bytes(),
            },
        )
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;

    let mut legacy_seed_16: [u8; 16] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| BackupError::InvalidPassphraseOrCorrupted)?;
    plaintext.zeroize();

    let mut root_seed = derive_legacy_ed25519_root_seed(&legacy_seed_16);
    legacy_seed_16.zeroize();
    let identity = DidIdentity::from_root_seed(root_seed);
    root_seed.zeroize();

    if identity.did() != kit.did {
        return Err(BackupError::DidMismatch);
    }
    identity
        .self_verify()
        .map_err(|_| BackupError::VerificationFailed)?;

    Ok(LegacyMigrationResult {
        identity,
        deprecated_format: LEGACY_RECOVERY_KIT_FORMAT,
        migration_warning: LEGACY_MIGRATION_WARNING.to_string(),
        requires_vault_upgrade: true,
    })
}

/// Convenience wrapper around [`import_legacy_recovery_kit`] returning only the
/// verified [`DidIdentity`]. Callers presenting UI should prefer
/// [`import_legacy_recovery_kit`] so the deprecation warning is surfaced.
pub fn restore_from_recovery_kit_file(
    kit: &LegacyRecoveryKitFile,
    passphrase: &str,
) -> Result<DidIdentity, BackupError> {
    import_legacy_recovery_kit(kit, passphrase).map(|res| res.identity)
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

    let restored_state =
        load_state_for_did(identity.did()).filter(|state| state.owner_did == identity.did());

    Ok(VerifiedRestore {
        identity,
        proof_verified: true,
        restored_state,
        migration_warning: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::MemoryKeychain;

    /// Test-only fixture builder simulating a historical pre-D19 `.lpkey.json`
    /// file so read-only legacy migration can be verified without exposing any
    /// production `.lpkey.json` writer.
    fn build_legacy_kit_fixture(
        legacy_seed_16: [u8; 16],
        passphrase: &str,
        iterations: u32,
    ) -> (LegacyRecoveryKitFile, String) {
        let root_seed = derive_legacy_ed25519_root_seed(&legacy_seed_16);
        let identity = DidIdentity::from_root_seed(root_seed);
        let salt = [0x44u8; 16];
        let nonce_bytes = [0x55u8; 12];
        let mut key_bytes = [0u8; 32];
        pbkdf2::<Hmac<Sha256>>(passphrase.as_bytes(), &salt, iterations, &mut key_bytes).unwrap();
        let cipher = Aes256Gcm::new_from_slice(&key_bytes).unwrap();
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &legacy_seed_16,
                    aad: identity.did().as_bytes(),
                },
            )
            .unwrap();
        (
            LegacyRecoveryKitFile {
                format: LEGACY_RECOVERY_KIT_FORMAT.to_string(),
                did: identity.did().to_string(),
                kdf: "pbkdf2-sha256".to_string(),
                iterations,
                salt_b64: URL_SAFE_NO_PAD.encode(salt),
                nonce_b64: URL_SAFE_NO_PAD.encode(nonce_bytes),
                ciphertext_b64: URL_SAFE_NO_PAD.encode(ciphertext),
                created_at: 1_700_000_000,
            },
            identity.did().to_string(),
        )
    }

    #[test]
    fn passkey_lpvault_backup_wipe_and_restore_exact_did() {
        let original = DidIdentity::generate();
        let prf_secret = [0xABu8; 32];

        let envelope =
            encrypt_with_passkey_prf(&original, &prf_secret, "cred-passkey-1", 1_700_000_000)
                .unwrap();
        assert_eq!(envelope.format, VAULT_FORMAT);

        let wrong_secret = [0xCDu8; 32];
        assert_eq!(
            decrypt_with_passkey_prf(&envelope, &wrong_secret).unwrap_err(),
            BackupError::PasskeyUnlockFailed
        );

        let restored = decrypt_with_passkey_prf(&envelope, &prf_secret).unwrap();
        assert_eq!(original.did(), restored.did());
        assert_eq!(original.public_key_bytes(), restored.public_key_bytes());
    }

    #[test]
    fn twenty_four_word_bip39_recovery_phrase_roundtrip_matches_worlds_identity() {
        let original = DidIdentity::generate();
        let phrase = export_recovery_phrase(&original).unwrap();
        assert_eq!(phrase.split_whitespace().count(), 24);

        let restored = restore_from_recovery_phrase(&phrase).unwrap();
        assert_eq!(original.did(), restored.did());
        assert_eq!(original.public_key_bytes(), restored.public_key_bytes());

        // Cross-check directly against worlds-identity crate
        let wl = Wordlist::official_bip39_english();
        let wi_phrase = RecoveryPhrase::parse(&phrase, &wl).unwrap();
        let wi_kp = wi_phrase.derive_root_keypair("");
        assert_eq!(wi_kp.to_did_key(), original.did());
        assert_eq!(wi_kp.public_key(), original.public_key_bytes());

        // Typo / bad checksum fails cleanly
        let bad_phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon zoo";
        assert_eq!(
            restore_from_recovery_phrase(bad_phrase).unwrap_err(),
            BackupError::InvalidRecoveryPhrase
        );
    }

    #[test]
    fn lpvault_v1_passphrase_roundtrip_and_verified_state_unlock() {
        let original = DidIdentity::generate();
        let vault_bytes = export_vault_with_passphrase_params(
            &original,
            "correct horse battery staple",
            "Explorer",
            Argon2idParams::TEST_FAST,
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(&vault_bytes[0..4], b"LPV1");

        assert_eq!(
            restore_from_vault_bytes(&vault_bytes, "wrong passphrase").unwrap_err(),
            BackupError::InvalidPassphraseOrCorrupted
        );

        let (restored_id, payload) =
            restore_from_vault_bytes(&vault_bytes, "correct horse battery staple").unwrap();
        assert_eq!(restored_id.did(), original.did());
        assert_eq!(payload.profile.display_name, "Explorer");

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

    #[test]
    fn legacy_lpkey_json_imports_read_only_with_upgrade_warning_and_upgrades_to_lpvault() {
        let (legacy_kit, legacy_did) =
            build_legacy_kit_fixture([0x2Au8; 16], "legacy-passphrase-2025", 1_000);

        assert_eq!(
            import_legacy_recovery_kit(&legacy_kit, "wrong-pass").unwrap_err(),
            BackupError::InvalidPassphraseOrCorrupted
        );

        let migration = import_legacy_recovery_kit(&legacy_kit, "legacy-passphrase-2025").unwrap();
        assert_eq!(migration.identity.did(), legacy_did);
        assert_eq!(migration.deprecated_format, LEGACY_RECOVERY_KIT_FORMAT);
        assert!(migration.requires_vault_upgrade);
        assert!(migration.migration_warning.contains("deprecated"));
        assert!(migration.migration_warning.contains("lpvault/v1"));

        // Immediately upgrade migrated identity to canonical lpvault/v1
        let upgraded_vault = export_vault_with_passphrase_params(
            &migration.identity,
            "new-strong-d19-passphrase",
            "MigratedExplorer",
            Argon2idParams::TEST_FAST,
            1_800_000_000,
        )
        .unwrap();
        let (restored_after_upgrade, _) =
            restore_from_vault_bytes(&upgraded_vault, "new-strong-d19-passphrase").unwrap();
        assert_eq!(restored_after_upgrade.did(), legacy_did);
    }
}
