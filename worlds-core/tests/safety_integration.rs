use std::sync::Arc;
use std::time::Duration;

use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, SecretKey};
use iroh_gossip::{Gossip, TopicId};
use loro::LoroDoc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use worlds_core::{
    format_ed25519_key, start_planet_swarm_with_safety, AvatarFrame, AvatarOverride,
    AvatarRenderMode, ChatFrame, PeerSafetyStore, ReportCategory, ReportTargetType,
    SignedAbuseReport, SwarmRole, SyncConfig, SyncProtocolHandler, VoiceFrame, WorldCrdt,
    WorldSession, SYNC_ALPN,
};

fn random_secret_key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

#[test]
fn test_federated_safety_vault_persistence_and_tpv_isolation() {
    let peer_muted = random_secret_key(11).public();
    let peer_blocked = random_secret_key(22).public();
    let peer_trusted = random_secret_key(33).public();

    let store = PeerSafetyStore::new();
    store.mute_peer(peer_muted);
    store.block_peer(peer_blocked);
    store.set_trusted(peer_trusted, true);
    store.set_avatar_override(peer_muted, Some(AvatarOverride::ShowGltf));
    store.set_safe_mode(true);

    // TPV isolation guard: Second Life paths must be rejected.
    let sl_path = std::env::temp_dir().join("cache/sl/safety.json");
    let err = store
        .save_to_federated_vault(&sl_path)
        .expect_err("SL cache path must be rejected for TPV isolation");
    assert!(
        err.to_string().contains("TPV isolation"),
        "unexpected error: {err}"
    );

    // Segregated federated vault path round-trips cleanly.
    let vault_path = std::env::temp_dir().join(format!(
        "linkpoint-worlds-test-{}/vault/federated/safety.json",
        std::process::id()
    ));
    store
        .save_to_federated_vault(&vault_path)
        .expect("save federated safety vault");

    let loaded = PeerSafetyStore::load_from_federated_vault(&vault_path)
        .expect("load federated safety vault");
    assert!(loaded.is_muted(peer_muted));
    assert!(loaded.is_blocked(peer_blocked));
    assert!(loaded.is_trusted(peer_trusted));
    assert_eq!(
        loaded.avatar_override(peer_muted),
        Some(AvatarOverride::ShowGltf)
    );
    assert!(loaded.is_safe_mode());

    let _ = std::fs::remove_file(&vault_path);
}

