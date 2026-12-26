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

- **D1. ~~Godot 4 via GDExtension + shared Rust `linkpoint-core`~~ *(Superseded by D11 — see [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1.1)*.**
  Previously locked Godot 4 via `crates/linkpoint-gdext` and `linkpoint-core` while
  removing Bevy and PlayCanvas. **Superseded:** `worlds-core` is the sole canonical
  client core (`uniffi` and `c-abi` features embedded directly inside `worlds-core`),
  feeding Filament 1.81.0 shells across Android, iOS, desktop, and XR. `crates/linkpoint-core`,
  `crates/linkpoint-gdext`, and the standalone root Bevy/Rapier binary have been retired.
- **D2. ~~Shared Rust `linkpoint-core` with separate `linkpoint-uniffi`~~ *(Superseded by D11 — see [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1.1)*.**
  Previously placed manifold math, `loro` CRDT state, `iroh` P2P transport, 32-byte
  `AvatarPacket`s, and versioned compatibility schemas (`SCHEMA_VERSION = 1`) in
  `crates/linkpoint-core` + `crates/linkpoint-uniffi`. **Superseded:** all of these
  contracts — upgraded to `f64` manifold math, 48-byte `AvatarPacket`s, `WorldDoc`
  admission, ACLs, voice, safety, backup, procedural generation, and `compat`
  (`SCHEMA_VERSION = 1`) — now live directly inside `worlds-core` behind the `uniffi`
  (`worlds-core/src/ffi.rs`) and `c-abi` (`worlds-core/src/c_abi.rs`, `worlds_core.h`)
  features. KMP modules (`world-format`) remain for `.lpworld`/`.oar` tooling.
- **D3. ~~Jolt Physics (double-precision) as the Godot 4 physics backend~~ *(Superseded by D11)*.**
  Previously locked Jolt Physics inside Godot 4 and removed Rapier. **Superseded:**
  with Godot 4 and the root Bevy/Rapier binary retired, `worlds-core` owns deterministic
  `f64` planetary and ring-world manifold kinematics (`manifold`/`terrain`) with
  camera-relative `f32` projection at the FFI/C ABI boundary for Filament 1.81.0 shells.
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
- **D10. Blueprint amendments adopted** (ARCHITECTURE §9): TPV isolation,
  f64 positions, gossip-cliff tiering, Jolt as physics candidate,
  shallow snapshots, portal technique, optional tangent-plane gateway.
  The blueprint's React/Rust/Tauri Linkpoint audit is React-Linkpoint,
  not this family — recorded so nobody re-derives scope from it.
- **D11. One canonical `worlds-core` (consolidation, Dec 13, 2026).**
  The crate carried two overlapping implementations: B1
  (`manifold`/`terrain`/`packet`/`world_doc`/`net` + `worlds-host`,
  verified against B0 vectors and a two-peer relay proof) and
  Stitch-merged (`controller`/`math`/`crdt`/`sync`/`swarm` + a second
  CLI). Canonical is B1. Keep/delete, module by module:
  - `manifold`/`terrain`/`packet`/`world_doc`/`net` — **keep**. f64
    throughout (D10), admission-enforced, sender-attributed.
  - `crdt` — **delete**: same Loro schema as `world_doc` minus
    admission/owner/profile; its one extra, `reparent_object`, was
    salvaged into `world_doc`.
  - `math`/`controller` — **delete**: f32 duplicates of the f64
    manifold + `LocalPlanet` tick. Their camera-mode and
    `PhysicsQuery` ideas are B2 input, to be rebuilt on f64, not kept
    as a second movement implementation.
  - `sync` (`planet-sync/1`) — **delete as transport, salvage the
    idea**: its version-vector delta exchange was genuinely ahead of
    `net`'s snapshot-only join, so `world_doc` gained
    `version_vector`/`export_updates_since` and `net` now answers a
    rejoining peer with a delta. Its concurrency caps/metrics/
    fallback-peer logic is B3 input. It served snapshots to anyone
    who connected — no admission — so it could not stay as-is (D5).
  - `swarm` (iroh-gossip) — **delete, rebuild at B3**: it imported
    gossip CRDT diffs with no admission check and trusted a
    self-asserted avatar origin, both D5 violations. B3 gossip must
    route diffs through `world_doc` admission bound to the
    authenticated sender, carry `packet::AvatarPacket` (not a second
    frame format), and use per-sender trees + authorized topics
    (gossip-cliff tiering, ARCHITECTURE §3.2).
  - Second CLI (`src/main.rs`) — **delete**; `worlds-host` is the CLI.
  - `sync_integration` tests — **delete with the modules they
    tested**. Root cause of the VM fail/hang: peers bound ephemeral
    direct-UDP endpoints (`presets::Minimal`, no relay), and this
    VM's approval layer blocks direct localhost UDP sends (proven
    during B1), so connections never landed and tests hung to their
    timeouts; the 30-peer case also cannot run under the fixed-port
    rule. The canonical suite runs relay-only on fixed ports
    18806/18807 and is fully inside `worlds-core/verify.sh` — no
    exclusions.
  - **Workspace-wide consolidation completed**: `planet-mvp`,
    `planet-gossip-mvp`, `crates/linkpoint-*`, and the root Bevy crate
    have been retired (with unique ACL session and swarm E2E tests plus
    UniFFI/C-ABI bindings consolidated into `worlds-core`), and internal
    `worlds-core` modules (`direct`, `session`, `mesh`, `mesh_packet`,
    `avatar`, `protocol`, `swarm`) share the single canonical `ALPN`
    (`b"linkpoint-worlds/1"`) and validated 48-byte `AvatarPacket`.
- **D12. Keep iroh + Loro; admission envelope is the security core
  (Dec 14, 2026 research, [RESEARCH-2026-12-14.md](RESEARCH-2026-12-14.md)).**
  Nothing surveyed beats Rust `worlds-core` + iroh + Loro for Track B,
  and official iroh FFI covering QUIC streams only confirms D2. iroh
  core is 1.0; gossip/blobs/docs are pre-1.0 (gossip has a planned
  wire-breaking 1.0 with authorized topics and per-sender trees), so
  versions stay pinned, gossip is wrapped behind an internal trait,
  topic IDs are rotatable secrets, and Linkpoint keeps its own
  snapshot bytes. Loro merges whatever it is handed and its peer ID
  is not an identity, so every update is admitted through a signed
  envelope (author, membership epoch, version-vector span, hash;
  editor-at-epoch, size/rate/op caps, quarantine-fork import) before
  merge, and unadmitted updates are never relayed. Avatar datagrams
  ride direct QUIC to interest-filtered neighbors, never gossip.
  Automerge, iroh-docs, and Holepunch Autobase are watch-list
  fallbacks; libp2p, Gun, Matrix-as-system, and a Bevy dependency
  are avoided.
- **D13. No JVM in the viewer or embedded host.** Soulshale's
  embedded-JVM Bukkit layer buys legacy plugin compatibility at
  hundreds of MB and mobile/sandbox costs Linkpoint has no equivalent
  ecosystem to justify. If OpenSim/LSL compatibility is ever pursued,
  it lives in an optional host-side sidecar process with resource
  limits, never in a viewer shell.
- **D14. Plugin tiering, world code untrusted by default.**
  Declarative behaviors in the manifest first; then a Lua-like
  sandbox (instruction/memory/time budgets, no filesystem or network
  except host-mediated APIs, declared permissions); then signed,
  permissioned, hot-unloadable WASM components (standalone/desktop
  first, iOS runtime constraints planned for); a stable versioned C
  ABI only at the `worlds-core` FFI boundary. Native code is
  first-party/trusted only and is never loaded from a world package.
  Plugin API licensing stays separable from host licensing (Pumpkin's
  split); mod/script security is never disabled (Luanti).
- **D15. Directory listing vs curation are separate layers (answers
  Q5).** Entries are owner-signed, sequence-numbered, expiring, and
  tombstone-able, served by untrusted indexes that cannot forge them;
  multiple directories merge by `(world_id, seq)`, none canonical.
  Listing is permissionless; visibility is curated via separate
  signed curation/block lists. Directory acceptance never gates
  world existence — invite tickets work with no directory — and
  listing is opt-in over sovereign worlds. Identity records are
  signed and sequence-numbered; `did:key` is an encoding, not the
  identity system. Social graph (friends, presence, blocklists)
  rides the keypair identity layer, separate from any world host.
- **D16. Permission bits are not DRM.** Anything rendered can be
  extracted; a visiting host or client can copy what it can reach
  (Hypergrid's documented property). Format and host docs state this
  honestly, offer outbound-permission switches, and never sell
  permission flags as enforcement. Assets that must not be copied
  must not be sent in usable form.
- **D17. Relay strategy (answers Q4).** Public iroh relays for
  development and invites; a self-hosted `iroh-relay` before any
  public directory launch (public limits are unpublished); entries
  and invites carry multiple relay hints; any shipped default
  directory/relay is labeled replaceable in protocol and UI from day
  one. No hosted tunnel is ever the only internet path.
- **D18. Portals are link objects; tickets bind versions.** A portal
  is a placed, walk-through link object on both tracks with
  pre-traversal preview, resolving directory → invite → ticket
  (JanusXR); see-through stencil rendering is a later layer. Join
  tickets bind seed + generator version + world-document schema
  version so incompatible peers refuse cleanly (Croquet). Role
  ladder (owner/editor/builder/visitor/banned) is owner-signed
  state with epochs, resolved before content.
- **D19. Root DID separated from delegated device & creator subkeys**
  ([IDENTITY-RECOVERY.md](IDENTITY-RECOVERY.md)): players back up one
  recoverable Root DID via a 24-word BIP-39 phrase and an encrypted vault
  (`lpvault/v1`, Argon2id / Passkey PRF + XChaCha20-Poly1305); devices pair
  via QR + `iroh` tickets with scoped `EndpointId` subkeys and zero root-key
  export; a Root-signed append-only key-state log replicates over `iroh-blobs`
  for revocation and creator provenance across rotations. Custodial recovery
  is explicitly out of scope.
- **D20. Hybrid client prediction with signed read-only local shell fallback**
  ([HYBRID-WASM-RESILIENCE.md](HYBRID-WASM-RESILIENCE.md)): Interactive UGC
  keeps proprietary WASM logic strictly on creator/host nodes (no replication
  to untrusted peers) while clients run f64 parallel-transport kinematic
  prediction, enforce 50/150/500 ms latency budgets, degrade cleanly to
  signed read-only local shells on timeout, cache only BLAKE3-addressed
  ciphertext on disk with LRU eviction, decrypt meshes strictly in RAM, and
  renew session keys at 75% lifetime.
- **D21. Local 30–60 Hz prediction + asynchronous remote WASM**
  ([LOCAL-PREDICTION-ASYNC-WASM.md](LOCAL-PREDICTION-ASYNC-WASM.md)):
  Interactive UGC items (vehicles, combat HUDs, gear) run deterministic
  30–60 Hz kinematics and HUD visuals locally from signed behavior
  descriptors, reconcile shared transforms over unreliable QUIC datagrams
  (never `LoroDoc`), and keep creator-hosted WASM strictly asynchronous
  (event-driven + <= 1–2 Hz batched heartbeats) with deterministic rollback,
  visual smoothing, and safe `OfflineLocal` degradation.

- **D22. Primitive programs as the Worlds asset layer (Dec 18, 2026).**
  Joe's inverse-procedural-compilation research is adopted in stages:
  signed analytic primitives (8 shape params + transform + CSG sign +
  material slot) in a canonical SoA binary container (WORLD-FORMAT
  §12), complementing the forward-authored §11 `procedural` recipes.
  Slice 1 lands the Rust `worlds-core` core (SDF, bounded meshing,
  codec, budgets; measured 31 B/primitive + 44 B fixed). Kotlin mirror
  and manifest wiring, the offline inverse compiler, and avatar chunks
  (RIG/SKIN/CLOTH/ANIM) follow, each gated on a measured byte budget.
  The research's ~16 KB character figure is illustrative/unverified;
  no size claim ships without a measured encode. D7 still holds: no
  Second Life assets, creator-owned imports only.

- **D23. Inverse compiler v0 is greedy occupancy fitting, no ML
  (Dec 18, 2026).** Joe chose the inverse compiler next after slice 1.
  `worlds-core/src/inverse_compiler.rs` samples a creator-owned mesh
  (indexed input or OBJ `v`/`f`; glTF out of scope for v0) into a
  bounded occupancy grid and greedily adds signed primitives —
  residual/false-positive component candidates, negative carving,
  coordinate-descent refinement — emitting a §12 program plus a
  measured size/IoU/surface-error/loss report (lossless-or-explicit).
  Deterministic: same input + options => identical bytes. Axis-aligned
  rounded boxes only in v0; rotation/taper fitting, Kotlin mirror,
  manifest wiring, and avatar chunks remain later slices. D7 holds.

## Open questions for Joe

> Q1–Q3 remain open for Joe's final sign-off; each carries a **Recommended Default** used by [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) so implementation is unblocked until Joe confirms or overrides. Q4 and Q5 were answered on Dec 14, 2026 (D17 and D15).

- **Q1. Build order:** A2/A3 first (open an `.oar` world in the viewer
  soonest), B0 first (walk your own planet soonest), or both tracks in
  parallel loops?
  - **Recommended Default:** **Parallel tracks with Track A viewer-hookup gate first** — complete the A3 Android viewer hookup (localhost `world-host` launch) as the first visual proof while finishing the B2 FFI/JNI bridge in `worlds-core` in parallel, keeping `WorldSession` ([VIEWER-INTEGRATION.md](VIEWER-INTEGRATION.md) §5, [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §1) as the single seam so neither track blocks the other.
  - **Rationale:** `world-host` (A3), `world-directory`/`explorer` CLI (A4), and `worlds-core` (B1 + B2 core) have already landed on `main`; gating on A3 Android viewer hookup proves end-to-end rendering with zero new renderer code while B2 FFI/JNI advances concurrently behind a locked boundary.
- **Q2. Picker naming:** "Worlds" section in the grid list, or worlds
  interleaved with grids? Explorer app name?
  - **Recommended Default:** **Dedicated "Worlds" section inside the existing grid/destination picker** (below or beside Grids, with distinct planet/region glyphs rather than interleaved unlabelled rows); standalone app named **Linkpoint Worlds Explorer** (short UI label: **Worlds Explorer**).
  - **Rationale:** Visual separation keeps Second Life / OpenSim grids clearly distinguished from local and manifold Linkpoint Worlds, reinforcing Second Life TPV isolation (no credential or ToS ambiguity) while preserving a single front door.
- **Q3. Default planet:** radius ~64 m working assumption — smaller and
  cozier, or bigger? One starter biome or varied?
  - **Recommended Default:** **Radius `64 m` default** (~402 m equator walk, ~60–90 s jog; configurable per world from `32 m` cozy asteroid to `512 m+` world via `PlanetParams.radius`) with **one deterministic starter biome** ("Temperate Meadow" height/slope-driven grass/rock/sand shading) in `gen_version = 1`, reserving multi-biome climate noise for `gen_version = 2`.
  - **Rationale:** `64 m` is already locked in `worlds-core/src/terrain.rs` (`PlanetParams::default()`) and shared B0/B1 vectors; deferring multi-biome climate noise to `gen_version = 2` guarantees existing worlds never reshape when new generators ship.
- **Q4. Relays:** iroh public relays to start, or run a Linkpoint relay
  from day one (cost/privacy/reliability)? — *Answered Dec 14, 2026
  (D17): public relays for development/invites, self-hosted relay
  required before any public directory launch, relay hints in entries
  and invites, defaults labeled replaceable.*
  - **Implementation Note:** `worlds-core/src/net.rs` already supports both `presets::N0` and custom `iroh::RelayMap` (`bind_relay_with_key`), matching D17's requirement to never hardcode relay URLs (see [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §3.2).
- **Q5. Directory trust:** curated-only listings at first, or open
  federated listings with reporting/moderation from the start? —
  *Answered Dec 14, 2026 (D15): neither gate; listing is
  permissionless signed entries in untrusted indexes, visibility is
  curated through separate signed curation/block lists.*
  - **Implementation Note:** Paired with Ed25519 manifest/listing signature verification (`Verified` / `Unsigned` / `Invalid Signature`), baseline A4/B2 maturity ratings (`G`/`M`/`A` or `Unrated`) and content warnings before download, Ed25519-signed abuse reports (`SignedAbuseReport`) escalated to operator review, and local peer mute/block plus Avatar Safety Shield operating offline and over direct iroh connections without a central moderation server (see [SUBSYSTEM-SPECS.md](SUBSYSTEM-SPECS.md) §3.4).
