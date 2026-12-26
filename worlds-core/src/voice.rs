//! WebRTC voice signaling over authenticated `iroh` bidirectional control streams,
//! voice session state for `WorldSession` / `WorldState`, nearest-N swarm mesh capping,
//! and tangent-plane 3D spatial audio math.
//!
//! Security & TPV Isolation:
//! - Signaling messages travel exclusively over authenticated `iroh` QUIC connections
//!   bound to Ed25519 peer keys (`EndpointId`).
//! - Sender identity (`IncomingVoiceSignal::from`) is always taken from the authenticated
//!   QUIC connection (`connection.remote_id()`), never trusted from payload bytes.
//! - Unadmitted peers are rejected before any signaling payload is accepted.
//! - No Second Life credentials, SL voice servers, or SL identity claims are ever used.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::datagram::{AvatarDatagram, AvatarFlags};
use crate::net::BoxError;
use crate::safety::PeerSafetyStore;

type VoiceResult<T> = std::result::Result<T, BoxError>;

fn voice_err(msg: impl Into<String>) -> BoxError {
    msg.into().into()
}

macro_rules! bail {
    ($($arg:tt)*) => {
        return Err(voice_err(format!($($arg)*)))
    };
}

macro_rules! anyhow {
    ($($arg:tt)*) => {
        voice_err(format!($($arg)*))
    };
}

/// Dedicated ALPN for authenticated bidirectional WebRTC voice signaling control streams.
pub const VOICE_SIGNAL_ALPN: &[u8] = b"planet-voice-signal/1";

/// Default maximum number of concurrent full-mesh WebRTC peer connections in B3 swarms.
pub const DEFAULT_MAX_VOICE_PEERS: usize = 12;

/// Default maximum byte size for a single framed signaling payload (64 KiB).
pub const DEFAULT_MAX_SIGNAL_BYTES: usize = 64 * 1024;

/// Binary wire version for [`VoiceSignalPayload`].
const SIGNAL_WIRE_VERSION: u8 = 1;

/// Wire tags for [`VoiceSignalPayload`].
const TAG_SDP_OFFER: u8 = 0x01;
const TAG_SDP_ANSWER: u8 = 0x02;
const TAG_ICE_CANDIDATE: u8 = 0x03;
const TAG_BYE: u8 = 0x04;

/// Single-byte per-message acknowledgement written back on the bidirectional control stream.
const ACK_OK: u8 = 0x00;

/// Application-level QUIC close codes for voice signaling.
const CLOSE_OK: u32 = 0;
const CLOSE_UNAUTHORIZED: u32 = 1;
const CLOSE_PROTOCOL_ERROR: u32 = 2;

/// Configuration and guardrails for WebRTC voice signaling and spatial audio.
#[derive(Debug, Clone)]
pub struct VoiceConfig {
    /// Maximum active full-mesh WebRTC peer connections (nearest N peers in B3 swarms).
    pub max_voice_peers: usize,
    /// Maximum allowed byte length of a single signaling frame.
    pub max_signal_bytes: usize,
    /// Timeout applied to signaling connect, stream open/accept, read, and write operations.
    pub stream_timeout: Duration,
    /// Distance (meters) below which voice plays at full gain (`1.0`).
    pub ref_distance: f32,
    /// Distance (meters) at or beyond which voice attenuates to silence (`0.0`).
    pub max_distance: f32,
    /// Inverse-distance rolloff factor (`>= 0.0`).
    pub rolloff_factor: f32,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            max_voice_peers: DEFAULT_MAX_VOICE_PEERS,
            max_signal_bytes: DEFAULT_MAX_SIGNAL_BYTES,
            stream_timeout: Duration::from_secs(10),
            ref_distance: 2.0,
            max_distance: 48.0,
            rolloff_factor: 1.0,
        }
    }
}

/// WebRTC signaling payload exchanged over authenticated `iroh` control streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceSignalPayload {
    SdpOffer {
        sdp: String,
    },
    SdpAnswer {
        sdp: String,
    },
    IceCandidate {
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    Bye {
        reason: Option<String>,
    },
}

impl VoiceSignalPayload {
    /// Encode this signaling payload into a deterministic binary representation.
    pub fn encode(&self) -> VoiceResult<Vec<u8>> {
        let mut out = Vec::with_capacity(64);
        out.push(SIGNAL_WIRE_VERSION);
        match self {
            Self::SdpOffer { sdp } => {
                out.push(TAG_SDP_OFFER);
                push_str(&mut out, sdp)?;
            }
            Self::SdpAnswer { sdp } => {
                out.push(TAG_SDP_ANSWER);
                push_str(&mut out, sdp)?;
            }
            Self::IceCandidate {
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                out.push(TAG_ICE_CANDIDATE);
                push_str(&mut out, candidate)?;
                match sdp_mid {
                    Some(mid) => {
                        out.push(1);
                        push_str(&mut out, mid)?;
                    }
                    None => out.push(0),
                }
                match sdp_mline_index {
                    Some(idx) => {
                        out.push(1);
                        out.extend_from_slice(&idx.to_le_bytes());
                    }
                    None => out.push(0),
                }
            }
            Self::Bye { reason } => {
                out.push(TAG_BYE);
                match reason {
                    Some(r) => {
                        out.push(1);
                        push_str(&mut out, r)?;
                    }
                    None => out.push(0),
                }
            }
        }
        Ok(out)
    }

    /// Decode a signaling payload from its binary representation, rejecting malformed input.
    pub fn decode(bytes: &[u8]) -> VoiceResult<Self> {
        if bytes.len() < 2 {
            bail!("voice signal payload too short ({} bytes)", bytes.len());
        }
        let version = bytes[0];
        if version != SIGNAL_WIRE_VERSION {
            bail!("unsupported voice signal wire version {version}");
        }
        let tag = bytes[1];
        let mut cursor = &bytes[2..];

        let payload = match tag {
            TAG_SDP_OFFER => {
                let sdp = take_str(&mut cursor)?;
                Self::SdpOffer { sdp }
            }
            TAG_SDP_ANSWER => {
                let sdp = take_str(&mut cursor)?;
                Self::SdpAnswer { sdp }
            }
            TAG_ICE_CANDIDATE => {
                let candidate = take_str(&mut cursor)?;
                let has_mid = take_u8(&mut cursor)?;
                let sdp_mid = match has_mid {
                    0 => None,
                    1 => Some(take_str(&mut cursor)?),
                    other => bail!("invalid sdp_mid flag {other}"),
                };
                let has_mline = take_u8(&mut cursor)?;
                let sdp_mline_index = match has_mline {
                    0 => None,
                    1 => Some(take_u16(&mut cursor)?),
                    other => bail!("invalid sdp_mline_index flag {other}"),
                };
                Self::IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                }
            }
            TAG_BYE => {
                let has_reason = take_u8(&mut cursor)?;
                let reason = match has_reason {
                    0 => None,
                    1 => Some(take_str(&mut cursor)?),
                    other => bail!("invalid bye reason flag {other}"),
                };
                Self::Bye { reason }
            }
            other => bail!("unknown voice signal tag 0x{other:02x}"),
        };

