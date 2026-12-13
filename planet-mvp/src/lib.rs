use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use loro::{ExportMode, LoroDoc, VersionVector};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub mod authorized;
pub use authorized::{
    run_datagram_loop as run_authorized_datagram_loop, run_session as run_authorized_session,
    SessionCommand, SessionEvent,
};

pub const ALPN: &[u8] = b"planet-mvp/1";

/// Maximum allowed CRDT frame payload size (4 MiB) enforced before allocation.
pub const MAX_CRDT_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default capacity for the bounded outbound CRDT update channel.
pub const DEFAULT_CRDT_CHANNEL_CAPACITY: usize = 64;

/// CRDT stream frame tags.
pub const CRDT_FRAME_VV_REQ: u8 = 0x01;
pub const CRDT_FRAME_VV_RESP: u8 = 0x02;
pub const CRDT_FRAME_UPDATE: u8 = 0x03;

/// Error returned when a framed message violates framing limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    TooLarge { len: usize, max: usize },
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooLarge { len, max } => {
                write!(f, "CRDT frame length {len} exceeds cap of {max} bytes")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// 32-byte little-endian ephemeral avatar packet: `[pos: 12B][rot: 16B][tick: 4B]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    pub fn to_bytes(&self) -> [u8; 32] {
        let mut buf = [0u8; 32];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != 32 {
            return None;
        }
        let f = |offset: usize| f32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(buf[28..32].try_into().unwrap());
        Some(Self {
            pos: [f(0), f(4), f(8)],
            rot: [f(12), f(16), f(20), f(24)],
            tick,
        })
    }
}

/// Configuration for a `planet-mvp` peer session.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub max_crdt_frame_bytes: usize,
    pub crdt_channel_capacity: usize,
    pub datagram_interval: Duration,
    pub enable_edit_sim: bool,
    pub edit_sim_interval: Duration,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_crdt_frame_bytes: MAX_CRDT_FRAME_BYTES,
            crdt_channel_capacity: DEFAULT_CRDT_CHANNEL_CAPACITY,
            datagram_interval: Duration::from_millis(50),
            enable_edit_sim: true,
            edit_sim_interval: Duration::from_secs(3),
        }
    }
}

/// Backoff configuration for `run_join` reconnect loops.
#[derive(Debug, Clone)]
pub struct ReconnectConfig {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub max_attempts: Option<usize>,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(5),
            max_attempts: None,
        }
    }
}

/// Observable counters for session behavior and error handling.
#[derive(Debug, Default)]
pub struct SessionMetrics {
    pub frames_sent: AtomicU64,
    pub frames_received: AtomicU64,
    pub oversized_frames_rejected: AtomicU64,
    pub import_errors: AtomicU64,
    pub backpressure_drops: AtomicU64,
    pub resyncs_triggered: AtomicU64,
    pub resyncs_completed: AtomicU64,
    pub datagrams_sent: AtomicU64,
    pub datagrams_received: AtomicU64,
    pub datagram_send_errors: AtomicU64,
    pub reconnect_count: AtomicU64,
    pub sessions_accepted: AtomicU64,
}

