//! End-to-end `iroh` P2P integration tests verifying:
//! 1. Host + joiner connect via `EndpointTicket`, stream 32-byte `AvatarPacket`
//!    updates over unreliable datagrams, and sync >= 10 `WorldCrdt` prop edits
//!    (spawn, move, delete) over a reliable QUIC stream without state corruption.
//! 2. A reconnecting peer joins via `EndpointTicket` and receives the latest
//!    `LoroDoc` snapshot containing all previously placed props in the exact
//!    transforms.

use std::time::{Duration, Instant};

use linkpoint_worlds::crdt::{PeerProfile, PropKind};
use linkpoint_worlds::net::{NetEvent, NetHandle, NetMode};
use linkpoint_worlds::protocol::{AvatarPacket, EmoteKind, EmotePacket, EMOTE_FLAG_VOICE_ACTIVE};

fn wait_for_ticket(host: &NetHandle, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in host.drain_events() {
            if let NetEvent::Hosting { ticket } = ev {
                return ticket;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for host EndpointTicket");
}

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    false
}

#[test]
fn two_peers_sync_ten_prop_edits_avatars_and_reconnect_snapshot() {
    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 2026,
        radius: 36.0,
        world_path: None,
        no_save: true,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));
    assert!(!ticket.is_empty());

    // Peer 1 joins via EndpointTicket.
    let mut peer1 = NetHandle::start_local(NetMode::Join {
        ticket: ticket.clone(),
    });

    // Wait for initial world params to arrive via reliable LoroDoc snapshot.
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = peer1.drain_events();
            let _ = host.drain_events();
            peer1.crdt.world_params() == Some((2026, 36.0))
        }),
        "peer1 did not receive initial WorldCrdt snapshot from host"
    );

    // Sync >= 10 prop edits (6 spawned by host, 5 spawned by peer1, 1 moved, 1 deleted -> 13 edits, 10 final props).
    let mut host_ids = Vec::new();
    for i in 0..6 {
        let kind = match i % 3 {
            0 => PropKind::Cube,
            1 => PropKind::Sphere,
            _ => PropKind::Cylinder,
        };
        let id = host
            .crdt
            .spawn_prop(
                kind,
                [i as f32 * 2.0, 36.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                kind.default_color(),
            )
            .expect("host spawn prop");
        host_ids.push(id);
    }

    let mut peer1_ids = Vec::new();
    for i in 0..5 {
        let id = peer1
            .crdt
            .spawn_prop(
                PropKind::Sphere,
                [0.0, 36.0, (i + 1) as f32 * 3.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Sphere.default_color(),
            )
            .expect("peer1 spawn prop");
        peer1_ids.push(id);
    }

    // Move one host prop and delete one peer1 prop.
    let moved_pos = [12.5, 34.0, -4.25];
    let moved_rot = [0.0, 0.70710677, 0.0, 0.70710677];
    host.crdt
        .move_prop(host_ids[0], moved_pos, moved_rot)
        .expect("move prop");
    peer1.crdt.delete_prop(peer1_ids[0]).expect("delete prop");

    // Verify both peers converge to the exact same 10 props including the moved transform.
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = host.drain_events();
            let _ = peer1.drain_events();
            let host_props = host.crdt.list_props();
            let peer1_props = peer1.crdt.list_props();
            host_props.len() == 10
                && peer1_props.len() == 10
                && peer1_props
                    .iter()
                    .any(|p| p.id == host_ids[0] && p.pos == moved_pos && p.rot == moved_rot)
        }),
        "host ({}) and peer1 ({}) did not converge on 10 props with moved transform",
        host.crdt.list_props().len(),
        peer1.crdt.list_props().len()
    );

    let p1_moved = peer1
        .crdt
        .list_props()
        .into_iter()
        .find(|p| p.id == host_ids[0])
        .expect("moved prop present on peer1");
    assert_eq!(p1_moved.pos, moved_pos);
    assert_eq!(p1_moved.rot, moved_rot);

    // Exchange 32-byte AvatarPacket updates over unreliable QUIC datagrams.
    let host_pkt = AvatarPacket {
        pos: [1.0, 37.5, 2.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        tick: 42,
    };
    let peer1_pkt = AvatarPacket {
        pos: [-3.0, 37.5, 4.0],
        rot: [0.0, 1.0, 0.0, 0.0],
        tick: 99,
    };
    host.publish_local_avatar(host_pkt);
    peer1.publish_local_avatar(peer1_pkt);

    let mut host_saw_peer1 = false;
    let mut peer1_saw_host = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in host.drain_events() {
                if let NetEvent::RemoteAvatar { packet, .. } = ev {
                    if packet == peer1_pkt {
                        host_saw_peer1 = true;
                    }
                }
            }
            for ev in peer1.drain_events() {
                if let NetEvent::RemoteAvatar { packet, .. } = ev {
                    if packet == host_pkt {
                        peer1_saw_host = true;
                    }
                }
            }
            host_saw_peer1 && peer1_saw_host
        }),
        "avatar datagrams did not arrive (host_saw_peer1={host_saw_peer1}, peer1_saw_host={peer1_saw_host})"
    );

    // Disconnect peer1, make another prop edit on host, then reconnect as peer2.
    peer1.shutdown();
    drop(peer1);

    let extra_id = host
        .crdt
        .spawn_prop(
            PropKind::Cylinder,
            [0.0, -36.5, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            PropKind::Cylinder.default_color(),
        )
        .expect("spawn prop after peer1 disconnect");

    let mut reconnecting_peer = NetHandle::start_local(NetMode::Join { ticket });
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = host.drain_events();
            let _ = reconnecting_peer.drain_events();
            reconnecting_peer.crdt.list_props().len() == 11
        }),
        "reconnecting peer did not receive all 11 props from latest LoroDoc snapshot (got {})",
        reconnecting_peer.crdt.list_props().len()
    );

    let props = reconnecting_peer.crdt.list_props();
    let restored_moved = props
        .iter()
        .find(|p| p.id == host_ids[0])
        .expect("moved prop restored on reconnect");
    assert_eq!(restored_moved.pos, moved_pos);
    assert_eq!(restored_moved.rot, moved_rot);

    let restored_extra = props
        .iter()
        .find(|p| p.id == extra_id)
        .expect("post-disconnect prop restored on reconnect");
    assert_eq!(restored_extra.pos, [0.0, -36.5, 0.0]);
    assert!(props.iter().all(|p| p.id != peer1_ids[0]));

    reconnecting_peer.shutdown();
    host.shutdown();
}

