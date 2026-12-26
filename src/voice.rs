//! Off-render-thread QUIC-Opus spatial voice engine for the Bevy desktop client.
//!
//! - Audio capture (`cpal`), voice activity detection (VAD), Opus encoding/decoding (`opus1`),
//!   per-peer jitter buffering, and stereo spatial mixing run exclusively on a dedicated
//!   `voice-audio-worker` OS thread off the Bevy render thread.
//! - Uses `worlds_core::voice::{LocalMicState, VoiceConfig, VoiceConnectionStatus, ListenerPose,
//!   SpatialAudioParams, compute_spatial_audio}` and `worlds_core::PeerSafetyStore` so desktop
//!   spatial panning, distance attenuation, default-muted privacy, and peer mutes/blocks match
//!   the shared `worlds-core` contract.
//! - Strictly isolated to `iroh` Ed25519 peer identities; never references Second Life voice
//!   servers or credentials and never writes voice frames into `LoroDoc`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use opus1::{Application, Bitrate, Channels, OpusDecoder, OpusEncoder, SampleRate};
use tokio::sync::mpsc as tokio_mpsc;
use worlds_core::voice::{
    compute_spatial_audio, ListenerPose, LocalMicState, SpatialAudioParams, VoiceConfig,
    VoiceConnectionStatus,
};
use worlds_core::{parse_ed25519_key, PeerSafetyStore};

use crate::protocol::MAX_VOICE_OPUS_BYTES;

/// Canonical Opus sample rate (48 kHz).
pub const VOICE_SAMPLE_RATE: u32 = 48_000;

/// 20 ms mono frame size at 48 kHz (`48_000 * 0.020 = 960`).
pub const VOICE_FRAME_SAMPLES: usize = 960;

/// Duration of one Opus voice frame.
pub const VOICE_FRAME_DURATION: Duration = Duration::from_millis(20);

/// Default Opus VoIP target bitrate (32 kbps).
pub const VOICE_BITRATE_BPS: u32 = 32_000;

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

