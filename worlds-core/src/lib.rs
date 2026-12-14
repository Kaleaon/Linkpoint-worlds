//! `worlds-core`: the canonical Track B core for Linkpoint Worlds.
//!
//! One implementation (DECISIONS D11): f64 manifold math and seeded
//! terrain matching the B0 Kotlin vectors, the 48 B avatar packet, the
//! Loro world document with host-side admission, and iroh ticket
//! host/join transport, plus the hardened P2P lifecycle (`direct`) and
//! multi-peer gossip sync (`swarm`) modules.

pub mod direct;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod swarm;
pub mod terrain;
pub mod world_doc;
