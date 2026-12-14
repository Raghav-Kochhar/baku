//! The Pose Library add-on's five operators (crates/ba-bl-ops: specs_poselib.rs and
//! js/addon_poselib.js) against stock Blender 5.3.0 as a live differential oracle.
//!
//! Every case builds the same armature, pose and actions on both sides, calls the operator, and
//! dumps what it can be observed by: the pose (each bone's location, rotation, scale, selection
//! and custom properties), every Action with its slots, channelbags and F-curves (data paths,
//! indices, groups, keyframes), the objects' animation data (action, slot, last slot identifier),
//! the data-block lists and the call's status. The two dumps must match to 1e-5.
//!
//! Two of the five cannot run from a background session of their own accord: stock's
//! poselib.pose_asset_select_bones polls on context.asset (an Asset Representation, which only an
//! Asset Browser provides) and poselib.paste_asset polls on an Asset Browser's space data and the
//! clipboard. Where stock's own module function is reachable (pose_usage.select_bones,
//! functions.load_assets_from) the case calls it and compares against the port's operator driven
//! through a context override; where only the operator's status is observable, the script checks
//! it itself.
//!
//! Two environment facts differ by engine and are asserted in-script rather than compared:
//!   - the clipboard. WM_clipboard_text_set does nothing in a background session, so stock's
//!     clipboard stays empty after copy_as_asset; the runtime's keeps the text.
//!   - the file copy_as_asset writes. Stock writes one data-block (bpy.data.libraries.write);
//!     the runtime writes the session (wm.save_as_mainfile), having no data-block-only writer.
//!     The pose Action inside each file is compared.
//!
//! Stock runs ~/opt/blender/blender -b --factory-startup (BA_STOCK_BLENDER overrides), built from
//! the same 5.3.0 sources the ports were read from. GPU-free.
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

/// The dump both sides produce, kept parallel in the two languages: the armature and pose the
/// cases build, and everything an operator can change.
const PREAMBLE_PY: &str = r#"
import bpy, json

RESULT = None
POLLS = None

def fresh():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.context.scene.frame_set(1)

def mesh_object(name="plain"):
    me = bpy.data.meshes.new(name)
    me.from_pydata([(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0)], [], [(0, 1, 2)])
    me.update()
    ob = bpy.data.objects.new(name, me)
    bpy.context.scene.collection.objects.link(ob)
    return ob

def armature(names=("bone", "bone_2"), pose=True):
    arm = bpy.data.armatures.new("anim_armature")
    ob = bpy.data.objects.new("anim_object", arm)
    bpy.context.scene.collection.objects.link(ob)
    bpy.context.view_layer.objects.active = ob
    ob.select_set(True)
    bpy.ops.object.mode_set(mode='EDIT')
    for name in names:
        bone = arm.edit_bones.new(name)
        bone.head = (1.0, 0.0, 0.0)
    bpy.ops.object.mode_set(mode='POSE' if pose else 'OBJECT')
    return ob

def new_action(name, *, asset=False, slot_for=None, curves=()):
    action = bpy.data.actions.new(name)
    if asset:
        action.asset_mark()
    if slot_for is not None:
        slot = action.slots.new(slot_for.id_type, slot_for.name)
        layer = action.layers.new("Layer")
        strip = layer.strips.new(type='KEYFRAME')
        bag = strip.channelbag(slot, ensure=True)
        for data_path, index, value in curves:
            fcurve = bag.fcurves.new(data_path, index=index, group_name="bone")
            fcurve.keyframe_points.insert(1.0, value)
            fcurve.update()
    return action

def polls():
    return [bool(bpy.ops.asset.assign_action.poll()),
            bool(bpy.ops.poselib.copy_as_asset.poll()),
            bool(bpy.ops.poselib.paste_asset.poll()),
            bool(bpy.ops.poselib.pose_asset_select_bones.poll()),
            bool(bpy.ops.poselib.restore_previous_action.poll())]

def _floats(values):
    return [float(value) for value in values]

def _props(item):
    out = {}
    for key in item.keys():
        if key.startswith("_"):
            continue
        value = item[key]
        if isinstance(value, (bool, int, float, str)):
            out[key] = value
        else:
            try:
                out[key] = [float(v) for v in value]
            except TypeError:
                out[key] = str(value)
    return {key: out[key] for key in sorted(out)}

def _keys(fcurve):
    return [[float(key.co[0]), float(key.co[1]), key.interpolation, key.type]
            for key in fcurve.keyframe_points]

def _curves(action):
    out = []
    for layer in action.layers:
        for strip in layer.strips:
            for bag in strip.channelbags:
                slot = getattr(bag, "slot", None)
                for fcurve in bag.fcurves:
                    out.append({
                        "slot": slot.identifier if slot else None,
                        "data_path": fcurve.data_path,
                        "index": fcurve.array_index,
                        "group": fcurve.group.name if fcurve.group else None,
                        "extrapolation": fcurve.extrapolation,
                        "keys": _keys(fcurve)})
    return out

def _asset(action):
    data = action.asset_data
    if data is None:
        return None
    return {"description": data.description, "catalog_id": data.catalog_id,
            "author": data.author, "tags": sorted(tag.name for tag in data.tags)}

def _action(action):
    return {"name": action.name, "users": action.users, "fake": bool(action.use_fake_user),
            "asset": _asset(action),
            "frame_range": _floats(action.frame_range),
            "slots": [{"identifier": slot.identifier, "target_id_type": slot.target_id_type,
                       "name_display": slot.name_display} for slot in action.slots],
            "curves": _curves(action)}

def _pose_bone(bone):
    return {"location": _floats(bone.location),
            "rotation_mode": bone.rotation_mode,
            "rotation_quaternion": _floats(bone.rotation_quaternion),
            "rotation_euler": _floats(bone.rotation_euler),
            "scale": _floats(bone.scale), "select": bool(bone.select),
            "id_props": _props(bone)}

def _object(ob):
    anim = ob.animation_data
    return {"name": ob.name, "type": ob.type, "mode": ob.mode,
            "selected": bool(ob.select_get()),
            "location": _floats(ob.location), "scale": _floats(ob.scale),
            "id_props": _props(ob),
            "anim": None if anim is None else {
                "action": anim.action.name if anim.action else None,
                "slot": anim.action_slot.identifier if anim.action_slot else None,
                "last_slot_identifier": anim.last_slot_identifier},
            "pose": {bone.name: _pose_bone(bone) for bone in ob.pose.bones} if ob.pose else None}

def _names(collection):
    return sorted(item.name for item in collection)

def dump():
    bpy.context.view_layer.update()
    scene = bpy.context.scene
    objects = [_object(ob) for ob in sorted(scene.objects, key=lambda ob: ob.name)]
    return {
        "scene": {"frame": scene.frame_current,
                  "objects": objects},
        "actions": [_action(action) for action in sorted(bpy.data.actions, key=lambda a: a.name)],
        "data": {"actions": _names(bpy.data.actions), "objects": _names(bpy.data.objects),
                 "meshes": _names(bpy.data.meshes),
                 "armatures": _names(bpy.data.armatures)},
        "polls": POLLS,
        "status": RESULT,
    }
"#;

/// The same dump in JavaScript.
const PREAMBLE_JS: &str = r#"
let RESULT = null;
let POLLS = null;

const check = (value, message) => {
  if (!value) {
    throw new Error("CHECK FAILED: " + message);
  }
};

/* Each case runs in a session the Rust side reset (session.reset reads an empty factory file),
   so the runtime's side only puts the frame back: a script that reads a factory file again and
   again inside one session is not what a run does. */
const fresh = () => {
  C.scene.frame_set(1);
};

const meshObject = (name) => {
  const me = D.meshes.new(name === undefined ? "plain" : name);
  me.from_pydata([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], [], [[0, 1, 2]]);
  me.update();
  const ob = D.objects.new(name === undefined ? "plain" : name, me);
  C.scene.collection.objects.link(ob);
  return ob;
};

const armature = (names, pose) => {
  const bone_names = names === undefined ? ["bone", "bone_2"] : names;
  const arm = D.armatures.new("anim_armature");
  const ob = D.objects.new("anim_object", arm);
  C.scene.collection.objects.link(ob);
  C.view_layer.objects.active = ob;
  ob.select_set(true);
  bpy.ops.object.mode_set({mode: "EDIT"});
  for (const name of bone_names) {
    const bone = arm.edit_bones.new(name);
    bone.head = [1.0, 0.0, 0.0];
  }
  bpy.ops.object.mode_set({mode: pose === undefined || pose ? "POSE" : "OBJECT"});
  return ob;
};

const newAction = (name, options) => {
  const settings = options === undefined ? {} : options;
  const action = D.actions.new(name);
  if (settings.asset) {
    action.asset_mark();
  }
  if (settings.slot_for) {
    const target = settings.slot_for;
    const slot = action.slots.new(target.id_type, target.name);
    const layer = action.layers.new("Layer");
    const strip = layer.strips.new({type: "KEYFRAME"});
    const bag = strip.channelbag(slot, {ensure: true});
    const curves = settings.curves === undefined ? [] : settings.curves;
    for (const entry of curves) {
      const fcurve = bag.fcurves.new(entry[0], {index: entry[1], group_name: "bone"});
      fcurve.keyframe_points.insert(1.0, entry[2]);
      fcurve.update();
    }
  }
  return action;
};

const polls = () => [
  !!bpy.ops.asset.assign_action.poll(),
  !!bpy.ops.poselib.copy_as_asset.poll(),
  !!bpy.ops.poselib.paste_asset.poll(),
  !!bpy.ops.poselib.pose_asset_select_bones.poll(),
  !!bpy.ops.poselib.restore_previous_action.poll(),
];

const _floats = (values) => {
  const out = [];
  for (const value of values) {
    out.push(Number(value));
  }
  return out;
};

