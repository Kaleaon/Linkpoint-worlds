# worlds-core

Rust networking and state-sync core for **Linkpoint Worlds** (Track B manifold worlds).

## Architecture

Implements the dual-channel P2P architecture for 1–30 peer serverless personal worlds:

- **Persistent state (`iroh-gossip` + `LoroDoc`)**:
  - `MSG_CRDT_DIFF` (`0x01`): incremental `LoroDoc` deltas and snapshots.
  - `MSG_PRESENCE` (`0x02`): 1–2 Hz coarse presence heartbeat (`EndpointId`, `pos`, `seq`).
  - `MSG_SYNC_REQ` (`0x03`): snapshot request for newly joined peers.
  - High-frequency avatar movement is **never** written into `LoroDoc` or broadcast over gossip.
- **Ephemeral avatar movement (direct `iroh` QUIC unreliable datagrams)**:
  - Dedicated ALPN: `linkpoint-worlds/avatar-dgram/1`.
  - 32-byte little-endian `AvatarPacket` (`pos: [f32; 3]`, `rot: [f32; 4]`, `tick: u32`), well below QUIC minimum MTU (1200 B).
  - Tiered Area-of-Interest (AoI) with deterministic hysteresis (enter/exit Close at 14 m / 16 m; enter/exit Mid at 48 m / 52 m) and `K = 6` max direct peer links:
    - `0–15 m` (`Close`): 20–30 Hz direct datagrams.
    - `15–50 m` (`Mid`): 10 Hz direct datagrams.
    - `50 m+` (`Far`): 1–2 Hz gossip presence only; idle direct links close after a grace period.
  - Monotonic `TickFilter` drops stale or out-of-order datagrams (`pkt.tick <= last_tick`) without blocking newer frames.

## Layout

- `src/mesh_packet.rs` — 32-byte `AvatarPacket` codec, `TickFilter`, and `GossipMessage` framing.
- `src/aoi.rs` — pairwise distance calculation, hysteresis tiering, `K`-peer cap, and grace-period teardown.
- `src/mesh.rs` — live `AvatarMeshNode` wiring `iroh`, `iroh-gossip`, `AVATAR_DATAGRAM_ALPN`, and `LoroDoc`.
- `src/sim.rs` — multi-peer bandwidth scaling model and lossy-link jitter/HOL simulator.
- `src/bin/swarm_bench.rs` — CLI benchmark for 8, 16, and 30 peers plus lossy-link metrics.
- `tests/integration_mesh.rs` — unit, simulation, and live loopback `iroh` + `LoroDoc` integration tests.

## Verify

```sh
cargo test --manifest-path worlds-core/Cargo.toml
cargo run --manifest-path worlds-core/Cargo.toml --bin swarm_bench
```