#[test]
fn test_world_session_mute_and_block_and_prop_hiding() {
    let peer_a = random_secret_key(1).public();
    let peer_b = random_secret_key(2).public();

    let world = Arc::new(WorldCrdt::new(42, 64.0));
    world.spawn_object_with_author(
        None,
        "blake3:prop_by_a",
        [1.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        &format_ed25519_key(peer_a),
    );
    world.spawn_object_with_author(
        None,
        "blake3:prop_by_b",
        [2.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        &format_ed25519_key(peer_b),
    );

    let safety = Arc::new(PeerSafetyStore::new());
    let session = WorldSession::new(Arc::clone(&world), Arc::clone(&safety));

    // Before mute/block: both avatars, chat, voice, and props are accepted/visible.
    assert!(session.ingest_avatar_frame(
        AvatarFrame {
            origin: peer_a,
            pos: [1.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 1,
        },
        None,
    ));
    assert!(session.ingest_chat(ChatFrame {
        sender: peer_a,
        timestamp_ms: 100,
        text: "hello".into(),
    }));
    assert!(session.ingest_voice(VoiceFrame {
        sender: peer_a,
        seq: 1,
        data: vec![1, 2, 3],
    }));
    assert_eq!(session.drain_chat().len(), 1);
    assert_eq!(session.drain_voice().len(), 1);
    assert_eq!(session.visible_props().len(), 2);

    // Muting peer_a silences chat & voice immediately, while avatar & props remain visible.
    session.mute_peer(peer_a);
    assert!(!session.ingest_chat(ChatFrame {
        sender: peer_a,
        timestamp_ms: 101,
        text: "spam".into(),
    }));
    assert!(!session.ingest_voice(VoiceFrame {
        sender: peer_a,
        seq: 2,
        data: vec![4, 5, 6],
    }));
    assert!(session.drain_chat().is_empty());
    assert!(session.drain_voice().is_empty());
    assert_eq!(session.visible_avatars().len(), 1);
    assert_eq!(session.visible_props().len(), 2);

    // Blocking peer_a drops avatar frames, hides avatar, and hides peer_a's CRDT props locally.
    session.block_peer(peer_a);
    assert!(!session.ingest_avatar_frame(
        AvatarFrame {
            origin: peer_a,
            pos: [2.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 2,
        },
        None,
    ));
    assert!(session.visible_avatars().is_empty());
    let props = session.visible_props();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].asset_hash, "blake3:prop_by_b");

    // Unblocking restores visibility without having mutated the shared CRDT.
    session.unblock_peer(peer_a);
    assert_eq!(session.visible_props().len(), 2);
}

#[test]
fn test_avatar_safety_shield_and_immediate_safe_mode_toggle() {
    let untrusted = random_secret_key(10).public();
    let trusted = random_secret_key(20).public();

    let world = Arc::new(WorldCrdt::new(7, 64.0));
    let safety = Arc::new(PeerSafetyStore::new());
    safety.set_trusted(trusted, true);

    let session = WorldSession::new(world, Arc::clone(&safety));

    session.ingest_avatar_frame(
        AvatarFrame {
            origin: untrusted,
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 1,
        },
        Some("blake3:untrusted_avatar_glb".into()),
    );
    session.ingest_avatar_frame(
        AvatarFrame {
            origin: trusted,
            pos: [5.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 1,
        },
        Some("blake3:trusted_avatar_glb".into()),
    );

    // Default: untrusted peer renders as SafeCapsule; trusted peer renders as GltfAvatar.
    let find_mode = |peer| {
        session
            .visible_avatars()
            .into_iter()
            .find(|a| a.peer == peer)
            .map(|a| a.render_mode)
    };
    assert_eq!(find_mode(untrusted), Some(AvatarRenderMode::SafeCapsule));
    assert_eq!(find_mode(trusted), Some(AvatarRenderMode::GltfAvatar));

    // Per-peer ShowGltf override allows untrusted peer's glTF avatar when Safe Mode is off.
    session.set_avatar_override(untrusted, Some(AvatarOverride::ShowGltf));
    assert_eq!(find_mode(untrusted), Some(AvatarRenderMode::GltfAvatar));

    // Activating one-tap Safe Mode replaces untrusted glTF avatar with SafeCapsule immediately
    // without restarting WorldSession.
    session.set_safe_mode(true);
    assert_eq!(find_mode(untrusted), Some(AvatarRenderMode::SafeCapsule));
    assert_eq!(find_mode(trusted), Some(AvatarRenderMode::GltfAvatar));

    // Per-peer ForceCapsule override hides even a trusted peer's glTF mesh.
    session.set_avatar_override(trusted, Some(AvatarOverride::ForceCapsule));
    assert_eq!(find_mode(trusted), Some(AvatarRenderMode::SafeCapsule));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_swarm_ingress_drops_muted_chat_voice_and_blocked_avatars() {
    let topic = TopicId::from_bytes([77u8; 32]);
    let lookup = MemoryLookup::new();

    // Host peer with safety store
    let host_doc = Arc::new(LoroDoc::new());
    let host_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    lookup.add_endpoint_info(host_ep.addr());
    let host_gossip = Gossip::builder().spawn(host_ep.clone());
    let host_router = Router::builder(host_ep.clone())
        .accept(iroh_gossip::ALPN, host_gossip.clone())
        .accept(
            SYNC_ALPN,
            SyncProtocolHandler::new(Arc::clone(&host_doc), SyncConfig::default()),
        )
        .spawn();

    let host_safety = Arc::new(PeerSafetyStore::new());
    let host_swarm = start_planet_swarm_with_safety(
        SwarmRole::Host,
        host_ep.clone(),
        &host_gossip,
        topic,
        vec![],
        Arc::clone(&host_doc),
        SyncConfig::default(),
        Arc::clone(&host_safety),
    )
    .await
    .unwrap();

    // Disruptive peer joins
    let griefer_doc = Arc::new(LoroDoc::new());
    let griefer_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    lookup.add_endpoint_info(griefer_ep.addr());
    let griefer_gossip = Gossip::builder().spawn(griefer_ep.clone());
    let griefer_router = Router::builder(griefer_ep.clone())
        .accept(iroh_gossip::ALPN, griefer_gossip.clone())
        .accept(
            SYNC_ALPN,
            SyncProtocolHandler::new(Arc::clone(&griefer_doc), SyncConfig::default()),
        )
        .spawn();

    let griefer_swarm = start_planet_swarm_with_safety(
        SwarmRole::Joiner,
        griefer_ep.clone(),
        &griefer_gossip,
        topic,
        vec![host_ep.id()],
        Arc::clone(&griefer_doc),
        SyncConfig::default(),
        Arc::new(PeerSafetyStore::new()),
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Mute griefer locally on host: chat & voice dropped, avatar still received.
    host_swarm.safety.mute_peer(griefer_ep.id());
    griefer_swarm
        .sender
        .broadcast(
            ChatFrame {
                sender: griefer_ep.id(),
                timestamp_ms: 1,
                text: "harassment".into(),
            }
            .encode(),
        )
        .await
        .unwrap();
    griefer_swarm
        .sender
        .broadcast(
            VoiceFrame {
                sender: griefer_ep.id(),
                seq: 1,
                data: vec![9, 9, 9],
            }
            .encode(),
        )
        .await
        .unwrap();
    griefer_swarm
        .sender
        .broadcast(
            AvatarFrame {
                origin: griefer_ep.id(),
                pos: [0.0, 64.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick: 1,
            }
            .encode(),
        )
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(host_swarm.metrics.chat_frames_received(), 0);
    assert!(host_swarm.metrics.chat_frames_dropped_muted() >= 1);
    assert_eq!(host_swarm.metrics.voice_frames_received(), 0);
    assert!(host_swarm.metrics.voice_frames_dropped_muted() >= 1);
    assert_eq!(host_swarm.metrics.avatar_frames_received(), 1);

    // Block griefer locally on host: subsequent avatar datagram is dropped at ingress.
    host_swarm.safety.block_peer(griefer_ep.id());
    griefer_swarm
        .sender
        .broadcast(
            AvatarFrame {
                origin: griefer_ep.id(),
                pos: [1.0, 64.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick: 2,
            }
            .encode(),
        )
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(host_swarm.metrics.avatar_frames_received(), 1);
    assert!(host_swarm.metrics.avatar_frames_dropped_blocked() >= 1);

    drop(griefer_swarm);
    drop(host_swarm);
    let _ = griefer_router.shutdown().await;
    let _ = host_router.shutdown().await;
}

#[tokio::test]
async fn test_signed_abuse_report_verification_and_http_delivery() {
    let reporter_secret = random_secret_key(99);
    let griefer_key = format_ed25519_key(random_secret_key(55).public());

    // Start a local mock directory/host HTTP endpoint accepting POST /v1/reports.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        let parsed = SignedAbuseReport::from_json_str(&body).expect("valid report JSON");
        parsed.verify().expect("valid Ed25519 signature on server");
        let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        socket.write_all(resp.as_bytes()).await.unwrap();
        parsed
    });

    let world = Arc::new(WorldCrdt::new(1, 64.0));
    let session = WorldSession::new(world, Arc::new(PeerSafetyStore::new()))
        .with_report_endpoint(addr, "/v1/reports");

    let (submitted, status) = session
        .submit_abuse_report(
            &reporter_secret,
            worlds_core::AbuseReportRequest {
                target_type: ReportTargetType::Peer,
                target_id: griefer_key.clone(),
                category: ReportCategory::Harassment,
                notes: "Repeated voice spam in personal planet".to_string(),
                timestamp_ms: 1_734_123_456_789,
            },
            Duration::from_secs(3),
        )
        .await
        .expect("deliver signed abuse report");

    assert_eq!(status, 202);
    let received = server.await.unwrap();
    assert_eq!(received, submitted);

    // Tampering with notes invalidates the Ed25519 signature.
    let mut tampered = submitted.clone();
    tampered.notes = "Altered notes".into();
    assert!(tampered.verify().is_err());
}
