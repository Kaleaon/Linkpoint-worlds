//! Unified encrypted UGC asset loader with non-blocking placeholder geometry,
//! ChaCha20-Poly1305 `EncryptedAssetBlob` verification, `LicenseEnvelope` CEK unwrapping,
//! volatile-RAM decryption, standard glTF 2.0 parsing, and forensic watermarking.
//!
//! Spawning an uncached encrypted asset immediately renders a bounding-box or
//! low-poly placeholder with a subtle progress indicator (`0.0..=1.0`) while
//! `iroh-blobs` transfer and RAM decryption run, then smoothly blends into the
//! RAM-decrypted mesh without writing any raw `.glb`/`.fbx` files to disk.
//! Any cache, signature, license, decryption, or GLB parse failure exits the
//! `decrypting: true` state and transitions to `AssetRenderState::Failed` with a
//! plain-language reason and explicit `retry()` recovery path.

use loro::TreeID;
use zeroize::Zeroize;

use blake3::Hash;

use crate::blob::{AssetHash, EncryptedAssetBlob};
use crate::crdt::WorldCrdt;
use crate::encrypted_cache::{
    decrypt_verified_in_ram, CacheError, EncryptedBlobCache, RamMeshBuffer,
};
use crate::envelope::LicenseEnvelope;
use crate::error::AssetError;
use crate::glb::{GpuUploadBuffer, VolatileMesh};
use crate::identity::ViewerSessionKeypair;
use crate::manifold::Vec3d;
use crate::p2p_blobs::{BlobSource, EncryptedDiskBlobCache, FetchSource};
use crate::session_keys::SessionKeyManager;
use crate::watermark::apply_watermark_in_ram;

/// Result of loading a UGC mesh on the client, ready for GPU upload.
pub struct LoadedAsset {
    pub asset_hash: AssetHash,
    pub fetch_source: FetchSource,
    pub gpu_buffer: GpuUploadBuffer,
}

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

/// Known unsupported required glTF 2.0 extension category with actionable export guidance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedGltfExtensionKind {
    /// Model requires `KHR_draco_mesh_compression`.
    DracoMeshCompression,
    /// Model requires `KHR_mesh_quantization`.
    MeshQuantization,
    /// Model requires another unsupported glTF 2.0 extension.
    Other,
}

/// Plain-language failure category surfaced to the viewer UI when an asset cannot be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetFailureReason {
    /// Network or peer transfer could not fetch the item.
    TransferUnavailable,
    /// Downloaded or cached data failed integrity checks.
    CorruptedDownload,
    /// Creator verification failed for this item.
    UnverifiedCreator,
    /// Viewing access pass is expired, mismatched, or invalid.
    LicenseUnavailable,
    /// Unlocking the item failed with the current key or access pass.
    DecryptionFailed,
    /// The 3D model file is malformed or unsupported.
    UnsupportedModelFormat,
    /// The 3D model requires an unsupported glTF 2.0 extension.
    UnsupportedGltfExtension(UnsupportedGltfExtensionKind),
    /// Local storage could not read or save the cached item.
    LocalCacheError,
}

