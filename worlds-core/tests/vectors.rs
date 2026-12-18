//! Shared vectors: height values computed from the B0 Kotlin algorithm
//! (independent Python port of `heightAt`/`valueNoise`, seed 42, gen 1).
//! If Rust and Kotlin ever diverge, this test is the tripwire.

use worlds_core::manifold::{Manifold, Quatd, Vec3d};
use worlds_core::packet::{flags, is_newer_tick, AvatarPacket};
use worlds_core::terrain::{LocalPlanet, MoveInput, PlanetParams};
use worlds_core::world_doc::{AdmissionError, WorldDoc};

#[test]
fn height_vectors_match_b0() {
    let p = PlanetParams::default(); // seed 42, gen 1, radius 64
    let cases: [(Vec3d, f64); 6] = [
        (Vec3d::Y, 1.4209026686801427),
        (Vec3d::X, 1.2893965529345754),
        (Vec3d::Z, 2.4355979956644607),
        (Vec3d::new(0.0, -1.0, 0.0), 1.686798175916297),
        (Vec3d::new(1.0, 1.0, 1.0), -0.4596598043702478),
        (Vec3d::new(-0.5, 0.25, 0.75), 1.8083408234268725),
    ];
    for (dir, expected) in cases {
        let h = p.height_at(dir);
        assert!(
            (h - expected).abs() < 1e-12,
            "dir {dir:?}: {h} != {expected}"
        );
    }
    let p7 = PlanetParams {
        seed: 7,
        ..Default::default()
    };
    assert!((p7.height_at(Vec3d::Y) - 0.12228987268336744).abs() < 1e-12);
}

#[test]
fn generation_deterministic_and_seed_sensitive() {
    let a = PlanetParams::default();
    let b = PlanetParams::default();
    for i in 0..50 {
        let d = Vec3d::new(i as f64 * 0.37 - 9.0, (i % 7) as f64 - 3.0, 1.0);
        assert_eq!(a.height_at(d), b.height_at(d));
    }
    assert_ne!(
        a.height_at(Vec3d::Y),
        PlanetParams { seed: 43, ..a }.height_at(Vec3d::Y)
    );
}

#[test]
fn pole_crossing_walk_no_flip() {
    // Walk forward at 60 Hz for long enough to circle the planet
    // (circumference ~402 m at 6 m/s ≈ 67 s; run 80 s of sim time).
    let mut planet = LocalPlanet::new(PlanetParams::default());
    let spawn = planet.state.position;
    let mut prev_forward = planet.state.orientation.rotate(Vec3d::NEG_Z);
    let mut min_up_dot = 1.0f64;
    let mut max_heading_step = 0.0f64;
    for _ in 0..(80 * 60) {
        let s = planet.tick(
            MoveInput {
                forward: 1.0,
                ..Default::default()
            },
            1.0 / 60.0,
        );
        let up = s.position.normalized(Vec3d::Y);
        let frame_up = s.orientation.rotate(Vec3d::Y);
        min_up_dot = min_up_dot.min(up.dot(frame_up));
        let fwd = s.orientation.rotate(Vec3d::NEG_Z);
        let step = prev_forward.dot(fwd).clamp(-1.0, 1.0).acos();
        max_heading_step = max_heading_step.max(step);
        prev_forward = fwd;
        assert!(s.position.length() > 60.0 && s.position.length() < 70.0);
    }
    assert!(min_up_dot > 0.999, "up alignment {min_up_dot}");
    assert!(
        max_heading_step < 0.2,
        "heading step {max_heading_step} rad (flip?)"
    );
    // After >1 circumference we have passed near spawn again at some point;
    // at minimum the walk must not have stalled at a pole.
    let _ = spawn;
}

#[test]
fn ring_and_flat_up_vectors() {
    assert_eq!(Manifold::Flat.up_at(Vec3d::new(5.0, 9.0, 5.0)), Vec3d::Y);
    let up = Manifold::Ring.up_at(Vec3d::new(100.0, 3.0, 0.0));
    assert!((up.x + 1.0).abs() < 1e-12 && up.y == 0.0);
    let up = Manifold::Sphere.up_at(Vec3d::new(0.0, 0.0, -64.0));
    assert!((up.z + 1.0).abs() < 1e-12);
}

