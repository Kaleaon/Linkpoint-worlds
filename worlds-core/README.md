# `worlds-core`

Rust networking, state-sync, and encrypted asset core for **Linkpoint Worlds** (Track B manifold worlds, per [../docs/ARCHITECTURE.md](../docs/ARCHITECTURE.md) and DECISIONS D11), implementing host-gated signed build intents, permissions & Loro undo, hardened 1-to-1 P2P (`iroh` + `loro`) and multi-peer swarm (`iroh-gossip`) lifecycle management alongside the dual-channel AoI avatar mesh, shared encrypted base blob, per-viewer key envelope, and volatile-RAM forensic watermarking pipeline, hybrid client prediction and resilient remote WASM fallback modules (DECISIONS D20; specification: [../docs/HYBRID-WASM-RESILIENCE.md](../docs/HYBRID-WASM-RESILIENCE.md)), plus interactive UGC split execution (DECISIONS D21: local 30–60 Hz deterministic prediction, unreliable QUIC datagram transform reconciliation, and rate-limited/batched asynchronous remote WASM RPCs).

## Networking & Sync Modules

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

## What it implements

### Host-gated signed intents, permissions & Loro undo

- **Cryptographic DID identity (`src/identity.rs`)**: Ed25519 `did:key:z...`
  encoding/decoding and domain-separated signing/verification.
- **Access control & Second Life-style permissions (`src/permissions.rs`)**:
  - World-level `Role` (`Host`, `Moderator`, `Builder`, `Visitor`, `Banned`),
    default `VisitorRules`, DID-to-role map, and named builder groups.
  - Per-object `PermissionFlags` bitmask (`PERM_COPY`, `PERM_MODIFY`,
    `PERM_TRANSFER`, `PERM_LOCKED`).
  - Parcel and chunk-level `TerrainEditPolicy` (`HostOnly`, `Builders`,
    `Group`, `AllowedDids`, `Anyone`).
- **Loro CRDT schema (`src/crdt.rs`)**:
  - `world` map stores `seed`, `gen_version`, `manifold`, `radius`, `host_did`,
    visitor rules, DID-to-role map, and full `WorldPolicy`.
  - `scene` tree stores `asset_hash`, atomic LWW binary transforms (`pos` 12B,
    `rot` 16B, `scale` 12B), `creator_did`, `owner_did`, optional `group_id`,
    and `permissions`.
  - `terrain` map stores sparse 16×16×16 voxel chunk deltas keyed by `"cx,cy,cz"`.
  - `return_notices` map records host-signed bulk object return receipts.
- **Host-gated signed intents & SFU delegation (`src/protocol.rs`, `src/authority.rs`)**:
  - Non-host peers sign build mutations as `SignedIntentEnvelope` (`MSG_BUILD_INTENT`)
    instead of broadcasting raw `MSG_CRDT_DIFF`.
  - `HostAuthority` verifies sender DID signature, checks world policy, object
    permissions, and parcel terrain rules, commits valid intents with `"remote:"`
    origin tags, and broadcasts host-signed `SignedDiffEnvelope` (`MSG_CRDT_DIFF`).
  - `DiffVerifier` verifies host or SFU-delegated signatures (via `DelegationToken`
    when visitor count > 30) on every incoming `MSG_CRDT_DIFF` **before** calling
    `doc.import`.
  - `HostAuthority::return_objects_for_owner` bulk-deletes all objects owned by a
    target visitor DID and emits a signed `ObjectReturnNotice` preserving provenance.
- **Loro `UndoManager` & optimistic preview rollback (`src/undo.rs`)**:
  - `BuildUndoController` pairs `WorldCrdt` with `loro::UndoManager`, groups
    multi-tick drags and multi-voxel brush strokes into single undoable transactions,
    and excludes `"remote:"` commits from other peers.
  - `ClientBuildSession` manages optimistic local previews, rolls back cleanly on
    host rejection or timeout, and emits signed inverse/redo intents on `undo()`/`redo()`.
- **Hardened networking loops (`src/session.rs`)**:
  - `run_session` (1-to-1 P2P) and `run_planet_swarm` (multi-peer gossip) both
    enforce signature verification before `doc.import` while keeping ephemeral
    20–30 Hz `AvatarPacket` / `AvatarFrame` traffic strictly outside `WorldCrdt`
    and intent signing.

### Dual-Channel P2P Avatar Mesh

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

### Encrypted Asset Distribution & Forensic Watermarking