        if !cursor.is_empty() {
            bail!(
                "trailing {} unexpected byte(s) in voice signal payload",
                cursor.len()
            );
        }
        Ok(payload)
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) -> VoiceResult<()> {
    let len = u32::try_from(s.len()).map_err(|_| anyhow!("string exceeds u32::MAX"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn take_u8(cursor: &mut &[u8]) -> VoiceResult<u8> {
    if cursor.is_empty() {
        bail!("unexpected EOF reading u8");
    }
    let val = cursor[0];
    *cursor = &cursor[1..];
    Ok(val)
}

fn take_u16(cursor: &mut &[u8]) -> VoiceResult<u16> {
    if cursor.len() < 2 {
        bail!("unexpected EOF reading u16");
    }
    let val = u16::from_le_bytes([cursor[0], cursor[1]]);
    *cursor = &cursor[2..];
    Ok(val)
}

fn take_str(cursor: &mut &[u8]) -> VoiceResult<String> {
    if cursor.len() < 4 {
        bail!("unexpected EOF reading string length");
    }
    let len = u32::from_le_bytes([cursor[0], cursor[1], cursor[2], cursor[3]]) as usize;
    *cursor = &cursor[4..];
    if cursor.len() < len {
        bail!(
            "string length {len} exceeds remaining {} bytes",
            cursor.len()
        );
    }
    let (head, tail) = cursor.split_at(len);
    *cursor = tail;
    let s = std::str::from_utf8(head)
        .map_err(|err| anyhow!("invalid UTF-8 in voice signal string: {err}"))?;
    Ok(s.to_owned())
}

/// Authenticated incoming signaling message delivered to the viewer shell WebRTC bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingVoiceSignal {
    /// Authenticated Ed25519 peer identity from `connection.remote_id()`.
    pub from: EndpointId,
    pub payload: VoiceSignalPayload,
}

/// Thread-safe allowlist of peers admitted to exchange voice signaling in this world.
#[derive(Debug, Default, Clone)]
pub struct AdmittedPeers {
    inner: Arc<RwLock<HashSet<EndpointId>>>,
}

impl AdmittedPeers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn admit(&self, peer: EndpointId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(peer);
        }
    }

    pub fn revoke(&self, peer: &EndpointId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(peer);
        }
    }

    pub fn is_admitted(&self, peer: &EndpointId) -> bool {
        self.inner
            .read()
            .map(|guard| guard.contains(peer))
            .unwrap_or(false)
    }

    pub fn snapshot(&self) -> HashSet<EndpointId> {
        self.inner
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

/// Atomic counters for observing voice signaling handler behavior and guardrails.
#[derive(Debug, Default)]
pub struct VoiceSignalingMetrics {
    pub signals_received: AtomicUsize,
    pub signals_sent: AtomicUsize,
    pub rejected_unauthorized: AtomicUsize,
    pub rejected_invalid: AtomicUsize,
}

impl VoiceSignalingMetrics {
    pub fn signals_received(&self) -> usize {
        self.signals_received.load(Ordering::Relaxed)
    }

    pub fn signals_sent(&self) -> usize {
        self.signals_sent.load(Ordering::Relaxed)
    }

    pub fn rejected_unauthorized(&self) -> usize {
        self.rejected_unauthorized.load(Ordering::Relaxed)
    }

    pub fn rejected_invalid(&self) -> usize {
        self.rejected_invalid.load(Ordering::Relaxed)
    }
}

/// Authenticated bidirectional `iroh` signaling handler registered on `iroh::protocol::Router`
/// under [`VOICE_SIGNAL_ALPN`].
#[derive(Debug, Clone)]
pub struct VoiceSignalingHandler {
    admitted: AdmittedPeers,
    safety: Arc<PeerSafetyStore>,
    config: VoiceConfig,
    incoming_tx: mpsc::UnboundedSender<IncomingVoiceSignal>,
    metrics: Arc<VoiceSignalingMetrics>,
}

impl VoiceSignalingHandler {
    pub fn new(
        admitted: AdmittedPeers,
        config: VoiceConfig,
    ) -> (Self, mpsc::UnboundedReceiver<IncomingVoiceSignal>) {
        Self::new_with_safety(admitted, config, Arc::new(PeerSafetyStore::new()))
    }

    pub fn new_with_safety(
        admitted: AdmittedPeers,
        config: VoiceConfig,
        safety: Arc<PeerSafetyStore>,
    ) -> (Self, mpsc::UnboundedReceiver<IncomingVoiceSignal>) {
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let handler = Self {
            admitted,
            safety,
            config,
            incoming_tx,
            metrics: Arc::new(VoiceSignalingMetrics::default()),
        };
        (handler, incoming_rx)
    }

    pub fn metrics(&self) -> Arc<VoiceSignalingMetrics> {
        Arc::clone(&self.metrics)
    }

    async fn handle_connection(&self, connection: Connection) -> VoiceResult<()> {
        let remote_id = connection.remote_id();
        if self.safety.is_blocked(remote_id) || !self.admitted.is_admitted(&remote_id) {
            self.metrics
                .rejected_unauthorized
                .fetch_add(1, Ordering::Relaxed);
            connection.close(CLOSE_UNAUTHORIZED.into(), b"peer-not-admitted");
            bail!("rejected voice signaling from unauthorized or blocked peer {remote_id}");
        }

        let (mut send, mut recv) =
            tokio::time::timeout(self.config.stream_timeout, connection.accept_bi())
                .await
                .map_err(|_| anyhow!("timed out accepting voice signaling bi-stream"))??;

        // Read one or more framed signaling payloads on this bidirectional control stream
        // until the remote peer cleanly finishes the stream.
        loop {
            let len_bytes =
                match tokio::time::timeout(self.config.stream_timeout, read_u32_or_eof(&mut recv))
                    .await
                {
                    Ok(Ok(Some(len))) => len as usize,
                    Ok(Ok(None)) => break, // Clean stream EOF
                    Ok(Err(err)) => {
                        self.metrics
                            .rejected_invalid
                            .fetch_add(1, Ordering::Relaxed);
                        connection.close(CLOSE_PROTOCOL_ERROR.into(), b"invalid-signal-frame");
                        return Err(err);
                    }
                    Err(_) => {
                        connection.close(CLOSE_PROTOCOL_ERROR.into(), b"signal-read-timeout");
                        bail!("timed out reading voice signal frame length");
                    }
                };

            if len_bytes == 0 || len_bytes > self.config.max_signal_bytes {
                self.metrics
                    .rejected_invalid
                    .fetch_add(1, Ordering::Relaxed);
                connection.close(CLOSE_PROTOCOL_ERROR.into(), b"signal-frame-too-large");
                bail!(
                    "voice signal frame size {len_bytes} outside allowed 1..={}",
                    self.config.max_signal_bytes
                );
            }

            let mut buf = vec![0u8; len_bytes];
            if let Err(err) =
                tokio::time::timeout(self.config.stream_timeout, recv.read_exact(&mut buf))
                    .await
                    .map_err(|_| anyhow!("timed out reading voice signal payload"))
                    .and_then(|res| {
                        res.map_err(|e| anyhow!("failed reading voice signal payload: {e}"))
                    })
            {
                self.metrics
                    .rejected_invalid
                    .fetch_add(1, Ordering::Relaxed);
                connection.close(CLOSE_PROTOCOL_ERROR.into(), b"truncated-signal-payload");
                return Err(err);
            }

            let payload = match VoiceSignalPayload::decode(&buf) {
                Ok(p) => p,
                Err(err) => {
                    self.metrics
                        .rejected_invalid
                        .fetch_add(1, Ordering::Relaxed);
                    connection.close(CLOSE_PROTOCOL_ERROR.into(), b"malformed-signal-payload");
                    return Err(err);
                }
            };

            let _ = self.incoming_tx.send(IncomingVoiceSignal {
                from: remote_id,
                payload,
            });
            self.metrics
                .signals_received
                .fetch_add(1, Ordering::Relaxed);

            // Acknowledge acceptance back over the bidirectional control stream.
            tokio::time::timeout(self.config.stream_timeout, send.write_u8(ACK_OK))
                .await
                .map_err(|_| anyhow!("timed out writing voice signal ack"))??;
        }

        let _ = send.finish();
        let _ = tokio::time::timeout(self.config.stream_timeout, connection.closed()).await;
        Ok(())
    }
}

async fn read_u32_or_eof<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
) -> VoiceResult<Option<u32>> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        let n = reader.read(&mut len_buf[read_so_far..]).await?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(None);
            }
            bail!("unexpected EOF mid-frame-length ({read_so_far}/4 bytes)");
        }
        read_so_far += n;
    }
    Ok(Some(u32::from_be_bytes(len_buf)))
}

impl ProtocolHandler for VoiceSignalingHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _ = self.handle_connection(connection).await;
        Ok(())
    }
}

