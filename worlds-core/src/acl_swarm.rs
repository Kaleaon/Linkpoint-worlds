use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::EndpointId;
use iroh_gossip::{Event, GossipReceiver, GossipSender};
use n0_future::StreamExt;
use tokio::sync::mpsc;

use crate::acl::current_unix_secs;
use crate::avatar::AvatarFrame;
use crate::packet::AvatarPacket;
use crate::{
    verify_and_import_envelope, AuthorizedWorldCrdt, CapabilityToken, ImportOutcome,
    ModerationEvent, SignedDiffEnvelope, MSG_AVATAR_POS, MSG_CAPABILITY_GRANT, MSG_CRDT_DIFF,
    MSG_SYNC_REQ,
};

/// High-level commands sent into `run_authorized_planet_swarm`.
#[derive(Debug, Clone)]
pub enum SwarmCommand {
    /// Host-only: promote a visitor to `Builder` and broadcast ACL + capability grant.
    PromoteBuilder { peer_id: EndpointId, ttl_secs: u64 },
    /// Host-only: revoke a builder's role and broadcast incremented `acl_epoch`.
    RevokeBuilder { peer_id: EndpointId },
    /// Host-only: save a named `ExportMode::Snapshot` checkpoint.
    SaveCheckpoint { name: String },
    /// Host-only: restore a named checkpoint and broadcast authoritative rollback.
    RestoreCheckpoint { name: String },
    /// Attempt to spawn an object (enforces local role guard; builders broadcast directly to swarm).
    SpawnObject {
        asset_hash: String,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    },
    /// Attempt to sculpt a voxel (enforces local role guard; builders broadcast directly to swarm).
    SetVoxel {
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    },
    /// Broadcast a raw framed payload (used for adversarial testing of unsigned/forged diffs).
    BroadcastRaw(Vec<u8>),
    /// Request authoritative snapshot from the host.
    RequestSync,
    /// Shut down the swarm loop.
    Shutdown,
}

/// Observable events emitted by `run_authorized_planet_swarm`.
#[derive(Debug, Clone)]
pub enum SwarmEvent {
    Joined,
    Imported(ImportOutcome),
    Moderation(ModerationEvent),
    CapabilityInstalled {
        grantee_id: EndpointId,
        acl_epoch: u64,
    },
    SyncSnapshotResponded,
    SyncRequestIgnoredNonHost,
    WriteDenied {
        message: String,
    },
    AvatarTick {
        origin: EndpointId,
        tick: u32,
        pos: [f32; 3],
    },
}

