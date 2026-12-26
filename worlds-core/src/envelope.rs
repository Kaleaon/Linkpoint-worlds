use std::collections::HashMap;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use iroh::{EndpointId, SecretKey, Signature};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::Zeroizing;

use crate::acl::CapabilityToken;
use crate::blob::AssetHash;
use crate::error::AssetError;
use crate::identity::{
    sig_serde, verify_did_signature, BuyerReceipt, IdentityKeypair, ViewerSessionKeypair,
};
use crate::watermark::WatermarkPatch;

/// Wire message tags shared by `planet-mvp` and `planet-gossip-mvp`.
pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SYNC_REQ: u8 = 0x03;
pub const MSG_CAPABILITY_GRANT: u8 = 0x04;
pub const MSG_CHECKPOINT_RESTORE: u8 = 0x05;

const ENVELOPE_DOMAIN: &[u8] = b"linkpoint-worlds:signed-diff-envelope:v1";

/// Maximum accepted diff payload size (8 MiB) to guard against memory exhaustion.
pub const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

/// Maximum serialized metadata overhead (author ID, signature, optional capability token, framing)
/// allowed on top of `MAX_DIFF_BYTES` before rejecting an incoming CRDT envelope frame.
pub const MAX_ENVELOPE_OVERHEAD: usize = 4096;

/// Strict upper bound for an encoded `SignedDiffEnvelope` frame payload before decoding.
pub const MAX_CRDT_ENVELOPE_FRAME_BYTES: usize = MAX_DIFF_BYTES + MAX_ENVELOPE_OVERHEAD;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffKind {
    /// Regular incremental CRDT update (`scene` / `terrain` edits).
    IncrementalDiff,
    /// Host-only ACL update (role promotion or revocation + epoch increment).
    AclUpdate,
    /// Host-only authoritative full snapshot (e.g. in response to `MSG_SYNC_REQ`).
    AuthoritativeSnapshot,
    /// Host-only checkpoint rollback snapshot that atomically replaces world state.
    CheckpointRestore,
}

impl DiffKind {
    fn tag(self) -> u8 {
        match self {
            DiffKind::IncrementalDiff => 1,
            DiffKind::AclUpdate => 2,
            DiffKind::AuthoritativeSnapshot => 3,
            DiffKind::CheckpointRestore => 4,
        }
    }

    pub fn requires_host(self) -> bool {
        !matches!(self, DiffKind::IncrementalDiff)
    }
}

#[derive(Debug, Error)]
pub enum EnvelopeError {
    #[error("failed to serialize envelope: {0}")]
    Encode(#[from] postcard::Error),
    #[error("envelope signature verification failed")]
    InvalidSignature,
}

/// Signed envelope carried inside every `MSG_CRDT_DIFF` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedDiffEnvelope {
    pub kind: DiffKind,
    pub author_id: EndpointId,
    pub acl_epoch: u64,
    pub capability: Option<CapabilityToken>,
    pub diff_bytes: Vec<u8>,
    pub signature: Signature,
}

impl SignedDiffEnvelope {
    /// Canonical domain-separated signing payload covering all envelope fields.
    /// Hashes `diff_bytes` and optional capability token with BLAKE3 for fixed-cost signing.
    pub fn signing_bytes(
        kind: DiffKind,
        author_id: &EndpointId,
        acl_epoch: u64,
        capability: Option<&CapabilityToken>,
        diff_bytes: &[u8],
    ) -> Vec<u8> {
        let diff_hash = blake3::hash(diff_bytes);
        let cap_hash = match capability {
            Some(tok) => {
                let encoded = tok.encode().unwrap_or_default();
                blake3::hash(&encoded)
            }
            None => blake3::hash(&[]),
        };

        let mut buf = Vec::with_capacity(ENVELOPE_DOMAIN.len() + 1 + 32 + 8 + 1 + 32 + 32);
        buf.extend_from_slice(ENVELOPE_DOMAIN);
        buf.push(kind.tag());
        buf.extend_from_slice(author_id.as_bytes());
        buf.extend_from_slice(&acl_epoch.to_le_bytes());
        buf.push(u8::from(capability.is_some()));
        buf.extend_from_slice(cap_hash.as_bytes());
        buf.extend_from_slice(diff_hash.as_bytes());
        buf
    }

    /// Create and sign an envelope with `author_secret`.
    pub fn sign(
        author_secret: &SecretKey,
        kind: DiffKind,
        acl_epoch: u64,
        capability: Option<CapabilityToken>,
        diff_bytes: Vec<u8>,
    ) -> Self {
        let author_id = author_secret.public();
        let payload = Self::signing_bytes(
            kind,
            &author_id,
            acl_epoch,
            capability.as_ref(),
            &diff_bytes,
        );
        let signature = author_secret.sign(&payload);
        Self {
            kind,
            author_id,
            acl_epoch,
            capability,
            diff_bytes,
            signature,
        }
    }