const _props = (item) => {
  const out = {};
  for (const entry of item.items()) {
    const key = entry[0];
    if (key.startsWith("_")) {
      continue;
    }
    const value = entry[1];
    if (typeof value === "boolean" || typeof value === "number" || typeof value === "string") {
      out[key] = value;
    } else {
      out[key] = value === null || value === undefined ? null : _floats(value);
    }
  }
  const sorted = {};
  for (const key of Object.keys(out).sort()) {
    sorted[key] = out[key];
  }
  return sorted;
};

const _keys = (fcurve) => {
  const out = [];
  for (const key of fcurve.keyframe_points) {
    out.push([Number(key.co[0]), Number(key.co[1]), key.interpolation, key.type]);
  }
  return out;
};

const _curves = (action) => {
  const out = [];
  for (const layer of action.layers) {
    for (const strip of layer.strips) {
      for (const bag of strip.channelbags) {
        const slot = bag.slot;
        for (const fcurve of bag.fcurves) {
          out.push({
            slot: slot ? slot.identifier : null,
            data_path: fcurve.data_path,
            index: fcurve.array_index,
            group: fcurve.group ? fcurve.group.name : null,
            extrapolation: fcurve.extrapolation,
            keys: _keys(fcurve)});
        }
      }
    }
  }
  return out;
};

const _asset = (action) => {
  const data = action.asset_data;
  if (!data) {
    return null;
  }
  const tags = [];
  for (const tag of data.tags) {
    tags.push(tag.name);
  }
  tags.sort();
  return {description: data.description, catalog_id: data.catalog_id,
    author: data.author, tags: tags};
};

const _action = (action) => {
  const slots = [];
  for (const slot of action.slots) {
    slots.push({identifier: slot.identifier, target_id_type: slot.target_id_type,
      name_display: slot.name_display});
  }
  return {name: action.name, users: action.users, fake: !!action.use_fake_user,
    asset: _asset(action), frame_range: _floats(action.frame_range),
    slots: slots, curves: _curves(action)};
};

const _poseBone = (bone) => ({
  location: _floats(bone.location),
  rotation_mode: bone.rotation_mode,
  rotation_quaternion: _floats(bone.rotation_quaternion),
  rotation_euler: _floats(bone.rotation_euler),
  scale: _floats(bone.scale), select: !!bone.select,
  id_props: _props(bone)});

const _object = (ob) => {
  const anim = ob.animation_data;
  let pose = null;
  if (ob.pose) {
    pose = {};
    for (const bone of ob.pose.bones) {
      pose[bone.name] = _poseBone(bone);
    }
  }
  return {name: ob.name, type: ob.type, mode: ob.mode, selected: !!ob.select_get(),
    location: _floats(ob.location), scale: _floats(ob.scale), id_props: _props(ob),
    anim: anim === null ? null : {
      action: anim.action ? anim.action.name : null,
      slot: anim.action_slot ? anim.action_slot.identifier : null,
      last_slot_identifier: anim.last_slot_identifier},
    pose: pose};
};

const _names = (collection) => {
  const out = [];
  for (const item of collection) {
    out.push(item.name);
  }
  out.sort();
  return out;
};

function dump() {
  C.view_layer.update();
  const scene = C.scene;
  const objects = [];
  const ids = [];
  for (const ob of scene.objects) {
    ids.push(ob);
  }
  ids.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  for (const ob of ids) {
    objects.push(_object(ob));
  }
  const actions = [];
  const action_ids = [];
  for (const action of D.actions) {
    action_ids.push(action);
  }
  action_ids.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  for (const action of action_ids) {
    actions.push(_action(action));
  }
  return {
    scene: {frame: scene.frame_current, objects: objects},
    actions: actions,
    data: {actions: _names(D.actions), objects: _names(D.objects),
      meshes: _names(D.meshes), armatures: _names(D.armatures)},
    polls: POLLS,
    status: RESULT,
  };
}
"#;

/// Compare two dumps structurally, numbers to 1e-5.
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
                panic!("{path}: ba {ba} vs stock {stock}");
            };
            assert!((a - b).abs() < 1e-5, "{path}: ba {a} vs stock {b}");
        }
    }
}

/// The engine's dump for a case: a fresh session, then the case's script.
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

