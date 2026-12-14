//! Batch 3 of crates/ba-bl-ops against stock Blender 5.3 as a live differential oracle.
//!
//! Each case builds the same scene on both sides, calls the operator, and dumps the result:
//! every object's transform, flags, material slots, modifiers (fluid flow/domain settings,
//! explode settings, geometry-nodes inputs), constraints, rigid bodies and rigid body
//! constraints, particle systems and their settings and targets, mesh and curves data,
//! grease pencil layers and their masks, actions and F-curves, every material's node tree
//! (nodes, sockets, values, links) and every node group's interface and tree. The two dumps
//! must match to 1e-5, so the operator's whole effect is compared, not a hand-picked summary.
//!
//! Stock runs ~/opt/blender/blender -b --factory-startup (BA_STOCK_BLENDER overrides), built from
//! the same 5.3.0 sources the ports were read from. GPU-free, on the shared engine.
//!
//! Two of these operators can only fail in a background session, exactly as stock does:
//! constraint.* reads context.constraint, which a background (and script.run's) context has no
//! member for, so stock's own poll() is False and bpy.ops raises; rigidbody.bake_to_keyframes
//! reaches bpy.ops.anim.keyframe_insert_by_name, whose stock poll requires a UI area. Those cases
//! compare the error both sides raise and the state the attempt left behind.
//!
//! object.quick_explode's two-object BLEND style is the one branch a session cannot reproduce:
//! its particle targets are added by bpy.ops.particle.new_target, which needs the context member
//! particle_system that only a temp_override (stock) or a UI provides. That branch is pinned on
//! its own in explode_blend_needs_a_particle_system_context.
#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Stock Blender: BA_STOCK_BLENDER, default ~/opt/blender/blender.
fn stock_blender() -> PathBuf {
    let stock = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("opt/blender/blender")
        });
    assert!(
        stock.is_file(),
        "stock Blender not found at {} (set BA_STOCK_BLENDER)",
        stock.display()
    );
    stock
}

/// The dump both sides produce. Kept parallel in the two languages.
const PREAMBLE_PY: &str = r#"
import bpy, json

RESULT = {"error": None}

FLOW_FIELDS = ["flow_type", "flow_behavior", "surface_distance", "density", "temperature",
               "fuel_amount", "volume_density", "use_absolute", "use_initial_velocity",
               "velocity_factor", "velocity_normal", "velocity_random", "velocity_coord",
               "use_plane_init", "particle_size", "use_particle_size", "use_inflow", "subframes",
               "use_texture", "texture_map_type", "uv_layer", "texture_size", "texture_offset"]
DOMAIN_FIELDS = ["domain_type", "cfl_condition", "use_noise", "cache_data_format",
                 "cache_mesh_format", "color_ramp_field", "use_slice", "slice_axis", "slice_depth",
                 "display_thickness", "use_collision_border_front", "use_collision_border_back",
                 "use_collision_border_left", "use_collision_border_right",
                 "use_collision_border_top", "use_collision_border_bottom", "resolution_max",
                 "use_adaptive_domain", "adapt_threshold", "simulation_method", "flip_ratio",
                 "use_flip_particles", "particle_number", "mesh_generator", "time_scale",
                 "use_adaptive_timesteps", "vorticity", "alpha", "beta", "dissolve_speed",
                 "noise_strength", "openvdb_data_depth", "openvdb_cache_compress_type"]
PSYS_FIELDS = ["count", "frame_start", "frame_end", "lifetime", "normal_factor", "factor_random",
               "angular_velocity_factor", "render_type", "physics_type", "rotation_mode",
               "use_emit_random", "emit_from", "distribution", "use_rotations",
               "rotation_factor_random", "size", "mass", "use_dead", "use_unborn", "timestep",
               "use_hair_bspline", "child_type", "child_percent"]
NODE_INPUT_IDS = ["Input_3", "Input_12", "Input_15", "Input_17", "Input_20", "Input_24"]
RIGIDBODY_FIELDS = ["type", "kinematic", "mass", "collision_shape", "use_margin",
                    "collision_margin", "friction", "restitution", "use_deactivation",
                    "use_start_deactivated", "deactivate_linear_velocity",
                    "deactivate_angular_velocity", "linear_damping", "angular_damping",
                    "collision_collections", "mesh_source", "use_deform", "enabled"]

def box(name, size, loc=(0.0, 0.0, 0.0), rot=(0.0, 0.0, 0.0), scale=(1.0, 1.0, 1.0)):
    sx, sy, sz = size
    verts = [(-sx, -sy, -sz), (sx, -sy, -sz), (sx, sy, -sz), (-sx, sy, -sz),
             (-sx, -sy, sz), (sx, -sy, sz), (sx, sy, sz), (-sx, sy, sz)]
    faces = [(0, 3, 2, 1), (4, 5, 6, 7), (0, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)]
    me = bpy.data.meshes.new(name)
    me.from_pydata(verts, [], faces)
    me.update()
    ob = bpy.data.objects.new(name, me)
    bpy.context.scene.collection.objects.link(ob)
    ob.location = loc
    ob.rotation_euler = rot
    ob.scale = scale
    return ob

def uv_box(name, size, loc=(0.0, 0.0, 0.0)):
    ob = box(name, size, loc)
    ob.data.uv_layers.new(name="UVMap")
    return ob

def select(names, active=None):
    for ob in bpy.context.scene.objects:
        ob.select_set(ob.name in names)
    bpy.context.view_layer.objects.active = bpy.data.objects[active] if active else None

def _plain(value):
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, bpy.types.ID):
        return value.name
    try:
        return [float(x) for x in value]
    except TypeError:
        return str(value)

def _id_props(item):
    out = {}
    for key in item.keys():
        out[key] = _plain(item[key])
    return {k: out[k] for k in sorted(out)}

def _mod(m):
    out = {"name": m.name, "type": m.type,
           "show_viewport": bool(m.show_viewport), "show_render": bool(m.show_render)}
    if m.type == "FLUID":
        out["fluid_type"] = _plain(getattr(m, "fluid_type", None))
        flow = m.flow_settings
        out["flow"] = None if flow is None else {k: _plain(getattr(flow, k, None)) for k in FLOW_FIELDS}
        dom = m.domain_settings
        out["domain"] = None if dom is None else {k: _plain(getattr(dom, k, None)) for k in DOMAIN_FIELDS}
    elif m.type == "EXPLODE":
        for key in ("use_edge_cut", "show_dead", "show_unborn", "show_alive", "particle_uv"):
            out[key] = _plain(getattr(m, key))
    elif m.type == "NODES":
        out["show_group_selector"] = bool(getattr(m, "show_group_selector", False))
    elif m.type == "PARTICLE_SYSTEM":
        out["particle_system"] = m.particle_system.name if m.particle_system else None
    return out

def _node_inputs(m):
    if m.type != "NODES" or m.node_group is None:
        return None
    props = m.properties
    if props is None:
        return {}
    inputs = {}
    for name in NODE_INPUT_IDS:
        try:
            inputs[name] = _plain(getattr(props.inputs, name).value)
        except Exception:
            inputs[name] = None
    try:
        value = props.inputs.Input_22.value
        inputs["Input_22"] = value.name if value is not None else None
    except Exception:
        inputs["Input_22"] = None
    return inputs

def _b3_snap(step):
    """What the operator just wired, read while its handles are fresh: a modifier's node group
    pointer is only readable until another library is linked in the same session."""
    if RESULT.get("extra") is None:
        RESULT["extra"] = {}
    o = bpy.context.active_object
    if o is None:
        RESULT["extra"][step] = None
        return
    modifiers = []
    for m in o.modifiers:
        modifiers.append({"name": m.name, "type": m.type,
                          "node_group": m.node_group.name if (m.type == "NODES" and m.node_group) else None,
                          "inputs": _node_inputs(m)})
    RESULT["extra"][step] = {"name": o.name, "type": o.type, "modifiers": modifiers}

def _psys(ps):
    settings = ps.settings
    targets = []
    for target in ps.targets:
        targets.append({"object": target.object.name if target.object else None})
    return {"name": ps.name, "seed": int(ps.seed),
            "settings": {k: _plain(getattr(settings, k, None)) for k in PSYS_FIELDS},
            "targets": targets}

def _constraint(c):
    out = {"name": c.name, "type": c.type, "influence": float(c.influence), "mute": bool(c.mute),
           "owner_space": c.owner_space, "target_space": c.target_space,
           "target": c.target.name if getattr(c, "target", None) else None,
           "subtarget": getattr(c, "subtarget", ""),
           "head_tail": float(getattr(c, "head_tail", 0.0))}
    if hasattr(c, "targets"):
        out["targets"] = [{"target": t.target.name if t.target else None,
                           "subtarget": t.subtarget, "weight": float(t.weight)}
                          for t in c.targets]
    else:
        out["targets"] = None
    return out

def _rigid_body(rb):
    if rb is None:
        return None
    out = {}
    for key in RIGIDBODY_FIELDS:
        value = getattr(rb, key)
        out[key] = [bool(x) for x in value] if key == "collision_collections" else _plain(value)
    return out

def _rigid_body_constraint(rbc):
    if rbc is None:
        return None
    return {"type": rbc.type, "enabled": bool(rbc.enabled),
            "object1": rbc.object1.name if rbc.object1 else None,
            "object2": rbc.object2.name if rbc.object2 else None,
            "use_breaking": bool(rbc.use_breaking),
            "breaking_threshold": float(rbc.breaking_threshold),
            "use_override_solver_iterations": bool(rbc.use_override_solver_iterations),
            "solver_iterations": int(rbc.solver_iterations)}

