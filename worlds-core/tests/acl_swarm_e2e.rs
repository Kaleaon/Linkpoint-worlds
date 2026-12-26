use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_gossip::Gossip;
use loro::{ExportMode, LoroDoc};
use tokio::sync::mpsc;
use tokio::time::timeout;
use worlds_core::acl_swarm::{run_authorized_planet_swarm, SwarmCommand, SwarmEvent};
use worlds_core::swarm::PLANET_TOPIC;
use worlds_core::{AuthorizedWorldCrdt, ImportOutcome, MSG_CRDT_DIFF};

async fn wait_for_swarm<F>(rx: &mut mpsc::UnboundedReceiver<SwarmEvent>, predicate: F) -> SwarmEvent
where
    F: Fn(&SwarmEvent) -> bool,
{
    timeout(Duration::from_secs(15), async {
        while let Some(ev) = rx.recv().await {
            if predicate(&ev) {
                return ev;
            }
        }
        panic!("swarm event channel closed before matching event arrived");
    })
    .await
    .expect("timed out waiting for expected SwarmEvent")
}

async fn spawn_local_gossip_node(
    secret: SecretKey,
    lookup: MemoryLookup,
) -> (Endpoint, Gossip, Router) {
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .relay_mode(RelayMode::Disabled)
        .address_lookup(lookup)
        .bind()
        .await
        .unwrap();
    let gossip = Gossip::builder().spawn(ep.clone());
    let router = Router::builder(ep.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .spawn();
    (ep, gossip, router)
}

#[tokio::test]
async fn acl_swarm_enforces_host_only_sync_promote_revoke_and_moderation_across_swarm() {
    let host_sk = SecretKey::generate();
    let builder_sk = SecretKey::generate();
    let observer_sk = SecretKey::generate();

    let lookup = MemoryLookup::new();
    let (host_ep, host_gossip, host_router) =
        spawn_local_gossip_node(host_sk.clone(), lookup.clone()).await;
    let (builder_ep, builder_gossip, builder_router) =
        spawn_local_gossip_node(builder_sk.clone(), lookup.clone()).await;
    let (observer_ep, observer_gossip, observer_router) =
        spawn_local_gossip_node(observer_sk.clone(), lookup.clone()).await;

    lookup.add_endpoint_info(host_ep.addr());
    lookup.add_endpoint_info(builder_ep.addr());
    lookup.add_endpoint_info(observer_ep.addr());

    let host_id = host_ep.id();
    let builder_id = builder_ep.id();

    let host_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_host(host_sk, 99, 64.0).unwrap(),
    ));
    let builder_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_joiner(builder_sk, host_id).unwrap(),
    ));
    let observer_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_joiner(observer_sk, host_id).unwrap(),
    ));

    let (host_sender, host_receiver) = host_gossip
        .subscribe(PLANET_TOPIC, vec![])
        .await
        .unwrap()
        .split();
    let (builder_sender, builder_receiver) = builder_gossip
        .subscribe(PLANET_TOPIC, vec![host_id])
        .await
        .unwrap()
        .split();
    let (observer_sender, observer_receiver) = observer_gossip
        .subscribe(PLANET_TOPIC, vec![host_id, builder_id])
        .await
        .unwrap()
        .split();

    let (host_cmd_tx, host_cmd_rx) = mpsc::unbounded_channel();
    let (host_ev_tx, mut host_ev_rx) = mpsc::unbounded_channel();
    let (builder_cmd_tx, builder_cmd_rx) = mpsc::unbounded_channel();
    let (builder_ev_tx, mut builder_ev_rx) = mpsc::unbounded_channel();
    let (observer_cmd_tx, observer_cmd_rx) = mpsc::unbounded_channel();
    let (observer_ev_tx, mut observer_ev_rx) = mpsc::unbounded_channel();

    let hw = Arc::clone(&host_world);
    let host_task = tokio::spawn(async move {
        run_authorized_planet_swarm(
            hw,
            host_sender,
            host_receiver,
            host_cmd_rx,
            Some(host_ev_tx),
        )
        .await
        .unwrap();
    });
    let bw = Arc::clone(&builder_world);
    let builder_task = tokio::spawn(async move {
        run_authorized_planet_swarm(
            bw,
            builder_sender,
            builder_receiver,
            builder_cmd_rx,
            Some(builder_ev_tx),
        )
        .await
        .unwrap();
    });
    let ow = Arc::clone(&observer_world);
    let observer_task = tokio::spawn(async move {
        run_authorized_planet_swarm(
            ow,
            observer_sender,
            observer_receiver,
            observer_cmd_rx,
            Some(observer_ev_tx),
        )
        .await
        .unwrap();
    });

    // 1. Both joiners join swarm and receive host's authoritative snapshot via MSG_SYNC_REQ.
    wait_for_swarm(&mut builder_ev_rx, |e| matches!(e, SwarmEvent::Imported(_))).await;
    wait_for_swarm(&mut observer_ev_rx, |e| {
        matches!(e, SwarmEvent::Imported(_))
    })
    .await;
    // Host responded to sync requests.
    wait_for_swarm(&mut host_ev_rx, |e| {
        matches!(e, SwarmEvent::SyncSnapshotResponded)
    })
    .await;

    // 2. Unsigned MSG_CRDT_DIFF broadcast by a joiner is dropped by ALL honest peers!
    let forged = LoroDoc::new();
    let _ = forged.get_tree("scene").create(None).unwrap();
    forged.commit();
    let forged_bytes = forged.export(ExportMode::Snapshot).unwrap();
    let mut bad_frame = Vec::with_capacity(1 + forged_bytes.len());
    bad_frame.push(MSG_CRDT_DIFF);
    bad_frame.extend_from_slice(&forged_bytes);
    builder_cmd_tx
        .send(SwarmCommand::BroadcastRaw(bad_frame))
        .unwrap();

    wait_for_swarm(&mut host_ev_rx, |e| matches!(e, SwarmEvent::Moderation(_))).await;
    wait_for_swarm(&mut observer_ev_rx, |e| {
        matches!(e, SwarmEvent::Moderation(_))
    })
    .await;
    assert!(host_world
        .lock()
        .unwrap()
        .doc
        .get_tree("scene")
        .nodes()
        .is_empty());
    assert!(observer_world
        .lock()
        .unwrap()
        .doc
        .get_tree("scene")
        .nodes()
        .is_empty());

    // 3. Host promotes builder -> builder receives capability token and broadcasts signed diff directly to swarm!
    host_cmd_tx
        .send(SwarmCommand::PromoteBuilder {
            peer_id: builder_id,
            ttl_secs: 3600,
        })
        .unwrap();
    wait_for_swarm(&mut builder_ev_rx, |e| {
        matches!(e, SwarmEvent::CapabilityInstalled { .. })
    })
    .await;
    // Wait for the promotion AclUpdate to reach observer so causal dependencies are present.
    wait_for_swarm(&mut observer_ev_rx, |e| {
        matches!(
            e,
            SwarmEvent::Imported(ImportOutcome::Imported {
                kind: worlds_core::DiffKind::AclUpdate,
                acl_epoch: 1,
                ..
            })
        )
    })
    .await;

    builder_cmd_tx
        .send(SwarmCommand::SpawnObject {
            asset_hash: "blake3:swarm_bridge".into(),
            pos: [12.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .unwrap();

    // Both Host and Observer verify and merge the builder's signed diff.
    wait_for_swarm(&mut host_ev_rx, |e| {
        matches!(
            e,
            SwarmEvent::Imported(ImportOutcome::Imported {
                kind: worlds_core::DiffKind::IncrementalDiff,
                ..
            })
        )
    })
    .await;
    wait_for_swarm(&mut observer_ev_rx, |e| {
        matches!(
            e,
            SwarmEvent::Imported(ImportOutcome::Imported {
                kind: worlds_core::DiffKind::IncrementalDiff,
                ..
            })
        )
    })
    .await;
    assert_eq!(
        host_world
            .lock()
            .unwrap()
            .doc
            .get_tree("scene")
            .nodes()
            .len(),
        1
    );
    assert_eq!(
        observer_world
            .lock()
            .unwrap()
            .doc
            .get_tree("scene")
            .nodes()
            .len(),
        1
    );

    // 4. Host revokes builder -> incremented acl_epoch propagates across the swarm.
    host_cmd_tx
        .send(SwarmCommand::RevokeBuilder {
            peer_id: builder_id,
        })
        .unwrap();
    wait_for_swarm(&mut observer_ev_rx, |e| {
        matches!(
            e,
            SwarmEvent::Imported(ImportOutcome::Imported {
                kind: worlds_core::DiffKind::AclUpdate,
                acl_epoch: 2,
                ..
            })
        )
    })
    .await;
    wait_for_swarm(&mut builder_ev_rx, |e| {
        matches!(
            e,
            SwarmEvent::Imported(ImportOutcome::Imported {
                kind: worlds_core::DiffKind::AclUpdate,
                acl_epoch: 2,
                ..
            })
        )
    })
    .await;

    // Revoked builder is now blocked locally as Visitor!
    builder_cmd_tx
        .send(SwarmCommand::SpawnObject {
            asset_hash: "blake3:after_revoke".into(),
            pos: [0.0, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .unwrap();
    wait_for_swarm(&mut builder_ev_rx, |e| {
        matches!(e, SwarmEvent::WriteDenied { .. })
    })
    .await;

    // 5. Confirm canonical avatar frames flow across the swarm without capability verification overhead.
    wait_for_swarm(&mut host_ev_rx, |e| {
        matches!(e, SwarmEvent::AvatarTick { .. })
    })
    .await;

    host_cmd_tx.send(SwarmCommand::Shutdown).unwrap();
    builder_cmd_tx.send(SwarmCommand::Shutdown).unwrap();
    observer_cmd_tx.send(SwarmCommand::Shutdown).unwrap();
    let _ = tokio::join!(host_task, builder_task, observer_task);
    let _ = tokio::join!(
        host_router.shutdown(),
        builder_router.shutdown(),
        observer_router.shutdown()
    );
}
