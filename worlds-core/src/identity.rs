use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use thiserror::Error;

/// Multicodec prefix for Ed25519 public keys in `did:key` (`0xed 0x01`).
const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const DID_KEY_PREFIX: &str = "did:key:z";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IdentityError {
    #[error("invalid DID format: {0}")]
    InvalidDidFormat(String),
    #[error("invalid base58btc encoding in DID: {0}")]
    InvalidBase58(String),
    #[error("unsupported multicodec prefix in DID")]
    UnsupportedMulticodec,
    #[error("invalid Ed25519 public key bytes")]
    InvalidPublicKey,
    #[error("invalid signature length: expected 64 bytes, got {0}")]
    InvalidSignatureLength(usize),
    #[error("cryptographic signature verification failed")]
    VerificationFailed,
}

/// Cryptographic Ed25519 identity keypair used for `did:key` authentication,
/// intent signing, diff signing, and delegation tokens.
#[derive(Clone)]
pub struct IdentityKeypair {
    signing_key: SigningKey,
    did: String,
}

impl std::fmt::Debug for IdentityKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityKeypair")
            .field("did", &self.did)
            .finish()
    }
}

impl IdentityKeypair {
    /// Generates a fresh random Ed25519 identity keypair.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    /// Creates an identity deterministically from a 32-byte seed (useful for tests).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        Self::from_signing_key(signing_key)
    }

    fn from_signing_key(signing_key: SigningKey) -> Self {
        let did = verifying_key_to_did(&signing_key.verifying_key());
        Self { signing_key, did }
    }

    /// Returns the `did:key:z...` string for this keypair.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// Returns the raw 32-byte Ed25519 public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Signs `payload` with a domain-separation prefix to prevent cross-protocol replay.
    pub fn sign_domain(&self, domain: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.signing_key.sign(&msg).to_bytes().to_vec()
    }
}

/// Encodes an Ed25519 verifying key as a standard `did:key:z...` identifier.
pub fn verifying_key_to_did(key: &VerifyingKey) -> String {
    let mut prefixed = Vec::with_capacity(2 + 32);
    prefixed.extend_from_slice(&ED25519_MULTICODEC_PREFIX);
    prefixed.extend_from_slice(key.as_bytes());
    format!("{DID_KEY_PREFIX}{}", bs58::encode(prefixed).into_string())
}

/// Parses a `did:key:z...` identifier back into its Ed25519 verifying key.
pub fn did_to_verifying_key(did: &str) -> Result<VerifyingKey, IdentityError> {
    let encoded = did
        .strip_prefix(DID_KEY_PREFIX)
        .ok_or_else(|| IdentityError::InvalidDidFormat(did.to_string()))?;
    let bytes = bs58::decode(encoded)
        .into_vec()
        .map_err(|e| IdentityError::InvalidBase58(e.to_string()))?;
    if bytes.len() != 34 || bytes[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(IdentityError::UnsupportedMulticodec);
    }
    let pk_bytes: [u8; 32] = bytes[2..34]
        .try_into()
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&pk_bytes).map_err(|_| IdentityError::InvalidPublicKey)
}

/// Verifies a domain-separated Ed25519 signature against a `did:key` string.
pub fn verify_domain(
    did: &str,
    domain: &[u8],
    payload: &[u8],
    signature_bytes: &[u8],
) -> Result<(), IdentityError> {
    let verifying_key = did_to_verifying_key(did)?;
    let sig_arr: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| IdentityError::InvalidSignatureLength(signature_bytes.len()))?;
    let sig = Signature::from_bytes(&sig_arr);
    let mut msg = Vec::with_capacity(domain.len() + payload.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(payload);
    verifying_key
        .verify(&msg, &sig)
        .map_err(|_| IdentityError::VerificationFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn did_key_round_trip_and_signature_verify() {
        let kp = IdentityKeypair::from_seed([7u8; 32]);
        assert!(kp.did().starts_with("did:key:z"));
        let vk = did_to_verifying_key(kp.did()).expect("valid did:key");
        assert_eq!(vk.to_bytes(), kp.public_key_bytes());

        let sig = kp.sign_domain(b"test-domain:", b"hello world");
        assert!(verify_domain(kp.did(), b"test-domain:", b"hello world", &sig).is_ok());
        assert!(verify_domain(kp.did(), b"other-domain:", b"hello world", &sig).is_err());
        assert!(verify_domain(kp.did(), b"test-domain:", b"tampered", &sig).is_err());
    }
}