def _mesh(me):
    if me is None:
        return None
    uvs = []
    active = me.uv_layers.active
    if active is not None:
        for loop in active.data:
            uvs.extend([float(loop.uv[0]), float(loop.uv[1])])
    return {"name": me.name,
            "verts": len(me.vertices), "edges": len(me.edges), "polys": len(me.polygons),
            "loops": len(me.loops),
            "uv_layers": [layer.name for layer in me.uv_layers],
            "coords": [float(c) for v in me.vertices for c in v.co],
            "uvs": uvs,
            "smooth": [1 if p.use_smooth else 0 for p in me.polygons],
            "materials": [m.name if m else None for m in me.materials]}

def _curves(data):
    if data is None:
        return None
    coords = []
    for point in data.points:
        coords.extend([float(c) for c in point.position])
    return {"name": data.name, "curves": len(data.curves), "points": len(data.points),
            "coords": coords,
            "attributes": sorted(attribute.name for attribute in data.attributes),
            "materials": [m.name if m else None for m in data.materials]}

def _grease_pencil(data):
    if data is None:
        return None
    layers = []
    for layer in data.layers:
        layers.append({"name": layer.name, "opacity": float(layer.opacity),
                       "hide": bool(layer.hide), "lock": bool(layer.lock),
                       "use_masks": bool(layer.use_masks),
                       "masks": sorted(mask.name for mask in layer.mask_layers),
                       "next": layer.next_node.name if layer.next_node else None,
                       "prev": layer.prev_node.name if layer.prev_node else None})
    return {"name": data.name, "is_editable": bool(data.is_editable),
            "active": data.layers.active.name if data.layers.active else None,
            "layers": layers}

def _action(o):
    adt = o.animation_data
    if adt is None or adt.action is None:
        return None
    channelbag = None
    slot = adt.action_slot
    if slot is not None:
        for layer in adt.action.layers:
            for strip in layer.strips:
                channelbag = strip.channelbag(slot)
                if channelbag:
                    break
            if channelbag:
                break
    fcurves = []
    if channelbag is not None:
        for curve in channelbag.fcurves:
            fcurves.append({"data_path": curve.data_path, "array_index": curve.array_index,
                            "keys": [[float(k.co[0]), float(k.co[1])] for k in curve.keyframe_points],
                            "interpolation": [k.interpolation for k in curve.keyframe_points]})
    return {"name": adt.action.name, "fcurves": fcurves}

def _sockets(sockets):
    out = []
    for socket in sockets:
        try:
            default = _plain(socket.default_value)
        except Exception:
            default = None
        out.append({"name": socket.name, "default": default})
    return out

def _tree(tree):
    if tree is None:
        return None
    nodes = []
    for node in tree.nodes:
        ramp = None
        if hasattr(node, "color_ramp"):
            ramp = [[float(e.position), [float(c) for c in e.color]] for e in node.color_ramp.elements]
        nodes.append({"name": node.name, "type": node.bl_idname,
                      "location": [float(node.location[0]), float(node.location[1])],
                      "width": float(node.width), "height": float(node.height),
                      "label": node.label, "mute": bool(node.mute), "hide": bool(node.hide),
                      "inputs": _sockets(node.inputs), "outputs": _sockets(node.outputs),
                      "ramp": ramp,
                      "node_tree": node.node_tree.name if getattr(node, "node_tree", None) else None})
    links = []
    for link in tree.links:
        links.append({"from_node": link.from_node.name, "from_socket": link.from_socket.name,
                      "to_node": link.to_node.name, "to_socket": link.to_socket.name})
    return {"nodes": nodes, "links": links}

def _object(o):
    data = None
    if o.type == "MESH":
        data = _mesh(o.data)
    elif o.type == "CURVES":
        data = _curves(o.data)
    elif o.type == "GREASEPENCIL":
        data = _grease_pencil(o.data)
    return {
        "name": o.name, "type": o.type,
        "parent": o.parent.name if o.parent else None,
        "location": [float(x) for x in o.location],
        "rotation_mode": o.rotation_mode,
        "rotation_euler": [float(x) for x in o.rotation_euler],
        "rotation_quaternion": [float(x) for x in o.rotation_quaternion],
        "rotation_axis_angle": [float(x) for x in o.rotation_axis_angle],
        "scale": [float(x) for x in o.scale],
        "matrix_world": [float(x) for row in o.matrix_world for x in row],
        "display_type": o.display_type,
        "display_shadows": bool(o.display.show_shadows),
        "hide_render": bool(o.hide_render), "hide_viewport": bool(o.hide_viewport),
        "selected": bool(o.select_get()),
        "is_editable": bool(o.is_editable),
        "material_slots": [s.material.name if s.material else None for s in o.material_slots],
        "modifiers": [_mod(m) for m in o.modifiers],
        "constraints": [_constraint(c) for c in o.constraints],
        "rigid_body": _rigid_body(o.rigid_body),
        "rigid_body_constraint": _rigid_body_constraint(o.rigid_body_constraint),
        "particle_systems": [_psys(ps) for ps in o.particle_systems],
        "data": data,
        "action": _action(o),
        "id_props": _id_props(o),
    }

def dump():
    bpy.context.view_layer.update()
    scene = bpy.context.scene
    view_layer = bpy.context.view_layer
    return {
        "case_error": RESULT["error"],
        "scene": {"name": scene.name, "frame": scene.frame_current,
                  "frame_start": scene.frame_start, "frame_end": scene.frame_end,
                  "camera": scene.camera.name if scene.camera else None,
                  "world": scene.world.name if scene.world else None},
        "cursor": [float(x) for x in scene.cursor.location],
        "active": view_layer.objects.active.name if view_layer.objects.active else None,
        "selection": sorted(o.name for o in view_layer.objects if o.select_get()),
        "collections": [{"name": c.name, "objects": sorted(o.name for o in c.objects)}
                        for c in [scene.collection] + sorted(bpy.data.collections, key=lambda c: c.name)],
        "objects": [_object(o) for o in sorted(scene.objects, key=lambda o: o.name)],
        "case_extra": RESULT.get("extra"),
        "materials": [{"name": m.name, "use_nodes": bool(m.use_nodes),
                       "surface_render_method": m.surface_render_method,
                       "tree": _tree(m.node_tree)}
                      for m in sorted(bpy.data.materials, key=lambda m: m.name)],
        "meshes": sorted(m.name for m in bpy.data.meshes),
        "particles": sorted(p.name for p in bpy.data.particles),
    }
"#;
fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.len() <= 160 {
        text
    } else {
        format!("{}...", &text[..160])
    }
}

/// Every number equal to 1e-5, every key present on both sides.
fn assert_same(path: &str, ba: &Value, stock: &Value) {
    match (ba, stock) {
        (Value::Object(a), Value::Object(b)) => {
            let mut ak: Vec<&String> = a.keys().collect();
            let mut bk: Vec<&String> = b.keys().collect();
            ak.sort();
            bk.sort();
            assert_eq!(ak, bk, "{path}");
            for key in ak {
                assert_same(&format!("{path}.{key}"), &a[key], &b[key]);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(
                a.len(),
                b.len(),
                "{path}: ba {} items vs stock {} items",
                a.len(),
                b.len()
            );
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                assert_same(&format!("{path}[{i}]"), x, y);
            }
        }
        (Value::Bool(a), Value::Bool(b)) => assert_eq!(a, b, "{path}"),
        (Value::String(a), Value::String(b)) => assert_eq!(a, b, "{path}"),
        (Value::Null, Value::Null) => {}
        _ => {
            let (Some(a), Some(b)) = (ba.as_f64(), stock.as_f64()) else {
                panic!("{path}: ba {} vs stock {}", short(ba), short(stock));
            };
            assert!((a - b).abs() < 1e-5, "{path}: ba {a} vs stock {b}");
        }
    }
}

fn ours(eng: &BlenderEngine, state: &mut SessionState, cfg: &mut BaConfig, js: &str) -> Value {
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    handlers
        .dispatch("session.reset", &json!({}), eng, state, cfg, &specs)
        .expect("session.reset");
    let code = format!("{PREAMBLE_JS}\n{js}\nreturn dump();");
    let value = handlers
        .dispatch(
            "script.run",
            &json!({ "code": code }),
            eng,
            state,
            cfg,
            &specs,
        )
        .unwrap_or_else(|error| panic!("our run failed: {error:?}\n{js}"));
    if value.get("result").is_some_and(|result| !result.is_null()) {
        return value["result"].clone();
    }
    let path = value
        .get("result_file")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("script.run gave no result: {value}"));
    serde_json::from_str(&std::fs::read_to_string(path).expect("read result_file")).unwrap()
}

/// Stock Blender's dump for a case, run on an empty factory file.
fn theirs(stock: &Path, dir: &Path, name: &str, py: &str) -> Value {
    let script = dir.join(format!("{name}.py"));
    let source = format!(
        "{PREAMBLE_PY}\nimport bpy\nbpy.ops.wm.read_factory_settings(use_empty=True)\n{py}\nprint('BL_OPS_JSON ' + json.dumps(dump(), sort_keys=True))\n"
    );
    std::fs::write(&script, source).unwrap();
    let out = Command::new(stock)
        // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
        // on LD_LIBRARY_PATH, which must not shadow the binary's own.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock Blender");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stock Blender failed for {name}: {text}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("BL_OPS_JSON "))
        .unwrap_or_else(|| panic!("no BL_OPS_JSON from stock Blender for {name}: {text}"));
    serde_json::from_str(line).unwrap()
}

/// Run one case against both, compare the dumps, return ours for the case's own assertions.
#[allow(clippy::too_many_arguments)]
fn parity(
    eng: &BlenderEngine,
    state: &mut SessionState,
    cfg: &mut BaConfig,
    dir: &Path,
    stock: &Path,
    name: &str,
    py: &str,
    js: &str,
) -> Value {
    let want = theirs(stock, dir, name, py);
    let got = ours(eng, state, cfg, js);
    assert_same(name, &got, &want);
    got
}

