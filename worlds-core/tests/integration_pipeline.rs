use std::fs;
use std::path::Path;
use std::sync::Arc;

use tempfile::TempDir;
use worlds_core::manifold::Vec3d;
use worlds_core::{
    compute_perceptual_3d_hash, extract_watermark, AssetError, AssetFailureReason, AssetHash,
    AssetRenderState, BlobSource, BuyerReceipt, ClientAssetLoader, CreatorUploadPipeline,
    EncryptedAssetBlob, EncryptedAssetLoader, EncryptedDiskBlobCache, FetchSource, IdentityKeypair,
    IrohBlobsSwarm, LicenseAuthority, PlaceholderKind, ViewerSessionKeypair, VolatileMesh,
    WorldCrdt, GLB_MAGIC, MAX_ENVELOPE_BYTES,
};

const FIVE_MB: usize = 5_000_000;
const BASE_TIME: u64 = 1_765_000_000;

/// Recursively inspects a directory tree to confirm zero `.glb` or `.fbx` files exist and
/// zero files contain raw plaintext GLB (`glTF`) or FBX (`Kaydara FBX`) headers.
fn assert_no_plaintext_mesh_on_disk(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read_dir should succeed") {
            let entry = entry.expect("dir entry should be readable");
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            assert_ne!(
                ext, "glb",
                "found forbidden plaintext .glb file on disk: {path:?}"
            );
            assert_ne!(
                ext, "fbx",
                "found forbidden plaintext .fbx file on disk: {path:?}"
            );

            let bytes = fs::read(&path).expect("file should be readable");
            assert!(
                !bytes.starts_with(&GLB_MAGIC),
                "found raw GLB plaintext magic on disk: {path:?}"
            );
            assert!(
                !bytes.windows(11).any(|w| w == b"Kaydara FBX"),
                "found raw FBX plaintext magic on disk: {path:?}"
            );
        }
    }
}

#[test]
fn benchmark_16_100_and_1000_viewers_o1_origin_egress_and_p2p_cache_hits() {
    let creator = IdentityKeypair::from_seed([0x11; 32]);
    let authority_id = IdentityKeypair::from_seed([0x22; 32]);

    // Build a 5.0 MB UGC GLB mesh and encrypt it ONCE with a random CEK.
    let base_mesh = VolatileMesh::generate_for_target_glb_size(FIVE_MB);
    let base_glb = base_mesh.to_glb_bytes().expect("GLB serialization");
    assert!(
        (FIVE_MB as i64 - base_glb.len() as i64).abs() <= 4096,
        "base GLB should be ~5.0 MB, got {} bytes",
        base_glb.len()
    );

    let published = CreatorUploadPipeline::publish_glb(&creator, &base_glb, BASE_TIME)
        .expect("creator publish should succeed");
    let shared_hash = published.asset_hash;
    let encrypted_blob_len = published.serialized_blob.len() as u64;

    // Publish the single shared asset_hash into LoroTree CRDT.
    let crdt = WorldCrdt::new(42, 64.0);
    let prop_node = crdt.spawn_object(
        None,
        &shared_hash,
        [10.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );
    assert_eq!(crdt.get_object_asset_hash(prop_node).unwrap(), shared_hash);

    for (viewer_count, min_hit_rate) in [(16usize, 0.9375_f64), (100, 0.9900), (1000, 0.9990)] {
        let mut swarm = IrohBlobsSwarm::new();
        let origin_hash = swarm.publish_on_origin(published.serialized_blob.clone());
        assert_eq!(origin_hash, shared_hash);

        let mut authority = LicenseAuthority::new(IdentityKeypair::from_seed([0x22; 32]), 300);
        assert_eq!(authority.did(), authority_id.did());
        authority.register_asset(shared_hash, published.content_encryption_key.clone());

        let mut max_envelope_bytes = 0usize;
        let mut total_envelope_bytes = 0u64;

        for idx in 0..viewer_count {
            let mut seed = [0u8; 32];
            seed[0..4].copy_from_slice(&(idx as u32).to_le_bytes());
            seed[4] = 0xAA;
            let viewer_id = IdentityKeypair::from_seed(seed);
            let viewer_did = viewer_id.did();
            let viewer_session = ViewerSessionKeypair::generate();

            let receipt = BuyerReceipt::mint(
                &creator,
                format!("rcpt-{viewer_count}-{idx}"),
                *shared_hash.as_bytes(),
                &viewer_did,
                BASE_TIME,
            );

            let (envelope, env_bytes) = authority
                .issue_envelope(
                    &shared_hash,
                    &viewer_did,
                    &viewer_session.public_key_bytes(),
                    Some(&receipt),
                    BASE_TIME,
                )
                .expect("envelope issuance should succeed");

            assert!(
                env_bytes.len() < MAX_ENVELOPE_BYTES,
                "envelope must stay under 4 KB, got {} bytes",
                env_bytes.len()
            );
            max_envelope_bytes = max_envelope_bytes.max(env_bytes.len());
            total_envelope_bytes += env_bytes.len() as u64;

            // Every viewer reads the SAME shared BLAKE3 asset_hash from LoroTree and fetches
            // via iroh-blobs.
            let fetched_hash = crdt.get_object_asset_hash(prop_node).unwrap();
            assert_eq!(fetched_hash, shared_hash);

            let (blob_bytes, source) = swarm
                .fetch_blob(&viewer_did, &fetched_hash)
                .expect("swarm fetch should succeed");
            if idx == 0 {
                assert_eq!(source, FetchSource::Origin);
            } else {
                assert!(matches!(source, FetchSource::Peer(_)));
            }

            // Every viewer verifies their unique envelope and unwraps the CEK in RAM.
            let unwrapped_cek = envelope
                .verify_and_unwrap_cek(&fetched_hash, &viewer_did, &viewer_session, BASE_TIME + 10)
                .expect("viewer should unwrap CEK");
            assert_eq!(*unwrapped_cek, *published.content_encryption_key);

            // Run full end-to-end RAM decryption + watermarking on the first 2 and last viewer
            // (all 16 in the 16-viewer cohort) to validate geometry without making debug tests slow.
            if viewer_count == 16 || idx < 2 || idx == viewer_count - 1 {
                let loader = ClientAssetLoader::new(&viewer_did, viewer_session, None);
                let gpu_buf = loader
                    .verify_decrypt_and_watermark_in_ram(
                        &fetched_hash,
                        &blob_bytes,
                        &envelope,
                        BASE_TIME + 10,
                    )
                    .expect("RAM decrypt + watermark should succeed");
                assert_eq!(gpu_buf.vertex_positions.len(), base_mesh.positions.len());
            }
        }

        let metrics = swarm.metrics();
        assert_eq!(
            metrics.origin_fetches, 1,
            "origin must serve encrypted base blob only once for {viewer_count} viewers"
        );
        assert_eq!(
            metrics.origin_bulk_egress_bytes, encrypted_blob_len,
            "origin bulk egress must remain O(1) at {viewer_count} viewers"
        );
        assert!(
            metrics.p2p_cache_hit_rate() >= min_hit_rate,
            "P2P cache hit rate {:.4} below target {:.4} for {viewer_count} viewers",
            metrics.p2p_cache_hit_rate(),
            min_hit_rate
        );

        // Per-viewer envelope traffic must stay below 0.1% of bulk mesh bandwidth.
        let envelope_ratio = max_envelope_bytes as f64 / encrypted_blob_len as f64;
        assert!(
            envelope_ratio < 0.001,
            "envelope ratio {:.6} exceeds 0.1% guardrail ({} B / {} B)",
            envelope_ratio,
            max_envelope_bytes,
            encrypted_blob_len
        );
        assert!(total_envelope_bytes < encrypted_blob_len);
    }
}

#[test]
fn viewer_bound_envelope_fails_on_other_session_or_when_expired() {
    let creator = IdentityKeypair::from_seed([0x31; 32]);
    let authority_id = IdentityKeypair::from_seed([0x32; 32]);
    let viewer_a = IdentityKeypair::from_seed([0x33; 32]);
    let viewer_b = IdentityKeypair::from_seed([0x34; 32]);

    let mesh = VolatileMesh::generate_sphere_mesh(512, 256);
    let glb = mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &glb, BASE_TIME).unwrap();

    let mut authority = LicenseAuthority::new(authority_id, 60);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );

    let session_a = ViewerSessionKeypair::generate();
    let session_b = ViewerSessionKeypair::generate();

    let (envelope_a, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer_a.did(),
            &session_a.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    // Viewer B trying to use Viewer A's envelope with Viewer B's DID -> rejected.
    let err_did = envelope_a.verify_and_unwrap_cek(
        &published.asset_hash,
        &viewer_b.did(),
        &session_b,
        BASE_TIME + 5,
    );
    assert!(matches!(
        err_did,
        Err(AssetError::EnvelopeViewerMismatch { .. })
    ));

    // Even if Viewer B spoofs Viewer A's DID string, ECDH with session_b fails AEAD unwrap.
    let err_key = envelope_a.verify_and_unwrap_cek(
        &published.asset_hash,
        &viewer_a.did(),
        &session_b,
        BASE_TIME + 5,
    );
    assert!(matches!(err_key, Err(AssetError::KeyUnwrapFailed)));

    // Expired envelope fails even for the legitimate viewer A.
    let err_exp = envelope_a.verify_and_unwrap_cek(
        &published.asset_hash,
        &viewer_a.did(),
        &session_a,
        BASE_TIME + 61,
    );
    assert!(matches!(err_exp, Err(AssetError::EnvelopeExpired { .. })));

    // Tampered envelope signature is rejected.
    let mut tampered = envelope_a.clone();
    tampered.payload.watermark_patch.watermark_id ^= 1;
    let err_sig = tampered.verify_and_unwrap_cek(
        &published.asset_hash,
        &viewer_a.did(),
        &session_a,
        BASE_TIME + 5,
    );
    assert!(matches!(
        err_sig,
        Err(AssetError::InvalidAuthoritySignature)
    ));
}

