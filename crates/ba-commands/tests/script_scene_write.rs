//! Which calls a script run keeps its pre-run state for: every command a program can call, and
//! every script function, checked against what it does. A call whose spec says it changes the
//! scene (scene_write, for its parameters) is rolled back when the program then fails, and the
//! scene is as it was; a call that says it does not keeps no copy (a run of only it reports no
//! `changed`), and after a no-op write that makes the run digest the scene, `changed` shows
//! nothing it did. camera.fit with and without apply is the case the two sides meet on.
//! GPU-free, on the shared engine.
#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeSet;

struct Session<'a> {
    eng: &'a BlenderEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a BlenderEngine, name: &str) -> Self {
        Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(name),
            cfg: BaConfig::default(),
        }
    }

    fn call(&mut self, cmd: &str, params: Value) -> Result<Value, CommandError> {
        self.handlers.dispatch(
            cmd,
            &params,
            self.eng,
            &mut self.state,
            &mut self.cfg,
            &self.specs,
        )
    }

    fn ok(&mut self, cmd: &str, params: Value) -> Value {
        self.call(cmd, params.clone())
            .unwrap_or_else(|e| panic!("{cmd} {params} failed: {e:?}"))
    }

    fn run(&mut self, code: &str) -> Result<Value, CommandError> {
        self.call("script.run", json!({"code": code}))
    }
}

/// A small scene with something for every command: a cube with a material, a mesh with a vertex
/// group, a cloth plane, a camera and a light; Cycles on the CPU at a few pixels.
const SCENE: &str = r#"const s = C.scene;
s.render.engine = "CYCLES"; s.cycles.samples = 1; s.cycles.device = "CPU";
s.render.resolution_x = 32; s.render.resolution_y = 24; s.render.resolution_percentage = 100;
s.frame_start = 1; s.frame_end = 2;
const mesh = (name, verts, faces, loc) => {
  const me = D.meshes.new(name); me.from_pydata(verts, [], faces);
  const ob = D.objects.new(name, me); s.collection.objects.link(ob); ob.location = loc; return ob;
};
const cube = mesh("Cube", [[-1, -1, -1], [1, -1, -1], [1, 1, -1], [-1, 1, -1], [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]],
  [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]], [0, 0, 0]);
cube.data.materials.append(D.materials.new("Paint"));
D.images.new("Bake", 4, 4);
const skin = mesh("Skin", [[0, 0, 0], [1, 0, 0], [0, 1, 0]], [[0, 1, 2]], [3, 0, 0]);
skin.vertex_groups.new({name: "spine"});
const cloth = mesh("Cloth", [[-1, -1, 0], [1, -1, 0], [1, 1, 0], [-1, 1, 0]], [[0, 1, 2, 3]], [0, 0, 3]);
cloth.modifiers.new("Cloth", "CLOTH");
const cam = D.objects.new("Camera", D.cameras.new("Camera")); s.collection.objects.link(cam);
cam.location = [7, -7, 5]; cam.rotation_euler = [1.1, 0, 0.785]; s.camera = cam;
const sun = D.objects.new("Sun", D.lights.new("Sun", "SUN")); s.collection.objects.link(sun);
C.view_layer.update();
return 0;"#;

/// What the scene holds, to compare before and after a rolled-back run.
const FINGERPRINT: &str = r#"const r = (v) => v.toArray().map((x) => Math.round(x * 1e5) / 1e5);
const objects = [];
for (const o of D.objects) {
  objects.push([o.name, o.type, r(o.matrix_world), o.data ? o.data.name : null,
    o.type === "MESH" ? o.data.vertices.length : 0, o.type === "CAMERA" ? o.data.lens : 0,
    [...o.modifiers].map((m) => m.name), [...o.vertex_groups].map((g) => g.name)]);
}
const names = (c) => [...c].map((d) => d.name).sort();
return {file: D.filepath, frame: C.scene.frame_current, camera: C.scene.camera ? C.scene.camera.name : null,
  objects: objects.sort(), meshes: names(D.meshes), materials: names(D.materials), cameras: names(D.cameras),
  collections: names(D.collections)};"#;

