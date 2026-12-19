use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use iroh::SecretKey;
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, MAX_PEERS};
use worlds_core::packet::{flags, AvatarPacket};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;
use worlds_core::{
    format_ed25519_key, AbuseReportRequest, AvatarOverride, AvatarRenderMode, ChatFrame,
    PeerSafetyStore, ReportCategory, ReportTargetType, SignedAbuseReport, VoiceFrame, WorldSession,
};

fn random_secret_key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

async fn local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 18806)).expect("bind relay 18806");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 18807));
    relay.tls = Some(tls);
    relay.key_cache_capacity = Some(1024);
    relay.relay_urls =
        Some(RelayUrls::new([relay_url.parse().expect("relay url")]).expect("relay urls"));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    config.quic = None;
    let server = Server::spawn(config).await.expect("spawn relay");
    let url: iroh::RelayUrl = relay_url.parse().expect("relay url parse");
    let map: RelayMap = RelayConfig::new(url, None).into();
    (
        map,
        server,
        iroh_relay::tls::CaTlsConfig::custom_roots(certs),
    )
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

    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Safety Test",
        &peer_a.to_string(),
    ));
    world
        .spawn_object(
            None,
            "blake3:prop_by_a",
            [1.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &format_ed25519_key(peer_a),
        )
        .expect("spawn prop_by_a");
    world
        .spawn_object(
            None,
            "blake3:prop_by_b",
            [2.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &peer_b.to_string(),
        )
        .expect("spawn prop_by_b");

    let safety = Arc::new(PeerSafetyStore::new());
    let session = WorldSession::new(Arc::clone(&world), Arc::clone(&safety));

    // Before mute/block: avatar, chat, voice, and props are accepted/visible.
    assert!(session.ingest_avatar_packet(
        peer_a,
        AvatarPacket {
            pos: [1.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick: 1,
            flags: flags::GROUNDED,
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
    assert!(!session.ingest_avatar_packet(
        peer_a,
        AvatarPacket {
            pos: [2.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick: 2,
            flags: flags::GROUNDED,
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

    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Shield Test",
        &trusted.to_string(),
    ));
    let safety = Arc::new(PeerSafetyStore::new());
    safety.set_trusted(trusted, true);

    let session = WorldSession::new(world, Arc::clone(&safety));

    session.ingest_avatar_packet(
        untrusted,
        AvatarPacket {
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick: 1,
            flags: flags::GROUNDED,
        },
        Some("blake3:untrusted_avatar_glb".into()),
    );
    session.ingest_avatar_packet(
        trusted,
        AvatarPacket {
            pos: [5.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick: 1,
            flags: flags::GROUNDED,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_peer_session_relay_ingress_drops_blocked_avatars() {
    let (relay_map, _relay_server, ca_tls) = local_relay().await;

    let host_key = random_secret_key(41);
    let observer_key = random_secret_key(42);
    let griefer_key = random_secret_key(43);

    let host_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca_tls.clone()),
        Some(host_key.clone()),
    )
    .await
    .expect("bind host");
    let observer_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca_tls.clone()),
        Some(observer_key.clone()),
    )
    .await
    .expect("bind observer");
    let griefer_ep = bind_relay_with_key(relay_map, Some(ca_tls), Some(griefer_key.clone()))
        .await
        .expect("bind griefer");

    let world = Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Relay Safety",
        &host_key.public().to_string(),
    )));
    let host = HostSession::start(host_ep, world, MAX_PEERS, None);
    let ticket = host.ticket();

    let observer_safety = Arc::new(PeerSafetyStore::new());
    let observer = PeerSession::join_with_safety(
        &observer_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Observer"),
        Some(Arc::clone(&observer_safety)),
    )
    .await
    .expect("observer join");

    let griefer = PeerSession::join(
        &griefer_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Griefer"),
    )
    .await
    .expect("griefer join");

    // Before block: observer receives griefer's relayed avatar datagram.
    let pkt1 = AvatarPacket {
        pos: [0.0, 64.0, 0.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.0, 0.0, 0.0],
        tick: 1,
        flags: flags::GROUNDED,
    };
    griefer.send_avatar(&pkt1).expect("send avatar 1");
    let (origin, received) = observer
        .recv_avatar(Duration::from_secs(5))
        .await
        .expect("observer should receive unblocked avatar");
    assert_eq!(origin, griefer_key.public().to_string());
    assert_eq!(received.tick, 1);

    // Block griefer locally on observer: subsequent relayed avatar datagrams are dropped at ingress.
    observer_safety.block_peer(griefer_key.public());
    for tick in 2..=5 {
        let pkt = AvatarPacket {
            pos: [tick as f32, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick,
            flags: flags::GROUNDED,
        };
        griefer.send_avatar(&pkt).expect("send blocked avatar");
    }
    let dropped = observer.recv_avatar(Duration::from_millis(500)).await;
    assert!(
        dropped.is_none(),
        "blocked peer's relayed avatar datagrams must be dropped at ingress"
    );

    griefer.close().await;
    observer.close().await;
    host.shutdown().await;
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

    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Report Test",
        &reporter_secret.public().to_string(),
    ));
    let session = WorldSession::new(world, Arc::new(PeerSafetyStore::new()))
        .with_report_endpoint(addr, "/v1/reports");

    let (submitted, status) = session
        .submit_abuse_report(
            &reporter_secret,
            AbuseReportRequest {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_world_session_mute_and_block_synchronize_voice_session() {
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::Endpoint;
    use worlds_core::{
        send_voice_signal, AdmittedPeers, ListenerPose, VoiceConfig, VoiceSession,
        VoiceSignalPayload, VOICE_SIGNAL_ALPN,
    };

    let lookup = MemoryLookup::new();
    let local_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("bind local endpoint");
    let remote_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("bind remote endpoint");
    lookup.add_endpoint_info(local_ep.addr());
    lookup.add_endpoint_info(remote_ep.addr());

    let remote_id = remote_ep.id();
    let safety = Arc::new(PeerSafetyStore::new());
    let admitted = AdmittedPeers::new();
    let (voice, handler) = VoiceSession::new_with_safety(
        local_ep.clone(),
        admitted,
        VoiceConfig::default(),
        Arc::clone(&safety),
    );
    let voice = Arc::new(voice);
    let router = Router::builder(local_ep.clone())
        .accept(VOICE_SIGNAL_ALPN, handler)
        .spawn();

    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Voice Safety Test",
        &local_ep.id().to_string(),
    ));
    let session =
        WorldSession::new(world, Arc::clone(&safety)).with_voice_session(Arc::clone(&voice));

    voice.admit_peer(remote_id);
    assert!(voice.is_peer_admitted(&remote_id));

    let listener = ListenerPose {
        position: [0.0, 0.0, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
        up: [0.0, 1.0, 0.0],
    };
    voice.update_spatial_and_mesh_cap(listener, &[(remote_id, [0.0, 0.0, -3.0])]);
    let initial_gain = voice
        .state()
        .peers
        .get(&remote_id)
        .and_then(|p| p.spatial)
        .expect("spatial params present")
        .gain;
    assert!(initial_gain > 0.0, "expected audible gain before mute");

    // 1. Muting in WorldSession sets muted_locally and zeroes spatial gain in VoiceSession.
    session.mute_peer(remote_id);
    let muted_state = voice.state();
    let muted_peer = muted_state.peers.get(&remote_id).expect("peer present");
    assert!(muted_peer.muted_locally);
    assert_eq!(muted_peer.spatial.unwrap().gain, 0.0);

    // Spatial recalculation keeps gain at 0.0 while muted.
    voice.update_spatial_and_mesh_cap(listener, &[(remote_id, [0.0, 0.0, -3.0])]);
    assert_eq!(
        voice
            .state()
            .peers
            .get(&remote_id)
            .unwrap()
            .spatial
            .unwrap()
            .gain,
        0.0
    );

    // Unmuting restores audible spatial gain on next update.
    session.unmute_peer(remote_id);
    voice.update_spatial_and_mesh_cap(listener, &[(remote_id, [0.0, 0.0, -3.0])]);
    assert!(!voice.state().peers.get(&remote_id).unwrap().muted_locally);
    assert!(
        voice
            .state()
            .peers
            .get(&remote_id)
            .unwrap()
            .spatial
            .unwrap()
            .gain
            > 0.0
    );

    // 2. Blocking in WorldSession revokes AdmittedPeers admission and rejects future voice signaling.
    session.block_peer(remote_id);
    assert!(!voice.is_peer_admitted(&remote_id));
    assert!(!voice.state().peers.contains_key(&remote_id));

    // Re-admit attempt while blocked must be ignored.
    voice.admit_peer(remote_id);
    assert!(!voice.is_peer_admitted(&remote_id));

    // Future signaling from the blocked peer must be rejected by VoiceSignalingHandler.
    let offer = VoiceSignalPayload::SdpOffer {
        sdp: "v=0\r\ns=blocked-test\r\n".to_string(),
    };
    let send_res =
        send_voice_signal(&remote_ep, local_ep.id(), &offer, &VoiceConfig::default()).await;
    assert!(send_res.is_err(), "blocked peer signaling must be rejected");
    assert!(
        voice.metrics().rejected_unauthorized() >= 1,
        "handler must record rejected unauthorized signaling attempt"
    );

    let _ = router.shutdown().await;
    remote_ep.close().await;
}

#[tokio::test]
async fn test_abuse_report_https_tls_verification_and_plaintext_rejection() {
    use rustls::pki_types::PrivateKeyDer;
    use rustls::{RootCertStore, ServerConfig};
    use tokio_rustls::TlsAcceptor;
    use worlds_core::DEFAULT_REPORT_ENDPOINT_URL;

    let reporter_secret = random_secret_key(101);
    let griefer_key = format_ed25519_key(random_secret_key(102).public());

    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "TLS Report Test",
        &reporter_secret.public().to_string(),
    ));
    let default_session = WorldSession::new(Arc::clone(&world), Arc::new(PeerSafetyStore::new()));
    assert_eq!(
        default_session.report_endpoint_url().as_deref(),
        Some(DEFAULT_REPORT_ENDPOINT_URL),
        "WorldSession should configure a default HTTPS report endpoint out of the box"
    );

    // 1. Plaintext HTTP to a non-loopback host must be rejected before connecting.
    let plaintext_session = WorldSession::new(Arc::clone(&world), Arc::new(PeerSafetyStore::new()))
        .with_report_endpoint_url("http://directory.example.com/v1/reports");
    let plaintext_err = plaintext_session
        .submit_abuse_report(
            &reporter_secret,
            AbuseReportRequest {
                target_type: ReportTargetType::Peer,
                target_id: griefer_key.clone(),
                category: ReportCategory::Spam,
                notes: "Should not send over plaintext HTTP".to_string(),
                timestamp_ms: 1_734_123_456_790,
            },
            Duration::from_secs(2),
        )
        .await
        .expect_err("non-loopback plaintext HTTP must be rejected");
    assert!(
        plaintext_err.to_string().contains("plaintext HTTP"),
        "unexpected error: {plaintext_err}"
    );

    // 2. Real HTTPS/TLS server with self-signed certificate for `localhost`.
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("generate localhost self-signed cert");
    let cert_der = cert.cert.der().clone();
    let key_der =
        PrivateKeyDer::try_from(cert.signing_key.serialize_der()).expect("serialize private key");

    let server_config = ServerConfig::builder_with_provider(iroh_relay::tls::default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .expect("build rustls ServerConfig");
    let acceptor = TlsAcceptor::from(Arc::new(server_config));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.expect("TLS accept");
        let mut buf = vec![0u8; 8192];
        let n = tls.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        let parsed = SignedAbuseReport::from_json_str(&body).expect("valid report JSON");
        parsed
            .verify()
            .expect("valid Ed25519 signature on HTTPS server");
        let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        tls.write_all(resp.as_bytes()).await.unwrap();
        let _ = tls.shutdown().await;
        parsed
    });

    let mut roots = RootCertStore::empty();
    roots.add(cert_der).expect("add test root cert");

    let https_session = WorldSession::new(Arc::clone(&world), Arc::new(PeerSafetyStore::new()))
        .with_report_endpoint_url(format!("https://localhost:{port}/v1/reports"));

    let (submitted, status) = https_session
        .submit_abuse_report_with_root_certs(
            &reporter_secret,
            AbuseReportRequest {
                target_type: ReportTargetType::Peer,
                target_id: griefer_key.clone(),
                category: ReportCategory::Harassment,
                notes: "Encrypted HTTPS report".to_string(),
                timestamp_ms: 1_734_123_456_791,
            },
            Duration::from_secs(3),
            roots.clone(),
        )
        .await
        .expect("HTTPS abuse report delivery should succeed");

    assert_eq!(status, 202);
    let received = server.await.unwrap();
    assert_eq!(received, submitted);

    // 3. Hostname mismatch (connecting to 127.0.0.1 when cert is only valid for localhost) must fail TLS verification.
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let cert2 = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert2_der = cert2.cert.der().clone();
    let key2_der = PrivateKeyDer::try_from(cert2.signing_key.serialize_der()).unwrap();
    let server_config2 = ServerConfig::builder_with_provider(iroh_relay::tls::default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert2_der.clone()], key2_der)
        .unwrap();
    let acceptor2 = TlsAcceptor::from(Arc::new(server_config2));
    let _server2 = tokio::spawn(async move {
        if let Ok((tcp, _)) = listener2.accept().await {
            let _ = acceptor2.accept(tcp).await;
        }
    });
    let mut roots2 = RootCertStore::empty();
    roots2.add(cert2_der).unwrap();
    let mismatch_session = WorldSession::new(world, Arc::new(PeerSafetyStore::new()))
        .with_report_endpoint_url(format!("https://127.0.0.1:{port2}/v1/reports"));
    let mismatch_err = mismatch_session
        .submit_abuse_report_with_root_certs(
            &reporter_secret,
            AbuseReportRequest {
                target_type: ReportTargetType::World,
                target_id: "world-1".to_string(),
                category: ReportCategory::MisratedContent,
                notes: "Hostname mismatch check".to_string(),
                timestamp_ms: 1_734_123_456_792,
            },
            Duration::from_secs(3),
            roots2,
        )
        .await
        .expect_err("TLS hostname mismatch must fail verification");
    assert!(
        mismatch_err
            .to_string()
            .contains("TLS certificate/hostname verification failed"),
        "unexpected mismatch error: {mismatch_err}"
    );
}
