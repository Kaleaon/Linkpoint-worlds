//! Linkpoint Worlds core: Loro CRDT sync, iroh-gossip swarm, identity,
//! deep-link invite, and passkey DID backup primitives.
//!
//! Design invariants:
//! - Federated DID keys are isolated from Second Life credentials (TPV isolation).
//! - Raw connection tickets and unencrypted DID private keys are never transmitted to a central server.
//! - HTTPS invite URLs place encoded payloads strictly in the URL fragment (`#...`).
//! - User-facing errors and prompts use plain language without protocol jargon.

pub mod backup;
pub mod crdt;
pub mod deeplink;
pub mod identity;
pub mod invite;
pub mod session;
pub mod swarm;
pub mod sync;

pub use crdt::WorldCrdt;
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};
