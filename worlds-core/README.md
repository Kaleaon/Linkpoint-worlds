# worlds-core

Rust core crate for Linkpoint Worlds implementing the canonical Track B core (DECISIONS D11), the shared encrypted base blob, per-viewer key envelope, and volatile-RAM forensic watermarking pipeline, plus hybrid client prediction and resilient remote WASM fallback modules (DECISIONS D19; specification: [../docs/HYBRID-WASM-RESILIENCE.md](../docs/HYBRID-WASM-RESILIENCE.md)).

## Architecture

- **Single encrypted base blob (`src/blob.rs`)**: `CreatorUploadPipeline` encrypts each UGC `.glb` mesh once with a random 32-byte Content Encryption Key (ChaCha20-Poly1305), computes a perceptual 3D geometry hash, signs the canonical header and ciphertext with the creator's Ed25519 `did:key`, and derives a single shared BLAKE3 `AssetHash`.
- **CRDT scene compatibility (`src/crdt.rs`)**: `WorldCrdt` uses `loro::LoroDoc` and `LoroTree` (`"scene"` tree) with the single shared `"asset_hash"` metadata field so all peers fetch the exact same content-addressed blob.
- **Content-addressed P2P caching (`src/p2p_blobs.rs`)**: `IrohBlobsSwarm` serves the encrypted base blob from the origin once and from peer caches thereafter (O(1) origin bulk egress; 93.75% hit rate at 16 viewers, 99.90% at 1,000 viewers). `EncryptedDiskBlobCache` stores only encrypted `.encblob` files under partitioned `cache/federated/blobs/` (TPV isolation; never plaintext `.glb` or `.fbx`).
- **Short-lived per-viewer key & watermark envelope (`src/envelope.rs`)**: `LicenseAuthority` wraps the CEK under each viewer's ephemeral X25519 session key (ECDH + HKDF-SHA256 + ChaCha20-Poly1305), attaches a compact `WatermarkPatch` tied to the viewer DID and buyer receipt, signs with the authority DID, and enforces `< 4 KB` envelope size (`< 0.1%` of bulk mesh bandwidth).
- **Volatile-RAM decryption & forensic watermarking (`src/loader.rs`, `src/watermark.rs`, `src/glb.rs`)**: `ClientAssetLoader` verifies the BLAKE3 hash and creator DID signature *before* decrypting, decrypts exclusively in `Zeroizing<Vec<u8>>` RAM, embeds an imperceptible spread-spectrum geometric/UV micro-shift watermark (`<= 1e-4` displacement) before GPU upload, and drops/zeroizes plaintext immediately. `extract_watermark` recovers the 128-bit viewer/buyer identifier with CRC-16 validation from ripped GPU vertex buffers.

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

## Verify

```sh
bash worlds-core/verify.sh
cargo test --manifest-path worlds-core/Cargo.toml
cargo run --release --manifest-path worlds-core/Cargo.toml --example benchmark_p2p_egress
```
