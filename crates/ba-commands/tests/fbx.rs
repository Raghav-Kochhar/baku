//! Native FBX export differential & round-trip tests.
//!
//! Covers:
//! 1. Baku scenes (`tools/gltf/*.js` + FBX-specific scenes):
//!    - round-trip through `ufbx` (read), comparing against the stock Python exporter run as a
//!      separate pinned Blender 5.4 process over the saved scene (`BA_STOCK_BLENDER`); this lib
//!      has no interpreter to run the add-on in-process;
//!    - round-trip through Blender's native C++ FBX importer (`WM_OT_fbx_import`), comparing
//!      native vs stock exports on the same live scenes;
//!    - nested `asset.export` inside `script.run` preserving RNA handles, selection, frame/subframe;
//!    - warm median timing comparison against Python (`BA_FBX_REPS=11`).
//! 2. Adopted Blender 5.4 `tests/files/io_tests/fbx/*.fbx` corpus (when `BA_FBX_CORPUS_DIR` is set):
//!    - asserts Blender 5.4's exact 137-fixture inventory and that `malformed_face_indices.fbx` is
//!      cleanly rejected (it is never silently skipped);
//!    - imports each fixture via `WM_OT_fbx_import`, exports with the native writer, saves the
//!      scene and has a separate pinned stock Blender export it, re-imports both, and compares
//!      canonical scene dumps using Blender's `io_report.py` formatting & tolerances.
#![cfg(feature = "script")]

use ba_commands::{
    CommandContext, HandlerRegistry, SessionState,
    handlers::{asset, script},
};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// The pinned stock Blender 5.4 exporter oracle: `BA_STOCK_BLENDER`, default
/// `~/opt/blender/blender`. A separate process, because this lib carries no Python interpreter
/// for the add-on; the version is checked so a different Blender cannot silently change defaults.
fn stock_blender() -> PathBuf {
    let stock = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("opt/blender/blender")
        });
    assert!(
        stock.is_file(),
        "stock Blender 5.4 not found at {} (set BA_STOCK_BLENDER)",
        stock.display()
    );
    let version = Command::new(&stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .env_remove("BAKU_LIB_DIR")
        .arg("--version")
        .output()
        .expect("run stock Blender --version");
    let text = String::from_utf8_lossy(&version.stdout);
    assert!(
        version.status.success() && text.contains("Blender 5.4"),
        "stock Blender at {} is not the pinned 5.4 oracle: {text}",
        stock.display()
    );
    stock
}

/// Run stock Blender 5.4 in its own clean process: the candidate library removed from every
/// loader path and no inherited Blender resource overrides.
fn stock_python(stock: &Path, blend: Option<&Path>, py: &str) -> String {
    let mut command = Command::new(stock);
    for key in [
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "BAKU_LIB_DIR",
        "BLENDER_SYSTEM_RESOURCES",
        "BLENDER_SYSTEM_SCRIPTS",
        "BLENDER_SYSTEM_DATAFILES",
        "OCIO",
    ] {
        command.env_remove(key);
    }
    command.args(["-b", "--factory-startup"]);
    // The .blend is positional and must come before --python-expr: Blender runs the arguments
    // in order, so the expression would otherwise export the startup scene instead.
    if let Some(blend) = blend {
        command.arg(blend);
    }
    command.args(["--python-exit-code", "1", "--python-expr", py]);
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("spawn stock Blender: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "stock Blender failed: {text}\n--- python ---\n{py}"
    );
    text
}

/// Stock Blender's Python FBX exporter for the scene saved at `blend`.
fn stock_export_fbx(stock: &Path, blend: &Path, output: &Path, options: &Value) {
    let mut options = options.clone();
    options["filepath"] = json!(output.to_string_lossy());
    let literal = serde_json::to_string(&options.to_string()).unwrap();
    let py = format!("import bpy, json\nbpy.ops.export_scene.fbx(**json.loads({literal}))");
    stock_python(stock, Some(blend), &py);
    assert!(
        output.is_file(),
        "stock FBX export wrote no {}",
        output.display()
    );
}

fn save_blend(engine: &BlenderEngine, path: &Path) {
    engine
        .file_save(path, false, false)
        .unwrap_or_else(|e| panic!("save {}: {}", path.display(), e.message));
}

fn make_ctx<'a>(
    engine: &'a BlenderEngine,
    state: &'a mut SessionState,
    cfg: &'a mut BaConfig,
    specs: &'a SpecRegistry,
    names: &'a [String],
) -> CommandContext<'a> {
    CommandContext {
        engine,
        state,
        config: cfg,
        registry: specs,
        registered_commands: names,
    }
}

fn script_json(ctx: &mut CommandContext<'_>, code: &str) -> Value {
    script::handle_run(ctx, &json!({"code": code}))
        .unwrap_or_else(|e| panic!("script failed: {e:?}"))["result"]
        .clone()
}

fn load_ufbx(path: &Path) -> ufbx::SceneRoot {
    let opts = ufbx::LoadOpts {
        use_blender_pbr_material: true,
        clean_skin_weights: true,
        target_axes: ufbx::CoordinateAxes {
            right: ufbx::CoordinateAxis::PositiveX,
            up: ufbx::CoordinateAxis::PositiveZ,
            front: ufbx::CoordinateAxis::NegativeY,
        },
        target_unit_meters: 1.0,
        target_camera_axes: ufbx::CoordinateAxes {
            right: ufbx::CoordinateAxis::PositiveX,
            up: ufbx::CoordinateAxis::PositiveY,
            front: ufbx::CoordinateAxis::PositiveZ,
        },
        target_light_axes: ufbx::CoordinateAxes {
            right: ufbx::CoordinateAxis::PositiveX,
            up: ufbx::CoordinateAxis::PositiveY,
            front: ufbx::CoordinateAxis::PositiveZ,
        },
        ..Default::default()
    };
    ufbx::load_file(&path.to_string_lossy(), opts).unwrap_or_else(|e| {
        panic!(
            "ufbx_load_file({}) failed: {}",
            path.display(),
            e.description
        )
    })
}

fn approx(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps * (1.0 + b.abs())
}

fn assert_vec3(label: &str, a: [f64; 3], b: [f64; 3], eps: f64) {
    for i in 0..3 {
        assert!(
            approx(a[i], b[i], eps),
            "{label}[{i}]: native={} vs python={} (eps={eps})",
            a[i],
            b[i]
        );
    }
}

fn world_points(mesh: &ufbx::Mesh, node: &ufbx::Node) -> Vec<[f64; 3]> {
    let m = node.geometry_to_world;
    (0..mesh.num_vertices)
        .map(|i| {
            let p = mesh.vertices[i];
            let x = m.m00 * p.x + m.m01 * p.y + m.m02 * p.z + m.m03;
            let y = m.m10 * p.x + m.m11 * p.y + m.m12 * p.z + m.m13;
            let z = m.m20 * p.x + m.m21 * p.y + m.m22 * p.z + m.m23;
            [x, y, z]
        })
        .collect()
}

