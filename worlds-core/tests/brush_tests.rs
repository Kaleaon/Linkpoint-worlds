use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use loro::{ExportMode, LoroDoc};
use worlds_core::manifold::Manifold;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::{
    CoalescerConfig, OutboundDiffCoalescer, VoxelEdit, WorldDoc, DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES,
};

fn test_world(seed: u64) -> WorldDoc {
    WorldDoc::new(
        PlanetParams {
            seed,
            ..Default::default()
        },
        Manifold::Sphere,
        "Brush Test World",
        "owner-key",
    )
}

/// Generate a spherical brush centered at `(cx, cy, cz)` in world voxel coordinates.
/// Choosing `(15, 15, 15)` ensures every radius >= 1 crosses chunk boundaries into up to 8 chunks.
fn spherical_brush_edits(
    center: [i32; 3],
    radius: i32,
    material: u16,
    density: u16,
) -> Vec<VoxelEdit> {
    let r2 = radius * radius;
    let mut edits = Vec::new();
    for dx in -radius..=radius {
        for dy in -radius..=radius {
            for dz in -radius..=radius {
                if dx * dx + dy * dy + dz * dz <= r2 {
                    let wx = center[0] + dx;
                    let wy = center[1] + dy;
                    let wz = center[2] + dz;
                    let chunk = [wx.div_euclid(16), wy.div_euclid(16), wz.div_euclid(16)];
                    let local = [
                        wx.rem_euclid(16) as u8,
                        wy.rem_euclid(16) as u8,
                        wz.rem_euclid(16) as u8,
                    ];
                    edits.push(VoxelEdit::new(chunk, local, material, density));
                }
            }
        }
    }
    edits
}

#[test]
fn spherical_brush_radii_2_4_8_match_expected_voxel_counts_and_parity() {
    let cases = [(2, 33usize), (4, 257usize), (8, 2109usize)];
    let center = [15, 15, 15]; // Crosses 8 chunk boundaries: {0,1}x{0,1}x{0,1}

    for (radius, expected_voxels) in cases {
        let edits = spherical_brush_edits(center, radius, 5, 1024);
        assert_eq!(
            edits.len(),
            expected_voxels,
            "unexpected voxel count for radius {radius}"
        );

        // Baseline: per-voxel `set_voxel`
        let baseline = test_world(12345);
        let baseline_commits = Arc::new(AtomicUsize::new(0));
        let bc = Arc::clone(&baseline_commits);
        let _sub_base = baseline.doc().subscribe_local_update(Box::new(move |_| {
            bc.fetch_add(1, Ordering::SeqCst);
            true
        }));
        for edit in &edits {
            baseline.set_voxel(edit.chunk, edit.local, edit.material, edit.density);
        }
        assert_eq!(baseline_commits.load(Ordering::SeqCst), expected_voxels);

        // Batched: `set_voxels_batch`
        let batched = test_world(12345);
        let batched_commits = Arc::new(AtomicUsize::new(0));
        let tc = Arc::clone(&batched_commits);
        let _sub_batch = batched.doc().subscribe_local_update(Box::new(move |_| {
            tc.fetch_add(1, Ordering::SeqCst);
            true
        }));
        batched.set_voxels_batch(&edits);
        assert_eq!(
            batched_commits.load(Ordering::SeqCst),
            1,
            "radius {radius} brush should emit exactly 1 commit"
        );

        // Exact CRDT state parity across all touched chunks
        assert_eq!(
            baseline.doc().get_deep_value(),
            batched.doc().get_deep_value(),
            "batched terrain state diverged from set_voxel for radius {radius}"
        );

        // Verify multiple chunks were actually touched
        let terrain_val = batched.doc().get_map("terrain").get_deep_value();
        let chunk_count = terrain_val.as_map().expect("terrain is a map").len();
        assert_eq!(chunk_count, 8, "brush at (15,15,15) must touch 8 chunks");
    }
}

#[test]
fn radius_8_brush_syncs_over_gossip_with_size_splitting() {
    let edits = spherical_brush_edits([15, 15, 15], 8, 9, 4096);
    assert_eq!(edits.len(), 2109);

    let world = test_world(99);
    let doc = Arc::new(world.doc().clone());
    let remote = LoroDoc::new();
    remote
        .import(&doc.export(ExportMode::Snapshot).unwrap())
        .unwrap();

    let mut coalescer = OutboundDiffCoalescer::attach(
        Arc::clone(&doc),
        CoalescerConfig {
            channel_capacity: 64,
            flush_interval: Duration::ZERO,
            max_payload_bytes: Some(DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES),
        },
    );

    let staged = test_world(99);
    staged.set_voxels_batch(&edits);
    WorldDoc::set_voxels_batch_on_doc(&doc, &edits);

    let payloads = coalescer.flush_now().unwrap();
    assert!(!payloads.is_empty());
    for payload in &payloads {
        assert!(
            payload.len() <= DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES,
            "gossip payload {} bytes exceeds cap {}",
            payload.len(),
            DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES
        );
        remote.import(payload).unwrap();
    }

    assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    assert_eq!(staged.doc().get_deep_value(), remote.get_deep_value());
}

#[tokio::test]
async fn async_next_batch_coalesces_bursty_commits_within_flush_tick() {
    let world = test_world(7);
    let doc = Arc::new(world.doc().clone());
    let remote = LoroDoc::new();
    remote
        .import(&doc.export(ExportMode::Snapshot).unwrap())
        .unwrap();

    let mut coalescer = OutboundDiffCoalescer::attach(
        Arc::clone(&doc),
        CoalescerConfig {
            channel_capacity: 64,
            flush_interval: Duration::from_millis(20),
            max_payload_bytes: None,
        },
    );

    let producer_doc = Arc::clone(&doc);
    let producer = tokio::spawn(async move {
        let props = producer_doc.get_map("props");
        for i in 0..33 {
            props.insert(&format!("p{i}"), i as i64).unwrap();
            producer_doc.commit();
        }
    });

    producer.await.unwrap();
    let payloads = coalescer.next_batch().await.unwrap().unwrap();
    assert_eq!(
        payloads.len(),
        1,
        "burst of 33 commits should coalesce into 1 QUIC frame"
    );

    remote.import(&payloads[0]).unwrap();
    assert_eq!(doc.get_deep_value(), remote.get_deep_value());
}
