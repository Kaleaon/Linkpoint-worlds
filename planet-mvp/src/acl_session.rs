use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::EndpointId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use worlds_core::acl::current_unix_secs;
use worlds_core::{
    verify_and_import_envelope, AuthorizedWorldCrdt, AvatarPacket, CapabilityToken, ImportOutcome,
    ModerationEvent, SignedDiffEnvelope, MSG_CAPABILITY_GRANT, MSG_CRDT_DIFF, MSG_SYNC_REQ,
};

/// High-level commands sent into `run_authorized_session` (from CLI stdin or tests).
#[derive(Debug, Clone)]
pub enum SessionCommand {
    /// Host-only: promote a connected visitor to `Builder` and send them a signed capability token.
    PromoteBuilder { peer_id: EndpointId, ttl_secs: u64 },
    /// Host-only: revoke a builder's role and increment `acl_epoch`.
    RevokeBuilder { peer_id: EndpointId },
    /// Host-only: save a named `ExportMode::Snapshot` checkpoint.
    SaveCheckpoint { name: String },
    /// Host-only: restore a named checkpoint and broadcast authoritative rollback.
    RestoreCheckpoint { name: String },
    /// Attempt to spawn an object in the scene (enforces local role guard).
    SpawnObject {
        asset_hash: String,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    },
    /// Attempt to sculpt a voxel in terrain (enforces local role guard).
    SetVoxel {
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    },
    /// Send a pre-built raw framed payload (used for adversarial testing of unsigned/forged diffs).
    SendRawFrame(Vec<u8>),
    /// Gracefully shut down the session.
    Shutdown,
}

/// Observable events emitted by `run_session` for logging or automated verification.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    Imported(ImportOutcome),
    Moderation(ModerationEvent),
    CapabilityInstalled {
        grantee_id: EndpointId,
        acl_epoch: u64,
    },
    WriteDenied {
        message: String,
    },
    AvatarTick {
        tick: u32,
        pos: [f32; 3],
    },
}

