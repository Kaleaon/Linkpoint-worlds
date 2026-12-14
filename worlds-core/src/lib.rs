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
//!
//! All `LoroDoc` import, export, and commit operations in [`session`] and
//! [`swarm::run_planet_swarm`] are offloaded to a bounded
//! [`crdt_worker::CrdtWorker`] actor running on a dedicated blocking thread so
//! QUIC I/O, gossip polling, and 15–30 Hz avatar frame loops remain responsive
//! during large snapshot operations.

pub mod crdt_worker;
pub mod identity;
pub mod manifold;
pub mod net;
pub mod packet;
pub mod session;
pub mod swarm;
pub mod terrain;
pub mod world_doc;

pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, TryImportError, DEFAULT_COMMAND_CAPACITY,
    DEFAULT_OUTGOING_DIFF_CAPACITY,
};