async fn write_framed<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
    timeout: Duration,
) -> VoiceResult<()> {
    if payload.is_empty() || payload.len() > max_bytes {
        bail!(
            "voice signal frame size {} outside allowed 1..={max_bytes}",
            payload.len()
        );
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| anyhow!("voice signal frame length exceeds u32::MAX"))?;
    tokio::time::timeout(timeout, async {
        writer.write_all(&len.to_be_bytes()).await?;
        writer.write_all(payload).await?;
        writer.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| anyhow!("timed out writing voice signal frame"))??;
    Ok(())
}

async fn read_framed<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    timeout: Duration,
) -> VoiceResult<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    tokio::time::timeout(timeout, reader.read_exact(&mut len_buf))
        .await
        .map_err(|_| anyhow!("timed out reading voice signal frame length"))??;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        bail!("voice signal frame size {len} outside allowed 1..={max_bytes}");
    }
    let mut buf = vec![0u8; len];
    tokio::time::timeout(timeout, reader.read_exact(&mut buf))
        .await
        .map_err(|_| anyhow!("timed out reading voice signal payload"))??;
    Ok(buf)
}

/// Send one or more WebRTC signaling payloads to an authenticated peer over a bidirectional
/// `iroh` control stream (`VOICE_SIGNAL_ALPN`).
pub async fn send_voice_signals(
    endpoint: &Endpoint,
    peer_id: EndpointId,
    payloads: &[VoiceSignalPayload],
    config: &VoiceConfig,
) -> VoiceResult<()> {
    if payloads.is_empty() {
        return Ok(());
    }

    let conn = tokio::time::timeout(
        config.stream_timeout,
        endpoint.connect(peer_id, VOICE_SIGNAL_ALPN),
    )
    .await
    .map_err(|_| anyhow!("timed out connecting voice signaling stream to {peer_id}"))??;

    let (mut send, mut recv) = tokio::time::timeout(config.stream_timeout, conn.open_bi())
        .await
        .map_err(|_| anyhow!("timed out opening voice signaling bi-stream to {peer_id}"))??;

    for payload in payloads {
        let encoded = payload.encode()?;
        write_framed(
            &mut send,
            &encoded,
            config.max_signal_bytes,
            config.stream_timeout,
        )
        .await?;

        let ack = tokio::time::timeout(config.stream_timeout, recv.read_u8())
            .await
            .map_err(|_| anyhow!("timed out waiting for voice signal ack from {peer_id}"))??;
        if ack != ACK_OK {
            bail!("unexpected voice signal ack byte 0x{ack:02x} from {peer_id}");
        }
    }

    send.finish()?;
    // Allow peer to observe EOF before closing cleanly.
    let _ = tokio::time::timeout(Duration::from_millis(500), recv.read_to_end(16)).await;
    conn.close(CLOSE_OK.into(), b"signal-done");
    Ok(())
}

/// Convenience helper for sending a single WebRTC signaling payload to `peer_id`.
pub async fn send_voice_signal(
    endpoint: &Endpoint,
    peer_id: EndpointId,
    payload: &VoiceSignalPayload,
    config: &VoiceConfig,
) -> VoiceResult<()> {
    send_voice_signals(endpoint, peer_id, std::slice::from_ref(payload), config).await
}

/// Read a single framed [`VoiceSignalPayload`] from any async reader (helper for custom transports/tests).
pub async fn read_voice_signal_frame<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    timeout: Duration,
) -> VoiceResult<VoiceSignalPayload> {
    let raw = read_framed(reader, max_bytes, timeout).await?;
    VoiceSignalPayload::decode(&raw)
}

/// Voice connection lifecycle state exposed in `WorldState` for `PlanetMain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceConnectionStatus {
    /// Voice is turned off by user preference.
    Disabled,
    /// Signaling / WebRTC negotiation is in progress.
    Connecting,
    /// Voice bridge is active and ready to negotiate or carry peer audio.
    Connected,
    /// Microphone permission was denied; world session and text chat continue normally.
    PermissionDenied,
    /// WebRTC media or signaling failed; world session and text chat continue normally.
    Degraded { reason: String },
}

/// Local microphone and voice control state exposed in `WorldState` for `PlanetMain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMicState {
    pub voice_enabled: bool,
    pub muted: bool,
    pub deafened: bool,
    pub push_to_talk: bool,
    pub ptt_active: bool,
    pub vad_active: bool,
    /// `true` iff local audio is actively being transmitted (sets `voice-active` datagram bit).
    pub transmitting: bool,
    pub input_device_id: Option<String>,
}

impl Default for LocalMicState {
    fn default() -> Self {
        // Users join voice in muted mode by default so microphone audio never leaks unexpectedly.
        Self {
            voice_enabled: true,
            muted: true,
            deafened: false,
            push_to_talk: false,
            ptt_active: false,
            vad_active: false,
            transmitting: false,
            input_device_id: None,
        }
    }
}

impl LocalMicState {
    fn recompute_transmitting(&mut self, status: &VoiceConnectionStatus) {
        let can_capture = matches!(
            status,
            VoiceConnectionStatus::Connected | VoiceConnectionStatus::Connecting
        );
        self.transmitting = self.voice_enabled
            && can_capture
            && !self.muted
            && !self.deafened
            && (!self.push_to_talk || self.ptt_active)
            && self.vad_active;
    }
}

/// Listener 3D position, orientation quaternion (`[x, y, z, w]`), and local manifold up vector
/// supplied every frame by `PlanetRenderer`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListenerPose {
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub up: [f32; 3],
}

/// Computed 3D spatial audio parameters for a remote peer in the listener's local tangent frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialAudioParams {
    /// 3D distance in meters between listener and speaking peer.
    pub distance: f32,
    /// Effective linear gain (`0.0` when silenced/deafened/out-of-range, scaled by peer volume).
    pub gain: f32,
    /// Stereo pan in `[-1.0, 1.0]` (`-1.0` full left, `0.0` center, `+1.0` full right)
    /// projected onto the listener's local tangent plane.
    pub pan: f32,
    /// Unit direction vector `[right, up, forward]` in the listener's local tangent frame
    /// for HRTF / 3D audio engine panning.
    pub local_dir: [f32; 3],
}

/// Per-peer voice state exposed in `WorldState` for `PlanetMain` and `PlanetRenderer`.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerVoiceState {
    pub peer_id: EndpointId,
    pub connected: bool,
    /// Driven by the `voice-active` bit in the peer's 48-byte `AvatarDatagram`.
    pub speaking: bool,
    pub muted_locally: bool,
    /// Per-peer volume multiplier in `[0.0, 2.0]` (`1.0` = nominal).
    pub volume: f32,
    /// `true` iff this peer is within the active nearest-N full-mesh WebRTC cap.
    pub within_mesh_cap: bool,
    pub position: Option<[f32; 3]>,
    pub spatial: Option<SpatialAudioParams>,
}

/// Snapshot of voice state embedded inside `WorldState` and observed by `PlanetMain` / `PlanetRenderer`.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceState {
    pub status: VoiceConnectionStatus,
    pub local_mic: LocalMicState,
    pub peers: HashMap<EndpointId, PeerVoiceState>,
    pub active_peer_count: usize,
    pub max_voice_peers: usize,
}

impl VoiceState {
    fn new(max_voice_peers: usize) -> Self {
        Self {
            status: VoiceConnectionStatus::Connected,
            local_mic: LocalMicState::default(),
            peers: HashMap::new(),
            active_peer_count: 0,
            max_voice_peers,
        }
    }
}

/// Voice controller backing `WorldSession`'s voice methods and `WorldState`'s voice fields.
///
/// Designed to run off the Filament render thread and bridge `iroh` authenticated signaling
/// with each viewer shell's existing WebRTC audio stack.
pub struct VoiceSession {
    endpoint: Endpoint,
    admitted: AdmittedPeers,
    safety: Arc<PeerSafetyStore>,
    config: VoiceConfig,
    metrics: Arc<VoiceSignalingMetrics>,
    state_tx: watch::Sender<VoiceState>,
    state_rx: watch::Receiver<VoiceState>,
    incoming_rx: Option<mpsc::UnboundedReceiver<IncomingVoiceSignal>>,
}