#[test]
fn restart_host_and_offline_restores_exact_props_and_transforms() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("lpw-restart-test-{}-{nanos}", std::process::id()));
    let world_path = dir.join("world.loro");

    // 1. Offline session: place props, move one, shut down cleanly (flushes atomic snapshot).
    let expected_props = {
        let mut offline = NetHandle::start(NetMode::Offline {
            seed: 9001,
            radius: 44.0,
            world_path: Some(world_path.clone()),
            no_save: false,
        });
        let p1 = offline
            .crdt
            .spawn_prop(
                PropKind::Cube,
                [3.0, 44.5, -1.25],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Cube.default_color(),
            )
            .expect("spawn cube");
        let _p2 = offline
            .crdt
            .spawn_prop(
                PropKind::Cylinder,
                [-4.0, 44.5, 2.5],
                [0.0, 0.70710677, 0.0, 0.70710677],
                [1.0, 1.0, 1.0],
                PropKind::Cylinder.default_color(),
            )
            .expect("spawn pillar");
        offline
            .crdt
            .move_prop(p1, [6.25, 44.5, -3.5], [0.0, 1.0, 0.0, 0.0])
            .expect("move cube");
        let props = offline.crdt.list_props();
        offline.shutdown();
        props
    };

    assert!(
        world_path.exists(),
        "world.loro must be written on shutdown"
    );

    // 2. Relaunch in Host mode with the same --world path: exact props and transforms restored.
    let mut restarted = NetHandle::start(NetMode::Host {
        seed: 1,
        radius: 10.0,
        world_path: Some(world_path.clone()),
        no_save: false,
    });
    assert_eq!(restarted.crdt.world_params(), Some((9001, 44.0)));
    let loaded_props = restarted.crdt.list_props();
    assert_eq!(loaded_props.len(), expected_props.len());
    for expected in &expected_props {
        let found = loaded_props
            .iter()
            .find(|p| p.id == expected.id)
            .expect("expected prop restored after restart");
        assert_eq!(found.kind, expected.kind);
        assert_eq!(found.pos, expected.pos);
        assert_eq!(found.rot, expected.rot);
        assert_eq!(found.scale, expected.scale);
    }

    restarted.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_checkpoint_rollback_syncs_signed_restore_to_connected_peer() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("lpw-rollback-p2p-{}-{nanos}", std::process::id()));
    let world_path = dir.join("world.loro");

    let mut host = NetHandle::start(NetMode::Host {
        seed: 777,
        radius: 36.0,
        world_path: Some(world_path),
        no_save: false,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));

    let monument_id = host
        .crdt
        .spawn_prop(
            PropKind::Cube,
            [0.0, 36.5, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            PropKind::Cube.default_color(),
        )
        .expect("spawn monument");

    // Save a named checkpoint before destructive edits.
    let cp = host
        .save_checkpoint(Some("before_grief"), false)
        .expect("save checkpoint");
    assert_eq!(cp.name, "before_grief");

    let mut peer = NetHandle::start(NetMode::Join { ticket });
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = peer.drain_events();
            let _ = host.drain_events();
            peer.crdt.list_props().len() == 1
        }),
        "peer did not receive initial monument"
    );

    // Guests must be rejected from saving or restoring checkpoints.
    assert!(peer.save_checkpoint(Some("guest_cp"), false).is_err());
    assert!(peer.rollback_checkpoint().is_err());

    // Place extra unwanted props and verify both host and peer see 3 props.
    for i in 0..2 {
        host.crdt
            .spawn_prop(
                PropKind::Sphere,
                [(i + 1) as f32 * 3.0, 36.5, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Sphere.default_color(),
            )
            .expect("spawn junk");
    }
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = peer.drain_events();
            let _ = host.drain_events();
            peer.crdt.list_props().len() == 3
        }),
        "peer did not receive junk props"
    );

    // Host rolls back to "before_grief" and broadcasts signed MSG_CHECKPOINT_RESTORE.
    let restored_name = host.rollback_checkpoint().expect("host rollback");
    assert_eq!(restored_name, "before_grief");
    assert_eq!(host.crdt.list_props().len(), 1);

    let mut saw_restore_event = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in peer.drain_events() {
                if matches!(ev, NetEvent::CheckpointRestored) {
                    saw_restore_event = true;
                }
            }
            let _ = host.drain_events();
            let props = peer.crdt.list_props();
            props.len() == 1 && props[0].id == monument_id
        }),
        "peer did not converge onto restored checkpoint (props={})",
        peer.crdt.list_props().len()
    );
    assert!(
        saw_restore_event,
        "peer should emit CheckpointRestored event"
    );

    peer.shutdown();
    host.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peers_sync_profiles_and_exchange_ephemeral_emotes_with_zero_crdt_writes() {
    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 777,
        radius: 32.0,
        world_path: None,
        no_save: true,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));

    let mut guest = NetHandle::start_local(NetMode::Join { ticket });
    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = host.drain_events();
            let _ = guest.drain_events();
            guest.crdt.world_params() == Some((777, 32.0))
        }),
        "guest did not receive initial WorldCrdt snapshot"
    );

    // Peer profile syncs display_name, avatar_manifest_hash, and capsule_color over CRDT.
    let hash = format!("blake3:{}", "d".repeat(64));
    host.crdt
        .set_profile(
            "host-key",
            &PeerProfile {
                display_name: "HostAlice".to_string(),
                avatar_manifest_hash: Some(hash.clone()),
                capsule_color: [0.25, 0.85, 0.55, 1.0],
            },
        )
        .expect("set host profile");

    assert!(
        wait_until(Duration::from_secs(5), || {
            let _ = host.drain_events();
            let _ = guest.drain_events();
            guest
                .crdt
                .get_profile("host-key")
                .is_some_and(|p| p.display_name == "HostAlice")
        }),
        "guest did not receive host CRDT profile"
    );

    // Rename propagates over CRDT.
    host.crdt
        .set_profile(
            "host-key",
            &PeerProfile {
                display_name: "HostAliceRenamed".to_string(),
                avatar_manifest_hash: Some(hash),
                capsule_color: [0.25, 0.85, 0.55, 1.0],
            },
        )
        .expect("rename host profile");

    assert!(
        wait_until(Duration::from_secs(5), || {
            let _ = host.drain_events();
            let _ = guest.drain_events();
            guest
                .crdt
                .get_profile("host-key")
                .is_some_and(|p| p.display_name == "HostAliceRenamed")
        }),
        "guest did not observe renamed display_name"
    );

    // Snapshot LoroDoc state before triggering ephemeral emotes.
    let host_vv_before = host.crdt.oplog_vv();
    let guest_vv_before = guest.crdt.oplog_vv();

    let host_emote = EmotePacket::new(EmoteKind::Wave, 1, EMOTE_FLAG_VOICE_ACTIVE, 1);
    let guest_emote = EmotePacket::new(EmoteKind::Cheer, 2, 0, 1);
    let sent_at = Instant::now();
    host.publish_local_emote(host_emote);
    guest.publish_local_emote(guest_emote);

    let mut host_saw_guest = false;
    let mut guest_saw_host = false;
    assert!(
        wait_until(Duration::from_secs(5), || {
            for ev in host.drain_events() {
                if let NetEvent::RemoteEmote { packet, .. } = ev {
                    if packet == guest_emote {
                        host_saw_guest = true;
                    }
                }
            }
            for ev in guest.drain_events() {
                if let NetEvent::RemoteEmote { packet, .. } = ev {
                    if packet == host_emote {
                        guest_saw_host = true;
                    }
                }
            }
            // Emotes travel over unreliable QUIC datagrams; re-send until observed
            // so a transient loopback drop under concurrent test load does not flake.
            if !guest_saw_host {
                host.publish_local_emote(host_emote);
            }
            if !host_saw_guest {
                guest.publish_local_emote(guest_emote);
            }
            host_saw_guest && guest_saw_host
        }),
        "ephemeral emote datagrams did not arrive (host_saw_guest={host_saw_guest}, guest_saw_host={guest_saw_host})"
    );
    let elapsed = sent_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "emote datagram delivery unexpectedly slow: {elapsed:?}"
    );

    // Invariant: ephemeral emote datagrams MUST record zero CRDT writes.
    assert_eq!(host.crdt.oplog_vv(), host_vv_before);
    assert_eq!(guest.crdt.oplog_vv(), guest_vv_before);

    guest.shutdown();
    host.shutdown();
}

