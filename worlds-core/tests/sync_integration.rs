use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{presets, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointId};
use iroh_gossip::{Gossip, TopicId};
use loro::{ExportMode, LoroDoc, VersionVector};
use tokio::io::AsyncWriteExt;
use worlds_core::{
    fetch_sync_from_peer, start_planet_swarm, PermissionFlags, SpawnObjectParams, SwarmHandle,
    SwarmRole, SyncConfig, SyncMetrics, SyncProtocolHandler, WorldCrdt, DEPRECATED_MSG_SYNC_REQ,
    PERM_DEFAULT_FULL, SYNC_ALPN,
};

const TEST_HOST_DID: &str = "did:key:zSyncIntegrationHost";

fn spawn_test_object(
    world: &WorldCrdt,
    asset_hash: &str,
    pos: [f32; 3],
    rot: [f32; 4],
    scale: [f32; 3],
) {
    world
        .spawn_object(
            SpawnObjectParams {
                parent: None,
                asset_hash,
                pos,
                rot,
                scale,
                creator_did: TEST_HOST_DID,
                owner_did: TEST_HOST_DID,
                group_id: None,
                permissions: PermissionFlags::new(PERM_DEFAULT_FULL),
            },
            None,
        )
        .unwrap();
}

/// Test peer bundle with local loopback iroh endpoint, router, gossip, and sync handler.
struct TestPeer {
    endpoint: Endpoint,
    gossip: Gossip,
    router: Router,
    doc: Arc<LoroDoc>,
    sync_metrics: Arc<SyncMetrics>,
}

impl TestPeer {
    async fn spawn(
        lookup: &MemoryLookup,
        doc: Arc<LoroDoc>,
        sync_config: SyncConfig,
    ) -> Self {
        let endpoint = Endpoint::builder(presets::Minimal)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("bind minimal endpoint");

        lookup.add_endpoint_info(endpoint.addr());

        let gossip = Gossip::builder().spawn(endpoint.clone());
        let sync_handler = SyncProtocolHandler::new(Arc::clone(&doc), sync_config);
        let sync_metrics = sync_handler.metrics();

        let router = Router::builder(endpoint.clone())
            .accept(iroh_gossip::ALPN, gossip.clone())
            .accept(SYNC_ALPN, sync_handler)
            .spawn();

        Self {
            endpoint,
            gossip,
            router,
            doc,
            sync_metrics,
        }
    }

    fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    async fn shutdown(self) {
        let _ = self.router.shutdown().await;
    }
}

/// Faulty sync handler that immediately drops/closes incoming sync connections.
#[derive(Debug, Clone)]
struct DroppingSyncHandler;

impl ProtocolHandler for DroppingSyncHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        if let Ok((mut send, _recv)) = connection.accept_bi().await {
            // Write a partial length header and abruptly close to simulate mid-stream drop.
            let _ = send.write_u32(1024).await;
            let _ = send.write_all(&[0u8; 16]).await;
        }
        connection.close(99u32.into(), b"simulated-drop");
        Ok(())
    }
}

/// Stalled sync handler that accepts connections and never responds (for timeout test).
#[derive(Debug, Clone)]
struct StalledSyncHandler;

impl ProtocolHandler for StalledSyncHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _stream = connection.accept_bi().await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    }
}

