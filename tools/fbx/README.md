# FBX differential, round-trip & Blender corpus tests

`cargo test -p ba-commands --features script --test fbx` exercises the native
Rust FBX exporter (`ufbx-write` FFI over shared scene extraction in
`asset::scene`) inside the Python-free Baku library, without a GPU or a running
daemon.

## Candidate and oracle run in separate processes

The candidate is the Python-free Baku library. `asset.export` writes FBX from
the live scene with the native exporter; there is no Python interpreter and no
Python exporter operator in that library.

The oracle is a separate, pinned stock Blender 5.4.0 alpha process, selected with
`BA_STOCK_BLENDER` (default `~/opt/blender/blender`). That process runs
Blender's own Python `EXPORT_SCENE_OT_fbx` and its C++ `WM_OT_fbx_import` on
the same scene, which the two sides exchange by saving and reopening temporary
`.blend` files. The candidate never runs Python, and the stock process never
loads the Baku library, so neither side can stand in for the other.

```sh
export BA_STOCK_BLENDER=/path/to/blender-5.4.0/blender
"$BA_STOCK_BLENDER" --version   # 5.4.0 (commit 19b49268ac05)
```

Without `BA_STOCK_BLENDER` the differential side is skipped (and reported as
skipped); the test still checks the candidate on its own: the exported file is
read back with `ufbx` and through Blender's native C++ FBX importer, and
compared with the scene it was written from.

## Baku scenes & timings

The integration test builds each scene with Psychoscript (`tools/gltf/*.js`
plus `tools/fbx/extras.js`) and exports it twice: with `asset.export` in the
candidate, and with stock `EXPORT_SCENE_OT_fbx` in the stock Blender process.

Each exported pair is verified two ways:
1. Direct `ufbx` read: binary version 7400, Blender-compatible creator, node
   hierarchy and world transforms, polygons, vertices, normals, UV sets, vertex
   colors, tangents/binormals, per-face materials, Blender Phong PBR values,
   cameras, lights, skinning, blend shapes, and mid-animation evaluation via
   `ufbx::evaluate_scene`.
2. Round-trip through Blender's native C++ FBX importer (`WM_OT_fbx_import`),
   comparing canonical scene dumps between the native and stock-Python exports,
   in each writer's own process.

Warm median timings (alternating order, discarding the first pair):

```sh
BA_STOCK_BLENDER=/path/to/blender-5.4.0/blender BA_FBX_REPS=11 \
  cargo test -p ba-commands --features script --test fbx fbx_scenes_roundtrip_and_parity -- --nocapture
```

## Adopted Blender 5.4 FBX corpus

When pointed at Blender 5.4's `tests/files/io_tests/fbx` directory, the
`blender_fbx_corpus_adoption` test runs every fixture (honoring `<stem>.json`
import parameters): the candidate imports it with `WM_OT_fbx_import` and
exports with `asset.export`, the stock process imports and exports the same
fixture with its own operators, then both results are re-imported and compared
with canonical scene dumps using Blender's `io_report.py` formatting rules.

```sh
BA_STOCK_BLENDER=/path/to/blender-5.4.0/blender BA_FBX_RUN_CORPUS=1 \
  cargo test -p ba-commands --features script --test fbx blender_fbx_corpus_adoption -- --nocapture
```

## Tear property tests

- Pure-Rust `ufbx-write` ↔ `ufbx` properties (`P-FBX-1..4`):
  `cargo test --manifest-path tear/Cargo.toml --test pbt_fbx`
- Model-based `ba-daemon` round-trip test (`M-EXP-1..3`):
  `tear/run.sh --test export --runs 20`