use std::sync::Arc;

use tempfile::tempdir;
use worlds_core::identity::Identity;
use worlds_core::safety::PeerSafetyStore;
use worlds_core::social::{Joinability, PresenceStatus, SocialError, SocialNode};
use worlds_core::transport::{join_world_from_input, JoinError, WorldHost};
use worlds_core::world::{ManifoldKind, WorldConfig};

#[tokio::test]
async fn end_to_end_friends_presence_join_request_invite_rotation_and_block() {
    let dir_a = tempdir().unwrap();
    let dir_b = tempdir().unwrap();

    let id_a = Identity::load_or_create(dir_a.path(), Some("Alice")).unwrap();
    let id_b = Identity::load_or_create(dir_b.path(), Some("Bob")).unwrap();
    assert_eq!(
        id_a.to_signing_key().verifying_key().to_bytes(),
        *id_a.endpoint_id().as_bytes()
    );

    let safety_a = Arc::new(PeerSafetyStore::new());
    let safety_b = Arc::new(PeerSafetyStore::new());

    let node_a = SocialNode::start_local(&id_a, dir_a.path(), Arc::clone(&safety_a))
        .await
        .unwrap();
    let node_b = SocialNode::start_local(&id_b, dir_b.path(), Arc::clone(&safety_b))
        .await
        .unwrap();

    let did_a = node_a.did().to_string();
    let did_b = node_b.did().to_string();

    // 1. Exchange DID-signed friend request & accept over iroh SOCIAL_ALPN.
    let code_a = node_a.friend_code().encode();
    node_b
        .send_friend_request(&code_a, Some("Let's hang out!".into()))
        .await
        .unwrap();

    let snap_a = node_a.snapshot();
    assert_eq!(snap_a.pending_friend_requests.len(), 1);
    assert_eq!(snap_a.pending_friend_requests[0].peer_did, did_b);
    assert!(!snap_a.pending_friend_requests[0].outgoing);

    node_a.accept_friend_request(&did_b, true).await.unwrap();
    assert!(safety_a.is_trusted(id_b.endpoint_id()));

    let snap_a = node_a.snapshot();
    let snap_b = node_b.snapshot();
    assert_eq!(snap_a.friends.len(), 1);
    assert_eq!(snap_b.friends.len(), 1);
    assert_eq!(snap_a.friends[0].peer_did, did_b);
    assert_eq!(snap_b.friends[0].peer_did, did_a);

    // 2. Host an unlocked world with status JoinMe -> Friend B sees live presence
    //    and joins in one click without copying an invite link.
    let signing_key_a = id_a.to_signing_key();
    let cfg = WorldConfig::new_random(
        "Starlight Sphere",
        ManifoldKind::Sphere,
        64.0,
        signing_key_a.verifying_key().to_bytes(),
    )
    .unwrap();
    let host = Arc::new(WorldHost::start(signing_key_a, cfg.clone(), "127.0.0.1:0").unwrap());
    node_a.set_hosted_world(Some(Arc::clone(&host))).await;
    let delivered = node_a.set_status(PresenceStatus::JoinMe).await;
    assert_eq!(delivered, 1);

    let snap_b = node_b.snapshot();
    let friend_a = &snap_b.friends[0];
    assert!(friend_a.online);
    assert_eq!(friend_a.status, PresenceStatus::JoinMe);
    assert_eq!(friend_a.world_title.as_deref(), Some("Starlight Sphere"));
    assert_eq!(friend_a.joinability, Joinability::Open);

    let scoped_invite = node_b.join_friend(&did_a).await.unwrap();
    let stale_invite_uri = scoped_invite.to_custom_uri();
    let synced_doc = join_world_from_input(&stale_invite_uri, "Bob").unwrap();
    assert_eq!(synced_doc.config.world_name, "Starlight Sphere");
    assert_eq!(synced_doc.config.topic_id, cfg.topic_id);

    // 3. Lock the world -> Friend B sees RequestInvite, direct Join Friend fails,
    //    Request Invite + Host Approve allows Bob into the locked world.
    host.set_locked(true);
    node_a.broadcast_presence().await;
    let snap_b = node_b.snapshot();
    assert_eq!(snap_b.friends[0].joinability, Joinability::RequestInvite);
    assert!(matches!(
        node_b.join_friend(&did_a).await,
        Err(SocialError::JoinUnavailable(_))
    ));

    let req_id = node_b
        .request_invite(&did_a, Some("Can I join?".into()))
        .await
        .unwrap();
    let snap_a = node_a.snapshot();
    assert_eq!(snap_a.pending_invite_requests.len(), 1);
    assert_eq!(snap_a.pending_invite_requests[0].request_id, req_id);

    node_a.respond_invite_request(&req_id, true).await.unwrap();
    let received = node_b
        .take_received_invite(&req_id)
        .expect("Bob should receive the approved invite");
    assert_eq!(received.world_name, "Starlight Sphere");
    let locked_join_doc = join_world_from_input(&received.invite_uri, "Bob").unwrap();
    assert_eq!(locked_join_doc.config.world_name, "Starlight Sphere");

    // Also verify AskMe status enforces RequestInvite even when unlocked.
    host.set_locked(false);
    node_a.set_status(PresenceStatus::AskMe).await;
    assert_eq!(
        node_b.snapshot().friends[0].joinability,
        Joinability::RequestInvite
    );
    assert!(matches!(
        node_b.join_friend(&did_a).await,
        Err(SocialError::JoinUnavailable(_))
    ));

    // 4. Rotating TopicId invalidates stale invites, and Offline prevents new joins.
    host.rotate_topic();
    assert_eq!(
        join_world_from_input(&stale_invite_uri, "Bob").unwrap_err(),
        JoinError::TopicRotated
    );
    assert_eq!(
        join_world_from_input(&received.invite_uri, "Bob").unwrap_err(),
        JoinError::TopicRotated
    );

    node_a.set_status(PresenceStatus::Offline).await;
    let snap_b = node_b.snapshot();
    assert!(!snap_b.friends[0].online);
    assert_eq!(snap_b.friends[0].world_title, None);
    assert!(matches!(
        node_b.join_friend(&did_a).await,
        Err(SocialError::JoinUnavailable(_))
    ));

    // 5. EncryptedVault (lpvault/v1) export & restore preserves saved friends.
    let vault_b64 = node_a.export_vault_base64("vault-secret-pass").unwrap();

    // 6. Blocking Bob in PeerSafetyStore hides presence and drops future requests silently.
    node_a.set_status(PresenceStatus::JoinMe).await;
    node_a.block_peer(&did_b).unwrap();
    assert!(safety_a.is_blocked(id_b.endpoint_id()));
    let delivered_after_block = node_a.broadcast_presence().await;
    assert_eq!(delivered_after_block, 0);
    assert!(node_b.join_friend(&did_a).await.is_err());

    // 7. Persistence across restarts: reload from state dirs and verify mutual friends survive.
    node_a.shutdown().await;
    node_b.shutdown().await;

    let id_a_reloaded = Identity::load_or_create(dir_a.path(), None).unwrap();
    assert_eq!(id_a_reloaded.did_key(), did_a);
    let safety_a_reloaded = Arc::new(
        PeerSafetyStore::load_from_federated_vault(&dir_a.path().join("safety.json")).unwrap(),
    );
    assert!(safety_a_reloaded.is_blocked(id_b.endpoint_id()));

    let node_a_reloaded =
        SocialNode::start_local(&id_a_reloaded, dir_a.path(), Arc::clone(&safety_a_reloaded))
            .await
            .unwrap();
    assert_eq!(node_a_reloaded.snapshot().friends.len(), 1);
    assert_eq!(node_a_reloaded.snapshot().friends[0].peer_did, did_b);
    assert!(node_a_reloaded.snapshot().friends[0].blocked);

    // Restore exported vault into a fresh directory for Alice and confirm Bob is restored.
    let dir_restore = tempdir().unwrap();
    let safety_restore = Arc::new(PeerSafetyStore::new());
    let node_restore = SocialNode::start_local(&id_a_reloaded, dir_restore.path(), safety_restore)
        .await
        .unwrap();
    assert_eq!(node_restore.snapshot().friends.len(), 0);
    let restored_count = node_restore
        .import_vault_base64(&vault_b64, "vault-secret-pass")
        .unwrap();
    assert_eq!(restored_count, 1);
    assert_eq!(node_restore.snapshot().friends[0].peer_did, did_b);

    node_a_reloaded.shutdown().await;
    node_restore.shutdown().await;
}

