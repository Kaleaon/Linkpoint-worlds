use std::sync::Arc;
use std::time::Duration;

use linkpoint_core::{
    AvatarPacket, AvatarPacketFilter, ManifoldKind, WorldCrdt, WorldEndpoint, WorldInviteLink,
};

#[tokio::test]
async fn two_peers_sync_loro_world_seed_and_32_byte_avatar_datagrams() {
    // 1. Host binds local iroh endpoint and initializes LoroDoc with deterministic world seed.
    let host_ep = WorldEndpoint::bind_local().await.expect("bind host");
    let host_ticket = host_ep.ticket();

    // Wrap the EndpointTicket in a versioned Linkpoint-Android deep link and round-trip it.
    let invite = WorldInviteLink::new(
        "world-0001",
        "Kaleaon Prime",
        ManifoldKind::Sphere,
        &host_ticket,
    );
    let deep_link = invite.to_deep_link_uri().expect("encode deep link");
    let parsed_invite = WorldInviteLink::from_deep_link_uri(&deep_link).expect("decode deep link");
    assert_eq!(parsed_invite.world_id, "world-0001");
    assert_eq!(parsed_invite.world_name, "Kaleaon Prime");
    assert_eq!(parsed_invite.manifold, ManifoldKind::Sphere);

    let host_world =
        Arc::new(WorldCrdt::new(42_9001, ManifoldKind::Sphere, 64.0).expect("create host world"));
    host_world
        .spawn_object(
            None,
            "blake3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            [0.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        )
        .expect("spawn initial host object");

    let host_world_clone = Arc::clone(&host_world);
    let host_task = tokio::spawn(async move {
        let mut session = host_ep
            .accept_peer(host_world_clone)
            .await
            .expect("accept peer");

        // Reliable stream: send initial LoroDoc snapshot and receive joiner's update.
        session.send_crdt_snapshot().await.expect("send snapshot");
        session
            .recv_and_import_crdt_frame()
            .await
            .expect("recv joiner diff");

        // Unreliable datagrams: send 32-byte AvatarPackets and read joiner's packet.
        let host_pkt = AvatarPacket::new([12.5, 62.75, 0.0], [0.0, 0.0, 0.0, 1.0], 10);
        assert_eq!(host_pkt.to_bytes().len(), 32);
        session
            .send_avatar_packet(&host_pkt)
            .expect("send host avatar packet");

        let joiner_pkt = tokio::time::timeout(Duration::from_secs(5), session.recv_avatar_packet())
            .await
            .expect("timeout waiting for joiner avatar packet")
            .expect("read joiner datagram")
            .expect("valid 32-byte joiner packet");

        (host_ep, joiner_pkt)
    });

    // 2. Joiner connects via the parsed deep-link EndpointTicket with an empty LoroDoc.
    let joiner_ep = WorldEndpoint::bind_local().await.expect("bind joiner");
    let joiner_world = Arc::new(WorldCrdt::empty());
    let mut joiner_session = joiner_ep
        .connect_ticket(&parsed_invite.ticket, Arc::clone(&joiner_world))
        .await
        .expect("connect to host");

    // In QUIC, open_bi() is lazy until the initiator writes; send joiner's initial snapshot
    // (containing a joiner-placed object) so the host's accept_bi() wakes immediately.
    joiner_world
        .spawn_object(
            None,
            "blake3:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
            [0.0, -64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 2.0, 2.0],
        )
        .expect("spawn joiner object");
    joiner_session
        .send_crdt_snapshot()
        .await
        .expect("send joiner snapshot");

    // Receive host's LoroDoc snapshot and verify world_seed, radius, manifold, and merged scene.
    joiner_session
        .recv_and_import_crdt_frame()
        .await
        .expect("import host snapshot");

    assert_eq!(joiner_world.world_seed(), Some(42_9001));
    assert_eq!(joiner_world.planet_radius(), Some(64.0));
    assert_eq!(joiner_world.manifold_kind(), Some(ManifoldKind::Sphere));
    assert_eq!(joiner_world.scene_object_count(), 2);

    // Exchange 32-byte AvatarPacket over unreliable QUIC datagrams.
    let joiner_pkt = AvatarPacket::new([-3.0, -63.9, 1.25], [0.0, 1.0, 0.0, 0.0], 25);
    assert_eq!(joiner_pkt.to_bytes().len(), 32);
    joiner_session
        .send_avatar_packet(&joiner_pkt)
        .expect("send joiner avatar packet");

    let host_pkt =
        tokio::time::timeout(Duration::from_secs(5), joiner_session.recv_avatar_packet())
            .await
            .expect("timeout waiting for host avatar packet")
            .expect("read host datagram")
            .expect("valid 32-byte host packet");

    let mut filter = AvatarPacketFilter::new();
    let accepted = filter.accept(host_pkt).expect("monotonic host tick");
    assert_eq!(accepted.pos, [12.5, 62.75, 0.0]);
    assert_eq!(accepted.rot, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(accepted.tick, 10);

    let (host_ep, received_by_host) = host_task.await.expect("host task completed");
    assert_eq!(received_by_host, joiner_pkt);

    // Verify bidirectional CRDT convergence and strict separation from ephemeral avatar state.
    assert_eq!(host_world.world_seed(), Some(42_9001));
    assert_eq!(host_world.scene_object_count(), 2);
    assert_eq!(joiner_world.scene_object_count(), 2);
    assert!(
        host_world.doc.get_map("world").get("avatar_pos").is_none(),
        "ephemeral avatar packets must never be written into LoroDoc"
    );

    joiner_ep.close().await;
    host_ep.close().await;
}
