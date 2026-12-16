# Federated Non-Euclidean Metaverse: Architecture & MVP Guide (Linkpoint Worlds Edition)

A technical blueprint for **Linkpoint Worlds**: a federated, serverless-first 3D metaverse compatible with [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android), where every player starts on a unique non-Euclidean world (spherical planetoids, Halo-style ring worlds, or portal-linked spaces), backed by a shared Rust protocol core (`linkpoint-core`), **Godot 4**, and **Jolt Physics**.

> **Architecture Decision Record:** See [ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md) for the approved engine, physics, and shared-core selection, and [LINKPOINT-COMPATIBILITY-CONTRACT.md](LINKPOINT-COMPATIBILITY-CONTRACT.md) for versioned `Linkpoint-Android` schemas.

---

## 1. High-Level System Architecture

### 1.1 Non-Euclidean & Exotic Starting Worlds

* **Manifold-Based Physics:** Instead of a global downward gravity vector, each world defines a mathematical surface (`sphere`, `ring`, or `flat`, with `torus` and hyperbolic planes post-MVP). Global physics gravity is set to `(0, 0, 0)` while `linkpoint-core` computes local tangent-space gravity per avatar, dynamically reorienting the player's "up" vector via parallel transport as they walk around a planet or the inside of a ring.
* **Portal-Driven Non-Euclidean Geometry (Post-MVP):** Seamless stencil-buffer portals with oblique near-plane clipping transform an avatar's position, velocity, camera matrix, and spatial audio rays into disconnected coordinate grids without loading screens.
* **Seed + CRDT Delta Storage:** Starting worlds are generated deterministically from a compact `u64` seed (`world_seed`, `gen_version`, `manifold`, `radius`). Player modifications (sculpted terrain, placed meshes, in-world builds) are stored as a lightweight **Loro CRDT** delta log, keeping world files tiny for P2P sync.

### 1.2 Federated, Serverless-First Networking & `Linkpoint-Android` Compatibility

* **P2P Mesh for Personal Worlds:** Personal worlds hosting 1–16 friends connect directly via **`iroh` (QUIC + TLS 1.3)** with automatic UDP hole-punching and relay fallbacks (`ALPN = b"linkpoint-worlds/1"`). Persistent `LoroDoc` world state syncs over a reliable bidirectional QUIC stream, while ephemeral 20–30 Hz 32-byte `AvatarPacket`s travel over unreliable QUIC datagrams and are never written into the CRDT.
* **Decentralized Identity (DIDs) & Linkpoint-Android Mapping:** Players own their Worlds identity via an Ed25519 keypair (`did:key:z...`) stored in the platform keystore (Android Keystore on mobile). Compatibility with [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android) is defined by the versioned [Linkpoint Compatibility Contract](LINKPOINT-COMPATIBILITY-CONTRACT.md) (`schema_version: 1`), covering:
  * **DID-to-Linkpoint Identity Mapping (`IdentityMapping`):** Optional, user-authorized, revocable `LinkpointIdentityClaim` binding a Worlds `did:key` to a `Linkpoint-Android` avatar UUID with strict TPV isolation (Second Life credentials never leave Linden Lab auth flows).
  * **Portable Avatar Manifests (`AvatarManifest`):** Content-addressed glTF/GLB avatars (`blake3:<64-hex>`) with rig profile (`humanoid_gltf`, `vrm1`, `capsule_fallback`) and LOD triangle metadata for Android budget enforcement.
  * **Inventory Ownership Receipts (`InventoryReceipt`):** Creator-signed BLAKE3 receipts with copy/modify/transfer flags; Second Life proprietary inventory is never imported.
  * **`EndpointTicket` Deep Links (`WorldInviteLink`):** Versioned `linkpoint://world/join?v=1&ticket=...` URIs and QR payloads handled natively by `Linkpoint-Android` and Godot 4 via the exact same Rust parser.
* **Shared Kotlin Bindings via UniFFI:** `crates/linkpoint-uniffi` exports `linkpoint-core` to Kotlin so `Linkpoint-Android` executes identical ticket parsing, schema validation, CRDT sync, and 32-byte `AvatarPacket` encoding without protocol translation.
* **Post-MVP Escalation:** Promoting large crowds (30+ visitors) to dedicated community host nodes, **Quilkin** UDP proxies, and **Media over QUIC (MoQ)** remains a post-MVP milestone after P2P compatibility between Godot 4 and `Linkpoint-Android` is proven.