/// A background session has no UI, so a port that needs the system datafiles gets them from
/// where a baku install keeps them: the lib directory's <major.minor>/datafiles, named by
/// BAKU_LIB_DIR (the default install is ~/opt/baku/lib), BLENDER_SYSTEM_DATAFILES or
/// BLENDER_SYSTEM_RESOURCES. The bl_ops runtime reads those and falls back to the program's own
/// <program>/../lib, so the test never links anything into the target tree (a gate binds it
/// read-only).
fn shipped_datafiles() -> PathBuf {
    let lib_dir = std::env::var_os("BAKU_LIB_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join("opt").join("baku").join("lib"))
        });
    let datafiles = match (
        std::env::var_os("BLENDER_SYSTEM_DATAFILES").map(PathBuf::from),
        std::env::var_os("BLENDER_SYSTEM_RESOURCES").map(PathBuf::from),
    ) {
        (Some(dir), _) => dir,
        (None, Some(dir)) => dir.join("datafiles"),
        (None, None) => lib_dir.unwrap_or_default().join("5.4").join("datafiles"),
    };
    assert!(
        datafiles.is_dir(),
        "the distribution's datafiles are not at {} (set BAKU_LIB_DIR or BLENDER_SYSTEM_RESOURCES)",
        datafiles.display()
    );
    datafiles
}
/// The JavaScript half of the dump, member for member the same as PREAMBLE_PY.
const PREAMBLE_JS: &str = r#"
const __case = {error: null, extra: null};

const FLOW_FIELDS = ["flow_type", "flow_behavior", "surface_distance", "density", "temperature",
  "fuel_amount", "volume_density", "use_absolute", "use_initial_velocity", "velocity_factor",
  "velocity_normal", "velocity_random", "velocity_coord", "use_plane_init", "particle_size",
  "use_particle_size", "use_inflow", "subframes", "use_texture", "texture_map_type", "uv_layer",
  "texture_size", "texture_offset"];
const DOMAIN_FIELDS = ["domain_type", "cfl_condition", "use_noise", "cache_data_format",
  "cache_mesh_format", "color_ramp_field", "use_slice", "slice_axis", "slice_depth",
  "display_thickness", "use_collision_border_front", "use_collision_border_back",
  "use_collision_border_left", "use_collision_border_right", "use_collision_border_top",
  "use_collision_border_bottom", "resolution_max", "use_adaptive_domain", "adapt_threshold",
  "simulation_method", "flip_ratio", "use_flip_particles", "particle_number", "mesh_generator",
  "time_scale", "use_adaptive_timesteps", "vorticity", "alpha", "beta", "dissolve_speed",
  "noise_strength", "openvdb_data_depth", "openvdb_cache_compress_type"];
const PSYS_FIELDS = ["count", "frame_start", "frame_end", "lifetime", "normal_factor",
  "factor_random", "angular_velocity_factor", "render_type", "physics_type", "rotation_mode",
  "use_emit_random", "emit_from", "distribution", "use_rotations", "rotation_factor_random",
  "size", "mass", "use_dead", "use_unborn", "timestep", "use_hair_bspline", "child_type",
  "child_percent"];
const NODE_INPUT_IDS = ["Input_3", "Input_12", "Input_15", "Input_17", "Input_20", "Input_24"];
const RIGIDBODY_FIELDS = ["type", "kinematic", "mass", "collision_shape", "use_margin",
  "collision_margin", "friction", "restitution", "use_deactivation", "use_start_deactivated",
  "deactivate_linear_velocity", "deactivate_angular_velocity", "linear_damping",
  "angular_damping", "collision_collections", "mesh_source", "use_deform", "enabled"];