/// Build a `WorldCrdt` whose exported Loro snapshot is at least `min_bytes` bytes.
fn build_world_of_size(min_bytes: usize) -> WorldCrdt {
    let world = WorldCrdt::new(42, 64.0, TEST_HOST_DID).unwrap();
    let mut obj_idx = 0usize;
    loop {
        // Add batches of unique scene objects & terrain voxels so the snapshot is incompressible
        // enough to cross `min_bytes` rapidly while preserving Section 5 schema.
        for _ in 0..250 {
            let hash = format!(
                "blake3:{:016x}{:016x}{:016x}{:016x}",
                obj_idx.wrapping_mul(0x9e3779b97f4a7c15),
                obj_idx.wrapping_mul(0xbf58476d1ce4e5b9),
                obj_idx.wrapping_mul(0x94d049bb133111eb),
                obj_idx
            );
            spawn_test_object(
                &world,
                &hash,
                [obj_idx as f32, 1.0, -2.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
            );
            world
                .set_voxel(
                    [(obj_idx % 8) as i32, 0, (obj_idx / 8) as i32],
                    [(obj_idx % 16) as u8, ((obj_idx / 16) % 16) as u8, 1],
                    (obj_idx % 100) as u16,
                    255,
                    None,
                )
                .unwrap();
            obj_idx += 1;
        }
        let snap_len = world.doc.export(ExportMode::Snapshot).unwrap().len();
        if snap_len >= min_bytes {
            break;
        }
    }
    world
}

/// Acceptance Criterion 1:
/// In a 30-peer swarm with a 1 MB LoroDoc, one peer join sends 1 snapshot (O(S))
/// and triggers 0 existing-peer `doc.import()` calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_30_peer_swarm_1mb_snapshot_join_single_transfer_zero_existing_imports() {
    let topic = TopicId::from_bytes([11u8; 32]);
    let lookup = MemoryLookup::new();
    let sync_config = SyncConfig {
        stream_timeout: Duration::from_secs(15),
        ..SyncConfig::default()
    };

    let seed_world = build_world_of_size(1_000_000);
    let snapshot_bytes = seed_world.doc.export(ExportMode::Snapshot).unwrap();
    assert!(
        snapshot_bytes.len() >= 1_000_000,
        "expected >= 1 MB snapshot, got {} bytes",
        snapshot_bytes.len()
    );
    let expected_value = seed_world.doc.get_deep_value();

    // Spawn 29 existing peers already holding the 1 MB LoroDoc.
    let mut existing_peers: Vec<TestPeer> = Vec::with_capacity(29);
    let mut existing_swarms: Vec<SwarmHandle> = Vec::with_capacity(29);

    for i in 0..29 {
        let doc = Arc::new(LoroDoc::new());
        doc.import(&snapshot_bytes).unwrap();
        let peer = TestPeer::spawn(&lookup, doc, sync_config.clone()).await;

        let bootstrap = if i == 0 {
            vec![]
        } else {
            vec![existing_peers[0].id()]
        };

        // Start existing peers as Host role on gossip so they don't re-sync during test setup
        // (they already hold the 1 MB snapshot).
        let swarm = start_planet_swarm(
            SwarmRole::Host,
            peer.endpoint.clone(),
            &peer.gossip,
            topic,
            bootstrap,
            Arc::clone(&peer.doc),
            sync_config.clone(),
        )
        .await
        .expect("start existing swarm peer");

        existing_peers.push(peer);
        existing_swarms.push(swarm);
    }

    // Give gossip a brief moment to settle mesh connections.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Verify baseline: 0 syncs served, 0 gossip imports on all 29 existing peers.
    for (idx, p) in existing_peers.iter().enumerate() {
        assert_eq!(p.sync_metrics.total_syncs_served(), 0, "peer {idx} baseline");
        assert_eq!(
            existing_swarms[idx].metrics.total_doc_imports(),
            0,
            "peer {idx} import baseline"
        );
    }

    // Peer #30 joins the 29-peer swarm with an empty LoroDoc.
    let joiner_doc = Arc::new(LoroDoc::new());
    let joiner = TestPeer::spawn(&lookup, Arc::clone(&joiner_doc), sync_config.clone()).await;
    let joiner_swarm = start_planet_swarm(
        SwarmRole::Joiner,
        joiner.endpoint.clone(),
        &joiner.gossip,
        topic,
        vec![existing_peers[0].id()],
        Arc::clone(&joiner.doc),
        sync_config.clone(),
    )
    .await
    .expect("30th peer join and direct QUIC sync");

    let sync_res = joiner_swarm
        .sync_result
        .as_ref()
        .expect("joiner should have SyncResult");
    assert!(sync_res.sent_empty_vv);
    assert_eq!(sync_res.payload.len(), snapshot_bytes.len());

    // Wait briefly to confirm no delayed gossip storms occur.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Assert: Joiner converged to the exact 1 MB LoroDoc state.
    assert_eq!(joiner_doc.get_deep_value(), expected_value);
    assert_eq!(joiner_swarm.metrics.sync_imports(), 1);

    // Assert: Exactly 1 snapshot transferred across the entire 29-peer existing swarm,
    // and 0 existing-peer doc.import() calls!
    let total_snapshots_served: usize = existing_peers
        .iter()
        .map(|p| p.sync_metrics.snapshots_served())
        .sum();
    let total_deltas_served: usize = existing_peers
        .iter()
        .map(|p| p.sync_metrics.deltas_served())
        .sum();
    let total_existing_imports: usize = existing_swarms
        .iter()
        .map(|s| s.metrics.total_doc_imports())
        .sum();
    let total_bytes_sent: usize = existing_peers
        .iter()
        .map(|p| p.sync_metrics.bytes_sent())
        .sum();

    assert_eq!(
        total_snapshots_served, 1,
        "expected exactly 1 snapshot served (O(S)), got {total_snapshots_served}"
    );
    assert_eq!(total_deltas_served, 0);
    assert_eq!(
        total_existing_imports, 0,
        "expected 0 existing-peer doc.import() calls, got {total_existing_imports}"
    );
    assert_eq!(
        total_bytes_sent,
        snapshot_bytes.len(),
        "expected O(S) bytes sent, got {total_bytes_sent}"
    );

    drop(joiner_swarm);
    joiner.shutdown().await;
    drop(existing_swarms);
    for peer in existing_peers {
        peer.shutdown().await;
    }
}

