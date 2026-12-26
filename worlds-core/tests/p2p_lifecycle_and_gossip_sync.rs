use std::collections::BTreeSet;
use std::error::Error;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::pin::Pin;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{presets, RelayMode};
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use iroh_gossip::{Event, Gossip, GossipReceiver, TopicId};
use iroh_tickets::endpoint::EndpointTicket;
use loro::{ExportMode, LoroDoc, LoroValue};
use n0_future::Stream;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use worlds_core::acl::current_unix_secs;
use worlds_core::net::direct::{
    new_host_world, run_host_with_endpoint, run_join_with_endpoint, run_session_with_config,
    DirectConfig, DirectStatus, ALPN,
};
use worlds_core::swarm::{
    run_planet_swarm, run_planet_swarm_stream, run_planet_swarm_with_rejoin, SwarmConfig,
    SwarmStatus,
};
use worlds_core::{
    AuthorizedWorldCrdt, DiffKind, ModerationReason, SignedDiffEnvelope,
    MAX_CRDT_ENVELOPE_FRAME_BYTES,
};

const BIND_RETRY_TIMEOUT: Duration = Duration::from_secs(2);
const BIND_RETRY_INTERVAL: Duration = Duration::from_millis(25);

fn is_addr_in_use(err: &(dyn Error + 'static)) -> bool {
    let mut current: Option<&(dyn Error + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            if io_err.kind() == ErrorKind::AddrInUse {
                return true;
            }
        }
        current = source.source();
    }
    false
}

