# world-format

The `.lpworld` package: manifest model (classic + manifold), reader/writer,
compatibility validator, and OpenSim `.oar` import/export with an explicit
loss report. Spec: [../docs/WORLD-FORMAT.md](../docs/WORLD-FORMAT.md).

## Layout

- `src/commonMain/` — pure Kotlin, zero dependencies: `Json` (minimal
  parser/writer), `Manifest` (`world.json` + `scene.json` models),
  `Destination` (sealed `LindenGrid` / `ClassicPackage` / `ManifoldWorld`
  picker contract + `WorldSeeds` `u64` decimal validator),
  `Validator` (manifest completeness, spawn bounds, asset-reference
  integrity, face cap, rotation/scale/terrain checks, `FLIP_PHONE` /
  `PHONE` / `DESKTOP` tier budgets, and plain-language user feedback),
  `LossReport` (structured `LossCategory` / `LossEntry` / `LossReport`),
  `LlsdBinary` (LLSD binary/XML + Base64 + deterministic UUIDv5),
  `GlbParser` (glTF 2.0 `.glb` parser + image dimension checks),
  `LlMeshEncoder` (Y-up→Z-up conversion, V-axis UV inversion, LOD/skin
  encoding), and `GltfTranscoder` (`.glb` → `LLMesh` + `GltfMaterial`
  with `0x80` bindings, `0x4175` overrides, and `LossReport`).
- `src/jvmMain/` — JVM IO: `LpWorldPackage` (zip), `OarImporter`
  (tar.gz + SceneObjectGroup XML, import and export, structured `LossEntry`
  loss reports), and `GltfImporter` (JVM zlib deflate/inflate hooks +
  `.lpworld` packaging).
- `src/jvmTest/` — dependency-free test harness (manifest round-trips,
  package write→read→validate, seeded-defect validator checks, synthetic
  `.oar` import→validate→export→re-import with loss assertions, and
  synthetic `.glb` PBR/rigged/cap-enforcement/LOD transcoding tests).

Kotlin/JVM today with KMP-shaped source sets; the multiplatform step is a
plugin swap in `build.gradle.kts` once a shell consumes a non-JVM target.

## Verify

```sh
bash world-format/verify.sh
```

Compiles everything with `kotlinc` and runs the harness; exit code is the
verdict. No network, no downloads.

## Honest limits (A2)

- `.oar` round-trip is proven on a synthetic archive built in-test, not yet
  on a real OpenSim export (that is the A2 done-when remainder / A3 input).
- TextureEntry asset UUIDs live inside the preserved opaque blob; the
  validator checks sculpt/sound/environment references, and the host
  resolves texture references at serve time.
- Asset type suffixes (`_texture.jp2` etc.) are normalized away on import;
  export names them `_asset.bin` and says so in the loss report.
- Parcel media/music/bitmap, task inventory/scripts, and region settings
  are named in the loss report, not carried in v1.
