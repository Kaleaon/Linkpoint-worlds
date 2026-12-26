//! Player DID identity generation, segregated OS keychain storage,
//! persistent federated iroh identity + on-disk world state (B2 core),
//! Ed25519 `did:key` signing/verification for host-gated signed intents, and
//! Ed25519/X25519 DID/receipt primitives for the encrypted asset pipeline.
//!
//! Each player DID identity starts from a 256-bit CSPRNG `MasterSeed` backed by
//! `worlds-identity` (Decision D19). The Ed25519 Root DID signing key is derived
//! deterministically via 24-word BIP-39 (`PBKDF2-HMAC-SHA512` + `HKDF-SHA256` with
//! info `linkpoint-worlds/root-did/ed25519/v1`) so a 24-word phrase or `lpvault/v1`
//! encrypted vault always reconstructs the exact same `did:key:z6Mk...` identifier
//! and keypair across native Rust and browser WASM clients.
//!
//! The B2 persistent iroh identity is an iroh keypair that belongs to Linkpoint
//! Worlds only: it is never derived from, linked to, or presented as a Second
//! Life / OpenSim credential (TPV isolation, ARCHITECTURE §9). The secret key
//! lives in the state dir with owner-only permissions and is never printed or
//! logged; only the public endpoint id is ever shown.
//!
//! State dir layout (default `~/.linkpoint-worlds`, `--state` overrides):
//! - `identity.key` — 32 raw secret bytes, mode 0600, created once.
//! - `profile.name` — display name, one line (optional).
//! - `world.loro` — hosted world snapshot (host side).
//! - `world.editors` — granted editor endpoint ids, one per line (host
//!   side; admission state is host-local, never taken from the CRDT).
//! - `guest-world.loro` — last joined world's document (joiner side), so
//!   a rejoin syncs by version-vector delta instead of full snapshot.
//! - `friends.json` — mutual DID-signed friends roster & sequence state.
//! - `safety.json` — local `PeerSafetyStore` blocklist, mute, and trust sets.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use iroh::SecretKey;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;
use tracing as _;
use worlds_identity::crypto::ed25519::Ed25519Keypair as IdentityEd25519Keypair;
use worlds_identity::key_log::{DeviceGrant, DevicePlatform, KeyStateLog};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::AssetError;
use crate::net::{BoxError, OnWorldChanged};
use crate::world_doc::WorldDoc;

/// Multicodec prefix for Ed25519 public keys in `did:key` (`0xed`, `0x01`) per W3C did:key spec.
const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const DID_KEY_PREFIX: &str = "did:key:z";
const RECEIPT_DOMAIN: &[u8] = b"linkpoint-worlds:buyer-receipt:v1";
/// Legacy HKDF salt/info retained strictly for read-only migration of pre-D19
/// 128-bit `.lpkey.json` recovery kits and legacy local keychains.
pub(crate) const LEGACY_DID_HKDF_SALT: &[u8] = b"linkpoint-worlds:did:v1";
pub(crate) const LEGACY_DID_HKDF_INFO: &[u8] = b"ed25519-root-key";

/// Derives the legacy 32-byte Ed25519 secret seed from a pre-D19 16-byte seed.
pub(crate) fn derive_legacy_ed25519_root_seed(legacy_seed_16: &[u8; 16]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(LEGACY_DID_HKDF_SALT), legacy_seed_16);
    let mut secret_bytes = [0u8; 32];
    hk.expand(LEGACY_DID_HKDF_INFO, &mut secret_bytes)
        .expect("32-byte HKDF expansion never fails");
    secret_bytes
}

/// Encodes an Ed25519 public key into a `did:key:z...` identifier.
pub fn encode_did_key(public_key: &[u8; 32]) -> String {
    let mut prefixed = [0u8; 34];
    prefixed[0..2].copy_from_slice(&ED25519_MULTICODEC_PREFIX);
    prefixed[2..34].copy_from_slice(public_key);
    format!("did:key:z{}", bs58::encode(prefixed).into_string())
}

/// Decodes a `did:key:z...` identifier back into a 32-byte Ed25519 public key.
pub fn decode_did_key(did: &str) -> Result<[u8; 32], AssetError> {
    let encoded = did
        .strip_prefix("did:key:z")
        .ok_or_else(|| AssetError::InvalidDid(did.to_string()))?;
    let bytes = bs58::decode(encoded)
        .into_vec()
        .map_err(|_| AssetError::InvalidDid(did.to_string()))?;
    if bytes.len() != 34 || bytes[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(AssetError::InvalidDid(did.to_string()));
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&bytes[2..34]);
    Ok(pk)
}

/// Ed25519 identity keypair used by creators, viewers, license authorities,
/// and `did:key` intent/diff/delegation signing.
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

    /// Creates a deterministic identity keypair from a 32-byte seed (useful in tests).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        Self::from_signing_key(signing_key)
    }

    fn from_signing_key(signing_key: SigningKey) -> Self {
        let did = encode_did_key(&signing_key.verifying_key().to_bytes());
        Self { signing_key, did }
    }

    /// Returns the 32-byte Ed25519 public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Returns the `did:key:z...` string representing this identity.
    pub fn did(&self) -> String {
        self.did.clone()
    }

    /// Returns a borrowed `&str` view of this identity's `did:key:z...` string.
    pub fn did_str(&self) -> &str {
        &self.did
    }

    /// Signs a message with this Ed25519 keypair.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Signs `payload` with a domain-separation prefix to prevent cross-protocol replay.
    pub fn sign_domain(&self, domain: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.signing_key.sign(&msg).to_bytes().to_vec()
    }
}

/// Verifies an Ed25519 signature and confirms that `did` encodes `public_key`.
pub fn verify_did_signature(
    did: &str,
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> Result<(), AssetError> {
    let decoded_pk = decode_did_key(did)?;
    if &decoded_pk != public_key {
        return Err(AssetError::DidKeyMismatch);
    }
    let verifying_key =
        VerifyingKey::from_bytes(public_key).map_err(|_| AssetError::InvalidCreatorSignature)?;
    let sig = Signature::from_bytes(signature);
    verifying_key
        .verify(message, &sig)
        .map_err(|_| AssetError::InvalidCreatorSignature)
}

/// Ephemeral per-viewer X25519 session keypair held exclusively in volatile RAM.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct ViewerSessionKeypair {
    secret_bytes: [u8; 32],
    #[zeroize(skip)]
    public_bytes: [u8; 32],
}

impl ViewerSessionKeypair {
    /// Generates a fresh ephemeral X25519 session keypair.
    pub fn generate() -> Self {
        let secret = X25519StaticSecret::random_from_rng(OsRng);
        let public = X25519PublicKey::from(&secret);
        Self {
            secret_bytes: secret.to_bytes(),
            public_bytes: public.to_bytes(),
        }
    }

    /// Returns the 32-byte X25519 public key shared with the license authority.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.public_bytes
    }

    /// Performs X25519 Diffie-Hellman with an authority's ephemeral public key.
    pub fn diffie_hellman(&self, peer_public: &[u8; 32]) -> [u8; 32] {
        let secret = X25519StaticSecret::from(self.secret_bytes);
        let peer = X25519PublicKey::from(*peer_public);
        *secret.diffie_hellman(&peer).as_bytes()
    }
}