impl AssetFailureReason {
    /// Returns a plain-language explanation suitable for direct display in the viewer UI.
    /// Never exposes protocol jargon, raw hashes, or internal error variants.
    pub fn user_message(self) -> &'static str {
        match self {
            Self::TransferUnavailable => {
                "This item couldn't be downloaded right now. Check your connection and try again."
            }
            Self::CorruptedDownload => {
                "The downloaded item was damaged in transit. Try loading it again."
            }
            Self::UnverifiedCreator => "This item couldn't be verified as coming from its creator.",
            Self::LicenseUnavailable => {
                "Your access pass for this item has expired or isn't valid anymore."
            }
            Self::DecryptionFailed => {
                "This item couldn't be unlocked right now. Try refreshing your access."
            }
            Self::UnsupportedModelFormat => "This 3D item uses a format that can't be displayed.",
            Self::UnsupportedGltfExtension(UnsupportedGltfExtensionKind::DracoMeshCompression) => {
                "This 3D model requires KHR_draco_mesh_compression, which isn't supported. Re-export the GLB with Draco mesh compression disabled."
            }
            Self::UnsupportedGltfExtension(UnsupportedGltfExtensionKind::MeshQuantization) => {
                "This 3D model requires KHR_mesh_quantization, which isn't supported. Re-export the GLB with mesh quantization disabled."
            }
            Self::UnsupportedGltfExtension(UnsupportedGltfExtensionKind::Other) => {
                "This 3D model requires an unsupported glTF extension. Re-export the GLB as standard glTF 2.0 with required extensions disabled."
            }
            Self::LocalCacheError => {
                "There was a problem saving this item on your device. Try again."
            }
        }
    }

    /// Whether a single user retry action can plausibly recover from this failure.
    pub fn is_retryable(self) -> bool {
        match self {
            Self::TransferUnavailable
            | Self::CorruptedDownload
            | Self::LicenseUnavailable
            | Self::DecryptionFailed
            | Self::LocalCacheError => true,
            Self::UnverifiedCreator
            | Self::UnsupportedModelFormat
            | Self::UnsupportedGltfExtension(_) => false,
        }
    }

    pub fn from_asset_error(err: &AssetError) -> Self {
        match err {
            AssetError::BlobNotFound(_) => Self::TransferUnavailable,
            AssetError::HashMismatch { .. } => Self::CorruptedDownload,
            AssetError::InvalidCreatorSignature
            | AssetError::DidKeyMismatch
            | AssetError::InvalidDid(_) => Self::UnverifiedCreator,
            AssetError::EnvelopeExpired { .. }
            | AssetError::EnvelopeViewerMismatch { .. }
            | AssetError::EnvelopeAssetMismatch { .. }
            | AssetError::InvalidAuthoritySignature
            | AssetError::InvalidBuyerReceipt
            | AssetError::EnvelopeTooLarge { .. }
            | AssetError::MissingViewerCredentials => Self::LicenseUnavailable,
            AssetError::KeyUnwrapFailed
            | AssetError::BlobDecryptionFailed
            | AssetError::EncryptionFailed => Self::DecryptionFailed,
            AssetError::UnsupportedGltfExtension { extension, .. } => {
                let kind = match extension.as_str() {
                    "KHR_draco_mesh_compression" => {
                        UnsupportedGltfExtensionKind::DracoMeshCompression
                    }
                    "KHR_mesh_quantization" => UnsupportedGltfExtensionKind::MeshQuantization,
                    _ => UnsupportedGltfExtensionKind::Other,
                };
                Self::UnsupportedGltfExtension(kind)
            }
            AssetError::InvalidFormat(_)
            | AssetError::MeshTooSmallForWatermark { .. }
            | AssetError::WatermarkCorrupted { .. }
            | AssetError::VertexCountMismatch { .. }
            | AssetError::Serialization(_)
            | AssetError::SceneObjectNotFound(_)
            | AssetError::PlaintextMeshRejected => Self::UnsupportedModelFormat,
            AssetError::Io(_) | AssetError::EntryExceedsCacheCap { .. } => Self::LocalCacheError,
        }
    }

    pub fn from_cache_error(err: &CacheError) -> Self {
        match err {
            CacheError::HashMismatch { .. } => Self::CorruptedDownload,
            CacheError::InvalidEnvelope | CacheError::PlaintextMeshRejected => {
                Self::UnsupportedModelFormat
            }
            CacheError::AuthenticationFailed => Self::DecryptionFailed,
            CacheError::Io(_) | CacheError::EntryExceedsCacheCap { .. } => Self::LocalCacheError,
        }
    }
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
    /// Loading failed; exits `decrypting: true` and surfaces a plain-language reason + retry flag.
    Failed {
        kind: PlaceholderKind,
        reason: AssetFailureReason,
        retryable: bool,
    },
}

