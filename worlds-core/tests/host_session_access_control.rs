//! Integration tests for `HostSession` live access controls:
//! - Lock enforcement rejecting unapproved peers while permitting the host's
//!   own identity key and explicitly host-approved tokens.
//! - Topic ID enforcement and revocation via `HostSession::rotate_topic`.
//! - Live `LoroWorldDoc` snapshot export via `HostSession::export_snapshot`.

use std::net::Ipv4Addr;
use std::sync::Arc;

use iroh::SecretKey;
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, JoinAuth, PeerSession, MAX_PEERS};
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
async fn host_session_enforces_lock_and_allows_host_identity_and_approved_token() {
    let host_secret = SecretKey::generate();
    let host_id = host_secret.public().to_string();
    let guest_secret = SecretKey::generate();
    let approved_guest_secret = SecretKey::generate();
    let local_client_secret = SecretKey::generate();
    let local_client_id = local_client_secret.public().to_string();

    let (relay_map, _relay, ca_tls) = ephemeral_local_relay().await;
    let host_ep = bind_relay_with_key(relay_map.clone(), Some(ca_tls.clone()), Some(host_secret))
        .await
        .unwrap();
    let guest_ep = bind_relay_with_key(relay_map.clone(), Some(ca_tls.clone()), Some(guest_secret))
        .await
        .unwrap();
    let approved_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca_tls.clone()),
        Some(approved_guest_secret),
    )
    .await
    .unwrap();
    let local_host_client_ep =
        bind_relay_with_key(relay_map, Some(ca_tls), Some(local_client_secret))
            .await
            .unwrap();

    let world = Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Locked Sanctuary",
        &host_id,
    )));
    let host_session = HostSession::start(host_ep, world, MAX_PEERS, None);
    host_session.allow_peer(&local_client_id);
    let ticket = host_session.ticket();

    // Lock the world on the live HostSession.
    host_session.set_locked(true);
    assert!(host_session.is_locked());

    // 1. Unapproved external guest is rejected at the iroh transport handshake.
    let rejected = PeerSession::join(
        &guest_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Intruder"),
    )
    .await;
    assert!(
        rejected.is_err(),
        "unapproved peer must be rejected while world is locked"
    );

    // 2. Host's own local identity key is allowed into its locked world.
    let local_session = PeerSession::join(
        &local_host_client_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Host Local Client"),
    )
    .await
    .expect("host local identity must be permitted into its own locked world");
    local_session.close().await;

    // 3. Peer with an explicit host-approved token is allowed into the locked world.
    host_session.approve_token("approved-invite-sig-123");
    let approved_session = PeerSession::join_with_auth(
        &approved_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Invited Friend"),
        Some(JoinAuth {
            topic_id: None,
            token: Some("approved-invite-sig-123".to_string()),
        }),
    )
    .await
    .expect("peer presenting host-approved token must be permitted into locked world");
    approved_session.close().await;

    // 4. Unlocking allows regular guests again.
    host_session.set_locked(false);
    let unlocked_session = PeerSession::join(
        &guest_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Visitor"),
    )
    .await
    .expect("guest must be allowed once world is unlocked");
    unlocked_session.close().await;

    guest_ep.close().await;
    approved_ep.close().await;
    local_host_client_ep.close().await;
    host_session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_session_enforces_topic_id_and_rejects_stale_topic_after_rotation() {
    let host_secret = SecretKey::generate();
    let host_id = host_secret.public().to_string();
    let guest_secret = SecretKey::generate();

    let (relay_map, _relay, ca_tls) = ephemeral_local_relay().await;
    let host_ep = bind_relay_with_key(relay_map.clone(), Some(ca_tls.clone()), Some(host_secret))
        .await
        .unwrap();
    let guest_ep = bind_relay_with_key(relay_map, Some(ca_tls), Some(guest_secret))
        .await
        .unwrap();

    let world = Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Topic Gated World",
        &host_id,
    )));
    let host_session = HostSession::start(host_ep, world.clone(), MAX_PEERS, None);
    let ticket = host_session.ticket();

    let topic_v1 = [0x11u8; 32];
    let topic_v2 = [0x22u8; 32];
    host_session.set_topic_id(Some(topic_v1));
    assert_eq!(host_session.topic_id(), Some(topic_v1));

    // Peer with current topic_v1 joins successfully.
    let session_v1 = PeerSession::join_with_auth(
        &guest_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Alice"),
        Some(JoinAuth {
            topic_id: Some(topic_v1),
            token: None,
        }),
    )
    .await
    .expect("peer with matching active topic_id should join");
    session_v1.close().await;

    // Rotate topic to topic_v2.
    host_session.rotate_topic(topic_v2);
    assert_eq!(host_session.topic_id(), Some(topic_v2));

    // Peer presenting stale topic_v1 is rejected.
    let stale_err = PeerSession::join_with_auth(
        &guest_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Alice"),
        Some(JoinAuth {
            topic_id: Some(topic_v1),
            token: None,
        }),
    )
    .await
    .err()
    .expect("stale topic_v1 must be rejected after rotation");
    assert!(
        stale_err.to_string().contains("topic rotated"),
        "expected 'topic rotated' rejection, got: {stale_err}"
    );

    // Peer presenting updated topic_v2 joins successfully.
    let session_v2 = PeerSession::join_with_auth(
        &guest_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Alice"),
        Some(JoinAuth {
            topic_id: Some(topic_v2),
            token: None,
        }),
    )
    .await
    .expect("peer with rotated topic_v2 should join");

    // Verify HostSession::export_snapshot returns a non-empty live LoroWorldDoc snapshot.
    world
        .lock()
        .await
        .spawn_object(
            None,
            "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &host_id,
        )
        .unwrap();
    let snap = host_session.export_snapshot().await;
    assert!(!snap.is_empty(), "exported live snapshot must be non-empty");

    session_v2.close().await;
    guest_ep.close().await;
    host_session.shutdown().await;
}
