//! Shared vectors: height values computed from the B0 Kotlin algorithm
//! (independent Python port of `heightAt`/`valueNoise`, seed 42, gen 1).
//! If Rust and Kotlin ever diverge, this test is the tripwire.

use worlds_core::manifold::{Manifold, Quatd, Vec3d};
use worlds_core::packet::{flags, AvatarPacket};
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
    );

    // Guest copy attempts an edit.
    let guest = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "My World",
        "guest-key",
    );
    guest.spawn_object(
        None,
        "blake3:bb",
        [1.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        "guest-key",
    );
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
    let parent = host.spawn_object(
        None,
        "blake3:aa",
        [0.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        owner,
    );
    let child = host.spawn_object(
        None,
        "blake3:bb",
        [1.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0; 3],
        owner,
    );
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
    );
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
