use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::blob::AssetHash;
use crate::error::AssetError;

/// Default maximum disk cache size for encrypted `.encblob` files (512 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 512 * 1024 * 1024;

/// Magic header for binary glTF (`.glb`): `b"glTF"`.
const RAW_GLB_MAGIC: &[u8] = b"glTF";
/// Magic header prefix for binary FBX (`.fbx`): `b"Kaydara FBX"`.
const RAW_FBX_MAGIC: &[u8] = b"Kaydara FBX";

#[derive(Debug, Clone)]
struct LruEntry {
    size_bytes: usize,
    last_access_tick: u64,
}

#[derive(Debug)]
struct LruCacheState {
    max_bytes: usize,
    current_bytes: usize,
    access_clock: u64,
    entries: HashMap<AssetHash, LruEntry>,
}

/// Partitioned encrypted-only local disk cache (`cache/federated/blobs/<blake3>.encblob`)
/// with a configurable byte-size cap, LRU eviction, plaintext rejection, and automatic
/// self-healing removal of corrupted `.encblob` files.
///
/// Enforces TPV isolation and guarantees that ONLY verified encrypted base blobs are ever
/// persisted to disk — never raw `.glb` or `.fbx` files.
#[derive(Debug, Clone)]
pub struct EncryptedDiskBlobCache {
    blobs_dir: PathBuf,
    state: Arc<Mutex<LruCacheState>>,
}

impl EncryptedDiskBlobCache {
    /// Initializes the partitioned encrypted blob cache under `<root>/cache/federated/blobs`
    /// with [`DEFAULT_MAX_CACHE_BYTES`].
    pub fn open(root: &Path) -> Result<Self, AssetError> {
        Self::open_with_cap(root, DEFAULT_MAX_CACHE_BYTES)
    }

