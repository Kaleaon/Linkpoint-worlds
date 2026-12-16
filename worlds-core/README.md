# worlds-core

Rust core crate for Linkpoint Worlds implementing the shared encrypted base blob, per-viewer key envelope, and volatile-RAM forensic watermarking pipeline.

## Architecture

- **Single encrypted base blob (`src/blob.rs`)**: `CreatorUploadPipeline` encrypts each UGC `.glb` mesh once with a random 32-byte Content Encryption Key (ChaCha20-Poly1305), computes a perceptual 3D geometry hash, signs the canonical header and ciphertext with the creator's Ed25519 `did:key`, and derives a single shared BLAKE3 `AssetHash`.
- **CRDT scene compatibility (`src/crdt.rs`)**: `WorldCrdt` uses `loro::LoroDoc` and `LoroTree` (`"scene"` tree) with the single shared `"asset_hash"` metadata field so all peers fetch the exact same content-addressed blob.
- **Content-addressed P2P caching (`src/p2p_blobs.rs`)**: `IrohBlobsSwarm` serves the encrypted base blob from the origin once and from peer caches thereafter (O(1) origin bulk egress; 93.75% hit rate at 16 viewers, 99.90% at 1,000 viewers). `EncryptedDiskBlobCache` stores only encrypted `.encblob` files under partitioned `cache/federated/blobs/` (TPV isolation; never plaintext `.glb` or `.fbx`).
- **Short-lived per-viewer key & watermark envelope (`src/envelope.rs`)**: `LicenseAuthority` wraps the CEK under each viewer's ephemeral X25519 session key (ECDH + HKDF-SHA256 + ChaCha20-Poly1305), attaches a compact `WatermarkPatch` tied to the viewer DID and buyer receipt, signs with the authority DID, and enforces `< 4 KB` envelope size (`< 0.1%` of bulk mesh bandwidth).
- **Volatile-RAM decryption & forensic watermarking (`src/loader.rs`, `src/watermark.rs`, `src/glb.rs`)**: `ClientAssetLoader` verifies the BLAKE3 hash and creator DID signature *before* decrypting, decrypts exclusively in `Zeroizing<Vec<u8>>` RAM, embeds an imperceptible spread-spectrum geometric/UV micro-shift watermark (`<= 1e-4` displacement) before GPU upload, and drops/zeroizes plaintext immediately. `extract_watermark` recovers the 128-bit viewer/buyer identifier with CRC-16 validation from ripped GPU vertex buffers.

## Verify

```sh
cargo test --manifest-path worlds-core/Cargo.toml
cargo run --release --manifest-path worlds-core/Cargo.toml --example benchmark_p2p_egress
```
