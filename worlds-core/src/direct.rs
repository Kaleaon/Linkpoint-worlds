//! Section 6: Hardened 1-to-1 P2P networking (`iroh` + `loro` live diffs + datagrams).
//!
//! Preserves the existing `ALPN`, 32-byte `AvatarPacket` wire format, and `LoroDoc` CRDT schema
//! (`world` and `props` maps) while adding:
//! - Loop-based `run_host` that accepts reconnecting peers and exits cleanly on `None`.
//! - Bounded exponential-backoff `run_join` reusing the cached `EndpointTicket` with status events.
//! - Shared `CancellationToken` + `tokio::select!` coordination across `crdt_writer`,
//!   `crdt_reader`, `edit_sim`, and `run_datagram_loop` so transport errors propagate and zero
//!   zombie tasks remain.

use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::acl::{current_unix_secs, CapabilityToken};
use crate::crdt::AuthorizedWorldCrdt;
use crate::envelope::{
    DiffKind, SignedDiffEnvelope, MAX_CRDT_ENVELOPE_FRAME_BYTES, MSG_CAPABILITY_GRANT,
    MSG_CRDT_DIFF, MSG_SYNC_REQ,
};
use crate::verify::{verify_and_import_envelope, ModerationEvent, ModerationReason};

/// Application-layer protocol identifier for 1-to-1 P2P planet sessions.
pub const ALPN: &[u8] = b"planet-mvp/1";

/// Maximum accepted CRDT frame payload size (`MAX_DIFF_BYTES` + envelope overhead)
/// to guard against corrupt or oversized length prefixes.
const MAX_CRDT_FRAME_BYTES: usize = MAX_CRDT_ENVELOPE_FRAME_BYTES;

pub use crate::avatar::AvatarPacket;

/// Lifecycle and recovery status events emitted to callers/UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectStatus {
    Listening {
        ticket: String,
    },
    Connecting {
        attempt: u32,
        max_attempts: u32,
    },
    Connected {
        peer: EndpointId,
    },
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
        delay: Duration,
        reason: String,
    },
    Disconnected {
        peer: Option<EndpointId>,
        reason: String,
    },
    Moderation(ModerationEvent),
    Failed {
        reason: String,
    },
}

/// Configuration for backoff reconnect and session tick intervals.
#[derive(Debug, Clone)]
pub struct DirectConfig {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub max_reconnect_attempts: u32,
    pub datagram_interval: Duration,
    pub edit_interval: Duration,
    pub enable_edit_sim: bool,
}

impl Default for DirectConfig {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(8),
            max_reconnect_attempts: 6,
            datagram_interval: Duration::from_millis(50),
            edit_interval: Duration::from_secs(3),
            enable_edit_sim: true,
        }
    }
}

impl DirectConfig {
    /// Computes bounded exponential backoff delay for a 1-indexed retry attempt.
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(mult)
            .min(self.max_backoff)
    }
}

fn emit_status(tx: &Option<mpsc::UnboundedSender<DirectStatus>>, status: DirectStatus) {
    if let Some(tx) = tx {
        let _ = tx.send(status);
    }
}

/// Creates a default `LoroDoc` initialized with the planet `world` metadata.
pub fn new_host_doc() -> Result<Arc<LoroDoc>> {
    let doc = Arc::new(LoroDoc::new());
    let world = doc.get_map("world");
    world.insert("seed", 42_i64)?;
    world.insert("radius", 50.0_f64)?;
    doc.commit();
    Ok(doc)
}

/// Creates a default `AuthorizedWorldCrdt` initialized as the Host with planet `world` metadata.
pub fn new_host_world(host_secret: SecretKey) -> Result<Arc<Mutex<AuthorizedWorldCrdt>>> {
    Ok(Arc::new(Mutex::new(AuthorizedWorldCrdt::new_host(
        host_secret,
        42,
        50.0,
    )?)))
}

/// Hosts a 1-to-1 P2P planet using the default `presets::N0` iroh endpoint.
pub async fn run_host(
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
    config: DirectConfig,
) -> Result<()> {
    let host_secret = SecretKey::generate();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(host_secret.clone())
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;

    endpoint.online().await;
    let ticket = EndpointTicket::new(endpoint.addr());
    println!("Hosting planet! Share this ticket:\n\n{ticket}\n");
    emit_status(
        &status_tx,
        DirectStatus::Listening {
            ticket: ticket.to_string(),
        },
    );

    let world = new_host_world(host_secret)?;
    run_host_with_endpoint(endpoint, world, shutdown, status_tx, config).await
}

