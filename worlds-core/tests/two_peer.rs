//! Two-peer proof over real iroh: snapshot syncs, 30 Hz avatar datagrams
//! flow, non-editor edit is refused host-side and the host scene is
//! unchanged.
//!
//! Transport note: this VM blocks direct UDP between localhost sockets
//! (approval system), so the proof runs both endpoints relay-only through
//! a local iroh relay on the fixed Track B port 18806 (TCP, allowed).
//! That still exercises the real iroh connection/stream/datagram stack;
//! direct-UDP hole punching is iroh's own tested layer, not ours.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay, host_once, join_with_endpoint, ticket_for};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

async fn local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    // Fixed Track B port 18806 for the relay HTTPS listener.
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 18806)).expect("bind relay 18806");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    // HTTP listener on 18807, HTTPS relay listener on 18806 (both fixed).
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 18807));
    relay.tls = Some(tls);
    relay.key_cache_capacity = Some(1024);
    relay.relay_urls =
        Some(RelayUrls::new([relay_url.parse().expect("relay url")]).expect("relay urls"));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    // No QUIC relay listener: endpoints use the HTTPS/WebSocket relay path.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_peer_snapshot_datagrams_and_refusal() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let (relay_map, _relay_server, ca) = local_relay().await;

    eprintln!("relay up, binding host");
    let host_ep = bind_relay(relay_map.clone(), Some(ca.clone()))
        .await
        .expect("bind host");
    eprintln!("host bound {}", host_ep.id());
    let owner = host_ep.id().to_string();
    let ticket = ticket_for(&host_ep);

    let world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "My World",
        &owner,
    );
    world
        .spawn_object(
            None,
            "blake3:aa",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            &owner,
        )
        .unwrap();
    let world = Arc::new(Mutex::new(world));
    let host_world = world.clone();
    let host = tokio::spawn(async move {
        let r = host_once(&host_ep, host_world, Duration::from_secs(20)).await;
        host_ep.close().await;
        r
    });

    let guest = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "My World",
        "guest",
    );
    guest
        .spawn_object(
            None,
            "blake3:bb",
            [1.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            "guest",
        )
        .unwrap();
    let edit = guest.export_snapshot();

    eprintln!("binding joiner");
    let join_ep = bind_relay(relay_map, Some(ca)).await.expect("bind joiner");
    eprintln!("joiner bound, connecting");
    let join = join_with_endpoint(&join_ep, &ticket, Some(edit))
        .await
        .expect("join");
    join_ep.close().await;
    let host = host.await.expect("host task").expect("host session");

    assert_eq!(join.snapshot_entities, 1, "host snapshot synced to guest");
    assert_eq!(join.datagrams_sent, 30);
    assert!(
        host.datagrams_received > 0,
        "avatar datagrams flowed: {host:?}"
    );
    assert!(
        host.diff_status.contains("refused"),
        "host: {}",
        host.diff_status
    );
    assert!(
        join.diff_status.contains("refused"),
        "join: {}",
        join.diff_status
    );
    assert_eq!(
        world.lock().await.scene_entity_count(),
        1,
        "host scene unchanged"
    );
}