impl VoiceSession {
    /// Create a new [`VoiceSession`] paired with a [`VoiceSignalingHandler`] ready to register
    /// on `iroh::protocol::Router` under [`VOICE_SIGNAL_ALPN`].
    pub fn new(
        endpoint: Endpoint,
        admitted: AdmittedPeers,
        config: VoiceConfig,
    ) -> (Self, VoiceSignalingHandler) {
        Self::new_with_safety(endpoint, admitted, config, Arc::new(PeerSafetyStore::new()))
    }

    /// Create a new [`VoiceSession`] coupled to a shared [`PeerSafetyStore`] so local mutes and
    /// blocks are enforced consistently across signaling admission and spatial audio gain.
    pub fn new_with_safety(
        endpoint: Endpoint,
        admitted: AdmittedPeers,
        config: VoiceConfig,
        safety: Arc<PeerSafetyStore>,
    ) -> (Self, VoiceSignalingHandler) {
        let (handler, incoming_rx) = VoiceSignalingHandler::new_with_safety(
            admitted.clone(),
            config.clone(),
            Arc::clone(&safety),
        );
        let metrics = handler.metrics();
        let initial_state = VoiceState::new(config.max_voice_peers.max(1));
        let (state_tx, state_rx) = watch::channel(initial_state);

        let session = Self {
            endpoint,
            admitted,
            safety,
            config,
            metrics,
            state_tx,
            state_rx,
            incoming_rx: Some(incoming_rx),
        };
        (session, handler)
    }

    /// Returns the shared [`PeerSafetyStore`] backing this voice session.
    pub fn safety(&self) -> &Arc<PeerSafetyStore> {
        &self.safety
    }

    /// Returns `true` if `peer_id` is currently admitted for voice signaling and not blocked.
    pub fn is_peer_admitted(&self, peer_id: &EndpointId) -> bool {
        !self.safety.is_blocked(*peer_id) && self.admitted.is_admitted(peer_id)
    }

    /// Returns a cloneable `watch::Receiver<VoiceState>` for `PlanetMain` and `PlanetRenderer`.
    pub fn subscribe_state(&self) -> watch::Receiver<VoiceState> {
        self.state_rx.clone()
    }

    /// Returns a snapshot of the current [`VoiceState`].
    pub fn state(&self) -> VoiceState {
        self.state_rx.borrow().clone()
    }

    /// Returns shared signaling metrics.
    pub fn metrics(&self) -> Arc<VoiceSignalingMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Admit a peer's Ed25519 `EndpointId` to exchange voice signaling in this world.
    /// Locally blocked peers in [`PeerSafetyStore`] are never admitted.
    pub fn admit_peer(&self, peer_id: EndpointId) {
        if self.safety.is_blocked(peer_id) {
            return;
        }
        let muted_locally = self.safety.is_chat_or_voice_suppressed(peer_id);
        self.admitted.admit(peer_id);
        self.state_tx.send_modify(|s| {
            let entry = s.peers.entry(peer_id).or_insert_with(|| PeerVoiceState {
                peer_id,
                connected: false,
                speaking: false,
                muted_locally,
                volume: 1.0,
                within_mesh_cap: false,
                position: None,
                spatial: None,
            });
            if muted_locally {
                entry.muted_locally = true;
                if let Some(sp) = entry.spatial.as_mut() {
                    sp.gain = 0.0;
                }
            }
        });
    }

    /// Revoke a peer from voice signaling and remove their voice state.
    pub fn revoke_peer(&self, peer_id: &EndpointId) {
        self.admitted.revoke(peer_id);
        self.state_tx.send_modify(|s| {
            s.peers.remove(peer_id);
            s.active_peer_count = s.peers.values().filter(|p| p.within_mesh_cap).count();
        });
    }

    /// Enable or disable voice chat without affecting the underlying `WorldSession`.
    pub fn set_voice_enabled(&self, enabled: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.voice_enabled = enabled;
            if !enabled {
                s.status = VoiceConnectionStatus::Disabled;
            } else if matches!(s.status, VoiceConnectionStatus::Disabled) {
                s.status = VoiceConnectionStatus::Connected;
            }
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Set local microphone mute state. Muting immediately stops audio transmission
    /// and clears the `voice-active` bit in outgoing avatar datagrams.
    pub fn set_muted(&self, muted: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.muted = muted;
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Toggle local microphone mute state, returning the new muted flag.
    pub fn toggle_mute(&self) -> bool {
        let mut new_muted = true;
        self.state_tx.send_modify(|s| {
            s.local_mic.muted = !s.local_mic.muted;
            new_muted = s.local_mic.muted;
            s.local_mic.recompute_transmitting(&s.status);
        });
        new_muted
    }

    /// Set local deafen state (silences all remote voice and stops local transmission).
    pub fn set_deafened(&self, deafened: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.deafened = deafened;
            s.local_mic.recompute_transmitting(&s.status);
            if deafened {
                for peer in s.peers.values_mut() {
                    if let Some(sp) = peer.spatial.as_mut() {
                        sp.gain = 0.0;
                    }
                }
            }
        });
    }

    /// Toggle local deafen state, returning the new deafened flag.
    pub fn toggle_deafen(&self) -> bool {
        let mut new_deafened = false;
        self.state_tx.send_modify(|s| {
            s.local_mic.deafened = !s.local_mic.deafened;
            new_deafened = s.local_mic.deafened;
            s.local_mic.recompute_transmitting(&s.status);
            if new_deafened {
                for peer in s.peers.values_mut() {
                    if let Some(sp) = peer.spatial.as_mut() {
                        sp.gain = 0.0;
                    }
                }
            }
        });
        new_deafened
    }