/// Run a 1-to-1 `planet-mvp` session with signed CRDT diff envelopes, capability token
/// grants, pre-import verification, and fast-path unreliable avatar datagrams.
pub async fn run_authorized_session(
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    conn: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    event_tx: Option<mpsc::UnboundedSender<SessionEvent>>,
) -> Result<()> {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    // Host sends initial authoritative snapshot on connect (and on MSG_SYNC_REQ).
    // Joiners default to Visitor (read-only) and send MSG_SYNC_REQ to materialize the QUIC
    // bidirectional stream and request the host's authoritative snapshot.
    {
        let guard = world.lock().unwrap();
        println!(
            "[ROLE: {}] {}",
            guard.local_role_label(),
            guard.local_status_message()
        );
        if guard.is_host() {
            let snap_env = guard.export_authoritative_snapshot()?;
            let framed = snap_env.encode_framed()?;
            let _ = out_tx.send(framed);
        } else {
            let _ = out_tx.send(vec![MSG_SYNC_REQ]);
        }
    }

    let crdt_writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if send.write_u32(frame.len() as u32).await.is_err() {
                break;
            }
            if send.write_all(&frame).await.is_err() {
                break;
            }
        }
    });

    let recv_world = Arc::clone(&world);
    let recv_events = event_tx.clone();
    let crdt_reader = tokio::spawn(async move {
        while let Ok(len) = recv.read_u32().await {
            if len == 0 || len as usize > worlds_core::envelope::MAX_DIFF_BYTES + 4096 {
                eprintln!("[MODERATION] dropped oversized or empty CRDT frame ({len} bytes)");
                break;
            }
            let mut buf = vec![0u8; len as usize];
            if recv.read_exact(&mut buf).await.is_err() {
                break;
            }
            let Some((&tag, payload)) = buf.split_first() else {
                continue;
            };

            match tag {
                MSG_CRDT_DIFF => match SignedDiffEnvelope::decode(payload) {
                    Ok(envelope) => {
                        let res = {
                            let mut guard = recv_world.lock().unwrap();
                            verify_and_import_envelope(&mut guard, &envelope, current_unix_secs())
                        };
                        match res {
                            Ok(outcome) => {
                                println!("[CRDT RECV] verified and applied {:?}", outcome);
                                if let Some(tx) = &recv_events {
                                    let _ = tx.send(SessionEvent::Imported(outcome));
                                }
                            }
                            Err(mod_event) => {
                                eprintln!("{mod_event}");
                                if let Some(tx) = &recv_events {
                                    let _ = tx.send(SessionEvent::Moderation(mod_event));
                                }
                            }
                        }
                    }
                    Err(_) => {
                        // Unsigned or malformed raw Loro diff — drop before LoroDoc::import!
                        let remote_id = recv_world.lock().unwrap().host_id();
                        let mod_event = ModerationEvent {
                            author_id: remote_id,
                            acl_epoch: 0,
                            kind: worlds_core::DiffKind::IncrementalDiff,
                            reason: worlds_core::ModerationReason::InvalidEnvelopeSignature,
                        };
                        eprintln!(
                            "[MODERATION] dropped unsigned or malformed MSG_CRDT_DIFF ({} bytes) before LoroDoc::import",
                            payload.len()
                        );
                        if let Some(tx) = &recv_events {
                            let _ = tx.send(SessionEvent::Moderation(mod_event));
                        }
                    }
                },
                MSG_CAPABILITY_GRANT => {
                    if let Ok(token) = CapabilityToken::decode(payload) {
                        let mut guard = recv_world.lock().unwrap();
                        if token.grantee_id == guard.local_id() {
                            match guard.install_capability_token(token.clone(), current_unix_secs())
                            {
                                Ok(()) => {
                                    println!(
                                        "[ROLE: {}] {}",
                                        guard.local_role_label(),
                                        guard.local_status_message()
                                    );
                                    if let Some(tx) = &recv_events {
                                        let _ = tx.send(SessionEvent::CapabilityInstalled {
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
                _ => {}
            }
        }
    });

    // Unreliable 20 Hz avatar datagram loop — intentionally free of CRDT capability verification.
    let datagram_conn = conn.clone();
    let datagram_events = event_tx.clone();
    let datagram_task = tokio::spawn(async move {
        let _ = run_authorized_datagram_loop(datagram_conn, datagram_events).await;
    });

    // Command loop for host moderation, checkpoints, and local edits.
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SessionCommand::PromoteBuilder { peer_id, ttl_secs } => {
                let result = {
                    let mut guard = world.lock().unwrap();
                    guard.promote_to_builder(peer_id, ttl_secs, current_unix_secs())
                };
                match result {
                    Ok((token, acl_env)) => {
                        if let Ok(framed_acl) = acl_env.encode_framed() {
                            let _ = out_tx.send(framed_acl);
                        }
                        if let Ok(tok_bytes) = token.encode() {
                            let mut framed_tok = Vec::with_capacity(1 + tok_bytes.len());
                            framed_tok.push(MSG_CAPABILITY_GRANT);
                            framed_tok.extend_from_slice(&tok_bytes);
                            let _ = out_tx.send(framed_tok);
                        }
                    }
                    Err(e) => eprintln!("[ACL ERR] {e}"),
                }
            }
            SessionCommand::RevokeBuilder { peer_id } => {
                let result = {
                    let mut guard = world.lock().unwrap();
                    guard.revoke_builder(peer_id)
                };
                match result {
                    Ok(acl_env) => {
                        if let Ok(framed_acl) = acl_env.encode_framed() {
                            let _ = out_tx.send(framed_acl);
                        }
                    }
                    Err(e) => eprintln!("[ACL ERR] {e}"),
                }
            }
            SessionCommand::SaveCheckpoint { name } => {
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
            SessionCommand::RestoreCheckpoint { name } => {
                let result = {
                    let mut guard = world.lock().unwrap();
                    guard.restore_checkpoint(&name)
                };
                match result {
                    Ok(restore_env) => {
                        if let Ok(framed) = restore_env.encode_framed() {
                            let _ = out_tx.send(framed);
                        }
                    }
                    Err(e) => eprintln!("[CHECKPOINT ERR] {e}"),
                }
            }
            SessionCommand::SpawnObject {
                asset_hash,
                pos,
                rot,
                scale,
            } => {
                let result = {
                    let guard = world.lock().unwrap();
                    guard.spawn_object(None, &asset_hash, pos, rot, scale, current_unix_secs())
                };
                match result {
                    Ok((_id, env)) => {
                        if let Ok(framed) = env.encode_framed() {
                            let _ = out_tx.send(framed);
                        }
                    }
                    Err(e) => {
                        eprintln!("[EDIT BLOCKED] {e}");
                        if let Some(tx) = &event_tx {
                            let _ = tx.send(SessionEvent::WriteDenied {
                                message: e.to_string(),
                            });
                        }
                    }
                }
            }
            SessionCommand::SetVoxel {
                chunk,
                local,
                material,
                density,
            } => {
                let result = {
                    let guard = world.lock().unwrap();
                    guard.set_voxel(chunk, local, material, density, current_unix_secs())
                };
                match result {
                    Ok(env) => {
                        if let Ok(framed) = env.encode_framed() {
                            let _ = out_tx.send(framed);
                        }
                    }
                    Err(e) => {
                        eprintln!("[EDIT BLOCKED] {e}");
                        if let Some(tx) = &event_tx {
                            let _ = tx.send(SessionEvent::WriteDenied {
                                message: e.to_string(),
                            });
                        }
                    }
                }
            }
            SessionCommand::SendRawFrame(raw) => {
                let _ = out_tx.send(raw);
            }
            SessionCommand::Shutdown => break,
        }
    }

    crdt_writer.abort();
    crdt_reader.abort();
    datagram_task.abort();
    Ok(())
}

/// 20 Hz unreliable avatar datagram loop. Free of CRDT capability verification overhead.
pub async fn run_authorized_datagram_loop(
    conn: Connection,
    event_tx: Option<mpsc::UnboundedSender<SessionEvent>>,
) -> Result<()> {
    let recv_conn = conn.clone();

    let recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(bytes) = recv_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::decode(&bytes) {
                if pkt.tick > last_tick {
                    last_tick = pkt.tick;
                    if let Some(tx) = &event_tx {
                        let _ = tx.send(SessionEvent::AvatarTick {
                            tick: pkt.tick,
                            pos: pkt.pos,
                        });
                    }
                }
            }
        }
    });

    let mut tick = 1_u32;
    let mut interval = tokio::time::interval(Duration::from_millis(50));
    loop {
        interval.tick().await;
        let angle = tick as f32 * 0.05;
        let pkt = AvatarPacket {
            tick,
            flags: 0,
            pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0, 0.0, 0.0],
        };

        if conn
            .send_datagram(Bytes::copy_from_slice(&pkt.encode()))
            .is_err()
        {
            break;
        }
        tick += 1;
    }

    recv_task.abort();
    Ok(())
}