#[tokio::test]
async fn social_update_profile_propagates_display_name_in_beacons_without_restart() {
    let dir_a = tempdir().unwrap();
    let dir_b = tempdir().unwrap();

    let id_a = Identity::load_or_create(dir_a.path(), Some("Alice")).unwrap();
    let id_b = Identity::load_or_create(dir_b.path(), Some("Bob")).unwrap();
    let did_a = id_a.did_key();

    let node_a = SocialNode::start_local(&id_a, dir_a.path(), Arc::new(PeerSafetyStore::new()))
        .await
        .unwrap();
    let node_b = SocialNode::start_local(&id_b, dir_b.path(), Arc::new(PeerSafetyStore::new()))
        .await
        .unwrap();

    let bob_code = node_b.friend_code().encode();
    node_a.send_friend_request(&bob_code, None).await.unwrap();
    node_b.accept_friend_request(&did_a, false).await.unwrap();

    // Wait briefly for mutual friendship to settle.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Update Alice's display name at runtime without restarting SocialNode.
    let delivered = node_a.update_profile("Captain Alice").await;
    assert_eq!(delivered, 1);
    assert_eq!(node_a.display_name(), "Captain Alice");
    assert_eq!(node_a.snapshot().display_name, "Captain Alice");
    assert_eq!(node_a.friend_code().display_name, "Captain Alice");

    // Bob's friend view should reflect Alice's updated display name from the beacon.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let snap_b = node_b.snapshot();
    let alice_view = snap_b
        .friends
        .iter()
        .find(|f| f.peer_did == did_a)
        .expect("Alice in Bob's friends");
    assert_eq!(alice_view.display_name, "Captain Alice");

    node_a.shutdown().await;
    node_b.shutdown().await;
}

