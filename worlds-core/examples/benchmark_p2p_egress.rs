use std::time::Instant;

use worlds_core::{
    compute_perceptual_3d_hash, extract_watermark, BuyerReceipt, ClientAssetLoader,
    CreatorUploadPipeline, IdentityKeypair, IrohBlobsSwarm, LicenseAuthority,
    ViewerSessionKeypair, VolatileMesh, WorldCrdt,
};

const FIVE_MB: usize = 5_000_000;
const BASE_TIME: u64 = 1_765_000_000;

fn main() {
    let creator = IdentityKeypair::from_seed([0x01; 32]);
    let base_mesh = VolatileMesh::generate_for_target_glb_size(FIVE_MB);
    let base_glb = base_mesh.to_glb_bytes().expect("encode 5 MB GLB");

    let t0 = Instant::now();
    let published = CreatorUploadPipeline::publish_glb(&creator, &base_glb, BASE_TIME)
        .expect("creator upload pipeline");
    let encrypt_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let crdt = WorldCrdt::new(1337, 64.0);
    let prop_node = crdt.spawn_object(
        None,
        &published.asset_hash,
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );

    println!("=== Linkpoint Worlds: Shared Encrypted Blob + Key Envelope + Watermark Benchmark ===");
    println!(
        "Base GLB mesh size:       {:.2} MB ({} bytes, {} vertices)",
        base_glb.len() as f64 / 1_000_000.0,
        base_glb.len(),
        base_mesh.positions.len()
    );
    println!(
        "Encrypted base blob size: {:.2} MB ({} bytes), encrypted once in {:.1} ms",
        published.serialized_blob.len() as f64 / 1_000_000.0,
        published.serialized_blob.len(),
        encrypt_ms
    );
    println!(
        "Shared BLAKE3 asset_hash: {}",
        published.asset_hash.to_hex()
    );
    println!();
    println!(
        "{:<10} | {:<14} | {:<14} | {:<12} | {:<14} | {:<12}",
        "Viewers",
        "Origin Egress",
        "Naive O(N)",
        "P2P Hit Rate",
        "Max Envelope",
        "Env % Bulk"
    );
    println!("{}", "-".repeat(90));

    for viewer_count in [16usize, 100, 1000] {
        let mut swarm = IrohBlobsSwarm::new();
        swarm.publish_on_origin(published.serialized_blob.clone());

        let mut authority = LicenseAuthority::new(IdentityKeypair::from_seed([0x02; 32]), 300);
        authority.register_asset(
            published.asset_hash,
            published.content_encryption_key.clone(),
        );

        let mut max_env_bytes = 0usize;
        let mut extracted_ids = Vec::new();
        let mut max_distortion = 0.0_f32;

        for idx in 0..viewer_count {
            let mut seed = [0u8; 32];
            seed[0..4].copy_from_slice(&(idx as u32).to_le_bytes());
            let viewer = IdentityKeypair::from_seed(seed);
            let session = ViewerSessionKeypair::generate();
            let receipt = BuyerReceipt::mint(
                &creator,
                format!("receipt-{viewer_count}-{idx}"),
                *published.asset_hash.as_bytes(),
                viewer.did(),
                BASE_TIME,
            );

            let (envelope, env_bytes) = authority
                .issue_envelope(
                    &published.asset_hash,
                    &viewer.did(),
                    &session.public_key_bytes(),
                    Some(&receipt),
                    BASE_TIME,
                )
                .expect("issue envelope");
            max_env_bytes = max_env_bytes.max(env_bytes.len());

            let shared_hash = crdt.get_object_asset_hash(prop_node).unwrap();
            let (blob_bytes, _) = swarm.fetch_blob(&viewer.did(), &shared_hash).unwrap();

            // Verify CEK unwrap on every viewer; verify full GPU buffer watermark extraction on
            // first two viewers in each cohort.
            if idx < 2 {
                let loader = ClientAssetLoader::new(viewer.did(), session, None);
                let gpu_buf = loader
                    .verify_decrypt_and_watermark_in_ram(
                        &shared_hash,
                        &blob_bytes,
                        &envelope,
                        BASE_TIME + 5,
                    )
                    .unwrap();
                assert_eq!(
                    compute_perceptual_3d_hash(&gpu_buf.vertex_positions),
                    published.perceptual_hash
                );
                let extracted = extract_watermark(
                    &base_mesh.positions,
                    &gpu_buf.vertex_positions,
                    shared_hash.as_bytes(),
                )
                .unwrap();
                max_distortion = max_distortion.max(extracted.max_vertex_displacement);
                extracted_ids.push((viewer.did(), extracted.watermark_id));
            } else {
                envelope
                    .verify_and_unwrap_cek(&shared_hash, &viewer.did(), &session, BASE_TIME + 5)
                    .unwrap();
            }
        }

        let metrics = swarm.metrics();
        let origin_mb = metrics.origin_bulk_egress_bytes as f64 / 1_000_000.0;
        let naive_mb = (published.serialized_blob.len() * viewer_count) as f64 / 1_000_000.0;
        let hit_pct = metrics.p2p_cache_hit_rate() * 100.0;
        let env_pct = (max_env_bytes as f64 / published.serialized_blob.len() as f64) * 100.0;

        println!(
            "{:<10} | {:>10.2} MB | {:>10.2} MB | {:>10.2}% | {:>11} B | {:>10.4}%",
            viewer_count, origin_mb, naive_mb, hit_pct, max_env_bytes, env_pct
        );

        assert_ne!(extracted_ids[0].1, extracted_ids[1].1);
        assert!(max_distortion < 1.5e-4);
    }
}
