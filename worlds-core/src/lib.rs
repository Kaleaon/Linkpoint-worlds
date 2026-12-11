//! Core identity, deep-link invite, and passkey DID backup primitives for Linkpoint Worlds.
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
pub mod session;
