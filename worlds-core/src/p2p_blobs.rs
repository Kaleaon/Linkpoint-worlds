use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::blob::AssetHash;
use crate::error::AssetError;

/// Partitioned encrypted-only local disk cache (`cache/federated/blobs/<blake3>.encblob`).
///
/// Enforces TPV isolation and guarantees that ONLY encrypted base blobs are ever persisted
/// to disk — never raw `.glb` or `.fbx` files.
#[derive(Debug, Clone)]
pub struct EncryptedDiskBlobCache {
    blobs_dir: PathBuf,
}

impl EncryptedDiskBlobCache {
    /// Initializes the partitioned encrypted blob cache under `<root>/cache/federated/blobs`.
    pub fn open(root: &Path) -> Result<Self, AssetError> {
        let blobs_dir = root.join("cache").join("federated").join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        Ok(Self { blobs_dir })
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Writes an encrypted base blob to disk after verifying its BLAKE3 content hash.
    pub fn put_encrypted_blob(
        &self,
        expected_hash: &AssetHash,
        encrypted_bytes: &[u8],
    ) -> Result<PathBuf, AssetError> {
        let actual = AssetHash::compute(encrypted_bytes);
        if &actual != expected_hash {
            return Err(AssetError::HashMismatch {
                expected: expected_hash.to_hex(),
                actual: actual.to_hex(),
            });
        }
        self.put_verified_encrypted_blob(expected_hash, encrypted_bytes)
    }

    /// Writes an encrypted base blob whose BLAKE3 content hash has already been verified.
    pub(crate) fn put_verified_encrypted_blob(
        &self,
        verified_hash: &AssetHash,
        encrypted_bytes: &[u8],
    ) -> Result<PathBuf, AssetError> {
        let path = self.blob_path(verified_hash);
        if !path.exists() {
            fs::write(&path, encrypted_bytes)?;
        }
        Ok(path)
    }

    /// Reads an encrypted base blob from disk and verifies its BLAKE3 content hash.
    pub fn get_encrypted_blob(
        &self,
        expected_hash: &AssetHash,
    ) -> Result<Option<Vec<u8>>, AssetError> {
        let path = self.blob_path(expected_hash);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let actual = AssetHash::compute(&bytes);
        if &actual != expected_hash {
            return Err(AssetError::HashMismatch {
                expected: expected_hash.to_hex(),
                actual: actual.to_hex(),
            });
        }
        Ok(Some(bytes))
    }

    fn blob_path(&self, hash: &AssetHash) -> PathBuf {
        self.blobs_dir.join(format!("{}.encblob", hash.to_hex()))
    }
}

/// Source from which a peer obtained an encrypted base blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchSource {
    LocalDiskCache,
    Origin,
    Peer(String),
}

/// Aggregate bandwidth and P2P cache metrics for an `IrohBlobsSwarm`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwarmMetrics {
    pub total_requests: u64,
    pub origin_fetches: u64,
    pub p2p_cache_hits: u64,
    pub origin_bulk_egress_bytes: u64,
    pub p2p_peer_served_bytes: u64,
}

impl SwarmMetrics {
    /// P2P cache hit rate in `[0.0, 1.0]`.
    pub fn p2p_cache_hit_rate(&self) -> f64 {
        if self.total_requests == 0 {
            0.0
        } else {
            self.p2p_cache_hits as f64 / self.total_requests as f64
        }
    }
}

/// Content-addressed `iroh-blobs`-compatible P2P swarm modeling an origin seed node and peer
/// caches sharing encrypted base blobs by BLAKE3 `AssetHash`.
pub struct IrohBlobsSwarm {
    origin_blobs: HashMap<AssetHash, Arc<[u8]>>,
    /// Map from `AssetHash` -> peers currently caching and serving that encrypted blob.
    peer_providers: HashMap<AssetHash, Vec<String>>,
    peer_inventory: HashMap<String, HashSet<AssetHash>>,
    metrics: SwarmMetrics,
}

impl IrohBlobsSwarm {
    pub fn new() -> Self {
        Self {
            origin_blobs: HashMap::new(),
            peer_providers: HashMap::new(),
            peer_inventory: HashMap::new(),
            metrics: SwarmMetrics::default(),
        }
    }

    /// Publishes an encrypted base blob on the origin node under its BLAKE3 `AssetHash`.
    pub fn publish_on_origin(&mut self, encrypted_bytes: Vec<u8>) -> AssetHash {
        let hash = AssetHash::compute(&encrypted_bytes);
        self.origin_blobs.insert(hash, Arc::from(encrypted_bytes));
        hash
    }

    /// Fetches an encrypted base blob for `peer_id` by BLAKE3 `AssetHash`.
    ///
    /// If any peer in the swarm already caches `hash`, the blob is served peer-to-peer (counting
    /// as a P2P cache hit with 0 origin bulk egress). Otherwise it is served from the origin once
    /// and cached on `peer_id` so subsequent peers fetch it via P2P.
    pub fn fetch_blob(
        &mut self,
        peer_id: &str,
        hash: &AssetHash,
    ) -> Result<(Arc<[u8]>, FetchSource), AssetError> {
        let blob = self
            .origin_blobs
            .get(hash)
            .cloned()
            .ok_or_else(|| AssetError::BlobNotFound(hash.to_hex()))?;

        self.metrics.total_requests += 1;
        let blob_len = blob.len() as u64;

        let source = if let Some(providers) = self.peer_providers.get(hash) {
            if let Some(provider_id) = providers.iter().find(|p| p.as_str() != peer_id) {
                self.metrics.p2p_cache_hits += 1;
                self.metrics.p2p_peer_served_bytes += blob_len;
                FetchSource::Peer(provider_id.clone())
            } else {
                self.metrics.origin_fetches += 1;
                self.metrics.origin_bulk_egress_bytes += blob_len;
                FetchSource::Origin
            }
        } else {
            self.metrics.origin_fetches += 1;
            self.metrics.origin_bulk_egress_bytes += blob_len;
            FetchSource::Origin
        };

        // Record that `peer_id` now holds and can serve this encrypted blob to other peers.
        let inserted = self
            .peer_inventory
            .entry(peer_id.to_string())
            .or_default()
            .insert(*hash);
        if inserted {
            self.peer_providers
                .entry(*hash)
                .or_default()
                .push(peer_id.to_string());
        }

        Ok((blob, source))
    }

    pub fn metrics(&self) -> &SwarmMetrics {
        &self.metrics
    }
}

impl Default for IrohBlobsSwarm {
    fn default() -> Self {
        Self::new()
    }
}