### 1.3 Scaling Dedicated Servers to Thousands of Avatars (Post-MVP)

* **Dynamic Server Meshing:** Spatial partitioning (octrees / Voronoi cells) across server nodes with invisible cross-boundary authority handoffs.
* **Tiered Area of Interest (AoI):**
  * **0–15 meters:** 30–60 Hz full IK, facial tracking, and spatial voice.
  * **15–50 meters:** 10 Hz simplified root transforms and baked animation states.
  * **50+ meters:** 1–2 Hz position updates rendered as GPU-instanced octahedral impostors.
* **Quilkin & Media over QUIC (MoQ):** Post-MVP transport layer for large-scale routing and CDN-scale media fan-out.

### 1.4 Anti-Theft UGC Economy

Layered provenance and invalidation:

* **MVP:** BLAKE3 content addressing + creator DID Ed25519 signatures + verifiable `InventoryReceipt`s.
* **Post-MVP:** Encrypted volatile-memory streaming, geometric/UV 3D watermarking, and split-execution sandboxed WASM scripts.

---

## 2. Locked Open-Source Tech Stack

### 2.1 3D Engine, Renderer & Shared Rust Core

| Component | Selection | Language / Bridge | Role |
| :--- | :--- | :--- | :--- |
| **3D Engine & Renderer** | **Godot 4** (MIT, 4.4+) | GDScript / C++ / **GDExtension (`linkpoint-gdext`)** | Locked 3D engine for native **desktop (Linux/Windows/macOS), Android, and XR (OpenXR)** clients. Uses Godot's Mobile renderer on Android/XR and Forward+ on desktop. |
| **Shared Protocol Core** | **`linkpoint-core`** (MIT, this repo) | **Rust** (`glam`, `loro`, `iroh`, `iroh-tickets`) | Single source of truth for manifold math, CRDT world state, 32-byte `AvatarPacket`s, compatibility schemas, and P2P QUIC transport. Compiles cleanly for Linux, Windows, macOS, and Android ARM64. |
| **Android Companion Bridge** | **`linkpoint-uniffi`** (MIT, this repo) | **Rust → Kotlin (UniFFI)** | Exports identical identity, deep-link ticket, CRDT, and packet logic to [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android). |

> **Removed Candidates:** Bevy (excluded to avoid engine/editor rewrites on mobile & XR) and PlayCanvas (browser-first WebGPU deployment is out of scope for the initial native MVP). See [ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md).

### 2.2 Physics Engine

* **Jolt Physics (C++, MIT) — Locked Godot 4 Physics Backend:** Configured via `physics/3d/physics_engine="Jolt Physics"` in `godot/project.godot` with `3d/default_gravity=0.0`.
* **Double-Precision Support:** Double-precision builds (`linkpoint-gdext --features double-precision` paired with double-precision Godot 4 + Jolt) eliminate floating-point jitter across planetary and Halo-style ring-world manifolds.
* **Manifold Coupling:** `linkpoint-core::SphericalController` computes local surface normal `target_up`, parallel-transported orientation, and tangent-plane velocity; Jolt handles continuous collision detection, character/prop contacts, and dynamic rigid bodies in local tangent space.

> **Removed Candidate:** Rapier was removed in favor of Jolt Physics's native Godot 4 integration and double-precision planetary physics support. See [ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md).

### 2.3 Networking, P2P & Federated Sync

* **P2P Transport (`iroh` 1.x + `iroh-tickets` 1.x):** QUIC + TLS 1.3 transport dialing peers by `EndpointId` via `EndpointTicket`, with automatic NAT traversal and relay fallback.
* **Persistent World State (`loro` 1.x):** CRDT for deterministic world seed, scene hierarchy (`LoroTree` with atomic LWW binary transforms), and sparse voxel deltas.
* **Post-MVP Dedicated Routing (`Quilkin` & `MoQ`):** Deferred until after P2P compatibility between Godot 4 and `Linkpoint-Android` ships.

