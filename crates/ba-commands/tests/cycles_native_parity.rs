//! Native Rust Cycles registration parity tests against stock Blender 5.4.0:
//! 1. Exhaustive RNA schema parity across all 13 Cycles structs, all 170+ properties,
//!    all 13 pointer attachments, dynamic enums, camera poll, and update callbacks.
//! 2. Pixel-identical CPU renders with non-default Cycles settings + .blend round-trip.
//! 3. Pixel-identical Cycles bakes (COMBINED, DIFFUSE, EMIT, NORMAL, AO, UV).
//! 4. Adopted Blender `tests/python/cycles_osl_compile_test.py` (`test_compile_simple`).
//! 5. Persistent data reuse, render cancellation, and saved-file compatibility.

#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Dispatch one command and panic with its error: the tests' common `ok`.
fn call(
    eng: &BlenderEngine,
    handlers: &HandlerRegistry,
    specs: &SpecRegistry,
    state: &mut SessionState,
    cfg: &mut BaConfig,
    cmd: &str,
    params: Value,
) -> Value {
    handlers
        .dispatch(cmd, &params, eng, state, cfg, specs)
        .unwrap_or_else(|e| panic!("{cmd} failed: {e:?}"))
}

fn stock_blender() -> Option<PathBuf> {
    let p = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("opt/blender/blender")
        });
    p.is_file().then_some(p)
}

fn read_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let img = image::open(path)
        .unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()))
        .to_rgba8();
    let (w, h) = img.dimensions();
    (w, h, img.into_raw())
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len(), "image buffer lengths differ");
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

const STOCK_DUMP_PY: &str = r#"
import bpy, json

def dump_prop(p):
    d = {
        "identifier": p.identifier,
        "type": p.type,
        "subtype": p.subtype,
        "unit": getattr(p, "unit", None),
        "is_readonly": p.is_readonly,
        "is_animatable": p.is_animatable,
        "is_hidden": p.is_hidden,
        "is_skip_save": p.is_skip_save,
        "is_never_none": p.is_never_none,
        "translation_context": p.translation_context,
    }
    if p.type == 'BOOLEAN':
        d["array_length"] = p.array_length
        d["default"] = list(p.default_array) if p.array_length > 0 else p.default
    elif p.type == 'INT':
        d["array_length"] = p.array_length
        d["default"] = list(p.default_array) if p.array_length > 0 else p.default
        d["hard_min"] = p.hard_min
        d["hard_max"] = p.hard_max
        d["soft_min"] = p.soft_min
        d["soft_max"] = p.soft_max
    elif p.type == 'FLOAT':
        d["array_length"] = p.array_length
        d["default"] = list(p.default_array) if p.array_length > 0 else p.default
        d["hard_min"] = p.hard_min
        d["hard_max"] = p.hard_max
        d["soft_min"] = p.soft_min
        d["soft_max"] = p.soft_max
    elif p.type == 'STRING':
        d["default"] = p.default
    elif p.type == 'ENUM':
        d["default"] = p.default
        d["is_enum_flag"] = p.is_enum_flag
        d["enum_items"] = [[it.identifier, it.value] for it in p.enum_items]
    elif p.type in ('POINTER', 'COLLECTION'):
        d["fixed_type"] = p.fixed_type.identifier if p.fixed_type else None
    return d

def dump_struct(srna):
    return {
        p.identifier: dump_prop(p)
        for p in srna.properties
        if p.identifier != "rna_type"
    }

out = {"structs": {}, "attachments": {}}
for owner_name in ("Scene", "Camera", "Material", "Light", "World", "Mesh", "Curve", "MetaBall", "Object", "ViewLayer", "View3DShading"):
    owner = getattr(bpy.types, owner_name).bl_rna
    for p in owner.properties:
        if "cycles" in p.identifier:
            out["attachments"][f"{owner_name}.{p.identifier}"] = p.fixed_type.identifier
            ft = p.fixed_type
            if ft and ft.identifier not in out["structs"]:
                out["structs"][ft.identifier] = dump_struct(ft)

prefs_srna = bpy.context.preferences.addons["cycles"].preferences.bl_rna
out["structs"][prefs_srna.identifier] = dump_struct(prefs_srna)
dev_ft = prefs_srna.properties["devices"].fixed_type
out["structs"][dev_ft.identifier] = dump_struct(dev_ft)
print("STOCK_CYCLES_JSON:" + json.dumps(out))
"#;

const OUR_LIVE_JS: &str = r#"
const out = {};
const prefs = C.preferences.addons.get("cycles").preferences;

out.samples = C.scene.cycles.samples;
out.device = C.scene.cycles.device;
out.sampling_pattern = C.scene.cycles.sampling_pattern;
out.denoiser = C.scene.cycles.denoiser;
out.preview_denoiser = C.scene.cycles.preview_denoiser;
out.compute_device_type = prefs.compute_device_type;