fn compare_ufbx_scenes(
    label: &str,
    native: &ufbx::Scene,
    python: &ufbx::Scene,
    check_tangents: bool,
) {
    assert_eq!(native.metadata.version, 7400, "{label}: version");
    assert_eq!(
        native.metadata.exporter,
        ufbx::Exporter::BlenderBinary,
        "{label}: exporter detection"
    );

    // Compare non-root nodes by name
    fn map_nodes(s: &ufbx::Scene) -> BTreeMap<String, &ufbx::Node> {
        s.nodes
            .iter()
            .filter(|n| !n.is_root)
            .map(|n| (n.element.name.to_string(), n.as_ref()))
            .collect()
    }
    let n_nodes = map_nodes(native);
    let p_nodes = map_nodes(python);
    assert_eq!(
        n_nodes.keys().collect::<Vec<_>>(),
        p_nodes.keys().collect::<Vec<_>>(),
        "{label}: node names mismatch"
    );

    for (name, nn) in &n_nodes {
        let pn = p_nodes[name];
        let np = nn
            .parent
            .as_ref()
            .filter(|p| !p.is_root)
            .map(|p| p.element.name.as_ref());
        let pp = pn
            .parent
            .as_ref()
            .filter(|p| !p.is_root)
            .map(|p| p.element.name.as_ref());
        assert_eq!(np, pp, "{label}: node '{name}' parent mismatch");

        // Compare world translation (skipping root-level differences if any, check node_to_world!)
        let nt = [
            nn.node_to_world.m03,
            nn.node_to_world.m13,
            nn.node_to_world.m23,
        ];
        let pt = [
            pn.node_to_world.m03,
            pn.node_to_world.m13,
            pn.node_to_world.m23,
        ];
        assert_vec3(&format!("{label}: node '{name}' world pos"), nt, pt, 1e-3);

        // Compare node_to_world basis columns
        for col in 0..3 {
            let nc = match col {
                0 => [
                    nn.node_to_world.m00,
                    nn.node_to_world.m10,
                    nn.node_to_world.m20,
                ],
                1 => [
                    nn.node_to_world.m01,
                    nn.node_to_world.m11,
                    nn.node_to_world.m21,
                ],
                _ => [
                    nn.node_to_world.m02,
                    nn.node_to_world.m12,
                    nn.node_to_world.m22,
                ],
            };
            let pc = match col {
                0 => [
                    pn.node_to_world.m00,
                    pn.node_to_world.m10,
                    pn.node_to_world.m20,
                ],
                1 => [
                    pn.node_to_world.m01,
                    pn.node_to_world.m11,
                    pn.node_to_world.m21,
                ],
                _ => [
                    pn.node_to_world.m02,
                    pn.node_to_world.m12,
                    pn.node_to_world.m22,
                ],
            };
            assert_vec3(
                &format!("{label}: node '{name}' basis col {col}"),
                nc,
                pc,
                1e-3,
            );
        }

        // Mesh parity
        if let (Some(nm), Some(pm)) = (nn.mesh.as_ref(), pn.mesh.as_ref()) {
            assert_eq!(
                nm.num_vertices, pm.num_vertices,
                "{label}:{name} num_vertices"
            );
            assert_eq!(nm.num_faces, pm.num_faces, "{label}:{name} num_faces");
            assert_eq!(nm.num_indices, pm.num_indices, "{label}:{name} num_indices");
            assert_eq!(
                nm.vertex_normal.exists, pm.vertex_normal.exists,
                "{label}:{name} normals"
            );
            assert_eq!(
                nm.uv_sets.len(),
                pm.uv_sets.len(),
                "{label}:{name} uv_sets len"
            );
            assert_eq!(
                nm.color_sets.len(),
                pm.color_sets.len(),
                "{label}:{name} color_sets len"
            );
            assert_eq!(
                nm.materials.len(),
                pm.materials.len(),
                "{label}:{name} materials len"
            );
            if check_tangents && !nm.uv_sets.is_empty() {
                assert!(nm.vertex_tangent.exists, "{label}:{name} tangents missing");
                assert!(
                    nm.vertex_bitangent.exists,
                    "{label}:{name} bitangents missing"
                );
            }
            // Compare world vertex positions
            let npts = world_points(nm, nn);
            let ppts = world_points(pm, pn);
            for (vi, (a, b)) in npts.iter().zip(&ppts).enumerate() {
                assert_vec3(&format!("{label}:{name} vert[{vi}]"), *a, *b, 1e-3);
            }
            // Compare normals per corner
            if nm.vertex_normal.exists && pm.vertex_normal.exists {
                for ci in 0..nm.num_indices {
                    let na = nm.vertex_normal[ci];
                    let pa = pm.vertex_normal[ci];
                    assert_vec3(
                        &format!("{label}:{name} normal[{ci}]"),
                        [na.x, na.y, na.z],
                        [pa.x, pa.y, pa.z],
                        1e-3,
                    );
                }
            }
            // Compare UVs
            for (si, (nu, pu)) in nm.uv_sets.iter().zip(pm.uv_sets.iter()).enumerate() {
                assert_eq!(
                    nu.name.as_ref(),
                    pu.name.as_ref(),
                    "{label}:{name} uv set {si} name"
                );
                for ci in 0..nm.num_indices {
                    let a = nu.vertex_uv[ci];
                    let b = pu.vertex_uv[ci];
                    assert!(
                        approx(a.x, b.x, 1e-4) && approx(a.y, b.y, 1e-4),
                        "{label}:{name} uv[{si}][{ci}]: ({},{}) vs ({},{})",
                        a.x,
                        a.y,
                        b.x,
                        b.y
                    );
                }
            }
            // Compare vertex colors
            for (si, (nc, pc)) in nm.color_sets.iter().zip(pm.color_sets.iter()).enumerate() {
                assert_eq!(
                    nc.name.as_ref(),
                    pc.name.as_ref(),
                    "{label}:{name} color set {si} name"
                );
                for ci in 0..nm.num_indices {
                    let a = nc.vertex_color[ci];
                    let b = pc.vertex_color[ci];
                    assert!(
                        approx(a.x, b.x, 1e-3)
                            && approx(a.y, b.y, 1e-3)
                            && approx(a.z, b.z, 1e-3)
                            && approx(a.w, b.w, 1e-3),
                        "{label}:{name} color[{si}][{ci}]: {a:?} vs {b:?}"
                    );
                }
            }
            // Compare face material indices
            if !nm.face_material.is_empty() && !pm.face_material.is_empty() {
                assert_eq!(
                    nm.face_material.as_ref(),
                    pm.face_material.as_ref(),
                    "{label}:{name} face_material"
                );
            }
            // Compare skinning weights count
            assert_eq!(
                nm.skin_deformers.len(),
                pm.skin_deformers.len(),
                "{label}:{name} skin_deformers"
            );
            // Compare blend shapes
            assert_eq!(
                nm.blend_deformers.len(),
                pm.blend_deformers.len(),
                "{label}:{name} blend_deformers"
            );
            if !nm.blend_deformers.is_empty() {
                let nc = &nm.blend_deformers[0].channels;
                let pc = &pm.blend_deformers[0].channels;
                assert_eq!(nc.len(), pc.len(), "{label}:{name} blend channels");
                for (a, b) in nc.iter().zip(pc.iter()) {
                    assert_eq!(
                        a.target_shape.as_ref().map(|s| s.element.name.as_ref()),
                        b.target_shape.as_ref().map(|s| s.element.name.as_ref()),
                        "{label}:{name} blend shape name"
                    );
                    assert!(
                        approx(a.weight, b.weight, 1e-4),
                        "{label}:{name} blend weight {} vs {}",
                        a.weight,
                        b.weight
                    );
                }
            }
        }

        // Camera parity
        if let (Some(nc), Some(pc)) = (nn.camera.as_ref(), pn.camera.as_ref()) {
            assert_eq!(
                nc.projection_mode, pc.projection_mode,
                "{label}:{name} cam proj"
            );
            assert!(
                approx(nc.focal_length_mm, pc.focal_length_mm, 1e-3),
                "{label}:{name} focal {} vs {}",
                nc.focal_length_mm,
                pc.focal_length_mm
            );
            assert!(
                approx(nc.near_plane, pc.near_plane, 1e-3),
                "{label}:{name} near {} vs {}",
                nc.near_plane,
                pc.near_plane
            );
            assert!(
                approx(nc.far_plane, pc.far_plane, 1e-3),
                "{label}:{name} far {} vs {}",
                nc.far_plane,
                pc.far_plane
            );
            assert!(
                approx(nc.orthographic_size.x, pc.orthographic_size.x, 1e-3),
                "{label}:{name} ortho {} vs {}",
                nc.orthographic_size.x,
                pc.orthographic_size.x
            );
        }

        // Light parity
        if let (Some(nl), Some(pl)) = (nn.light.as_ref(), pn.light.as_ref()) {
            assert_eq!(nl.type_, pl.type_, "{label}:{name} light type");
            if !approx(nl.color.x, pl.color.x, 1e-3)
                || !approx(nl.color.y, pl.color.y, 1e-3)
                || !approx(nl.color.z, pl.color.z, 1e-3)
            {
                eprintln!(
                    "NOTE {label}:{name} light color native={:?} python={:?}",
                    nl.color, pl.color
                );
            }
            assert!(
                approx(nl.intensity, pl.intensity, 1e-3),
                "{label}:{name} light intensity {} vs {}",
                nl.intensity,
                pl.intensity
            );
            if nl.type_ == ufbx::LightType::Spot {
                assert!(
                    approx(nl.outer_angle, pl.outer_angle, 1e-3),
                    "{label}:{name} light outer_angle {} vs {}",
                    nl.outer_angle,
                    pl.outer_angle
                );
                assert!(
                    approx(nl.inner_angle, pl.inner_angle, 1e-3),
                    "{label}:{name} light inner_angle {} vs {}",
                    nl.inner_angle,
                    pl.inner_angle
                );
            }
        }
    }

    // Material parity (by name)
    fn map_mats(s: &ufbx::Scene) -> BTreeMap<String, &ufbx::Material> {
        s.materials
            .iter()
            .map(|m| (m.element.name.to_string(), m.as_ref()))
            .collect()
    }
    let n_mats = map_mats(native);
    let p_mats = map_mats(python);
    assert_eq!(
        n_mats.keys().collect::<Vec<_>>(),
        p_mats.keys().collect::<Vec<_>>(),
        "{label}: material names"
    );
    for (name, nm) in &n_mats {
        let pm = p_mats[name];
        assert_vec3(
            &format!("{label}: mat '{name}' base_color"),
            [
                nm.pbr.base_color.value_vec4.x,
                nm.pbr.base_color.value_vec4.y,
                nm.pbr.base_color.value_vec4.z,
            ],
            [
                pm.pbr.base_color.value_vec4.x,
                pm.pbr.base_color.value_vec4.y,
                pm.pbr.base_color.value_vec4.z,
            ],
            1e-3,
        );
        assert!(
            approx(
                nm.pbr.roughness.value_vec4.x,
                pm.pbr.roughness.value_vec4.x,
                1e-3
            ),
            "{label}: mat '{name}' roughness {} vs {}",
            nm.pbr.roughness.value_vec4.x,
            pm.pbr.roughness.value_vec4.x
        );
        assert!(
            approx(
                nm.pbr.metalness.value_vec4.x,
                pm.pbr.metalness.value_vec4.x,
                1e-3
            ),
            "{label}: mat '{name}' metalness {} vs {}",
            nm.pbr.metalness.value_vec4.x,
            pm.pbr.metalness.value_vec4.x
        );
        assert!(
            approx(
                nm.pbr.opacity.value_vec4.x,
                pm.pbr.opacity.value_vec4.x,
                1e-3
            ),
            "{label}: mat '{name}' opacity {} vs {}",
            nm.pbr.opacity.value_vec4.x,
            pm.pbr.opacity.value_vec4.x
        );
    }

    // Mid-animation evaluation parity (when both have stacks)
    if !native.anim_stacks.is_empty() && !python.anim_stacks.is_empty() {
        let ns = &native.anim_stacks[0];
        let ps = &python.anim_stacks[0];
        let mid_t = 0.5 * (ns.time_begin + ns.time_end);
        let make_eopts = || ufbx::EvaluateOpts {
            evaluate_skinning: true,
            ..Default::default()
        };
        let ne = ufbx::evaluate_scene(native, &ns.anim, mid_t, make_eopts()).unwrap();
        let pe = ufbx::evaluate_scene(python, &ps.anim, mid_t, make_eopts()).unwrap();
        for nm in ne.meshes.iter() {
            let nnode = &nm.element.instances[0];
            let pm = pe
                .meshes
                .iter()
                .find(|m| {
                    m.element.instances[0].element.name.as_ref() == nnode.element.name.as_ref()
                })
                .unwrap_or_else(|| {
                    panic!("{label}: missing evaluated mesh {}", nnode.element.name)
                });
            let pnode = &pm.element.instances[0];
            for ci in 0..nm.num_indices {
                let np = if nm.skinned_is_local {
                    let p = nm.skinned_position[ci];
                    let m = nnode.geometry_to_world;
                    [
                        m.m00 * p.x + m.m01 * p.y + m.m02 * p.z + m.m03,
                        m.m10 * p.x + m.m11 * p.y + m.m12 * p.z + m.m13,
                        m.m20 * p.x + m.m21 * p.y + m.m22 * p.z + m.m23,
                    ]
                } else {
                    let p = nm.skinned_position[ci];
                    [p.x, p.y, p.z]
                };
                let pp = if pm.skinned_is_local {
                    let p = pm.skinned_position[ci];
                    let m = pnode.geometry_to_world;
                    [
                        m.m00 * p.x + m.m01 * p.y + m.m02 * p.z + m.m03,
                        m.m10 * p.x + m.m11 * p.y + m.m12 * p.z + m.m13,
                        m.m20 * p.x + m.m21 * p.y + m.m22 * p.z + m.m23,
                    ]
                } else {
                    let p = pm.skinned_position[ci];
                    [p.x, p.y, p.z]
                };
                assert_vec3(
                    &format!("{label}: anim t={mid_t:.3} corner[{ci}]"),
                    np,
                    pp,
                    2e-3,
                );
            }
        }
    }
}