/// Cryptographic ownership receipt signed by the creator binding an asset to a buyer DID.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuyerReceipt {
    pub receipt_id: String,
    pub asset_hash: [u8; 32],
    pub buyer_did: String,
    pub creator_did: String,
    pub creator_public_key: [u8; 32],
    pub issued_at_unix: u64,
    #[serde(with = "sig_serde")]
    pub creator_signature: [u8; 64],
}

impl BuyerReceipt {
    /// Mints a signed buyer receipt for a given asset and buyer DID.
    pub fn mint(
        creator: &IdentityKeypair,
        receipt_id: impl Into<String>,
        asset_hash: [u8; 32],
        buyer_did: impl Into<String>,
        issued_at_unix: u64,
    ) -> Self {
        let receipt_id = receipt_id.into();
        let buyer_did = buyer_did.into();
        let creator_did = creator.did();
        let creator_public_key = creator.public_key_bytes();
        let digest = Self::signing_digest(
            &receipt_id,
            &asset_hash,
            &buyer_did,
            &creator_did,
            issued_at_unix,
        );
        let creator_signature = creator.sign(&digest);
        Self {
            receipt_id,
            asset_hash,
            buyer_did,
            creator_did,
            creator_public_key,
            issued_at_unix,
            creator_signature,
        }
    }

    /// Verifies the creator's DID signature over this receipt.
    pub fn verify(&self) -> Result<(), AssetError> {
        let digest = Self::signing_digest(
            &self.receipt_id,
            &self.asset_hash,
            &self.buyer_did,
            &self.creator_did,
            self.issued_at_unix,
        );
        verify_did_signature(
            &self.creator_did,
            &self.creator_public_key,
            &digest,
            &self.creator_signature,
        )
        .map_err(|_| AssetError::InvalidBuyerReceipt)
    }

    fn signing_digest(
        receipt_id: &str,
        asset_hash: &[u8; 32],
        buyer_did: &str,
        creator_did: &str,
        issued_at_unix: u64,
    ) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(RECEIPT_DOMAIN);
        hasher.update(&(receipt_id.len() as u32).to_le_bytes());
        hasher.update(receipt_id.as_bytes());
        hasher.update(asset_hash);
        hasher.update(&(buyer_did.len() as u32).to_le_bytes());
        hasher.update(buyer_did.as_bytes());
        hasher.update(&(creator_did.len() as u32).to_le_bytes());
        hasher.update(creator_did.as_bytes());
        hasher.update(&issued_at_unix.to_le_bytes());
        *hasher.finalize().as_bytes()
    }
}

pub(crate) mod sig_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 64], D::Error>
    where
        D: Deserializer<'de>,
    {
        let slice: Vec<u8> = Deserialize::deserialize(deserializer)?;
        if slice.len() != 64 {
            return Err(serde::de::Error::invalid_length(slice.len(), &"64 bytes"));
        }
        let mut arr = [0u8; 64];
        arr.copy_from_slice(&slice);
        Ok(arr)
    }
}

/// Cryptographic, DID parsing, keychain, and package-validation errors.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IdentityError {
    #[error("invalid did:key format: {0}")]
    InvalidDidFormat(String),
    #[error("invalid base58btc encoding in DID: {0}")]
    InvalidBase58(String),
    #[error("unsupported multicodec prefix in did:key")]
    UnsupportedMulticodec,
    #[error("invalid Ed25519 public key bytes")]
    InvalidPublicKey,
    #[error("invalid signature length: expected 64 bytes, got {0}")]
    InvalidSignatureLength(usize),
    #[error("cryptographic signature verification failed")]
    VerificationFailed,
    #[error("signature verification failed for DID {0}")]
    SignatureVerificationFailed(String),
    #[error("Could not access your device's secure storage: {0}")]
    KeychainIo(String),
    #[error("Your saved identity vault could not be unlocked.")]
    CorruptedVault,
    #[error("WASM content hash mismatch: module bytes were tampered with")]
    ContentHashMismatch,
    #[error("creator DID mismatch: expected {expected}, got {actual}")]
    CreatorDidMismatch { expected: String, actual: String },
    #[error("item ID mismatch: expected {expected}, got {actual}")]
    ItemIdMismatch { expected: String, actual: String },
    #[error("module kind mismatch: expected {expected:?}, got {actual:?}")]
    ModuleKindMismatch {
        expected: WasmModuleKind,
        actual: WasmModuleKind,
    },
    #[error("interactive item package '{0}' is missing a required local fallback WASM module")]
    MissingFallbackModule(String),
    #[error("WASM module bytecode is empty")]
    EmptyModuleBytes,
    #[error("escrow bundle requires a valid buyer ownership receipt for DID {0}")]
    OwnershipReceiptRequired(String),
    #[error("escrow retirement grant is not yet active (effective_after_ms={effective_after_ms}, now_ms={now_ms})")]
    EscrowNotYetEffective {
        effective_after_ms: u64,
        now_ms: u64,
    },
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

/// Segregated keychain namespace for federated Worlds identities (TPV isolation).
pub const FEDERATED_KEYCHAIN_NAMESPACE: &str = "linkpoint.worlds.federated.did.v1";

/// Keychain seed representation for a player's federated Root DID.
///
/// - `Bip39Entropy([u8; 32])`: Canonical D19 256-bit BIP-39 entropy (supports
///   both 24-word recovery phrase export and `lpvault/v1` sealing).
/// - `RootSeed([u8; 32])`: Direct 32-byte Ed25519 Root DID seed (used when
///   restoring from an `lpvault/v1` vault or migrating a legacy `.lpkey.json`).
#[derive(Clone, PartialEq, Eq)]
pub enum MasterSeed {
    Bip39Entropy([u8; 32]),
    RootSeed([u8; 32]),
}

const KEYCHAIN_TAG_BIP39_ENTROPY: u8 = 0x00;
const KEYCHAIN_TAG_ROOT_SEED: u8 = 0x01;

impl MasterSeed {
    /// Generates fresh 256-bit CSPRNG entropy for a canonical D19 24-word BIP-39 Root DID.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self::Bip39Entropy(bytes)
    }

    /// Constructs a `MasterSeed` from 256-bit BIP-39 entropy bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self::Bip39Entropy(bytes)
    }

    /// Constructs a `MasterSeed` directly from a 32-byte Ed25519 Root DID seed.
    pub fn from_root_seed(root_seed: [u8; 32]) -> Self {
        Self::RootSeed(root_seed)
    }

    /// Returns the raw 32-byte payload (either BIP-39 entropy or Ed25519 root seed).
    pub fn as_bytes(&self) -> &[u8; 32] {
        match self {
            Self::Bip39Entropy(b) | Self::RootSeed(b) => b,
        }
    }

    /// Encodes this seed with a 1-byte kind tag for keychain persistence.
    pub(crate) fn to_keychain_bytes(&self) -> [u8; 33] {
        let mut out = [0u8; 33];
        match self {
            Self::Bip39Entropy(b) => {
                out[0] = KEYCHAIN_TAG_BIP39_ENTROPY;
                out[1..33].copy_from_slice(b);
            }
            Self::RootSeed(b) => {
                out[0] = KEYCHAIN_TAG_ROOT_SEED;
                out[1..33].copy_from_slice(b);
            }
        }
        out
    }

    /// Decodes a keychain seed blob, supporting D19 tagged 33-byte blobs,
    /// raw 32-byte BIP-39 entropy, and read-only migration of legacy 16-byte seeds.
    pub(crate) fn from_keychain_bytes(bytes: &[u8]) -> Option<Self> {
        match bytes.len() {
            33 => {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&bytes[1..33]);
                match bytes[0] {
                    KEYCHAIN_TAG_BIP39_ENTROPY => Some(Self::Bip39Entropy(arr)),
                    KEYCHAIN_TAG_ROOT_SEED => Some(Self::RootSeed(arr)),
                    _ => None,
                }
            }
            32 => {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(bytes);
                Some(Self::Bip39Entropy(arr))
            }
            16 => {
                let mut legacy = [0u8; 16];
                legacy.copy_from_slice(bytes);
                let root_seed = derive_legacy_ed25519_root_seed(&legacy);
                legacy.zeroize();
                Some(Self::RootSeed(root_seed))
            }
            _ => None,
        }
    }
}

