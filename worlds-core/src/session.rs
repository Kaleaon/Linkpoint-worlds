use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use loro::LoroDoc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, Mutex};

use crate::authority::{DiffVerifier, HostAuthority};
use crate::protocol::{
    AvatarFrame, AvatarPacket, IntentResult, ObjectReturnNotice, SignedIntentEnvelope,
    MSG_AVATAR_POS, MSG_BUILD_INTENT, MSG_CRDT_DIFF, MSG_INTENT_RESULT, MSG_RETURN_NOTICE,
    MSG_SYNC_REQ,
};

/// Statistics collected by `run_session` and `run_planet_swarm` for observability and testing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionStats {
    pub verified_diffs_imported: usize,
    pub forged_diffs_dropped: usize,
    pub intents_accepted: usize,
    pub intents_rejected: usize,
    pub return_notices_verified: usize,
    pub avatar_frames_received: usize,
}

/// Role configuration for `run_session` and `run_planet_swarm`.
pub enum PeerRole {
    Host {
        authority: Arc<Mutex<HostAuthority>>,
    },
    Guest {
        expected_host_did: String,
    },
}

/// Ephemeral datagram channel for 20–30 Hz `AvatarPacket` traffic in 1-to-1 sessions,
/// kept completely outside `WorldCrdt` and intent signing.
pub struct DatagramChannel {
    pub tx: mpsc::UnboundedSender<Bytes>,
    pub rx: mpsc::UnboundedReceiver<Bytes>,
}

impl DatagramChannel {
    /// Creates a connected pair of in-memory unreliable datagram channels for 1-to-1 sessions.
    pub fn pair() -> (Self, Self) {
        let (a_tx, b_rx) = mpsc::unbounded_channel();
        let (b_tx, a_rx) = mpsc::unbounded_channel();
        (Self { tx: a_tx, rx: a_rx }, Self { tx: b_tx, rx: b_rx })
    }
}

/// Writes a length-prefixed framed message to a reliable stream.
pub async fn write_frame<W: AsyncWrite + Unpin>(
    send: &mut W,
    framed: &[u8],
) -> std::io::Result<()> {
    send.write_u32(framed.len() as u32).await?;
    send.write_all(framed).await?;
    send.flush().await
}

