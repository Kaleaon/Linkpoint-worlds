use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::AssetError;
use crate::glb::VolatileMesh;
use crate::identity::{sig_serde, verify_did_signature, IdentityKeypair};
use crate::watermark::compute_perceptual_3d_hash;

pub const BLOB_MAGIC: [u8; 4] = *b"LPWA";
pub const BLOB_VERSION: u16 = 1;
const BLOB_SIG_DOMAIN: &[u8] = b"linkpoint-worlds:encrypted-base-blob:v1";

/// Content-addressed 32-byte BLAKE3 hash compatible with `iroh-blobs` and `LoroTree`'s `asset_hash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AssetHash(pub [u8; 32]);

impl AssetHash {
    pub fn compute(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> Result<Self, AssetError> {
        let raw = hex::decode(s)
            .map_err(|e| AssetError::InvalidFormat(format!("invalid hex asset_hash: {e}")))?;
        if raw.len() != 32 {
            return Err(AssetError::InvalidFormat(format!(
                "asset_hash must be 32 bytes, got {}",
                raw.len()
            )));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        Ok(Self(arr))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AssetFormat {
    Glb,
    Fbx,
}

/// Authenticated metadata header stored inside every shared encrypted base blob.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedBlobHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub creator_did: String,
    pub creator_public_key: [u8; 32],
    pub aead_nonce: [u8; 12],
    pub plaintext_len: u64,
    pub format: AssetFormat,
    pub perceptual_hash: [u8; 32],
    pub created_at_unix: u64,
}

/// Shared encrypted base blob distributed once by origin and cached by peers via `iroh-blobs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedAssetBlob {
    pub header: EncryptedBlobHeader,
    pub ciphertext: Vec<u8>,
    #[serde(with = "sig_serde")]
    pub creator_signature: [u8; 64],
}

/// Proof that an `EncryptedAssetBlob`'s creator DID signature has been verified over its
/// canonically serialized header and ciphertext, carrying the serialized header bytes for
/// reuse as AEAD AAD.
pub(crate) struct VerifiedBlobHeader {
    header_bytes: Vec<u8>,
}

/// Output of the creator upload pipeline: one shared encrypted blob, its BLAKE3 `asset_hash`,
/// and the random 32-byte Content Encryption Key (CEK) retained by the creator / license authority.
pub struct PublishedAsset {
    pub asset_hash: AssetHash,
    pub serialized_blob: Vec<u8>,
    pub content_encryption_key: Zeroizing<[u8; 32]>,
    pub perceptual_hash: [u8; 32],
}

impl EncryptedAssetBlob {
    /// Serializes the encrypted base blob into canonical binary bytes for `iroh-blobs` storage.
    pub fn to_bytes(&self) -> Result<Vec<u8>, AssetError> {
        bincode::serialize(self).map_err(|e| AssetError::Serialization(e.to_string()))
    }

    /// Deserializes an encrypted base blob from `iroh-blobs` bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AssetError> {
        let blob: Self = bincode::deserialize(bytes)
            .map_err(|e| AssetError::InvalidFormat(format!("invalid encrypted blob: {e}")))?;
        if blob.header.magic != BLOB_MAGIC {
            return Err(AssetError::InvalidFormat(
                "invalid encrypted blob magic".into(),
            ));
        }
        if blob.header.version != BLOB_VERSION {
            return Err(AssetError::InvalidFormat(format!(
                "unsupported encrypted blob version {}",
                blob.header.version
            )));
        }
        Ok(blob)
    }

    /// Verifies the creator's DID and Ed25519 signature over the canonical header and ciphertext.
    ///
    /// MUST be called before decrypting or rendering any geometry.
    pub fn verify_creator_signature(&self) -> Result<(), AssetError> {
        self.verify_creator_signature_with_header().map(|_| ())
    }

    /// Verifies the creator's DID and Ed25519 signature once and returns the canonically
    /// serialized header bytes for reuse as AEAD AAD during decryption.
    pub(crate) fn verify_creator_signature_with_header(
        &self,
    ) -> Result<VerifiedBlobHeader, AssetError> {
        let header_bytes = bincode::serialize(&self.header)
            .map_err(|e| AssetError::Serialization(e.to_string()))?;
        let digest = Self::signing_digest(&header_bytes, &self.ciphertext);
        verify_did_signature(
            &self.header.creator_did,
            &self.header.creator_public_key,
            &digest,
            &self.creator_signature,
        )?;
        Ok(VerifiedBlobHeader { header_bytes })
    }

    /// Decrypts the ciphertext exclusively into a `Zeroizing<Vec<u8>>` buffer in volatile RAM.
    ///
    /// Enforces creator DID signature verification before attempting AEAD decryption.
    pub fn decrypt_in_ram(&self, cek: &[u8; 32]) -> Result<Zeroizing<Vec<u8>>, AssetError> {
        let verified_header = self.verify_creator_signature_with_header()?;
        self.decrypt_in_ram_with_verified_header(cek, &verified_header)
    }

    /// Decrypts the ciphertext exclusively into a `Zeroizing<Vec<u8>>` buffer in volatile RAM
    /// using a header whose creator DID signature was already verified.
    pub(crate) fn decrypt_in_ram_with_verified_header(
        &self,
        cek: &[u8; 32],
        verified_header: &VerifiedBlobHeader,
    ) -> Result<Zeroizing<Vec<u8>>, AssetError> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(cek));
        let nonce = Nonce::from_slice(&self.header.aead_nonce);
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &self.ciphertext,
                    aad: &verified_header.header_bytes,
                },
            )
            .map_err(|_| AssetError::BlobDecryptionFailed)?;

        Ok(Zeroizing::new(plaintext))
    }

    fn signing_digest(header_bytes: &[u8], ciphertext: &[u8]) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(BLOB_SIG_DOMAIN);
        hasher.update(&(header_bytes.len() as u64).to_le_bytes());
        hasher.update(header_bytes);
        hasher.update(&(ciphertext.len() as u64).to_le_bytes());
        hasher.update(ciphertext);
        *hasher.finalize().as_bytes()
    }
}

