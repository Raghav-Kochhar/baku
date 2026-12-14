# Stock glTF tests

Run from the repository root. Use the Blender 5.4.0 alpha binary, its matching
source checkout with the test data hydrated via Git LFS, Node 22 and Yarn 1.
Keep the two upstream checkouts outside the Baku tree.

```sh
export BLENDER_SRC=/path/to/blender GLTF_BLENDER_IO=/path/to/glTF-Blender-IO
export BLENDER=/path/to/blender-5.4.0/blender
git -C "$BLENDER_SRC" checkout 19b49268ac05cb5f3acdecb16927c0342a6836f8
git -C "$BLENDER_SRC" lfs pull --include='tests/files/io_tests/gltf/**,tests/files/io_tests/empty.blend'
git -C "$GLTF_BLENDER_IO" checkout 726240f2320052a006d0f2b8736889855b920f8a
(cd "$GLTF_BLENDER_IO/tests" && yarn install --frozen-lockfile --ignore-scripts)
cargo build -p ba-commands --release --example gltf_upstream
export BA_GLTF_WRITER="$PWD/target/release/examples/gltf_upstream"
export BA_GLTF_UPSTREAM_OUT=/absolute/path/to/new-results-dir
cargo test -p ba-commands --features script --test gltf upstream_gltf -- --ignored --nocapture
```

`blender` on the suite PATH adds `hook.py` before the upstream scripts.
Both `bpy.ops.import_scene.gltf` and `bpy.ops.export_scene.gltf` call the Rust
implementation in the test binary. Blender still orchestrates scene setup,
options, references and assertions. The two processes exchange scenes by
saving and reopening temporary .blend files. The nine import references
inspect the actual native import, and roundtrips exercise both ports. Only the
two Khronos validator smoke tests are controls.

The runner fails on any mismatch or incomplete inventory (614 Khronos,
23 Blender export, 12 Blender roundtrip and 9 Blender import). See `mocha.json`,
`summary.json`, the Blender HTML diffs and the three logs in the results directory.
Do not update the upstream references or loosen their thresholds.

## Independent validation and import timings

After the parity gate, validate the 132 Khronos roundtrip outputs, including
cases whose drivers can skip validation. This also runs the twelve Blender
roundtrip inputs through the native importer and exporter in both containers,
with `export_tangents` enabled as in `asset.export`. Run in the same environment
as above; pass a new directory for the 20 additional outputs.

```sh
export GLTF_CHECKS="$(mktemp -d)"
npm install --prefix "$GLTF_CHECKS" --no-audit --no-fund --ignore-scripts gltf-validator@2.0.0-dev.3.10
NODE_PATH="$GLTF_CHECKS/node_modules" node tools/gltf/upstream/roundtrips.cjs \
  "$BA_GLTF_UPSTREAM_OUT" "$GLTF_CHECKS/roundtrips"
```

The original `import_animation_pointer_material` export and roundtrip
references omit tangents. With those exact settings, stock Blender and Baku
both produce three `MESH_PRIMITIVE_NO_TANGENT_SPACE` errors apiece. The
independent validator run uses a separate destination and treats every error
as a failure.

```sh
python3 tools/gltf/upstream/bench.py --roundtrips
```

The default benchmark uses the nine import fixtures. `--roundtrips` adds
the twelve roundtrip sources. Use a Blender library with the stock import add-on
and its Draco, meshopt and KTX bridges available at Blender’s usual paths.
The Python operator is only a timing oracle. Each pair runs in one process;
the benchmark reloads the original empty scene before each call, alternates
execution order and drops the first pair. It reports the median of ten timed
calls in milliseconds and fails if the native median is higher.