---

## 3. Input Controls & Android Performance Budgets

### 3.1 Cross-Platform Controls Matrix

All input schemes normalize into a shared `MoveInput(strafe, forward, yaw_delta, pitch_delta, jump, fly)` consumed by `linkpoint-core::SphericalController`:

| Platform | Movement Input | Camera / Look Controls | Build & Object Placement |
| :--- | :--- | :--- | :--- |
| **Android Touch (`Linkpoint-Android` & Godot Android)** | Left-thumb floating virtual thumbstick (deadzone `0.12`, outer sprint ring at `0.85`, dedicated Jump/Fly action buttons on lower-right). | Right-half single-finger drag for parallel-transport orbit yaw/pitch (clamped `[-80°, +80°]`); two-finger pinch to adjust camera boom distance (`2.0 m–12.0 m`); double-tap recenter behind avatar. | Tap-to-select + screen-space gizmo ring (translate/rotate/scale snapped to local surface normal); long-press radial menu for spawn/delete. |
| **Desktop (Linux / Windows / macOS)** | `WASD` / Arrow keys for tangent-plane strafe/forward, `Space` jump, `F` toggle fly, `Shift` sprint. | Right-mouse drag or pointer-locked mouse look for yaw/pitch; scroll wheel for boom distance. | Raycast placement aligned to local manifold normal, `G`/`R`/`S` transform gizmos, undo/redo via CRDT ops. |
| **XR (OpenXR / Quest)** | Left thumbstick smooth locomotion projected onto local tangent plane (or teleport arc on manifold surface). | Head-tracked 6DoF view with right-thumbstick snap-turn (`30°` default) and optional **comfort horizon** lock to prevent motion sickness on curved planets/rings. | Controller laser raycast placement with haptic confirmation. |

### 3.2 Android Performance Budgets (Mid-Range ARM64 Target)

Targets a sustained **60 FPS (16.6 ms/frame)** on mid-range Android ARM64 devices (e.g., Snapdragon 7-series / Adreno 642L class) using Godot 4's Mobile renderer with ETC2/ASTC texture compression:

| Metric | Budget | Enforcement Mechanism |
| :--- | :--- | :--- |
| **Frame Time** | `<= 16.6 ms` (60 FPS); graceful fallback to 30 FPS (`33.3 ms`) under thermal throttle | Profiling gate; CRDT import, `iroh` I/O, and terrain chunk meshing run off the main render thread. |
| **Draw Calls** | `<= 120` per frame | GPU instancing for repeated props; merged cubesphere terrain chunks. |
| **Visible Triangles** | `<= 250,000` scene triangles; `<= 20,000` triangles per avatar LOD0 (`AvatarManifest.lod0_triangles`) | Avatars exceeding budget automatically drop to LOD1 or `capsule_fallback`. |
| **Memory (PSS / VRAM)** | `<= 512 MB` total app RSS; `<= 180 MB` GPU textures | KTX2/ETC2/ASTC compressed textures; LRU eviction on `iroh-blobs` cache; shallow `LoroDoc` snapshots. |
| **Network Bandwidth** | Avatar datagrams capped at 20 Hz on cellular (`640 B/s` per remote avatar at 32 B/pkt); CRDT frames `<= 16 MiB` hard cap | Adaptive datagram cadence (`20 Hz` mobile / `30 Hz` Wi-Fi & desktop); `AvatarPacketFilter` drops stale ticks. |

---

## 4. Reference Implementation in This Repository

* **`crates/linkpoint-core`**: `glam` manifold controller (`manifold.rs`), `LoroDoc` CRDT (`crdt.rs`), 32-byte `AvatarPacket` (`packet.rs`), versioned compatibility schemas (`compat.rs`), and `iroh` P2P dual-channel sync (`net.rs`) with integration tests (`tests/p2p_sync.rs`).
* **`crates/linkpoint-gdext`** + **`godot/`**: Godot 4 GDExtension bridge (`LinkpointWorldBridge`) and reference `project.godot` configured with Jolt Physics.
* **`crates/linkpoint-uniffi`**: UniFFI Kotlin bindings and `uniffi-bindgen` CLI for `Linkpoint-Android`.
