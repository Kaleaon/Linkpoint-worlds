# Linkpoint Worlds — Architecture

> **Status note**: This document defines the foundational architecture of `Kaleaon/Linkpoint-worlds` across both **Track A (Classic protocol-native worlds)** and **Track B (Manifold federated worlds)**. Throughout this document, **confirmed Linkpoint Viewer contracts** (existing behavior in `Kaleaon/linkpoint-base`, `Linkpoint-Android`, and desktop/iOS/XR shells) and **implemented modules on `main`** (`world-format`, `world-host`, `world-directory`, `explorer` CLI, and `worlds-core` B1 + B2 core) are explicitly distinguished from **pending Linkpoint Worlds phases**. Implementation-ready contracts for upcoming subsystems (B2 FFI/JNI, B3 swarm & blobs, B4 ring worlds/daemon/moderation/federated directories, and A4 Explorer GUI + mDNS) live in [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md).

---

## 1. Confirmed Product Scope

Linkpoint Worlds is the world-explorer and world-hosting sibling of the Linkpoint Viewer family, built around three confirmed product decisions (Dec 11, 2026; refinable over time; see [DECISIONS.md](DECISIONS.md)):

1. **Form factor — Both**:
   - **Embedded shared library + local world host** inside every Linkpoint Viewer shell (Android, Linux, macOS, Windows, iOS, Quest), surfaced directly in the viewer's destination/grid picker ([VIEWER-INTEGRATION.md](VIEWER-INTEGRATION.md)).
   - **Standalone world explorer application** for browsing, validating, previewing, managing, and sharing worlds — aligned with `Kaleaon/linkpoint-design` (Ktheme + layout packs) and Filament 1.81.0 preview rendering, with deep-link handoff to the full Linkpoint Viewer.
2. **Primary world sources for v1 — All three**:
   - **OpenSimulator `.oar` archives** (first-class import into the unified world model, with explicit loss reporting on export).
   - **Native `.lpworld` bundles** (glTF 2.0 + heightmap + PBR materials + EEP/Windlight environment, or manifold seed + CRDT snapshot).
   - **Live Second Life / OpenSimulator grid directory** (grid bookmarks, discovery metadata, map tiles, and SLURL/deep-link handoff).
3. **Sharing & hosting scope — Both**:
   - **Local + LAN invite-code sharing**, evolving the existing `MockGrid` / `LocalGridServer` pattern from `Linkpoint-Android` into a hardened `world-host` service.
   - **Federated / internet-hosted world directories**, using signed, verifiable manifests and clean HTTP/JSON discovery APIs.

---

## 2. Two-Tier Linkpoint Viewer Compatibility Strategy

Linkpoint Worlds guarantees rendering and protocol parity with Linkpoint Viewer through a **two-tier compatibility strategy** for classic worlds, complemented by a native session track for non-Euclidean manifold worlds.

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                         Linkpoint Viewer Shells                              │
│           (Android · Linux · macOS · Windows · iOS · Quest)                  │
│                                                                              │
│  Destination / Grid Picker                                                   │
│   ├──► Tier 1: Classic World (Protocol-Native)                               │
│   │      └── Existing Linkpoint ViewerSession + WorldRenderer (0 new render  │
│   │          code) connecting to embedded/LAN/remote `world-host`            │
│   ├──► Tier 2: Direct Scene & Filament Parity (Standalone / Embedded Preview)│
│   │      └── `world-render` using shared `linkpoint-base` models +           │
│   │          Filament 1.81.0 `WorldRenderEngine` contract                    │
│   └──► Track B: Manifold World (Native Non-Euclidean Session)                │
│          └── `PlanetScreen` + `worlds-core` (Rust: iroh + Loro CRDT)         │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 2.1 Tier 1 — Protocol-Native Compatibility (Track A)

*Goal*: Any Linkpoint Viewer shell — including shells that never add custom Worlds UI or manifold support — can connect to and render a classic `.lpworld` or imported `.oar` world **out of the box with zero divergent rendering code**.

`world-host` evolves the existing `MockGrid` test fixture (`core/src/testFixtures/.../mock/MockGrid.kt`, 610 lines — referred to as the `LocalGridServer` pattern in early proposals) into a hardened, production KMP/JVM+Native server speaking the exact SL/OpenSim wire contract already implemented in `linkpoint-base`:

| Layer | Confirmed Linkpoint Viewer Protocol Surface | `world-host` Responsibility (Planned — Phase 2 / A3) |
|---|---|---|
| **HTTP XML-RPC** | `/login` (`login_to_simulator`), `/get_grid_info` | Authenticate local/LAN/remote sessions, return simulator IP/port, `seed_capability`, circuit code, agent/session UUIDs, spawn look-at, and grid metadata. |
| **HTTP Map Tiles** | `/map/` tiles (`map-1-<x>-<y>-objects.jpg` / PNG) | Serve `map.png` from the `.lpworld` bundle (or generated fallback) for world map and directory previews. |
| **LLSD Capabilities** | `EventQueueGet`, `ViewerAsset`, `GetTexture`, `GetMesh` / `GetMesh2`, `ObjectMedia`, `ExtEnvironment` | Stream asynchronous server events (`EventQueueGet`); serve UUID-addressed textures, LLMesh, and `GltfMaterial` assets (`ViewerAsset`, `GetTexture`, `GetMesh2`); serve prim media (`ObjectMedia`) and EEP/Windlight presets (`ExtEnvironment`). |
| **UDP Region & Terrain** | `RegionHandshake`, `RegionHandshakeReply`, `LayerData` | Advertise region size (256×256 m or varregion), water height, 4-layer `TerrainComposition` texture UUIDs, and stream 16×16 DCT-compressed `LayerData` heightmap patches. |
| **UDP Scene & PBR** | `ObjectUpdate`, `ObjectUpdateCompressed`, `ObjectUpdateCached`, `GenericStreamingMessage` (`0x4175`) | Stream prims, sculpts, LLMesh objects, linksets (`parentId`), `TextureEntry`, `ExtraParams` (including `PARAMS_RENDER_MATERIAL` `0x80`), and per-face `0x4175` `MaterialOverride` updates. |
| **UDP Avatar & Map** | `AgentUpdate` (movement, physics, sit), `MapBlockRequest` / `MapBlockReply` | Track avatar position/rotation/sit state, defer interest-list culling until the first post-spawn `AgentUpdate` (viewers send an initial `AgentUpdate` with bogus coordinates before spawn `ObjectUpdate`), and reply to map-block queries. |

*Wire-evolution rule*: Any protocol extension negotiated between `world-host` and Linkpoint Viewer is explicitly versioned at `/login` / `seed_capability`. Older viewers receive standard SL/OpenSim semantics or a clear refusal — never a silently half-rendered world.

### 2.2 Tier 2 — Direct Scene & Filament Rendering Parity

*Goal*: Enable fast, offline world previews inside the **standalone World Explorer app** and **embedded picker cards** without spinning up a full UDP simulator circuit, while guaranteeing visual fidelity identical to Linkpoint Viewer.

Tier 2 reuses the **confirmed `linkpoint-base` domain models** directly in memory and feeds them into a shared **Filament 1.81.0 `WorldRenderEngine`** contract (`world-render` module):

- **Shared `linkpoint-base` scene & asset models** (confirmed in `linkpoint-base`):
  - `SceneStore` — authoritative in-memory scene graph container.
  - `SimObject` — object transforms, linkset hierarchy (`parentId`), `PrimParams`, `SculptInfo`, `TextureEntry`, lights, particles, audio, and PBR overrides.
  - `GltfMaterial` — glTF 2.0 metallic-roughness PBR material model and `ResolvedPbr` texture/factor bindings.
  - `LlMesh` — decoded LOD geometry (`high_lod`..`lowest_lod`), face submeshes, and optional skinning weights.
  - `TerrainDecoder` — heightmap / 16×16 DCT patch decoder and 4-layer splat composition.
  - `Environment` — Windlight / EEP sky, sun/moon, water, and atmospheric parameters.
- **Filament 1.81.0 `WorldRenderEngine` contract** (see [VIEWER-COMPATIBILITY.md](VIEWER-COMPATIBILITY.md)):
  - Identical Z-up right-handed meter coordinate system, reversed-Z depth (`1.0` near, `0.0` far), render-priority shell hierarchy (`0` Sky → `7` God Rays), precompiled `.filamat` materials (`matc 1.81.0`), and custom Z-up atmospheric fog (no Filament Y-up `View.FogOptions`).
  - `world-format` maps `.lpworld` `WorldScene` + terrain + assets directly into `SceneStore` for Tier 2 preview, and serves the exact same data over SL/OpenSim wire packets in Tier 1 `world-host`.

---

## 3. Module Layout & Linkpoint Ecosystem Fit

Linkpoint Worlds lives in its own repository (`Kaleaon/Linkpoint-worlds`) per the Linkpoint family rule ("each model gets its own repo; viewer shells consume published artifacts, never copy sources").

### 3.1 Proposed Module Layout