/// Whether every count in a run's `changed` is zero: nothing added, changed or removed.
fn nothing_changed(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.values().all(nothing_changed),
        _ => true,
    }
}

#[test]
fn a_script_run_keeps_its_pre_run_state_exactly_for_the_calls_that_change_the_scene() {
    shared_engine(|eng| {
        let dir = std::env::temp_dir().join(format!("ba_scene_write_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let mut s = Session::new(eng, "teartest-scene-write");
        // A library to read and load from, and the scene file session.open reopens.
        s.ok("session.reset", json!({}));
        s.ok("script.run", json!({"code": SCENE}));
        s.ok(
            "script.run",
            json!({"code": "const o = D.objects.new('LibObj', D.meshes.new('LibMesh')); C.scene.collection.objects.link(o); o.asset_mark(); return 0;"}),
        );
        s.ok("session.save", json!({"path": path("library.blend")}));
        let config_log_level = s.ok("config.get", json!({}))["config"]["log_level"].clone();
        let cube = |extra: Value| {
            let mut p = json!({"objects": ["Cube"]});
            p.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            p
        };
        // Every command a program can call (all but script.run and job.*), with parameters
        // that work on SCENE, and every script function, as the program calls it.
        let mut cases: Vec<(&str, Value, String)> = Vec::new();
        let mut command = |name: &'static str, params: Value| {
            let (category, short) = name.split_once('.').unwrap();
            let js = format!("await ba.{category}.{short}({params});");
            cases.push((name, params, js));
        };
        command("asset.catalog", json!({"path": path("library.blend")}));
        command(
            "asset.export",
            json!({"path": path("cube.glb"), "format": "GLB", "objects": ["Cube"]}),
        );
        command(
            "asset.export",
            json!({"path": path("cube.fbx"), "format": "FBX", "objects": ["Cube"]}),
        );
        s.ok(
            "asset.export",
            json!({"path":path("base.glb"),"objects":["Cube"]}),
        );
        command("asset.import", json!({"path":path("base.glb")}));
        command("asset.library", json!({"path": path("library.blend")}));
        command(
            "asset.load",
            json!({"path": path("library.blend"), "datablocks": {"objects": ["LibObj"]}}),
        );
        command("bake.clear", json!({"kind": "CLOTH", "objects": ["Cloth"]}));
        command(
            "bake.physics",
            json!({"kind": "CLOTH", "objects": ["Cloth"], "frame_start": 1, "frame_end": 2}),
        );
        command("camera.fit", cube(json!({})));
        command("camera.fit", cube(json!({"apply": true})));
        command("camera.project", cube(json!({})));
        command("config.get", json!({}));
        command(
            "config.set",
            json!({"log_level": config_log_level, "persist": false}),
        );
        command(
            "image.save",
            json!({"image": "Bake", "path": path("bake.png")}),
        );
        command(
            "mesh.bmesh_ops",
            json!({"object": "Cube", "ops": [{"op": "subdivide", "cuts": 1}]}),
        );
        command(
            "render.contact_sheet",
            json!({"frames": [1], "path": path("sheet.png"), "device": "CPU"}),
        );
        command(
            "render.frame",
            json!({"path": path("frame.png"), "device": "CPU"}),
        );
        command(
            "render.sequence",
            json!({"frame_start": 1, "frame_end": 1, "out_dir": path("seq"), "device": "CPU"}),
        );
        command("scene.inspect", json!({}));
        command("scene.object_inspect", json!({"name": "Cube"}));
        command("scene.overlaps", json!({}));
        command("scene.validate", json!({}));
        command("schema.describe", json!({"id": "ShaderNodeBsdfPrincipled"}));
        command("schema.search", json!({"query": "Principled"}));
        command("session.info", json!({}));
        command("session.open", json!({"path": path("library.blend")}));
        command("session.ping", json!({}));
        command("session.reset", json!({}));
        command("session.save", json!({"path": path("saved.blend")}));
        command("session.shutdown", json!({}));
        command("snapshot.diff", json!({"name": "base"}));
        command("snapshot.restore", json!({"name": "base"}));
        command("snapshot.save", json!({"name": "probe"}));
        cases.push((
            "bulk.mesh_upload",
            Value::Null,
            "bulk.mesh_upload({object: 'Tri', positions: new Float32Array([0, 0, 0, 1, 0, 0, 0, 1, 0]), face_sizes: new Int32Array([3]), face_vertices: new Int32Array([0, 1, 2])});".into(),
        ));
        cases.push((
            "bulk.mesh_read",
            Value::Null,
            "bulk.mesh_read({object: 'Skin'});".into(),
        ));
        cases.push((
            "bulk.vertex_groups",
            Value::Null,
            "bulk.vertex_groups({object: 'Skin', groups: [{name: 'spine', weights: new Float32Array(3)}]});".into(),
        ));
        cases.push((
            "bulk.vertex_group_weights",
            Value::Null,
            "bulk.vertex_group_weights({object: 'Skin', groups: ['spine']});".into(),
        ));

        // The cases cover every callable command and script function.
        let callable: BTreeSet<String> = s
            .specs
            .names()
            .into_iter()
            .filter(|n| n != "script.run" && !n.starts_with("job."))
            .chain(
                ba_spec::specs::script_functions()
                    .into_iter()
                    .map(|f| f.name),
            )
            .collect();
        let covered: BTreeSet<String> = cases.iter().map(|c| c.0.to_string()).collect();
        assert_eq!(covered, callable, "a case for every callable command");

        let fresh = |s: &mut Session| {
            s.ok("session.reset", json!({}));
            s.ok("script.run", json!({"code": SCENE}));
            s.ok("snapshot.save", json!({"name": "base"}));
            s.state.shutdown_requested = false;
            s.ok("script.run", json!({"code": FINGERPRINT}))["result"].take()
        };
        let mut failures = Vec::new();
        for (name, params, js) in &cases {
            let spec = s
                .specs
                .get(name)
                .or_else(|| s.specs.script_function(name))
                .unwrap();
            let writes = spec.writes_scene(params);
            let label = format!("{name} {params}");
            // Alone in a run: a copy is kept (and `changed` reported) exactly when it writes.
            fresh(&mut s);
            match s.run(&format!("{js} return 0;")) {
                Ok(out) => {
                    if out.get("changed").is_some() != writes {
                        failures.push(format!(
                            "{label}: scene_write says {writes}, the run kept a copy: {}",
                            out.get("changed").is_some()
                        ));
                    }
                }
                Err(e) => failures.push(format!("{label}: failed alone: {e:?}")),
            }
            if writes {
                // Then the program fails: the run is rolled back to the scene before it.
                let before = fresh(&mut s);
                match s.run(&format!("{js} throw new Error('probe');")) {
                    Ok(_) => failures.push(format!("{label}: the throwing run succeeded")),
                    Err(e) => {
                        let details = e.details.clone().unwrap_or_default();
                        let after =
                            s.ok("script.run", json!({"code": FINGERPRINT}))["result"].take();
                        if details["rolled_back"] != json!(true) || after != before {
                            failures.push(format!(
                                "{label}: not rolled back ({}): {before} -> {after}",
                                details["rolled_back"]
                            ));
                        }
                    }
                }
            } else {
                // After a no-op write the run digests the scene: the call changed nothing in it.
                fresh(&mut s);
                match s.run(&format!(
                    "C.scene.frame_current = C.scene.frame_current; {js} return 0;"
                )) {
                    Ok(out) => {
                        if !nothing_changed(&out["changed"]) {
                            failures.push(format!(
                                "{label}: says it does not change the scene, but changed {}",
                                out["changed"]
                            ));
                        }
                    }
                    Err(e) => failures.push(format!("{label}: failed after a write: {e:?}")),
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}
