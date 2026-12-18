# The `.lpworld` Bundle Format & World Sources Specification

> **Status note**: Core manifest models (`world.json`, `scene.json`), the optional `procedural` generator block schema/codec/validator (`Procedural.kt`), zip packaging (`LpWorldPackage`), baseline validation (`WorldValidator` / `ViewerLimits`), and synthetic `.oar` import/export are **implemented** in `world-format/` (A2 scaffold). Extended scene components, binary terrain DCT encoding, glTF 2.0 `.glb` transcoding, runtime procedural synthesis in `worlds-core` / viewer shells, and live directory feeds specified below are **target v1 contracts** for follow-up phases and are clearly marked where not yet implemented.

---

## 1. Unified Package Model

One portable bundle format (`.lpworld`) represents both world tracks so the standalone explorer, Linkpoint Viewer shells, and `world-host` operate on a single container:

| Dimension | Classic World (`kind: "classic"`) | Manifold World (`kind: "manifold"`) |
|---|---|---|
| **Geometry & Coordinates** | Flat region(s), `256×256 m` or varregion (`N×16 m`), **Z-up right-handed meters** | Sphere / ring / flat manifold, **Y-up** in `worlds-core` math (`f64` world-space) |
| **Contents** | Prims, `LLMesh`, sculpts, glTF 2.0 PBR (`GltfMaterial`), heightmap + 4-layer `TerrainComposition`, EEP/Windlight, lights, particles, spatial audio | Seed-generated terrain + Loro CRDT scene of glTF props |
| **Served by** | `world-host` (Tier 1 SL/OpenSim protocol) or `world-render` (Tier 2 Filament preview) | `worlds-core` (iroh QUIC, CRDT sync, avatar datagrams) |
| **Sources** | OpenSim `.oar` import, native `.lpworld` builds, live SL/OpenSim grid pointer (`remoteGrid`) | Created in-viewer from a `u64` seed, shared by ticket |

---

## 2. Directory & Archive Layout

A `.lpworld` bundle is a standard ZIP archive (using `STORED` for already-compressed assets like `.j2k`, `.ogg`, `.png`, `.glb`, and `DEFLATED` for JSON/XML/raw heightmaps) or an unpacked directory with the identical layout during authoring:

```text
<world-name>.lpworld  (ZIP archive or directory)
├── world.json                  # Required: versioned manifest (Section 3)
├── map.png                     # Recommended: 256×256 (or 512×512) top-down map tile
├── terrain/
│   ├── heightmap.r32           # Classic: little-endian IEEE-754 float32 heights (regionX * regionY)
│   ├── composition.json        # Classic: 4-layer TerrainComposition texture UUIDs & elevation bands
│   └── deltas.bin              # Manifold: sparse CRDT terrain deltas (optional)
├── scene.json                  # Classic: Z-up object/linkset graph & parcels (Section 5)
├── crdt.loro                   # Manifold: Loro CRDT shallow snapshot (optional)
├── environment/
│   └── default.llsd            # Optional: EEP/Windlight preset asset (LLSD XML/binary)
├── assets/
│   ├── <uuid>                  # Classic: UUID-addressed raw asset payloads (LLMesh, GltfMaterial,
│   │                           #          J2K/PNG/KTX2 textures, Ogg Vorbis audio)
│   ├── <uuid>.meta.json        # Optional: asset MIME/type, original format, source provenance
│   └── <blake3-hex>.glb        # Manifold: BLAKE3 content-addressed glTF/GLB + provenance manifest
├── plugins/                    # Optional: plugin bundles (Section 10.3); declarative/Lua/WASM only,
│   └── <bundle>/plugin.json    #          signed manifest with declared permissions; never native/JVM
└── signatures/
    └── manifest.sig.json       # Optional: Ed25519 signature over canonical world.json + digest table
```

### Versioning & Forward Compatibility

- `format` is an integer schema version (currently `1`). It increments **only** on breaking changes.
- Readers **must ignore unknown JSON fields** (`ignoreUnknownKeys` semantics, already enforced in `world-format/src/commonMain/.../Manifest.kt`).
- Optional subdirectories (`terrain/`, `environment/`, `assets/`, `signatures/`) may be omitted when empty — for example, a pointer-only live grid bookmark bundle contains only `world.json` and optionally `map.png`.

---

## 3. Manifest Schema (`world.json` & LLSD Equivalence)

### 3.1 JSON Schema (Aligned with `Manifest.kt`)

```json
{
  "format": 1,
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "kind": "classic",
  "title": "Harbor Sanctuary",
  "description": "Coastal harbor imported from OpenSim OAR with PBR materials.",
  "tags": ["coastal", "pbr", "oar-import"],
  "author": {
    "name": "Creator Name",
    "key": "ed25519:base64url-public-key"
  },
  "license": "CC-BY-4.0",
  "maturity": "G",
  "contentWarnings": [],
  "spawn": {
    "position": [128.0, 128.0, 25.0],
    "lookAt": [129.0, 128.0, 25.0]
  },
  "classic": {
    "regionSize": [256, 256],
    "waterHeight": 20.0,
    "environment": "eep:midday-default-or-asset-uuid",
    "remoteGrid": ""
  },
  "manifold": null,
  "externalAssets": [
    "89556747-24cb-43ed-920b-47caed15465f"
  ]
}
```

### 3.2 Field Reference

