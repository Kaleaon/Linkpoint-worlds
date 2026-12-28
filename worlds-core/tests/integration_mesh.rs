//! End-to-end integration tests for `worlds-core` verifying all acceptance criteria:
//! - AC1: 32-byte `AvatarPacket` codec and monotonic `TickFilter`
//! - AC2: Multi-peer scaling benchmark (8, 16, 30 peers) with >=80% bandwidth reduction & <900 kbps
//! - AC3: Simulated lossy-link (2% loss, 80ms RTT; 1%–5% loss, >=66ms RTT) jitter & zero HOL stalls
//! - AC4: Live `iroh` direct QUIC datagram mesh + concurrent `LoroDoc` CRDT convergence + grace teardown

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use iroh_gossip::{Gossip, TopicId};
use loro::{ExportMode, LoroDoc};

use worlds_core::acl::current_unix_secs;
use worlds_core::aoi::{AoiAction, AoiConfig, AoiManager, AoiTier};
use worlds_core::mesh::{
    AvatarMeshNode, AvatarPacket, GossipMessage, MeshConfig, TickFilter, QUIC_MIN_MTU,
};
use worlds_core::sim::{run_bandwidth_benchmark, simulate_lossy_link, LossyLinkParams};
use worlds_core::{AuthorizedWorldCrdt, DiffKind, ModerationReason, SignedDiffEnvelope};

const DEFAULT_GOSSIP_JOIN_TIMEOUT_SECS: u64 = 20;
const GOSSIP_JOIN_TIMEOUT_ENV: &str = "WORLDS_CORE_GOSSIP_JOIN_TIMEOUT_SECS";