/// Runs the host accept loop on a pre-bound `Endpoint` and shared `AuthorizedWorldCrdt`.
///
/// Accepts reconnecting peers in a loop and exits cleanly when `endpoint.accept()` returns `None`
/// or `shutdown` is cancelled.
pub async fn run_host_with_endpoint(
    endpoint: Endpoint,
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
    config: DirectConfig,
) -> Result<()> {
    let edit_counter = Arc::new(AtomicU32::new(1));
    let mut active_sessions: JoinSet<()> = JoinSet::new();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                break;
            }
            Some(_) = active_sessions.join_next(), if !active_sessions.is_empty() => {}
            incoming_opt = endpoint.accept() => {
                let Some(incoming) = incoming_opt else {
                    // Endpoint closed cleanly; exit without panicking.
                    break;
                };

                let conn = match incoming.await {
                    Ok(conn) => conn,
                    Err(e) => {
                        let reason = format!("incoming connection handshake failed: {e}");
                        eprintln!("[HOST] {reason}");
                        emit_status(&status_tx, DirectStatus::Disconnected { peer: None, reason });
                        continue;
                    }
                };

                let peer = conn.remote_id();
                println!("Peer connected: {peer}");
                emit_status(&status_tx, DirectStatus::Connected { peer });

                let (send, recv) = match conn.accept_bi().await {
                    Ok(streams) => streams,
                    Err(e) => {
                        let reason = format!("failed to accept CRDT stream from {peer}: {e}");
                        eprintln!("[HOST] {reason}");
                        emit_status(&status_tx, DirectStatus::Disconnected { peer: Some(peer), reason });
                        continue;
                    }
                };

                let session_world = Arc::clone(&world);
                let session_shutdown = shutdown.child_token();
                let session_status = status_tx.clone();
                let session_cfg = config.clone();
                let session_counter = Arc::clone(&edit_counter);

                active_sessions.spawn(async move {
                    if let Err(e) = run_session_with_config(
                        "host",
                        conn,
                        session_world,
                        send,
                        recv,
                        session_shutdown,
                        session_status,
                        session_cfg,
                        session_counter,
                    )
                    .await
                    {
                        eprintln!("[HOST] session ended with peer {peer}: {e}");
                    }
                });
            }
        }
    }

    // Wait for all child sessions to finish cleanly after shutdown cancellation.
    while active_sessions.join_next().await.is_some() {}
    Ok(())
}

/// Joins a 1-to-1 P2P planet using a ticket string and bounded exponential backoff.
pub async fn run_join(
    ticket_str: &str,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
    config: DirectConfig,
) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str).context("invalid endpoint ticket")?;
    let host_id = ticket.endpoint_addr().id;
    let joiner_secret = SecretKey::generate();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(joiner_secret.clone())
        .bind()
        .await?;
    let world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_joiner(
        joiner_secret,
        host_id,
    )?));
    run_join_with_endpoint(endpoint, ticket, world, shutdown, status_tx, config).await
}