impl Drop for MasterSeed {
    fn drop(&mut self) {
        match self {
            Self::Bip39Entropy(b) | Self::RootSeed(b) => b.zeroize(),
        }
    }
}

/// A player's federated decentralized identity (`did:key:z6Mk...`), backed by
/// canonical D19 `worlds-identity` derivation.
#[derive(Clone)]
pub struct DidIdentity {
    seed: MasterSeed,
    root_seed: [u8; 32],
    signing_key: SigningKey,
    did: String,
}

impl Drop for DidIdentity {
    fn drop(&mut self) {
        self.root_seed.zeroize();
    }
}

impl DidIdentity {
    /// Generates a brand-new random D19 Root DID identity.
    pub fn generate() -> Self {
        Self::from_seed(MasterSeed::generate())
    }

    /// Deterministically derives the canonical D19 Ed25519 Root DID keypair from a `MasterSeed`.
    pub fn from_seed(seed: MasterSeed) -> Self {
        let root_seed = match &seed {
            MasterSeed::Bip39Entropy(entropy) => {
                let wl = Wordlist::official_bip39_english();
                let phrase = RecoveryPhrase::from_entropy(*entropy, &wl);
                let kp = phrase.derive_root_keypair("");
                *kp.seed_bytes()
            }
            MasterSeed::RootSeed(rs) => *rs,
        };

        let signing_key = SigningKey::from_bytes(&root_seed);
        let verifying_key = signing_key.verifying_key();
        let did = encode_did_verifying_key(&verifying_key);

        Self {
            seed,
            root_seed,
            signing_key,
            did,
        }
    }

    /// Constructs a `DidIdentity` directly from a 32-byte Ed25519 Root DID seed
    /// (for example, unlocked from an `lpvault/v1` vault or migrated from a legacy kit).
    pub fn from_root_seed(root_seed: [u8; 32]) -> Self {
        Self::from_seed(MasterSeed::from_root_seed(root_seed))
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

    /// Returns the 32-byte Ed25519 Root DID seed.
    pub fn root_seed(&self) -> &[u8; 32] {
        &self.root_seed
    }

    /// Returns the 256-bit BIP-39 entropy if this identity was created from or
    /// restored via a 24-word recovery phrase.
    pub fn bip39_entropy(&self) -> Option<&[u8; 32]> {
        match &self.seed {
            MasterSeed::Bip39Entropy(e) => Some(e),
            MasterSeed::RootSeed(_) => None,
        }
    }

    /// Converts this identity's Root DID keypair into a `worlds-identity` `Ed25519Keypair`.
    pub fn to_worlds_identity_keypair(&self) -> IdentityEd25519Keypair {
        IdentityEd25519Keypair::from_seed(self.root_seed)
    }

    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing_key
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
        verify_did_identity_signature(&self.did, &challenge, &sig)
    }
}

impl std::fmt::Debug for DidIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DidIdentity")
            .field("did", &self.did)
            .finish_non_exhaustive()
    }
}

/// Encodes an Ed25519 `VerifyingKey` into a W3C `did:key:z6Mk...` string.
pub fn encode_did_verifying_key(verifying_key: &VerifyingKey) -> String {
    encode_did_key(verifying_key.as_bytes())
}

/// Decodes a `did:key:z6Mk...` string back into an Ed25519 `VerifyingKey`.
pub fn decode_did_verifying_key(did: &str) -> Result<VerifyingKey, IdentityError> {
    let encoded = did
        .strip_prefix("did:key:z")
        .ok_or_else(|| IdentityError::InvalidDidFormat(did.to_string()))?;
    let bytes = bs58::decode(encoded)
        .into_vec()
        .map_err(|_| IdentityError::InvalidDidFormat(did.to_string()))?;
    if bytes.len() != 34 || bytes[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(IdentityError::InvalidDidFormat(did.to_string()));
    }
    let pk_bytes: [u8; 32] = bytes[2..34]
        .try_into()
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&pk_bytes).map_err(|_| IdentityError::InvalidPublicKey)
}

/// Verifies a signature against a `did:key:z6Mk...` identifier using `IdentityError`.
pub fn verify_did_identity_signature(
    did: &str,
    message: &[u8],
    signature_bytes: &[u8; 64],
) -> Result<(), IdentityError> {
    let verifying_key = decode_did_verifying_key(did)?;
    let signature = Signature::from_bytes(signature_bytes);
    verifying_key
        .verify(message, &signature)
        .map_err(|_| IdentityError::SignatureVerificationFailed(did.to_string()))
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
    entries: Mutex<HashMap<String, Vec<u8>>>,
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
        guard.insert(namespace.to_string(), seed.to_keychain_bytes().to_vec());
        Ok(())
    }

    fn load_federated_seed(&self, namespace: &str) -> Result<Option<MasterSeed>, IdentityError> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| IdentityError::KeychainIo("lock poisoned".into()))?;
        match guard.get(namespace) {
            Some(bytes) => MasterSeed::from_keychain_bytes(bytes)
                .map(Some)
                .ok_or(IdentityError::CorruptedVault),
            None => Ok(None),
        }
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
        let vault_path = data_dir.as_ref().join("federated").join("keychain.vault");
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
            fs::create_dir_all(parent).map_err(|e| IdentityError::KeychainIo(e.to_string()))?;
        }
        let cipher = Aes256Gcm::new_from_slice(&self.device_wrapping_key)
            .map_err(|_| IdentityError::CorruptedVault)?;
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let mut encoded = seed.to_keychain_bytes();
        let ciphertext = cipher
            .encrypt(
                nonce,
                aes_gcm::aead::Payload {
                    msg: &encoded,
                    aad: namespace.as_bytes(),
                },
            )
            .map_err(|_| IdentityError::CorruptedVault)?;
        encoded.zeroize();

        let mut blob = Vec::with_capacity(12 + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);

        fs::write(&self.vault_path, &blob).map_err(|e| IdentityError::KeychainIo(e.to_string()))?;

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
        let blob =
            fs::read(&self.vault_path).map_err(|e| IdentityError::KeychainIo(e.to_string()))?;
        if blob.len() < 12 + 16 {
            return Err(IdentityError::CorruptedVault);
        }
        let (nonce_bytes, ciphertext) = blob.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.device_wrapping_key)
            .map_err(|_| IdentityError::CorruptedVault)?;
        let mut plaintext = cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                aes_gcm::aead::Payload {
                    msg: ciphertext,
                    aad: namespace.as_bytes(),
                },
            )
            .map_err(|_| IdentityError::CorruptedVault)?;
        let seed =
            MasterSeed::from_keychain_bytes(&plaintext).ok_or(IdentityError::CorruptedVault)?;
        plaintext.zeroize();
        Ok(Some(seed))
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

