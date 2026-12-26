//! End-to-end integration tests for canonical `worlds-core` `SessionCore`,
//! UniFFI bindings (`feature = "uniffi"`), and C ABI (`feature = "c-abi"`).

use iroh::EndpointAddr;
use iroh_tickets::endpoint::EndpointTicket;
use worlds_core::compat::{WorldInviteLink, SCHEMA_VERSION};
use worlds_core::manifold::{Manifold, Quatd, Vec3d};
use worlds_core::packet::{AvatarPacket, AVATAR_PACKET_LEN};
use worlds_core::report::SignedAbuseReport;
use worlds_core::session_core::{
    OfflineWorldConfig, PlaceObjectRequest, SessionCore, SessionCoreError,
};
use worlds_core::terrain::MoveInput;

const MINIMAL_RECIPE_JSON: &str = r#"{
  "version": 1,
  "seed": "4294967297",
  "budgets": {
    "maxVertices": 250000,
    "maxTextureResolution": 256,
    "maxInstances": 4096,
    "maxOperators": 128
  },
  "operators": [
    {
      "id": "base_noise",
      "kind": "terrain",
      "op": "fbm_heightfield",
      "inputs": [],
      "params": {
        "octaves": 3,
        "frequency": 0.02,
        "amplitude": 16.0
      }
    },
    {
      "id": "stone_albedo",
      "kind": "material",
      "op": "cellular_stone",
      "inputs": [],
      "params": {
        "scale": 4.0,
        "roughness": 0.85,
        "palette": "coastal_granite"
      }
    },
    {
      "id": "harbor_keep",
      "kind": "architecture",
      "op": "modular_bastion",
      "inputs": ["base_noise", "stone_albedo"],
      "params": {
        "floors": 2,
        "footprint": [16.0, 16.0],
        "origin": [32.0, 32.0, 10.0],
        "crenellations": true
      }
    }
  ],
  "outputs": {
    "terrainHeightmap": "base_noise",
    "architectureMeshes": ["harbor_keep"],
    "materials": {
      "slot_stone": "stone_albedo"
    }
  }
}"#;

fn isolated_state_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("worlds_test_{label}_"))
        .tempdir()
        .expect("create isolated worlds tempdir")
}

fn sample_peer_endpoint_id() -> String {
    let key = iroh::SecretKey::from_bytes(&[7u8; 32]);
    key.public().to_string()
}