#[tokio::test]
async fn respond_invite_request_retains_pending_on_no_hosted_world_and_rpc_failure() {
    let dir_a = tempdir().unwrap();
    let dir_b = tempdir().unwrap();

    let id_a = Identity::load_or_create(dir_a.path(), Some("Alice")).unwrap();
    let id_b = Identity::load_or_create(dir_b.path(), Some("Bob")).unwrap();

    let safety_a = Arc::new(PeerSafetyStore::new());
    let safety_b = Arc::new(PeerSafetyStore::new());

    let node_a = SocialNode::start_local(&id_a, dir_a.path(), Arc::clone(&safety_a))
        .await
        .unwrap();
    let node_b = SocialNode::start_local(&id_b, dir_b.path(), Arc::clone(&safety_b))
        .await
        .unwrap();

    let did_a = node_a.did().to_string();
    let did_b = node_b.did().to_string();

    // Establish mutual friendship.
    let code_a = node_a.friend_code().encode();
    node_b.send_friend_request(&code_a, None).await.unwrap();
    node_a.accept_friend_request(&did_b, false).await.unwrap();

    // Alice starts hosting a world, Bob requests an invite, then Alice stops hosting
    // before approving (simulating a transient NoHostedWorld state).
    let signing_key_a = id_a.to_signing_key();
    let cfg = WorldConfig::new_random(
        "Retry Harbor",
        ManifoldKind::Sphere,
        64.0,
        signing_key_a.verifying_key().to_bytes(),
    )
    .unwrap();
    let host = Arc::new(WorldHost::start(signing_key_a, cfg, "127.0.0.1:0").unwrap());
    node_a.set_hosted_world(Some(Arc::clone(&host))).await;

    let req_id = node_b
        .request_invite(&did_a, Some("Ready when you are!".into()))
        .await
        .unwrap();
    assert_eq!(node_a.snapshot().pending_invite_requests.len(), 1);

    // Clear hosted world so approving fails with NoHostedWorld; request MUST remain.
    node_a.set_hosted_world(None).await;
    let err = node_a
        .respond_invite_request(&req_id, true)
        .await
        .unwrap_err();
    assert!(matches!(err, SocialError::NoHostedWorld));
    assert_eq!(
        node_a.snapshot().pending_invite_requests.len(),
        1,
        "pending invite request must remain after NoHostedWorld"
    );
    assert_eq!(
        node_a.snapshot().pending_invite_requests[0].request_id,
        req_id
    );

    // Once Alice hosts again, retrying approval succeeds and delivers the invite.
    node_a.set_hosted_world(Some(Arc::clone(&host))).await;

    node_a.respond_invite_request(&req_id, true).await.unwrap();
    assert!(
        node_a.snapshot().pending_invite_requests.is_empty(),
        "pending invite request should be removed after RPC delivery succeeds"
    );

    // peek_received_invite inspects without removing; take_received_invite removes.
    let peeked = node_b
        .peek_received_invite(&req_id)
        .expect("Bob should have received invite");
    assert_eq!(peeked.world_name, "Retry Harbor");
    assert_eq!(node_b.snapshot().received_invites.len(), 1);
    let taken = node_b
        .take_received_invite(&req_id)
        .expect("take_received_invite should return the invite");
    assert_eq!(taken.request_id, req_id);
    assert!(node_b.snapshot().received_invites.is_empty());

    // Now Bob sends a second invite request and then shuts down so RPC delivery fails.
    let req_id_2 = node_b
        .request_invite(&did_a, Some("Second request".into()))
        .await
        .unwrap();
    assert_eq!(node_a.snapshot().pending_invite_requests.len(), 1);

    node_b.shutdown().await;

    let rpc_err = node_a
        .respond_invite_request(&req_id_2, true)
        .await
        .unwrap_err();
    assert!(matches!(rpc_err, SocialError::Transport(_)));
    assert_eq!(
        node_a.snapshot().pending_invite_requests.len(),
        1,
        "pending invite request must remain when send_social_rpc fails"
    );
    assert_eq!(
        node_a.snapshot().pending_invite_requests[0].request_id,
        req_id_2
    );

    node_a.shutdown().await;
}