    /// Verify the author's Ed25519 signature over the envelope contents.
    pub fn verify_signature(&self) -> Result<(), EnvelopeError> {
        let payload = Self::signing_bytes(
            self.kind,
            &self.author_id,
            self.acl_epoch,
            self.capability.as_ref(),
            &self.diff_bytes,
        );
        self.author_id
            .verify(&payload, &self.signature)
            .map_err(|_| EnvelopeError::InvalidSignature)
    }

    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_allocvec(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }

    /// Encode with leading `MSG_CRDT_DIFF` tag byte for wire framing.
    pub fn encode_framed(&self) -> Result<Vec<u8>, postcard::Error> {
        let body = self.encode()?;
        let mut framed = Vec::with_capacity(1 + body.len());
        framed.push(MSG_CRDT_DIFF);
        framed.extend_from_slice(&body);
        Ok(framed)
    }
}

/// Hard upper bound for per-viewer license envelopes (4 KB).
pub const MAX_ENVELOPE_BYTES: usize = 4096;
const ENVELOPE_SIG_DOMAIN: &[u8] = b"linkpoint-worlds:license-envelope:v1";
const ENVELOPE_HKDF_INFO: &[u8] = b"linkpoint-worlds:cek-wrap:v1";
const WATERMARK_ID_DOMAIN: &[u8] = b"linkpoint-worlds:watermark-id:v1";
const WATERMARK_SEED_DOMAIN: &[u8] = b"linkpoint-worlds:watermark-seed:v1";

/// Unsigned payload of a short-lived, viewer-bound `LicenseEnvelope`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LicenseEnvelopePayload {
    pub asset_hash: [u8; 32],
    pub viewer_did: String,
    pub buyer_receipt_id: String,
    pub issued_at_unix: u64,
    pub expires_at_unix: u64,
    pub ephemeral_x25519_pk: [u8; 32],
    pub cek_nonce: [u8; 12],
    pub wrapped_cek: Vec<u8>,
    pub watermark_patch: WatermarkPatch,
    pub authority_did: String,
    pub authority_public_key: [u8; 32],
}

/// Short-lived, signed per-viewer license envelope (< 4 KB) wrapping the CEK under the viewer's
/// ephemeral session key and carrying the viewer-specific watermark patch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LicenseEnvelope {
    pub payload: LicenseEnvelopePayload,
    #[serde(with = "sig_serde")]
    pub authority_signature: [u8; 64],
}

/// Forensic issuance record kept by the license authority to resolve extracted watermark IDs
/// back to the viewer DID and buyer receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatermarkIssuanceRecord {
    pub watermark_id: u128,
    pub asset_hash: AssetHash,
    pub viewer_did: String,
    pub buyer_receipt_id: String,
    pub issued_at_unix: u64,
}

impl LicenseEnvelope {
    /// Serializes the envelope into compact binary bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, AssetError> {
        bincode::serialize(self).map_err(|e| AssetError::Serialization(e.to_string()))
    }

    /// Deserializes an envelope from bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AssetError> {
        bincode::deserialize(bytes)
            .map_err(|e| AssetError::InvalidFormat(format!("invalid license envelope: {e}")))
    }

    /// Verifies the authority DID signature, expiration timestamp, viewer DID, and asset hash,
    /// then unwraps the 32-byte CEK exclusively in volatile RAM using the viewer's session key.
    pub fn verify_and_unwrap_cek(
        &self,
        expected_asset_hash: &AssetHash,
        viewer_did: &str,
        viewer_session: &ViewerSessionKeypair,
        now_unix: u64,
    ) -> Result<Zeroizing<[u8; 32]>, AssetError> {
        // 1. Verify license authority DID signature.
        let payload_bytes = bincode::serialize(&self.payload)
            .map_err(|e| AssetError::Serialization(e.to_string()))?;
        let digest = Self::signing_digest(&payload_bytes);
        verify_did_signature(
            &self.payload.authority_did,
            &self.payload.authority_public_key,
            &digest,
            &self.authority_signature,
        )
        .map_err(|_| AssetError::InvalidAuthoritySignature)?;

        // 2. Verify expiration, viewer binding, and asset hash binding.
        if now_unix > self.payload.expires_at_unix {
            return Err(AssetError::EnvelopeExpired {
                expires_at_unix: self.payload.expires_at_unix,
                now_unix,
            });
        }
        if self.payload.viewer_did != viewer_did {
            return Err(AssetError::EnvelopeViewerMismatch {
                expected: viewer_did.to_string(),
                actual: self.payload.viewer_did.clone(),
            });
        }
        if &self.payload.asset_hash != expected_asset_hash.as_bytes() {
            return Err(AssetError::EnvelopeAssetMismatch {
                expected: expected_asset_hash.to_hex(),
                actual: hex::encode(self.payload.asset_hash),
            });
        }

        // 3. Derive KEK via X25519 ECDH + HKDF-SHA256 bound to envelope context.
        let shared_secret =
            Zeroizing::new(viewer_session.diffie_hellman(&self.payload.ephemeral_x25519_pk));
        let kek = derive_kek(
            &shared_secret,
            &self.payload.asset_hash,
            &self.payload.viewer_did,
            self.payload.expires_at_unix,
        );

        let aad = cek_wrap_aad(
            &self.payload.asset_hash,
            &self.payload.viewer_did,
            &self.payload.buyer_receipt_id,
            self.payload.expires_at_unix,
        );
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*kek));
        let unwrapped = cipher
            .decrypt(
                Nonce::from_slice(&self.payload.cek_nonce),
                Payload {
                    msg: &self.payload.wrapped_cek,
                    aad: &aad,
                },
            )
            .map_err(|_| AssetError::KeyUnwrapFailed)?;

        if unwrapped.len() != 32 {
            return Err(AssetError::KeyUnwrapFailed);
        }
        let mut cek = Zeroizing::new([0u8; 32]);
        cek.copy_from_slice(&unwrapped);
        Ok(cek)
    }

    fn signing_digest(payload_bytes: &[u8]) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(ENVELOPE_SIG_DOMAIN);
        hasher.update(&(payload_bytes.len() as u64).to_le_bytes());
        hasher.update(payload_bytes);
        *hasher.finalize().as_bytes()
    }
}