/// Creates a fast, local-only `iroh::Endpoint` (no external relay or DNS required)
/// backed by a shared `MemoryLookup`.
///
/// When `bind_port != 0`, retries transient `AddrInUse` errors for up to
/// `BIND_RETRY_TIMEOUT` so host restart tests tolerate delayed OS socket teardown.
async fn local_endpoint(
    secret_key: Option<SecretKey>,
    alpns: Vec<Vec<u8>>,
    memory_lookup: MemoryLookup,
    bind_port: u16,
) -> Result<Endpoint> {
    let retry_addr_in_use = bind_port != 0;
    let bind_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, bind_port);
    let deadline = tokio::time::Instant::now() + BIND_RETRY_TIMEOUT;

    loop {
        let mut builder = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .address_lookup(memory_lookup.clone())
            .bind_addr(bind_addr)?;

        if !alpns.is_empty() {
            builder = builder.alpns(alpns.clone());
        }
        if let Some(key) = secret_key.clone() {
            builder = builder.secret_key(key);
        }

        match builder.bind().await {
            Ok(endpoint) => return Ok(endpoint),
            Err(err) if retry_addr_in_use && is_addr_in_use(&err) => {
                if tokio::time::Instant::now() >= deadline {
                    anyhow::bail!(
                        "bind local endpoint on {bind_addr} timed out after {BIND_RETRY_TIMEOUT:?}: {err}"
                    );
                }
                tokio::time::sleep(BIND_RETRY_INTERVAL).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// Helper to poll an `AuthorizedWorldCrdt`'s `"props"` map until `key == expected` or timeout.
async fn wait_for_prop(
    world: &Arc<Mutex<AuthorizedWorldCrdt>>,
    key: &str,
    expected: i64,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let matched = {
            let guard = world.lock().expect("world lock");
            if let LoroValue::Map(map) = guard.doc.get_map("props").get_deep_value() {
                matches!(map.get(key), Some(LoroValue::I64(v)) if *v == expected)
            } else {
                false
            }
        };
        if matched {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Helper to collect status events until a predicate matches or timeout expires.
async fn wait_for_status<T: Clone>(
    rx: &mut mpsc::UnboundedReceiver<T>,
    collected: &mut Vec<T>,
    timeout: Duration,
    mut pred: impl FnMut(&T) -> bool,
) -> bool {
    if collected.iter().any(&mut pred) {
        return true;
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(ev)) => {
                let matched = pred(&ev);
                collected.push(ev);
                if matched {
                    return true;
                }
            }
            _ => return false,
        }
    }
}

/// Test 1: Peer drop teardown in Section 6 `run_session`.
///
/// Verifies that when the remote peer drops its connection:
/// - Transport errors propagate out of `run_session` (no infinite datagram loop).
/// - All sibling tasks (`crdt_writer`, `crdt_reader`, `edit_sim`, `run_datagram_loop`)
///   cancel and exit cleanly with zero zombies.
/// - `DirectStatus::Disconnected` is emitted to the caller.
#[tokio::test]
async fn test_peer_drop_teardown() -> Result<()> {
    let lookup = MemoryLookup::new();
    let host_key = SecretKey::generate();
    let join_key = SecretKey::generate();
    let host_ep = local_endpoint(
        Some(host_key.clone()),
        vec![ALPN.to_vec()],
        lookup.clone(),
        0,
    )
    .await?;
    let join_ep = local_endpoint(Some(join_key.clone()), vec![], lookup.clone(), 0).await?;

    let host_addr = host_ep.addr();
    lookup.add_endpoint_info(host_addr.clone());

    let host_world = new_host_world(host_key)?;
    let now = current_unix_secs();
    let (join_token, _) = host_world
        .lock()
        .unwrap()
        .promote_to_builder(join_ep.id(), 3600, now)?;
    let mut join_crdt = AuthorizedWorldCrdt::new_joiner(join_key, host_ep.id())?;
    join_crdt.install_capability_token(join_token, now)?;
    let join_world = Arc::new(Mutex::new(join_crdt));
    let (status_tx, mut status_rx) = mpsc::unbounded_channel();

    let cfg = DirectConfig {
        datagram_interval: Duration::from_millis(20),
        edit_interval: Duration::from_millis(50),
        enable_edit_sim: true,
        ..Default::default()
    };

    let host_shutdown = CancellationToken::new();
    let host_ep_clone = host_ep.clone();
    let host_world_clone = Arc::clone(&host_world);
    let host_cfg = cfg.clone();
    let host_task = tokio::spawn(async move {
        let incoming = host_ep_clone.accept().await.expect("incoming peer");
        let conn = incoming.await.expect("handshake");
        let (send, recv) = conn.accept_bi().await.expect("accept_bi");
        run_session_with_config(
            "host",
            conn,
            host_world_clone,
            send,
            recv,
            host_shutdown,
            Some(status_tx),
            host_cfg,
            Arc::new(AtomicU32::new(1)),
        )
        .await
    });

    // Connect joiner and exchange initial snapshot + a live prop edit.
    let join_conn = join_ep.connect(host_addr, ALPN).await?;
    let (join_send, join_recv) = join_conn.open_bi().await?;
    let join_shutdown = CancellationToken::new();
    let join_world_clone = Arc::clone(&join_world);
    let join_conn_for_drop = join_conn.clone();
    let join_task = tokio::spawn(async move {
        run_session_with_config(
            "joiner",
            join_conn,
            join_world_clone,
            join_send,
            join_recv,
            join_shutdown,
            None,
            cfg,
            Arc::new(AtomicU32::new(1)),
        )
        .await
    });

    // Confirm live sync is working before dropping the peer.
    {
        let guard = join_world.lock().unwrap();
        guard.doc.get_map("props").insert("before_drop", 11_i64)?;
        guard.doc.commit();
    }
    assert!(
        wait_for_prop(&host_world, "before_drop", 11, Duration::from_secs(3)).await,
        "host should receive joiner's prop before disconnect"
    );

    // Drop the joiner connection abruptly.
    join_conn_for_drop.close(1u32.into(), b"simulated peer drop");

    // Host session must propagate the transport error promptly (not hang in datagram loop).
    let host_res = tokio::time::timeout(Duration::from_secs(3), host_task)
        .await
        .expect("host session did not tear down in time")?;
    assert!(
        host_res.is_err(),
        "host run_session should return Err on peer drop, got Ok"
    );

    // Joiner session must also tear down promptly.
    let join_res = tokio::time::timeout(Duration::from_secs(3), join_task)
        .await
        .expect("joiner session did not tear down in time")?;
    assert!(join_res.is_err(), "joiner run_session should return Err");

    // Verify Disconnected status event was emitted.
    let mut events = Vec::new();
    assert!(
        wait_for_status(&mut status_rx, &mut events, Duration::from_secs(1), |ev| {
            matches!(ev, DirectStatus::Disconnected { .. })
        })
        .await,
        "expected DirectStatus::Disconnected event, got {events:?}"
    );

    host_ep.close().await;
    join_ep.close().await;
    Ok(())
}

/// Test 2: Host rejoin loop, clean `None` exit, bounded backoff reconnect, and buffered edits.
///
/// Verifies:
/// - `run_host_with_endpoint` accepts a reconnecting peer in a loop and exits cleanly on `None`
///   when its endpoint closes (never panics).
/// - `run_join_with_endpoint` reconnects with bounded exponential backoff using the cached
///   `EndpointTicket` and emits `Disconnected` + `Reconnecting` + `Connected`.
/// - Local edits buffered in the joiner's `LoroDoc` while disconnected merge cleanly after
///   reconnect without dropping state.
#[tokio::test]
async fn test_host_rejoin_and_buffered_edits() -> Result<()> {
    let lookup = MemoryLookup::new();
    let host_key = SecretKey::from_bytes(&[77u8; 32]);
    let host_ep1 = local_endpoint(
        Some(host_key.clone()),
        vec![ALPN.to_vec()],
        lookup.clone(),
        0,
    )
    .await?;

    // Extract the bound local port so we can restart the host on the exact same cached ticket.
    let bound_port = host_ep1
        .bound_sockets()
        .into_iter()
        .find_map(|addr| match addr {
            std::net::SocketAddr::V4(v4) => Some(v4.port()),
            _ => None,
        })
        .expect("host bound IPv4 socket");

    let host_addr = host_ep1.addr();
    let host_id = host_ep1.id();
    let cached_ticket = EndpointTicket::new(host_addr.clone());
    lookup.add_endpoint_info(host_addr.clone());

    let join_key = SecretKey::from_bytes(&[78u8; 32]);
    let peer2_key = SecretKey::from_bytes(&[79u8; 32]);
    let host_world = new_host_world(host_key.clone())?;
    let now = current_unix_secs();
    let (join_token, _) =
        host_world
            .lock()
            .unwrap()
            .promote_to_builder(join_key.public(), 3600, now)?;

    let host_shutdown1 = CancellationToken::new();
    let fast_cfg = DirectConfig {
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
        max_reconnect_attempts: 15,
        datagram_interval: Duration::from_millis(25),
        edit_interval: Duration::from_millis(500),
        enable_edit_sim: false,
    };

    // Start host accept loop #1.
    let host_task1 = tokio::spawn(run_host_with_endpoint(
        host_ep1.clone(),
        Arc::clone(&host_world),
        host_shutdown1.clone(),
        None,
        fast_cfg.clone(),
    ));

    // Start joiner with cached ticket and status channel.
    let join_ep = local_endpoint(Some(join_key.clone()), vec![], lookup.clone(), 0).await?;
    let mut join_crdt = AuthorizedWorldCrdt::new_joiner(join_key, host_id)?;
    join_crdt.install_capability_token(join_token, now)?;
    let join_world = Arc::new(Mutex::new(join_crdt));
    let join_shutdown = CancellationToken::new();
    let (join_status_tx, mut join_status_rx) = mpsc::unbounded_channel();

    let join_task = tokio::spawn(run_join_with_endpoint(
        join_ep.clone(),
        cached_ticket,
        Arc::clone(&join_world),
        join_shutdown.clone(),
        Some(join_status_tx),
        fast_cfg.clone(),
    ));

    // Wait for initial connection.
    let mut join_events = Vec::new();
    assert!(
        wait_for_status(
            &mut join_status_rx,
            &mut join_events,
            Duration::from_secs(3),
            |ev| matches!(ev, DirectStatus::Connected { .. }),
        )
        .await,
        "joiner should connect initially: {join_events:?}"
    );

    // Sync an initial prop.
    {
        let guard = join_world.lock().unwrap();
        guard.doc.get_map("props").insert("initial_prop", 1_i64)?;
        guard.doc.commit();
    }
    assert!(wait_for_prop(&host_world, "initial_prop", 1, Duration::from_secs(3)).await);

    // Close host_ep1 directly (WITHOUT cancelling host_shutdown1) to prove `run_host` exits
    // cleanly on `endpoint.accept() -> None` instead of panicking!
    host_ep1.close().await;
    let host1_res = tokio::time::timeout(Duration::from_secs(3), host_task1)
        .await
        .expect("host_task1 should exit cleanly when endpoint closes")?;
    assert!(
        host1_res.is_ok(),
        "run_host must exit cleanly on None, got {host1_res:?}"
    );
    drop(host_ep1);

    // Joiner must emit Disconnected and Reconnecting.
    assert!(
        wait_for_status(
            &mut join_status_rx,
            &mut join_events,
            Duration::from_secs(3),
            |ev| matches!(ev, DirectStatus::Reconnecting { .. }),
        )
        .await,
        "joiner should enter Reconnecting backoff loop: {join_events:?}"
    );

    // Buffer a local edit on the joiner WHILE DISCONNECTED.
    {
        let guard = join_world.lock().unwrap();
        guard
            .doc
            .get_map("props")
            .insert("offline_buffered", 999_i64)?;
        guard.doc.commit();
    }

    // Restart the host on the same SecretKey + port (same cached EndpointTicket) with the same world.
    let host_ep2 = local_endpoint(
        Some(host_key),
        vec![ALPN.to_vec()],
        lookup.clone(),
        bound_port,
    )
    .await?;
    let host_shutdown2 = CancellationToken::new();
    let host_task2 = tokio::spawn(run_host_with_endpoint(
        host_ep2.clone(),
        Arc::clone(&host_world),
        host_shutdown2.clone(),
        None,
        fast_cfg.clone(),
    ));

    // Also make an edit on the host so we verify bidirectional merge on reconnect.
    {
        let guard = host_world.lock().unwrap();
        guard
            .doc
            .get_map("props")
            .insert("host_after_restart", 777_i64)?;
        guard.doc.commit();
    }

    // Wait for joiner to reconnect (second Connected event).
    let connected_before = join_events
        .iter()
        .filter(|e| matches!(e, DirectStatus::Connected { .. }))
        .count();
    let mut seen_connected = connected_before;
    assert!(
        wait_for_status(
            &mut join_status_rx,
            &mut join_events,
            Duration::from_secs(5),
            |ev| {
                if matches!(ev, DirectStatus::Connected { .. }) {
                    seen_connected += 1;
                    seen_connected > connected_before
                } else {
                    false
                }
            },
        )
        .await,
        "joiner should reconnect automatically: {join_events:?}"
    );

    // Verify buffered offline edit merged into host and host's new edit merged into joiner!
    assert!(
        wait_for_prop(&host_world, "offline_buffered", 999, Duration::from_secs(3)).await,
        "host should receive joiner's offline buffered edit after reconnect"
    );
    assert!(
        wait_for_prop(
            &join_world,
            "host_after_restart",
            777,
            Duration::from_secs(3)
        )
        .await,
        "joiner should receive host's post-restart edit after reconnect"
    );

    // Also verify the still-running host accepts a second peer sequentially after a drop.
    let peer2_ep = local_endpoint(Some(peer2_key.clone()), vec![], lookup.clone(), 0).await?;
    let peer2_world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_joiner(
        peer2_key, host_id,
    )?));
    let peer2_shutdown = CancellationToken::new();
    let peer2_task = tokio::spawn(run_join_with_endpoint(
        peer2_ep.clone(),
        EndpointTicket::new(host_addr),
        Arc::clone(&peer2_world),
        peer2_shutdown.clone(),
        None,
        fast_cfg,
    ));
    assert!(
        wait_for_prop(
            &peer2_world,
            "offline_buffered",
            999,
            Duration::from_secs(3)
        )
        .await,
        "second peer should be accepted by host loop and receive merged state"
    );

    // Clean shutdown of all tasks.
    join_shutdown.cancel();
    peer2_shutdown.cancel();
    host_shutdown2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), join_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), peer2_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), host_task2).await;
    host_ep2.close().await;
    join_ep.close().await;
    peer2_ep.close().await;
    Ok(())
}