/// Recomputes `LocalMicState::transmitting` matching `worlds_core::voice::LocalMicState`.
pub fn recompute_local_transmitting(mic: &mut LocalMicState, status: &VoiceConnectionStatus) {
    let can_capture = matches!(
        status,
        VoiceConnectionStatus::Connected | VoiceConnectionStatus::Connecting
    );
    mic.transmitting = mic.voice_enabled
        && can_capture
        && !mic.muted
        && !mic.deafened
        && (!mic.push_to_talk || mic.ptt_active)
        && mic.vad_active;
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

/// Pure-Rust Opus VoIP encoder (48 kHz mono, 20 ms frames).
pub struct OpusVoiceEncoder {
    encoder: OpusEncoder,
    packet_buf: [u8; MAX_VOICE_OPUS_BYTES],
}

impl OpusVoiceEncoder {
    pub fn new() -> Result<Self> {
        let mut encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
            .map_err(|e| anyhow!("init Opus encoder: {e}"))?;
        if let Some(bps) = std::num::NonZeroU32::new(VOICE_BITRATE_BPS) {
            encoder.set_bitrate(Bitrate::BitsPerSecond(bps));
        }
        Ok(Self {
            encoder,
            packet_buf: [0u8; MAX_VOICE_OPUS_BYTES],
        })
    }

    /// Encodes a 960-sample (20 ms @ 48 kHz mono) f32 PCM frame into an Opus packet.
    pub fn encode_frame(&mut self, pcm_960: &[f32]) -> Result<Vec<u8>> {
        anyhow::ensure!(
            pcm_960.len() == VOICE_FRAME_SAMPLES,
            "expected {VOICE_FRAME_SAMPLES} PCM samples, got {}",
            pcm_960.len()
        );
        let len = self
            .encoder
            .encode(pcm_960, VOICE_FRAME_SAMPLES, &mut self.packet_buf)
            .map_err(|e| anyhow!("Opus encode failed: {e}"))?;
        Ok(self.packet_buf[..len].to_vec())
    }
}

/// Pure-Rust Opus mono decoder with packet-loss concealment (PLC).
pub struct OpusVoiceDecoder {
    decoder: OpusDecoder,
}

impl OpusVoiceDecoder {
    pub fn new() -> Result<Self> {
        let decoder = OpusDecoder::new(SampleRate::Hz48000, Channels::Mono)
            .map_err(|e| anyhow!("init Opus decoder: {e}"))?;
        Ok(Self { decoder })
    }

    /// Decodes a single Opus packet into a 960-sample mono f32 PCM frame.
    pub fn decode_frame(&mut self, opus_packet: &[u8]) -> Result<Vec<f32>> {
        let mut out = vec![0.0_f32; VOICE_FRAME_SAMPLES];
        let decoded = self
            .decoder
            .decode(opus_packet, VOICE_FRAME_SAMPLES, &mut out)
            .map_err(|e| anyhow!("Opus decode failed: {e}"))?;
        out.truncate(decoded);
        if out.len() < VOICE_FRAME_SAMPLES {
            out.resize(VOICE_FRAME_SAMPLES, 0.0);
        }
        Ok(out)
    }

    /// Generates a 20 ms packet-loss concealment frame when a datagram is dropped.
    pub fn conceal_frame(&mut self) -> Vec<f32> {
        let mut out = vec![0.0_f32; VOICE_FRAME_SAMPLES];
        let _ = self.decoder.decode(&[], VOICE_FRAME_SAMPLES, &mut out);
        out
    }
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

/// Result of popping one 20 ms slot from [`PeerJitterBuffer`].
#[derive(Debug, PartialEq, Eq)]
pub enum JitterPop {
    Frame(Vec<u8>),
    Conceal,
    Idle,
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
            // Drop packets older than the already-played sequence (wrapping-aware).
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
            // Single missing packet while newer frames exist: request PLC and advance.
            self.next_seq = Some(expected.wrapping_add(1));
            self.consecutive_misses += 1;
            JitterPop::Conceal
        } else if let Some((&next_available, _)) = self.frames.iter().next() {
            // Resync to the earliest available buffered frame after a burst gap.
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

/// Downmixes interleaved multi-channel input to mono and resamples linearly to 48 kHz.
pub fn resample_to_mono_48k(input: &[f32], in_rate: u32, in_channels: usize) -> Vec<f32> {
    if input.is_empty() || in_rate == 0 || in_channels == 0 {
        return Vec::new();
    }
    let frames = input.len() / in_channels;
    if frames == 0 {
        return Vec::new();
    }
    let mut mono = Vec::with_capacity(frames);
    let inv_ch = 1.0 / (in_channels as f32);
    for frame in input.chunks_exact(in_channels) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum * inv_ch);
    }
    if in_rate == VOICE_SAMPLE_RATE {
        return mono;
    }
    let out_frames = ((frames as u64 * VOICE_SAMPLE_RATE as u64) / in_rate as u64).max(1) as usize;
    let ratio = (in_rate as f64) / (VOICE_SAMPLE_RATE as f64);
    let mut out = Vec::with_capacity(out_frames);
    let last_idx = frames - 1;
    for i in 0..out_frames {
        let src_pos = i as f64 * ratio;
        let idx = (src_pos.floor() as usize).min(last_idx);
        let next = (idx + 1).min(last_idx);
        let frac = (src_pos - idx as f64) as f32;
        out.push(mono[idx] * (1.0 - frac) + mono[next] * frac);
    }
    out
}

/// Resamples interleaved 48 kHz stereo PCM to the output device's sample rate and channel count.
pub fn resample_stereo_from_48k(
    stereo_48k: &[f32],
    out_rate: u32,
    out_channels: usize,
) -> Vec<f32> {
    if stereo_48k.len() < 2 || out_rate == 0 || out_channels == 0 {
        return Vec::new();
    }
    let in_frames = stereo_48k.len() / 2;
    let out_frames = if out_rate == VOICE_SAMPLE_RATE {
        in_frames
    } else {
        ((in_frames as u64 * out_rate as u64) / VOICE_SAMPLE_RATE as u64).max(1) as usize
    };
    let ratio = (VOICE_SAMPLE_RATE as f64) / (out_rate as f64);
    let last_idx = in_frames - 1;
    let mut out = Vec::with_capacity(out_frames * out_channels);
    for i in 0..out_frames {
        let src_pos = i as f64 * ratio;
        let idx = (src_pos.floor() as usize).min(last_idx);
        let next = (idx + 1).min(last_idx);
        let frac = (src_pos - idx as f64) as f32;
        let l = stereo_48k[idx * 2] * (1.0 - frac) + stereo_48k[next * 2] * frac;
        let r = stereo_48k[idx * 2 + 1] * (1.0 - frac) + stereo_48k[next * 2 + 1] * frac;
        match out_channels {
            1 => out.push((l + r) * 0.5),
            2 => {
                out.push(l);
                out.push(r);
            }
            ch => {
                out.push(l);
                out.push(r);
                out.extend(std::iter::repeat_n(0.0, ch - 2));
            }
        }
    }
    out
}

enum WorkerCmd {
    UpdateMic(LocalMicState),
    UpdateSpatial(HashMap<u8, SpatialAudioParams>),
    RemoteVoice {
        peer_slot: u8,
        sequence: u32,
        opus_frame: Vec<u8>,
    },
    RemovePeer(u8),
    SelectInputDevice(Option<String>),
    RetryAudio,
    Shutdown,
}

enum WorkerEvent {
    StatusChanged(VoiceConnectionStatus),
    DevicesEnumerated {
        devices: Vec<String>,
        selected: Option<String>,
    },
    VadChanged(bool),
    ActiveSpeakers(HashSet<u8>),
}

/// Bevy-friendly controller for the dedicated off-render-thread QUIC-Opus voice engine.
///
/// Starts in muted mode by default (`LocalMicState::default()`) so microphone audio
/// never leaks unexpectedly.
pub struct VoiceEngine {
    config: VoiceConfig,
    safety: Arc<PeerSafetyStore>,
    status: VoiceConnectionStatus,
    local_mic: LocalMicState,
    available_devices: Vec<String>,
    locally_muted_slots: HashSet<u8>,
    peer_spatial: HashMap<u8, SpatialAudioParams>,
    active_speakers: HashSet<u8>,
    cmd_tx: Option<Mutex<std_mpsc::Sender<WorkerCmd>>>,
    event_rx: Option<Mutex<std_mpsc::Receiver<WorkerEvent>>>,
    shutdown_flag: Arc<AtomicBool>,
    worker_handle: Option<JoinHandle<()>>,
}

impl VoiceEngine {
    /// Starts the voice engine and spawns its dedicated `voice-audio-worker` OS thread
    /// off the Bevy render thread.
    pub fn start(outbound_tx: tokio_mpsc::UnboundedSender<(u32, Vec<u8>)>) -> Self {
        let (cmd_tx, cmd_rx) = std_mpsc::channel::<WorkerCmd>();
        let (event_tx, event_rx) = std_mpsc::channel::<WorkerEvent>();
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown_flag);

        let worker_handle = std::thread::Builder::new()
            .name("voice-audio-worker".into())
            .spawn(move || {
                run_audio_worker(cmd_rx, event_tx, outbound_tx, worker_shutdown);
            })
            .ok();

        Self {
            config: VoiceConfig::default(),
            safety: Arc::new(PeerSafetyStore::new()),
            status: VoiceConnectionStatus::Connecting,
            local_mic: LocalMicState::default(),
            available_devices: Vec::new(),
            locally_muted_slots: HashSet::new(),
            peer_spatial: HashMap::new(),
            active_speakers: HashSet::new(),
            cmd_tx: Some(Mutex::new(cmd_tx)),
            event_rx: Some(Mutex::new(event_rx)),
            shutdown_flag,
            worker_handle,
        }
    }

    /// Creates a headless `VoiceEngine` without hardware audio streams (ideal for unit tests).
    pub fn new_headless() -> Self {
        Self {
            config: VoiceConfig::default(),
            safety: Arc::new(PeerSafetyStore::new()),
            status: VoiceConnectionStatus::Connected,
            local_mic: LocalMicState::default(),
            available_devices: vec!["Default Mic".to_string(), "USB Headset".to_string()],
            locally_muted_slots: HashSet::new(),
            peer_spatial: HashMap::new(),
            active_speakers: HashSet::new(),
            cmd_tx: None,
            event_rx: None,
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            worker_handle: None,
        }
    }

    pub fn config(&self) -> &VoiceConfig {
        &self.config
    }

    pub fn safety_store(&self) -> &Arc<PeerSafetyStore> {
        &self.safety
    }

    pub fn local_mic(&self) -> &LocalMicState {
        &self.local_mic
    }

    pub fn status(&self) -> &VoiceConnectionStatus {
        &self.status
    }

    pub fn available_input_devices(&self) -> &[String] {
        &self.available_devices
    }

    pub fn peer_spatial(&self, peer_slot: u8) -> Option<SpatialAudioParams> {
        self.peer_spatial.get(&peer_slot).copied()
    }

    pub fn is_peer_speaking(&self, peer_slot: u8) -> bool {
        !self.local_mic.deafened && self.active_speakers.contains(&peer_slot)
    }

    pub fn toggle_mute(&mut self) -> bool {
        let next = !self.local_mic.muted;
        self.set_muted(next);
        next
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.local_mic.muted = muted;
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    pub fn toggle_deafen(&mut self) -> bool {
        let next = !self.local_mic.deafened;
        self.set_deafened(next);
        next
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        self.local_mic.deafened = deafened;
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        if deafened {
            for sp in self.peer_spatial.values_mut() {
                sp.gain = 0.0;
            }
            self.active_speakers.clear();
            self.push_spatial_to_worker();
        }
        self.push_mic_to_worker();
    }

    pub fn toggle_push_to_talk(&mut self) -> bool {
        let next = !self.local_mic.push_to_talk;
        self.set_push_to_talk(next);
        next
    }

    pub fn set_push_to_talk(&mut self, enabled: bool) {
        self.local_mic.push_to_talk = enabled;
        if !enabled {
            self.local_mic.ptt_active = false;
        }
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    pub fn set_ptt_active(&mut self, active: bool) {
        if self.local_mic.ptt_active == active {
            return;
        }
        self.local_mic.ptt_active = active;
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    pub fn set_vad_active(&mut self, vad_active: bool) {
        self.local_mic.vad_active = vad_active;
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    /// Cycles through enumerated audio input devices without disconnecting the session.
    pub fn cycle_input_device(&mut self) -> Option<String> {
        if self.available_devices.is_empty() {
            return None;
        }
        let next_idx = match &self.local_mic.input_device_id {
            Some(current) => self
                .available_devices
                .iter()
                .position(|d| d == current)
                .map(|idx| (idx + 1) % self.available_devices.len())
                .unwrap_or(0),
            None => 0,
        };
        let chosen = self.available_devices[next_idx].clone();
        self.local_mic.input_device_id = Some(chosen.clone());
        self.send_worker_cmd(WorkerCmd::SelectInputDevice(Some(chosen.clone())));
        Some(chosen)
    }

    /// Toggles local mute for a specific remote peer, syncing with [`PeerSafetyStore`]
    /// when `peer_id` is a valid `iroh` Ed25519 key.
    pub fn toggle_peer_mute(&mut self, peer_slot: u8, peer_id: Option<&str>) -> bool {
        let now_muted = !self.is_peer_muted(peer_slot, peer_id);
        if now_muted {
            self.locally_muted_slots.insert(peer_slot);
            self.active_speakers.remove(&peer_slot);
            if let Some(sp) = self.peer_spatial.get_mut(&peer_slot) {
                sp.gain = 0.0;
            }
        } else {
            self.locally_muted_slots.remove(&peer_slot);
        }
        if let Some(id) = peer_id.and_then(parse_peer_id) {
            if now_muted {
                self.safety.mute_peer(id);
            } else {
                self.safety.unmute_peer(id);
            }
        }
        self.push_spatial_to_worker();
        now_muted
    }

    /// Blocks a peer in [`PeerSafetyStore`] so their voice is immediately silenced.
    pub fn block_peer(&mut self, peer_slot: u8, peer_id: &str) -> bool {
        let Some(id) = parse_peer_id(peer_id) else {
            return false;
        };
        self.safety.block_peer(id);
        self.locally_muted_slots.insert(peer_slot);
        self.active_speakers.remove(&peer_slot);
        if let Some(sp) = self.peer_spatial.get_mut(&peer_slot) {
            sp.gain = 0.0;
        }
        self.push_spatial_to_worker();
        true
    }

    /// Returns `true` if the peer is muted locally or muted/blocked in [`PeerSafetyStore`].
    pub fn is_peer_muted(&self, peer_slot: u8, peer_id: Option<&str>) -> bool {
        if self.locally_muted_slots.contains(&peer_slot) {
            return true;
        }
        peer_id
            .and_then(parse_peer_id)
            .is_some_and(|id| self.safety.is_chat_or_voice_suppressed(id))
    }

    pub fn report_permission_denied(&mut self) {
        self.status = VoiceConnectionStatus::PermissionDenied;
        self.local_mic.muted = true;
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    pub fn report_degraded(&mut self, reason: impl Into<String>) {
        self.status = VoiceConnectionStatus::Degraded {
            reason: reason.into(),
        };
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    /// Retries audio initialization after permission denial or hardware failure without
    /// disconnecting the world session.
    pub fn retry_audio(&mut self) {
        self.local_mic.voice_enabled = true;
        if self.cmd_tx.is_some() {
            self.status = VoiceConnectionStatus::Connecting;
            self.send_worker_cmd(WorkerCmd::RetryAudio);
        } else {
            self.status = VoiceConnectionStatus::Connected;
        }
        recompute_local_transmitting(&mut self.local_mic, &self.status);
        self.push_mic_to_worker();
    }

    /// Forwards an incoming remote Opus frame to the audio worker thread after enforcing
    /// deafen and [`PeerSafetyStore`] mute/block guardrails.
    pub fn ingest_remote_voice(
        &mut self,
        peer_slot: u8,
        peer_id: Option<&str>,
        sequence: u32,
        opus_frame: Vec<u8>,
    ) -> bool {
        if opus_frame.is_empty() || self.local_mic.deafened || !self.local_mic.voice_enabled {
            return false;
        }
        if self.is_peer_muted(peer_slot, peer_id) {
            return false;
        }
        if self.cmd_tx.is_some() {
            self.send_worker_cmd(WorkerCmd::RemoteVoice {
                peer_slot,
                sequence,
                opus_frame,
            });
        } else {
            self.active_speakers.insert(peer_slot);
        }
        true
    }

    /// Recomputes curved tangent-plane 3D spatial audio parameters for all remote peers
    /// via `worlds_core::voice::compute_spatial_audio` and pushes them to the audio worker.
    pub fn update_spatial(
        &mut self,
        listener: ListenerPose,
        peers: &[(u8, Option<&str>, [f32; 3])],
    ) {
        let mut next_spatial = HashMap::with_capacity(peers.len());
        let deafened = self.local_mic.deafened || !self.local_mic.voice_enabled;
        for &(slot, peer_id, pos) in peers {
            let silenced = deafened || self.is_peer_muted(slot, peer_id);
            let params = compute_spatial_audio(listener, pos, &self.config, 1.0, silenced);
            next_spatial.insert(slot, params);
        }
        self.peer_spatial = next_spatial;
        self.push_spatial_to_worker();
    }

    pub fn remove_peer(&mut self, peer_slot: u8) {
        self.peer_spatial.remove(&peer_slot);
        self.active_speakers.remove(&peer_slot);
        self.locally_muted_slots.remove(&peer_slot);
        self.send_worker_cmd(WorkerCmd::RemovePeer(peer_slot));
    }

    /// Drains non-blocking status/VAD/speaker updates from the dedicated audio worker thread.
    pub fn poll_worker_events(&mut self) {
        let mut drained = Vec::new();
        if let Some(rx_lock) = &self.event_rx {
            if let Ok(rx) = rx_lock.lock() {
                while let Ok(ev) = rx.try_recv() {
                    drained.push(ev);
                }
            }
        }
        for ev in drained {
            match ev {
                WorkerEvent::StatusChanged(status) => {
                    if matches!(status, VoiceConnectionStatus::PermissionDenied) {
                        self.local_mic.muted = true;
                    }
                    self.status = status;
                    recompute_local_transmitting(&mut self.local_mic, &self.status);
                }
                WorkerEvent::DevicesEnumerated { devices, selected } => {
                    self.available_devices = devices;
                    if self.local_mic.input_device_id.is_none() {
                        self.local_mic.input_device_id = selected;
                    }
                }
                WorkerEvent::VadChanged(vad_active) => {
                    self.local_mic.vad_active = vad_active;
                    recompute_local_transmitting(&mut self.local_mic, &self.status);
                }
                WorkerEvent::ActiveSpeakers(speakers) => {
                    if self.local_mic.deafened {
                        self.active_speakers.clear();
                    } else {
                        self.active_speakers = speakers;
                    }
                }
            }
        }
    }

    fn send_worker_cmd(&self, cmd: WorkerCmd) {
        if let Some(tx_lock) = &self.cmd_tx {
            if let Ok(tx) = tx_lock.lock() {
                let _ = tx.send(cmd);
            }
        }
    }

    fn push_mic_to_worker(&self) {
        self.send_worker_cmd(WorkerCmd::UpdateMic(self.local_mic.clone()));
    }

    fn push_spatial_to_worker(&self) {
        self.send_worker_cmd(WorkerCmd::UpdateSpatial(self.peer_spatial.clone()));
    }
}

impl Drop for VoiceEngine {
    fn drop(&mut self) {
        self.shutdown_flag.store(true, Ordering::Relaxed);
        if let Some(tx_lock) = self.cmd_tx.take() {
            if let Ok(tx) = tx_lock.lock() {
                let _ = tx.send(WorkerCmd::Shutdown);
            }
        }
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

fn parse_peer_id(raw: &str) -> Option<iroh::EndpointId> {
    parse_ed25519_key(raw)
        .ok()
        .or_else(|| raw.parse::<iroh::EndpointId>().ok())
}

struct PeerAudioStream {
    jitter: PeerJitterBuffer,
    decoder: OpusVoiceDecoder,
}

struct AudioHardware {
    _input_stream: Option<Stream>,
    _output_stream: Option<Stream>,
    capture_buf: Arc<Mutex<VecDeque<f32>>>,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
    output_rate: u32,
    output_channels: usize,
    status: VoiceConnectionStatus,
    devices: Vec<String>,
    selected_device: Option<String>,
}

fn classify_audio_error(err_msg: &str) -> VoiceConnectionStatus {
    let lower = err_msg.to_ascii_lowercase();
    if lower.contains("permission") || lower.contains("denied") || lower.contains("access") {
        VoiceConnectionStatus::PermissionDenied
    } else {
        VoiceConnectionStatus::Degraded {
            reason: err_msg.to_string(),
        }
    }
}

fn init_audio_hardware(preferred_input: Option<&str>) -> AudioHardware {
    let capture_buf = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
        VOICE_FRAME_SAMPLES * 8,
    )));
    let playback_buf = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
        VOICE_FRAME_SAMPLES * 16,
    )));

    let host = cpal::default_host();
    let mut devices = Vec::new();
    let mut chosen_input = None;

    if let Ok(input_devices) = host.input_devices() {
        for dev in input_devices {
            let name = dev
                .description()
                .ok()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|| "Unknown Mic".to_string());
            if preferred_input.is_some_and(|pref| pref == name) {
                chosen_input = Some((name.clone(), dev));
            }
            devices.push(name);
        }
    }

    if chosen_input.is_none() {
        if let Some(default_in) = host.default_input_device() {
            let name = default_in
                .description()
                .ok()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|| "Default Mic".to_string());
            if !devices.contains(&name) {
                devices.push(name.clone());
            }
            chosen_input = Some((name, default_in));
        }
    }

    let mut selected_device = None;
    let mut input_err: Option<String> = None;
    let input_stream = match chosen_input {
        Some((name, dev)) => {
            selected_device = Some(name);
            match build_input_stream(&dev, Arc::clone(&capture_buf)) {
                Ok(stream) => match stream.play() {
                    Ok(()) => Some(stream),
                    Err(e) => {
                        input_err = Some(format!("microphone play error: {e}"));
                        None
                    }
                },
                Err(e) => {
                    input_err = Some(format!("microphone unavailable: {e}"));
                    None
                }
            }
        }
        None => {
            input_err = Some("no microphone device found".to_string());
            None
        }
    };

    let mut output_rate = VOICE_SAMPLE_RATE;
    let mut output_channels = 2usize;
    let mut output_err: Option<String> = None;
    let output_stream = match host.default_output_device() {
        Some(dev) => match build_output_stream(&dev, Arc::clone(&playback_buf)) {
            Ok((stream, rate, ch)) => {
                output_rate = rate;
                output_channels = ch;
                match stream.play() {
                    Ok(()) => Some(stream),
                    Err(e) => {
                        output_err = Some(format!("speaker play error: {e}"));
                        None
                    }
                }
            }
            Err(e) => {
                output_err = Some(format!("audio output unavailable: {e}"));
                None
            }
        },
        None => {
            output_err = Some("no audio output device found".to_string());
            None
        }
    };

    let status = match (input_err, output_err) {
        (None, None) => VoiceConnectionStatus::Connected,
        (Some(in_e), None) => classify_audio_error(&in_e),
        (None, Some(out_e)) => VoiceConnectionStatus::Degraded { reason: out_e },
        (Some(in_e), Some(out_e)) => classify_audio_error(&format!("{in_e}; {out_e}")),
    };

    AudioHardware {
        _input_stream: input_stream,
        _output_stream: output_stream,
        capture_buf,
        playback_buf,
        output_rate,
        output_channels,
        status,
        devices,
        selected_device,
    }
}

