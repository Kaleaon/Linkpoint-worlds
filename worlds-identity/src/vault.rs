//! Client-side encrypted Root DID vault (`lpvault/v1`).
//!
//! Protects the Root DID seed, avatar profile, social graph contacts, and
//! purchase receipts using:
//! - Memory-hard KDF: **Argon2id** (RFC 9106) for user passphrases, OR
//!   **Passkey PRF** (WebAuthn/CTAP2 PRF output expanded via HKDF-SHA256).
//! - Authenticated encryption: **XChaCha20-Poly1305** with 24-byte random nonce
//!   and canonical vault header bound as Associated Data (AAD).
//!
//! No plaintext private keys, recovery phrases, or passphrases ever leave the
//! client; the serialized vault blob can be safely pinned to `iroh-blobs` or
//! user cloud storage.

use crate::crypto::argon2id::{argon2id_derive, Argon2idParams};
use crate::crypto::chacha20poly1305::{xchacha20_poly1305_decrypt, xchacha20_poly1305_encrypt};
use crate::crypto::ed25519::Ed25519Keypair;
use crate::crypto::rng::random_bytes;
use crate::crypto::sha2::hkdf_sha256;
use crate::crypto::zeroize_bytes;
use crate::key_log::IssuanceAnchor;
use core::fmt;

const VAULT_MAGIC: &[u8; 4] = b"LPV1";
const VAULT_VERSION: u8 = 1;
const KDF_TAG_ARGON2ID: u8 = 1;
const KDF_TAG_PASSKEY_PRF: u8 = 2;
const PASSKEY_PRF_HKDF_INFO: &[u8] = b"linkpoint-worlds/vault/passkey-prf/v1";

/// Avatar profile stored inside the encrypted vault so it restores on a new device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvatarProfile {
    pub display_name: String,
    pub avatar_asset_hash: [u8; 32],
}

/// Social graph contact entry stored inside the encrypted vault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocialContact {
    pub peer_root_did: String,
    pub nickname: String,
}

/// Verifiable purchase receipt bound to the buyer's Root DID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredReceipt {
    pub receipt_id: String,
    pub buyer_root_did: String,
    pub creator_root_did: String,
    pub asset_hash: [u8; 32],
    pub creator_pubkey: [u8; 32],
    pub issued_at_seq: u64,
    pub issued_at_ts: u64,
    pub signature: [u8; 64],
    pub anchor: Option<IssuanceAnchor>,
}

/// Sensitive plaintext payload sealed inside an [`EncryptedVault`].
///
/// `Debug` redacts `root_seed`, and `Drop` zeroizes `root_seed`.
#[derive(Clone)]
pub struct VaultPayload {
    pub root_seed: [u8; 32],
    pub profile: AvatarProfile,
    pub contacts: Vec<SocialContact>,
    pub receipts: Vec<StoredReceipt>,
    pub latest_log_head_hash: [u8; 32],
    pub backup_verified: bool,
    pub updated_at: u64,
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.root_seed);
    }
}

