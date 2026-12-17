//! B2 core proof: persistent identity, persisted world, multi-peer host.
//!
//! One sequential test (fixed relay ports 18806/18807 — parallel network
//! tests would collide): identity stable across restarts; host + editor +
//! observer + non-editor concurrently; editor edit fans out to the
//! observer; non-editor edit refused and fanned out to nobody; avatar
//! datagrams relayed with origin stamped from the sender's connection;
//! host restart from persisted state; observer rejoin syncs by
//! version-vector delta smaller than a snapshot.
//!
//! Transport: relay-only through a local iroh relay, same as two_peer.rs
//! (this VM blocks direct localhost UDP).

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::identity::{
    load_guest_world, load_hosted_world, save_guest_world, save_hosted_world, Identity,
};
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, MAX_PEERS};
use worlds_core::packet::{flags, AvatarPacket};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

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

fn temp_state(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("linkpoint-worlds-b2-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn entity_count(session: &PeerSession) -> usize {
    session.doc.lock().await.scene_entity_count()
}

async fn wait_entities(session: &PeerSession, want: usize) {
    for _ in 0..100 {
        if entity_count(session).await == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "entities stuck at {}, wanted {want}",
        entity_count(session).await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b2_identity_persistence_multi_peer_delta_rejoin() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let host_dir = temp_state("host");
    let editor_dir = temp_state("editor");
    let observer_dir = temp_state("observer");
    let guest_dir = temp_state("guest");

    // Identities: created once, stable across "restarts".
    let host_id = Identity::load_or_create(&host_dir, Some("Host")).unwrap();
    let editor_id = Identity::load_or_create(&editor_dir, Some("Editor")).unwrap();
    let observer_id = Identity::load_or_create(&observer_dir, Some("Observer")).unwrap();
    let guest_id = Identity::load_or_create(&guest_dir, Some("Guest")).unwrap();
    let host_id_restart = Identity::load_or_create(&host_dir, None).unwrap();
    assert_eq!(host_id_restart.id(), host_id.id(), "identity stable");
    assert_eq!(host_id_restart.display_name, "Host");

    // Seed + persist the hosted world, grant the editor, then reload it
    // from disk exactly as a restarted host would.
    {
        let mut world = WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            "My World",
            &host_id.id(),
        );
        world
            .spawn_object(
                None,
                "blake3:aa",
                [0.0, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &host_id.id(),
            )
            .unwrap();
        world.grant_editor(&editor_id.id());
        save_hosted_world(&host_dir, &world).unwrap();
    }
    let world = load_hosted_world(&host_dir)
        .unwrap()
        .expect("persisted world reloads");
    assert_eq!(world.scene_entity_count(), 1, "doc survives restart");
    assert!(world.can_write(&editor_id.id()), "editor grant survives");
    let world = Arc::new(Mutex::new(world));

    let (relay_map, _relay, ca) = local_relay().await;
    let host_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(host_id.secret_key()),
    )
    .await
    .expect("bind host");
    assert_eq!(
        host_ep.id().to_string(),
        host_id.id(),
        "endpoint id is the persistent identity"
    );
    let save_dir = host_dir.clone();
    let on_change = Arc::new(move |w: &WorldDoc| {
        let _ = save_hosted_world(&save_dir, w);
    });
    let host = HostSession::start(host_ep, world.clone(), MAX_PEERS, Some(on_change));
    let ticket = host.ticket();

    // Three concurrent joiners, each with its persistent identity.
    let join = |identity: &Identity| {
        let relay_map = relay_map.clone();
        let ca = ca.clone();
        let ticket = ticket.clone();
        let secret = identity.secret_key();
        let name = identity.display_name.clone();
        async move {
            let ep = bind_relay_with_key(relay_map, Some(ca), Some(secret))
                .await
                .expect("bind joiner");
            let session = PeerSession::join(
                &ep,
                &ticket,
                WorldDoc::from_doc(loro::LoroDoc::new()),
                Some(&name),
            )
            .await
            .expect("join");
            (ep, session)
        }
    };
    let (editor_ep, editor) = join(&editor_id).await;
    let (observer_ep, observer) = join(&observer_id).await;
    let (guest_ep, guest) = join(&guest_id).await;
    assert_eq!(host.peer_count().await, 3, "multi-peer host loop");
    assert_eq!(editor.snapshot_entities, 1);
    assert!(!editor.delta, "fresh joiner gets a snapshot");

    // Editor edit: accepted host-side, fanned out to the observer.
    let editor_diff = {
        let d = editor.doc.lock().await;
        d.spawn_object(
            None,
            "blake3:bb",
            [1.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            &editor_id.id(),
        )
        .unwrap();
        d.export_snapshot()
    };
    let verdict = editor
        .send_diff(&editor_diff)
        .await
        .expect("editor verdict");
    assert_eq!(verdict, "accepted", "editor write admitted");
    wait_entities(&observer, 2).await;
    assert_eq!(world.lock().await.scene_entity_count(), 2);

    // Non-editor edit: refused, and reaches nobody.
    let guest_diff = {
        let d = guest.doc.lock().await;
        d.spawn_object(
            None,
            "blake3:cc",
            [2.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            &guest_id.id(),
        )
        .unwrap();
        d.export_snapshot()
    };
    let verdict = guest.send_diff(&guest_diff).await.expect("guest verdict");
    assert!(verdict.contains("refused"), "guest refused: {verdict}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        entity_count(&observer).await,
        2,
        "refused edit not fanned out"
    );
    assert_eq!(world.lock().await.scene_entity_count(), 2);

    // Avatar datagram: relayed to the observer with the editor's
    // authenticated id stamped as origin (payload carries no origin),
    // delivered to broadcast subscribers, and out-of-order ticks dropped.
    let mut sub = observer.subscribe_avatars();
    editor
        .send_avatar(&AvatarPacket {
            pos: [0.0, 65.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 6.0, 0.0],
            tick: 4242,
            flags: flags::GROUNDED,
        })
        .expect("send avatar");
    let (origin, pkt) = observer
        .recv_avatar(Duration::from_secs(5))
        .await
        .expect("relayed avatar datagram");
    assert_eq!(origin, editor_id.id(), "origin bound to sender key");
    assert_eq!(pkt.tick, 4242);
    let (sub_origin, sub_pkt) = tokio::time::timeout(Duration::from_secs(5), sub.recv())
        .await
        .expect("subscriber timeout")
        .expect("subscriber recv");
    assert_eq!(sub_origin, editor_id.id());
    assert_eq!(sub_pkt.tick, 4242);

    // Stale/out-of-order tick is dropped; strictly newer tick is delivered.
    editor
        .send_avatar(&AvatarPacket {
            pos: [0.0, 65.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 6.0, 0.0],
            tick: 4241,
            flags: flags::GROUNDED,
        })
        .expect("send stale avatar");
    editor
        .send_avatar(&AvatarPacket {
            pos: [1.0, 65.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 6.0, 0.0],
            tick: 4243,
            flags: flags::GROUNDED,
        })
        .expect("send newer avatar");
    let (origin2, pkt2) = observer
        .recv_avatar(Duration::from_secs(5))
        .await
        .expect("newer avatar datagram");
    assert_eq!(origin2, editor_id.id());
    assert_eq!(pkt2.tick, 4243, "stale tick 4241 must be dropped");

    // Profile: host recorded display names keyed by authenticated id.
    {
        let w = world.lock().await;
        assert_eq!(w.profile_name(&editor_id.id()).as_deref(), Some("Editor"));
        assert_eq!(w.profile_name(&guest_id.id()).as_deref(), Some("Guest"));
    }

    // Observer persists its copy; everyone leaves; host restarts from
    // persisted state with one more object added while it was down.
    {
        let d = observer.doc.lock().await;
        save_guest_world(&observer_dir, &d).unwrap();
    }
    editor.close().await;
    observer.close().await;
    guest.close().await;
    editor_ep.close().await;
    observer_ep.close().await;
    guest_ep.close().await;
    host.shutdown().await;

    let world = load_hosted_world(&host_dir)
        .unwrap()
        .expect("world persisted through host run");
    assert_eq!(world.scene_entity_count(), 2, "accepted edit persisted");
    assert!(world.can_write(&editor_id.id()));
    world
        .spawn_object(
            None,
            "blake3:dd",
            [3.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            &host_id.id(),
        )
        .unwrap();
    save_hosted_world(&host_dir, &world).unwrap();
    let snapshot_len = world.export_snapshot().len();
    let world = Arc::new(Mutex::new(world));

    let host_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(host_id_restart.secret_key()),
    )
    .await
    .expect("rebind host");
    assert_eq!(host_ep.id().to_string(), host_id.id(), "same host identity");
    let host = HostSession::start(host_ep, world.clone(), MAX_PEERS, None);
    let ticket = host.ticket();

    // Observer rejoins with its persisted doc: delta, not snapshot.
    let cached = load_guest_world(&observer_dir)
        .unwrap()
        .expect("guest world cached");
    let observer_ep = bind_relay_with_key(relay_map, Some(ca), Some(observer_id.secret_key()))
        .await
        .expect("rebind observer");
    let observer = PeerSession::join(&observer_ep, &ticket, cached, Some("Observer"))
        .await
        .expect("rejoin");
    assert!(observer.delta, "rejoin syncs by version-vector delta");
    assert!(
        observer.initial_bytes < snapshot_len,
        "delta {}B smaller than snapshot {snapshot_len}B",
        observer.initial_bytes
    );
    assert_eq!(observer.snapshot_entities, 3, "delta applied on rejoin");

    observer.close().await;
    observer_ep.close().await;
    host.shutdown().await;
    for dir in [&host_dir, &editor_dir, &observer_dir, &guest_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