fn parse_gossip_join_timeout(raw: Option<&str>) -> Duration {
    let secs = raw
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .unwrap_or(DEFAULT_GOSSIP_JOIN_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

fn gossip_join_timeout() -> Duration {
    let raw = std::env::var(GOSSIP_JOIN_TIMEOUT_ENV).ok();
    parse_gossip_join_timeout(raw.as_deref())
}

async fn wait_all_gossip_joined(nodes: &[(&str, &AvatarMeshNode)], context: &str) {
    let timeout = gossip_join_timeout();
    let wait_result = tokio::time::timeout(timeout, async {
        for (_, node) in nodes {
            node.wait_gossip_joined().await;
        }
    })
    .await;

    if wait_result.is_err() {
        let mut diagnostics = Vec::with_capacity(nodes.len());
        for (label, node) in nodes {
            let neighbors = node.active_neighbors().await;
            diagnostics.push(format!(
                "{label}(id={}, addr={:?}, active_neighbors={:?}, direct_peers={}, stats={:?})",
                node.id(),
                node.addr(),
                neighbors,
                node.direct_peer_count().await,
                node.stats(),
            ));
        }
        panic!(
            "{context}: timed out after {timeout:?} waiting for gossip join \
             (override via {GOSSIP_JOIN_TIMEOUT_ENV}); peer_state=[{}]",
            diagnostics.join("; ")
        );
    }
}

#[test]
fn gossip_join_timeout_uses_default_and_honors_valid_override() {
    assert_eq!(
        parse_gossip_join_timeout(None),
        Duration::from_secs(DEFAULT_GOSSIP_JOIN_TIMEOUT_SECS)
    );
    assert_eq!(
        parse_gossip_join_timeout(Some("45")),
        Duration::from_secs(45)
    );
    assert_eq!(
        parse_gossip_join_timeout(Some(" 30 ")),
        Duration::from_secs(30)
    );
    assert_eq!(
        parse_gossip_join_timeout(Some("0")),
        Duration::from_secs(DEFAULT_GOSSIP_JOIN_TIMEOUT_SECS)
    );
    assert_eq!(
        parse_gossip_join_timeout(Some("invalid")),
        Duration::from_secs(DEFAULT_GOSSIP_JOIN_TIMEOUT_SECS)
    );
}

#[test]
fn ac1_avatar_packet_codec_and_monotonic_tick_filter() {
    const {
        assert!(AvatarPacket::SIZE == 48);
        assert!(AvatarPacket::SIZE < QUIC_MIN_MTU);
    }

    let mut filter = TickFilter::new();
    let packets = [
        AvatarPacket::from_pose([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 10),
        AvatarPacket::from_pose([2.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 12),
        // Out-of-order delayed packet (tick 11 <= 12) must be dropped
        AvatarPacket::from_pose([1.5, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 11),
        // Duplicate packet (tick 12 <= 12) must be dropped
        AvatarPacket::from_pose([2.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 12),
        // Newer packet (tick 13 > 12) must be accepted immediately
        AvatarPacket::from_pose([3.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 13),
    ];

    let mut accepted_ticks = Vec::new();
    for pkt in &packets {
        let raw = pkt.encode();
        let decoded = AvatarPacket::decode(&raw).expect("valid 48-byte AvatarPacket");
        assert_eq!(decoded, *pkt);
        if filter.accept(&decoded) {
            accepted_ticks.push(decoded.tick);
        }
    }

    assert_eq!(accepted_ticks, vec![10, 12, 13]);
    assert_eq!(filter.accepted_count(), 3);
    assert_eq!(filter.dropped_count(), 2);
}

#[test]
fn ac1_aoi_hysteresis_k_cap_and_grace_period() {
    let cfg = AoiConfig {
        max_direct_peers: 6,
        disconnect_grace: Duration::from_secs(2),
        presence_timeout: Duration::from_secs(10),
        ..Default::default()
    };
    let t0 = Instant::now();
    let mut mgr = AoiManager::new(cfg, [0.0, 0.0, 0.0]);

    // Peer 1 starts at 15.0m (between 14m close_enter and 16m close_exit) -> enters as Mid
    mgr.update_presence(1u32, [15.0, 0.0, 0.0], 1, t0);
    let actions = mgr.reconcile(t0);
    assert_eq!(
        actions,
        vec![AoiAction::Connect {
            peer: 1,
            tier: AoiTier::Mid
        }]
    );

    // Move to 14.0m -> upgrades to Close
    let t1 = t0 + Duration::from_millis(100);
    mgr.update_presence(1, [14.0, 0.0, 0.0], 2, t1);
    assert_eq!(
        mgr.reconcile(t1),
        vec![AoiAction::UpdateTier {
            peer: 1,
            tier: AoiTier::Close
        }]
    );

    // Move to 15.5m -> stays Close due to 16.0m exit hysteresis (no flapping!)
    let t2 = t1 + Duration::from_millis(100);
    mgr.update_presence(1, [15.5, 0.0, 0.0], 3, t2);
    assert!(mgr.reconcile(t2).is_empty());

    // Move to 16.1m -> downgrades to Mid
    let t3 = t2 + Duration::from_millis(100);
    mgr.update_presence(1, [16.1, 0.0, 0.0], 4, t3);
    assert_eq!(
        mgr.reconcile(t3),
        vec![AoiAction::UpdateTier {
            peer: 1,
            tier: AoiTier::Mid
        }]
    );

    // Gossip disconnect schedules grace-period teardown
    mgr.mark_gossip_disconnected(&1, t3, false);
    assert!(mgr.reconcile(t3 + Duration::from_secs(1)).is_empty());
    assert_eq!(
        mgr.reconcile(t3 + Duration::from_secs(2)),
        vec![AoiAction::Disconnect { peer: 1 }]
    );
}

#[test]
fn ac2_multi_peer_scaling_benchmark_8_16_30() {
    let config = AoiConfig::default();

    let r8 = run_bandwidth_benchmark(8, &config);
    let r16 = run_bandwidth_benchmark(16, &config);
    let r30 = run_bandwidth_benchmark(30, &config);

    // Verify baseline 30-peer global 65-byte gossip broadcast matches design analysis
    assert!((r30.baseline_msg_per_sec - 13_181.82).abs() < 0.1);
    assert!((r30.baseline_kbps - 6_854.55).abs() < 0.1);

    // Verify scaling and >=80% payload bandwidth reduction at 30 peers
    assert!(
        r30.bandwidth_reduction_pct >= 80.0,
        "expected >=80% bandwidth reduction at 30 peers, got {:.2}%",
        r30.bandwidth_reduction_pct
    );

    // Verify 30-peer swarm payload bandwidth stays below 900 kbps success metric
    assert!(
        r30.total_mesh_kbps < 900.0,
        "expected <900 kbps at 30 peers, got {:.2} kbps",
        r30.total_mesh_kbps
    );

    // Verify direct link cap K=6 is respected across all swarm sizes
    assert!(r8.avg_direct_links_per_peer <= config.max_direct_peers as f64);
    assert!(r16.avg_direct_links_per_peer <= config.max_direct_peers as f64);
    assert!(r30.avg_direct_links_per_peer <= config.max_direct_peers as f64);
}

#[test]
fn ac3_simulated_lossy_link_jitter_and_no_hol_stalls() {
    // Primary acceptance criterion: 2% packet loss, 80ms RTT
    let params_2pct = LossyLinkParams {
        loss_rate: 0.02,
        rtt_ms: 80.0,
        jitter_ms: 4.0,
        reorder_rate: 0.01,
        tick_interval_ms: 50.0, // 20 Hz
        total_ticks: 2_000,
        seed: 2026,
    };
    let rep = simulate_lossy_link(params_2pct);
    assert_eq!(
        rep.datagram_hol_stalls, 0,
        "unreliable QUIC datagrams must stall zero subsequent avatar ticks"
    );
    assert!(
        rep.datagram_p95_jitter_ms < params_2pct.tick_interval_ms,
        "p95 inter-frame jitter {:.2}ms exceeded 1 tick interval ({:.2}ms)",
        rep.datagram_p95_jitter_ms,
        params_2pct.tick_interval_ms
    );
    assert!(
        rep.reliable_stream_hol_stalls > 0,
        "baseline reliable stream should exhibit HOL stalls under 2% loss"
    );

    // Sweep 1% to 5% packet loss at >=66ms RTT
    for &(loss_rate, rtt_ms) in &[(0.01, 66.0), (0.03, 75.0), (0.05, 100.0)] {
        let p = LossyLinkParams {
            loss_rate,
            rtt_ms,
            ..params_2pct
        };
        let r = simulate_lossy_link(p);
        assert_eq!(r.datagram_hol_stalls, 0);
        assert!(r.datagram_p95_jitter_ms < p.tick_interval_ms);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac4_live_iroh_datagram_mesh_and_concurrent_loro_crdt_convergence() {
    let topic = TopicId::from_bytes([42u8; 32]);
    let base_config = MeshConfig {
        topic,
        aoi: AoiConfig {
            close_rate_hz: 25.0,
            mid_rate_hz: 10.0,
            presence_rate_hz: 2.0,
            disconnect_grace: Duration::from_millis(700),
            presence_timeout: Duration::from_secs(10),
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(100),
        relay_mode: RelayMode::Disabled,
    };

    // Node A (host) at origin of planetoid cap
    let key_a = SecretKey::generate();
    let host_id = key_a.public();
    let key_b = SecretKey::generate();
    let key_c = SecretKey::generate();

    let mut crdt_a = AuthorizedWorldCrdt::new_host(key_a, 42, 64.0).unwrap();
    let now = current_unix_secs();
    let (token_b, _) = crdt_a
        .promote_to_builder(key_b.public(), 3600, now)
        .unwrap();
    let (token_c, _) = crdt_a
        .promote_to_builder(key_c.public(), 3600, now)
        .unwrap();
    let world_a = Arc::new(Mutex::new(crdt_a));
    let node_a = AvatarMeshNode::spawn(
        base_config.clone(),
        [0.0, 64.0, 0.0],
        Arc::clone(&world_a),
        vec![],
    )
    .await
    .expect("spawn node A");
    let addr_a = node_a.addr();

    // Node B (close friend, 5 m away -> Close tier, direct QUIC datagrams)
    let mut crdt_b = AuthorizedWorldCrdt::new_joiner(key_b, host_id).unwrap();
    crdt_b.install_capability_token(token_b, now).unwrap();
    let world_b = Arc::new(Mutex::new(crdt_b));
    let node_b = AvatarMeshNode::spawn(
        base_config.clone(),
        [5.0, 64.0, 0.0],
        Arc::clone(&world_b),
        vec![addr_a.clone()],
    )
    .await
    .expect("spawn node B");
    let addr_b = node_b.addr();

    // Node C (far explorer, 80 m away -> Far tier, gossip-only presence + CRDT)
    let mut crdt_c = AuthorizedWorldCrdt::new_joiner(key_c, host_id).unwrap();
    crdt_c.install_capability_token(token_c, now).unwrap();
    let world_c = Arc::new(Mutex::new(crdt_c));
    let node_c = AvatarMeshNode::spawn(
        base_config.clone(),
        [80.0, 64.0, 0.0],
        Arc::clone(&world_c),
        vec![addr_a.clone()],
    )
    .await
    .expect("spawn node C");
    let addr_c = node_c.addr();

    // Share local loopback addresses so direct QUIC dials succeed with RelayMode::Disabled
    node_a.add_peer_addr(addr_b.clone()).await;
    node_a.add_peer_addr(addr_c.clone()).await;
    node_b.add_peer_addr(addr_c.clone()).await;
    node_c.add_peer_addr(addr_b.clone()).await;

    // Wait for all 3 peers to join the gossip topic
    wait_all_gossip_joined(
        &[
            ("node_a", &node_a),
            ("node_b", &node_b),
            ("node_c", &node_c),
        ],
        "all 3 nodes should join the gossip topic",
    )
    .await;

    // Wait for direct QUIC datagram link between A and B to establish and exchange packets
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut direct_flow_ok = false;
    while Instant::now() < deadline {
        // Simulate local movement on Node B while direct datagrams run
        node_b
            .set_local_transform([6.0, 64.0, 0.5], [0.0, 0.0, 0.0, 1.0])
            .await;

        let stats_a = node_a.stats();
        let stats_b = node_b.stats();
        if stats_a.datagrams_received >= 5 && stats_b.datagrams_received >= 5 {
            direct_flow_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        direct_flow_ok,
        "expected direct QUIC datagrams between nearby nodes A and B; stats_a={:?}, stats_b={:?}",
        node_a.stats(),
        node_b.stats()
    );

    // Node C is 80m away -> must NOT have direct QUIC datagram links
    assert_eq!(
        node_c.direct_peer_count().await,
        0,
        "far peer C (>50m) should not maintain direct datagram links"
    );

    // Perform concurrent LoroDoc edits on all 3 nodes while direct datagrams continue
    {
        let guard_a = world_a.lock().unwrap();
        let props_a = guard_a.doc.get_map("props");
        props_a.insert("tower_a", 1_i64).unwrap();
        guard_a.doc.commit();

        let guard_b = world_b.lock().unwrap();
        let props_b = guard_b.doc.get_map("props");
        props_b.insert("campfire_b", 2_i64).unwrap();
        guard_b.doc.commit();

        let guard_c = world_c.lock().unwrap();
        let props_c = guard_c.doc.get_map("props");
        props_c.insert("beacon_c", 3_i64).unwrap();
        guard_c.doc.commit();
    }

    // Wait for all 3 LoroDoc instances to converge on all 3 concurrent edits
    let crdt_deadline = Instant::now() + Duration::from_secs(8);
    let mut converged = false;
    while Instant::now() < crdt_deadline {
        let has_all = |w: &Arc<Mutex<AuthorizedWorldCrdt>>| {
            let guard = w.lock().unwrap();
            let m = guard.doc.get_map("props");
            m.get("tower_a").is_some()
                && m.get("campfire_b").is_some()
                && m.get("beacon_c").is_some()
        };
        if has_all(&world_a) && has_all(&world_b) && has_all(&world_c) {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        converged,
        "expected concurrent LoroDoc edits to converge across all 3 peers; a={:?}, b={:?}, c={:?}",
        world_a
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get_deep_value(),
        world_b
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get_deep_value(),
        world_c
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get_deep_value(),
    );

    // Dual-channel guardrail: avatar transforms must NEVER be written into LoroDoc
    assert!(world_a.lock().unwrap().doc.get_map("avatars").is_empty());
    assert!(world_b.lock().unwrap().doc.get_map("avatars").is_empty());

    // Grace-period teardown: move Node B to [0.0, 64.0, 75.0] (>52m from both Node A and Node C)
    // and verify the direct QUIC link closes automatically after the grace period.
    node_b
        .set_local_transform([0.0, 64.0, 75.0], [0.0, 0.0, 0.0, 1.0])
        .await;
    let teardown_deadline = Instant::now() + Duration::from_secs(6);
    let mut torn_down = false;
    while Instant::now() < teardown_deadline {
        if node_a.direct_peer_count().await == 0
            && node_b.direct_peer_count().await == 0
            && node_c.direct_peer_count().await == 0
        {
            torn_down = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        torn_down,
        "expected direct QUIC link to close after moving >50m past grace period; a_links={}, b_links={}, c_links={}",
        node_a.direct_peer_count().await,
        node_b.direct_peer_count().await,
        node_c.direct_peer_count().await
    );

    node_a.shutdown().await.unwrap();
    node_b.shutdown().await.unwrap();
    node_c.shutdown().await.unwrap();
}

async fn spawn_settled_3_peer_mesh(
    topic: TopicId,
    initial_snapshot: &[u8],
    host_idx: usize,
) -> (Vec<AvatarMeshNode>, EndpointId) {
    let config = MeshConfig {
        topic,
        aoi: AoiConfig {
            presence_rate_hz: 2.0,
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(200),
        relay_mode: RelayMode::Disabled,
    };

    let mut keys = [
        SecretKey::generate(),
        SecretKey::generate(),
        SecretKey::generate(),
    ];
    keys.sort_by_key(|k| k.public());
    let host_id = keys[host_idx].public();

    let host_crdt =
        AuthorizedWorldCrdt::new_host(keys[host_idx].clone(), 42, 64.0).expect("new host");
    host_crdt
        .doc
        .import(initial_snapshot)
        .expect("import seed snapshot into host");
    let settled_snapshot = host_crdt
        .doc
        .export(ExportMode::Snapshot)
        .expect("export settled host snapshot");
    let mut host_crdt = Some(host_crdt);

    let mut make_world = |idx: usize, key: SecretKey| {
        let crdt = if idx == host_idx {
            host_crdt.take().expect("host crdt taken once")
        } else {
            let joiner = AuthorizedWorldCrdt::new_joiner(key, host_id).expect("new joiner");
            joiner
                .doc
                .import(&settled_snapshot)
                .expect("import settled snapshot into existing peer");
            joiner
        };
        Arc::new(Mutex::new(crdt))
    };

    let n0 = AvatarMeshNode::spawn(
        config.clone(),
        [0.0, 64.0, 0.0],
        make_world(0, keys[0].clone()),
        vec![],
    )
    .await
    .expect("spawn peer 0");
    let a0 = n0.addr();

    let n1 = AvatarMeshNode::spawn(
        config.clone(),
        [100.0, 64.0, 0.0],
        make_world(1, keys[1].clone()),
        vec![a0.clone()],
    )
    .await
    .expect("spawn peer 1");
    let a1 = n1.addr();

    let n2 = AvatarMeshNode::spawn(
        config,
        [200.0, 64.0, 0.0],
        make_world(2, keys[2].clone()),
        vec![a0.clone(), a1.clone()],
    )
    .await
    .expect("spawn peer 2");
    let a2 = n2.addr();

    n0.add_peer_addr(a1.clone()).await;
    n0.add_peer_addr(a2.clone()).await;
    n1.add_peer_addr(a2.clone()).await;
    n2.add_peer_addr(a1.clone()).await;

    wait_all_gossip_joined(
        &[("n0", &n0), ("n1", &n1), ("n2", &n2)],
        "all 3 existing peers should join the gossip topic",
    )
    .await;

    let mut nodes = vec![n0, n1, n2];
    nodes.sort_by_key(|n| n.id());

    // Wait until every peer sees both of the other existing peers in active_neighbors.
    let ids: Vec<_> = nodes.iter().map(|n| n.id()).collect();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut mesh_settled = false;
    while Instant::now() < deadline {
        let mut all_connected = true;
        for (idx, node) in nodes.iter().enumerate() {
            let neighbors = node.active_neighbors().await;
            for (other_idx, other_id) in ids.iter().enumerate() {
                if idx != other_idx && !neighbors.contains(other_id) {
                    all_connected = false;
                    break;
                }
            }
            if !all_connected {
                break;
            }
        }
        if all_connected {
            mesh_settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        mesh_settled,
        "expected all 3 existing peers to observe each other in active_neighbors"
    );

    // Allow any initial bootstrap sync responses among the 3 peers to settle.
    tokio::time::sleep(Duration::from_millis(300)).await;
    (nodes, host_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_responder_join_4_peers_and_zero_neighbor_up_snapshots() {
    let topic = TopicId::from_bytes([0x51; 32]);
    let seed_doc = LoroDoc::new();
    {
        let props = seed_doc.get_map("props");
        for i in 0..20_i64 {
            props.insert(&format!("obj_{i:02}"), i).unwrap();
        }
        seed_doc.commit();
    }
    let full_snapshot = seed_doc.export(ExportMode::Snapshot).unwrap();

    let (existing, host_id) = spawn_settled_3_peer_mesh(topic, &full_snapshot, 0).await;
    assert!(existing[0].id() < existing[1].id() && existing[1].id() < existing[2].id());
    assert_eq!(existing[0].id(), host_id);

    let before_sent: Vec<u64> = existing.iter().map(|n| n.stats().crdt_diffs_sent).collect();
    let bootstrap_addrs: Vec<_> = existing.iter().map(|n| n.addr()).collect();

    let joiner_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_joiner(SecretKey::generate(), host_id).unwrap(),
    ));
    let joiner_cfg = MeshConfig {
        topic,
        aoi: AoiConfig {
            presence_rate_hz: 2.0,
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(200),
        relay_mode: RelayMode::Disabled,
    };
    let joiner = AvatarMeshNode::spawn(
        joiner_cfg,
        [300.0, 64.0, 0.0],
        Arc::clone(&joiner_world),
        bootstrap_addrs,
    )
    .await
    .expect("spawn 4th joining peer");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut converged = false;
    while Instant::now() < deadline {
        if joiner_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("obj_19")
            .is_some()
        {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged,
        "4th peer should converge on world state via single-responder delta sync"
    );

    // Wait briefly to confirm no non-elected peer sends duplicate snapshots or NeighborUp dumps.
    tokio::time::sleep(Duration::from_millis(350)).await;

    let sent_deltas: Vec<u64> = existing
        .iter()
        .enumerate()
        .map(|(i, n)| n.stats().crdt_diffs_sent - before_sent[i])
        .collect();
    let total_sent: u64 = sent_deltas.iter().sum();

    assert_eq!(
        sent_deltas,
        vec![1, 0, 0],
        "only the lowest EndpointId host peer should reply once; non-elected peers and NeighborUp must send 0"
    );
    assert_eq!(
        total_sent, 1,
        "per-join crdt_diffs_sent across existing peers must equal 1"
    );
    assert!(
        joiner.stats().crdt_diffs_received >= 1,
        "joiner should record received sync response in crdt_diffs_received"
    );

    joiner.shutdown().await.unwrap();
    for node in existing {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn warm_rejoin_receives_delta_strictly_smaller_than_snapshot() {
    let topic = TopicId::from_bytes([0x52; 32]);
    let base_doc = LoroDoc::new();
    {
        let props = base_doc.get_map("props");
        for i in 0..50_i64 {
            props.insert(&format!("base_prop_{i:02}"), i).unwrap();
        }
        base_doc.commit();
    }
    let base_snapshot = base_doc.export(ExportMode::Snapshot).unwrap();

    // Apply a single new edit on top of the base history.
    base_doc
        .get_map("props")
        .insert("warm_delta_prop", 777_i64)
        .unwrap();
    base_doc.commit();
    let full_snapshot = base_doc.export(ExportMode::Snapshot).unwrap();

    let (existing, host_id) = spawn_settled_3_peer_mesh(topic, &full_snapshot, 0).await;
    let before_sent: Vec<u64> = existing.iter().map(|n| n.stats().crdt_diffs_sent).collect();
    let bootstrap_addrs: Vec<_> = existing.iter().map(|n| n.addr()).collect();

    // Warm rejoiner already has base_snapshot and only needs the missing delta.
    let warm_crdt = AuthorizedWorldCrdt::new_joiner(SecretKey::generate(), host_id).unwrap();
    warm_crdt.doc.import(&base_snapshot).unwrap();
    let warm_world = Arc::new(Mutex::new(warm_crdt));
    let warm_cfg = MeshConfig {
        topic,
        aoi: AoiConfig {
            presence_rate_hz: 2.0,
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(200),
        relay_mode: RelayMode::Disabled,
    };
    let warm_joiner = AvatarMeshNode::spawn(
        warm_cfg,
        [300.0, 64.0, 0.0],
        Arc::clone(&warm_world),
        bootstrap_addrs,
    )
    .await
    .expect("spawn warm rejoiner");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut converged = false;
    while Instant::now() < deadline {
        if warm_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("warm_delta_prop")
            .is_some()
        {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged,
        "warm rejoiner should converge on new edit via version-vector delta sync"
    );

    tokio::time::sleep(Duration::from_millis(350)).await;

    let received_delta_bytes = warm_joiner.last_sync_bytes_received();
    assert!(
        received_delta_bytes > 0 && received_delta_bytes < full_snapshot.len() as u64,
        "warm rejoin delta ({received_delta_bytes} B) must be strictly smaller than full snapshot ({} B)",
        full_snapshot.len()
    );

    let total_sent: u64 = existing
        .iter()
        .enumerate()
        .map(|(i, n)| n.stats().crdt_diffs_sent - before_sent[i])
        .sum();
    assert_eq!(
        total_sent, 1,
        "warm rejoin should trigger exactly 1 responder broadcast across existing peers"
    );

    warm_joiner.shutdown().await.unwrap();
    for node in existing {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn responder_failover_increments_attempt_and_converges_from_next_peer() {
    let topic = TopicId::from_bytes([0x53; 32]);
    let seed_doc = LoroDoc::new();
    seed_doc
        .get_map("props")
        .insert("failover_prop", 999_i64)
        .unwrap();
    seed_doc.commit();
    let full_snapshot = seed_doc.export(ExportMode::Snapshot).unwrap();

    // Place host at index 1; index 0 is a non-host peer (and suppressed) so attempt 0 times out
    // and attempt 1 elects existing[1] (the host) to reply with a host-signed delta.
    let (existing, host_id) = spawn_settled_3_peer_mesh(topic, &full_snapshot, 1).await;
    assert!(existing[0].id() < existing[1].id() && existing[1].id() < existing[2].id());
    assert_eq!(existing[1].id(), host_id);

    // Simulate the elected lowest EndpointId peer failing to reply on attempt 0.
    existing[0].set_suppress_sync_replies(true);

    let before_sent: Vec<u64> = existing.iter().map(|n| n.stats().crdt_diffs_sent).collect();
    let bootstrap_addrs: Vec<_> = existing.iter().map(|n| n.addr()).collect();

    let joiner_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_joiner(SecretKey::generate(), host_id).unwrap(),
    ));
    let joiner_cfg = MeshConfig {
        topic,
        aoi: AoiConfig {
            presence_rate_hz: 2.0,
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(200),
        relay_mode: RelayMode::Disabled,
    };
    let joiner = AvatarMeshNode::spawn(
        joiner_cfg,
        [300.0, 64.0, 0.0],
        Arc::clone(&joiner_world),
        bootstrap_addrs,
    )
    .await
    .expect("spawn failover joiner");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut converged = false;
    while Instant::now() < deadline {
        if joiner_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("failover_prop")
            .is_some()
        {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged,
        "joiner should converge from next active host peer when lowest responder does not reply"
    );

    tokio::time::sleep(Duration::from_millis(350)).await;

    assert!(
        joiner.last_sync_attempt() >= 1,
        "joiner must increment attempt after attempt 0 times out; got {}",
        joiner.last_sync_attempt()
    );

    let sent_deltas: Vec<u64> = existing
        .iter()
        .enumerate()
        .map(|(i, n)| n.stats().crdt_diffs_sent - before_sent[i])
        .collect();
    assert_eq!(
        sent_deltas,
        vec![0, 1, 0],
        "lowest peer was silent (0), next active host peer replied on attempt 1 (1), highest stayed silent (0)"
    );

    joiner.shutdown().await.unwrap();
    for node in existing {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mesh_rejects_unsigned_raw_loro_and_non_host_sync_resp() {
    let topic = TopicId::from_bytes([0x54; 32]);
    let host_key = SecretKey::generate();
    let host_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_host(host_key, 42, 64.0).unwrap(),
    ));
    let host_cfg = MeshConfig {
        topic,
        aoi: AoiConfig {
            presence_rate_hz: 2.0,
            ..Default::default()
        },
        reconcile_interval: Duration::from_millis(200),
        relay_mode: RelayMode::Disabled,
    };
    let host = AvatarMeshNode::spawn(host_cfg, [0.0, 64.0, 0.0], Arc::clone(&host_world), vec![])
        .await
        .expect("spawn host mesh node");
    let host_addr = host.addr();

    // Unauthorized attacker joins the same gossip topic directly and broadcasts:
    // 1) raw unsigned Loro bytes on MSG_CRDT_DIFF (0x02)
    // 2) forged non-host SignedDiffEnvelope on MSG_SYNC_RESP (0x04)
    let attacker_key = SecretKey::generate();
    let lookup = MemoryLookup::new();
    lookup.add_endpoint_info(host_addr.clone());
    let attacker_ep = Endpoint::builder(presets::Minimal)
        .secret_key(attacker_key.clone())
        .relay_mode(RelayMode::Disabled)
        .address_lookup(lookup)
        .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .expect("bind addr")
        .bind()
        .await
        .expect("bind attacker endpoint");
    let attacker_gossip = Gossip::builder().spawn(attacker_ep.clone());
    let attacker_router = Router::builder(attacker_ep.clone())
        .accept(iroh_gossip::ALPN, attacker_gossip.clone())
        .spawn();
    host.add_peer_addr(attacker_ep.addr()).await;

    let (attacker_sender, mut attacker_receiver) = attacker_gossip
        .subscribe(topic, vec![host.id()])
        .await
        .expect("attacker subscribe")
        .split();
    tokio::time::timeout(Duration::from_secs(5), async {
        let ((), joined_res) = tokio::join!(host.wait_gossip_joined(), attacker_receiver.joined());
        joined_res.expect("attacker joined gossip topic");
    })
    .await
    .expect("attacker and host should join gossip topic");

    let rogue_doc = LoroDoc::new();
    rogue_doc
        .get_map("props")
        .insert("marker", "unauth-mesh-test")
        .unwrap();
    rogue_doc.commit();
    let raw_loro = rogue_doc.export(ExportMode::all_updates()).unwrap();

    // Frame 1: GossipMessage::CrdtDiff carrying raw unsigned Loro bytes.
    let raw_diff_msg = GossipMessage::CrdtDiff(raw_loro.clone()).encode();
    attacker_sender
        .broadcast(raw_diff_msg)
        .await
        .expect("broadcast raw diff");

    // Frame 2: MSG_SYNC_RESP (0x04) + requester (32B host id) + request_id (8B) + delta_len (4B) + non-host envelope.
    let forged_env = SignedDiffEnvelope::sign(
        &attacker_key,
        DiffKind::AuthoritativeSnapshot,
        1,
        None,
        raw_loro,
    );
    let forged_bytes = forged_env.encode().expect("encode forged envelope");
    let mut forged_sync_resp = Vec::with_capacity(1 + 32 + 8 + 4 + forged_bytes.len());
    forged_sync_resp.push(0x04);
    forged_sync_resp.extend_from_slice(host.id().as_bytes());
    forged_sync_resp.extend_from_slice(&1u64.to_be_bytes());
    forged_sync_resp.extend_from_slice(&(forged_bytes.len() as u32).to_be_bytes());
    forged_sync_resp.extend_from_slice(&forged_bytes);
    attacker_sender
        .broadcast(Bytes::from(forged_sync_resp))
        .await
        .expect("broadcast forged sync resp");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if host.stats().crdt_diffs_rejected >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(
        host.stats().crdt_diffs_rejected >= 2,
        "expected >= 2 rejected CRDT frames on mesh host, got {:?}",
        host.stats()
    );
    let events = host.moderation_events();
    assert!(
        events
            .iter()
            .any(|e| e.reason == ModerationReason::InvalidEnvelopeSignature),
        "expected InvalidEnvelopeSignature moderation event, got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e.reason, ModerationReason::HostOnlyOperation { .. })),
        "expected HostOnlyOperation moderation event for non-host SyncResp, got {events:?}"
    );
    assert!(
        host_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("marker")
            .is_none(),
        "mesh host LoroDoc must not import unsigned raw Loro or forged non-host SyncResp"
    );

    attacker_router.shutdown().await.unwrap();
    attacker_ep.close().await;
    host.shutdown().await.unwrap();
}