impl fmt::Debug for VaultPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultPayload")
            .field("root_seed", &"<redacted>")
            .field("profile", &self.profile)
            .field("contacts_count", &self.contacts.len())
            .field("receipts_count", &self.receipts.len())
            .field("backup_verified", &self.backup_verified)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl VaultPayload {
    pub fn from_root_keypair(
        root: &Ed25519Keypair,
        profile: AvatarProfile,
        contacts: Vec<SocialContact>,
        receipts: Vec<StoredReceipt>,
        latest_log_head_hash: [u8; 32],
        backup_verified: bool,
        updated_at: u64,
    ) -> Self {
        Self {
            root_seed: *root.seed_bytes(),
            profile,
            contacts,
            receipts,
            latest_log_head_hash,
            backup_verified,
            updated_at,
        }
    }

    pub fn restore_root_keypair(&self) -> Ed25519Keypair {
        Ed25519Keypair::from_seed(self.root_seed)
    }

    fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&self.root_seed);
        write_str(&mut buf, &self.profile.display_name);
        buf.extend_from_slice(&self.profile.avatar_asset_hash);

        buf.extend_from_slice(&(self.contacts.len() as u32).to_le_bytes());
        for c in &self.contacts {
            write_str(&mut buf, &c.peer_root_did);
            write_str(&mut buf, &c.nickname);
        }

        buf.extend_from_slice(&(self.receipts.len() as u32).to_le_bytes());
        for r in &self.receipts {
            write_str(&mut buf, &r.receipt_id);
            write_str(&mut buf, &r.buyer_root_did);
            write_str(&mut buf, &r.creator_root_did);
            buf.extend_from_slice(&r.asset_hash);
            buf.extend_from_slice(&r.creator_pubkey);
            buf.extend_from_slice(&r.issued_at_seq.to_le_bytes());
            buf.extend_from_slice(&r.issued_at_ts.to_le_bytes());
            buf.extend_from_slice(&r.signature);
            match &r.anchor {
                None => buf.push(0),
                Some(anchor) => {
                    buf.push(1);
                    buf.extend_from_slice(&anchor.record_hash);
                    buf.extend_from_slice(&anchor.anchored_at_seq.to_le_bytes());
                    buf.extend_from_slice(&anchor.anchored_at_ts.to_le_bytes());
                    buf.extend_from_slice(&anchor.root_signature);
                }
            }
        }

        buf.extend_from_slice(&self.latest_log_head_hash);
        buf.push(u8::from(self.backup_verified));
        buf.extend_from_slice(&self.updated_at.to_le_bytes());
        buf
    }

    fn decode(data: &[u8]) -> Result<Self, VaultError> {
        let mut cursor = Cursor::new(data);
        let root_seed: [u8; 32] = cursor.read_array()?;
        let display_name = cursor.read_str()?;
        let avatar_asset_hash: [u8; 32] = cursor.read_array()?;

        let contact_count = cursor.read_u32()? as usize;
        let mut contacts = Vec::with_capacity(contact_count.min(1024));
        for _ in 0..contact_count {
            let peer_root_did = cursor.read_str()?;
            let nickname = cursor.read_str()?;
            contacts.push(SocialContact {
                peer_root_did,
                nickname,
            });
        }

        let receipt_count = cursor.read_u32()? as usize;
        let mut receipts = Vec::with_capacity(receipt_count.min(1024));
        for _ in 0..receipt_count {
            let receipt_id = cursor.read_str()?;
            let buyer_root_did = cursor.read_str()?;
            let creator_root_did = cursor.read_str()?;
            let asset_hash: [u8; 32] = cursor.read_array()?;
            let creator_pubkey: [u8; 32] = cursor.read_array()?;
            let issued_at_seq = cursor.read_u64()?;
            let issued_at_ts = cursor.read_u64()?;
            let signature: [u8; 64] = cursor.read_array()?;
            let anchor = match cursor.read_u8()? {
                0 => None,
                1 => {
                    let record_hash: [u8; 32] = cursor.read_array()?;
                    let anchored_at_seq = cursor.read_u64()?;
                    let anchored_at_ts = cursor.read_u64()?;
                    let root_signature: [u8; 64] = cursor.read_array()?;
                    Some(IssuanceAnchor {
                        record_hash,
                        anchored_at_seq,
                        anchored_at_ts,
                        root_signature,
                    })
                }
                _ => return Err(VaultError::CorruptedData),
            };
            receipts.push(StoredReceipt {
                receipt_id,
                buyer_root_did,
                creator_root_did,
                asset_hash,
                creator_pubkey,
                issued_at_seq,
                issued_at_ts,
                signature,
                anchor,
            });
        }

        let latest_log_head_hash: [u8; 32] = cursor.read_array()?;
        let backup_verified = cursor.read_u8()? != 0;
        let updated_at = cursor.read_u64()?;

        if !cursor.is_empty() {
            return Err(VaultError::CorruptedData);
        }

        Ok(Self {
            root_seed,
            profile: AvatarProfile {
                display_name,
                avatar_asset_hash,
            },
            contacts,
            receipts,
            latest_log_head_hash,
            backup_verified,
            updated_at,
        })
    }
}

/// Key derivation descriptor stored in the authenticated vault header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultKdf {
    Argon2id {
        salt: [u8; 16],
        params: Argon2idParams,
    },
    PasskeyPrf {
        credential_id: Vec<u8>,
        rp_id: String,
        salt: [u8; 32],
    },
}

