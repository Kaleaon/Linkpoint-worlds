# Linkpoint Viewer Compatibility Contract

> **Status note**: This document is the authoritative rendering, material, wire-protocol, and asset compatibility contract between `Kaleaon/Linkpoint-worlds` and Linkpoint Viewer (`Kaleaon/linkpoint-base` + `Linkpoint-Android` and desktop/iOS/XR shells). Sections 1–4 capture **confirmed Linkpoint Viewer contracts** grounded in **Filament 1.81.0** and `linkpoint-base`. Sections 5–7 specify how Linkpoint Worlds targets and verifies those contracts across Track A (classic worlds), Track B (manifold worlds), and the automated compatibility validator.

---

## 1. Coordinate System, Depth Precision & Render-Priority Hierarchy

### 1.1 Coordinate System

- **Classic worlds (Track A & Tier 2 preview)**: **Z-up, right-handed, meters**, matching Second Life, OpenSimulator, and `linkpoint-base` (`+X` East, `+Y` North, `+Z` Up).
- **Manifold worlds (Track B)**: Core manifold math (`worlds-core`) operates in **Y-up, right-handed** with `f64` world-space positions, converted to camera-relative `f32` at the Filament render boundary. Classic `.lpworld` content is never silently rotated into Y-up; any glTF 2.0 (`.glb`, Y-up) asset imported into a classic world is converted to Z-up at import time ([WORLD-FORMAT.md §6.2](WORLD-FORMAT.md#62-gltf-20-glb--llmesh--gltfmaterial-conversion-pipeline-planned--phase-2)).

### 1.2 Reversed-Z Depth Buffer

- Linkpoint Viewer shells configure Filament with a **reversed-Z floating-point depth buffer**:
  - **Near plane**: `1.0`
  - **Far plane**: `0.0` (infinite or extended far plane for 256 m–varregion draw distances)
  - Depth compare function: `GE` / `G` (greater-or-equal / greater)
- Any `world-render` preview camera or custom `.mat` shader shipped by Linkpoint Worlds **must** preserve reversed-Z projection and depth comparison so distant terrain, sky domes, and water planes do not z-fight or clip.

### 1.3 Render-Priority Shell Hierarchy

Linkpoint Viewer enforces a deterministic Filament render-priority order (`0` drawn first, `7` drawn last) so atmospheric shells, opaque geometry, water refraction/reflection, alpha-blended surfaces, and volumetric shafts compose cleanly without sorting artifacts:

| Priority | Pass / Shell | Depth Write | Notes |
|---|---|---|---|
| **`0`** | **Sky** | Off | Sky dome / atmospheric scattering backdrop (drawn behind everything). |
| **`1`** | **Stars / Aurora** | Off | Night-sky celestial layer additive/blended over sky dome. |
| **`2`** | **Clouds** | Off | Volumetric/billboard cloud deck rendered behind world geometry. |
| **`3`** | *(Reserved)* | — | Reserved buffer between sky shells and world geometry. |
| **`4`** | **Opaque World** | On | Terrain (`TerrainDecoder`), opaque prims, `LLMesh`, sculpts, avatars, `MASK` alpha-cutout PBR materials. |
| **`5`** | **Water** | Off / Custom | Region water plane (`classic.waterHeight`) sampling scene depth/color beneath the surface. |
| **`6`** | **Transparent / Particles** | Off | `BLEND` PBR/legacy translucent faces, `ParticleParams` emitters, hover text, alpha decals. |
| **`7`** | **God Rays** | Off | Screen-space / additive crepuscular light shafts composited last. |

`world-render` (Tier 2 standalone/embedded preview) and `PlanetRenderer` (Track B) must adhere to this exact priority table.

---

## 2. Filament 1.81.0 Material & PBR Contract

### 2.1 Precompiled `.filamat` Pipeline (`matc 1.81.0`)

- Linkpoint Viewer shells pin **Filament 1.81.0** (Vulkan / Metal primary backends; OpenGL ES fallback on Android/constrained GPUs).
- Material sources (`.mat`) are compiled offline at build time into binary **`.filamat`** packages using **`matc` matching Filament 1.81.0** (`matc` ABI version must match the runtime Filament version — runtime `filamat` compilation is never required on mobile/XR).
- Any custom material introduced by `world-render` must compile cleanly with `matc 1.81.0` across all target shader backends (`vulkan`, `metal`, `opengl`, `mobile`/`desktop` variants).

### 2.2 glTF 2.0 Metallic-Roughness PBR (`GltfMaterial` / `ResolvedPbr`)

Classic worlds with PBR materials (via `ExtraParams` `PARAMS_RENDER_MATERIAL` `0x80` and UDP `GenericStreamingMessage` `0x4175` per-face `MaterialOverride`) map onto `linkpoint-base`'s `GltfMaterial` and `ResolvedPbr` contract:

| `ResolvedPbr` Slot / Property | Color Space / Encoding | Contract & Notes |
|---|---|---|
| **`BASE_COLOR`** | sRGB (`RGBA`) | Albedo texture × `baseColorFactor` (RGBA). |
| **`NORMAL`** | Linear (`RGB`, OpenGL **Y+**) | Tangent-space normal map scaled by `normalScale`. DirectX Y− normal maps must be flipped during `.glb` import. |
| **`METALLIC_ROUGHNESS`** | Linear (`G` = roughness, `B` = metallic; optional `R` = occlusion) | Packed glTF 2.0 channel layout × `metallicFactor` / `roughnessFactor`. |
| **`EMISSIVE`** | sRGB (`RGB`) | Emissive map × `emissiveFactor` (and optional emissive strength). |
| **`KHR_texture_transform`** | Per-slot UV transform | `offset [u, v]`, `rotation` (radians), `scale [u, v]` applied per texture slot (including `0x4175` per-face overrides). |
| **Alpha Modes** | `OPAQUE`, `BLEND`, `MASK` | `OPAQUE` & `MASK` (with `alphaCutoff`, default `0.5`) render at priority `4`; `BLEND` renders at priority `6` with depth write disabled. |
| **`doubleSided`** | Boolean | Disables back-face culling when `true` (two-sided foliage, thin planes, cloth). |

### 2.3 Z-Up Fog, Bloom & God-Ray Safety Guards

- **Do NOT use Filament's built-in `View.FogOptions`**: Filament's stock height-fog assumes a **Y-up** world axis (`worldPosition.y`). Enabling `View.FogOptions` in a **Z-up** classic region causes inverted/sideways horizon fog bands.
- **Z-up Atmospheric Fog**: Distance and height fog are computed in **Z-up** (`worldPosition.z`) inside the custom `.mat` shaders using `Environment` (EEP/Windlight) parameters.
- **Bloom & God-Ray Safety Guards**:
  - Clamp emissive/HDR radiance inputs and guard against `NaN`/`Inf` in PBR roughness (`roughness >= 0.045` perceptual floor) and normal normalization so Filament's bloom pyramid never propagates black/white NaN tiles across the screen.
  - God rays (priority `7`) must sample sanitized depth/sky buffers and attenuate cleanly when the sun is below the horizon or occluded by terrain.

---

## 3. OpenGL ES 3.0 / 2.0 Fallback Considerations

While Vulkan (Android/Linux/Windows/Quest) and Metal (iOS/macOS) are the primary Filament 1.81.0 backends, Linkpoint Worlds must degrade gracefully on older or lower-tier GPUs:

| Tier | Graphics Backend | Constraints & Fallback Behavior |
|---|---|---|
| **Primary (Tier A)** | Vulkan 1.1+ / Metal 2+ | Full PBR (`ResolvedPbr`), reversed-Z, 4-layer terrain splatting, water, bloom, god rays, up to `2048×2048` textures. |
| **Fallback (Tier B)** | **OpenGL ES 3.0** | Supported by Filament 1.81.0 (`matc -a opengl -p mobile`). Enforce conservative UBO/sampler counts (≤ 16 fragment samplers), ETC2/ASTC or uncompressed RGBA8 fallbacks when BC/DXT is unavailable, disable or downscale god rays and high-tap bloom, cap max texture upload at `1024×1024` on low-RAM devices. |
| **Constrained / Legacy (Tier C)** | **OpenGL ES 2.0 / Non-Filament** | Filament 1.81.0 requires at least OpenGL ES 3.0 for full PBR; ES 2.0-class devices cannot run the Filament PBR pipeline and must either fall back to reduced unlit/legacy shaders (if supported by a shell) or display a clear capability notice rather than crashing. |
| **Text / Flip-Phone Tier** | No GPU required | `world-directory` and chat/presence stay text-first (`world.json` metadata + maturity rating + content warnings + license + validation summary). Worlds remain listable honestly even when the device cannot render 3D. |

---

## 4. Wire-Protocol & Asset Constraints

These hard limits reflect **confirmed Linkpoint Viewer / `linkpoint-base` contracts** and the `ViewerLimits` / `WorldValidator` constants in `world-format/src/commonMain/kotlin/app/linkpoint/worlds/format/Validator.kt`:

| Category | Constraint | Limit / Contract | Enforcement Status |
|---|---|---|---|
| **Object Faces** | `MAX_TES` (max faces per object) | **`45`** (`WorldValidator.MAX_FACES_PER_OBJECT`) | Enforced in A2 (`faces`) |
| **Materials per Part** | Max distinct PBR/texture materials per part | **`8`** (`ViewerLimits.MAX_MATERIALS_PER_PART`) | Enforced in A2 (`materials`) |
| **Vertices per Face** | 16-bit index buffer cap per submesh face | **`65,534`** (`ViewerLimits.MAX_VERTICES_PER_FACE`) | Enforced in A2 (`maxVerticesPerFace`) |
| **Linkset Size** | Root + linked child parts (`parentId`) | **`255`** (`< 256`, `ViewerLimits.MAX_LINKED_PARTS`) | Enforced in A2 |
| **Part / Mesh Extents** | Minimum part dimension | **`0.01 m`** (`ViewerLimits.MIN_PART_SIZE`) | Enforced in A2 (warning) |
| **Part / Mesh Extents** | Maximum part extent (SL vs. OpenSim profile) | **`64.0 m`** SL (warning) / **`256.0 m`** OpenSim (error) | Enforced in A2 |
| **Asset Payload Size** | Max single asset blob size | **`< 52,428,800` bytes (`50 MiB`)** (`ViewerLimits.MAX_ASSET_BYTES`) | Enforced in A2 |
| **LLMesh LOD Blocks** | Required/supported LOD hierarchy | `high_lod`, `medium_lod`, `low_lod`, `lowest_lod` (+ optional `physics_shape`, `skin`) | Planned (Phase 2 mesh binary inspector) |
| **Skeletal Skinning** | Max bone influences per vertex | **`4`** (`ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX`) | Constant in A2; binary check planned (Phase 2) |
| **Textures & J2K Parity** | Max texture dimension & wire format | **`2048×2048` px** (`ViewerLimits.MAX_TEXTURE_DIMENSION`); `.j2k` progressive codestream parity on Tier 1 wire (`GetTexture` / `ViewerAsset`) | Constant in A2; dimension/header check planned (Phase 2) |
| **Spatial Audio** | Audio codec | **Ogg Vorbis (`.ogg`)**, mono recommended for 3D attenuation (`ObjectSound`) | Planned header check (Phase 2) |
| **Region & Terrain** | Region size & heightmap samples | Multiple of `16 m` (`256×256` or varregion); `regionX × regionY` float32 samples; `waterHeight ∈ [-10, 1000]` | Enforced in A2 |
| **Interest-List Handshake** | Post-spawn `AgentUpdate` deferral | `world-host` must defer interest-list culling until the first post-spawn `AgentUpdate` (viewers send an initial `AgentUpdate` with bogus coordinates before spawn `ObjectUpdate`). | Planned in `world-host` (Phase 2 / A3) |

---

## 5. Track A & Track B Compatibility Rules

1. **Track A — Protocol-Native Classic Worlds (Compatibility First)**:
   - `world-host` evolves `MockGrid` (`core/src/testFixtures/.../mock/MockGrid.kt`, 610 lines) into production KMP/JVM+Native code speaking the exact `linkpoint-base` contract (HTTP XML-RPC `/login`, `/get_grid_info`, `/map/`, LLSD caps `EventQueueGet`/`ViewerAsset`/`GetTexture`/`GetMesh2`/`ObjectMedia`/`ExtEnvironment`, UDP `RegionHandshake`/`LayerData`/`ObjectUpdate`/`0x4175`/`AgentUpdate`/`MapBlockReply`).
   - Any classic `.lpworld` that passes `WorldValidator` **must** render in every current Linkpoint Viewer shell with zero shell-specific rendering forks. A shell-specific rendering discrepancy is a shell bug, not a world-format workaround.
   - Wire extensions are versioned and negotiated at login; older viewers receive standard behavior or a clear refusal, never a silently broken scene.
2. **Track B — Native Manifold Worlds**:
   - Manifold worlds load as a native destination kind in the viewer's grid picker ([VIEWER-INTEGRATION.md](VIEWER-INTEGRATION.md)), reusing the Filament surface, materials, sky/water, chat, movement input, and the shell's existing **WebRTC audio stack** while running `PlanetRenderer` + `worlds-core` alongside `ViewerSession`.
   - Manifold support is additive per shell: shells without Track B support list manifold worlds honestly as `"requires a newer Linkpoint"` rather than hiding them or crashing.
   - **Track B Shell WebRTC Voice Contract (Scheduled B2–B3; MoQ voice remains post-MVP)**:
     - *Authenticated `iroh` signaling*: `worlds-core` exposes a bidirectional `iroh` control stream (`planet-voice-signal/1`) authenticated by Ed25519 `EndpointId` keys and admission checks to carry `SdpOffer`, `SdpAnswer`, `IceCandidate`, and `Bye` frames — zero external signaling servers.
     - *Shell WebRTC & off-thread audio*: Each viewer shell binds its existing WebRTC audio stack to `WorldSession`'s signaling bridge (`sendVoiceSignal` / `voiceSignals`) and executes capture, VAD, decode, and spatial mixing **off the Filament render thread**.
     - *Tangent-plane spatial rendering*: `PlanetRenderer` supplies the listener pose (3D position, orientation quaternion, local manifold up) and each peer's interpolated 3D position every frame so remote WebRTC tracks pan and attenuate smoothly in the listener's local tangent frame (including across sphere poles).
     - *Active-speaker datagram bit*: `worlds-core` sets the `voice-active` bit (`0x08`) in the 48-byte avatar datagram when local VAD triggers while transmitting, and clears it immediately when local mute or deafen is engaged.
     - *Swarm full-mesh cap*: B3 swarms cap active full-mesh WebRTC peer connections to the nearest `N` peers (default `12`) to protect mobile CPU and uplink bandwidth.
     - *Graceful degradation*: Denied microphone permission or WebRTC/ICE failure surfaces `PermissionDenied` / `Degraded` in `WorldState` with a retry action in `PlanetMain` while keeping `WorldSession` and text chat connected.
     - *Strict TPV isolation*: Track B voice signaling and media never touch Second Life credentials, SL voice servers, or SL identity claims ([ARCHITECTURE.md §4.3](ARCHITECTURE.md#43-security-trust-boundaries--tpv-isolation)).
3. **Asset Provenance & TPV Isolation**:
   - No Second Life assets in either track ([ARCHITECTURE.md §4.3](ARCHITECTURE.md#43-security-trust-boundaries--tpv-isolation)). `.oar` worlds carry their creators' terms; `world-directory` displays author, license, and signature status before download.

---

## 6. Automated Compatibility Validator Checklist

`world-format` runs `WorldValidator.validate(PackageContents)` on import, on save, and in CI for curated worlds. Failed packages can still be *listed* with their exact issues shown; the validator never silently mutates or drops content.

| Check ID | Validation Rule | Severity | Status |
|---|---|---|---|
| `format` | `world.json` `format == 1` | ERROR | **Implemented (A2)** |
| `id` / `title` | Non-blank world `id` and `title` | ERROR | **Implemented (A2)** |
| `license` / `map` | Declared `license` and presence of `map.png` | WARNING | **Implemented (A2)** |
| `maturity` | Optional `maturity` rating (`G`, `M`, `A`): missing emits WARNING (`unrated`); unrecognized value emits ERROR | ERROR / WARNING | **Implemented (A2)** |
| `region-size` | Positive `regionSize`; multiple of `16 m` for 16×16 DCT patches | ERROR / WARNING | **Implemented (A2)** |
| `water` | `waterHeight` within `[-10.0, 1000.0]` | ERROR | **Implemented (A2)** |
| `spawn` | Spawn inside region bounds (classic) / sane distance (manifold); above `waterHeight` | ERROR / WARNING | **Implemented (A2)** |
| `terrain` | Heightmap sample count equals `regionX * regionY` | ERROR | **Implemented (A2)** |
| `object-id` / `parent` | Unique non-blank object IDs; all `parentId` references exist | ERROR | **Implemented (A2)** |
| `faces` / `materials` / `vertices` | `faces ≤ 45`, `materials ≤ 8`, `maxVerticesPerFace ≤ 65,534` | ERROR | **Implemented (A2)** |
| `scale` / `rotation` / `linkset` | Positive scale, `≥ 0.01 m` warn, `≤ 64 m` SL warn / `≤ 256 m` OpenSim error, unit quaternion (`\|q\| ≈ 1`), linkset `≤ 255` parts | ERROR / WARNING | **Implemented (A2)** |
| `asset-ref` / `asset-size` | Every referenced asset exists in `assets/` or `externalAssets`; each asset `< 50 MiB` | ERROR | **Implemented (A2)** |
| `size` | Total package listing budget warning (`> 512 MiB`) | WARNING | **Implemented (A2)** |
| `llmesh-lods` | Inspect `LLMesh` binary header for valid `high_lod`..`lowest_lod` blocks & `≤ 4` joint weights/vertex | ERROR | **Planned (Phase 2)** |
| `gltf-material` | Validate `GltfMaterial` LLSD `{version: "1.1", type: "GLTF 2.0", data}` JSON, PBR slots, `KHR_texture_transform`, and referenced image UUIDs | ERROR | **Planned (Phase 2)** |
| `texture-bounds` | Parse J2K/PNG/KTX2 headers to enforce `≤ 2048×2048` px and valid color/alpha channels | ERROR / WARNING | **Planned (Phase 2)** |
| `audio-codec` | Verify `ObjectSound` assets have valid Ogg Vorbis headers | ERROR | **Planned (Phase 2)** |
| `filament-mat` | Verify any bundled `.filamat` matches pinned Filament `1.81.0` `matc` ABI | ERROR | **Planned (Phase 3)** |
| `signature` | Verify Ed25519 manifest signature & package digest (when signed) | ERROR / WARNING | **Planned (Phase 3–4)** |

---

## 7. Verification Matrix Against Linkpoint Viewer Shells

Every milestone touching rendering, protocol, or packaging is verified against the Linkpoint Viewer shell matrix below (claims are only marked verified once run on the target shell):

| Shell / Platform | Primary Backend | Fallback Backend | Tier 1 (Classic `world-host`) | Tier 2 (`world-render` Preview) | Track B (Manifold) |
|---|---|---|---|---|---|
| **Android** (`Linkpoint-Android`) | Vulkan (Filament 1.81.0) | OpenGL ES 3.0 | Primary A3 target | Embedded preview / Explorer | Primary B0–B4 target |
| **Linux** (Desktop shell) | Vulkan (Filament 1.81.0) | OpenGL ES / GL | Second-shell A3 verification | Standalone Explorer | C ABI (`worlds-core`) |
| **macOS** (Desktop shell) | Metal (Filament 1.81.0) | — | Protocol-native parity | Standalone Explorer | Swift / C ABI |
| **Windows** (Desktop shell) | Vulkan (Filament 1.81.0) | OpenGL / D3D | Protocol-native parity | Standalone Explorer | C ABI (`worlds-core`) |
| **iOS** (Mobile shell) | Metal (Filament 1.81.0) | — | Protocol-native parity | Embedded preview | UniFFI / Swift |
| **Quest** (XR shell) | Vulkan (Filament 1.81.0) | — | Protocol-native parity | Embedded preview | C ABI + comfort horizon |
| **Flip-Phone / Text Client** | None (text UI) | — | Directory listing & chat | Not applicable (honest capability tag) | Text presence/chat |

### Baseline Automated Checks

- **Unit & Format Harness (Available Today)**: `bash world-format/verify.sh` compiles `world-format` and runs manifest round-trips, `.lpworld` zip round-trips, seeded-defect `WorldValidator` assertions, and synthetic `.oar` import → validate → export → re-import checks.
- **Real `.oar` & Wire Smoke Suite (Planned — Phase 2 / A3)**: CI test loading a real OpenSim `.oar` into `world-host`, connecting a `linkpoint-base` headless client over `/login` + caps + UDP, and verifying `RegionHandshake`, `LayerData`, `ObjectUpdate`, `0x4175`, and `ViewerAsset` round-trips.
- **Visual Parity Check (Planned — Phase 2–3)**: Golden-frame comparison of a reference PBR + terrain + water + EEP `.lpworld` scene rendered via Tier 1 (`Linkpoint-Android` / Linux shell) vs. Tier 2 (`world-render` Filament 1.81.0).
