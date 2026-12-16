# `worlds-core`

Rust core crate for Linkpoint Worlds (Track B manifold networking, CRDT sync, and asset protection), implementing hardened 1-to-1 P2P (`iroh` + `loro`) and multi-peer swarm (`iroh-gossip`) lifecycle management alongside the shared encrypted base blob, per-viewer key envelope, and volatile-RAM forensic watermarking pipeline.

## P2P & Gossip Modules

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

## Encrypted Blob & Forensic Watermarking Architecture

- **Single encrypted base blob (`src/blob.rs`)**: `CreatorUploadPipeline` encrypts each UGC `.glb` mesh once with a random 32-byte Content Encryption Key (ChaCha20-Poly1305), computes a perceptual 3D geometry hash, signs the canonical header and ciphertext with the creator's Ed25519 `did:key`, and derives a single shared BLAKE3 `AssetHash`.
- **CRDT scene compatibility (`src/crdt.rs`)**: `WorldCrdt` uses `loro::LoroDoc` and `LoroTree` (`"scene"` tree) with the single shared `"asset_hash"` metadata field so all peers fetch the exact same content-addressed blob.
- **Content-addressed P2P caching (`src/p2p_blobs.rs`)**: `IrohBlobsSwarm` serves the encrypted base blob from the origin once and from peer caches thereafter (O(1) origin bulk egress; 93.75% hit rate at 16 viewers, 99.90% at 1,000 viewers). `EncryptedDiskBlobCache` stores only encrypted `.encblob` files under partitioned `cache/federated/blobs/` (TPV isolation; never plaintext `.glb` or `.fbx`).
- **Short-lived per-viewer key & watermark envelope (`src/envelope.rs`)**: `LicenseAuthority` wraps the CEK under each viewer's ephemeral X25519 session key (ECDH + HKDF-SHA256 + ChaCha20-Poly1305), attaches a compact `WatermarkPatch` tied to the viewer DID and buyer receipt, signs with the authority DID, and enforces `< 4 KB` envelope size (`< 0.1%` of bulk mesh bandwidth).
- **Volatile-RAM decryption & forensic watermarking (`src/loader.rs`, `src/watermark.rs`, `src/glb.rs`)**: `ClientAssetLoader` verifies the BLAKE3 hash and creator DID signature *before* decrypting, decrypts exclusively in `Zeroizing<Vec<u8>>` RAM, embeds an imperceptible spread-spectrum geometric/UV micro-shift watermark (`<= 1e-4` displacement) before GPU upload, and drops/zeroizes plaintext immediately. `extract_watermark` recovers the 128-bit viewer/buyer identifier with CRC-16 validation from ripped GPU vertex buffers.

## Running & Testing

```bash
cargo test --manifest-path worlds-core/Cargo.toml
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
