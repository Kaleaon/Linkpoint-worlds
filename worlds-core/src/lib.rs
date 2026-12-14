//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, and iroh ticket
//! host/join transport, alongside deep-link world invites and passkey
//! DID backup primitives. The Stitch-merged f32 controller/math, the
//! unauthenticated gossip swarm, and the parallel `planet-sync/1`
//! transport were removed in the Dec 13, 2026 consolidation; their
//! genuinely-ahead ideas (version-vector delta sync, gossip tiering,
//! camera/physics-query controller) are recorded in D11 for B2/B3.
//!
//! Design invariants:
//! - Federated DID keys are isolated from Second Life credentials (TPV isolation).
//! - Raw connection tickets and unencrypted DID private keys are never transmitted to a central server.
//! - HTTPS invite URLs place encoded payloads strictly in the URL fragment (`#...`).
//! - User-facing errors and prompts use plain language without protocol jargon.

pub mod backup;
pub mod deeplink;
pub mod identity;
pub mod invite;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod session;
pub mod terrain;
pub mod world_doc;