/// Writes a length-prefixed frame, enforcing `max_bytes` before writing.
pub async fn write_framed<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
) -> Result<()> {
    if payload.len() > max_bytes {
        return Err(FrameError::TooLarge {
            len: payload.len(),
            max: max_bytes,
        }
        .into());
    }
    let len = u32::try_from(payload.len()).context("frame length exceeds u32::MAX")?;
    writer.write_u32(len).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a length-prefixed frame, rejecting any frame larger than `max_bytes`
/// *before* allocating a buffer. Returns `Ok(None)` on clean EOF.
pub async fn read_framed<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(FrameError::TooLarge {
            len,
            max: max_bytes,
        }
        .into());
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

fn encode_tagged_frame(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(1 + payload.len());
    framed.push(tag);
    framed.extend_from_slice(payload);
    framed
}

/// Initializes a host `LoroDoc` with the default planet seed and radius.
pub fn init_host_doc() -> Result<Arc<LoroDoc>> {
    let doc = Arc::new(LoroDoc::new());
    let world = doc.get_map("world");
    world.insert("seed", 42_i64)?;
    world.insert("radius", 50.0_f64)?;
    doc.commit();
    Ok(doc)
}

/// Runs the host accept loop, spawning an independent session task for each
/// incoming peer without panicking when the endpoint closes.
pub async fn run_host_with_shutdown(
    endpoint: Endpoint,
    doc: Arc<LoroDoc>,
    config: SessionConfig,
    metrics: Arc<SessionMetrics>,
    shutdown: CancellationToken,
) -> Result<()> {
    let mut sessions = JoinSet::new();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                break;
            }
            maybe_incoming = endpoint.accept() => {
                let Some(incoming) = maybe_incoming else {
                    break;
                };
                let peer_doc = Arc::clone(&doc);
                let peer_cfg = config.clone();
                let peer_metrics = Arc::clone(&metrics);
                let peer_shutdown = shutdown.child_token();

                sessions.spawn(async move {
                    let conn = match incoming.await {
                        Ok(c) => c,
                        Err(e) => {
                            eprintln!("[HOST] failed to accept connection: {e}");
                            return;
                        }
                    };
                    let remote = conn.remote_id();
                    peer_metrics.sessions_accepted.fetch_add(1, Ordering::Relaxed);
                    println!("[HOST] peer connected: {remote}");

                    let (send, recv) = match conn.accept_bi().await {
                        Ok(streams) => streams,
                        Err(e) => {
                            eprintln!("[HOST] failed to accept CRDT stream from {remote}: {e}");
                            return;
                        }
                    };

                    if let Err(e) = run_session(
                        "host",
                        conn,
                        peer_doc,
                        send,
                        recv,
                        peer_cfg,
                        peer_metrics,
                        peer_shutdown,
                    )
                    .await
                    {
                        eprintln!("[HOST] session with {remote} ended: {e}");
                    } else {
                        println!("[HOST] session with {remote} closed cleanly");
                    }
                });
            }
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
        }
    }

    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    Ok(())
}

/// Connects to a host and reconnects with exponential backoff and version-vector
/// delta sync whenever the connection drops.
pub async fn run_join_with_config(
    endpoint: Endpoint,
    host_addr: EndpointAddr,
    doc: Arc<LoroDoc>,
    session_config: SessionConfig,
    reconnect_config: ReconnectConfig,
    metrics: Arc<SessionMetrics>,
    shutdown: CancellationToken,
) -> Result<()> {
    let mut backoff = reconnect_config.initial_backoff;
    let mut attempts = 0usize;

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        if let Some(max) = reconnect_config.max_attempts {
            if attempts >= max {
                return Err(anyhow!("reached max reconnect attempts ({max})"));
            }
        }
        attempts += 1;

        let connect_res = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = endpoint.connect(host_addr.clone(), ALPN) => res,
        };

        match connect_res {
            Ok(conn) => {
                println!("[JOINER] connected to host: {}", conn.remote_id());
                backoff = reconnect_config.initial_backoff;

                match conn.open_bi().await {
                    Ok((send, recv)) => {
                        let session_res = run_session(
                            "joiner",
                            conn,
                            Arc::clone(&doc),
                            send,
                            recv,
                            session_config.clone(),
                            Arc::clone(&metrics),
                            shutdown.child_token(),
                        )
                        .await;
                        if shutdown.is_cancelled() {
                            return Ok(());
                        }
                        if let Err(e) = session_res {
                            eprintln!("[JOINER] session disconnected: {e}");
                        }
                    }
                    Err(e) => {
                        eprintln!("[JOINER] failed to open CRDT stream: {e}");
                    }
                }
            }
            Err(e) => {
                eprintln!("[JOINER] connect failed: {e}");
            }
        }

        if shutdown.is_cancelled() {
            return Ok(());
        }

        metrics.reconnect_count.fetch_add(1, Ordering::Relaxed);
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(reconnect_config.max_backoff);
    }
}