const _box = (name, size, loc, rot, scale) => {
  const sx = size[0], sy = size[1], sz = size[2];
  const verts = [[-sx, -sy, -sz], [sx, -sy, -sz], [sx, sy, -sz], [-sx, sy, -sz],
    [-sx, -sy, sz], [sx, -sy, sz], [sx, sy, sz], [-sx, sy, sz]];
  const faces = [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
  const me = D.meshes.new(name);
  me.from_pydata(verts, [], faces);
  me.update();
  const ob = D.objects.new(name, me);
  C.scene.collection.objects.link(ob);
  ob.location = loc || [0.0, 0.0, 0.0];
  ob.rotation_euler = rot || [0.0, 0.0, 0.0];
  ob.scale = scale || [1.0, 1.0, 1.0];
  return ob;
};
const _uvBox = (name, size, loc) => {
  const ob = _box(name, size, loc);
  ob.data.uv_layers.new({name: "UVMap"});
  return ob;
};
const _select = (names, active) => {
  for (const ob of C.scene.objects) { ob.select_set(names.indexOf(ob.name) >= 0); }
  C.view_layer.objects.active = active ? D.objects.get(active) : null;
};
const _vec = (value) => {
  if (value === null || value === undefined) { return null; }
  const source = typeof value.toArray === "function" ? value.toArray() : value;
  const out = [];
  for (let i = 0; i < source.length; i++) { out.push(Number(source[i])); }
  return out;
};
const _plain = (value) => {
  if (value === null || value === undefined) { return null; }
  if (typeof value === "boolean" || typeof value === "number" || typeof value === "string") { return value; }
  if (value.__h !== undefined && value.name !== undefined) { return value.name; }
  if (typeof value.toArray === "function") { return _vec(value); }
  if (typeof value.length === "number") { return _vec(value); }
  return String(value);
};
const _sortedKeys = (object) => Object.keys(object).sort();
const _idProps = (item) => {
  const out = {};
  for (const entry of item.items()) { out[entry[0]] = _plain(entry[1]); }
  const sorted = {};
  for (const key of _sortedKeys(out)) { sorted[key] = out[key]; }
  return sorted;
};
const _mod = (m) => {
  const out = {name: m.name, type: m.type,
    show_viewport: !!m.show_viewport, show_render: !!m.show_render};
  if (m.type === "FLUID") {
    out.fluid_type = m.fluid_type;
    const flow = m.flow_settings;
    if (flow === null || flow === undefined) { out.flow = null; }
    else { const fields = {}; for (const k of FLOW_FIELDS) { fields[k] = _plain(flow[k]); } out.flow = fields; }
    const dom = m.domain_settings;
    if (dom === null || dom === undefined) { out.domain = null; }
    else { const fields = {}; for (const k of DOMAIN_FIELDS) { fields[k] = _plain(dom[k]); } out.domain = fields; }
  } else if (m.type === "EXPLODE") {
    for (const k of ["use_edge_cut", "show_dead", "show_unborn", "show_alive", "particle_uv"]) { out[k] = _plain(m[k]); }
  } else if (m.type === "NODES") {
    out.show_group_selector = !!(m.show_group_selector === undefined ? false : m.show_group_selector);
  } else if (m.type === "PARTICLE_SYSTEM") {
    out.particle_system = m.particle_system ? m.particle_system.name : null;
  }
  return out;
};
const _nodeInputs = (m) => {
  if (m.type !== "NODES" || !m.node_group) { return null; }
  const props = m.properties;
  if (props === null || props === undefined) { return {}; }
  const inputs = {};
  for (const name of NODE_INPUT_IDS) {
    try { inputs[name] = _plain(props.inputs[name].value); } catch (error) { inputs[name] = null; }
  }
  try {
    const value = props.inputs.Input_22.value;
    inputs.Input_22 = typeof value === "string" ? value : value ? value.name : null;
  } catch (error) { inputs.Input_22 = null; }
  return inputs;
};
const _b3Snap = (step) => {
  if (__case.extra === null) { __case.extra = {}; }
  const o = C.active_object;
  if (o === null) { __case.extra[step] = null; return; }
  const modifiers = [];
  for (const m of o.modifiers) {
    modifiers.push({name: m.name, type: m.type,
      node_group: (m.type === "NODES" && m.node_group) ? m.node_group.name : null,
      inputs: _nodeInputs(m)});
  }
  __case.extra[step] = {name: o.name, type: o.type, modifiers: modifiers};
};
const _psys = (ps) => {
  const targets = [];
  for (const target of ps.targets) { targets.push({object: target.object ? target.object.name : null}); }
  const settings = {};
  for (const k of PSYS_FIELDS) { settings[k] = _plain(ps.settings[k]); }
  return {name: ps.name, seed: Number(ps.seed), settings: settings, targets: targets};
};
const _constraint = (c) => {
  const out = {name: c.name, type: c.type, influence: Number(c.influence), mute: !!c.mute,
    owner_space: c.owner_space, target_space: c.target_space,
    target: c.target ? c.target.name : null,
    subtarget: c.subtarget === undefined ? "" : c.subtarget,
    head_tail: Number(c.head_tail === undefined ? 0.0 : c.head_tail)};
  let targets = null;
  try {
    targets = [];
    for (const t of c.targets) {
      targets.push({target: t.target ? t.target.name : null, subtarget: t.subtarget, weight: Number(t.weight)});
    }
  } catch (error) { targets = null; }
  out.targets = targets;
  return out;
};
const _rigidBody = (rb) => {
  if (rb === null || rb === undefined) { return null; }
  const out = {};
  for (const k of RIGIDBODY_FIELDS) {
    if (k === "collision_collections") { const bits = []; for (const b of rb[k]) { bits.push(!!b); } out[k] = bits; }
    else { out[k] = _plain(rb[k]); }
  }
  return out;
};
const _rigidBodyConstraint = (rbc) => {
  if (rbc === null || rbc === undefined) { return null; }
  return {type: rbc.type, enabled: !!rbc.enabled,
    object1: rbc.object1 ? rbc.object1.name : null,
    object2: rbc.object2 ? rbc.object2.name : null,
    use_breaking: !!rbc.use_breaking, breaking_threshold: Number(rbc.breaking_threshold),
    use_override_solver_iterations: !!rbc.use_override_solver_iterations,
    solver_iterations: Number(rbc.solver_iterations)};
};
const _mesh = (me) => {
  if (me === null || me === undefined) { return null; }
  const uvs = [];
  const active = me.uv_layers.active;
  if (active) { for (const loop of active.data) { uvs.push(Number(loop.uv[0]), Number(loop.uv[1])); } }
  const uv_layers = [];
  for (const layer of me.uv_layers) { uv_layers.push(layer.name); }
  const coords = [];
  for (const v of me.vertices) { coords.push(Number(v.co[0]), Number(v.co[1]), Number(v.co[2])); }
  const smooth = [];
  for (const p of me.polygons) { smooth.push(p.use_smooth ? 1 : 0); }
  const materials = [];
  for (const m of me.materials) { materials.push(m ? m.name : null); }
  return {name: me.name, verts: me.vertices.length, edges: me.edges.length,
    polys: me.polygons.length, loops: me.loops.length, uv_layers: uv_layers,
    coords: coords, uvs: uvs, smooth: smooth, materials: materials};
};
const _curves = (data) => {
  if (data === null || data === undefined) { return null; }
  const coords = [];
  for (const point of data.points) { coords.push(Number(point.position[0]), Number(point.position[1]), Number(point.position[2])); }
  const attributes = [];
  for (const attribute of data.attributes) { attributes.push(attribute.name); }
  attributes.sort();
  const materials = [];
  for (const m of data.materials) { materials.push(m ? m.name : null); }
  return {name: data.name, curves: data.curves.length, points: data.points.length,
    coords: coords, attributes: attributes, materials: materials};
};
const _greasePencil = (data) => {
  if (data === null || data === undefined) { return null; }
  const layers = [];
  for (const layer of data.layers) {
    const masks = [];
    for (const mask of layer.mask_layers) { masks.push(mask.name); }
    masks.sort();
    layers.push({name: layer.name, opacity: Number(layer.opacity), hide: !!layer.hide,
      lock: !!layer.lock, use_masks: !!layer.use_masks, masks: masks,
      next: layer.next_node ? layer.next_node.name : null,
      prev: layer.prev_node ? layer.prev_node.name : null});
  }
  return {name: data.name, is_editable: !!data.is_editable,
    active: data.layers.active ? data.layers.active.name : null, layers: layers};
};
const _channelbag = (adt) => {
  const slot = adt.action_slot;
  if (!adt.action || !slot) { return null; }
  for (const layer of adt.action.layers) {
    for (const strip of layer.strips) {
      const bag = strip.channelbag(slot);
      if (bag) { return bag; }
    }
  }
  return null;
};
const _action = (o) => {
  const adt = o.animation_data;
  if (!adt || !adt.action) { return null; }
  const bag = _channelbag(adt);
  const fcurves = [];
  if (bag) {
    for (const fc of bag.fcurves) {
      const keys = [];
      const interpolation = [];
      for (const k of fc.keyframe_points) { keys.push([Number(k.co[0]), Number(k.co[1])]); interpolation.push(k.interpolation); }
      fcurves.push({data_path: fc.data_path, array_index: fc.array_index, keys: keys, interpolation: interpolation});
    }
  }
  return {name: adt.action.name, fcurves: fcurves};
};
const _sockets = (sockets) => {
  const out = [];
  for (const socket of sockets) {
    let value = null;
    try { value = _plain(socket.default_value); } catch (error) { value = null; }
    out.push({name: socket.name, default: value});
  }
  return out;
};
const _tree = (tree) => {
  if (tree === null || tree === undefined) { return null; }
  const nodes = [];
  for (const node of tree.nodes) {
    let ramp = null;
    if (node.color_ramp !== undefined && node.color_ramp !== null) {
      ramp = [];
      for (const e of node.color_ramp.elements) { ramp.push([Number(e.position), _vec(e.color)]); }
    }
    nodes.push({name: node.name, type: node.bl_idname,
      location: [Number(node.location[0]), Number(node.location[1])],
      width: Number(node.width), height: Number(node.height),
      label: node.label, mute: !!node.mute, hide: !!node.hide,
      inputs: _sockets(node.inputs), outputs: _sockets(node.outputs), ramp: ramp,
      node_tree: node.node_tree ? node.node_tree.name : null});
  }
  const links = [];
  for (const link of tree.links) {
    links.push({from_node: link.from_node.name, from_socket: link.from_socket.name,
      to_node: link.to_node.name, to_socket: link.to_socket.name});
  }
  return {nodes: nodes, links: links};
};
const _object = (o) => {
  let data = null;
  if (o.type === "MESH") { data = _mesh(o.data); }
  else if (o.type === "CURVES") { data = _curves(o.data); }
  else if (o.type === "GREASEPENCIL") { data = _greasePencil(o.data); }
  const slots = [];
  for (const slot of o.material_slots) { slots.push(slot.material ? slot.material.name : null); }
  const modifiers = [];
  for (const m of o.modifiers) { modifiers.push(_mod(m)); }
  const constraints = [];
  for (const c of o.constraints) { constraints.push(_constraint(c)); }
  const systems = [];
  for (const ps of o.particle_systems) { systems.push(_psys(ps)); }
  const matrix = [];
  for (const row of o.matrix_world.toArray()) { for (let i = 0; i < 4; i++) { matrix.push(Number(row[i])); } }
  return {name: o.name, type: o.type, parent: o.parent ? o.parent.name : null,
    location: _vec(o.location), rotation_mode: o.rotation_mode,
    rotation_euler: _vec(o.rotation_euler), rotation_quaternion: _vec(o.rotation_quaternion),
    rotation_axis_angle: _vec(o.rotation_axis_angle), scale: _vec(o.scale),
    matrix_world: matrix, display_type: o.display_type,
    display_shadows: !!o.display.show_shadows,
    hide_render: !!o.hide_render, hide_viewport: !!o.hide_viewport,
    selected: !!o.select_get(), is_editable: !!o.is_editable,
    material_slots: slots, modifiers: modifiers, constraints: constraints,
    rigid_body: _rigidBody(o.rigid_body),
    rigid_body_constraint: _rigidBodyConstraint(o.rigid_body_constraint),
    particle_systems: systems, data: data, action: _action(o), id_props: _idProps(o)};
};
const _sortedByName = (items) => {
  const list = Array.from(items);
  list.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return list;
};
function dump() {
  C.view_layer.update();
  const scene = C.scene;
  const view_layer = C.view_layer;
  const collections = [{name: scene.collection.name,
    objects: _sortedByName(scene.collection.objects).map((o) => o.name)}];
  for (const c of _sortedByName(D.collections)) {
    collections.push({name: c.name, objects: _sortedByName(c.objects).map((o) => o.name)});
  }
  const materials = [];
  for (const m of _sortedByName(D.materials)) {
    materials.push({name: m.name, use_nodes: !!m.use_nodes,
      surface_render_method: m.surface_render_method, tree: _tree(m.node_tree)});
  }
  const selection = [];
  for (const o of view_layer.objects) { if (o.select_get()) { selection.push(o.name); } }
  selection.sort();
  const meshes = [];
  for (const m of D.meshes) { meshes.push(m.name); }
  meshes.sort();
  const particles = [];
  for (const p of D.particles) { particles.push(p.name); }
  particles.sort();
  return {case_error: __case.error, case_extra: __case.extra === undefined ? null : __case.extra,
    scene: {name: scene.name, frame: scene.frame_current,
      frame_start: scene.frame_start, frame_end: scene.frame_end,
      camera: scene.camera ? scene.camera.name : null,
      world: scene.world ? scene.world.name : null},
    cursor: _vec(scene.cursor.location),
    active: view_layer.objects.active ? view_layer.objects.active.name : null,
    selection: selection, collections: collections,
    objects: _sortedByName(scene.objects).map(_object),
    materials: materials, meshes: meshes, particles: particles};
}
"#;

#[test]
fn batch_three_operators_match_stock_blender() {
    let stock = stock_blender();
    let dir = std::env::temp_dir().join(format!("ba_bl_ops_b3_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Resolve (and assert) the distribution's datafiles: the operators read them from the
    // environment, so nothing is linked or written into the target tree.
    shipped_datafiles();
    shared_engine(move |eng| {
        let mut state = SessionState::new("teartest-bl-ops-b3");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut case = |name: &str, py: &str, js: &str| -> Value {
            parity(eng, &mut state, &mut cfg, &dir, &stock, name, py, js)
        };
        // object.quick_smoke: two emitters, the domain cube, its fluid settings and the volume
        // material.
        case(
            "smoke_default",
            "box('A', (1.0, 1.0, 1.0))\nbox('B', (0.5, 0.5, 0.5), (2.0, 0.0, 1.0))\nselect(['A', 'B'], 'A')\nbpy.ops.object.quick_smoke()",
            "_box('A', [1.0, 1.0, 1.0]);\n_box('B', [0.5, 0.5, 0.5], [2.0, 0.0, 1.0]);\n_select(['A', 'B'], 'A');\nbpy.ops.object.quick_smoke({});",
        );
        case(
            "smoke_fire_flows",
            "box('A', (0.5, 1.5, 0.25), (1.0, -2.0, 0.5), (0.1, 0.2, 0.3), (2.0, 1.0, 0.5))\nselect(['A'], 'A')\nbpy.ops.object.quick_smoke(style='FIRE', show_flows=True)",
            "_box('A', [0.5, 1.5, 0.25], [1.0, -2.0, 0.5], [0.1, 0.2, 0.3], [2.0, 1.0, 0.5]);\n_select(['A'], 'A');\nbpy.ops.object.quick_smoke({style: 'FIRE', show_flows: true});",
        );
        case(
            "smoke_both_no_mesh",
            "box('A', (1.0, 1.0, 1.0))\ncam = bpy.data.objects.new('Camera', bpy.data.cameras.new('Camera'))\nbpy.context.scene.collection.objects.link(cam)\nselect(['Camera'], 'Camera')\ntry:\n    bpy.ops.object.quick_smoke(style='BOTH')\nexcept Exception as error:\n    RESULT['error'] = str(error)",
            "_box('A', [1.0, 1.0, 1.0]);\nconst cam = D.objects.new('Camera', D.cameras.new('Camera'));\nC.scene.collection.objects.link(cam);\n_select(['Camera'], 'Camera');\ntry { bpy.ops.object.quick_smoke({style: 'BOTH'}); }\ncatch (error) { __case.error = String(error.message); }",
        );
        // object.quick_liquid: the flow objects, the domain with its border obstacles, the smooth
        // shading and the glass/absorption material.
        case(
            "liquid_default",
            "box('A', (1.0, 0.5, 0.5))\nbox('B', (0.5, 0.5, 1.0), (2.0, 1.0, -0.5))\nselect(['A', 'B'], 'A')\nbpy.ops.object.quick_liquid()",
            "_box('A', [1.0, 0.5, 0.5]);\n_box('B', [0.5, 0.5, 1.0], [2.0, 1.0, -0.5]);\n_select(['A', 'B'], 'A');\nbpy.ops.object.quick_liquid({});",
        );
        case(
            "liquid_flows",
            "box('A', (0.25, 0.75, 0.5), (-1.0, 2.0, 0.25), (0.0, 0.0, 0.5))\nselect(['A'], 'A')\nbpy.ops.object.quick_liquid(show_flows=True)",
            "_box('A', [0.25, 0.75, 0.5], [-1.0, 2.0, 0.25], [0.0, 0.0, 0.5]);\n_select(['A'], 'A');\nbpy.ops.object.quick_liquid({show_flows: true});",
        );
        // object.quick_explode: particle system settings, the explode modifier, the fade material
        // and its node graph, and the two-object blend targets.
        case(
            "explode_default",
            "box('A', (1.0, 1.0, 1.0), (0.0, 0.0, 0.5))\nselect(['A'], 'A')\nbpy.ops.object.quick_explode()",
            "_box('A', [1.0, 1.0, 1.0], [0.0, 0.0, 0.5]);\n_select(['A'], 'A');\nbpy.ops.object.quick_explode({});",
        );
        case(
            "explode_custom",
            "box('A', (0.5, 1.5, 0.25), (1.0, 1.0, 0.0), (0.2, 0.0, 0.1))\nselect(['A'], 'A')\nbpy.ops.object.quick_explode(amount=7, frame_duration=12, frame_start=3, frame_end=9, velocity=2.5, fade=False)",
            "_box('A', [0.5, 1.5, 0.25], [1.0, 1.0, 0.0], [0.2, 0.0, 0.1]);\n_select(['A'], 'A');\nbpy.ops.object.quick_explode({amount: 7, frame_duration: 12, frame_start: 3, frame_end: 9, velocity: 2.5, fade: false});",
        );
        case(
            "explode_blend_one",
            "box('A', (1.0, 1.0, 1.0))\nselect(['A'], 'A')\ntry:\n    bpy.ops.object.quick_explode(style='BLEND')\nexcept Exception as error:\n    RESULT['error'] = str(error)",
            "_box('A', [1.0, 1.0, 1.0]);\n_select(['A'], 'A');\ntry { bpy.ops.object.quick_explode({style: 'BLEND'}); }\ncatch (error) { __case.error = String(error.message); }",
        );
        // object.quick_fur: the asset library's node groups, the hair curves object, its
        // geometry-nodes modifiers and their input values, and the fur material. The default
        // setup, an optioned one that keeps its guides, and a mesh without a UV map (a warning,
        // not an error) run in one session, as stock loads the asset library once per call.
        case(
            "fur_setup",
            "uv_box('A', (1.0, 1.0, 1.0))\nselect(['A'], 'A')\nbpy.ops.object.quick_fur()\n_b3_snap('first')\nuv_box('B', (1.0, 2.0, 1.0), (0.5, 0.0, 0.0))\nselect(['B'], 'B')\nbpy.ops.object.quick_fur(density='HIGH', length=0.2, radius=0.005, view_percentage=0.5, use_noise=False, use_frizz=False, apply_hair_guides=False)\n_b3_snap('second')\nbox('C', (1.0, 1.0, 1.0), (0.0, 2.0, 0.0))\nselect(['C'], 'C')\nbpy.ops.object.quick_fur()\n_b3_snap('third')",
            "_uvBox('A', [1.0, 1.0, 1.0]);\n_select(['A'], 'A');\nbpy.ops.object.quick_fur({});\n_b3Snap('first');\n_uvBox('B', [1.0, 2.0, 1.0], [0.5, 0.0, 0.0]);\n_select(['B'], 'B');\nbpy.ops.object.quick_fur({density: 'HIGH', length: 0.2, radius: 0.005, view_percentage: 0.5, use_noise: false, use_frizz: false, apply_hair_guides: false});\n_b3Snap('second');\n_box('C', [1.0, 1.0, 1.0], [0.0, 2.0, 0.0]);\n_select(['C'], 'C');\nbpy.ops.object.quick_fur({});\n_b3Snap('third');",
        );
        case(
            "fur_no_mesh",
            "box('A', (1.0, 1.0, 1.0))\ncam = bpy.data.objects.new('Camera', bpy.data.cameras.new('Camera'))\nbpy.context.scene.collection.objects.link(cam)\nselect(['Camera'], 'Camera')\ntry:\n    bpy.ops.object.quick_fur()\nexcept Exception as error:\n    RESULT['error'] = str(error)",
            "_box('A', [1.0, 1.0, 1.0]);\nconst cam = D.objects.new('Camera', D.cameras.new('Camera'));\nC.scene.collection.objects.link(cam);\n_select(['Camera'], 'Camera');\ntry { bpy.ops.object.quick_fur({}); }\ncatch (error) { __case.error = String(error.message); }",
        );
        // rigidbody.object_settings_copy: who gets a rigid body, who keeps its selection, and
        // which settings travel from the active object.
        case(
            "rb_settings_copy",
            "box('A', (0.5, 0.5, 0.5))\nbox('B', (0.5, 0.5, 0.5), (2.0, 0.0, 0.0))\nbox('C', (0.5, 0.5, 0.5), (4.0, 0.0, 0.0))\ncam = bpy.data.objects.new('Camera', bpy.data.cameras.new('Camera'))\nbpy.context.scene.collection.objects.link(cam)\nselect(['A'], 'A')\nbpy.ops.rigidbody.object_add()\na = bpy.data.objects['A']\na.rigid_body.mass = 4.5\na.rigid_body.friction = 0.7\na.rigid_body.restitution = 0.3\na.rigid_body.collision_shape = 'SPHERE'\na.rigid_body.collision_margin = 0.05\na.rigid_body.linear_damping = 0.4\na.rigid_body.angular_damping = 0.6\na.rigid_body.use_deactivation = False\na.rigid_body.use_start_deactivated = True\na.rigid_body.deactivate_linear_velocity = 0.3\na.rigid_body.deactivate_angular_velocity = 0.4\na.rigid_body.collision_collections[0] = False\na.rigid_body.collision_collections[3] = True\nselect(['C'], 'C')\nbpy.ops.rigidbody.object_add()\nbpy.data.objects['C'].rigid_body.type = 'PASSIVE'\nselect(['A', 'B', 'C', 'Camera'], 'A')\nbpy.ops.rigidbody.object_settings_copy()",
            "_box('A', [0.5, 0.5, 0.5]);\n_box('B', [0.5, 0.5, 0.5], [2.0, 0.0, 0.0]);\n_box('C', [0.5, 0.5, 0.5], [4.0, 0.0, 0.0]);\nconst cam = D.objects.new('Camera', D.cameras.new('Camera'));\nC.scene.collection.objects.link(cam);\n_select(['A'], 'A');\nbpy.ops.rigidbody.object_add({});\nconst a = D.objects.get('A');\na.rigid_body.mass = 4.5;\na.rigid_body.friction = 0.7;\na.rigid_body.restitution = 0.3;\na.rigid_body.collision_shape = 'SPHERE';\na.rigid_body.collision_margin = 0.05;\na.rigid_body.linear_damping = 0.4;\na.rigid_body.angular_damping = 0.6;\na.rigid_body.use_deactivation = false;\na.rigid_body.use_start_deactivated = true;\na.rigid_body.deactivate_linear_velocity = 0.3;\na.rigid_body.deactivate_angular_velocity = 0.4;\na.rigid_body.collision_collections[0] = false;\na.rigid_body.collision_collections[3] = true;\n_select(['C'], 'C');\nbpy.ops.rigidbody.object_add({});\nD.objects.get('C').rigid_body.type = 'PASSIVE';\n_select(['A', 'B', 'C', 'Camera'], 'A');\nbpy.ops.rigidbody.object_settings_copy({});",
        );
        // rigidbody.connect: the Constraint empties, their pivots, types and bodies, and the
        // selection restored afterwards.
        case(
            "rb_connect_selected",
            "box('A', (0.5, 0.5, 0.5))\nbox('B', (0.5, 0.5, 0.5), (2.0, 0.0, 0.5))\nbox('C', (0.5, 0.5, 0.5), (4.0, 0.0, 1.0))\nselect(['A'], 'A')\nbpy.ops.rigidbody.object_add()\nselect(['B'], 'B')\nbpy.ops.rigidbody.object_add()\nselect(['C'], 'C')\nbpy.ops.rigidbody.object_add()\nselect(['A', 'B', 'C'], 'A')\nbpy.ops.rigidbody.connect(con_type='HINGE', pivot_type='SELECTED', connection_pattern='SELECTED_TO_ACTIVE')",
            "_box('A', [0.5, 0.5, 0.5]);\n_box('B', [0.5, 0.5, 0.5], [2.0, 0.0, 0.5]);\n_box('C', [0.5, 0.5, 0.5], [4.0, 0.0, 1.0]);\n_select(['A'], 'A');\nbpy.ops.rigidbody.object_add({});\n_select(['B'], 'B');\nbpy.ops.rigidbody.object_add({});\n_select(['C'], 'C');\nbpy.ops.rigidbody.object_add({});\n_select(['A', 'B', 'C'], 'A');\nbpy.ops.rigidbody.connect({con_type: 'HINGE', pivot_type: 'SELECTED', connection_pattern: 'SELECTED_TO_ACTIVE'});",
        );
        case(
            "rb_connect_chain",
            "box('A', (0.5, 0.5, 0.5))\nbox('B', (0.5, 0.5, 0.5), (1.0, 0.0, 0.0))\nbox('C', (0.5, 0.5, 0.5), (5.0, 0.0, 0.0))\nbox('D', (0.5, 0.5, 0.5), (2.5, 0.0, 0.0))\nselect(['A'], 'A')\nbpy.ops.rigidbody.object_add()\nselect(['B'], 'B')\nbpy.ops.rigidbody.object_add()\nselect(['C'], 'C')\nbpy.ops.rigidbody.object_add()\nselect(['D'], 'D')\nbpy.ops.rigidbody.object_add()\nselect(['A', 'B', 'C', 'D'], 'A')\nbpy.ops.rigidbody.connect(con_type='POINT', pivot_type='CENTER', connection_pattern='CHAIN_DISTANCE')",
            "_box('A', [0.5, 0.5, 0.5]);\n_box('B', [0.5, 0.5, 0.5], [1.0, 0.0, 0.0]);\n_box('C', [0.5, 0.5, 0.5], [5.0, 0.0, 0.0]);\n_box('D', [0.5, 0.5, 0.5], [2.5, 0.0, 0.0]);\n_select(['A'], 'A');\nbpy.ops.rigidbody.object_add({});\n_select(['B'], 'B');\nbpy.ops.rigidbody.object_add({});\n_select(['C'], 'C');\nbpy.ops.rigidbody.object_add({});\n_select(['D'], 'D');\nbpy.ops.rigidbody.object_add({});\n_select(['A', 'B', 'C', 'D'], 'A');\nbpy.ops.rigidbody.connect({con_type: 'POINT', pivot_type: 'CENTER', connection_pattern: 'CHAIN_DISTANCE'});",
        );
        // rigidbody.bake_to_keyframes is deliberately not a parity case: stock's body calls
        // anim.keyframe_insert_by_name, a UI keying-set operator that fails poll headlessly,
        // while the native port keys the same channels directly and really bakes. Its own test
        // (rigidbody_bake_writes_real_keyframes_headless) asserts the resulting F-curves.
        // constraint.*: stock's own poll reads context.constraint, which a background context has
        // no member for, so all four raise the same poll failure and change nothing.
        case(
            "constraint_unreachable",
            "box('A', (1.0, 1.0, 1.0))\ncon = bpy.data.objects['A'].constraints.new('COPY_LOCATION')\ncon.influence = 0.75\nerrors = {}\nfor idname, kw in (('add_target', {}), ('remove_target', {'index': 0}), ('normalize_target_weights', {}), ('disable_keep_transform', {})):\n    try:\n        getattr(bpy.ops.constraint, idname)(**kw)\n        errors[idname] = 'ok'\n    except Exception as error:\n        errors[idname] = 'poll_failed' if 'poll() failed' in str(error) else type(error).__name__ + ': ' + str(error)\nRESULT['error'] = errors",
            "_box('A', [1.0, 1.0, 1.0]);\nconst con = D.objects.get('A').constraints.new('COPY_LOCATION');\ncon.influence = 0.75;\nconst errors = {};\nfor (const entry of [['add_target', {}], ['remove_target', {index: 0}], ['normalize_target_weights', {}], ['disable_keep_transform', {}]]) {\n  try { bpy.ops.constraint[entry[0]](entry[1]); errors[entry[0]] = 'ok'; }\n  catch (error) { const message = String(error && error.message); errors[entry[0]] = message.indexOf('poll') >= 0 ? 'poll_failed' : message; }\n}\n__case.error = errors;",
        );
        // grease_pencil.relative_layer_mask_add: above and below masks, the duplicate refusal and
        // the edge cases (no neighbour, wrong active object).
        case(
            "gp_masks",
            "gp = bpy.data.grease_pencils.new('GP')\ngo = bpy.data.objects.new('GP', gp)\nbpy.context.scene.collection.objects.link(go)\ngp.layers.new('L1')\ngp.layers.new('L2')\ngp.layers.new('L3')\ngp.layers.active = gp.layers['L2']\nselect(['GP'], 'GP')\nerrors = []\nerrors.append(list(bpy.ops.grease_pencil.relative_layer_mask_add()))\nerrors.append(list(bpy.ops.grease_pencil.relative_layer_mask_add(mode='BELOW')))\ntry:\n    errors.append(list(bpy.ops.grease_pencil.relative_layer_mask_add()))\nexcept Exception as error:\n    errors.append(str(error))\nRESULT['error'] = errors",
            "const gp = D.grease_pencils.new('GP');\nconst go = D.objects.new('GP', gp);\nC.scene.collection.objects.link(go);\ngp.layers.new('L1');\ngp.layers.new('L2');\ngp.layers.new('L3');\ngp.layers.active = gp.layers.get('L2');\n_select(['GP'], 'GP');\nconst errors = [];\nerrors.push(bpy.ops.grease_pencil.relative_layer_mask_add({}));\nerrors.push(bpy.ops.grease_pencil.relative_layer_mask_add({mode: 'BELOW'}));\ntry { errors.push(bpy.ops.grease_pencil.relative_layer_mask_add({})); }\ncatch (error) { errors.push(String(error.message)); }\n__case.error = errors;",
        );
        case(
            "gp_edges",
            "gp = bpy.data.grease_pencils.new('GP')\ngo = bpy.data.objects.new('GP', gp)\nbpy.context.scene.collection.objects.link(go)\ngp.layers.new('Only')\nselect(['GP'], 'GP')\nerrors = {}\ntry:\n    errors['above'] = list(bpy.ops.grease_pencil.relative_layer_mask_add())\nexcept Exception as error:\n    errors['above'] = str(error)\nbox('A', (1.0, 1.0, 1.0))\nselect(['A'], 'A')\ntry:\n    bpy.ops.grease_pencil.relative_layer_mask_add()\n    errors['mesh'] = 'ok'\nexcept Exception as error:\n    errors['mesh'] = 'poll_failed' if 'poll() failed' in str(error) else str(error)\nRESULT['error'] = errors",
            "const gp = D.grease_pencils.new('GP');\nconst go = D.objects.new('GP', gp);\nC.scene.collection.objects.link(go);\ngp.layers.new('Only');\n_select(['GP'], 'GP');\nconst errors = {};\ntry { errors.above = bpy.ops.grease_pencil.relative_layer_mask_add({}); }\ncatch (error) { errors.above = String(error.message); }\n_box('A', [1.0, 1.0, 1.0]);\n_select(['A'], 'A');\ntry { bpy.ops.grease_pencil.relative_layer_mask_add({}); errors.mesh = 'ok'; }\ncatch (error) { const message = String(error && error.message); errors.mesh = message.indexOf('poll') >= 0 ? 'poll_failed' : message; }\n__case.error = errors;",
        );
        // The environment still names the distribution's datafiles: nothing was linked.
        assert!(shipped_datafiles().is_dir());
    });
}

/// rigidbody.bake_to_keyframes works headlessly in the native port: stock's body calls
/// anim.keyframe_insert_by_name, a UI keying-set operator that fails poll in a background
/// session, while the port keys the same channels directly. The bake must step the simulation
/// over the requested frames and write real location and rotation F-curves on every active rigid
/// body, leave no rigid body behind, and restore the scene frame it started on.
#[test]
fn rigidbody_bake_writes_real_keyframes_headless() {
    shared_engine(|eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-bl-ops-b3-bake");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        handlers
            .dispatch(
                "session.reset",
                &json!({}),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .expect("session.reset");
        let code = r#"import * as bl_ops from "bl_ops";
_box('A', [0.25, 0.25, 0.25], [0.0, 0.0, 2.0]);
_box('B', [0.25, 0.25, 0.25], [0.6, 0.0, 2.0]);
_box('Floor', [2.0, 2.0, 0.1]);
_select(['A', 'B', 'Floor'], 'A');
bpy.ops.rigidbody.objects_add({});
D.objects.get('Floor').rigid_body.type = 'PASSIVE';
C.scene.frame_start = 1;
C.scene.frame_end = 6;
C.scene.frame_set(2);
const out = {};
try { out.status = bpy.ops.rigidbody.bake_to_keyframes({frame_start: 1, frame_end: 6, step: 2}); out.error = null; }
catch (error) { out.status = null; out.error = String(error && error.message); }
out.frame = C.scene.frame_current;
out.bodies = ['A', 'B', 'Floor'].map((name) => D.objects.get(name).rigid_body === null ? null : 'RIGID');
out.dump = dump();
return out;"#;
        let value = handlers
            .dispatch(
                "script.run",
                &json!({ "code": format!("{PREAMBLE_JS}\n{code}") }),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .unwrap_or_else(|error| panic!("bake run failed: {error:?}"));
        let got = &value["result"];
        assert_eq!(got["error"], Value::Null, "{got}");
        assert_eq!(got["status"], json!(["FINISHED"]), "{got}");
        // The bake returns to the frame it found.
        assert_eq!(got["frame"], json!(2), "{got}");
        // The baked objects leave the simulation (stock's objects_remove); the passive floor's
        // body is not part of the bake.
        assert_eq!(got["bodies"][0], Value::Null, "{got}");
        assert_eq!(got["bodies"][1], Value::Null, "{got}");
        let objects = got["dump"]["objects"].as_array().unwrap();
        for name in ["A", "B"] {
            let object = objects
                .iter()
                .find(|object| object["name"] == name)
                .unwrap_or_else(|| panic!("no object {name}: {got}"));
            let action = &object["action"];
            assert!(!action.is_null(), "{name} has no baked action: {got}");
            let curves = action["fcurves"].as_array().unwrap();
            let locations: Vec<&Value> = curves
                .iter()
                .filter(|curve| curve["data_path"] == "location")
                .collect();
            let rotations: Vec<&Value> = curves
                .iter()
                .filter(|curve| curve["data_path"] == "rotation_euler")
                .collect();
            assert_eq!(locations.len(), 3, "{name} location curves: {curves:?}");
            assert_eq!(rotations.len(), 3, "{name} rotation curves: {curves:?}");
            for curve in locations.iter().chain(rotations.iter()) {
                let frames: Vec<f64> = curve["keys"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|key| key[0].as_f64().unwrap())
                    .collect();
                assert_eq!(frames.first(), Some(&1.0), "{name} first key: {curve}");
                assert_eq!(frames.last(), Some(&5.0), "{name} last key: {curve}");
                assert!(frames.len() >= 2, "{name} keys: {curve}");
            }
            // The bodies fall: the Z location changes from frame 1 to frame 5.
            let z = locations
                .iter()
                .find(|curve| curve["array_index"] == 2)
                .expect("location Z curve");
            let keys = z["keys"].as_array().unwrap();
            let first = keys.first().unwrap()[1].as_f64().unwrap();
            let last = keys.last().unwrap()[1].as_f64().unwrap();
            assert!(
                (last - first).abs() > 1e-4,
                "{name} Z location did not move: {z}"
            );
        }
    });
}

/// The bpy.ops contract: every Batch 3 operator is native (never the stock fallback), poll()
/// answers as stock's does on the same scenes, an unknown keyword throws a TypeError, a failed
/// poll throws, and a cancelled operator returns its status.
#[test]
fn batch_three_contracts_match_stock() {
    let stock = stock_blender();
    let dir = std::env::temp_dir().join(format!("ba_bl_ops_b3_contracts_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("polls.py");
    std::fs::write(
        &script,
        r#"import bpy, json
bpy.ops.wm.read_factory_settings(use_empty=True)
ids = ["object.quick_smoke", "object.quick_liquid", "object.quick_explode", "object.quick_fur",
       "rigidbody.object_settings_copy", "rigidbody.bake_to_keyframes", "rigidbody.connect",
       "constraint.add_target", "constraint.remove_target",
       "constraint.normalize_target_weights", "constraint.disable_keep_transform",
       "grease_pencil.relative_layer_mask_add"]
def polls():
    out = {}
    for idname in ids:
        category, name = idname.split(".")
        out[idname] = bool(getattr(getattr(bpy.ops, category), name).poll())
    return out
def select(names, active):
    for ob in bpy.context.scene.objects:
        ob.select_set(ob.name in names)
    bpy.context.view_layer.objects.active = bpy.data.objects[active] if active else None
res = {"empty": polls()}
bpy.ops.mesh.primitive_cube_add()
select(["Cube"], "Cube")
res["mesh"] = polls()
bpy.ops.rigidbody.object_add()
res["rigid"] = polls()
gp = bpy.data.grease_pencils.new("GP")
go = bpy.data.objects.new("GP", gp)
bpy.context.scene.collection.objects.link(go)
res["gp_nolayers"] = polls()
gp.layers.new("L1")
gp.layers.new("L2")
select(["GP"], "GP")
res["gp"] = polls()
select(["Cube"], "Cube")
cube = bpy.data.objects["Cube"]
cube.constraints.new("COPY_LOCATION")
res["constrained"] = polls()
bpy.ops.object.mode_set(mode="EDIT")
res["edit"] = polls()
bpy.ops.object.mode_set(mode="OBJECT")
out = {"polls": res}
try:
    bpy.ops.object.quick_smoke(nope=1)
    out["bad_kwarg"] = "none"
except Exception as error:
    out["bad_kwarg"] = type(error).__name__ + ": " + str(error)
try:
    bpy.ops.constraint.add_target()
    out["constraint_throw"] = "none"
except Exception as error:
    out["constraint_throw"] = "poll() failed" in str(error)
out["smoke_cancelled"] = list(bpy.ops.object.quick_smoke())
print("BL_OPS_JSON " + json.dumps(out, sort_keys=True))
"#,
    )
    .unwrap();
    let out = Command::new(&stock)
        // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
        // on LD_LIBRARY_PATH, which must not shadow the binary's own.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock Blender");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stock Blender failed: {text}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("BL_OPS_JSON "))
        .unwrap_or_else(|| panic!("no BL_OPS_JSON: {text}"));
    let want: Value = serde_json::from_str(line).unwrap();

    shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-bl-ops-b3-contracts");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        handlers
            .dispatch(
                "session.reset",
                &json!({}),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .expect("session.reset");
        let ids = [
            "object.quick_smoke",
            "object.quick_liquid",
            "object.quick_explode",
            "object.quick_fur",
            "rigidbody.object_settings_copy",
            "rigidbody.bake_to_keyframes",
            "rigidbody.connect",
            "constraint.add_target",
            "constraint.remove_target",
            "constraint.normalize_target_weights",
            "constraint.disable_keep_transform",
            "grease_pencil.relative_layer_mask_add",
        ];
        let code = format!(
            r#"import * as bl_ops from "bl_ops";
const ids = {ids};
const polls = () => {{
  const out = {{}};
  for (const id of ids) {{
    const [category, name] = id.split(".");
    out[id] = bpy.ops[category][name].poll();
  }}
  return out;
}};
const out = {{missing: ids.filter((id) => !bl_ops.has(id)), polls: {{}}}};
out.polls.empty = polls();
bpy.ops.mesh.primitive_cube_add({{}});
_select(["Cube"], "Cube");
out.polls.mesh = polls();
bpy.ops.rigidbody.object_add({{}});
out.polls.rigid = polls();
const gp = D.grease_pencils.new("GP");
const go = D.objects.new("GP", gp);
C.scene.collection.objects.link(go);
out.polls.gp_nolayers = polls();
gp.layers.new("L1");
gp.layers.new("L2");
_select(["GP"], "GP");
out.polls.gp = polls();
_select(["Cube"], "Cube");
D.objects.get("Cube").constraints.new("COPY_LOCATION");
out.polls.constrained = polls();
bpy.ops.object.mode_set({{mode: "EDIT"}});
out.polls.edit = polls();
bpy.ops.object.mode_set({{mode: "OBJECT"}});
try {{ bpy.ops.object.quick_smoke({{nope: 1}}); out.bad_kwarg = "none"; }}
catch (error) {{ out.bad_kwarg = error.constructor.name + ": " + error.message; }}
try {{ bpy.ops.constraint.add_target({{}}); out.constraint_throw = "none"; }}
catch (error) {{ out.constraint_throw = error.message.indexOf("poll() failed") >= 0; }}
out.smoke_cancelled = bpy.ops.object.quick_smoke({{}});
return out;"#,
            ids = serde_json::to_string(&ids).unwrap()
        );
        let value = handlers
            .dispatch(
                "script.run",
                &json!({"code": format!("{PREAMBLE_JS}\n{code}")}),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .unwrap_or_else(|error| panic!("contracts run failed: {error:?}"));
        let got = &value["result"];
        assert_eq!(
            got["missing"],
            json!([]),
            "an operator fell back to stock: {got}"
        );
        assert_same("polls", &got["polls"], &want["polls"]);
        assert!(
            got["bad_kwarg"].as_str().unwrap().starts_with("TypeError"),
            "{got}"
        );
        assert_eq!(got["constraint_throw"], want["constraint_throw"], "{got}");
        assert_eq!(got["smoke_cancelled"], want["smoke_cancelled"], "{got}");
    });
}

/// schema.search and schema.describe see every Batch 3 operator with exactly the live RNA stock
/// reports: label, description, options, and every parameter's type, subtype, description,
/// default, range and enum items.
#[test]
fn schema_sees_the_batch_three_operators() {
    let stock = stock_blender();
    let dir = std::env::temp_dir().join(format!("ba_bl_ops_b3_schema_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("schema.py");
    std::fs::write(
        &script,
        r#"import bpy, json
ids = ["object.quick_smoke", "object.quick_liquid", "object.quick_explode", "object.quick_fur",
       "rigidbody.object_settings_copy", "rigidbody.bake_to_keyframes", "rigidbody.connect",
       "constraint.add_target", "constraint.remove_target",
       "constraint.normalize_target_weights", "constraint.disable_keep_transform",
       "grease_pencil.relative_layer_mask_add"]
out = {}
for idname in ids:
    category, name = idname.split(".")
    cls = getattr(bpy.types, category.upper() + "_OT_" + name)
    rt = getattr(getattr(bpy.ops, category), name).get_rna_type()
    props = []
    for p in rt.properties:
        if p.identifier in ("rna_type",):
            continue
        item = {"name": p.identifier, "type": p.type, "subtype": p.subtype,
                "description": p.description, "array_length": getattr(p, "array_length", 0),
                "default": list(getattr(p, "default_array", [])) or getattr(p, "default", None)}
        for key in ("hard_min", "hard_max", "soft_min", "soft_max"):
            if hasattr(p, key):
                item[key] = getattr(p, key)
        if p.type == "ENUM":
            item["enum"] = [i.identifier for i in p.enum_items]
        props.append(item)
    out[idname] = {"label": rt.name, "description": rt.description,
                   "options": sorted(cls.bl_options), "props": props}
print("BL_OPS_JSON " + json.dumps(out, sort_keys=True))
"#,
    )
    .unwrap();
    let out = Command::new(&stock)
        // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
        // on LD_LIBRARY_PATH, which must not shadow the binary's own.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock Blender");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "stock Blender failed: {text}");
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("BL_OPS_JSON "))
        .unwrap_or_else(|| panic!("no BL_OPS_JSON: {text}"));
    let want: Value = serde_json::from_str(line).unwrap();

    shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-bl-ops-b3-schema");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut call = |cmd: &str, params: Value| -> Value {
            handlers
                .dispatch(cmd, &params, eng, &mut state, &mut cfg, &specs)
                .unwrap_or_else(|error| panic!("{cmd} failed: {error:?}"))
        };
        let search = call(
            "schema.search",
            json!({"query": "quick", "category": "operator", "headless_only": true, "limit": 20}),
        );
        let items = search["items"].as_array().unwrap();
        for idname in [
            "object.quick_smoke",
            "object.quick_liquid",
            "object.quick_explode",
            "object.quick_fur",
        ] {
            assert!(
                items
                    .iter()
                    .any(|item| item["id"] == idname && item["headless_safe"] == true),
                "{idname} is not in {search}"
            );
        }
        for (idname, stock) in want.as_object().unwrap() {
            let describe = call("schema.describe", json!({"id": idname}));
            assert_eq!(describe["kind"], json!("operator"), "{idname}");
            assert_eq!(describe["headless_safe"], json!(true), "{idname}");
            assert_eq!(describe["name"], stock["label"], "{idname}");
            assert_eq!(describe["description"], stock["description"], "{idname}");
            let spec = ba_bl_ops::find_spec(idname)
                .unwrap_or_else(|| panic!("{idname} is not in the native table"));
            let mut options: Vec<&str> = spec.options.to_vec();
            options.sort_unstable();
            assert_eq!(json!(options), stock["options"], "{idname} options");

            let parameters = describe["parameters"].as_array().unwrap();
            let props = stock["props"].as_array().unwrap();
            assert_eq!(parameters.len(), props.len(), "{idname} parameter count");
            for (parameter, prop) in parameters.iter().zip(props) {
                let path = format!("{idname}.{}", prop["name"].as_str().unwrap());
                assert_eq!(parameter["name"], prop["name"], "{path}");
                assert_eq!(parameter["type"], prop["type"], "{path} type");
                assert_eq!(parameter["subtype"], prop["subtype"], "{path} subtype");
                assert_eq!(
                    parameter["description"], prop["description"],
                    "{path} description"
                );
                if let Some(array_length) = prop["array_length"].as_u64().filter(|n| *n > 1) {
                    assert_eq!(parameter["array_length"], json!(array_length), "{path}");
                }
                assert_same(
                    &format!("{path}.default"),
                    &parameter["default"],
                    &prop["default"],
                );
                for key in ["hard_min", "hard_max", "soft_min", "soft_max"] {
                    if let Some(value) = prop.get(key) {
                        assert_same(&format!("{path}.{key}"), &parameter[key], value);
                    } else {
                        assert!(parameter.get(key).is_none(), "{path} {key}");
                    }
                }
                if let Some(items) = prop.get("enum") {
                    assert_eq!(parameter["enum"], *items, "{path} enum");
                }
            }
        }
    });
}
/// object.quick_explode's two-object BLEND style wires its particle targets through
/// bpy.ops.particle.new_target, whose exec reads the context member particle_system -- a member
/// only a UI area or a temp_override provides (script.run's bpy overrides active_object, object
/// and selected_objects). The stock body then indexes the targets it expects and, in a session
/// where the operator call added none, stops on bpy's own index error: that is the branch this
/// test pins, together with the state the first object reached before it. The single-object
/// EXPLODE style is compared against stock in batch_three_operators_match_stock_blender.
/// object.quick_explode(style='BLEND') succeeds cleanly headless. Stock's own body passes
/// context_override["particle_system"] to particle.new_target; the runtime's context_override
/// carries the same member, so both blend targets really exist. The old port indexed an empty
/// target list after mutating the scene and raised; this pins the successful result: FINISHED,
/// two real targets on A, no error and no partial second object.
#[test]
fn explode_blend_needs_a_particle_system_context() {
    shared_engine(|eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-bl-ops-b3-blend");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        handlers
            .dispatch(
                "session.reset",
                &json!({}),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .expect("session.reset");
        let code = r#"import * as bl_ops from "bl_ops";
const a = D.meshes.new('A');
a.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [], [[0,3,2,1],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]);
a.update();
const oa = D.objects.new('A', a);
C.scene.collection.objects.link(oa);
oa.location = [-1.5, 0.0, 0.0];
const b = D.meshes.new('B');
b.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [], [[0,3,2,1],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]);
b.update();
const ob = D.objects.new('B', b);
C.scene.collection.objects.link(ob);
ob.location = [1.5, 0.0, 0.0];
for (const o of C.scene.objects) { o.select_set(true); }
C.view_layer.objects.active = oa;
const out = {};
try {
  out.status = bpy.ops.object.quick_explode({style: 'BLEND', amount: 5, frame_duration: 8, frame_start: 2, frame_end: 6, velocity: 1.5});
  out.error = null;
} catch (error) {
  out.status = null;
  out.error = String(error && error.message);
}
const targets = (o) => {
  const psys = o.particle_systems;
  if (psys.length === 0) { return null; }
  return Array.from(psys[0].targets).map((t) => t.object ? t.object.name : null);
};
const modifiers = (o) => o.modifiers.values().map((m) => [m.name, m.type, m.type === 'EXPLODE' ? !!m.use_edge_cut : null]);
const uv = (o) => Array.from(o.data.uv_layers).map((l) => l.name);
const materials = (o) => o.material_slots.values().map((s) => s.material ? s.material.name : null);
const psys = oa.particle_systems;
out.a_systems = psys.length;
out.a_physics = psys.length > 0 ? psys[0].settings.physics_type : null;
out.a_rotation = psys.length > 0 ? psys[0].settings.rotation_mode : null;
out.a_normal = psys.length > 0 ? Number(psys[0].settings.normal_factor) : null;
out.a_targets = targets(oa);
out.a_modifiers = modifiers(oa);
out.a_uv = uv(oa);
out.a_materials = materials(oa);
const bps = ob.particle_systems;
out.b_systems = bps.length;
out.b_normal = bps.length > 0 ? Number(bps[0].settings.normal_factor) : null;
out.b_targets = targets(ob);
out.b_modifiers = modifiers(ob);
out.b_uv = uv(ob);
out.b_materials = materials(ob);
out.objects = Array.from(C.scene.objects).map((o) => o.name).sort();
out.materials = Array.from(D.materials).map((m) => m.name);
out.warnings = typeof bl_ops.warnings === "function" ? bl_ops.warnings() : [];
out.material_nodes = (D.materials.get('Explode Fade') || { node_tree: null }).node_tree
  ? Array.from(D.materials.get('Explode Fade').node_tree.nodes).map((n) => n.bl_idname).sort()
  : null;
return out;"#;
        handlers
            .dispatch(
                "script.run",
                &json!({ "code": format!("{PREAMBLE_JS}\n{code}") }),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .map(|value| {
                let got = &value["result"];
                assert_eq!(got["error"], Value::Null, "{got}");
                assert_eq!(got["status"], json!(["FINISHED"]), "{got}");
                // Both objects are fully set up: one system and one Explode modifier each.
                assert_eq!(got["a_systems"], json!(1), "{got}");
                assert_eq!(got["b_systems"], json!(1), "{got}");
                assert_eq!(got["a_physics"], json!("KEYED"), "{got}");
                assert_eq!(got["a_rotation"], json!("NOR"), "{got}");
                // A is the target object, B the source: A points target 0 at B, B points target 1
                // at A, and only A reverses the velocity (stock's own asymmetry).
                assert_eq!(got["a_targets"], json!(["B", null]), "{got}");
                assert_eq!(got["b_targets"], json!([null, "A"]), "{got}");
                assert_eq!(got["a_normal"], json!(-1.5), "{got}");
                assert_eq!(got["b_normal"], json!(1.5), "{got}");
                assert_eq!(
                    got["a_modifiers"],
                    json!([
                        ["ParticleSystem", "PARTICLE_SYSTEM", null],
                        ["Explode", "EXPLODE", true]
                    ]),
                    "{got}"
                );
                assert_eq!(
                    got["b_modifiers"],
                    json!([
                        ["ParticleSystem", "PARTICLE_SYSTEM", null],
                        ["Explode", "EXPLODE", true]
                    ]),
                    "{got}"
                );
                assert_eq!(got["a_uv"], json!(["Explode fade"]), "{got}");
                assert_eq!(got["b_uv"], json!(["Explode fade"]), "{got}");
                assert_eq!(got["a_materials"], json!(["Explode Fade"]), "{got}");
                // object_ensure_material makes one material per object, as stock does.
                assert_eq!(got["b_materials"], json!(["Explode Fade.001"]), "{got}");
                assert_eq!(
                    got["materials"],
                    json!(["Explode Fade", "Explode Fade.001"]),
                    "{got}"
                );
                // Clean execution: no object appeared beyond the two the test built, and the run
                // raised no warning.
                assert_eq!(got["objects"], json!(["A", "B"]), "{got}");
                assert_eq!(got["warnings"], json!([]), "{got}");
                assert_eq!(
                    got["material_nodes"],
                    json!([
                        "ShaderNodeBsdfPrincipled",
                        "ShaderNodeBsdfTransparent",
                        "ShaderNodeMixShader",
                        "ShaderNodeOutputMaterial",
                        "ShaderNodeSeparateXYZ",
                        "ShaderNodeUVMap",
                        "ShaderNodeValToRGB"
                    ]),
                    "{got}"
                );
            })
            .unwrap_or_else(|error| panic!("blend run failed: {error:?}"));
    });
}