fn build_input_stream(
    device: &cpal::Device,
    capture_buf: Arc<Mutex<VecDeque<f32>>>,
) -> Result<Stream> {
    let supported = device
        .default_input_config()
        .map_err(|e| anyhow!("default input config: {e}"))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let in_rate = config.sample_rate;
    let in_channels = config.channels as usize;
    let err_fn = |err| eprintln!("[VOICE] input stream error: {err}");

    let push_samples = move |mono_48k: Vec<f32>, buf: &Arc<Mutex<VecDeque<f32>>>| {
        if let Ok(mut q) = buf.lock() {
            q.extend(mono_48k);
            let max_cap = VOICE_FRAME_SAMPLES * 10;
            while q.len() > max_cap {
                q.pop_front();
            }
        }
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| {
                let mono = resample_to_mono_48k(data, in_rate, in_channels);
                push_samples(mono, &capture_buf);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                let floats: Vec<f32> = data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                let mono = resample_to_mono_48k(&floats, in_rate, in_channels);
                push_samples(mono, &capture_buf);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _| {
                let floats: Vec<f32> = data
                    .iter()
                    .map(|&s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0)
                    .collect();
                let mono = resample_to_mono_48k(&floats, in_rate, in_channels);
                push_samples(mono, &capture_buf);
            },
            err_fn,
            None,
        )?,
        other => anyhow::bail!("unsupported input sample format: {other:?}"),
    };
    Ok(stream)
}

