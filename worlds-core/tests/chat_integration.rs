//! End-to-end integration tests for `TAG_CHAT = 0x08` over `HostSession` and `PeerSession`:
//! - Whisper (10 m), Say (20 m), Shout (100 m), and DirectMessage delivery with host-stamped
//!   `EndpointId` and `timestamp_ms`
//! - Control-character sanitization (preserving `\n`)
//! - Host rejection of empty frames, > 2048 B frames, and > 8 burst frames via `TAG_STATUS`
//! - Distance filtering and DM privacy with a third peer
//! - `PeerSafetyStore` mute/block suppression before `WorldSession::drain_chat`
//! - 256-entry drop-oldest bounded chat inbox
//! - Zero writes to `WorldDoc` CRDT

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use iroh::SecretKey;
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::chat::{
    ChatChannel, ChatMessage, CHAT_INBOX_CAPACITY, MAX_CHAT_BODY_BYTES, STATUS_CHAT_INVALID,
    STATUS_CHAT_RATE_LIMITED, STATUS_CHAT_RECIPIENT_NOT_FOUND,
};
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, MAX_PEERS};
use worlds_core::packet::{flags, AvatarPacket};
use worlds_core::safety::PeerSafetyStore;
use worlds_core::session::{ChatFrame, WorldSession};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