/// Runs a single peer session: bounded CRDT stream with frame caps + version-vector
/// delta sync + backpressure resync, alongside the ephemeral avatar datagram loop.
#[allow(clippy::too_many_arguments)]
pub async fn run_session(
    role: &'static str,
    conn: Connection,
    doc: Arc<LoroDoc>,
    mut send: SendStream,
    mut recv: RecvStream,
    config: SessionConfig,
    metrics: Arc<SessionMetrics>,
    shutdown: CancellationToken,
) -> Result<()> {
    let (diff_tx, mut diff_rx) = mpsc::channel::<Vec<u8>>(config.crdt_channel_capacity.max(1));
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Vec<u8>>(64);
    let needs_resync = Arc::new(AtomicBool::new(false));
    let resync_notify = Arc::new(Notify::new());

    let sub_needs_resync = Arc::clone(&needs_resync);
    let sub_notify = Arc::clone(&resync_notify);
    let sub_metrics = Arc::clone(&metrics);
    let _sub = doc.subscribe_local_update(Box::new(move |diff_bytes| {
        match diff_tx.try_send(diff_bytes.to_vec()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                sub_metrics
                    .backpressure_drops
                    .fetch_add(1, Ordering::Relaxed);
                if !sub_needs_resync.swap(true, Ordering::AcqRel) {
                    sub_metrics
                        .resyncs_triggered
                        .fetch_add(1, Ordering::Relaxed);
                }
                sub_notify.notify_one();
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }));

    // Exchange version vectors on connect/reconnect so only missing deltas are sent.
    let initial_vv = doc.oplog_vv().encode();
    let initial_frame = encode_tagged_frame(CRDT_FRAME_VV_RESP, &initial_vv);
    write_framed(&mut send, &initial_frame, config.max_crdt_frame_bytes).await?;
    metrics.frames_sent.fetch_add(1, Ordering::Relaxed);

    let max_frame_bytes = config.max_crdt_frame_bytes;
    let writer_metrics = Arc::clone(&metrics);
    let writer_needs_resync = Arc::clone(&needs_resync);
    let writer_notify = Arc::clone(&resync_notify);
    let crdt_writer = tokio::spawn(async move {
        loop {
            if writer_needs_resync.swap(false, Ordering::AcqRel) {
                let req = encode_tagged_frame(CRDT_FRAME_VV_REQ, &[]);
                if let Err(e) = write_framed(&mut send, &req, max_frame_bytes).await {
                    eprintln!("[CRDT SEND] failed to send VV_REQ: {e}");
                    break;
                }
                writer_metrics.frames_sent.fetch_add(1, Ordering::Relaxed);
                continue;
            }

            tokio::select! {
                biased;
                maybe_ctrl = ctrl_rx.recv() => {
                    let Some(frame) = maybe_ctrl else { break; };
                    if let Err(e) = write_framed(&mut send, &frame, max_frame_bytes).await {
                        eprintln!("[CRDT SEND] failed to send control frame: {e}");
                        break;
                    }
                    writer_metrics.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
                _ = writer_notify.notified() => {
                    // Handled at top of loop.
                }
                maybe_diff = diff_rx.recv() => {
                    let Some(diff) = maybe_diff else { break; };
                    let frame = encode_tagged_frame(CRDT_FRAME_UPDATE, &diff);
                    if frame.len() > max_frame_bytes {
                        // Oversized single diff; request peer VV for reconciliation/logging.
                        writer_metrics.oversized_frames_rejected.fetch_add(1, Ordering::Relaxed);
                        eprintln!("[CRDT SEND] skipping outbound diff exceeding cap ({}B)", frame.len());
                        continue;
                    }
                    if let Err(e) = write_framed(&mut send, &frame, max_frame_bytes).await {
                        eprintln!("[CRDT SEND] failed to send update frame: {e}");
                        break;
                    }
                    writer_metrics.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let _ = send.finish();
    });

    let recv_doc = Arc::clone(&doc);
    let reader_metrics = Arc::clone(&metrics);
    let reader_ctrl_tx = ctrl_tx.clone();
    let crdt_reader = tokio::spawn(async move {
        loop {
            match read_framed(&mut recv, max_frame_bytes).await {
                Ok(None) => break,
                Ok(Some(frame)) => {
                    reader_metrics
                        .frames_received
                        .fetch_add(1, Ordering::Relaxed);
                    let Some((&tag, payload)) = frame.split_first() else {
                        reader_metrics.import_errors.fetch_add(1, Ordering::Relaxed);
                        eprintln!("[CRDT ERR] empty frame; closing stream");
                        let _ = recv.stop(2u32.into());
                        break;
                    };

                    match tag {
                        CRDT_FRAME_VV_REQ => {
                            let vv_bytes = recv_doc.oplog_vv().encode();
                            let resp = encode_tagged_frame(CRDT_FRAME_VV_RESP, &vv_bytes);
                            if reader_ctrl_tx.send(resp).await.is_err() {
                                break;
                            }
                        }
                        CRDT_FRAME_VV_RESP => {
                            let peer_vv = match VersionVector::decode(payload) {
                                Ok(vv) => vv,
                                Err(e) => {
                                    reader_metrics.import_errors.fetch_add(1, Ordering::Relaxed);
                                    eprintln!(
                                        "[CRDT ERR] malformed VersionVector: {e}; closing stream"
                                    );
                                    let _ = recv.stop(2u32.into());
                                    break;
                                }
                            };
                            match recv_doc.export(ExportMode::updates(&peer_vv)) {
                                Ok(delta) => {
                                    if !delta.is_empty() {
                                        let update_frame =
                                            encode_tagged_frame(CRDT_FRAME_UPDATE, &delta);
                                        if reader_ctrl_tx.send(update_frame).await.is_err() {
                                            break;
                                        }
                                    }
                                    reader_metrics
                                        .resyncs_completed
                                        .fetch_add(1, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    reader_metrics.import_errors.fetch_add(1, Ordering::Relaxed);
                                    eprintln!("[CRDT ERR] failed to export updates: {e}");
                                }
                            }
                        }
                        CRDT_FRAME_UPDATE => {
                            if payload.is_empty() {
                                continue;
                            }
                            if let Err(e) = recv_doc.import(payload) {
                                reader_metrics.import_errors.fetch_add(1, Ordering::Relaxed);
                                eprintln!("[CRDT ERR] failed to import diff: {e}; closing stream");
                                let _ = recv.stop(2u32.into());
                                break;
                            }
                        }
                        other => {
                            reader_metrics.import_errors.fetch_add(1, Ordering::Relaxed);
                            eprintln!("[CRDT ERR] unknown frame tag 0x{other:02x}; closing stream");
                            let _ = recv.stop(2u32.into());
                            break;
                        }
                    }
                }
                Err(e) => {
                    if e.downcast_ref::<FrameError>().is_some() {
                        reader_metrics
                            .oversized_frames_rejected
                            .fetch_add(1, Ordering::Relaxed);
                        eprintln!("[CRDT ERR] {e}; closing stream");
                        let _ = recv.stop(1u32.into());
                    } else {
                        eprintln!("[CRDT ERR] stream read failed: {e}");
                    }
                    break;
                }
            }
        }
    });

    let edit_sim = if config.enable_edit_sim {
        let edit_doc = Arc::clone(&doc);
        let edit_interval = config.edit_sim_interval;
        Some(tokio::spawn(async move {
            let mut count = 1_u32;
            let mut interval = tokio::time::interval(edit_interval);
            loop {
                interval.tick().await;
                let props = edit_doc.get_map("props");
                let key = format!("{role}_prop_{count}");
                let _ = props.insert(&key, count as i64);
                edit_doc.commit();
                count += 1;
            }
        }))
    } else {
        None
    };

    let res = run_datagram_loop(conn, config.datagram_interval, metrics, shutdown).await;

    crdt_writer.abort();
    crdt_reader.abort();
    if let Some(sim) = edit_sim {
        sim.abort();
    }
    res
}

/// Runs the ephemeral avatar datagram loop, exiting cleanly on `send_datagram`
/// failure, `conn.closed()`, or shutdown so callers can reconnect.
pub async fn run_datagram_loop(
    conn: Connection,
    datagram_interval: Duration,
    metrics: Arc<SessionMetrics>,
    shutdown: CancellationToken,
) -> Result<()> {
    let recv_conn = conn.clone();
    let recv_metrics = Arc::clone(&metrics);
    let mut recv_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        while let Ok(bytes) = recv_conn.read_datagram().await {
            if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
                recv_metrics
                    .datagrams_received
                    .fetch_add(1, Ordering::Relaxed);
                if pkt.tick > last_tick {
                    last_tick = pkt.tick;
                }
            }
        }
    });

    let mut tick = 1_u32;
    let mut interval = tokio::time::interval(datagram_interval);
    let result = loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                break Ok(());
            }
            reason = conn.closed() => {
                break Err(anyhow!("connection closed: {reason}"));
            }
            _ = &mut recv_task => {
                break Err(anyhow!("datagram receive loop terminated"));
            }
            _ = interval.tick() => {
                let angle = tick as f32 * 0.05;
                let pkt = AvatarPacket {
                    pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    tick,
                };

                if let Err(e) = conn.send_datagram(Bytes::copy_from_slice(&pkt.to_bytes())) {
                    metrics.datagram_send_errors.fetch_add(1, Ordering::Relaxed);
                    break Err(anyhow!("send_datagram failed: {e}"));
                }
                metrics.datagrams_sent.fetch_add(1, Ordering::Relaxed);
                tick = tick.wrapping_add(1);
            }
        }
    };

    recv_task.abort();
    result
}