pub const IDENTITY_FILE: &str = "identity.key";
pub const ROOT_IDENTITY_FILE: &str = "federated/root.key";
pub const PROFILE_FILE: &str = "profile.name";
pub const PROFILE_JSON_FILE: &str = "profile.json";
pub const PLAYER_PROFILE_VERSION: u32 = 1;
pub const MAX_PROFILE_NAME_LEN: usize = 64;
pub const MAX_PROFILE_BIO_LEN: usize = 280;
pub const WORLD_FILE: &str = "world.loro";
pub const EDITORS_FILE: &str = "world.editors";
pub const GUEST_WORLD_FILE: &str = "guest-world.loro";
pub const CHECKPOINTS_DIR: &str = "checkpoints";
pub const CHECKPOINT_INDEX_FILE: &str = "index.json";
pub const FRIENDS_FILE: &str = "friends.json";
pub const SAFETY_FILE: &str = "safety.json";

fn default_profile_version() -> u32 {
    PLAYER_PROFILE_VERSION
}

/// Sanitize a single-line or short profile text field by stripping control
/// characters, trimming leading/trailing whitespace, and bounding to `max_chars`.
pub fn sanitize_profile_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

/// Versioned player profile persisted atomically to `profile.json` inside `state_dir`.
///
/// Shared across `worlds-lobby`, `SocialNode`, and `linkpoint-worlds` 3D sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerProfile {
    #[serde(default = "default_profile_version")]
    pub version: u32,
    pub display_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub default_avatar_preset_idx: usize,
}

impl PlayerProfile {
    /// Construct a sanitized v1 [`PlayerProfile`].
    pub fn new(display_name: String, bio: String, default_avatar_preset_idx: usize) -> Self {
        Self {
            version: PLAYER_PROFILE_VERSION,
            display_name: sanitize_profile_text(&display_name, MAX_PROFILE_NAME_LEN),
            bio: sanitize_profile_text(&bio, MAX_PROFILE_BIO_LEN),
            default_avatar_preset_idx,
        }
    }

    /// Return a sanitized copy with bounded lengths and version >= 1.
    pub fn sanitized(&self) -> Self {
        Self {
            version: if self.version == 0 {
                PLAYER_PROFILE_VERSION
            } else {
                self.version
            },
            display_name: sanitize_profile_text(&self.display_name, MAX_PROFILE_NAME_LEN),
            bio: sanitize_profile_text(&self.bio, MAX_PROFILE_BIO_LEN),
            default_avatar_preset_idx: self.default_avatar_preset_idx,
        }
    }

    /// Load a [`PlayerProfile`] directly from a JSON file path if it exists and is valid.
    pub fn load_from_path(path: &Path) -> Result<Option<Self>, BoxError> {
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path)?;
        let parsed: Self = serde_json::from_str(&text)?;
        let clean = parsed.sanitized();
        if clean.display_name.is_empty() {
            return Err("profile display_name must not be empty".into());
        }
        Ok(Some(clean))
    }

    /// Atomically persist this profile to `path` via temp file + `sync_all` + rename.
    pub fn save_to_path(&self, path: &Path) -> Result<(), BoxError> {
        let clean = self.sanitized();
        if clean.display_name.is_empty() {
            return Err("display name must not be empty".into());
        }
        let mut json = serde_json::to_string_pretty(&clean)?;
        json.push('\n');
        write_atomic(path, json.as_bytes())
    }

    /// Atomically persist this profile to `state_dir/profile.json`.
    pub fn save_to_dir(&self, state_dir: &Path) -> Result<(), BoxError> {
        self.save_to_path(&state_dir.join(PROFILE_JSON_FILE))
    }

    /// Load `state_dir/profile.json`, migrating any legacy `state_dir/profile.name`
    /// on first load without overwriting an existing valid `profile.json`.
    ///
    /// If `display_name_override` is `Some`, validates and updates `display_name`
    /// while preserving existing `bio` and `default_avatar_preset_idx`, then saves.
    pub fn load_or_migrate(
        state_dir: &Path,
        default_name: &str,
        display_name_override: Option<&str>,
    ) -> Result<Self, BoxError> {
        std::fs::create_dir_all(state_dir)?;
        let json_path = state_dir.join(PROFILE_JSON_FILE);
        let legacy_path = state_dir.join(PROFILE_FILE);

        let mut migrated = false;
        let mut profile = match Self::load_from_path(&json_path) {
            Ok(Some(existing)) => existing,
            Ok(None) | Err(_) => {
                let legacy_name = std::fs::read_to_string(&legacy_path)
                    .ok()
                    .map(|s| sanitize_profile_text(&s, MAX_PROFILE_NAME_LEN))
                    .filter(|s| !s.is_empty());
                if let Some(name) = legacy_name {
                    migrated = true;
                    Self::new(name, String::new(), 0)
                } else {
                    Self::new(default_name.to_string(), String::new(), 0)
                }
            }
        };

        if let Some(name) = display_name_override {
            let clean = sanitize_profile_text(name, MAX_PROFILE_NAME_LEN);
            if clean.is_empty() {
                return Err("display name must not be empty".into());
            }
            profile.display_name = clean;
            profile.save_to_path(&json_path)?;
        } else if migrated {
            profile.save_to_path(&json_path)?;
        }

        Ok(profile)
    }
}

/// Persistent D19 Root DID paired with a segregated delegated device subkey
/// (`iroh::SecretKey` / `EndpointId`) and a Root-signed [`KeyStateLog`].
///
/// Stored strictly inside the Linkpoint Worlds state directory (`state_dir`),
/// never touching Second Life credential storage (`cache/sl/`).
pub struct PersistentDeviceIdentity {
    root: DidIdentity,
    device_secret: SecretKey,
    key_state_log: KeyStateLog,
}

impl PersistentDeviceIdentity {
    /// Loads the persisted Root DID and delegated device subkey from `state_dir`,
    /// creating and persisting them with owner-only (`0600`) permissions on first use.
    pub fn load_or_create(state_dir: &Path, device_label: &str) -> Result<Self, BoxError> {
        std::fs::create_dir_all(state_dir)?;
        let root_path = state_dir.join(ROOT_IDENTITY_FILE);
        if let Some(parent) = root_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let root_seed = if root_path.exists() {
            let mut bytes = std::fs::read(&root_path)?;
            set_owner_only(&root_path)?;
            let seed = MasterSeed::from_keychain_bytes(&bytes).ok_or_else(|| {
                format!(
                    "{}: invalid root identity seed length {}",
                    root_path.display(),
                    bytes.len()
                )
            })?;
            bytes.zeroize();
            seed
        } else {
            let seed = MasterSeed::generate();
            let mut encoded = seed.to_keychain_bytes();
            write_owner_only(&root_path, &encoded)?;
            encoded.zeroize();
            seed
        };
        let root = DidIdentity::from_seed(root_seed);

        let device_identity = Identity::load_or_create(state_dir, None)?;
        let device_secret = device_identity.secret_key();
        let device_pubkey: [u8; 32] = *device_secret.public().as_bytes();
        let root_kp = root.to_worlds_identity_keypair();
        let key_state_log = KeyStateLog::create_genesis(
            &root_kp,
            DeviceGrant {
                endpoint_id: device_pubkey,
                label: device_label.to_string(),
                platform: DevicePlatform::Desktop,
            },
            0,
        );

        Ok(Self {
            root,
            device_secret,
            key_state_log,
        })
    }

