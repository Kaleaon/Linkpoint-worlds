//! Bounded local disk cache for encrypted ciphertext blobs + RAM-only decryption.
//!
//! Enforces the Encrypted Streaming guardrails:
//! - Stores **only encrypted ciphertext** on disk, keyed by 32-byte BLAKE3 hash
//!   (`<cache_dir>/<blake3_hex>.enc`).
//! - Enforces a configurable byte-size cap with **LRU eviction**.
//! - Rejects raw `.glb` (`glTF`) or `.fbx` (`Kaydara FBX Binary`) plaintext
//!   payloads from ever being written to disk.
//! - Decrypts verified ciphertext strictly into a volatile [`RamMeshBuffer`]
//!   that zeroizes its bytes on `Drop`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::session_keys::SessionKey;
use blake3::Hash;

/// Magic header for binary glTF (`.glb`): `b"glTF"`.
const GLB_MAGIC: &[u8] = b"glTF";
/// Magic header for binary FBX (`.fbx`): `b"Kaydara FBX Binary  \0"`.
const FBX_MAGIC: &[u8] = b"Kaydara FBX Binary";

/// Authenticated ciphertext envelope format (`v1`):
/// `[magic: 8B "LPENC01\0"][nonce: 16B][mac: 32B][ciphertext: N bytes]`.
const ENVELOPE_MAGIC: &[u8; 8] = b"LPENC01\0";
const ENVELOPE_HEADER_LEN: usize = 8 + 16 + 32;

/// Volatile RAM-only decrypted mesh buffer. Zeroized automatically on `Drop`
/// and never serialized to disk.
pub struct RamMeshBuffer {
    asset_hash: Hash,
    bytes: Vec<u8>,
}