fn build_output_stream(
    device: &cpal::Device,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
) -> Result<(Stream, u32, usize)> {
    let supported = device
        .default_output_config()
        .map_err(|e| anyhow!("default output config: {e}"))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let out_rate = config.sample_rate;
    let out_channels = config.channels as usize;
    let err_fn = |err| eprintln!("[VOICE] output stream error: {err}");

    let stream = match sample_format {
        SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                if let Ok(mut q) = playback_buf.lock() {
                    for slot in data.iter_mut() {
                        *slot = q.pop_front().unwrap_or(0.0);
                    }
                } else {
                    data.fill(0.0);
                }
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            config,
            move |data: &mut [i16], _| {
                if let Ok(mut q) = playback_buf.lock() {
                    for slot in data.iter_mut() {
                        let s = q.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
                        *slot = (s * i16::MAX as f32) as i16;
                    }
                } else {
                    data.fill(0);
                }
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            config,
            move |data: &mut [u16], _| {
                if let Ok(mut q) = playback_buf.lock() {
                    for slot in data.iter_mut() {
                        let s = q.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
                        *slot = ((s * 0.5 + 0.5) * u16::MAX as f32) as u16;
                    }
                } else {
                    data.fill(u16::MAX / 2);
                }
            },
            err_fn,
            None,
        )?,
        other => anyhow::bail!("unsupported output sample format: {other:?}"),
    };
    Ok((stream, out_rate, out_channels))
}