    /// Returns the persistent Root DID (`did:key:z6Mk...`).
    pub fn root_did(&self) -> &str {
        self.root.did()
    }

    /// Returns the persistent Root `DidIdentity`.
    pub fn root_identity(&self) -> &DidIdentity {
        &self.root
    }

    /// Returns the delegated device `iroh::SecretKey` for binding persistent endpoints.
    pub fn device_secret_key(&self) -> SecretKey {
        self.device_secret.clone()
    }

    /// Returns the delegated device signing key in `ed25519_dalek::SigningKey` format.
    pub fn device_signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.device_secret.to_bytes())
    }

    /// Returns the public delegated device `EndpointId` string.
    pub fn endpoint_id(&self) -> String {
        self.device_secret.public().to_string()
    }

    /// Returns the Root-signed `KeyStateLog` authorizing this device `EndpointId`.
    pub fn key_state_log(&self) -> &KeyStateLog {
        &self.key_state_log
    }
}

/// Default state dir: `~/.linkpoint-worlds`.
pub fn default_state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds")
}

/// A persistent federated identity. `secret` must never be printed;
/// `id()` (the public endpoint id) is the only shareable form.
pub struct Identity {
    secret: SecretKey,
    pub display_name: String,
    pub profile: PlayerProfile,
}

impl Identity {
    pub fn secret_key(&self) -> SecretKey {
        self.secret.clone()
    }

    /// Public endpoint id string — the admission/profile key everywhere.
    pub fn id(&self) -> String {
        self.secret.public().to_string()
    }

    /// Public `iroh::EndpointId` derived from the persistent Ed25519 key.
    pub fn endpoint_id(&self) -> iroh::EndpointId {
        self.secret.public()
    }

    /// Canonical W3C `did:key:z...` identifier for this persistent Ed25519 identity.
    pub fn did_key(&self) -> String {
        encode_did_key(self.secret.public().as_bytes())
    }

    /// Convert into an `ed25519_dalek::SigningKey` backed by the exact same
    /// 32-byte Ed25519 secret seed so `WorldHost` invites and `iroh` social
    /// connections share one persistent keypair.
    pub fn to_signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.secret.to_bytes())
    }

    /// Load the identity from `state_dir`, creating (and persisting) a
    /// fresh keypair on first use. `display_name`, when given, replaces
    /// the stored profile name; otherwise the stored name (or a short
    /// id-derived default) is kept.
    pub fn load_or_create(state_dir: &Path, display_name: Option<&str>) -> Result<Self, BoxError> {
        std::fs::create_dir_all(state_dir)?;
        let key_path = state_dir.join(IDENTITY_FILE);
        let secret = if key_path.exists() {
            let bytes = std::fs::read(&key_path)?;
            let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                format!(
                    "{}: expected 32 secret bytes, got {}",
                    key_path.display(),
                    bytes.len()
                )
            })?;
            // Tighten permissions on every load: a key file copied in
            // with loose modes must not stay world-readable.
            set_owner_only(&key_path)?;
            SecretKey::from_bytes(&arr)
        } else {
            let secret = SecretKey::generate();
            write_owner_only(&key_path, &secret.to_bytes())?;
            secret
        };
        let default_name = format!("traveler-{}", &secret.public().to_string()[..8]);
        let profile = PlayerProfile::load_or_migrate(state_dir, &default_name, display_name)?;
        let display_name = profile.display_name.clone();
        Ok(Self {
            secret,
            display_name,
            profile,
        })
    }
}

/// Persist a pre-exported hosted world snapshot + editor grant list into the
/// state dir without holding any `WorldDoc` lock during disk I/O.
pub fn save_hosted_world_bytes(
    state_dir: &Path,
    snapshot: &[u8],
    editors: &[String],
) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(WORLD_FILE), snapshot)?;
    let editors = editors.join("\n");
    let editors = if editors.is_empty() {
        editors
    } else {
        format!("{editors}\n")
    };
    write_atomic(&state_dir.join(EDITORS_FILE), editors.as_bytes())?;
    Ok(())
}

/// Persist the hosted world snapshot + editor grants into the state dir.
pub fn save_hosted_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    let snapshot = world.export_snapshot();
    let editors = world.editors();
    save_hosted_world_bytes(state_dir, &snapshot, &editors)
}

struct PersisterShared {
    dirty_gen: AtomicU64,
    saves_completed: AtomicU64,
    shutdown: AtomicBool,
    notify: tokio::sync::Notify,
    last_error: Mutex<Option<String>>,
}

/// Coalescing background persister for a hosted `WorldDoc`.
///
/// Signals from `mark_dirty()` / `on_change_callback()` are non-blocking and
/// coalesce rapid mutation bursts into a single serialized background worker
/// that snapshots under a brief world lock and performs atomic disk writes via
/// `tokio::task::spawn_blocking`.
pub struct HostedWorldPersister {
    shared: Arc<PersisterShared>,
    flushed_rx: tokio::sync::watch::Receiver<u64>,
}

impl HostedWorldPersister {
    /// Spawn a background worker that persists `world` into `state_dir`
    /// whenever `mark_dirty()` is signaled.
    pub fn spawn(state_dir: PathBuf, world: Arc<tokio::sync::Mutex<WorldDoc>>) -> Self {
        let shared = Arc::new(PersisterShared {
            dirty_gen: AtomicU64::new(0),
            saves_completed: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
            last_error: Mutex::new(None),
        });
        let (flushed_tx, flushed_rx) = tokio::sync::watch::channel(0u64);
        let worker_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut last_persisted_gen = 0u64;
            loop {
                let notified = worker_shared.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let snap_gen = worker_shared.dirty_gen.load(Ordering::Acquire);
                if snap_gen > last_persisted_gen {
                    let (snapshot, editors) = {
                        let w = world.lock().await;
                        (w.export_snapshot(), w.editors())
                    };
                    let dir = state_dir.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        save_hosted_world_bytes(&dir, &snapshot, &editors)
                    })
                    .await;
                    match result {
                        Ok(Ok(())) => {
                            *worker_shared
                                .last_error
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = None;
                            worker_shared
                                .saves_completed
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Err(e)) => {
                            let msg = e.to_string();
                            eprintln!("warning: could not persist world: {msg}");
                            *worker_shared
                                .last_error
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(msg);
                        }
                        Err(e) => {
                            let msg = format!("world persist task failed: {e}");
                            eprintln!("warning: {msg}");
                            *worker_shared
                                .last_error
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(msg);
                        }
                    }
                    last_persisted_gen = snap_gen;
                    let _ = flushed_tx.send(last_persisted_gen);
                    continue;
                }