/// License authority or world host that holds CEKs for hosted UGC assets and issues short-lived,
/// viewer-bound key + watermark envelopes.
pub struct LicenseAuthority {
    identity: IdentityKeypair,
    asset_ceks: HashMap<AssetHash, Zeroizing<[u8; 32]>>,
    watermark_registry: HashMap<u128, WatermarkIssuanceRecord>,
    default_ttl_secs: u64,
    default_watermark_epsilon: f32,
}

impl LicenseAuthority {
    pub fn new(identity: IdentityKeypair, default_ttl_secs: u64) -> Self {
        Self {
            identity,
            asset_ceks: HashMap::new(),
            watermark_registry: HashMap::new(),
            default_ttl_secs,
            default_watermark_epsilon: 5.0e-5,
        }
    }

    pub fn did(&self) -> String {
        self.identity.did()
    }

    /// Registers an asset's CEK with the license authority so it can issue viewer envelopes.
    pub fn register_asset(&mut self, asset_hash: AssetHash, cek: Zeroizing<[u8; 32]>) {
        self.asset_ceks.insert(asset_hash, cek);
    }

    /// Issues a short-lived, viewer-bound `LicenseEnvelope` (< 4 KB) for an authorized viewer.
    ///
    /// If a `BuyerReceipt` is provided, its creator DID signature and `asset_hash` binding are
    /// verified before issuing the envelope.
    pub fn issue_envelope(
        &mut self,
        asset_hash: &AssetHash,
        viewer_did: &str,
        viewer_session_pk: &[u8; 32],
        buyer_receipt: Option<&BuyerReceipt>,
        now_unix: u64,
    ) -> Result<(LicenseEnvelope, Vec<u8>), AssetError> {
        let cek = self
            .asset_ceks
            .get(asset_hash)
            .ok_or_else(|| AssetError::BlobNotFound(asset_hash.to_hex()))?;

        let receipt_id = if let Some(receipt) = buyer_receipt {
            receipt.verify()?;
            if &receipt.asset_hash != asset_hash.as_bytes() {
                return Err(AssetError::InvalidBuyerReceipt);
            }
            receipt.receipt_id.clone()
        } else {
            format!("world-session:{viewer_did}")
        };

        let expires_at_unix = now_unix.saturating_add(self.default_ttl_secs);

        // Wrap CEK under viewer's ephemeral X25519 session public key.
        let authority_ephemeral_sk = X25519StaticSecret::random_from_rng(OsRng);
        let authority_ephemeral_pk = X25519PublicKey::from(&authority_ephemeral_sk).to_bytes();
        let viewer_pk = X25519PublicKey::from(*viewer_session_pk);
        let shared_secret =
            Zeroizing::new(*authority_ephemeral_sk.diffie_hellman(&viewer_pk).as_bytes());

        let kek = derive_kek(
            &shared_secret,
            asset_hash.as_bytes(),
            viewer_did,
            expires_at_unix,
        );

        let mut cek_nonce = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut cek_nonce);
        let aad = cek_wrap_aad(
            asset_hash.as_bytes(),
            viewer_did,
            &receipt_id,
            expires_at_unix,
        );
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*kek));
        let wrapped_cek = cipher
            .encrypt(
                Nonce::from_slice(&cek_nonce),
                Payload {
                    msg: &cek[..],
                    aad: &aad,
                },
            )
            .map_err(|_| AssetError::EncryptionFailed)?;

        // Derive compact watermark ID & seed tied to (viewer_did, receipt_id, asset_hash).
        let watermark_id = derive_watermark_id(
            &self.identity.public_key_bytes(),
            asset_hash.as_bytes(),
            viewer_did,
            &receipt_id,
        );
        let watermark_seed = derive_watermark_seed(
            &self.identity.public_key_bytes(),
            asset_hash.as_bytes(),
            viewer_did,
            &receipt_id,
        );

        let watermark_patch = WatermarkPatch {
            watermark_id,
            watermark_seed,
            amplitude_epsilon: self.default_watermark_epsilon,
        };

        let payload = LicenseEnvelopePayload {
            asset_hash: *asset_hash.as_bytes(),
            viewer_did: viewer_did.to_string(),
            buyer_receipt_id: receipt_id.clone(),
            issued_at_unix: now_unix,
            expires_at_unix,
            ephemeral_x25519_pk: authority_ephemeral_pk,
            cek_nonce,
            wrapped_cek,
            watermark_patch,
            authority_did: self.identity.did(),
            authority_public_key: self.identity.public_key_bytes(),
        };

        let payload_bytes =
            bincode::serialize(&payload).map_err(|e| AssetError::Serialization(e.to_string()))?;
        let digest = LicenseEnvelope::signing_digest(&payload_bytes);
        let authority_signature = self.identity.sign(&digest);

        let envelope = LicenseEnvelope {
            payload,
            authority_signature,
        };
        let serialized = envelope.to_bytes()?;
        if serialized.len() > MAX_ENVELOPE_BYTES {
            return Err(AssetError::EnvelopeTooLarge {
                actual_bytes: serialized.len(),
                max_bytes: MAX_ENVELOPE_BYTES,
            });
        }

        self.watermark_registry.insert(
            watermark_id,
            WatermarkIssuanceRecord {
                watermark_id,
                asset_hash: *asset_hash,
                viewer_did: viewer_did.to_string(),
                buyer_receipt_id: receipt_id,
                issued_at_unix: now_unix,
            },
        );

        Ok((envelope, serialized))
    }

    /// Resolves a forensically extracted `watermark_id` back to the viewer DID and buyer receipt.
    pub fn lookup_watermark(&self, watermark_id: u128) -> Option<&WatermarkIssuanceRecord> {
        self.watermark_registry.get(&watermark_id)
    }
}

