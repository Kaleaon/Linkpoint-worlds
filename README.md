# Linkpoint-worlds

World explorer, compatible with Linkpoint.

Linkpoint Worlds is the world-explorer sibling of the Linkpoint viewer
family, in two tracks under one package format and one picker:

- **Classic worlds** — flat, region-shaped worlds (OpenSim `.oar` archives,
  native `.lpworld` bundles, live grid bookmarks) served by a local/
  federated host speaking the exact protocol Linkpoint already renders.
  Any shell loads them with zero new rendering code.
- **Manifold worlds** — your own small non-Euclidean world: a spherical
  planetoid you can walk all the way around, later a Halo-style ring or
  portal-linked spaces, generated deterministically from a seed, edited
  collaboratively through a CRDT, and shared peer-to-peer by ticket. No
  account server, no central inventory database: your identity is a
  keypair you hold.

Form factor is **both** a shared library + local host embedded in the
viewers and a standalone explorer app; sources are **all three**; sharing
is **both** local/LAN invite codes and federated directories (Joe,
Dec 11, 2026; refinable).

It is designed to load **inside the existing Linkpoint viewer as one more
destination in the grid picker**, next to Second Life, OSgrid and Kitely —
same app, same Filament renderer, same chat and movement controls, different
protocol underneath. See [docs/VIEWER-INTEGRATION.md](docs/VIEWER-INTEGRATION.md)
for exactly how that seam works and why a World cannot simply pretend to be
another Linden grid.

## Status

**Playable Bevy vertical slice available (v0.1).** Run `cargo run` from the
repository root to launch a native 3D spherical planetoid client built with
`Bevy`, `Rapier` (`bevy_rapier3d`), `Loro`, and `iroh` (see
[docs/adr/0001-bevy-playable-vertical-slice.md](docs/adr/0001-bevy-playable-vertical-slice.md)
and [docs/PLAYTEST-AND-ROADMAP.md](docs/PLAYTEST-AND-ROADMAP.md)).

### Quickstart (Playable Vertical Slice)

```bash
# Host a private spherical planetoid (2–8 peers) and print a shareable EndpointTicket
cargo run -- host --seed 42 --radius 32

# Join a friend's planetoid using their EndpointTicket
cargo run -- join <ENDPOINT_TICKET>

# Solo offline exploration & building
cargo run -- offline --seed 42 --radius 32

# Run unit & end-to-end iroh P2P + Loro CRDT tests
cargo test
```

### Controls

- **Move:** `WASD` or Arrow keys, `Space` to jump (local tangent-space gravity + parallel-transport pole traversal)
- **Orbit Camera:** Hold Right Mouse Button + drag (or `Q`/`E`/`R`/`F`)
- **Select Shape:** `1` Cube, `2` Sphere, `3` Pillar
- **Build:** `Left Click` or `B` to place prop, `Tab`/`N` to select nearest prop, `M`/`G` to move selected prop, `X`/`Delete` to delete selected prop

The broader Linkpoint viewer-integration design docs remain in `docs/` and
deferred subsystems (portals/rings/hyperbolic manifolds, SFU/server meshing/
`Quilkin`/AoI impostors, DIDs, and the 5-layer UGC economy) are gated behind
playtest validation in [docs/PLAYTEST-AND-ROADMAP.md](docs/PLAYTEST-AND-ROADMAP.md).

## The short version

- **Worlds are manifolds, not regions.** Sphere first, ring second. Gravity
  and "up" are computed per-avatar from the surface; the camera is
  parallel-transported so walking over a pole never flips.
- **Seed + CRDT deltas.** Terrain is generated from a `u64` seed; everything
  players change (placed objects, terrain edits) is a Loro CRDT document.
  World files stay tiny and sync peer-to-peer.
- **Persistent state ≠ avatar state.** Edits go over reliable streams and
  merge conflict-free. Movement is ephemeral datagrams at 20–30 Hz and is
  never written into the CRDT.
- **Serverless first, dedicated when it grows.** 1–16 friends connect
  directly over iroh (QUIC, NAT traversal, relay fallback). Larger crowds
  promote to a community host node; server meshing for thousands is a
  documented later tier, not an MVP promise.
- **Identity is a key.** An Ed25519 keypair is your account, your iroh
  endpoint and your asset-signing identity. It is *not* linked to your
  Second Life identity by default.
- **UGC with provenance.** Assets are content-addressed (BLAKE3), signed by
  their creator, and licensed by verifiable receipt. Second Life inventory
  does not come with you — that would violate SL's ToS and creators' rights,
  so Worlds has its own asset economy from day one.

## Documents

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — system design: manifolds,
  generation, CRDT schema, networking tiers, identity, assets, security
  fixes relative to the source guide.
- [docs/VIEWER-COMPATIBILITY.md](docs/VIEWER-COMPATIBILITY.md) — the
  rendering contract: Track A protocol-native host, Track B native
  manifold session, module layout.
- [docs/WORLD-FORMAT.md](docs/WORLD-FORMAT.md) — the `.lpworld` package,
  manifest, `.oar` import, compatibility validator.
- [docs/VIEWER-INTEGRATION.md](docs/VIEWER-INTEGRATION.md) — how a World
  appears in the viewer's grid picker, what code is reused, what is new,
  and the exact seams in the current Android viewer.
- [docs/MVP-PLAN.md](docs/MVP-PLAN.md) — build slices M0–M4 with
  acceptance criteria, in dependency order.
- [docs/DECISIONS.md](docs/DECISIONS.md) — decisions taken, alternatives
  rejected, and the open questions that are Joe's to call.

## Family rules this design follows

- Each model gets its own repo: this repo owns the Worlds protocol and core;
  viewer shells consume it as a library, the same way they consume
  `linkpoint-base`.
- Open source (MIT, like the rest of Linkpoint).
- No fake data: unknown values are shown as unknown; nothing here claims a
  capability exists before it is built and verified.
