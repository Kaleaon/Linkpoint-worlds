# Decisions and open questions

## Joe's calls (Dec 11, 2026)

- **Form factor: both.** Shared library + local world host embedded in
  Linkpoint viewers, *and* a standalone world explorer app.
- **World sources: all three.** OpenSim `.oar` archives, native `.lpworld`
  bundles, and live SL/OpenSim grid directory entries.
- **Sharing/hosting: both.** Local + LAN invite-code sharing, and
  federated/internet-hosted directories. Refinable as time goes on.
- Worlds should load **as an option in the viewer's grids** — the picker is
  the front door (VIEWER-INTEGRATION.md).

## Design decisions

- **D1. Godot 4 via GDExtension + shared Rust `linkpoint-core` (Approved — see [ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md)).**
  Godot 4 is locked as the 3D engine for native desktop, Android, and XR clients,
  connected to `linkpoint-core` via GDExtension (`crates/linkpoint-gdext`). Bevy and
  PlayCanvas are removed from the MVP stack (browser-first WebGPU is out of scope).
- **D2. Shared Rust `linkpoint-core` with UniFFI Kotlin bindings for `Linkpoint-Android`.**
  `glam` manifold math, `loro` CRDT world state, `iroh` P2P transport, 32-byte
  `AvatarPacket`s, and versioned compatibility schemas (`schema_version: 1`) live in
  `crates/linkpoint-core` and are exported to Kotlin via `crates/linkpoint-uniffi` so
  `Linkpoint-Android` reuses the exact same identity, ticket, and sync logic.
  KMP modules (`world-format`) remain for `.lpworld`/`.oar` tooling.
- **D3. Jolt Physics (double-precision) as the Godot 4 physics backend (Approved — see [ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md)).**
  Jolt Physics with double-precision support is locked for planetary and ring-world
  manifolds (`physics/3d/physics_engine="Jolt Physics"`, global gravity zeroed).
  Rapier is removed.
- **D4. Coordinate split is explicit.** Classic worlds: Z-up meters,
  region-shaped, exactly as shells render today. Manifold core math:
  right-handed Y-up. Conversion only at import boundaries.
- **D5. Guide security holes are fixed, not inherited.** CRDT admission
  control (owner/editor writes only), snapshots served only to members,
  gossip avatar frames bound to sender key (no self-asserted origin),
  import caps on diffs/entities.
- **D6. Identity is a keypair, unlinked from SL by default.** Optional
  signed claim later, user's choice.
- **D7. No Second Life assets in Worlds.** ToS and creator rights;
  provenance chain starts clean. `.oar` content carries its own terms.
- **D8. Two tracks, merged from both source designs.** The Stitch
  compatibility proposal (protocol-native classic host) and the federated
  guide (native manifold worlds) are not alternatives; they are Track A
  and Track B of one product with one package format and one picker.
  Track A first for rendering proof, Track B for the non-Euclidean vision.
  A manifold world faked through the Linden protocol was considered and
  rejected: largest cost, inherits every flat-region assumption.
- **D9. `MockGrid` is the Track A seed** (not "LocalGridServer"): 610
  lines of working login/caps/UDP in the Android repo's test fixtures,
  promoted and hardened into `world-host`, fixture kept for tests.

## Open questions for Joe

- **Q1. Build order:** A2/A3 first (open an `.oar` world in the viewer
  soonest), B0 first (walk your own planet soonest), or both tracks in
  parallel loops?
- **Q2. Picker naming:** "Worlds" section in the grid list, or worlds
  interleaved with grids? Explorer app name?
- **Q3. Default planet:** radius ~64 m working assumption — smaller and
  cozier, or bigger? One starter biome or varied?
- **Q4. Relays:** iroh public relays to start, or run a Linkpoint relay
  from day one (cost/privacy/reliability)?
- **Q5. Directory trust:** curated-only listings at first, or open
  federated listings with reporting/moderation from the start?
- **D10. Blueprint amendments adopted** (ARCHITECTURE §9): TPV isolation,
  f64 positions, gossip-cliff tiering, Jolt as physics candidate,
  shallow snapshots, portal technique, optional tangent-plane gateway.
  The blueprint's React/Rust/Tauri Linkpoint audit is React-Linkpoint,
  not this family — recorded so nobody re-derives scope from it.
