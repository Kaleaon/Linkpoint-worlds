//! Player DID identity generation, verification, and segregated OS keychain storage.
//!
//! Each player identity starts from a 128-bit CSPRNG `MasterSeed`. The Ed25519
//! signing key is derived deterministically via HKDF-SHA256 so that a 12-word
//! BIP-39 recovery phrase or passkey-encrypted seed backup always reconstructs
//! the exact same `did:key:z6Mk...` identifier and keypair.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroize;

/// Multicodec prefix for Ed25519 public keys (`0xed`, `0x01`) per W3C did:key spec.
const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const DID_HKDF_SALT: &[u8] = b"linkpoint-worlds:did:v1";
const DID_HKDF_INFO: &[u8] = b"ed25519-root-key";

/// Segregated keychain namespace for federated Worlds identities (TPV isolation).
pub const FEDERATED_KEYCHAIN_NAMESPACE: &str = "linkpoint.worlds.federated.did.v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    InvalidDidFormat,
    InvalidPublicKey,
    SignatureVerificationFailed,
    KeychainIo(String),
    CorruptedVault,
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::InvalidDidFormat => {
                write!(f, "This identity code is not in a recognized format.")
            }
            IdentityError::InvalidPublicKey => {
                write!(f, "This identity key could not be verified.")
            }
            IdentityError::SignatureVerificationFailed => {
                write!(f, "Could not verify ownership of this identity.")
            }
            IdentityError::KeychainIo(msg) => {
                write!(f, "Could not access your device's secure storage: {msg}")
            }
            IdentityError::CorruptedVault => {
                write!(f, "Your saved identity vault could not be unlocked.")
            }
        }
    }
}

impl std::error::Error for IdentityError {}

/// 128-bit master seed from which the player's Ed25519 DID root key is derived.
#[derive(Clone, PartialEq, Eq)]
pub struct MasterSeed([u8; 16]);

impl MasterSeed {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl Drop for MasterSeed {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A player's federated decentralized identity (`did:key:z6Mk...`).
#[derive(Clone)]
pub struct DidIdentity {
    seed: MasterSeed,
    signing_key: SigningKey,
    did: String,
}

impl DidIdentity {
    /// Generates a brand-new random DID identity.
    pub fn generate() -> Self {
        Self::from_seed(MasterSeed::generate())
    }

    /// Deterministically derives the Ed25519 keypair and `did:key` from a 128-bit master seed.
    pub fn from_seed(seed: MasterSeed) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(DID_HKDF_SALT), seed.as_bytes());
        let mut secret_bytes = [0u8; 32];
        hk.expand(DID_HKDF_INFO, &mut secret_bytes)
            .expect("32-byte HKDF expansion never fails");

        let signing_key = SigningKey::from_bytes(&secret_bytes);
        secret_bytes.zeroize();

        let verifying_key = signing_key.verifying_key();
        let did = encode_did_key(&verifying_key);

        Self {
            seed,
            signing_key,
            did,
        }
    }

    pub fn did(&self) -> &str {
        &self.did
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub(crate) fn master_seed(&self) -> &MasterSeed {
        &self.seed
    }

    /// Signs a message with the DID private key.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Verifies that this identity can sign and verify a fresh challenge.
    pub fn self_verify(&self) -> Result<(), IdentityError> {
        let mut challenge = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut challenge);
        let sig = self.sign(&challenge);
        verify_did_signature(&self.did, &challenge, &sig)
    }
}

impl std::fmt::Debug for DidIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DidIdentity")
            .field("did", &self.did)
            .finish_non_exhaustive()
    }
}

/// Encodes an Ed25519 public key into a W3C `did:key:z6Mk...` string.
pub fn encode_did_key(verifying_key: &VerifyingKey) -> String {
    let mut prefixed = Vec::with_capacity(34);
    prefixed.extend_from_slice(&ED25519_MULTICODEC_PREFIX);
    prefixed.extend_from_slice(verifying_key.as_bytes());
    format!("did:key:z{}", bs58::encode(prefixed).into_string())
}