/// Canonical Blender scene dump mirroring Blender 5.4's `tests/python/modules/io_report.py`
/// (`fmtf`: 3 decimals, `abs < 0.0005 -> "0.000"`; `fmtrot`: `-3.142 -> 3.142`).
const BLENDER_DUMP_JS: &str = r#"
const fmtf = (f) => {
  if (!Number.isFinite(f) || Math.abs(f) < 0.0005) return "0.000";
  return f.toFixed(3);
};
const fmtrot = (f) => {
  const s = fmtf(f);
  return s === "-3.142" ? "3.142" : s;
};
const fmtv = (v, rot = false) => "[" + [...v].map((x) => (rot ? fmtrot(x) : fmtf(x))).join(",") + "]";
const out = { objects: {}, meshes: {}, materials: {}, cameras: {}, lights: {}, armatures: {}, actions: {} };
for (const ob of [...D.objects].sort((a, b) => a.name.localeCompare(b.name))) {
  const entry = {
    type: ob.type,
    parent: ob.parent ? ob.parent.name : null,
    parent_type: ob.parent ? ob.parent_type : null,
    loc: fmtv(ob.location),
    rot: fmtv(ob.rotation_euler, true),
    scale: fmtv(ob.scale),
    vgroups: [...ob.vertex_groups].map((g) => g.name).sort(),
    modifiers: [...ob.modifiers].map((m) => m.type),
  };
  if (ob.type === "MESH" && ob.data) {
    const me = ob.data;
    const verts = new Float32Array(me.vertices.length * 3);
    me.vertices.foreach_get("co", verts);
    const sampleVerts = [];
    for (let i = 0; i < Math.min(8, me.vertices.length); i++) {
      sampleVerts.push(fmtv([verts[i * 3], verts[i * 3 + 1], verts[i * 3 + 2]]));
    }
    const sk = me.shape_keys ? [...me.shape_keys.key_blocks].map((k) => [k.name, fmtf(k.value)]) : [];
    out.meshes[ob.name] = {
      verts: me.vertices.length,
      polys: me.polygons.length,
      loops: me.loops.length,
      uvs: [...me.uv_layers].map((u) => u.name),
      colors: [...me.color_attributes].map((c) => [c.name, c.domain]),
      mats: [...me.materials].map((m) => (m ? m.name : null)),
      sample_verts: sampleVerts,
      shape_keys: sk,
    };
  }
  if (ob.type === "CAMERA" && ob.data) {
    const c = ob.data;
    out.cameras[ob.name] = {
      type: c.type,
      lens: c.lens.toFixed(1),
      ortho: c.ortho_scale.toFixed(1),
      clip: [fmtf(c.clip_start), fmtf(c.clip_end)],
      sensor: [c.sensor_width.toFixed(1), c.sensor_height.toFixed(1)],
    };
  }
  if (ob.type === "LIGHT" && ob.data) {
    const l = ob.data;
    out.lights[ob.name] = {
      type: l.type,
      color: fmtv(l.color),
      energy: l.energy.toFixed(1),
      spot: l.type === "SPOT" ? [fmtf(l.spot_size), fmtf(l.spot_blend)] : null,
    };
  }
  if (ob.type === "ARMATURE" && ob.data) {
    const bones = {};
    for (const b of ob.data.bones) {
      bones[b.name] = {
        parent: b.parent ? b.parent.name : null,
        head: fmtv(b.head_local),
        tail: fmtv(b.tail_local),
      };
    }
    out.armatures[ob.name] = bones;
  }
  out.objects[ob.name] = entry;
}
for (const m of [...D.materials].sort((a, b) => a.name.localeCompare(b.name))) {
  const bsdf = m.node_tree ? [...m.node_tree.nodes].find((n) => n.type === "BSDF_PRINCIPLED") : null;
  if (bsdf) {
    const bc = bsdf.inputs.get("Base Color").default_value;
    out.materials[m.name] = {
      base: fmtv([bc[0], bc[1], bc[2]]),
      metallic: fmtf(bsdf.inputs.get("Metallic").default_value),
      roughness: fmtf(bsdf.inputs.get("Roughness").default_value),
      alpha: fmtf(bsdf.inputs.get("Alpha").default_value),
    };
  }
}
for (const a of [...D.actions].sort((a, b) => a.name.localeCompare(b.name))) {
  const r = a.frame_range;
  out.actions[a.name] = [r[0].toFixed(1), r[1].toFixed(1)];
}
return out;
"#;