#[test]
fn creator_did_signature_verified_before_decryption() {
    let creator = IdentityKeypair::from_seed([0x41; 32]);
    let attacker = IdentityKeypair::from_seed([0x42; 32]);
    let authority_id = IdentityKeypair::from_seed([0x43; 32]);
    let viewer = IdentityKeypair::from_seed([0x44; 32]);

    let mesh = VolatileMesh::generate_sphere_mesh(512, 128);
    let glb = mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &glb, BASE_TIME).unwrap();

    // Tamper with ciphertext inside the serialized blob, then recompute a new hash so BLAKE3
    // check passes, forcing creator DID signature verification to catch the forgery BEFORE
    // decryption.
    let mut tampered_blob = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    tampered_blob.ciphertext[0] ^= 0xFF;
    let tampered_bytes = tampered_blob.to_bytes().unwrap();
    let tampered_hash = AssetHash::compute(&tampered_bytes);

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(tampered_hash, published.content_encryption_key.clone());
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &tampered_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let loader = ClientAssetLoader::new(viewer.did(), session, None);
    let res = loader.verify_decrypt_and_watermark_in_ram(
        &tampered_hash,
        &tampered_bytes,
        &envelope,
        BASE_TIME + 1,
    );
    assert!(matches!(res, Err(AssetError::InvalidCreatorSignature)));

    // Also test mismatched DID vs embedded public key.
    let mut forged_did_blob = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    forged_did_blob.header.creator_did = attacker.did();
    let forged_bytes = forged_did_blob.to_bytes().unwrap();
    let forged_hash = AssetHash::compute(&forged_bytes);

    let session2 = ViewerSessionKeypair::generate();
    let loader2 = ClientAssetLoader::new(viewer.did(), session2, None);
    let res2 = loader2.verify_decrypt_and_watermark_in_ram(
        &forged_hash,
        &forged_bytes,
        &envelope,
        BASE_TIME + 1,
    );
    assert!(matches!(res2, Err(AssetError::DidKeyMismatch)));
}