/// Decodes a `did:key:z6Mk...` string back into an Ed25519 `VerifyingKey`.
pub fn decode_did_key(did: &str) -> Result<VerifyingKey, IdentityError> {
    let encoded = did
        .strip_prefix("did:key:z")
        .ok_or(IdentityError::InvalidDidFormat)?;
    let bytes = bs58::decode(encoded)
        .into_vec()
        .map_err(|_| IdentityError::InvalidDidFormat)?;
    if bytes.len() != 34 || bytes[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(IdentityError::InvalidDidFormat);
    }
    let pk_bytes: [u8; 32] = bytes[2..34]
        .try_into()
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&pk_bytes).map_err(|_| IdentityError::InvalidPublicKey)
}

/// Verifies a signature against a `did:key:z6Mk...` identifier.
pub fn verify_did_signature(
    did: &str,
    message: &[u8],
    signature_bytes: &[u8; 64],
) -> Result<(), IdentityError> {
    let verifying_key = decode_did_key(did)?;
    let signature = Signature::from_bytes(signature_bytes);
    verifying_key
        .verify(message, &signature)
        .map_err(|_| IdentityError::SignatureVerificationFailed)
}

/// Trait representing the OS secure keychain (Android Keystore, Apple Keychain,
/// Windows DPAPI/Credential Manager, Linux Secret Service).
///
/// Always scoped to `FEDERATED_KEYCHAIN_NAMESPACE` so federated Worlds keys
/// stay strictly segregated from Second Life credentials.
pub trait KeychainStore: Send + Sync {
    fn store_federated_seed(&self, namespace: &str, seed: &MasterSeed)
        -> Result<(), IdentityError>;
    fn load_federated_seed(&self, namespace: &str) -> Result<Option<MasterSeed>, IdentityError>;
    fn delete_federated_seed(&self, namespace: &str) -> Result<(), IdentityError>;
}

/// In-memory keychain implementation for deterministic unit/integration testing.
#[derive(Default)]
pub struct MemoryKeychain {
    entries: Mutex<HashMap<String, [u8; 16]>>,
}

impl MemoryKeychain {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeychainStore for MemoryKeychain {
    fn store_federated_seed(
        &self,
        namespace: &str,
        seed: &MasterSeed,
    ) -> Result<(), IdentityError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| IdentityError::KeychainIo("lock poisoned".into()))?;
        guard.insert(namespace.to_string(), *seed.as_bytes());
        Ok(())
    }

    fn load_federated_seed(&self, namespace: &str) -> Result<Option<MasterSeed>, IdentityError> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| IdentityError::KeychainIo("lock poisoned".into()))?;
        Ok(guard.get(namespace).copied().map(MasterSeed::from_bytes))
    }

    fn delete_federated_seed(&self, namespace: &str) -> Result<(), IdentityError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| IdentityError::KeychainIo("lock poisoned".into()))?;
        guard.remove(namespace);
        Ok(())
    }
}

/// Local segregated encrypted file vault (`<data_dir>/federated/keychain.vault`)
/// used when a platform secret service is unavailable or in headless environments.
pub struct EncryptedFileKeychain {
    vault_path: PathBuf,
    device_wrapping_key: [u8; 32],
}

impl EncryptedFileKeychain {
    pub fn new(data_dir: impl AsRef<Path>, device_wrapping_key: [u8; 32]) -> Self {
        let vault_path = data_dir
            .as_ref()
            .join("federated")
            .join("keychain.vault");
        Self {
            vault_path,
            device_wrapping_key,
        }
    }

    pub fn vault_path(&self) -> &Path {
        &self.vault_path
    }
}