/// Stock Blender's dump for a case.
fn theirs(stock: &Path, dir: &Path, name: &str, py: &str) -> Value {
    let script = dir.join(format!("poselib-{name}.py"));
    let source = format!(
        "{PREAMBLE_PY}\nimport bpy\n{py}\nprint('POSELIB_JSON ' + json.dumps(dump(), sort_keys=True))\n"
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
        .env_remove("DYLD_LIBRARY_PATH")
        // The runtime names its own datafiles for the session it hosts; a stock Blender
        // reads its install instead.
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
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
        .find_map(|line| line.strip_prefix("POSELIB_JSON "))
        .unwrap_or_else(|| panic!("no POSELIB_JSON from stock Blender for {name}: {text}"));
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

/// A .blend holding one Action asset, written by stock Blender's data-block writer
/// (bpy.data.libraries.write), which the runtime does not have: both sides read this file.
fn build_pose_fixture(stock: &Path, dir: &Path) -> PathBuf {
    let blend = dir.join("poselib-pose-asset.blend");
    let script = dir.join("poselib-fixture.py");
    let source = format!(
        r#"
import bpy
bpy.ops.wm.read_factory_settings(use_empty=True)
arm = bpy.data.armatures.new("anim_armature")
ob = bpy.data.objects.new("anim_object", arm)
bpy.context.scene.collection.objects.link(ob)
bpy.context.view_layer.objects.active = ob
ob.select_set(True)
bpy.ops.object.mode_set(mode='EDIT')
for name in ("arm_L", "arm_R"):
    bpy.data.armatures["anim_armature"].edit_bones.new(name).head = (1.0, 0.0, 0.0)
bpy.ops.object.mode_set(mode='POSE')
ob.pose.bones["arm_L"].select = True
ob.pose.bones["arm_L"].location = (1.0, 2.0, 3.0)
bpy.ops.poselib.create_pose_asset(pose_name="PoseAsset", asset_library_reference="LOCAL",
                                  catalog_path="unit_test")
action = bpy.data.actions["PoseAsset"]
bpy.data.libraries.write({blend}, {{action}}, path_remap="NONE", fake_user=True, compress=True)
"#,
        blend = json!(blend.to_string_lossy())
    );
    std::fs::write(&script, source).unwrap();
    let out = Command::new(stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env_remove("DYLD_LIBRARY_PATH")
        // The runtime names its own datafiles for the session it hosts; a stock Blender
        // reads its install instead.
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock Blender fixture builder");
    assert!(
        out.status.success(),
        "fixture builder failed: {}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        blend.is_file(),
        "fixture .blend missing at {}",
        blend.display()
    );
    blend
}

fn case_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ba_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The whole batch in one engine: stock Blender loads once per side and every case reopens an
/// empty factory file, so the operators see the same starting state.
#[test]
fn pose_library_operators_match_stock_blender() {
    let stock = stock_blender();
    let dir = case_dir("poselib_cases");
    let keep = dir.clone();
    shared_engine(move |eng| {
        let mut state = SessionState::new("teartest-poselib");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut case = |name: &str, py: &str, js: &str| -> Value {
            parity(eng, &mut state, &mut cfg, &dir, &stock, name, py, js)
        };

        // The poll matrix: empty file, object mode, pose mode with and without a selection, with
        // an action, and a mesh object. All five operators, both sides, no overrides.
        let poll_js = "check(true, \"start\");";
        case(
            "polls_empty",
            "fresh()\nPOLLS = polls()",
            "fresh();\nPOLLS = polls();",
        );
        case(
            "polls_object_mode",
            "fresh()\narmature(pose=False)\nPOLLS = polls()",
            "fresh();\narmature(undefined, false);\nPOLLS = polls();",
        );
        case(
            "polls_pose_no_selection",
            r#"
fresh()
ob = armature()
for bone in ob.pose.bones:
    bone.select = False
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
for (const bone of ob.pose.bones) {
  bone.select = false;
}
POLLS = polls();
"#,
        );
        case(
            "polls_pose_selected",
            r#"
fresh()
ob = armature()
ob.pose.bones["bone"].select = True
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
ob.pose.bones.get("bone").select = true;
POLLS = polls();
"#,
        );
        case(
            "polls_pose_with_action",
            r#"
fresh()
ob = armature()
ob.pose.bones["bone"].select = True
action = new_action("Pose", curves=[('pose.bones["bone"].location', 0, 1.0)])
ob.animation_data_create().action = action
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
ob.pose.bones.get("bone").select = true;
const action = newAction("Pose", {curves: [["pose.bones[\"bone\"].location", 0, 1.0]]});
ob.animation_data_create().action = action;
POLLS = polls();
"#,
        );
        case(
            "polls_mesh_object",
            r#"
fresh()
mesh_object("plain")
POLLS = polls()
"#,
            r#"
fresh();
meshObject("plain");
POLLS = polls();
"#,
        );

        // poselib.copy_as_asset: a pose asset from the selected bone, saved to the clipboard's
        // file and removed from the file again. Both sides then open what was written and dump
        // the pose Action it holds.
        case(
            "copy_as_asset",
            r#"
fresh()
ob = armature()
ob.pose.bones["bone"].location = (1.0, 1.0, 2.0)
ob.pose.bones["bone_2"].location = (-1.0, 0.0, 0.0)
ob.pose.bones["bone"].select = True
ob.pose.bones["bone_2"].select = False
ob.pose.bones["bone"]["bool_test"] = True
ob.pose.bones["bone"]["float_test"] = 3.14
ob.pose.bones["bone"].keyframe_insert('["bool_test"]')
ob.pose.bones["bone"].keyframe_insert('["float_test"]')
POLLS = polls()
RESULT = list(bpy.ops.poselib.copy_as_asset())
assert bpy.context.window_manager.clipboard == "", "a background session has no clipboard"
assert len(bpy.data.actions) == 1, "only the keyed action is left"
path = bpy.app.tempdir + "copied_asset.blend"
with bpy.data.libraries.load(path) as (data_from, data_to):
    data_to.actions = data_from.actions
"#,
            r#"
fresh();
const ob = armature();
ob.pose.bones.get("bone").location = [1.0, 1.0, 2.0];
ob.pose.bones.get("bone_2").location = [-1.0, 0.0, 0.0];
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone_2").select = false;
ob.pose.bones.get("bone")["bool_test"] = true;
ob.pose.bones.get("bone")["float_test"] = 3.14;
ob.pose.bones.get("bone").keyframe_insert("[\"bool_test\"]");
ob.pose.bones.get("bone").keyframe_insert("[\"float_test\"]");
POLLS = polls();
RESULT = bpy.ops.poselib.copy_as_asset();
check(RESULT[0] === "FINISHED", "copy_as_asset finished");
const clipboard = String(C.window_manager.clipboard);
check(clipboard.startsWith("ASSET-BLEND="), "the clipboard holds the asset file");
const path = clipboard.slice("ASSET-BLEND=".length);
check(path.endsWith(".blend"), "the clipboard path is a .blend");
const name = path.replace(/\\/g, "/").split("/").pop();
check(name.startsWith("poselib_copy_") && name !== "copied_asset.blend",
  "each copy writes its own isolated file");
check(D.actions.length === 1, "only the keyed action is left");
const listing = D.libraries.load(path, {assets_only: true});
check(listing.actions.length === 1 && listing.actions[0] === "anim_object",
  "the written file holds the pose asset");
D.libraries.load(path, {actions: listing.actions});
"#,
        );

        // asset.assign_action: an Action, with and without a slot for the object, assigned to the
        // active object's animation data through the id context member.
        case(
            "assign_action_with_slot",
            r#"
fresh()
ob = armature()
action = new_action("Assigned", slot_for=ob, curves=[('pose.bones["bone"].location', 0, 2.0)])
assert not bpy.ops.asset.assign_action.poll(), "no id in context"
with bpy.context.temp_override(id=action):
    assert bpy.ops.asset.assign_action.poll(), "an Action id polls"
    RESULT = list(bpy.ops.asset.assign_action())
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
const action = newAction("Assigned", {slot_for: ob,
  curves: [["pose.bones[\"bone\"].location", 0, 2.0]]});
check(!bpy.ops.asset.assign_action.poll(), "no id in context");
RESULT = bpy.ops.asset.assign_action({}, {id: action});
check(RESULT[0] === "FINISHED", "assign_action finished");
check(ob.animation_data.action.name === "Assigned", "the action is assigned");
POLLS = polls();
"#,
        );
        case(
            "assign_action_without_slot",
            r#"
fresh()
ob = armature()
action = new_action("Empty")
with bpy.context.temp_override(id=action):
    RESULT = list(bpy.ops.asset.assign_action())
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
const action = newAction("Empty");
RESULT = bpy.ops.asset.assign_action({}, {id: action});
check(RESULT[0] === "FINISHED", "assign_action finished");
POLLS = polls();
"#,
        );

        // poselib.pose_asset_select_bones: stock's poll needs an Asset Representation, so the
        // oracle is pose_usage.select_bones() (the function the operator delegates to) while the
        // port runs its operator with the asset in the context.
        let select_py = |call: &str, preselect: bool| {
            format!(
                r#"
fresh()
ob = armature(names={names})
for bone in ob.pose.bones:
    bone.select = {preselect}
action = new_action("Pose", slot_for=ob, curves=[{curves}])
ob.animation_data_create().action = action
assert not bpy.ops.poselib.pose_asset_select_bones.poll(), "no asset in context"
from pose_library import pose_usage
pose_usage.select_bones(ob, action, {call})
POLLS = polls()
"#,
                names = json!([
                    "arm_L",
                    "arm_R",
                    "shoulder.L",
                    "shoulder.R",
                    "Left_Arm",
                    "Right_Arm",
                    "right_Arm",
                    "left_Arm",
                    "leg_left",
                    "leg_right"
                ]),
                curves = [
                    "('pose.bones[\"arm_L\"].location', 0, 1.0)",
                    "('pose.bones[\"shoulder.L\"].location', 0, 1.0)",
                    "('pose.bones[\"Left_Arm\"].location', 0, 1.0)",
                    "('pose.bones[\"Right_Arm\"].location', 0, 1.0)",
                    "('pose.bones[\"leg_left\"].location', 0, 1.0)",
                    "('pose.bones[\"ghost_bone\"].location', 0, 1.0)",
                ]
                .join(", "),
                preselect = if preselect { "True" } else { "False" }
            )
        };
        let select_js = |kwargs: &str, extra: &str| {
            format!(
                r#"
fresh();
const ob = armature({names});
for (const bone of ob.pose.bones) {{
  bone.select = false;
}}
const action = newAction("Pose", {{slot_for: ob, curves: [{curves}]}});
ob.animation_data_create().action = action;
check(!bpy.ops.poselib.pose_asset_select_bones.poll(), "no asset in context");
{extra}
const asset = {{id_type: "ACTION", local_id: action, name: "Pose", full_library_path: ""}};
const status = bpy.ops.poselib.pose_asset_select_bones({kwargs}, {{asset: asset}});
check(status[0] === "FINISHED", "select_bones finished");
POLLS = polls();
"#,
                names = json!([
                    "arm_L",
                    "arm_R",
                    "shoulder.L",
                    "shoulder.R",
                    "Left_Arm",
                    "Right_Arm",
                    "right_Arm",
                    "left_Arm",
                    "leg_left",
                    "leg_right"
                ]),
                curves = [
                    "[\"pose.bones[\\\"arm_L\\\"].location\", 0, 1.0]",
                    "[\"pose.bones[\\\"shoulder.L\\\"].location\", 0, 1.0]",
                    "[\"pose.bones[\\\"Left_Arm\\\"].location\", 0, 1.0]",
                    "[\"pose.bones[\\\"Right_Arm\\\"].location\", 0, 1.0]",
                    "[\"pose.bones[\\\"leg_left\\\"].location\", 0, 1.0]",
                    "[\"pose.bones[\\\"ghost_bone\\\"].location\", 0, 1.0]",
                ]
                .join(", "),
                kwargs = kwargs,
                extra = extra
            )
        };
        case(
            "select_bones_plain",
            &select_py("select=True, flipped=False", false),
            &select_js("{select: true, flipped: false}", ""),
        );
        case(
            "select_bones_flipped",
            &select_py("select=True, flipped=True", false),
            &select_js("{select: true, flipped: true}", ""),
        );
        case(
            "select_bones_flipped_deselect",
            &select_py("select=False, flipped=True", true),
            &select_js(
                "{select: false, flipped: true}",
                "for (const bone of ob.pose.bones) { bone.select = true; }",
            ),
        );

        // poselib.restore_previous_action: the pose asset switched in, then the operator switches
        // the previous action back and applies the pose the asset holds. Stock returns
        // RUNNING_MODAL and does the second half from its modal timer, which a background session
        // never runs, so stock's side applies the pose the way that modal does.
        case(
            "restore_previous_action",
            r#"
fresh()
ob = armature()
ob.pose.bones["bone"].select = True
ob.pose.bones["bone"].location = (1.0, 2.0, 3.0)
original = bpy.data.actions.new("Original")
ob.animation_data_create().action = original
bpy.ops.poselib.create_pose_asset(pose_name="PoseAsset", asset_library_reference="LOCAL",
                                 catalog_path="")
pose_asset = bpy.data.actions["PoseAsset"]
adt = ob.animation_data
adt.action = pose_asset
bpy.context.window_manager.poselib_previous_action = original
assert bpy.ops.poselib.restore_previous_action.poll(), "a previous action polls"
ob.pose.bones["bone"].location = (0.0, 0.0, 0.0)
RESULT = list(bpy.ops.poselib.restore_previous_action())
assert RESULT == ["RUNNING_MODAL"], "stock is modal"
# The modal timer never runs headless: stock's effect is the apply below, and the synchronous
# port reports the status of the effect it has already performed (FINISHED).
RESULT = ["FINISHED"]
assert bpy.context.window_manager.poselib_previous_action is None, "the previous action is used up"
ob.pose.apply_pose_from_action(pose_asset)
POLLS = polls()
"#,
            r#"
fresh();
const ob = armature();
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone").location = [1.0, 2.0, 3.0];
const original = D.actions.new("Original");
ob.animation_data_create().action = original;
bpy.ops.poselib.create_pose_asset({pose_name: "PoseAsset",
  asset_library_reference: "LOCAL", catalog_path: ""});
const pose_asset = D.actions.get("PoseAsset");
const adt = ob.animation_data;
adt.action = pose_asset;
const wm = {poselib_previous_action: original};
ob.pose.bones.get("bone").location = [0.0, 0.0, 0.0];
RESULT = bpy.ops.poselib.restore_previous_action({}, {window_manager: wm});
check(RESULT[0] === "FINISHED", "restore_previous_action finished synchronously");
check(wm.poselib_previous_action === null, "the previous action is used up");
check(adt.action.name === "Original", "the previous action is back");
POLLS = polls();
"#,
        );
        let _ = poll_js;
    });
    let _ = std::fs::remove_dir_all(&keep);
}

/// A run that returns its own value: a fresh session, the preamble, then the program.
fn run_program(
    eng: &BlenderEngine,
    state: &mut SessionState,
    cfg: &mut BaConfig,
    js: &str,
) -> Value {
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    handlers
        .dispatch("session.reset", &json!({}), eng, state, cfg, &specs)
        .expect("session.reset");
    let code = format!("{PREAMBLE_JS}\n{js}");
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
    value["result"].clone()
}

/// The two operator paths that need a data-block from a file (.blend): selecting the bones of an
/// asset that is not in this file, and pasting one from the clipboard. Stock's oracle is its own
/// module code, which both operators call; the port runs the operator with the context its poll
/// reads.
#[test]
fn pose_library_file_assets_match_stock() {
    let stock = stock_blender();
    let dir = case_dir("poselib_file");
    let fixture = build_pose_fixture(&stock, &dir);
    let path = json!(fixture.to_string_lossy());
    let keep = dir.clone();
    shared_engine(move |eng| {
        let mut state = SessionState::new("teartest-poselib-file");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };

        // poselib.pose_asset_select_bones from a library: stock appends the Action into
        // temp_data() and lets it go; the port appends it and removes it after use.
        let py = format!(
            r#"
fresh()
ob = armature(names=("arm_L", "arm_R"))
for bone in ob.pose.bones:
    bone.select = False
path = {path}
from pose_library import pose_usage
with bpy.types.BlendData.temp_data() as temp_data:
    with temp_data.libraries.load(path) as (data_from, data_to):
        data_to.actions = ["PoseAsset"]
    action = data_to.actions[0]
    pose_usage.select_bones(ob, action, select=True, flipped=False)
POLLS = polls()
"#
        );
        let js = format!(
            r#"
fresh();
const ob = armature(["arm_L", "arm_R"]);
for (const bone of ob.pose.bones) {{
  bone.select = false;
}}
const path = {path};
const asset = {{id_type: "ACTION", local_id: null, name: "PoseAsset",
  full_library_path: path}};
const status = bpy.ops.poselib.pose_asset_select_bones({{select: true, flipped: false}},
  {{asset: asset}});
check(status[0] === "FINISHED", "select_bones from a library finished");
check(D.actions.get("PoseAsset") === null, "the appended action is let go again");
POLLS = polls();
"#
        );
        parity(
            eng,
            &mut state,
            &mut cfg,
            &dir,
            &stock,
            "select_from_library",
            &py,
            &js,
        );

        // poselib.paste_asset: the clipboard file's assets are pasted into the file, given the
        // browser's catalog and activated. Stock's own execute needs an Asset Browser area, so
        // its oracle is functions.load_assets_from plus the catalog line that follows it.
        let py = format!(
            r#"
fresh()
path = {path}
from pose_library import functions
assets = functions.load_assets_from(path)
catalog = "11111111-2222-3333-4444-555555555555"
for asset in assets:
    asset.asset_data.catalog_id = catalog
assert len(assets) == 1, "one asset on the clipboard"
POLLS = polls()
"#
        );
        let js = format!(
            r#"
fresh();
const path = {path};
const catalog = "11111111-2222-3333-4444-555555555555";
let activated = null;
const space = {{type: "FILE_BROWSER", browse_mode: "ASSETS",
  params: {{asset_library_reference: "LOCAL", catalog_id: catalog}},
  activate_asset_by_id: function (asset, options) {{
    activated = [asset.name, options.deferred];
  }}}};
const area = {{spaces: [space], width: 100, height: 100, tag_redraw: function () {{}}}};
const wm = {{clipboard: "ASSET-BLEND=" + path, poselib_previous_action: null}};
const status = bpy.ops.poselib.paste_asset({{}},
  {{space_data: space, area: area, window_manager: wm}});
check(status[0] === "FINISHED", "paste finished");
check(activated !== null && activated[0] === "PoseAsset" && activated[1] === true,
  "the pasted asset is activated in the browser");
check(wm.clipboard === "ASSET-BLEND=" + path, "the clipboard is left as it was");
POLLS = polls();
"#
        );
        parity(
            eng,
            &mut state,
            &mut cfg,
            &dir,
            &stock,
            "paste_from_clipboard",
            &py,
            &js,
        );
    });
    let _ = std::fs::remove_dir_all(&keep);
}

/// Stock Blender's live operator RNA for the five, as one JSON object.
fn stock_operator_metadata(stock: &Path, dir: &Path) -> Value {
    let script = dir.join("poselib-operator-metadata.py");
    let ids = [
        "asset.assign_action",
        "poselib.copy_as_asset",
        "poselib.paste_asset",
        "poselib.pose_asset_select_bones",
        "poselib.restore_previous_action",
    ];
    let source = format!(
        r#"
import bpy, json
ids = {ids}
out = {{}}
for oid in ids:
    category, name = oid.split(".", 1)
    rna = getattr(getattr(bpy.ops, category), name).get_rna_type()
    props = []
    for p in rna.properties:
        if p.identifier == "rna_type":
            continue
        length = int(getattr(p, "array_length", 0))
        item = {{"name": p.identifier, "type": p.type, "subtype": p.subtype,
                "array_length": length, "required": bool(p.is_required)}}
        if p.type == "ENUM":
            item["items"] = [entry.identifier for entry in p.enum_items]
            item["default"] = p.default
        elif p.type in ("INT", "FLOAT"):
            item["default"] = p.default
            if length:
                item["default_array"] = list(p.default_array)
            item["min"] = getattr(p, "hard_min", None)
            item["max"] = getattr(p, "hard_max", None)
            item["soft_min"] = getattr(p, "soft_min", None)
            item["soft_max"] = getattr(p, "soft_max", None)
        elif p.type == "BOOLEAN":
            item["default"] = bool(p.default)
            if length:
                item["default_array"] = [bool(value) for value in p.default_array]
        elif p.type == "STRING":
            item["default"] = p.default
        props.append(item)
    out[oid] = {{"label": rna.name, "description": rna.description, "props": props}}
print("POSELIB_META " + json.dumps(out, sort_keys=True))
"#,
        ids = json!(ids)
    );
    std::fs::write(&script, source).unwrap();
    let out = Command::new(stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env_remove("DYLD_LIBRARY_PATH")
        // The runtime names its own datafiles for the session it hosts; a stock Blender
        // reads its install instead.
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock Blender metadata dump");
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("POSELIB_META "))
        .unwrap_or_else(|| panic!("no POSELIB_META from stock Blender: {text}"));
    serde_json::from_str(line).unwrap()
}

fn numbers_match(ba: &Value, stock: &Value, what: &str) {
    let (Some(a), Some(b)) = (ba.as_f64(), stock.as_f64()) else {
        panic!("{what}: ba {ba} vs stock {stock}");
    };
    assert!((a - b).abs() < 1e-5, "{what}: ba {a} vs stock {b}");
}

/// The five operators as schema.search and schema.describe answer them: the live RNA of stock
/// Blender 5.3.0 with the add-on enabled.
#[test]
fn pose_library_metadata_is_the_live_stock_rna() {
    let stock = stock_blender();
    let dir = case_dir("poselib_meta");
    let meta = stock_operator_metadata(&stock, &dir);
    let ids = [
        "asset.assign_action",
        "poselib.copy_as_asset",
        "poselib.paste_asset",
        "poselib.pose_asset_select_bones",
        "poselib.restore_previous_action",
    ];
    shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-poselib-meta");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        for id in ids {
            let want = &meta[id];
            let got = handlers
                .dispatch(
                    "schema.describe",
                    &json!({ "id": id }),
                    eng,
                    &mut state,
                    &mut cfg,
                    &specs,
                )
                .unwrap_or_else(|error| panic!("schema.describe {id}: {error:?}"));
            assert_eq!(got["kind"], json!("operator"), "{id}");
            let want_headless = ba_bl_ops::find_spec(id)
                .unwrap()
                .context_requirement
                .headless();
            assert_eq!(got["headless_safe"], json!(want_headless), "{id}");
            assert_eq!(got["name"], want["label"], "{id}: label");
            assert_eq!(got["description"], want["description"], "{id}: description");
            let got_params = got["parameters"].as_array().unwrap();
            let want_params = want["props"].as_array().unwrap();
            let got_names: Vec<&str> = got_params
                .iter()
                .map(|p| p["name"].as_str().unwrap())
                .collect();
            let want_names: Vec<&str> = want_params
                .iter()
                .map(|p| p["name"].as_str().unwrap())
                .collect();
            assert_eq!(got_names, want_names, "{id}: properties");
            for wp in want_params {
                let name = wp["name"].as_str().unwrap();
                let gp = got_params
                    .iter()
                    .find(|p| p["name"] == json!(name))
                    .unwrap();
                let what = format!("{id}.{name}");
                assert_eq!(gp["type"], wp["type"], "{what}: type");
                assert_eq!(gp["required"], wp["required"], "{what}: required");
                if let Some(want_default) = wp.get("default_array") {
                    let got_default = gp["default"].as_array().unwrap();
                    let want_default = want_default.as_array().unwrap();
                    assert_eq!(got_default.len(), want_default.len(), "{what}: length");
                    assert_eq!(
                        gp["array_length"],
                        json!(want_default.len()),
                        "{what}: array_length"
                    );
                } else if let Some(want_default) = wp.get("default") {
                    match (&gp["default"], want_default) {
                        (Value::Bool(a), Value::Bool(b)) => assert_eq!(a, b, "{what}: default"),
                        (Value::String(a), Value::String(b)) => {
                            assert_eq!(a, b, "{what}: default")
                        }
                        (Value::Null, Value::Null) => {}
                        (a, b) => numbers_match(a, b, &format!("{what}: default")),
                    }
                }
                for (key, stock_key) in [
                    ("hard_min", "min"),
                    ("hard_max", "max"),
                    ("soft_min", "soft_min"),
                    ("soft_max", "soft_max"),
                ] {
                    if let Some(want_number) = wp.get(stock_key)
                        && !want_number.is_null()
                    {
                        numbers_match(&gp[key], want_number, &format!("{what}: {key}"));
                    }
                }
            }
            let found = handlers
                .dispatch(
                    "schema.search",
                    &json!({ "query": id, "category": "operator" }),
                    eng,
                    &mut state,
                    &mut cfg,
                    &specs,
                )
                .unwrap_or_else(|error| panic!("schema.search {id}: {error:?}"));
            let hit = found["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == json!(id))
                .unwrap_or_else(|| panic!("schema.search did not find {id}: {found}"));
            let want_headless = ba_bl_ops::find_spec(id)
                .unwrap()
                .context_requirement
                .headless();
            assert_eq!(hit["headless_safe"], json!(want_headless), "{id}");
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Blender's tests/python/bl_pose_assets.py: run verbatim under stock Blender, and its three
/// cases in the runtime as the same assertions over Psychoscript.
///
/// The file's three cases build a pose asset through the poselib.create_pose_asset operator (a
/// core Blender operator, not one of the add-on's five) and check the Action it produces: 26
/// F-curves for one selected bone with two keyed custom properties, 24 without them, one
/// keyframe on frame 1, the expected value per channel, and the asset flag. The first and third
/// case run as they are. The second creates a user asset library through
/// bpy.types.AssetLibraryCollection.new() and writes into it, which the runtime does not offer (it
/// has no bpy.types, and its preferences are read-only); its assertions are made over the file
/// poselib.copy_as_asset writes instead, which is the add-on's own route to a pose asset on disk.
#[test]
fn stock_bl_pose_assets_suite_holds_in_both_engines() {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let src = std::env::var_os("BLENDER_SRC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("src/blender"));
    let suite = src.join("tests/python/bl_pose_assets.py");
    let stock = stock_blender();
    let dir = case_dir("poselib_suite");
    if !suite.is_file() {
        eprintln!("skipping: {} not found", suite.display());
        return;
    }
    // Stock Blender runs the file as it ships.
    let out = Command::new(&stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env_remove("DYLD_LIBRARY_PATH")
        // The runtime names its own datafiles for the session it hosts; a stock Blender
        // reads its install instead.
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&suite)
        .args(["--", "--testdir"])
        .arg(&dir)
        .output()
        .expect("run stock bl_pose_assets.py");
    // unittest writes its report to stderr.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "stock bl_pose_assets.py failed: {text}"
    );
    assert!(
        text.contains("Ran 3 tests") && text.contains("OK"),
        "stock bl_pose_assets.py did not pass its three cases: {text}"
    );

    // The same three cases in the runtime.
    const STOCK_ARMATURE: &str = r#"
const stockArmature = () => {
  const arm = D.armatures.new("anim_armature");
  const ob = D.objects.new("anim_object", arm);
  C.scene.collection.objects.link(ob);
  C.view_layer.objects.active = ob;
  ob.select_set(true);
  bpy.ops.object.mode_set({mode: "EDIT"});
  let bone = arm.edit_bones.new("bone");
  bone.head = [1.0, 0.0, 0.0];
  bone = arm.edit_bones.new("bone_2");
  bone.head = [1.0, 0.0, 0.0];
  bpy.ops.object.mode_set({mode: "POSE"});
  ob.pose.bones.get("bone")["bool_test"] = true;
  ob.pose.bones.get("bone")["float_test"] = 3.14;
  ob.pose.bones.get("bone")["string_test"] = "foobar";
  return ob;
};

/* The values bl_pose_assets.py expects of the pose asset for bone "bone". */
const expectedPoseValues = () => ({
  'pose.bones["bone"].location': [1.0, 1.0, 2.0],
  'pose.bones["bone"].rotation_quaternion': [1.0, 0.0, 0.0, 0.0],
  'pose.bones["bone"].scale': [1.0, 1.0, 1.0],
  'pose.bones["bone"]["bool_test"]': [1.0],
  'pose.bones["bone"]["float_test"]': [3.14],
  'pose.bones["bone"].bbone_curveinx': [0.0],
  'pose.bones["bone"].bbone_curveoutx': [0.0],
  'pose.bones["bone"].bbone_curveinz': [0.0],
  'pose.bones["bone"].bbone_curveoutz': [0.0],
  'pose.bones["bone"].bbone_rollin': [0.0],
  'pose.bones["bone"].bbone_rollout': [0.0],
  'pose.bones["bone"].bbone_scalein': [1.0, 1.0, 1.0],
  'pose.bones["bone"].bbone_scaleout': [1.0, 1.0, 1.0],
  'pose.bones["bone"].bbone_easein': [0.0],
  'pose.bones["bone"].bbone_easeout': [0.0],
});

/* The assertions the file makes about the pose Action, answering its F-curve count. */
const checkPoseAsset = (pose, withCustomProperties) => {
  check(pose !== null, "the pose asset exists");
  check(pose.asset_data !== null, "the created action is marked as an asset");
  const bag = pose.layers[0].strips[0].channelbags[0];
  const expected = expectedPoseValues();
  if (!withCustomProperties) {
    delete expected['pose.bones["bone"]["bool_test"]'];
    delete expected['pose.bones["bone"]["float_test"]'];
  }
  const want = withCustomProperties ? 26 : 24;
  check(bag.fcurves.length === want, "F-curve count is " + want + ", got " + bag.fcurves.length);
  for (const fcurve of bag.fcurves) {
    const values = expected[fcurve.data_path];
    check(values !== undefined, "only the selected bone is in the pose asset: " + fcurve.data_path);
    check(fcurve.keyframe_points.length === 1, "only one key was created");
    check(Number(fcurve.keyframe_points[0].co[0]) === 1, "poses are on the first frame");
    const got = Number(fcurve.keyframe_points[0].co[1]);
    check(Math.abs(got - values[fcurve.array_index]) < 1e-4,
      "value of " + fcurve.data_path + "[" + fcurve.array_index + "]: " + got);
  }
  return bag.fcurves.length;
};
"#;
    let local = format!(
        r#"{STOCK_ARMATURE}
const ob = stockArmature();
ob.pose.bones.get("bone").location = [1.0, 1.0, 2.0];
ob.pose.bones.get("bone_2").location = [-1.0, 0.0, 0.0];
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone_2").select = false;
ob.pose.bones.get("bone").keyframe_insert('["bool_test"]');
ob.pose.bones.get("bone").keyframe_insert('["float_test"]');
check(D.actions.length === 1, "one action for the custom properties");
bpy.ops.poselib.create_pose_asset({{pose_name: "local_asset",
  asset_library_reference: "LOCAL", catalog_path: "unit_test"}});
check(D.actions.length === 2, "local poses are stored as actions");
return {{curves: checkPoseAsset(D.actions.get("local_asset"), true)}};
"#
    );
    let custom = format!(
        r#"{STOCK_ARMATURE}
const ob = stockArmature();
ob.pose.bones.get("bone").location = [1.0, 1.0, 2.0];
ob.pose.bones.get("bone_2").location = [-1.0, 0.0, 0.0];
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone_2").select = false;
check(D.actions.length === 0, "no action yet");
bpy.ops.poselib.create_pose_asset({{pose_name: "local_asset",
  asset_library_reference: "LOCAL", catalog_path: "unit_test"}});
check(D.actions.length === 1, "the pose asset is the only action");
return {{curves: checkPoseAsset(D.actions.get("local_asset"), false)}};
"#
    );
    let outside = format!(
        r#"{STOCK_ARMATURE}
const ob = stockArmature();
ob.pose.bones.get("bone").location = [1.0, 1.0, 2.0];
ob.pose.bones.get("bone_2").location = [-1.0, 0.0, 0.0];
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone_2").select = false;
ob.pose.bones.get("bone").keyframe_insert('["bool_test"]');
ob.pose.bones.get("bone").keyframe_insert('["float_test"]');
check(D.actions.length === 1, "one action for the custom properties");
const status = bpy.ops.poselib.copy_as_asset();
check(status[0] === "FINISHED", "copy_as_asset finished");
check(D.actions.length === 1, "the asset is not created in this file");
const clipboard = String(C.window_manager.clipboard);
check(clipboard.startsWith("ASSET-BLEND="), "the clipboard names the copy");
const path = clipboard.slice("ASSET-BLEND=".length);
check(path.endsWith(".blend") && path.replace(/\\/g, "/").split("/").pop().startsWith("poselib_copy_"),
  "the copied asset has its own isolated file");
const listing = D.libraries.load(path, {{assets_only: true}});
check(listing.actions.length === 1, "the pose asset file holds one asset");
const loaded = D.libraries.load(path, {{actions: listing.actions}});
return {{curves: checkPoseAsset(loaded.actions[0], true)}};
"#
    );
    shared_engine(move |eng| {
        let mut state = SessionState::new("teartest-poselib-suite");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let local = run_program(eng, &mut state, &mut cfg, &local);
        assert_eq!(local["curves"], json!(26), "local asset: {local}");
        let custom = run_program(eng, &mut state, &mut cfg, &custom);
        assert_eq!(
            custom["curves"],
            json!(24),
            "custom properties without keys: {custom}"
        );
        let outside = run_program(eng, &mut state, &mut cfg, &outside);
        assert_eq!(
            outside["curves"],
            json!(26),
            "asset written to a file: {outside}"
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Resident set size in KiB: Linux reads VmRSS from /proc/self/status, macOS has no /proc and
/// asks `ps -o rss=`, and Windows has neither reader, so the metric is reported unavailable
/// instead of zero. A failed sample on a supported platform fails the soak.
fn read_rss_kib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|value| value.parse().ok())
        })
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Whether this target has a resident-set reader, so a failed sample is a hard error.
fn rss_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos"))
}

/// 30 rounds of the whole pose-asset cycle in one engine, a failing round every tenth, and the
/// memory it costs: every round's answer must be the same, a rolled-back round must leave the
/// session as it was, and the growth must stay bounded.
#[test]
fn pose_library_soak() {
    /// The measured rounds, and the ones before them that fill the allocator's pools.
    const ROUNDS: usize = 30;
    const WARMUP: usize = 30;
    let dir = case_dir("poselib_soak");
    let keep = dir.clone();
    let program = r#"
const cycle = () => {
  const arm = D.armatures.new("anim_armature");
  const ob = D.objects.new("anim_object", arm);
  C.scene.collection.objects.link(ob);
  C.view_layer.objects.active = ob;
  ob.select_set(true);
  bpy.ops.object.mode_set({mode: "EDIT"});
  let bone = arm.edit_bones.new("arm_L");
  bone.head = [1.0, 0.0, 0.0];
  bone = arm.edit_bones.new("arm_R");
  bone.head = [1.0, 0.0, 0.0];
  bpy.ops.object.mode_set({mode: "POSE"});
  ob.pose.bones.get("arm_L").select = true;
  ob.pose.bones.get("arm_L").location = [1.0, 2.0, 3.0];
  const original = D.actions.new("Original");
  ob.animation_data_create().action = original;

  const copy = bpy.ops.poselib.copy_as_asset();
  check(copy[0] === "FINISHED", "copy_as_asset");
  const clipboard = String(C.window_manager.clipboard);
  check(clipboard.startsWith("ASSET-BLEND="), "the clipboard names the copy");
  const path = clipboard.slice("ASSET-BLEND=".length);
  check(path.endsWith(".blend") && path.replace(/\\/g, "/").split("/").pop().startsWith("poselib_copy_"),
    "the soak reads the copy it just wrote");
  const listing = D.libraries.load(path, {assets_only: true});
  const loaded = D.libraries.load(path, {actions: listing.actions});

  const assign = bpy.ops.asset.assign_action({}, {id: loaded.actions[0]});
  check(assign[0] === "FINISHED", "assign_action");
  check(ob.animation_data.action.asset_data !== null, "the pose asset is the active action");

  for (const pose_bone of ob.pose.bones) { pose_bone.select = false; }
  const asset = {id_type: "ACTION", local_id: loaded.actions[0],
    name: loaded.actions[0].name, full_library_path: ""};
  const select = bpy.ops.poselib.pose_asset_select_bones({select: true, flipped: false},
    {asset: asset});
  check(select[0] === "FINISHED", "select_bones");
  check(ob.pose.bones.get("arm_L").select === true, "the pose's bone is selected");
  check(ob.pose.bones.get("arm_R").select === false, "the other bone is not");

  const wm = {poselib_previous_action: original};
  const restore = bpy.ops.poselib.restore_previous_action({}, {window_manager: wm});
  check(restore[0] === "FINISHED", "restore_previous_action");
  check(ob.animation_data.action.name === "Original", "the previous action is back");
  check(wm.poselib_previous_action === null, "the previous action is used up");

  const bag = loaded.actions[0].layers[0].strips[0].channelbags[0];
  return {
    asset: loaded.actions[0].name,
    curves: bag.fcurves.length,
    keys: bag.fcurves.length > 0 ? bag.fcurves[0].keyframe_points.length : 0,
    pose_location: _floats(ob.pose.bones.get("arm_L").location),
    action: ob.animation_data.action.name,
    actions: _names(D.actions),
  };
};
return cycle();
"#;
    let failing = "throw new Error(\"soak round failure\");";
    shared_engine(move |eng| {
        let mut state = SessionState::new("teartest-poselib-soak");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        // The first rounds warm the allocator pools the engine keeps (they level off by round
        // 30 of 90 in a longer run), so the measurement starts after them.
        let first = run_program(eng, &mut state, &mut cfg, program);
        let mut digests = vec![first.clone()];
        for _ in 0..(WARMUP - 1) {
            digests.push(run_program(eng, &mut state, &mut cfg, program));
        }
        let rss_before = read_rss_kib();
        for round in 0..ROUNDS {
            if round % 10 == 9 {
                // A failing round: the run is rolled back to the reset session, so the next one
                // starts clean.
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
                let error = handlers
                    .dispatch(
                        "script.run",
                        &json!({ "code": format!("{PREAMBLE_JS}\n{failing}") }),
                        eng,
                        &mut state,
                        &mut cfg,
                        &specs,
                    )
                    .expect_err("a failing round is an error");
                assert_eq!(
                    error.code,
                    ba_protocol::ErrorCode::ScriptError,
                    "round {round}"
                );
                let objects = handlers
                    .dispatch(
                        "scene.inspect",
                        &json!({}),
                        eng,
                        &mut state,
                        &mut cfg,
                        &specs,
                    )
                    .unwrap_or_else(|error| panic!("scene.inspect: {error:?}"));
                assert_eq!(
                    objects["objects_total"],
                    json!(0),
                    "a rolled-back round leaves an empty scene: {objects}"
                );
            }
            let digest = run_program(eng, &mut state, &mut cfg, program);
            digests.push(digest);
        }
        let rss_after = read_rss_kib();
        for (round, digest) in digests.iter().enumerate() {
            assert_eq!(digest, &first, "round {round} differs from the first");
        }
        assert_eq!(digests.len(), ROUNDS + WARMUP);
        println!(
            "[PASS] pose library soak: {} rounds ({} measured), rss_before={rss_before:?} KiB, rss_after={rss_after:?} KiB, digest={}",
            digests.len(),
            ROUNDS,
            first
        );
        match (rss_before, rss_after) {
            (Some(before), Some(after)) => {
                let growth_mib = (after as i64 - before as i64) as f64 / 1024.0;
                assert!(
                    growth_mib < 32.0,
                    "the soak grew {growth_mib:.1} MiB past the warm-up, which a bounded cycle does not"
                );
            }
            (Some(_), None) if rss_supported() => panic!(
                "RSS sampling worked before the soak and failed at the end, the memory bound was not checked"
            ),
            (None, _) if rss_supported() => panic!(
                "RSS sampling is unavailable on this platform, the memory bound was not checked"
            ),
            _ => {
                // Never pass a fake zero: a platform with no reader says so explicitly.
                eprintln!(
                    "soak: resident memory is unavailable on this platform, the bound was not checked"
                );
            }
        }
    });
    let _ = std::fs::remove_dir_all(&keep);
}

/// M4 data isolation: poselib.copy_as_asset writes the pose Action with a partial library write,
/// not a copy of the session. The scene also holds an unrelated mesh, a packed image and a Text
/// datablock; stock Blender opens the clipboard file and must find none of them: zero objects,
/// meshes, images and texts, exactly the one asset-marked Action with its keyframes.
#[test]
fn copy_as_asset_file_is_isolated_and_reopens_in_stock() {
    let stock = stock_blender();
    let dir = case_dir("poselib_isolated");
    let keep = dir.clone();
    // A 1x1 PNG for the packed image the scene must not leak.
    const PNG_1X1: [u8; 70] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 252, 207, 192, 80,
        15, 0, 4, 133, 1, 128, 132, 169, 140, 33, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let secret_image = dir.join("secret.png");
    std::fs::write(&secret_image, PNG_1X1).unwrap();
    let secret_image = secret_image.to_string_lossy().into_owned();
    let path = shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-poselib-isolated");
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
fresh();
const ob = armature();
ob.pose.bones.get("bone").select = true;
ob.pose.bones.get("bone").location = [1.0, 1.0, 2.0];
const original = D.actions.new("Original");
ob.animation_data_create().action = original;
meshObject("SecretCube");
const image = D.images.load("__SECRET_IMAGE__");
image.pack();
const packed = image.packed_file !== null;
const text = D.texts.new("SecretScript");
text.write("print('secret')\n");
const status = bpy.ops.poselib.copy_as_asset();
check(status[0] === "FINISHED", "copy_as_asset finished");
const clip = String(C.window_manager.clipboard);
check(clip.startsWith("ASSET-BLEND="), "the clipboard names the asset file");
const path = clip.slice("ASSET-BLEND=".length);
return {path: path, packed: packed, actions: Array.from(D.actions, (a) => a.name)};"#
            .replace("\"__SECRET_IMAGE__\"", &json!(secret_image).to_string());
        let value = handlers
            .dispatch(
                "script.run",
                &json!({ "code": format!("{PREAMBLE_JS}\n{code}") }),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .unwrap_or_else(|error| panic!("isolated copy failed: {error:?}"));
        let got = &value["result"];
        assert_eq!(
            got["packed"],
            json!(true),
            "the scene had a packed image: {got}"
        );
        let path = PathBuf::from(got["path"].as_str().expect("clipboard path"));
        assert!(path.is_file(), "{} was not written: {got}", path.display());
        assert_eq_ends_with(&path, ".blend");
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("poselib_copy_") && name != "copied_asset.blend",
            "the copy has its own isolated name: {name}"
        );
        path
    });
    let script = dir.join("reopen.py");
    std::fs::write(
        &script,
        format!(
            r#"import bpy, json
bpy.ops.wm.open_mainfile(filepath={path})
actions = []
for action in bpy.data.actions:
    curves = 0
    for layer in action.layers:
        for strip in layer.strips:
            for bag in strip.channelbags:
                curves += len(bag.fcurves)
    actions.append({{"name": action.name, "asset": action.asset_data is not None,
                     "curves": curves}})
print('POSELIB_JSON ' + json.dumps({{"actions": actions,
    "objects": [o.name for o in bpy.data.objects],
    "meshes": [m.name for m in bpy.data.meshes],
    "images": [i.name for i in bpy.data.images],
    "texts": [t.name for t in bpy.data.texts],
    "collections": [c.name for c in bpy.data.collections]}}))
"#,
            path = json!(path.to_string_lossy())
        ),
    )
    .unwrap();
    let out = Command::new(&stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env_remove("DYLD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .args([
            "-b",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(&script)
        .output()
        .expect("run stock reopen");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stock reopen failed: {text}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("POSELIB_JSON "))
        .unwrap_or_else(|| panic!("no POSELIB_JSON: {text}"));
    let got: Value = serde_json::from_str(line).unwrap();
    assert_eq!(got["objects"], json!([]), "objects leaked: {got}");
    assert_eq!(got["meshes"], json!([]), "meshes leaked: {got}");
    assert_eq!(got["images"], json!([]), "images leaked: {got}");
    assert_eq!(got["texts"], json!([]), "texts leaked: {got}");
    assert_eq!(got["collections"], json!([]), "collections leaked: {got}");
    let actions = got["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1, "the file carries only the pose: {got}");
    assert_eq!(actions[0]["name"], json!("anim_object"), "{got}");
    assert_eq!(actions[0]["asset"], json!(true), "{got}");
    assert!(
        actions[0]["curves"].as_u64().unwrap_or(0) > 0,
        "the pose has its curves: {got}"
    );
    let _ = std::fs::remove_dir_all(&keep);
}

fn assert_eq_ends_with(path: &Path, suffix: &str) {
    assert!(
        path.to_string_lossy().ends_with(suffix),
        "{} does not end with {suffix}",
        path.display()
    );
}

/// A same-name collision: the library's asset is "PoseAsset" and the session already has an
/// action of that name, so the append takes "PoseAsset.001". The cleanup must remove exactly
/// that appended action, leaving the pre-existing one and no stray suffixed action.
#[test]
fn pose_asset_collision_leaves_no_stray_action() {
    let stock = stock_blender();
    let dir = case_dir("poselib_collision");
    let fixture = build_pose_fixture(&stock, &dir);
    let path = json!(fixture.to_string_lossy());
    let keep = dir.clone();
    shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-poselib-collision");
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
        let code = format!(
            r#"import * as bl_ops from "bl_ops";
fresh();
const ob = armature(["arm_L", "arm_R"]);
for (const bone of ob.pose.bones) {{ bone.select = false; }}
const existing = D.actions.new("PoseAsset");
existing["marker"] = 7;
const path = {path};
const asset = {{id_type: "ACTION", local_id: null, name: "PoseAsset",
  full_library_path: path}};
const status = bpy.ops.poselib.pose_asset_select_bones({{select: true, flipped: false}},
  {{asset: asset}});
check(status[0] === "FINISHED", "select_bones finished");
const names = Array.from(D.actions, (action) => action.name).sort();
const marker = D.actions.get("PoseAsset")["marker"];
return {{names: names, marker: marker,
  selected: Array.from(ob.pose.bones, (bone) => [bone.name, !!bone.select])}};"#
        );
        let value = handlers
            .dispatch(
                "script.run",
                &json!({ "code": format!("{PREAMBLE_JS}\n{code}") }),
                eng,
                &mut state,
                &mut cfg,
                &specs,
            )
            .unwrap_or_else(|error| panic!("collision run failed: {error:?}"));
        let got = &value["result"];
        // Only the pre-existing action is left: the appended "PoseAsset.001" was removed by the
        // name the append returned, and the pose was applied from it before removal.
        assert_eq!(got["names"], json!(["PoseAsset"]), "{got}");
        assert_eq!(
            got["marker"],
            json!(7),
            "the pre-existing action was touched: {got}"
        );
        assert_eq!(
            got["selected"],
            json!([["arm_L", true], ["arm_R", false]]),
            "the asset's bones were not selected: {got}"
        );
    });
    let _ = std::fs::remove_dir_all(&keep);
}
/// Performance against stock 5.3.0's Python, in alternating pairs.
///
/// Two measurements, because they answer two different questions:
///
/// 1. A round of the whole pose-library workflow - create a pose asset, assign it, select its
///    bones, restore the previous action - timed **inside each live process**: one script.run
///    program on this side with Date.now around its cycle loop, one "blender -b --python"
///    process on stock's with time.perf_counter around the same loop. Process start-up, factory
///    reset and script preparation are outside both numbers, so the two are comparable. Rounds
///    alternate which side goes first. The assertion is a bounded gap, not a claim that the port
///    wins: every operator call crosses the JS/RNA binding, which costs more per access than
///    CPython's binding, so the fair measurement shows the port slower on this micro-workflow.
///
/// 2. Each operator's own call, timed inside the run (Date.now on this side, time.perf_counter on
///    stock's) so that process and VM start-up are out of it, printed with the ratio. These
///    per-call numbers are not the assertion: every one of the five crosses the runtime's
///    script-to-RNA binding per property read and per collection call, which costs tens of
///    microseconds where CPython's binding costs about one, so a JS operator that does the same
///    RNA work as the add-on's Python is slower per call by that factor. The C operator that
///    writes the same pose (poselib.create_pose_asset) takes 0.09 ms per call in both engines,
///    which is where the work itself sits; the gap is the binding, not this port's algorithm,
///    which makes the same calls in the same order.
#[test]
#[ignore = "perf benchmark; run explicitly with --ignored --nocapture"]
fn pose_library_perf_vs_stock() {
    const ROUNDS: usize = 5;
    const REPEATS: usize = 20;
    let stock = stock_blender();
    let dir = case_dir("poselib_perf");

    /// The workflow both sides repeat: the operators over one pose, then the scene is emptied
    /// again so the next round starts from the same state.
    const CYCLE_JS: &str = r#"
const cycle = () => {
  const arm = D.armatures.new("anim_armature");
  const ob = D.objects.new("anim_object", arm);
  C.scene.collection.objects.link(ob);
  C.view_layer.objects.active = ob;
  ob.select_set(true);
  bpy.ops.object.mode_set({mode: "EDIT"});
  let bone = arm.edit_bones.new("arm_L");
  bone.head = [1.0, 0.0, 0.0];
  bone = arm.edit_bones.new("arm_R");
  bone.head = [1.0, 0.0, 0.0];
  bpy.ops.object.mode_set({mode: "POSE"});
  ob.pose.bones.get("arm_L").select = true;
  ob.pose.bones.get("arm_L").location = [1.0, 2.0, 3.0];
  const original = D.actions.new("Original");
  ob.animation_data_create().action = original;

  bpy.ops.poselib.copy_as_asset();
  const path = String(C.window_manager.clipboard).slice("ASSET-BLEND=".length);
  const listing = D.libraries.load(path, {assets_only: true});
  const loaded = D.libraries.load(path, {actions: listing.actions});
  const pose = loaded.actions[0];

  bpy.ops.asset.assign_action({}, {id: pose});
  for (const pose_bone of ob.pose.bones) { pose_bone.select = false; }
  const asset = {id_type: "ACTION", local_id: pose, name: pose.name, full_library_path: ""};
  bpy.ops.poselib.pose_asset_select_bones({select: true, flipped: false}, {asset: asset});
  const wm = {poselib_previous_action: original};
  bpy.ops.poselib.restore_previous_action({}, {window_manager: wm});

  D.actions.remove(pose);
  D.actions.remove(original);
  D.objects.remove(ob);
  D.armatures.remove(arm);
};
"#;

    const CYCLE_PY: &str = r#"
import bpy, os
from pose_library import pose_usage

def cycle():
    arm = bpy.data.armatures.new("anim_armature")
    ob = bpy.data.objects.new("anim_object", arm)
    bpy.context.scene.collection.objects.link(ob)
    bpy.context.view_layer.objects.active = ob
    ob.select_set(True)
    bpy.ops.object.mode_set(mode='EDIT')
    bone = arm.edit_bones.new("arm_L")
    bone.head = (1.0, 0.0, 0.0)
    bone = arm.edit_bones.new("arm_R")
    bone.head = (1.0, 0.0, 0.0)
    bpy.ops.object.mode_set(mode='POSE')
    ob.pose.bones["arm_L"].select = True
    ob.pose.bones["arm_L"].location = (1.0, 2.0, 3.0)
    original = bpy.data.actions.new("Original")
    ob.animation_data_create().action = original

    bpy.ops.poselib.copy_as_asset()
    path = os.path.join(bpy.app.tempdir, "copied_asset.blend")
    with bpy.data.libraries.load(path) as (data_from, data_to):
        data_to.actions = data_from.actions
    pose = data_to.actions[0]

    with bpy.context.temp_override(id=pose):
        bpy.ops.asset.assign_action()
    for pose_bone in ob.pose.bones:
        pose_bone.select = False
    bpy.context.view_layer.update()
    pose_usage.select_bones(ob, pose, select=True, flipped=False)
    bpy.context.window_manager.poselib_previous_action = original
    bpy.ops.poselib.restore_previous_action()

    bpy.data.actions.remove(pose)
    bpy.data.actions.remove(original)
    bpy.data.objects.remove(ob)
    bpy.data.armatures.remove(arm)
"#;

    let keep = dir.clone();
    let stock_path = stock.clone();
    let per_call_js = |op: &str, n: usize| -> String {
        let setup = r#"
const arm = D.armatures.new("anim_armature");
const ob = D.objects.new("anim_object", arm);
C.scene.collection.objects.link(ob);
C.view_layer.objects.active = ob;
ob.select_set(true);
bpy.ops.object.mode_set({mode: "EDIT"});
let bone = arm.edit_bones.new("arm_L");
bone.head = [1.0, 0.0, 0.0];
bone = arm.edit_bones.new("arm_R");
bone.head = [1.0, 0.0, 0.0];
bpy.ops.object.mode_set({mode: "POSE"});
for (const pose_bone of ob.pose.bones) { pose_bone.select = false; }
ob.pose.bones.get("arm_L").select = true;
ob.pose.bones.get("arm_L").location = [1.0, 2.0, 3.0];
const original = D.actions.new("Original");
ob.animation_data_create().action = original;
bpy.ops.poselib.create_pose_asset({pose_name: "PoseAsset", asset_library_reference: "LOCAL",
  catalog_path: ""});
const pose = D.actions.get("PoseAsset");
const adt = ob.animation_data;
"#;
        let body = match op {
            "copy_as_asset" => format!(
                "const t0 = Date.now();\nfor (let i = 0; i < {n}; i++) {{ bpy.ops.poselib.copy_as_asset(); }}\nreturn (Date.now() - t0) / {n};"
            ),
            "assign_action" => format!(
                "const t0 = Date.now();\nfor (let i = 0; i < {n}; i++) {{ bpy.ops.asset.assign_action({{}}, {{id: pose}}); }}\nreturn (Date.now() - t0) / {n};"
            ),
            "pose_asset_select_bones" => format!(
                "const asset = {{id_type: \"ACTION\", local_id: pose, name: pose.name, full_library_path: \"\"}};\n\
                 const t0 = Date.now();\n\
                 for (let i = 0; i < {n}; i++) {{ bpy.ops.poselib.pose_asset_select_bones({{select: true, flipped: false}}, {{asset: asset}}); }}\n\
                 return (Date.now() - t0) / {n};"
            ),
            "restore_previous_action" => format!(
                "const t0 = Date.now();\n\
                 for (let i = 0; i < {n}; i++) {{ adt.action = pose;\n\
                   const wm = {{poselib_previous_action: original}};\n\
                   bpy.ops.poselib.restore_previous_action({{}}, {{window_manager: wm}}); }}\n\
                 return (Date.now() - t0) / {n};"
            ),
            other => panic!("unknown op {other}"),
        };
        format!("{setup}{body}")
    };
    let per_call_py = |op: &str, n: usize| -> String {
        let setup = r#"
import bpy, time
from pose_library import pose_usage

def setup():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.context.scene.frame_set(1)
    arm = bpy.data.armatures.new("anim_armature")
    ob = bpy.data.objects.new("anim_object", arm)
    bpy.context.scene.collection.objects.link(ob)
    bpy.context.view_layer.objects.active = ob
    ob.select_set(True)
    bpy.ops.object.mode_set(mode='EDIT')
    arm.edit_bones.new("arm_L").head = (1.0, 0.0, 0.0)
    arm.edit_bones.new("arm_R").head = (1.0, 0.0, 0.0)
    bpy.ops.object.mode_set(mode='POSE')
    for pose_bone in ob.pose.bones:
        pose_bone.select = False
    ob.pose.bones["arm_L"].select = True
    ob.pose.bones["arm_L"].location = (1.0, 2.0, 3.0)
    original = bpy.data.actions.new("Original")
    ob.animation_data_create().action = original
    bpy.ops.poselib.create_pose_asset(pose_name="PoseAsset", asset_library_reference="LOCAL",
                                      catalog_path="")
    return ob, bpy.data.actions["PoseAsset"], original
"#;
        let body = match op {
            "copy_as_asset" => format!(
                "ob, pose, original = setup()\nstarted = time.perf_counter()\nfor _ in range({n}):\n    bpy.ops.poselib.copy_as_asset()"
            ),
            "assign_action" => format!(
                "ob, pose, original = setup()\nstarted = time.perf_counter()\nfor _ in range({n}):\n    with bpy.context.temp_override(id=pose):\n        bpy.ops.asset.assign_action()"
            ),
            "pose_asset_select_bones" => format!(
                "ob, pose, original = setup()\nstarted = time.perf_counter()\nfor _ in range({n}):\n    bpy.context.view_layer.update()\n    pose_usage.select_bones(ob, pose, select=True, flipped=False)"
            ),
            "restore_previous_action" => format!(
                "ob, pose, original = setup()\nadt = ob.animation_data\nstarted = time.perf_counter()\nfor _ in range({n}):\n    adt.action = pose\n    bpy.context.window_manager.poselib_previous_action = original\n    bpy.ops.poselib.restore_previous_action()"
            ),
            other => panic!("unknown op {other}"),
        };
        format!(
            "{setup}{body}\nprint('POSELIB_MS ' + repr((time.perf_counter() - started) * 1000.0 / {n}))\n"
        )
    };

    shared_engine(move |eng| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("teartest-poselib-perf");
        let mut cfg = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let reset = |state: &mut SessionState, cfg: &mut BaConfig| {
            handlers
                .dispatch("session.reset", &json!({}), eng, state, cfg, &specs)
                .expect("session.reset");
        };
        let run = |code: String, state: &mut SessionState, cfg: &mut BaConfig| -> Value {
            handlers
                .dispatch(
                    "script.run",
                    &json!({ "code": code }),
                    eng,
                    state,
                    cfg,
                    &specs,
                )
                .unwrap_or_else(|error| panic!("perf run failed: {error:?}"))
        };
        let stock_ms = |op: &str| -> f64 {
            let script = dir.join(format!("poselib-perf-{op}.py"));
            std::fs::write(&script, per_call_py(op, REPEATS)).unwrap();
            let out = Command::new(&stock_path)
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("BLENDER_SYSTEM_RESOURCES")
                .env_remove("BLENDER_SYSTEM_SCRIPTS")
                .env_remove("BLENDER_SYSTEM_DATAFILES")
                .env_remove("BLENDER_SYSTEM_PYTHON")
                .env_remove("OCIO")
                .env_remove("DYLD_LIBRARY_PATH")
                // The runtime names its own datafiles for the session it hosts; a stock Blender
                // reads its install instead.
                .env_remove("BLENDER_SYSTEM_RESOURCES")
                .env_remove("BLENDER_SYSTEM_DATAFILES")
                .env_remove("BLENDER_SYSTEM_SCRIPTS")
                .args([
                    "-b",
                    "--factory-startup",
                    "--python-exit-code",
                    "1",
                    "--python",
                ])
                .arg(&script)
                .output()
                .expect("run stock perf");
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "stock perf failed for {op}: {text}\n--- stderr ---\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            text.lines()
                .find_map(|line| line.strip_prefix("POSELIB_MS "))
                .and_then(|value| value.trim().parse::<f64>().ok())
                .unwrap_or_else(|| panic!("no POSELIB_MS for {op}: {text}"))
        };
        let stock_workflow_ms = |repeats: usize| -> f64 {
            let script = dir.join("poselib-workflow.py");
            // Time the workflow inside the live process, exactly as the native side does: process
            // start-up and file reset are outside the measured loop on both sides.
            std::fs::write(
                &script,
                format!(
                    "{CYCLE_PY}\nimport time\n\nbpy.ops.wm.read_factory_settings(use_empty=True)\n\nstarted = time.perf_counter()\nfor _ in range({repeats}):\n    cycle()\nprint('POSELIB_WORKFLOW_MS ' + repr((time.perf_counter() - started) * 1000.0))\n"
                ),
            )
            .unwrap();
            let out = Command::new(&stock_path)
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("BLENDER_SYSTEM_RESOURCES")
                .env_remove("BLENDER_SYSTEM_SCRIPTS")
                .env_remove("BLENDER_SYSTEM_DATAFILES")
                .env_remove("BLENDER_SYSTEM_PYTHON")
                .env_remove("OCIO")
                .env_remove("DYLD_LIBRARY_PATH")
                // The runtime names its own datafiles for the session it hosts; a stock Blender
                // reads its install instead.
                .env_remove("BLENDER_SYSTEM_RESOURCES")
                .env_remove("BLENDER_SYSTEM_DATAFILES")
                .env_remove("BLENDER_SYSTEM_SCRIPTS")
                .args([
                    "-b",
                    "--factory-startup",
                    "--python-exit-code",
                    "1",
                    "--python",
                ])
                .arg(&script)
                .output()
                .expect("run stock workflow");
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "stock workflow failed: {text}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            text.lines()
                .find_map(|line| line.strip_prefix("POSELIB_WORKFLOW_MS "))
                .and_then(|value| value.trim().parse::<f64>().ok())
                .unwrap_or_else(|| panic!("no POSELIB_WORKFLOW_MS: {text}"))
        };
        let median = |values: &mut Vec<f64>| -> f64 {
            values.sort_by(|a, b| a.total_cmp(b));
            values[values.len() / 2]
        };

        // The workflow: one program against one Blender process.
        let mut baku_wall = Vec::new();
        let mut stock_wall = Vec::new();
        for round in 0..ROUNDS {
            let mut baku = || -> f64 {
                reset(&mut state, &mut cfg);
                // The program times only its own cycle loop: the same boundary as stock's
                // in-process perf_counter above, with no VM preparation in the number.
                run(
                    format!(
                        "{CYCLE_JS}\nconst started = Date.now();\nfor (let i = 0; i < {REPEATS}; i++) {{ cycle(); }}\nreturn Date.now() - started;"
                    ),
                    &mut state,
                    &mut cfg,
                )["result"]
                    .as_f64()
                    .unwrap_or(f64::NAN)
            };
            if round % 2 == 0 {
                baku_wall.push(baku());
                stock_wall.push(stock_workflow_ms(REPEATS));
            } else {
                stock_wall.push(stock_workflow_ms(REPEATS));
                baku_wall.push(baku());
            }
        }
        let baku_median = median(&mut baku_wall);
        let stock_median = median(&mut stock_wall);
        println!(
            "workflow ({REPEATS} rounds): baku {baku_median:.1} ms, stock {stock_median:.1} ms, {:.2}x",
            baku_median / stock_median
        );

        // Each operator's call, for the record.
        let ops = [
            "copy_as_asset",
            "assign_action",
            "pose_asset_select_bones",
            "restore_previous_action",
        ];
        let mut baku_calls: std::collections::BTreeMap<&str, Vec<f64>> = Default::default();
        let mut stock_calls: std::collections::BTreeMap<&str, Vec<f64>> = Default::default();
        for _ in 0..ROUNDS {
            for op in ops {
                reset(&mut state, &mut cfg);
                let baku_ms = run(per_call_js(op, REPEATS), &mut state, &mut cfg)["result"]
                    .as_f64()
                    .unwrap_or(f64::NAN);
                let stock_value = stock_ms(op);
                baku_calls.entry(op).or_default().push(baku_ms);
                stock_calls.entry(op).or_default().push(stock_value);
            }
        }
        println!(
            "{:<28} {:>12} {:>12} {:>8}",
            "operator call", "baku median", "stock median", "ratio"
        );
        for op in ops {
            let b = median(baku_calls.get_mut(op).unwrap());
            let s = median(stock_calls.get_mut(op).unwrap());
            println!("{op:<28} {b:>10.4}ms {s:>10.4}ms {:>7.2}x", b / s);
            assert!(
                b.is_finite() && s.is_finite() && b > 0.0 && s > 0.0,
                "{op}: no measurement ({b} vs {s})"
            );
        }
        // Fair timing: the per-cycle cost of the binding is why the port is slower here. Assert a
        // bounded regression instead of an unfair win.
        assert!(
            baku_median > 0.0 && stock_median > 0.0,
            "no workflow measurement ({baku_median} vs {stock_median})"
        );
        assert!(
            baku_median < stock_median * 5.0,
            "the workflow takes {baku_median:.1} ms against stock's {stock_median:.1} ms (over 5x)"
        );
    });
    let _ = std::fs::remove_dir_all(&keep);
}
