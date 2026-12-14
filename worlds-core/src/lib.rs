//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, iroh ticket
//! host/join transport, and federated DID identity, deep-link invite,
//! and passkey backup primitives.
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