#[test]
fn zero_plaintext_glb_or_fbx_files_on_disk_and_distinct_forensic_watermarks() {
    let creator = IdentityKeypair::from_seed([0x51; 32]);
    let authority_id = IdentityKeypair::from_seed([0x52; 32]);
    let viewer_1 = IdentityKeypair::from_seed([0x53; 32]);
    let viewer_2 = IdentityKeypair::from_seed([0x54; 32]);

    let base_mesh = VolatileMesh::generate_sphere_mesh(2048, 1024);
    let base_glb = base_mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &base_glb, BASE_TIME).unwrap();

    // Sync scene CRDT from host to viewers (verifying single shared asset_hash in LoroTree).
    let host_crdt = WorldCrdt::new(999, 64.0);
    let node_id = host_crdt.spawn_object(
        None,
        &published.asset_hash,
        [1.0, 2.0, 3.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );
    let snapshot = host_crdt.export_snapshot();

    let viewer_crdt = WorldCrdt::new(0, 0.0);
    viewer_crdt.import_bytes(&snapshot).unwrap();
    assert_eq!(
        viewer_crdt.get_object_asset_hash(node_id).unwrap(),
        published.asset_hash
    );

    let mut swarm = IrohBlobsSwarm::new();
    swarm.publish_on_origin(published.serialized_blob.clone());

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );

    let receipt_1 = BuyerReceipt::mint(
        &creator,
        "buyer-receipt-alice",
        *published.asset_hash.as_bytes(),
        viewer_1.did(),
        BASE_TIME,
    );
    let receipt_2 = BuyerReceipt::mint(
        &creator,
        "buyer-receipt-bob",
        *published.asset_hash.as_bytes(),
        viewer_2.did(),
        BASE_TIME,
    );

    // Each viewer uses a real temporary directory as their local disk cache.
    let disk_1 = TempDir::new().unwrap();
    let disk_2 = TempDir::new().unwrap();
    let cache_1 = EncryptedDiskBlobCache::open(disk_1.path()).unwrap();
    let cache_2 = EncryptedDiskBlobCache::open(disk_2.path()).unwrap();

    let session_1 = ViewerSessionKeypair::generate();
    let session_2 = ViewerSessionKeypair::generate();

    let (env_1, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer_1.did(),
            &session_1.public_key_bytes(),
            Some(&receipt_1),
            BASE_TIME,
        )
        .unwrap();
    let (env_2, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer_2.did(),
            &session_2.public_key_bytes(),
            Some(&receipt_2),
            BASE_TIME,
        )
        .unwrap();

    let loader_1 = ClientAssetLoader::new(viewer_1.did(), session_1, Some(cache_1));
    let loader_2 = ClientAssetLoader::new(viewer_2.did(), session_2, Some(cache_2));

    let loaded_1 = loader_1
        .load_scene_object(&viewer_crdt, node_id, &mut swarm, &env_1, BASE_TIME + 5)
        .unwrap();
    let loaded_2 = loader_2
        .load_scene_object(&viewer_crdt, node_id, &mut swarm, &env_2, BASE_TIME + 5)
        .unwrap();

    // Viewer 1 fetched from origin; Viewer 2 hit Viewer 1's P2P cache!
    assert_eq!(loaded_1.fetch_source, FetchSource::Origin);
    assert_eq!(loaded_2.fetch_source, FetchSource::Peer(viewer_1.did()));

    // Inspect local disk storage for both viewers: zero plaintext .glb/.fbx files exist.
    assert_no_plaintext_mesh_on_disk(disk_1.path());
    assert_no_plaintext_mesh_on_disk(disk_2.path());

    // Forensic detector matches perceptual 3D hash of both ripped GPU buffers to the base mesh.
    let p_hash_1 = compute_perceptual_3d_hash(&loaded_1.gpu_buffer.vertex_positions);
    let p_hash_2 = compute_perceptual_3d_hash(&loaded_2.gpu_buffer.vertex_positions);
    assert_eq!(p_hash_1, published.perceptual_hash);
    assert_eq!(p_hash_2, published.perceptual_hash);

    // Forensic detector extracts two distinct viewer/buyer identifiers with zero visible distortion.
    let extracted_1 = extract_watermark(
        &base_mesh.positions,
        &loaded_1.gpu_buffer.vertex_positions,
        published.asset_hash.as_bytes(),
    )
    .expect("extract watermark from viewer 1 GPU buffer");
    let extracted_2 = extract_watermark(
        &base_mesh.positions,
        &loaded_2.gpu_buffer.vertex_positions,
        published.asset_hash.as_bytes(),
    )
    .expect("extract watermark from viewer 2 GPU buffer");

    assert_ne!(extracted_1.watermark_id, extracted_2.watermark_id);
    assert!(
        extracted_1.max_vertex_displacement < 1.5e-4,
        "viewer 1 distortion too high: {}",
        extracted_1.max_vertex_displacement
    );
    assert!(
        extracted_2.max_vertex_displacement < 1.5e-4,
        "viewer 2 distortion too high: {}",
        extracted_2.max_vertex_displacement
    );

    let record_1 = authority
        .lookup_watermark(extracted_1.watermark_id)
        .expect("viewer 1 watermark must resolve");
    let record_2 = authority
        .lookup_watermark(extracted_2.watermark_id)
        .expect("viewer 2 watermark must resolve");

    assert_eq!(record_1.viewer_did, viewer_1.did());
    assert_eq!(record_1.buyer_receipt_id, "buyer-receipt-alice");
    assert_eq!(record_2.viewer_did, viewer_2.did());
    assert_eq!(record_2.buyer_receipt_id, "buyer-receipt-bob");
}

#[test]
fn warm_disk_cache_hit_skips_swarm_fetch_and_preserves_watermark() {
    let creator = IdentityKeypair::from_seed([0x61; 32]);
    let authority_id = IdentityKeypair::from_seed([0x62; 32]);
    let viewer = IdentityKeypair::from_seed([0x63; 32]);

    let base_mesh = VolatileMesh::generate_sphere_mesh(512, 256);
    let base_glb = base_mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &base_glb, BASE_TIME).unwrap();

    let mut swarm = IrohBlobsSwarm::new();
    swarm.publish_on_origin(published.serialized_blob.clone());

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );

    let disk = TempDir::new().unwrap();
    let cache = EncryptedDiskBlobCache::open(disk.path()).unwrap();
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let loader = ClientAssetLoader::new(viewer.did(), session, Some(cache));

    // Cold load fetches once from origin and populates the encrypted disk cache.
    let cold = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert_eq!(cold.fetch_source, FetchSource::Origin);
    assert_eq!(swarm.metrics().origin_fetches, 1);
    assert_eq!(swarm.metrics().total_requests, 1);

    // Warm repeat load serves from LocalDiskCache with zero new swarm fetches.
    let warm = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert_eq!(warm.fetch_source, FetchSource::LocalDiskCache);
    assert_eq!(swarm.metrics().origin_fetches, 1);
    assert_eq!(swarm.metrics().total_requests, 1);
    assert_eq!(
        warm.gpu_buffer.vertex_positions,
        cold.gpu_buffer.vertex_positions
    );
    assert_eq!(warm.gpu_buffer.uvs, cold.gpu_buffer.uvs);
    assert_eq!(warm.gpu_buffer.texture_bytes, cold.gpu_buffer.texture_bytes);
}

