//! `worlds-core`: Linkpoint Worlds Rust core runtime.
//!
//! Provides the hybrid remote-WASM + DID-signed local-fallback script runtime:
//! - [`protocol`]: Framed `iroh` wire channels (`MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SCRIPT_RPC`).
//! - [`identity`]: `did:key` Ed25519 signing, BLAKE3 content verification, ownership receipts, and escrow bundles.
//! - [`sandbox`]: Fuel- and memory-limited `wasmi` local fallback sandbox.
//! - [`checkpoint`]: Compact `LoroDoc` checkpoint persistence (excluding 30 Hz ticks).
//! - [`health`]: Non-blocking degraded item health badges with manual reconnect actions.
//! - [`runtime`]: Hybrid runtime orchestrating failover, backoff probing, reconciliation, and escalation/handoffs.

pub mod checkpoint;
pub mod health;
pub mod identity;
pub mod protocol;
pub mod sandbox;
pub mod runtime;