/// Joins a host using a pre-bound `Endpoint`, cached `EndpointTicket`, and persistent `AuthorizedWorldCrdt`.
///
/// Reuses the cached `EndpointTicket` across bounded exponential-backoff retries, emits status
/// callbacks on connect/disconnect/reconnect, and preserves local CRDT edits buffered in `world`
/// while disconnected so they merge cleanly after reconnect.
pub async fn run_join_with_endpoint(
    endpoint: Endpoint,
    ticket: EndpointTicket,
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
    config: DirectConfig,
) -> Result<()> {
    let edit_counter = Arc::new(AtomicU32::new(1));
    let mut attempt: u32 = 0;

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }

        attempt += 1;
        emit_status(
            &status_tx,
            DirectStatus::Connecting {
                attempt,
                max_attempts: config.max_reconnect_attempts,
            },
        );

        let connect_res = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = endpoint.connect(ticket.endpoint_addr().clone(), ALPN) => res,
        };

        let conn = match connect_res {
            Ok(conn) => conn,
            Err(e) => {
                let reason = format!("connect failed: {e}");
                emit_status(
                    &status_tx,
                    DirectStatus::Disconnected {
                        peer: None,
                        reason: reason.clone(),
                    },
                );
                if !wait_for_reconnect(attempt, &reason, &config, &shutdown, &status_tx).await? {
                    return Ok(());
                }
                continue;
            }
        };

        let peer = conn.remote_id();
        let bi_res = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = conn.open_bi() => res,
        };

        let (send, recv) = match bi_res {
            Ok(streams) => streams,
            Err(e) => {
                let reason = format!("open_bi failed: {e}");
                emit_status(
                    &status_tx,
                    DirectStatus::Disconnected {
                        peer: Some(peer),
                        reason: reason.clone(),
                    },
                );
                if !wait_for_reconnect(attempt, &reason, &config, &shutdown, &status_tx).await? {
                    return Ok(());
                }
                continue;
            }
        };

        println!("Connected to host: {peer}");
        emit_status(&status_tx, DirectStatus::Connected { peer });

        // Reset retry budget after establishing a connection.
        attempt = 0;

        let session_res = run_session_with_config(
            "joiner",
            conn,
            Arc::clone(&world),
            send,
            recv,
            shutdown.child_token(),
            status_tx.clone(),
            config.clone(),
            Arc::clone(&edit_counter),
        )
        .await;

        match session_res {
            Ok(()) if shutdown.is_cancelled() => return Ok(()),
            Ok(()) => {
                let reason = "session ended unexpectedly".to_string();
                attempt += 1;
                if !wait_for_reconnect(attempt, &reason, &config, &shutdown, &status_tx).await? {
                    return Ok(());
                }
            }
            Err(e) => {
                if shutdown.is_cancelled() {
                    return Ok(());
                }
                let reason = e.to_string();
                attempt += 1;
                if !wait_for_reconnect(attempt, &reason, &config, &shutdown, &status_tx).await? {
                    return Ok(());
                }
            }
        }
    }
}

/// Returns `Ok(true)` if the caller should retry, `Ok(false)` if shutdown was cancelled,
/// or `Err` if max reconnect attempts were exhausted.
async fn wait_for_reconnect(
    attempt: u32,
    reason: &str,
    config: &DirectConfig,
    shutdown: &CancellationToken,
    status_tx: &Option<mpsc::UnboundedSender<DirectStatus>>,
) -> Result<bool> {
    if attempt > config.max_reconnect_attempts {
        let msg = format!(
            "exceeded max reconnect attempts ({}): {reason}",
            config.max_reconnect_attempts
        );
        emit_status(
            status_tx,
            DirectStatus::Failed {
                reason: msg.clone(),
            },
        );
        return Err(anyhow!(msg));
    }

    let delay = config.backoff_for_attempt(attempt);
    emit_status(
        status_tx,
        DirectStatus::Reconnecting {
            attempt,
            max_attempts: config.max_reconnect_attempts,
            delay,
            reason: reason.to_string(),
        },
    );

    tokio::select! {
        _ = shutdown.cancelled() => Ok(false),
        _ = tokio::time::sleep(delay) => Ok(true),
    }
}

/// Runs a single coordinated 1-to-1 P2P session using default configuration.
pub async fn run_session(
    role: &'static str,
    conn: Connection,
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    send: SendStream,
    recv: RecvStream,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
) -> Result<()> {
    run_session_with_config(
        role,
        conn,
        world,
        send,
        recv,
        shutdown,
        status_tx,
        DirectConfig::default(),
        Arc::new(AtomicU32::new(1)),
    )
    .await
}

