# `worlds-core`

Rust core crate for Linkpoint Worlds (Track B manifold networking & CRDT sync), implementing hardened 1-to-1 P2P (`iroh` + `loro`) and multi-peer swarm (`iroh-gossip`) lifecycle management.

## Modules

- **`worlds_core::direct`** (Section 6 — 1-to-1 P2P):
  - Preserves `ALPN = b"planet-mvp/1"`, 32-byte `AvatarPacket` wire format, and `LoroDoc` (`world`, `props`) schema.
  - `run_host` / `run_host_with_endpoint`: accepts reconnecting peers in a loop and exits cleanly when `endpoint.accept()` returns `None`.
  - `run_join` / `run_join_with_endpoint`: reconnects with bounded exponential backoff reusing the cached `EndpointTicket`, preserves local edits buffered while disconnected, and emits `DirectStatus` updates.
  - `run_session` / `run_datagram_loop`: coordinates `crdt_writer`, `crdt_reader`, `edit_sim`, and datagram send/recv with a shared `CancellationToken`, propagating transport errors and tearing down all sibling tasks cleanly.
- **`worlds_core::swarm`** (Section 7 — `iroh-gossip` swarm):
  - Preserves `PLANET_TOPIC`, `MSG_CRDT_DIFF`, `MSG_AVATAR_POS`, `MSG_SYNC_REQ`, 64-byte `AvatarFrame` payload format, and `LoroDoc` schema.
  - Multi-peer bootstrap (`join <ticket1> [ticket2 ...]`) and dynamic peer tracking via `Event::NeighborUp` / `Event::NeighborDown`.
  - Surfaces outbound `broadcast` errors, `Event::Lagged`, and stream termination through `SwarmStatus`, triggering delta resync on lag and bounded rejoin on disconnect.
  - Single-responder delta sync: `MSG_SYNC_REQ` carries requester `EndpointId`, retry `attempt`, and Loro `VersionVector`. Only the elected responder (lowest active `EndpointId`, rotating on timeout retry) replies with `ExportMode::updates(&vv)`.

## Running & Testing

```bash
cd worlds-core
cargo test
```

CLI proofs:

```bash
# 1-to-1 P2P
cargo run --bin planet_mvp -- host
cargo run --bin planet_mvp -- join <ticket>

# Multi-peer gossip swarm
cargo run --bin planet_gossip_mvp -- host
cargo run --bin planet_gossip_mvp -- join <ticket1> [ticket2 ...]
```