#[test]
fn two_peers_exchange_chat_and_typing_flag_without_mutating_crdt() {
    use linkpoint_worlds::protocol::{flags, ChatChannel};

    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 777,
        radius: 36.0,
        world_path: None,
        no_save: true,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));
    let mut peer1 = NetHandle::start_local(NetMode::Join { ticket });

    assert!(
        wait_until(Duration::from_secs(10), || {
            let _ = peer1.drain_events();
            let _ = host.drain_events();
            peer1.crdt.world_params() == Some((777, 36.0))
        }),
        "peer1 did not sync initial snapshot"
    );

    // Publish local avatar with TYPING flag set from peer1 to host.
    let mut tick = 10u32;
    host.publish_local_avatar_with_flags(
        AvatarPacket {
            pos: [2.0, 36.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        },
        0,
    );

    let mut host_saw_typing = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            tick += 1;
            peer1.publish_local_avatar_with_flags(
                AvatarPacket {
                    pos: [0.0, 36.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick,
                },
                flags::TYPING,
            );
            for ev in host.drain_events() {
                if let NetEvent::RemoteAvatar { flags: f, .. } = ev {
                    if (f & flags::TYPING) != 0 {
                        host_saw_typing = true;
                    }
                }
            }
            let _ = peer1.drain_events();
            host_saw_typing
        }),
        "host did not observe TYPING flag on remote avatar"
    );

    // Exchange Say and DirectMessage chat frames.
    peer1.send_chat(ChatChannel::Say, None, "hello\x07 host");
    host.send_chat(ChatChannel::DirectMessage, Some(1), "private reply");

    let mut host_got_say = false;
    let mut peer1_got_dm = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in host.drain_events() {
                if let NetEvent::ChatReceived(msg) = ev {
                    if msg.channel == ChatChannel::Say && msg.body == "hello host" {
                        host_got_say = true;
                    }
                }
            }
            for ev in peer1.drain_events() {
                if let NetEvent::ChatReceived(msg) = ev {
                    if msg.channel == ChatChannel::DirectMessage && msg.body == "private reply" {
                        peer1_got_dm = true;
                    }
                }
            }
            host_got_say && peer1_got_dm
        }),
        "chat messages did not arrive (host_got_say={host_got_say}, peer1_got_dm={peer1_got_dm})"
    );

    // Chat must never mutate WorldCrdt props.
    assert!(host.crdt.list_props().is_empty());
    assert!(peer1.crdt.list_props().is_empty());

    peer1.shutdown();
    host.shutdown();
}

