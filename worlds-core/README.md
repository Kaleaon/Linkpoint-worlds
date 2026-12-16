# worlds-core

Rust core crate for Linkpoint Worlds implementing:

- **Canonical Track B core**: `f64` spherical manifold & seeded terrain (`src/manifold.rs`, `src/terrain.rs`), 48-byte avatar packet (`src/packet.rs`), Loro world document with admission & bounded `CrdtWorker` actor (`src/world_doc.rs`, `src/crdt_worker.rs`), and `iroh` ticket host/join transport (`src/net.rs`, `src/session.rs`, `src/identity.rs`).
- **Encrypted asset & forensic watermarking pipeline**: shared encrypted base blob, per-viewer key envelope, and volatile-RAM forensic watermarking.
- **Interactive UGC split execution**: local 30–60 Hz deterministic prediction, spherical manifold kinematics, unreliable QUIC datagram transform reconciliation, and rate-limited/batched asynchronous remote WASM RPCs (spec: [../docs/LOCAL-PREDICTION-ASYNC-WASM.md](../docs/LOCAL-PREDICTION-ASYNC-WASM.md)).

## Architecture

### Encrypted Blobs, Key Envelopes & Watermarking

- **Single encrypted base blob (`src/blob.rs`)**: `CreatorUploadPipeline` encrypts each UGC `.glb` mesh once with a random 32-byte Content Encryption Key (ChaCha20-Poly1305), computes a perceptual 3D geometry hash, signs the canonical header and ciphertext with the creator's Ed25519 `did:key`, and derives a single shared BLAKE3 `AssetHash`.
- **CRDT scene compatibility (`src/crdt.rs`)**: `WorldCrdt` uses `loro::LoroDoc` and `LoroTree` (`"scene"` tree) with the single shared `"asset_hash"` metadata field so all peers fetch the exact same content-addressed blob.
- **Content-addressed P2P caching (`src/p2p_blobs.rs`)**: `IrohBlobsSwarm` serves the encrypted base blob from the origin once and from peer caches thereafter (O(1) origin bulk egress; 93.75% hit rate at 16 viewers, 99.90% at 1,000 viewers). `EncryptedDiskBlobCache` stores only encrypted `.encblob` files under partitioned `cache/federated/blobs/` (TPV isolation; never plaintext `.glb` or `.fbx`).
- **Short-lived per-viewer key & watermark envelope (`src/envelope.rs`)**: `LicenseAuthority` wraps the CEK under each viewer's ephemeral X25519 session key (ECDH + HKDF-SHA256 + ChaCha20-Poly1305), attaches a compact `WatermarkPatch` tied to the viewer DID and buyer receipt, signs with the authority DID, and enforces `< 4 KB` envelope size (`< 0.1%` of bulk mesh bandwidth).
- **Volatile-RAM decryption & forensic watermarking (`src/loader.rs`, `src/watermark.rs`, `src/glb.rs`)**: `ClientAssetLoader` verifies the BLAKE3 hash and creator DID signature *before* decrypting, decrypts exclusively in `Zeroizing<Vec<u8>>` RAM, embeds an imperceptible spread-spectrum geometric/UV micro-shift watermark (`<= 1e-4` displacement) before GPU upload, and drops/zeroizes plaintext immediately. `extract_watermark` recovers the 128-bit viewer/buyer identifier with CRC-16 validation from ripped GPU vertex buffers.

### Local 30–60 Hz Prediction & Async Remote WASM

- `src/abi.rs` — Exact `#[repr(C)]` ABI boundary between local 30–60 Hz simulation loops and asynchronous remote WASM RPCs.
- `src/manifest.rs` — Two-layer item manifest separating signed local behavior descriptors from remote WASM endpoints, with provenance & federated licensing verification and <= 2 Hz RPC rate-cap admission.
- `src/manifold.rs` — `f64` spherical planet gravity and parallel-transport orientation math (pole-safe, camera-relative `f32` projection).
- `src/prediction.rs` — Non-blocking 30–60 Hz vehicle & combat HUD local predictor, 128-tick rollback ring buffer, deterministic replay, exponential visual smoothing, and `LoroDoc` zero-write guard.
- `src/datagram.rs` — 84-byte little-endian `ItemTransformDatagram` codec and `WorldHostReconciler` (sender-bound authentication, stale drop).
- `src/remote_wasm.rs` — Per-item rate limiter, RPC batcher, simulated RTT async transport, and `OfflineLocal` circuit breaker.
- `tests/acceptance_tests.rs` — Automated ABI, provenance, 40/120/220 ms RTT latency benchmarks, 1,000-buyer load test, rollback reconciliation, and offline degradation verification.

## Verify

```sh
cargo test -p worlds-core --locked
cargo run --release -p worlds-core --example benchmark_p2p_egress
```
