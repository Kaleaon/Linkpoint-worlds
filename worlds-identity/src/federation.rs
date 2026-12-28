//! `iroh-blobs` content-addressed replication of key-state logs, federated
//! world `EndpointId` admission control, and creator provenance / purchase
//! receipt verification across signing key rotations.

use crate::crypto::blake3::blake3_hash;
use crate::crypto::ed25519::{ed25519_verify, Ed25519Keypair};
pub use crate::key_log::IssuanceAnchor;
use crate::key_log::{KeyLogError, KeyStateLog};
use crate::vault::StoredReceipt;
use core::fmt;
use std::collections::HashMap;

const ASSET_PROVENANCE_DOMAIN: &[u8] = b"linkpoint-worlds/asset-provenance/v1\0";
const ASSET_PROVENANCE_RECORD_DOMAIN: &[u8] = b"linkpoint-worlds/asset-provenance-record/v1\0";
const RECEIPT_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds/purchase-receipt/v1\0";
const RECEIPT_RECORD_DOMAIN: &[u8] = b"linkpoint-worlds/purchase-receipt-record/v1\0";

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
    pub anchor: Option<IssuanceAnchor>,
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
            anchor: None,
        }
    }

    /// Domain-separated BLAKE3 digest of this signed provenance manifest, used
    /// to bind pre-revocation [`IssuanceAnchor`]s and
    /// [`crate::key_log::KeyStateEvent::AnchorIssuance`] log entries.
    pub fn record_hash(&self) -> [u8; 32] {
        let msg = provenance_signing_bytes(
            &self.creator_root_did,
            &self.asset_hash,
            &self.license_terms,
            &self.creator_pubkey,
            self.issued_at_seq,
            self.issued_at_ts,
        );
        provenance_record_hash_from_msg(&msg, &self.signature)
    }

    /// Attach a Root-DID-signed pre-revocation anchor to this provenance
    /// manifest so it remains verifiable even if `creator_pubkey` is later
    /// revoked for compromise.
    pub fn anchor_with_root(
        &mut self,
        creator_root: &Ed25519Keypair,
        anchored_at_seq: u64,
        anchored_at_ts: u64,
    ) {
        let hash = self.record_hash();
        self.anchor = Some(IssuanceAnchor::sign(
            creator_root,
            hash,
            anchored_at_seq,
            anchored_at_ts,
        ));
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
        anchor: None,
    }
}

/// Domain-separated BLAKE3 digest of a signed [`StoredReceipt`], used to bind
/// pre-revocation [`IssuanceAnchor`]s and
/// [`crate::key_log::KeyStateEvent::AnchorIssuance`] log entries.
pub fn receipt_record_hash(receipt: &StoredReceipt) -> [u8; 32] {
    let msg = receipt_signing_bytes(
        &receipt.receipt_id,
        &receipt.buyer_root_did,
        &receipt.creator_root_did,
        &receipt.asset_hash,
        &receipt.creator_pubkey,
        receipt.issued_at_seq,
        receipt.issued_at_ts,
    );
    receipt_record_hash_from_msg(&msg, &receipt.signature)
}

