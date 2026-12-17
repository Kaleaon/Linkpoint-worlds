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
  `PHONE` / `DESKTOP` tier budgets, and plain-language user feedback).
- `src/jvmMain/` — JVM IO: `LpWorldPackage` (zip), `OarImporter`
  (tar.gz + SceneObjectGroup XML, import and export, structured `LossEntry`
  loss reports).
- `src/jvmTest/` — dependency-free test harness (manifest round-trips,
  package write→read→validate, seeded-defect validator checks, synthetic
  `.oar` import→validate→export→re-import with loss assertions).

Kotlin/JVM today with KMP-shaped source sets; the multiplatform step is a
plugin swap in `build.gradle.kts` once a shell consumes a non-JVM target.

## Verify

```sh
bash world-format/verify.sh
```

Compiles everything with `kotlinc` and runs the harness; exit code is the
verdict. No network, no downloads.

## Honest limits (A2)

- `.oar` round-trip is proven on synthetic and OpenSim 0.8-structured
  archives built in-test; runtime execution of imported LSL scripts in
  `world-host` remains out of scope for `world-format`.
- TextureEntry asset UUIDs live inside the preserved opaque blob; the
  validator checks sculpt/sound/environment/terrain-texture/task-inventory
  references, and the host resolves texture references at serve time.
- Asset type suffixes (`_texture.jp2` etc.) are preserved in
  `manifest.assetSuffixes` and restored on `.oar` export; assets without a
  recorded suffix fall back to `_asset.bin` with an explicit loss entry.
- Region settings, estate settings, terrain textures, parcel
  owner/media/music/bitmap, and task inventory items are carried in
  `.lpworld` v1; any remaining unmapped OpenSim XML tags are explicitly
  named in the loss report.