struct SwarmNode {
    id: EndpointId,
    addr: EndpointAddr,
    endpoint: Endpoint,
    gossip: Gossip,
    router: Router,
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
}

async fn spawn_swarm_node(
    seed: u8,
    lookup: MemoryLookup,
    host_id: Option<EndpointId>,
) -> Result<SwarmNode> {
    let key = SecretKey::from_bytes(&[seed; 32]);
    let endpoint = local_endpoint(Some(key.clone()), vec![], lookup.clone(), 0).await?;
    let gossip = Gossip::builder().spawn(endpoint.clone());
    let router = Router::builder(endpoint.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .spawn();
    let addr = endpoint.addr();
    let id = endpoint.id();
    lookup.add_endpoint_info(addr.clone());
    let crdt = match host_id {
        None => AuthorizedWorldCrdt::new_host(key, 42, 64.0)?,
        Some(hid) => AuthorizedWorldCrdt::new_joiner(key, hid)?,
    };
    Ok(SwarmNode {
        id,
        addr,
        endpoint,
        gossip,
        router,
        world: Arc::new(Mutex::new(crdt)),
    })
}

fn fast_swarm_config(topic: TopicId) -> SwarmConfig {
    SwarmConfig {
        topic,
        avatar_interval: Duration::from_millis(100),
        edit_interval: Duration::from_secs(60),
        enable_edit_sim: false,
        enable_avatar_broadcast: false,
        sync_retry_initial_delay: Duration::from_millis(150),
        sync_retry_max_delay: Duration::from_millis(600),
        max_sync_attempts: 8,
        rejoin_initial_delay: Duration::from_millis(80),
        rejoin_max_delay: Duration::from_millis(300),
        max_rejoin_attempts: 8,
        suppress_sync_replies: false,
    }
}

/// Test 3: Swarm host departure and multi-peer bootstrap failover.
///
/// Verifies:
/// - Multi-peer bootstrap tickets (`[host, peer_b]`).
/// - `Event::NeighborUp` and `Event::NeighborDown` are tracked and surfaced via `SwarmStatus`.
/// - When the original host departs, surviving authorized builders continue syncing signed CRDT
///   edits and a new joiner bootstrapped with `[dead_host, peer_b, peer_c]` fails over to the
///   surviving peers and receives live signed diffs.
#[tokio::test]
async fn test_swarm_host_departure_and_failover() -> Result<()> {
    let lookup = MemoryLookup::new();
    let topic = TopicId::from_bytes([0x11; 32]);
    let cfg = fast_swarm_config(topic);

    let host = spawn_swarm_node(1, lookup.clone(), None).await?;
    let peer_b = spawn_swarm_node(2, lookup.clone(), Some(host.id)).await?;
    let peer_c = spawn_swarm_node(3, lookup.clone(), Some(host.id)).await?;
    let peer_d = spawn_swarm_node(4, lookup.clone(), Some(host.id)).await?;

    // Host promotes peer_b and peer_c to Builder before departing.
    {
        let now = current_unix_secs();
        let mut h = host.world.lock().unwrap();
        let (tok_b, _) = h.promote_to_builder(peer_b.id, 3600, now)?;
        let (tok_c, _) = h.promote_to_builder(peer_c.id, 3600, now)?;
        peer_b
            .world
            .lock()
            .unwrap()
            .install_capability_token(tok_b, now)?;
        peer_c
            .world
            .lock()
            .unwrap()
            .install_capability_token(tok_c, now)?;
        h.doc.get_map("props").insert("host_seed", 100_i64)?;
        h.doc.commit();
    }

    let host_shutdown = CancellationToken::new();
    let b_shutdown = CancellationToken::new();
    let c_shutdown = CancellationToken::new();
    let d_shutdown = CancellationToken::new();

    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let (d_tx, mut d_rx) = mpsc::unbounded_channel();

    let host_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "host",
        host.id,
        Arc::clone(&host.world),
        host.gossip.clone(),
        vec![],
        host_shutdown.clone(),
        None,
        cfg.clone(),
    ));

    let b_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        peer_b.id,
        Arc::clone(&peer_b.world),
        peer_b.gossip.clone(),
        vec![host.id],
        b_shutdown.clone(),
        Some(b_tx),
        cfg.clone(),
    ));

    assert!(
        wait_for_prop(&peer_b.world, "host_seed", 100, Duration::from_secs(5)).await,
        "peer_b should sync initial state from host"
    );

    // peer_c joins with multiple bootstrap peers: [host, peer_b].
    let c_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        peer_c.id,
        Arc::clone(&peer_c.world),
        peer_c.gossip.clone(),
        vec![host.id, peer_b.id],
        c_shutdown.clone(),
        Some(c_tx),
        cfg.clone(),
    ));

    assert!(
        wait_for_prop(&peer_c.world, "host_seed", 100, Duration::from_secs(5)).await,
        "peer_c should sync initial state via multi-peer bootstrap"
    );

    let mut b_events = Vec::new();
    let mut c_events = Vec::new();
    assert!(
        wait_for_status(&mut b_rx, &mut b_events, Duration::from_secs(3), |ev| {
            matches!(ev, SwarmStatus::NeighborUp { .. })
        })
        .await,
        "peer_b should observe NeighborUp"
    );
    assert!(
        wait_for_status(&mut c_rx, &mut c_events, Duration::from_secs(3), |ev| {
            matches!(ev, SwarmStatus::NeighborUp { .. })
        })
        .await,
        "peer_c should observe NeighborUp"
    );

    // Original host departs!
    host_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), host_task).await;
    host.router.shutdown().await?;
    host.endpoint.close().await;

    // Wait for surviving peer to observe NeighborDown(host.id).
    let host_id = host.id;
    let saw_down_b = wait_for_status(
        &mut b_rx,
        &mut b_events,
        Duration::from_secs(5),
        |ev| matches!(ev, SwarmStatus::NeighborDown { peer, .. } if *peer == host_id),
    )
    .await;
    let saw_down_c = wait_for_status(
        &mut c_rx,
        &mut c_events,
        Duration::from_secs(5),
        |ev| matches!(ev, SwarmStatus::NeighborDown { peer, .. } if *peer == host_id),
    )
    .await;
    assert!(
        saw_down_b || saw_down_c,
        "at least one surviving peer should observe NeighborDown for departed host"
    );

    // Surviving authorized builders continue syncing new signed edits after host departure.
    {
        let guard = peer_b.world.lock().unwrap();
        guard
            .doc
            .get_map("props")
            .insert("after_host_left", 202_i64)?;
        guard.doc.commit();
    }
    assert!(
        wait_for_prop(
            &peer_c.world,
            "after_host_left",
            202,
            Duration::from_secs(5)
        )
        .await,
        "peer_c should receive signed edits from peer_b after host departs"
    );

    // peer_d rejoins with cached prior world snapshot using multi-peer bootstrap including the dead
    // host + surviving peers, verifying bootstrap failover and live signed diff propagation!
    let cached_snapshot = peer_b
        .world
        .lock()
        .unwrap()
        .doc
        .export(ExportMode::Snapshot)?;
    peer_d.world.lock().unwrap().doc.import(&cached_snapshot)?;
    let d_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        peer_d.id,
        Arc::clone(&peer_d.world),
        peer_d.gossip.clone(),
        vec![host.id, peer_b.id, peer_c.id],
        d_shutdown.clone(),
        Some(d_tx),
        cfg,
    ));

    let mut d_events = Vec::new();
    let b_id = peer_b.id;
    let c_id = peer_c.id;
    assert!(
        wait_for_status(&mut d_rx, &mut d_events, Duration::from_secs(5), |ev| {
            matches!(ev, SwarmStatus::NeighborUp { peer, .. } if *peer == b_id || *peer == c_id)
        })
        .await,
        "peer_d should fail over to surviving bootstrap peers: {d_events:?}"
    );

    // Once peer_d has joined via surviving peers, live signed edits from peer_b propagate to peer_d.
    {
        let guard = peer_b.world.lock().unwrap();
        guard
            .doc
            .get_map("props")
            .insert("live_after_failover", 303_i64)?;
        guard.doc.commit();
    }
    assert!(
        wait_for_prop(
            &peer_d.world,
            "live_after_failover",
            303,
            Duration::from_secs(5)
        )
        .await,
        "peer_d should receive live signed diffs from surviving builder peer_b after failover"
    );

    // Clean shutdown.
    b_shutdown.cancel();
    c_shutdown.cancel();
    d_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), b_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), c_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), d_task).await;
    peer_b.router.shutdown().await?;
    peer_c.router.shutdown().await?;
    peer_d.router.shutdown().await?;
    let _ = (host.addr, peer_b.addr, peer_c.addr, peer_d.addr);
    Ok(())
}