#[test]
fn packet_round_trip_and_rejects() {
    let pkt = AvatarPacket {
        pos: [1.5, -2.25, 64.0],
        rot: [
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        ],
        vel: [0.0, 6.0, -0.5],
        tick: 123_456,
        flags: flags::GROUNDED | flags::TYPING,
    };
    let bytes = pkt.encode();
    assert_eq!(bytes.len(), 48);
    assert_eq!(AvatarPacket::decode(&bytes), Some(pkt));
    assert_eq!(AvatarPacket::decode(&bytes[..47]), None);
    let mut nan = bytes;
    nan[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(AvatarPacket::decode(&nan), None);

    // Reject Inf payloads
    let mut inf = bytes;
    inf[28..32].copy_from_slice(&f32::INFINITY.to_le_bytes());
    assert_eq!(AvatarPacket::decode(&inf), None);

    // Reject zero or non-unit quaternions
    let zero_quat = AvatarPacket {
        rot: [0.0, 0.0, 0.0, 0.0],
        ..pkt
    };
    assert_eq!(AvatarPacket::decode(&zero_quat.encode()), None);
    let non_unit_quat = AvatarPacket {
        rot: [2.0, 0.0, 0.0, 0.0],
        ..pkt
    };
    assert_eq!(AvatarPacket::decode(&non_unit_quat.encode()), None);

    // Monotonic tick filtering
    assert!(is_newer_tick(None, 0));
    assert!(is_newer_tick(Some(10), 11));
    assert!(!is_newer_tick(Some(10), 10));
    assert!(!is_newer_tick(Some(10), 9));
    assert!(is_newer_tick(Some(u32::MAX), 0));
    assert!(!is_newer_tick(Some(0), u32::MAX));
}

#[test]
fn crdt_f64_positions_24_bytes_and_rejects_non_finite() {
    let owner = "owner-key";
    let world = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "Large", owner);
    let far_pos = [12_345.678_901_234, -98_765.432_109_876, 54_321.123_456_789];
    let node = world
        .spawn_object(
            None,
            "blake3:far",
            far_pos,
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            owner,
        )
        .expect("finite f64 pos accepted");

    // Verify raw Loro storage is an exact 24-byte little-endian f64 binary blob
    let tree = world.doc().get_tree("scene");
    let meta = tree.get_meta(node).expect("meta");
    match meta.get("pos").expect("pos entry") {
        loro::ValueOrContainer::Value(loro::LoroValue::Binary(bytes)) => {
            assert_eq!(bytes.len(), 24, "pos must be stored as 24-byte f64 blob");
        }
        other => panic!("expected 24-byte Binary blob, got {other:?}"),
    }
    assert_eq!(world.get_position(node), Some(far_pos));

    // Update position with f64 precision
    let updated_pos = [12_345.678_901_500, -98_765.432_109_000, 54_321.123_457_000];
    world
        .set_position(node, updated_pos)
        .expect("finite update accepted");
    assert_eq!(world.get_position(node), Some(updated_pos));

    // Reject NaN and Inf inputs without mutating CRDT
    for bad in [
        [f64::NAN, 0.0, 0.0],
        [0.0, f64::INFINITY, 0.0],
        [0.0, 0.0, f64::NEG_INFINITY],
    ] {
        assert_eq!(
            world.spawn_object(
                None,
                "blake3:bad",
                bad,
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                owner
            ),
            Err(AdmissionError::NonFiniteTransform)
        );
        assert_eq!(
            world.set_position(node, bad),
            Err(AdmissionError::NonFiniteTransform)
        );
    }
    assert_eq!(world.scene_entity_count(), 1);
    assert_eq!(world.get_position(node), Some(updated_pos));
}

#[test]
fn admission_refuses_non_editor_accepts_editor() {
    let owner = "owner-key";
    let host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "My World", owner);
    host.spawn_object(
        None,
        "blake3:aa",
        [0.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        owner,
    )
    .unwrap();

    // Guest copy attempts an edit.
    let guest = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "My World",
        "guest-key",
    );
    guest
        .spawn_object(
            None,
            "blake3:bb",
            [1.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            "guest-key",
        )
        .unwrap();
    let diff = guest.export_snapshot();

    let err = host.import_diff("guest-key", &diff).unwrap_err();
    assert!(matches!(err, AdmissionError::NotEditor { .. }), "{err}");
    assert_eq!(host.scene_entity_count(), 1, "refused diff must not mutate");

    // Oversize diff refused even from the owner.
    let big = vec![0u8; worlds_core::world_doc::MAX_DIFF_BYTES + 1];
    assert!(matches!(
        host.import_diff(owner, &big).unwrap_err(),
        AdmissionError::DiffTooLarge { .. }
    ));

    // Granted editor: same bytes now admitted and merged.
    let mut host = host;
    host.grant_editor("guest-key");
    host.import_diff("guest-key", &diff)
        .expect("editor diff admitted");
    assert_eq!(host.scene_entity_count(), 2);
}