                if worker_shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                notified.await;
            }
        });
        Self { shared, flushed_rx }
    }

    /// Record that the hosted world changed and wake the background worker.
    /// Non-blocking; safe to invoke immediately after dropping the world lock.
    pub fn mark_dirty(&self) {
        self.shared.dirty_gen.fetch_add(1, Ordering::Release);
        self.shared.notify.notify_one();
    }

    /// Build a non-blocking `OnWorldChanged` callback suitable for
    /// `HostSession::start`.
    pub fn on_change_callback(&self) -> OnWorldChanged {
        let shared = Arc::clone(&self.shared);
        Arc::new(move || {
            shared.dirty_gen.fetch_add(1, Ordering::Release);
            shared.notify.notify_one();
        })
    }

    /// Number of successful disk saves completed by the background worker.
    pub fn saves_completed(&self) -> u64 {
        self.shared.saves_completed.load(Ordering::Relaxed)
    }

    /// Wait until all dirty signals observed prior to this call have been
    /// persisted to disk.
    pub async fn flush(&self) -> Result<(), BoxError> {
        let target_gen = self.shared.dirty_gen.load(Ordering::Acquire);
        self.shared.notify.notify_one();
        let mut rx = self.flushed_rx.clone();
        rx.wait_for(|&flushed| flushed >= target_gen)
            .await
            .map_err(|_| -> BoxError { "world persister worker exited unexpectedly".into() })?;
        if let Some(err) = self
            .shared
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(err.into());
        }
        Ok(())
    }
}

impl Drop for HostedWorldPersister {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.notify.notify_one();
    }
}

/// Load a previously hosted world, restoring editor grants. `None` when
/// no snapshot exists yet (first host run seeds a fresh world).
pub fn load_hosted_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    let Some(mut world) = load_doc(&state_dir.join(WORLD_FILE))? else {
        return Ok(None);
    };
    if let Ok(text) = std::fs::read_to_string(state_dir.join(EDITORS_FILE)) {
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            world.grant_editor(line);
        }
    }
    Ok(Some(world))
}

/// Persist the joiner's copy of a joined world for delta rejoin.
pub fn save_guest_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(GUEST_WORLD_FILE), &world.export_snapshot())
}

/// Load the joiner's cached world document, if any.
pub fn load_guest_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    load_doc(&state_dir.join(GUEST_WORLD_FILE))
}

fn load_doc(path: &Path) -> Result<Option<WorldDoc>, BoxError> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let world = WorldDoc::from_doc(loro::LoroDoc::new());
    world
        .import_snapshot_as_guest(&bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // from_doc read the owner before import; re-wrap so owner/editors
    // reflect the loaded document.
    Ok(Some(WorldDoc::from_doc(world.doc().clone())))
}

/// Write via temp file + rename so a crash mid-write cannot truncate
/// the only copy of a world/identity/checkpoint. Appends `.tmp` to the full
/// filename so sibling files with different extensions (`world.loro` vs
/// `world.editors`) never collide on the same temp file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    write_atomic(path, bytes)?;
    set_owner_only(path)
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), BoxError> {
    Ok(())
}

// ---------------------------------------------------------------------------
// Creator DID identity (did:key over Ed25519), BLAKE3 content hashing,
// signed local fallback WASM modules, ownership receipts, and escrow bundles.
// ---------------------------------------------------------------------------

const MODULE_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:wasm-module:v1:";
const RECEIPT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:ownership-receipt:v1:";
const RETIREMENT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:retirement-grant:v1:";

/// Creator or buyer Ed25519 keypair with `did:key` representation.
#[derive(Clone)]
pub struct DidKeypair {
    signing_key: SigningKey,
    did: String,
}

impl DidKeypair {
    /// Creates a deterministic keypair from a 32-byte Ed25519 secret seed.
    pub fn from_secret_bytes(secret: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&secret);
        let did = encode_did_key(signing_key.verifying_key().as_bytes());
        Self { signing_key, did }
    }

    /// Returns the `did:key:z...` string for this keypair.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// Signs arbitrary bytes with this Ed25519 key.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.signing_key.sign(message).to_bytes().to_vec()
    }

    /// Signs a local fallback or archival escrow WASM module for `item_id`.
    pub fn sign_wasm_module(
        &self,
        item_id: impl Into<String>,
        kind: WasmModuleKind,
        version: u32,
        wasm_bytes: Vec<u8>,
    ) -> SignedWasmModule {
        let item_id = item_id.into();
        let blake3_hash = *blake3::hash(&wasm_bytes).as_bytes();
        let payload = module_signing_payload(&item_id, kind, version, &blake3_hash);
        let signature = self.sign(&payload);
        SignedWasmModule {
            item_id,
            kind,
            version,
            creator_did: self.did.clone(),
            blake3_hash,
            wasm_bytes,
            signature,
        }
    }

    /// Mints a DID-signed ownership receipt binding `item_id` to `buyer_did`.
    pub fn sign_ownership_receipt(
        &self,
        item_id: impl Into<String>,
        buyer_did: impl Into<String>,
        issued_at_ms: u64,
    ) -> OwnershipReceipt {
        let item_id = item_id.into();
        let buyer_did = buyer_did.into();
        let payload = receipt_signing_payload(&item_id, &buyer_did, issued_at_ms);
        let signature = self.sign(&payload);
        OwnershipReceipt {
            item_id,
            creator_did: self.did.clone(),
            buyer_did,
            issued_at_ms,
            signature,
        }
    }

    /// Signs a permanent local fallback escrow retirement grant for an archival module.
    pub fn sign_retirement_grant(
        &self,
        item_id: impl Into<String>,
        archival_module_hash: [u8; 32],
        buyer_did: Option<String>,
        effective_after_ms: u64,
        reason: impl Into<String>,
    ) -> RetirementGrant {
        let item_id = item_id.into();
        let reason = reason.into();
        let payload = retirement_signing_payload(
            &item_id,
            &archival_module_hash,
            buyer_did.as_deref(),
            effective_after_ms,
            &reason,
        );
        let signature = self.sign(&payload);
        RetirementGrant {
            item_id,
            creator_did: self.did.clone(),
            archival_module_hash,
            buyer_did,
            effective_after_ms,
            reason,
            signature,
        }
    }
}

/// Parses a `did:key:z...` string into an Ed25519 verifying key.
pub fn parse_did_key(did: &str) -> Result<VerifyingKey, IdentityError> {
    let encoded = did
        .strip_prefix(DID_KEY_PREFIX)
        .ok_or_else(|| IdentityError::InvalidDidFormat(did.to_string()))?;
    let decoded = bs58::decode(encoded)
        .into_vec()
        .map_err(|_| IdentityError::InvalidDidFormat(did.to_string()))?;
    if decoded.len() != 34 {
        return Err(IdentityError::InvalidDidFormat(did.to_string()));
    }
    if decoded[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(IdentityError::UnsupportedMulticodec);
    }
    let key_bytes: [u8; 32] = decoded[2..34]
        .try_into()
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&key_bytes).map_err(|_| IdentityError::InvalidPublicKey)
}

fn verify_signature(
    did: &str,
    message: &[u8],
    signature_bytes: &[u8],
) -> Result<(), IdentityError> {
    let verifying_key = parse_did_key(did)?;
    let sig_array: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| IdentityError::InvalidSignatureLength(signature_bytes.len()))?;
    let signature = Signature::from_bytes(&sig_array);
    verifying_key
        .verify(message, &signature)
        .map_err(|_| IdentityError::SignatureVerificationFailed(did.to_string()))
}

