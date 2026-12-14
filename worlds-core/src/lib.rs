//! `worlds-core`: engine-agnostic manifold locomotion/camera math, Loro CRDT
//! schema, and direct QUIC stream sync with iroh-gossip for Linkpoint Worlds.

pub mod controller;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod terrain;
pub mod world_doc;
pub mod crdt;
pub mod math;
pub mod report;
pub mod safety;
pub mod session;
pub mod swarm;
pub mod sync;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::{SceneProp, WorldCrdt};
pub use math::{Quat, Vec2, Vec3};
pub use report::{deliver_report_http, ReportCategory, ReportTargetType, SignedAbuseReport};
pub use safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
pub use session::{AbuseReportRequest, RenderedAvatar, WorldSession};
pub use swarm::{
    start_planet_swarm, start_planet_swarm_with_safety, AvatarFrame, ChatFrame, SwarmHandle,
    SwarmMetrics, SwarmRole, VoiceFrame, DEPRECATED_MSG_SYNC_REQ, MSG_AVATAR_POS, MSG_CHAT,
    MSG_CRDT_DIFF, MSG_VOICE, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