```text
Kaleaon/Linkpoint-worlds
├── world-format/      [KMP — A2 scaffold landed (JVM+KMP layout)]
│                      Manifest (`world.json`), `.lpworld` zip reader/writer,
│                      compatibility validator (`WorldValidator` / `ViewerLimits`),
│                      OpenSim `.oar` importer/exporter with explicit loss reports;
│                      real `.oar` CI fixture & glTF 2.0 `.glb` → LLMesh transcoder pending.
├── world-host/        [KMP / JVM — A3 host + CLI landed; viewer hookup pending]
│                      Tier 1 classic world server (evolved from `MockGrid`):
│                      XML-RPC `/login` & `/get_grid_info`, LLSD capabilities,
│                      UDP region/terrain/scene/avatar loop, LAN invite-code auth,
│                      `/directory.json` + `/directory/join`; Android viewer hookup pending.
├── world-directory/   [KMP — A4 catalog + HTTP announce/join landed]
│                      Unified catalog for local `.lpworld` packages, LAN-hosted
│                      invite sessions, live SL/OpenSim grid bookmarks, and
│                      manifold tickets; mDNS discovery & federated directory feeds
│                      pending (see SUBSYSTEM-SPECS.md §3.4, §4.3).
├── world-render/      [KMP + Filament 1.81.0 bindings — Planned (Phase 2–3)]
│                      Tier 2 direct `WorldRenderEngine` adapter binding
│                      `world-format` + `linkpoint-base` (`SceneStore`, `SimObject`,
│                      `GltfMaterial`, `LlMesh`, `TerrainDecoder`, `Environment`)
│                      to precompiled Filament 1.81.0 `.filamat` pipelines for
│                      standalone and embedded preview.
├── worlds-core/       [Rust workspace crate — Canonical Track B core (D11), with feature flags]
│                      Single canonical implementation of `f64` manifold math (`sphere`/`ring`/`flat`),
│                      deterministic seeded terrain (`LocalPlanet`), Loro CRDT `WorldDoc` (24-byte `f64`
│                      positions + D5 host-side admission + delta sync + bounded `CrdtWorker` actor),
│                      persistent `Identity`, multi-peer iroh `HostSession`/`PeerSession`
│                      (`ALPN = b"linkpoint-worlds/1"`, `worlds-host` CLI), and validated 48-byte
│                      `AvatarPacket` datagrams with monotonic tick filtering (`cargo test --workspace`).
│                      Optional subsystems (`wasm`, `backup`, `gossip`, `extras`) are gated behind
│                      Cargo features so thin consumers can depend on `default-features = false`.
├── crates/            [Rust FFI & compat facades delegating to lean `worlds-core`]
│                      `linkpoint-core` (compat schemas + thin delegate over `worlds-core`),
│                      `linkpoint-gdext` (Godot 4 GDExtension), `linkpoint-uniffi` (Kotlin UniFFI).
├── worlds-identity/   [Rust crate — Landed (zero-dependency reference)]
│                      Root DID (`did:key`), 24-word BIP-39 recovery phrase,
│                      encrypted vault (`lpvault/v1`: Argon2id/Passkey PRF +
│                      XChaCha20-Poly1305), QR/`iroh` delegated device pairing,
│                      Root-signed BLAKE3 `KeyStateLog`, and backup verification gate.
└── explorer/          [Standalone World Explorer — A4 CLI seed landed; GUI pending]
                       CLI library, `.oar`/`.lpworld` import, LAN host/join, and live
                       grid bookmarks landed; GUI (`linkpoint-design` Ktheme + layout packs),
                       map tiles, Filament preview, mDNS, and "Open in Linkpoint" handoff
                       specified in SUBSYSTEM-SPECS.md §4.
```

### 3.2 Dependency Flow Alongside `linkpoint-base` and `linkpoint-design`

```text
Kaleaon/linkpoint-base (KMP core)          Kaleaon/linkpoint-design (Ktheme + layout packs)
  │ SceneStore, SimObject, GltfMaterial,     │ Tokens, Compose/multiplatform themes,
  │ LlMesh, TerrainDecoder, Environment,     │ adaptive layout packs, accessibility
  │ LLSD, UDP/Caps codecs, J2K               │
  ├───────────────────────┬──────────────────┴──────────────────────┐
  ▼                       ▼                                         ▼
world-format          world-host / world-directory / world-render   explorer/
(zero-dep core;       (consume linkpoint-base models & wire codecs) (consumes design
 optional adapters)                                                  system + world-*)
  │                       │                                         │
  └───────────────────────┴──► Consumed by Linkpoint Viewer shells ◄┘
                               (Android, Linux, macOS, Windows, iOS, Quest)
```

*Why KMP for `world-format` / `world-host` / `world-directory` / `world-render` and Rust for `worlds-core`?*

- Modules that share `linkpoint-base` types or embed directly into Kotlin/Compose/JVM/Native viewer shells stay KMP so there is zero serialization friction and one model definition.
- Track B's three load-bearing networking/CRDT libraries (**iroh** QUIC P2P, **loro** CRDT, and iroh's gossip/blobs protocols) are Rust, and iroh's official Kotlin/Swift bindings cover only the core endpoint surface (gossip/blobs sit outside it). Isolating Track B in `worlds-core` (Rust with thin C ABI + JNI/UniFFI bindings) keeps one source of truth for bit-for-bit peer determinism (see [DECISIONS.md](DECISIONS.md) D2).
- Godot/Bevy/PlayCanvas are **not** adopted: every Linkpoint shell already ships Filament 1.81.0, materials, sky/water, and `linkpoint-design` accessibility/layout systems (D1).

---

## 4. Sharing & Federation Architecture

Linkpoint Worlds supports both immediate **local/LAN sharing** and **federated internet-hosted directories** under strict security and TPV isolation boundaries.

### 4.1 Local & LAN Invite-Code Mode

- **Loopback (Solo / Local)**: Embedded `world-host` binds `127.0.0.1` on a fixed/configured port. The viewer adds a local destination entry and logs in with a one-time session token.
- **LAN Invite-Code Sharing**:
  - Host binds the LAN interface and generates a short-lived **invite code** encoding the host address, port, TLS/session fingerprint, and a scoped join token (displayed as copyable text and QR code).
  - Optional mDNS/DNS-SD discovery (`_linkpoint-world._tcp`) advertises LAN-hosted worlds inside `world-directory` without requiring manual IP entry.
  - Unlike the unauthenticated `MockGrid` test fixture, `world-host` in LAN mode **requires** the invite token at `/login`, enforces read-only vs. editor roles per session, and caps concurrent connections and asset upload sizes.
