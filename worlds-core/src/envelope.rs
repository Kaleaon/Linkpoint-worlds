use iroh::{EndpointId, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::acl::CapabilityToken;

/// Wire message tags shared by `planet-mvp` and `planet-gossip-mvp`.
pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SYNC_REQ: u8 = 0x03;
pub const MSG_CAPABILITY_GRANT: u8 = 0x04;
pub const MSG_CHECKPOINT_RESTORE: u8 = 0x05;

const ENVELOPE_DOMAIN: &[u8] = b"linkpoint-worlds:signed-diff-envelope:v1";

/// Maximum accepted diff payload size (8 MiB) to guard against memory exhaustion.
pub const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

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