#[test]
fn quat_arc_antipode() {
    let q = Quatd::from_rotation_arc(Vec3d::Y, Vec3d::new(0.0, -1.0, 0.0));
    let rotated = q.rotate(Vec3d::Y);
    assert!((rotated.y + 1.0).abs() < 1e-12, "{rotated:?}");
}

#[test]
fn version_vector_delta_and_reparent() {
    // Salvaged Stitch ideas on the canonical doc (D11): reparenting and
    // version-vector delta export for rejoining peers.
    let owner = "owner-key";
    let host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "My World", owner);
    let parent = host
        .spawn_object(
            None,
            "blake3:aa",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            owner,
        )
        .unwrap();
    let child = host
        .spawn_object(
            None,
            "blake3:bb",
            [1.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            owner,
        )
        .unwrap();
    host.reparent_object(child, Some(parent));
    assert_eq!(host.scene_entity_count(), 2);

    // Guest syncs fully, then host edits; delta against guest VV is
    // smaller than a snapshot and brings the guest current.
    let guest = WorldDoc::from_doc(loro::LoroDoc::new());
    guest
        .import_snapshot_as_guest(&host.export_snapshot())
        .unwrap();
    assert_eq!(guest.scene_entity_count(), 2);
    host.spawn_object(
        None,
        "blake3:cc",
        [2.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        owner,
    )
    .unwrap();
    let delta = host
        .export_updates_since(&guest.version_vector())
        .expect("delta for known VV");
    assert!(delta.len() < host.export_snapshot().len());
    guest.import_snapshot_as_guest(&delta).unwrap();
    assert_eq!(guest.scene_entity_count(), 3);

    // Fresh/garbage vectors fall back to snapshot (None).
    let fresh = WorldDoc::from_doc(loro::LoroDoc::new());
    assert!(host.export_updates_since(&fresh.version_vector()).is_none());
    assert!(host.export_updates_since(&[0xff, 0x00]).is_none());
}

#[test]
fn admission_fast_path_incremental_and_snapshot_diffs() {
    let owner = "owner-key";
    let editor = "editor-key";
    let mut host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "FastPath", owner);
    host.grant_editor(editor);

    let initial_node = host
        .spawn_object(
            None,
            "blake3:init",
            [0.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            owner,
        )
        .unwrap();

    // Sync peer from host snapshot.
    let peer_doc = loro::LoroDoc::new();
    peer_doc.import(&host.export_snapshot()).unwrap();
    let peer = WorldDoc::from_doc(peer_doc);

    // Incremental update diff (set_position) should be admitted cleanly.
    let vv_before = peer.version_vector();
    let moved_pos = [3.5, 65.25, -1.75];
    peer.set_position(initial_node, moved_pos).unwrap();
    let inc_diff = peer
        .export_updates_since(&vv_before)
        .expect("incremental diff");
    host.import_diff(editor, &inc_diff)
        .expect("incremental update admitted on fast path");
    assert_eq!(host.scene_entity_count(), 1);
    assert_eq!(host.get_position(initial_node), Some(moved_pos));

    // Full snapshot diff with one new prop should also be admitted cleanly.
    peer.spawn_object(
        None,
        "blake3:second",
        [2.0, 64.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        editor,
    )
    .unwrap();
    let snap_diff = peer.export_snapshot();
    host.import_diff(editor, &snap_diff)
        .expect("snapshot diff admitted on fast path");
    assert_eq!(host.scene_entity_count(), 2);
}

#[test]
fn admission_rejects_over_entity_cap_without_mutation_and_allows_non_spawning_edits_at_cap() {
    use worlds_core::world_doc::MAX_SCENE_ENTITIES;

    let owner = "owner-key";
    let editor = "editor-key";
    let mut host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "CapWorld", owner);
    host.grant_editor(editor);

    // Spawn one tracked object with metadata, then fill the rest of the tree
    // to exact MAX_SCENE_ENTITIES in a single commit.
    let tracked = host
        .spawn_object(
            None,
            "blake3:tracked",
            [1.0, 2.0, 3.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            owner,
        )
        .unwrap();
    {
        let tree = host.doc().get_tree("scene");
        for _ in 1..MAX_SCENE_ENTITIES {
            tree.create(None).unwrap();
        }
        host.doc().commit();
    }
    assert_eq!(host.scene_entity_count(), MAX_SCENE_ENTITIES);

    // Clone host state into an editor peer.
    let peer_doc = loro::LoroDoc::new();
    peer_doc.import(&host.export_snapshot()).unwrap();
    let peer = WorldDoc::from_doc(peer_doc);

    // 1. Non-spawning edit at exact cap triggers fork fallback (since
    //    MAX_SCENE_ENTITIES + max_new_ops > MAX_SCENE_ENTITIES) and succeeds
    //    because the resulting entity count stays at MAX_SCENE_ENTITIES.
    let vv_before_move = peer.version_vector();
    let updated_pos = [10.0, 20.0, 30.0];
    peer.set_position(tracked, updated_pos).unwrap();
    let move_diff = peer
        .export_updates_since(&vv_before_move)
        .expect("move diff");
    host.import_diff(editor, &move_diff)
        .expect("non-spawning edit at exact cap must succeed");
    assert_eq!(host.scene_entity_count(), MAX_SCENE_ENTITIES);
    assert_eq!(host.get_position(tracked), Some(updated_pos));

    // 2. Spawning one more entity pushes count to MAX_SCENE_ENTITIES + 1:
    //    must fail with TooManyEntities and leave host completely unmutated.
    let vv_before_spawn = peer.version_vector();
    let vv_host_before = host.version_vector();
    peer.spawn_object(
        None,
        "blake3:overflow",
        [9.0, 9.0, 9.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        editor,
    )
    .unwrap();
    let overflow_diff = peer
        .export_updates_since(&vv_before_spawn)
        .expect("overflow diff");
    let err = host
        .import_diff(editor, &overflow_diff)
        .expect_err("diff exceeding MAX_SCENE_ENTITIES must be rejected");
    assert_eq!(
        err,
        AdmissionError::TooManyEntities {
            count: MAX_SCENE_ENTITIES + 1
        }
    );
    assert_eq!(host.scene_entity_count(), MAX_SCENE_ENTITIES);
    assert_eq!(
        host.version_vector(),
        vv_host_before,
        "rejected diff must not mutate host oplog"
    );
}

#[test]
fn admission_rejects_corrupted_bytes_without_mutation() {
    let owner = "owner-key";
    let host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "Corrupt", owner);
    host.spawn_object(
        None,
        "blake3:ok",
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        owner,
    )
    .unwrap();
    let vv_before = host.version_vector();

    // Completely invalid bytes.
    let err = host.import_diff(owner, b"not-a-loro-blob").unwrap_err();
    assert!(matches!(err, AdmissionError::ImportFailed(_)), "{err}");

    // Valid snapshot with a corrupted payload byte (bad checksum).
    let mut bad_checksum = host.export_snapshot();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0xff;
    let err = host.import_diff(owner, &bad_checksum).unwrap_err();
    assert!(matches!(err, AdmissionError::ImportFailed(_)), "{err}");

    assert_eq!(host.scene_entity_count(), 1);
    assert_eq!(host.version_vector(), vv_before);
}

#[test]
fn admission_pending_updates_use_fork_fallback() {
    use loro::ExportMode;
    use worlds_core::world_doc::MAX_SCENE_ENTITIES;

    let owner = "owner-key";
    let editor = "editor-key";

    // Out-of-order pending updates: host receives op #2 (spawning MAX_SCENE_ENTITIES + 1
    // nodes) before op #1, so op #2 is buffered as pending. When tiny op #1 arrives,
    // export_pending_updates() is Some, forcing the fork fallback to catch the cap breach.
    let mut host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "Pending", owner);
    host.grant_editor(editor);
    let peer_doc = loro::LoroDoc::new();
    peer_doc.import(&host.export_snapshot()).unwrap();

    let vv0 = peer_doc.oplog_vv();
    peer_doc.get_map("terrain").insert("step", 1i64).unwrap();
    peer_doc.commit();
    let vv1 = peer_doc.oplog_vv();
    let update1 = peer_doc.export(ExportMode::updates(&vv0)).unwrap();

    {
        let tree = peer_doc.get_tree("scene");
        for _ in 0..=MAX_SCENE_ENTITIES {
            tree.create(None).unwrap();
        }
        peer_doc.commit();
    }
    let update2 = peer_doc.export(ExportMode::updates(&vv1)).unwrap();

    // Deliver update2 out-of-order first; it buffers as pending because it depends on update1.
    host.import_diff(editor, &update2)
        .expect("out-of-order update2 buffers without exceeding visible entity count");
    assert!(
        host.doc()
            .export_pending_updates()
            .expect("export_pending_updates")
            .is_some(),
        "update2 should be buffered as pending"
    );

    // Now deliver tiny update1; unblocking update2 pushes scene to MAX_SCENE_ENTITIES + 1,
    // which must be caught by the fork fallback without mutating host.
    let err = host
        .import_diff(editor, &update1)
        .expect_err("unblocking pending overflow must be rejected");
    assert_eq!(
        err,
        AdmissionError::TooManyEntities {
            count: MAX_SCENE_ENTITIES + 1
        }
    );
    assert_eq!(host.scene_entity_count(), 0);
}