#[test]
fn join_emits_reconnecting_disconnected_and_rejoin_signal_after_host_shutdown() {
    use linkpoint_worlds::net::ReconnectConfig;

    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 4242,
        radius: 36.0,
        world_path: None,
        no_save: true,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));

    let reconnect_cfg = ReconnectConfig {
        initial_backoff: Duration::from_millis(25),
        max_backoff: Duration::from_millis(60),
        max_reconnect_attempts: 3,
        connect_timeout: Duration::from_millis(250),
    };
    let mut peer =
        NetHandle::start_local_with_reconnect_config(NetMode::Join { ticket }, reconnect_cfg);
    assert!(peer.join_ticket().is_some());

    let mut connected = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in peer.drain_events() {
                if matches!(ev, NetEvent::ConnectedToHost { .. }) {
                    connected = true;
                }
            }
            let _ = host.drain_events();
            connected && peer.crdt.world_params() == Some((4242, 36.0))
        }),
        "peer did not connect and sync initial WorldCrdt from host"
    );

    // Shut down the host to simulate an abrupt host drop.
    host.shutdown();
    drop(host);

    let mut reconnect_attempts: Vec<(u32, u32, u64)> = Vec::new();
    let mut disconnected_reason: Option<String> = None;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in peer.drain_events() {
                match ev {
                    NetEvent::Reconnecting {
                        attempt,
                        max_attempts,
                        delay_ms,
                        ..
                    } => {
                        reconnect_attempts.push((attempt, max_attempts, delay_ms));
                    }
                    NetEvent::Disconnected { reason } => {
                        disconnected_reason = Some(reason);
                    }
                    _ => {}
                }
            }
            disconnected_reason.is_some()
        }),
        "peer did not emit Reconnecting and Disconnected after host shutdown (attempts={reconnect_attempts:?})"
    );

    assert_eq!(reconnect_attempts, vec![(1, 3, 25), (2, 3, 50), (3, 3, 60)]);
    assert!(
        disconnected_reason
            .as_deref()
            .is_some_and(|r| !r.is_empty()),
        "Disconnected event should carry a non-empty reason"
    );

    // Manual rejoin must wake the dormant join loop without restarting the app.
    assert!(peer.request_reconnect());
    let mut saw_manual_rejoin = false;
    assert!(
        wait_until(Duration::from_secs(5), || {
            for ev in peer.drain_events() {
                if matches!(ev, NetEvent::Reconnecting { attempt: 1, .. }) {
                    saw_manual_rejoin = true;
                }
            }
            saw_manual_rejoin
        }),
        "manual request_reconnect did not wake join runtime after Disconnected"
    );

    peer.shutdown();
}

