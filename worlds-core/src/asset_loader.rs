//! Encrypted UGC asset loader with immediate placeholder geometry.
//!
//! Spawning an uncached encrypted asset immediately renders a bounding-box or
//! low-poly placeholder with a subtle progress indicator (`0.0..=1.0`) while
//! `iroh-blobs` transfer and RAM decryption run, then smoothly blends into the
//! RAM-decrypted mesh without writing any raw `.glb`/`.fbx` files to disk.

use crate::blake3::Hash;
use crate::encrypted_cache::{
    decrypt_verified_in_ram, CacheError, EncryptedBlobCache, RamMeshBuffer,
};
use crate::manifold::Vec3d;
use crate::session_keys::SessionKeyManager;

/// Placeholder geometry rendered immediately (`< 100 ms` / tick 0) on spawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlaceholderKind {
    BoundingBox {
        half_extents: Vec3d,
    },
    LowPolyProxy {
        triangle_budget: u32,
        half_extents: Vec3d,
    },
}

/// Visual render state exposed to the viewer shell each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AssetRenderState {
    /// Showing placeholder geometry with a subtle transfer/decryption progress indicator.
    Placeholder {
        kind: PlaceholderKind,
        progress: f32,
        decrypting: bool,
    },
    /// Smoothly cross-fading from placeholder to RAM-decrypted mesh (`0.0..1.0`).
    BlendingIn {
        kind: PlaceholderKind,
        blend_factor: f32,
    },
    /// Fully swapped to the RAM-decrypted mesh.
    Ready,
    /// Waiting for key recovery or retry while keeping placeholder visible.
    AwaitingKeyRecovery { kind: PlaceholderKind },
}

/// Per-asset streaming and RAM decryption controller.
pub struct EncryptedAssetLoader {
    asset_hash: Hash,
    placeholder: PlaceholderKind,
    expected_ciphertext_len: usize,
    received_ciphertext: Vec<u8>,
    ram_mesh: Option<RamMeshBuffer>,
    state: AssetRenderState,
    blend_duration_ms: u64,
    blend_elapsed_ms: u64,
}

impl EncryptedAssetLoader {
    /// Spawns a new encrypted asset loader. Immediately enters
    /// `AssetRenderState::Placeholder` (`progress = 0.0`) so the viewer can
    /// render placeholder geometry on the very first frame (`< 100 ms`).
    pub fn spawn(
        asset_hash: Hash,
        placeholder: PlaceholderKind,
        expected_ciphertext_len: usize,
    ) -> Self {
        Self {
            asset_hash,
            placeholder,
            expected_ciphertext_len: expected_ciphertext_len.max(1),
            received_ciphertext: Vec::with_capacity(expected_ciphertext_len),
            ram_mesh: None,
            state: AssetRenderState::Placeholder {
                kind: placeholder,
                progress: 0.0,
                decrypting: false,
            },
            blend_duration_ms: 150,
            blend_elapsed_ms: 0,
        }
    }

    pub fn asset_hash(&self) -> Hash {
        self.asset_hash
    }

    pub fn render_state(&self) -> AssetRenderState {
        self.state
    }

    /// Returns the RAM-decrypted mesh once ready (or during blend-in).
    pub fn ram_mesh(&self) -> Option<&RamMeshBuffer> {
        self.ram_mesh.as_ref()
    }

    /// Checks the bounded encrypted disk cache first. If a verified ciphertext
    /// blob is already cached, decrypts strictly in RAM and begins smooth swap.
    pub fn try_load_from_cache(
        &mut self,
        cache: &mut EncryptedBlobCache,
        keys: &SessionKeyManager,
        now_ms: u64,
    ) -> Result<bool, CacheError> {
        if let Some(ciphertext) = cache.get_ciphertext(&self.asset_hash)? {
            self.finish_with_ciphertext(&ciphertext, keys, now_ms)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Appends a streamed `iroh-blobs` ciphertext chunk and updates the subtle
    /// placeholder progress indicator.
    pub fn on_stream_chunk(&mut self, chunk: &[u8]) {
        if self.ram_mesh.is_some() {
            return;
        }
        self.received_ciphertext.extend_from_slice(chunk);
        let progress = (self.received_ciphertext.len() as f32
            / self.expected_ciphertext_len as f32)
            .clamp(0.0, 0.99);
        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress,
            decrypting: false,
        };
    }

    /// Finalizes the `iroh-blobs` transfer: stores verified ciphertext in the
    /// bounded LRU disk cache, decrypts strictly into volatile RAM, and starts
    /// the smooth transition from placeholder to decrypted mesh.
    pub fn on_stream_complete(
        &mut self,
        cache: &mut EncryptedBlobCache,
        keys: &SessionKeyManager,
        now_ms: u64,
    ) -> Result<(), CacheError> {
        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress: 1.0,
            decrypting: true,
        };
        let ciphertext = std::mem::take(&mut self.received_ciphertext);
        cache.put_ciphertext(self.asset_hash, &ciphertext)?;
        self.finish_with_ciphertext(&ciphertext, keys, now_ms)
    }