| Field | Required | Status in A2 | Description |
|---|---|---|---|
| `format` | Yes | Implemented | Schema version integer (`1`). |
| `id` | Yes | Implemented | Stable UUIDv4 (or content ID) identifying the world. |
| `kind` | Yes | Implemented | `"classic"` or `"manifold"`. |
| `title` | Yes | Implemented | Human-readable world name. |
| `description` | No | Implemented | Plain-text summary for explorer/directory cards. |
| `tags` | No | Implemented | Discovery tags (lowercase kebab-case recommended). |
| `author` | No | Implemented | `{ "name": "...", "key": "ed25519:..." }`. |
| `license` | Recommended | Implemented | SPDX identifier or license string; blank triggers a validator warning (`license unknown`). |
| `maturity` | Recommended | Implemented | Optional content rating (`"G"`, `"M"`, or `"A"`). Omitted values default to unrated with a validator warning; unrecognized values fail validation (`format` stays `1` for backward compatibility). |
| `contentWarnings` | No | Implemented | Optional list of content warning tags displayed beside maturity, author, and license before download. |
| `spawn` | Yes | Implemented | `{ "position": [x, y, z], "lookAt": [x, y, z] }` in world coordinates (Z-up meters for classic; Y-up for manifold). |
| `classic.regionSize` | Classic | Implemented | `[widthMeters, heightMeters]`: standard `[256, 256]` or varregion multiples of `16 m` (e.g., `[512, 512]`, `[1024, 1024]`). |
| `classic.waterHeight` | Classic | Implemented | Water plane Z elevation in meters (valid range `[-10.0, 1000.0]`, default `20.0`). |
| `classic.environment` | Classic | Implemented | EEP/Windlight preset identifier or UUID of an asset in `assets/` / `environment/`. Empty string uses the viewer default. |
| `classic.remoteGrid` | Classic | Implemented | Optional live SL/OpenSim login URI or SLURL (`secondlife://`, `hop://`, `linkpoint://`). A classic bundle may be pointer-only. |
| `manifold` | Manifold | Implemented | `{ "shape": "sphere\|ring\|flat", "seed": "<u64 decimal string>", "genVersion": 1, "radius": 64.0, "ownerKey": "ed25519:..." }`. `seed` is stored as a decimal string so JSON IEEE-754 doubles cannot round 64-bit integers. |
| `externalAssets` | No | Implemented | List of asset UUIDs/hashes intentionally resolved externally (e.g., default library textures) so `WorldValidator` does not flag them as dangling. |
| `procedural` | No | Implemented (schema + validator) | Optional `.kkrieger`-inspired deterministic procedural generator block (`version`, `seed`, `budgets`, `operators`, `outputs`; Section 11). Omitted when not used; `format` stays `1`. |

### 3.3 LLSD Equivalence

When `world-host` exposes world metadata over SL/OpenSim LLSD capabilities (or when `environment/*.llsd` is embedded), `world.json` maps deterministically to an LLSD `map`:

- JSON strings → LLSD `string` (or `uuid` when matching canonical UUID format for `id` and asset UUID fields).
- JSON numbers → LLSD `integer` (`format`, `regionSize[]`, `genVersion`) or `real` (`waterHeight`, `radius`, `spawn` vectors).
- JSON arrays/objects → LLSD `array` / `map`.

---

## 4. Terrain Representation

### 4.1 Classic Terrain (`terrain/heightmap.r32` + `terrain/composition.json`)

- **Heightmap**: Packed little-endian 32-bit IEEE-754 floats (`Float32`) in row-major order (`y` from `0` to `regionY - 1`, `x` from `0` to `regionX - 1`), at **1 sample per meter** (`256 × 256 = 65,536` samples = 256 KiB for a standard region; `W × H` samples for a varregion).
- **4-Layer `TerrainComposition`** (`terrain/composition.json`, planned for Phase 2):

```json
{
  "detailTextures": [
    "b8d3965a-ad78-bf43-699b-bff8eca6c975",
    "abb783e6-3e93-26c0-248a-247666855da3",
    "179cdbda-3f6e-5d47-5e1e-9d16e54b58f2",
    "beb169c7-11ea-fff2-efe5-0f24dc881df2"
  ],
  "startHeights": [10.0, 10.0, 10.0, 10.0],
  "heightRanges": [60.0, 60.0, 60.0, 60.0]
}
```

- **Mapping to Wire `LayerData` Patches (Tier 1 `world-host`)**:
  - `world-host` slices the heightmap into **16×16-meter patches** (`16 × 16 = 256` patches for a `256×256 m` region; `(regionX/16) × (regionY/16)` for varregions).
  - Each 16×16 patch is quantized and 2D-DCT encoded into SL/OpenSim `LayerData` (`LayerType = Land` / `0x4C` for 256×256 m, `LandExtended` / `0x4D` for varregions) and streamed over UDP after `RegionHandshake`.
  - `detailTextures[0..3]`, `startHeights[0..3]`, and `heightRanges[0..3]` populate the `RegionHandshake` packet verbatim so `linkpoint-base`'s `TerrainDecoder` renders identical 4-layer splat blending.
- **Tier 2 Preview**: `world-render` loads `heightmap.r32` and `composition.json` directly into `TerrainDecoder` without DCT encode/decode overhead.

### 4.2 Manifold Terrain

- Base terrain is regenerated deterministically from `manifold.seed`, `manifold.genVersion`, `manifold.shape`, and `manifold.radius`.
- Only sparse player edits are persisted in `crdt.loro` / `terrain/deltas.bin`.

---

## 5. Scene Graph Representation (`scene.json`)

Classic scenes use **Z-up right-handed meters** matching Linkpoint Viewer and OpenSim.

### 5.1 Implemented A2 Core Object Schema (`WorldObject` in `Manifest.kt`)

