//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, iroh ticket host/join
//! transport, and the hybrid remote-WASM + DID-signed local-fallback
//! script runtime:
//! - [`manifold`], [`terrain`], [`packet`], [`world_doc`], [`net`]: canonical Track B core.
//! - [`identity`]: persistent federated identity + on-disk state (B2) and `did:key` Ed25519 signing, BLAKE3 content verification, ownership receipts, and escrow bundles.
//! - [`protocol`]: framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`).
//! - [`sandbox`]: fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.

pub mod checkpoint;
pub mod health;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod protocol;
pub mod runtime;
pub mod sandbox;
pub mod terrain;
pub mod world_doc;
