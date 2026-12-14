//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, and iroh ticket
//! host/join transport.
//!
//! Also includes the hardened 1-to-1 P2P lifecycle module (`direct`) and
//! multi-peer `iroh-gossip` lifecycle/delta-sync module (`swarm`).

pub mod direct;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod swarm;
pub mod terrain;
pub mod world_doc;