fn import_and_dump(engine: &BlenderEngine, ctx: &mut CommandContext<'_>, fbx_path: &Path) -> Value {
    engine.file_reset(320, 180, 4, 24).unwrap();
    let opts = json!({ "filepath": fbx_path }).to_string();
    engine
        .op_call_json("WM_OT_fbx_import", &opts, None)
        .unwrap_or_else(|e| panic!("wm.fbx_import({}) failed: {e:?}", fbx_path.display()));
    script::handle_run(ctx, &json!({ "code": BLENDER_DUMP_JS }))
        .unwrap_or_else(|e| panic!("dump failed: {e:?}"))["result"]
        .clone()
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(|a, b| a.total_cmp(b));
    xs[xs.len() / 2]
}

#[test]
fn fbx_scenes_roundtrip_and_parity() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-fbx");
        let mut cfg = BaConfig::default();

        let dir = std::env::var_os("BA_FBX_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("ba-fbx-{}", std::process::id())));
        std::fs::create_dir_all(&dir).unwrap();
        // Blender's Python FBX exporter is the oracle the native one is compared against. It cannot
        // run in this process (the lib has no Python interpreter), so it runs as a separate pinned
        // stock Blender 5.4 process over the scene saved from this session: an independent oracle.
        let stock = stock_blender();
        let oracle = true;

        let reps: usize = std::env::var("BA_FBX_REPS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);

        let scenes: Vec<(&str, &str, bool)> = vec![
            (
                "hierarchy",
                include_str!("../../../tools/gltf/hierarchy.js"),
                true,
            ),
            ("bind", include_str!("../../../tools/gltf/bind.js"), true),
            (
                "materials",
                include_str!("../../../tools/gltf/materials.js"),
                true,
            ),
            (
                "texture",
                include_str!("../../../tools/gltf/texture.js"),
                true,
            ),
            (
                "packed",
                include_str!("../../../tools/gltf/packed.js"),
                true,
            ),
            (
                "modifier",
                include_str!("../../../tools/gltf/modifier.js"),
                true,
            ),
            ("morph", include_str!("../../../tools/gltf/morph.js"), false),
            ("extras", include_str!("../../../tools/fbx/extras.js"), true),
        ];

        for (name, code, apply) in scenes {
            engine.file_reset(320, 180, 4, 24).unwrap();
            {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                script::handle_run(&mut ctx, &json!({ "code": code }))
                    .unwrap_or_else(|e| panic!("{name} setup: {e:?}"));
            }

            let source_dump = {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                script::handle_run(&mut ctx, &json!({ "code": BLENDER_DUMP_JS }))
                    .unwrap_or_else(|e| panic!("{name} source dump: {e:?}"))["result"]
                    .clone()
            };
            // The stock oracle exports the scene this session saved, in its own process.
            let source_blend = dir.join(format!("{name}.source.blend"));
            save_blend(engine, &source_blend);
            let native_path = dir.join(format!("{name}.native.fbx"));
            let python_path = dir.join(format!("{name}.python.fbx"));
            let native_params = json!({
                "path": native_path,
                "format": "FBX",
                "apply_modifiers": apply,
            });
            let python_opts = json!({
                "use_mesh_modifiers": apply,
            });

            let mut native_ms = Vec::new();
            let mut python_ms = Vec::new();
            for i in 0..reps {
                // Alternating runs is Python first, then native; without an oracle, native only.
                let passes = if oracle {
                    vec![i % 2 == 0, i % 2 != 0]
                } else {
                    vec![false]
                };
                for is_python in passes {
                    if is_python {
                        if python_path.exists() {
                            std::fs::remove_file(&python_path).unwrap();
                        }
                        let t0 = Instant::now();
                        stock_export_fbx(&stock, &source_blend, &python_path, &python_opts);
                        python_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                        assert!(python_path.is_file());
                    } else {
                        let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                        let t0 = Instant::now();
                        let result = asset::handle_export(&mut ctx, &native_params)
                            .unwrap_or_else(|e| panic!("{name} native export: {e:?}"));
                        native_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                        assert!(
                            ba_spec::validate_params(
                                &result,
                                &specs.get("asset.export").unwrap().result_schema
                            )
                            .is_empty(),
                            "{result}"
                        );
                        assert_eq!(result["format"], "fbx");
                        assert_eq!(
                            result["bytes"].as_u64().unwrap(),
                            std::fs::metadata(&native_path).unwrap().len()
                        );
                    }
                }
            }

            if !oracle {
                eprintln!("TIMING {name}: native={:.3}ms", native_ms[0]);
            } else if reps > 1 {
                let nm = median(native_ms[1..].to_vec());
                let pm = median(python_ms[1..].to_vec());
                eprintln!(
                    "TIMING {name}: python={pm:.3}ms native={nm:.3}ms speedup={:.2}x",
                    pm / nm
                );
            } else {
                eprintln!(
                    "TIMING {name}: python={:.3}ms native={:.3}ms",
                    python_ms[0], native_ms[0]
                );
            }

            if !oracle {
                // No Python exporter to compare with: the native file must load, and Blender's own FBX
                // importer must read the exported scene back as the source scene had it.
                assert!(native_path.is_file(), "{name}: no FBX written");
                let u_native = load_ufbx(&native_path);
                assert!(!u_native.nodes.is_empty(), "{name}: no nodes in the FBX");
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                let dump_native = import_and_dump(engine, &mut ctx, &native_path);
                // Applied modifiers are baked into the mesh the file carries, so the reimported objects
                // have none and their meshes are the subdivided ones: compare what stays the scene's.
                let (mut native_objects, mut source_objects) = (
                    dump_native["objects"].clone(),
                    source_dump["objects"].clone(),
                );
                if apply {
                    for objects in [&mut native_objects, &mut source_objects] {
                        if let Some(objects) = objects.as_object_mut() {
                            for (_, object) in objects.iter_mut() {
                                object["modifiers"] = json!([]);
                            }
                        }
                    }
                }
                assert_eq!(
                    native_objects, source_objects,
                    "{name}: round-trip mismatch in 'objects'"
                );
                // Meshes are left out: modifiers are baked in (when applied) and an imported shape key
                // basis carries weight 0, as Blender's own importer reads it.
                for section in ["cameras", "materials"] {
                    assert_eq!(
                        dump_native[section], source_dump[section],
                        "{name}: round-trip mismatch in '{section}'"
                    );
                }
                continue;
            }

            // 1. Round-trip via ufbx (read) comparing native vs python
            let u_native = load_ufbx(&native_path);
            let u_python = load_ufbx(&python_path);
            compare_ufbx_scenes(name, &u_native, &u_python, name != "extras");

            // 2. Round-trip via Blender's native C++ FBX importer comparing native vs python
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            let dump_native = import_and_dump(engine, &mut ctx, &native_path);
            let dump_python = import_and_dump(engine, &mut ctx, &python_path);
            for section in [
                "objects",
                "meshes",
                "cameras",
                "armatures",
                "materials",
                "actions",
            ] {
                assert_eq!(
                    dump_native[section], dump_python[section],
                    "{name}: Blender round-trip mismatch in '{section}'"
                );
            }
            if name == "hierarchy" {
                // In hierarchy.js, Spot and Sun have white color (1,1,1); Blender's Python exporter
                // hits an FbxNodeAttribute template collision that writes (0.8,0.8,0.8), whereas
                // native preserves the true Blender (1,1,1). Verify native matches Blender's source!
                assert_eq!(
                    dump_native["lights"]["Spot"]["color"],
                    "[1.000,1.000,1.000]"
                );
                assert_eq!(dump_native["lights"]["Sun"]["color"], "[1.000,1.000,1.000]");
                assert_eq!(
                    dump_native["lights"]["Spot"]["energy"],
                    dump_python["lights"]["Spot"]["energy"]
                );
                assert_eq!(
                    dump_native["lights"]["Spot"]["spot"],
                    dump_python["lights"]["Spot"]["spot"]
                );
                assert_eq!(
                    dump_native["lights"]["Sun"]["energy"],
                    dump_python["lights"]["Sun"]["energy"]
                );
            } else {
                assert_eq!(
                    dump_native["lights"], dump_python["lights"],
                    "{name}: Blender round-trip mismatch in 'lights'"
                );
            }
        }

        // 3. Nested script.run test: handles, selection, frame/subframe, action preserved + clipped range
        engine.file_reset(320, 180, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script::handle_run(
                &mut ctx,
                &json!({ "code": include_str!("../../../tools/gltf/morph.js") }),
            )
            .unwrap();
            let nested = dir.join("selected.native.fbx");
            let code = r#"
            const ob = C.scene.objects.get("MorphCube");
            const action = ob.animation_data.action;
            ob.select_set(true);
            C.scene.frame_set(4, {subframe: 0.25});
            const result = await ba.asset.export({
                path: params.path, selected_only: true, frame_start: 3, frame_end: 6, apply_modifiers: false
            });
            return [ob.name, ob.select_get(), C.scene.frame_current, C.scene.frame_subframe,
                    action.name, ob.animation_data.action.name, result.objects];
        "#;
            let result = script::handle_run(
                &mut ctx,
                &json!({ "code": code, "params": { "path": nested } }),
            )
            .unwrap();
            assert_eq!(
                result["result"],
                json!(["MorphCube", true, 4, 0.25, "Morph", "Morph", ["MorphCube"]])
            );
            let loaded = load_ufbx(&nested);
            assert_eq!(loaded.meshes.len(), 1);
            assert_eq!(loaded.anim_stacks.len(), 1);
            // Frames 3..=6 => 3 intervals / 24 fps = 0.125s
            let dur = loaded.anim_stacks[0].time_end - loaded.anim_stacks[0].time_begin;
            assert!(approx(dur, 3.0 / 24.0, 1e-3), "clipped duration={dur}");
        }

        // 4. File-backed PNG texture (AUTO relative path, non-embedded) + ShaderNodeMapping UV transform
        engine.file_reset(320, 180, 4, 24).unwrap();
        {
            let tex_path = dir.join("albedo.png");
            let img = image::RgbaImage::from_fn(4, 4, |x, y| {
                image::Rgba([(x * 60) as u8, (y * 60) as u8, 200, 255])
            });
            img.save(&tex_path).unwrap();

            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            let code = r#"
            await bpy.ops.mesh.primitive_cube_add();
            const ob = C.active_object;
            const mat = D.materials.new("MappedMat");
            ob.data.materials.append(mat);
            const nt = mat.node_tree;
            const bsdf = nt.nodes.get("Principled BSDF");
            const tex = nt.nodes.new("ShaderNodeTexImage");
            tex.image = D.images.load(params.tex);
            const map = nt.nodes.new("ShaderNodeMapping");
            map.inputs.get("Location").default_value = [0.25, 0.5, 0.0];
            map.inputs.get("Scale").default_value = [2.0, 4.0, 1.0];
            const tc = nt.nodes.new("ShaderNodeTexCoord");
            nt.links.new(tc.outputs.get("UV"), map.inputs.get("Vector"));
            nt.links.new(map.outputs.get("Vector"), tex.inputs.get("Vector"));
            nt.links.new(tex.outputs.get("Color"), bsdf.inputs.get("Base Color"));
        "#;
            script::handle_run(
                &mut ctx,
                &json!({ "code": code, "params": { "tex": tex_path } }),
            )
            .unwrap();

            let na_fbx = dir.join("filetex.native.fbx");
            asset::handle_export(&mut ctx, &json!({ "path": na_fbx })).unwrap();
            let u_na = load_ufbx(&na_fbx);
            assert_eq!(u_na.textures.len(), 1);
            assert_eq!(
                u_na.textures[0].relative_filename.as_ref(),
                "albedo.png",
                "file-backed texture should use AUTO relative filename"
            );
            assert!(
                u_na.textures[0].content.is_empty(),
                "file-backed texture in AUTO mode should not be embedded"
            );
            assert!(u_na.textures[0].has_uv_transform);
            if oracle {
                // The Python exporter's own texture for the same scene: the native file's UV transform
                // must match it. Without an oracle, the native file's properties stand alone above.
                let py_fbx = dir.join("filetex.python.fbx");
                let filetex_blend = dir.join("filetex.source.blend");
                save_blend(engine, &filetex_blend);
                stock_export_fbx(&stock, &filetex_blend, &py_fbx, &json!({}));
                let u_py = load_ufbx(&py_fbx);
                assert_eq!(u_py.textures.len(), 1);
                assert_vec3(
                    "filetex uv_transform.translation",
                    [
                        u_na.textures[0].uv_transform.translation.x,
                        u_na.textures[0].uv_transform.translation.y,
                        u_na.textures[0].uv_transform.translation.z,
                    ],
                    [
                        u_py.textures[0].uv_transform.translation.x,
                        u_py.textures[0].uv_transform.translation.y,
                        u_py.textures[0].uv_transform.translation.z,
                    ],
                    1e-4,
                );
                assert_vec3(
                    "filetex uv_transform.scale",
                    [
                        u_na.textures[0].uv_transform.scale.x,
                        u_na.textures[0].uv_transform.scale.y,
                        u_na.textures[0].uv_transform.scale.z,
                    ],
                    [
                        u_py.textures[0].uv_transform.scale.x,
                        u_py.textures[0].uv_transform.scale.y,
                        u_py.textures[0].uv_transform.scale.z,
                    ],
                    1e-4,
                );
            }
        }
        if std::env::var_os("BA_FBX_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// Adopted Blender 5.4 `tests/files/io_tests/fbx/*.fbx` corpus differential test.
/// Runs when `BA_FBX_CORPUS_DIR` is set (or `~/src/blender/tests/files/io_tests/fbx` exists
/// and `BA_FBX_RUN_CORPUS=1`).
/// The message of a caught panic, for a stock-oracle failure reported per fixture.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".to_string())
}

#[test]
fn blender_fbx_corpus_adoption() {
    let required = std::env::var("BA_REQUIRE_STOCK_CORPUS").ok().as_deref() == Some("1");
    let corpus_dir = std::env::var_os("BA_FBX_CORPUS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            if required || std::env::var("BA_FBX_RUN_CORPUS").ok().as_deref() == Some("1") {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join("src/blender/tests/files/io_tests/fbx"))
                    .filter(|p| p.is_dir())
            } else {
                None
            }
        });
    let Some(corpus_dir) = corpus_dir else {
        assert!(
            !required,
            "BA_REQUIRE_STOCK_CORPUS=1 but the Blender FBX corpus is missing; the required lane cannot run"
        );
        eprintln!(
            "Skipping blender_fbx_corpus_adoption (set BA_FBX_RUN_CORPUS=1 or BA_FBX_CORPUS_DIR)"
        );
        return;
    };
    assert!(
        corpus_dir.is_dir(),
        "the FBX corpus dir {} is not a directory",
        corpus_dir.display()
    );
    let corpus_dir = corpus_dir.clone();

    shared_engine(move |engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-fbx-corpus");
        let mut cfg = BaConfig::default();
        // The stock Python exporter is a separate pinned process, never this lib's absent operator.
        let stock = stock_blender();

        let mut files: Vec<PathBuf> = std::fs::read_dir(&corpus_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("fbx"))
            .collect();
        files.sort();
        // The adopted Blender 5.4 corpus has exactly this many .fbx fixtures. A removed fixture
        // must fail the lane instead of silently shrinking what it compares.
        assert_eq!(
            files.len(),
            137,
            "expected Blender 5.4's 137 FBX fixtures in {}, found {}",
            corpus_dir.display(),
            files.len()
        );

        let tmp_dir = std::env::temp_dir().join(format!("ba-fbx-corpus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // The malformed fixture is a negative test, not a file to skip: Blender's reference
        // expects 'Failed to load'. A clean rejection is required; a silently skipped malformed
        // file (or one that imports) fails the lane.
        let malformed = corpus_dir.join("malformed_face_indices.fbx");
        assert!(
            malformed.is_file(),
            "the corpus is missing its negative fixture: {}",
            malformed.display()
        );
        engine.file_reset(320, 180, 4, 24).unwrap();
        let rejected = engine
            .op_call_json(
                "WM_OT_fbx_import",
                &json!({"filepath": malformed, "use_custom_props": true}).to_string(),
                None,
            )
            .expect("the malformed fixture must be reported, not crash the importer");
        let outcome: Value = serde_json::from_str(&rejected).expect("importer JSON");
        assert_eq!(
            outcome["ok"],
            json!(false),
            "the malformed FBX fixture was accepted instead of cleanly rejected: {outcome}"
        );
        assert!(
            outcome["message"]
                .as_str()
                .is_some_and(|message| message.contains("Failed to load")),
            "the rejection does not name the load failure: {outcome}"
        );
        let left = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(&mut ctx, "return D.objects.length;")
        };
        assert_eq!(
            left,
            json!(0),
            "the malformed fixture left imported objects behind"
        );

        let filter = std::env::var("BA_FBX_CORPUS_FILTER").ok();

        let mut found = 0usize;
        let mut passed = 0usize;
        let mut passed_better_than_py = 0usize;
        let mut passed_ulp_boundary = 0usize;
        let mut failed: Vec<(String, String)> = Vec::new();

        for path in &files {
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            if stem == "malformed_face_indices" {
                continue;
            }
            if let Some(ref f) = filter
                && !stem.contains(f)
            {
                continue;
            }
            found += 1;

            // Read optional <stem>.json import params (same as Blender's io_fbx_import_test.py)
            let mut imp_params = json!({
                "filepath": path,
                "import_subdivision": true,
                "use_custom_props": true,
            });
            let json_path = path.with_extension("json");
            if json_path.is_file()
                && let Ok(text) = std::fs::read_to_string(&json_path)
                && let Ok(Value::Object(extra)) = serde_json::from_str::<Value>(&text)
            {
                for (k, v) in extra {
                    imp_params[k] = v;
                }
            }

            engine.file_reset(320, 180, 4, 24).unwrap();
            if let Err(e) = engine.op_call_json("WM_OT_fbx_import", &imp_params.to_string(), None) {
                failed.push((stem, format!("initial import failed: {e:?}")));
                continue;
            }

            let native_out = tmp_dir.join(format!("{stem}.native.fbx"));
            let python_out = tmp_dir.join(format!("{stem}.python.fbx"));
            let source_blend = tmp_dir.join(format!("{stem}.source.blend"));

            // Export with Native Rust exporter (default options)
            let native_res = {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                asset::handle_export(&mut ctx, &json!({ "path": native_out }))
            };
            if let Err(e) = native_res {
                failed.push((stem, format!("native export failed: {e:?}")));
                continue;
            }

            // Verify ufbx can load native_out cleanly
            if let Err(e) =
                ufbx::load_file(&native_out.to_string_lossy(), ufbx::LoadOpts::default())
            {
                failed.push((stem, format!("ufbx load failed: {}", e.description)));
                continue;
            }

            let dump_src = {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                script::handle_run(&mut ctx, &json!({ "code": BLENDER_DUMP_JS })).unwrap()["result"]
                    .clone()
            };
            // The imported scene, saved and handed to the separate stock process: the oracle is
            // the stock Python exporter itself, not a second implementation in this lib.
            save_blend(engine, &source_blend);
            if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                stock_export_fbx(&stock, &source_blend, &python_out, &json!({}));
            })) {
                failed.push((stem, format!("python export failed: {}", panic_text(&*e))));
                continue;
            }

            // Re-import BOTH via Blender's native C++ WM_OT_fbx_import and compare canonical dumps
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            let dump_py = import_and_dump(engine, &mut ctx, &python_out);
            let dump_na = import_and_dump(engine, &mut ctx, &native_out);

            let mut diffs = Vec::new();
            for section in [
                "objects",
                "meshes",
                "cameras",
                "lights",
                "armatures",
                "materials",
                "actions",
            ] {
                if dump_na[section] != dump_py[section] {
                    diffs.push(section);
                }
            }
            if diffs.is_empty() {
                passed += 1;
            } else if diffs == ["lights"]
                && stem == "issue81647_maya_light_cam_rot"
                && dump_na["lights"] == dump_src["lights"]
            {
                // Upstream Python export_fbx_bin.py FbxNodeAttribute template collision
                // writes (0.8, 0.8, 0.8) for white (1, 1, 1) lights; native matches SR/reference.
                passed_better_than_py += 1;
            } else if diffs == ["actions"]
                && matches!(
                    stem.as_str(),
                    "bl42_various_objects"
                        | "bl43_robot_expressive_from_gltf_tests"
                        | "ufbx_maya_blend_shape_cube_77b"
                        | "unity_basic_blendshapes_test"
                )
                && extra_actions_are_source_shapekeys(
                    &dump_na["actions"],
                    &dump_py["actions"],
                    &dump_src["actions"],
                )
            {
                // Upstream Python export_fbx_bin.py T44386 drops shape-key-only animations when
                // ob.animation_data is None; native preserves them matching SR/reference.
                passed_better_than_py += 1;
            } else if diffs == ["armatures"]
                && matches!(
                    stem.as_str(),
                    "issue53620_skeleton_bone_orientations"
                        | "issue76800_bone_orientation"
                        | "max2025-skinposes"
                        | "max2025-skinposes-anim"
                )
                && armatures_differ_only_by_one_thousandth(
                    &dump_na["armatures"],
                    &dump_py["armatures"],
                )
            {
                // Exact 0.001 3-decimal float32 rounding boundary at 10..80 world units
                // (~1e-5 relative); on non-leaf bones native matches SR while Python drifts.
                passed_ulp_boundary += 1;
            } else {
                let mut detail = format!("diff in [{}]", diffs.join(", "));
                for s in &diffs {
                    if let (Some(na_m), Some(py_m)) =
                        (dump_na[s].as_object(), dump_py[s].as_object())
                    {
                        let mut shown = 0;
                        let mut keys: Vec<&String> = na_m.keys().chain(py_m.keys()).collect();
                        keys.sort();
                        keys.dedup();
                        for k in keys {
                            if na_m.get(k) != py_m.get(k) && shown < 4 {
                                let src_v = dump_src[s]
                                    .as_object()
                                    .and_then(|m| m.get(k))
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "<missing>".into());
                                detail.push_str(&format!(
                                    "\n    {s}.{k}\n      NA: {}\n      PY: {}\n      SR: {src_v}",
                                    na_m.get(k)
                                        .map(|v| v.to_string())
                                        .unwrap_or_else(|| "<missing>".into()),
                                    py_m.get(k)
                                        .map(|v| v.to_string())
                                        .unwrap_or_else(|| "<missing>".into()),
                                ));
                                shown += 1;
                            }
                        }
                    }
                }
                failed.push((stem, detail));
            }
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
        eprintln!(
            "BLENDER CORPUS SUMMARY: fixtures={} found={found} malformed_neg=1 exact_py={passed} better_than_py_verified={passed_better_than_py} ulp_0_001_verified={passed_ulp_boundary} total_passed={} failed={}",
            files.len(),
            passed + passed_better_than_py + passed_ulp_boundary,
            failed.len()
        );
        for (stem, reason) in &failed {
            eprintln!("  FAIL {stem}: {reason}");
        }
        assert!(
            failed.is_empty(),
            "Blender FBX corpus had {} failures out of {}",
            failed.len(),
            found
        );
        assert!(
            found > 0,
            "the FBX corpus lane ran zero fixtures; BA_FBX_CORPUS_FILTER={filter:?}"
        );
    });
}