#[test]
fn corrupted_disk_cache_blob_self_heals_and_refetches_from_swarm() {
    let creator = IdentityKeypair::from_seed([0x71; 32]);
    let authority_id = IdentityKeypair::from_seed([0x72; 32]);
    let viewer = IdentityKeypair::from_seed([0x73; 32]);

    let base_mesh = VolatileMesh::generate_sphere_mesh(256, 128);
    let base_glb = base_mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &base_glb, BASE_TIME).unwrap();

    let mut swarm = IrohBlobsSwarm::new();
    swarm.publish_on_origin(published.serialized_blob.clone());

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );

    let disk = TempDir::new().unwrap();
    let cache = EncryptedDiskBlobCache::open(disk.path()).unwrap();
    let cached_path = cache
        .blobs_dir()
        .join(format!("{}.encblob", published.asset_hash.to_hex()));

    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let loader = EncryptedAssetLoader::new(viewer.did(), session, Some(cache.clone()));

    // Populate cache via cold load.
    let cold = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert!(cached_path.exists());
    assert_eq!(swarm.metrics().total_requests, 1);

    // Corrupt a byte in the cached .encblob file on disk.
    let mut on_disk = fs::read(&cached_path).unwrap();
    on_disk[0] ^= 0xFF;
    fs::write(&cached_path, &on_disk).unwrap();

    // Subsequent load self-heals: deletes the bad file, re-fetches from the swarm without error,
    // re-populates the valid encrypted cache entry, and produces identical watermarked geometry.
    let healed = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert_eq!(healed.fetch_source, FetchSource::Origin);
    assert_eq!(swarm.metrics().total_requests, 2);
    assert!(cached_path.exists());
    assert_eq!(
        healed.gpu_buffer.vertex_positions,
        cold.gpu_buffer.vertex_positions
    );
    assert_eq!(cache.current_bytes(), published.serialized_blob.len());

    // Next load hits the healed local disk cache with zero additional swarm requests.
    let warm = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert_eq!(warm.fetch_source, FetchSource::LocalDiskCache);
    assert_eq!(swarm.metrics().total_requests, 2);
}

#[test]
fn standard_gltf_2_0_external_glb_parses_watermarks_and_uploads() {
    let creator = IdentityKeypair::from_seed([0x91; 32]);
    let authority_id = IdentityKeypair::from_seed([0x92; 32]);
    let viewer = IdentityKeypair::from_seed([0x93; 32]);

    // Build a standard external glTF 2.0 .glb (Blender-style meshes/primitives/accessors/bufferViews/images).
    let src_mesh = VolatileMesh::generate_sphere_mesh(128, 0);
    let fake_png = b"\x89PNG\r\n\x1a\nstandard-gltf2-embedded-texture";

    let mut bin = Vec::new();
    for p in &src_mesh.positions {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let uv_offset = bin.len();
    for uv in &src_mesh.uvs {
        for c in uv {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let img_offset = bin.len();
    bin.extend_from_slice(fake_png);

    let json = serde_json::json!({
        "asset": { "version": "2.0", "generator": "Blender 4.2 glTF I/O" },
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": uv_offset, "target": 34962 },
            { "buffer": 0, "byteOffset": uv_offset, "byteLength": img_offset - uv_offset, "target": 34962 },
            { "buffer": 0, "byteOffset": img_offset, "byteLength": fake_png.len() }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": src_mesh.positions.len(), "type": "VEC3" },
            { "bufferView": 1, "componentType": 5126, "count": src_mesh.uvs.len(), "type": "VEC2" }
        ],
        "meshes": [{
            "name": "ExternalProp",
            "primitives": [{ "attributes": { "POSITION": 0, "TEXCOORD_0": 1 } }]
        }],
        "images": [{ "bufferView": 2, "mimeType": "image/png" }]
    });

    let mut json_bytes = json.to_string().into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(0x20);
    }
    let bin_padded_len = (bin.len() + 3) & !3;
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded_len;
    let mut external_glb = Vec::with_capacity(total_len);
    external_glb.extend_from_slice(&GLB_MAGIC);
    external_glb.extend_from_slice(&2u32.to_le_bytes());
    external_glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    external_glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    external_glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    external_glb.extend_from_slice(&json_bytes);
    external_glb.extend_from_slice(&(bin_padded_len as u32).to_le_bytes());
    external_glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    external_glb.extend_from_slice(&bin);
    while external_glb.len() < total_len {
        external_glb.push(0x00);
    }

    let published = CreatorUploadPipeline::publish_glb(&creator, &external_glb, BASE_TIME)
        .expect("standard glTF 2.0 GLB should publish");

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let disk = TempDir::new().unwrap();
    let cache = EncryptedDiskBlobCache::open_with_cap(disk.path(), 1024 * 1024).unwrap();
    let placeholder = PlaceholderKind::BoundingBox {
        half_extents: Vec3d::new(1.0, 1.0, 1.0),
    };
    let mut loader = EncryptedAssetLoader::spawn_for_asset(
        published.asset_hash,
        placeholder,
        published.serialized_blob.len(),
        viewer.did(),
        session,
        Some(cache),
    );

    assert_eq!(
        loader.render_state(),
        AssetRenderState::Placeholder {
            kind: placeholder,
            progress: 0.0,
            decrypting: false,
        }
    );

    for chunk in published.serialized_blob.chunks(512) {
        loader.on_stream_chunk(chunk);
    }
    loader
        .on_stream_complete_encrypted(FetchSource::Origin, &envelope, BASE_TIME + 5)
        .unwrap();
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { .. }
    ));
    loader.tick_transition(200);
    assert_eq!(loader.render_state(), AssetRenderState::Ready);

    let gpu = loader.gpu_buffer().expect("GPU buffer should be ready");
    assert_eq!(gpu.vertex_positions.len(), src_mesh.positions.len());
    assert_eq!(gpu.uvs.len(), src_mesh.uvs.len());
    assert_eq!(gpu.texture_bytes, fake_png);

    let extracted = extract_watermark(
        &src_mesh.positions,
        &gpu.vertex_positions,
        published.asset_hash.as_bytes(),
    )
    .expect("watermark must extract cleanly from standard glTF 2.0 mesh");
    let record = authority
        .lookup_watermark(extracted.watermark_id)
        .expect("watermark record should resolve");
    assert_eq!(record.viewer_did, viewer.did());
}