/// Stream wrapper over a real `GossipReceiver` that allows deterministic injection of
/// `Event::Lagged` and temporary dropping of incoming `Event::Received` messages to simulate
/// a lagged gossip consumer on a live swarm.
struct InjectableGossipStream {
    inner: GossipReceiver,
    inject_rx: mpsc::UnboundedReceiver<Event>,
    drop_received: Arc<std::sync::atomic::AtomicBool>,
}

impl Stream for InjectableGossipStream {
    type Item = <GossipReceiver as Stream>::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Poll::Ready(Some(injected)) = self.inject_rx.poll_recv(cx) {
            return Poll::Ready(Some(Ok(injected)));
        }
        loop {
            match Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(Event::Received(_))))
                    if self
                        .drop_received
                        .load(std::sync::atomic::Ordering::Relaxed) =>
                {
                    // Drop incoming messages while lagged to prove Event::Lagged triggers resync.
                    continue;
                }
                other => return other,
            }
        }
    }
}

/// Test 4: `Event::Lagged` surfaces through status channel and triggers delta resync.
#[tokio::test]
async fn test_swarm_lagged_resync() -> Result<()> {
    let lookup = MemoryLookup::new();
    let topic = TopicId::from_bytes([0x22; 32]);
    let cfg = fast_swarm_config(topic);

    let peer_a = spawn_swarm_node(11, lookup.clone(), None).await?;
    let peer_b = spawn_swarm_node(12, lookup.clone(), Some(peer_a.id)).await?;

    {
        let guard = peer_a.world.lock().unwrap();
        guard.doc.get_map("props").insert("initial", 1_i64)?;
        guard.doc.commit();
    }

    let (a_sender, a_receiver) = peer_a.gossip.subscribe(topic, vec![]).await?.split();
    let (b_sender, mut b_receiver) = peer_b
        .gossip
        .subscribe(topic, vec![peer_a.id])
        .await?
        .split();

    let a_shutdown = CancellationToken::new();
    let b_shutdown = CancellationToken::new();
    let (b_status_tx, mut b_status_rx) = mpsc::unbounded_channel();

    let a_task = tokio::spawn(run_planet_swarm(
        "host",
        peer_a.id,
        Arc::clone(&peer_a.world),
        a_sender,
        a_receiver,
        a_shutdown.clone(),
        None,
        cfg.clone(),
    ));

    // Wait for peer_b to join the live gossip topic before wrapping its receiver.
    b_receiver.joined().await?;
    let (inject_tx, inject_rx) = mpsc::unbounded_channel();
    let drop_received = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wrapped_stream = InjectableGossipStream {
        inner: b_receiver,
        inject_rx,
        drop_received: Arc::clone(&drop_received),
    };

    let b_neighbors = Arc::new(tokio::sync::RwLock::new(BTreeSet::from([peer_a.id])));
    let b_task = tokio::spawn(run_planet_swarm_stream(
        "joiner",
        peer_b.id,
        Arc::clone(&peer_b.world),
        b_sender,
        wrapped_stream,
        b_neighbors,
        b_shutdown.clone(),
        Some(b_status_tx),
        cfg,
        Arc::new(AtomicU32::new(1)),
    ));

    // Confirm initial sync works.
    assert!(
        wait_for_prop(&peer_b.world, "initial", 1, Duration::from_secs(5)).await,
        "peer_b should sync initial state"
    );

    // Simulate lag: drop incoming live diffs on peer_b while peer_a commits a new edit.
    drop_received.store(true, std::sync::atomic::Ordering::Relaxed);
    {
        let guard = peer_a.world.lock().unwrap();
        guard
            .doc
            .get_map("props")
            .insert("missed_during_lag", 1234_i64)?;
        guard.doc.commit();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Confirm peer_b missed the live broadcast.
    assert!(
        !wait_for_prop(
            &peer_b.world,
            "missed_during_lag",
            1234,
            Duration::from_millis(100)
        )
        .await,
        "peer_b should not have received the dropped diff before Event::Lagged"
    );

    // Stop dropping and inject Event::Lagged.
    drop_received.store(false, std::sync::atomic::Ordering::Relaxed);
    inject_tx.send(Event::Lagged)?;

    // Verify SwarmStatus::Lagged is surfaced and delta resync recovers the missed edit.
    let mut b_events = Vec::new();
    assert!(
        wait_for_status(
            &mut b_status_rx,
            &mut b_events,
            Duration::from_secs(3),
            |ev| { matches!(ev, SwarmStatus::Lagged) }
        )
        .await,
        "SwarmStatus::Lagged should be emitted: {b_events:?}"
    );
    assert!(
        wait_for_prop(
            &peer_b.world,
            "missed_during_lag",
            1234,
            Duration::from_secs(5)
        )
        .await,
        "Event::Lagged must trigger delta resync to recover missed CRDT edits"
    );

    a_shutdown.cancel();
    b_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), a_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), b_task).await;
    peer_a.router.shutdown().await?;
    peer_b.router.shutdown().await?;
    Ok(())
}