/// Credential supplied by the user to unlock a vault.
///
/// `Debug` redacts all secret bytes.
pub enum VaultUnlockCredential<'a> {
    Passphrase(&'a str),
    PasskeyPrfOutput(&'a [u8]),
}

impl fmt::Debug for VaultUnlockCredential<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultUnlockCredential::Passphrase(_) => f.write_str("Passphrase(<redacted>)"),
            VaultUnlockCredential::PasskeyPrfOutput(_) => {
                f.write_str("PasskeyPrfOutput(<redacted>)")
            }
        }
    }
}

/// Vault errors with clear, actionable next steps and zero secret leakage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultError {
    EmptyPassphrase,
    EmptyPasskeyOutput,
    InvalidMagic,
    UnsupportedVersion(u8),
    CorruptedData,
    KdfMismatch { expected: &'static str },
    AuthenticationFailed,
    KdfFailed,
    RngFailed,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::EmptyPassphrase => write!(
                f,
                "Vault passphrase cannot be empty. Enter a strong passphrase and try again."
            ),
            VaultError::EmptyPasskeyOutput => write!(
                f,
                "Platform passkey did not return a PRF secret. Confirm passkey prompt or unlock with your recovery phrase."
            ),
            VaultError::InvalidMagic => write!(
                f,
                "File is not a valid Linkpoint Worlds recovery vault. Select a valid .lpvault backup or restore from your 24-word recovery phrase."
            ),
            VaultError::UnsupportedVersion(v) => write!(
                f,
                "Unsupported recovery vault version {v}. Update Linkpoint Worlds to a newer version and try again."
            ),
            VaultError::CorruptedData => write!(
                f,
                "Recovery vault data is corrupted or truncated. Restore from another backup copy or use your 24-word recovery phrase."
            ),
            VaultError::KdfMismatch { expected } => write!(
                f,
                "This recovery vault is protected by a {expected}. Switch unlock method to {expected} or restore with your 24-word recovery phrase."
            ),
            VaultError::AuthenticationFailed => write!(
                f,
                "Could not unlock recovery vault: incorrect passphrase/passkey or tampered backup. Re-enter your credentials or restore using your 24-word recovery phrase."
            ),
            VaultError::KdfFailed => write!(
                f,
                "Key derivation parameters are invalid. Restore from another backup copy or use your 24-word recovery phrase."
            ),
            VaultError::RngFailed => write!(
                f,
                "Unable to obtain secure randomness from the operating system. Retry backup creation."
            ),
        }
    }
}

impl std::error::Error for VaultError {}

/// An encrypted, authenticated Root DID backup vault (`lpvault/v1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedVault {
    pub version: u8,
    pub root_did: String,
    pub kdf: VaultKdf,
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