- **Track B P2P Tickets**: For manifold worlds, sharing uses an iroh `EndpointTicket` + world metadata (name, manifold, world key, optional invite capability) encoded as a copyable string and QR code. The ticket binds seed + generator version + world-document schema version, so peers with incompatible generators refuse cleanly instead of desyncing silently (Croquet's code-hash session identity; D18). Invites on both tracks carry world ID, host public key, relay hints, expiry, and capability scope — not just an address; a join code is a short-lived, revocable bearer secret, never persisted (already true in A4).

### 4.2 Federated / Internet-Hosted World Directories

- **Directory Catalog Protocol (Planned — Phase 3–4)**:
  - Any community or individual can host a static or dynamic JSON directory feed (`GET /v1/worlds/index.json` + paginated search/filter endpoints) listing:
    - Downloadable `.lpworld` bundles (classic or manifold),
    - Live hosted `world-host` endpoints (classic login URI + grid info),
    - Live Second Life / OpenSimulator grid directory bookmarks (`remoteGrid` / SLURL),
    - Track B manifold tickets / community host nodes.
  - Clients subscribe to one or more directory URLs; curated default directories are opt-in and user-editable, with no central monopoly.
- **Signed & Verifiable Manifests**:
  - Every published `.lpworld` manifest (`world.json`) and directory listing entry may carry an **Ed25519 author signature** over the canonical manifest + BLAKE3/SHA-256 package digest.
  - `world-directory` verifies signatures and package hashes before import or launch, surfacing verification state honestly (`Verified`, `Unsigned`, `Invalid Signature` — never silently trusting tampered bundles).
  - License and author attribution are displayed before download; validation warnings/errors from `WorldValidator` are shown transparently.
- **Signed entries in untrusted indexes** (Dec 14, 2026 research; D15): A directory entry is `{world_id (owner pubkey), seq, issued_at, expires_at, name/description (capped), manifold params + seed hash, host endpoint(s), relay hints, snapshot blob hash, membership policy, tags}`, signed by the world owner key. Directory nodes are untrusted indexes: they store and serve entries but cannot forge them, and clients verify signature and expiry. Monotonic `seq`, expiry, and tombstone entries (higher `seq`, `revoked: true`) defeat replay and the state-reset class of federation bug. Replication is gossip announcement (entry hash) plus blob fetch, or iroh-docs once its maturity allows; multiple independent directories merge by `(world_id, seq)` and none is canonical (InterMUD-3 router topology, with signatures I3 never had). Listing is permissionless; *visibility* is curated through separate signed curation and block lists that clients subscribe to. Directory acceptance never gates world existence: a world reachable by invite ticket works with no directory at all, and listing is opt-in over sovereign hosts (Overte place names; HoloFed's relay directory sync). `did:key` is only an encoding of the current key — it cannot rotate or revoke — so the identity record itself is signed and sequence-numbered.

### 4.3 Security, Trust Boundaries & TPV Isolation

- **Second Life TPV Isolation (Hard Constraint)**:
  - Second Life credentials are transmitted **only** to official Linden Lab endpoints — never to `world-host`, third-party directories, or Track B peers.
  - Federated/Worlds Ed25519 keys live in a segregated platform keystore vault, completely unlinked from Second Life identity by default (optional, revocable signed claim only if the user explicitly opts in; D6).
  - Asset caches are strictly partitioned on disk (`cache/sl/` vs. `cache/federated/` vs. `cache/local-worlds/`).
  - Package exporters, `.oar` tools, and asset watermarkers **never** access Second Life asset handles. Second Life inventory, textures, and meshes stay in Second Life (ToS and creator-rights compliance; D7).
  - Second Life splash screens and ToS prompts appear **only** on Second Life logins; viewer statistics remain accurate.
- **Resource & Host Hardening**:
  - Strict caps enforced on package import, `world-host` asset serving, and CRDT diff admission (entity counts, asset sizes `< 50 MiB`, linkset `< 256` parts, diff byte limits) to prevent memory exhaustion from untrusted worlds or peers.
  - All external URLs (directory feeds, `remoteGrid`, `ObjectMedia`) are validated against scheme/host allowlists and never execute arbitrary scripts on browse/preview.
- **Gatekeeper / outbound-policy split + suitcase** (Hypergrid's trust model, Dec 14, 2026 research): `world-host` carries an explicit inbound admission policy (who may enter this hosted world, from where, with what appearance/inventory subset, per-source allow/block, foreign-visitor bans) separate from the viewer's outbound policy (which hosted worlds this identity visits and what it reveals there). A visiting identity exposes a named, minimal subset — appearance plus explicitly packed items, the Hypergrid "suitcase" — never its whole inventory or asset store, and grants to a host are scoped, expiring, and signed rather than a bearer session ID. Foreign visitors are cached identity claims with expiry; a hosted world never mints local accounts for them. Permission bits are etiquette, not enforcement: anything a visitor's client renders can be extracted, and a malicious host can copy what it can reach — the format and host docs state this honestly (D16), with `OutboundPermission`-style switches for hosts who care.

---

## 5. Track B — Manifold Worlds Architecture (Non-Euclidean)

Track B extends Linkpoint Worlds beyond flat regions into deterministic, peer-to-peer non-Euclidean worlds (adapted Dec 11, 2026 from Joe's *Federated Non-Euclidean Metaverse: Architecture & MVP Guide*). Both tracks share the `.lpworld` package, `world-directory`, and the viewer's destination picker.

### 5.1 Manifolds & Movement

A manifold world names its geometry in the manifest and CRDT `world` map; `worlds-core` and the viewer compute local up, gravity, and tangent-plane movement every tick:

| Manifold | Up vector | Status |
|---|---|---|
| `sphere` | `normalize(pos - center)` | Planned MVP (B0) |
| `ring` | Inward radial on the ring plane: `normalize(-(x, 0, z))` | Planned (B4) |
| `flat` | Constant `+Y` (starter/home world) | Planned (B2) |
| `torus`, hyperbolic, portal-linked | — | Design only |

- **Parallel transport, `LocalPlanet` locomotion & `SphericalController`**: Implemented in `worlds-core/src/manifold.rs` (`transport_and_yaw`, `Manifold::up_at`), `worlds-core/src/terrain.rs` (`LocalPlanet::tick`, `MoveInput`, `AvatarState`), and `worlds-core/src/controller.rs` (`SphericalController`, re-exported via `worlds-core::manifold`), character orientation is rotated in `f64` by the shortest arc (`safe_rotation_arc`) from its current up vector to the new surface normal (`Manifold::Sphere`/`ManifoldKind::Sphere`, `Manifold::Ring`/`ManifoldKind::Ring`, or `Manifold::Flat`/`ManifoldKind::Flat`), then yawed around the new up — eliminating gimbal lock and pole flips. `SphericalController` stays engine-agnostic via the `WorldCollider` trait (`surface_height` for grounding and `spherecast` for camera occlusion) with analytic `SphereCollider`, `RingCollider`, and `FlatCollider` implementations (additional `PhysicsQuery` extensions planned per [DECISIONS.md](DECISIONS.md) D11 and [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1):
  - *Collision-aware camera boom*: adjustable clamped-pitch orbit boom, immediate inward retraction on `spherecast` hits (clamped to `min_boom_distance` with `camera_skin_margin`), and exponential damped recovery when obstacles clear.
  - *Grounded locomotion & precision*: `f64` tangent-plane stepping, ground clamping, radial velocity resolution, antipodal/singularity guards, and sub-millimeter precision verified past 10 km from the origin, with `world_pose_to_camera_relative_f32` converting poses to camera-relative `f32` only at the render boundary.
- **Coordinate boundary**: Manifold core math uses **right-handed Y-up** (`glam`/Filament native) with **`f64` world-space positions** and camera-relative `f32` rendering (preventing `f32` ~1 mm precision loss beyond ~8.4 km from origin). Classic worlds remain **Z-up meters**; conversion happens only at explicit import boundaries (D4).
- **Default planet**: Radius ~64 m working assumption (~400 m equator walk; parameter per world, not hardcoded; see [DECISIONS.md](DECISIONS.md) Q3).
- **Deterministic generation**: `world_seed: u64`, `gen_version: u32`, `manifold`, and `radius` live in the CRDT `world` map. Cubesphere subdivision displaced by seeded 3D simplex noise provides both the render mesh and the analytic collision heightfield so rendering and walking never disagree.
- **Physics**: Deferred in MVP (analytic heightfields first). **Jolt** (double precision + cross-platform determinism) is the leading candidate when dynamic bodies/vehicles arrive (D3, D10).

### 5.2 Two Data Channels (Persistent CRDT vs. Ephemeral Datagrams)

Persistent world edits and ephemeral avatar motion are never mixed:

1. **Persistent — Loro CRDT** (reliable QUIC streams):
   - `world` (map): `seed`, `gen_version`, `manifold`, `radius`, `name`, `owner_key`.
   - `scene` (tree): placed objects with per-node atomic LWW binary blobs for `pos` (12 B / `f64` 24 B in core), `rot` (16 B), `scale` (12 B), asset hash, owner, permissions.
   - `terrain` (map): sparse voxel/height deltas keyed by `"cx,cy,cz"`.
   - `profile` (map): per-identity display name and avatar asset hash (self-writable only).
   - *Loro practice*: shallow snapshots for compaction/archival, `disableFractionalIndex` where sibling order is unneeded, avoid high-churn ordered lists.
   - *Admission control (mandatory)*: Every diff is authenticated by iroh endpoint key (or signed in gossip). Only the world owner and explicitly granted editors may mutate `scene`/`terrain`; guests are read-only in MVP. Snapshots/diffs are served only to admitted members, with hard import caps on entity count and diff size (D5). Loro merges whatever it is handed — it has no ACLs and its peer ID is not an identity — so admission is the security core, not hardening (D12): each update travels in a signed envelope `{world_id, membership_epoch, author_key, loro_peer_id, version-vector span, update hash}`; the receiver verifies the signature, that the author is owner/editor at that membership epoch, and size/rate/op caps *before* import; large or newly-seen-peer updates import into a quarantine fork and are sanity-checked (object count, bounds) before merging; unadmitted updates are dropped and **never relayed onward**, or spam propagates through honest peers. Membership/roles (owner/editor/builder/visitor/banned) are owner-signed state with epochs, resolved before content (Matrix's power-events-first lesson); epoch compaction publishes a shallow snapshot at a frontier and refuses old-epoch updates. Member-only snapshots are encrypted — a blob hash alone is a bearer capability — and eviction rotates the gossip topic and world key, accepting that evicted members keep old snapshots.
2. **Ephemeral — Avatar Datagrams** (unreliable QUIC datagrams, 20–30 Hz):
   - Packet v1 (48 bytes, little-endian): `pos [f32;3] · rot quat [f32;4] · vel [f32;3] · tick u32 · flags u32` (`grounded | flying | typing | voice-active`).
   - Velocity supports dead reckoning across curved surfaces. Over gossip, frame origin is bound to the authenticated gossip sender key (mismatches dropped; D5). Avatar frames do **not** ride gossip as the transport: pre-1.0 iroh-gossip shares one Plumtree broadcast tree across senders and degrades badly under concurrent publishers, so datagrams flow over direct QUIC connections to an interest-filtered neighbor set — manifold cells (cubed-sphere/HEALPix-like cells on a sphere, angular sectors on a ring) plus neighbor ring, with relevance enter/leave driving subscriptions (lightyear Rooms pattern). Gossip carries only low-rate presence, chat, and CRDT-delta announcements (frontier + hash; deltas are fetched over streams/blobs, never flooded). Presence itself is ephemeral Awareness-style state with timeouts, never persisted.
   - Interactive scripted UGC items (vehicles, combat HUDs, gear) follow the same channel separation: 30–60 Hz local prediction reconciles shared transforms over unreliable QUIC datagrams (`ItemTransformDatagram`) and is **prohibited from writing into `LoroDoc`** (see [LOCAL-PREDICTION-ASYNC-WASM.md](LOCAL-PREDICTION-ASYNC-WASM.md)).
   - Chat uses ephemeral-but-reliable streams rendered in the viewer's existing chat UI; voice reuses WebRTC initially (Media-over-QUIC is a later option).

Authority is split per component, never held by one layer for everything:

| State | Authority | Mechanism |
|---|---|---|
| Terrain base | Nobody (deterministic) | Seed + manifold math, identical everywhere |
| Terrain edits, objects, linksets, permissions | Owner/editors | Loro CRDT + admission envelope |
| Avatar pose/animation | Each avatar's key | Signed datagrams, interest-filtered direct QUIC, receiver plausibility clamps |
| Presence/chat | Sender key | Gossip or direct streams, Awareness-style timeouts |
| Physics, scripting, economy-like invariants | World host if present, else disabled/owner-only | Host-authoritative; never CRDT |
| Membership/roles | Owner | Signed membership log with epochs, resolved before content |
| Assets | Content hash | iroh-blobs, hash referenced from CRDT |

### 5.3 Networking Tiers, Identity & UGC Assets

| Tier | Population | Transport | Status |
|---|---|---|---|
| **Solo** | 1 (offline) | Local `.lpworld` snapshot file | Core landed (`worlds-core`); viewer B0/B2 hookup pending |
| **Personal** | 1–16 invited | Direct iroh QUIC connections, host = owner's viewer (`HostSession` / `PeerSession`) | **B1 + B2 core landed**; FFI/JNI + chat + viewer hookup pending ([SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1) |
| **Hybrid / Swarm** | 17–64 | iroh-gossip 1.0 (per-sender trees + authorized topics, slow-peer backpressure) or hosted anchor (`linkpoint-worlds-host`) | Planned (B3–B4; [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §2–§3) |
| **Mesh** | 65+ / hundreds–thousands | Spatial cells + AoI tiers (full IK → simplified → impostors) | Design only |

- *Gossip cliff mitigation*: Pre-1.0 `iroh-gossip` shares a single PlumTree across publishers, which fractures under concurrent senders. Track B targets per-sender trees + authorized topics (gossip 1.0), slow-peer backpressure, and hosted handoff well before ~64 avatars. Until authorized topics ship, a topic ID is a rotatable secret — anyone who knows it and one online member can join, and eviction means a new topic epoch with members re-invited; every gossip message is signed by its author key (the forwarding neighbor is not the author), with nonce/replay windows per sender. iroh core is 1.0 but gossip/blobs/docs are pre-1.0 with a planned gossip wire break: versions stay pinned, gossip sits behind an internal `worlds-core` trait, and Linkpoint keeps its own copies of snapshot bytes until blobs is production-grade (D12). Official iroh FFI exposes QUIC streams only, confirming D2.
- *Relays*: Relay endpoints are configurable (never hardcoded) and any default is labeled replaceable in protocol and UI. Public iroh relays are for development and invites; a self-hosted `iroh-relay` (stateless, cannot decrypt traffic, ACME TLS) is required before any public directory launch, because public-relay rate limits are unpublished and tunable. Directory entries and invites carry multiple relay hints and depend on no single relay (Q4 answered Dec 14, 2026; D17). Track A's UDP circuit likewise needs forwarding or encapsulation for internet joins — LAN/direct first, UDP tunnel fallback, iroh/QUIC encapsulation for invite joins — rather than a hosted tunnel as the only path.
- *Identity*: Each person holds a recoverable **Root DID** (`did:key:z6Mk...`, Ed25519) derived deterministically from a 24-word BIP-39 recovery phrase, separated from scoped **delegated device subkeys** (stored in the platform keystore; public key is the device's `iroh` `EndpointId` and CRDT session identity, unable to sign revocations or rotations) and **creator signing subkeys** (D19; see [IDENTITY-RECOVERY.md](IDENTITY-RECOVERY.md) and `worlds-identity/`). Second devices (such as `Linkpoint-Android`) pair via a short-lived QR code + `iroh` ticket (`lpworld-pair://v1/...`) in <= 4 user actions without exporting the Root DID private key. A Root-signed, append-only BLAKE3 hash-chained `KeyStateLog` replicates over `iroh-blobs` so federated worlds reject revoked devices within one sync cycle. Backup/recovery uses a client-side encrypted vault (`lpvault/v1`: Argon2id or platform Passkey PRF + XChaCha20-Poly1305 AEAD), gated before a player's first paid marketplace purchase or first creator asset upload (offline-capable restore; never linked to Second Life identity by default, D6).
- *UGC Assets*: glTF/GLB content-addressed by **BLAKE3**, fetched via `iroh-blobs`, accompanied by a signed provenance manifest (creator Root DID, active creator signing subkey, hash, license terms) verified against the creator's replicated `KeyStateLog` across key rotations, and buyer-bound license receipts tied to the buyer's **Root DID** (surviving device wipes and multi-device pairing). Encrypted streaming, geometric watermarking, and split-execution WASM scripting are explicitly later layers; no Second Life assets (D7). The baseline hybrid remote WASM + DID-signed local fallback protocol (`MSG_SCRIPT_RPC`, RTT/timeout budgets, `wasmi` sandbox, `LoroDoc` checkpoints, and retirement escrow) is specified in [SCRIPT-RUNTIME.md](SCRIPT-RUNTIME.md) and implemented in `worlds-core/`. The companion resilience contract for those layers (50/150/500 ms remote WASM latency budgets, manifold-aware client prediction, signed read-only local shell fallback, bounded ciphertext-only LRU disk cache with RAM-only decryption, placeholder loading states, and 75% proactive session key renewal) is specified in [HYBRID-WASM-RESILIENCE.md](HYBRID-WASM-RESILIENCE.md) (D20) with a pure-Rust reference core in `worlds-core/`. High-frequency 30–60 Hz vehicle/HUD simulation runs locally from signed behavior descriptors while remote WASM stays strictly asynchronous and rate-limited (D21; see [LOCAL-PREDICTION-ASYNC-WASM.md](LOCAL-PREDICTION-ASYNC-WASM.md)).
- *Portals*: A portal is a first-class placed object type on both tracks (JanusXR's walk-through link): a link to another world — directory entry, invite link, or raw address — with a pre-traversal preview (name, thumbnail, owner key, verification state) fetched before traversal, resolving directory → invite → ticket (D18; schema in [WORLD-FORMAT.md](WORLD-FORMAT.md) §10). See-through stencil rendering (Lengyel oblique near-plane clipping, recursion cap 2–4 with cubemap fallback, ghost collider on the exit side, pre-warmed destination connection) remains a later rendering layer on top of the link object.
- *Tangent-plane gateway (optional, later)*: Protocol gateway projecting a manifold neighborhood onto a flat 256 m chart for unmodified viewers — documented compatibility bridge with known fidelity loss, never the primary manifold path (D8).

### 5.4 Platform Considerations

- **Android first**, followed by desktop (Linux, macOS, Windows), iOS, and Quest as each shell adopts `world-format` / `world-host` / `worlds-core`.
- **Flip-phone / text tier**: Directory entries and chat/presence protocols never require a GPU; worlds that cannot render on constrained devices still list honestly with platform-tier metadata.
- **XR (Quest)**: Parallel transport plus an optional "comfort horizon" reference for curved manifolds (must be validated on headset before shipping claims).
- **Performance budget**: Inherits Linkpoint Viewer's sustained frame budget on mid-tier phones; no extra full-screen passes for Worlds features; terrain generation and CRDT import run off the render thread.

---

## 6. Phased Implementation Roadmap (Phases 1–4)

The roadmap below aligns with the detailed acceptance criteria in [MVP-PLAN.md](MVP-PLAN.md) and clearly separates completed work from planned milestones.

| Phase | Scope | Track Mapping | Status |
|---|---|---|---|
| **Phase 1 — Foundational Design & Format Contract** | Author architecture, `.lpworld` specification, Filament 1.81.0 viewer compatibility contract, integration seams, subsystem specifications ([SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md)), and `world-format` KMP-shaped scaffold (`Manifest`, `WorldValidator`, `LpWorldPackage`, synthetic `.oar` import/export). | Track A: A1 (Design lock), A2 (`world-format` scaffold) | **Landed** (real OpenSim `.oar` CI fixture & `.glb` transcoder pending) |
| **Phase 2 — Local Hosting & Tier 1 Viewer Compatibility** | Build `world-host` (XML-RPC, LLSD caps, UDP `RegionHandshake`/`LayerData`/`ObjectUpdate`/`0x4175`/`AgentUpdate`), real `.oar` round-trip in CI, glTF 2.0 `.glb` → `LLMesh` + `GltfMaterial` converter, and embedded localhost launch in Linkpoint Viewer (`Android` first, verified on a second shell). Begin Track B offline planet spike (`B0`). | Track A: A2 remainder + A3 (`world-host`); Track B: B0 | **In progress — A3 `world-host` + CLI landed** (Android viewer hookup, real `.oar` CI fixture, `.glb` transcoder, and B0 viewer spike pending) |
| **Phase 3 — Standalone Explorer, LAN Sharing & Tier 2 Preview** | Deliver `world-directory` (local bundles, LAN invite-code sessions, live SL/OpenSim grid bookmarks + SLURL handoff), `world-render` (Tier 2 Filament 1.81.0 preview via `linkpoint-base` models), and standalone `explorer/` app using `Kaleaon/linkpoint-design` Ktheme + layout packs. Land `worlds-core` Rust crate + multi-peer ticket join (`B1`–`B2`, verified via `cargo test --workspace`: `f64` manifold/controller, 24-byte `f64` CRDT positions with admission, validated 48-byte QUIC avatar datagrams, and `two_peer`/`b2_core` integration proofs) and C ABI / JNI / UniFFI bindings. | Track A: A4 (Explorer + LAN); Track B: B1–B2 | **In progress — A4 `world-directory` + `explorer` CLI and B1 + B2 `worlds-core` core landed** (A4 GUI/mDNS/deep-link, `world-render`, and B2 FFI/JNI + chat + viewer hookup pending; see [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1, §4) |
| **Phase 4 — Federated Directories, Hosted Nodes & Manifold Expansion** | Launch federated internet-hosted world directory protocol with Ed25519 signed manifests, community always-on hosts (`world-host` remote + `linkpoint-worlds-host`), moderation (kick/ban by key, editor grants), swarm sync (`B3`), and ring manifold (`B4`). | Track A: Federated directory; Track B: B3–B4 | **Planned** (specified in [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §2–§3) |

> **Explicitly deferred beyond Phase 4**: Server meshing for thousands of avatars, AoI impostors, portals, hyperbolic worlds, encrypted asset streaming + geometric watermarking, WASM scripting, marketplace payments, and Media-over-QUIC voice.

---

## 7. Shared Rust Core (`linkpoint-core`), Godot 4 GDExtension & UniFFI Bindings (ADR-0001)

**`linkpoint-core` is the shared Rust crate in this repo** (`crates/linkpoint-core`),
connected to **Godot 4** via **GDExtension** (`crates/linkpoint-gdext`) for desktop,
Android, and XR builds, and exported to Kotlin via **UniFFI** (`crates/linkpoint-uniffi`)
so [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android) reuses the exact
same identity, deep-link ticket, CRDT, and packet logic. See
[ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md) and
[LINKPOINT-COMPATIBILITY-CONTRACT.md](LINKPOINT-COMPATIBILITY-CONTRACT.md).
It delegates networking, CRDT admission, and avatar packet codecs to canonical
`worlds-core` (`default-features = false`, DECISIONS D11) so every peer agrees
bit-for-bit on:

- manifold definitions and `glam` parallel-transport gravity/up-vector math,
- deterministic terrain generation from seed,
- the canonical `worlds-core` `loro` CRDT schema (`WorldDoc`) and D5 host-side diff admission rules,
- canonical `iroh` endpoint (`ALPN = b"linkpoint-worlds/1"`), `EndpointTicket` deep-link encode/decode, and tagged P2P sync,
- versioned `Linkpoint-Android` compatibility schemas (`schema_version: 1`),
- validated 48-byte ephemeral `AvatarPacket` codec and wrap-safe tick filtering.

**3D Engine & Physics (locked in ADR-0001):**

- **Godot 4** (MIT) is the selected 3D engine for native desktop (Linux/Windows/macOS),
  Android, and XR clients, communicating with `linkpoint-core` over GDExtension.
  Unselected engine candidates (Bevy, PlayCanvas) are removed; browser-first WebGPU
  deployment via PlayCanvas is out of scope for the initial native MVP.
- **Jolt Physics** (C++, MIT) with double-precision support is the selected Godot 4
  physics backend for planetary and ring-world manifolds (Rapier removed). Global
  gravity is zeroed so `linkpoint-core` drives per-body tangent-space gravity.

## 8. Persistence

A world on disk is one file: `<name>.lpworld` = CRDT snapshot + asset hash
manifest (+ optional pinned asset cache). Export/import/share as a file;
hosting pins it; peers cache what they have seen. Snapshot + seed means a
world can be re-hosted by anyone the owner trusts — federation in practice,
not just in the title.

## 9. Platform Controls, Touch Input & Android Performance Budgets

- **Android touch & mobile camera controls** (`Linkpoint-Android` & Godot 4 Android):
  - Left-thumb floating virtual thumbstick (deadzone `0.12`, outer sprint ring at `0.85`)
    with dedicated Jump and Fly buttons on the lower-right.
  - Right-half single-finger drag orbits the parallel-transport camera (pitch clamped
    `[-80°, +80°]`); two-finger pinch adjusts boom distance (`2.0 m–12.0 m`); double-tap
    recenters behind the avatar.
  - Tap-to-select + surface-normal-aligned transform gizmo ring for collaborative editing.
- **Desktop controls** (Linux, Windows, macOS): `WASD`/arrows for tangent-plane movement,
  `Space` jump, `F` fly, right-mouse drag / pointer-lock orbit look, scroll wheel boom zoom.
- **XR controls** (OpenXR / Quest): left-stick tangent locomotion or manifold teleport arc,
  head-tracked 6DoF with right-stick snap-turn (`30°`) and optional comfort horizon lock.
- **Android performance budgets** (mid-range ARM64 target, Godot Mobile renderer + ETC2/ASTC):
  - Frame time `<= 16.6 ms` (60 FPS target, 30 FPS thermal fallback), with CRDT import,
    `iroh` I/O, and terrain meshing off the render thread.
  - Draw calls `<= 120` per frame; visible scene `<= 250k` triangles; avatar LOD0
    `<= 20k` triangles (automatic `capsule_fallback` above budget).
  - Memory `<= 512 MB` total RSS (`<= 180 MB` GPU textures); cellular avatar datagrams
    capped at 20 Hz (`960 B/s` per remote avatar at 48 B/packet).
- **Flip phone**: a text client later — chat, who's nearby, world list —
  over the same protocol, no 3D. The protocol must never *require* a GPU.