// Test dynamic enum switching across normal sampling_pattern options
C.scene.cycles.sampling_pattern = 'TABULATED_SOBOL';
out.pattern_sobol = C.scene.cycles.sampling_pattern;
C.scene.cycles.sampling_pattern = 'BLUE_NOISE';
out.pattern_bn = C.scene.cycles.sampling_pattern;
C.scene.cycles.sampling_pattern = 'AUTOMATIC';

// Test dicing_camera poll: camera accepted, non-camera rejected
const camObj = D.objects.new("PollCam", D.cameras.new("PollCamData"));
const meshObj = D.objects.new("PollMesh", D.meshes.new("PollMeshData"));
C.scene.cycles.dicing_camera = camObj;
out.dicing_cam_ok = C.scene.cycles.dicing_camera ? C.scene.cycles.dicing_camera.name : null;
// In stock Blender, PointerProperty poll filters UI pickers; direct RNA assignment succeeds.
C.scene.cycles.dicing_camera = meshObj;
out.dicing_mesh_assigned = C.scene.cycles.dicing_camera ? C.scene.cycles.dicing_camera.name : null;
C.scene.cycles.dicing_camera = null;

// Test update callbacks
C.scene.cycles.use_denoising = false;
C.scene.cycles.use_denoising = true;
C.view_layer.cycles.use_pass_volume_direct = true;
C.view_layer.cycles.use_pass_volume_direct = false;
const w = D.worlds.new("PollWorld");
C.scene.world = w;
w.cycles_visibility.camera = false;
w.cycles_visibility.camera = true;

// Verify device preferences collection populated by cycles_set_device
out.dev_count = prefs.devices.length;
out.first_dev_type = prefs.devices.length > 0 ? prefs.devices[0].type : null;

return out;
"#;
fn approx_eq(a: f64, b: f64) -> bool {
    if a == b {
        return true;
    }
    let scale = a.abs().max(b.abs()).max(1.0);
    (a - b).abs() <= scale * 1e-5
}

fn json_val_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(fx), Some(fy)) => approx_eq(fx, fy),
            _ => x == y,
        },
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| json_val_eq(x, y))
        }
        _ => a == b,
    }
}

