//! End-to-end integration tests for ephemeral QUIC `VoiceDatagram` relay in `worlds-core`:
//! - Authenticated origin stamping (`EndpointId`) by `HostSession`.
//! - Host-side `VoiceConfig::default().max_distance` (48 m) distance culling.
//! - Client-side `PeerSafetyStore` mute/block suppression at ingress.
//! - Ephemeral guarantee: voice datagrams never mutate `WorldDoc`.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use iroh::SecretKey;
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, MAX_PEERS};
use worlds_core::packet::AvatarPacket;
use worlds_core::safety::PeerSafetyStore;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

async fn ephemeral_local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral relay");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_datagram_relay_distance_culling_and_safety_suppression() {
    let host_secret = SecretKey::generate();
    let host_id = host_secret.public().to_string();
    let speaker_secret = SecretKey::generate();
    let speaker_id = speaker_secret.public();
    let near_secret = SecretKey::generate();
    let far_secret = SecretKey::generate();

    let (relay_map, _relay, ca_tls) = ephemeral_local_relay().await;
    let host_ep = bind_relay_with_key(relay_map.clone(), Some(ca_tls.clone()), Some(host_secret))
        .await
        .unwrap();
    let speaker_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca_tls.clone()),
        Some(speaker_secret),
    )
    .await
    .unwrap();
    let near_ep = bind_relay_with_key(relay_map.clone(), Some(ca_tls.clone()), Some(near_secret))
        .await
        .unwrap();
    let far_ep = bind_relay_with_key(relay_map, Some(ca_tls), Some(far_secret))
        .await
        .unwrap();

    let world = Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Voice Relay World",
        &host_id,
    )));

    let host = HostSession::start(host_ep, Arc::clone(&world), MAX_PEERS, None);
    let ticket = host.ticket();

    let near_safety = Arc::new(PeerSafetyStore::new());

    let speaker = PeerSession::join(
        &speaker_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Speaker"),
    )
    .await
    .expect("speaker join");

    let near = PeerSession::join_with_safety(
        &near_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Near"),
        Some(Arc::clone(&near_safety)),
    )
    .await
    .expect("near join");

    let far = PeerSession::join(
        &far_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Far"),
    )
    .await
    .expect("far join");

    // Establish avatar positions: Speaker at (0, 64, 0), Near at (10, 64, 0) [10 m <= 48 m],
    // Far at (100, 64, 0) [100 m > 48 m].
    let speaker_pkt = AvatarPacket {
        pos: [0.0, 64.0, 0.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.0, 0.0, 0.0],
        tick: 1,
        flags: 0,
    };
    let near_pkt = AvatarPacket {
        pos: [10.0, 64.0, 0.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.0, 0.0, 0.0],
        tick: 1,
        flags: 0,
    };
    let far_pkt = AvatarPacket {
        pos: [100.0, 64.0, 0.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.0, 0.0, 0.0],
        tick: 1,
        flags: 0,
    };

    speaker.send_avatar(&speaker_pkt).expect("send speaker pos");
    near.send_avatar(&near_pkt).expect("send near pos");
    far.send_avatar(&far_pkt).expect("send far pos");

    // Wait until host has relayed avatar positions (confirming last_pos is populated).
    assert!(near.recv_avatar(Duration::from_secs(3)).await.is_some());
    assert!(far.recv_avatar(Duration::from_secs(3)).await.is_some());

    // Snapshot WorldDoc version vector after joins/profile sync, before voice frames.
    let vv_before_voice = world.lock().await.version_vector();

    // 1. Speaker sends an ephemeral Opus voice frame -> Near receives origin-stamped frame,
    //    Far is culled by host (> 48 m).
    let payload = vec![0xF8, 0xFF, 0xFE, 0x42, 0x11];
    speaker
        .send_voice_frame(7, &payload)
        .expect("send voice frame");

    let (origin, seq, frame) = near
        .recv_voice(Duration::from_secs(3))
        .await
        .expect("near peer must receive voice frame");
    assert_eq!(origin, speaker_id.to_string());
    assert_eq!(seq, 7);
    assert_eq!(frame, payload);

    assert!(
        far.recv_voice(Duration::from_millis(350)).await.is_none(),
        "out-of-range peer (> 48 m) must not receive culled voice frame"
    );

    // 2. Near locally mutes Speaker in PeerSafetyStore -> subsequent voice frames are suppressed.
    near_safety.mute_peer(speaker_id);
    speaker
        .send_voice_frame(8, &payload)
        .expect("send muted voice frame");
    assert!(
        near.recv_voice(Duration::from_millis(350)).await.is_none(),
        "locally muted peer voice frame must be suppressed at ingress"
    );

    // 3. Voice frames are strictly ephemeral and never mutate WorldDoc.
    let final_vv = world.lock().await.version_vector();
    assert_eq!(
        vv_before_voice, final_vv,
        "voice frames must not touch WorldDoc"
    );

    speaker.close().await;
    near.close().await;
    far.close().await;
    host.shutdown().await;
}
