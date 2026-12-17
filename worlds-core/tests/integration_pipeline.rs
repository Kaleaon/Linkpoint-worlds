use std::fs;
use std::path::Path;

use tempfile::TempDir;
use worlds_core::{
    compute_perceptual_3d_hash, extract_watermark, AssetError, AssetHash, BuyerReceipt,
    ClientAssetLoader, CreatorUploadPipeline, EncryptedAssetBlob, EncryptedDiskBlobCache,
    FetchSource, IdentityKeypair, IrohBlobsSwarm, LicenseAuthority, ViewerSessionKeypair,
    VolatileMesh, WorldCrdt, GLB_MAGIC, MAX_ENVELOPE_BYTES,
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
fn tampered_disk_cache_blob_is_rejected_with_hash_mismatch() {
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

    let loader = ClientAssetLoader::new(viewer.did(), session, Some(cache));

    // Populate cache via cold load.
    let _ = loader
        .load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5)
        .unwrap();
    assert!(cached_path.exists());

    // Corrupt a byte in the cached .encblob file on disk.
    let mut on_disk = fs::read(&cached_path).unwrap();
    on_disk[0] ^= 0xFF;
    fs::write(&cached_path, &on_disk).unwrap();

    // Subsequent load must fail closed with AssetError::HashMismatch and make no swarm fetch.
    let err = loader.load_by_hash(&published.asset_hash, &mut swarm, &envelope, BASE_TIME + 5);
    assert!(matches!(err, Err(AssetError::HashMismatch { .. })));
    assert_eq!(swarm.metrics().total_requests, 1);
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