    /// Advances the smooth placeholder-to-mesh blend transition.
    pub fn tick_transition(&mut self, dt_ms: u64) {
        if let AssetRenderState::BlendingIn { kind, .. } = self.state {
            self.blend_elapsed_ms = self.blend_elapsed_ms.saturating_add(dt_ms);
            if self.blend_elapsed_ms >= self.blend_duration_ms {
                self.state = AssetRenderState::Ready;
            } else {
                let factor =
                    (self.blend_elapsed_ms as f32 / self.blend_duration_ms as f32).clamp(0.0, 1.0);
                self.state = AssetRenderState::BlendingIn {
                    kind,
                    blend_factor: factor,
                };
            }
        }
    }

    fn finish_with_ciphertext(
        &mut self,
        ciphertext: &[u8],
        keys: &SessionKeyManager,
        now_ms: u64,
    ) -> Result<(), CacheError> {
        let Some(key) = keys.active_key(now_ms) else {
            self.state = AssetRenderState::AwaitingKeyRecovery {
                kind: self.placeholder,
            };
            return Ok(());
        };
        let mesh = decrypt_verified_in_ram(self.asset_hash, ciphertext, key)?;
        self.ram_mesh = Some(mesh);
        self.blend_elapsed_ms = 0;
        self.state = AssetRenderState::BlendingIn {
            kind: self.placeholder,
            blend_factor: 0.0,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blake3;
    use crate::encrypted_cache::encrypt_asset_for_streaming;
    use crate::session_keys::{KeyRetryPolicy, SessionKey};
    use std::fs;

    fn temp_cache_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linkpoint_worlds_loader_test_{}_{}",
            label,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn test_key_manager() -> (SessionKey, SessionKeyManager) {
        let key = SessionKey {
            key_id: "loader-test-key".to_string(),
            secret: [0x33u8; 32],
            issued_at_ms: 0,
            expires_at_ms: 60_000,
        };
        let mgr = SessionKeyManager::new(key.clone(), KeyRetryPolicy::default());
        (key, mgr)
    }

    #[test]
    fn spawn_preallocates_received_ciphertext_buffer() {
        let placeholder = PlaceholderKind::BoundingBox {
            half_extents: Vec3d::new(1.0, 1.0, 1.0),
        };
        let loader = EncryptedAssetLoader::spawn(blake3::hash(b"asset"), placeholder, 65_536);
        assert!(loader.received_ciphertext.capacity() >= 65_536);
    }

    #[test]
    fn on_stream_complete_rejects_hash_mismatch() {
        let dir = temp_cache_dir("stream_hash_mismatch");
        let (key, key_mgr) = test_key_manager();
        let mut cache = EncryptedBlobCache::open(&dir, 1024 * 1024).unwrap();

        let plaintext = b"glTF\x02\x00\x00\x00stream-hash-mismatch-test";
        let envelope = encrypt_asset_for_streaming(plaintext, &key, [1u8; 16]);
        let expected_hash = blake3::hash(&envelope);

        let mut corrupted = envelope.clone();
        *corrupted.last_mut().unwrap() ^= 0xFF;

        let placeholder = PlaceholderKind::BoundingBox {
            half_extents: Vec3d::new(1.0, 1.0, 1.0),
        };
        let mut loader = EncryptedAssetLoader::spawn(expected_hash, placeholder, corrupted.len());
        loader.on_stream_chunk(&corrupted);

        let err = loader
            .on_stream_complete(&mut cache, &key_mgr, 100)
            .unwrap_err();
        assert!(
            matches!(err, CacheError::HashMismatch { expected, .. } if expected == expected_hash)
        );
        assert!(loader.ram_mesh().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_load_from_cache_rejects_hash_mismatch_on_corrupted_disk_blob() {
        let dir = temp_cache_dir("cache_hash_mismatch");
        let (key, key_mgr) = test_key_manager();
        let mut cache = EncryptedBlobCache::open(&dir, 1024 * 1024).unwrap();

        let plaintext = b"glTF\x02\x00\x00\x00cache-hash-mismatch-test";
        let envelope = encrypt_asset_for_streaming(plaintext, &key, [2u8; 16]);
        let expected_hash = blake3::hash(&envelope);

        cache.put_ciphertext(expected_hash, &envelope).unwrap();

        // Corrupt the cached `.enc` blob on disk.
        let blob_path = dir.join(format!("{}.enc", expected_hash.to_hex()));
        let mut on_disk = fs::read(&blob_path).unwrap();
        *on_disk.last_mut().unwrap() ^= 0x55;
        fs::write(&blob_path, &on_disk).unwrap();

        let placeholder = PlaceholderKind::BoundingBox {
            half_extents: Vec3d::new(1.0, 1.0, 1.0),
        };
        let mut loader = EncryptedAssetLoader::spawn(expected_hash, placeholder, envelope.len());

        let err = loader
            .try_load_from_cache(&mut cache, &key_mgr, 100)
            .unwrap_err();
        assert!(
            matches!(err, CacheError::HashMismatch { expected, .. } if expected == expected_hash)
        );
        assert!(loader.ram_mesh().is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