/// Canonical client-side encrypted asset loader.
///
/// Unifies:
/// - Non-blocking placeholder rendering (`Placeholder -> BlendingIn -> Ready` / `Failed` + `retry`),
/// - Partitioned, bounded LRU disk caching (`EncryptedDiskBlobCache`) with self-healing corruption recovery,
/// - Pluggable P2P blob fetching (`BlobSource` / `IrohBlobsSwarm`),
/// - BLAKE3 content verification and creator DID signature verification *before* decryption,
/// - `LicenseEnvelope` CEK unwrapping and ChaCha20-Poly1305 decryption strictly in volatile RAM,
/// - Standard glTF 2.0 `.glb` parsing and in-RAM forensic watermarking before GPU upload.
pub struct EncryptedAssetLoader {
    viewer_did: Option<String>,
    session_keypair: Option<ViewerSessionKeypair>,
    disk_cache: Option<EncryptedDiskBlobCache>,

    asset_hash: AssetHash,
    placeholder: PlaceholderKind,
    expected_ciphertext_len: usize,
    received_ciphertext: Vec<u8>,
    ram_mesh: Option<RamMeshBuffer>,
    loaded_asset: Option<LoadedAsset>,
    state: AssetRenderState,
    blend_duration_ms: u64,
    blend_elapsed_ms: u64,
}

impl EncryptedAssetLoader {
    /// Creates a viewer-scoped encrypted asset loader with DID credentials, ephemeral X25519
    /// session keypair, and optional bounded LRU encrypted disk cache.
    pub fn new(
        viewer_did: impl Into<String>,
        session_keypair: ViewerSessionKeypair,
        disk_cache: Option<EncryptedDiskBlobCache>,
    ) -> Self {
        let placeholder = PlaceholderKind::BoundingBox {
            half_extents: Vec3d::new(0.5, 0.5, 0.5),
        };
        Self {
            viewer_did: Some(viewer_did.into()),
            session_keypair: Some(session_keypair),
            disk_cache,
            asset_hash: AssetHash([0u8; 32]),
            placeholder,
            expected_ciphertext_len: 1,
            received_ciphertext: Vec::new(),
            ram_mesh: None,
            loaded_asset: None,
            state: AssetRenderState::Placeholder {
                kind: placeholder,
                progress: 0.0,
                decrypting: false,
            },
            blend_duration_ms: 150,
            blend_elapsed_ms: 0,
        }
    }

    /// Spawns a non-blocking streaming placeholder loader for a specific content-addressed
    /// `AssetHash` using the full ChaCha20-Poly1305 + creator DID + `LicenseEnvelope` +
    /// glTF 2.0 + forensic watermarking pipeline.
    pub fn spawn_for_asset(
        asset_hash: AssetHash,
        placeholder: PlaceholderKind,
        expected_ciphertext_len: usize,
        viewer_did: impl Into<String>,
        session_keypair: ViewerSessionKeypair,
        disk_cache: Option<EncryptedDiskBlobCache>,
    ) -> Self {
        Self {
            viewer_did: Some(viewer_did.into()),
            session_keypair: Some(session_keypair),
            disk_cache,
            asset_hash,
            placeholder,
            expected_ciphertext_len: expected_ciphertext_len.max(1),
            received_ciphertext: Vec::with_capacity(expected_ciphertext_len),
            ram_mesh: None,
            loaded_asset: None,
            state: AssetRenderState::Placeholder {
                kind: placeholder,
                progress: 0.0,
                decrypting: false,
            },
            blend_duration_ms: 150,
            blend_elapsed_ms: 0,
        }
    }

    /// Spawns a new encrypted asset loader for session-key streaming. Immediately enters
    /// `AssetRenderState::Placeholder` (`progress = 0.0`) so the viewer can render placeholder
    /// geometry on the very first frame (`< 100 ms`).
    pub fn spawn(
        asset_hash: Hash,
        placeholder: PlaceholderKind,
        expected_ciphertext_len: usize,
    ) -> Self {
        Self {
            viewer_did: None,
            session_keypair: None,
            disk_cache: None,
            asset_hash: AssetHash(*asset_hash.as_bytes()),
            placeholder,
            expected_ciphertext_len: expected_ciphertext_len.max(1),
            received_ciphertext: Vec::with_capacity(expected_ciphertext_len),
            ram_mesh: None,
            loaded_asset: None,
            state: AssetRenderState::Placeholder {
                kind: placeholder,
                progress: 0.0,
                decrypting: false,
            },
            blend_duration_ms: 150,
            blend_elapsed_ms: 0,
        }
    }

