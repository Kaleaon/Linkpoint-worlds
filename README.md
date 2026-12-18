# Linkpoint-worlds

World explorer and local/federated world host, engineered for rendering and protocol compatibility with **Linkpoint Viewer** (`Kaleaon/linkpoint-base`, `Linkpoint-Android`, desktop, iOS, and Quest shells).

Linkpoint Worlds unifies two tracks under one portable `.lpworld` package format and one destination picker:

- **Classic worlds (Track A)** — flat, region-shaped worlds (`256×256 m` and varregions, Z-up meters) sourced from **OpenSimulator `.oar` archives**, **native `.lpworld` bundles** (glTF 2.0 + heightmap + PBR + EEP/Windlight), and **live Second Life / OpenSimulator grid directory bookmarks**. Served by `world-host` over the exact SL/OpenSim wire contract Linkpoint Viewer already renders (Tier 1), and previewable directly via shared `linkpoint-base` models + **Filament 1.81.0** (Tier 2).
- **Manifold worlds (Track B)** — peer-to-peer non-Euclidean worlds (spherical planetoids, later rings and portal-linked spaces) generated deterministically from a `u64` seed, edited collaboratively through a Loro CRDT, and shared over iroh QUIC by ticket with Ed25519 keypair identity.

## Confirmed Product Decisions

- **Form factor (Both)**: Shared Kotlin Multiplatform (KMP) library + local world host embeddable inside Linkpoint Viewer shells (Android, Linux, macOS, Windows, iOS, Quest) **and** a standalone world explorer app aligned with `Kaleaon/linkpoint-design` (Ktheme + layout packs) and Filament 1.81.0 preview.
- **Primary world sources for v1 (All three)**: OpenSimulator `.oar` archives, native `.lpworld` bundles, and live Second Life / OpenSimulator grid directory entries (with map tiles and SLURL/deep-link handoff).
- **Sharing & hosting scope (Both)**: Local + LAN invite-code sharing (evolving the `MockGrid` / `LocalGridServer` pattern) **and** federated / internet-hosted world directories with signed, verifiable manifests.

## Current Status

