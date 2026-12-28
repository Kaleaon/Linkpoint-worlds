#![cfg(feature = "full")]

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iroh::endpoint::presets;
use iroh::Endpoint;
use tempfile::TempDir;
use tokio::sync::Mutex as AsyncMutex;
use worlds_core::manifold::{Manifold, Vec3d};
use worlds_core::net::{ticket_for, HostSession, PeerSession, ReconnectConfig, ALPN};
use worlds_core::session_core::{
    ConnectionState, CoreSessionEvent, HostWorldConfig, JoinWorldConfig, PlaceObjectRequest,
    SessionCore,
};
use worlds_core::terrain::PlanetParams;
use worlds_core::WorldDoc;

/// Serializes tests that bind the fixed localhost Track B ports (18806/18807).
static LOCAL_NET_LOCK: Mutex<()> = Mutex::new(());

fn host_local_with_retry(
    host: &SessionCore,
    cfg: HostWorldConfig,
) -> worlds_core::session_core::SessionInfo {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match host.host_world(cfg.clone()) {
            Ok(info) => return info,
            Err(e)
                if e.to_string().contains("Failed to bind sockets")
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("host_world failed: {e}"),
        }
    }
}

fn join_local_with_retry(
    guest: &SessionCore,
    cfg: JoinWorldConfig,
    reconnect_cfg: ReconnectConfig,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match guest.join_world_with_reconnect_config(cfg.clone(), reconnect_cfg.clone()) {
            Ok(_) => return,
            Err(e)
                if e.to_string().contains("Failed to bind sockets")
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("join_world_with_reconnect_config failed: {e}"),
        }
    }
}

fn isolated_state_dir(label: &str) -> TempDir {
    tempfile::Builder::new()
        .prefix(&format!("lp-join-reconnect-{label}-"))
        .tempdir()
        .expect("create isolated state dir")
}

#[tokio::test]
async fn peer_session_wait_disconnected_triggers_on_host_shutdown() {
    let host_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        .bind_addr((Ipv4Addr::LOCALHOST, 0))
        .expect("host bind_addr")
        .bind()
        .await
        .expect("host bind");
    let peer_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        .bind_addr((Ipv4Addr::LOCALHOST, 0))
        .expect("peer bind_addr")
        .bind()
        .await
        .expect("peer bind");

    let host_doc = WorldDoc::new(
        PlanetParams {
            seed: 42,
            gen_version: 1,
            radius: 64.0,
        },
        Manifold::Sphere,
        "Disconnect Proof",
        &host_ep.id().to_string(),
    );
    let host_session = HostSession::start(
        host_ep.clone(),
        Arc::new(AsyncMutex::new(host_doc)),
        4,
        None,
    );
    let ticket = ticket_for(&host_ep);

    let peer_session = PeerSession::join(
        &peer_ep,
        &ticket,
        WorldDoc::from_doc(worlds_core::loro::LoroDoc::new()),
        Some("Tester"),
    )
    .await
    .expect("peer join");

    host_session.shutdown().await;
    host_ep.close().await;

    let reason = tokio::time::timeout(Duration::from_secs(5), peer_session.wait_disconnected())
        .await
        .expect("wait_disconnected should resolve promptly on host shutdown");
    assert!(!reason.is_empty(), "disconnect reason should be non-empty");

    peer_session.close().await;
    peer_ep.close().await;
}

