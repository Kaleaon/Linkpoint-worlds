//! Encrypted UGC asset loader with immediate placeholder geometry.
//!
//! Spawning an uncached encrypted asset immediately renders a bounding-box or
//! low-poly placeholder with a subtle progress indicator (`0.0..=1.0`) while
//! `iroh-blobs` transfer and RAM decryption run, then smoothly blends into the
//! RAM-decrypted mesh without writing any raw `.glb`/`.fbx` files to disk.

use crate::blake3::Hash;
use crate::encrypted_cache::{decrypt_asset_in_ram, CacheError, EncryptedBlobCache, RamMeshBuffer};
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
            received_ciphertext: Vec::new(),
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
        let mesh = decrypt_asset_in_ram(self.asset_hash, ciphertext, key)?;
        self.ram_mesh = Some(mesh);
        self.blend_elapsed_ms = 0;
        self.state = AssetRenderState::BlendingIn {
            kind: self.placeholder,
            blend_factor: 0.0,
        };
        Ok(())
    }
}
