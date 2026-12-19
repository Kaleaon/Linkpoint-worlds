use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{presets, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use loro::{ExportMode, LoroDoc, LoroValue};
use planet_gossip_mvp::{
    init_host_doc, read_sync_frame, run_planet_swarm, spawn_gossip_and_router, sync_with_peer,
    write_sync_frame, AvatarFrame, SwarmConfig, SwarmMetrics, MAX_SYNC_FRAME_BYTES,
    PLANET_SYNC_ALPN,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct TestPeer {
    endpoint: Endpoint,
    lookup: MemoryLookup,
    doc: Arc<LoroDoc>,
    metrics: Arc<SwarmMetrics>,
    router: Router,
    gossip: iroh_gossip::Gossip,
}

async fn create_test_peer(doc: Arc<LoroDoc>, config: &SwarmConfig) -> TestPeer {
    let lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("bind local endpoint");
    let metrics = Arc::new(SwarmMetrics::default());
    let (gossip, router) = spawn_gossip_and_router(
        endpoint.clone(),
        Arc::clone(&doc),
        config,
        Arc::clone(&metrics),
    );
    TestPeer {
        endpoint,
        lookup,
        doc,
        metrics,
        router,
        gossip,
    }
}

fn wire_all_lookups(peers: &[TestPeer]) {
    let addrs: Vec<EndpointAddr> = peers.iter().map(|p| p.endpoint.addr()).collect();
    for p in peers {
        for addr in &addrs {
            if addr.id != p.endpoint.id() {
                p.lookup.add_endpoint_info(addr.clone());
            }
        }
    }
}

async fn wait_for_prop(doc: &LoroDoc, key: &str, expected: i64, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let LoroValue::Map(map) = doc.get_map("props").get_deep_value() {
            if map.get(key) == Some(&LoroValue::I64(expected)) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    false
}

#[test]
fn avatar_frame_roundtrip() {
    let origin = SecretKey::from_bytes(&[7u8; 32]).public();
    let frame = AvatarFrame {
        origin,
        pos: [1.0, 2.0, 3.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        tick: 99,
    };
    let encoded = frame.encode();
    assert_eq!(encoded.len(), 65);
    let decoded = AvatarFrame::decode(&encoded[1..]).expect("valid 64B payload");
    assert_eq!(decoded, frame);
    assert!(AvatarFrame::decode(&encoded[1..60]).is_none());
}

#[tokio::test]
async fn eight_peer_swarm_joins_and_converges_via_unicast_sync() {
    let config = SwarmConfig {
        anti_entropy_interval: Duration::from_secs(2),
        sync_retry_backoff: Duration::from_millis(150),
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let host_doc = init_host_doc().unwrap();
    host_doc
        .get_map("props")
        .insert("host_initial", 777_i64)
        .unwrap();
    host_doc.commit();

    let mut peers = Vec::with_capacity(8);
    peers.push(create_test_peer(host_doc, &config).await);
    for _ in 1..8 {
        peers.push(create_test_peer(Arc::new(LoroDoc::new()), &config).await);
    }
    wire_all_lookups(&peers);

    let host_id = peers[0].endpoint.id();
    let shutdown = CancellationToken::new();
    let mut tasks = Vec::new();

    // Start host first.
    {
        let (sender, receiver) = peers[0]
            .gossip
            .subscribe(config.topic, vec![])
            .await
            .unwrap()
            .split();
        tasks.push(tokio::spawn(run_planet_swarm(
            "host",
            peers[0].endpoint.clone(),
            vec![],
            Arc::clone(&peers[0].doc),
            sender,
            receiver,
            config.clone(),
            Arc::clone(&peers[0].metrics),
            shutdown.clone(),
        )));
    }

    // Join 7 peers using unicast QUIC sync to bootstrap peer (host).
    for peer in peers.iter().skip(1) {
        let bootstrap = vec![host_id];
        let (sender, receiver) = peer
            .gossip
            .subscribe(config.topic, bootstrap.clone())
            .await
            .unwrap()
            .split();
        tasks.push(tokio::spawn(run_planet_swarm(
            "joiner",
            peer.endpoint.clone(),
            bootstrap,
            Arc::clone(&peer.doc),
            sender,
            receiver,
            config.clone(),
            Arc::clone(&peer.metrics),
            shutdown.clone(),
        )));
    }

    // All 7 joiners should receive host_initial via unicast QUIC sync.
    for (idx, peer) in peers.iter().enumerate().skip(1) {
        assert!(
            wait_for_prop(&peer.doc, "host_initial", 777, Duration::from_secs(10)).await,
            "peer {idx} should receive host_initial via unicast sync"
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while peer.metrics.unicast_syncs_initiated.load(Ordering::Relaxed) == 0
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            peer.metrics.unicast_syncs_initiated.load(Ordering::Relaxed) >= 1,
            "peer {idx} should have initiated unicast QUIC sync"
        );
    }
    // Because `PlanetSyncHandler` caps concurrent inbound syncs at
    // `MAX_CONCURRENT_INBOUND_SYNCS` (4), simultaneous joiners that hit
    // `sync-busy` on the host legitimately fall back to syncing from an
    // already-synced `NeighborUp` peer. Verify both that the host served
    // initial sync(s) and that the swarm served at least 7 unicast syncs total.
    let total_served = || -> u64 {
        peers
            .iter()
            .map(|p| p.metrics.unicast_syncs_served.load(Ordering::Relaxed))
            .sum()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while (peers[0]
        .metrics
        .unicast_syncs_served
        .load(Ordering::Relaxed)
        == 0
        || total_served() < 7)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let host_served = peers[0]
        .metrics
        .unicast_syncs_served
        .load(Ordering::Relaxed);
    let swarm_served = total_served();
    assert!(
        host_served >= 1,
        "host should have served at least one unicast sync (served={host_served})"
    );
    assert!(
        swarm_served >= 7,
        "swarm should have served unicast syncs to all 7 joiners (total_served={swarm_served}, host_served={host_served})"
    );

    // Every peer makes a unique edit; all 8 peers should converge.
    for (idx, peer) in peers.iter().enumerate() {
        peer.doc
            .get_map("props")
            .insert(&format!("peer_{idx}"), idx as i64)
            .unwrap();
        peer.doc.commit();
    }

    for (receiver_idx, peer) in peers.iter().enumerate() {
        for author_idx in 0..8 {
            assert!(
                wait_for_prop(
                    &peer.doc,
                    &format!("peer_{author_idx}"),
                    author_idx as i64,
                    Duration::from_secs(10),
                )
                .await,
                "peer {receiver_idx} missing edit from peer {author_idx}"
            );
        }
    }

    shutdown.cancel();
    for task in tasks {
        let _ = task.await;
    }
    for peer in peers {
        let _ = peer.router.shutdown().await;
    }
}

#[tokio::test]
async fn dropped_gossip_diffs_recovered_by_anti_entropy_vv_sync() {
    let config = SwarmConfig {
        anti_entropy_interval: Duration::from_millis(200),
        sync_retry_backoff: Duration::from_millis(100),
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let peer_a = create_test_peer(init_host_doc().unwrap(), &config).await;
    let peer_b = create_test_peer(Arc::new(LoroDoc::new()), &config).await;
    peer_a.lookup.add_endpoint_info(peer_b.endpoint.addr());
    peer_b.lookup.add_endpoint_info(peer_a.endpoint.addr());

    let shutdown = CancellationToken::new();

    let (sender_a, receiver_a) = peer_a
        .gossip
        .subscribe(config.topic, vec![])
        .await
        .unwrap()
        .split();
    let task_a = tokio::spawn(run_planet_swarm(
        "host",
        peer_a.endpoint.clone(),
        vec![],
        Arc::clone(&peer_a.doc),
        sender_a,
        receiver_a,
        config.clone(),
        Arc::clone(&peer_a.metrics),
        shutdown.clone(),
    ));

    let a_id = peer_a.endpoint.id();
    let (sender_b, receiver_b) = peer_b
        .gossip
        .subscribe(config.topic, vec![a_id])
        .await
        .unwrap()
        .split();
    let task_b = tokio::spawn(run_planet_swarm(
        "joiner",
        peer_b.endpoint.clone(),
        vec![a_id],
        Arc::clone(&peer_b.doc),
        sender_b,
        receiver_b,
        config.clone(),
        Arc::clone(&peer_b.metrics),
        shutdown.clone(),
    ));

    // Wait for initial sync.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while peer_b
        .metrics
        .unicast_syncs_initiated
        .load(Ordering::Relaxed)
        == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Simulate a dropped gossip diff: import an update into peer_a without firing
    // subscribe_local_update (so it is never broadcast over gossip).
    let detached = LoroDoc::new();
    detached
        .get_map("props")
        .insert("dropped_diff_prop", 1234_i64)
        .unwrap();
    detached.commit();
    let raw_update = detached.export(ExportMode::all_updates()).unwrap();
    peer_a.doc.import(&raw_update).unwrap();

    // Anti-entropy version-vector sync must reconcile peer_b with peer_a.
    assert!(
        wait_for_prop(
            &peer_b.doc,
            "dropped_diff_prop",
            1234,
            Duration::from_secs(5)
        )
        .await,
        "peer B should recover dropped gossip diff via anti-entropy unicast sync"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while peer_b.metrics.anti_entropy_syncs.load(Ordering::Relaxed) == 0
        && peer_a.metrics.anti_entropy_syncs.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        peer_b.metrics.anti_entropy_syncs.load(Ordering::Relaxed) >= 1
            || peer_a.metrics.anti_entropy_syncs.load(Ordering::Relaxed) >= 1,
        "anti-entropy counter should increment"
    );

    shutdown.cancel();
    let _ = task_a.await;
    let _ = task_b.await;
    let _ = peer_a.router.shutdown().await;
    let _ = peer_b.router.shutdown().await;
}

#[tokio::test]
async fn bootstrap_disconnect_falls_back_to_neighbor_up_peer() {
    let config = SwarmConfig {
        anti_entropy_interval: Duration::from_secs(30),
        sync_retry_backoff: Duration::from_millis(100),
        sync_timeout: Duration::from_millis(400),
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    // Peer 0 is the dead bootstrap peer; Peer 1 is a live swarm member holding world state.
    let dead_bootstrap = create_test_peer(Arc::new(LoroDoc::new()), &config).await;
    let dead_id = dead_bootstrap.endpoint.id();
    let dead_addr = dead_bootstrap.endpoint.addr();
    // Shut down dead_bootstrap immediately so unicast sync to it fails.
    dead_bootstrap.router.shutdown().await.unwrap();

    let live_doc = init_host_doc().unwrap();
    live_doc
        .get_map("props")
        .insert("from_fallback_neighbor", 555_i64)
        .unwrap();
    live_doc.commit();
    let live_peer = create_test_peer(live_doc, &config).await;
    let joiner = create_test_peer(Arc::new(LoroDoc::new()), &config).await;

    live_peer.lookup.add_endpoint_info(joiner.endpoint.addr());
    joiner.lookup.add_endpoint_info(dead_addr);
    joiner.lookup.add_endpoint_info(live_peer.endpoint.addr());

    let shutdown = CancellationToken::new();

    let (sender_live, receiver_live) = live_peer
        .gossip
        .subscribe(config.topic, vec![])
        .await
        .unwrap()
        .split();
    let live_task = tokio::spawn(run_planet_swarm(
        "host",
        live_peer.endpoint.clone(),
        vec![],
        Arc::clone(&live_peer.doc),
        sender_live,
        receiver_live,
        config.clone(),
        Arc::clone(&live_peer.metrics),
        shutdown.clone(),
    ));

    // Joiner has dead_id first in bootstrap_peers, and live_peer second so gossip connects
    // to live_peer and emits NeighborUp(live_peer).
    let bootstrap = vec![dead_id, live_peer.endpoint.id()];
    let (sender_j, receiver_j) = joiner
        .gossip
        .subscribe(config.topic, bootstrap.clone())
        .await
        .unwrap()
        .split();
    let joiner_task = tokio::spawn(run_planet_swarm(
        "joiner",
        joiner.endpoint.clone(),
        bootstrap,
        Arc::clone(&joiner.doc),
        sender_j,
        receiver_j,
        config.clone(),
        Arc::clone(&joiner.metrics),
        shutdown.clone(),
    ));

    assert!(
        wait_for_prop(
            &joiner.doc,
            "from_fallback_neighbor",
            555,
            Duration::from_secs(10),
        )
        .await,
        "joiner should fall back to NeighborUp peer when bootstrap peer is disconnected"
    );
    assert!(
        joiner.metrics.unicast_sync_failures.load(Ordering::Relaxed) >= 1,
        "initial bootstrap sync failure should be recorded"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while joiner
        .metrics
        .unicast_syncs_initiated
        .load(Ordering::Relaxed)
        == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        joiner
            .metrics
            .unicast_syncs_initiated
            .load(Ordering::Relaxed)
            >= 1,
        "fallback unicast sync should succeed"
    );

    shutdown.cancel();
    let _ = joiner_task.await;
    let _ = live_task.await;
    let _ = joiner.router.shutdown().await;
    let _ = live_peer.router.shutdown().await;
}

#[tokio::test]
async fn oversized_and_malformed_sync_frames_rejected_without_panicking() {
    let config = SwarmConfig {
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let host_doc = init_host_doc().unwrap();
    host_doc
        .get_map("props")
        .insert("still_healthy", 42_i64)
        .unwrap();
    host_doc.commit();
    let host = create_test_peer(host_doc, &config).await;
    let host_addr = host.endpoint.addr();

    // 1. Send oversized u32::MAX frame on PLANET_SYNC_ALPN.
    let bad_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let conn1 = bad_ep
        .connect(host_addr.clone(), PLANET_SYNC_ALPN)
        .await
        .unwrap();
    let (mut send1, _recv1) = conn1.open_bi().await.unwrap();
    send1.write_u32(u32::MAX).await.unwrap();
    let _ = send1.flush().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.metrics.sync_oversized_rejected.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        host.metrics.sync_oversized_rejected.load(Ordering::Relaxed) >= 1,
        "oversized sync frame should be rejected before allocation"
    );
    conn1.close(0u32.into(), b"done");

    // 2. Send malformed VersionVector bytes on PLANET_SYNC_ALPN.
    let conn2 = bad_ep
        .connect(host_addr.clone(), PLANET_SYNC_ALPN)
        .await
        .unwrap();
    let (mut send2, _recv2) = conn2.open_bi().await.unwrap();
    write_sync_frame(&mut send2, &[0xDE, 0xAD, 0xBE, 0xEF], MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.metrics.sync_import_errors.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        host.metrics.sync_import_errors.load(Ordering::Relaxed) >= 1,
        "malformed sync payload should be rejected without panicking"
    );
    conn2.close(0u32.into(), b"done");

    // 3. Legitimate unicast sync still succeeds cleanly.
    let good_doc = LoroDoc::new();
    let good_metrics = SwarmMetrics::default();
    sync_with_peer(
        &bad_ep,
        host_addr,
        &good_doc,
        MAX_SYNC_FRAME_BYTES,
        &good_metrics,
    )
    .await
    .expect("legitimate unicast sync should succeed");
    assert!(
        wait_for_prop(&good_doc, "still_healthy", 42, Duration::from_secs(2)).await,
        "legitimate peer should receive host state after bad peers"
    );

    bad_ep.close().await;
    let _ = host.router.shutdown().await;
}

#[derive(Debug, Clone)]
struct StallingSyncHandler {
    stall_duration: Duration,
    accepted: Arc<Notify>,
    shutdown: CancellationToken,
}

impl ProtocolHandler for StallingSyncHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Ok((_send, _recv)) = conn.accept_bi().await {
            self.accepted.notify_waiters();
            tokio::select! {
                _ = tokio::time::sleep(self.stall_duration) => {}
                _ = self.shutdown.cancelled() => {}
            }
        }
        Ok(())
    }
}

async fn wait_for_prop_fast(doc: &LoroDoc, key: &str, expected: i64, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let LoroValue::Map(map) = doc.get_map("props").get_deep_value() {
            if map.get(key) == Some(&LoroValue::I64(expected)) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

#[tokio::test]
async fn stalled_sync_peer_does_not_block_gossip_and_times_out() {
    let sync_timeout = Duration::from_millis(800);
    let stall_duration = Duration::from_secs(3);
    let config = SwarmConfig {
        anti_entropy_interval: Duration::from_millis(150),
        sync_retry_backoff: Duration::from_millis(100),
        sync_timeout,
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let shutdown = CancellationToken::new();
    let accepted = Arc::new(Notify::new());

    // Host runs normal iroh-gossip alongside a stalled PLANET_SYNC_ALPN handler.
    let host_lookup = MemoryLookup::new();
    let host_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .address_lookup(host_lookup.clone())
        .bind()
        .await
        .expect("bind stalling host endpoint");
    let host_gossip = iroh_gossip::Gossip::builder()
        .max_message_size(config.max_gossip_message_size)
        .spawn(host_ep.clone());
    let stalling_handler = StallingSyncHandler {
        stall_duration,
        accepted: Arc::clone(&accepted),
        shutdown: shutdown.clone(),
    };
    let host_router = Router::builder(host_ep.clone())
        .accept(iroh_gossip::ALPN, host_gossip.clone())
        .accept(PLANET_SYNC_ALPN, stalling_handler)
        .spawn();
    // Use an empty doc so live gossip diffs have no missing causal ancestor commits
    // while the unicast bootstrap sync is intentionally stalled.
    let host_doc = Arc::new(LoroDoc::new());
    let host_metrics = Arc::new(SwarmMetrics::default());

    let joiner = create_test_peer(Arc::new(LoroDoc::new()), &config).await;
    host_lookup.add_endpoint_info(joiner.endpoint.addr());
    joiner.lookup.add_endpoint_info(host_ep.addr());

    let (sender_h, receiver_h) = host_gossip
        .subscribe(config.topic, vec![])
        .await
        .unwrap()
        .split();
    let host_task = tokio::spawn(run_planet_swarm(
        "host",
        host_ep.clone(),
        vec![],
        Arc::clone(&host_doc),
        sender_h,
        receiver_h,
        config.clone(),
        Arc::clone(&host_metrics),
        shutdown.clone(),
    ));

    let host_id = host_ep.id();
    let (sender_j, receiver_j) = joiner
        .gossip
        .subscribe(config.topic, vec![host_id])
        .await
        .unwrap()
        .split();
    let joiner_task = tokio::spawn(run_planet_swarm(
        "joiner",
        joiner.endpoint.clone(),
        vec![host_id],
        Arc::clone(&joiner.doc),
        sender_j,
        receiver_j,
        config.clone(),
        Arc::clone(&joiner.metrics),
        shutdown.clone(),
    ));

    // 1. Wait for joiner's initial bootstrap sync to stall on PLANET_SYNC_ALPN.
    tokio::time::timeout(Duration::from_secs(5), accepted.notified())
        .await
        .expect("joiner should initiate bootstrap sync");
    let first_sync_start = tokio::time::Instant::now();

    // Allow host's gossip actor to finish adding joiner to its active view while
    // joiner's bootstrap sync remains stalled (700ms remaining before sync_timeout).
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Broadcast a live CRDT diff over gossip while the bootstrap sync is stalled.
    let gossip_sent_1 = tokio::time::Instant::now();
    host_doc
        .get_map("props")
        .insert("live_gossip_during_bootstrap_stall", 999_i64)
        .unwrap();
    host_doc.commit();

    assert!(
        wait_for_prop_fast(
            &joiner.doc,
            "live_gossip_during_bootstrap_stall",
            999,
            Duration::from_secs(4),
        )
        .await,
        "joiner should receive live gossip diff while bootstrap sync is stalled"
    );
    let latency_1 = gossip_sent_1.elapsed();
    eprintln!("[BENCH] gossip latency during stalled bootstrap sync: {latency_1:?}");
    assert!(
        latency_1 < Duration::from_millis(350),
        "gossip delivery during stalled bootstrap sync took {latency_1:?}, expected < 350ms"
    );

    // Wait for the stalled bootstrap sync to fail at config.sync_timeout.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while joiner.metrics.unicast_sync_failures.load(Ordering::Relaxed) < 1
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let first_fail_elapsed = first_sync_start.elapsed();
    assert!(
        joiner.metrics.unicast_sync_failures.load(Ordering::Relaxed) >= 1,
        "stalled bootstrap sync should fail and increment unicast_sync_failures"
    );
    assert!(
        first_fail_elapsed < Duration::from_millis(1500),
        "bootstrap sync should fail at sync_timeout ({sync_timeout:?}), took {first_fail_elapsed:?}"
    );

    // 2. Wait for an in-loop sync (retry / anti-entropy) to stall on PLANET_SYNC_ALPN.
    tokio::time::timeout(Duration::from_secs(5), accepted.notified())
        .await
        .expect("joiner should initiate an in-loop retry/anti-entropy sync");
    let second_sync_start = tokio::time::Instant::now();

    let gossip_sent_2 = tokio::time::Instant::now();
    host_doc
        .get_map("props")
        .insert("live_gossip_during_in_loop_stall", 1000_i64)
        .unwrap();
    host_doc.commit();

    assert!(
        wait_for_prop_fast(
            &joiner.doc,
            "live_gossip_during_in_loop_stall",
            1000,
            Duration::from_secs(4),
        )
        .await,
        "joiner should receive live gossip diff while in-loop sync is stalled"
    );
    let latency_2 = gossip_sent_2.elapsed();
    eprintln!("[BENCH] gossip latency during stalled in-loop sync: {latency_2:?}");
    assert!(
        latency_2 < Duration::from_millis(350),
        "gossip delivery during stalled in-loop sync took {latency_2:?}, expected < 350ms"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while joiner.metrics.unicast_sync_failures.load(Ordering::Relaxed) < 2
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second_fail_elapsed = second_sync_start.elapsed();
    assert!(
        joiner.metrics.unicast_sync_failures.load(Ordering::Relaxed) >= 2,
        "stalled in-loop sync should time out at config.sync_timeout"
    );
    assert!(
        second_fail_elapsed < Duration::from_millis(1500),
        "in-loop sync should fail at sync_timeout ({sync_timeout:?}), took {second_fail_elapsed:?}"
    );

    shutdown.cancel();
    let _ = joiner_task.await;
    let _ = host_task.await;
    let _ = joiner.router.shutdown().await;
    let _ = host_router.shutdown().await;
}

#[tokio::test]
async fn inbound_sync_handler_enforces_timeout_and_concurrency_limit() {
    // Use a timeout with enough headroom above 4 QUIC handshakes on loaded
    // Windows CI runners so the first stalled handler cannot time out and
    // release its permit before the 5th connection arrives.
    let sync_timeout = Duration::from_millis(1200);
    let config = SwarmConfig {
        sync_timeout,
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let host_doc = init_host_doc().unwrap();
    host_doc
        .get_map("props")
        .insert("after_stall", 888_i64)
        .unwrap();
    host_doc.commit();
    let host = create_test_peer(host_doc, &config).await;
    let host_addr = host.endpoint.addr();

    let client_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();

    // Open 4 stalled connections concurrently to occupy all 4 inbound permits.
    let mut open_tasks = Vec::with_capacity(4);
    for _ in 0..4 {
        let ep = client_ep.clone();
        let addr = host_addr.clone();
        open_tasks.push(tokio::spawn(async move {
            let conn = ep.connect(addr, PLANET_SYNC_ALPN).await.unwrap();
            let (send, recv) = conn.open_bi().await.unwrap();
            (conn, (send, recv))
        }));
    }
    let mut stalled_conns = Vec::with_capacity(4);
    let mut stalled_streams = Vec::with_capacity(4);
    for task in open_tasks {
        let (conn, stream) = task.await.unwrap();
        stalled_conns.push(conn);
        stalled_streams.push(stream);
    }

    // Give host a moment to accept all 4 connections and acquire permits.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 5th concurrent inbound connection must be rejected promptly due to concurrency cap
    // (well before sync_timeout elapses).
    let excess_doc = LoroDoc::new();
    let excess_metrics = SwarmMetrics::default();
    let excess_res = tokio::time::timeout(
        Duration::from_millis(600),
        sync_with_peer(
            &client_ep,
            host_addr.clone(),
            &excess_doc,
            MAX_SYNC_FRAME_BYTES,
            &excess_metrics,
        ),
    )
    .await;
    assert!(
        matches!(excess_res, Ok(Err(_))),
        "5th concurrent inbound sync should be rejected immediately, got: {excess_res:?}"
    );

    // Wait for the 4 stalled handlers to hit sync_timeout and release their semaphore permits.
    tokio::time::sleep(sync_timeout + Duration::from_millis(300)).await;

    // Legitimate sync must now succeed cleanly.
    let good_doc = LoroDoc::new();
    let good_metrics = SwarmMetrics::default();
    sync_with_peer(
        &client_ep,
        host_addr,
        &good_doc,
        MAX_SYNC_FRAME_BYTES,
        &good_metrics,
    )
    .await
    .expect("legitimate sync should succeed after stalled handlers time out");
    assert!(
        wait_for_prop(&good_doc, "after_stall", 888, Duration::from_secs(2)).await,
        "client should receive host state after stalled handlers release permits"
    );

    drop(stalled_streams);
    for conn in stalled_conns {
        conn.close(0u32.into(), b"done");
    }
    client_ep.close().await;
    let _ = host.router.shutdown().await;
}

#[tokio::test]
async fn responder_handles_empty_and_malformed_peer_deltas() {
    let config = SwarmConfig {
        enable_avatar_sim: false,
        enable_edit_sim: false,
        ..Default::default()
    };

    let host_doc = init_host_doc().unwrap();
    host_doc
        .get_map("props")
        .insert("responder_ok", 99_i64)
        .unwrap();
    host_doc.commit();
    let host = create_test_peer(host_doc, &config).await;
    let host_addr = host.endpoint.addr();

    let client_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();

    // 1. Send valid VersionVector followed by an empty delta (no-op).
    let empty_vv = LoroDoc::new().oplog_vv().encode();
    let conn_empty = client_ep
        .connect(host_addr.clone(), PLANET_SYNC_ALPN)
        .await
        .unwrap();
    let (mut send_empty, mut recv_empty) = conn_empty.open_bi().await.unwrap();
    write_sync_frame(&mut send_empty, &empty_vv, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    let _host_vv = read_sync_frame(&mut recv_empty, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    let _host_delta = read_sync_frame(&mut recv_empty, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    write_sync_frame(&mut send_empty, &[], MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    let _ = send_empty.finish();
    let _ = recv_empty.read_to_end(0).await;
    conn_empty.close(0u32.into(), b"empty-delta-done");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.metrics.unicast_syncs_served.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        host.metrics.unicast_syncs_served.load(Ordering::Relaxed),
        1,
        "empty delta should be accepted as a no-op"
    );
    assert_eq!(
        host.metrics.sync_import_errors.load(Ordering::Relaxed),
        0,
        "empty delta should not record an import error"
    );

    // 2. Send valid VersionVector followed by malformed delta bytes.
    let conn_bad = client_ep
        .connect(host_addr.clone(), PLANET_SYNC_ALPN)
        .await
        .unwrap();
    let (mut send_bad, mut recv_bad) = conn_bad.open_bi().await.unwrap();
    write_sync_frame(&mut send_bad, &empty_vv, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    let _host_vv = read_sync_frame(&mut recv_bad, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    let _host_delta = read_sync_frame(&mut recv_bad, MAX_SYNC_FRAME_BYTES)
        .await
        .unwrap();
    write_sync_frame(
        &mut send_bad,
        &[0xDE, 0xAD, 0xBE, 0xEF],
        MAX_SYNC_FRAME_BYTES,
    )
    .await
    .unwrap();
    let _ = send_bad.finish();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.metrics.sync_import_errors.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        host.metrics.sync_import_errors.load(Ordering::Relaxed),
        1,
        "malformed peer delta should increment sync_import_errors"
    );
    assert_eq!(
        host.metrics.unicast_syncs_served.load(Ordering::Relaxed),
        1,
        "malformed peer delta should not increment unicast_syncs_served"
    );
    conn_bad.close(0u32.into(), b"bad-delta-done");

    // 3. Subsequent legitimate unicast sync still succeeds.
    let good_doc = LoroDoc::new();
    let good_metrics = SwarmMetrics::default();
    sync_with_peer(
        &client_ep,
        host_addr,
        &good_doc,
        MAX_SYNC_FRAME_BYTES,
        &good_metrics,
    )
    .await
    .expect("legitimate unicast sync should succeed after malformed delta");
    assert!(
        wait_for_prop(&good_doc, "responder_ok", 99, Duration::from_secs(2)).await,
        "legitimate peer should receive host state"
    );

    client_ep.close().await;
    let _ = host.router.shutdown().await;
}
