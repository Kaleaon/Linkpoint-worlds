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
fn peers_sync_profiles_and_exchange_ephemeral_emotes_with_zero_crdt_writes() {
    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 777,
        radius: 32.0,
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
    let host_vv_before = host.crdt.doc.oplog_vv();
    let guest_vv_before = guest.crdt.doc.oplog_vv();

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
    assert_eq!(host.crdt.doc.oplog_vv(), host_vv_before);
    assert_eq!(guest.crdt.doc.oplog_vv(), guest_vv_before);

    guest.shutdown();
    host.shutdown();
}

#[test]
fn two_peers_exchange_chat_and_typing_flag_without_mutating_crdt() {
    use linkpoint_worlds::protocol::{flags, ChatChannel};

    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 777,
        radius: 36.0,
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