fn key_for(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

async fn ephemeral_local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral relay");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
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

fn avatar_at(pos: [f32; 3], tick: u32, typing: bool) -> AvatarPacket {
    AvatarPacket {
        pos,
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [0.0, 0.0, 0.0],
        tick,
        flags: flags::GROUNDED,
    }
    .with_typing(typing)
}

#[test]
fn chat_inbox_is_bounded_to_256_drop_oldest() {
    let sender = key_for(91).public();
    let world = Arc::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Inbox Bound Test",
        &sender.to_string(),
    ));
    let safety = Arc::new(PeerSafetyStore::new());
    let session = WorldSession::new(world, safety);

    for i in 0..(CHAT_INBOX_CAPACITY + 25) {
        assert!(session.ingest_chat(ChatFrame {
            sender,
            timestamp_ms: i as u64,
            text: format!("msg-{i}"),
        }));
    }

    let drained = session.drain_chat();
    assert_eq!(drained.len(), CHAT_INBOX_CAPACITY);
    assert_eq!(drained.first().unwrap().text, "msg-25");
    assert_eq!(
        drained.last().unwrap().text,
        format!("msg-{}", CHAT_INBOX_CAPACITY + 24)
    );
    assert!(session.drain_chat().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tag_chat_channels_distance_dms_rate_limit_and_safety() {
    let host_key = key_for(50);
    let alice_key = key_for(51);
    let bob_key = key_for(52);
    let charlie_key = key_for(53);

    let world = Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Chat World",
        &host_key.public().to_string(),
    )));

    let (relay_map, _relay, ca) = ephemeral_local_relay().await;
    let host_ep = bind_relay_with_key(relay_map.clone(), Some(ca.clone()), Some(host_key))
        .await
        .expect("bind host");
    let host = HostSession::start(host_ep, world.clone(), MAX_PEERS, None);
    let ticket = host.ticket();

    let bob_safety = Arc::new(PeerSafetyStore::new());

    let alice_ep =
        bind_relay_with_key(relay_map.clone(), Some(ca.clone()), Some(alice_key.clone()))
            .await
            .expect("bind alice");
    let bob_ep = bind_relay_with_key(relay_map.clone(), Some(ca.clone()), Some(bob_key.clone()))
        .await
        .expect("bind bob");
    let charlie_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca.clone()),
        Some(charlie_key.clone()),
    )
    .await
    .expect("bind charlie");

    let alice = PeerSession::join(
        &alice_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Alice"),
    )
    .await
    .expect("alice join");
    let bob = PeerSession::join_with_safety(
        &bob_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Bob"),
        Some(Arc::clone(&bob_safety)),
    )
    .await
    .expect("bob join");
    let charlie = PeerSession::join(
        &charlie_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Charlie"),
    )
    .await
    .expect("charlie join");

    // Position avatars:
    // Alice at origin [0, 64, 0] (with TYPING flag set)
    // Bob at 5 m away [5, 64, 0] (in Whisper, Say, Shout range)
    // Charlie at 50 m away [50, 64, 0] (outside Whisper 10 m and Say 20 m, inside Shout 100 m)
    alice
        .send_avatar(&avatar_at([0.0, 64.0, 0.0], 1, true))
        .unwrap();
    bob.send_avatar(&avatar_at([5.0, 64.0, 0.0], 1, false))
        .unwrap();
    charlie
        .send_avatar(&avatar_at([50.0, 64.0, 0.0], 1, false))
        .unwrap();

    // Wait for host to relay Alice's typing avatar packet to Bob so host has recorded positions.
    let (origin, relayed_pkt) = bob
        .recv_avatar(Duration::from_secs(5))
        .await
        .expect("bob receives relayed avatar");
    if origin == alice_key.public().to_string() {
        assert!(relayed_pkt.is_typing());
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let vv_before_chat = world.lock().await.version_vector();

    // 1. Whisper (10 m): Alice receives self-echo, Bob receives it, Charlie (50 m) does not.
    alice
        .send_chat(ChatChannel::Whisper, None, "secret\x07\nwhisper")
        .await
        .expect("send whisper");
    let alice_whisper = alice
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("alice receives whisper self-echo");
    let bob_whisper = bob
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("bob receives whisper");
    assert_eq!(bob_whisper.channel, ChatChannel::Whisper);
    assert_eq!(bob_whisper.sender, alice_key.public());
    assert_eq!(bob_whisper.text, "secret\nwhisper");
    assert!(bob_whisper.timestamp_ms > 0);
    assert_eq!(alice_whisper, bob_whisper);
    assert!(
        charlie
            .recv_chat(Duration::from_millis(250))
            .await
            .is_none(),
        "charlie at 50m must not receive whisper"
    );

    // 2. Say (20 m): Alice receives self-echo, Bob receives it, Charlie (50 m) does not.
    alice
        .send_chat(ChatChannel::Say, None, "hello nearby")
        .await
        .expect("send say");
    let alice_say = alice
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("alice receives say self-echo");
    let bob_say = bob
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("bob receives say");
    assert_eq!(bob_say.channel, ChatChannel::Say);
    assert_eq!(bob_say.sender, alice_key.public());
    assert_eq!(bob_say.text, "hello nearby");
    assert_eq!(alice_say, bob_say);
    assert!(
        charlie
            .recv_chat(Duration::from_millis(250))
            .await
            .is_none(),
        "charlie at 50m must not receive say"
    );

    // 3. Shout (100 m): Alice receives self-echo, and both Bob (5 m) and Charlie (50 m) receive it.
    alice
        .send_chat(ChatChannel::Shout, None, "hello planet")
        .await
        .expect("send shout");
    let alice_shout = alice
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("alice receives shout self-echo");
    let bob_shout = bob
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("bob receives shout");
    let charlie_shout = charlie
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("charlie receives shout");
    assert_eq!(bob_shout.channel, ChatChannel::Shout);
    assert_eq!(charlie_shout.channel, ChatChannel::Shout);
    assert_eq!(charlie_shout.sender, alice_key.public());
    assert_eq!(charlie_shout.text, "hello planet");
    assert_eq!(alice_shout, bob_shout);

    // 4. DirectMessage: Bob receives it, Alice receives confirmation echo, Charlie receives nothing.
    alice
        .send_chat(
            ChatChannel::DirectMessage,
            Some(bob_key.public()),
            "private note",
        )
        .await
        .expect("send dm");
    let bob_dm = bob
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("bob receives dm");
    let alice_echo = alice
        .recv_chat(Duration::from_secs(5))
        .await
        .expect("alice receives dm echo");
    assert_eq!(bob_dm.channel, ChatChannel::DirectMessage);
    assert_eq!(bob_dm.sender, alice_key.public());
    assert_eq!(bob_dm.recipient, Some(bob_key.public()));
    assert_eq!(bob_dm.text, "private note");
    assert_eq!(alice_echo, bob_dm);
    assert!(
        charlie
            .recv_chat(Duration::from_millis(250))
            .await
            .is_none(),
        "charlie must never receive another peer's DM"
    );

    // 4b. DirectMessage to an absent peer: no sender echo, host replies with recipient-not-found status.
    let absent_peer = key_for(99).public();
    alice
        .send_chat(ChatChannel::DirectMessage, Some(absent_peer), "nobody home")
        .await
        .expect("send dm to absent peer");
    let status_missing = alice
        .recv_status(Duration::from_secs(5))
        .await
        .expect("status for missing dm recipient");
    assert_eq!(status_missing, STATUS_CHAT_RECIPIENT_NOT_FOUND);
    assert!(
        alice.recv_chat(Duration::from_millis(250)).await.is_none(),
        "undelivered DM must not echo back to sender"
    );

    // 5. PeerSafetyStore mute/block drops incoming TAG_CHAT before WorldSession::drain_chat.
    let _ = bob.drain_chat(); // clear previous messages
    bob_safety.mute_peer(alice_key.public());
    alice
        .send_chat(ChatChannel::Say, None, "muted message")
        .await
        .expect("send muted message");
    assert!(
        bob.recv_chat(Duration::from_millis(300)).await.is_none(),
        "muted sender must be suppressed at ingress"
    );
    assert!(
        bob.world_session().drain_chat().is_empty(),
        "WorldSession::drain_chat must return empty for muted sender"
    );

    // 6. Host validation: empty frame and > 2048 B frame rejected with TAG_STATUS.
    charlie
        .send_raw_chat_frame(&[])
        .await
        .expect("send empty raw chat");
    let status_empty = charlie
        .recv_status(Duration::from_secs(5))
        .await
        .expect("status for empty frame");
    assert_eq!(status_empty, STATUS_CHAT_INVALID);

    let mut oversized = vec![1u8, 0u8, 0u8];
    let too_big_len = (MAX_CHAT_BODY_BYTES + 1) as u16;
    oversized.extend_from_slice(&too_big_len.to_le_bytes());
    oversized.extend(std::iter::repeat_n(b'x', MAX_CHAT_BODY_BYTES + 1));
    charlie
        .send_raw_chat_frame(&oversized)
        .await
        .expect("send oversized raw chat");
    let status_oversized = charlie
        .recv_status(Duration::from_secs(5))
        .await
        .expect("status for oversized frame");
    assert_eq!(status_oversized, STATUS_CHAT_INVALID);

    // 7. Rate limit: burst of 8 succeeds, 9th message immediately rejected with TAG_STATUS.
    for i in 0..8 {
        charlie
            .send_chat(ChatChannel::Shout, None, &format!("burst-{i}"))
            .await
            .expect("burst message");
    }
    charlie
        .send_chat(ChatChannel::Shout, None, "burst-9-rejected")
        .await
        .expect("9th burst message");
    let status_rl = charlie
        .recv_status(Duration::from_secs(5))
        .await
        .expect("status for rate limit");
    assert_eq!(status_rl, STATUS_CHAT_RATE_LIMITED);

    // 8. Chat is ephemeral and never mutates WorldDoc CRDT.
    assert_eq!(
        world.lock().await.version_vector(),
        vv_before_chat,
        "chat must never write to WorldDoc CRDT"
    );

    // Keep ChatMessage import used cleanly.
    let _: ChatMessage = bob_dm;

    alice.close().await;
    bob.close().await;
    charlie.close().await;
    host.shutdown().await;
}
