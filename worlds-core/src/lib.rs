//! Core networking and CRDT synchronization primitives for Linkpoint Worlds.
//!
//! All `LoroDoc` import, export, and commit operations are offloaded to a
//! bounded [`crdt_worker::CrdtWorker`] actor running on a dedicated blocking
//! thread so QUIC I/O, gossip polling, and 15–30 Hz avatar frame loops remain
//! responsive during large snapshot operations.

pub mod crdt_worker;
pub mod session;
pub mod swarm;

pub use crdt_worker::{
    CrdtHandle, CrdtWorker, CrdtWorkerConfig, TryImportError, DEFAULT_COMMAND_CAPACITY,
    DEFAULT_OUTGOING_DIFF_CAPACITY,
};