    /// Initializes the partitioned encrypted blob cache under `<root>/cache/federated/blobs`
    /// bounded to `max_bytes` with LRU eviction.
    pub fn open_with_cap(root: &Path, max_bytes: usize) -> Result<Self, AssetError> {
        let blobs_dir = root.join("cache").join("federated").join("blobs");
        fs::create_dir_all(&blobs_dir)?;

        let mut state = LruCacheState {
            max_bytes,
            current_bytes: 0,
            access_clock: 0,
            entries: HashMap::new(),
        };

        // Re-index existing `.encblob` files on disk in deterministic order.
        let mut existing_paths: Vec<PathBuf> = fs::read_dir(&blobs_dir)?
            .filter_map(|res| res.ok().map(|e| e.path()))
            .collect();
        existing_paths.sort();

        for path in existing_paths {
            if path.extension().and_then(|s| s.to_str()) == Some("encblob") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(hash) = AssetHash::from_hex(stem) {
                        if let Ok(meta) = fs::metadata(&path) {
                            let size = meta.len() as usize;
                            state.access_clock = state.access_clock.saturating_add(1);
                            state.current_bytes = state.current_bytes.saturating_add(size);
                            state.entries.insert(
                                hash,
                                LruEntry {
                                    size_bytes: size,
                                    last_access_tick: state.access_clock,
                                },
                            );
                        }
                    }
                }
            }
        }

        let cache = Self {
            blobs_dir,
            state: Arc::new(Mutex::new(state)),
        };
        {
            let mut guard = cache.state.lock().unwrap_or_else(|e| e.into_inner());
            cache.evict_for_space_locked(&mut guard, 0);
        }
        Ok(cache)
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    pub fn max_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_bytes
    }

    pub fn current_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_bytes
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, hash: &AssetHash) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .contains_key(hash)
    }

    /// Writes an encrypted base blob to disk after rejecting plaintext meshes, verifying its
    /// BLAKE3 content hash, and enforcing the LRU byte cap.
    pub fn put_encrypted_blob(
        &self,
        expected_hash: &AssetHash,
        encrypted_bytes: &[u8],
    ) -> Result<PathBuf, AssetError> {
        if looks_like_plaintext_mesh(encrypted_bytes) {
            return Err(AssetError::PlaintextMeshRejected);
        }
        let actual = AssetHash::compute(encrypted_bytes);
        if &actual != expected_hash {
            return Err(AssetError::HashMismatch {
                expected: expected_hash.to_hex(),
                actual: actual.to_hex(),
            });
        }
        self.put_verified_encrypted_blob(expected_hash, encrypted_bytes)
    }

    /// Writes an encrypted base blob whose BLAKE3 content hash has already been verified,
    /// enforcing plaintext rejection and LRU eviction.
    pub(crate) fn put_verified_encrypted_blob(
        &self,
        verified_hash: &AssetHash,
        encrypted_bytes: &[u8],
    ) -> Result<PathBuf, AssetError> {
        if looks_like_plaintext_mesh(encrypted_bytes) {
            return Err(AssetError::PlaintextMeshRejected);
        }

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry_bytes = encrypted_bytes.len();
        if entry_bytes > guard.max_bytes {
            return Err(AssetError::EntryExceedsCacheCap {
                entry_bytes,
                max_bytes: guard.max_bytes,
            });
        }

        let path = self.blob_path(verified_hash);
        if guard.entries.contains_key(verified_hash) && path.exists() {
            guard.access_clock = guard.access_clock.saturating_add(1);
            let tick = guard.access_clock;
            if let Some(existing) = guard.entries.get_mut(verified_hash) {
                existing.last_access_tick = tick;
            }
            return Ok(path);
        }

        // If an old entry record lingered without a backing file, clean it up before inserting.
        if let Some(stale) = guard.entries.remove(verified_hash) {
            guard.current_bytes = guard.current_bytes.saturating_sub(stale.size_bytes);
        }

        self.evict_for_space_locked(&mut guard, entry_bytes);
        fs::write(&path, encrypted_bytes)?;

        guard.access_clock = guard.access_clock.saturating_add(1);
        guard.current_bytes = guard.current_bytes.saturating_add(entry_bytes);
        let tick = guard.access_clock;
        guard.entries.insert(
            *verified_hash,
            LruEntry {
                size_bytes: entry_bytes,
                last_access_tick: tick,
            },
        );
        Ok(path)
    }

    /// Reads an encrypted base blob from disk, verifies its BLAKE3 content hash, and updates LRU
    /// recency.
    ///
    /// If the on-disk `.encblob` file fails BLAKE3 verification (disk corruption or tampering),
    /// the corrupt file is deleted automatically, tracked byte totals are updated, and `Ok(None)`
    /// (cache miss) is returned so the loader can self-heal by re-fetching from the swarm.
    pub fn get_encrypted_blob(
        &self,
        expected_hash: &AssetHash,
    ) -> Result<Option<Vec<u8>>, AssetError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.blob_path(expected_hash);

        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(removed) = guard.entries.remove(expected_hash) {
                    guard.current_bytes = guard.current_bytes.saturating_sub(removed.size_bytes);
                }
                return Ok(None);
            }
            Err(e) => return Err(AssetError::Io(e)),
        };

        let actual = AssetHash::compute(&bytes);
        if &actual != expected_hash {
            // Self-heal: remove corrupt file from disk and evict from tracked totals.
            let _ = fs::remove_file(&path);
            if let Some(removed) = guard.entries.remove(expected_hash) {
                guard.current_bytes = guard.current_bytes.saturating_sub(removed.size_bytes);
            }
            return Ok(None);
        }

        guard.access_clock = guard.access_clock.saturating_add(1);
        let tick = guard.access_clock;
        if let Some(entry) = guard.entries.get_mut(expected_hash) {
            entry.last_access_tick = tick;
        } else {
            let size = bytes.len();
            guard.current_bytes = guard.current_bytes.saturating_add(size);
            guard.entries.insert(
                *expected_hash,
                LruEntry {
                    size_bytes: size,
                    last_access_tick: tick,
                },
            );
            self.evict_for_space_locked(&mut guard, 0);
        }

        Ok(Some(bytes))
    }

    fn evict_for_space_locked(&self, state: &mut LruCacheState, needed_bytes: usize) {
        while state.current_bytes.saturating_add(needed_bytes) > state.max_bytes {
            let Some(lru_hash) = state
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_access_tick)
                .map(|(h, _)| *h)
            else {
                break;
            };
            if let Some(removed) = state.entries.remove(&lru_hash) {
                state.current_bytes = state.current_bytes.saturating_sub(removed.size_bytes);
                let _ = fs::remove_file(self.blob_path(&lru_hash));
            }
        }
    }

    fn blob_path(&self, hash: &AssetHash) -> PathBuf {
        self.blobs_dir.join(format!("{}.encblob", hash.to_hex()))
    }
}

fn looks_like_plaintext_mesh(bytes: &[u8]) -> bool {
    bytes.starts_with(RAW_GLB_MAGIC) || bytes.starts_with(RAW_FBX_MAGIC)
}

/// Source from which a peer obtained an encrypted base blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchSource {
    LocalDiskCache,
    Origin,
    Peer(String),
}

