use iroh::SecretKey;
use loro::{ExportMode, LoroDoc, LoroValue};
use worlds_core::acl::TokenError;
use worlds_core::avatar::AvatarPacket;
use worlds_core::{
    peer_id_for_endpoint, verify_and_import_envelope, AuthorizedWorldCrdt, AvatarFrame,
    CapabilityToken, DiffKind, ImportOutcome, ModerationReason, Role, SignedDiffEnvelope,
    WorldError,
};

const NOW: u64 = 1_700_000_000;

#[test]
fn visitor_is_read_only_by_default_with_plain_language_feedback() {
    let host_sk = SecretKey::generate();
    let visitor_sk = SecretKey::generate();
    let visitor = AuthorizedWorldCrdt::new_joiner(visitor_sk, host_sk.public()).unwrap();

    assert_eq!(visitor.local_role_at(NOW), Role::Visitor);
    assert_eq!(visitor.local_role_label(), "Visitor");
    assert!(visitor.local_status_message().contains("view-only mode"));

    let err = visitor
        .spawn_object(
            None,
            "blake3:crate",
            [0.0, 50.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            NOW,
        )
        .unwrap_err();
    match err {
        WorldError::WriteDenied { role, message } => {
            assert_eq!(role, Role::Visitor);
            assert!(message.contains("view-only mode"));
        }
        other => panic!("expected WriteDenied, got {other:?}"),
    }

    let voxel_err = visitor
        .set_voxel([0, 0, 0], [1, 1, 1], 2, 100, NOW)
        .unwrap_err();
    assert!(matches!(
        voxel_err,
        WorldError::WriteDenied {
            role: Role::Visitor,
            ..
        }
    ));

    // Confirm local doc was NOT mutated.
    assert!(visitor.doc.get_tree("scene").nodes().is_empty());
    assert!(visitor.doc.get_map("terrain").is_empty());
}

#[test]
fn role_display_labels_are_plain_language() {
    assert_eq!(Role::Owner.display_label(), "Host");
    assert_eq!(Role::Builder.display_label(), "Builder");
    assert_eq!(Role::Visitor.display_label(), "Visitor");
}

#[test]
fn capability_token_validation_and_replay_protection() {
    let host_sk = SecretKey::generate();
    let other_host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();
    let bystander_sk = SecretKey::generate();

    let token = CapabilityToken::issue(&host_sk, builder_sk.public(), Role::Builder, 2, NOW + 600);

    // Valid token passes
    assert!(token
        .verify(&host_sk.public(), &builder_sk.public(), 2, NOW)
        .is_ok());

    // Wrong issuer fails
    assert!(matches!(
        token.verify(&other_host_sk.public(), &builder_sk.public(), 2, NOW),
        Err(TokenError::WrongIssuer { .. })
    ));

    // Wrong grantee fails
    assert!(matches!(
        token.verify(&host_sk.public(), &bystander_sk.public(), 2, NOW),
        Err(TokenError::WrongGrantee { .. })
    ));

    // Stale / revoked epoch fails (replay protection)
    assert!(matches!(
        token.verify(&host_sk.public(), &builder_sk.public(), 3, NOW),
        Err(TokenError::RevokedEpoch {
            token_epoch: 2,
            min_epoch: 3
        })
    ));

    // Expired token fails
    assert!(matches!(
        token.verify(&host_sk.public(), &builder_sk.public(), 2, NOW + 601),
        Err(TokenError::Expired { .. })
    ));

    // Visitor role token is not writable
    let visitor_tok =
        CapabilityToken::issue(&host_sk, builder_sk.public(), Role::Visitor, 2, NOW + 600);
    assert!(matches!(
        visitor_tok.verify(&host_sk.public(), &builder_sk.public(), 2, NOW),
        Err(TokenError::InsufficientRole {
            role: Role::Visitor
        })
    ));
}

#[test]
fn promoted_builder_edits_merge_cleanly_across_peers() {
    let host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();
    let observer_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    let mut builder = AuthorizedWorldCrdt::new_joiner(builder_sk, host.host_id()).unwrap();
    let mut observer = AuthorizedWorldCrdt::new_joiner(observer_sk, host.host_id()).unwrap();

    // Sync initial host snapshot to builder and observer.
    let init_snap = host.export_authoritative_snapshot().unwrap();
    verify_and_import_envelope(&mut builder, &init_snap, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &init_snap, NOW).unwrap();

    // Host promotes builder.
    let (token, acl_env) = host
        .promote_to_builder(builder.local_id(), 3600, NOW)
        .unwrap();
    verify_and_import_envelope(&mut builder, &acl_env, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &acl_env, NOW).unwrap();
    builder.install_capability_token(token, NOW).unwrap();
    assert_eq!(builder.local_role_at(NOW), Role::Builder);

    // Builder performs spawn_object, set_position, and set_voxel.
    let (node_id, spawn_env) = builder
        .spawn_object(
            None,
            "blake3:house_mesh",
            [1.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            NOW,
        )
        .unwrap();
    let move_env = builder
        .set_position(node_id, [2.0, 64.0, 3.0], NOW)
        .unwrap();
    let voxel_env = builder
        .set_voxel([0, 1, 0], [3, 4, 5], 7, 512, NOW)
        .unwrap();

    // Both host and observer verify and import all three diffs cleanly.
    for env in [&spawn_env, &move_env, &voxel_env] {
        assert!(matches!(
            verify_and_import_envelope(&mut host, env, NOW),
            Ok(ImportOutcome::Imported { .. })
        ));
        assert!(matches!(
            verify_and_import_envelope(&mut observer, env, NOW),
            Ok(ImportOutcome::Imported { .. })
        ));
    }

    assert_eq!(host.doc.get_tree("scene").nodes().len(), 1);
    assert_eq!(observer.doc.get_tree("scene").nodes().len(), 1);
    assert_eq!(
        host.doc.get_map("terrain").get_deep_value(),
        observer.doc.get_map("terrain").get_deep_value()
    );
}

#[test]
fn forged_peer_id_diff_is_rejected_before_import() {
    let host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    let (token, _acl_env) = host
        .promote_to_builder(builder_sk.public(), 3600, NOW)
        .unwrap();

    // Malicious builder creates a LoroDoc impersonating the Host's peer ID!
    let forged_doc = LoroDoc::new();
    forged_doc
        .set_peer_id(peer_id_for_endpoint(&host.host_id()))
        .unwrap();
    let before = forged_doc.oplog_vv();
    let tree = forged_doc.get_tree("scene");
    let _ = tree.create(None).unwrap();
    forged_doc.commit();
    let forged_diff = forged_doc.export(ExportMode::updates(&before)).unwrap();

    let env = SignedDiffEnvelope::sign(
        &builder_sk,
        DiffKind::IncrementalDiff,
        token.acl_epoch,
        Some(token),
        forged_diff,
    );

    let err = verify_and_import_envelope(&mut host, &env, NOW).unwrap_err();
    assert!(matches!(err.reason, ModerationReason::ForgedPeerId { .. }));
    assert!(host.doc.get_tree("scene").nodes().is_empty());
}

#[test]
fn builder_attempting_to_mutate_acl_map_is_rejected_before_import() {
    let host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();
    let accomplice_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    let mut builder = AuthorizedWorldCrdt::new_joiner(builder_sk.clone(), host.host_id()).unwrap();

    let init_snap = host.export_authoritative_snapshot().unwrap();
    verify_and_import_envelope(&mut builder, &init_snap, NOW).unwrap();
    let (token, acl_env) = host
        .promote_to_builder(builder.local_id(), 3600, NOW)
        .unwrap();
    verify_and_import_envelope(&mut builder, &acl_env, NOW).unwrap();

    // Builder directly tampers with the `acl` map inside its LoroDoc (using its own valid peer ID).
    let before = builder.doc.oplog_vv();
    let acl_map = builder.doc.get_map("acl");
    let roles_map = acl_map.ensure_mergeable_map("roles").unwrap();
    roles_map
        .insert(&accomplice_sk.public().to_string(), "Builder")
        .unwrap();
    builder.doc.commit();
    let malicious_diff = builder.doc.export(ExportMode::updates(&before)).unwrap();

    let env = SignedDiffEnvelope::sign(
        &builder_sk,
        DiffKind::IncrementalDiff,
        token.acl_epoch,
        Some(token),
        malicious_diff,
    );

    let err = verify_and_import_envelope(&mut host, &env, NOW).unwrap_err();
    assert_eq!(err.reason, ModerationReason::UnauthorizedAclMutation);
    // Accomplice remains Visitor on host.
    assert_eq!(
        host.acl_state().role_of(&accomplice_sk.public()),
        Role::Visitor
    );
}

#[test]
fn non_host_cannot_send_authoritative_snapshot_or_acl_update() {
    let host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    let (token, _) = host
        .promote_to_builder(builder_sk.public(), 3600, NOW)
        .unwrap();

    let fake_doc = LoroDoc::new();
    fake_doc
        .set_peer_id(peer_id_for_endpoint(&builder_sk.public()))
        .unwrap();
    let snap = fake_doc.export(ExportMode::Snapshot).unwrap();

    // Attempt AuthoritativeSnapshot as non-host
    let fake_snap_env = SignedDiffEnvelope::sign(
        &builder_sk,
        DiffKind::AuthoritativeSnapshot,
        token.acl_epoch,
        Some(token.clone()),
        snap.clone(),
    );
    let err = verify_and_import_envelope(&mut host, &fake_snap_env, NOW).unwrap_err();
    assert_eq!(
        err.reason,
        ModerationReason::HostOnlyOperation {
            kind: DiffKind::AuthoritativeSnapshot
        }
    );

    // Attempt sneaking a Snapshot inside IncrementalDiff
    let sneaky_env = SignedDiffEnvelope::sign(
        &builder_sk,
        DiffKind::IncrementalDiff,
        token.acl_epoch,
        Some(token),
        snap,
    );
    let err2 = verify_and_import_envelope(&mut host, &sneaky_env, NOW).unwrap_err();
    assert_eq!(
        err2.reason,
        ModerationReason::UnauthorizedSnapshotFromNonHost
    );
}

#[test]
fn revoke_builder_and_restore_checkpoint_blocks_griefer_and_rolls_back_world() {
    let host_sk = SecretKey::generate();
    let griefer_sk = SecretKey::generate();
    let observer_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    let mut griefer = AuthorizedWorldCrdt::new_joiner(griefer_sk.clone(), host.host_id()).unwrap();
    let mut observer = AuthorizedWorldCrdt::new_joiner(observer_sk, host.host_id()).unwrap();

    // Host builds initial monument and saves a named checkpoint.
    let (_monument_id, monument_env) = host
        .spawn_object(
            None,
            "blake3:host_monument",
            [0.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 2.0, 2.0],
            NOW,
        )
        .unwrap();
    let init_snap = host.export_authoritative_snapshot().unwrap();
    verify_and_import_envelope(&mut griefer, &init_snap, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &init_snap, NOW).unwrap();
    let _ = monument_env;

    let cp_meta = host.save_checkpoint("before_grief", NOW).unwrap();
    assert_eq!(cp_meta.name, "before_grief");

    // Host promotes griefer to Builder.
    let (griefer_token, promote_env) = host
        .promote_to_builder(griefer.local_id(), 3600, NOW)
        .unwrap();
    verify_and_import_envelope(&mut griefer, &promote_env, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &promote_env, NOW).unwrap();
    griefer
        .install_capability_token(griefer_token.clone(), NOW)
        .unwrap();

    // Griefer places unwanted junk object and sculpts terrain.
    let (_junk_id, junk_env) = griefer
        .spawn_object(
            None,
            "blake3:junk_block",
            [10.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            NOW,
        )
        .unwrap();
    verify_and_import_envelope(&mut host, &junk_env, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &junk_env, NOW).unwrap();
    assert_eq!(host.doc.get_tree("scene").nodes().len(), 2);
    assert_eq!(observer.doc.get_tree("scene").nodes().len(), 2);

    // Host revokes griefer -> acl_epoch increments from 1 to 2.
    let revoke_env = host.revoke_builder(griefer.local_id()).unwrap();
    assert_eq!(host.acl_epoch(), 2);
    verify_and_import_envelope(&mut observer, &revoke_env, NOW).unwrap();
    assert_eq!(observer.acl_epoch(), 2);

    // Host restores named checkpoint "before_grief".
    let restore_env = host.restore_checkpoint("before_grief").unwrap();
    assert_eq!(host.doc.get_tree("scene").nodes().len(), 1);
    // Revoked griefer MUST remain Visitor and acl_epoch MUST remain 2 after restore!
    assert_eq!(host.acl_epoch(), 2);
    assert_eq!(host.acl_state().role_of(&griefer.local_id()), Role::Visitor);

    // Observer applies host-signed CheckpointRestore.
    let outcome = verify_and_import_envelope(&mut observer, &restore_env, NOW).unwrap();
    assert!(matches!(outcome, ImportOutcome::RestoredCheckpoint { .. }));
    assert_eq!(observer.doc.get_tree("scene").nodes().len(), 1);
    assert_eq!(observer.acl_epoch(), 2);
    assert_eq!(
        observer.acl_state().role_of(&griefer.local_id()),
        Role::Visitor
    );

    // Griefer tries to replay old token (epoch 1) to place another block -> dropped by host & observer!
    let (_more_junk, replayed_env) = griefer
        .spawn_object(
            None,
            "blake3:more_junk",
            [20.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            NOW,
        )
        .unwrap();
    let host_err = verify_and_import_envelope(&mut host, &replayed_env, NOW).unwrap_err();
    let obs_err = verify_and_import_envelope(&mut observer, &replayed_env, NOW).unwrap_err();
    assert!(matches!(
        host_err.reason,
        ModerationReason::StaleAclEpoch { .. }
    ));
    assert!(matches!(
        obs_err.reason,
        ModerationReason::StaleAclEpoch { .. }
    ));
    assert_eq!(host.doc.get_tree("scene").nodes().len(), 1);
    assert_eq!(observer.doc.get_tree("scene").nodes().len(), 1);

    // Also verify tampered envelope signature is dropped.
    let mut tampered = replayed_env.clone();
    tampered.acl_epoch = 2; // changing epoch without re-signing breaks signature
    let sig_err = verify_and_import_envelope(&mut host, &tampered, NOW).unwrap_err();
    assert_eq!(sig_err.reason, ModerationReason::InvalidEnvelopeSignature);

    // Verify world seed survived checkpoint restore.
    let world_map = observer.doc.get_map("world").get_deep_value();
    if let LoroValue::Map(m) = world_map {
        assert_eq!(m.get("seed"), Some(&LoroValue::I64(42)));
    } else {
        panic!("expected world map");
    }
}

#[test]
fn avatar_codecs_roundtrip_without_capability_overhead() {
    let pkt = AvatarPacket {
        pos: [1.5, 50.0, -2.25],
        rot: [0.0, 0.707, 0.0, 0.707],
        tick: 120,
    };
    let bytes = pkt.to_bytes();
    assert_eq!(bytes.len(), 32);
    assert_eq!(AvatarPacket::from_bytes(&bytes), Some(pkt));

    let sk = SecretKey::generate();
    let frame = AvatarFrame {
        origin: sk.public(),
        pos: [3.0, 4.0, 5.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        tick: 99,
    };
    let encoded = frame.encode();
    assert_eq!(encoded.len(), 65); // 1 tag byte + 64B payload
    assert_eq!(AvatarFrame::decode(&encoded[1..]), Some(frame));
}
