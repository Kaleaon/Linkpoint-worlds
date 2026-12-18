use loro::TreeID;

use crate::blob::{AssetHash, EncryptedAssetBlob};
use crate::crdt::WorldCrdt;
use crate::envelope::LicenseEnvelope;
use crate::error::AssetError;
use crate::glb::{GpuUploadBuffer, VolatileMesh};
use crate::identity::ViewerSessionKeypair;
use crate::p2p_blobs::{EncryptedDiskBlobCache, FetchSource, IrohBlobsSwarm};
use crate::watermark::apply_watermark_in_ram;

/// Result of loading a UGC mesh on the client, ready for GPU upload.
pub struct LoadedAsset {
    pub asset_hash: AssetHash,
    pub fetch_source: FetchSource,
    pub gpu_buffer: GpuUploadBuffer,
}

/// Client-side asset loader that:
/// 1. Reads the single shared `asset_hash` from `LoroTree`.
/// 2. Fetches the encrypted base blob via `iroh-blobs` P2P swarm (optionally caching ONLY the
///    encrypted `.encblob` on disk under `cache/federated/blobs/`).
/// 3. Verifies BLAKE3 content integrity and the creator DID signature BEFORE any decryption.
/// 4. Verifies the short-lived `LicenseEnvelope` and unwraps the CEK in volatile RAM.
/// 5. Decrypts the mesh exclusively in volatile RAM (`Zeroizing<Vec<u8>>`).
/// 6. Applies the viewer's micro-shift watermark in RAM before returning `GpuUploadBuffer`.
pub struct ClientAssetLoader {
    viewer_did: String,
    session_keypair: ViewerSessionKeypair,
    disk_cache: Option<EncryptedDiskBlobCache>,
}

impl ClientAssetLoader {
    pub fn new(
        viewer_did: impl Into<String>,
        session_keypair: ViewerSessionKeypair,
        disk_cache: Option<EncryptedDiskBlobCache>,
    ) -> Self {
        Self {
            viewer_did: viewer_did.into(),
            session_keypair,
            disk_cache,
        }
    }

    pub fn viewer_did(&self) -> &str {
        &self.viewer_did
    }

    pub fn session_public_key(&self) -> [u8; 32] {
        self.session_keypair.public_key_bytes()
    }

    /// Loads a scene object from `WorldCrdt`, fetches its encrypted base blob via `IrohBlobsSwarm`,
    /// verifies creator provenance, decrypts in volatile RAM, and applies the viewer watermark.
    pub fn load_scene_object(
        &self,
        crdt: &WorldCrdt,
        node: TreeID,
        swarm: &mut IrohBlobsSwarm,
        envelope: &LicenseEnvelope,
        now_unix: u64,
    ) -> Result<LoadedAsset, AssetError> {
        let asset_hash = crdt.get_object_asset_hash(node)?;
        self.load_by_hash(&asset_hash, swarm, envelope, now_unix)
    }

    /// Loads an asset by its shared BLAKE3 `AssetHash`.
    pub fn load_by_hash(
        &self,
        asset_hash: &AssetHash,
        swarm: &mut IrohBlobsSwarm,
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

        let (encrypted_bytes, fetch_source) = swarm.fetch_blob(&self.viewer_did, asset_hash)?;

        // Verify BLAKE3 content hash once before persisting to disk or decrypting.
        let actual_hash = AssetHash::compute(&encrypted_bytes);
        if &actual_hash != asset_hash {
            return Err(AssetError::HashMismatch {
                expected: asset_hash.to_hex(),
                actual: actual_hash.to_hex(),
            });
        }

        // If a local disk cache is configured, persist ONLY the encrypted base blob.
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
        // 1. Verify creator DID signature BEFORE decryption.
        let verified_header = blob.verify_creator_signature_with_header()?;

        // 2. Verify license authority signature, expiry, viewer binding, and unwrap CEK in RAM.
        let cek = envelope.verify_and_unwrap_cek(
            expected_hash,
            &self.viewer_did,
            &self.session_keypair,
            now_unix,
        )?;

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
}