#[test]
fn stream_completion_errors_transition_to_failed_and_retry_recovers() {
    let creator = IdentityKeypair::from_seed([0xA1; 32]);
    let authority_id = IdentityKeypair::from_seed([0xA2; 32]);
    let viewer = IdentityKeypair::from_seed([0xA3; 32]);

    let mesh = VolatileMesh::generate_sphere_mesh(128, 64);
    let glb = mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &glb, BASE_TIME).unwrap();

    let mut authority = LicenseAuthority::new(authority_id, 60);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let placeholder = PlaceholderKind::BoundingBox {
        half_extents: Vec3d::new(0.5, 0.5, 0.5),
    };
    let mut loader = EncryptedAssetLoader::spawn_for_asset(
        published.asset_hash,
        placeholder,
        published.serialized_blob.len(),
        viewer.did(),
        session,
        None,
    );

    // 1. Inject hash mismatch -> exits decrypting: true into Failed(CorruptedDownload).
    let mut bad_bytes = published.serialized_blob.clone();
    bad_bytes[0] ^= 0xFF;
    loader.on_stream_chunk(&bad_bytes);
    let err = loader.on_stream_complete_encrypted(FetchSource::Origin, &envelope, BASE_TIME + 5);
    assert!(matches!(err, Err(AssetError::HashMismatch { .. })));
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Failed {
            kind: placeholder,
            reason: AssetFailureReason::CorruptedDownload,
            retryable: true,
        }
    );
    let msg = AssetFailureReason::CorruptedDownload.user_message();
    assert!(!msg.contains("BLAKE3") && !msg.contains("HashMismatch"));

    // 2. Call retry -> resets cleanly to Placeholder(progress: 0.0, decrypting: false).
    loader.retry();
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Placeholder {
            kind: placeholder,
            progress: 0.0,
            decrypting: false,
        }
    );

    // 3. Inject expired license -> transitions to Failed(LicenseUnavailable).
    loader.on_stream_chunk(&published.serialized_blob);
    let err = loader.on_stream_complete_encrypted(FetchSource::Origin, &envelope, BASE_TIME + 120);
    assert!(matches!(err, Err(AssetError::EnvelopeExpired { .. })));
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Failed {
            kind: placeholder,
            reason: AssetFailureReason::LicenseUnavailable,
            retryable: true,
        }
    );

    // 4. Retry and supply valid bytes + unexpired license -> succeeds!
    loader.retry();
    loader.on_stream_chunk(&published.serialized_blob);
    loader
        .on_stream_complete_encrypted(FetchSource::Origin, &envelope, BASE_TIME + 10)
        .unwrap();
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { .. }
    ));
    loader.tick_transition(200);
    assert_eq!(loader.render_state(), AssetRenderState::Ready);

    // 5. Inject invalid creator signature on a fresh loader -> Failed(UnverifiedCreator).
    let mut forged = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    forged.creator_signature[0] ^= 0xAA;
    let forged_bytes = forged.to_bytes().unwrap();
    let forged_hash = AssetHash::compute(&forged_bytes);
    authority.register_asset(forged_hash, published.content_encryption_key.clone());
    let session2 = ViewerSessionKeypair::generate();
    let (forged_env, _) = authority
        .issue_envelope(
            &forged_hash,
            &viewer.did(),
            &session2.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();
    let mut sig_loader = EncryptedAssetLoader::spawn_for_asset(
        forged_hash,
        placeholder,
        forged_bytes.len(),
        viewer.did(),
        session2,
        None,
    );
    sig_loader.on_stream_chunk(&forged_bytes);
    let sig_err =
        sig_loader.on_stream_complete_encrypted(FetchSource::Origin, &forged_env, BASE_TIME + 5);
    assert!(matches!(sig_err, Err(AssetError::InvalidCreatorSignature)));
    assert_eq!(
        sig_loader.render_state(),
        AssetRenderState::Failed {
            kind: placeholder,
            reason: AssetFailureReason::UnverifiedCreator,
            retryable: false,
        }
    );

    // 6. Inject malformed .glb payload inside a validly signed encrypted blob -> Failed(UnsupportedModelFormat).
    let valid_blob = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    let header_bytes = bincode::serialize(&valid_blob.header).unwrap();
    let cipher = <chacha20poly1305::ChaCha20Poly1305 as chacha20poly1305::KeyInit>::new(
        chacha20poly1305::Key::from_slice(&*published.content_encryption_key),
    );
    let bad_glb_ciphertext = chacha20poly1305::aead::Aead::encrypt(
        &cipher,
        chacha20poly1305::Nonce::from_slice(&valid_blob.header.aead_nonce),
        chacha20poly1305::aead::Payload {
            msg: b"glTF\x02\x00\x00\x00not-a-valid-glb",
            aad: &header_bytes,
        },
    )
    .unwrap();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"linkpoint-worlds:encrypted-base-blob:v1");
    hasher.update(&(header_bytes.len() as u64).to_le_bytes());
    hasher.update(&header_bytes);
    hasher.update(&(bad_glb_ciphertext.len() as u64).to_le_bytes());
    hasher.update(&bad_glb_ciphertext);
    let bad_glb_sig = creator.sign(hasher.finalize().as_bytes());
    let bad_glb_blob = EncryptedAssetBlob {
        header: valid_blob.header,
        ciphertext: bad_glb_ciphertext,
        creator_signature: bad_glb_sig,
    };
    let bad_glb_bytes = bad_glb_blob.to_bytes().unwrap();
    let bad_glb_hash = AssetHash::compute(&bad_glb_bytes);
    authority.register_asset(bad_glb_hash, published.content_encryption_key.clone());
    let session3 = ViewerSessionKeypair::generate();
    let (bad_glb_env, _) = authority
        .issue_envelope(
            &bad_glb_hash,
            &viewer.did(),
            &session3.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();
    let mut glb_loader = EncryptedAssetLoader::spawn_for_asset(
        bad_glb_hash,
        placeholder,
        bad_glb_bytes.len(),
        viewer.did(),
        session3,
        None,
    );
    glb_loader.on_stream_chunk(&bad_glb_bytes);
    let glb_err =
        glb_loader.on_stream_complete_encrypted(FetchSource::Origin, &bad_glb_env, BASE_TIME + 5);
    assert!(matches!(glb_err, Err(AssetError::InvalidFormat(_))));
    assert_eq!(
        glb_loader.render_state(),
        AssetRenderState::Failed {
            kind: placeholder,
            reason: AssetFailureReason::UnsupportedModelFormat,
            retryable: false,
        }
    );
}