/// Run the multi-peer `iroh-gossip` swarm loop with host-signed capability verification,
/// host-only `MSG_SYNC_REQ` authoritative snapshot responses, and fast-path `MSG_AVATAR_POS`.
pub async fn run_authorized_planet_swarm(
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    sender: GossipSender,
    mut receiver: GossipReceiver,
    mut cmd_rx: mpsc::UnboundedReceiver<SwarmCommand>,
    event_tx: Option<mpsc::UnboundedSender<SwarmEvent>>,
) -> Result<()> {
    let (my_id, is_host) = {
        let guard = world.lock().unwrap();
        println!(
            "[ROLE: {}] {}",
            guard.local_role_label(),
            guard.local_status_message()
        );
        (guard.local_id(), guard.is_host())
    };

    if !is_host {
        println!("Waiting to join gossip swarm...");
        receiver.joined().await?;
        println!("Joined swarm as {my_id}!");
        if let Some(tx) = &event_tx {
            let _ = tx.send(SwarmEvent::Joined);
        }
        sender
            .broadcast(Bytes::from_static(&[MSG_SYNC_REQ]))
            .await?;
    } else if let Some(tx) = &event_tx {
        let _ = tx.send(SwarmEvent::Joined);
    }

    // 15-30 Hz avatar movement frames — intentionally free of CRDT capability verification.
    let avatar_sender = sender.clone();
    let avatar_out_task = tokio::spawn(async move {
        let mut tick = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        loop {
            interval.tick().await;
            let angle = tick as f32 * 0.05;
            let frame = AvatarFrame::new(
                my_id,
                AvatarPacket::from_pose(
                    [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                    tick,
                ),
            );
            if avatar_sender.broadcast(frame.encode()).await.is_err() {
                break;
            }
            tick += 1;
        }
    });

    let mut last_ticks: HashMap<EndpointId, u32> = HashMap::new();

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else { break; };
                match cmd {
                    SwarmCommand::PromoteBuilder { peer_id, ttl_secs } => {
                        let result = {
                            let mut guard = world.lock().unwrap();
                            guard.promote_to_builder(peer_id, ttl_secs, current_unix_secs())
                        };
                        match result {
                            Ok((token, acl_env)) => {
                                if let Ok(framed_acl) = acl_env.encode_framed() {
                                    let _ = sender.broadcast(Bytes::from(framed_acl)).await;
                                }
                                if let Ok(tok_bytes) = token.encode() {
                                    let mut framed_tok = Vec::with_capacity(1 + tok_bytes.len());
                                    framed_tok.push(MSG_CAPABILITY_GRANT);
                                    framed_tok.extend_from_slice(&tok_bytes);
                                    let _ = sender.broadcast(Bytes::from(framed_tok)).await;
                                }
                            }
                            Err(e) => eprintln!("[ACL ERR] {e}"),
                        }
                    }
                    SwarmCommand::RevokeBuilder { peer_id } => {
                        let result = {
                            let mut guard = world.lock().unwrap();
                            guard.revoke_builder(peer_id)
                        };
                        match result {
                            Ok(acl_env) => {
                                if let Ok(framed_acl) = acl_env.encode_framed() {
                                    let _ = sender.broadcast(Bytes::from(framed_acl)).await;
                                }
                            }
                            Err(e) => eprintln!("[ACL ERR] {e}"),
                        }
                    }
                    SwarmCommand::SaveCheckpoint { name } => {
                        let result = {
                            let mut guard = world.lock().unwrap();
                            guard.save_checkpoint(name, current_unix_secs())
                        };
                        match result {
                            Ok(meta) => println!(
                                "[CHECKPOINT] saved '{}' ({} bytes, epoch {})",
                                meta.name, meta.snapshot_bytes_len, meta.acl_epoch
                            ),
                            Err(e) => eprintln!("[CHECKPOINT ERR] {e}"),
                        }
                    }
                    SwarmCommand::RestoreCheckpoint { name } => {
                        let result = {
                            let mut guard = world.lock().unwrap();
                            guard.restore_checkpoint(&name)
                        };
                        match result {
                            Ok(restore_env) => {
                                if let Ok(framed) = restore_env.encode_framed() {
                                    let _ = sender.broadcast(Bytes::from(framed)).await;
                                }
                            }
                            Err(e) => eprintln!("[CHECKPOINT ERR] {e}"),
                        }
                    }
                    SwarmCommand::SpawnObject { asset_hash, pos, rot, scale } => {
                        let result = {
                            let guard = world.lock().unwrap();
                            guard.spawn_object(None, &asset_hash, pos, rot, scale, current_unix_secs())
                        };
                        match result {
                            Ok((_id, env)) => {
                                if let Ok(framed) = env.encode_framed() {
                                    let _ = sender.broadcast(Bytes::from(framed)).await;
                                }
                            }
                            Err(e) => {
                                eprintln!("[EDIT BLOCKED] {e}");
                                if let Some(tx) = &event_tx {
                                    let _ = tx.send(SwarmEvent::WriteDenied { message: e.to_string() });
                                }
                            }
                        }
                    }
                    SwarmCommand::SetVoxel { chunk, local, material, density } => {
                        let result = {
                            let guard = world.lock().unwrap();
                            guard.set_voxel(chunk, local, material, density, current_unix_secs())
                        };
                        match result {
                            Ok(env) => {
                                if let Ok(framed) = env.encode_framed() {
                                    let _ = sender.broadcast(Bytes::from(framed)).await;
                                }
                            }
                            Err(e) => {
                                eprintln!("[EDIT BLOCKED] {e}");
                                if let Some(tx) = &event_tx {
                                    let _ = tx.send(SwarmEvent::WriteDenied { message: e.to_string() });
                                }
                            }
                        }
                    }
                    SwarmCommand::BroadcastRaw(raw) => {
                        let _ = sender.broadcast(Bytes::from(raw)).await;
                    }
                    SwarmCommand::RequestSync => {
                        let _ = sender.broadcast(Bytes::from_static(&[MSG_SYNC_REQ])).await;
                    }
                    SwarmCommand::Shutdown => break,
                }
            }
            maybe_event = receiver.next() => {
                let Some(event) = maybe_event else { break; };
                if let Event::Received(msg) = event? {
                    let Some((&tag, payload)) = msg.content.split_first() else {
                        continue;
                    };

                    match tag {
                        MSG_CRDT_DIFF => match SignedDiffEnvelope::decode(payload) {
                            Ok(envelope) => {
                                let res = {
                                    let mut guard = world.lock().unwrap();
                                    verify_and_import_envelope(&mut guard, &envelope, current_unix_secs())
                                };
                                match res {
                                    Ok(outcome) => {
                                        println!("[CRDT] verified and merged {:?}", outcome);
                                        if let Some(tx) = &event_tx {
                                            let _ = tx.send(SwarmEvent::Imported(outcome));
                                        }
                                    }
                                    Err(mod_event) => {
                                        eprintln!("{mod_event}");
                                        if let Some(tx) = &event_tx {
                                            let _ = tx.send(SwarmEvent::Moderation(mod_event));
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                let host_id = world.lock().unwrap().host_id();
                                let mod_event = ModerationEvent {
                                    author_id: host_id,
                                    acl_epoch: 0,
                                    kind: crate::DiffKind::IncrementalDiff,
                                    reason: crate::ModerationReason::InvalidEnvelopeSignature,
                                };
                                eprintln!(
                                    "[MODERATION] dropped unsigned or malformed MSG_CRDT_DIFF ({} bytes) before LoroDoc::import",
                                    payload.len()
                                );
                                if let Some(tx) = &event_tx {
                                    let _ = tx.send(SwarmEvent::Moderation(mod_event));
                                }
                            }
                        },
                        MSG_CAPABILITY_GRANT => {
                            if let Ok(token) = CapabilityToken::decode(payload) {
                                let mut guard = world.lock().unwrap();
                                if token.grantee_id == guard.local_id() {
                                    match guard.install_capability_token(token.clone(), current_unix_secs()) {
                                        Ok(()) => {
                                            println!(
                                                "[ROLE: {}] {}",
                                                guard.local_role_label(),
                                                guard.local_status_message()
                                            );
                                            if let Some(tx) = &event_tx {
                                                let _ = tx.send(SwarmEvent::CapabilityInstalled {
                                                    grantee_id: token.grantee_id,
                                                    acl_epoch: token.acl_epoch,
                                                });
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("[MODERATION] rejected capability grant: {e}");
                                        }
                                    }
                                }
                            }
                        }
                        MSG_AVATAR_POS => {
                            if let Some(frame) = AvatarFrame::decode(payload) {
                                let entry = last_ticks.entry(frame.origin).or_insert(0);
                                if frame.packet.tick > *entry {
                                    *entry = frame.packet.tick;
                                    if let Some(tx) = &event_tx {
                                        let _ = tx.send(SwarmEvent::AvatarTick {
                                            origin: frame.origin,
                                            tick: frame.packet.tick,
                                            pos: frame.packet.pos,
                                        });
                                    }
                                }
                            }
                        }
                        MSG_SYNC_REQ => {
                            // Only the host_id may respond with an authoritative snapshot.
                            let snap_framed = {
                                let guard = world.lock().unwrap();
                                if guard.is_host() {
                                    guard
                                        .export_authoritative_snapshot()
                                        .ok()
                                        .and_then(|env| env.encode_framed().ok())
                                } else {
                                    None
                                }
                            };
                            if let Some(framed) = snap_framed {
                                let _ = sender.broadcast(Bytes::from(framed)).await;
                                if let Some(tx) = &event_tx {
                                    let _ = tx.send(SwarmEvent::SyncSnapshotResponded);
                                }
                            } else if let Some(tx) = &event_tx {
                                let _ = tx.send(SwarmEvent::SyncRequestIgnoredNonHost);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    avatar_out_task.abort();
    Ok(())
}
