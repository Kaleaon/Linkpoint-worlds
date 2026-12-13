//! Creator DID identity (`did:key` over Ed25519), BLAKE3 content hashing,
//! signed local fallback WASM modules, ownership receipts, and retirement escrow
//! bundles.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Multicodec prefix for Ed25519 public keys (`0xed 0x01`) per `did:key` spec.
const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const DID_KEY_PREFIX: &str = "did:key:z";
const MODULE_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:wasm-module:v1:";
const RECEIPT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:ownership-receipt:v1:";
const RETIREMENT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds:retirement-grant:v1:";

/// Cryptographic and package-validation errors.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum IdentityError {
    #[error("invalid did:key format: {0}")]
    InvalidDidFormat(String),
    #[error("unsupported multicodec prefix in did:key")]
    UnsupportedMulticodec,
    #[error("invalid Ed25519 public key bytes")]
    InvalidPublicKey,
    #[error("invalid signature length: expected 64 bytes, got {0}")]
    InvalidSignatureLength(usize),
    #[error("signature verification failed for DID {0}")]
    SignatureVerificationFailed(String),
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
        let did = encode_did_key(&signing_key.verifying_key());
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

/// Encodes an Ed25519 verifying key into `did:key:z...`.
pub fn encode_did_key(verifying_key: &VerifyingKey) -> String {
    let mut prefixed = Vec::with_capacity(34);
    prefixed.extend_from_slice(&ED25519_MULTICODEC_PREFIX);
    prefixed.extend_from_slice(verifying_key.as_bytes());
    format!("{DID_KEY_PREFIX}{}", bs58::encode(prefixed).into_string())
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