#[test]
fn pluggable_blob_source_loads_through_unified_loader() {
    struct CustomBlobSource {
        blob: Arc<[u8]>,
        hash: AssetHash,
        calls: usize,
    }

    impl BlobSource for CustomBlobSource {
        fn fetch_blob(
            &mut self,
            _peer_id: &str,
            hash: &AssetHash,
        ) -> Result<(Arc<[u8]>, FetchSource), AssetError> {
            self.calls += 1;
            if hash == &self.hash {
                Ok((
                    self.blob.clone(),
                    FetchSource::Peer("custom-transport".into()),
                ))
            } else {
                Err(AssetError::BlobNotFound(hash.to_hex()))
            }
        }
    }

    let creator = IdentityKeypair::from_seed([0xB1; 32]);
    let authority_id = IdentityKeypair::from_seed([0xB2; 32]);
    let viewer = IdentityKeypair::from_seed([0xB3; 32]);

    let mesh = VolatileMesh::generate_sphere_mesh(128, 64);
    let glb = mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &glb, BASE_TIME).unwrap();

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let mut source = CustomBlobSource {
        blob: Arc::from(published.serialized_blob.clone()),
        hash: published.asset_hash,
        calls: 0,
    };

    let placeholder = PlaceholderKind::BoundingBox {
        half_extents: Vec3d::new(1.0, 1.0, 1.0),
    };
    let mut loader = EncryptedAssetLoader::spawn_for_asset(
        published.asset_hash,
        placeholder,
        published.serialized_blob.len(),
        viewer.did(),
        session,
        None,
    );

    let loaded = loader
        .load_from_swarm(&mut source, &envelope, BASE_TIME + 5)
        .unwrap();
    assert_eq!(source.calls, 1);
    assert_eq!(
        loaded.fetch_source,
        FetchSource::Peer("custom-transport".into())
    );
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { .. }
    ));
}

#[test]
fn standalone_decrypt_in_ram_rejects_invalid_creator_signature() {
    let creator = IdentityKeypair::from_seed([0x81; 32]);
    let attacker = IdentityKeypair::from_seed([0x82; 32]);

    let mesh = VolatileMesh::generate_sphere_mesh(256, 128);
    let glb = mesh.to_glb_bytes().unwrap();
    let published = CreatorUploadPipeline::publish_glb(&creator, &glb, BASE_TIME).unwrap();

    // Tampered creator signature must be rejected by standalone decrypt_in_ram.
    let mut bad_sig_blob = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    bad_sig_blob.creator_signature[0] ^= 0xFF;
    let res = bad_sig_blob.decrypt_in_ram(&published.content_encryption_key);
    assert!(matches!(res, Err(AssetError::InvalidCreatorSignature)));

    // Mismatched DID vs creator_public_key must also fail closed.
    let mut bad_did_blob = EncryptedAssetBlob::from_bytes(&published.serialized_blob).unwrap();
    bad_did_blob.header.creator_did = attacker.did();
    let res_did = bad_did_blob.decrypt_in_ram(&published.content_encryption_key);
    assert!(matches!(res_did, Err(AssetError::DidKeyMismatch)));
}

#[test]
fn into_gpu_upload_buffer_moves_mesh_buffers_without_reallocation() {
    let mesh = VolatileMesh::generate_sphere_mesh(512, 1024);
    let pos_ptr = mesh.positions.as_ptr();
    let pos_len = mesh.positions.len();
    let pos_cap = mesh.positions.capacity();

    let uv_ptr = mesh.uvs.as_ptr();
    let uv_len = mesh.uvs.len();
    let uv_cap = mesh.uvs.capacity();

    let tex_ptr = mesh.texture_bytes.as_ptr();
    let tex_len = mesh.texture_bytes.len();
    let tex_cap = mesh.texture_bytes.capacity();

    let asset_hash = [0x42u8; 32];
    let gpu = mesh.into_gpu_upload_buffer(asset_hash);

    assert_eq!(gpu.asset_hash, asset_hash);
    assert_eq!(gpu.vertex_positions.as_ptr(), pos_ptr);
    assert_eq!(gpu.vertex_positions.len(), pos_len);
    assert_eq!(gpu.vertex_positions.capacity(), pos_cap);

    assert_eq!(gpu.uvs.as_ptr(), uv_ptr);
    assert_eq!(gpu.uvs.len(), uv_len);
    assert_eq!(gpu.uvs.capacity(), uv_cap);

    assert_eq!(gpu.texture_bytes.as_ptr(), tex_ptr);
    assert_eq!(gpu.texture_bytes.len(), tex_len);
    assert_eq!(gpu.texture_bytes.capacity(), tex_cap);
}

fn build_test_glb(json: &serde_json::Value, bin_bytes: &[u8]) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(json).unwrap();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(0x20);
    }
    let bin_padded_len = (bin_bytes.len() + 3) & !3;
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded_len;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&GLB_MAGIC);
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin_padded_len as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    out.extend_from_slice(bin_bytes);
    while out.len() < total_len {
        out.push(0x00);
    }
    out
}