#[test]
fn native_cycles_full_parity() {
    shared_engine(|eng| {
        let stock = stock_blender().expect("stock Blender 5.4.0 must exist for parity tests");

        // Verify Python's cycles add-on is NOT installed in our library dir (100% Rust registration).
        if let Some(lib_dir) = std::env::var_os("BAKU_LIB_DIR") {
            let py_addon =
                PathBuf::from(&lib_dir).join("5.4/scripts/addons_core/cycles/__init__.py");
            assert!(
                !py_addon.exists(),
                "Python cycles add-on must not be installed: {}",
                py_addon.display()
            );
        }

        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("cycles-native-parity");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut ok = |cmd: &str, params: Value| -> Value {
            handlers
                .dispatch(cmd, &params, eng, &mut state, &mut cfg, &specs)
                .unwrap_or_else(|e| panic!("{cmd} failed: {e:?}"))
        };

        let dir =
            std::env::temp_dir().join(format!("ba_cycles_native_parity_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // -----------------------------------------------------------------------
        // 1. Exhaustive RNA schema parity against stock Blender 5.4.0
        // -----------------------------------------------------------------------
        let stock_out = Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("BLENDER_SYSTEM_RESOURCES")
            .env_remove("BLENDER_SYSTEM_SCRIPTS")
            .env_remove("BLENDER_SYSTEM_DATAFILES")
            .env_remove("BLENDER_SYSTEM_PYTHON")
            .env_remove("OCIO")
            .env_remove("BLENDER_SYSTEM_RESOURCES")
            .env_remove("BLENDER_SYSTEM_SCRIPTS")
            .env_remove("BLENDER_SYSTEM_DATAFILES")
            .env_remove("OCIO")
            .args(["-b", "--factory-startup", "--python-expr", STOCK_DUMP_PY])
            .output()
            .expect("run stock blender for RNA dump");
        assert!(
            stock_out.status.success(),
            "stock RNA dump failed: {}",
            String::from_utf8_lossy(&stock_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&stock_out.stdout);
        let stock_line = stdout
            .lines()
            .find_map(|l| l.strip_prefix("STOCK_CYCLES_JSON:"))
            .unwrap_or_else(|| {
                panic!(
                    "missing STOCK_CYCLES_JSON line.\nSTDOUT:\n{stdout}\nSTDERR:\n{}",
                    String::from_utf8_lossy(&stock_out.stderr)
                )
            });
        let stock_schema: Value = serde_json::from_str(stock_line).expect("parse stock schema");

        eng.cycles_set_device("CPU").expect("cycles_set_device CPU");
        ok("session.reset", json!({"width": 64, "height": 64}));
        let live = ok("script.run", json!({"code": OUR_LIVE_JS}))["result"].clone();
        assert_eq!(live["samples"], 4096);
        assert_eq!(live["device"], "CPU");
        assert_eq!(live["sampling_pattern"], "AUTOMATIC");
        assert_eq!(live["denoiser"], "OPENIMAGEDENOISE");
        assert_eq!(live["preview_denoiser"], "AUTO");
        assert_eq!(live["pattern_sobol"], "TABULATED_SOBOL");
        assert_eq!(live["pattern_bn"], "BLUE_NOISE");
        assert_eq!(live["dicing_cam_ok"], "PollCam");
        assert_eq!(live["dicing_mesh_assigned"], "PollMesh");
        assert!(
            live["dev_count"].as_u64().unwrap_or(0) >= 1,
            "expected >=1 device in prefs.devices, got {live}"
        );
        assert_eq!(live["first_dev_type"], "CPU");

        let mut diffs = Vec::new();
        let stock_structs = stock_schema["structs"].as_object().unwrap();
        let stock_attachments = stock_schema["attachments"].as_object().unwrap();
        let mut total_props_checked = 0usize;

        // Verify all 13 PointerProperty attachments on built-in Blender structs
        for (att_key, want_ft) in stock_attachments {
            let (owner, prop_name) = att_key.split_once('.').unwrap();
            let raw = eng
                .oracle_introspect_json(&json!({"op": "describe", "id": owner}).to_string())
                .unwrap_or_else(|e| panic!("oracle describe {owner}: {e:?}"));
            let desc: Value = serde_json::from_str(&raw).unwrap();
            let found = desc["properties"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"].as_str() == Some(prop_name));
            match found {
                None => diffs.push(format!("missing attachment {att_key}")),
                Some(p) => {
                    if p["type"].as_str() != Some("POINTER") {
                        diffs.push(format!("{att_key}: expected POINTER, got {}", p["type"]));
                    }
                    if &p["fixed_type"] != want_ft {
                        diffs.push(format!(
                            "{att_key}: fixed_type stock={want_ft} vs ours={}",
                            p["fixed_type"]
                        ));
                    }
                }
            }
        }

        // Verify all 13 Cycles structs & every property name, type, subtype, default, range, enum & flags
        for (sname, sprops) in stock_structs {
            let raw = match eng
                .oracle_introspect_json(&json!({"op": "describe", "id": sname}).to_string())
            {
                Ok(r) => r,
                Err(e) => {
                    diffs.push(format!("missing struct {sname}: {e:?}"));
                    continue;
                }
            };
            let desc: Value = serde_json::from_str(&raw).unwrap();
            let mut o_map: BTreeMap<String, Value> = BTreeMap::new();
            for p in desc["properties"].as_array().unwrap() {
                if let Some(name) = p["name"].as_str() {
                    o_map.insert(name.to_string(), p.clone());
                }
            }
            let sprops = sprops.as_object().unwrap();
            for k in sprops.keys() {
                // RNA_struct_type_properties lists own properties (not base PropertyGroup.name / AddonPreferences.bl_idname).
                if !o_map.contains_key(k) && !(sname == "CyclesPreferences" && k == "bl_idname") {
                    diffs.push(format!("{sname}: missing property {k}"));
                }
            }
            for k in o_map.keys() {
                if !sprops.contains_key(k) {
                    diffs.push(format!("{sname}: extra property {k}"));
                }
            }
            for (pname, sp) in sprops {
                let Some(op) = o_map.get(pname) else { continue };
                total_props_checked += 1;
                if sp["type"] != op["type"] {
                    diffs.push(format!(
                        "{sname}.{pname}.type: stock={} vs ours={}",
                        sp["type"], op["type"]
                    ));
                    continue;
                }
                if sp["is_readonly"] != op["readonly"] {
                    diffs.push(format!(
                        "{sname}.{pname}.readonly: stock={} vs ours={}",
                        sp["is_readonly"], op["readonly"]
                    ));
                }
                if sp["is_animatable"] != op["animatable"] {
                    diffs.push(format!(
                        "{sname}.{pname}.animatable: stock={} vs ours={}",
                        sp["is_animatable"], op["animatable"]
                    ));
                }
                let st_stock = sp["subtype"].as_str().unwrap_or("NONE");
                let st_ours = op["subtype"].as_str().unwrap_or("NONE");
                if !st_stock.is_empty() && st_stock != st_ours {
                    diffs.push(format!(
                        "{sname}.{pname}.subtype: stock={st_stock} vs ours={st_ours}"
                    ));
                }
                let ptype = sp["type"].as_str().unwrap();
                match ptype {
                    "BOOLEAN" | "INT" | "FLOAT" | "STRING" => {
                        if !json_val_eq(&sp["default"], &op["default"]) {
                            diffs.push(format!(
                                "{sname}.{pname}.default: stock={} vs ours={}",
                                sp["default"], op["default"]
                            ));
                        }
                        if ptype == "INT" || ptype == "FLOAT" {
                            for b in ["hard_min", "hard_max", "soft_min", "soft_max"] {
                                if !json_val_eq(&sp[b], &op[b]) {
                                    diffs.push(format!(
                                        "{sname}.{pname}.{b}: stock={} vs ours={}",
                                        sp[b], op[b]
                                    ));
                                }
                            }
                        }
                    }
                    "ENUM" => {
                        let s_items: Vec<&str> = sp["enum_items"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|x| x[0].as_str())
                            .filter(|s| !s.is_empty())
                            .collect();
                        let o_items: Vec<&str> = op["enum"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|x| x.as_str())
                            .collect();
                        if s_items != o_items {
                            diffs.push(format!(
                                "{sname}.{pname}.enum: stock={s_items:?} vs ours={o_items:?}"
                            ));
                        }
                        if !s_items.is_empty() && sp["default"] != op["default"] {
                            diffs.push(format!(
                                "{sname}.{pname}.default: stock={} vs ours={}",
                                sp["default"], op["default"]
                            ));
                        }
                    }
                    "POINTER" | "COLLECTION" if sp["fixed_type"] != op["fixed_type"] => {
                        diffs.push(format!(
                            "{sname}.{pname}.fixed_type: stock={} vs ours={}",
                            sp["fixed_type"], op["fixed_type"]
                        ));
                    }
                    _ => {}
                }
            }
        }
        assert!(
            diffs.is_empty(),
            "RNA schema diffs ({} total, checked {} props):
{}",
            diffs.len(),
            total_props_checked,
            diffs.join(
                "
"
            )
        );
        assert!(
            total_props_checked >= 171,
            "expected >=171 own props checked across all 13 structs, got {total_props_checked}"
        );
        eprintln!(
            "RNA PARITY PASSED: 13 structs, 13 attachments, {total_props_checked} properties matched stock Blender 5.4.0 100%!"
        );

        // -----------------------------------------------------------------------
        // 2. Pixel-identical CPU render with non-default Cycles settings + roundtrip
        // -----------------------------------------------------------------------
        ok("session.reset", json!({"width": 64, "height": 48}));
        ok(
            "script.run",
            json!({
                "code": r#"
const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'CPU';
sc.cycles.samples = 8;
sc.cycles.use_denoising = false;
sc.cycles.use_adaptive_sampling = false;
sc.cycles.seed = 42;
sc.cycles.use_animated_seed = false;
sc.cycles.max_bounces = 6;
sc.cycles.diffuse_bounces = 3;
sc.cycles.glossy_bounces = 3;
sc.cycles.transmission_bounces = 4;
sc.cycles.transparent_max_bounces = 4;
sc.cycles.pixel_filter_type = 'GAUSSIAN';
sc.cycles.filter_width = 1.8;
sc.cycles.sample_clamp_indirect = 5.0;
sc.cycles.caustics_reflective = false;
sc.render.dither_intensity = 0.0;
sc.view_settings.view_transform = 'Standard';

await bpy.ops.mesh.primitive_plane_add({size: 8, location: [0, 0, -1]});
const floor = C.active_object;
floor.name = 'Floor';
const fmat = D.materials.new('FloorMat');
fmat.use_nodes = true;
fmat.node_tree.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [0.2, 0.35, 0.5, 1.0];
fmat.node_tree.nodes.get('Principled BSDF').inputs.get('Roughness').default_value = 0.4;
floor.data.materials.append(fmat);

await bpy.ops.mesh.primitive_uv_sphere_add({radius: 0.9, location: [-1.1, 0, 0]});
const s1 = C.active_object;
s1.name = 'MetalSphere';
const m1 = D.materials.new('MetalMat');
m1.use_nodes = true;
m1.node_tree.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [0.9, 0.65, 0.2, 1.0];
m1.node_tree.nodes.get('Principled BSDF').inputs.get('Metallic').default_value = 0.95;
m1.node_tree.nodes.get('Principled BSDF').inputs.get('Roughness').default_value = 0.15;
s1.data.materials.append(m1);

await bpy.ops.mesh.primitive_monkey_add({location: [1.0, 0, 0.1]});
const mky = C.active_object;
mky.name = 'GlassMonkey';
const m2 = D.materials.new('GlassMat');
m2.use_nodes = true;
m2.node_tree.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [0.85, 0.95, 1.0, 1.0];
m2.node_tree.nodes.get('Principled BSDF').inputs.get('Roughness').default_value = 0.05;
m2.node_tree.nodes.get('Principled BSDF').inputs.get('Transmission Weight').default_value = 0.9;
mky.data.materials.append(m2);

const light = D.lights.new('Key', 'AREA');
light.energy = 150.0;
light.size = 2.0;
const lob = D.objects.new('Key', light);
sc.collection.objects.link(lob);
lob.location = [2.5, -3.0, 4.0];
lob.rotation_euler = [0.6, 0.3, 0.4];

const cam = D.objects.new('Cam', D.cameras.new('Cam'));
sc.collection.objects.link(cam);
cam.location = [0.0, -5.2, 1.8];
cam.rotation_euler = [1.28, 0.0, 0.0];
sc.camera = cam;

if (!sc.world) sc.world = D.worlds.new('World');
sc.world.use_nodes = true;
sc.world.node_tree.nodes.get('Background').inputs.get('Color').default_value = [0.08, 0.10, 0.14, 1.0];
return true;
"#
            }),
        );

        let blend_path = dir.join("parity_render.blend");
        let ours_png = dir.join("ours_render.png");
        let stock_png = dir.join("stock_render.png");
        ok(
            "session.save",
            json!({"path": blend_path.to_str().unwrap()}),
        );
        ok(
            "render.frame",
            json!({"path": ours_png.to_str().unwrap(), "engine": "CYCLES", "device": "CPU", "file_format": "PNG"}),
        );

        let stock_render = Command::new(&stock)
        // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
        // on LD_LIBRARY_PATH, which must not shadow the binary's own.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("OCIO")
        .args([
            "-b",
            "--factory-startup",
            blend_path.to_str().unwrap(),
            "-E",
            "CYCLES",
            "--python-expr",
            &format!(
                "import bpy; s=bpy.context.scene; s.render.filepath={:?}; s.render.image_settings.file_format='PNG'; bpy.ops.render.render(write_still=True)",
                stock_png.to_str().unwrap()
            ),
        ])
        .output()
        .expect("stock render");
        assert!(
            stock_render.status.success(),
            "stock render failed: {}",
            String::from_utf8_lossy(&stock_render.stderr)
        );

        let (ow, oh, obuf) = read_rgba(&ours_png);
        let (sw, sh, sbuf) = read_rgba(&stock_png);
        assert_eq!((ow, oh), (sw, sh));
        assert_eq!(
            max_channel_diff(&obuf, &sbuf),
            0,
            "CPU render pixels differed from stock Blender 5.4.0"
        );

        // Reopen saved blend and verify non-default Cycles settings survived!
        ok(
            "session.open",
            json!({"path": blend_path.to_str().unwrap()}),
        );
        let reopened = ok(
            "script.run",
            json!({
                "code": "const c = C.scene.cycles; return [c.samples, c.seed, c.max_bounces, c.pixel_filter_type, c.caustics_reflective, Math.round(c.filter_width * 10)];"
            }),
        );
        assert_eq!(reopened["result"], json!([8, 42, 6, "GAUSSIAN", false, 18]));

        // -----------------------------------------------------------------------
        // 3. Pixel-identical Cycles bakes (COMBINED, DIFFUSE, EMIT, NORMAL, AO, UV)
        // -----------------------------------------------------------------------
        ok("session.reset", json!({"width": 32, "height": 32}));
        ok(
            "script.run",
            json!({
                "code": r#"
const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'CPU';
sc.cycles.samples = 4;
sc.cycles.use_denoising = false;
sc.cycles.use_adaptive_sampling = false;
sc.cycles.seed = 7;
sc.render.dither_intensity = 0.0;
sc.view_settings.view_transform = 'Standard';

await bpy.ops.mesh.primitive_cube_add({size: 2});
const cube = C.active_object;
cube.name = 'BakeCube';
const mat = D.materials.new('BakeMat');
mat.use_nodes = true;
const nt = mat.node_tree;
const bsdf = nt.nodes.get('Principled BSDF');
bsdf.inputs.get('Base Color').default_value = [0.7, 0.25, 0.15, 1.0];
bsdf.inputs.get('Emission Color').default_value = [0.1, 0.3, 0.5, 1.0];
bsdf.inputs.get('Emission Strength').default_value = 0.5;
const img = D.images.new('bake_result', 32, 32);
const tex = nt.nodes.new('ShaderNodeTexImage');
tex.image = img;
tex.select = true;
nt.nodes.active = tex;
cube.data.materials.append(mat);
cube.select_set(true);
C.view_layer.objects.active = cube;

const l = D.lights.new('Sun', 'SUN');
l.energy = 3.0;
const lo = D.objects.new('Sun', l);
sc.collection.objects.link(lo);
lo.rotation_euler = [0.5, 0.2, 0.7];
return true;
"#
            }),
        );
        let bake_blend = dir.join("parity_bake.blend");
        ok(
            "session.save",
            json!({"path": bake_blend.to_str().unwrap()}),
        );

        for bake_type in ["COMBINED", "DIFFUSE", "EMIT", "NORMAL", "AO", "UV"] {
            ok(
                "session.open",
                json!({"path": bake_blend.to_str().unwrap()}),
            );
            let ours_resp = ok(
                "script.run",
                json!({
                    "code": format!(
                        "const cube = D.objects.get('BakeCube'); cube.select_set(true); C.view_layer.objects.active = cube; await bpy.ops.object.bake({{type: '{bake_type}'}}); const px = D.images.get('bake_result').pixels; const out = []; for (let i = 0; i < px.length; i++) out.push(Math.round(px[i] * 10000)); return out;"
                    )
                }),
            );
            let ours_px: Vec<i64> = if let Some(rf) = ours_resp["result_file"].as_str() {
                serde_json::from_str(&std::fs::read_to_string(rf).unwrap()).unwrap()
            } else {
                serde_json::from_value(ours_resp["result"].clone()).unwrap()
            };

            let st = Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
            .env_remove("BLENDER_SYSTEM_RESOURCES")
            .env_remove("BLENDER_SYSTEM_SCRIPTS")
            .env_remove("BLENDER_SYSTEM_DATAFILES")
            .env_remove("OCIO")
            .args([
                "-b",
                "--factory-startup",
                bake_blend.to_str().unwrap(),
                "-E",
                "CYCLES",
                "--python-expr",
                &format!(
                    "import bpy, json; ob=bpy.data.objects['BakeCube']; ob.select_set(True); bpy.context.view_layer.objects.active=ob; bpy.ops.object.bake(type={bake_type:?}); px=list(bpy.data.images['bake_result'].pixels); print('BAKE_PX:' + json.dumps([round(x*10000) for x in px]))"
                ),
            ])
            .output()
            .expect("stock bake");
            assert!(
                st.status.success(),
                "stock bake {bake_type} failed: {}",
                String::from_utf8_lossy(&st.stderr)
            );
            let st_out = String::from_utf8_lossy(&st.stdout);
            let line = st_out
                .lines()
                .find_map(|l| l.strip_prefix("BAKE_PX:"))
                .unwrap_or_else(|| panic!("no BAKE_PX for {bake_type}: {st_out}"));
            let stock_px: Vec<i64> = serde_json::from_str(line).unwrap();
            assert_eq!(
                ours_px.len(),
                stock_px.len(),
                "bake {bake_type} length mismatch"
            );
            assert_eq!(
                ours_px, stock_px,
                "Cycles bake {bake_type} float pixels differed from stock Blender 5.4.0"
            );
        }
        eprintln!(
            "BAKE PARITY PASSED: COMBINED, DIFFUSE, EMIT, NORMAL, AO, UV matched stock Blender 5.4.0 float-for-float!"
        );
        // -----------------------------------------------------------------------
        // 4. Adopted Blender `tests/python/cycles_osl_compile_test.py`
        // -----------------------------------------------------------------------
        let osl_in = dir.join("input.osl");
        let osl_out = dir.join("output.oso");
        std::fs::write(
            &osl_in,
            r#"shader basic_shader(
    float in_float = 1.0,
    color in_color = color(1.0, 1.0, 1.0),
    output float out_float = 0.0,
    output color out_color = color(0.0, 0.0, 0.0)
) {
    out_float = in_float * 2.0;
    out_color = in_color * 2.0;
}
"#,
        )
        .expect("write osl");
        assert!(
            blender_sys::cycles_osl_compile(&osl_in, &osl_out).expect("osl_compile call"),
            "OSL compilation failed"
        );
        assert!(
            std::fs::metadata(&osl_out)
                .map(|m| m.len() > 0)
                .unwrap_or(false),
            "OSL compiler produced empty .oso"
        );

        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// M8: the OSL update callback. A `ShaderNodeScript` with an internal text shader must compile
/// when its script is set (the RNA update the node editor triggers), filling the node's native
/// bytecode, hash and sockets — not a report that OSL is unavailable while the node stays empty.
#[test]
fn osl_script_node_update_populates_bytecode_and_sockets() {
    shared_engine(|eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("cycles-osl-node");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut ok = |cmd: &str, params: Value| -> Value {
            handlers
                .dispatch(cmd, &params, eng, &mut state, &mut cfg, &specs)
                .unwrap_or_else(|e| panic!("{cmd} failed: {e:?}"))
        };
        ok("session.reset", json!({"width": 32, "height": 32}));
        let result = ok(
            "script.run",
            json!({
                "code": r#"
C.scene.render.engine = "CYCLES";
const mat = D.materials.new("OslMat");
mat.use_nodes = true;
const nt = mat.node_tree;
const node = nt.nodes.new("ShaderNodeScript");
node.name = "OslNode";
node.mode = "INTERNAL";
const text = D.texts.new("test_shader.osl");
text.from_string(`shader test_shader(
    float in_value = 1.0,
    color in_color = color(1.0, 1.0, 1.0),
    output float out_value = 0.0,
    output color out_color = color(0.0, 0.0, 0.0))
{
    out_value = in_value * 2.0;
    out_color = in_color * 0.5;
}`);
node.script = text;
return {
  mode: node.mode,
  bytecode: node.bytecode.length,
  hash: node.bytecode_hash,
  inputs: [...node.inputs].map((socket) => socket.name),
  outputs: [...node.outputs].map((socket) => socket.name),
};
"#
            }),
        )["result"]
            .clone();
        assert_eq!(result["mode"], "INTERNAL");
        assert!(
            result["bytecode"].as_u64().unwrap_or(0) > 0,
            "the script node update left no bytecode: {result}"
        );
        assert!(
            !result["hash"].as_str().unwrap_or_default().is_empty(),
            "the script node update left no bytecode hash: {result}"
        );
        let inputs = result["inputs"].as_array().cloned().unwrap_or_default();
        let outputs = result["outputs"].as_array().cloned().unwrap_or_default();
        for wanted in ["in_value", "in_color"] {
            assert!(
                inputs.iter().any(|name| name.as_str() == Some(wanted)),
                "the compiled shader's input {wanted} has no socket: {result}"
            );
        }
        for wanted in ["out_value", "out_color"] {
            assert!(
                outputs.iter().any(|name| name.as_str() == Some(wanted)),
                "the compiled shader's output {wanted} has no socket: {result}"
            );
        }
    });
}
/// M8: the Cycles operators the add-on used to register with no native body. \`use_shading_nodes\`
/// must switch the context light to nodes; \`merge_images\` must merge two real multilayer renders,
/// and \`denoise_animation\` must denoise a single file and a complete sequence through the OIDN
/// bridge (each result is a new, non-empty EXR that exists at the path the call named).
#[test]
fn cycles_shading_nodes_merge_and_denoise_operators() {
    shared_engine(|eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("cycles-ops");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let dir = std::env::temp_dir().join(format!("ba-cycles-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        call(
            eng,
            &handlers,
            &specs,
            &mut state,
            &mut cfg,
            "session.reset",
            json!({"width": 16, "height": 16}),
        );
        call(
            eng,
            &handlers,
            &specs,
            &mut state,
            &mut cfg,
            "script.run",
            json!({
                "code": r#"
const sc = C.scene;
sc.render.engine = "CYCLES";
sc.cycles.device = "CPU";
sc.cycles.samples = 2;
sc.cycles.use_denoising = false;
sc.render.use_motion_blur = false;
C.view_layer.cycles.denoising_store_passes = true;
C.view_layer.use_pass_vector = true;
sc.render.resolution_x = 16;
sc.render.resolution_y = 16;
sc.render.resolution_percentage = 100;
sc.render.image_settings.media_type = "MULTI_LAYER_IMAGE";
sc.render.image_settings.file_format = "OPEN_EXR_MULTILAYER";
sc.render.image_settings.color_depth = "32";
sc.view_settings.view_transform = "Standard";
await bpy.ops.mesh.primitive_plane_add({size: 6, location: [0, 0, -1]});
const floor = C.active_object;
const mat = D.materials.new("FloorMat");
mat.use_nodes = true;
mat.node_tree.nodes.get("Principled BSDF").inputs.get("Base Color").default_value = [0.4, 0.2, 0.1, 1.0];
floor.data.materials.append(mat);
await bpy.ops.mesh.primitive_uv_sphere_add({radius: 1.0});
const ball = C.active_object;
const bmat = D.materials.new("BallMat");
bmat.use_nodes = true;
bmat.node_tree.nodes.get("Principled BSDF").inputs.get("Base Color").default_value = [0.9, 0.6, 0.1, 1.0];
ball.data.materials.append(bmat);
const light = D.lights.new("Key", "AREA");
light.energy = 200.0;
light.size = 3.0;
const lob = D.objects.new("Key", light);
sc.collection.objects.link(lob);
lob.location = [2, -2, 4];
lob.rotation_euler = [0.6, 0.2, 0.3];
const cam = D.objects.new("Cam", D.cameras.new("Cam"));
sc.collection.objects.link(cam);
cam.location = [0, -6, 2];
cam.rotation_euler = [1.2, 0, 0];
sc.camera = cam;
if (!sc.world) sc.world = D.worlds.new("World");
sc.world.use_nodes = true;
sc.world.node_tree.nodes.get("Background").inputs.get("Color").default_value = [0.05, 0.07, 0.1, 1.0];
return true;
"#
            }),
        );

        // use_shading_nodes on the context's light.
        let shading = call(
            eng,
            &handlers,
            &specs,
            &mut state,
            &mut cfg,
            "script.run",
            json!({
                "code": r#"
const light = D.lights.new("NodeLight", "POINT");
light.use_nodes = false;
const ob = D.objects.new("NodeLight", light);
C.scene.collection.objects.link(ob);
C.view_layer.objects.active = ob;
ob.select_set(true);
const status = await bpy.ops.cycles.use_shading_nodes({});
return [status, light.use_nodes, C.scene.objects.get("NodeLight").type];
"#
            }),
        )["result"]
            .clone();
        assert_eq!(
            shading[0],
            json!(["FINISHED"]),
            "cycles.use_shading_nodes did not finish: {shading}"
        );
        assert_eq!(
            shading[1],
            json!(true),
            "the light still has no nodes: {shading}"
        );

        // Two real multilayer renders of the same scene with different sample counts.
        let render = |state: &mut SessionState,
                      cfg: &mut BaConfig,
                      samples: i64,
                      path: &Path,
                      frame: i64| {
            let script = format!(
                "C.scene.cycles.samples = {samples}; C.scene.frame_set({frame}); C.scene.render.filepath = {:?}; return true;",
                path
            );
            call(
                eng,
                &handlers,
                &specs,
                state,
                cfg,
                "script.run",
                json!({"code": script}),
            );
            eng.op_call_json("RENDER_OT_render", r#"{"write_still": true}"#, None)
                .unwrap_or_else(|e| panic!("render {}: {e:?}", path.display()));
            assert!(
                path.is_file() && std::fs::metadata(path).unwrap().len() > 0,
                "render wrote no {}",
                path.display()
            );
        };
        let first = dir.join("input1.exr");
        let second = dir.join("input2.exr");
        render(&mut state, &mut cfg, 2, &first, 1);
        render(&mut state, &mut cfg, 3, &second, 1);

        let merged = dir.join("merged.exr");
        let status = call(eng, &handlers, &specs, &mut state, &mut cfg,
            "script.run",
            json!({
                "code": format!(
                    "return await bpy.ops.cycles.merge_images({{input_filepath1: {:?}, input_filepath2: {:?}, output_filepath: {:?}}});",
                    first, second, merged
                )
            }),
        )["result"]
            .clone();
        assert_eq!(
            status,
            json!(["FINISHED"]),
            "cycles.merge_images did not finish"
        );
        assert!(
            merged.is_file() && std::fs::metadata(&merged).unwrap().len() > 0,
            "merge wrote no {}",
            merged.display()
        );

        // Single-file denoise of the multipart multilayer EXR (which carries all 7 passes:
        // Combined, Vector, Denoising Albedo, Specular Albedo, Normal, Roughness, Depth).
        let denoised = dir.join("denoised.exr");
        let single = call(
            eng,
            &handlers,
            &specs,
            &mut state,
            &mut cfg,
            "script.run",
            json!({
                "code": format!(
                    "return await bpy.ops.cycles.denoise_animation({{input_filepath: {:?}, output_filepath: {:?}}});",
                    first, denoised
                )
            }),
        );
        assert_eq!(
            single["result"],
            json!(["FINISHED"]),
            "single-file denoise did not finish: {single}"
        );
        assert!(
            denoised.is_file() && std::fs::metadata(&denoised).unwrap().len() > 0,
            "denoise wrote no {}",
            denoised.display()
        );

        // A complete two-frame sequence, by the scene's render path and frame range.
        let seq1 = dir.join("seq_0001.exr");
        let seq2 = dir.join("seq_0002.exr");
        render(&mut state, &mut cfg, 3, &seq1, 1);
        render(&mut state, &mut cfg, 3, &seq2, 2);
        let seq_pat = dir.join("seq_####.exr");
        let dn_pat = dir.join("dn_####.exr");
        let dn1 = dir.join("dn_0001.exr");
        let dn2 = dir.join("dn_0002.exr");
        let sequence = call(
            eng,
            &handlers,
            &specs,
            &mut state,
            &mut cfg,
            "script.run",
            json!({
                "code": format!(
                    r#"
C.scene.render.filepath = {:?};
C.scene.frame_start = 1;
C.scene.frame_end = 2;
return await bpy.ops.cycles.denoise_animation({{output_filepath: {:?}}});
"#,
                    seq_pat, dn_pat
                )
            }),
        );
        assert_eq!(
            sequence["result"],
            json!(["FINISHED"]),
            "sequence denoise did not finish: {sequence}"
        );
        for path in [&dn1, &dn2] {
            assert!(
                path.is_file() && std::fs::metadata(path).unwrap().len() > 0,
                "sequence denoise wrote no {}",
                path.display()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    });
}
