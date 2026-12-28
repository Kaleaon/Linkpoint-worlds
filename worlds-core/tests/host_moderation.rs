//! Integration tests for `HostSession` instance privacy, capacity limits,
//! live peer roster, kick, ban/unban, and `PeerSafetyStore` admission gating.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{
    bind_relay_with_key, HostAdmissionPolicy, HostSession, ModerationError, PeerSession,
};
use worlds_core::safety::PeerSafetyStore;
use worlds_core::terrain::PlanetParams;
use worlds_core::world::InstancePrivacy;
use worlds_core::world_doc::WorldDoc;

async fn local_relay_ephemeral() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind relay https");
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

async fn bind_peer(
    relay_map: &RelayMap,
    ca: &iroh_relay::tls::CaTlsConfig,
    secret: SecretKey,
) -> Endpoint {
    bind_relay_with_key(relay_map.clone(), Some(ca.clone()), Some(secret))
        .await
        .expect("bind relay peer")
}

fn empty_doc() -> WorldDoc {
    WorldDoc::from_doc(loro::LoroDoc::new())
}

fn new_world(owner: &str) -> Arc<Mutex<WorldDoc>> {
    Arc::new(Mutex::new(WorldDoc::new(
        PlanetParams {
            seed: 12345,
            gen_version: 1,
            radius: 64.0,
        },
        Manifold::Sphere,
        "Moderation Test World",
        owner,
    )))
}

async fn wait_peer_count(host: &HostSession, want: usize) {
    for _ in 0..80 {
        if host.peer_count().await == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "host peer_count stuck at {}, wanted {want}",
        host.peer_count().await
    );
}