#[test]
fn indexed_multi_node_pbr_glb_roundtrip_and_forensic_watermark_extraction() {
    use worlds_core::{AlphaMode, PbrTextureRef, PrimitiveTopology};

    // Build a 64-vertex indexed grid mesh (32 verts per node * 2 nodes = 64 verts >= 48 required
    // for 144-bit watermark).
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(32);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(32);
    let mut tangents: Vec<[f32; 4]> = Vec::with_capacity(32);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(32);
    for row in 0..4usize {
        for col in 0..8usize {
            let x = col as f32 * 0.5;
            let y = row as f32 * 0.5;
            positions.push([x, y, 0.0]);
            normals.push([0.0, 0.0, 1.0]);
            tangents.push([1.0, 0.0, 0.0, 1.0]);
            uvs.push([col as f32 / 7.0, row as f32 / 3.0]);
        }
    }
    let mut indices: Vec<u16> = Vec::new();
    for row in 0..3u16 {
        for col in 0..7u16 {
            let i0 = row * 8 + col;
            let i1 = i0 + 1;
            let i2 = i0 + 8;
            let i3 = i2 + 1;
            indices.extend_from_slice(&[i0, i1, i3, i0, i3, i2]);
        }
    }

    let albedo_png = b"\x89PNG\r\n\x1a\nprop-albedo";
    let normal_png = b"\x89PNG\r\n\x1a\nprop-normal";
    let mr_png = b"\x89PNG\r\n\x1a\nprop-mr";
    let ao_png = b"\x89PNG\r\n\x1a\nprop-ao";
    let emissive_png = b"\x89PNG\r\n\x1a\nprop-emissive";

    let mut bin = Vec::new();
    let pos_off = bin.len();
    for p in &positions {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pos_len = bin.len() - pos_off;

    let norm_off = bin.len();
    for n in &normals {
        for c in n {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let norm_len = bin.len() - norm_off;

    let tan_off = bin.len();
    for t in &tangents {
        for c in t {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let tan_len = bin.len() - tan_off;

    let uv_off = bin.len();
    for uv in &uvs {
        for c in uv {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let uv_len = bin.len() - uv_off;

    let idx_off = bin.len();
    for idx in &indices {
        bin.extend_from_slice(&idx.to_le_bytes());
    }
    let idx_len = bin.len() - idx_off;

    let tex_albedo_off = bin.len();
    bin.extend_from_slice(albedo_png);
    let tex_normal_off = bin.len();
    bin.extend_from_slice(normal_png);
    let tex_mr_off = bin.len();
    bin.extend_from_slice(mr_png);
    let tex_ao_off = bin.len();
    bin.extend_from_slice(ao_png);
    let tex_emissive_off = bin.len();
    bin.extend_from_slice(emissive_png);

    let json = serde_json::json!({
        "asset": { "version": "2.0", "generator": "Blender 4.2 glTF I/O" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [
            {
                "name": "PropRoot",
                "translation": [5.0, 1.0, 0.0],
                "mesh": 0,
                "children": [1]
            },
            {
                "name": "PropTrim",
                "translation": [0.0, 2.0, 3.0],
                "mesh": 1
            }
        ],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
            { "buffer": 0, "byteOffset": norm_off, "byteLength": norm_len, "target": 34962 },
            { "buffer": 0, "byteOffset": tan_off, "byteLength": tan_len, "target": 34962 },
            { "buffer": 0, "byteOffset": uv_off, "byteLength": uv_len, "target": 34962 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963 },
            { "buffer": 0, "byteOffset": tex_albedo_off, "byteLength": albedo_png.len() },
            { "buffer": 0, "byteOffset": tex_normal_off, "byteLength": normal_png.len() },
            { "buffer": 0, "byteOffset": tex_mr_off, "byteLength": mr_png.len() },
            { "buffer": 0, "byteOffset": tex_ao_off, "byteLength": ao_png.len() },
            { "buffer": 0, "byteOffset": tex_emissive_off, "byteLength": emissive_png.len() }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 32, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5126, "count": 32, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 32, "type": "VEC4" },
            { "bufferView": 3, "componentType": 5126, "count": 32, "type": "VEC2" },
            { "bufferView": 4, "componentType": 5123, "count": indices.len(), "type": "SCALAR" }
        ],
        "images": [
            { "bufferView": 5, "mimeType": "image/png" },
            { "bufferView": 6, "mimeType": "image/png" },
            { "bufferView": 7, "mimeType": "image/png" },
            { "bufferView": 8, "mimeType": "image/png" },
            { "bufferView": 9, "mimeType": "image/png" }
        ],
        "textures": [
            { "source": 0 },
            { "source": 1 },
            { "source": 2 },
            { "source": 3 },
            { "source": 4 }
        ],
        "materials": [
            {
                "name": "BodyPbr",
                "pbrMetallicRoughness": {
                    "baseColorTexture": { "index": 0 },
                    "metallicRoughnessTexture": { "index": 2 }
                },
                "normalTexture": { "index": 1 },
                "occlusionTexture": { "index": 3 },
                "emissiveTexture": { "index": 4 },
                "alphaMode": "OPAQUE"
            },
            {
                "name": "TrimPbr",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.9, 0.8, 0.2, 1.0],
                    "metallicFactor": 0.9,
                    "roughnessFactor": 0.2
                },
                "alphaMode": "BLEND"
            }
        ],
        "meshes": [
            {
                "name": "BodyMesh",
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1, "TANGENT": 2, "TEXCOORD_0": 3 },
                    "indices": 4,
                    "mode": 4,
                    "material": 0
                }]
            },
            {
                "name": "TrimMesh",
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1, "TANGENT": 2, "TEXCOORD_0": 3 },
                    "indices": 4,
                    "mode": 4,
                    "material": 1
                }]
            }
        ]
    });

    let glb_bytes = build_test_glb(&json, &bin);
    let base_mesh = VolatileMesh::from_glb_bytes(&glb_bytes).expect("parse multi-part PBR GLB");

    let creator = IdentityKeypair::from_seed([0xC1; 32]);
    let authority_id = IdentityKeypair::from_seed([0xC2; 32]);
    let viewer = IdentityKeypair::from_seed([0xC3; 32]);

    let published = CreatorUploadPipeline::publish_glb(&creator, &glb_bytes, BASE_TIME)
        .expect("publish multi-part PBR GLB");

    let mut swarm = IrohBlobsSwarm::new();
    swarm.publish_on_origin(published.serialized_blob.clone());

    let mut authority = LicenseAuthority::new(authority_id, 300);
    authority.register_asset(
        published.asset_hash,
        published.content_encryption_key.clone(),
    );
    let session = ViewerSessionKeypair::generate();
    let (envelope, _) = authority
        .issue_envelope(
            &published.asset_hash,
            &viewer.did(),
            &session.public_key_bytes(),
            None,
            BASE_TIME,
        )
        .unwrap();

    let loader = ClientAssetLoader::new(viewer.did(), session, None);
    let loaded = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .expect("load multi-part PBR GLB");
    let gpu = &loaded.gpu_buffer;

    // Verify geometry, transforms, indices, normals, tangents, and submeshes survived.
    assert_eq!(gpu.vertex_positions.len(), 64);
    assert_eq!(gpu.normals.len(), 64);
    assert_eq!(gpu.tangents.len(), 64);
    assert_eq!(gpu.uvs.len(), 64);
    assert_eq!(gpu.indices.len(), indices.len() * 2);
    assert_eq!(gpu.submeshes.len(), 2);
    assert_eq!(gpu.submeshes[0].node_name.as_deref(), Some("PropRoot"));
    assert_eq!(gpu.submeshes[0].material_index, Some(0));
    assert_eq!(gpu.submeshes[0].topology, PrimitiveTopology::Triangles);
    assert_eq!(gpu.submeshes[1].node_name.as_deref(), Some("PropTrim"));
    assert_eq!(gpu.submeshes[1].vertex_offset, 32);
    assert_eq!(gpu.submeshes[1].index_offset, indices.len());
    assert_eq!(gpu.submeshes[1].material_index, Some(1));

    // Verify world transform applied to PropTrim (parent [5,1,0] + child [0,2,3] = [5,3,3]).
    assert!((gpu.vertex_positions[32][0] - 5.0).abs() < 1e-3);
    assert!((gpu.vertex_positions[32][1] - 3.0).abs() < 1e-3);
    assert!((gpu.vertex_positions[32][2] - 3.0).abs() < 1e-3);

    // Verify all 5 PBR textures and both materials survived into GpuUploadBuffer.
    assert_eq!(gpu.textures.len(), 5);
    assert_eq!(gpu.textures[0].bytes, albedo_png);
    assert_eq!(gpu.textures[1].bytes, normal_png);
    assert_eq!(gpu.textures[2].bytes, mr_png);
    assert_eq!(gpu.textures[3].bytes, ao_png);
    assert_eq!(gpu.textures[4].bytes, emissive_png);
    assert_eq!(gpu.materials.len(), 2);
    assert_eq!(
        gpu.materials[0].emissive_texture,
        Some(PbrTextureRef {
            texture_index: 4,
            tex_coord: 0
        })
    );
    assert_eq!(gpu.materials[1].alpha_mode, AlphaMode::Blend);

    // Verify perceptual hash stability and exact forensic watermark extraction.
    let watermarked_phash = compute_perceptual_3d_hash(&gpu.vertex_positions);
    assert_eq!(watermarked_phash, published.perceptual_hash);

    let extracted = extract_watermark(
        &base_mesh.positions,
        &gpu.vertex_positions,
        published.asset_hash.as_bytes(),
    )
    .expect("forensic watermark extraction must succeed on indexed multi-part GLB");
    assert_eq!(
        extracted.watermark_id,
        envelope.payload.watermark_patch.watermark_id
    );
}