impl EncryptedVault {
    /// Seal a [`VaultPayload`] using a user passphrase and Argon2id + XChaCha20-Poly1305.
    pub fn seal_with_passphrase(
        payload: &VaultPayload,
        passphrase: &str,
        params: Argon2idParams,
    ) -> Result<Self, VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::EmptyPassphrase);
        }
        let salt = random_bytes::<16>().map_err(|_| VaultError::RngFailed)?;
        let nonce = random_bytes::<24>().map_err(|_| VaultError::RngFailed)?;
        Self::seal_with_passphrase_with_random(payload, passphrase, params, salt, nonce)
    }

    /// Seal a [`VaultPayload`] using a user passphrase with caller-supplied CSPRNG
    /// `salt` and `nonce` (used by `wasm32` bindings and deterministic golden tests).
    pub fn seal_with_passphrase_with_random(
        payload: &VaultPayload,
        passphrase: &str,
        params: Argon2idParams,
        salt: [u8; 16],
        nonce: [u8; 24],
    ) -> Result<Self, VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::EmptyPassphrase);
        }
        params.validate().map_err(|_| VaultError::KdfFailed)?;
        let root_did = payload.restore_root_keypair().to_did_key();
        let kdf = VaultKdf::Argon2id { salt, params };

        let aad = encode_header_aad(VAULT_VERSION, &root_did, &kdf);
        let mut key_vec = argon2id_derive(passphrase.as_bytes(), &salt, &[], &aad, params, 32)
            .map_err(|_| VaultError::KdfFailed)?;
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_vec);
        zeroize_bytes(&mut key_vec);

        let mut plaintext = payload.encode();
        let ciphertext = xchacha20_poly1305_encrypt(&key, &nonce, &aad, &plaintext);
        zeroize_bytes(&mut key);
        zeroize_bytes(&mut plaintext);

        Ok(Self {
            version: VAULT_VERSION,
            root_did,
            kdf,
            nonce,
            ciphertext,
        })
    }

    /// Seal a [`VaultPayload`] using a platform passkey's WebAuthn/CTAP2 PRF output.
    pub fn seal_with_passkey_prf(
        payload: &VaultPayload,
        credential_id: Vec<u8>,
        rp_id: String,
        prf_output: &[u8],
    ) -> Result<Self, VaultError> {
        if prf_output.is_empty() {
            return Err(VaultError::EmptyPasskeyOutput);
        }
        let salt = random_bytes::<32>().map_err(|_| VaultError::RngFailed)?;
        let nonce = random_bytes::<24>().map_err(|_| VaultError::RngFailed)?;
        Self::seal_with_passkey_prf_with_random(
            payload,
            credential_id,
            rp_id,
            prf_output,
            salt,
            nonce,
        )
    }

    /// Seal a [`VaultPayload`] using a platform passkey's WebAuthn/CTAP2 PRF output
    /// with caller-supplied CSPRNG `salt` and `nonce`.
    pub fn seal_with_passkey_prf_with_random(
        payload: &VaultPayload,
        credential_id: Vec<u8>,
        rp_id: String,
        prf_output: &[u8],
        salt: [u8; 32],
        nonce: [u8; 24],
    ) -> Result<Self, VaultError> {
        if prf_output.is_empty() {
            return Err(VaultError::EmptyPasskeyOutput);
        }
        let root_did = payload.restore_root_keypair().to_did_key();
        let kdf = VaultKdf::PasskeyPrf {
            credential_id,
            rp_id,
            salt,
        };

        let aad = encode_header_aad(VAULT_VERSION, &root_did, &kdf);
        let mut key = hkdf_sha256(&salt, prf_output, PASSKEY_PRF_HKDF_INFO);
        let mut plaintext = payload.encode();
        let ciphertext = xchacha20_poly1305_encrypt(&key, &nonce, &aad, &plaintext);
        zeroize_bytes(&mut key);
        zeroize_bytes(&mut plaintext);

        Ok(Self {
            version: VAULT_VERSION,
            root_did,
            kdf,
            nonce,
            ciphertext,
        })
    }

    /// Unlock and authenticate the vault, returning the decrypted [`VaultPayload`].
    pub fn unlock(
        &self,
        credential: VaultUnlockCredential<'_>,
    ) -> Result<VaultPayload, VaultError> {
        if self.version != VAULT_VERSION {
            return Err(VaultError::UnsupportedVersion(self.version));
        }
        if self.ciphertext.len() < 16 {
            return Err(VaultError::CorruptedData);
        }

        let aad = encode_header_aad(self.version, &self.root_did, &self.kdf);
        let mut key = match (&self.kdf, credential) {
            (VaultKdf::Argon2id { salt, params }, VaultUnlockCredential::Passphrase(pass)) => {
                if pass.is_empty() {
                    return Err(VaultError::EmptyPassphrase);
                }
                let mut key_vec = argon2id_derive(pass.as_bytes(), salt, &[], &aad, *params, 32)
                    .map_err(|_| VaultError::KdfFailed)?;
                let mut k = [0u8; 32];
                k.copy_from_slice(&key_vec);
                zeroize_bytes(&mut key_vec);
                k
            }
            (
                VaultKdf::PasskeyPrf { salt, .. },
                VaultUnlockCredential::PasskeyPrfOutput(prf_out),
            ) => {
                if prf_out.is_empty() {
                    return Err(VaultError::EmptyPasskeyOutput);
                }
                hkdf_sha256(salt, prf_out, PASSKEY_PRF_HKDF_INFO)
            }
            (VaultKdf::Argon2id { .. }, VaultUnlockCredential::PasskeyPrfOutput(_)) => {
                return Err(VaultError::KdfMismatch {
                    expected: "passphrase",
                });
            }
            (VaultKdf::PasskeyPrf { .. }, VaultUnlockCredential::Passphrase(_)) => {
                return Err(VaultError::KdfMismatch {
                    expected: "passkey",
                });
            }
        };

        let decrypt_res = xchacha20_poly1305_decrypt(&key, &self.nonce, &aad, &self.ciphertext);
        zeroize_bytes(&mut key);
        let mut plaintext = decrypt_res.map_err(|_| VaultError::AuthenticationFailed)?;
        let decoded = VaultPayload::decode(&plaintext);
        zeroize_bytes(&mut plaintext);
        let payload = decoded?;

        // Ensure decrypted seed actually matches the vault header's Root DID.
        if payload.restore_root_keypair().to_did_key() != self.root_did {
            return Err(VaultError::CorruptedData);
        }
        Ok(payload)
    }

    /// Serialize the encrypted vault into a portable binary blob suitable for
    /// `iroh-blobs` pinning or user cloud storage.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = encode_header_aad(self.version, &self.root_did, &self.kdf);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&(self.ciphertext.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.ciphertext);
        out
    }

    /// Parse a serialized vault blob.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, VaultError> {
        if bytes.len() < 5 {
            return Err(VaultError::CorruptedData);
        }
        if &bytes[0..4] != VAULT_MAGIC {
            return Err(VaultError::InvalidMagic);
        }
        let version = bytes[4];
        if version != VAULT_VERSION {
            return Err(VaultError::UnsupportedVersion(version));
        }

        let mut cursor = Cursor::new(&bytes[5..]);
        let root_did = cursor.read_str()?;
        let kdf_tag = cursor.read_u8()?;
        let kdf = match kdf_tag {
            KDF_TAG_ARGON2ID => {
                let salt: [u8; 16] = cursor.read_array()?;
                let memory_kib = cursor.read_u32()?;
                let iterations = cursor.read_u32()?;
                let parallelism = cursor.read_u32()?;
                let params = Argon2idParams {
                    memory_kib,
                    iterations,
                    parallelism,
                };
                params.validate().map_err(|_| VaultError::CorruptedData)?;
                VaultKdf::Argon2id { salt, params }
            }
            KDF_TAG_PASSKEY_PRF => {
                let credential_id = cursor.read_vec()?;
                let rp_id = cursor.read_str()?;
                let salt: [u8; 32] = cursor.read_array()?;
                VaultKdf::PasskeyPrf {
                    credential_id,
                    rp_id,
                    salt,
                }
            }
            _ => return Err(VaultError::CorruptedData),
        };
        let nonce: [u8; 24] = cursor.read_array()?;
        let ciphertext = cursor.read_vec()?;
        if !cursor.is_empty() || ciphertext.len() < 16 {
            return Err(VaultError::CorruptedData);
        }

        Ok(Self {
            version,
            root_did,
            kdf,
            nonce,
            ciphertext,
        })
    }
}

