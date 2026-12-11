# The `.lpworld` package

One package format for every kind of world, so the explorer, the viewer and
the host all speak about the same thing. Joe's calls (Dec 11, 2026): form
factor **both** (shared library + local host embedded in viewers, and a
standalone explorer app), sources **all three** (OpenSim `.oar`, native
`.lpworld`, live SL/OpenSim grid directory), sharing **both** (local/LAN
invite codes and federated/internet directories), refinable as time goes on.

## Two world kinds, one manifest

| | Classic world | Manifold world |
|---|---|---|
| Shape | Flat region(s), 256×256 m or varregion, **Z-up meters** | Sphere / ring / portal-linked, **Y-up** in core math |
| Contents | Prims, LLMesh, sculpts, PBR materials, terrain heightmap + 4-layer composition, EEP/Windlight, lights, particles, spatial audio | Seed-generated terrain + CRDT scene of glTF props |
| Served by | `world-host`: SL/OpenSim-compatible login/caps/UDP (evolved from the viewer's `MockGrid`) | `worlds-core`: iroh P2P, CRDT sync, avatar datagrams |
| Viewer sees | An ordinary grid entry pointing at the host (localhost/LAN/remote) — **zero new rendering code** | A native destination kind with its own session + planet renderer |
| Sources | `.oar` import, saved regions, hand-built bundles | Created in-viewer from a seed, shared by ticket |

The manifest's `kind` field decides which track loads it. Everything else —
identity, directory listing, map tile, spawn, description, tags, license —
is shared.

## Package layout

```text
<name>.lpworld  (zip)
├── world.json          manifest (below)
├── terrain/            classic: heightmap + composition; manifold: deltas only
├── scene.json          classic: object/linkset graph; manifold: CRDT snapshot
├── assets/<uuid|hash>  LLMesh / glTF / textures / audio, content-addressed
└── map.png             map tile for directory + picker
```

## Manifest (`world.json`, versioned)

```json
{
  "format": 1,
  "id": "uuid",
  "kind": "classic | manifold",
  "title": "…", "description": "…", "tags": ["…"],
  "author": { "name": "…", "key": "ed25519:…" },
  "license": "…",
  "spawn": { "position": [x, y, z], "lookAt": [x, y, z] },
  "classic": {
    "regionSize": [256, 256], "waterHeight": 20.0,
    "environment": "eep-preset-or-asset-id",
    "remoteGrid": "optional login URI / SLURL pointer"
  },
  "manifold": {
    "shape": "sphere | ring | flat", "seed": 0, "genVersion": 1,
    "radius": 64.0, "ownerKey": "ed25519:…"
  }
}
```

Unknown fields are ignored by older readers; `format` bumps only on breaking
change. A classic world may be *only* a pointer (`remoteGrid`) — that is how
live SL/OpenSim destinations appear in the same directory as local packages.

## Assets

- **Classic:** UUID-addressed LLMesh (LODs, optional skin), JPEG2000
  textures (PNG/KTX2 transcoded on demand), Ogg Vorbis audio, glTF 2.0 PBR
  via `GltfMaterial` (per-face `0x80` materials, `0x4175` overrides).
  A `.glb` → LLMesh + `GltfMaterial` import pipeline lets creators bring
  modern assets into classic worlds.
- **Manifold:** BLAKE3-addressed glTF/GLB with signed provenance manifests
  (ARCHITECTURE §6).
- **`.oar` import** is first-class: an OpenSim archive becomes a classic
  `.lpworld` with terrain, objects and assets mapped into the layout above.
  Export back to `.oar` where the mapping is lossless; where it is not, the
  exporter says what it dropped — never silently.

## Compatibility validator

`world-format` ships a validator run on import, on save and in CI for
curated worlds. It enforces the viewer's real limits, e.g.:

- max faces per object, valid LOD chain, Z-up orientation (classic),
- Filament material compatibility for the shells' pinned Filament version,
- asset reference integrity (every UUID/hash resolves inside the package
  or is declared external),
- manifest completeness (spawn inside the world, water height sane,
  environment preset exists),
- size budgets per platform tier (flip-phone directory entry must stay
  text-sized; a world that cannot load on a phone still lists honestly).

A world that fails validation can still be *listed* with its failures shown;
it cannot be silently "fixed" by dropping content.