```json
{
  "objects": [
    {
      "id": "11111111-2222-3333-4444-555555555555",
      "name": "Dock Pillar",
      "position": [128.0, 132.5, 21.2],
      "rotation": [0.0, 0.0, 0.0, 1.0],
      "scale": [0.5, 0.5, 4.0],
      "linkNum": 1,
      "parentId": "",
      "profileCurve": 1,
      "pathCurve": 16,
      "faces": 6,
      "materials": 1,
      "maxVerticesPerFace": 24,
      "sculptTexture": "",
      "sculptType": 0,
      "textureEntry": "<base64-sl-texture-entry>",
      "extraParams": "<base64-sl-extra-params>",
      "particleSystem": "<base64-sl-particle-block>",
      "text": "",
      "soundId": "",
      "assetRefs": [
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
      ]
    }
  ],
  "parcels": [
    {
      "id": "99999999-8888-7777-6666-555555555555",
      "name": "Harbor Plaza",
      "description": "Public landing area"
    }
  ]
}
```

### 5.2 Complete Classic Scene Component Mapping (A2 + Planned Phase 2 Typed Extensions)

| Concept | Representation in `.lpworld` | Wire / `linkpoint-base` Target |
|---|---|---|
| **Linksets** | Root prim has `parentId: ""` (`linkNum: 1` or `0`) and region-space `position`/`rotation`; child prims reference root via `parentId` with parent-relative `position`/`rotation`. Max `< 256` parts per linkset (`ViewerLimits.MAX_LINKED_PARTS = 255`). | `SimObject.parentId` / `ObjectUpdate` `ParentID` |
| **`PrimParams`** | `profileCurve`, `pathCurve` (implemented in A2) + optional typed `primParams` object (planned: `pathBegin/End`, `pathScaleX/Y`, `pathShearX/Y`, `pathTwist/Begin`, `pathTaperX/Y`, `pathRevolutions`, `pathSkew`, `profileBegin/End`, `profileHollow`). | `SimObject` parametric prim generator |
| **`SculptInfo` / `LlMesh`** | `sculptTexture` (UUID of sculpt map or `LLMesh` asset) + `sculptType` (bits `0..2`: `1` sphere, `2` torus, `3` plane, `4` cylinder, `5` **mesh**; flags `0x40` invert, `0x80` mirror). | `SculptInfo` / `LlMesh` (`ExtraParams` `0x30` Sculpt / `0x60` Mesh) |
| **`TextureEntry`** | Base64-encoded SL binary `TextureEntry` (`textureEntry`, preserved verbatim in A2) + optional structured per-face JSON overrides (planned: texture UUID, RGBA color, repeats U/V, offsets U/V, rotation, fullbright, glow, bump/shiny, `mediaFlags`). | `ObjectUpdate.TextureEntry` / `SimObject.textureEntry` |
| **`PARAMS_RENDER_MATERIAL` (`0x80`)** | Carried inside `extraParams` (`0x80` block) and optionally mirrored in typed `renderMaterials: [{ "face": 0, "materialId": "<uuid>" }]` (planned) pointing to `GltfMaterial` assets in `assets/<uuid>`. | `ExtraParams` type `0x80` base PBR material UUID per face |
| **`0x4175` Per-Face `MaterialOverride`** | Optional `materialOverrides: [{ "face": 0, "gltfOverride": { ... } }]` (planned) capturing runtime per-face `KHR_texture_transform`, factor, or texture overrides. | UDP `GenericStreamingMessage` (`0x4175`) → `SimObject` `ResolvedPbr` |
| **`LightParams` / `LightImageParams`** | Carried inside `extraParams` (`0x20` Light / `0x40` LightImage) and optionally mirrored in typed `light` (`color`, `intensity`, `radius`, `falloff`, `projectorTexture`, `fov`, `focus`, `ambiance`). | Filament punctual/spot light + projector map |
| **`ParticleParams`** | Base64-encoded SL `ParticleSystem` block (`particleSystem`, preserved in A2) + optional typed JSON mirror (planned). | `SimObject.particleSystem` |
| **`ObjectSound`** | `soundId` (UUID of `.ogg` Vorbis asset in `assets/`) + optional `soundGain`, `soundFlags` (looping/spatial). | `ObjectUpdate.Sound` / spatial audio engine |

---

## 6. UUID-Addressed Asset Store & glTF 2.0 Conversion Pipeline

### 6.1 Classic Asset Types (`assets/<uuid>`)

Every classic asset referenced by `scene.json`, `terrain/composition.json`, or `world.json` is stored under `assets/<uuid>` (lowercase canonical UUID) unless declared in `externalAssets`:

| Asset Type | Format inside `.lpworld` | Wire Delivery (`world-host`) | Viewer Contract |
|---|---|---|---|
| **Mesh (`LLMesh`)** | Standard SL `LLMesh` binary: LLSD header (map of `high_lod`, `medium_lod`, `low_lod`, `lowest_lod`, `physics_shape`, `skin` byte offsets/sizes) followed by zlib-compressed LLSD blocks. | `GetMesh2` / `ViewerAsset` | Max `45` faces (`MAX_TES`), `65,534` verts/face, `4` joint weights/vertex, `< 50 MiB`. |
| **PBR Material (`GltfMaterial`)** | LLSD envelope matching SL/Linkpoint PBR material asset format: `{ "version": "1.1", "type": "GLTF 2.0", "data": "<glTF 2.0 JSON string>" }` referencing texture UUIDs in `images[].uri`. | `ViewerAsset` (`type=material`) | Mapped to Filament 1.81.0 `ResolvedPbr` (`BASE_COLOR`, `NORMAL`, `METALLIC_ROUGHNESS`, `EMISSIVE`, `KHR_texture_transform`, `OPAQUE`/`BLEND`/`MASK`, `doubleSided`). |
| **Textures** | `.j2k` (JPEG2000 codestream, native SL parity) **or** lossless PNG / KTX2 source (transcoded to `.j2k` on demand by `world-host` for Tier 1, or uploaded directly to GPU in Tier 2). | `GetTexture` / `ViewerAsset` (HTTP Range progressive J2K) | Max `2048×2048` px (`ViewerLimits.MAX_TEXTURE_DIMENSION`), power-of-two recommended; sRGB for baseColor/emissive, linear for normal/metallicRoughness/alpha. |
| **Audio** | `.ogg` (Ogg Vorbis, mono for 3D spatialization, 44.1 kHz recommended). | `ViewerAsset` (`type=sound`) | Decoded by Linkpoint Viewer audio pipeline (`ObjectSound`). |
| **Environment** | LLSD EEP/Windlight preset (`sky`, `water`, `daycycle`). | `ExtEnvironment` capability | Consumed by `linkpoint-base` `Environment`. |