    pub fn viewer_did(&self) -> &str {
        self.viewer_did.as_deref().unwrap_or("")
    }

    pub fn session_public_key(&self) -> Option<[u8; 32]> {
        self.session_keypair
            .as_ref()
            .map(ViewerSessionKeypair::public_key_bytes)
    }

    pub fn asset_hash(&self) -> Hash {
        Hash::from_bytes(*self.asset_hash.as_bytes())
    }

    pub fn content_hash(&self) -> AssetHash {
        self.asset_hash
    }

    pub fn render_state(&self) -> AssetRenderState {
        self.state
    }

    /// Returns the RAM-decrypted raw mesh buffer once ready (session-key streaming path).
    pub fn ram_mesh(&self) -> Option<&RamMeshBuffer> {
        self.ram_mesh.as_ref()
    }

    /// Returns the watermarked, GPU-ready `LoadedAsset` once ready (or during blend-in).
    pub fn loaded_asset(&self) -> Option<&LoadedAsset> {
        self.loaded_asset.as_ref()
    }

    /// Returns the watermarked `GpuUploadBuffer` once ready (or during blend-in).
    pub fn gpu_buffer(&self) -> Option<&GpuUploadBuffer> {
        self.loaded_asset.as_ref().map(|a| &a.gpu_buffer)
    }

