use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use loro::{ExportMode, LoroDoc};
use tokio::sync::mpsc;
use tokio::time::timeout;
use worlds_core::acl_session::{run_authorized_session, SessionCommand, SessionEvent};
use worlds_core::net::ALPN;
use worlds_core::{AuthorizedWorldCrdt, MSG_CRDT_DIFF};

async fn wait_for_event<F>(
    rx: &mut mpsc::UnboundedReceiver<SessionEvent>,
    predicate: F,
) -> SessionEvent
where
    F: Fn(&SessionEvent) -> bool,
{
    timeout(Duration::from_secs(10), async {
        while let Some(ev) = rx.recv().await {
            if predicate(&ev) {
                return ev;
            }
        }
        panic!("event channel closed before matching event arrived");
    })
    .await
    .expect("timed out waiting for expected SessionEvent")
}

#[tokio::test]
async fn acl_session_enforces_visitor_readonly_promote_revoke_checkpoint_and_datagrams() {
    let host_sk = SecretKey::generate();
    let joiner_sk = SecretKey::generate();

    let host_ep = Endpoint::builder(presets::Minimal)
        .secret_key(host_sk.clone())
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let joiner_ep = Endpoint::builder(presets::Minimal)
        .secret_key(joiner_sk.clone())
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();

    let ticket = EndpointTicket::new(host_ep.addr());
    let host_id = host_ep.id();
    let joiner_id = joiner_ep.id();

    let host_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_host(host_sk, 42, 50.0).unwrap(),
    ));
    let joiner_world = Arc::new(Mutex::new(
        AuthorizedWorldCrdt::new_joiner(joiner_sk, host_id).unwrap(),
    ));

    let (host_cmd_tx, host_cmd_rx) = mpsc::unbounded_channel();
    let (host_ev_tx, mut host_ev_rx) = mpsc::unbounded_channel();
    let (joiner_cmd_tx, joiner_cmd_rx) = mpsc::unbounded_channel();
    let (joiner_ev_tx, mut joiner_ev_rx) = mpsc::unbounded_channel();

    let host_world_clone = Arc::clone(&host_world);
    let host_task = tokio::spawn(async move {
        let incoming = host_ep.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let (send, recv) = conn.accept_bi().await.unwrap();
        run_authorized_session(
            host_world_clone,
            conn,
            send,
            recv,
            host_cmd_rx,
            Some(host_ev_tx),
        )
        .await
        .unwrap();
        host_ep.close().await;
    });

    let joiner_world_clone = Arc::clone(&joiner_world);
    let joiner_task = tokio::spawn(async move {
        let conn = joiner_ep
            .connect(ticket.endpoint_addr().clone(), ALPN)
            .await
            .unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        run_authorized_session(
            joiner_world_clone,
            conn,
            send,
            recv,
            joiner_cmd_rx,
            Some(joiner_ev_tx),
        )
        .await
        .unwrap();
        joiner_ep.close().await;
    });

    // 1. Joiner receives initial authoritative snapshot from Host.
    wait_for_event(&mut joiner_ev_rx, |e| {
        matches!(e, SessionEvent::Imported(_))
    })
    .await;

    // 2. Joiner is Visitor by default; attempting to edit produces plain-language WriteDenied.
    joiner_cmd_tx
        .send(SessionCommand::SpawnObject {
            asset_hash: "blake3:illegal_box".into(),
            pos: [0.0, 50.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .unwrap();
    let denied = wait_for_event(&mut joiner_ev_rx, |e| {
        matches!(e, SessionEvent::WriteDenied { .. })
    })
    .await;
    if let SessionEvent::WriteDenied { message } = denied {
        assert!(message.contains("view-only mode"));
    }

    // 3. Malicious joiner sends a raw unsigned Loro diff -> Host drops it before LoroDoc::import!
    let raw_doc = LoroDoc::new();
    let _ = raw_doc.get_tree("scene").create(None).unwrap();
    raw_doc.commit();
    let raw_bytes = raw_doc.export(ExportMode::Snapshot).unwrap();
    let mut unsigned_frame = Vec::with_capacity(1 + raw_bytes.len());
    unsigned_frame.push(MSG_CRDT_DIFF);
    unsigned_frame.extend_from_slice(&raw_bytes);
    joiner_cmd_tx
        .send(SessionCommand::SendRawFrame(unsigned_frame))
        .unwrap();

    wait_for_event(&mut host_ev_rx, |e| {
        matches!(e, SessionEvent::Moderation(_))
    })
    .await;
    assert!(host_world
        .lock()
        .unwrap()
        .doc
        .get_tree("scene")
        .nodes()
        .is_empty());

    // 4. Host saves a clean checkpoint, then promotes Joiner to Builder.
    host_cmd_tx
        .send(SessionCommand::SaveCheckpoint {
            name: "clean".into(),
        })
        .unwrap();
    host_cmd_tx
        .send(SessionCommand::PromoteBuilder {
            peer_id: joiner_id,
            ttl_secs: 3600,
        })
        .unwrap();

    wait_for_event(&mut joiner_ev_rx, |e| {
        matches!(e, SessionEvent::CapabilityInstalled { .. })
    })
    .await;

    // 5. Promoted Builder spawns an object and sculpts a voxel -> Host merges both cleanly!
    joiner_cmd_tx
        .send(SessionCommand::SpawnObject {
            asset_hash: "blake3:trusted_tower".into(),
            pos: [5.0, 50.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        })
        .unwrap();
    joiner_cmd_tx
        .send(SessionCommand::SetVoxel {
            chunk: [0, 0, 0],
            local: [2, 2, 2],
            material: 3,
            density: 200,
        })
        .unwrap();

    wait_for_event(&mut host_ev_rx, |e| matches!(e, SessionEvent::Imported(_))).await;
    wait_for_event(&mut host_ev_rx, |e| matches!(e, SessionEvent::Imported(_))).await;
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

    // 6. Host revokes Builder and restores checkpoint "clean".
    host_cmd_tx
        .send(SessionCommand::RevokeBuilder { peer_id: joiner_id })
        .unwrap();
    host_cmd_tx
        .send(SessionCommand::RestoreCheckpoint {
            name: "clean".into(),
        })
        .unwrap();

    wait_for_event(&mut joiner_ev_rx, |e| {
        matches!(
            e,
            SessionEvent::Imported(worlds_core::ImportOutcome::RestoredCheckpoint { .. })
        )
    })
    .await;
    assert!(host_world
        .lock()
        .unwrap()
        .doc
        .get_tree("scene")
        .nodes()
        .is_empty());
    assert!(joiner_world
        .lock()
        .unwrap()
        .doc
        .get_tree("scene")
        .nodes()
        .is_empty());
    assert_eq!(host_world.lock().unwrap().acl_epoch(), 2);
    assert_eq!(joiner_world.lock().unwrap().acl_epoch(), 2);

    // 7. Confirm unreliable 48-byte avatar datagrams flowed without capability verification overhead.
    wait_for_event(&mut host_ev_rx, |e| {
        matches!(e, SessionEvent::AvatarTick { .. })
    })
    .await;

    host_cmd_tx.send(SessionCommand::Shutdown).unwrap();
    joiner_cmd_tx.send(SessionCommand::Shutdown).unwrap();
    let _ = tokio::join!(host_task, joiner_task);
}
