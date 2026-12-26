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
fn quic_opus_voice_relay_and_distance_culling() {
    use linkpoint_worlds::voice::{OpusVoiceDecoder, OpusVoiceEncoder, VOICE_FRAME_SAMPLES};

    let mut host = NetHandle::start_local(NetMode::Host {
        seed: 7777,
        radius: 64.0,
        world_path: None,
        no_save: true,
    });
    let ticket = wait_for_ticket(&host, Duration::from_secs(10));

    let mut near_peer = NetHandle::start_local(NetMode::Join {
        ticket: ticket.clone(),
    });
    let mut far_peer = NetHandle::start_local(NetMode::Join {
        ticket: ticket.clone(),
    });
    let mut listener_peer = NetHandle::start_local(NetMode::Join { ticket });

    // Wait for all three peers to sync world params.
    assert!(wait_until(Duration::from_secs(10), || {
        let _ = host.drain_events();
        let _ = near_peer.drain_events();
        let _ = far_peer.drain_events();
        let _ = listener_peer.drain_events();
        near_peer.crdt.world_params() == Some((7777, 64.0))
            && far_peer.crdt.world_params() == Some((7777, 64.0))
            && listener_peer.crdt.world_params() == Some((7777, 64.0))
    }));

    // Publish positions: host at (0, 64, 0), near_peer at (4, 64, 0), listener_peer at (8, 64, 0),
    // and far_peer at (200, 64, 0) — well beyond VoiceConfig::default().max_distance (48 m).
    let mut tick = 10u32;
    let mut host_saw_all = [false; 3];
    assert!(wait_until(Duration::from_secs(10), || {
        tick += 1;
        host.publish_local_avatar(AvatarPacket {
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        });
        near_peer.publish_local_avatar(AvatarPacket {
            pos: [4.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        });
        listener_peer.publish_local_avatar(AvatarPacket {
            pos: [8.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        });
        far_peer.publish_local_avatar(AvatarPacket {
            pos: [200.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        });
        for ev in host.drain_events() {
            if let NetEvent::RemoteAvatar { packet, .. } = ev {
                if (packet.pos[0] - 4.0).abs() < 0.1 {
                    host_saw_all[0] = true;
                } else if (packet.pos[0] - 8.0).abs() < 0.1 {
                    host_saw_all[1] = true;
                } else if (packet.pos[0] - 200.0).abs() < 0.1 {
                    host_saw_all[2] = true;
                }
            }
        }
        let _ = near_peer.drain_events();
        let _ = listener_peer.drain_events();
        let _ = far_peer.drain_events();
        host_saw_all.iter().all(|&ok| ok)
    }));

    // Encode a real 20 ms Opus voice frame from near_peer.
    let mut encoder = OpusVoiceEncoder::new().expect("opus encoder");
    let tone: Vec<f32> = (0..VOICE_FRAME_SAMPLES)
        .map(|i| (i as f32 * 0.06).sin() * 0.35)
        .collect();
    let opus_frame = encoder.encode_frame(&tone).expect("encode opus frame");

    let mut host_received: Option<(u8, Vec<u8>)> = None;
    let mut listener_received: Option<(u8, Vec<u8>)> = None;
    let mut far_received_any = false;
    let mut seq = 1u32;

    assert!(
        wait_until(Duration::from_secs(10), || {
            seq += 1;
            near_peer.send_voice_frame(seq, opus_frame.clone());
            for ev in host.drain_events() {
                if let NetEvent::RemoteVoice {
                    peer_slot,
                    opus_frame: rx,
                    ..
                } = ev
                {
                    host_received = Some((peer_slot, rx));
                }
            }
            for ev in listener_peer.drain_events() {
                if let NetEvent::RemoteVoice {
                    peer_slot,
                    opus_frame: rx,
                    ..
                } = ev
                {
                    listener_received = Some((peer_slot, rx));
                }
            }
            for ev in far_peer.drain_events() {
                if matches!(ev, NetEvent::RemoteVoice { .. }) {
                    far_received_any = true;
                }
            }
            host_received.is_some() && listener_received.is_some()
        }),
        "voice datagrams did not reach in-range host and relayed listener"
    );

    let (host_slot, host_opus) = host_received.unwrap();
    let (relayed_slot, relayed_opus) = listener_received.unwrap();
    assert_eq!(
        host_slot, relayed_slot,
        "origin-stamped peer_slot must match across host relay"
    );
    assert_eq!(host_opus, opus_frame);
    assert_eq!(relayed_opus, opus_frame);

    // Verify decoded Opus frame is valid PCM.
    let mut decoder = OpusVoiceDecoder::new().expect("opus decoder");
    let decoded = decoder.decode_frame(&relayed_opus).expect("decode relayed");
    assert_eq!(decoded.len(), VOICE_FRAME_SAMPLES);

    // Out-of-range far_peer must not receive distance-culled voice frames.
    std::thread::sleep(Duration::from_millis(120));
    for ev in far_peer.drain_events() {
        if matches!(ev, NetEvent::RemoteVoice { .. }) {
            far_received_any = true;
        }
    }
    assert!(
        !far_received_any,
        "out-of-range peer (>48m) should have voice frames culled by host"
    );

    // Ephemeral voice frames must never be written into LoroDoc.
    assert!(host.crdt.list_props().is_empty());
    assert!(near_peer.crdt.list_props().is_empty());
    assert!(listener_peer.crdt.list_props().is_empty());

    listener_peer.shutdown();
    far_peer.shutdown();
    near_peer.shutdown();
    host.shutdown();
}