impl RamMeshBuffer {
    pub fn asset_hash(&self) -> Hash {
        self.asset_hash
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl Drop for RamMeshBuffer {
    fn drop(&mut self) {
        // Volatile zeroization on drop so decrypted geometry does not linger.
        for b in &mut self.bytes {
            unsafe {
                std::ptr::write_volatile(b, 0);
            }
        }
    }
}

/// Errors produced by encrypted cache or RAM decryption operations.
#[derive(Debug)]
pub enum CacheError {
    Io(io::Error),
    PlaintextMeshRejected,
    EntryExceedsCacheCap {
        entry_bytes: usize,
        max_bytes: usize,
    },
    HashMismatch {
        expected: Hash,
        actual: Hash,
    },
    InvalidEnvelope,
    AuthenticationFailed,
}

impl From<io::Error> for CacheError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Encrypts a raw mesh payload (`.glb`/`.fbx`) into an authenticated
/// ciphertext envelope suitable for `iroh-blobs` distribution and encrypted
/// disk caching.
pub fn encrypt_asset_for_streaming(
    plaintext_mesh: &[u8],
    session_key: &SessionKey,
    nonce: [u8; 16],
) -> Vec<u8> {
    let mut key_material = Vec::with_capacity(32 + 16);
    key_material.extend_from_slice(&session_key.secret);
    key_material.extend_from_slice(&nonce);

    let mut keystream = vec![0u8; plaintext_mesh.len()];
    derive_keystream(
        "linkpoint.worlds.encrypted_streaming.v1.cipher",
        &key_material,
        &mut keystream,
    );

    let mut ciphertext = Vec::with_capacity(plaintext_mesh.len());
    for (&p, &k) in plaintext_mesh.iter().zip(keystream.iter()) {
        ciphertext.push(p ^ k);
    }

    // Authenticate magic + nonce + ciphertext using keyed BLAKE3 MAC.
    let mut mac_input = Vec::with_capacity(8 + 16 + ciphertext.len());
    mac_input.extend_from_slice(ENVELOPE_MAGIC);
    mac_input.extend_from_slice(&nonce);
    mac_input.extend_from_slice(&ciphertext);
    let mac = blake3::keyed_hash(&session_key.secret, &mac_input);

    let mut envelope = Vec::with_capacity(ENVELOPE_HEADER_LEN + ciphertext.len());
    envelope.extend_from_slice(ENVELOPE_MAGIC);
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(mac.as_bytes());
    envelope.extend_from_slice(&ciphertext);
    envelope
}

/// Decrypts an authenticated ciphertext envelope strictly into volatile RAM.
pub fn decrypt_asset_in_ram(
    expected_ciphertext_hash: Hash,
    envelope: &[u8],
    session_key: &SessionKey,
) -> Result<RamMeshBuffer, CacheError> {
    let actual_hash = blake3::hash(envelope);
    if actual_hash != expected_ciphertext_hash {
        return Err(CacheError::HashMismatch {
            expected: expected_ciphertext_hash,
            actual: actual_hash,
        });
    }
    if envelope.len() < ENVELOPE_HEADER_LEN || &envelope[..8] != ENVELOPE_MAGIC {
        return Err(CacheError::InvalidEnvelope);
    }

    let nonce = &envelope[8..24];
    let mut tag_bytes = [0u8; 32];
    tag_bytes.copy_from_slice(&envelope[24..56]);
    let expected_mac = Hash::from_bytes(tag_bytes);
    let ciphertext = &envelope[56..];

    let mut mac_input = Vec::with_capacity(8 + 16 + ciphertext.len());
    mac_input.extend_from_slice(ENVELOPE_MAGIC);
    mac_input.extend_from_slice(nonce);
    mac_input.extend_from_slice(ciphertext);
    let computed_mac = blake3::keyed_hash(&session_key.secret, &mac_input);
    if computed_mac != expected_mac {
        return Err(CacheError::AuthenticationFailed);
    }

    let mut key_material = Vec::with_capacity(32 + 16);
    key_material.extend_from_slice(&session_key.secret);
    key_material.extend_from_slice(nonce);
    let mut keystream = vec![0u8; ciphertext.len()];
    derive_keystream(
        "linkpoint.worlds.encrypted_streaming.v1.cipher",
        &key_material,
        &mut keystream,
    );

    let mut plaintext = Vec::with_capacity(ciphertext.len());
    for (&c, &k) in ciphertext.iter().zip(keystream.iter()) {
        plaintext.push(c ^ k);
    }

    Ok(RamMeshBuffer {
        asset_hash: expected_ciphertext_hash,
        bytes: plaintext,
    })
}

#[derive(Clone, Debug)]
struct CacheEntry {
    size_bytes: usize,
    last_access_tick: u64,
}

/// Bounded local disk cache storing encrypted ciphertext blobs keyed by BLAKE3
/// hash with LRU eviction.
#[derive(Debug)]
pub struct EncryptedBlobCache {
    dir: PathBuf,
    max_bytes: usize,
    current_bytes: usize,
    access_clock: u64,
    entries: HashMap<Hash, CacheEntry>,
}

impl EncryptedBlobCache {
    /// Opens or creates an encrypted ciphertext cache at `dir` bounded to
    /// `max_bytes`.
    pub fn open(dir: impl AsRef<Path>, max_bytes: usize) -> Result<Self, CacheError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let mut cache = Self {
            dir,
            max_bytes,
            current_bytes: 0,
            access_clock: 0,
            entries: HashMap::new(),
        };

        // Re-index existing `.enc` blobs on disk.
        for entry in fs::read_dir(&cache.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("enc") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(hash) = Hash::from_hex(stem) {
                        let size = entry.metadata()?.len() as usize;
                        cache.access_clock += 1;
                        cache.current_bytes += size;
                        cache.entries.insert(
                            hash,
                            CacheEntry {
                                size_bytes: size,
                                last_access_tick: cache.access_clock,
                            },
                        );
                    }
                }
            }
        }
        cache.evict_until_within_cap()?;
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, hash: &Hash) -> bool {
        self.entries.contains_key(hash)
    }

    /// Inserts an encrypted ciphertext blob into the bounded disk cache.
    ///
    /// Rejects raw `.glb` / `.fbx` payloads and enforces LRU eviction to keep
    /// `current_bytes <= max_bytes`.
    pub fn put_ciphertext(
        &mut self,
        expected_hash: Hash,
        ciphertext: &[u8],
    ) -> Result<Vec<Hash>, CacheError> {
        // Defense-in-depth guardrail: never allow raw .glb or .fbx geometry on disk.
        if looks_like_raw_mesh(ciphertext) {
            return Err(CacheError::PlaintextMeshRejected);
        }
        if ciphertext.len() < ENVELOPE_HEADER_LEN || &ciphertext[..8] != ENVELOPE_MAGIC {
            return Err(CacheError::InvalidEnvelope);
        }
        let actual_hash = blake3::hash(ciphertext);
        if actual_hash != expected_hash {
            return Err(CacheError::HashMismatch {
                expected: expected_hash,
                actual: actual_hash,
            });
        }
        if ciphertext.len() > self.max_bytes {
            return Err(CacheError::EntryExceedsCacheCap {
                entry_bytes: ciphertext.len(),
                max_bytes: self.max_bytes,
            });
        }

        if let Some(existing) = self.entries.get_mut(&expected_hash) {
            self.access_clock += 1;
            existing.last_access_tick = self.access_clock;
            return Ok(Vec::new());
        }

        let evicted = self.evict_for_space(ciphertext.len())?;

        let blob_path = self.blob_path(&expected_hash);
        fs::write(&blob_path, ciphertext)?;

        self.access_clock += 1;
        self.current_bytes += ciphertext.len();
        self.entries.insert(
            expected_hash,
            CacheEntry {
                size_bytes: ciphertext.len(),
                last_access_tick: self.access_clock,
            },
        );
        Ok(evicted)
    }

    /// Reads an encrypted ciphertext blob from disk, verifies its BLAKE3 hash,
    /// and updates its LRU recency.
    pub fn get_ciphertext(&mut self, hash: &Hash) -> Result<Option<Vec<u8>>, CacheError> {
        if !self.entries.contains_key(hash) {
            return Ok(None);
        }
        let path = self.blob_path(hash);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(removed) = self.entries.remove(hash) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.size_bytes);
                }
                return Ok(None);
            }
            Err(e) => return Err(CacheError::Io(e)),
        };

        let actual = blake3::hash(&bytes);
        if actual != *hash {
            return Err(CacheError::HashMismatch {
                expected: *hash,
                actual,
            });
        }

        self.access_clock += 1;
        if let Some(entry) = self.entries.get_mut(hash) {
            entry.last_access_tick = self.access_clock;
        }
        Ok(Some(bytes))
    }

    fn blob_path(&self, hash: &Hash) -> PathBuf {
        self.dir.join(format!("{}.enc", hash.to_hex()))
    }

    fn evict_until_within_cap(&mut self) -> Result<Vec<Hash>, CacheError> {
        self.evict_for_space(0)
    }

    fn evict_for_space(&mut self, needed_bytes: usize) -> Result<Vec<Hash>, CacheError> {
        let mut evicted = Vec::new();
        while self.current_bytes + needed_bytes > self.max_bytes {
            let lru_hash = match self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_access_tick)
                .map(|(h, _)| *h)
            {
                Some(h) => h,
                None => break,
            };
            if let Some(removed) = self.entries.remove(&lru_hash) {
                self.current_bytes = self.current_bytes.saturating_sub(removed.size_bytes);
                let _ = fs::remove_file(self.blob_path(&lru_hash));
                evicted.push(lru_hash);
            }
        }
        Ok(evicted)
    }
}