#[test]
fn encrypted_loader_fails_fast_on_draco_and_quantized_glb_with_export_guidance() {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    use worlds_core::{AssetFormat, EncryptedBlobHeader, UnsupportedGltfExtensionKind};

    let creator = IdentityKeypair::from_seed([0xD1; 32]);
    let authority_id = IdentityKeypair::from_seed([0xD2; 32]);
    let viewer = IdentityKeypair::from_seed([0xD3; 32]);
    let mut authority = LicenseAuthority::new(authority_id, 300);

    let cases = [
        (
            "KHR_draco_mesh_compression",
            UnsupportedGltfExtensionKind::DracoMeshCompression,
            "Draco",
        ),
        (
            "KHR_mesh_quantization",
            UnsupportedGltfExtensionKind::MeshQuantization,
            "quantization",
        ),
    ];

    let placeholder = PlaceholderKind::BoundingBox {
        half_extents: Vec3d::new(1.0, 1.0, 1.0),
    };

    for (idx, (ext_name, expected_kind, expected_hint_word)) in cases.into_iter().enumerate() {
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": [ext_name],
            "extensionsRequired": [ext_name],
            "accessors": [{ "componentType": 5126, "count": 3, "type": "VEC3" }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }]
        });
        let glb_bytes = build_test_glb(&json, &[]);

        // Upload pipeline also fails fast with UnsupportedGltfExtension.
        let upload_err = CreatorUploadPipeline::publish_glb(&creator, &glb_bytes, BASE_TIME)
            .err()
            .expect("upload must reject unsupported required extension");
        assert!(matches!(
            upload_err,
            AssetError::UnsupportedGltfExtension { ref extension, .. } if extension == ext_name
        ));

        // Wrap inside a validly signed encrypted blob to exercise the client loader path.
        let cek = zeroize::Zeroizing::new([0x50 + idx as u8; 32]);
        let nonce = [0x60 + idx as u8; 12];
        let header = EncryptedBlobHeader {
            magic: *b"LPWA",
            version: 1,
            creator_did: creator.did(),
            creator_public_key: creator.public_key_bytes(),
            aead_nonce: nonce,
            plaintext_len: glb_bytes.len() as u64,
            format: AssetFormat::Glb,
            perceptual_hash: [0u8; 32],
            created_at_unix: BASE_TIME,
        };
        let header_bytes = bincode::serialize(&header).unwrap();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*cek));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &glb_bytes,
                    aad: &header_bytes,
                },
            )
            .unwrap();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"linkpoint-worlds:encrypted-base-blob:v1");
        hasher.update(&(header_bytes.len() as u64).to_le_bytes());
        hasher.update(&header_bytes);
        hasher.update(&(ciphertext.len() as u64).to_le_bytes());
        hasher.update(&ciphertext);
        let creator_signature = creator.sign(hasher.finalize().as_bytes());
        let blob = EncryptedAssetBlob {
            header,
            ciphertext,
            creator_signature,
        };
        let serialized = blob.to_bytes().unwrap();
        let asset_hash = AssetHash::compute(&serialized);

        authority.register_asset(asset_hash, cek);
        let session = ViewerSessionKeypair::generate();
        let (envelope, _) = authority
            .issue_envelope(
                &asset_hash,
                &viewer.did(),
                &session.public_key_bytes(),
                None,
                BASE_TIME,
            )
            .unwrap();

        let mut loader = EncryptedAssetLoader::spawn_for_asset(
            asset_hash,
            placeholder,
            serialized.len(),
            viewer.did(),
            session,
            None,
        );
        loader.on_stream_chunk(&serialized);
        let err = loader
            .on_stream_complete_encrypted(FetchSource::Origin, &envelope, BASE_TIME + 5)
            .unwrap_err();
        assert!(matches!(
            err,
            AssetError::UnsupportedGltfExtension { ref extension, .. } if extension == ext_name
        ));

        let expected_reason = AssetFailureReason::UnsupportedGltfExtension(expected_kind);
        assert_eq!(
            loader.render_state(),
            AssetRenderState::Failed {
                kind: placeholder,
                reason: expected_reason,
                retryable: false,
            }
        );
        assert!(!expected_reason.is_retryable());
        let msg = expected_reason.user_message();
        assert!(
            msg.contains(ext_name) && msg.contains(expected_hint_word),
            "expected export guidance for {ext_name}, got: {msg}"
        );
    }
}