/// Acceptance Criterion 2:
/// A reconnecting peer that already holds 95% of world history receives only the delta bytes
/// after sending its VersionVector.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_reconnecting_peer_95_percent_history_receives_only_delta() {
    let topic = TopicId::from_bytes([22u8; 32]);
    let lookup = MemoryLookup::new();
    let sync_config = SyncConfig::default();

    let host_world = WorldCrdt::new(99, 64.0, TEST_HOST_DID).unwrap();
    // 190 edits (95% of 200 total edits)
    for i in 0..190usize {
        spawn_test_object(
            &host_world,
            &format!("blake3:base_asset_{i:04}_padding_data_to_make_snapshot_meaningful"),
            [i as f32, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        );
    }

    // Reconnecting peer saved this 95% state before disconnecting.
    let base_snapshot = host_world.doc.export(ExportMode::Snapshot).unwrap();
    let reconnecting_doc = Arc::new(LoroDoc::new());
    reconnecting_doc.import(&base_snapshot).unwrap();

    // Host receives 10 more edits (5% of history) while the peer was offline.
    for i in 190..200usize {
        spawn_test_object(
            &host_world,
            &format!("blake3:delta_asset_{i:04}_new"),
            [i as f32, 5.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        );
    }

    let full_snapshot = host_world.doc.export(ExportMode::Snapshot).unwrap();
    let host_doc = Arc::new(host_world.doc);
    let host = TestPeer::spawn(&lookup, Arc::clone(&host_doc), sync_config.clone()).await;
    let _host_swarm = start_planet_swarm(
        SwarmRole::Host,
        host.endpoint.clone(),
        &host.gossip,
        topic,
        vec![],
        Arc::clone(&host.doc),
        sync_config.clone(),
    )
    .await
    .unwrap();

    // Reconnecting peer rejoins with its 95% doc.
    let reconnector = TestPeer::spawn(&lookup, Arc::clone(&reconnecting_doc), sync_config.clone()).await;
    let reconnector_swarm = start_planet_swarm(
        SwarmRole::Joiner,
        reconnector.endpoint.clone(),
        &reconnector.gossip,
        topic,
        vec![host.id()],
        Arc::clone(&reconnector.doc),
        sync_config.clone(),
    )
    .await
    .unwrap();

    let sync_res = reconnector_swarm.sync_result.as_ref().unwrap();
    assert!(
        !sync_res.sent_empty_vv,
        "reconnecting peer must send non-empty VersionVector"
    );
    assert_eq!(host.sync_metrics.snapshots_served(), 0);
    assert_eq!(host.sync_metrics.deltas_served(), 1);
    assert!(
        sync_res.payload.len() < full_snapshot.len() / 4,
        "expected delta ({} B) to be much smaller than full snapshot ({} B)",
        sync_res.payload.len(),
        full_snapshot.len()
    );
    assert_eq!(reconnecting_doc.get_deep_value(), host_doc.get_deep_value());

    drop(reconnector_swarm);
    drop(_host_swarm);
    reconnector.shutdown().await;
    host.shutdown().await;
}

/// Acceptance Criterion 3:
/// Concurrent edits committed on other peers during a slow snapshot transfer appear in the
/// joiner's LoroDoc after the buffered gossip diffs drain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_concurrent_edits_during_slow_snapshot_transfer_converge_via_buffered_diffs() {
    let topic = TopicId::from_bytes([33u8; 32]);
    let lookup = MemoryLookup::new();

    let host_world = WorldCrdt::new(7, 50.0, TEST_HOST_DID).unwrap();
    spawn_test_object(
        &host_world,
        "blake3:initial_tree",
        [0.0, 50.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );
    let initial_snap = host_world.doc.export(ExportMode::Snapshot).unwrap();
    let host_doc = Arc::new(host_world.doc);

    // Host has a 450 ms outbound delay to simulate a slow snapshot transfer.
    let slow_host_cfg = SyncConfig {
        outbound_delay: Some(Duration::from_millis(450)),
        ..SyncConfig::default()
    };
    let host = TestPeer::spawn(&lookup, Arc::clone(&host_doc), slow_host_cfg.clone()).await;
    let _host_swarm = start_planet_swarm(
        SwarmRole::Host,
        host.endpoint.clone(),
        &host.gossip,
        topic,
        vec![],
        Arc::clone(&host.doc),
        slow_host_cfg,
    )
    .await
    .unwrap();

    // Peer B joins first so it is an active editor in the gossip swarm.
    let peer_b_doc = Arc::new(LoroDoc::new());
    peer_b_doc.import(&initial_snap).unwrap();
    let peer_b = TestPeer::spawn(&lookup, Arc::clone(&peer_b_doc), SyncConfig::default()).await;
    let _peer_b_swarm = start_planet_swarm(
        SwarmRole::Host,
        peer_b.endpoint.clone(),
        &peer_b.gossip,
        topic,
        vec![host.id()],
        Arc::clone(&peer_b.doc),
        SyncConfig::default(),
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Joiner starts joining (will take >= 450 ms for the slow snapshot stream).
    let joiner_doc = Arc::new(LoroDoc::new());
    let joiner = TestPeer::spawn(&lookup, Arc::clone(&joiner_doc), SyncConfig::default()).await;
    let joiner_ep = joiner.endpoint.clone();
    let joiner_gossip = joiner.gossip.clone();
    let joiner_doc_clone = Arc::clone(&joiner.doc);
    let host_id = host.id();

    let join_task = tokio::spawn(async move {
        start_planet_swarm(
            SwarmRole::Joiner,
            joiner_ep,
            &joiner_gossip,
            topic,
            vec![host_id],
            joiner_doc_clone,
            SyncConfig::default(),
        )
        .await
    });

    // While the snapshot transfer is in flight, Peer B commits 3 concurrent edits over gossip.
    tokio::time::sleep(Duration::from_millis(150)).await;
    for k in 1..=3 {
        let terrain = peer_b_doc.get_map("terrain");
        terrain.insert(&format!("mid_sync_edit_{k}"), k as i64).unwrap();
        peer_b_doc.commit();
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let joiner_swarm = join_task.await.unwrap().expect("joiner sync completed");

    // Allow any final gossip hop to settle if still in transit.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Verify all 3 mid-transfer edits are present in Joiner's doc.
    let joiner_terrain = joiner_doc.get_map("terrain").get_deep_value();
    let terrain_map = joiner_terrain.as_map().expect("terrain map");
    for k in 1..=3 {
        assert!(
            terrain_map.contains_key(&format!("mid_sync_edit_{k}")),
            "missing concurrent edit mid_sync_edit_{k} in joiner doc"
        );
    }
    assert!(
        joiner_swarm.metrics.buffered_diffs_drained() >= 1,
        "expected at least 1 buffered diff drained during slow sync, got {}",
        joiner_swarm.metrics.buffered_diffs_drained()
    );

    // Also verify post-sync live diff processing works seamlessly.
    let terrain = peer_b_doc.get_map("terrain");
    terrain.insert("post_sync_live_edit", 999_i64).unwrap();
    peer_b_doc.commit();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let joiner_terrain_after = joiner_doc.get_map("terrain").get_deep_value();
    assert!(
        joiner_terrain_after
            .as_map()
            .unwrap()
            .contains_key("post_sync_live_edit"),
        "post-sync live edit did not merge"
    );

    drop(joiner_swarm);
    drop(_peer_b_swarm);
    drop(_host_swarm);
    joiner.shutdown().await;
    peer_b.shutdown().await;
    host.shutdown().await;
}

/// Acceptance Criterion 4:
/// When the bootstrap peer drops before completing the snapshot stream, the joiner falls back
/// to another gossip neighbor and converges to the same LoroDoc state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bootstrap_peer_disconnect_falls_back_to_gossip_neighbor() {
    let topic = TopicId::from_bytes([44u8; 32]);
    let lookup = MemoryLookup::new();

    let world = WorldCrdt::new(1234, 80.0, TEST_HOST_DID).unwrap();
    spawn_test_object(
        &world,
        "blake3:fallback_monument",
        [10.0, 20.0, 30.0],
        [0.0, 0.0, 0.0, 1.0],
        [2.0, 2.0, 2.0],
    );
    let expected_value = world.doc.get_deep_value();
    let snap = world.doc.export(ExportMode::Snapshot).unwrap();

    // Bootstrap peer A: speaks gossip normally, but drops any SYNC_ALPN stream mid-transfer!
    let bootstrap_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    lookup.add_endpoint_info(bootstrap_ep.addr());
    let bootstrap_gossip = Gossip::builder().spawn(bootstrap_ep.clone());
    let bootstrap_router = Router::builder(bootstrap_ep.clone())
        .accept(iroh_gossip::ALPN, bootstrap_gossip.clone())
        .accept(SYNC_ALPN, DroppingSyncHandler)
        .spawn();
    let _bootstrap_topic = bootstrap_gossip.subscribe(topic, vec![]).await.unwrap();

    // Healthy neighbor peer B: joined to the gossip topic and serves real snapshots on SYNC_ALPN.
    let neighbor_doc = Arc::new(LoroDoc::new());
    neighbor_doc.import(&snap).unwrap();
    let neighbor = TestPeer::spawn(&lookup, Arc::clone(&neighbor_doc), SyncConfig::default()).await;
    let _neighbor_swarm = start_planet_swarm(
        SwarmRole::Host,
        neighbor.endpoint.clone(),
        &neighbor.gossip,
        topic,
        vec![bootstrap_ep.id()],
        Arc::clone(&neighbor.doc),
        SyncConfig::default(),
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Joiner bootstraps with bootstrap_ep (first!) and also discovers neighbor via gossip.
    let joiner_doc = Arc::new(LoroDoc::new());
    let joiner = TestPeer::spawn(&lookup, Arc::clone(&joiner_doc), SyncConfig::default()).await;
    let sync_cfg = SyncConfig {
        stream_timeout: Duration::from_secs(3),
        neighbor_wait_timeout: Duration::from_secs(2),
        max_sync_retries: 5,
        ..SyncConfig::default()
    };

    let joiner_swarm = start_planet_swarm(
        SwarmRole::Joiner,
        joiner.endpoint.clone(),
        &joiner.gossip,
        topic,
        vec![bootstrap_ep.id()],
        Arc::clone(&joiner.doc),
        sync_cfg,
    )
    .await
    .expect("joiner should fall back to healthy gossip neighbor");

    let sync_res = joiner_swarm.sync_result.as_ref().unwrap();
    assert_eq!(
        sync_res.peer,
        neighbor.id(),
        "joiner must fall back to healthy neighbor peer"
    );
    assert!(
        sync_res.attempts >= 2,
        "expected >= 2 attempts (bootstrap drop + neighbor fallback), got {}",
        sync_res.attempts
    );
    assert_eq!(joiner_doc.get_deep_value(), expected_value);
    assert_eq!(neighbor.sync_metrics.snapshots_served(), 1);

    drop(joiner_swarm);
    drop(_neighbor_swarm);
    drop(_bootstrap_topic);
    joiner.shutdown().await;
    neighbor.shutdown().await;
    let _ = bootstrap_router.shutdown().await;
}

/// Acceptance Criterion 5:
/// Regression test that fails if `MSG_SYNC_REQ` (0x03) triggers topic-wide snapshot broadcasts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_regression_msg_sync_req_does_not_trigger_snapshot_broadcast() {
    let topic = TopicId::from_bytes([55u8; 32]);
    let lookup = MemoryLookup::new();

    let world = WorldCrdt::new(55, 64.0, TEST_HOST_DID).unwrap();
    spawn_test_object(
        &world,
        "blake3:regression_prop",
        [1.0, 2.0, 3.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );
    let snap = world.doc.export(ExportMode::Snapshot).unwrap();

    let mut peers: Vec<TestPeer> = Vec::new();
    let mut swarms = Vec::new();
    for i in 0..3 {
        let doc = Arc::new(LoroDoc::new());
        doc.import(&snap).unwrap();
        let peer = TestPeer::spawn(&lookup, doc, SyncConfig::default()).await;
        let bootstrap = if i == 0 { vec![] } else { vec![peers[0].id()] };
        let swarm = start_planet_swarm(
            SwarmRole::Host,
            peer.endpoint.clone(),
            &peer.gossip,
            topic,
            bootstrap,
            Arc::clone(&peer.doc),
            SyncConfig::default(),
        )
        .await
        .unwrap();
        peers.push(peer);
        swarms.push(swarm);
    }

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Peer 2 sends a legacy MSG_SYNC_REQ (0x03) over gossip.
    swarms[2]
        .sender
        .broadcast(Bytes::from_static(&[DEPRECATED_MSG_SYNC_REQ]))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(250)).await;

    // Peers 0 and 1 must ignore MSG_SYNC_REQ and perform ZERO broadcasts and ZERO imports.
    for idx in 0..2 {
        assert!(
            swarms[idx].metrics.ignored_sync_reqs() >= 1,
            "peer {idx} should have received and ignored MSG_SYNC_REQ"
        );
        assert_eq!(
            swarms[idx].metrics.gossip_broadcasts(),
            0,
            "REGRESSION: MSG_SYNC_REQ triggered a gossip broadcast on peer {idx}!"
        );
        assert_eq!(
            swarms[idx].metrics.gossip_crdt_imports(),
            0,
            "REGRESSION: MSG_SYNC_REQ caused redundant doc.import() on peer {idx}!"
        );
        assert_eq!(peers[idx].sync_metrics.snapshots_served(), 0);
    }

    drop(swarms);
    for peer in peers {
        peer.shutdown().await;
    }
}

/// Guardrail test: maximum payload size limit and stream read timeout enforcement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_guardrail_max_payload_size_and_stream_timeout() {
    let lookup = MemoryLookup::new();

    // 1. Oversized payload rejected on client side.
    let world = WorldCrdt::new(1, 64.0, TEST_HOST_DID).unwrap();
    spawn_test_object(
        &world,
        "blake3:payload_larger_than_64_bytes_guaranteed",
        [1.0, 2.0, 3.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    );
    let host_doc = Arc::new(world.doc);
    let host = TestPeer::spawn(&lookup, host_doc, SyncConfig::default()).await;

    let client_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();

    let tiny_limit_cfg = SyncConfig {
        max_payload_bytes: 32,
        stream_timeout: Duration::from_secs(2),
        ..SyncConfig::default()
    };

    let err = fetch_sync_from_peer(&client_ep, host.id(), &VersionVector::default(), &tiny_limit_cfg)
        .await
        .expect_err("oversized snapshot must be rejected");
    assert!(
        err.to_string().contains("exceeds limit"),
        "unexpected error: {err}"
    );

    // 2. Stream timeout enforced against a stalled peer.
    let stalled_ep = Endpoint::builder(presets::Minimal)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    lookup.add_endpoint_info(stalled_ep.addr());
    let stalled_router = Router::builder(stalled_ep.clone())
        .accept(SYNC_ALPN, StalledSyncHandler)
        .spawn();

    let short_timeout_cfg = SyncConfig {
        stream_timeout: Duration::from_millis(150),
        ..SyncConfig::default()
    };
    let start = tokio::time::Instant::now();
    let timeout_err = fetch_sync_from_peer(
        &client_ep,
        stalled_ep.id(),
        &VersionVector::default(),
        &short_timeout_cfg,
    )
    .await
    .expect_err("stalled peer must time out");
    assert!(
        timeout_err.to_string().contains("timed out"),
        "expected timeout error, got: {timeout_err}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "timeout took too long: {:?}",
        start.elapsed()
    );

    let _ = stalled_router.shutdown().await;
    client_ep.close().await;
    host.shutdown().await;
}

/// Guardrail test: responder caps concurrent outbound snapshot streams per peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_guardrail_outbound_concurrency_cap() {
    let lookup = MemoryLookup::new();
    let world = WorldCrdt::new(88, 64.0, TEST_HOST_DID).unwrap();
    let host_doc = Arc::new(world.doc);

    let host_cfg = SyncConfig {
        max_concurrent_outbound_syncs: 2,
        outbound_delay: Some(Duration::from_millis(250)),
        stream_timeout: Duration::from_secs(5),
        ..SyncConfig::default()
    };
    let host = TestPeer::spawn(&lookup, host_doc, host_cfg).await;

    let mut tasks = Vec::new();
    for _ in 0..5 {
        let client_ep = Endpoint::builder(presets::Minimal)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .unwrap();
        let host_id = host.id();
        tasks.push(tokio::spawn(async move {
            let res = fetch_sync_from_peer(
                &client_ep,
                host_id,
                &VersionVector::default(),
                &SyncConfig::default(),
            )
            .await;
            client_ep.close().await;
            res
        }));
    }

    let mut successes = 0usize;
    let mut failures = 0usize;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            successes += 1;
        } else {
            failures += 1;
        }
    }

    assert!(
        host.sync_metrics.peak_concurrent_outbound() <= 2,
        "peak concurrent outbound syncs exceeded cap of 2: {}",
        host.sync_metrics.peak_concurrent_outbound()
    );
    assert!(
        host.sync_metrics.rejected_concurrency() >= 1,
        "expected excess concurrent sync requests to be rejected"
    );
    assert!(successes >= 2, "expected at least 2 concurrent syncs to succeed, got {successes}");
    assert!(failures >= 1, "expected at least 1 excess request to fail, got {failures}");

    host.shutdown().await;
}