/// Test 5: Single-responder delta sync and responder failover on timeout retry.
///
/// Verifies:
/// - Only the lowest active host `EndpointId` replies to `MSG_SYNC_REQ` (not all peers broadcasting
///   snapshots), and the reply uses host-signed `ExportMode::updates(&vv)` (strictly smaller than
///   full `ExportMode::Snapshot` when the joiner already has prior history).
/// - If the elected lowest responder drops/fails to answer before timeout, the joiner retries
///   with incremented `attempt` and the next active host peer answers.
#[tokio::test]
async fn test_single_responder_delta_sync_and_responder_failover() -> Result<()> {
    let lookup = MemoryLookup::new();
    let topic = TopicId::from_bytes([0x33; 32]);

    // Pre-sort 3 deterministic seeds by EndpointId so we know exact lowest/middle/highest
    // before constructing AuthorizedWorldCrdt with `node_lowest` as Host.
    let mut seeds = [21u8, 22u8, 23u8];
    seeds.sort_by_key(|&s| SecretKey::from_bytes(&[s; 32]).public());
    let low_host_id = SecretKey::from_bytes(&[seeds[0]; 32]).public();

    let node_lowest = spawn_swarm_node(seeds[0], lookup.clone(), None).await?;
    let node_middle = spawn_swarm_node(seeds[1], lookup.clone(), Some(low_host_id)).await?;
    let node_highest = spawn_swarm_node(seeds[2], lookup.clone(), Some(low_host_id)).await?;
    assert!(node_lowest.id < node_middle.id && node_middle.id < node_highest.id);

    // Build a shared doc with sizable base history + one new delta edit.
    let base_doc = LoroDoc::new();
    let base_props = base_doc.get_map("props");
    for i in 0..40_i64 {
        base_props.insert(&format!("base_prop_{i:02}"), i)?;
    }
    base_doc.commit();
    let base_snapshot = base_doc.export(ExportMode::Snapshot)?;
    let base_vv = base_doc.oplog_vv();

    // Add one new edit on top of base_doc so delta is much smaller than full snapshot.
    base_doc
        .get_map("props")
        .insert("delta_only_prop", 555_i64)?;
    base_doc.commit();
    let full_snapshot = base_doc.export(ExportMode::Snapshot)?;
    let expected_delta = base_doc.export(ExportMode::updates(&base_vv))?;
    assert!(
        expected_delta.len() < full_snapshot.len(),
        "delta ({}) must be strictly smaller than full snapshot ({})",
        expected_delta.len(),
        full_snapshot.len()
    );

    // Import full state into all 3 swarm peers.
    for node in [&node_lowest, &node_middle, &node_highest] {
        node.world.lock().unwrap().doc.import(&full_snapshot)?;
    }

    // Part 1: Normal single-responder delta sync (lowest active host answers, others stay silent).
    let cfg = fast_swarm_config(topic);
    let low_shutdown = CancellationToken::new();
    let mid_shutdown = CancellationToken::new();
    let high_shutdown = CancellationToken::new();

    let (low_tx, mut low_rx) = mpsc::unbounded_channel();
    let (mid_tx, mut mid_rx) = mpsc::unbounded_channel();
    let (high_tx, mut high_rx) = mpsc::unbounded_channel();

    // Fully connect the 3 peers so all 3 have identical active_neighbors views.
    let low_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "host",
        node_lowest.id,
        Arc::clone(&node_lowest.world),
        node_lowest.gossip.clone(),
        vec![],
        low_shutdown.clone(),
        Some(low_tx),
        cfg.clone(),
    ));
    let mid_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        node_middle.id,
        Arc::clone(&node_middle.world),
        node_middle.gossip.clone(),
        vec![node_lowest.id],
        mid_shutdown.clone(),
        Some(mid_tx),
        cfg.clone(),
    ));
    let high_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        node_highest.id,
        Arc::clone(&node_highest.world),
        node_highest.gossip.clone(),
        vec![node_lowest.id, node_middle.id],
        high_shutdown.clone(),
        Some(high_tx),
        cfg.clone(),
    ));

    // Wait until middle & highest have seen lowest as a neighbor.
    let mut low_events = Vec::new();
    let mut mid_events = Vec::new();
    let mut high_events = Vec::new();
    let low_id = node_lowest.id;
    assert!(
        wait_for_status(&mut mid_rx, &mut mid_events, Duration::from_secs(5), |ev| {
            matches!(ev, SwarmStatus::NeighborUp { peer, .. } if *peer == low_id)
        })
        .await
    );
    assert!(
        wait_for_status(
            &mut high_rx,
            &mut high_events,
            Duration::from_secs(5),
            |ev| { matches!(ev, SwarmStatus::NeighborUp { peer, .. } if *peer == low_id) }
        )
        .await
    );
    // Give gossip mesh a brief moment to settle neighbor lists across all 3 peers.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Joiner J1 already has base_snapshot and needs only the delta (`delta_only_prop`).
    let joiner1 = spawn_swarm_node(24, lookup.clone(), Some(low_host_id)).await?;
    joiner1.world.lock().unwrap().doc.import(&base_snapshot)?;
    let j1_shutdown = CancellationToken::new();
    let j1_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        joiner1.id,
        Arc::clone(&joiner1.world),
        joiner1.gossip.clone(),
        vec![node_lowest.id, node_middle.id, node_highest.id],
        j1_shutdown.clone(),
        None,
        cfg.clone(),
    ));

    assert!(
        wait_for_prop(
            &joiner1.world,
            "delta_only_prop",
            555,
            Duration::from_secs(5)
        )
        .await,
        "joiner1 should receive delta_only_prop via host-signed delta sync"
    );

    // Wait briefly for any erroneous duplicate replies, then drain all responder events.
    tokio::time::sleep(Duration::from_millis(250)).await;
    while let Ok(ev) = low_rx.try_recv() {
        low_events.push(ev);
    }
    while let Ok(ev) = mid_rx.try_recv() {
        mid_events.push(ev);
    }
    while let Ok(ev) = high_rx.try_recv() {
        high_events.push(ev);
    }

    let j1_id = joiner1.id;
    let low_replies: Vec<usize> = low_events
        .iter()
        .filter_map(|e| match e {
            SwarmStatus::SyncResponded {
                requester, bytes, ..
            } if *requester == j1_id => Some(*bytes),
            _ => None,
        })
        .collect();
    let mid_replies: usize = mid_events
        .iter()
        .filter(
            |e| matches!(e, SwarmStatus::SyncResponded { requester, .. } if *requester == j1_id),
        )
        .count();
    let high_replies: usize = high_events
        .iter()
        .filter(
            |e| matches!(e, SwarmStatus::SyncResponded { requester, .. } if *requester == j1_id),
        )
        .count();

    assert_eq!(
        low_replies.len(),
        1,
        "lowest active host peer must reply exactly once to joiner1; low={low_replies:?}, mid={mid_replies}, high={high_replies}"
    );
    assert_eq!(
        mid_replies + high_replies,
        0,
        "non-elected peers must not broadcast snapshot/delta replies; mid={mid_replies}, high={high_replies}"
    );
    assert!(
        low_replies[0] < full_snapshot.len(),
        "responder must send delta ({}B) rather than full snapshot ({}B)",
        low_replies[0],
        full_snapshot.len()
    );

    // Clean up Part 1.
    j1_shutdown.cancel();
    low_shutdown.cancel();
    mid_shutdown.cancel();
    high_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), j1_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), low_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), mid_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), high_task).await;
    joiner1.router.shutdown().await?;
    node_lowest.router.shutdown().await?;
    node_middle.router.shutdown().await?;
    node_highest.router.shutdown().await?;

    // Part 2: Elected responder (`peer_first`, non-host/suppressed) does not reply -> timeout
    // retry elects `peer_second` (host), which replies with a host-signed delta.
    let lookup2 = MemoryLookup::new();
    let topic2 = TopicId::from_bytes([0x34; 32]);
    let mut seeds2 = [31u8, 32u8];
    seeds2.sort_by_key(|&s| SecretKey::from_bytes(&[s; 32]).public());
    let second_host_id = SecretKey::from_bytes(&[seeds2[1]; 32]).public();

    let peer_first = spawn_swarm_node(seeds2[0], lookup2.clone(), Some(second_host_id)).await?;
    let peer_second = spawn_swarm_node(seeds2[1], lookup2.clone(), None).await?;
    assert!(peer_first.id < peer_second.id);

    peer_first
        .world
        .lock()
        .unwrap()
        .doc
        .import(&full_snapshot)?;
    peer_second
        .world
        .lock()
        .unwrap()
        .doc
        .import(&full_snapshot)?;

    let mut silent_cfg = fast_swarm_config(topic2);
    silent_cfg.suppress_sync_replies = true; // Simulate elected responder dropping before replying.
    let normal_cfg = fast_swarm_config(topic2);

    let first_shutdown = CancellationToken::new();
    let second_shutdown = CancellationToken::new();
    let (second_tx, mut second_rx) = mpsc::unbounded_channel();

    let first_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        peer_first.id,
        Arc::clone(&peer_first.world),
        peer_first.gossip.clone(),
        vec![],
        first_shutdown.clone(),
        None,
        silent_cfg,
    ));
    let second_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "host",
        peer_second.id,
        Arc::clone(&peer_second.world),
        peer_second.gossip.clone(),
        vec![peer_first.id],
        second_shutdown.clone(),
        Some(second_tx),
        normal_cfg.clone(),
    ));

    let mut second_events = Vec::new();
    let first_id = peer_first.id;
    assert!(
        wait_for_status(
            &mut second_rx,
            &mut second_events,
            Duration::from_secs(5),
            |ev| matches!(ev, SwarmStatus::NeighborUp { peer, .. } if *peer == first_id),
        )
        .await
    );
    tokio::time::sleep(Duration::from_millis(150)).await;

    let joiner2 = spawn_swarm_node(33, lookup2.clone(), Some(second_host_id)).await?;
    let j2_shutdown = CancellationToken::new();
    let (j2_tx, mut j2_rx) = mpsc::unbounded_channel();
    let j2_task = tokio::spawn(run_planet_swarm_with_rejoin(
        "joiner",
        joiner2.id,
        Arc::clone(&joiner2.world),
        joiner2.gossip.clone(),
        vec![peer_first.id, peer_second.id],
        j2_shutdown.clone(),
        Some(j2_tx),
        normal_cfg,
    ));

    // Joiner2 must timeout on attempt 0 (unanswered by peer_first), retry on attempt 1,
    // and receive the host-signed delta from peer_second!
    assert!(
        wait_for_prop(
            &joiner2.world,
            "delta_only_prop",
            555,
            Duration::from_secs(5)
        )
        .await,
        "joiner2 should recover via timeout retry selecting the next active host peer"
    );

    let mut j2_events = Vec::new();
    assert!(
        wait_for_status(&mut j2_rx, &mut j2_events, Duration::from_secs(2), |ev| {
            matches!(ev, SwarmStatus::SyncRequested { attempt } if *attempt >= 1)
        })
        .await,
        "joiner2 should have retried MSG_SYNC_REQ with attempt >= 1: {j2_events:?}"
    );

    let j2_id = joiner2.id;
    assert!(
        wait_for_status(
            &mut second_rx,
            &mut second_events,
            Duration::from_secs(2),
            |ev| matches!(ev, SwarmStatus::SyncResponded { requester, .. } if *requester == j2_id),
        )
        .await,
        "peer_second should have been elected on retry to answer joiner2"
    );

    j2_shutdown.cancel();
    first_shutdown.cancel();
    second_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), j2_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), first_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), second_task).await;
    joiner2.router.shutdown().await?;
    peer_first.router.shutdown().await?;
    peer_second.router.shutdown().await?;
    Ok(())
}

