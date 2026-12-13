# worlds-core

Core Rust runtime modules for Linkpoint Worlds: Loro CRDT schema & direct QUIC stream sync with `iroh-gossip`, plus zero-external-dependency hybrid client prediction and resilient remote WASM fallback modules.
Hybrid prediction & resilience specification: [../docs/HYBRID-WASM-RESILIENCE.md](../docs/HYBRID-WASM-RESILIENCE.md).

## Modules

- `crdt`, `swarm`, `sync` — Loro CRDT world schema, `iroh-gossip` planet swarm messaging, and direct QUIC stream CRDT snapshot sync with version vectors.
- `blake3` — spec-compliant pure-Rust BLAKE3 hashing, keyed MAC, and XOF stream
  generation for content-addressed encrypted blobs and integrity checks.
- `manifold` — double-precision (`f64`) parallel-transport math for
  `Sphere`, `Ring`, and `Flat` manifolds (shortest-arc alignment, tangent-
  plane velocity projection, pole-flip-free traversal).
- `prediction` — local kinematic prediction for vehicles and interactive
  shells with bounded input ring buffer and smooth authoritative remote
  WASM state reconciliation.
- `wasm_session` — Split-Execution remote WASM latency/timeout state
  machine (`50 ms` target RTT, `150 ms` soft degradation, `500 ms` hard
  timeout), signed read-only local shell mode with safe avatar dismount,
  non-blocking plain-language status badges, exponential-backoff reconnect,
  and manual retry.
- `session_keys` — short-lived decryption key manager with proactive
  renewal at 75% key lifetime, retry backoff, and recovery messaging.
- `encrypted_cache` — bounded local disk cache storing **only** encrypted
  ciphertext blobs keyed by BLAKE3 hash with LRU eviction, raw `.glb`/`.fbx`
  disk-write rejection guard, and RAM-only `RamMeshBuffer` decryption
  (zeroized on drop).
- `asset_loader` — encrypted UGC streaming loader with immediate
  bounding-box/low-poly placeholder rendering, progress indicator, and
  smooth swap to RAM-decrypted meshes.

## Verify

```sh
bash worlds-core/verify.sh
```

Runs `cargo test --all-targets` and `cargo test --doc`.