fn module_signing_payload(
    item_id: &str,
    kind: WasmModuleKind,
    version: u32,
    blake3_hash: &[u8; 32],
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(MODULE_SIGN_DOMAIN);
    payload.extend_from_slice(item_id.as_bytes());
    payload.push(0);
    payload.push(match kind {
        WasmModuleKind::LocalFallback => 1,
        WasmModuleKind::EscrowArchival => 2,
    });
    payload.extend_from_slice(&version.to_le_bytes());
    payload.extend_from_slice(blake3_hash);
    payload
}

fn receipt_signing_payload(item_id: &str, buyer_did: &str, issued_at_ms: u64) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(RECEIPT_SIGN_DOMAIN);
    payload.extend_from_slice(item_id.as_bytes());
    payload.push(0);
    payload.extend_from_slice(buyer_did.as_bytes());
    payload.push(0);
    payload.extend_from_slice(&issued_at_ms.to_le_bytes());
    payload
}

fn retirement_signing_payload(
    item_id: &str,
    archival_hash: &[u8; 32],
    buyer_did: Option<&str>,
    effective_after_ms: u64,
    reason: &str,
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(RETIREMENT_SIGN_DOMAIN);
    payload.extend_from_slice(item_id.as_bytes());
    payload.push(0);
    payload.extend_from_slice(archival_hash);
    payload.push(0);
    if let Some(buyer) = buyer_did {
        payload.extend_from_slice(buyer.as_bytes());
    }
    payload.push(0);
    payload.extend_from_slice(&effective_after_ms.to_le_bytes());
    payload.extend_from_slice(reason.as_bytes());
    payload
}

/// Distinguishes a compact local fallback module from a permanent archival escrow module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WasmModuleKind {
    LocalFallback,
    EscrowArchival,
}

/// A BLAKE3-addressed, creator-DID-signed WebAssembly module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedWasmModule {
    pub item_id: String,
    pub kind: WasmModuleKind,
    pub version: u32,
    pub creator_did: String,
    pub blake3_hash: [u8; 32],
    pub wasm_bytes: Vec<u8>,
    pub signature: Vec<u8>,
}

impl SignedWasmModule {
    /// Verifies non-empty bytecode, expected item/creator/kind binding, BLAKE3 digest,
    /// and Ed25519 signature against `expected_creator_did`.
    pub fn verify(
        &self,
        expected_item_id: &str,
        expected_creator_did: &str,
        expected_kind: WasmModuleKind,
    ) -> Result<(), IdentityError> {
        if self.wasm_bytes.is_empty() {
            return Err(IdentityError::EmptyModuleBytes);
        }
        if self.item_id != expected_item_id {
            return Err(IdentityError::ItemIdMismatch {
                expected: expected_item_id.to_string(),
                actual: self.item_id.clone(),
            });
        }
        if self.creator_did != expected_creator_did {
            return Err(IdentityError::CreatorDidMismatch {
                expected: expected_creator_did.to_string(),
                actual: self.creator_did.clone(),
            });
        }
        if self.kind != expected_kind {
            return Err(IdentityError::ModuleKindMismatch {
                expected: expected_kind,
                actual: self.kind,
            });
        }
        let computed = *blake3::hash(&self.wasm_bytes).as_bytes();
        if computed != self.blake3_hash {
            return Err(IdentityError::ContentHashMismatch);
        }
        let payload =
            module_signing_payload(&self.item_id, self.kind, self.version, &self.blake3_hash);
        verify_signature(expected_creator_did, &payload, &self.signature)
    }
}

/// Verifiable ownership receipt signed by the creator and bound to a buyer DID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipReceipt {
    pub item_id: String,
    pub creator_did: String,
    pub buyer_did: String,
    pub issued_at_ms: u64,
    pub signature: Vec<u8>,
}

impl OwnershipReceipt {
    pub fn verify(
        &self,
        expected_item_id: &str,
        expected_creator_did: &str,
        expected_buyer_did: &str,
    ) -> Result<(), IdentityError> {
        if self.item_id != expected_item_id {
            return Err(IdentityError::ItemIdMismatch {
                expected: expected_item_id.to_string(),
                actual: self.item_id.clone(),
            });
        }
        if self.creator_did != expected_creator_did {
            return Err(IdentityError::CreatorDidMismatch {
                expected: expected_creator_did.to_string(),
                actual: self.creator_did.clone(),
            });
        }
        if self.buyer_did != expected_buyer_did {
            return Err(IdentityError::OwnershipReceiptRequired(
                expected_buyer_did.to_string(),
            ));
        }
        let payload = receipt_signing_payload(&self.item_id, &self.buyer_did, self.issued_at_ms);
        verify_signature(expected_creator_did, &payload, &self.signature)
    }
}

/// Creator-signed grant authorizing permanent local archival execution upon retirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetirementGrant {
    pub item_id: String,
    pub creator_did: String,
    pub archival_module_hash: [u8; 32],
    /// When `Some`, only the holder of a matching signed `OwnershipReceipt` may activate.
    pub buyer_did: Option<String>,
    pub effective_after_ms: u64,
    pub reason: String,
    pub signature: Vec<u8>,
}

/// Optional DID-verified escrow bundle granting permanent local fallback rights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscrowBundle {
    pub archival_module: SignedWasmModule,
    pub retirement_grant: RetirementGrant,
}

impl EscrowBundle {
    /// Verifies the escrow bundle's retirement grant, archival WASM module,
    /// effective timestamp, and (if buyer-bound) the buyer's ownership receipt.
    pub fn verify(
        &self,
        expected_item_id: &str,
        expected_creator_did: &str,
        ownership_receipt: Option<&OwnershipReceipt>,
        now_ms: u64,
    ) -> Result<(), IdentityError> {
        if self.retirement_grant.item_id != expected_item_id {
            return Err(IdentityError::ItemIdMismatch {
                expected: expected_item_id.to_string(),
                actual: self.retirement_grant.item_id.clone(),
            });
        }
        if self.retirement_grant.creator_did != expected_creator_did {
            return Err(IdentityError::CreatorDidMismatch {
                expected: expected_creator_did.to_string(),
                actual: self.retirement_grant.creator_did.clone(),
            });
        }
        if now_ms < self.retirement_grant.effective_after_ms {
            return Err(IdentityError::EscrowNotYetEffective {
                effective_after_ms: self.retirement_grant.effective_after_ms,
                now_ms,
            });
        }
        self.archival_module.verify(
            expected_item_id,
            expected_creator_did,
            WasmModuleKind::EscrowArchival,
        )?;
        if self.archival_module.blake3_hash != self.retirement_grant.archival_module_hash {
            return Err(IdentityError::ContentHashMismatch);
        }
        let grant_payload = retirement_signing_payload(
            &self.retirement_grant.item_id,
            &self.retirement_grant.archival_module_hash,
            self.retirement_grant.buyer_did.as_deref(),
            self.retirement_grant.effective_after_ms,
            &self.retirement_grant.reason,
        );
        verify_signature(
            expected_creator_did,
            &grant_payload,
            &self.retirement_grant.signature,
        )?;
        if let Some(required_buyer) = &self.retirement_grant.buyer_did {
            let receipt = ownership_receipt
                .ok_or_else(|| IdentityError::OwnershipReceiptRequired(required_buyer.clone()))?;
            receipt.verify(expected_item_id, expected_creator_did, required_buyer)?;
        }
        Ok(())
    }
}