    /// Enable or disable push-to-talk mode.
    pub fn set_push_to_talk(&self, enabled: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.push_to_talk = enabled;
            if !enabled {
                s.local_mic.ptt_active = false;
            }
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Set whether the push-to-talk key/button is currently pressed.
    pub fn set_ptt_active(&self, active: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.ptt_active = active;
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Select the audio input device identifier reported by the viewer shell.
    pub fn set_input_device(&self, device_id: Option<String>) {
        self.state_tx.send_modify(|s| {
            s.local_mic.input_device_id = device_id;
        });
    }

    /// Feed local voice activity detection (VAD) state from the shell audio thread.
    pub fn set_voice_activity(&self, vad_active: bool) {
        self.state_tx.send_modify(|s| {
            s.local_mic.vad_active = vad_active;
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Set per-peer volume multiplier (clamped to `0.0..=2.0`).
    pub fn set_peer_volume(&self, peer_id: EndpointId, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.state_tx.send_modify(|s| {
            let entry = s.peers.entry(peer_id).or_insert_with(|| PeerVoiceState {
                peer_id,
                connected: false,
                speaking: false,
                muted_locally: false,
                volume: clamped,
                within_mesh_cap: false,
                position: None,
                spatial: None,
            });
            entry.volume = clamped;
            if clamped == 0.0 {
                if let Some(sp) = entry.spatial.as_mut() {
                    sp.gain = 0.0;
                }
            }
        });
    }

    /// Mute or unmute an individual remote peer locally.
    pub fn set_peer_muted(&self, peer_id: EndpointId, muted: bool) {
        self.state_tx.send_modify(|s| {
            let entry = s.peers.entry(peer_id).or_insert_with(|| PeerVoiceState {
                peer_id,
                connected: false,
                speaking: false,
                muted_locally: muted,
                volume: 1.0,
                within_mesh_cap: false,
                position: None,
                spatial: None,
            });
            entry.muted_locally = muted;
            if muted {
                if let Some(sp) = entry.spatial.as_mut() {
                    sp.gain = 0.0;
                }
            }
        });
    }

    /// Mark whether a WebRTC media connection with `peer_id` is currently connected.
    pub fn set_peer_connected(&self, peer_id: EndpointId, connected: bool) {
        self.state_tx.send_modify(|s| {
            if let Some(entry) = s.peers.get_mut(&peer_id) {
                entry.connected = connected;
            }
        });
    }

    /// Gracefully degrade voice when microphone permission is denied, keeping `WorldSession`
    /// and text chat intact.
    pub fn report_mic_permission_denied(&self) {
        self.state_tx.send_modify(|s| {
            s.status = VoiceConnectionStatus::PermissionDenied;
            s.local_mic.muted = true;
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Gracefully degrade voice when WebRTC media/ICE fails, keeping `WorldSession`
    /// and text chat intact.
    pub fn report_voice_error(&self, reason: impl Into<String>) {
        let reason = reason.into();
        self.state_tx.send_modify(|s| {
            s.status = VoiceConnectionStatus::Degraded { reason };
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Retry voice after permission grant or transient network recovery without leaving the world.
    pub fn retry_voice(&self) {
        self.state_tx.send_modify(|s| {
            s.local_mic.voice_enabled = true;
            s.status = VoiceConnectionStatus::Connected;
            s.local_mic.recompute_transmitting(&s.status);
        });
    }

    /// Build an outgoing 48-byte [`AvatarDatagram`] with `AvatarFlags::VOICE_ACTIVE` set iff
    /// local voice is actively transmitting (`voice_enabled && !muted && !deafened && VAD`).
    pub fn build_local_avatar_datagram(
        &self,
        pos: [f32; 3],
        rot: [f32; 4],
        vel: [f32; 3],
        tick: u32,
        base_flags: u32,
    ) -> AvatarDatagram {
        let transmitting = self.state_rx.borrow().local_mic.transmitting;
        AvatarDatagram {
            pos,
            rot,
            vel,
            tick,
            flags: base_flags & !AvatarFlags::VOICE_ACTIVE,
        }
        .with_voice_active(transmitting)
    }

    /// Update a remote peer's speaking indicator and 3D position from an authenticated
    /// 48-byte [`AvatarDatagram`].
    pub fn ingest_peer_avatar_datagram(&self, peer_id: EndpointId, datagram: &AvatarDatagram) {
        if self.safety.is_blocked(peer_id) {
            return;
        }
        let muted_locally = self.safety.is_chat_or_voice_suppressed(peer_id);
        self.state_tx.send_modify(|s| {
            let entry = s.peers.entry(peer_id).or_insert_with(|| PeerVoiceState {
                peer_id,
                connected: false,
                speaking: false,
                muted_locally,
                volume: 1.0,
                within_mesh_cap: false,
                position: None,
                spatial: None,
            });
            entry.speaking = datagram.is_voice_active();
            entry.position = Some(datagram.pos);
            if muted_locally {
                entry.muted_locally = true;
            }
        });
    }

    /// Update listener tangent-plane pose and peer positions (called off the Filament render thread
    /// with interpolated positions from `PlanetRenderer`).
    ///
    /// Enforces `config.max_voice_peers` (nearest-N full-mesh WebRTC cap for B3 swarms) and
    /// recomputes [`SpatialAudioParams`] for every tracked peer. Returns the list of peers newly
    /// evicted from the active WebRTC mesh cap so the shell can tear down their `PeerConnection`.
    pub fn update_spatial_and_mesh_cap(
        &self,
        listener: ListenerPose,
        peer_positions: &[(EndpointId, [f32; 3])],
    ) -> Vec<EndpointId> {
        let cap = self.config.max_voice_peers.max(1);
        // Snapshot safety state outside `state_tx.send_modify` to preserve lock ordering.
        let blocked_snapshot: HashSet<EndpointId> =
            self.safety.blocked_peers().into_iter().collect();
        let muted_snapshot: HashSet<EndpointId> = self.safety.muted_peers().into_iter().collect();
        let admitted_snapshot: HashSet<EndpointId> = self
            .admitted
            .snapshot()
            .into_iter()
            .filter(|id| !blocked_snapshot.contains(id))
            .collect();
        let mut evicted = Vec::new();

        self.state_tx.send_modify(|s| {
            for &(peer_id, pos) in peer_positions {
                if !admitted_snapshot.contains(&peer_id) {
                    continue;
                }
                let entry = s.peers.entry(peer_id).or_insert_with(|| PeerVoiceState {
                    peer_id,
                    connected: false,
                    speaking: false,
                    muted_locally: muted_snapshot.contains(&peer_id),
                    volume: 1.0,
                    within_mesh_cap: false,
                    position: Some(pos),
                    spatial: None,
                });
                entry.position = Some(pos);
            }

            // Rank admitted peers by 3D distance to listener (deterministic tie-break by EndpointId).
            let mut ranked: Vec<(f32, EndpointId)> = s
                .peers
                .iter()
                .filter(|(id, _)| admitted_snapshot.contains(*id))
                .map(|(&id, p)| {
                    let dist = p
                        .position
                        .map(|pos| dist3(listener.position, pos))
                        .unwrap_or(f32::INFINITY);
                    (dist, id)
                })
                .collect();

            ranked.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.as_bytes().cmp(b.1.as_bytes()))
            });

            let allowed_set: HashSet<EndpointId> =
                ranked.into_iter().take(cap).map(|(_, id)| id).collect();

            let deafened = s.local_mic.deafened;
            let voice_active =
                s.local_mic.voice_enabled && matches!(s.status, VoiceConnectionStatus::Connected);

            let mut active_count = 0usize;
            for (&peer_id, peer) in s.peers.iter_mut() {
                let was_in_cap = peer.within_mesh_cap;
                let now_in_cap = allowed_set.contains(&peer_id);
                peer.within_mesh_cap = now_in_cap;
                if now_in_cap {
                    active_count += 1;
                } else if was_in_cap {
                    peer.connected = false;
                    evicted.push(peer_id);
                }

                let safety_muted =
                    muted_snapshot.contains(&peer_id) || blocked_snapshot.contains(&peer_id);
                peer.spatial = peer.position.map(|pos| {
                    let silenced = !voice_active
                        || deafened
                        || peer.muted_locally
                        || safety_muted
                        || !now_in_cap;
                    compute_spatial_audio(listener, pos, &self.config, peer.volume, silenced)
                });
            }
            s.active_peer_count = active_count;
        });

        evicted
    }

    /// Send a WebRTC signaling payload (SDP offer, SDP answer, ICE candidate, or Bye) to an
    /// admitted peer over an authenticated `iroh` control stream (`VOICE_SIGNAL_ALPN`).
    pub async fn send_signal(
        &self,
        peer_id: EndpointId,
        payload: &VoiceSignalPayload,
    ) -> VoiceResult<()> {
        if self.safety.is_blocked(peer_id) || !self.admitted.is_admitted(&peer_id) {
            bail!("cannot send voice signal to unadmitted or blocked peer {peer_id}");
        }
        send_voice_signal(&self.endpoint, peer_id, payload, &self.config).await?;
        self.metrics.signals_sent.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Receive the next authenticated incoming WebRTC signaling message.
    pub async fn recv_signal(&mut self) -> Option<IncomingVoiceSignal> {
        match self.incoming_rx.as_mut() {
            Some(rx) => rx.recv().await,
            None => None,
        }
    }

    /// Take ownership of the incoming signaling receiver for forwarding into a shell audio task.
    pub fn take_signal_receiver(&mut self) -> Option<mpsc::UnboundedReceiver<IncomingVoiceSignal>> {
        self.incoming_rx.take()
    }
}

/// Compute 3D spatial attenuation and stereo panning in the listener's local tangent plane.
///
/// Uses right-handed Y-up coordinates matching `worlds-core` and Filament:
/// - Listener local forward is derived by rotating `-Z` (`[0, 0, -1]`) by `listener.orientation`,
///   then orthonormalizing against `listener.up` so panning stays smooth on curved spheres and
///   across poles.
pub fn compute_spatial_audio(
    listener: ListenerPose,
    speaker_pos: [f32; 3],
    config: &VoiceConfig,
    peer_volume: f32,
    silenced: bool,
) -> SpatialAudioParams {
    let delta = sub3(speaker_pos, listener.position);
    let distance = len3(delta);

    let up = normalize3(listener.up).unwrap_or([0.0, 1.0, 0.0]);
    let raw_forward = rotate_vec3_by_quat([0.0, 0.0, -1.0], listener.orientation);

    // Project forward onto the tangent plane orthogonal to `up`.
    let tangent_forward = sub3(raw_forward, scale3(up, dot3(raw_forward, up)));
    let forward = normalize3(tangent_forward).unwrap_or_else(|| {
        // Fallback if camera looks straight along `up`: use rotated +X to derive a stable basis.
        let raw_right = rotate_vec3_by_quat([1.0, 0.0, 0.0], listener.orientation);
        let tangent_right = sub3(raw_right, scale3(up, dot3(raw_right, up)));
        let r = normalize3(tangent_right).unwrap_or_else(|| any_orthogonal(up));
        normalize3(cross3(up, r)).unwrap_or([0.0, 0.0, -1.0])
    });
    // In a right-handed frame: right = forward × up.
    let right = normalize3(cross3(forward, up)).unwrap_or([1.0, 0.0, 0.0]);

    let (local_dir, pan) = if distance <= 1e-5 {
        ([0.0, 0.0, 1.0], 0.0)
    } else {
        let dir = scale3(delta, 1.0 / distance);
        let local_r = dot3(dir, right).clamp(-1.0, 1.0);
        let local_u = dot3(dir, up).clamp(-1.0, 1.0);
        let local_f = dot3(dir, forward).clamp(-1.0, 1.0);
        ([local_r, local_u, local_f], local_r)
    };

    let gain = if silenced {
        0.0
    } else {
        let vol = if peer_volume.is_finite() {
            peer_volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        distance_attenuation(distance, config) * vol
    };

    SpatialAudioParams {
        distance,
        gain,
        pan,
        local_dir,
    }
}

fn distance_attenuation(distance: f32, config: &VoiceConfig) -> f32 {
    let ref_d = config.ref_distance.max(0.01);
    let max_d = config.max_distance.max(ref_d + 0.01);
    if distance <= ref_d {
        return 1.0;
    }
    if distance >= max_d {
        return 0.0;
    }
    let rolloff = config.rolloff_factor.max(0.0);
    // Smooth inverse-distance curve with linear fade to exact 0.0 at `max_distance`.
    let inv = ref_d / (ref_d + rolloff * (distance - ref_d));
    let edge_fade = 1.0 - ((distance - ref_d) / (max_d - ref_d));
    (inv * edge_fade).clamp(0.0, 1.0)
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    len3(sub3(a, b))
}

fn normalize3(v: [f32; 3]) -> Option<[f32; 3]> {
    let l = len3(v);
    if l > 1e-6 && l.is_finite() {
        Some(scale3(v, 1.0 / l))
    } else {
        None
    }
}

fn any_orthogonal(u: [f32; 3]) -> [f32; 3] {
    let axis = if u[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    normalize3(cross3(u, axis)).unwrap_or([1.0, 0.0, 0.0])
}

/// Rotate vector `v` by quaternion `q = [x, y, z, w]`.
fn rotate_vec3_by_quat(v: [f32; 3], q: [f32; 4]) -> [f32; 3] {
    let q_len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if q_len <= 1e-6 || !q_len.is_finite() {
        return v;
    }
    let qv = [q[0] / q_len, q[1] / q_len, q[2] / q_len];
    let qw = q[3] / q_len;

    let t = scale3(cross3(qv, v), 2.0);
    let qv_x_t = cross3(qv, t);
    [
        v[0] + qw * t[0] + qv_x_t[0],
        v[1] + qw * t[1] + qv_x_t[1],
        v[2] + qw * t[2] + qv_x_t[2],
    ]
}

// ---- Ephemeral QUIC Voice Datagram Codec & Spatial Audio DSP ----

/// 4-byte magic prefix identifying an ephemeral [`VoiceDatagram`] carrying an Opus audio frame.
pub const VOICE_DATAGRAM_MAGIC: [u8; 4] = [b'L', b'P', b'V', 0x01];

/// Direct voice datagram header size (`4B magic + 1B mode + 4B seq + 2B len`).
pub const VOICE_DATAGRAM_DIRECT_HEADER_BYTES: usize = 11;

/// Relayed voice datagram header size (`4B magic + 1B mode + 32B EndpointId + 4B seq + 2B len`).
pub const VOICE_DATAGRAM_RELAYED_HEADER_BYTES: usize = 43;

/// Maximum Opus frame payload bytes carried in a single unreliable voice datagram.
pub const MAX_VOICE_OPUS_BYTES: usize = 512;

const VOICE_MODE_DIRECT: u8 = 0x00;
const VOICE_MODE_RELAYED: u8 = 0x01;

/// Canonical Opus sample rate (48 kHz).
pub const VOICE_SAMPLE_RATE: u32 = 48_000;

/// 20 ms mono frame size at 48 kHz (`48_000 * 0.020 = 960`).
pub const VOICE_FRAME_SAMPLES: usize = 960;

/// Default RMS threshold for local voice activity detection (VAD).
pub const VAD_RMS_THRESHOLD: f32 = 0.015;

/// Number of 20 ms hangover frames kept active after RMS drops below threshold (200 ms).
pub const VAD_HANGOVER_FRAMES: u8 = 10;

/// Number of buffered frames before starting playback for a peer (40 ms jitter buffer).
pub const JITTER_PREBUFFER_FRAMES: usize = 2;

/// Maximum buffered frames per peer to keep latency bounded.
pub const MAX_JITTER_FRAMES: usize = 12;

/// How long a remote peer's speaking indicator remains active after the last received frame.
pub const REMOTE_SPEAKING_TIMEOUT: Duration = Duration::from_millis(350);

/// Ephemeral unreliable QUIC voice datagram carrying a single Opus audio frame.
///
/// Never written into `WorldDoc` / `LoroDoc`. Relayed frames carry the sender's
/// 32-byte authenticated Ed25519 `EndpointId` stamped by the host from the
/// sender's QUIC connection (never trusted from client payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceDatagram {
    Direct {
        sequence: u32,
        opus_frame: Vec<u8>,
    },
    Relayed {
        origin: EndpointId,
        sequence: u32,
        opus_frame: Vec<u8>,
    },
}

impl VoiceDatagram {
    /// Returns `true` if `buf` starts with [`VOICE_DATAGRAM_MAGIC`].
    pub fn is_voice_datagram(buf: &[u8]) -> bool {
        buf.len() >= VOICE_DATAGRAM_MAGIC.len() && buf[..4] == VOICE_DATAGRAM_MAGIC
    }

    /// Encodes a direct client-to-host voice datagram.
    pub fn encode_direct(sequence: u32, opus_frame: &[u8]) -> Option<Vec<u8>> {
        if opus_frame.is_empty() || opus_frame.len() > MAX_VOICE_OPUS_BYTES {
            return None;
        }
        let mut buf = Vec::with_capacity(VOICE_DATAGRAM_DIRECT_HEADER_BYTES + opus_frame.len());
        buf.extend_from_slice(&VOICE_DATAGRAM_MAGIC);
        buf.push(VOICE_MODE_DIRECT);
        buf.extend_from_slice(&sequence.to_le_bytes());
        buf.extend_from_slice(&(opus_frame.len() as u16).to_le_bytes());
        buf.extend_from_slice(opus_frame);
        Some(buf)
    }

    /// Encodes a host-relayed voice datagram stamped with the authenticated sender `origin`.
    pub fn encode_relayed(
        origin: &EndpointId,
        sequence: u32,
        opus_frame: &[u8],
    ) -> Option<Vec<u8>> {
        if opus_frame.is_empty() || opus_frame.len() > MAX_VOICE_OPUS_BYTES {
            return None;
        }
        let mut buf = Vec::with_capacity(VOICE_DATAGRAM_RELAYED_HEADER_BYTES + opus_frame.len());
        buf.extend_from_slice(&VOICE_DATAGRAM_MAGIC);
        buf.push(VOICE_MODE_RELAYED);
        buf.extend_from_slice(origin.as_bytes());
        buf.extend_from_slice(&sequence.to_le_bytes());
        buf.extend_from_slice(&(opus_frame.len() as u16).to_le_bytes());
        buf.extend_from_slice(opus_frame);
        Some(buf)
    }

    /// Decodes a [`VoiceDatagram`], returning `None` if malformed, empty, or oversized.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if !Self::is_voice_datagram(buf) || buf.len() < VOICE_DATAGRAM_DIRECT_HEADER_BYTES {
            return None;
        }
        match buf[4] {
            VOICE_MODE_DIRECT => {
                let sequence = u32::from_le_bytes(buf[5..9].try_into().ok()?);
                let payload_len = u16::from_le_bytes([buf[9], buf[10]]) as usize;
                if payload_len == 0
                    || payload_len > MAX_VOICE_OPUS_BYTES
                    || buf.len() != VOICE_DATAGRAM_DIRECT_HEADER_BYTES + payload_len
                {
                    return None;
                }
                Some(Self::Direct {
                    sequence,
                    opus_frame: buf[VOICE_DATAGRAM_DIRECT_HEADER_BYTES..].to_vec(),
                })
            }
            VOICE_MODE_RELAYED => {
                if buf.len() < VOICE_DATAGRAM_RELAYED_HEADER_BYTES {
                    return None;
                }
                let origin = EndpointId::from_bytes(buf[5..37].try_into().ok()?).ok()?;
                let sequence = u32::from_le_bytes(buf[37..41].try_into().ok()?);
                let payload_len = u16::from_le_bytes([buf[41], buf[42]]) as usize;
                if payload_len == 0
                    || payload_len > MAX_VOICE_OPUS_BYTES
                    || buf.len() != VOICE_DATAGRAM_RELAYED_HEADER_BYTES + payload_len
                {
                    return None;
                }
                Some(Self::Relayed {
                    origin,
                    sequence,
                    opus_frame: buf[VOICE_DATAGRAM_RELAYED_HEADER_BYTES..].to_vec(),
                })
            }
            _ => None,
        }
    }
}

/// Returns `true` if `sender_pos` and `target_pos` are within `max_distance` meters
/// for host-side voice datagram culling.
///
/// When either peer has not yet reported a position, returns `true` so initial
/// frames are not dropped before the first avatar datagram arrives.
pub fn within_voice_range(
    sender_pos: Option<[f32; 3]>,
    target_pos: Option<[f32; 3]>,
    max_distance: f32,
) -> bool {
    if !max_distance.is_finite() || max_distance <= 0.0 {
        return false;
    }
    let (Some(a), Some(b)) = (sender_pos, target_pos) else {
        return true;
    };
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    dist_sq.is_finite() && dist_sq <= max_distance * max_distance
}

/// Computes root-mean-square amplitude of a PCM sample slice.
pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = if s.is_finite() { s as f64 } else { 0.0 };
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Simple RMS voice activity detector with hangover smoothing.
#[derive(Debug, Clone)]
pub struct VadDetector {
    threshold: f32,
    hangover_frames: u8,
    remaining_hangover: u8,
}

impl Default for VadDetector {
    fn default() -> Self {
        Self::new(VAD_RMS_THRESHOLD, VAD_HANGOVER_FRAMES)
    }
}

impl VadDetector {
    pub fn new(threshold: f32, hangover_frames: u8) -> Self {
        Self {
            threshold,
            hangover_frames,
            remaining_hangover: 0,
        }
    }

    /// Evaluates one 20 ms mono frame and returns `true` while speech is active.
    pub fn process_frame(&mut self, pcm: &[f32]) -> bool {
        let rms = compute_rms(pcm);
        if rms >= self.threshold {
            self.remaining_hangover = self.hangover_frames;
            true
        } else if self.remaining_hangover > 0 {
            self.remaining_hangover -= 1;
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self) {
        self.remaining_hangover = 0;
    }
}

/// Result of popping one 20 ms slot from [`PeerJitterBuffer`].
#[derive(Debug, PartialEq, Eq)]
pub enum JitterPop {
    Frame(Vec<u8>),
    Conceal,
    Idle,
}

/// Bounded sequence-ordered per-peer jitter buffer.
#[derive(Debug, Default)]
pub struct PeerJitterBuffer {
    frames: BTreeMap<u32, Vec<u8>>,
    next_seq: Option<u32>,
    primed: bool,
    consecutive_misses: u8,
    last_received: Option<Instant>,
}

impl PeerJitterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an incoming Opus frame at `sequence`, dropping stale or overflow frames.
    pub fn push(&mut self, sequence: u32, opus_frame: Vec<u8>, now: Instant) {
        if opus_frame.is_empty() {
            return;
        }
        self.last_received = Some(now);
        if let Some(expected) = self.next_seq {
            if sequence.wrapping_sub(expected) > (u32::MAX / 2) {
                return;
            }
        }
        self.frames.insert(sequence, opus_frame);
        while self.frames.len() > MAX_JITTER_FRAMES {
            if let Some((&oldest_seq, _)) = self.frames.iter().next() {
                self.frames.remove(&oldest_seq);
                if self.next_seq.is_some_and(|n| n <= oldest_seq) {
                    self.next_seq = Some(oldest_seq.wrapping_add(1));
                }
            }
        }
        if !self.primed && self.frames.len() >= JITTER_PREBUFFER_FRAMES {
            self.primed = true;
            if self.next_seq.is_none() {
                self.next_seq = self.frames.keys().next().copied();
            }
        }
    }

    /// Pops the next frame to decode for this 20 ms tick.
    pub fn pop_next(&mut self) -> JitterPop {
        if !self.primed {
            return JitterPop::Idle;
        }
        let Some(expected) = self.next_seq else {
            self.primed = false;
            return JitterPop::Idle;
        };
        if let Some(frame) = self.frames.remove(&expected) {
            self.next_seq = Some(expected.wrapping_add(1));
            self.consecutive_misses = 0;
            JitterPop::Frame(frame)
        } else if !self.frames.is_empty() && self.consecutive_misses < 2 {
            self.next_seq = Some(expected.wrapping_add(1));
            self.consecutive_misses += 1;
            JitterPop::Conceal
        } else if let Some((&next_available, _)) = self.frames.iter().next() {
            let frame = self.frames.remove(&next_available).unwrap_or_default();
            self.next_seq = Some(next_available.wrapping_add(1));
            self.consecutive_misses = 0;
            JitterPop::Frame(frame)
        } else if self.consecutive_misses < 2 {
            self.consecutive_misses += 1;
            JitterPop::Conceal
        } else {
            self.primed = false;
            self.next_seq = None;
            self.consecutive_misses = 0;
            JitterPop::Idle
        }
    }

    /// Returns `true` if audio arrived recently enough to keep the speaker halo lit.
    pub fn is_recently_active(&self, now: Instant) -> bool {
        self.last_received
            .is_some_and(|t| now.saturating_duration_since(t) <= REMOTE_SPEAKING_TIMEOUT)
    }
}

/// Mixes decoded mono 960-sample peer streams into interleaved stereo `[L, R, ...]`
/// using equal-power panning from [`SpatialAudioParams`].
pub fn mix_spatial_stereo(sources: &[(&[f32], SpatialAudioParams)]) -> Vec<f32> {
    let mut stereo = vec![0.0_f32; VOICE_FRAME_SAMPLES * 2];
    for &(mono, spatial) in sources {
        if spatial.gain <= 1e-5 || !spatial.gain.is_finite() {
            continue;
        }
        let pan = if spatial.pan.is_finite() {
            spatial.pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let left_gain = spatial.gain * ((1.0 - pan) * 0.5).sqrt();
        let right_gain = spatial.gain * ((1.0 + pan) * 0.5).sqrt();

        let n = mono.len().min(VOICE_FRAME_SAMPLES);
        for (i, &sample) in mono.iter().take(n).enumerate() {
            stereo[i * 2] += sample * left_gain;
            stereo[i * 2 + 1] += sample * right_gain;
        }
    }
    for s in &mut stereo {
        *s = s.clamp(-1.0, 1.0);
    }
    stereo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_signal_payload_round_trip_all_variants() {
        let cases = vec![
            VoiceSignalPayload::SdpOffer {
                sdp: "v=0\r\no=- 123 2 IN IP4 127.0.0.1\r\n".to_owned(),
            },
            VoiceSignalPayload::SdpAnswer {
                sdp: "v=0\r\no=- 456 2 IN IP4 127.0.0.1\r\n".to_owned(),
            },
            VoiceSignalPayload::IceCandidate {
                candidate: "candidate:1 1 UDP 2122252543 192.0.2.1 54321 typ host".to_owned(),
                sdp_mid: Some("0".to_owned()),
                sdp_mline_index: Some(0),
            },
            VoiceSignalPayload::IceCandidate {
                candidate: "candidate:2 1 UDP 1686052607 198.51.100.2 60000 typ srflx".to_owned(),
                sdp_mid: None,
                sdp_mline_index: None,
            },
            VoiceSignalPayload::Bye {
                reason: Some("mesh-cap-evicted".to_owned()),
            },
            VoiceSignalPayload::Bye { reason: None },
        ];

        for original in cases {
            let encoded = original.encode().expect("encode payload");
            let decoded = VoiceSignalPayload::decode(&encoded).expect("decode payload");
            assert_eq!(decoded, original);
        }
    }

    #[test]
    fn voice_signal_decode_rejects_malformed_inputs() {
        assert!(VoiceSignalPayload::decode(&[]).is_err());
        assert!(VoiceSignalPayload::decode(&[99, TAG_BYE, 0]).is_err());
        assert!(VoiceSignalPayload::decode(&[SIGNAL_WIRE_VERSION, 0xFF]).is_err());
        assert!(VoiceSignalPayload::decode(&[SIGNAL_WIRE_VERSION, TAG_BYE, 0, 0xAA]).is_err());
    }

    #[test]
    fn spatial_audio_pans_and_attenuates_on_sphere_tangent_plane() {
        let cfg = VoiceConfig::default();
        // Listener standing at north pole (0, 64, 0), up = +Y, facing -Z (identity quat).
        // Right is +X, left is -X.
        let listener = ListenerPose {
            position: [0.0, 64.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
        };

        let near_right = compute_spatial_audio(listener, [4.0, 64.0, 0.0], &cfg, 1.0, false);
        let far_right = compute_spatial_audio(listener, [24.0, 64.0, 0.0], &cfg, 1.0, false);
        let beyond_max = compute_spatial_audio(listener, [60.0, 64.0, 0.0], &cfg, 1.0, false);
        let near_left = compute_spatial_audio(listener, [-4.0, 64.0, 0.0], &cfg, 1.0, false);
        let silenced = compute_spatial_audio(listener, [4.0, 64.0, 0.0], &cfg, 1.0, true);

        assert!(
            near_right.pan > 0.99,
            "expected full right pan, got {}",
            near_right.pan
        );
        assert!(
            near_left.pan < -0.99,
            "expected full left pan, got {}",
            near_left.pan
        );
        assert!(
            near_right.gain > far_right.gain && far_right.gain > 0.0,
            "expected smooth attenuation: near={}, far={}",
            near_right.gain,
            far_right.gain
        );
        assert_eq!(beyond_max.gain, 0.0);
        assert_eq!(silenced.gain, 0.0);
    }

    #[test]
    fn voice_datagram_round_trip_and_validation() {
        let opus = vec![0xF8, 0xFF, 0xFE, 0x10, 0x20];
        let direct = VoiceDatagram::encode_direct(42, &opus).expect("encode direct");
        assert!(VoiceDatagram::is_voice_datagram(&direct));
        assert_eq!(
            VoiceDatagram::decode(&direct),
            Some(VoiceDatagram::Direct {
                sequence: 42,
                opus_frame: opus.clone(),
            })
        );

        let origin = iroh::SecretKey::generate().public();
        let relayed = VoiceDatagram::encode_relayed(&origin, 99, &opus).expect("encode relayed");
        assert!(VoiceDatagram::is_voice_datagram(&relayed));
        assert_eq!(
            VoiceDatagram::decode(&relayed),
            Some(VoiceDatagram::Relayed {
                origin,
                sequence: 99,
                opus_frame: opus,
            })
        );

        // Reject empty and oversized frames.
        assert!(VoiceDatagram::encode_direct(1, &[]).is_none());
        assert!(VoiceDatagram::encode_direct(1, &vec![0u8; MAX_VOICE_OPUS_BYTES + 1]).is_none());
        assert!(VoiceDatagram::encode_relayed(&origin, 1, &[]).is_none());
        assert!(
            VoiceDatagram::encode_relayed(&origin, 1, &vec![0u8; MAX_VOICE_OPUS_BYTES + 1])
                .is_none()
        );

        // Reject truncated or bad magic frames.
        assert!(VoiceDatagram::decode(&[0u8; 48]).is_none());
        assert!(VoiceDatagram::decode(&direct[..direct.len() - 1]).is_none());
    }

    #[test]
    fn within_voice_range_respects_boundaries_and_missing_positions() {
        assert!(within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([48.0, 0.0, 0.0]),
            48.0
        ));
        assert!(!within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([48.1, 0.0, 0.0]),
            48.0
        ));
        assert!(within_voice_range(None, Some([100.0, 0.0, 0.0]), 48.0));
        assert!(!within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([0.0, 0.0, 0.0]),
            0.0
        ));
    }

    #[test]
    fn vad_detector_applies_threshold_and_hangover() {
        let mut vad = VadDetector::new(0.05, 2);
        let silence = vec![0.0_f32; VOICE_FRAME_SAMPLES];
        let speech = vec![0.2_f32; VOICE_FRAME_SAMPLES];

        assert!(!vad.process_frame(&silence));
        assert!(vad.process_frame(&speech));
        // 2 hangover frames stay active after speech stops.
        assert!(vad.process_frame(&silence));
        assert!(vad.process_frame(&silence));
        assert!(!vad.process_frame(&silence));
    }

    #[test]
    fn peer_jitter_buffer_orders_prebuffers_and_conceals() {
        let mut jb = PeerJitterBuffer::new();
        let now = Instant::now();

        // Single frame is not yet primed.
        jb.push(10, vec![1], now);
        assert_eq!(jb.pop_next(), JitterPop::Idle);

        // Out-of-order second frame primes and plays in sequence order.
        jb.push(12, vec![3], now);
        assert_eq!(jb.pop_next(), JitterPop::Frame(vec![1]));
        // Seq 11 is missing -> PLC conceal.
        assert_eq!(jb.pop_next(), JitterPop::Conceal);
        assert_eq!(jb.pop_next(), JitterPop::Frame(vec![3]));
        assert!(jb.is_recently_active(now));
    }

    #[test]
    fn mix_spatial_stereo_applies_equal_power_panning() {
        let mono = vec![0.5_f32; VOICE_FRAME_SAMPLES];
        let right_only = SpatialAudioParams {
            gain: 1.0,
            pan: 1.0,
            distance: 2.0,
            local_dir: [1.0, 0.0, 0.0],
        };
        let stereo = mix_spatial_stereo(&[(&mono, right_only)]);
        assert_eq!(stereo.len(), VOICE_FRAME_SAMPLES * 2);
        assert!(stereo[0].abs() < 1e-5, "left channel should be silent");
        assert!(
            (stereo[1] - 0.5).abs() < 1e-5,
            "right channel should carry full signal"
        );
    }
}