fn derive_kek(
    shared_secret: &[u8; 32],
    asset_hash: &[u8; 32],
    viewer_did: &str,
    expires_at_unix: u64,
) -> Zeroizing<[u8; 32]> {
    let mut salt_hasher = blake3::Hasher::new();
    salt_hasher.update(asset_hash);
    salt_hasher.update(viewer_did.as_bytes());
    salt_hasher.update(&expires_at_unix.to_le_bytes());
    let salt = salt_hasher.finalize();

    let hk = Hkdf::<Sha256>::new(Some(salt.as_bytes()), shared_secret);
    let mut kek = Zeroizing::new([0u8; 32]);
    hk.expand(ENVELOPE_HKDF_INFO, &mut *kek)
        .expect("HKDF output length 32 is always valid");
    kek
}

fn cek_wrap_aad(
    asset_hash: &[u8; 32],
    viewer_did: &str,
    buyer_receipt_id: &str,
    expires_at_unix: u64,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + viewer_did.len() + buyer_receipt_id.len() + 8);
    aad.extend_from_slice(asset_hash);
    aad.extend_from_slice(viewer_did.as_bytes());
    aad.extend_from_slice(buyer_receipt_id.as_bytes());
    aad.extend_from_slice(&expires_at_unix.to_le_bytes());
    aad
}

fn derive_watermark_id(
    authority_pk: &[u8; 32],
    asset_hash: &[u8; 32],
    viewer_did: &str,
    receipt_id: &str,
) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(WATERMARK_ID_DOMAIN);
    hasher.update(authority_pk);
    hasher.update(asset_hash);
    hasher.update(viewer_did.as_bytes());
    hasher.update(receipt_id.as_bytes());
    let out = hasher.finalize();
    u128::from_le_bytes(out.as_bytes()[0..16].try_into().unwrap())
}

fn derive_watermark_seed(
    authority_pk: &[u8; 32],
    asset_hash: &[u8; 32],
    viewer_did: &str,
    receipt_id: &str,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(WATERMARK_SEED_DOMAIN);
    hasher.update(authority_pk);
    hasher.update(asset_hash);
    hasher.update(viewer_did.as_bytes());
    hasher.update(receipt_id.as_bytes());
    *hasher.finalize().as_bytes()
}
