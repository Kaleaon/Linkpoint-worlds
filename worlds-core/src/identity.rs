use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::AssetError;

const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const RECEIPT_DOMAIN: &[u8] = b"linkpoint-worlds:buyer-receipt:v1";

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

/// Ed25519 identity keypair used by creators, viewers, and license authorities.
pub struct IdentityKeypair {
    signing_key: SigningKey,
}

impl IdentityKeypair {
    /// Generates a fresh random Ed25519 identity keypair.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self { signing_key }
    }

    /// Creates a deterministic identity keypair from a 32-byte seed (useful in tests).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        Self { signing_key }
    }

    /// Returns the 32-byte Ed25519 public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Returns the `did:key:z...` string representing this identity.
    pub fn did(&self) -> String {
        encode_did_key(&self.public_key_bytes())
    }

    /// Signs a message with this Ed25519 keypair.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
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