#[test]
fn join_manual_rejoin_recovers_session_when_host_returns_on_same_ticket() {
    use std::net::{Ipv4Addr, SocketAddrV4};

    use iroh::endpoint::presets;
    use iroh::{Endpoint, SecretKey};
    use iroh_tickets::endpoint::EndpointTicket;
    use linkpoint_worlds::crdt::WorldCrdt;
    use linkpoint_worlds::net::{ReconnectConfig, MSG_CRDT_DIFF};
    use linkpoint_worlds::protocol::ALPN;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let host_secret = SecretKey::generate();
    let (ticket, host_port) = rt.block_on(async {
        let ep = Endpoint::builder(presets::Minimal)
            .secret_key(host_secret.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .expect("bind addr")
            .bind()
            .await
            .expect("bind temp host endpoint");
        let addr = ep.addr();
        let port = addr.ip_addrs().next().expect("local ip addr").port();
        let ticket = EndpointTicket::new(addr).to_string();
        ep.close().await;
        drop(ep);
        (ticket, port)
    });

    // Start joiner while host is offline so retries exhaust into NetEvent::Disconnected.
    let reconnect_cfg = ReconnectConfig {
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(40),
        max_reconnect_attempts: 2,
        connect_timeout: Duration::from_millis(200),
    };
    let mut peer =
        NetHandle::start_local_with_reconnect_config(NetMode::Join { ticket }, reconnect_cfg);

    let mut saw_disconnected = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in peer.drain_events() {
                if matches!(ev, NetEvent::Disconnected { .. }) {
                    saw_disconnected = true;
                }
            }
            saw_disconnected
        }),
        "joiner did not reach Disconnected while host was offline"
    );

    // Bring a host back up on the exact same SecretKey and local UDP port.
    let (host_stop_tx, mut host_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let host_task = rt.spawn(async move {
        let ep = Endpoint::builder(presets::Minimal)
            .secret_key(host_secret)
            .alpns(vec![ALPN.to_vec()])
            .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, host_port))
            .expect("rebind host addr")
            .bind()
            .await
            .expect("rebind host endpoint");

        let crdt = WorldCrdt::new(8888, 42.0);
        let snapshot = crdt.export_snapshot().expect("export snapshot");

        if let Some(incoming) = ep.accept().await {
            if let Ok(conn) = incoming.await {
                if let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    // Read client's initial tagged snapshot frame.
                    let _tag = recv.read_u8().await;
                    if let Ok(len) = recv.read_u32().await {
                        let mut buf = vec![0u8; len as usize];
                        let _ = recv.read_exact(&mut buf).await;
                    }
                    // Send host's tagged snapshot frame.
                    let _ = send.write_u8(MSG_CRDT_DIFF).await;
                    let _ = send.write_u32(snapshot.len() as u32).await;
                    let _ = send.write_all(&snapshot).await;
                    let _ = send.flush().await;
                    // Keep connection open until test signals stop.
                    let _ = (&mut host_stop_rx).await;
                }
            }
        }
        ep.close().await;
    });

    // Give the rebound host endpoint a moment to enter accept(), then trigger manual rejoin.
    std::thread::sleep(Duration::from_millis(80));
    assert!(peer.request_reconnect());

    let mut reconnected = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            for ev in peer.drain_events() {
                if matches!(ev, NetEvent::ConnectedToHost { .. }) {
                    reconnected = true;
                }
            }
            reconnected && peer.crdt.world_params() == Some((8888, 42.0))
        }),
        "manual rejoin did not recover connection and CRDT snapshot (reconnected={reconnected}, params={:?})",
        peer.crdt.world_params()
    );

    peer.shutdown();
    let _ = host_stop_tx.send(());
    let _ = rt.block_on(host_task);
}