#[test]
fn join_emits_reconnecting_disconnected_clears_stale_peers_and_exits_promptly_on_leave() {
    let _guard = LOCAL_NET_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let host_dir = isolated_state_dir("host-disc");
    let guest_dir = isolated_state_dir("guest-disc");

    let host = SessionCore::new();
    let host_info = host_local_with_retry(
        &host,
        HostWorldConfig {
            state_dir: host_dir.path().to_string_lossy().to_string(),
            display_name: "Host".to_string(),
            world_name: "Disconnect Proof".to_string(),
            manifold: Manifold::Sphere,
            seed: 42,
            gen_version: 1,
            radius: 64.0,
            max_peers: 8,
            relay_urls: Vec::new(),
            local_only: true,
        },
    );
    let ticket = host_info.ticket.expect("host ticket");

    let guest = SessionCore::new();
    let reconnect_cfg = ReconnectConfig {
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(80),
        max_reconnect_attempts: 3,
        connect_timeout: Duration::from_millis(150),
    };
    join_local_with_retry(
        &guest,
        JoinWorldConfig {
            state_dir: guest_dir.path().to_string_lossy().to_string(),
            display_name: "Guest".to_string(),
            ticket: ticket.clone(),
            relay_urls: Vec::new(),
            local_only: true,
        },
        reconnect_cfg,
    );

    assert_eq!(guest.connection_state(), ConnectionState::Connected);
    assert!(!guest.recovery_banner().visible);

    // Connect a second lightweight peer on an ephemeral localhost port and send an avatar
    // datagram so the host relays it to `guest`, populating `guest`'s remote peer state.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("build helper runtime");
    let (peer2_ep, peer2_session) = rt.block_on(async {
        let ep = Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(iroh::RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .expect("peer2 bind_addr")
            .bind()
            .await
            .expect("peer2 bind");
        let sess = PeerSession::join(
            &ep,
            &ticket,
            WorldDoc::from_doc(worlds_core::loro::LoroDoc::new()),
            Some("PeerTwo"),
        )
        .await
        .expect("peer2 join");
        (ep, sess)
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_remote_peer = false;
    let mut tick = 1u32;
    while Instant::now() < deadline {
        let pkt = worlds_core::AvatarPacket {
            pos: [1.0, 64.0, 2.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
            tick,
            flags: 0,
        };
        tick = tick.wrapping_add(1);
        let _ = peer2_session.send_avatar(&pkt);
        if !guest.poll_state(Vec3d::ZERO).peers.is_empty() {
            saw_remote_peer = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_remote_peer,
        "guest should observe relayed remote peer avatar pose before disconnect"
    );

    // Clear initial events before shutting down host.
    let _ = guest.drain_events(64);

    // Shut down host and wait for guest to exhaust retries into Disconnected.
    host.leave();
    rt.block_on(async {
        peer2_session.close().await;
        peer2_ep.close().await;
    });

    let mut saw_peer_left = false;
    let mut saw_reconnecting = false;
    let mut saw_disconnected = false;
    let wait_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < wait_deadline {
        for ev in guest.drain_events(64) {
            match ev {
                CoreSessionEvent::PeerLeft { .. } => saw_peer_left = true,
                CoreSessionEvent::ConnectionStateChanged { state } => {
                    if state == "reconnecting" {
                        saw_reconnecting = true;
                    } else if state == "disconnected" {
                        saw_disconnected = true;
                    }
                }
                _ => {}
            }
        }
        if matches!(
            guest.connection_state(),
            ConnectionState::Disconnected { .. }
        ) && saw_disconnected
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    assert!(
        saw_peer_left,
        "stale remote peer should emit PeerLeft on disconnect"
    );
    assert!(
        guest.poll_state(Vec3d::ZERO).peers.is_empty(),
        "stale remote peers should be cleared on disconnect"
    );
    assert!(
        saw_reconnecting,
        "guest should emit reconnecting state event"
    );
    assert!(
        saw_disconnected,
        "guest should emit disconnected state event after exhausting retries"
    );
    let banner = guest.recovery_banner();
    assert!(
        banner.visible,
        "recovery banner should be visible when disconnected"
    );
    assert!(banner.can_rejoin);
    assert!(banner.can_quit);

    // Trigger manual reconnect and immediately call leave(); it should exit promptly.
    assert!(guest.request_reconnect());
    let leave_start = Instant::now();
    guest.leave();
    assert!(
        leave_start.elapsed() < Duration::from_secs(2),
        "leave() should exit promptly even during reconnect backoff"
    );
    assert!(!guest.request_reconnect());
    // Allow iroh Endpoint::close() to release fixed localhost UDP sockets (18806/18807).
    std::thread::sleep(Duration::from_millis(500));
}

#[test]
fn join_manual_rejoin_recovers_session_and_syncs_crdt_when_host_returns() {
    let _guard = LOCAL_NET_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let host_dir = isolated_state_dir("host-rejoin");
    let guest_dir = isolated_state_dir("guest-rejoin");

    let host_cfg = HostWorldConfig {
        state_dir: host_dir.path().to_string_lossy().to_string(),
        display_name: "Host".to_string(),
        world_name: "Rejoin Proof".to_string(),
        manifold: Manifold::Sphere,
        seed: 77,
        gen_version: 1,
        radius: 64.0,
        max_peers: 8,
        relay_urls: Vec::new(),
        local_only: true,
    };

    let host = SessionCore::new();
    let host_info = host
        .host_world(host_cfg.clone())
        .expect("initial host_world");
    let ticket = host_info.ticket.expect("host ticket");

    let guest = SessionCore::new();
    let reconnect_cfg = ReconnectConfig {
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(60),
        max_reconnect_attempts: 2,
        connect_timeout: Duration::from_millis(150),
    };
    join_local_with_retry(
        &guest,
        JoinWorldConfig {
            state_dir: guest_dir.path().to_string_lossy().to_string(),
            display_name: "Guest".to_string(),
            ticket: ticket.clone(),
            relay_urls: Vec::new(),
            local_only: true,
        },
        reconnect_cfg,
    );

    // Shut down host and wait until guest exhausts retries into Disconnected.
    host.leave();
    let disc_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < disc_deadline {
        if matches!(
            guest.connection_state(),
            ConnectionState::Disconnected { .. }
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        matches!(
            guest.connection_state(),
            ConnectionState::Disconnected { .. }
        ),
        "guest should reach Disconnected state before host returns"
    );
    assert!(guest.recovery_banner().visible);

    // Restart host with same key/dir (retrying briefly while previous UDP socket closes).
    let restarted_info = host_local_with_retry(&host, host_cfg);
    assert_eq!(
        restarted_info.ticket.as_deref(),
        Some(ticket.as_str()),
        "restarted host should preserve the same EndpointTicket"
    );

    // Place a new object on the restarted host so we can verify CRDT sync after manual rejoin.
    let edit = host
        .place_object(PlaceObjectRequest {
            parent_id: None,
            asset_hash: "blake3:rejoin-sync-prop".to_string(),
            pos: [1.0, 64.0, 2.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .expect("place_object on restarted host");
    assert!(edit.accepted);

    // Trigger manual rejoin on guest without restarting the session.
    assert!(guest.request_reconnect());

    let recover_deadline = Instant::now() + Duration::from_secs(8);
    let mut recovered = false;
    let mut synced_prop = false;
    while Instant::now() < recover_deadline {
        if guest.connection_state() == ConnectionState::Connected {
            recovered = true;
            let snap = guest.poll_state(Vec3d::ZERO);
            if snap
                .entities
                .iter()
                .any(|e| e.asset_hash == "blake3:rejoin-sync-prop")
            {
                synced_prop = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    assert!(recovered, "manual rejoin should recover Connected state");
    assert!(
        !guest.recovery_banner().visible,
        "recovery banner should hide after reconnect"
    );
    assert!(
        synced_prop,
        "rejoined guest should receive CRDT objects from restarted host"
    );

    guest.leave();
    host.leave();
    std::thread::sleep(Duration::from_millis(100));
}