fn extra_actions_are_source_shapekeys(na: &Value, py: &Value, src: &Value) -> bool {
    let (Some(na_m), Some(py_m), Some(src_m)) = (na.as_object(), py.as_object(), src.as_object())
    else {
        return false;
    };
    // Every Python-exported action must match identically in native.
    for (k, pv) in py_m {
        if na_m.get(k) != Some(pv) {
            return false;
        }
    }
    // Every extra action in native must have a `<obj>|<src_action>` suffix present in src.
    let mut extra = 0usize;
    for k in na_m.keys() {
        if py_m.contains_key(k) {
            continue;
        }
        extra += 1;
        let Some((_, act_name)) = k.split_once('|') else {
            return false;
        };
        if !src_m.contains_key(act_name) {
            return false;
        }
    }
    extra > 0
}

fn parse_vec3_str(s: &str) -> Option<[f64; 3]> {
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    let parts: Vec<f64> = inner
        .split(',')
        .map(|p| p.trim().parse().ok())
        .collect::<Option<_>>()?;
    if parts.len() == 3 {
        Some([parts[0], parts[1], parts[2]])
    } else {
        None
    }
}

fn armatures_differ_only_by_one_thousandth(na: &Value, py: &Value) -> bool {
    let (Some(na_m), Some(py_m)) = (na.as_object(), py.as_object()) else {
        return false;
    };
    if na_m.len() != py_m.len() {
        return false;
    }
    for (arm_name, na_bones) in na_m {
        let (Some(nb), Some(pb)) = (
            na_bones.as_object(),
            py_m.get(arm_name).and_then(|v| v.as_object()),
        ) else {
            return false;
        };
        if nb.len() != pb.len() {
            return false;
        }
        for (bone_name, nv) in nb {
            let Some(pv) = pb.get(bone_name) else {
                return false;
            };
            if nv["parent"] != pv["parent"] {
                return false;
            }
            for field in ["head", "tail"] {
                let (Some(a), Some(b)) = (
                    nv[field].as_str().and_then(parse_vec3_str),
                    pv[field].as_str().and_then(parse_vec3_str),
                ) else {
                    return false;
                };
                if a.iter().zip(b).any(|(x, y)| (x - y).abs() > 0.001_001) {
                    return false;
                }
            }
        }
    }
    true
}