### 6.2 glTF 2.0 (`.glb`) → `LLMesh` + `GltfMaterial` Conversion Pipeline (Planned — Phase 2)

To let creators author modern PBR assets in Blender/glTF tools and import them into classic `.lpworld` bundles:

1. **Coordinate & Transform Normalization**:
   - Convert glTF right-handed **Y-up** geometry to classic **Z-up** right-handed meters (`(x, y, z) -> (x, -z, y)`).
   - Validate bounding-box scale against `ViewerLimits` (`0.01 m` min, `64 m` SL / `256 m` OpenSim max).
2. **Material Splitting & Caps**:
   - Split meshes exceeding `8` materials per part (`ViewerLimits.MAX_MATERIALS_PER_PART`) or `65,534` vertices per face (`ViewerLimits.MAX_VERTICES_PER_FACE`) into linked child parts (`parentId` pointing to root, `< 256` total parts).
3. **UV, Normal & Alpha Parity**:
   - Handle glTF V-axis UV convention vs. legacy Blinn-Phong (`TextureEntry`) UV orientation.
   - Preserve OpenGL **Y+ normal maps** (matching Filament and SL glTF PBR).
   - Keep alpha and metallic-roughness channels in **linear** space; base color and emissive in **sRGB**.
4. **LOD & Skinning Generation**:
   - Emit `high_lod` from source geometry and auto-decimate `medium_lod`, `low_lod`, and `lowest_lod` blocks (plus simplified `physics_shape`) when not explicitly supplied.
   - Clamp/renormalize skeletal skinning to **4 joint influences per vertex** (`ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX = 4`).
5. **Asset Emission**:
   - Assign deterministic UUIDv5 (or fresh UUIDv4) to each emitted texture, `GltfMaterial` LLSD envelope (`{version: "1.1", type: "GLTF 2.0", data: ...}`), and `LLMesh` binary.
   - Bind `GltfMaterial` UUIDs onto the object's `ExtraParams` (`PARAMS_RENDER_MATERIAL` `0x80`) and register all emitted UUIDs in `assetRefs`.

### 6.3 Manifold Assets (Track B)

Manifold worlds store glTF/GLB assets content-addressed by **BLAKE3** hash (`assets/<blake3-hex>.glb`) accompanied by a signed Ed25519 provenance manifest (`creatorKey`, `hash`, `license`). No Second Life assets are ever imported into either track ([ARCHITECTURE.md](ARCHITECTURE.md) §4.3, §5.3).

---

## 7. OpenSim `.oar` Import & Export Mapping

OpenSimulator `.oar` files (`.tar.gz` archives) are a first-class v1 world source:

| OpenSim `.oar` Entry | `.lpworld` Target | A2 Implementation Status |
|---|---|---|
| `archive.xml` | `world.json` (`format`, `title`, `classic.regionSize`) | Implemented (`Oar.kt`) |
| `terrains/*.r32` / `*.raw` | `terrain/heightmap.r32` | Implemented (`Oar.kt` reads sample count & bytes) |
| `objects/*.xml` (`SceneObjectGroup` / `SceneObjectPart`) | `scene.json` `objects[]` (root + children via `parentId`, `position`, `rotation`, `scale`, `profileCurve`, `pathCurve`, `sculptTexture`, `sculptType`, `textureEntry`, `extraParams`, `particleSystem`, `text`, `soundId`) | Implemented (`Oar.kt` XML parser/writer) |
| `assets/<uuid>_<type>.<ext>` | `assets/<uuid>` (normalized UUID key) | Implemented (`Oar.kt`; type suffix normalization noted in loss report) |
| `landdata/*.xml` | `scene.json` `parcels[]` (`id`, `name`, `description`) | Implemented (`Oar.kt`; parcel media/music/bitmap noted in loss report) |
| `settings/*.xml` | `world.json` `classic.waterHeight`, `terrain/composition.json`, `environment/` | Planned (Phase 2; currently reported as dropped in A2 loss report) |
| Task inventory / LSL scripts | Not executed in `.lpworld` v1 | Explicitly named in loss report (never silently dropped) |

**Lossless-or-Explicit Export Rule**: Exporting a classic `.lpworld` back to `.oar` preserves all representable terrain, objects, parcels, and assets. Anything that cannot be round-tripped losslessly (e.g., normalized asset suffixes, unmapped settings, parcel media, scripts, or manifold worlds) is recorded in a structured **loss report** returned to the caller — never silently discarded.

---

## 8. Live Grid Directory Entry Schema

Live Second Life and OpenSimulator grids are represented in `world-directory` using the same catalog model as local `.lpworld` bundles (and may also be saved as pointer-only `.lpworld` files via `classic.remoteGrid`):

```json
{
  "schemaVersion": 1,
  "entryId": "grid:osgrid:wright-plaza",
  "entryKind": "live_grid | lpworld_package | lan_invite | manifold_ticket",
  "title": "Wright Plaza (OSgrid)",
  "description": "Public welcome hub on OSgrid.",
  "tags": ["opensim", "hub", "public"],
  "mapTileUrl": "https://map.osgrid.org/map-1-10000-10000-objects.jpg",
  "grid": {
    "gridKey": "osgrid",
    "gridName": "OSgrid",
    "loginUri": "http://login.osgrid.org/",
    "gridInfoUri": "http://login.osgrid.org/get_grid_info",
    "regionName": "Wright Plaza",
    "spawn": [128, 128, 25],
    "slurl": "hop://login.osgrid.org:80/Wright%20Plaza/128/128/25"
  },
  "package": null,
  "verification": {
    "signed": false,
    "authorKey": "",
    "validationStatus": "not_applicable"
  },
  "platformSupport": {
    "classicViewer": true,
    "manifoldViewer": false,
    "textClient": true
  }
}
```

