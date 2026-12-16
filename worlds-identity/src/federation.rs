//! `iroh-blobs` content-addressed replication of key-state logs, federated
//! world `EndpointId` admission control, and creator provenance / purchase
//! receipt verification across signing key rotations.

use crate::crypto::blake3::blake3_hash;
use crate::crypto::ed25519::{ed25519_verify, Ed25519Keypair};
use crate::key_log::{KeyLogError, KeyStateLog};
use crate::vault::StoredReceipt;
use core::fmt;
use std::collections::HashMap;

const ASSET_PROVENANCE_DOMAIN: &[u8] = b"linkpoint-worlds/asset-provenance/v1\0";
const RECEIPT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds/purchase-receipt/v1\0";

/// Content-addressed blob store abstraction matching `iroh-blobs` (BLAKE3).
pub trait BlobStore {
    fn put_blob(&mut self, data: Vec<u8>) -> [u8; 32];
    fn get_blob(&self, hash: &[u8; 32]) -> Option<&[u8]>;
}

/// In-memory BLAKE3 content-addressed blob store for local/peer replication and tests.
#[derive(Default, Clone)]
pub struct InMemoryBlobStore {
    blobs: HashMap<[u8; 32], Vec<u8>>,
}

impl InMemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl BlobStore for InMemoryBlobStore {
    fn put_blob(&mut self, data: Vec<u8>) -> [u8; 32] {
        let hash = blake3_hash(&data);
        self.blobs.insert(hash, data);
        hash
    }

    fn get_blob(&self, hash: &[u8; 32]) -> Option<&[u8]> {
        self.blobs.get(hash).map(|v| v.as_slice())
    }
}

/// Announcement gossipped across federated worlds / `iroh` peers when a Root
/// DID appends to its key-state log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSyncAnnouncement {
    pub root_did: String,
    pub head_seq: u64,
    pub log_blob_hash: [u8; 32],
}

/// Publish a [`KeyStateLog`] to `iroh-blobs` and produce a sync announcement.
pub fn publish_key_log(store: &mut impl BlobStore, log: &KeyStateLog) -> LogSyncAnnouncement {
    let log_blob_hash = store.put_blob(log.to_bytes());
    LogSyncAnnouncement {
        root_did: log.root_did().to_string(),
        head_seq: log.head_seq(),
        log_blob_hash,
    }
}

/// Signed provenance manifest for a creator-uploaded UGC asset (glTF/GLB).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetProvenance {
    pub creator_root_did: String,
    pub asset_hash: [u8; 32],
    pub license_terms: String,
    pub creator_pubkey: [u8; 32],
    pub issued_at_seq: u64,
    pub issued_at_ts: u64,
    pub signature: [u8; 64],
}

impl AssetProvenance {
    pub fn sign(
        creator_root_did: String,
        asset_bytes: &[u8],
        license_terms: String,
        creator_subkey: &Ed25519Keypair,
        issued_at_seq: u64,
        issued_at_ts: u64,
    ) -> Self {
        let asset_hash = blake3_hash(asset_bytes);
        let msg = provenance_signing_bytes(
            &creator_root_did,
            &asset_hash,
            &license_terms,
            &creator_subkey.public_key(),
            issued_at_seq,
            issued_at_ts,
        );
        let signature = creator_subkey.sign(&msg);
        Self {
            creator_root_did,
            asset_hash,
            license_terms,
            creator_pubkey: creator_subkey.public_key(),
            issued_at_seq,
            issued_at_ts,
            signature,
        }
    }
}

/// Mint a signed purchase receipt bound to the buyer's Root DID and signed by
/// the creator's active creator signing subkey.
pub fn mint_purchase_receipt(
    receipt_id: String,
    buyer_root_did: String,
    creator_root_did: String,
    asset_hash: [u8; 32],
    creator_subkey: &Ed25519Keypair,
    issued_at_seq: u64,
    issued_at_ts: u64,
) -> StoredReceipt {
    let msg = receipt_signing_bytes(
        &receipt_id,
        &buyer_root_did,
        &creator_root_did,
        &asset_hash,
        &creator_subkey.public_key(),
        issued_at_seq,
        issued_at_ts,
    );
    let signature = creator_subkey.sign(&msg);
    StoredReceipt {
        receipt_id,
        buyer_root_did,
        creator_root_did,
        asset_hash,
        creator_pubkey: creator_subkey.public_key(),
        issued_at_seq,
        issued_at_ts,
        signature,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FederationError {
    BlobNotFound,
    KeyLog(KeyLogError),
    UnknownRootDid,
    EndpointRevokedOrUnauthorized,
    InvalidSignature,
    CreatorKeyNotAuthorizedAtIssuance,
    BuyerDidMismatch,
}

impl fmt::Display for FederationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FederationError::BlobNotFound => {
                write!(f, "key-state log blob not found in blob store")
            }
            FederationError::KeyLog(e) => write!(f, "key-state log verification failed: {e}"),
            FederationError::UnknownRootDid => write!(f, "no key-state log synced for Root DID"),
            FederationError::EndpointRevokedOrUnauthorized => {
                write!(
                    f,
                    "device EndpointId is revoked or not authorized for this Root DID"
                )
            }
            FederationError::InvalidSignature => write!(f, "cryptographic signature is invalid"),
            FederationError::CreatorKeyNotAuthorizedAtIssuance => write!(
                f,
                "creator signing key was not authorized at the claimed sequence/timestamp"
            ),
            FederationError::BuyerDidMismatch => {
                write!(f, "purchase receipt is not bound to this player's Root DID")
            }
        }
    }
}

impl std::error::Error for FederationError {}

