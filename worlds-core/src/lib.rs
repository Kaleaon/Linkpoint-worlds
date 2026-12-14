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

pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod report;
pub mod safety;
pub mod session;
pub mod terrain;
pub mod world_doc;

pub use report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use session::{AbuseReportRequest, ChatFrame, RenderedAvatar, VoiceFrame, WorldSession};
pub use world_doc::SceneProp;