- **Deep-Link / SLURL Handoff**: Selecting a live grid entry in the standalone explorer or directory invokes the platform URI handler (`secondlife://`, `hop://`, or `linkpoint://open?uri=...`) to launch Linkpoint Viewer directly to the grid and region without storing or proxying user credentials.
- **Listing Honesty**: Every directory entry carries `verification` and `platformSupport` metadata. Worlds that fail `WorldValidator` or exceed a device tier's capabilities can still be *listed* with their issues shown, never silently stripped or misrepresented.
- **Signed federated entries** (Dec 14, 2026 research; D15): Federated listings are owner-signed entries — `{world_id (owner pubkey), seq, issued_at, expires_at, name/description (capped), manifold params + seed hash, host endpoint(s), relay hints, snapshot blob hash, membership policy, tags}` — served by untrusted indexes that cannot forge them. Monotonic `seq`, expiry, and tombstones (`revoked: true` at a higher `seq`) are part of the entry contract; curation/block lists are separate signed documents, never edits to someone else's entry. A place names a destination (world + spawn), transferable by owner signature. Invite tickets remain valid with no directory entry at all.

---

## 9. Compatibility Validator Summary

`world-format` ships `WorldValidator` (run on import, on save, and in CI). It enforces the authoritative Linkpoint Viewer limits detailed in [VIEWER-COMPATIBILITY.md](VIEWER-COMPATIBILITY.md) (manifest completeness, spawn bounds, region size & heightmap sample count, `MAX_FACES_PER_OBJECT = 45`, `ViewerLimits` scale/vertex/material/linkset/asset-size caps, normalized quaternions, parent integrity, and asset reference integrity). See [VIEWER-COMPATIBILITY.md §6](VIEWER-COMPATIBILITY.md#6-automated-compatibility-validator-checklist) for the full enforced-vs-planned checklist.

## 10. Portals, References, Plugin Bundles & Extraction Honesty

Added Dec 14, 2026 from [RESEARCH-2026-12-14.md](RESEARCH-2026-12-14.md)
(D14, D16, D18). All of this section is **planned** unless a slice in
[MVP-PLAN.md](MVP-PLAN.md) lands it; unknown fields are ignored by
current readers per Section 2 versioning.

### 10.1 Portal objects

A portal is a placed scene object (classic `scene.json` object or
manifold CRDT object) whose payload is a link, not geometry alone:

```json
{
  "portal": {
    "target": "directory-entry | invite-link | grid-address | manifold-ticket",
    "destination": "linkpoint-world://join/...",
    "preview": {
      "title": "Harbor Sanctuary",
      "thumbnail": "assets/<uuid-or-blake3-hex>",
      "ownerKey": "ed25519:...",
      "verification": "verified | unsigned | invalid"
    },
    "spawn": [128.0, 128.0, 25.0]
  }
}
```

Traversal resolves directory entry → invite → ticket, shows the
preview and verification state before joining, and never carries
Second Life credentials or assets across (D6, D7). See-through
stencil rendering is a later layer; the link object ships first.

### 10.2 Manifest and assets by reference

The manifest stays small and mostly links: assets are referenced by
UUID (classic) or BLAKE3 hash (manifold) and may live outside the
bundle (`externalAssets`, Section 3) or be fetched by hash from the
host or a media mirror, so a world package can be served from static
hosting or a blob ticket with presence/join handled separately
(JanusXR). Referenced assets carry provenance (creator key, hash,
license) and are verified against their hash before use; a dangling
reference is a validator finding, never a silent hole. Hosted
storage is not permanence: every hosted world exports to a complete
`.lpworld` on demand, with autosave snapshots (Soulshale/Eaglercraft
export lesson).

### 10.3 Plugin bundles

World-supplied behavior ships as a bundle under `plugins/<bundle>/`
with a `plugin.json` manifest: name, version, entrypoint, declared
permissions, author key, and signature over the bundle digest.
Tiers (D14): declarative behaviors (data only), Lua-like sandboxed
scripts (budgets, no filesystem/network except host-mediated APIs),
and signed WASM components. Native binaries and JVM bytecode are
never valid bundle contents and validators reject them. World code
is untrusted by default, including from friends; permissions are
confirmed at load, and script security is never disabled.

### 10.4 Extraction honesty

Permission flags in this format are etiquette and UI policy, not
enforcement (D16): anything a client renders can be extracted by
that client, and a host can copy what it can reach. Creators are
told this at export/publish time, outbound-permission switches let
hosts refuse asset export, and content that must not be copied must
not be sent in usable form. No Second Life assets enter Worlds in
either direction (D7); `.oar` content carries its own terms.

---

## 11. Optional Procedural Generator Block (`procedural`)

> **Implementation status**: The `procedural` manifest schema, Kotlin JSON codec (`Procedural.kt`), and `WorldValidator` guardrails are **implemented** in `world-format/`. Rust `worlds-core` consumes the identical JSON schema and executes procedural operators (`worlds-core/src/procedural.rs`, `ProceduralEngine`); executing them locally in viewer shells is **planned** follow-up work.

Instead of shipping large pre-baked meshes, textures, and heightmaps inside every `.lpworld` archive, a world manifest (`world.json`) may declare an optional `.kkrieger`-inspired `procedural` block. The block describes a compact, deterministic recipe — a 64-bit seed, explicit safety budgets, a directed acyclic graph (DAG) of typed operators, and output bindings — so clients can synthesize terrain, modular architecture, and surface materials locally alongside any bundled GLB/LLMesh assets or static heightmaps.

### 11.1 Language-Neutral JSON Schema

The `procedural` object lives at the top level of `world.json` and uses a language-neutral JSON structure designed so both Kotlin (`world-format`) and Rust (`worlds-core` via `serde`) consume the exact same schema:

```json
{
  "procedural": {
    "version": 1,
    "seed": "4294967297",
    "budgets": {
      "maxVertices": 250000,
      "maxTextureResolution": 1024,
      "maxInstances": 4096,
      "maxOperators": 128
    },
    "operators": [
      {
        "id": "base_noise",
        "kind": "terrain",
        "op": "fbm_heightfield",
        "inputs": [],
        "params": {
          "octaves": 5,
          "frequency": 0.015,
          "amplitude": 32.0,
          "lacunarity": 2.0,
          "persistence": 0.5
        }
      },
      {
        "id": "eroded_height",
        "kind": "terrain",
        "op": "hydraulic_erosion",
        "inputs": ["base_noise"],
        "params": {
          "iterations": 2000,
          "talusAngle": 0.75
        }
      },
      {
        "id": "stone_albedo",
        "kind": "material",
        "op": "cellular_stone",
        "inputs": [],
        "params": {
          "scale": 8.0,
          "roughness": 0.85,
          "palette": "coastal_granite"
        }
      },
      {
        "id": "harbor_keep",
        "kind": "architecture",
        "op": "modular_bastion",
        "inputs": ["eroded_height", "stone_albedo"],
        "params": {
          "floors": 3,
          "footprint": [24.0, 24.0],
          "origin": [128.0, 128.0, 20.0],
          "crenellations": true
        }
      }
    ],
    "outputs": {
      "terrainHeightmap": "eroded_height",
      "architectureMeshes": ["harbor_keep"],
      "materials": {
        "slot_stone": "stone_albedo"
      }
    }
  }
}
```

| Field | Required | Description |
|---|---|---|
| `version` | Yes (default `1`) | Procedural recipe schema version integer. Currently `1`; increments only on breaking changes to operator semantics or wire schema. |
| `seed` | Yes (default `"0"`) | Canonical unsigned 64-bit decimal integer stored as a string (`"0"`..`"18446744073709551615"`) so IEEE-754 JSON doubles cannot round values above $2^{53}$. Readers may also accept non-negative safe integers from hand-written manifests and normalize them to decimal strings. |
| `budgets` | No | Optional explicit resource caps (`maxVertices`, `maxTextureResolution`, `maxInstances`, `maxOperators`). Any omitted field falls back to engine defaults bounded by `ProceduralLimits`. |
| `operators` | Yes (default `[]`) | Ordered list of typed operator nodes forming a DAG. Each node has `id`, `kind`, `op`, `inputs` (array of upstream node IDs), and `params` (map of parameter keys to untagged finite numbers, strings, booleans, or finite numeric arrays). |
| `outputs` | No | Maps generated node IDs to world slots: `terrainHeightmap` (single `terrain` node ID), `architectureMeshes` (list of unique `architecture` node IDs), and `materials` (map of material slot name to `material` node ID). |

### 11.2 Operator Categories

Every node in `procedural.operators` declares one of three `kind` categories. The canonical list of implemented operators, their required upstream input kinds, and their runtime parameter caps is defined in [`docs/procedural-operator-registry.json`](procedural-operator-registry.json) and enforced identically by `WorldValidator` (`world-format`) and `worlds-core`:

| `kind` | Purpose | Implemented `op` Names | Output Slot |
|---|---|---|---|
| `"terrain"` | Deterministic heightfields, ridged relief, hydraulic/thermal erosion, and terracing. | `fbm_heightfield`, `ridged_multifractal`, `hydraulic_erosion`, `terrace_clamp` | `outputs.terrainHeightmap` |
| `"architecture"` | Modular structural geometry and instanced architectural assemblies (may reference upstream `terrain` and `material` nodes). | `modular_bastion`, `column_arcade` | `outputs.architectureMeshes[]` |
| `"material"` | Procedural PBR surface synthesis (base color, normal, and roughness maps matching Filament 1.81.0 `ResolvedPbr` slots). | `cellular_stone`, `weathered_timber`, `brushed_metal` | `outputs.materials[<slot>]` |

> **Planned operators (not yet implemented):** `stair_flight`, `facade_grammar`, and `pbr_compose` are reserved for future schema revisions and are **not** implemented in `worlds-core`. Both `WorldValidator` and `worlds-core` reject them today with remediation guidance pointing to the 9 implemented operators above.

### 11.3 Determinism Contract

To guarantee identical worlds across Kotlin/JVM, Rust `worlds-core`, Android, and desktop clients:

1. **Seed Derivation**: Each operator node derives its deterministic substream PRNG seed from `(procedural.version, procedural.seed, node.id)` using a fixed hash/PRNG algorithm defined by `procedural.version`, never wall-clock time, OS entropy, or hash-map iteration order.
2. **Canonical Evaluation Order**: Operators form a directed acyclic graph (DAG). Evaluation follows topological order with ties broken deterministically by declaration order in `operators[]`.
3. **Finite Numeric Parameters Only**: Every numeric parameter (`Num` or `Vec` element) must be a finite IEEE-754 number (`NaN`, `+Infinity`, and `-Infinity` are rejected by both the JSON codec and `WorldValidator`).
4. **Canonical Serialization**: Parameter maps (`params`) and material output maps (`outputs.materials`) are emitted with keys sorted lexicographically so manifests hash and diff deterministically.
5. **Coexistence with Static Assets**: Procedural outputs compose alongside bundled `terrain/heightmap.r32`, `scene.json`, and `assets/` entries. When both a procedural terrain heightmap and static scene objects exist, scene objects sit in the same world coordinate frame (Z-up meters for `classic`, Y-up for `manifold`).

### 11.4 Backward Compatibility When Omitted

- `procedural` is **strictly optional** and `world.json`'s top-level `format` remains `1`.
- Existing `.lpworld` archives that omit `procedural` (or set `"procedural": null`) deserialize with `procedural = null`, emit no `"procedural"` key on re-serialization, and pass `WorldValidator` with zero behavior change.
- Older readers that do not yet understand `procedural` safely ignore the unknown top-level key per Section 2 (`ignoreUnknownKeys` forward-compatibility rule).

### 11.5 Resource & Safety Budgets (`WorldValidator` Guardrails)

Untrusted `.lpworld` archives must not be able to exhaust client CPU, GPU memory, or stack depth through adversarial procedural graphs. `WorldValidator` and `worlds-core` enforce the following hard guardrails on every manifest with a `procedural` block:

| Guardrail | Limit / Rule (`ProceduralLimits`) | Validator Error Code |
|---|---|---|
| Schema version | Must equal `1` (`CURRENT_VERSION`) | `procedural-version` |
| Seed format | Valid unsigned 64-bit decimal integer (`0`..`18446744073709551615`) | `procedural-seed` |
| Vertex budget | `budgets.maxVertices` in `1..2_000_000` (defaults to `250_000` when omitted) | `procedural-budget` |
| Texture resolution budget | `budgets.maxTextureResolution` in `1..2048` (`ViewerLimits.MAX_TEXTURE_DIMENSION`, defaults to `256` when omitted) | `procedural-budget` |
| Instance budget | `budgets.maxInstances` in `1..65_536` (defaults to `4_096` when omitted) | `procedural-budget` |
| Operator budget | `budgets.maxOperators` in `1..256` (defaults to `128`, `DEFAULT_MAX_OPERATORS`, when omitted) and `operators.size <= effectiveMaxOperators` | `procedural-budget` |
| Hard operator cap | `operators.size <= 256` (`MAX_OPERATORS`) | `procedural-operators` |
| Node IDs | Unique, non-blank ASCII identifiers (`[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}`) | `procedural-id` |
| Operation names | Must match one of the 9 canonical operators in [`docs/procedural-operator-registry.json`](procedural-operator-registry.json) for its declared `kind` | `procedural-op` |
| Input references & kinds | At most `16` inputs/node; every input must reference a declared operator ID; `hydraulic_erosion` and `terrace_clamp` require an upstream `terrain` input (`inputs[0]`), and `ridged_multifractal` requires `inputs[0]` to be `terrain` when provided | `procedural-input` |
| Acyclic DAG | No self-references and no directed cycles (verified via 3-color DFS) | `procedural-cycle` |
| Parameter hygiene & caps | At most `64` params/node; valid keys; finite `Num`/`Vec` only; `Vec` length `1..16`; `Str` length `<= 256` with no ISO control characters; terrain `resolution` in `2..512` (`MAX_TERRAIN_RESOLUTION`), erosion `iterations` in `0..100000` (`MAX_EROSION_ITERATIONS`), material `resolution` in `1..effectiveMaxTextureResolution` | `procedural-param` |
| Output bindings | Every output references a declared operator ID of matching `kind` (`terrain`, `architecture`, or `material`); no duplicate `architectureMeshes`; valid material slot keys; max `256` meshes / `256` materials | `procedural-output` |

---

## 12. Primitive Programs (`.lpp`)

> **Implementation status (Dec 18, 2026)**: Slice 1 is implemented in
> Rust `worlds-core` (`worlds-core/src/primitive_program.rs`): signed
> primitive type, deterministic SDF evaluation, bounded meshing to
> `ProceduralMesh`, canonical SoA binary codec, and validator budgets,
> with unit tests including measured encoded sizes. Kotlin mirror,
> manifest wiring, the inverse compiler, and avatar chunks are later
> slices; nothing here is viewer-rendered yet.

A primitive program is a data-only list of signed analytic primitives
forming one asset (prop, building, avatar shell). It complements the
§11 `procedural` block: §11 recipes are forward-authored and synthesize
terrain/architecture/materials from a seed, while a primitive program
*is* an asset, small enough to gossip over iroh and to edit as CRDT
parameter deltas. The design follows Joe's Dec 18, 2026
inverse-procedural-compilation research (signed SuperFrusta-style CSG,
geodesic skin prior, garment panels, curve-codec motion, SoA binary
container), adopted in stages with measured byte budgets at each stage.

### 12.1 Primitive model

Each primitive carries 8 shape parameters — anisotropic scale (×3
half-extents, metres), corner rounding, dilation, taper (linear XY
scale along local Z), bulge (mid-height XY scale), and onion/hollowing
shell thickness — plus a transform (position + quaternion rotation), a
CSG sign, and a material slot (`0..=63`). Positive primitives union by
plain `min`; negative primitives carve by `max(d, -d_neg)`. Plain min
(not smooth-min) keeps CSG sign semantics exact and evaluation
deterministic. The field is exact for the rounded-box core; taper and
bulge are coordinate warps and onion is `abs(d) - t`, so magnitude away
from the surface is approximate while sign and gradient direction —
what meshing and physics need — hold. Meshing is marching tetrahedra
over the field on a capped grid (`4..=64` cells/axis, vertex budget
enforced); resolution and primitive count are the LOD knobs, so no LOD
chain is stored.

### 12.2 Binary layout (version 1, GEO chunk only)

| Region | Size | Contents |
|---|---|---|
| Header | 36 B | Magic `LPPG`, version `1`, flags/reserved (must be 0), primitive count (u32 LE), bbox frame min (3×f32), bbox extent (3×f32) |
| GEO chunk header | 8 B | Tag `GEO1`, chunk length (u32 LE, `31 × count`) |
| GEO body (SoA) | 31 B/primitive | Fields grouped by type: positions (3×u16 quantized in bbox frame, wrapping-delta coded per axis), rotation (4×i16), scale (3×u16 of max extent), rounding/dilation/onion (u16 of max extent), taper (i16, ±2), bulge (i16, ±4), packed sign+material (u8) |

Encoding is canonical (`encode(decode(encode(p))) == encode(p)`), so
BLAKE3 content addressing is stable. Measured sizes before any outer
entropy coding (zstd/LZMA2/rANS): **1 primitive = 75 B, 64 = 2,028 B,
256 = 7,980 B** (asserted in `primitive_program` tests). Later chunks
(RIG / SKIN / CLOTH / MAT / ANIM) append after GEO under the same
header; readers must reject unknown flags rather than guess.

### 12.3 Budgets and untrusted-input rules

Decoders enforce, before allocating proportionally to the declared
count: encoded size ≤ `44 + 4096×31` B, count `1..=4096`, finite
parameters, scale `0.001..=256` m per component, rounding
`0..=min(scale)`, dilation/onion `0..=64` m, taper `-1.5..=1.5`,
bulge `-1.0..=3.0`, quaternion norm near 1, material slot `≤63`,
exact chunk length with no trailing bytes. Corrupt input returns a
typed error; it must never panic. A program is data only — no code
execution from an untrusted `.lpworld`, same posture as §11.5.

### 12.4 Track integration (planned, later slices)

- **Track B (manifold)**: programs are BLAKE3 content-addressed assets
  (`assets/<blake3>.lpp`) beside GLB, fetched once and cached;
  presence carries the avatar program hash; CRDT edits are
  primitive-parameter deltas under the existing owner/editor admission.
- **Track A (classic)**: a program emits `LLMesh` under the §6.2 caps
  (8 materials/part, 65,534 verts/face, <256 parts) instead of storing
  the mesh in the bundle.
- **Inverse compiler**: v0 implemented (§12.6); glTF input and
  rotated/tapered fitting are later upgrades.
- **Avatar program**: RIG chunk (DFS parent indices + delta offsets),
  skin weights derived at load by a geodesic prior plus sparse
  residuals, CLOTH as 2D sewing panels, ANIM as error-bounded curves.

### 12.5 Honesty bounds

- The research's ~16 KB rigged-character figure is an illustrative
  budget excluding the shared runtime, and several cited 2025–26
  systems are research-grade and unverified here. Size claims ship
  only as measured encodes (see §12.2).
- Lossy on chaotic micro-detail (faces, sculpted wrinkles, foliage):
  the escape hatch is a hybrid residual, not unbounded primitive count.
- Encode is asymmetric (offline fitting, seconds–minutes) while decode
  is milliseconds: compile at publish/import, synthesize at join.
- Cloth determinism across GPUs is not free; clothing stays
  cosmetic/out of CRDT truth until a deterministic settle exists.
- No Second Life assets in Worlds (D7). Programs cover Worlds-native
  assets and imports the creator owns.

### 12.6 Inverse compiler v0 (mesh → primitive program)

`worlds-core/src/inverse_compiler.rs` fits a program to a
creator-owned triangle mesh without ML. Input is an indexed mesh
(`InputMesh`, convertible from `ProceduralMesh`) or OBJ text (`v`/`f`
lines only, polygons fan-triangulated); **glTF input is out of scope
for v0**. The mesh is sampled into a bounded occupancy grid
(ray-parity point-in-mesh at cell centres; longest axis
`8..=64` cells, one padding cell per side, winding-independent so a
nested shell reads as a cavity). Signed primitives are then added
greedily in the spirit of ResFit/DualPrim: each step considers
candidates from the residual (uncovered target) and false-positive
connected components and their recursive half-splits — positive
unions and, when enabled, negative carves — picks the one that most
improves occupancy IoU on the grid, and refines its
position/scale/rounding by deterministic coordinate descent. Fitting
stops at the primitive budget (default 64, cap 512), the target IoU
(default 0.98), or when no candidate improves IoU.

Determinism: candidate generation order and tie-breaking are fixed,
no hash-map iteration affects output, so the same mesh + options
compile to identical encoded bytes (asserted in tests).

Every compile returns a measured `CompileReport`: input
vertices/triangles and raw-buffer byte estimate (12 B/vertex +
4 B/index, excluding normals/UVs/textures), positive/negative
primitive counts, encoded bytes via the §12.2 codec, occupancy IoU
on the sampling grid, mean |program SDF| at input vertices (surface
error, metres), grid dimensions and cell size, and explicit
`loss_notes`. Loss is never silent (the `.oar` rule): v0 emits
axis-aligned rounded boxes only (identity rotation,
taper/bulge/onion = 0), a single material slot, and does not
represent materials/UVs/textures, rig, skin weights, clothing, or
animation; detail below the grid cell size is lost. Neural fitters
(SuperFit-class) and rotated primitives are upgrade paths, not
dependencies. Measured synthetic-case results are asserted in the
`inverse_compiler` tests; no size or error claim ships without a
measured encode. Sampling is O(cells × triangles) in v0, so very
large meshes should be decimated before import.

Measured synthetic cases (default options, 32-cell grid, asserted in
tests): box 2×1×1 m → 1 positive, IoU 1.000, 75 B (raw 240 B);
two-box union and L-shape → 2 positives, IoU 1.000, 106 B (raw
480 B); hollow 3 m cube with 1 m cavity → 1 positive + 1 negative,
IoU 1.000, 106 B (positives-only reaches IoU 0.970); UV sphere
r = 1 m (800 vertices / 1,536 triangles) → 1 positive, IoU 0.991,
75 B (raw 28,032 B), mean surface error 0.0027 m.