/// Interactive item package manifest validated before activation.
///
/// Every interactive item MUST include a DID-signed local fallback WASM module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveItemPackage {
    pub item_id: String,
    pub display_name: String,
    pub creator_did: String,
    /// Optional remote `iroh` endpoint ID hosting proprietary remote WASM logic.
    pub remote_endpoint_id: Option<String>,
    /// Required DID-signed local fallback WASM module for safe degraded operation.
    pub fallback_module: Option<SignedWasmModule>,
    /// Optional creator-signed ownership receipt tied to the buyer's DID.
    pub ownership_receipt: Option<OwnershipReceipt>,
    /// Optional DID-verified escrow bundle for permanent creator retirement.
    pub escrow_bundle: Option<EscrowBundle>,
}

impl InteractiveItemPackage {
    /// Validates that the package includes a verified DID-signed local fallback WASM module.
    pub fn validate(&self) -> Result<&SignedWasmModule, IdentityError> {
        let fallback = self
            .fallback_module
            .as_ref()
            .ok_or_else(|| IdentityError::MissingFallbackModule(self.item_id.clone()))?;
        fallback.verify(
            &self.item_id,
            &self.creator_did,
            WasmModuleKind::LocalFallback,
        )?;
        Ok(fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn did_key_round_trip_and_signature_verify() {
        let kp = IdentityKeypair::from_seed([7u8; 32]);
        assert!(kp.did_str().starts_with("did:key:z"));
        let vk = did_to_verifying_key(kp.did_str()).expect("valid did:key");
        assert_eq!(vk.to_bytes(), kp.public_key_bytes());

        let sig = kp.sign_domain(b"test-domain:", b"hello world");
        assert!(verify_domain(kp.did_str(), b"test-domain:", b"hello world", &sig).is_ok());
        assert!(verify_domain(kp.did_str(), b"other-domain:", b"hello world", &sig).is_err());
        assert!(verify_domain(kp.did_str(), b"test-domain:", b"tampered", &sig).is_err());
    }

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

    fn temp_state(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linkpoint-worlds-b2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_stable_across_restarts_and_key_owner_only() {
        let dir = temp_state("identity");
        let first = Identity::load_or_create(&dir, Some("Joe's traveler")).unwrap();
        let id = first.id();
        assert_eq!(first.display_name, "Joe's traveler");
        drop(first);

        // "Restart": same state dir must yield the same identity + name.
        let second = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(second.id(), id);
        assert_eq!(second.display_name, "Joe's traveler");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(IDENTITY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secret key must be owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosted_world_and_editors_survive_restart() {
        use crate::manifold::Manifold;
        use crate::terrain::PlanetParams;

        let dir = temp_state("world");
        let identity = Identity::load_or_create(&dir, None).unwrap();
        let mut world = WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            "My World",
            &identity.id(),
        );
        world
            .spawn_object(
                None,
                "blake3:aa",
                [0.0, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &identity.id(),
            )
            .unwrap();
        world.grant_editor("editor-peer-id");
        save_hosted_world(&dir, &world).unwrap();
        drop(world);

        let loaded = load_hosted_world(&dir).unwrap().expect("world persisted");
        assert_eq!(loaded.scene_entity_count(), 1);
        assert_eq!(loaded.owner(), identity.id());
        assert!(loaded.can_write("editor-peer-id"), "editor grant restored");
        assert!(!loaded.can_write("some-guest"));
        assert!(!dir.join("world.tmp").exists());
        assert!(!dir.join("world.loro.tmp").exists());
        assert!(!dir.join("world.editors.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hosted_world_persister_coalesces_bursts_and_flushes_final_state() {
        use crate::manifold::Manifold;
        use crate::terrain::PlanetParams;

        let dir = temp_state("persister-burst");
        let identity = Identity::load_or_create(&dir, None).unwrap();
        let mut world = WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            "Burst World",
            &identity.id(),
        );
        world.grant_editor("burst-editor");
        let world = Arc::new(tokio::sync::Mutex::new(world));
        let persister = HostedWorldPersister::spawn(dir.clone(), Arc::clone(&world));
        let on_change = persister.on_change_callback();

        const BURST: usize = 30;
        for i in 0..BURST {
            {
                let w = world.lock().await;
                w.spawn_object(
                    None,
                    &format!("blake3:{i:064x}"),
                    [i as f64, 65.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                    [1.0; 3],
                    &identity.id(),
                )
                .unwrap();
            }
            on_change();
        }

        persister.flush().await.unwrap();
        assert!(
            persister.saves_completed() >= 1 && persister.saves_completed() < BURST as u64,
            "expected coalesced saves (< {BURST}), got {}",
            persister.saves_completed()
        );

        let loaded = load_hosted_world(&dir).unwrap().expect("flushed world");
        assert_eq!(loaded.scene_entity_count(), BURST);
        assert!(loaded.can_write("burst-editor"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn player_profile_migrates_legacy_profile_name_without_overwriting_valid_json() {
        let dir = temp_state("profile-migration");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PROFILE_FILE), "Legacy Explorer\n").unwrap();

        let id1 = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(id1.display_name, "Legacy Explorer");
        assert_eq!(id1.profile.version, PLAYER_PROFILE_VERSION);
        assert_eq!(id1.profile.bio, "");
        assert_eq!(id1.profile.default_avatar_preset_idx, 0);
        assert!(dir.join(PROFILE_JSON_FILE).exists());

        // Update profile.json with richer fields, then change legacy profile.name.
        let updated = PlayerProfile::new("Updated Name".into(), "Builder & explorer".into(), 2);
        updated.save_to_dir(&dir).unwrap();
        std::fs::write(dir.join(PROFILE_FILE), "Stale Legacy Name\n").unwrap();

        // Reloading must NOT overwrite valid profile.json with legacy profile.name.
        let id2 = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(id2.display_name, "Updated Name");
        assert_eq!(id2.profile.bio, "Builder & explorer");
        assert_eq!(id2.profile.default_avatar_preset_idx, 2);

        // CLI display_name override updates display_name while preserving bio & avatar preset.
        let id3 = Identity::load_or_create(&dir, Some("CLI Override")).unwrap();
        assert_eq!(id3.display_name, "CLI Override");
        assert_eq!(id3.profile.bio, "Builder & explorer");
        assert_eq!(id3.profile.default_avatar_preset_idx, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn player_profile_sanitizes_control_chars_and_bounds_lengths() {
        let long_name = format!("  {}\n\t{}  ", "A".repeat(40), "B".repeat(40));
        let long_bio = format!("Hello\r\nWorld {}", "x".repeat(320));
        let profile = PlayerProfile::new(long_name, long_bio, 1);
        assert_eq!(profile.display_name.chars().count(), MAX_PROFILE_NAME_LEN);
        assert!(!profile.display_name.chars().any(char::is_control));
        assert_eq!(profile.bio.chars().count(), MAX_PROFILE_BIO_LEN);
        assert!(!profile.bio.chars().any(char::is_control));
        assert_eq!(profile.default_avatar_preset_idx, 1);
    }
}
