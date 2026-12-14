# glTF differential tests

`cargo test -p ba-commands --features script --test gltf` exercises the native
glTF exporter/importer inside the Python-free Baku library, in process, without
a GPU or a running daemon. It builds each scene with Psychoscript and writes GLB
and separate glTF, both plain and compressed. It imports all 42 outputs back
through `asset.import`, `asset.load` or `bpy.ops.import_scene.gltf` and
re-exports to GLB. It also checks that malformed inputs leave the pre-existing
scene usable. That is the candidate's own regression lane.

## Candidate and stock oracle are separate processes

The differential lane does not compare two exporters inside one library. The
candidate is the Python-free Baku library: its native exporter writes the
`.native.` file, and its own importer reads it back. The oracle is a separate,
pinned stock Blender 5.4.0 alpha process, selected with `BA_STOCK_BLENDER` (default
`~/opt/blender/blender`), which has Blender's stock Python glTF add-on. Stock
Blender runs its `export_scene.gltf` / `import_scene.gltf` operators on the same
scene, exchanged by saving and reopening a temporary `.blend` file. The
candidate never runs Python; the stock process never loads the Baku library.
Without `BA_STOCK_BLENDER` the differential files are not produced, the
comparison is skipped (and reported as skipped), and only the candidate
regression lane runs.

```sh
export BA_STOCK_BLENDER=/path/to/blender-5.4.0/blender
"$BA_STOCK_BLENDER" --version   # 5.4.0 (commit 19b49268ac05)
```

## Differential run

From the repository root, with stock Blender 5.4.0 alpha and its matching source
checkout available:

```sh
export BA_GLTF_TEST_DIR="$(mktemp -d)"
npm install --prefix "$BA_GLTF_TEST_DIR" --ignore-scripts --no-audit --no-fund \
  gltf-validator@2.0.0-dev.3.10 meshoptimizer@1.3.0 draco3d@1.5.9 fast-png@6.4.0
BA_STOCK_BLENDER=/path/to/blender-5.4.0/blender BA_GLTF_REPS=11 \
  cargo test -p ba-commands --features script --test gltf -- --nocapture
NODE_PATH="$BA_GLTF_TEST_DIR/node_modules" node tools/gltf/validate.cjs "$BA_GLTF_TEST_DIR"
```

The stock process exports with cameras, lights and tangents enabled, from the
same live scene as the candidate. Times in ms cover the export call through
file close. The GLB runs alternate which writer goes first; discard the first
pair for warm comparisons. The separate glTF runs, compressed exports and
selected frame range are correctness checks.

For the full parity gate, run the [stock Blender and Khronos
suites](upstream/README.md); they likewise run stock Blender in its own process
and substitute the native writer through `hook.py` in the Baku binary.

## Independent validation

The validator checks every pair the run produced (plus sidecar resources) and
writes a per-run log; it requires at least one reference pair, zero validator
errors, and independent decodes of both compression extensions. The comparison
resolves accessor and image references, canonicalizes oriented triangles,
compares SHA-256 hashes at four decimal places, and checks numeric values,
accessor counts, hierarchy, materials, decoded PNGs, inverse binds and sampled
animation. A non-root skinned mesh triggers the same warning in both writers.

Khronos reports both compression extensions as unsupported, so the test also
decodes the streams using the upstream JavaScript/WASM readers. Meshopt is
checked against the full uncompressed geometry. Draco uses quantization; check
the decoded faces and positions against the source within tolerance, including
point order when morph targets are present.