    /// Clears buffered ciphertext and decoded state, resets the render state to
    /// `AssetRenderState::Placeholder` (`progress: 0.0, decrypting: false`), and allows a fresh
    /// cache or swarm fetch.
    pub fn retry(&mut self) {
        self.received_ciphertext.zeroize();
        self.received_ciphertext.clear();
        self.ram_mesh = None;
        self.loaded_asset = None;
        self.blend_elapsed_ms = 0;
        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress: 0.0,
            decrypting: false,
        };
    }

    /// Checks the bounded encrypted disk cache (`EncryptedDiskBlobCache`) first for the full
    /// ChaCha20-Poly1305 + `LicenseEnvelope` + watermarking pipeline.
    ///
    /// Corrupted `.encblob` files are self-healed (deleted) and returned as a cache miss (`Ok(false)`).
    /// Any decryption, signature, license, or GLB parse error transitions `render_state()` to
    /// `AssetRenderState::Failed`.
    pub fn try_load_from_disk_cache(
        &mut self,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<bool, AssetError> {
        let Some(cache) = &self.disk_cache else {
            return Ok(false);
        };
        let cached_bytes = match cache.get_encrypted_blob(&self.asset_hash) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(false),
            Err(err) => {
                self.enter_failed_asset_error(&err);
                return Err(err);
            }
        };

        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress: 1.0,
            decrypting: true,
        };

        let result = (|| {
            let blob = EncryptedAssetBlob::from_bytes(&cached_bytes)?;
            drop(cached_bytes);
            self.decrypt_and_watermark_verified_blob(&self.asset_hash, blob, envelope, now_unix)
        })();

        match result {
            Ok(gpu_buffer) => {
                self.loaded_asset = Some(LoadedAsset {
                    asset_hash: self.asset_hash,
                    fetch_source: FetchSource::LocalDiskCache,
                    gpu_buffer,
                });
                self.blend_elapsed_ms = 0;
                self.state = AssetRenderState::BlendingIn {
                    kind: self.placeholder,
                    blend_factor: 0.0,
                };
                Ok(true)
            }
            Err(err) => {
                self.enter_failed_asset_error(&err);
                Err(err)
            }
        }
    }

    /// Loads `self.asset_hash` using the bounded disk cache first (with self-healing corruption
    /// recovery) and falling back to the pluggable [`BlobSource`], updating `render_state()`
    /// across `Placeholder -> BlendingIn` or `Failed`.
    pub fn load_from_swarm<S: BlobSource + ?Sized>(
        &mut self,
        swarm: &mut S,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<&LoadedAsset, AssetError> {
        if self.try_load_from_disk_cache(envelope, now_unix)? {
            return Ok(self
                .loaded_asset
                .as_ref()
                .expect("loaded_asset populated on disk cache hit"));
        }

        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress: 1.0,
            decrypting: true,
        };

        match self.load_by_hash(&self.asset_hash, swarm, envelope, now_unix) {
            Ok(loaded) => {
                self.loaded_asset = Some(loaded);
                self.blend_elapsed_ms = 0;
                self.state = AssetRenderState::BlendingIn {
                    kind: self.placeholder,
                    blend_factor: 0.0,
                };
                Ok(self
                    .loaded_asset
                    .as_ref()
                    .expect("loaded_asset populated on swarm fetch"))
            }
            Err(err) => {
                self.enter_failed_asset_error(&err);
                Err(err)
            }
        }
    }

    /// Checks the bounded session-key encrypted disk cache first. If a verified ciphertext
    /// blob is already cached, decrypts strictly in RAM and begins smooth swap.
    /// Any cache or decryption error transitions `render_state()` to `AssetRenderState::Failed`.
    pub fn try_load_from_cache(
        &mut self,
        cache: &mut EncryptedBlobCache,
        keys: &SessionKeyManager,
        now_ms: u64,
    ) -> Result<bool, CacheError> {
        let hash = Hash::from_bytes(*self.asset_hash.as_bytes());
        let cached = match cache.get_ciphertext(&hash) {
            Ok(opt) => opt,
            Err(err) => {
                self.enter_failed_cache_error(&err);
                return Err(err);
            }
        };
        if let Some(ciphertext) = cached {
            self.state = AssetRenderState::Placeholder {
                kind: self.placeholder,
                progress: 1.0,
                decrypting: true,
            };
            if let Err(err) = self.finish_with_ciphertext(&ciphertext, keys, now_ms) {
                self.enter_failed_cache_error(&err);
                return Err(err);
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Appends a streamed `iroh-blobs` ciphertext chunk and updates the subtle
    /// placeholder progress indicator.
    pub fn on_stream_chunk(&mut self, chunk: &[u8]) {
        if !matches!(self.state, AssetRenderState::Placeholder { .. }) {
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

    /// Finalizes a streamed ChaCha20-Poly1305 `EncryptedAssetBlob` transfer:
    /// verifies BLAKE3 hash, persists verified ciphertext to the bounded LRU disk cache (if
    /// configured), verifies creator DID signature, unwraps CEK from `LicenseEnvelope`, decrypts
    /// in volatile RAM, parses standard glTF 2.0 `.glb`, applies forensic watermark, and begins
    /// smooth blend-in.
    ///
    /// On ANY error, exits `decrypting: true` and transitions `render_state()` to
    /// `AssetRenderState::Failed`.
    pub fn on_stream_complete_encrypted(
        &mut self,
        fetch_source: FetchSource,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<(), AssetError> {
        self.state = AssetRenderState::Placeholder {
            kind: self.placeholder,
            progress: 1.0,
            decrypting: true,
        };
        let mut encrypted_bytes = std::mem::take(&mut self.received_ciphertext);

        let result = (|| {
            let actual_hash = AssetHash::compute(&encrypted_bytes);
            if actual_hash != self.asset_hash {
                return Err(AssetError::HashMismatch {
                    expected: self.asset_hash.to_hex(),
                    actual: actual_hash.to_hex(),
                });
            }

            if let Some(cache) = &self.disk_cache {
                cache.put_verified_encrypted_blob(&self.asset_hash, &encrypted_bytes)?;
            }

            self.decrypt_and_watermark_verified_hash(
                &self.asset_hash,
                &encrypted_bytes,
                envelope,
                now_unix,
            )
        })();

        encrypted_bytes.zeroize();

        match result {
            Ok(gpu_buffer) => {
                self.loaded_asset = Some(LoadedAsset {
                    asset_hash: self.asset_hash,
                    fetch_source,
                    gpu_buffer,
                });
                self.blend_elapsed_ms = 0;
                self.state = AssetRenderState::BlendingIn {
                    kind: self.placeholder,
                    blend_factor: 0.0,
                };
                Ok(())
            }
            Err(err) => {
                self.enter_failed_asset_error(&err);
                Err(err)
            }
        }
    }

    /// Finalizes a session-key `iroh-blobs` transfer: stores verified ciphertext in the
    /// bounded LRU disk cache, decrypts strictly into volatile RAM, and starts the smooth
    /// transition from placeholder to decrypted mesh.
    ///
    /// On ANY error, exits `decrypting: true` and transitions `render_state()` to
    /// `AssetRenderState::Failed`.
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
        let hash = Hash::from_bytes(*self.asset_hash.as_bytes());
        if let Err(err) = cache.put_ciphertext(hash, &ciphertext) {
            self.enter_failed_cache_error(&err);
            return Err(err);
        }
        if let Err(err) = self.finish_with_ciphertext(&ciphertext, keys, now_ms) {
            self.enter_failed_cache_error(&err);
            return Err(err);
        }
        Ok(())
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

    /// Loads a scene object from `WorldCrdt`, fetches its encrypted base blob via `BlobSource`,
    /// verifies creator provenance, decrypts in volatile RAM, and applies the viewer watermark.
    pub fn load_scene_object<S: BlobSource + ?Sized>(
        &self,
        crdt: &WorldCrdt,
        node: TreeID,
        swarm: &mut S,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<LoadedAsset, AssetError> {
        let asset_hash = crdt.get_object_asset_hash(node)?;
        self.load_by_hash(&asset_hash, swarm, envelope, now_unix)
    }

    /// Loads an asset by its shared BLAKE3 `AssetHash`.
    ///
    /// If a local disk cache entry is corrupted on disk, `EncryptedDiskBlobCache::get_encrypted_blob`
    /// deletes the bad `.encblob` file and returns a cache miss so this method automatically
    /// self-heals by re-fetching from `swarm`.
    pub fn load_by_hash<S: BlobSource + ?Sized>(
        &self,
        asset_hash: &AssetHash,
        swarm: &mut S,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<LoadedAsset, AssetError> {
        if let Some(cache) = &self.disk_cache {
            if let Some(encrypted_bytes) = cache.get_encrypted_blob(asset_hash)? {
                let blob = EncryptedAssetBlob::from_bytes(&encrypted_bytes)?;
                drop(encrypted_bytes);
                let gpu_buffer =
                    self.decrypt_and_watermark_verified_blob(asset_hash, blob, envelope, now_unix)?;
                return Ok(LoadedAsset {
                    asset_hash: *asset_hash,
                    fetch_source: FetchSource::LocalDiskCache,
                    gpu_buffer,
                });
            }
        }

        let viewer_did = self
            .viewer_did
            .as_deref()
            .ok_or(AssetError::MissingViewerCredentials)?;
        let (encrypted_bytes, fetch_source) = swarm.fetch_blob(viewer_did, asset_hash)?;

        // Verify BLAKE3 content hash once before persisting to disk or decrypting.
        let actual_hash = AssetHash::compute(&encrypted_bytes);
        if &actual_hash != asset_hash {
            return Err(AssetError::HashMismatch {
                expected: asset_hash.to_hex(),
                actual: actual_hash.to_hex(),
            });
        }

        // If a local disk cache is configured, persist ONLY the verified encrypted base blob.
        if let Some(cache) = &self.disk_cache {
            cache.put_verified_encrypted_blob(asset_hash, &encrypted_bytes)?;
        }

        let gpu_buffer = self.decrypt_and_watermark_verified_hash(
            asset_hash,
            &encrypted_bytes,
            envelope,
            now_unix,
        )?;

        Ok(LoadedAsset {
            asset_hash: *asset_hash,
            fetch_source,
            gpu_buffer,
        })
    }

    /// Verifies BLAKE3 hash + creator DID signature BEFORE decryption, then decrypts and
    /// watermarks the mesh exclusively in volatile RAM.
    pub fn verify_decrypt_and_watermark_in_ram(
        &self,
        expected_hash: &AssetHash,
        encrypted_blob_bytes: &[u8],
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<GpuUploadBuffer, AssetError> {
        // 1. Verify BLAKE3 content hash.
        let actual_hash = AssetHash::compute(encrypted_blob_bytes);
        if &actual_hash != expected_hash {
            return Err(AssetError::HashMismatch {
                expected: expected_hash.to_hex(),
                actual: actual_hash.to_hex(),
            });
        }

        self.decrypt_and_watermark_verified_hash(
            expected_hash,
            encrypted_blob_bytes,
            envelope,
            now_unix,
        )
    }

    /// Decrypts and watermarks an encrypted blob whose BLAKE3 content hash has already been
    /// verified against `expected_hash`.
    pub(crate) fn decrypt_and_watermark_verified_hash(
        &self,
        expected_hash: &AssetHash,
        encrypted_blob_bytes: &[u8],
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<GpuUploadBuffer, AssetError> {
        let blob = EncryptedAssetBlob::from_bytes(encrypted_blob_bytes)?;
        self.decrypt_and_watermark_verified_blob(expected_hash, blob, envelope, now_unix)
    }

    fn decrypt_and_watermark_verified_blob(
        &self,
        expected_hash: &AssetHash,
        blob: EncryptedAssetBlob,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<GpuUploadBuffer, AssetError> {
        let viewer_did = self
            .viewer_did
            .as_deref()
            .ok_or(AssetError::MissingViewerCredentials)?;
        let session_keypair = self
            .session_keypair
            .as_ref()
            .ok_or(AssetError::MissingViewerCredentials)?;

        // 1. Verify creator DID signature BEFORE decryption.
        let verified_header = blob.verify_creator_signature_with_header()?;

        // 2. Verify license authority signature, expiry, viewer binding, and unwrap CEK in RAM.
        let cek =
            envelope.verify_and_unwrap_cek(expected_hash, viewer_did, session_keypair, now_unix)?;

        // 3. Decrypt base blob exclusively in volatile RAM (`Zeroizing<Vec<u8>>`).
        let plaintext_glb = blob.decrypt_in_ram_with_verified_header(&cek, &verified_header)?;
        drop(verified_header);
        drop(blob);

        // 4. Parse GLB in RAM and apply per-viewer micro-shift watermark before GPU upload.
        let mut volatile_mesh = VolatileMesh::from_glb_bytes(&plaintext_glb)?;
        drop(plaintext_glb);
        apply_watermark_in_ram(
            &mut volatile_mesh,
            expected_hash.as_bytes(),
            &envelope.payload.watermark_patch,
        )?;

        // 5. Produce GPU upload buffer; `cek` and `volatile_mesh` zeroize on drop.
        Ok(volatile_mesh.into_gpu_upload_buffer(*expected_hash.as_bytes()))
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
        let hash = Hash::from_bytes(*self.asset_hash.as_bytes());
        let mesh = decrypt_verified_in_ram(hash, ciphertext, key)?;
        self.ram_mesh = Some(mesh);
        self.blend_elapsed_ms = 0;
        self.state = AssetRenderState::BlendingIn {
            kind: self.placeholder,
            blend_factor: 0.0,
        };
        Ok(())
    }

    fn enter_failed_asset_error(&mut self, err: &AssetError) {
        let reason = AssetFailureReason::from_asset_error(err);
        self.state = AssetRenderState::Failed {
            kind: self.placeholder,
            reason,
            retryable: reason.is_retryable(),
        };
    }

    fn enter_failed_cache_error(&mut self, err: &CacheError) {
        let reason = AssetFailureReason::from_cache_error(err);
        self.state = AssetRenderState::Failed {
            kind: self.placeholder,
            reason,
            retryable: reason.is_retryable(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