/// Runs a coordinated session across `crdt_writer`, `crdt_reader`, `edit_sim`, and
/// `run_datagram_loop` using a shared `CancellationToken`.
///
/// Every CRDT frame exchanged over the reliable stream is wrapped in a `SignedDiffEnvelope`
/// and validated via `verify_and_import_envelope` before calling `LoroDoc::import`.
///
/// Any transport error in any sibling task cancels the shared token, joins all sibling tasks
/// cleanly (preventing zombie tasks), emits `DirectStatus::Disconnected`, and propagates the error.
#[allow(clippy::too_many_arguments)]
pub async fn run_session_with_config(
    role: &'static str,
    conn: Connection,
    world: Arc<Mutex<AuthorizedWorldCrdt>>,
    mut send: SendStream,
    mut recv: RecvStream,
    shutdown: CancellationToken,
    status_tx: Option<mpsc::UnboundedSender<DirectStatus>>,
    config: DirectConfig,
    edit_counter: Arc<AtomicU32>,
) -> Result<()> {
    let peer = conn.remote_id();
    let session_token = shutdown.child_token();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (framed_tx, mut framed_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    let sub = {
        let guard = world.lock().unwrap();
        guard
            .doc
            .subscribe_local_update(Box::new(move |diff_bytes| {
                let _ = tx.send(diff_bytes.to_vec());
                true
            }))
    };

    // Exchange initial signed handshake:
    // - Host sends its signed AuthoritativeSnapshot.
    // - Joiner sends MSG_SYNC_REQ (waking host accept_bi) plus any authorized offline-buffered
    //   local updates signed with its CapabilityToken.
    let initial_frames: Vec<Vec<u8>> = {
        let guard = world.lock().unwrap();
        if guard.is_host() {
            let snap_env = guard
                .export_authoritative_snapshot()
                .map_err(|e| anyhow!("failed to export initial authoritative snapshot: {e}"))?;
            let framed = snap_env
                .encode_framed()
                .map_err(|e| anyhow!("failed to encode initial snapshot envelope: {e}"))?;
            vec![framed]
        } else {
            let mut frames = vec![vec![MSG_SYNC_REQ]];
            if guard.local_role().can_write() {
                if let Ok(Some(local_delta)) = guard.export_local_updates() {
                    if let Ok(env) = guard.sign_incremental_diff(local_delta, current_unix_secs()) {
                        if let Ok(framed) = env.encode_framed() {
                            frames.push(framed);
                        }
                    }
                }
            }
            frames
        }
    };

    for frame in initial_frames {
        if let Err(e) = write_crdt_frame(&mut send, &frame).await {
            drop(sub);
            let reason = format!("initial handshake frame send failed: {e}");
            emit_status(
                &status_tx,
                DirectStatus::Disconnected {
                    peer: Some(peer),
                    reason: reason.clone(),
                },
            );
            return Err(anyhow!(reason));
        }
    }

    let writer_world = Arc::clone(&world);
    let writer_token = session_token.clone();
    let crdt_writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_token.cancelled() => return Ok(()),
                maybe_framed = framed_rx.recv() => {
                    let Some(frame) = maybe_framed else {
                        return Ok(());
                    };
                    if let Err(e) = write_crdt_frame(&mut send, &frame).await {
                        writer_token.cancel();
                        return Err(anyhow!("CRDT framed write failed: {e}"));
                    }
                    println!("[CRDT SEND] {} bytes (framed)", frame.len());
                }
                maybe_diff = rx.recv() => {
                    let Some(diff) = maybe_diff else {
                        return Ok(());
                    };
                    let framed = {
                        let guard = writer_world.lock().unwrap();
                        match guard.sign_incremental_diff(diff, current_unix_secs()) {
                            Ok(env) => match env.encode_framed() {
                                Ok(bytes) => bytes,
                                Err(e) => {
                                    eprintln!("[CRDT ERR] failed to encode signed diff envelope: {e}");
                                    continue;
                                }
                            },
                            Err(e) => {
                                eprintln!("[EDIT BLOCKED] {e}");
                                continue;
                            }
                        }
                    };
                    if let Err(e) = write_crdt_frame(&mut send, &framed).await {
                        writer_token.cancel();
                        return Err(anyhow!("CRDT stream write failed: {e}"));
                    }
                    println!("[CRDT SEND] {} bytes", framed.len());
                }
            }
        }
    });

    let recv_world = Arc::clone(&world);
    let reader_token = session_token.clone();
    let reader_status = status_tx.clone();
    let reader_framed_tx = framed_tx.clone();
    let crdt_reader = tokio::spawn(async move {
        loop {
            let len = tokio::select! {
                _ = reader_token.cancelled() => return Ok(()),
                res = recv.read_u32() => match res {
                    Ok(len) => len as usize,
                    Err(e) => {
                        reader_token.cancel();
                        return Err(anyhow!("CRDT stream read length failed: {e}"));
                    }
                }
            };

            if len == 0 || len > MAX_CRDT_FRAME_BYTES {
                let mod_event = ModerationEvent {
                    author_id: peer,
                    acl_epoch: 0,
                    kind: DiffKind::IncrementalDiff,
                    reason: ModerationReason::PayloadTooLarge {
                        size: len,
                        max: MAX_CRDT_FRAME_BYTES,
                    },
                };
                eprintln!("{mod_event}");
                emit_status(&reader_status, DirectStatus::Moderation(mod_event));
                reader_token.cancel();
                return Err(anyhow!(
                    "CRDT frame length {len} invalid or exceeds maximum {MAX_CRDT_FRAME_BYTES}"
                ));
            }

            let mut buf = vec![0u8; len];
            tokio::select! {
                _ = reader_token.cancelled() => return Ok(()),
                res = recv.read_exact(&mut buf) => {
                    if let Err(e) = res {
                        reader_token.cancel();
                        return Err(anyhow!("CRDT stream read payload failed: {e}"));
                    }
                }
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
                                let props_val = {
                                    let guard = recv_world.lock().unwrap();
                                    guard.doc.get_map("props").get_deep_value()
                                };
                                println!(
                                    "[CRDT RECV] verified & applied {outcome:?} -> scene props: {props_val:?}"
                                );
                            }
                            Err(mod_event) => {
                                eprintln!("{mod_event}");
                                emit_status(&reader_status, DirectStatus::Moderation(mod_event));
                            }
                        }
                    }
                    Err(_) => {
                        let mod_event = ModerationEvent {
                            author_id: peer,
                            acl_epoch: 0,
                            kind: DiffKind::IncrementalDiff,
                            reason: ModerationReason::InvalidEnvelopeSignature,
                        };
                        eprintln!(
                            "[MODERATION] dropped unsigned or malformed MSG_CRDT_DIFF ({} bytes) before LoroDoc::import",
                            payload.len()
                        );
                        emit_status(&reader_status, DirectStatus::Moderation(mod_event));
                    }
                },
                MSG_CAPABILITY_GRANT => {
                    if let Ok(token) = CapabilityToken::decode(payload) {
                        let mut guard = recv_world.lock().unwrap();
                        if token.grantee_id == guard.local_id() {
                            if let Err(e) =
                                guard.install_capability_token(token, current_unix_secs())
                            {
                                eprintln!("[MODERATION] rejected capability grant: {e}");
                            }
                        }
                    }
                }
                MSG_SYNC_REQ => {
                    let snap_framed = {
                        let guard = recv_world.lock().unwrap();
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
                        let _ = reader_framed_tx.send(framed);
                    }
                }
                _ => {
                    let mod_event = ModerationEvent {
                        author_id: peer,
                        acl_epoch: 0,
                        kind: DiffKind::IncrementalDiff,
                        reason: ModerationReason::InvalidEnvelopeSignature,
                    };
                    eprintln!(
                        "[MODERATION] dropped unknown or unauthenticated CRDT frame (tag=0x{tag:02x}, {len} bytes) before LoroDoc::import"
                    );
                    emit_status(&reader_status, DirectStatus::Moderation(mod_event));
                }
            }
        }
    });

    let edit_world = Arc::clone(&world);
    let edit_token = session_token.clone();
    let edit_interval = config.edit_interval;
    let enable_edit_sim = config.enable_edit_sim;
    let edit_sim = tokio::spawn(async move {
        if !enable_edit_sim {
            edit_token.cancelled().await;
            return Ok(());
        }
        let mut interval = tokio::time::interval(edit_interval);
        // Consume the immediate first tick so we don't spam on rapid reconnects.
        interval.tick().await;
        loop {
            tokio::select! {
                _ = edit_token.cancelled() => return Ok(()),
                _ = interval.tick() => {
                    let guard = edit_world.lock().unwrap();
                    if guard.local_role().can_write() {
                        let count = edit_counter.fetch_add(1, Ordering::Relaxed);
                        let props = guard.doc.get_map("props");
                        let key = format!("{role}_prop_{count}");
                        let _ = props.insert(&key, count as i64);
                        guard.doc.commit();
                    }
                }
            }
        }
    });

    let datagram_token = session_token.clone();
    let datagram_interval = config.datagram_interval;
    let datagram_task = tokio::spawn(async move {
        let res = run_datagram_loop(conn, datagram_token.clone(), datagram_interval).await;
        if res.is_err() {
            datagram_token.cancel();
        }
        res
    });

    // Wait until any sibling task finishes (or shutdown cancels the session), then cancel all siblings.
    let mut writer_handle = Some(crdt_writer);
    let mut reader_handle = Some(crdt_reader);
    let mut edit_handle = Some(edit_sim);
    let mut datagram_handle = Some(datagram_task);

    let first_result: Result<()> = tokio::select! {
        res = writer_handle.as_mut().unwrap() => {
            writer_handle = None;
            flatten_join("crdt_writer", res)
        }
        res = reader_handle.as_mut().unwrap() => {
            reader_handle = None;
            flatten_join("crdt_reader", res)
        }
        res = edit_handle.as_mut().unwrap() => {
            edit_handle = None;
            flatten_join("edit_sim", res)
        }
        res = datagram_handle.as_mut().unwrap() => {
            datagram_handle = None;
            flatten_join("datagram_loop", res)
        }
        _ = session_token.cancelled() => Ok(()),
    };

    // Cancel all remaining sibling tasks and await their clean exit.
    session_token.cancel();
    drop(sub);

    let mut final_err = first_result.err();
    for (name, handle_opt) in [
        ("crdt_writer", writer_handle),
        ("crdt_reader", reader_handle),
        ("edit_sim", edit_handle),
        ("datagram_loop", datagram_handle),
    ] {
        if let Some(handle) = handle_opt {
            if let Err(e) = flatten_join(name, handle.await) {
                if final_err.is_none() {
                    final_err = Some(e);
                }
            }
        }
    }

    if let Some(err) = final_err {
        emit_status(
            &status_tx,
            DirectStatus::Disconnected {
                peer: Some(peer),
                reason: err.to_string(),
            },
        );
        return Err(err);
    }

    if shutdown.is_cancelled() {
        Ok(())
    } else {
        let reason = "peer session closed".to_string();
        emit_status(
            &status_tx,
            DirectStatus::Disconnected {
                peer: Some(peer),
                reason: reason.clone(),
            },
        );
        Err(anyhow!(reason))
    }
}