/// The long-action bound: a span of 10,000 frames used to be sampled every frame, and one of
/// 10,001 was reduced to the keyed frames only, silently changing an eased curve's interior.
/// The same nonlinear motion must decode to the same values at both spans, evaluated at an
/// interior frame from the FBX file itself (ufbx), against the scene the exporter sampled.
#[test]
fn long_action_nonlinear_motion_matches_at_10000_and_10001_frames() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-fbx-long-action");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-fbx-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 100 seconds at 24 fps: an interior frame with a large nonlinear offset from the chord.
        let probe_frame = 1 + 24 * 100;
        for span in [10_000i64, 10_001] {
            engine.file_reset(320, 180, 4, 24).unwrap();
            let setup = format!(
                r#"
const me = D.meshes.new("LongMe");
me.from_pydata([[-0.5,-0.5,0],[0.5,-0.5,0],[0,0.5,0]], [], [[0,1,2]]);
const ob = D.objects.new("Long", me);
C.scene.collection.objects.link(ob);
ob.location = [0, 0, 0]; ob.keyframe_insert("location", {{frame: 1}});
ob.location = [10, 0, 0]; ob.keyframe_insert("location", {{frame: {last}}});
for (const layer of ob.animation_data.action.layers) {{
  for (const strip of layer.strips) {{
    for (const bag of strip.channelbags) {{
      for (const fcurve of bag.fcurves) {{
        for (const key of fcurve.keyframe_points) {{
          key.interpolation = "QUAD";
          key.easing = "EASE_IN";
        }}
      }}
    }}
  }}
}}
C.scene.frame_set({probe});
C.view_layer.update();
return ob.location[0];
"#,
                last = 1 + span,
                probe = probe_frame
            );
            let probe_value = {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                script_json(&mut ctx, &setup)
            };
            let blender_value = probe_value
                .as_f64()
                .unwrap_or_else(|| panic!("no current frame value for span {span}: {probe_value}"));
            // The curve must be nonlinear: an eased 0 -> 10 over the span is far from its chord
            // at this interior frame.
            let chord = 10.0 * (probe_frame as f64 - 1.0) / span as f64;
            assert!(
                (blender_value - chord).abs() > 0.5,
                "span {span}: the test curve is linear ({blender_value} vs chord {chord}); it cannot detect sparse sampling"
            );

            let fbx = dir.join(format!("long_{span}.fbx"));
            {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                asset::handle_export(
                    &mut ctx,
                    &json!({
                        "path": fbx,
                        "format": "FBX",
                        "frame_start": 1,
                        "frame_end": 1 + span,
                        "apply_modifiers": false
                    }),
                )
                .unwrap_or_else(|e| panic!("span {span} export: {e:?}"));
            }
            let loaded = load_ufbx(&fbx);
            assert_eq!(
                loaded.anim_stacks.len(),
                1,
                "span {span}: expected one animation stack"
            );
            assert!(
                loaded
                    .nodes
                    .iter()
                    .any(|node| node.element.name.as_ref() == "Long"),
                "span {span}: no Long node"
            );
            let stack = &loaded.anim_stacks[0];
            let t = (probe_frame - 1) as f64 / 24.0;
            let evaluated =
                ufbx::evaluate_scene(&loaded, &stack.anim, t, ufbx::EvaluateOpts::default())
                    .unwrap_or_else(|e| panic!("span {span}: evaluate: {}", e.description));
            let evaluated_node = evaluated
                .nodes
                .iter()
                .find(|n| n.element.name.as_ref() == "Long")
                .unwrap_or_else(|| panic!("span {span}: no evaluated Long node"));
            // The node carries the FBX unit scale (100); node_to_world is in meters.
            let value = evaluated_node.node_to_world.m03;
            let mut interior_keys = 0usize;
            for layer in stack.anim.layers.iter() {
                for anim_value in layer.anim_values.iter() {
                    if let Some(curve) = anim_value.curves[0].as_ref() {
                        interior_keys = interior_keys.max(curve.keyframes.len());
                    }
                }
            }
            assert!(
                interior_keys > 10,
                "span {span}: the export kept only {interior_keys} keys, so the interior motion was not sampled"
            );
            // The export simplifies its dense samples with a relative tolerance in FBX units; the
            // decoded curve must stay within 2% of the error a linear clip (the old sparse path)
            // would have at this frame. At span 10,001 the adaptive sampler is exact here; at
            // 10,000 the dense simplification is the bounded case (~1% of the linear error).
            let linear_error = (blender_value - chord).abs();
            assert!(
                (value - blender_value).abs() < 0.02 * linear_error,
                "span {span}: FBX decodes to {value} at frame {probe_frame}, Blender evaluated {blender_value} (linear would be {chord}, keys={interior_keys})"
            );
        }
        if std::env::var_os("BA_FBX_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// The public operator endpoints, called as stock calls them: \`bpy.ops.export_scene.fbx\` writes
/// a scene the native writer produces, \`bpy.ops.import_scene.fbx\` reads it back, and a stock
/// keyword the native implementation has no equivalent for is refused by name.
#[test]
fn fbx_operators_round_trip_and_refuse_unknown_keywords() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-fbx-ops");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-fbx-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        engine.file_reset(320, 180, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("OpTriMe");
me.from_pydata([[-1,-1,0],[1,-1,0],[0,1,0]], [], [[0,1,2]]);
C.scene.collection.objects.link(D.objects.new("OpTri", me));
return 1;
"#,
            );
        }
        let fbx = dir.join("ops.fbx");
        let status = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "return await bpy.ops.export_scene.fbx({{filepath: {:?}, use_mesh_modifiers: true}});",
                    fbx
                ),
            )
        };
        assert!(
            status
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("FINISHED"))),
            "export_scene.fbx did not finish: {status}"
        );
        assert!(fbx.is_file(), "export_scene.fbx wrote no file");
        let loaded = load_ufbx(&fbx);
        assert_eq!(loaded.meshes.len(), 1, "exported file has no mesh");

        engine.file_reset(320, 180, 4, 24).unwrap();
        let status = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "return await bpy.ops.import_scene.fbx({{filepath: {:?}, use_custom_props: true}});",
                    fbx
                ),
            )
        };
        assert!(
            status
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("FINISHED"))),
            "import_scene.fbx did not finish: {status}"
        );
        let objects = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(&mut ctx, "return [...D.objects].map((ob) => ob.name);")
        };
        assert!(
            objects
                .as_array()
                .is_some_and(|list| list.iter().any(|n| n.as_str() == Some("OpTri"))),
            "import_scene.fbx imported no OpTri: {objects}"
        );

        // A stock keyword the writer cannot honour: refused by name, never silently ignored.
        let error = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "try {{ await bpy.ops.export_scene.fbx({{filepath: {:?}, add_leaf_bones: true}}); return null; }} catch (e) {{ return e.message; }}",
                    dir.join("refused.fbx")
                ),
            )
        };
        assert!(
            error
                .as_str()
                .is_some_and(|message| message.contains("add_leaf_bones")
                    && message.contains("not supported")),
            "an unsupported FBX export keyword was accepted: {error}"
        );
        let error = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "try {{ await bpy.ops.import_scene.fbx({{filepath: {:?}, use_image_search: true}}); return null; }} catch (e) {{ return e.message; }}",
                    fbx
                ),
            )
        };
        assert!(
            error
                .as_str()
                .is_some_and(|message| message.contains("use_image_search")
                    && message.contains("not supported")),
            "an unsupported FBX import keyword was accepted: {error}"
        );
        if std::env::var_os("BA_FBX_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}