/// Attach a Root-DID-signed pre-revocation anchor to a [`StoredReceipt`] so it
/// remains verifiable even if the creator's signing subkey is later revoked for
/// compromise.
pub fn anchor_purchase_receipt(
    receipt: &mut StoredReceipt,
    creator_root: &Ed25519Keypair,
    anchored_at_seq: u64,
    anchored_at_ts: u64,
) {
    let hash = receipt_record_hash(receipt);
    receipt.anchor = Some(IssuanceAnchor::sign(
        creator_root,
        hash,
        anchored_at_seq,
        anchored_at_ts,
    ));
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
    /// BLAKE3-addressed blob and verifying only new suffix entries when a log
    /// already exists for the Root DID.
    pub fn sync_from_announcement(
        &mut self,
        announcement: &LogSyncAnnouncement,
        store: &impl BlobStore,
    ) -> Result<usize, FederationError> {
        let bytes = store
            .get_blob(&announcement.log_blob_hash)
            .ok_or(FederationError::BlobNotFound)?;
        match self.logs.get_mut(&announcement.root_did) {
            Some(existing) => existing
                .merge_from_bytes(bytes)
                .map_err(FederationError::KeyLog),
            None => {
                let incoming = KeyStateLog::from_bytes(bytes).map_err(FederationError::KeyLog)?;
                if incoming.root_did() != announcement.root_did {
                    return Err(FederationError::KeyLog(KeyLogError::RootDidMismatch));
                }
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
        if log.view_ref().is_device_active(endpoint_id) {
            Ok(())
        } else {
            Err(FederationError::EndpointRevokedOrUnauthorized)
        }
    }

    /// Verify a creator asset provenance manifest against the replicated
    /// key-state log, preserving validity of prior assets across routine key
    /// rotations and requiring a verifiable pre-revocation anchor when the
    /// signing subkey was revoked for compromise.
    pub fn verify_asset_provenance(
        &self,
        provenance: &AssetProvenance,
    ) -> Result<(), FederationError> {
        let log = self
            .logs
            .get(&provenance.creator_root_did)
            .ok_or(FederationError::UnknownRootDid)?;
        let view = log.view_ref();
        let msg = provenance_signing_bytes(
            &provenance.creator_root_did,
            &provenance.asset_hash,
            &provenance.license_terms,
            &provenance.creator_pubkey,
            provenance.issued_at_seq,
            provenance.issued_at_ts,
        );
        let record_hash = provenance_record_hash_from_msg(&msg, &provenance.signature);
        if !view.is_creator_key_valid_at_with_anchor(
            &provenance.creator_pubkey,
            provenance.issued_at_seq,
            provenance.issued_at_ts,
            &record_hash,
            provenance.anchor.as_ref(),
        ) {
            return Err(FederationError::CreatorKeyNotAuthorizedAtIssuance);
        }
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
        let view = log.view_ref();
        let msg = receipt_signing_bytes(
            &receipt.receipt_id,
            &receipt.buyer_root_did,
            &receipt.creator_root_did,
            &receipt.asset_hash,
            &receipt.creator_pubkey,
            receipt.issued_at_seq,
            receipt.issued_at_ts,
        );
        let record_hash = receipt_record_hash_from_msg(&msg, &receipt.signature);
        if !view.is_creator_key_valid_at_with_anchor(
            &receipt.creator_pubkey,
            receipt.issued_at_seq,
            receipt.issued_at_ts,
            &record_hash,
            receipt.anchor.as_ref(),
        ) {
            return Err(FederationError::CreatorKeyNotAuthorizedAtIssuance);
        }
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

fn provenance_record_hash_from_msg(msg: &[u8], signature: &[u8; 64]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(ASSET_PROVENANCE_RECORD_DOMAIN.len() + msg.len() + 64);
    buf.extend_from_slice(ASSET_PROVENANCE_RECORD_DOMAIN);
    buf.extend_from_slice(msg);
    buf.extend_from_slice(signature);
    blake3_hash(&buf)
}

fn receipt_record_hash_from_msg(msg: &[u8], signature: &[u8; 64]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(RECEIPT_RECORD_DOMAIN.len() + msg.len() + 64);
    buf.extend_from_slice(RECEIPT_RECORD_DOMAIN);
    buf.extend_from_slice(msg);
    buf.extend_from_slice(signature);
    blake3_hash(&buf)
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_log::{DeviceGrant, DevicePlatform, KeyStateEvent};
    use std::hint::black_box;
    use std::time::Instant;

    fn build_log_with_entries(seed_base: u8, total_entries: usize) -> (KeyStateLog, [u8; 32]) {
        assert!(total_entries >= 1);
        let root = Ed25519Keypair::from_seed([seed_base; 32]);
        let initial_dev = Ed25519Keypair::from_seed([seed_base.wrapping_add(1); 32]);
        let mut log = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: initial_dev.public_key(),
                label: "Desktop-0".to_string(),
                platform: DevicePlatform::Desktop,
            },
            10_000,
        );
        for i in 1..total_entries {
            let mut dev_seed = [0u8; 32];
            dev_seed[0] = seed_base;
            dev_seed[1..9].copy_from_slice(&(i as u64).to_le_bytes());
            let dev = Ed25519Keypair::from_seed(dev_seed);
            log.append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev.public_key(),
                        label: format!("Device-{i}"),
                        platform: DevicePlatform::Android,
                    },
                },
                10_000 + i as u64,
            )
            .unwrap();
        }
        (log, initial_dev.public_key())
    }

    #[test]
    fn sync_from_announcement_rejects_forks_for_shorter_equal_and_longer_logs() {
        let mut store = InMemoryBlobStore::new();
        let root = Ed25519Keypair::from_seed([50u8; 32]);
        let dev0 = Ed25519Keypair::from_seed([51u8; 32]);
        let dev1 = Ed25519Keypair::from_seed([52u8; 32]);
        let dev2a = Ed25519Keypair::from_seed([53u8; 32]);
        let dev2b = Ed25519Keypair::from_seed([54u8; 32]);
        let dev3 = Ed25519Keypair::from_seed([55u8; 32]);
        let dev4 = Ed25519Keypair::from_seed([56u8; 32]);

        let mut prefix = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev0.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            5000,
        );
        prefix
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev1.public_key(),
                        label: "Laptop".to_string(),
                        platform: DevicePlatform::Desktop,
                    },
                },
                5010,
            )
            .unwrap();

        let mut main_log = prefix.clone();
        main_log
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev2a.public_key(),
                        label: "A2".to_string(),
                        platform: DevicePlatform::Android,
                    },
                },
                5020,
            )
            .unwrap();
        main_log
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev3.public_key(),
                        label: "A3".to_string(),
                        platform: DevicePlatform::Ios,
                    },
                },
                5030,
            )
            .unwrap();

        let mut node = FederatedWorldNode::new();
        let main_ann = publish_key_log(&mut store, &main_log);
        assert_eq!(node.sync_from_announcement(&main_ann, &store).unwrap(), 4);

        let mut fork_shorter = prefix.clone();
        fork_shorter
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev2b.public_key(),
                        label: "B2".to_string(),
                        platform: DevicePlatform::Xr,
                    },
                },
                5021,
            )
            .unwrap();

        let mut fork_equal = fork_shorter.clone();
        fork_equal
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev3.public_key(),
                        label: "B3".to_string(),
                        platform: DevicePlatform::Ios,
                    },
                },
                5031,
            )
            .unwrap();

        let mut fork_longer = fork_equal.clone();
        fork_longer
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev4.public_key(),
                        label: "B4".to_string(),
                        platform: DevicePlatform::HeadlessHost,
                    },
                },
                5041,
            )
            .unwrap();

        for forked in [&fork_shorter, &fork_equal, &fork_longer] {
            let ann = publish_key_log(&mut store, forked);
            assert_eq!(
                node.sync_from_announcement(&ann, &store),
                Err(FederationError::KeyLog(KeyLogError::EquivocationDetected {
                    seq: 2
                }))
            );
            // Existing state remains intact.
            assert!(node
                .admit_endpoint(main_log.root_did(), &dev2a.public_key())
                .is_ok());
            assert_eq!(
                node.admit_endpoint(main_log.root_did(), &dev2b.public_key()),
                Err(FederationError::EndpointRevokedOrUnauthorized)
            );
        }
    }

    /// Regression test verifying that `KeyStateLog::view()` and
    /// `FederatedWorldNode::admit_endpoint()` do not scale linearly with log
    /// length (reverting the materialized `KeyStateView` cache would cause ~20x
    /// slowdown between N=10 and N=200 and fail this test).
    #[test]
    fn view_and_admit_endpoint_stay_within_tight_latency_ratio_between_10_and_200_entries() {
        let (log_10, dev_10) = build_log_with_entries(60, 10);
        let (log_200, dev_200) = build_log_with_entries(70, 200);

        let mut store = InMemoryBlobStore::new();
        let ann_10 = publish_key_log(&mut store, &log_10);
        let ann_200 = publish_key_log(&mut store, &log_200);

        let mut node = FederatedWorldNode::new();
        node.sync_from_announcement(&ann_10, &store).unwrap();
        node.sync_from_announcement(&ann_200, &store).unwrap();

        // Warm up caches/allocators.
        for _ in 0..8 {
            black_box(log_10.view());
            black_box(log_200.view());
            assert!(black_box(node.admit_endpoint(log_10.root_did(), &dev_10)).is_ok());
            assert!(black_box(node.admit_endpoint(log_200.root_did(), &dev_200)).is_ok());
        }

        // Measure admit_endpoint() (reads through view_ref() -> O(1) lookup).
        const ADMIT_ITERS: usize = 2000;
        let t0 = Instant::now();
        for _ in 0..ADMIT_ITERS {
            assert!(black_box(node.admit_endpoint(log_10.root_did(), &dev_10)).is_ok());
        }
        let admit_10 = t0.elapsed();

        let t1 = Instant::now();
        for _ in 0..ADMIT_ITERS {
            assert!(black_box(node.admit_endpoint(log_200.root_did(), &dev_200)).is_ok());
        }
        let admit_200 = t1.elapsed();

        // Floor the denominator at 100us to avoid coarse timer jitter on CI runners.
        let admit_base_ns = admit_10.as_nanos().max(100_000) as f64;
        let admit_ratio = admit_200.as_nanos() as f64 / admit_base_ns;
        assert!(
            admit_ratio < 5.0,
            "admit_endpoint() latency ratio N=200/N=10 too high: {admit_ratio:.2}x (N=10: {admit_10:?}, N=200: {admit_200:?})"
        );

        // Measure view() on logs with bounded active-device maps (re-authorizing
        // updates to the same device) so O(1) signature work is isolated from
        // HashMap clone size.
        let root_a = Ed25519Keypair::from_seed([80u8; 32]);
        let dev_a = Ed25519Keypair::from_seed([81u8; 32]);
        let mut bounded_10 = KeyStateLog::create_genesis(
            &root_a,
            DeviceGrant {
                endpoint_id: dev_a.public_key(),
                label: "D0".to_string(),
                platform: DevicePlatform::Desktop,
            },
            20_000,
        );
        for i in 1..10u64 {
            bounded_10
                .append_signed(
                    &root_a,
                    KeyStateEvent::AuthorizeDevice {
                        device: DeviceGrant {
                            endpoint_id: dev_a.public_key(),
                            label: format!("D-{i}"),
                            platform: DevicePlatform::Desktop,
                        },
                    },
                    20_000 + i,
                )
                .unwrap();
        }
        let mut bounded_200 = bounded_10.clone();
        for i in 10..200u64 {
            bounded_200
                .append_signed(
                    &root_a,
                    KeyStateEvent::AuthorizeDevice {
                        device: DeviceGrant {
                            endpoint_id: dev_a.public_key(),
                            label: format!("D-{i}"),
                            platform: DevicePlatform::Desktop,
                        },
                    },
                    20_000 + i,
                )
                .unwrap();
        }

        const VIEW_ITERS: usize = 1000;
        let v0 = Instant::now();
        for _ in 0..VIEW_ITERS {
            black_box(bounded_10.view());
        }
        let view_10 = v0.elapsed();

        let v1 = Instant::now();
        for _ in 0..VIEW_ITERS {
            black_box(bounded_200.view());
        }
        let view_200 = v1.elapsed();

        let view_base_ns = view_10.as_nanos().max(100_000) as f64;
        let view_ratio = view_200.as_nanos() as f64 / view_base_ns;
        assert!(
            view_ratio < 5.0,
            "KeyStateLog::view() latency ratio N=200/N=10 too high: {view_ratio:.2}x (N=10: {view_10:?}, N=200: {view_200:?})"
        );
    }
}
