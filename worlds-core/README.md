# worlds-core

Rust core for Linkpoint Worlds: Loro CRDT schema and direct QUIC stream sync
with `iroh-gossip`, plus interactive UGC split execution (local 30–60 Hz
deterministic prediction, spherical manifold kinematics, unreliable QUIC
datagram transform reconciliation, and rate-limited/batched asynchronous
remote WASM RPCs).

Spec: [../docs/LOCAL-PREDICTION-ASYNC-WASM.md](../docs/LOCAL-PREDICTION-ASYNC-WASM.md)

## Modules

- `src/crdt.rs`, `src/sync.rs`, `src/swarm.rs`, `src/main.rs` — Loro CRDT
  schema, direct QUIC stream snapshot sync with version vectors, and
  `iroh-gossip` planet swarm.
- `src/abi.rs` — Exact `#[repr(C)]` ABI boundary between local 30–60 Hz
  simulation loops and asynchronous remote WASM RPCs.
- `src/manifest.rs` — Two-layer item manifest separating signed local
  behavior descriptors from remote WASM endpoints, with provenance &
  federated licensing verification and <= 2 Hz RPC rate-cap admission.
- `src/manifold.rs` — `f64` spherical planet gravity and parallel-transport
  orientation math (pole-safe, camera-relative `f32` projection).
- `src/prediction.rs` — Non-blocking 30–60 Hz vehicle & combat HUD local
  predictor, 128-tick rollback ring buffer, deterministic replay, exponential
  visual smoothing, and `LoroDoc` zero-write guard.
- `src/datagram.rs` — 84-byte little-endian `ItemTransformDatagram` codec
  and `WorldHostReconciler` (sender-bound authentication, stale drop).
- `src/remote_wasm.rs` — Per-item rate limiter, RPC batcher, simulated RTT
  async transport, and `OfflineLocal` circuit breaker.
- `tests/acceptance_tests.rs` — Automated ABI, provenance, 40/120/220 ms RTT
  latency benchmarks, 1,000-buyer load test, rollback reconciliation, and
  offline degradation verification.
- `tests/sync_integration.rs` — Direct QUIC stream CRDT snapshot sync
  integration tests.

## Verify

```sh
bash worlds-core/verify.sh
```
