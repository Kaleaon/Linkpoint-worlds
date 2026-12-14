//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, and iroh ticket
//! host/join transport. The Stitch-merged f32 controller/math, the
//! unauthenticated gossip swarm, and the parallel `planet-sync/1`
//! transport were removed in the Dec 13, 2026 consolidation; their
//! genuinely-ahead ideas (version-vector delta sync, gossip tiering,
//! camera/physics-query controller) are recorded in D11 for B2/B3.

pub mod datagram;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod terrain;
pub mod voice;
pub mod world_doc;

pub use datagram::{AvatarDatagram, AvatarFlags, AVATAR_DATAGRAM_BYTES};
pub use voice::{
    compute_spatial_audio, read_voice_signal_frame, send_voice_signal, send_voice_signals,
    AdmittedPeers, IncomingVoiceSignal, ListenerPose, LocalMicState, PeerVoiceState,
    SpatialAudioParams, VoiceConfig, VoiceConnectionStatus, VoiceSession, VoiceSignalPayload,
    VoiceSignalingHandler, VoiceSignalingMetrics, VoiceState, DEFAULT_MAX_SIGNAL_BYTES,
    DEFAULT_MAX_VOICE_PEERS, VOICE_SIGNAL_ALPN,
};
