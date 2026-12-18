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
use std::time::{Duration, Instant};

use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::identity::{
    load_guest_world, load_hosted_world, save_guest_world, save_hosted_world, HostedWorldPersister,
    Identity,
};
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, ALPN, MAX_PEERS};
use worlds_core::packet::{flags, AvatarPacket};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

async fn local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    local_relay_on_ports(18806, 18807).await
}

async fn local_relay_ephemeral() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    local_relay_on_ports(0, 0).await
}

async fn local_relay_on_ports(
    https_port: u16,
    http_port: u16,
) -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, https_port)).expect("bind relay https");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, http_port));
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
    let persister = HostedWorldPersister::spawn(host_dir.clone(), world.clone());
    let host = HostSession::start(
        host_ep,
        world.clone(),
        MAX_PEERS,
        Some(persister.on_change_callback()),
    );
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
    persister.flush().await.unwrap();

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_edits_proceed_during_slow_sync_and_shutdown_flushes_final_state() {
    use std::str::FromStr;

    let host_dir = temp_state("slow-sync-host");
    let editor_dir = temp_state("slow-sync-editor");
    let observer_dir = temp_state("slow-sync-observer");
    let slow_dir = temp_state("slow-sync-slow");

    let host_id = Identity::load_or_create(&host_dir, Some("Host")).unwrap();
    let editor_id = Identity::load_or_create(&editor_dir, Some("Editor")).unwrap();
    let observer_id = Identity::load_or_create(&observer_dir, Some("Observer")).unwrap();
    let slow_id = Identity::load_or_create(&slow_dir, Some("SlowPeer")).unwrap();

    let mut world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Concurrent World",
        &host_id.id(),
    );
    world.grant_editor(&editor_id.id());
    for i in 0..64usize {
        world
            .spawn_object(
                None,
                &format!("blake3:{i:064x}"),
                [i as f64, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &host_id.id(),
            )
            .unwrap();
    }
    let initial_count = world.scene_entity_count();
    let world = Arc::new(Mutex::new(world));

    let (relay_map, _relay, ca) = local_relay_ephemeral().await;
    let host_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(host_id.secret_key()),
    )
    .await
    .expect("bind host");

    let persister = HostedWorldPersister::spawn(host_dir.clone(), world.clone());
    let host = HostSession::start(
        host_ep,
        world.clone(),
        MAX_PEERS,
        Some(persister.on_change_callback()),
    );
    let ticket = host.ticket();

    let editor_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(editor_id.secret_key()),
    )
    .await
    .expect("bind editor");
    let editor = PeerSession::join(
        &editor_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Editor"),
    )
    .await
    .expect("editor join");

    let observer_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(observer_id.secret_key()),
    )
    .await
    .expect("bind observer");
    let observer = PeerSession::join(
        &observer_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Observer"),
    )
    .await
    .expect("observer join");

    // Connect a slow peer that accepts the host's bi-stream, reads nothing,
    // and stalls the initial sync handshake while the editor submits edits.
    let slow_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(slow_id.secret_key()),
    )
    .await
    .expect("bind slow peer");
    let parsed_ticket = iroh_tickets::endpoint::EndpointTicket::from_str(&ticket).unwrap();
    let slow_conn = slow_ep
        .connect(parsed_ticket.endpoint_addr().clone(), ALPN)
        .await
        .expect("slow peer connect");
    let (_slow_send, _slow_recv) = slow_conn.accept_bi().await.expect("slow accept_bi");

    // Submit a burst of edits from the editor while the slow peer is stalled.
    // Because the host drops the world lock before network writes and offloads
    // disk saves, these edits must complete well before the slow peer's 5s VV
    // timeout.
    const EDITS: usize = 8;
    let started = Instant::now();
    for i in 0..EDITS {
        let diff = {
            let d = editor.doc.lock().await;
            d.spawn_object(
                None,
                &format!("blake3:{:064x}", 10_000 + i),
                [i as f64, 66.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &editor_id.id(),
            )
            .unwrap();
            d.export_snapshot()
        };
        let verdict = editor.send_diff(&diff).await.expect("editor verdict");
        assert_eq!(verdict, "accepted");
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "concurrent edits stalled during slow peer sync: {elapsed:?}"
    );
    wait_entities(&observer, initial_count + EDITS).await;

    slow_conn.close(0u32.into(), b"done");
    slow_ep.close().await;
    editor.close().await;
    observer.close().await;
    editor_ep.close().await;
    observer_ep.close().await;
    host.shutdown().await;
    persister.flush().await.expect("flush on shutdown");

    let reloaded = load_hosted_world(&host_dir)
        .unwrap()
        .expect("world flushed on shutdown");
    assert_eq!(
        reloaded.scene_entity_count(),
        initial_count + EDITS,
        "all accepted edits must survive shutdown flush"
    );
    assert!(reloaded.can_write(&editor_id.id()));

    for dir in [&host_dir, &editor_dir, &observer_dir, &slow_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persister_burst_coalesces_and_flushes_on_shutdown() {
    let host_dir = temp_state("burst-coalesce-host");
    let host_id = Identity::load_or_create(&host_dir, Some("Host")).unwrap();
    let mut world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Burst World",
        &host_id.id(),
    );
    world.grant_editor("editor-a");
    let world = Arc::new(Mutex::new(world));
    let persister = HostedWorldPersister::spawn(host_dir.clone(), world.clone());
    let on_change = persister.on_change_callback();

    const BURST: usize = 40;
    for i in 0..BURST {
        {
            let w = world.lock().await;
            w.spawn_object(
                None,
                &format!("blake3:{i:064x}"),
                [i as f64, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &host_id.id(),
            )
            .unwrap();
        }
        on_change();
    }

    persister.flush().await.expect("flush final state");
    let saves = persister.saves_completed();
    assert!(
        saves >= 1 && saves < BURST as u64,
        "expected burst of {BURST} edits to coalesce into fewer disk writes, got {saves}"
    );

    let loaded = load_hosted_world(&host_dir)
        .unwrap()
        .expect("reloaded world after flush");
    assert_eq!(loaded.scene_entity_count(), BURST);
    assert!(loaded.can_write("editor-a"));
    let _ = std::fs::remove_dir_all(&host_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: run with --ignored --nocapture"]
async fn host_mutex_concurrent_peer_latency_benchmark() {
    let host_dir = temp_state("mutex-bench-host");
    let host_id = Identity::load_or_create(&host_dir, Some("Host")).unwrap();
    let world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Bench World",
        &host_id.id(),
    );
    for i in 0..5_000usize {
        world
            .spawn_object(
                None,
                &format!("blake3:{i:064x}"),
                [i as f64, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &host_id.id(),
            )
            .unwrap();
    }
    let snapshot_bytes = world.export_snapshot().len();

    // Measure synchronous save_hosted_world median latency (11 iterations).
    let mut sync_times = Vec::with_capacity(11);
    for _ in 0..11 {
        let t0 = Instant::now();
        save_hosted_world(&host_dir, &world).unwrap();
        sync_times.push(t0.elapsed());
    }
    sync_times.sort();
    let sync_median = sync_times[sync_times.len() / 2];

    // Measure concurrent 4-peer latency when a 5th peer exports a snapshot
    // (dropping the lock before a 200ms slow network write) and edits trigger
    // HostedWorldPersister background saves.
    let world = Arc::new(Mutex::new(world));
    let persister = HostedWorldPersister::spawn(host_dir.clone(), world.clone());
    let on_change = persister.on_change_callback();

    let slow_world = world.clone();
    let slow_peer = tokio::spawn(async move {
        let _payload = {
            let w = slow_world.lock().await;
            w.export_snapshot()
        };
        // Simulated 200 ms slow network write_frame AFTER releasing world lock.
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    // Yield briefly so slow_peer enters its 200 ms write stall.
    tokio::time::sleep(Duration::from_millis(2)).await;

    let mut peer_handles = Vec::with_capacity(4);
    for peer_idx in 0..4usize {
        let w = world.clone();
        let cb = on_change.clone();
        let owner = host_id.id();
        peer_handles.push(tokio::spawn(async move {
            let t0 = Instant::now();
            {
                let guard = w.lock().await;
                guard
                    .spawn_object(
                        None,
                        &format!("blake3:{:064x}", 100_000 + peer_idx),
                        [peer_idx as f64, 67.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        [1.0; 3],
                        &owner,
                    )
                    .unwrap();
            }
            cb();
            t0.elapsed()
        }));
    }

    let mut peer_latencies = Vec::with_capacity(4);
    for h in peer_handles {
        peer_latencies.push(h.await.unwrap());
    }
    slow_peer.await.unwrap();
    persister.flush().await.unwrap();

    let max_peer_latency = peer_latencies.iter().copied().max().unwrap();
    eprintln!(
        "5,000-object snapshot: {:.1} KiB | sync save median: {:.3} ms | 4-peer max latency during 200 ms sync stall: {:.3} ms (latencies: {:?}) | coalesced saves: {}",
        snapshot_bytes as f64 / 1024.0,
        sync_median.as_secs_f64() * 1000.0,
        max_peer_latency.as_secs_f64() * 1000.0,
        peer_latencies,
        persister.saves_completed(),
    );
    assert!(
        max_peer_latency < Duration::from_millis(100),
        "4 concurrent peers should not stall behind 200 ms network write (got {max_peer_latency:?})"
    );
    let _ = std::fs::remove_dir_all(&host_dir);
}