- **Single encrypted base blob (`src/blob.rs`)**: `CreatorUploadPipeline` encrypts each UGC `.glb` mesh once with a random 32-byte Content Encryption Key (ChaCha20-Poly1305), computes a perceptual 3D geometry hash, signs the canonical header and ciphertext with the creator's Ed25519 `did:key`, and derives a single shared BLAKE3 `AssetHash`.
- **CRDT scene compatibility (`src/crdt.rs`)**: `WorldCrdt` uses `loro::LoroDoc` and `LoroTree` (`"scene"` tree) with the single shared `"asset_hash"` metadata field so all peers fetch the exact same content-addressed blob.
- **Content-addressed P2P caching (`src/p2p_blobs.rs`)**: `IrohBlobsSwarm` serves the encrypted base blob from the origin once and from peer caches thereafter (O(1) origin bulk egress; 93.75% hit rate at 16 viewers, 99.90% at 1,000 viewers). `EncryptedDiskBlobCache` stores only encrypted `.encblob` files under partitioned `cache/federated/blobs/` (TPV isolation; never plaintext `.glb` or `.fbx`).
- **Short-lived per-viewer key & watermark envelope (`src/envelope.rs`)**: `LicenseAuthority` wraps the CEK under each viewer's ephemeral X25519 session key (ECDH + HKDF-SHA256 + ChaCha20-Poly1305), attaches a compact `WatermarkPatch` tied to the viewer DID and buyer receipt, signs with the authority DID, and enforces `< 4 KB` envelope size (`< 0.1%` of bulk mesh bandwidth).
- **Volatile-RAM decryption & forensic watermarking (`src/loader.rs`, `src/watermark.rs`, `src/glb.rs`)**: `ClientAssetLoader` verifies the BLAKE3 hash and creator DID signature *before* decrypting, decrypts exclusively in `Zeroizing<Vec<u8>>` RAM, embeds an imperceptible spread-spectrum geometric/UV micro-shift watermark (`<= 1e-4` displacement) before GPU upload, and drops/zeroizes plaintext immediately. `extract_watermark` recovers the 128-bit viewer/buyer identifier with CRC-16 validation from ripped GPU vertex buffers.

### Interactive UGC Split Execution ([`../docs/LOCAL-PREDICTION-ASYNC-WASM.md`](../docs/LOCAL-PREDICTION-ASYNC-WASM.md))

- **`src/abi.rs`**: Exact `#[repr(C)]` ABI boundary between local 30–60 Hz simulation loops and asynchronous remote WASM RPCs.
- **`src/manifest.rs`**: Two-layer item manifest separating signed local behavior descriptors from remote WASM endpoints, with provenance & federated licensing verification and <= 2 Hz RPC rate-cap admission.
- **`src/manifold.rs`**: `f64` spherical planet gravity and parallel-transport orientation math (pole-safe, camera-relative `f32` projection).
- **`src/prediction.rs`**: Non-blocking 30–60 Hz vehicle & combat HUD local predictor, 128-tick rollback ring buffer, deterministic replay, exponential visual smoothing, and `LoroDoc` zero-write guard.
- **`src/datagram.rs`**: 84-byte little-endian `ItemTransformDatagram` codec and `WorldHostReconciler` (sender-bound authentication, stale drop), alongside the 48-byte `AvatarDatagram` codec.
- **`src/remote_wasm.rs`**: Per-item rate limiter, RPC batcher, simulated RTT async transport, and `OfflineLocal` circuit breaker.
- **`tests/acceptance_tests.rs`**: Automated ABI, provenance, 40/120/220 ms RTT latency benchmarks, 1,000-buyer load test, rollback reconciliation, and offline degradation verification.

## Hybrid Client Prediction & WASM Resilience Modules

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

## Layout

- `src/mesh_packet.rs` — 32-byte `AvatarPacket` codec, `TickFilter`, and `GossipMessage` framing.
- `src/aoi.rs` — pairwise distance calculation, hysteresis tiering, `K`-peer cap, and grace-period teardown.
- `src/mesh.rs` — live `AvatarMeshNode` wiring `iroh`, `iroh-gossip`, `AVATAR_DATAGRAM_ALPN`, and `LoroDoc`.
- `src/sim.rs` — multi-peer bandwidth scaling model and lossy-link jitter/HOL simulator.
- `src/bin/swarm_bench.rs` — CLI benchmark for 8, 16, and 30 peers plus lossy-link metrics.
- `tests/integration_mesh.rs` — unit, simulation, and live loopback `iroh` + `LoroDoc` integration tests.

## Running & Testing

```sh
bash worlds-core/verify.sh
cargo test -p worlds-core
cargo test --manifest-path worlds-core/Cargo.toml
cargo run --manifest-path worlds-core/Cargo.toml --bin swarm_bench
cargo run --release --manifest-path worlds-core/Cargo.toml --example benchmark_p2p_egress
```

CLI proofs:

```bash
# 1-to-1 P2P
cargo run -p worlds-core --bin planet_mvp -- host
cargo run -p worlds-core --bin planet_mvp -- join <ticket>

# Multi-peer gossip swarm
cargo run -p worlds-core --bin planet_gossip_mvp -- host
cargo run -p worlds-core --bin planet_gossip_mvp -- join <ticket1> [ticket2 ...]
```
