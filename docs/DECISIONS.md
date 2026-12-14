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

- **D1. No Godot/Bevy/PlayCanvas.** The guide's engine options would each
  be a second viewer on every platform. Linkpoint already has a Filament
  renderer, materials, sky/water, layout/accessibility systems in every
  shell; Worlds reuses them.
- **D2. Rust `worlds-core` for Track B; KMP for format/host/directory.**
  iroh/loro/gossip/blobs are Rust, and iroh's official Kotlin/Swift
  bindings cover only the core endpoint surface — gossip/blobs sit outside
  it. Everything that must share `linkpoint-base` types stays KMP.
- **D3. No physics engine in the MVP.** Analytic manifold heightfields are
  the collision model. Rapier is the named candidate when dynamic bodies
  arrive.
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
  - Out of scope, still duplicated elsewhere in the repo:
    `planet-gossip-mvp` (own swarm/avatar frame) and the root crate's
    glam `controller`. They are separate crates, not `worlds-core`;
    folding them in is a later call.
- **D12. Root DID separated from delegated device & creator subkeys**
  ([IDENTITY-RECOVERY.md](IDENTITY-RECOVERY.md)): players back up one
  recoverable Root DID via a 24-word BIP-39 phrase and an encrypted vault
  (`lpvault/v1`, Argon2id / Passkey PRF + XChaCha20-Poly1305); devices pair
  via QR + `iroh` tickets with scoped `EndpointId` subkeys and zero root-key
  export; a Root-signed append-only key-state log replicates over `iroh-blobs`
  for revocation and creator provenance across rotations. Custodial recovery
  is explicitly out of scope.