/// A federated world host or marketplace verifier that replicates Root DID
/// key-state logs over `iroh-blobs`.
#[derive(Default, Clone)]
pub struct FederatedWorldNode {
    logs: HashMap<String, KeyStateLog>,
}

impl FederatedWorldNode {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sync a Root DID's key-state log in a single sync cycle by fetching the
    /// BLAKE3-addressed blob and verifying the full Root-signed hash chain.
    pub fn sync_from_announcement(
        &mut self,
        announcement: &LogSyncAnnouncement,
        store: &impl BlobStore,
    ) -> Result<usize, FederationError> {
        let bytes = store
            .get_blob(&announcement.log_blob_hash)
            .ok_or(FederationError::BlobNotFound)?;
        let incoming = KeyStateLog::from_bytes(bytes).map_err(FederationError::KeyLog)?;
        if incoming.root_did() != announcement.root_did {
            return Err(FederationError::KeyLog(KeyLogError::RootDidMismatch));
        }
        match self.logs.get_mut(&announcement.root_did) {
            Some(existing) => existing
                .merge_from(&incoming)
                .map_err(FederationError::KeyLog),
            None => {
                let len = incoming.entries().len();
                self.logs.insert(announcement.root_did.clone(), incoming);
                Ok(len)
            }
        }
    }

    /// Admit or reject an `iroh` peer connection claiming `(root_did, endpoint_id)`.
    pub fn admit_endpoint(
        &self,
        root_did: &str,
        endpoint_id: &[u8; 32],
    ) -> Result<(), FederationError> {
        let log = self
            .logs
            .get(root_did)
            .ok_or(FederationError::UnknownRootDid)?;
        if log.view().is_device_active(endpoint_id) {
            Ok(())
        } else {
            Err(FederationError::EndpointRevokedOrUnauthorized)
        }
    }

    /// Verify a creator asset provenance manifest against the replicated
    /// key-state log, preserving validity of prior assets across key rotations.
    pub fn verify_asset_provenance(
        &self,
        provenance: &AssetProvenance,
    ) -> Result<(), FederationError> {
        let log = self
            .logs
            .get(&provenance.creator_root_did)
            .ok_or(FederationError::UnknownRootDid)?;
        let view = log.view();
        if !view.is_creator_key_valid_at(
            &provenance.creator_pubkey,
            provenance.issued_at_seq,
            provenance.issued_at_ts,
        ) {
            return Err(FederationError::CreatorKeyNotAuthorizedAtIssuance);
        }
        let msg = provenance_signing_bytes(
            &provenance.creator_root_did,
            &provenance.asset_hash,
            &provenance.license_terms,
            &provenance.creator_pubkey,
            provenance.issued_at_seq,
            provenance.issued_at_ts,
        );
        if !ed25519_verify(&provenance.creator_pubkey, &msg, &provenance.signature) {
            return Err(FederationError::InvalidSignature);
        }
        Ok(())
    }

    /// Verify a buyer's purchase receipt against the creator's replicated
    /// key-state log and ensure it belongs to `expected_buyer_root_did`.
    pub fn verify_purchase_receipt(
        &self,
        receipt: &StoredReceipt,
        expected_buyer_root_did: &str,
    ) -> Result<(), FederationError> {
        if receipt.buyer_root_did != expected_buyer_root_did {
            return Err(FederationError::BuyerDidMismatch);
        }
        let log = self
            .logs
            .get(&receipt.creator_root_did)
            .ok_or(FederationError::UnknownRootDid)?;
        let view = log.view();
        if !view.is_creator_key_valid_at(
            &receipt.creator_pubkey,
            receipt.issued_at_seq,
            receipt.issued_at_ts,
        ) {
            return Err(FederationError::CreatorKeyNotAuthorizedAtIssuance);
        }
        let msg = receipt_signing_bytes(
            &receipt.receipt_id,
            &receipt.buyer_root_did,
            &receipt.creator_root_did,
            &receipt.asset_hash,
            &receipt.creator_pubkey,
            receipt.issued_at_seq,
            receipt.issued_at_ts,
        );
        if !ed25519_verify(&receipt.creator_pubkey, &msg, &receipt.signature) {
            return Err(FederationError::InvalidSignature);
        }
        Ok(())
    }
}

fn provenance_signing_bytes(
    creator_root_did: &str,
    asset_hash: &[u8; 32],
    license_terms: &str,
    creator_pubkey: &[u8; 32],
    issued_at_seq: u64,
    issued_at_ts: u64,
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(ASSET_PROVENANCE_DOMAIN);
    write_str(&mut buf, creator_root_did);
    buf.extend_from_slice(asset_hash);
    write_str(&mut buf, license_terms);
    buf.extend_from_slice(creator_pubkey);
    buf.extend_from_slice(&issued_at_seq.to_le_bytes());
    buf.extend_from_slice(&issued_at_ts.to_le_bytes());
    buf
}

fn receipt_signing_bytes(
    receipt_id: &str,
    buyer_root_did: &str,
    creator_root_did: &str,
    asset_hash: &[u8; 32],
    creator_pubkey: &[u8; 32],
    issued_at_seq: u64,
    issued_at_ts: u64,
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(RECEIPT_SIGN_DOMAIN);
    write_str(&mut buf, receipt_id);
    write_str(&mut buf, buyer_root_did);
    write_str(&mut buf, creator_root_did);
    buf.extend_from_slice(asset_hash);
    buf.extend_from_slice(creator_pubkey);
    buf.extend_from_slice(&issued_at_seq.to_le_bytes());
    buf.extend_from_slice(&issued_at_ts.to_le_bytes());
    buf
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}