#[tokio::test]
async fn friends_mode_and_capacity_reject_non_friends_and_fifth_joiner() {
    let (relay_map, _server, ca) = local_relay_ephemeral().await;

    let host_key = SecretKey::generate();
    let host_ep = bind_peer(&relay_map, &ca, host_key).await;
    let host_id = host_ep.id().to_string();

    let world = new_world(&host_id);
    let friends: Arc<RwLock<HashSet<EndpointId>>> = Arc::new(RwLock::new(HashSet::new()));
    let friends_check = Arc::clone(&friends);

    // Pre-generate 5 friend keys + 1 non-friend key
    let mut friend_eps = Vec::new();
    for _ in 0..5 {
        let ep = bind_peer(&relay_map, &ca, SecretKey::generate()).await;
        friends.write().unwrap().insert(ep.id());
        friend_eps.push(ep);
    }
    let stranger_ep = bind_peer(&relay_map, &ca, SecretKey::generate()).await;

    // Grant editor role to friend 0
    world
        .lock()
        .await
        .grant_editor(&friend_eps[0].id().to_string());

    let policy = HostAdmissionPolicy::new(InstancePrivacy::Friends, 4).with_friend_checker(
        Arc::new(move |ep| friends_check.read().unwrap().contains(&ep)),
    );

    let host = HostSession::start_with_policy(host_ep, world.clone(), policy, None);
    let ticket = host.ticket();

    // Non-friend is rejected before handshake with explicit close reason
    let stranger_err = PeerSession::join(&stranger_ep, &ticket, empty_doc(), Some("Stranger"))
        .await
        .err()
        .expect("non-friend should be rejected in Friends mode");
    let stranger_msg = stranger_err.to_string().to_lowercase();
    assert!(
        stranger_msg.contains("friends only") || stranger_msg.contains("closed"),
        "expected explicit rejection for non-friend, got: {stranger_msg}"
    );
    assert_eq!(host.peer_count().await, 0);

    // Connect 4 friends up to capacity = 4
    let mut sessions = Vec::new();
    for (i, ep) in friend_eps.iter().take(4).enumerate() {
        let name = format!("Friend-{i}");
        let sess = PeerSession::join(ep, &ticket, empty_doc(), Some(&name))
            .await
            .expect("mutual friend within capacity should connect");
        sessions.push(sess);
    }
    wait_peer_count(&host, 4).await;

    // Verify roster contains display names and roles (Friend-0 is editor, others are visitor)
    let mut roster_ready = false;
    for _ in 0..40 {
        let roster = host.list_peers().await;
        if roster.len() == 4 && roster.iter().all(|p| p.display_name.is_some()) {
            let f0 = roster
                .iter()
                .find(|p| p.endpoint_id == friend_eps[0].id().to_string())
                .unwrap();
            assert_eq!(f0.display_name.as_deref(), Some("Friend-0"));
            assert_eq!(f0.role, "editor");

            let f1 = roster
                .iter()
                .find(|p| p.endpoint_id == friend_eps[1].id().to_string())
                .unwrap();
            assert_eq!(f1.display_name.as_deref(), Some("Friend-1"));
            assert_eq!(f1.role, "visitor");
            roster_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        roster_ready,
        "roster did not populate display names in time"
    );

    // 5th mutual friend is rejected because max_peers == 4
    let fifth_err = PeerSession::join(&friend_eps[4], &ticket, empty_doc(), Some("Friend-4"))
        .await
        .err()
        .expect("5th peer must be rejected when max_peers == 4");
    let fifth_msg = fifth_err.to_string().to_lowercase();
    assert!(
        fifth_msg.contains("world full") || fifth_msg.contains("closed"),
        "expected world full rejection, got: {fifth_msg}"
    );
    assert_eq!(host.peer_count().await, 4);

    for s in sessions {
        s.close().await;
    }
    host.shutdown().await;
}

#[tokio::test]
async fn kick_ban_unban_block_and_mid_session_privacy_enforcement() {
    let (relay_map, _server, ca) = local_relay_ephemeral().await;

    let host_ep = bind_peer(&relay_map, &ca, SecretKey::generate()).await;
    let host_local_id = host_ep.id();
    let world = new_world(&host_local_id.to_string());
    let safety = Arc::new(PeerSafetyStore::new());

    let policy =
        HostAdmissionPolicy::new(InstancePrivacy::Public, 8).with_safety(Arc::clone(&safety));
    let host = HostSession::start_with_policy(host_ep, world, policy, None);
    let ticket = host.ticket();

    // Host can never kick or ban themselves
    assert_eq!(
        host.kick_peer(host_local_id).await,
        Err(ModerationError::CannotModerateSelf)
    );
    assert_eq!(
        host.ban_peer(host_local_id).await,
        Err(ModerationError::CannotModerateSelf)
    );

    let ep_a = bind_peer(&relay_map, &ca, SecretKey::generate()).await;
    let ep_b = bind_peer(&relay_map, &ca, SecretKey::generate()).await;

    let sess_a = PeerSession::join(&ep_a, &ticket, empty_doc(), Some("Alice"))
        .await
        .expect("Alice joins");
    let sess_b = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .expect("Bob joins");
    wait_peer_count(&host, 2).await;

    // 1. Kick Bob -> Bob disconnected, Alice unaffected, Bob can reconnect
    assert_eq!(host.kick_peer(ep_b.id()).await, Ok(true));
    wait_peer_count(&host, 1).await;
    let roster = host.list_peers().await;
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].endpoint_id, ep_a.id().to_string());
    drop(sess_b);

    let sess_b_rejoined = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .expect("kicked peer should be able to reconnect");
    wait_peer_count(&host, 2).await;

    // 2. Ban Bob -> Bob disconnected and reconnect is rejected
    assert_eq!(host.ban_peer(ep_b.id()).await, Ok(true));
    wait_peer_count(&host, 1).await;
    assert_eq!(host.banned_peers().await, vec![ep_b.id()]);
    drop(sess_b_rejoined);

    let ban_err = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .err()
        .expect("banned peer must be rejected on reconnect");
    let ban_msg = ban_err.to_string().to_lowercase();
    assert!(
        ban_msg.contains("banned") || ban_msg.contains("closed"),
        "expected banned rejection, got: {ban_msg}"
    );

    // 3. Unban Bob -> reconnect succeeds again
    assert!(host.unban_peer(ep_b.id()).await);
    assert!(host.banned_peers().await.is_empty());
    let sess_b_unbanned = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .expect("unbanned peer should reconnect");
    wait_peer_count(&host, 2).await;
    sess_b_unbanned.close().await;
    wait_peer_count(&host, 1).await;

    // 4. Blocking Bob in PeerSafetyStore rejects new joins
    safety.block_peer(ep_b.id());
    let block_err = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .err()
        .expect("blocked peer in PeerSafetyStore must be rejected");
    let block_msg = block_err.to_string().to_lowercase();
    assert!(
        block_msg.contains("blocked") || block_msg.contains("closed"),
        "expected blocked rejection, got: {block_msg}"
    );
    safety.unblock_peer(ep_b.id());

    // 5. Mid-session privacy update to InviteOnly rejects new uninvited joins while keeping Alice connected
    host.set_privacy(InstancePrivacy::InviteOnly).await;
    assert_eq!(host.privacy().await, InstancePrivacy::InviteOnly);
    let invite_err = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .err()
        .expect("uninvited peer must be rejected in InviteOnly mode");
    let invite_msg = invite_err.to_string().to_lowercase();
    assert!(
        invite_msg.contains("invite only") || invite_msg.contains("closed"),
        "expected invite only rejection, got: {invite_msg}"
    );
    // Alice is still connected
    assert_eq!(host.peer_count().await, 1);

    // Explicitly inviting Bob lets him join even in InviteOnly mode
    host.allow_invited_peer(ep_b.id()).await;
    let sess_b_invited = PeerSession::join(&ep_b, &ticket, empty_doc(), Some("Bob"))
        .await
        .expect("explicitly invited peer should join in InviteOnly mode");
    wait_peer_count(&host, 2).await;

    sess_a.close().await;
    sess_b_invited.close().await;
    host.shutdown().await;
}