/// Reads a length-prefixed framed message from a reliable stream.
pub async fn read_frame<R: AsyncRead + Unpin>(recv: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let len = match recv.read_u32().await {
        Ok(l) => l as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

/// Hardened 1-to-1 P2P session (`run_session`):
/// - Reliable stream carries framed messages (`MSG_CRDT_DIFF`, `MSG_BUILD_INTENT`, `MSG_INTENT_RESULT`, `MSG_SYNC_REQ`, `MSG_RETURN_NOTICE`).
/// - Every peer verifies the host (or delegated SFU) signature on `MSG_CRDT_DIFF` BEFORE calling `recv_doc.import`.
/// - Non-host peers send signed `MSG_BUILD_INTENT` envelopes instead of raw diffs.
/// - Ephemeral `AvatarPacket` datagrams flow over `datagrams` completely outside `WorldCrdt` and intent signing.
#[allow(clippy::too_many_arguments)]
pub async fn run_session<W, R>(
    role: PeerRole,
    recv_doc: Arc<LoroDoc>,
    mut send: W,
    mut recv: R,
    mut outbound_frames: mpsc::UnboundedReceiver<Vec<u8>>,
    mut datagrams: DatagramChannel,
    mut outbound_avatars: mpsc::UnboundedReceiver<AvatarPacket>,
    mut shutdown_rx: mpsc::Receiver<()>,
    intent_results_tx: Option<mpsc::UnboundedSender<IntentResult>>,
    return_notices_tx: Option<mpsc::UnboundedSender<ObjectReturnNotice>>,
    now_ms_fn: Arc<dyn Fn() -> u64 + Send + Sync>,
) -> SessionStats
where
    W: AsyncWrite + Unpin + Send + 'static,
    R: AsyncRead + Unpin + Send + 'static,
{
    let stats = Arc::new(Mutex::new(SessionStats::default()));
    let (internal_out_tx, mut internal_out_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    // If host, send initial host-signed snapshot immediately.
    if let PeerRole::Host { authority } = &role {
        if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
            if let Ok(framed) = snap.to_framed_bytes() {
                let _ = internal_out_tx.send(framed);
            }
        }
    }

    // Writer task for reliable CRDT/intent stream.
    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(frame) = internal_out_rx.recv() => {
                    if write_frame(&mut send, &frame).await.is_err() {
                        break;
                    }
                }
                Some(frame) = outbound_frames.recv() => {
                    if write_frame(&mut send, &frame).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    // Ephemeral avatar datagram loop (completely outside WorldCrdt and intent signing).
    let avatar_stats = Arc::clone(&stats);
    let avatar_task = tokio::spawn(async move {
        let mut last_tick = 0_u32;
        loop {
            tokio::select! {
                Some(pkt) = outbound_avatars.recv() => {
                    let _ = datagrams.tx.send(Bytes::copy_from_slice(&pkt.to_bytes()));
                }
                Some(bytes) = datagrams.rx.recv() => {
                    if let Some(pkt) = AvatarPacket::from_bytes(&bytes) {
                        if pkt.tick > last_tick {
                            last_tick = pkt.tick;
                            avatar_stats.lock().await.avatar_frames_received += 1;
                        }
                    }
                }
                else => break,
            }
        }
    });

    // Reader loop for reliable stream with mandatory host-signature verification before `recv_doc.import`.
    loop {
        let frame = tokio::select! {
            _ = shutdown_rx.recv() => break,
            res = read_frame(&mut recv) => match res {
                Ok(Some(f)) => f,
                _ => break,
            }
        };
        let Some((&tag, payload)) = frame.split_first() else {
            continue;
        };

        match tag {
            MSG_CRDT_DIFF => match &role {
                PeerRole::Guest { expected_host_did } => {
                    let now_ms = now_ms_fn();
                    match DiffVerifier::verify_and_import(
                        &recv_doc,
                        payload,
                        expected_host_did,
                        now_ms,
                    ) {
                        Ok(_) => {
                            stats.lock().await.verified_diffs_imported += 1;
                        }
                        Err(_) => {
                            // Drop forged, unsigned, or non-host CRDT diffs without mutating WorldCrdt.
                            stats.lock().await.forged_diffs_dropped += 1;
                        }
                    }
                }
                PeerRole::Host { .. } => {
                    // Host is authoritative and NEVER imports raw/unsolicited MSG_CRDT_DIFF from guests.
                    stats.lock().await.forged_diffs_dropped += 1;
                }
            },
            MSG_BUILD_INTENT => {
                if let PeerRole::Host { authority } = &role {
                    if let Ok(intent_env) = SignedIntentEnvelope::from_payload(payload) {
                        let (result, maybe_diff) =
                            authority.lock().await.process_intent(&intent_env);
                        match &result {
                            IntentResult::Accepted { .. } => {
                                stats.lock().await.intents_accepted += 1;
                            }
                            IntentResult::Rejected { .. } => {
                                stats.lock().await.intents_rejected += 1;
                            }
                        }
                        if let Ok(res_frame) = result.to_framed_bytes() {
                            let _ = internal_out_tx.send(res_frame);
                        }
                        if let Some(diff) = maybe_diff {
                            if let Ok(diff_frame) = diff.to_framed_bytes() {
                                let _ = internal_out_tx.send(diff_frame);
                            }
                        }
                    }
                }
            }
            MSG_SYNC_REQ => {
                if let PeerRole::Host { authority } = &role {
                    if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
                        if let Ok(framed) = snap.to_framed_bytes() {
                            let _ = internal_out_tx.send(framed);
                        }
                    }
                }
            }
            MSG_INTENT_RESULT => {
                if let Ok(res) = IntentResult::from_payload(payload) {
                    if let Some(tx) = &intent_results_tx {
                        let _ = tx.send(res);
                    }
                }
            }
            MSG_RETURN_NOTICE => {
                if let PeerRole::Guest { expected_host_did } = &role {
                    if let Ok(notice) = ObjectReturnNotice::from_payload(payload) {
                        if notice.verify(expected_host_did).is_ok() {
                            stats.lock().await.return_notices_verified += 1;
                            if let Some(tx) = &return_notices_tx {
                                let _ = tx.send(notice);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    drop(internal_out_tx);
    writer_task.abort();
    avatar_task.abort();
    let final_stats = stats.lock().await.clone();
    final_stats
}

/// Envelope delivered over a multi-peer gossip swarm bus.
#[derive(Debug, Clone)]
pub struct SwarmMessage {
    pub sender_id: [u8; 32],
    pub content: Bytes,
}

/// In-memory broadcast hub modelling an `iroh-gossip` topic for deterministic multi-peer tests.
#[derive(Clone)]
pub struct InMemorySwarmHub {
    tx: broadcast::Sender<SwarmMessage>,
}

impl InMemorySwarmHub {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn subscribe(
        &self,
    ) -> (
        broadcast::Sender<SwarmMessage>,
        broadcast::Receiver<SwarmMessage>,
    ) {
        (self.tx.clone(), self.tx.subscribe())
    }

    pub fn broadcast(&self, sender_id: [u8; 32], content: Bytes) {
        let _ = self.tx.send(SwarmMessage { sender_id, content });
    }
}

/// Hardened multi-peer gossip swarm loop (`run_planet_swarm`):
/// - Every peer verifies the host (or SFU-delegated) signature on incoming `MSG_CRDT_DIFF` payloads
///   BEFORE calling `doc.import`; forged or non-host diffs are dropped without mutating `WorldCrdt`.
/// - Non-host peers send signed `MSG_BUILD_INTENT` frames rather than broadcasting raw `MSG_CRDT_DIFF`.
/// - Only the host (or delegated SFU node) processes `MSG_BUILD_INTENT` and `MSG_SYNC_REQ`, broadcasting
///   host-signed `MSG_CRDT_DIFF` and `MSG_INTENT_RESULT`.
/// - Ephemeral `MSG_AVATAR_POS` (`AvatarFrame`) bypasses `WorldCrdt` and intent signing completely.
#[allow(clippy::too_many_arguments)]
pub async fn run_planet_swarm(
    my_id: [u8; 32],
    role: PeerRole,
    doc: Arc<LoroDoc>,
    swarm_tx: broadcast::Sender<SwarmMessage>,
    mut swarm_rx: broadcast::Receiver<SwarmMessage>,
    mut shutdown_rx: mpsc::Receiver<()>,
    intent_results_tx: Option<mpsc::UnboundedSender<IntentResult>>,
    return_notices_tx: Option<mpsc::UnboundedSender<ObjectReturnNotice>>,
    now_ms_fn: Arc<dyn Fn() -> u64 + Send + Sync>,
) -> SessionStats {
    let mut stats = SessionStats::default();
    let mut last_ticks: HashMap<[u8; 32], u32> = HashMap::new();

    // Joiners request a host-signed snapshot upon joining the swarm.
    if matches!(role, PeerRole::Guest { .. }) {
        let _ = swarm_tx.send(SwarmMessage {
            sender_id: my_id,
            content: Bytes::from_static(&[MSG_SYNC_REQ]),
        });
    }

    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            recv_res = swarm_rx.recv() => {
                let msg = match recv_res {
                    Ok(m) => m,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                // Ignore self-echoed messages.
                if msg.sender_id == my_id {
                    continue;
                }
                let Some((&tag, payload)) = msg.content.split_first() else {
                    continue;
                };

                match tag {
                    MSG_CRDT_DIFF => match &role {
                        PeerRole::Guest { expected_host_did } => {
                            let now_ms = now_ms_fn();
                            match DiffVerifier::verify_and_import(
                                &doc,
                                payload,
                                expected_host_did,
                                now_ms,
                            ) {
                                Ok(_) => stats.verified_diffs_imported += 1,
                                Err(_) => stats.forged_diffs_dropped += 1,
                            }
                        }
                        PeerRole::Host { .. } => {
                            // Host never accepts unsolicited CRDT diffs from peers.
                            stats.forged_diffs_dropped += 1;
                        }
                    },
                    MSG_BUILD_INTENT => {
                        if let PeerRole::Host { authority } = &role {
                            if let Ok(intent_env) = SignedIntentEnvelope::from_payload(payload) {
                                let (result, maybe_diff) =
                                    authority.lock().await.process_intent(&intent_env);
                                match &result {
                                    IntentResult::Accepted { .. } => stats.intents_accepted += 1,
                                    IntentResult::Rejected { .. } => stats.intents_rejected += 1,
                                }
                                if let Ok(res_frame) = result.to_framed_bytes() {
                                    let _ = swarm_tx.send(SwarmMessage {
                                        sender_id: my_id,
                                        content: Bytes::from(res_frame),
                                    });
                                }
                                if let Some(diff) = maybe_diff {
                                    if let Ok(diff_frame) = diff.to_framed_bytes() {
                                        let _ = swarm_tx.send(SwarmMessage {
                                            sender_id: my_id,
                                            content: Bytes::from(diff_frame),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    MSG_AVATAR_POS => {
                        // Dual-channel split: ephemeral avatar frames bypass CRDT & intent signing.
                        // Also bind origin to gossip sender_id (ARCHITECTURE.md D5).
                        if let Some(frame) = AvatarFrame::decode(payload) {
                            if frame.origin == msg.sender_id {
                                let entry = last_ticks.entry(frame.origin).or_insert(0);
                                if frame.tick > *entry {
                                    *entry = frame.tick;
                                    stats.avatar_frames_received += 1;
                                }
                            }
                        }
                    }
                    MSG_SYNC_REQ => {
                        if let PeerRole::Host { authority } = &role {
                            if let Ok(snap) = authority.lock().await.export_signed_snapshot() {
                                if let Ok(framed) = snap.to_framed_bytes() {
                                    let _ = swarm_tx.send(SwarmMessage {
                                        sender_id: my_id,
                                        content: Bytes::from(framed),
                                    });
                                }
                            }
                        }
                    }
                    MSG_INTENT_RESULT => {
                        if let Ok(res) = IntentResult::from_payload(payload) {
                            if let Some(tx) = &intent_results_tx {
                                let _ = tx.send(res);
                            }
                        }
                    }
                    MSG_RETURN_NOTICE => {
                        if let PeerRole::Guest { expected_host_did } = &role {
                            if let Ok(notice) = ObjectReturnNotice::from_payload(payload) {
                                if notice.verify(expected_host_did).is_ok() {
                                    stats.return_notices_verified += 1;
                                    if let Some(tx) = &return_notices_tx {
                                        let _ = tx.send(notice);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    stats
}
