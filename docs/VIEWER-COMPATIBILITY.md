# Viewer compatibility contract

How Linkpoint Worlds guarantees it renders in Linkpoint Viewer — merged
Dec 11, 2026 from the Stitch Loop compatibility proposal (Joe: both form
factors, all three sources, both sharing scopes) and the federated
non-Euclidean guide. Where the two source designs conflicted, the merge is
explicit; see DECISIONS.md.

## Rendering baseline (what shells already do)

- **Shared core `linkpoint-base`** (Kotlin Multiplatform, `commonMain`):
  SL/OpenSim login, UDP circuit, LLSD, caps, `SceneStore`, object/mesh/
  terrain decoders, `GltfMaterial`, J2K, environment/Windlight, spatial
  audio. Shells consume it natively (Android directly; Windows/Linux via
  native library + C ABI; iOS/macOS via Swift bindings).
- **Filament renderer** in every shell (Vulkan/Metal, OpenGL ES fallback on
  Android): Z-up right-handed meters for classic regions, reversed-Z,
  render-priority shells (sky → stars/aurora → clouds → opaque → water →
  transparent/particles → god rays), precompiled materials.
- **Primitives & assets:** parametric prims, LLMesh, sculpts, DCT terrain
  `LayerData` + 4-layer composition, glTF 2.0 PBR, JPEG2000, EEP,
  punctual/spot lights, particles, Ogg Vorbis spatial audio.

Worlds does not fork any of this. Classic worlds target it exactly;
manifold worlds reuse the Filament surface/materials/sky/water and input,
with a new planet renderer beside the existing one
(VIEWER-INTEGRATION.md §4).

## Track A — protocol-native classic worlds (compatibility first)

Evolve the viewer's existing **`MockGrid`** (610 lines in
`core/src/testFixtures/.../mock/MockGrid.kt`: XML-RPC login, seed
capability with EventQueueGet/GetTexture/GetMesh2/ViewerAsset/ExtEnvironment,
RegionHandshake, LayerData, ObjectUpdate family — the Stitch proposal called
this pattern "LocalGridServer") into a reusable **`world-host`** module:

- Serves a classic `.lpworld` or imported `.oar` over the exact contract
  `linkpoint-base` already speaks: HTTP XML-RPC (`/login`,
  `/get_grid_info`), LLSD caps, UDP region protocol.
- Runs embedded in the viewer (localhost, fixed port per family rule),
  on the LAN (invite code), or as a standalone/federated host.
- The viewer connects by adding the host as an ordinary grid destination.
  **Any Linkpoint shell renders the world with zero divergent code** —
  including shells that never adopt manifold support.
- MockGrid stays as the test fixture; world-host is production code with
  the fixture's wire behavior as its starting spec, hardened: real
  authentication for LAN/remote, asset serving from the package, object
  updates from the scene graph, persistence of edits back to `.lpworld`.

This track is the fastest path to "load a world in the viewer" and the
compatibility guarantee for the whole project. It is also, deliberately,
flat: classic worlds inherit region assumptions and cannot be planets.
That is what Track B is for.

## Track B — native manifold worlds (the guide's vision)

Sphere/ring worlds, seed + CRDT, iroh P2P, keypair identity — as designed
in ARCHITECTURE.md, loaded as a native destination kind in the grid picker
(VIEWER-INTEGRATION.md). Track B reuses viewer chrome, chat, movement input
and Filament primitives; it does not reuse `ViewerSession` or
`WorldRenderer`, which are Linden-shaped to their core.

## Module layout (this repo)

```text
world-format/     KMP: manifest, .lpworld reader/writer, .oar importer,
                  glTF→LLMesh/GltfMaterial converter, validator
world-host/       KMP/JVM+Native: classic world server (Track A)
world-directory/  KMP: catalog of local packages, LAN worlds, curated/
                  federated listings, grid bookmarks; "Open in Linkpoint"
worlds-core/      Rust: manifold math, generation, CRDT, iroh (Track B)
explorer/         standalone world explorer app (both-form-factor call):
                  browse/preview/manage worlds, hands off to the viewer
                  for full rendering; embedded preview only where a shell
                  already provides the renderer
```

KMP for format/host/directory because they must run inside every viewer
shell and share `linkpoint-base` types; Rust only where the libraries
force it (iroh/loro/gossip/blobs). One repo, per the family rule; shells
consume published artifacts, never copy sources.

## Compatibility rules

1. A classic world that validates (WORLD-FORMAT.md) must render in every
   current shell. A shell-specific rendering bug is a shell bug, not a
   world-format feature.
2. Wire changes to world-host are versioned and negotiated at login;
   older viewers get a clear refusal, never a half-rendered world.
3. Manifold support is additive per shell. A shell without it lists
   manifold worlds as "needs a newer Linkpoint" instead of hiding them.
4. No Second Life assets in either track (ARCHITECTURE §6). `.oar`
   worlds carry their creators' terms with them; the directory shows
   license/author from the manifest before download.