impl KeychainStore for EncryptedFileKeychain {
    fn store_federated_seed(
        &self,
        namespace: &str,
        seed: &MasterSeed,
    ) -> Result<(), IdentityError> {
        if let Some(parent) = self.vault_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| IdentityError::KeychainIo(e.to_string()))?;
        }
        let cipher = Aes256Gcm::new_from_slice(&self.device_wrapping_key)
            .map_err(|_| IdentityError::CorruptedVault)?;
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                nonce,
                aes_gcm::aead::Payload {
                    msg: seed.as_bytes(),
                    aad: namespace.as_bytes(),
                },
            )
            .map_err(|_| IdentityError::CorruptedVault)?;

        let mut blob = Vec::with_capacity(12 + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);

        fs::write(&self.vault_path, &blob)
            .map_err(|e| IdentityError::KeychainIo(e.to_string()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.vault_path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn load_federated_seed(&self, namespace: &str) -> Result<Option<MasterSeed>, IdentityError> {
        if !self.vault_path.exists() {
            return Ok(None);
        }
        let blob = fs::read(&self.vault_path)
            .map_err(|e| IdentityError::KeychainIo(e.to_string()))?;
        if blob.len() < 12 + 16 {
            return Err(IdentityError::CorruptedVault);
        }
        let (nonce_bytes, ciphertext) = blob.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.device_wrapping_key)
            .map_err(|_| IdentityError::CorruptedVault)?;
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                aes_gcm::aead::Payload {
                    msg: ciphertext,
                    aad: namespace.as_bytes(),
                },
            )
            .map_err(|_| IdentityError::CorruptedVault)?;
        let seed_bytes: [u8; 16] = plaintext
            .try_into()
            .map_err(|_| IdentityError::CorruptedVault)?;
        Ok(Some(MasterSeed::from_bytes(seed_bytes)))
    }

    fn delete_federated_seed(&self, _namespace: &str) -> Result<(), IdentityError> {
        if self.vault_path.exists() {
            fs::remove_file(&self.vault_path)
                .map_err(|e| IdentityError::KeychainIo(e.to_string()))?;
        }
        Ok(())
    }
}

/// Automatically generates a player DID keypair on first launch and stores it in
/// the OS secure keychain. On subsequent launches, loads the existing DID.
///
/// Returns `(identity, created_on_this_launch)`.
pub fn ensure_first_launch_identity(
    keychain: &dyn KeychainStore,
) -> Result<(DidIdentity, bool), IdentityError> {
    if let Some(seed) = keychain.load_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE)? {
        let identity = DidIdentity::from_seed(seed);
        return Ok((identity, false));
    }
    let identity = DidIdentity::generate();
    keychain.store_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE, identity.master_seed())?;
    Ok((identity, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_launch_creates_and_persists_did() {
        let keychain = MemoryKeychain::new();
        let (first, created_first) = ensure_first_launch_identity(&keychain).unwrap();
        assert!(created_first);
        assert!(first.did().starts_with("did:key:z6Mk"));
        first.self_verify().unwrap();

        let (second, created_second) = ensure_first_launch_identity(&keychain).unwrap();
        assert!(!created_second);
        assert_eq!(first.did(), second.did());
        assert_eq!(first.public_key_bytes(), second.public_key_bytes());
    }

    #[test]
    fn encrypted_file_keychain_roundtrip_and_wipe() {
        let temp_dir = std::env::temp_dir().join(format!(
            "linkpoint-worlds-vault-test-{}",
            rand::random::<u64>()
        ));
        let key = [0x42u8; 32];
        let vault = EncryptedFileKeychain::new(&temp_dir, key);

        let (id1, created) = ensure_first_launch_identity(&vault).unwrap();
        assert!(created);
        assert!(vault.vault_path().exists());

        let (id2, created2) = ensure_first_launch_identity(&vault).unwrap();
        assert!(!created2);
        assert_eq!(id1.did(), id2.did());

        vault
            .delete_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE)
            .unwrap();
        assert!(!vault.vault_path().exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
