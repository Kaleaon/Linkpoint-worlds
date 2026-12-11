//! `worlds-core` — Hardened P2P lifecycle and gossip sync for Linkpoint Worlds.
//!
//! - [`direct`]: Section 6 1-to-1 P2P networking (`iroh` + `loro` live CRDT diffs + avatar datagrams)
//!   with reconnecting host accept loop, bounded exponential-backoff joiner, and coordinated
//!   `CancellationToken` task teardown.
//! - [`swarm`]: Section 7 multi-peer `iroh-gossip` swarm with multi-peer bootstrap/failover,
//!   lifecycle event handling (`NeighborUp`, `NeighborDown`, `Lagged`, stream termination),
//!   and single-responder delta sync using Loro `VersionVector`.

pub mod direct;
pub mod swarm;