/// Test 6: Adversarial loopback verification on `run_planet_swarm`.
///
/// Sends an unsigned raw Loro update (`marker = "unauth-swarm-test"`), an oversized
/// `MSG_CRDT_DIFF` frame, and a forged non-host `MSG_SYNC_RESP` from an unauthorized peer
/// and verifies that all three are dropped with `SwarmStatus::Moderation` and never mutate `LoroDoc`.
#[tokio::test]
async fn test_swarm_rejects_unsigned_oversized_and_non_host_frames() -> Result<()> {
    let lookup = MemoryLookup::new();
    let topic = TopicId::from_bytes([0x66; 32]);
    let cfg = fast_swarm_config(topic);

    let max_wire = MAX_CRDT_ENVELOPE_FRAME_BYTES + 1024;
    let host_key = SecretKey::from_bytes(&[41u8; 32]);
    let host_ep = local_endpoint(Some(host_key.clone()), vec![], lookup.clone(), 0).await?;
    let host_gossip = Gossip::builder()
        .max_message_size(max_wire)
        .spawn(host_ep.clone());
    let host_router = Router::builder(host_ep.clone())
        .accept(iroh_gossip::ALPN, host_gossip.clone())
        .spawn();
    lookup.add_endpoint_info(host_ep.addr());
    let host_id = host_ep.id();
    let host_world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_host(
        host_key, 42, 64.0,
    )?));

    let attacker_key = SecretKey::from_bytes(&[42u8; 32]);
    let attacker_ep = local_endpoint(Some(attacker_key.clone()), vec![], lookup.clone(), 0).await?;
    let attacker_gossip = Gossip::builder()
        .max_message_size(max_wire)
        .spawn(attacker_ep.clone());
    let attacker_router = Router::builder(attacker_ep.clone())
        .accept(iroh_gossip::ALPN, attacker_gossip.clone())
        .spawn();
    lookup.add_endpoint_info(attacker_ep.addr());

    let (host_sender, host_receiver) = host_gossip.subscribe(topic, vec![]).await?.split();
    let (attacker_sender, mut attacker_receiver) = attacker_gossip
        .subscribe(topic, vec![host_id])
        .await?
        .split();

    let host_shutdown = CancellationToken::new();
    let (status_tx, mut status_rx) = mpsc::unbounded_channel();
    let host_task = tokio::spawn(run_planet_swarm(
        "host",
        host_id,
        Arc::clone(&host_world),
        host_sender,
        host_receiver,
        host_shutdown.clone(),
        Some(status_tx),
        cfg,
    ));

    attacker_receiver.joined().await?;

    let rogue_doc = LoroDoc::new();
    rogue_doc
        .get_map("props")
        .insert("marker", "unauth-swarm-test")?;
    rogue_doc.commit();
    let raw_loro = rogue_doc.export(ExportMode::all_updates())?;

    // 1. Unsigned raw Loro frame on MSG_CRDT_DIFF (0x01) over live gossip.
    let mut unsigned_frame = Vec::with_capacity(1 + raw_loro.len());
    unsigned_frame.push(0x01);
    unsigned_frame.extend_from_slice(&raw_loro);
    attacker_sender
        .broadcast(Bytes::from(unsigned_frame))
        .await?;

    // 2. Oversized MSG_CRDT_DIFF frame exceeding MAX_CRDT_ENVELOPE_FRAME_BYTES over live gossip
    //    to verify swarm's pre-decode frame size guard.
    let mut oversized_frame = vec![0u8; 1 + MAX_CRDT_ENVELOPE_FRAME_BYTES + 16];
    oversized_frame[0] = 0x01;
    attacker_sender
        .broadcast(Bytes::from(oversized_frame))
        .await?;

    // 3. Forged non-host MSG_SYNC_RESP (0x04) carrying an AuthoritativeSnapshot signed by attacker.
    let forged_env = SignedDiffEnvelope::sign(
        &attacker_key,
        DiffKind::AuthoritativeSnapshot,
        1,
        None,
        raw_loro,
    );
    let forged_bytes = forged_env.encode()?;
    let mut forged_sync_resp = Vec::with_capacity(1 + 32 + 8 + 4 + forged_bytes.len());
    forged_sync_resp.push(0x04);
    forged_sync_resp.extend_from_slice(host_id.as_bytes());
    forged_sync_resp.extend_from_slice(&1u64.to_be_bytes());
    forged_sync_resp.extend_from_slice(&(forged_bytes.len() as u32).to_be_bytes());
    forged_sync_resp.extend_from_slice(&forged_bytes);
    attacker_sender
        .broadcast(Bytes::from(forged_sync_resp))
        .await?;

    let mut events = Vec::new();
    assert!(
        wait_for_status(&mut status_rx, &mut events, Duration::from_secs(5), |ev| {
            matches!(
                ev,
                SwarmStatus::Moderation(m) if m.reason == ModerationReason::InvalidEnvelopeSignature
            )
        })
        .await,
        "expected InvalidEnvelopeSignature moderation event, got {events:?}"
    );
    assert!(
        wait_for_status(&mut status_rx, &mut events, Duration::from_secs(5), |ev| {
            matches!(
                ev,
                SwarmStatus::Moderation(m) if matches!(m.reason, ModerationReason::PayloadTooLarge { .. })
            )
        })
        .await,
        "expected PayloadTooLarge moderation event, got {events:?}"
    );
    assert!(
        wait_for_status(&mut status_rx, &mut events, Duration::from_secs(5), |ev| {
            matches!(
                ev,
                SwarmStatus::Moderation(m) if matches!(m.reason, ModerationReason::HostOnlyOperation { .. })
            )
        })
        .await,
        "expected HostOnlyOperation moderation event for non-host MSG_SYNC_RESP, got {events:?}"
    );

    assert!(
        host_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("marker")
            .is_none(),
        "swarm host LoroDoc must not import unsigned raw Loro or forged non-host frames"
    );

    host_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), host_task).await;
    attacker_router.shutdown().await?;
    attacker_ep.close().await;
    host_router.shutdown().await?;
    host_ep.close().await;
    Ok(())
}

