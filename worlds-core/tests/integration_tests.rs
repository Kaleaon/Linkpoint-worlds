use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use loro::{ExportMode, LoroDoc, TreeID};
use tokio::sync::{mpsc, Mutex};

use worlds_core::acl::permissions::Role;
use worlds_core::backup::{
    encrypt_with_passkey_prf, export_recovery_phrase, export_vault_with_passphrase_params,
    Argon2idParams, PlayerAssetState,
};
use worlds_core::identity::{KeychainStore, MemoryKeychain, FEDERATED_KEYCHAIN_NAMESPACE};
use worlds_core::protocol::{AvatarFrame, AvatarPacket, SignedDiffEnvelope};
use worlds_core::session::{LocalSimulatedTransport, OnboardingPhase, WorldClient};
use worlds_core::signed_invite::{
    parse_join_input_at, InviteError, InviteRecoveryAction, JoinInput, SessionMode,
    DEFAULT_HTTPS_FALLBACK_BASE, RAW_TICKET_PREFIX,
};
use worlds_core::{
    run_planet_swarm, run_session, BuildIntent, BuildUndoController, ClientBuildSession,
    DatagramChannel, DelegationScope, DelegationToken, DiffVerifier, HostAuthority,
    IdentityKeypair, InMemorySwarmHub, IntentResult, ParcelBounds, ParcelRule, PeerRole,
    PermissionFlags, RejectionReason, SceneNodeId, SignedIntentEnvelope, SpawnObjectParams,
    TerrainEditPolicy, VisitorRules, WorldCrdt, WorldPolicy, MSG_CRDT_DIFF, PERM_COPY,
    PERM_DEFAULT_FULL, PERM_LOCKED, PERM_MODIFY, PERM_TRANSFER,
};

fn fixed_clock(ms: u64) -> Arc<dyn Fn() -> u64 + Send + Sync> {
    Arc::new(move || ms)
}