/// Pluggable content-addressed blob source for fetching encrypted base blobs by BLAKE3
/// [`AssetHash`].
///
/// Implemented by the in-memory [`IrohBlobsSwarm`] for deterministic tests and benchmarks, and
/// designed so future live `iroh-blobs` network transports can plug into the unified asset loader
/// cleanly.
pub trait BlobSource {
    fn fetch_blob(
        &mut self,
        peer_id: &str,
        hash: &AssetHash,
    ) -> Result<(Arc<[u8]>, FetchSource), AssetError>;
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

impl BlobSource for IrohBlobsSwarm {
    fn fetch_blob(
        &mut self,
        peer_id: &str,
        hash: &AssetHash,
    ) -> Result<(Arc<[u8]>, FetchSource), AssetError> {
        IrohBlobsSwarm::fetch_blob(self, peer_id, hash)
    }
}

impl Default for IrohBlobsSwarm {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn disk_cache_rejects_raw_glb_and_fbx_before_writing() {
        let dir = TempDir::new().unwrap();
        let cache = EncryptedDiskBlobCache::open_with_cap(dir.path(), 4096).unwrap();

        let raw_glb = b"glTF\x02\x00\x00\x00raw-plaintext-glb";
        let glb_hash = AssetHash::compute(raw_glb);
        assert!(matches!(
            cache.put_encrypted_blob(&glb_hash, raw_glb),
            Err(AssetError::PlaintextMeshRejected)
        ));

        let raw_fbx = b"Kaydara FBX Binary  \x00raw-fbx";
        let fbx_hash = AssetHash::compute(raw_fbx);
        assert!(matches!(
            cache.put_encrypted_blob(&fbx_hash, raw_fbx),
            Err(AssetError::PlaintextMeshRejected)
        ));

        assert!(cache.is_empty());
        assert_eq!(cache.current_bytes(), 0);
        assert_eq!(fs::read_dir(cache.blobs_dir()).unwrap().count(), 0);
    }

    #[test]
    fn disk_cache_lru_eviction_keeps_current_bytes_within_cap() {
        let dir = TempDir::new().unwrap();
        let blob_a = vec![0xA1u8; 100];
        let blob_b = vec![0xB2u8; 100];
        let blob_c = vec![0xC3u8; 100];
        let hash_a = AssetHash::compute(&blob_a);
        let hash_b = AssetHash::compute(&blob_b);
        let hash_c = AssetHash::compute(&blob_c);

        let cache = EncryptedDiskBlobCache::open_with_cap(dir.path(), 220).unwrap();
        let path_a = cache.put_encrypted_blob(&hash_a, &blob_a).unwrap();
        let path_b = cache.put_encrypted_blob(&hash_b, &blob_b).unwrap();
        assert_eq!(cache.current_bytes(), 200);

        // Touch A so B becomes least recently used.
        assert_eq!(cache.get_encrypted_blob(&hash_a).unwrap().unwrap(), blob_a);

        // Insert C -> B must be evicted from disk and tracked totals.
        let path_c = cache.put_encrypted_blob(&hash_c, &blob_c).unwrap();
        assert!(path_a.exists());
        assert!(!path_b.exists());
        assert!(path_c.exists());
        assert!(cache.contains(&hash_a));
        assert!(!cache.contains(&hash_b));
        assert!(cache.contains(&hash_c));
        assert!(cache.current_bytes() <= cache.max_bytes());
        assert_eq!(cache.current_bytes(), 200);
    }

    #[test]
    fn disk_cache_self_heals_corrupted_encblob_and_updates_byte_totals() {
        let dir = TempDir::new().unwrap();
        let blob = vec![0x5Au8; 128];
        let hash = AssetHash::compute(&blob);

        let cache = EncryptedDiskBlobCache::open_with_cap(dir.path(), 1024).unwrap();
        let path = cache.put_encrypted_blob(&hash, &blob).unwrap();
        assert_eq!(cache.current_bytes(), 128);
        assert!(path.exists());

        // Corrupt on-disk bytes.
        let mut on_disk = fs::read(&path).unwrap();
        on_disk[0] ^= 0xFF;
        fs::write(&path, &on_disk).unwrap();

        // Reading returns cache miss (Ok(None)), deletes bad file, and zeroes tracked bytes.
        let res = cache.get_encrypted_blob(&hash).unwrap();
        assert!(res.is_none());
        assert!(!path.exists());
        assert!(!cache.contains(&hash));
        assert_eq!(cache.current_bytes(), 0);
    }
}