- **A1 (Design Lock & Format Contract)**: Foundational architecture, `.lpworld` format specification, Filament 1.81.0 compatibility contract, and viewer integration seams are landed under `docs/`.
- **A2 (`world-format` module — landed)**: Zero-dependency Kotlin Multiplatform-shaped module in [`world-format/`](world-format/README.md) with manifest models (`world.json`, `scene.json`), the shared sealed `Destination` picker contract (`LindenGrid`, `ClassicPackage`, `ManifoldWorld` with unsigned `u64` decimal string seeds), `.lpworld` zip reader/writer, `WorldValidator` / `ViewerLimits` with `FLIP_PHONE`/`PHONE`/`DESKTOP` tier budgets and plain-language action hints, and synthetic `.oar` import/export with structured `LossEntry` reports (verify via `bash world-format/verify.sh`).
- **Playable Bevy vertical slice (v0.1)**: Run `cargo run` from the repository root to launch a native 3D spherical planetoid client built with `Bevy`, `Rapier` (`bevy_rapier3d`), `Loro`, and `iroh` (see [docs/adr/0001-bevy-playable-vertical-slice.md](docs/adr/0001-bevy-playable-vertical-slice.md) and [docs/PLAYTEST-AND-ROADMAP.md](docs/PLAYTEST-AND-ROADMAP.md)).
- **Identity recovery crate (`worlds-identity/`)**: Zero-dependency Rust reference implementation of Root DID (`did:key`), 24-word BIP-39 recovery phrase, `lpvault/v1` encrypted vault, QR/`iroh` delegated device pairing, Root-signed `KeyStateLog`, and onboarding backup verification gate (verify via `bash worlds-identity/verify.sh`).
- **Track B `worlds-core` crate**: Single canonical Rust workspace crate (`worlds-core/`) implementing `f64` manifold math and `SphericalController` (`glam` `DVec3`/`DQuat` + camera-relative `f32` render-boundary conversion, sphere/ring/flat manifolds), deterministic seeded terrain, Loro CRDT `WorldDoc` with D5 host-side admission control and 24-byte `f64` positions, bounded `CrdtWorker` actor, validated 48-byte QUIC `AvatarPacket` datagrams with monotonic tick filtering and bounded pose subscribers, persistent Ed25519 identity, hybrid remote-WASM + DID-signed local-fallback runtime, and multi-peer iroh ticket host/join (`ALPN = b"linkpoint-worlds/1"`, `worlds-host` CLI). Optional subsystems (`wasm`, `backup`, `gossip`, `extras`) are gated behind Cargo features so `crates/linkpoint-core` and the root `linkpoint-worlds` vertical slice depend on `worlds-core` with `default-features = false` (verify via `cargo test --workspace`).
- **Roadmap (Track A `A1`–`A4` & Track B `B0`–`B4`)**:
  - **Track A (Classic worlds)**: `A1` design lock (landed) → `A2` `world-format` (landed; real `.oar` CI fixture pending) → `A3` `world-host` from `MockGrid` → `A4` standalone `explorer/` + local/LAN directory.
  - **Track B (Manifold worlds)**: `B0` offline planet spike → `B1` `worlds-core` Rust crate (core landed; C ABI / JNI / UniFFI planned) → `B2` viewer joins a hosted planet by ticket → `B3` swarm + glTF assets → `B4` ring world, hosted node, and moderation.
  - See [docs/MVP-PLAN.md](docs/MVP-PLAN.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#6-phased-implementation-roadmap-phases-14), and [docs/PLAYTEST-AND-ROADMAP.md](docs/PLAYTEST-AND-ROADMAP.md) for acceptance criteria, Phases 1–4 details, and playtest validation gates.

### Quickstart (Playable Vertical Slice)

```bash
# Host a private spherical planetoid (2–8 peers) and print a shareable EndpointTicket
cargo run -- host --seed 42 --radius 32

# Join a friend's planetoid using their EndpointTicket
cargo run -- join <ENDPOINT_TICKET>

# Solo offline exploration & building
cargo run -- offline --seed 42 --radius 32

# Run unit & end-to-end iroh P2P + Loro CRDT tests
cargo test --workspace
```

### Controls

- **Move:** `WASD` or Arrow keys, `Space` to jump (local tangent-space gravity + parallel-transport pole traversal)
- **Orbit Camera:** Hold Right Mouse Button + drag (or `Q`/`E`/`R`/`F`)
- **Select Shape:** `1` Cube, `2` Sphere, `3` Pillar
- **Build:** `Left Click` or `B` to place prop, `Tab`/`N` to select nearest prop, `M`/`G` to move selected prop, `X`/`Delete` to delete selected prop

## Design Documentation

### Core Phase 1 Specifications

- [**`docs/ARCHITECTURE.md`**](docs/ARCHITECTURE.md) — Two-tier Linkpoint Viewer compatibility strategy (Tier 1 protocol-native + Tier 2 direct scene/Filament 1.81.0 parity), KMP + Rust module layout alongside `linkpoint-base` and `linkpoint-design`, local/LAN + federated directory sharing & TPV isolation, Track B manifold architecture, and Phases 1–4 roadmap.
- [**`docs/WORLD-FORMAT.md`**](docs/WORLD-FORMAT.md) — Concrete `.lpworld` bundle layout, `world.json` / LLSD manifest schema, terrain heightmap + 4-layer `TerrainComposition` (16×16 DCT `LayerData` mapping), Z-up scene graph (`PrimParams`, `SculptInfo`/`LlMesh`, `TextureEntry`, `0x80` PBR & `0x4175` overrides, lights, particles, audio), UUID asset store & `.glb` → `LLMesh` + `GltfMaterial` pipeline, `.oar` import mapping, and live grid directory entry schema.
- [**`docs/VIEWER-COMPATIBILITY.md`**](docs/VIEWER-COMPATIBILITY.md) — Authoritative Linkpoint Viewer rendering & protocol contract grounded in Filament 1.81.0: Z-up coordinates, reversed-Z depth (`1.0` near, `0.0` far), render-priority shells (`0` Sky → `7` God Rays), `matc 1.81.0` `.filamat` + `GltfMaterial`/`ResolvedPbr` slots, Z-up fog/bloom/god-ray guards, OpenGL ES 3.0/2.0 fallbacks, wire/asset limits (`MAX_TES = 45`, `ViewerLimits`), validator checklist, and shell verification matrix.

### Companion Design Notes

- [**`docs/IDENTITY-RECOVERY.md`**](docs/IDENTITY-RECOVERY.md) — Root DID (`did:key`), 24-word BIP-39 recovery phrase, encrypted vault (`lpvault/v1`), QR/`iroh` delegated device pairing, and Root-signed append-only key-state log (implemented in [`worlds-identity/`](worlds-identity/README.md)).
- [**`docs/VIEWER-INTEGRATION.md`**](docs/VIEWER-INTEGRATION.md) — How classic and manifold worlds appear in Linkpoint Viewer's grid picker, what code is reused, and exact UI/session seams.
- [**`docs/MVP-PLAN.md`**](docs/MVP-PLAN.md) — Sequenced Track A (`A1`–`A4`) and Track B (`B0`–`B4`) build slices with checkable acceptance criteria.
- [**`docs/HYBRID-WASM-RESILIENCE.md`**](docs/HYBRID-WASM-RESILIENCE.md) — Hybrid client prediction, remote WASM latency/fallback state machine, encrypted streaming placeholder loader, bounded ciphertext cache, and proactive session key rotation (reference core in [`worlds-core/`](worlds-core/README.md)).
- [**`docs/LOCAL-PREDICTION-ASYNC-WASM.md`**](docs/LOCAL-PREDICTION-ASYNC-WASM.md) — Split contract for interactive UGC items: 30–60 Hz local deterministic prediction, unreliable QUIC datagram reconciliation, and asynchronous rate-limited remote WASM RPCs.
- [**`docs/DECISIONS.md`**](docs/DECISIONS.md) — Confirmed product calls, design decisions (`D1`–`D21`), and open questions (Q4 relays and Q5 directory trust answered Dec 14, 2026).
- [**`docs/DEEP-LINK-INVITES-AND-BACKUP.md`**](docs/DEEP-LINK-INVITES-AND-BACKUP.md) — Deep-link world invites (`linkpoint://join` + HTTPS `#fragment` redirect), silent first-launch DIDs, and passkey PRF / local recovery kit backup (`worlds-core/` + `web/invite-client/`).
- [**`docs/INVITE-LINKS.md`**](docs/INVITE-LINKS.md) — Custom `linkpoint://join` URI deep links, fragment-only HTTPS fallback (`web/invite/`), single-instance IPC, and the built-in Starter Lobby (`worlds-core` + `worlds-lobby`).
- [**`docs/MARKETPLACE-HUB.md`**](docs/MARKETPLACE-HUB.md) — Managed reference marketplace hub with federated revocable DID licenses ([`marketplace-hub/`](marketplace-hub/)).
- [**`docs/RESEARCH-2026-12-14.md`**](docs/RESEARCH-2026-12-14.md) — Federated-world research sweep (Soulshale, Reddit, Hypergrid/Third Room/Overte/Janus precedents, iroh/Loro state, lightweight hosts) with adopt/watch/avoid verdicts; distilled into D12–D18, ARCHITECTURE §4–§5, WORLD-FORMAT §10, and the MVP-PLAN next-build queue.

- [**`docs/adr/ADR-0001-shared-rust-core-godot4-jolt.md`**](docs/adr/ADR-0001-shared-rust-core-godot4-jolt.md) — Approved ADR locking the shared Rust core (`linkpoint-core`), Godot 4 (GDExtension), Jolt Physics (double-precision), and UniFFI Kotlin bindings for `Linkpoint-Android`.
- [**`docs/LINKPOINT-COMPATIBILITY-CONTRACT.md`**](docs/LINKPOINT-COMPATIBILITY-CONTRACT.md) — Versioned (`schema_version: 1`) interoperability contract mapping DIDs, portable avatars, inventory receipts, and `EndpointTicket` deep links to `Linkpoint-Android`.
- [**`docs/DESIGN-DOC.md`**](docs/DESIGN-DOC.md) — Architecture & MVP blueprint (Sections 1.2, 2.1, 2.2 locked to Godot 4, Jolt Physics, and `Linkpoint-Android` compatibility, plus touch/mobile/desktop/XR controls and Android performance budgets).

## Family Rules Followed

- **Single-responsibility repo**: `Linkpoint-worlds` owns the world format, host, directory, preview renderer, and manifold core; viewer shells consume published artifacts rather than copying sources.
- **TPV isolation & clean provenance**: Second Life credentials and assets stay strictly isolated in Second Life; Worlds uses segregated keys and caches.
- **Open source & honest status**: MIT licensed; every document clearly distinguishes confirmed Linkpoint Viewer contracts and implemented code from planned phases.