async fn write_crdt_frame(send: &mut SendStream, payload: &[u8]) -> Result<()> {
    send.write_u32(payload.len() as u32).await?;
    send.write_all(payload).await?;
    Ok(())
}

fn flatten_join(
    name: &str,
    res: std::result::Result<Result<()>, tokio::task::JoinError>,
) -> Result<()> {
    match res {
        Ok(inner) => inner,
        Err(e) => Err(anyhow!("task {name} panicked or was cancelled: {e}")),
    }
}

/// Runs the ephemeral avatar datagram send and receive loops with clean cancellation and
/// transport error propagation.
pub async fn run_datagram_loop(
    conn: Connection,
    cancel: CancellationToken,
    datagram_interval: Duration,
) -> Result<()> {
    let recv_conn = conn.clone();
    let recv_cancel = cancel.clone();

    let recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        loop {
            tokio::select! {
                _ = recv_cancel.cancelled() => return Ok(()),
                res = recv_conn.read_datagram() => match res {
                    Ok(bytes) => {
                        if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
                            if pkt.tick > last_tick {
                                last_tick = pkt.tick;
                                if pkt.tick % 20 == 0 {
                                    println!("[AVATAR tick={}] pos={:?}", pkt.tick, pkt.pos);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        recv_cancel.cancel();
                        return Err(anyhow!("datagram receive failed: {e}"));
                    }
                }
            }
        }
    });

    let mut tick = 1_u32;
    let mut interval = tokio::time::interval(datagram_interval);
    let send_result: Result<()> = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            reason = conn.closed() => {
                cancel.cancel();
                break Err(anyhow!("connection closed: {reason}"));
            }
            _ = interval.tick() => {
                let angle = tick as f32 * 0.05;
                let pkt = AvatarPacket {
                    pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick,
                };

                if let Err(e) = conn.send_datagram(Bytes::copy_from_slice(&pkt.to_bytes())) {
                    cancel.cancel();
                    break Err(anyhow!("datagram send failed: {e}"));
                }
                tick = tick.wrapping_add(1);
            }
        }
    };

    cancel.cancel();
    let recv_result = flatten_join("datagram_recv", recv_task.await);
    send_result.and(recv_result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_roundtrip_32_bytes() {
        let pkt = AvatarPacket {
            pos: [1.5, -2.25, 50.0],
            rot: [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            tick: 42,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32-byte packet");
        assert_eq!(decoded, pkt);
        assert!(AvatarPacket::from_bytes(&bytes[..31]).is_none());
    }

    #[test]
    fn backoff_is_exponential_and_bounded() {
        let cfg = DirectConfig {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(500),
            ..Default::default()
        };
        assert_eq!(cfg.backoff_for_attempt(1), Duration::from_millis(100));
        assert_eq!(cfg.backoff_for_attempt(2), Duration::from_millis(200));
        assert_eq!(cfg.backoff_for_attempt(3), Duration::from_millis(400));
        assert_eq!(cfg.backoff_for_attempt(4), Duration::from_millis(500));
        assert_eq!(cfg.backoff_for_attempt(10), Duration::from_millis(500));
    }
}