/// Acceptance Criterion 1:
/// A visitor without build rights sends a forged `MSG_CRDT_DIFF` to `run_planet_swarm`
/// or `run_session`, and every honest peer drops it without mutating `WorldCrdt`.
#[tokio::test]
async fn forged_and_unsigned_diffs_dropped_in_swarm_and_session() {
    let host_kp = IdentityKeypair::from_seed([1u8; 32]);
    let peer1_kp = IdentityKeypair::from_seed([2u8; 32]);
    let peer2_kp = IdentityKeypair::from_seed([3u8; 32]);
    let attacker_kp = IdentityKeypair::from_seed([99u8; 32]);
    let host_did = host_kp.did().to_string();

    // --- Part A: run_planet_swarm ---
    let authority = Arc::new(Mutex::new(
        HostAuthority::new(host_kp.clone(), 42, 64.0, WorldPolicy::default()).unwrap(),
    ));
    let hub = InMemorySwarmHub::new(64);

    let (host_tx, host_rx) = hub.subscribe();
    let (p1_tx, p1_rx) = hub.subscribe();
    let (p2_tx, p2_rx) = hub.subscribe();

    let (h_shut_tx, h_shut_rx) = mpsc::channel(1);
    let (p1_shut_tx, p1_shut_rx) = mpsc::channel(1);
    let (p2_shut_tx, p2_shut_rx) = mpsc::channel(1);

    let p1_doc = Arc::new(LoroDoc::new());
    let p2_doc = Arc::new(LoroDoc::new());
    let host_doc = Arc::new(LoroDoc::new());

    let host_task = tokio::spawn(run_planet_swarm(
        host_kp.public_key_bytes(),
        PeerRole::Host {
            authority: Arc::clone(&authority),
        },
        host_doc,
        host_tx,
        host_rx,
        h_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    let p1_task = tokio::spawn(run_planet_swarm(
        peer1_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&p1_doc),
        p1_tx,
        p1_rx,
        p1_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    let p2_task = tokio::spawn(run_planet_swarm(
        peer2_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&p2_doc),
        p2_tx,
        p2_rx,
        p2_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Attacker crafts a malicious Loro diff that spawns a griefing object.
    let evil_crdt = WorldCrdt::new_hosted(42, 64.0, &host_did).unwrap();
    evil_crdt
        .spawn_object_with_meta(
            SpawnObjectParams {
                parent: None,
                asset_hash: "blake3:grief_bomb",
                pos: [999.0, 999.0, 999.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                scale: [10.0, 10.0, 10.0],
                creator_did: attacker_kp.did_str(),
                owner_did: attacker_kp.did_str(),
                group_id: None,
                permissions: PermissionFlags::new(PERM_DEFAULT_FULL),
            },
            None,
        )
        .unwrap();
    let raw_evil_diff = evil_crdt.doc.export(ExportMode::Snapshot).unwrap();

    // 1) Unsigned raw MSG_CRDT_DIFF
    let mut raw_frame = vec![MSG_CRDT_DIFF];
    raw_frame.extend_from_slice(&raw_evil_diff);
    hub.broadcast(attacker_kp.public_key_bytes(), Bytes::from(raw_frame));

    // 2) Self-signed SignedDiffEnvelope by attacker (not host)
    let forged_env =
        SignedDiffEnvelope::sign_as_host(&attacker_kp, 99, true, raw_evil_diff.clone()).unwrap();
    hub.broadcast(
        attacker_kp.public_key_bytes(),
        Bytes::from(forged_env.to_framed_bytes().unwrap()),
    );

    // 3) Forged envelope claiming host_did but signed with attacker key
    let mut spoofed_env = forged_env;
    spoofed_env.host_did = host_did.clone();
    spoofed_env.signer_did = host_did.clone();
    hub.broadcast(
        attacker_kp.public_key_bytes(),
        Bytes::from(spoofed_env.to_framed_bytes().unwrap()),
    );

    tokio::time::sleep(Duration::from_millis(80)).await;

    let _ = h_shut_tx.send(()).await;
    let _ = p1_shut_tx.send(()).await;
    let _ = p2_shut_tx.send(()).await;

    let h_stats = host_task.await.unwrap();
    let p1_stats = p1_task.await.unwrap();
    let p2_stats = p2_task.await.unwrap();

    assert_eq!(h_stats.forged_diffs_dropped, 3);
    assert_eq!(p1_stats.forged_diffs_dropped, 3);
    assert_eq!(p2_stats.forged_diffs_dropped, 3);
    assert!(p1_stats.verified_diffs_imported >= 1);
    assert!(p2_stats.verified_diffs_imported >= 1);

    // Verify no griefing object entered any honest peer's WorldCrdt.
    assert!(p1_doc.get_tree("scene").nodes().is_empty());
    assert!(p2_doc.get_tree("scene").nodes().is_empty());
    assert!(authority.lock().await.crdt.list_objects().is_empty());

    // --- Part B: run_session (1-to-1 P2P) ---
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_stream);
    let (server_r, server_w) = tokio::io::split(server_stream);
    let (dg_client, dg_server) = DatagramChannel::pair();

    let (client_out_tx, client_out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (_server_out_tx, server_out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (_av_c_tx, av_c_rx) = mpsc::unbounded_channel::<AvatarPacket>();
    let (_av_s_tx, av_s_rx) = mpsc::unbounded_channel::<AvatarPacket>();
    let (sh_shut_tx, sh_shut_rx) = mpsc::channel(1);
    let (sg_shut_tx, sg_shut_rx) = mpsc::channel(1);

    let session_guest_doc = Arc::new(LoroDoc::new());
    let session_host_doc = Arc::new(LoroDoc::new());

    let s_host = tokio::spawn(run_session(
        PeerRole::Host {
            authority: Arc::clone(&authority),
        },
        session_host_doc,
        server_w,
        server_r,
        server_out_rx,
        dg_server,
        av_s_rx,
        sh_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    let s_guest = tokio::spawn(run_session(
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&session_guest_doc),
        client_w,
        client_r,
        client_out_rx,
        dg_client,
        av_c_rx,
        sg_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    // Guest tries to inject a forged raw MSG_CRDT_DIFF into host over run_session.
    let mut raw_frame2 = vec![MSG_CRDT_DIFF];
    raw_frame2.extend_from_slice(&raw_evil_diff);
    client_out_tx.send(raw_frame2).unwrap();

    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = sh_shut_tx.send(()).await;
    let _ = sg_shut_tx.send(()).await;

    let sh_stats = s_host.await.unwrap();
    let sg_stats = s_guest.await.unwrap();

    assert_eq!(sh_stats.forged_diffs_dropped, 1);
    assert_eq!(sg_stats.verified_diffs_imported, 1);
    assert!(session_guest_doc.get_tree("scene").nodes().is_empty());
    assert!(authority.lock().await.crdt.list_objects().is_empty());
}

/// Acceptance Criterion 2:
/// A friend with `modify` access spawns, moves, and reparents an object, and all
/// connected peers converge to the host-signed state with accurate `owner_did` metadata.
#[tokio::test]
async fn builder_spawns_moves_and_reparents_object_with_convergence() {
    let host_kp = IdentityKeypair::from_seed([10u8; 32]);
    let friend_kp = IdentityKeypair::from_seed([11u8; 32]);
    let observer_kp = IdentityKeypair::from_seed([12u8; 32]);
    let host_did = host_kp.did().to_string();

    let mut policy = WorldPolicy::default();
    policy
        .roles
        .insert(friend_kp.did().to_string(), Role::Builder);

    let authority = Arc::new(Mutex::new(
        HostAuthority::new(host_kp.clone(), 77, 64.0, policy).unwrap(),
    ));
    let hub = InMemorySwarmHub::new(128);

    let (h_tx, h_rx) = hub.subscribe();
    let (f_tx, f_rx) = hub.subscribe();
    let (o_tx, o_rx) = hub.subscribe();
    let (h_shut_tx, h_shut_rx) = mpsc::channel(1);
    let (f_shut_tx, f_shut_rx) = mpsc::channel(1);
    let (o_shut_tx, o_shut_rx) = mpsc::channel(1);

    let (res_tx, mut res_rx) = mpsc::unbounded_channel::<IntentResult>();

    let friend_doc = Arc::new(LoroDoc::new());
    let observer_doc = Arc::new(LoroDoc::new());

    let host_task = tokio::spawn(run_planet_swarm(
        host_kp.public_key_bytes(),
        PeerRole::Host {
            authority: Arc::clone(&authority),
        },
        Arc::new(LoroDoc::new()),
        h_tx,
        h_rx,
        h_shut_rx,
        None,
        None,
        fixed_clock(2_000),
    ));

    let friend_task = tokio::spawn(run_planet_swarm(
        friend_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&friend_doc),
        f_tx.clone(),
        f_rx,
        f_shut_rx,
        Some(res_tx),
        None,
        fixed_clock(2_000),
    ));

    let observer_task = tokio::spawn(run_planet_swarm(
        observer_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&observer_doc),
        o_tx,
        o_rx,
        o_shut_rx,
        None,
        None,
        fixed_clock(2_000),
    ));

    tokio::time::sleep(Duration::from_millis(50)).await;

    // 1. Friend spawns a parent plaza platform.
    let spawn_parent = SignedIntentEnvelope::sign(
        &friend_kp,
        1,
        &host_did,
        2_001,
        BuildIntent::SpawnObject {
            parent: None,
            asset_hash: "blake3:plaza_base".to_string(),
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [4.0, 1.0, 4.0],
            group_id: None,
            permissions: PERM_COPY | PERM_MODIFY | PERM_TRANSFER,
        },
    )
    .unwrap();
    hub.broadcast(
        friend_kp.public_key_bytes(),
        Bytes::from(spawn_parent.to_framed_bytes().unwrap()),
    );

    let parent_id = match tokio::time::timeout(Duration::from_secs(2), res_rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        IntentResult::Accepted {
            intent_id: 1,
            created_node: Some(id),
            ..
        } => id,
        other => panic!("expected accepted spawn with created_node, got {other:?}"),
    };

    // 2. Friend spawns a lantern prop at root.
    let spawn_prop = SignedIntentEnvelope::sign(
        &friend_kp,
        2,
        &host_did,
        2_002,
        BuildIntent::SpawnObject {
            parent: None,
            asset_hash: "blake3:lantern".to_string(),
            pos: [1.0, 65.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            group_id: None,
            permissions: PERM_DEFAULT_FULL,
        },
    )
    .unwrap();
    hub.broadcast(
        friend_kp.public_key_bytes(),
        Bytes::from(spawn_prop.to_framed_bytes().unwrap()),
    );

    let prop_id = match tokio::time::timeout(Duration::from_secs(2), res_rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        IntentResult::Accepted {
            intent_id: 2,
            created_node: Some(id),
            ..
        } => id,
        other => panic!("expected accepted spawn with created_node, got {other:?}"),
    };

    // 3. Friend moves and reparents the lantern under the plaza platform.
    let move_prop = SignedIntentEnvelope::sign(
        &friend_kp,
        3,
        &host_did,
        2_003,
        BuildIntent::MoveObject {
            node: prop_id,
            pos: [2.5, 65.5, -1.0],
        },
    )
    .unwrap();
    hub.broadcast(
        friend_kp.public_key_bytes(),
        Bytes::from(move_prop.to_framed_bytes().unwrap()),
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), res_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        IntentResult::Accepted { intent_id: 3, .. }
    ));

    let reparent_prop = SignedIntentEnvelope::sign(
        &friend_kp,
        4,
        &host_did,
        2_004,
        BuildIntent::ReparentObject {
            node: prop_id,
            new_parent: Some(parent_id),
        },
    )
    .unwrap();
    hub.broadcast(
        friend_kp.public_key_bytes(),
        Bytes::from(reparent_prop.to_framed_bytes().unwrap()),
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), res_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        IntentResult::Accepted { intent_id: 4, .. }
    ));

    tokio::time::sleep(Duration::from_millis(80)).await;

    let _ = h_shut_tx.send(()).await;
    let _ = f_shut_tx.send(()).await;
    let _ = o_shut_tx.send(()).await;
    let _ = host_task.await.unwrap();
    let _ = friend_task.await.unwrap();
    let _ = observer_task.await.unwrap();

    // Check convergence across host, friend, and observer!
    let host_crdt = &authority.lock().await.crdt;
    let friend_crdt = WorldCrdt {
        doc: (*friend_doc).clone(),
    };
    let observer_crdt = WorldCrdt {
        doc: (*observer_doc).clone(),
    };

    for crdt in [host_crdt, &friend_crdt, &observer_crdt] {
        let obj = crdt
            .get_object(TreeID::from(prop_id))
            .expect("lantern exists");
        assert_eq!(obj.asset_hash, "blake3:lantern");
        assert_eq!(obj.creator_did, friend_kp.did());
        assert_eq!(obj.owner_did, friend_kp.did());
        assert_eq!(obj.pos, [2.5, 65.5, -1.0]);
        assert_eq!(obj.rot, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(obj.scale, [1.0, 1.0, 1.0]);
        assert_eq!(obj.parent, Some(parent_id));
    }
}

/// Acceptance Criterion 3:
/// A visitor cannot move a locked object or sculpt voxels inside a host-only terrain parcel,
/// receives a clear rejection reason, and optimistic local previews roll back cleanly on
/// rejection or timeout.
#[test]
fn visitor_blocked_from_locked_object_and_host_only_parcel_with_preview_rollback() {
    let host_kp = IdentityKeypair::from_seed([20u8; 32]);
    let visitor_kp = IdentityKeypair::from_seed([21u8; 32]);
    let group_builder_kp = IdentityKeypair::from_seed([22u8; 32]);
    let host_did = host_kp.did().to_string();

    let mut policy = WorldPolicy {
        // Even if visitors could modify others' unlocked objects, LOCKED must still block them.
        visitor_rules: VisitorRules {
            can_spawn: false,
            can_modify_own: false,
            can_modify_others: true,
            can_sculpt_terrain: true,
        },
        ..WorldPolicy::default()
    };
    policy
        .groups
        .entry("sculptors".to_string())
        .or_default()
        .insert(group_builder_kp.did().to_string());
    policy.parcel_rules.push(ParcelRule {
        parcel_id: "sanctuary".to_string(),
        bounds: ParcelBounds::ChunkBox {
            min: [0, 0, 0],
            max: [2, 2, 2],
        },
        policy: TerrainEditPolicy::HostOnly,
    });
    policy.parcel_rules.push(ParcelRule {
        parcel_id: "sculptor_plaza".to_string(),
        bounds: ParcelBounds::SingleChunk([5, 0, 5]),
        policy: TerrainEditPolicy::Group("sculptors".to_string()),
    });

    let mut host = HostAuthority::new(host_kp.clone(), 123, 64.0, policy).unwrap();

    // Host spawns a locked monument.
    let locked_node = host
        .crdt
        .spawn_object_with_meta(
            SpawnObjectParams {
                parent: None,
                asset_hash: "blake3:monument",
                pos: [10.0, 64.0, 10.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                creator_did: &host_did,
                owner_did: &host_did,
                group_id: None,
                permissions: PermissionFlags::new(PERM_COPY | PERM_MODIFY | PERM_LOCKED),
            },
            None,
        )
        .unwrap();
    let locked_id = SceneNodeId::from(locked_node);

    // Sync initial snapshot to visitor's ClientBuildSession.
    let snap = host.export_signed_snapshot().unwrap();
    let snap_bytes = bincode::serialize(&snap).unwrap();
    let mut visitor = ClientBuildSession::new(visitor_kp.clone(), &host_did);
    visitor.apply_verified_diff(&snap_bytes, 1_000).unwrap();

    // 1. Visitor optimistically drags the locked monument.
    visitor.begin_gesture().unwrap();
    visitor
        .preview_move_object(locked_id, [99.0, 64.0, 99.0])
        .unwrap();
    assert_eq!(
        visitor.preview.get_object(locked_node).unwrap().pos,
        [99.0, 64.0, 99.0]
    );
    let move_intent = visitor.end_gesture(1_010).unwrap().unwrap();

    let (res, diff) = host.process_intent(&move_intent);
    assert!(diff.is_none());
    assert!(matches!(
        res,
        IntentResult::Rejected {
            reason: RejectionReason::ObjectLocked(id),
            ..
        } if id == locked_id
    ));

    // Visitor handles rejection -> optimistic preview rolls back cleanly!
    visitor.handle_intent_result(&res).unwrap();
    assert_eq!(
        visitor.preview.get_object(locked_node).unwrap().pos,
        [10.0, 64.0, 10.0]
    );
    assert_eq!(
        host.crdt.get_object(locked_node).unwrap().pos,
        [10.0, 64.0, 10.0]
    );

    // 2. Visitor tries to sculpt voxels inside host-only parcel [1, 1, 1].
    visitor.begin_gesture().unwrap();
    visitor
        .preview_set_voxel([1, 1, 1], [3, 4, 5], 7, 255)
        .unwrap();
    assert_eq!(
        visitor.preview.get_voxel([1, 1, 1], [3, 4, 5]),
        Some((7, 255))
    );
    let sculpt_intent = visitor.end_gesture(1_020).unwrap().unwrap();

    let (res2, diff2) = host.process_intent(&sculpt_intent);
    assert!(diff2.is_none());
    assert!(matches!(
        res2,
        IntentResult::Rejected {
            reason: RejectionReason::TerrainRestricted(ref msg),
            ..
        } if msg.contains("sanctuary")
    ));

    visitor.handle_intent_result(&res2).unwrap();
    assert_eq!(visitor.preview.get_voxel([1, 1, 1], [3, 4, 5]), None);
    assert_eq!(host.crdt.get_voxel([1, 1, 1], [3, 4, 5]), None);

    // 3. Timeout rollback: visitor makes an optimistic edit that never gets a host reply.
    visitor.begin_gesture().unwrap();
    visitor
        .preview_set_voxel([9, 9, 9], [1, 1, 1], 3, 100)
        .unwrap();
    let _dropped_intent = visitor.end_gesture(2_000).unwrap().unwrap();
    assert_eq!(
        visitor.preview.get_voxel([9, 9, 9], [1, 1, 1]),
        Some((3, 100))
    );
    assert_eq!(visitor.pending_count(), 1);

    let expired = visitor.expire_pending_intents(7_500, 5_000).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(visitor.pending_count(), 0);
    assert_eq!(visitor.preview.get_voxel([9, 9, 9], [1, 1, 1]), None);

    // 4. Group parcel check: sculptor group member succeeds in [5, 0, 5], visitor is denied.
    let group_voxel_intent = SignedIntentEnvelope::sign(
        &group_builder_kp,
        1,
        &host_did,
        3_000,
        BuildIntent::SetVoxel(worlds_core::VoxelEdit {
            chunk: [5, 0, 5],
            local: [2, 2, 2],
            material: 4,
            density: 200,
        }),
    )
    .unwrap();
    let (g_res, g_diff) = host.process_intent(&group_voxel_intent);
    assert!(matches!(g_res, IntentResult::Accepted { .. }));
    assert!(g_diff.is_some());
    assert_eq!(host.crdt.get_voxel([5, 0, 5], [2, 2, 2]), Some((4, 200)));

    let visitor_group_intent = SignedIntentEnvelope::sign(
        &visitor_kp,
        99,
        &host_did,
        3_001,
        BuildIntent::SetVoxel(worlds_core::VoxelEdit {
            chunk: [5, 0, 5],
            local: [3, 3, 3],
            material: 4,
            density: 200,
        }),
    )
    .unwrap();
    let (v_res, v_diff) = host.process_intent(&visitor_group_intent);
    assert!(v_diff.is_none());
    assert!(matches!(
        v_res,
        IntentResult::Rejected {
            reason: RejectionReason::TerrainRestricted(ref msg),
            ..
        } if msg.contains("sculptor_plaza")
    ));
}

/// Acceptance Criterion 4:
/// A builder performs a multi-tick drag or multi-voxel brush stroke and invokes undo once,
/// reverting the entire gesture while keeping edits from other peers intact.
#[test]
fn single_action_undo_reverts_grouped_drag_and_voxel_stroke_preserving_other_peers() {
    let host_kp = IdentityKeypair::from_seed([30u8; 32]);
    let alice_kp = IdentityKeypair::from_seed([31u8; 32]);
    let bob_kp = IdentityKeypair::from_seed([32u8; 32]);
    let host_did = host_kp.did().to_string();

    let mut policy = WorldPolicy::default();
    policy
        .roles
        .insert(alice_kp.did().to_string(), Role::Builder);
    policy.roles.insert(bob_kp.did().to_string(), Role::Builder);

    let mut host = HostAuthority::new(host_kp.clone(), 55, 64.0, policy).unwrap();

    // --- Part A: Host local UndoManager excludes remote peer edits ---
    let mut host_undo = BuildUndoController::new(&host.crdt);
    let house_node = host
        .crdt
        .spawn_object_with_meta(
            SpawnObjectParams {
                parent: None,
                asset_hash: "blake3:house",
                pos: [0.0, 64.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                creator_did: &host_did,
                owner_did: &host_did,
                group_id: None,
                permissions: PermissionFlags::new(PERM_DEFAULT_FULL),
            },
            None,
        )
        .unwrap();

    // Host performs a 5-tick drag grouped as one undoable gesture.
    host_undo.begin_gesture().unwrap();
    for step in 1..=5 {
        host.crdt
            .set_position_with_origin(house_node, [step as f32, 64.0, 0.0], None)
            .unwrap();
    }
    host_undo.end_gesture().unwrap();
    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [5.0, 64.0, 0.0]
    );

    // Meanwhile, Bob spawns a tree via signed intent (committed with `remote:` origin).
    let bob_spawn = SignedIntentEnvelope::sign(
        &bob_kp,
        1,
        &host_did,
        1_000,
        BuildIntent::SpawnObject {
            parent: None,
            asset_hash: "blake3:pine_tree".to_string(),
            pos: [20.0, 64.0, 20.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            group_id: None,
            permissions: PERM_DEFAULT_FULL,
        },
    )
    .unwrap();
    let (bob_res, _) = host.process_intent(&bob_spawn);
    let bob_tree_id = match bob_res {
        IntentResult::Accepted {
            created_node: Some(id),
            ..
        } => id,
        other => panic!("expected bob spawn accepted, got {other:?}"),
    };

    // Host hits undo ONCE -> entire 5-tick drag reverts to [0, 64, 0], Bob's tree remains!
    assert!(host_undo.undo().unwrap());
    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [0.0, 64.0, 0.0]
    );
    assert!(host.crdt.get_object(TreeID::from(bob_tree_id)).is_some());

    // Host hits redo ONCE -> restores [5, 64, 0].
    assert!(host_undo.redo().unwrap());
    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [5.0, 64.0, 0.0]
    );

    // --- Part B: Non-host builder (Alice) multi-tick drag + multi-voxel brush stroke + signed inverse undo ---
    let mut alice = ClientBuildSession::new(alice_kp.clone(), &host_did);
    let snap = host.export_signed_snapshot().unwrap();
    alice
        .apply_verified_diff(&bincode::serialize(&snap).unwrap(), 2_000)
        .unwrap();

    let house_id = SceneNodeId::from(house_node);

    // Gesture 1: Alice drags the house across 4 ticks from [5, 64, 0] to [9, 64, 0].
    alice.begin_gesture().unwrap();
    for x in 6..=9 {
        alice
            .preview_move_object(house_id, [x as f32, 64.0, 0.0])
            .unwrap();
    }
    let drag_intent = alice.end_gesture(2_010).unwrap().unwrap();
    let (res_drag, diff_drag) = host.process_intent(&drag_intent);
    assert!(matches!(res_drag, IntentResult::Accepted { .. }));
    alice.handle_intent_result(&res_drag).unwrap();
    alice
        .apply_verified_diff(&bincode::serialize(&diff_drag.unwrap()).unwrap(), 2_011)
        .unwrap();
    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [9.0, 64.0, 0.0]
    );

    // Gesture 2: Alice paints a 6-voxel brush stroke in chunk [0, 0, 0].
    alice.begin_gesture().unwrap();
    for i in 0..6u8 {
        alice
            .preview_set_voxel([0, 0, 0], [i, 0, 0], 12, 250)
            .unwrap();
    }
    let stroke_intent = alice.end_gesture(2_020).unwrap().unwrap();
    let (res_stroke, diff_stroke) = host.process_intent(&stroke_intent);
    assert!(matches!(res_stroke, IntentResult::Accepted { .. }));
    alice.handle_intent_result(&res_stroke).unwrap();
    alice
        .apply_verified_diff(&bincode::serialize(&diff_stroke.unwrap()).unwrap(), 2_021)
        .unwrap();
    for i in 0..6u8 {
        assert_eq!(host.crdt.get_voxel([0, 0, 0], [i, 0, 0]), Some((12, 250)));
    }

    // Concurrently, Bob sculpts a separate voxel in the same chunk [0, 0, 0] at [15, 15, 15].
    let bob_voxel = SignedIntentEnvelope::sign(
        &bob_kp,
        2,
        &host_did,
        2_030,
        BuildIntent::SetVoxel(worlds_core::VoxelEdit {
            chunk: [0, 0, 0],
            local: [15, 15, 15],
            material: 99,
            density: 128,
        }),
    )
    .unwrap();
    let (bob_v_res, bob_v_diff) = host.process_intent(&bob_voxel);
    assert!(matches!(bob_v_res, IntentResult::Accepted { .. }));
    alice
        .apply_verified_diff(&bincode::serialize(&bob_v_diff.unwrap()).unwrap(), 2_031)
        .unwrap();

    // Alice invokes undo ONCE -> reverts all 6 voxels of her brush stroke, keeping Bob's voxel intact!
    let undo_stroke_intent = alice.undo(2_040).unwrap().unwrap();
    let (u1_res, u1_diff) = host.process_intent(&undo_stroke_intent);
    assert!(matches!(u1_res, IntentResult::Accepted { .. }));
    alice
        .apply_verified_diff(&bincode::serialize(&u1_diff.unwrap()).unwrap(), 2_041)
        .unwrap();

    for i in 0..6u8 {
        assert_eq!(host.crdt.get_voxel([0, 0, 0], [i, 0, 0]), Some((0, 0)));
    }
    assert_eq!(
        host.crdt.get_voxel([0, 0, 0], [15, 15, 15]),
        Some((99, 128))
    );
    assert_eq!(
        alice.preview.get_voxel([0, 0, 0], [15, 15, 15]),
        Some((99, 128))
    );

    // Alice invokes undo ONCE more -> reverts entire 4-tick house drag back to [5, 64, 0]!
    let undo_drag_intent = alice.undo(2_050).unwrap().unwrap();
    let (u2_res, u2_diff) = host.process_intent(&undo_drag_intent);
    assert!(matches!(u2_res, IntentResult::Accepted { .. }));
    alice
        .apply_verified_diff(&bincode::serialize(&u2_diff.unwrap()).unwrap(), 2_051)
        .unwrap();

    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [5.0, 64.0, 0.0]
    );
    assert_eq!(
        alice.preview.get_object(house_node).unwrap().pos,
        [5.0, 64.0, 0.0]
    );
    // Bob's edits are still untouched.
    assert!(host.crdt.get_object(TreeID::from(bob_tree_id)).is_some());
    assert_eq!(
        host.crdt.get_voxel([0, 0, 0], [15, 15, 15]),
        Some((99, 128))
    );

    // Alice invokes redo ONCE -> restores house drag to [9, 64, 0].
    let redo_drag_intent = alice.redo(2_060).unwrap().unwrap();
    let (r1_res, r1_diff) = host.process_intent(&redo_drag_intent);
    assert!(matches!(r1_res, IntentResult::Accepted { .. }));
    alice
        .apply_verified_diff(&bincode::serialize(&r1_diff.unwrap()).unwrap(), 2_061)
        .unwrap();
    assert_eq!(
        host.crdt.get_object(house_node).unwrap().pos,
        [9.0, 64.0, 0.0]
    );
}

/// Acceptance Criterion 5:
/// A host invokes object return for a target visitor DID, removing all objects owned by
/// that DID across all connected peers and emitting a verifiable signed return notice.
#[tokio::test]
async fn host_bulk_returns_all_objects_for_target_visitor_across_swarm() {
    let host_kp = IdentityKeypair::from_seed([40u8; 32]);
    let disruptive_kp = IdentityKeypair::from_seed([41u8; 32]);
    let friend_kp = IdentityKeypair::from_seed([42u8; 32]);
    let host_did = host_kp.did().to_string();

    let mut policy = WorldPolicy::default();
    policy
        .roles
        .insert(disruptive_kp.did().to_string(), Role::Builder);
    policy
        .roles
        .insert(friend_kp.did().to_string(), Role::Builder);

    let authority = Arc::new(Mutex::new(
        HostAuthority::new(host_kp.clone(), 88, 64.0, policy).unwrap(),
    ));
    let hub = InMemorySwarmHub::new(128);

    let (h_tx, h_rx) = hub.subscribe();
    let (d_tx, d_rx) = hub.subscribe();
    let (f_tx, f_rx) = hub.subscribe();
    let (h_shut_tx, h_shut_rx) = mpsc::channel(1);
    let (d_shut_tx, d_shut_rx) = mpsc::channel(1);
    let (f_shut_tx, f_shut_rx) = mpsc::channel(1);

    let (notice_tx, mut notice_rx) = mpsc::unbounded_channel();
    let disruptive_doc = Arc::new(LoroDoc::new());
    let friend_doc = Arc::new(LoroDoc::new());

    let host_task = tokio::spawn(run_planet_swarm(
        host_kp.public_key_bytes(),
        PeerRole::Host {
            authority: Arc::clone(&authority),
        },
        Arc::new(LoroDoc::new()),
        h_tx.clone(),
        h_rx,
        h_shut_rx,
        None,
        None,
        fixed_clock(5_000),
    ));

    let disruptive_task = tokio::spawn(run_planet_swarm(
        disruptive_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&disruptive_doc),
        d_tx,
        d_rx,
        d_shut_rx,
        None,
        Some(notice_tx),
        fixed_clock(5_000),
    ));

    let friend_task = tokio::spawn(run_planet_swarm(
        friend_kp.public_key_bytes(),
        PeerRole::Guest {
            expected_host_did: host_did.clone(),
        },
        Arc::clone(&friend_doc),
        f_tx,
        f_rx,
        f_shut_rx,
        None,
        None,
        fixed_clock(5_000),
    ));

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Disruptive visitor spawns 3 clutter objects; friend spawns 1 keeper object.
    for i in 1..=3u64 {
        let intent = SignedIntentEnvelope::sign(
            &disruptive_kp,
            i,
            &host_did,
            5_000 + i,
            BuildIntent::SpawnObject {
                parent: None,
                asset_hash: format!("blake3:clutter_{i}"),
                pos: [i as f32, 64.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                group_id: None,
                permissions: PERM_DEFAULT_FULL,
            },
        )
        .unwrap();
        hub.broadcast(
            disruptive_kp.public_key_bytes(),
            Bytes::from(intent.to_framed_bytes().unwrap()),
        );
    }

    let friend_intent = SignedIntentEnvelope::sign(
        &friend_kp,
        1,
        &host_did,
        5_010,
        BuildIntent::SpawnObject {
            parent: None,
            asset_hash: "blake3:friend_gazebo".to_string(),
            pos: [-5.0, 64.0, -5.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [2.0, 2.0, 2.0],
            group_id: None,
            permissions: PERM_DEFAULT_FULL,
        },
    )
    .unwrap();
    hub.broadcast(
        friend_kp.public_key_bytes(),
        Bytes::from(friend_intent.to_framed_bytes().unwrap()),
    );

    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(authority.lock().await.crdt.list_objects().len(), 4);

    // Host runs bulk object return for disruptive visitor DID.
    let outcome = authority
        .lock()
        .await
        .return_objects_for_owner(disruptive_kp.did_str(), "event cleanup", 5_100)
        .unwrap();
    assert_eq!(outcome.removed_count, 3);
    assert!(outcome.notice.verify(&host_did).is_ok());

    // Broadcast signed removal diff and signed return notice to the swarm.
    hub.broadcast(
        host_kp.public_key_bytes(),
        Bytes::from(outcome.signed_diff.to_framed_bytes().unwrap()),
    );
    hub.broadcast(
        host_kp.public_key_bytes(),
        Bytes::from(outcome.notice.to_framed_bytes().unwrap()),
    );

    let received_notice = tokio::time::timeout(Duration::from_secs(2), notice_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received_notice.target_owner_did, disruptive_kp.did());
    assert_eq!(received_notice.returned_objects.len(), 3);
    assert!(received_notice.verify(&host_did).is_ok());

    tokio::time::sleep(Duration::from_millis(80)).await;

    let _ = h_shut_tx.send(()).await;
    let _ = d_shut_tx.send(()).await;
    let _ = f_shut_tx.send(()).await;
    let _ = host_task.await.unwrap();
    let d_stats = disruptive_task.await.unwrap();
    let _ = friend_task.await.unwrap();
    assert_eq!(d_stats.return_notices_verified, 1);

    // Verify all connected peers have ONLY the friend's gazebo left and recorded the return notice.
    let d_crdt = WorldCrdt {
        doc: (*disruptive_doc).clone(),
    };
    let f_crdt = WorldCrdt {
        doc: (*friend_doc).clone(),
    };
    for crdt in [&authority.lock().await.crdt, &d_crdt, &f_crdt] {
        let objs = crdt.list_objects();
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0].asset_hash, "blake3:friend_gazebo");
        assert_eq!(objs[0].owner_did, friend_kp.did());
        assert_eq!(crdt.list_return_notices().len(), 1);
    }
}

/// Requirement 9:
/// When a session escalates past 30 visitors to an SFU or server node, the host delegates
/// diff signing via a signed token. Peers accept valid delegated diffs and reject expired/forged ones.
#[test]
fn sfu_escalation_delegation_token_verification() {
    assert!(!HostAuthority::should_escalate_to_sfu(30));
    assert!(HostAuthority::should_escalate_to_sfu(31));

    let host_kp = IdentityKeypair::from_seed([50u8; 32]);
    let sfu_kp = IdentityKeypair::from_seed([51u8; 32]);
    let builder_kp = IdentityKeypair::from_seed([52u8; 32]);
    let attacker_kp = IdentityKeypair::from_seed([53u8; 32]);
    let host_did = host_kp.did().to_string();

    let mut policy = WorldPolicy::default();
    policy
        .roles
        .insert(builder_kp.did().to_string(), Role::Builder);

    let mut host = HostAuthority::new(host_kp.clone(), 99, 64.0, policy).unwrap();
    let token = host
        .issue_sfu_delegation_token(
            sfu_kp.did_str(),
            DelegationScope::FullHostAuthority,
            10_000,
            60_000, // expires at 70_000
        )
        .unwrap();

    // Transfer current snapshot to SFU node.
    let sfu_crdt = WorldCrdt::empty();
    let snap = host.export_signed_snapshot().unwrap();
    DiffVerifier::verify_envelope_and_import(&sfu_crdt.doc, &snap, &host_did, 10_000).unwrap();

    let mut sfu =
        HostAuthority::as_delegate(sfu_kp.clone(), token.clone(), sfu_crdt, 10_001).unwrap();

    // Builder sends a signed spawn intent to the escalated SFU node.
    let spawn = SignedIntentEnvelope::sign(
        &builder_kp,
        1,
        &host_did,
        10_005,
        BuildIntent::SpawnObject {
            parent: None,
            asset_hash: "blake3:concert_stage".to_string(),
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [5.0, 1.0, 5.0],
            group_id: None,
            permissions: PERM_DEFAULT_FULL,
        },
    )
    .unwrap();
    let (res, diff) = sfu.process_intent(&spawn);
    assert!(matches!(res, IntentResult::Accepted { .. }));
    let sfu_diff = diff.unwrap();
    assert_eq!(sfu_diff.signer_did, sfu_kp.did());
    assert_eq!(sfu_diff.host_did, host_did);

    // Honest peer verifies and imports the SFU-delegated diff within TTL.
    let peer_crdt = WorldCrdt::empty();
    DiffVerifier::verify_envelope_and_import(&peer_crdt.doc, &snap, &host_did, 10_010).unwrap();
    DiffVerifier::verify_envelope_and_import(&peer_crdt.doc, &sfu_diff, &host_did, 20_000).unwrap();
    assert_eq!(peer_crdt.list_objects().len(), 1);
    assert_eq!(
        peer_crdt.list_objects()[0].asset_hash,
        "blake3:concert_stage"
    );

    // Expired delegation token (now_ms = 80_000 > 70_000) MUST be rejected!
    let peer_expired = WorldCrdt::empty();
    assert!(DiffVerifier::verify_envelope_and_import(
        &peer_expired.doc,
        &sfu_diff,
        &host_did,
        80_000
    )
    .is_err());
    assert!(peer_expired.list_objects().is_empty());

    // Forged delegation token signed by attacker MUST be rejected!
    let fake_token = DelegationToken::sign(
        &attacker_kp,
        1,
        attacker_kp.did(),
        10_000,
        70_000,
        DelegationScope::DiffSigning,
    )
    .unwrap();
    let fake_diff = SignedDiffEnvelope::sign_as_delegate(
        &attacker_kp,
        fake_token,
        2,
        false,
        sfu_diff.payload.clone(),
    )
    .unwrap();
    let peer_forged = WorldCrdt::empty();
    assert!(DiffVerifier::verify_envelope_and_import(
        &peer_forged.doc,
        &fake_diff,
        &host_did,
        20_000
    )
    .is_err());
    assert!(peer_forged.list_objects().is_empty());
}

/// Constraint check:
/// Preserve dual-channel split: 20-30 Hz AvatarPacket and AvatarFrame traffic flows
/// outside WorldCrdt and outside intent signing.
#[tokio::test]
async fn dual_channel_avatar_traffic_bypasses_crdt_and_signing() {
    let host_kp = IdentityKeypair::from_seed([60u8; 32]);
    let peer_kp = IdentityKeypair::from_seed([61u8; 32]);
    let spoofer_kp = IdentityKeypair::from_seed([62u8; 32]);

    let authority = Arc::new(Mutex::new(
        HostAuthority::new(host_kp.clone(), 1, 64.0, WorldPolicy::default()).unwrap(),
    ));
    let hub = InMemorySwarmHub::new(64);
    let (h_tx, h_rx) = hub.subscribe();
    let (h_shut_tx, h_shut_rx) = mpsc::channel(1);

    let host_task = tokio::spawn(run_planet_swarm(
        host_kp.public_key_bytes(),
        PeerRole::Host {
            authority: Arc::clone(&authority),
        },
        Arc::new(LoroDoc::new()),
        h_tx,
        h_rx,
        h_shut_rx,
        None,
        None,
        fixed_clock(1_000),
    ));

    tokio::time::sleep(Duration::from_millis(30)).await;

    let vv_before = authority.lock().await.crdt.doc.oplog_vv();

    let peer_ep_id = iroh::EndpointId::from_bytes(&peer_kp.public_key_bytes()).unwrap();

    // Send 10 legitimate ephemeral AvatarFrames (no intent signing, no CRDT writes).
    for tick in 1..=10u32 {
        let frame = AvatarFrame::new(
            peer_ep_id,
            AvatarPacket::from_pose([tick as f32, 64.0, 0.0], [0.0, 0.0, 0.0, 1.0], tick),
        );
        hub.broadcast(peer_kp.public_key_bytes(), frame.encode());
    }

    // Send a spoofed AvatarFrame where origin != sender_id (must be ignored per ARCHITECTURE D5).
    let spoofed = AvatarFrame::new(
        peer_ep_id,
        AvatarPacket::from_pose([999.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], 999),
    );
    hub.broadcast(spoofer_kp.public_key_bytes(), spoofed.encode());

    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = h_shut_tx.send(()).await;
    let stats = host_task.await.unwrap();

    assert_eq!(stats.avatar_frames_received, 10);
    // WorldCrdt version vector is completely unchanged by avatar traffic!
    assert_eq!(authority.lock().await.crdt.doc.oplog_vv(), vv_before);

    // Also verify AvatarPacket 48-byte round-trip.
    let pkt = AvatarPacket::from_pose(
        [1.5, 64.25, -3.75],
        [
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        ],
        42,
    );
    assert_eq!(AvatarPacket::decode(&pkt.encode()), Some(pkt));
}

#[test]
fn acceptance_1_and_2_host_1to1_and_swarm_then_join_via_deep_link_and_qr() {
    let host_keychain = Arc::new(MemoryKeychain::new());
    let joiner_keychain = Arc::new(MemoryKeychain::new());
    let transport = LocalSimulatedTransport { peer_online: true };

    let mut host = WorldClient::launch(host_keychain, "Luna").unwrap();
    let mut joiner = WorldClient::launch(joiner_keychain, "Orion").unwrap();

    // First launch silently generates DIDs and never blocks on backup before entering a world.
    assert!(host.created_on_launch());
    assert!(!host.should_show_backup_prompt());

    // 1. Host a 1-to-1 personal world.
    let direct_panel = host
        .host_world(
            "Luna's Planet",
            SessionMode::Direct,
            Some(2_000_000_000),
            &transport,
        )
        .unwrap();
    assert!(!direct_panel.advanced_expanded);
    assert!(direct_panel
        .copy_invite_link
        .starts_with(&format!("{DEFAULT_HTTPS_FALLBACK_BASE}#")));
    assert!(!direct_panel
        .copy_invite_link
        .split('#')
        .next()
        .unwrap()
        .contains('?'));
    assert!(direct_panel.deep_link.starts_with("linkpoint://join#"));
    assert!(direct_panel
        .advanced_raw_ticket
        .starts_with(RAW_TICKET_PREFIX));
    assert!(direct_panel.qr_svg.contains("<svg"));

    // Confirm worlds-lobby's canonical signed invite parser accepts WorldClient output.
    assert!(matches!(
        parse_join_input_at(&direct_panel.deep_link, 1_900_000_000),
        Ok(JoinInput::Invite(_))
    ));
    assert!(matches!(
        parse_join_input_at(&direct_panel.copy_invite_link, 1_900_000_000),
        Ok(JoinInput::Invite(_))
    ));

    // Joiner clicks desktop deep link without CLI arguments.
    let joined_direct = joiner
        .join_from_deep_link(&direct_panel.deep_link, 1_900_000_000, &transport)
        .unwrap();
    assert_eq!(joined_direct.world_name, "Luna's Planet");
    assert!(!joined_direct.is_host);

    // Backward-compatible raw lpticket1_ endpoint ticket also works.
    let joined_raw = joiner
        .join_from_deep_link(&direct_panel.advanced_raw_ticket, 1_900_000_000, &transport)
        .unwrap();
    assert_eq!(joined_raw.mode, SessionMode::Direct);
    assert!(!joined_raw.is_host);

    // 2. Host an 8+ player iroh-gossip swarm.
    let swarm_panel = host
        .host_world(
            "Starlight Plaza",
            SessionMode::GossipSwarm,
            Some(2_000_000_000),
            &transport,
        )
        .unwrap();
    assert!(swarm_panel
        .copy_invite_link
        .starts_with(&format!("{DEFAULT_HTTPS_FALLBACK_BASE}#")));
    assert!(swarm_panel.qr_svg.contains("<svg"));

    // Joiner scans QR / opens HTTPS fragment link.
    let joined_swarm = joiner
        .join_from_deep_link(&swarm_panel.copy_invite_link, 1_900_000_000, &transport)
        .unwrap();
    assert_eq!(joined_swarm.world_name, "Starlight Plaza");
    assert_eq!(joined_swarm.mode, SessionMode::GossipSwarm);
}

#[test]
fn acceptance_3_invite_error_states_are_plain_language_with_recovery_actions() {
    let host_keychain = Arc::new(MemoryKeychain::new());
    let joiner_keychain = Arc::new(MemoryKeychain::new());
    let online_transport = LocalSimulatedTransport { peer_online: true };
    let offline_transport = LocalSimulatedTransport { peer_online: false };

    let mut host = WorldClient::launch(host_keychain, "Luna").unwrap();
    let mut joiner = WorldClient::launch(joiner_keychain, "Orion").unwrap();

    let panel = host
        .host_world(
            "Luna's Planet",
            SessionMode::Direct,
            Some(1_000),
            &online_transport,
        )
        .unwrap();

    // Expired host
    let expired_err = joiner
        .join_from_deep_link(&panel.deep_link, 1_001, &online_transport)
        .unwrap_err();
    assert_eq!(expired_err, InviteError::Expired { expires_at: 1_000 });
    assert_eq!(
        expired_err.suggested_action(),
        InviteRecoveryAction::PasteInviteCode
    );

    // Invalid link
    let invalid_err = joiner
        .join_from_deep_link(
            "linkpoint://join#not-valid-base64!!!",
            500,
            &online_transport,
        )
        .unwrap_err();
    assert!(matches!(invalid_err, InviteError::MalformedPayload(_)));
    assert_eq!(
        invalid_err.suggested_action(),
        InviteRecoveryAction::PasteInviteCode
    );

    // Offline peer
    let offline_err = joiner
        .join_from_deep_link(&panel.deep_link, 500, &offline_transport)
        .unwrap_err();
    assert_eq!(offline_err, InviteError::OfflinePeer);
    assert_eq!(offline_err.suggested_action(), InviteRecoveryAction::Retry);

    // Guardrail: none of the plain-language messages expose technical jargon
    for err in [expired_err, invalid_err, offline_err] {
        let msg = err.plain_language_message();
        assert!(!msg.contains("EndpointTicket"));
        assert!(!msg.contains("ALPN"));
        assert!(!msg.contains("TopicId"));
    }
}

#[test]
fn acceptance_4_post_session_prompt_and_passkey_backup_wipe_restore() {
    let device_a_keychain = Arc::new(MemoryKeychain::new());
    let transport = LocalSimulatedTransport { peer_online: true };

    let mut client_a = WorldClient::launch(device_a_keychain.clone(), "Explorer").unwrap();
    let original_did = client_a.identity().did().to_string();
    let original_pubkey = client_a.identity().public_key_bytes();

    // Before entering a world: no backup prompt.
    assert!(!client_a.should_show_backup_prompt());

    // Enter first world, then leave -> triggers non-blocking "Protect Your Identity" prompt.
    client_a
        .host_world("Home Planet", SessionMode::Direct, None, &transport)
        .unwrap();
    assert!(!client_a.should_show_backup_prompt());

    client_a.leave_world();
    assert!(client_a.should_show_backup_prompt());
    assert_eq!(
        client_a.onboarding_phase(),
        OnboardingPhase::PromptIdentityBackup
    );

    // Player enables passkey PRF backup.
    let passkey_prf_secret = [0x77u8; 32];
    let envelope = encrypt_with_passkey_prf(
        client_a.identity(),
        &passkey_prf_secret,
        "webauthn-cred-01",
        1_800_000_000,
    )
    .unwrap();
    client_a.mark_identity_protected();
    assert!(!client_a.should_show_backup_prompt());

    // Delete all local app data (wipe keychain) and perform a clean install on Device B.
    device_a_keychain
        .delete_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE)
        .unwrap();
    let clean_install_keychain = Arc::new(MemoryKeychain::new());
    let mut clean_client = WorldClient::launch(clean_install_keychain.clone(), "Explorer").unwrap();
    assert_ne!(clean_client.identity().did(), original_did);

    // Restore Identity from start screen with OS passkey.
    let expected_did = original_did.clone();
    let restored = clean_client
        .restore_with_passkey(&envelope, &passkey_prf_secret, |did| {
            Some(PlayerAssetState {
                owner_did: did.to_string(),
                display_name: "Explorer".into(),
                avatar_asset_hash: "blake3:avatar_starlight".into(),
                inventory_items: vec!["Star Compass".into(), "Campfire".into()],
                purchase_receipts: vec!["receipt_signed_99".into()],
            })
        })
        .unwrap();

    assert!(restored.proof_verified);
    assert_eq!(restored.identity.did(), expected_did);
    assert_eq!(clean_client.identity().did(), original_did);
    assert_eq!(clean_client.identity().public_key_bytes(), original_pubkey);
    assert_eq!(
        restored.restored_state.unwrap().purchase_receipts,
        vec!["receipt_signed_99"]
    );
}

#[test]
fn acceptance_5_offline_local_recovery_kit_phrase_and_encrypted_file_restore() {
    let device_a_keychain = Arc::new(MemoryKeychain::new());
    let client_a = WorldClient::launch(device_a_keychain, "Traveler").unwrap();
    let original_did = client_a.identity().did().to_string();
    let original_pubkey = client_a.identity().public_key_bytes();

    // Export both offline recovery options: 24-word BIP-39 phrase & lpvault/v1 encrypted vault.
    let phrase = export_recovery_phrase(client_a.identity()).unwrap();
    assert_eq!(phrase.split_whitespace().count(), 24);
    let vault_bytes = export_vault_with_passphrase_params(
        client_a.identity(),
        "blue-nebula-2026!",
        "Traveler",
        Argon2idParams::TEST_FAST,
        1_800_000_000,
    )
    .unwrap();

    // Restore on Device B via 24-word BIP-39 recovery phrase.
    let device_b_keychain = Arc::new(MemoryKeychain::new());
    let mut client_b = WorldClient::launch(device_b_keychain, "Traveler").unwrap();
    let restored_b = client_b
        .restore_with_phrase(&phrase, |did| {
            Some(PlayerAssetState {
                owner_did: did.to_string(),
                display_name: "Traveler".into(),
                avatar_asset_hash: "blake3:avatar_voyager".into(),
                inventory_items: vec!["Telescope".into()],
                purchase_receipts: vec!["receipt_signed_42".into()],
            })
        })
        .unwrap();
    assert!(restored_b.proof_verified);
    assert_eq!(client_b.identity().did(), original_did);
    assert_eq!(client_b.identity().public_key_bytes(), original_pubkey);

    // Restore on Device C via passphrase-encrypted lpvault/v1 vault.
    let device_c_keychain = Arc::new(MemoryKeychain::new());
    let mut client_c = WorldClient::launch(device_c_keychain, "Traveler").unwrap();
    let restored_c = client_c
        .restore_with_vault(&vault_bytes, "blue-nebula-2026!", |_| None)
        .unwrap();
    assert!(restored_c.proof_verified);
    assert_eq!(client_c.identity().did(), original_did);
    assert_eq!(client_c.identity().public_key_bytes(), original_pubkey);
}