fn derive_keystream(context: &str, key_material: &[u8], out: &mut [u8]) {
    let mut hasher = blake3::Hasher::new_derive_key(context);
    hasher.update(key_material);
    hasher.finalize_xof().fill(out);
}

fn looks_like_raw_mesh(bytes: &[u8]) -> bool {
    bytes.starts_with(GLB_MAGIC) || bytes.starts_with(FBX_MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linkpoint_worlds_cache_test_{}_{}",
            label,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn test_key() -> SessionKey {
        SessionKey {
            key_id: "sess-1".to_string(),
            secret: [42u8; 32],
            issued_at_ms: 0,
            expires_at_ms: 60_000,
        }
    }

    #[test]
    fn rejects_raw_glb_and_fbx_writes_to_disk() {
        let dir = temp_cache_dir("reject_raw");
        let mut cache = EncryptedBlobCache::open(&dir, 1024 * 1024).unwrap();

        let raw_glb = b"glTF\x02\x00\x00\x00raw-mesh-bytes";
        let err = cache
            .put_ciphertext(blake3::hash(raw_glb), raw_glb)
            .unwrap_err();
        assert!(matches!(err, CacheError::PlaintextMeshRejected));

        let raw_fbx = b"Kaydara FBX Binary  \x00raw-fbx-bytes";
        let err = cache
            .put_ciphertext(blake3::hash(raw_fbx), raw_fbx)
            .unwrap_err();
        assert!(matches!(err, CacheError::PlaintextMeshRejected));

        assert!(cache.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_eviction_enforces_byte_cap_and_ram_decryption_roundtrips() {
        let dir = temp_cache_dir("lru");
        let key = test_key();

        let mesh_a = b"glTF\x02\x00\x00\x00mesh-a-payload-0123456789";
        let mesh_b = b"glTF\x02\x00\x00\x00mesh-b-payload-0123456789";
        let mesh_c = b"glTF\x02\x00\x00\x00mesh-c-payload-0123456789";

        let ct_a = encrypt_asset_for_streaming(mesh_a, &key, [1u8; 16]);
        let ct_b = encrypt_asset_for_streaming(mesh_b, &key, [2u8; 16]);
        let ct_c = encrypt_asset_for_streaming(mesh_c, &key, [3u8; 16]);

        let h_a = blake3::hash(&ct_a);
        let h_b = blake3::hash(&ct_b);
        let h_c = blake3::hash(&ct_c);

        // Cap holds 2 entries, not 3.
        let cap = ct_a.len() + ct_b.len() + 16;
        let mut cache = EncryptedBlobCache::open(&dir, cap).unwrap();

        cache.put_ciphertext(h_a, &ct_a).unwrap();
        cache.put_ciphertext(h_b, &ct_b).unwrap();
        // Touch A so B becomes least recently used.
        let loaded_a = cache.get_ciphertext(&h_a).unwrap().unwrap();
        let ram_a = decrypt_asset_in_ram(h_a, &loaded_a, &key).unwrap();
        assert_eq!(ram_a.as_bytes(), mesh_a);

        // Insert C -> B must be evicted.
        let evicted = cache.put_ciphertext(h_c, &ct_c).unwrap();
        assert_eq!(evicted, vec![h_b]);
        assert!(cache.contains(&h_a));
        assert!(!cache.contains(&h_b));
        assert!(cache.contains(&h_c));
        assert!(cache.current_bytes() <= cap);

        let _ = fs::remove_dir_all(&dir);
    }
}