/// Test 7: Adversarial loopback verification on `direct::run_session_with_config`.
///
/// Connects an unauthorized peer directly over `direct::ALPN` and writes an unsigned raw Loro
/// frame (`marker = "unauth-direct-test"`), verifying that it is rejected with
/// `DirectStatus::Moderation(MalformedLoroBlob)` and does not mutate `LoroDoc`.
#[tokio::test]
async fn test_direct_session_rejects_unsigned_raw_loro_frame() -> Result<()> {
    let lookup = MemoryLookup::new();
    let host_key = SecretKey::generate();
    let host_ep = local_endpoint(
        Some(host_key.clone()),
        vec![ALPN.to_vec()],
        lookup.clone(),
        0,
    )
    .await?;
    let attacker_ep = local_endpoint(None, vec![], lookup.clone(), 0).await?;

    let host_addr = host_ep.addr();
    lookup.add_endpoint_info(host_addr.clone());

    let host_world = new_host_world(host_key)?;
    let (status_tx, mut status_rx) = mpsc::unbounded_channel();
    let host_shutdown = CancellationToken::new();
    let host_ep_clone = host_ep.clone();
    let host_world_clone = Arc::clone(&host_world);
    let host_shutdown_clone = host_shutdown.clone();
    let cfg = DirectConfig {
        enable_edit_sim: false,
        ..Default::default()
    };
    let host_task = tokio::spawn(async move {
        let incoming = host_ep_clone.accept().await.expect("incoming peer");
        let conn = incoming.await.expect("handshake");
        let (send, recv) = conn.accept_bi().await.expect("accept_bi");
        run_session_with_config(
            "host",
            conn,
            host_world_clone,
            send,
            recv,
            host_shutdown_clone,
            Some(status_tx),
            cfg,
            Arc::new(AtomicU32::new(1)),
        )
        .await
    });

    let conn = attacker_ep.connect(host_addr, ALPN).await?;
    let (mut send, _recv) = conn.open_bi().await?;

    let rogue_doc = LoroDoc::new();
    rogue_doc
        .get_map("props")
        .insert("marker", "unauth-direct-test")?;
    rogue_doc.commit();
    let raw_loro = rogue_doc.export(ExportMode::all_updates())?;

    // Send MSG_CRDT_DIFF (0x01) carrying raw unsigned Loro bytes (no SignedDiffEnvelope).
    let frame_len = (1 + raw_loro.len()) as u32;
    send.write_all(&frame_len.to_be_bytes()).await?;
    send.write_all(&[0x01]).await?;
    send.write_all(&raw_loro).await?;
    send.flush().await?;

    let mut events = Vec::new();
    assert!(
        wait_for_status(&mut status_rx, &mut events, Duration::from_secs(5), |ev| {
            matches!(
                ev,
                DirectStatus::Moderation(m) if m.reason == ModerationReason::InvalidEnvelopeSignature
            )
        })
        .await,
        "expected DirectStatus::Moderation(InvalidEnvelopeSignature), got {events:?}"
    );

    assert!(
        host_world
            .lock()
            .unwrap()
            .doc
            .get_map("props")
            .get("marker")
            .is_none(),
        "direct session host LoroDoc must not import unsigned raw Loro frame"
    );

    host_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), host_task).await;
    attacker_ep.close().await;
    host_ep.close().await;
    Ok(())
}

#[tokio::test]
async fn test_local_endpoint_retries_transient_addr_in_use() -> Result<()> {
    let occupied = std::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    let occupied_port = match occupied.local_addr()? {
        std::net::SocketAddr::V4(v4) => v4.port(),
        std::net::SocketAddr::V6(_) => anyhow::bail!("expected IPv4 socket addr"),
    };

    let release_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(occupied);
    });

    let ep = local_endpoint(
        None,
        vec![ALPN.to_vec()],
        MemoryLookup::new(),
        occupied_port,
    )
    .await?;
    release_task.await?;

    let bound_ports: Vec<u16> = ep
        .bound_sockets()
        .into_iter()
        .filter_map(|addr| match addr {
            std::net::SocketAddr::V4(v4) => Some(v4.port()),
            std::net::SocketAddr::V6(_) => None,
        })
        .collect();
    assert!(
        bound_ports.contains(&occupied_port),
        "expected endpoint to bind port {occupied_port}, got {bound_ports:?}"
    );

    ep.close().await;
    Ok(())
}