fn encode_header_aad(version: u8, root_did: &str, kdf: &VaultKdf) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(VAULT_MAGIC);
    buf.push(version);
    write_str(&mut buf, root_did);
    match kdf {
        VaultKdf::Argon2id { salt, params } => {
            buf.push(KDF_TAG_ARGON2ID);
            buf.extend_from_slice(salt);
            buf.extend_from_slice(&params.memory_kib.to_le_bytes());
            buf.extend_from_slice(&params.iterations.to_le_bytes());
            buf.extend_from_slice(&params.parallelism.to_le_bytes());
        }
        VaultKdf::PasskeyPrf {
            credential_id,
            rp_id,
            salt,
        } => {
            buf.push(KDF_TAG_PASSKEY_PRF);
            write_vec(&mut buf, credential_id);
            write_str(&mut buf, rp_id);
            buf.extend_from_slice(salt);
        }
    }
    buf
}

fn write_vec(buf: &mut Vec<u8>, data: &[u8]) {
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
    buf.extend_from_slice(data);
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    write_vec(buf, s.as_bytes());
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], VaultError> {
        if self.pos + n > self.data.len() {
            return Err(VaultError::CorruptedData);
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], VaultError> {
        let s = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(s);
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8, VaultError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, VaultError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64, VaultError> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_vec(&mut self) -> Result<Vec<u8>, VaultError> {
        let len = self.read_u32()? as usize;
        Ok(self.read_exact(len)?.to_vec())
    }

    fn read_str(&mut self) -> Result<String, VaultError> {
        let bytes = self.read_vec()?;
        String::from_utf8(bytes).map_err(|_| VaultError::CorruptedData)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_serialize_and_unlock_with_passphrase_and_passkey() {
        let root = Ed25519Keypair::from_seed([0x77u8; 32]);
        let payload = VaultPayload::from_root_keypair(
            &root,
            AvatarProfile {
                display_name: "Kaleaon".to_string(),
                avatar_asset_hash: [0xaa; 32],
            },
            vec![SocialContact {
                peer_root_did: "did:key:z6MkFriend".to_string(),
                nickname: "Alex".to_string(),
            }],
            vec![],
            [0x12; 32],
            true,
            1_797_000_000,
        );

        let vault = EncryptedVault::seal_with_passphrase(
            &payload,
            "correct-horse-battery-staple",
            Argon2idParams::TEST_FAST,
        )
        .unwrap();
        let bytes = vault.to_bytes();

        // Plaintext root seed and passphrase must never appear in serialized vault.
        assert!(!bytes.windows(32).any(|w| w == [0x77u8; 32]));
        assert!(!bytes.windows(7).any(|w| w == b"correct"));

        let parsed = EncryptedVault::from_bytes(&bytes).unwrap();
        let unlocked = parsed
            .unlock(VaultUnlockCredential::Passphrase(
                "correct-horse-battery-staple",
            ))
            .unwrap();
        assert_eq!(unlocked.profile.display_name, "Kaleaon");
        assert_eq!(unlocked.contacts.len(), 1);
        assert_eq!(
            unlocked.restore_root_keypair().to_did_key(),
            root.to_did_key()
        );

        // Wrong passphrase must fail without leaking the passphrase.
        let err = parsed
            .unlock(VaultUnlockCredential::Passphrase("wrong-secret-pass"))
            .unwrap_err();
        assert_eq!(err, VaultError::AuthenticationFailed);
        assert!(!err.to_string().contains("wrong-secret-pass"));

        // Passkey PRF wrapping roundtrip
        let prf_secret = [0x99u8; 32];
        let pk_vault = EncryptedVault::seal_with_passkey_prf(
            &payload,
            vec![1, 2, 3, 4],
            "worlds.linkpoint.app".to_string(),
            &prf_secret,
        )
        .unwrap();
        let pk_bytes = pk_vault.to_bytes();
        let pk_parsed = EncryptedVault::from_bytes(&pk_bytes).unwrap();
        let pk_unlocked = pk_parsed
            .unlock(VaultUnlockCredential::PasskeyPrfOutput(&prf_secret))
            .unwrap();
        assert_eq!(
            pk_unlocked.restore_root_keypair().to_did_key(),
            root.to_did_key()
        );
    }

    #[test]
    fn vault_roundtrips_anchored_and_unanchored_receipts() {
        let root = Ed25519Keypair::from_seed([0x66u8; 32]);
        let creator_root = Ed25519Keypair::from_seed([0x67u8; 32]);
        let anchor = IssuanceAnchor::sign(&creator_root, [0xAB; 32], 1, 1_797_000_050);

        let anchored_receipt = StoredReceipt {
            receipt_id: "rcpt-anchored".to_string(),
            buyer_root_did: root.to_did_key(),
            creator_root_did: creator_root.to_did_key(),
            asset_hash: [0x11; 32],
            creator_pubkey: [0x22; 32],
            issued_at_seq: 1,
            issued_at_ts: 1_797_000_040,
            signature: [0x33; 64],
            anchor: Some(anchor),
        };
        let unanchored_receipt = StoredReceipt {
            receipt_id: "rcpt-unanchored".to_string(),
            buyer_root_did: root.to_did_key(),
            creator_root_did: creator_root.to_did_key(),
            asset_hash: [0x44; 32],
            creator_pubkey: [0x55; 32],
            issued_at_seq: 2,
            issued_at_ts: 1_797_000_060,
            signature: [0x66; 64],
            anchor: None,
        };

        let payload = VaultPayload::from_root_keypair(
            &root,
            AvatarProfile {
                display_name: "AnchorTester".to_string(),
                avatar_asset_hash: [0xaa; 32],
            },
            vec![],
            vec![anchored_receipt.clone(), unanchored_receipt.clone()],
            [0x12; 32],
            true,
            1_797_000_100,
        );
        let vault = EncryptedVault::seal_with_passphrase(
            &payload,
            "anchor-roundtrip-pass",
            Argon2idParams::TEST_FAST,
        )
        .unwrap();
        let restored = EncryptedVault::from_bytes(&vault.to_bytes())
            .unwrap()
            .unlock(VaultUnlockCredential::Passphrase("anchor-roundtrip-pass"))
            .unwrap();
        assert_eq!(
            restored.receipts,
            vec![anchored_receipt, unanchored_receipt]
        );
    }
}