fn sample_endpoint_ticket() -> EndpointTicket {
    let key = iroh::SecretKey::from_bytes(&[9u8; 32]);
    EndpointTicket::new(EndpointAddr::new(key.public()))
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[test]
fn session_core_enforces_tpv_isolation_and_runs_all_subsystems() {
    let core = SessionCore::new();

    // 1. TPV isolation rejects Second Life / empty state paths.
    let sl_err = core
        .open_offline_world(OfflineWorldConfig {
            state_dir: "/tmp/cache/sl/worlds".to_string(),
            display_name: "Tester".to_string(),
            world_name: "Blocked".to_string(),
            manifold: Manifold::Sphere,
            seed: 1,
            gen_version: 1,
            radius: 100.0,
        })
        .unwrap_err();
    assert!(
        matches!(sl_err, SessionCoreError::TpvIsolationViolation(_)),
        "expected TpvIsolationViolation error, got {sl_err:?}"
    );

    let empty_err = core
        .open_offline_world(OfflineWorldConfig {
            state_dir: "   ".to_string(),
            display_name: "Tester".to_string(),
            world_name: "Blocked".to_string(),
            manifold: Manifold::Sphere,
            seed: 1,
            gen_version: 1,
            radius: 100.0,
        })
        .unwrap_err();
    assert!(matches!(empty_err, SessionCoreError::InvalidArgument(_)));

    // 2. Open a large-radius f64 Sphere world (1,000,000 m) to prove f64 manifold precision.
    let dir = isolated_state_dir("session_core");
    let info = core
        .open_offline_world(OfflineWorldConfig {
            state_dir: dir.path().to_string_lossy().to_string(),
            display_name: "Alice".to_string(),
            world_name: "MegaSphere".to_string(),
            manifold: Manifold::Sphere,
            seed: 12345,
            gen_version: 1,
            radius: 1_000_000.0,
        })
        .expect("open_offline_world");
    assert_eq!(info.world_name, "MegaSphere");
    assert!(info.is_host);

    // 3. Non-blocking hot-path locomotion + terrain sampling + camera-relative poll_state.
    let initial = core.poll_state(Vec3d::ZERO);
    assert!(initial.can_edit);
    let initial_pos = Vec3d::from_array(initial.local_avatar.world_pos);
    let initial_r = initial_pos.length();
    assert!(
        (initial_r - 1_000_000.0).abs() < 100.0,
        "expected avatar on 1e6 m sphere surface, got r={initial_r}"
    );

    let camera_relative = core.poll_state(initial_pos);
    assert_eq!(camera_relative.local_avatar.rel_pos, [0.0, 0.0, 0.0]);

    let h = core.sample_terrain_height(0.0, 1.0, 0.0);
    assert!(h.is_finite());

    let moved = core.send_move(
        MoveInput {
            strafe: 0.0,
            forward: 1.0,
            yaw_delta: 0.0,
            pitch_delta: 0.0,
            jump: false,
            fly: false,
        },
        0.05,
    );
    assert_ne!(
        moved.world_pos, initial.local_avatar.world_pos,
        "f64 locomotion should advance position even at 1,000,000 m radius"
    );

    // 4. WorldDoc admission: place, reparent, remove.
    let obj_a = core
        .place_object(PlaceObjectRequest {
            parent_id: None,
            asset_hash: "blake3:aaaa1111".to_string(),
            pos: [10.0, 20.0, 30.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .expect("place_object A");
    assert!(obj_a.accepted);
    let node_a = obj_a.node_id.expect("node_a id");

    let obj_b = core
        .place_object(PlaceObjectRequest {
            parent_id: None,
            asset_hash: "blake3:bbbb2222".to_string(),
            pos: [11.0, 20.0, 30.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [2.0, 2.0, 2.0],
        })
        .expect("place_object B");
    assert!(obj_b.accepted);
    let node_b = obj_b.node_id.expect("node_b id");

    let reparented = core
        .reparent_object(&node_b, Some(&node_a))
        .expect("reparent_object");
    assert!(reparented.accepted);

    let removed = core.remove_object(&node_b).expect("remove_object");
    assert!(removed.accepted);

    // 5. ACL capability tokens + epoch revocation.
    let peer_id = sample_peer_endpoint_id();
    core.grant_editor(&peer_id).expect("grant_editor");
    assert_eq!(core.get_peer_role(&peer_id), "Builder");

    let token_json = core
        .issue_capability_token(&peer_id, 3600)
        .expect("issue_capability_token");
    assert!(core
        .verify_capability_token(&token_json, now_unix_secs())
        .expect("verify valid token"));

    core.revoke_editor(&peer_id).expect("revoke_editor");
    assert!(
        !core
            .verify_capability_token(&token_json, now_unix_secs())
            .expect("verify revoked epoch token"),
        "revoking editor must bump ACL epoch and invalidate prior capability token"
    );

    // 6. Voice & spatial audio (deafened zeroes gain; un-deafened attenuates with distance).
    core.set_voice_muted(true);
    core.set_voice_deafened(true);
    let voice_state = core.poll_state(Vec3d::ZERO);
    assert!(voice_state.voice_muted);
    assert!(voice_state.voice_deafened);
    let deafened_audio = core.compute_spatial_audio(
        Vec3d::ZERO,
        Quatd::IDENTITY,
        Vec3d::Y,
        Vec3d::new(2.0, 0.0, 0.0),
    );
    assert_eq!(deafened_audio.gain, 0.0);

    core.set_voice_deafened(false);
    let near_audio = core.compute_spatial_audio(
        Vec3d::ZERO,
        Quatd::IDENTITY,
        Vec3d::Y,
        Vec3d::new(2.0, 0.0, 0.0),
    );
    let far_audio = core.compute_spatial_audio(
        Vec3d::ZERO,
        Quatd::IDENTITY,
        Vec3d::Y,
        Vec3d::new(40.0, 0.0, 0.0),
    );
    assert!(near_audio.gain > far_audio.gain);

    // 7. Safety & Ed25519-signed abuse reports.
    core.set_safe_mode(true);
    assert_eq!(
        core.get_avatar_render_mode(&peer_id)
            .expect("get_avatar_render_mode in safe mode"),
        "safe_capsule"
    );
    core.block_peer(&peer_id).expect("block_peer");
    core.mute_peer(&peer_id).expect("mute_peer");
    assert_eq!(
        core.get_avatar_render_mode(&peer_id)
            .expect("get_avatar_render_mode when blocked"),
        "hidden"
    );
    let report_json = core
        .create_signed_abuse_report(
            "peer",
            &peer_id,
            "harassment",
            "evidence text",
            1_700_000_000_000,
        )
        .expect("create_signed_abuse_report");
    let parsed_report: SignedAbuseReport =
        serde_json::from_str(&report_json).expect("deserialize abuse report");
    assert!(
        parsed_report.verify().is_ok(),
        "abuse report Ed25519 signature must verify"
    );
    core.unblock_peer(&peer_id).expect("unblock_peer");
    core.unmute_peer(&peer_id).expect("unmute_peer");

    // 8. Identity backup export/import with TPV isolation and overwrite guard.
    let backup = core
        .export_identity_backup("correct-horse-battery-staple")
        .expect("export_identity_backup");
    assert!(matches!(
        core.import_identity_backup(
            "/tmp/secondlife/bad",
            &backup,
            "correct-horse-battery-staple",
            true
        ),
        Err(SessionCoreError::TpvIsolationViolation(_))
    ));
    let restore_dir = isolated_state_dir("backup_restore");
    let restore_str = restore_dir.path().to_string_lossy().to_string();
    let restored = core
        .import_identity_backup(&restore_str, &backup, "correct-horse-battery-staple", false)
        .expect("import_identity_backup into fresh dir");
    assert_eq!(restored.peer_id, info.local_peer_id);

    // Overwrite guard must reject overwrite = false when identity already exists.
    assert!(core
        .import_identity_backup(&restore_str, &backup, "correct-horse-battery-staple", false)
        .is_err());
    assert!(core
        .import_identity_backup(&restore_str, &backup, "correct-horse-battery-staple", true)
        .is_ok());

    // 9. Procedural world generation determinism.
    let p1 = SessionCore::generate_procedural_world(MINIMAL_RECIPE_JSON).expect("procedural 1");
    let p2 = SessionCore::generate_procedural_world(MINIMAL_RECIPE_JSON).expect("procedural 2");
    assert_eq!(p1.content_hash_hex, p2.content_hash_hex);
    assert_eq!(p1.terrain_resolution, 64);

    // 10. Compat SCHEMA_VERSION = 1 & deep-link round-trip.
    assert_eq!(SCHEMA_VERSION, 1);
    let ticket = sample_endpoint_ticket();
    let invite = WorldInviteLink::new("world-1", "MegaSphere", Manifold::Sphere, &ticket);
    let uri = invite.to_deep_link_uri().expect("to_deep_link_uri");
    let decoded_invite = WorldInviteLink::from_deep_link_uri(&uri).expect("from_deep_link_uri");
    assert_eq!(decoded_invite, invite);

    // 11. 48-byte canonical AvatarPacket codec.
    assert_eq!(AVATAR_PACKET_LEN, 48);
    let pkt = AvatarPacket {
        tick: 99,
        flags: 0x03,
        pos: [1.0, 2.0, 3.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.5, -0.5, 0.0],
    };
    let encoded = pkt.encode();
    assert_eq!(encoded.len(), 48);
    let decoded = AvatarPacket::decode(&encoded).expect("decode 48-byte packet");
    assert_eq!(decoded.tick, 99);
    assert_eq!(decoded.flags, 0x03);
    assert_eq!(decoded.pos, [1.0, 2.0, 3.0]);
    assert_eq!(decoded.vel, [0.5, -0.5, 0.0]);

    // 12. Bounded 256-event drop-oldest queue under burst chat/events.
    for i in 0..300 {
        let _ = core.send_chat(&format!("msg-{i}"));
    }
    let drained = core.drain_events(500);
    assert!(
        drained.len() <= 256,
        "event queue must remain bounded at <= 256, got {}",
        drained.len()
    );

    core.leave();
}

#[cfg(feature = "uniffi")]
#[test]
fn uniffi_handle_and_top_level_functions_work_end_to_end() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use worlds_core::compat::{
        AvatarManifest, AvatarRigProfile, IdentityMapping, InventoryReceipt, LicensePermissions,
        LinkpointIdentityClaim,
    };
    use worlds_core::ffi::{
        avatar_packet_byte_len, compatibility_schema_version, decode_avatar_packet,
        encode_avatar_packet, format_world_invite_deep_link, generate_procedural_world,
        parse_world_invite_deep_link, validate_avatar_manifest_json,
        validate_identity_mapping_json, validate_inventory_receipt_json, FfiAvatarPacket,
        FfiManifoldKind, FfiMoveInput, FfiOfflineWorldConfig, FfiPlaceObjectRequest, FfiQuatd,
        FfiQuatf, FfiSessionEvent, FfiVec3d, FfiVec3f, FfiWorldInviteLink, SessionEventListener,
        WorldSessionHandle,
    };

    struct CountingListener {
        count: Arc<AtomicUsize>,
    }

    impl SessionEventListener for CountingListener {
        fn on_event(&self, _event: FfiSessionEvent) {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Top-level compat & 48-byte codec functions
    assert_eq!(compatibility_schema_version(), 1);
    assert_eq!(avatar_packet_byte_len(), 48);

    let encoded = encode_avatar_packet(FfiAvatarPacket {
        tick: 42,
        flags: 1,
        pos: FfiVec3f {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        },
        rot: FfiQuatf {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        vel: FfiVec3f {
            x: 0.1,
            y: 0.2,
            z: 0.3,
        },
    });
    assert_eq!(encoded.len(), 48);
    let decoded = decode_avatar_packet(encoded).expect("decode_avatar_packet");
    assert_eq!(decoded.tick, 42);
    assert_eq!(decoded.flags, 1);

    // Reject legacy 32-byte packet length
    assert!(decode_avatar_packet(vec![0u8; 32]).is_err());

    // Procedural generation via UniFFI
    let proc_summary =
        generate_procedural_world(MINIMAL_RECIPE_JSON.to_string()).expect("procedural");
    assert_eq!(proc_summary.terrain_resolution, 64);
    assert!(!proc_summary.content_hash_hex.is_empty());

    // Compat validation via UniFFI
    let did = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".to_string();
    let hash = format!("blake3:{}", "ab".repeat(32));
    let mapping = IdentityMapping {
        schema_version: SCHEMA_VERSION,
        did: did.clone(),
        iroh_endpoint_id: sample_peer_endpoint_id(),
        display_name: "Alice".to_string(),
        avatar_manifest_hash: Some(hash.clone()),
        linkpoint_claim: Some(LinkpointIdentityClaim {
            schema_version: SCHEMA_VERSION,
            linkpoint_grid_key: "agni".to_string(),
            linkpoint_avatar_uuid: "00000000-0000-0000-0000-000000000001".to_string(),
            display_name: "Alice".to_string(),
            issued_at_unix: 1_700_000_000,
            signature_hex: "cd".repeat(64),
        }),
    };
    validate_identity_mapping_json(serde_json::to_string(&mapping).unwrap())
        .expect("validate_identity_mapping_json");

    let manifest = AvatarManifest {
        schema_version: SCHEMA_VERSION,
        owner_did: did.clone(),
        creator_did: did.clone(),
        glb_blake3: hash.clone(),
        rig_profile: AvatarRigProfile::Vrm1,
        eye_height_meters: 1.7,
        lod0_triangles: 12_000,
        creator_signature_hex: "ef".repeat(64),
    };
    validate_avatar_manifest_json(serde_json::to_string(&manifest).unwrap())
        .expect("validate_avatar_manifest_json");

    let receipt = InventoryReceipt {
        schema_version: SCHEMA_VERSION,
        receipt_id: "rcpt-1".to_string(),
        asset_blake3: hash,
        creator_did: did.clone(),
        owner_did: did,
        issued_at_unix: 1_700_000_000,
        permissions: LicensePermissions {
            can_copy: true,
            can_modify: true,
            can_transfer: false,
        },
        creator_signature_hex: "22".repeat(64),
    };
    validate_inventory_receipt_json(serde_json::to_string(&receipt).unwrap())
        .expect("validate_inventory_receipt_json");

    let link = FfiWorldInviteLink {
        schema_version: 1,
        world_id: "w-uniffi".to_string(),
        world_name: "UniFFI World".to_string(),
        manifold: FfiManifoldKind::Sphere,
        ticket: sample_endpoint_ticket().to_string(),
    };
    let uri = format_world_invite_deep_link(link.clone()).expect("format_world_invite_deep_link");
    let parsed_link = parse_world_invite_deep_link(uri).expect("parse_world_invite_deep_link");
    assert_eq!(parsed_link.world_id, link.world_id);

    // WorldSessionHandle full lifecycle
    let dir = isolated_state_dir("uniffi");
    let handle = WorldSessionHandle::new();

    let callback_count = Arc::new(AtomicUsize::new(0));
    handle.set_event_listener(Some(Box::new(CountingListener {
        count: Arc::clone(&callback_count),
    })));

    let info = handle
        .open_offline_world(FfiOfflineWorldConfig {
            state_dir: dir.path().to_string_lossy().to_string(),
            display_name: "UniFFIUser".to_string(),
            world_name: "UniFFIPlanet".to_string(),
            manifold: FfiManifoldKind::Sphere,
            seed: 77,
            gen_version: 1,
            radius: 10_000.0,
        })
        .expect("open_offline_world");
    assert_eq!(info.world_name, "UniFFIPlanet");
    assert!(callback_count.load(Ordering::Relaxed) >= 1);

    let moved = handle.send_move(
        FfiMoveInput {
            strafe: 0.0,
            forward: 1.0,
            yaw_delta: 0.0,
            pitch_delta: 0.0,
            jump: false,
            fly: false,
        },
        0.05,
    );
    assert!(moved.world_pos.x.is_finite());
    assert!(handle.sample_terrain_height(0.0, 1.0, 0.0).is_finite());

    let state = handle.poll_state(FfiVec3d {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    });
    assert!(state.can_edit);

    let placed = handle
        .place_object(FfiPlaceObjectRequest {
            parent_id: None,
            asset_hash: "blake3:uniffi01".to_string(),
            pos: FfiVec3d {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            rot: FfiQuatf {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            },
            scale: FfiVec3f {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
        })
        .expect("place_object");
    assert!(placed.accepted);
    let node_id = placed.node_id.expect("node_id");
    assert!(
        handle
            .remove_object(node_id)
            .expect("remove_object")
            .accepted
    );

    let peer_id = sample_peer_endpoint_id();
    handle.grant_editor(peer_id.clone()).expect("grant_editor");
    assert_eq!(handle.get_peer_role(peer_id.clone()), "Builder");
    let tok = handle
        .issue_capability_token(peer_id.clone(), 600)
        .expect("issue_capability_token");
    assert!(handle
        .verify_capability_token(tok, now_unix_secs())
        .expect("verify_capability_token"));
    handle
        .revoke_editor(peer_id.clone())
        .expect("revoke_editor");

    handle.set_voice_muted(true);
    handle.set_voice_deafened(false);
    let audio = handle.compute_spatial_audio(
        FfiVec3d {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        FfiQuatd {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        FfiVec3d {
            x: 0.0,
            y: 1.0,
            z: 0.0,
        },
        FfiVec3d {
            x: 3.0,
            y: 0.0,
            z: 0.0,
        },
    );
    assert!(audio.gain > 0.0);

    handle.set_safe_mode(true);
    assert_eq!(
        handle
            .get_avatar_render_mode(peer_id.clone())
            .expect("get_avatar_render_mode in safe mode"),
        "safe_capsule"
    );
    handle.block_peer(peer_id.clone()).expect("block_peer");
    assert_eq!(
        handle
            .get_avatar_render_mode(peer_id.clone())
            .expect("get_avatar_render_mode when blocked"),
        "hidden"
    );
    let report_json = handle
        .create_signed_abuse_report(
            "peer".to_string(),
            peer_id,
            "spam".to_string(),
            "details".to_string(),
            1_700_000_000_000,
        )
        .expect("create_signed_abuse_report");
    let report: SignedAbuseReport = serde_json::from_str(&report_json).unwrap();
    assert!(report.verify().is_ok());

    let backup_json = handle
        .export_identity_backup("uniffi-passphrase".to_string())
        .expect("export_identity_backup");
    let restore_dir = isolated_state_dir("uniffi_backup");
    let imported = handle
        .import_identity_backup(
            restore_dir.path().to_string_lossy().to_string(),
            backup_json,
            "uniffi-passphrase".to_string(),
            false,
        )
        .expect("import_identity_backup");
    assert_eq!(imported.peer_id, info.local_peer_id);

    handle.leave();
    let _ = handle.drain_events(256);
}

#[cfg(feature = "c-abi")]
#[test]
fn c_abi_functions_work_end_to_end() {
    use std::ffi::{CStr, CString};
    use std::ptr;

    use worlds_core::c_abi::{
        worlds_compatibility_schema_version, worlds_generate_procedural_world_json,
        worlds_last_error, worlds_packet_decode_48, worlds_packet_encode_48,
        worlds_session_compute_spatial_audio, worlds_session_create_abuse_report,
        worlds_session_drain_events_json, worlds_session_export_identity_backup,
        worlds_session_free, worlds_session_grant_editor, worlds_session_import_identity_backup,
        worlds_session_issue_capability_token, worlds_session_leave, worlds_session_new,
        worlds_session_open_offline, worlds_session_place_object, worlds_session_poll_local_pose,
        worlds_session_poll_state_json, worlds_session_remove_object, worlds_session_revoke_editor,
        worlds_session_sample_terrain_height, worlds_session_send_move,
        worlds_session_set_safe_mode, worlds_session_set_voice_muted,
        worlds_session_verify_capability_token, worlds_string_free, WorldsAvatarPacket48,
        WorldsAvatarRenderPose, WorldsMoveInput, WorldsQuatd, WorldsSpatialAudio, WorldsVec3d,
        WORLDS_OK,
    };
    const MANIFOLD_SPHERE: u32 = 0;

    unsafe {
        assert_eq!(worlds_compatibility_schema_version(), 1);

        // 48-byte AvatarPacket C ABI codec
        let pkt_in = WorldsAvatarPacket48 {
            pos: [1.0, 2.0, 3.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.5, 0.0, -0.5],
            tick: 77,
            flags: 3,
        };
        let mut buf = [0u8; 48];
        assert_eq!(
            worlds_packet_encode_48(pkt_in, buf.as_mut_ptr(), buf.len()),
            WORLDS_OK
        );
        let mut pkt_out = WorldsAvatarPacket48 {
            pos: [0.0; 3],
            rot: [0.0; 4],
            vel: [0.0; 3],
            tick: 0,
            flags: 0,
        };
        assert_eq!(
            worlds_packet_decode_48(buf.as_ptr(), buf.len(), &mut pkt_out),
            WORLDS_OK
        );
        assert_eq!(pkt_out.tick, 77);
        assert_eq!(pkt_out.flags, 3);
        assert_eq!(pkt_out.pos, [1.0, 2.0, 3.0]);

        // Procedural generation via C ABI
        let recipe_c = CString::new(MINIMAL_RECIPE_JSON).unwrap();
        let mut proc_json_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_generate_procedural_world_json(recipe_c.as_ptr(), &mut proc_json_ptr),
            WORLDS_OK
        );
        assert!(!proc_json_ptr.is_null());
        let proc_json = CStr::from_ptr(proc_json_ptr).to_str().unwrap().to_string();
        assert!(proc_json.contains("content_hash_hex"));
        worlds_string_free(proc_json_ptr);

        // Create session & verify TPV isolation via worlds_last_error
        let session = worlds_session_new();
        assert!(!session.is_null());

        let bad_dir = CString::new("/tmp/cache/sl/bad").unwrap();
        let name_c = CString::new("CUser").unwrap();
        let world_name_c = CString::new("CAbiSphere").unwrap();
        let mut info_json_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_ne!(
            worlds_session_open_offline(
                session,
                bad_dir.as_ptr(),
                name_c.as_ptr(),
                world_name_c.as_ptr(),
                MANIFOLD_SPHERE,
                99,
                1,
                250_000.0,
                &mut info_json_ptr
            ),
            WORLDS_OK
        );
        let err_ptr = worlds_last_error();
        assert!(!err_ptr.is_null());
        assert!(!CStr::from_ptr(err_ptr).to_str().unwrap().is_empty());

        // Open valid isolated offline world
        let dir = isolated_state_dir("c_abi");
        let dir_c = CString::new(dir.path().to_string_lossy().as_ref()).unwrap();
        assert_eq!(
            worlds_session_open_offline(
                session,
                dir_c.as_ptr(),
                name_c.as_ptr(),
                world_name_c.as_ptr(),
                MANIFOLD_SPHERE,
                99,
                1,
                250_000.0,
                &mut info_json_ptr
            ),
            WORLDS_OK
        );
        assert!(!info_json_ptr.is_null());
        worlds_string_free(info_json_ptr);

        // Non-blocking hot-path locomotion, terrain height, and pose polling
        let move_in = WorldsMoveInput {
            strafe: 0.0,
            forward: 1.0,
            yaw_delta: 0.0,
            pitch_delta: 0.0,
            jump: 0,
            fly: 0,
        };
        let mut pose = WorldsAvatarRenderPose {
            world_pos: [0.0; 3],
            rel_pos: [0.0; 3],
            rot: [0.0; 4],
            vel: [0.0; 3],
            cam_pitch: 0.0,
            tick: 0,
            flags: 0,
            grounded: 0,
        };
        assert_eq!(
            worlds_session_send_move(session, move_in, 0.05, &mut pose),
            WORLDS_OK
        );

        let mut h = 0.0f64;
        assert_eq!(
            worlds_session_sample_terrain_height(session, 0.0, 1.0, 0.0, &mut h),
            WORLDS_OK
        );
        assert!(h.is_finite());

        assert_eq!(
            worlds_session_poll_local_pose(
                session,
                WorldsVec3d {
                    x: pose.world_pos[0],
                    y: pose.world_pos[1],
                    z: pose.world_pos[2],
                },
                &mut pose
            ),
            WORLDS_OK
        );
        assert_eq!(pose.rel_pos, [0.0, 0.0, 0.0]);

        let mut state_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_poll_state_json(
                session,
                WorldsVec3d {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0
                },
                &mut state_ptr
            ),
            WORLDS_OK
        );
        let state_str = CStr::from_ptr(state_ptr).to_str().unwrap();
        assert!(state_str.contains("\"can_edit\":true"));
        worlds_string_free(state_ptr);

        // Place & remove object via WorldDoc admission
        let asset_c = CString::new("blake3:cabi01").unwrap();
        let rot = [0.0f32, 0.0, 0.0, 1.0];
        let scale = [1.0f32, 1.0, 1.0];
        let mut place_json_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_place_object(
                session,
                asset_c.as_ptr(),
                WorldsVec3d {
                    x: 1.0,
                    y: 2.0,
                    z: 3.0
                },
                rot.as_ptr(),
                scale.as_ptr(),
                &mut place_json_ptr
            ),
            WORLDS_OK
        );
        let place_val: serde_json::Value =
            serde_json::from_str(CStr::from_ptr(place_json_ptr).to_str().unwrap()).unwrap();
        let node_id = place_val["node_id"].as_str().unwrap().to_string();
        worlds_string_free(place_json_ptr);

        let node_id_c = CString::new(node_id).unwrap();
        let mut remove_json_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_remove_object(session, node_id_c.as_ptr(), &mut remove_json_ptr),
            WORLDS_OK
        );
        worlds_string_free(remove_json_ptr);

        // ACL grant, token issue/verify, and epoch revocation via C ABI
        let peer_c = CString::new(sample_peer_endpoint_id()).unwrap();
        assert_eq!(
            worlds_session_grant_editor(session, peer_c.as_ptr()),
            WORLDS_OK
        );
        let mut tok_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_issue_capability_token(session, peer_c.as_ptr(), 300, &mut tok_ptr),
            WORLDS_OK
        );
        let mut valid = 0u8;
        assert_eq!(
            worlds_session_verify_capability_token(session, tok_ptr, now_unix_secs(), &mut valid),
            WORLDS_OK
        );
        assert_eq!(valid, 1);
        assert_eq!(
            worlds_session_revoke_editor(session, peer_c.as_ptr()),
            WORLDS_OK
        );
        assert_eq!(
            worlds_session_verify_capability_token(session, tok_ptr, now_unix_secs(), &mut valid),
            WORLDS_OK
        );
        assert_eq!(valid, 0);
        worlds_string_free(tok_ptr);

        // Voice & spatial audio via C ABI
        assert_eq!(worlds_session_set_voice_muted(session, 1), WORLDS_OK);
        let mut spatial = WorldsSpatialAudio {
            distance: 0.0,
            gain: 0.0,
            pan: 0.0,
            local_dir: [0.0; 3],
        };
        assert_eq!(
            worlds_session_compute_spatial_audio(
                session,
                WorldsVec3d {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0
                },
                WorldsQuatd {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    w: 1.0
                },
                WorldsVec3d {
                    x: 0.0,
                    y: 1.0,
                    z: 0.0
                },
                WorldsVec3d {
                    x: 2.0,
                    y: 0.0,
                    z: 0.0
                },
                &mut spatial
            ),
            WORLDS_OK
        );
        assert!(spatial.gain > 0.0);

        // Safety & signed abuse report via C ABI
        assert_eq!(worlds_session_set_safe_mode(session, 1), WORLDS_OK);
        let target_type_c = CString::new("peer").unwrap();
        let cat_c = CString::new("harassment").unwrap();
        let details_c = CString::new("c-abi evidence").unwrap();
        let mut report_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_create_abuse_report(
                session,
                target_type_c.as_ptr(),
                peer_c.as_ptr(),
                cat_c.as_ptr(),
                details_c.as_ptr(),
                1_700_000_000_000,
                &mut report_ptr
            ),
            WORLDS_OK
        );
        let report: SignedAbuseReport =
            serde_json::from_str(CStr::from_ptr(report_ptr).to_str().unwrap()).unwrap();
        assert!(report.verify().is_ok());
        worlds_string_free(report_ptr);

        // Identity backup export & import via C ABI
        let pass_c = CString::new("c-abi-passphrase").unwrap();
        let mut backup_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_export_identity_backup(session, pass_c.as_ptr(), &mut backup_ptr),
            WORLDS_OK
        );
        let restore_dir = isolated_state_dir("c_abi_backup");
        let restore_dir_c = CString::new(restore_dir.path().to_string_lossy().as_ref()).unwrap();
        let mut restored_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_import_identity_backup(
                session,
                restore_dir_c.as_ptr(),
                backup_ptr,
                pass_c.as_ptr(),
                0,
                &mut restored_ptr
            ),
            WORLDS_OK
        );
        worlds_string_free(backup_ptr);
        worlds_string_free(restored_ptr);

        assert_eq!(worlds_session_leave(session), WORLDS_OK);
        let mut events_ptr: *mut std::os::raw::c_char = ptr::null_mut();
        assert_eq!(
            worlds_session_drain_events_json(session, 256, &mut events_ptr),
            WORLDS_OK
        );
        assert!(!events_ptr.is_null());
        worlds_string_free(events_ptr);

        worlds_session_free(session);
    }
}

#[cfg(feature = "uniffi")]
#[test]
fn ffi_procedural_generate_and_validate_roundtrip() {
    use worlds_core::ffi::{generate_procedural_world_json, validate_procedural_spec_json};

    let recipe = r#"{
        "version": 1,
        "seed": "4294967297",
        "operators": [
            { "id": "base", "kind": "terrain", "op": "fbm_heightfield", "inputs": [], "params": { "resolution": 32 } },
            { "id": "eroded", "kind": "terrain", "op": "hydraulic_erosion", "inputs": ["base"], "params": { "iterations": 200 } },
            { "id": "stone", "kind": "material", "op": "cellular_stone", "inputs": [], "params": { "resolution": 32 } },
            { "id": "keep", "kind": "architecture", "op": "modular_bastion", "inputs": ["eroded", "stone"], "params": { "floors": 2 } }
        ],
        "outputs": {
            "terrainHeightmap": "eroded",
            "architectureMeshes": ["keep"],
            "materials": { "slot_stone": "stone" }
        }
    }"#;

    let report = validate_procedural_spec_json(recipe.to_string());
    assert!(
        report.is_ok,
        "expected valid recipe, got {}",
        report.rendered
    );

    let w1 = generate_procedural_world_json(recipe.to_string()).expect("generate w1");
    let w2 = generate_procedural_world_json(recipe.to_string()).expect("generate w2");
    assert_eq!(w1.content_hash_hex, w2.content_hash_hex);
    assert_eq!(w1.content_hash_hex.len(), 64);

    let hf = w1.terrain_heightmap.expect("terrain heightmap");
    assert_eq!(hf.width, 32);
    assert_eq!(hf.heightmap_r32.len(), 32 * 32 * 4);
    assert_eq!(w1.architecture_meshes.len(), 1);
    assert_eq!(w1.materials.len(), 1);

    let bad_recipe = r#"{
        "version": 1,
        "seed": "1",
        "operators": [
            { "id": "s", "kind": "architecture", "op": "stair_flight", "inputs": [] },
            { "id": "e", "kind": "terrain", "op": "hydraulic_erosion", "inputs": [], "params": { "iterations": 200000 } }
        ]
    }"#;
    let bad_report = validate_procedural_spec_json(bad_recipe.to_string());
    assert!(!bad_report.is_ok);
    assert!(bad_report.issues.len() >= 3);
    assert!(generate_procedural_world_json(bad_recipe.to_string()).is_err());
}