/// Creator upload pipeline: encrypts each UGC mesh once with a random CEK and computes one
/// shared BLAKE3 `asset_hash` for P2P deduplication.
pub struct CreatorUploadPipeline;

impl CreatorUploadPipeline {
    /// Encrypts a `.glb` mesh once, signs the encrypted base blob with the creator's DID, and
    /// returns the serialized blob, shared BLAKE3 `asset_hash`, and CEK.
    pub fn publish_glb(
        creator: &IdentityKeypair,
        glb_bytes: &[u8],
        created_at_unix: u64,
    ) -> Result<PublishedAsset, AssetError> {
        // Parse mesh in RAM to compute the perceptual 3D geometry hash for leak matching.
        let mesh = VolatileMesh::from_glb_bytes(glb_bytes)?;
        let perceptual_hash = compute_perceptual_3d_hash(&mesh.positions);

        let mut cek = Zeroizing::new([0u8; 32]);
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut *cek);
        rand::thread_rng().fill_bytes(&mut nonce_bytes);

        let header = EncryptedBlobHeader {
            magic: BLOB_MAGIC,
            version: BLOB_VERSION,
            creator_did: creator.did(),
            creator_public_key: creator.public_key_bytes(),
            aead_nonce: nonce_bytes,
            plaintext_len: glb_bytes.len() as u64,
            format: AssetFormat::Glb,
            perceptual_hash,
            created_at_unix,
        };

        let header_bytes =
            bincode::serialize(&header).map_err(|e| AssetError::Serialization(e.to_string()))?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*cek));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: glb_bytes,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| AssetError::EncryptionFailed)?;

        let digest = EncryptedAssetBlob::signing_digest(&header_bytes, &ciphertext);
        let creator_signature = creator.sign(&digest);

        let blob = EncryptedAssetBlob {
            header,
            ciphertext,
            creator_signature,
        };
        let serialized_blob = blob.to_bytes()?;
        let asset_hash = AssetHash::compute(&serialized_blob);

        Ok(PublishedAsset {
            asset_hash,
            serialized_blob,
            content_encryption_key: cek,
            perceptual_hash,
        })
    }
}