fn run_audio_worker(
    cmd_rx: std_mpsc::Receiver<WorkerCmd>,
    event_tx: std_mpsc::Sender<WorkerEvent>,
    outbound_tx: tokio_mpsc::UnboundedSender<(u32, Vec<u8>)>,
    shutdown_flag: Arc<AtomicBool>,
) {
    let mut encoder = match OpusVoiceEncoder::new() {
        Ok(enc) => enc,
        Err(err) => {
            let _ = event_tx.send(WorkerEvent::StatusChanged(
                VoiceConnectionStatus::Degraded {
                    reason: format!("Opus encoder init failed: {err}"),
                },
            ));
            return;
        }
    };

    let mut hw = init_audio_hardware(None);
    let _ = event_tx.send(WorkerEvent::DevicesEnumerated {
        devices: hw.devices.clone(),
        selected: hw.selected_device.clone(),
    });
    let _ = event_tx.send(WorkerEvent::StatusChanged(hw.status.clone()));

    let mut local_mic = LocalMicState::default();
    let mut vad = VadDetector::default();
    let mut last_vad = false;
    let mut tx_sequence: u32 = 1;
    let mut spatial_map: HashMap<u8, SpatialAudioParams> = HashMap::new();
    let mut peer_streams: HashMap<u8, PeerAudioStream> = HashMap::new();
    let mut last_speakers: HashSet<u8> = HashSet::new();

    while !shutdown_flag.load(Ordering::Relaxed) {
        let tick_start = Instant::now();

        // Drain all pending control commands without blocking.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCmd::UpdateMic(mic) => {
                    local_mic = mic;
                    if local_mic.muted || local_mic.deafened {
                        vad.reset();
                        if last_vad {
                            last_vad = false;
                            let _ = event_tx.send(WorkerEvent::VadChanged(false));
                        }
                    }
                }
                WorkerCmd::UpdateSpatial(map) => {
                    spatial_map = map;
                }
                WorkerCmd::RemoteVoice {
                    peer_slot,
                    sequence,
                    opus_frame,
                } => {
                    if !local_mic.deafened && local_mic.voice_enabled {
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            peer_streams.entry(peer_slot)
                        {
                            if let Ok(decoder) = OpusVoiceDecoder::new() {
                                e.insert(PeerAudioStream {
                                    jitter: PeerJitterBuffer::new(),
                                    decoder,
                                });
                            }
                        }
                        if let Some(stream) = peer_streams.get_mut(&peer_slot) {
                            stream.jitter.push(sequence, opus_frame, tick_start);
                        }
                    }
                }
                WorkerCmd::RemovePeer(slot) => {
                    peer_streams.remove(&slot);
                    spatial_map.remove(&slot);
                }
                WorkerCmd::SelectInputDevice(dev_name) => {
                    hw = init_audio_hardware(dev_name.as_deref());
                    let _ = event_tx.send(WorkerEvent::DevicesEnumerated {
                        devices: hw.devices.clone(),
                        selected: hw.selected_device.clone(),
                    });
                    let _ = event_tx.send(WorkerEvent::StatusChanged(hw.status.clone()));
                }
                WorkerCmd::RetryAudio => {
                    let preferred = local_mic.input_device_id.clone();
                    hw = init_audio_hardware(preferred.as_deref());
                    let _ = event_tx.send(WorkerEvent::DevicesEnumerated {
                        devices: hw.devices.clone(),
                        selected: hw.selected_device.clone(),
                    });
                    let _ = event_tx.send(WorkerEvent::StatusChanged(hw.status.clone()));
                }
                WorkerCmd::Shutdown => return,
            }
        }

        // 1. Capture -> VAD -> Opus encode -> QUIC datagram channel.
        let mut captured_frame: Option<Vec<f32>> = None;
        if let Ok(mut q) = hw.capture_buf.lock() {
            if q.len() >= VOICE_FRAME_SAMPLES {
                let frame: Vec<f32> = q.drain(..VOICE_FRAME_SAMPLES).collect();
                captured_frame = Some(frame);
            }
        }
        if let Some(frame) = captured_frame {
            let vad_now = if local_mic.muted || local_mic.deafened || !local_mic.voice_enabled {
                vad.reset();
                false
            } else {
                vad.process_frame(&frame)
            };
            if vad_now != last_vad {
                last_vad = vad_now;
                let _ = event_tx.send(WorkerEvent::VadChanged(vad_now));
            }
            let mut effective_mic = local_mic.clone();
            effective_mic.vad_active = vad_now;
            recompute_local_transmitting(&mut effective_mic, &hw.status);
            if effective_mic.transmitting {
                if let Ok(opus_bytes) = encoder.encode_frame(&frame) {
                    let _ = outbound_tx.send((tx_sequence, opus_bytes));
                    tx_sequence = tx_sequence.wrapping_add(1);
                }
            }
        }

        // 2. Jitter buffer -> Opus decode -> 3D spatial stereo mix -> speaker output.
        let mut decoded_sources: Vec<(Vec<f32>, SpatialAudioParams)> = Vec::new();
        let mut current_speakers = HashSet::new();
        if !local_mic.deafened && local_mic.voice_enabled {
            for (&slot, stream) in &mut peer_streams {
                if stream.jitter.is_recently_active(tick_start) {
                    current_speakers.insert(slot);
                }
                let pcm = match stream.jitter.pop_next() {
                    JitterPop::Frame(opus) => stream.decoder.decode_frame(&opus).ok(),
                    JitterPop::Conceal => Some(stream.decoder.conceal_frame()),
                    JitterPop::Idle => None,
                };
                if let Some(samples) = pcm {
                    let spatial = spatial_map
                        .get(&slot)
                        .copied()
                        .unwrap_or(SpatialAudioParams {
                            distance: 0.0,
                            gain: 1.0,
                            pan: 0.0,
                            local_dir: [0.0, 0.0, 1.0],
                        });
                    decoded_sources.push((samples, spatial));
                }
            }
        }

        if current_speakers != last_speakers {
            last_speakers = current_speakers.clone();
            let _ = event_tx.send(WorkerEvent::ActiveSpeakers(current_speakers));
        }

        if !decoded_sources.is_empty() {
            let refs: Vec<(&[f32], SpatialAudioParams)> = decoded_sources
                .iter()
                .map(|(pcm, sp)| (pcm.as_slice(), *sp))
                .collect();
            let stereo_48k = mix_spatial_stereo(&refs);
            let out_samples =
                resample_stereo_from_48k(&stereo_48k, hw.output_rate, hw.output_channels);
            if let Ok(mut q) = hw.playback_buf.lock() {
                q.extend(out_samples);
                let max_out = (hw.output_rate as usize / 5) * hw.output_channels;
                while q.len() > max_out {
                    q.pop_front();
                }
            }
        }

        let elapsed = tick_start.elapsed();
        if elapsed < VOICE_FRAME_DURATION {
            std::thread::sleep(VOICE_FRAME_DURATION - elapsed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_encoder_and_decoder_round_trip_20ms_tone() {
        let mut enc = OpusVoiceEncoder::new().expect("create opus encoder");
        let mut dec = OpusVoiceDecoder::new().expect("create opus decoder");

        // Feed a few 20 ms 440 Hz sine wave frames so Opus converges.
        let mut last_decoded = Vec::new();
        for frame_idx in 0..5 {
            let pcm: Vec<f32> = (0..VOICE_FRAME_SAMPLES)
                .map(|i| {
                    let t = (frame_idx * VOICE_FRAME_SAMPLES + i) as f32 / VOICE_SAMPLE_RATE as f32;
                    (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4
                })
                .collect();
            let packet = enc.encode_frame(&pcm).expect("encode opus frame");
            assert!(!packet.is_empty() && packet.len() <= MAX_VOICE_OPUS_BYTES);
            last_decoded = dec.decode_frame(&packet).expect("decode opus frame");
            assert_eq!(last_decoded.len(), VOICE_FRAME_SAMPLES);
        }
        assert!(
            compute_rms(&last_decoded) > 0.05,
            "decoded 440 Hz tone should have audible energy"
        );
    }

    #[test]
    fn local_mic_state_transitions_and_default_muted_privacy() {
        let mut engine = VoiceEngine::new_headless();
        // Starts muted by default.
        assert!(engine.local_mic().muted);
        assert!(!engine.local_mic().deafened);
        assert!(!engine.local_mic().transmitting);

        // Even with VAD active, muted mic never transmits.
        engine.set_vad_active(true);
        assert!(!engine.local_mic().transmitting);

        // Unmuting enables transmission in open-mic mode when VAD is active.
        assert!(!engine.toggle_mute());
        assert!(engine.local_mic().transmitting);

        // Enabling Push-to-Talk halts transmission until PTT key is held.
        assert!(engine.toggle_push_to_talk());
        assert!(!engine.local_mic().transmitting);
        engine.set_ptt_active(true);
        assert!(engine.local_mic().transmitting);
        engine.set_ptt_active(false);
        assert!(!engine.local_mic().transmitting);

        // Deafen halts transmission even when PTT is held.
        engine.set_ptt_active(true);
        assert!(engine.local_mic().transmitting);
        assert!(engine.toggle_deafen());
        assert!(!engine.local_mic().transmitting);

        // Permission denial forces mute & degrades cleanly; retry restores Connected.
        engine.report_permission_denied();
        assert_eq!(*engine.status(), VoiceConnectionStatus::PermissionDenied);
        assert!(engine.local_mic().muted);
        assert!(!engine.local_mic().transmitting);

        engine.retry_audio();
        assert_eq!(*engine.status(), VoiceConnectionStatus::Connected);

        // Input device cycling works across available devices.
        let d1 = engine.cycle_input_device();
        let d2 = engine.cycle_input_device();
        assert_eq!(d1.as_deref(), Some("Default Mic"));
        assert_eq!(d2.as_deref(), Some("USB Headset"));
    }

    #[test]
    fn peer_safety_store_and_spatial_panning_are_enforced() {
        let mut engine = VoiceEngine::new_headless();
        let peer_id = iroh::SecretKey::from_bytes(&[9u8; 32]).public().to_string();

        let listener = ListenerPose {
            position: [0.0, 32.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
        };
        // Peer standing 4m to the right (+X).
        engine.update_spatial(listener, &[(1, Some(&peer_id), [4.0, 32.0, 0.0])]);
        let sp = engine.peer_spatial(1).expect("spatial params computed");
        assert!(sp.gain > 0.0);
        assert!(sp.pan > 0.9, "speaker on +X should pan right: {}", sp.pan);

        let mono = vec![0.5_f32; VOICE_FRAME_SAMPLES];
        let stereo = mix_spatial_stereo(&[(&mono, sp)]);
        let left_energy: f32 = stereo.iter().step_by(2).map(|v| v.abs()).sum();
        let right_energy: f32 = stereo.iter().skip(1).step_by(2).map(|v| v.abs()).sum();
        assert!(
            right_energy > left_energy * 5.0,
            "right channel should dominate when speaker is on the right"
        );

        // Muting the peer via VoiceEngine updates PeerSafetyStore and drops incoming frames.
        assert!(engine.toggle_peer_mute(1, Some(&peer_id)));
        assert!(engine.is_peer_muted(1, Some(&peer_id)));
        assert!(!engine.ingest_remote_voice(1, Some(&peer_id), 1, vec![0xF8, 0x01]));
        engine.update_spatial(listener, &[(1, Some(&peer_id), [4.0, 32.0, 0.0])]);
        assert_eq!(engine.peer_spatial(1).unwrap().gain, 0.0);

        // Unmuting restores ingestion; blocking suppresses again.
        assert!(!engine.toggle_peer_mute(1, Some(&peer_id)));
        assert!(engine.ingest_remote_voice(1, Some(&peer_id), 2, vec![0xF8, 0x01]));
        assert!(engine.block_peer(1, &peer_id));
        assert!(!engine.ingest_remote_voice(1, Some(&peer_id), 3, vec![0xF8, 0x01]));
    }

    #[test]
    fn jitter_buffer_orders_frames_and_conceals_single_drop() {
        let mut jb = PeerJitterBuffer::new();
        let now = Instant::now();
        assert_eq!(jb.pop_next(), JitterPop::Idle);

        // Push out-of-order frames 1 and 3 (frame 2 dropped).
        jb.push(3, vec![3], now);
        assert_eq!(jb.pop_next(), JitterPop::Idle); // waiting for prebuffer
        jb.push(1, vec![1], now);

        assert_eq!(jb.pop_next(), JitterPop::Frame(vec![1]));
        assert_eq!(jb.pop_next(), JitterPop::Conceal);
        assert_eq!(jb.pop_next(), JitterPop::Frame(vec![3]));
    }
}
