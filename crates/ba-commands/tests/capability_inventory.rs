//! Capability inventory: every creative production domain, reached only through script.run
//! (D, C, bpy.ops, D.libraries, bulk.*) and the kept commands: no object.*, material.*,
//! modifier.*, constraint.*, light.configure, camera.configure, world.configure, nodegraph.*,
//! geonodes.*, compositor.*, marker.*, armature.*, rig.*, mesh.from_data,
//! mesh.vertex_groups, render.configure, rna.*, ops.call, python.*, addon.*, pool.*,
//! snapshot.list, snapshot.branch, config.reset, object.drop or scene.raycast.
//!
//! Each test asserts real Blender state (evaluated geometry, stored RNA, written files), not
//! that a command answered. GPU-free: renders are Cycles CPU and tiny.
#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};

struct Session<'a> {
    eng: &'a BlenderEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a BlenderEngine, name: &str) -> Self {
        let mut session = Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(name),
            cfg: BaConfig::default(),
        };
        session.ok("session.reset", json!({}));
        session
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

    /// The program's result; the run succeeded.
    fn run(&mut self, code: &str) -> Value {
        self.ok("script.run", json!({"code": code}))["result"].take()
    }

    /// [`Session::run`] with the program's `params` global.
    fn run_with(&mut self, code: &str, params: Value) -> Value {
        self.ok("script.run", json!({"code": code, "params": params}))["result"].take()
    }
}

fn nums(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {value}"))
        .iter()
        .map(|item| {
            item.as_f64()
                .unwrap_or_else(|| panic!("not a number: {item}"))
        })
        .collect()
}

fn number(value: &Value, what: &str) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("{what} is not a number: {value}"))
}

fn text<'v>(value: &'v Value, what: &'v str) -> &'v str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is not a string: {value}"))
}

fn close_to(value: &Value, expected: f64, what: &str) {
    let got = number(value, what);
    assert!(
        (got - expected).abs() <= 1e-3 * expected.abs().max(1.0),
        "{what}: expected {expected}, got {got} ({value})"
    );
}

fn array_close(value: &Value, expected: &[f64], what: &str) {
    let got = nums(value);
    assert_eq!(got.len(), expected.len(), "{what}: {value}");
    for (index, (got, expected)) in got.iter().zip(expected).enumerate() {
        assert!(
            (got - expected).abs() <= 1e-3 * expected.abs().max(1.0),
            "{what}[{index}]: expected {expected}, got {got} ({value})"
        );
    }
}

fn temp_root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("ba_cap_{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

// ---------------------------------------------------------------- 1. modelling

#[test]
fn modelling_primitives_meshes_uv_modifiers_and_curves() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-modelling");
        let out = s.run(
            r#"
            const out = {};
            await bpy.ops.mesh.primitive_cube_add({size: 2});
            const cube = D.objects["Cube"];
            out.primitive = [cube.data.vertices.length, cube.data.edges.length,
                             cube.data.polygons.length, cube.data.loops.length];

            // A UV layer written through foreach_set and read back.
            const uv = cube.data.uv_layers.new({name: "UvCheck"});
            const loops = cube.data.loops.length;
            const uvs = new Float32Array(loops * 2);
            for (let i = 0; i < loops; i++) { uvs[i * 2] = i / 100; uvs[i * 2 + 1] = (i % 4) / 10; }
            uv.data.foreach_set("uv", uvs);
            const read = new Float32Array(loops * 2);
            uv.data.foreach_get("uv", read);
            out.uv = [uv.name, Array.from(read)];

            // Mesh.from_pydata.
            const tri = D.meshes.new("TriMe");
            tri.from_pydata([[0, 0, 0], [2, 0, 0], [0, 3, 0]], [], [[0, 1, 2]]);
            const triCo = new Float32Array(9);
            tri.vertices.foreach_get("co", triCo);
            out.tri = [tri.vertices.length, tri.edges.length, tri.polygons.length,
                       Array.from(triCo), Array.from(tri.polygons.get(0).vertices)];

            // bulk.mesh_upload.
            const bulkMe = D.meshes.new("BulkMe");
            const bulkOb = D.objects.new("Bulk", bulkMe);
            C.scene.collection.objects.link(bulkOb);
            const positions = new Float32Array([-1,-1,-1, 1,-1,-1, 1,1,-1, -1,1,-1,
                                                -1,-1,1, 1,-1,1, 1,1,1, -1,1,1]);
            const uploaded = await bulk.mesh_upload({
              object: "Bulk",
              positions,
              face_vertices: new Int32Array([0,1,2,3, 4,7,6,5, 0,4,5,1, 1,5,6,2, 2,6,7,3, 3,7,4,0]),
              face_sizes: new Int32Array([4,4,4,4,4,4]),
              smooth: false,
            });
            const bulkCo = new Float32Array(24);
            bulkMe.vertices.foreach_get("co", bulkCo);
            out.bulk = [uploaded.vertices, uploaded.polygons, Array.from(bulkCo).slice(0, 3)];

            // Destructive bmesh bevel through the kept mesh.bmesh_ops command.
            out.bevel = await ba.mesh.bmesh_ops({
              object: "Cube", ops: [{op: "bevel", offset: 0.05, segments: 1}],
            });

            // A modifier applied and a second one removed.
            const sharp = bulkOb.modifiers.new("Sharp", "BEVEL");
            sharp.width = 0.05;
            sharp.segments = 1;
            const applied = await bpy.ops.object.modifier_apply({modifier: "Sharp"}, {object: bulkOb});
            out.modifier = [applied, bulkOb.modifiers.length, bulkOb.data.vertices.length, bulkOb.data.polygons.length];
            const smooth = bulkOb.modifiers.new("Smooth", "SUBSURF");
            smooth.levels = 1;
            bulkOb.modifiers.remove(smooth);
            out.modifier.push(bulkOb.modifiers.length);

            // Duplicate with its own mesh data.
            const dup = cube.copy();
            dup.name = "CubeDup";
            dup.data = cube.data.copy();
            dup.data.name = "CubeDupMe";
            C.scene.collection.objects.link(dup);
            out.dup = [dup.name, dup.data.name, dup.data === cube.data,
                       dup.data.vertices.length === cube.data.vertices.length];

            // Join two objects into the active one.
            const jamesh = D.meshes.new("JoinAMe");
            jamesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
                               [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const ja = D.objects.new("JoinA", jamesh);
            C.scene.collection.objects.link(ja);
            const jbmesh = D.meshes.new("JoinBMe");
            jbmesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
                               [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const jb = D.objects.new("JoinB", jbmesh);
            C.scene.collection.objects.link(jb);
            jb.location = [3, 0, 0];
            for (const object of D.objects) { object.select_set(false); }
            ja.select_set(true);
            jb.select_set(true);
            C.view_layer.objects.active = ja;
            const joined = await bpy.ops.object.join({}, {object: ja});
            out.join = [joined, D.objects.get("JoinB") === null, ja.data.vertices.length];

            // Delete and purge the orphaned mesh.
            const orphanMe = D.meshes.new("OrphanMe");
            const orphanOb = D.objects.new("OrphanOb", orphanMe);
            C.scene.collection.objects.link(orphanOb);
            for (const object of D.objects) { object.select_set(false); }
            orphanOb.select_set(true);
            C.view_layer.objects.active = orphanOb;
            const deleted = await bpy.ops.object.delete({}, {object: orphanOb});
            const purged = await bpy.ops.outliner.orphans_purge(
                {do_local_ids: true, do_linked_ids: true, do_recursive: true});
            out.orphan = [deleted, purged, D.objects.get("OrphanOb") === null, D.meshes.get("OrphanMe") === null];

            // Collection membership and parenting.
            const props = D.collections.new("Props");
            C.scene.collection.children.link(props);
            const child = D.objects.new("Child", null);
            props.objects.link(child);
            const parent = D.objects.new("Parent", null);
            C.scene.collection.objects.link(parent);
            child.parent = parent;
            out.parent = [child.parent.name, props.objects.length, C.scene.collection.children.get("Props").name];

            // A Font curve and a Bezier spline.
            const title = D.curves.new("Title", "FONT");
            title.body = "Hello";
            title.size = 0.5;
            const titleOb = D.objects.new("Title", title);
            C.scene.collection.objects.link(titleOb);
            out.font = [titleOb.type, title.body, title.size];

            const bezier = D.curves.new("Bezier", "CURVE");
            bezier.dimensions = "3D";
            const spline = bezier.splines.new("BEZIER");
            spline.bezier_points.add(2);
            const coords = [[0, 0, 0], [1, 1, 0], [2, 0, 0]];
            for (let i = 0; i < 3; i++) {
              const point = spline.bezier_points.get(i);
              point.handle_left_type = "AUTO";
              point.handle_right_type = "AUTO";
              point.co = coords[i];
            }
            C.scene.collection.objects.link(D.objects.new("Bezier", bezier));
            out.bezier = [spline.type, spline.bezier_points.length,
                          spline.bezier_points.get(1).co.toArray(),
                          spline.bezier_points.get(0).handle_left_type];
            return out;
            "#,
        );

        assert_eq!(
            nums(&out["primitive"]),
            [8.0, 12.0, 6.0, 24.0],
            "primitive cube: {out}"
        );
        assert_eq!(text(&out["uv"][0], "uv layer"), "UvCheck", "{out}");
        let uv = nums(&out["uv"][1]);
        assert_eq!(uv.len(), 48, "{out}");
        array_close(&json!(uv[..4]), &[0.0, 0.0, 0.01, 0.1], "uv values");
        assert_eq!(number(&out["tri"][0], "tri vertices"), 3.0, "{out}");
        assert_eq!(number(&out["tri"][1], "tri edges"), 3.0, "{out}");
        assert_eq!(number(&out["tri"][2], "tri polygons"), 1.0, "{out}");
        array_close(
            &out["tri"][3],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 0.0],
            "from_pydata co",
        );
        assert_eq!(nums(&out["tri"][4]), [0.0, 1.0, 2.0], "{out}");
        assert_eq!(number(&out["bulk"][0], "bulk vertices"), 8.0, "{out}");
        assert_eq!(number(&out["bulk"][1], "bulk polygons"), 6.0, "{out}");
        array_close(&out["bulk"][2], &[-1.0, -1.0, -1.0], "bulk positions");
        assert_eq!(out["bevel"]["ops_applied"], json!(["bevel"]), "{out}");
        assert!(
            number(&out["bevel"]["vertices"], "bevel vertices") > 8.0
                && number(&out["bevel"]["polygons"], "bevel polygons") > 6.0,
            "bmesh bevel changed the mesh: {out}"
        );
        assert_eq!(
            out["modifier"][0],
            json!(["FINISHED"]),
            "modifier_apply result: {out}"
        );
        assert_eq!(
            number(&out["modifier"][1], "modifiers after apply"),
            0.0,
            "{out}"
        );
        assert_eq!(
            number(&out["modifier"][2], "beveled vertices"),
            24.0,
            "{out}"
        );
        assert_eq!(
            number(&out["modifier"][3], "beveled polygons"),
            26.0,
            "{out}"
        );
        assert_eq!(
            number(&out["modifier"][4], "modifiers after remove"),
            0.0,
            "{out}"
        );
        assert_eq!(text(&out["dup"][0], "dup name"), "CubeDup", "{out}");
        assert_eq!(text(&out["dup"][1], "dup data"), "CubeDupMe", "{out}");
        assert_eq!(
            out["dup"][2],
            json!(false),
            "duplicate shares its mesh: {out}"
        );
        assert_eq!(out["dup"][3], json!(true), "{out}");
        assert_eq!(out["join"][0], json!(["FINISHED"]), "join result: {out}");
        assert_eq!(out["join"][1], json!(true), "JoinB joined away: {out}");
        assert_eq!(number(&out["join"][2], "join vertices"), 16.0, "{out}");
        assert_eq!(out["orphan"][0], json!(["FINISHED"]), "delete: {out}");
        assert_eq!(out["orphan"][1], json!(["FINISHED"]), "purge: {out}");
        assert_eq!(out["orphan"][2], json!(true), "object deleted: {out}");
        assert_eq!(out["orphan"][3], json!(true), "orphan mesh purged: {out}");
        assert_eq!(
            number(&out["parent"][1], "collection objects"),
            1.0,
            "{out}"
        );
        assert_eq!(text(&out["parent"][0], "parent"), "Parent", "{out}");
        assert_eq!(text(&out["parent"][2], "collection"), "Props", "{out}");
        assert_eq!(text(&out["font"][0], "font object type"), "FONT", "{out}");
        assert_eq!(text(&out["font"][1], "font body"), "Hello", "{out}");
        close_to(&out["font"][2], 0.5, "font size");
        assert_eq!(text(&out["bezier"][0], "spline type"), "BEZIER", "{out}");
        assert_eq!(number(&out["bezier"][1], "bezier points"), 3.0, "{out}");
        array_close(&out["bezier"][2], &[1.0, 1.0, 0.0], "bezier co");
        assert_eq!(text(&out["bezier"][3], "bezier handle"), "AUTO", "{out}");
    });
}

// ---------------------------------------------------------------- 2. rigging

#[test]
fn rigging_armature_bones_pose_weights_and_controls() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-rigging");
        let out = s.run(
            r#"
            const armature = D.armatures.new("Arm");
            const rig = D.objects.new("Rig", armature);
            C.scene.collection.objects.link(rig);
            C.view_layer.objects.active = rig;
            rig.select_set(true);
            await bpy.ops.object.mode_set({mode: "EDIT"}, {object: rig});
            const root = armature.edit_bones.new("Root");
            root.head = [0, 0, 0];
            root.tail = [0, 0, 1];
            const child = armature.edit_bones.new("Child");
            child.head = [0, 0, 1];
            child.tail = [0, 0, 2];
            child.parent = root;
            child.use_connect = true;
            await bpy.ops.object.mode_set({mode: "OBJECT"}, {object: rig});

            const pose = rig.pose.bones.get("Child");
            pose.rotation_mode = "XYZ";
            pose.rotation_euler = [0.3, 0, 0];
            pose.location = [0.1, 0, 0];

            const mesh = D.meshes.new("SkinMe");
            mesh.from_pydata([[0, 0, 0], [0, 0, 1], [0, 0, 2]], [], [[0, 1, 2]]);
            const skin = D.objects.new("Skin", mesh);
            C.scene.collection.objects.link(skin);
            skin.vertex_groups.new({name: "Root"});
            skin.vertex_groups.new({name: "Child"});
            const written = bulk.vertex_groups({object: "Skin", groups: [
              {name: "Root", weights: new Float32Array([1, 0.5, 0])},
              {name: "Child", weights: new Float32Array([0, 0.5, 1])},
            ]});
            const weights = bulk.vertex_group_weights({object: "Skin"});
            const modifier = skin.modifiers.new("Armature", "ARMATURE");
            modifier.object = rig;
            skin.parent = rig;

            const control = D.objects.new("Ctrl", null);
            C.scene.collection.objects.link(control);
            control["amount"] = 0.5;
            control.id_properties_ui("amount").update({
              min: 0, max: 2, soft_min: 0.1, soft_max: 1.5, default: 0.5, description: "Drive amount",
            });
            const ui = control.id_properties_ui("amount").as_dict();

            const bones = (await ba.scene.object_inspect({objects: ["Rig"], frames: [1], bones: true}))
                            .frames[0].objects[0].bones.map((bone) => [bone.name, bone.head, bone.tail]);
            return {
              bones: [armature.bones.length, armature.bones.get("Child").parent.name,
                      armature.bones.get("Child").use_connect, bones],
              pose: [pose.rotation_euler.toArray(), pose.location.toArray()],
              groups: [skin.vertex_groups.length, written,
                       weights.groups.map((group) => [group.name, Array.from(group.weights)])],
              modifier: [skin.modifiers.length, modifier.type, modifier.object.name, skin.parent.name],
              ui: [ui.min, ui.max, ui.soft_min, ui.soft_max, ui.default, ui.description],
            };
            "#,
        );

        assert_eq!(number(&out["bones"][0], "bone count"), 2.0, "{out}");
        assert_eq!(text(&out["bones"][1], "bone parent"), "Root", "{out}");
        assert_eq!(out["bones"][2], json!(true), "use_connect: {out}");
        let evaluated = out["bones"][3].as_array().expect("evaluated bones");
        assert_eq!(evaluated.len(), 2, "{out}");
        let child = evaluated
            .iter()
            .find(|bone| bone[0] == json!("Child"))
            .expect("Child bone");
        let tail = nums(&child[2]);
        assert!(
            tail[1].abs() > 0.2,
            "the posed child bone is rotated away from rest: {out}"
        );
        array_close(&out["pose"][0], &[0.3, 0.0, 0.0], "pose rotation");
        array_close(&out["pose"][1], &[0.1, 0.0, 0.0], "pose location");
        assert_eq!(number(&out["groups"][0], "vertex groups"), 2.0, "{out}");
        assert_eq!(
            number(&out["groups"][1]["vertices"], "grouped vertices"),
            3.0,
            "{out}"
        );
        let groups = out["groups"][2].as_array().expect("groups");
        array_close(&groups[0][1], &[1.0, 0.5, 0.0], "Root weights");
        array_close(&groups[1][1], &[0.0, 0.5, 1.0], "Child weights");
        assert_eq!(
            text(&out["modifier"][1], "modifier type"),
            "ARMATURE",
            "{out}"
        );
        assert_eq!(text(&out["modifier"][2], "modifier target"), "Rig", "{out}");
        assert_eq!(text(&out["modifier"][3], "mesh parent"), "Rig", "{out}");
        close_to(&out["ui"][0], 0.0, "ui min");
        close_to(&out["ui"][1], 2.0, "ui max");
        close_to(&out["ui"][2], 0.1, "ui soft_min");
        close_to(&out["ui"][3], 1.5, "ui soft_max");
        close_to(&out["ui"][4], 0.5, "ui default");
        assert_eq!(
            text(&out["ui"][5], "ui description"),
            "Drive amount",
            "{out}"
        );
    });
}

// ---------------------------------------------------------------- 3. drivers

#[test]
fn drivers_on_objects_lights_sockets_and_custom_properties() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-drivers");
        let out = s.run(
            r#"
            const driven = D.objects.new("Drv", null);
            C.scene.collection.objects.link(driven);
            const control = D.objects.new("Ctrl", null);
            C.scene.collection.objects.link(control);
            control["k"] = 1.0;

            driven.driver_add("location", 0);
            const first = driven.animation_data.drivers.get(0);
            first.driver.type = "SCRIPTED";
            first.driver.expression = "k * 2";
            const variable = first.driver.variables.new();
            variable.name = "k";
            variable.type = "SINGLE_PROP";
            variable.targets[0].id = control;
            variable.targets[0].data_path = '["k"]';

            const scale = driven.driver_add("scale", -1);
            for (let i = 0; i < 3; i++) { scale[i].driver.expression = String(i + 2); }

            driven["out"] = 0.5;
            const custom = driven.driver_add('["out"]', 0);
            custom.driver.expression = "3.5";

            const light = D.lights.new("DrvLight", "POINT");
            const lightOb = D.objects.new("DrvLight", light);
            C.scene.collection.objects.link(lightOb);
            light.driver_add("energy", 0).driver.expression = "7.5";

            const material = D.materials.new("DrvMat");
            material.use_nodes = true;
            const tree = material.node_tree;
            tree.driver_add('nodes["Principled BSDF"].inputs[0].default_value', 0)
                .driver.expression = "0.25";
            const host = D.objects.new("NodeHost", D.meshes.new("NodeHostMe"));
            C.scene.collection.objects.link(host);
            host.data.materials.append(material);

            const unsafe = driven.driver_add("location", 1);
            unsafe.driver.type = "SCRIPTED";
            unsafe.driver.expression = "__import__('os').getcwd()";
            const unsafeSimple = unsafe.driver.is_simple_expression;

            const rows = driven.animation_data.drivers.values()
              .map((d) => [d.data_path, d.array_index, d.driver.expression, d.driver.is_simple_expression]);

            const at = async (x) => {
              control["k"] = x;
              const inspected = await ba.scene.object_inspect({objects: ["Drv"], frames: [1]});
              return inspected.frames[0].objects[0];
            };
            const start = await at(1.0);
            const changed = await at(2.5);
            const lightEnergy = lightOb.evaluated_get(C.evaluated_depsgraph_get()).data.energy;
            const socketValue = host.evaluated_get(C.evaluated_depsgraph_get())
              .material_slots.get(0).material.node_tree.nodes.get("Principled BSDF")
              .inputs.get(0).default_value[0];
            const customValue = driven.evaluated_get(C.evaluated_depsgraph_get())["out"];
            const issues = (await ba.scene.validate({})).issues
              .filter((issue) => issue.code.indexOf("driver") >= 0)
              .map((issue) => [issue.severity, issue.code, issue.object, issue.message]);

            const removedScale = driven.driver_remove("scale", 1);
            const afterScale = driven.animation_data.drivers.length;
            const removedUnsafe = driven.driver_remove("location", 1);
            const afterUnsafe = driven.animation_data.drivers.length;
            return {
              first: start.location[0],
              changed: changed.location[0],
              scale: changed.scale,
              lightEnergy,
              socketValue,
              customValue,
              unsafeSimple,
              rows,
              issues,
              removed: [removedScale, afterScale, removedUnsafe, afterUnsafe],
            };
            "#,
        );

        close_to(&out["first"], 2.0, "SINGLE_PROP driver before the write");
        close_to(
            &out["changed"],
            5.0,
            "SINGLE_PROP driver evaluated right after ctrl['k'] = 2.5",
        );
        array_close(&out["scale"], &[2.0, 3.0, 4.0], "array driver on scale");
        close_to(&out["lightEnergy"], 7.5, "light energy driver");
        close_to(&out["socketValue"], 0.25, "node socket driver");
        close_to(&out["customValue"], 3.5, "custom property driver");
        assert_eq!(
            out["unsafeSimple"],
            json!(false),
            "a Python expression is not simple: {out}"
        );
        let rows = out["rows"].as_array().expect("driver rows");
        let rows: Vec<(&str, f64, &str, bool)> = rows
            .iter()
            .map(|row| {
                (
                    text(&row[0], "data path"),
                    number(&row[1], "index"),
                    text(&row[2], "expression"),
                    row[3].as_bool().expect("simple"),
                )
            })
            .collect();
        assert!(
            rows.contains(&("location", 0.0, "k * 2", true)),
            "SINGLE_PROP driver row: {out}"
        );
        for (index, expression) in [(0.0, "2"), (1.0, "3"), (2.0, "4")] {
            assert!(
                rows.contains(&("scale", index, expression, true)),
                "array driver row {index}: {out}"
            );
        }
        assert!(
            rows.contains(&("[\"out\"]", 0.0, "3.5", true)),
            "custom property driver row: {out}"
        );
        assert!(
            rows.contains(&("location", 1.0, "__import__('os').getcwd()", false)),
            "unsafe driver row: {out}"
        );
        let issues = out["issues"].as_array().expect("issues");
        // Without a Python evaluator the recipe is invalid, so the driver that carries it is
        // an invalid_driver with an error severity.
        let flagged = issues
            .iter()
            .find(|issue| issue[1] == json!("invalid_driver") && issue[2] == json!("Drv"))
            .unwrap_or_else(|| panic!("scene.validate flags the Python driver: {out}"));
        assert_eq!(flagged[0], json!("error"), "{out}");
        // Without the Python evaluator the recipe is blocked, and scene.validate says so.
        assert!(
            flagged[3]
                .as_str()
                .unwrap_or_default()
                .contains("python_blocked"),
            "{out}"
        );
        assert_eq!(out["removed"][0], json!(true), "driver_remove scale: {out}");
        assert_eq!(
            number(&out["removed"][1], "drivers after scale"),
            5.0,
            "{out}"
        );
        assert_eq!(
            out["removed"][2],
            json!(true),
            "driver_remove location: {out}"
        );
        assert_eq!(
            number(&out["removed"][3], "drivers after location"),
            4.0,
            "{out}"
        );
    });
}

// ---------------------------------------------------------------- 4. IK & constraints

#[test]
fn ik_and_object_constraints() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-constraints");
        let out = s.run(
            r#"
            const armature = D.armatures.new("IkArm");
            const rig = D.objects.new("IkRig", armature);
            C.scene.collection.objects.link(rig);
            C.view_layer.objects.active = rig;
            rig.select_set(true);
            await bpy.ops.object.mode_set({mode: "EDIT"}, {object: rig});
            const b1 = armature.edit_bones.new("B1");
            b1.head = [0, 0, 0];
            b1.tail = [0, 0, 2];
            const b2 = armature.edit_bones.new("B2");
            b2.head = [0, 0, 2];
            b2.tail = [0, 0, 4];
            b2.parent = b1;
            b2.use_connect = true;
            await bpy.ops.object.mode_set({mode: "OBJECT"}, {object: rig});

            const target = D.objects.new("IkTarget", null);
            C.scene.collection.objects.link(target);
            const pole = D.objects.new("IkPole", null);
            C.scene.collection.objects.link(pole);
            target.location = [1, 2, 3];

            const limb = rig.pose.bones.get("B2");
            const ik = limb.constraints.new("IK");
            ik.target = target;
            ik.pole_target = pole;
            ik.chain_count = 2;
            ik.influence = 0.75;

            const follower = D.objects.new("Tracker", null);
            C.scene.collection.objects.link(follower);
            const track = follower.constraints.new("DAMPED_TRACK");
            track.target = target;
            track.track_axis = "TRACK_Z";

            const copier = D.objects.new("Copier", null);
            C.scene.collection.objects.link(copier);
            const copy = copier.constraints.new("COPY_LOCATION");
            copy.target = target;

            const rows = (await ba.scene.object_inspect({objects: ["Tracker", "Copier"], frames: [1]}))
              .frames[0].objects;
            const bones = (await ba.scene.object_inspect({objects: ["IkRig"], frames: [1], bones: true}))
              .frames[0].objects[0].bones.map((bone) => [bone.name, bone.head, bone.tail]);
            const copyInfo = [copy.type, copy.target.name];
            copier.constraints.remove(copy);
            const after = (await ba.scene.object_inspect({objects: ["Copier"], frames: [1]}))
              .frames[0].objects[0];
            return {
              ik: [ik.type, ik.target.name, ik.pole_target.name, ik.chain_count, ik.influence],
              track: [track.type, track.target.name, track.track_axis],
              rows: rows.map((row) => [row.name, row.location, row.rotation_euler]),
              bones,
              copy: copyInfo,
              after: [copier.constraints.length, after.location],
            };
            "#,
        );

        assert_eq!(number(&out["ik"][3], "chain count"), 2.0, "{out}");
        close_to(&out["ik"][4], 0.75, "IK influence");
        assert_eq!(text(&out["ik"][0], "ik type"), "IK", "{out}");
        assert_eq!(text(&out["ik"][1], "ik target"), "IkTarget", "{out}");
        assert_eq!(text(&out["ik"][2], "ik pole"), "IkPole", "{out}");
        assert_eq!(
            text(&out["track"][0], "track type"),
            "DAMPED_TRACK",
            "{out}"
        );
        assert_eq!(text(&out["track"][2], "track axis"), "TRACK_Z", "{out}");
        assert_eq!(text(&out["copy"][0], "copy type"), "COPY_LOCATION", "{out}");
        assert_eq!(text(&out["copy"][1], "copy target"), "IkTarget", "{out}");
        let rows = out["rows"].as_array().expect("rows");
        let copier = rows.iter().find(|row| row[0] == json!("Copier")).unwrap();
        array_close(&copier[1], &[1.0, 2.0, 3.0], "COPY_LOCATION result");
        let tracker = rows.iter().find(|row| row[0] == json!("Tracker")).unwrap();
        let tracker_rotation = nums(&tracker[2]);
        assert!(
            tracker_rotation.iter().any(|value| value.abs() > 0.1),
            "DAMPED_TRACK rotates the object toward its target: {out}"
        );
        let bones = out["bones"].as_array().expect("bones");
        let second = bones.iter().find(|bone| bone[0] == json!("B2")).unwrap();
        let tail = nums(&second[2]);
        let rest =
            (tail[0] * tail[0] + tail[1] * tail[1] + (tail[2] - 4.0) * (tail[2] - 4.0)).sqrt();
        assert!(rest > 0.5, "IK moved the chain: {out}");
        assert_eq!(
            number(&out["after"][0], "constraints after remove"),
            0.0,
            "{out}"
        );
        array_close(&out["after"][1], &[0.0, 0.0, 0.0], "removed COPY_LOCATION");
    });
}

// ---------------------------------------------------------------- 5. animation & NLA

#[test]
fn animation_nla_and_timeline_markers() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-animation");
        let out = s.run(
            r#"
            const animated = D.objects.new("Anim", null);
            C.scene.collection.objects.link(animated);
            animated.animation_data_create();
            const action = D.actions.new("AnimAct");
            animated.animation_data.action = action;
            const curve = action.fcurve_ensure_for_datablock(animated, "location", {index: 0});
            curve.keyframe_points.add(3);
            curve.keyframe_points.foreach_set("co", new Float32Array([1, 0, 10, 10, 20, 5]));
            for (const key of curve.keyframe_points) { key.interpolation = "LINEAR"; }
            curve.update();
            const slot = action.slots.get(0);
            const slotInfo = [action.slots.length, animated.animation_data.action_slot === null,
                              animated.animation_data.action_slot.handle, animated.animation_data.action_slot_handle,
                              slot.handle, slot.identifier];
            const frames = [1, 5, 10, 15, 20];
            const evaluated = (await ba.scene.object_inspect({objects: ["Anim"], frames}))
              .frames.map((frame) => frame.objects[0].location[0]);
            const interpolations = curve.keyframe_points.values().map((key) => key.interpolation);
            const cycle = curve.modifiers.new("CYCLES");
            const cycled = (await ba.scene.object_inspect({objects: ["Anim"], frames: [30, 25, 21]}))
              .frames.map((frame) => frame.objects[0].location[0]);

            // keyframe_insert/keyframe_delete on a second channel.
            animated.keyframe_insert("location", 1, 15);
            const fcurves = () => action.layers.get(0).strips.get(0).channelbags.get(0).fcurves;
            const inserted = fcurves().filter((fc) => fc.array_index === 1)[0].keyframe_points.length;
            const deleted = animated.keyframe_delete("location", {index: 1, frame: 15});
            const left = fcurves().filter((fc) => fc.array_index === 1).length;

            // CONSTANT holds until the next key; BEZIER eases between keys.
            const constantOb = D.objects.new("Constant", null);
            C.scene.collection.objects.link(constantOb);
            constantOb.animation_data_create();
            const constantAction = D.actions.new("ConstantAct");
            constantOb.animation_data.action = constantAction;
            const constantCurve = constantAction.fcurve_ensure_for_datablock(constantOb, "location", {index: 0});
            constantCurve.keyframe_points.add(2);
            constantCurve.keyframe_points.foreach_set("co", new Float32Array([1, 0, 10, 9]));
            for (const key of constantCurve.keyframe_points) { key.interpolation = "CONSTANT"; }
            constantCurve.update();
            const constantValues = (await ba.scene.object_inspect({objects: ["Constant"], frames: [9, 10]}))
              .frames.map((frame) => frame.objects[0].location[0]);

            const bezierOb = D.objects.new("BezierAnim", null);
            C.scene.collection.objects.link(bezierOb);
            bezierOb.animation_data_create();
            const bezierAction = D.actions.new("BezierAct");
            bezierOb.animation_data.action = bezierAction;
            const bezierCurve = bezierAction.fcurve_ensure_for_datablock(bezierOb, "location", {index: 0});
            bezierCurve.keyframe_points.add(2);
            bezierCurve.keyframe_points.foreach_set("co", new Float32Array([1, 0, 21, 10]));
            for (const key of bezierCurve.keyframe_points) { key.interpolation = "BEZIER"; }
            bezierCurve.update();
            const bezierValue = (await ba.scene.object_inspect({objects: ["BezierAnim"], frames: [11]}))
              .frames[0].objects[0].location[0];
            const bezierInterpolation = bezierCurve.keyframe_points.get(0).interpolation;

            // NLA track and strip on a slotted action.
            const nlaOb = D.objects.new("Nla", null);
            C.scene.collection.objects.link(nlaOb);
            nlaOb.animation_data_create();
            const nlaAction = D.actions.new("NlaAct");
            nlaOb.animation_data.action = nlaAction;
            const nlaCurve = nlaAction.fcurve_ensure_for_datablock(nlaOb, "location", {index: 0});
            nlaCurve.keyframe_points.add(2);
            nlaCurve.keyframe_points.foreach_set("co", new Float32Array([1, 4, 10, 9]));
            for (const key of nlaCurve.keyframe_points) { key.interpolation = "LINEAR"; }
            nlaCurve.update();
            nlaOb.animation_data.action = null;
            const track = nlaOb.animation_data.nla_tracks.new();
            track.name = "Track";
            const strip = track.strips.new("Strip", 1, nlaAction);
            strip.action_slot = nlaAction.slots.get(0);
            strip.influence = 0.5;
            strip.frame_end = 10;
            const nlaValue = (await ba.scene.object_inspect({objects: ["Nla"], frames: [6]}))
              .frames[0].objects[0].location[0];
            const nla = [track.strips.length, strip.frame_start, strip.frame_end, strip.action.name,
                         strip.action_slot === null ? null : strip.action_slot.handle,
                         nlaAction.slots.get(0).handle, strip.influence];

            // Timeline markers bound to cameras, and camera.project resolving them.
            C.scene.render.resolution_x = 64;
            C.scene.render.resolution_y = 36;
            const cubeMesh = D.meshes.new("MarkerCubeMe");
            cubeMesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
                                 [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            C.scene.collection.objects.link(D.objects.new("MarkerCube", cubeMesh));
            const cameraA = D.cameras.new("CamA");
            const objectA = D.objects.new("CamA", cameraA);
            C.scene.collection.objects.link(objectA);
            objectA.location = [0, -8, 0];
            objectA.rotation_euler = [1.5707963, 0, 0];
            const cameraB = D.cameras.new("CamB");
            const objectB = D.objects.new("CamB", cameraB);
            C.scene.collection.objects.link(objectB);
            objectB.location = [8, 0, 0];
            objectB.rotation_euler = [1.5707963, 0, 1.5707963];
            C.scene.camera = objectA;
            const markerA = C.scene.timeline_markers.new("A", {frame: 1});
            markerA.camera = objectA;
            const markerB = C.scene.timeline_markers.new("B", {frame: 5});
            markerB.camera = objectB;
            const firstCamera = (await ba.camera.project({objects: ["MarkerCube"], frame: 1})).camera;
            const secondCamera = (await ba.camera.project({objects: ["MarkerCube"], frame: 5})).camera;
            const markerRows = C.scene.timeline_markers.values().map((m) => [m.name, m.frame,
                                               m.camera === null ? null : m.camera.name]);
            C.scene.timeline_markers.remove(markerB);
            return {
              slotInfo, evaluated, interpolations, cycle: [cycle.type, curve.modifiers.length], cycled,
              inserted, deleted, left,
              constantValues, bezierValue, bezierInterpolation,
              nlaValue, nla, markerRows,
              markersLeft: C.scene.timeline_markers.length,
              firstCamera, secondCamera,
            };
            "#,
        );

        let slots = out["slotInfo"].as_array().expect("slots");
        assert_eq!(number(&slots[0], "slots"), 1.0, "{out}");
        assert_eq!(slots[1], json!(false), "action_slot assigned: {out}");
        assert_eq!(slots[2], slots[4], "action_slot handle: {out}");
        assert_eq!(slots[3], slots[4], "action_slot_handle: {out}");
        array_close(
            &out["evaluated"],
            &[0.0, 40.0 / 9.0, 10.0, 7.5, 5.0],
            "animated values",
        );
        assert_eq!(
            out["interpolations"],
            json!(["LINEAR", "LINEAR", "LINEAR"]),
            "{out}"
        );
        assert_eq!(text(&out["cycle"][0], "modifier"), "CYCLES", "{out}");
        assert_eq!(number(&out["cycle"][1], "modifier count"), 1.0, "{out}");
        // As in stock 5.3: modifiers.new tags nothing, so the evaluated action has no modifier
        // yet and the frames evaluate the curve's last key.
        array_close(&out["cycled"], &[5.0, 5.0, 5.0], "cycles modifier values");
        assert_eq!(number(&out["inserted"], "inserted keys"), 1.0, "{out}");
        assert_eq!(out["deleted"], json!(true), "{out}");
        assert_eq!(number(&out["left"], "keys left"), 0.0, "{out}");
        array_close(
            &out["constantValues"],
            &[0.0, 9.0],
            "CONSTANT interpolation",
        );
        close_to(&out["bezierValue"], 5.0, "BEZIER midpoint");
        assert_eq!(
            text(&out["bezierInterpolation"], "bezier"),
            "BEZIER",
            "{out}"
        );
        close_to(&out["nlaValue"], 61.0 / 9.0, "NLA strip drives the object");
        let nla = out["nla"].as_array().expect("nla");
        assert_eq!(number(&nla[0], "strips"), 1.0, "{out}");
        close_to(&nla[1], 1.0, "strip frame_start");
        close_to(&nla[2], 10.0, "strip frame_end");
        assert_eq!(text(&nla[3], "strip action"), "NlaAct", "{out}");
        assert_eq!(nla[4], nla[5], "strip action_slot handle: {out}");
        close_to(&nla[6], 0.5, "strip influence");
        assert_eq!(
            text(&out["firstCamera"], "camera at frame 1"),
            "CamA",
            "{out}"
        );
        assert_eq!(
            text(&out["secondCamera"], "camera at frame 5"),
            "CamB",
            "{out}"
        );
        let markers = out["markerRows"].as_array().expect("markers");
        assert_eq!(markers.len(), 2, "{out}");
        assert_eq!(markers[0][2], json!("CamA"), "{out}");
        assert_eq!(markers[1][2], json!("CamB"), "{out}");
        assert_eq!(number(&out["markersLeft"], "markers left"), 1.0, "{out}");
    });
}

// ---------------------------------------------------------------- 6. shape keys

#[test]
fn shape_keys_edit_key_and_remove() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-shapekeys");
        let out = s.run(
            r#"
            const mesh = D.meshes.new("ShapeMe");
            mesh.from_pydata([[0, 0, 0], [1, 0, 0], [0, 1, 0]], [], [[0, 1, 2]]);
            const object = D.objects.new("Shape", mesh);
            C.scene.collection.objects.link(object);
            object.shape_key_add({name: "Basis", from_mix: false});
            const smile = object.shape_key_add({name: "Smile", from_mix: false});
            smile.data.foreach_set("co", new Float32Array([0, 0, 0, 1, 0, 0, 0, 1, 1]));
            smile.value = 0.5;
            const evaluated = object.evaluated_get(C.evaluated_depsgraph_get()).data.vertices.get(2).co.toArray();
            const inserted = smile.keyframe_insert("value", -1, 1);
            const keyData = object.data.shape_keys;
            const fcurves = keyData.animation_data.action.layers.get(0).strips.get(0)
              .channelbags.get(0).fcurves.map((fc) => [fc.data_path, fc.keyframe_points.length]);
            const before = keyData.key_blocks.values().map((key) => [key.name, key.value, key.data.length,
                                                        key.data.get(2).co.toArray()]);
            object.shape_key_remove(smile);
            const after = keyData.key_blocks.values().map((key) => key.name);
            return {before, evaluated, inserted, fcurves, after, count: object.data.shape_keys.key_blocks.length};
            "#,
        );

        let before = out["before"].as_array().expect("key blocks");
        assert_eq!(before.len(), 2, "{out}");
        assert_eq!(text(&before[0][0], "basis name"), "Basis", "{out}");
        assert_eq!(text(&before[1][0], "target name"), "Smile", "{out}");
        assert_eq!(number(&before[1][2], "key data length"), 3.0, "{out}");
        array_close(&before[1][3], &[0.0, 1.0, 1.0], "shape key point");
        array_close(
            &out["evaluated"],
            &[0.0, 1.0, 0.5],
            "half-applied shape key",
        );
        assert_eq!(out["inserted"], json!(true), "{out}");
        let fcurves = out["fcurves"].as_array().expect("fcurves");
        assert_eq!(
            text(&fcurves[0][0], "shape key data path"),
            "key_blocks[\"Smile\"].value",
            "{out}"
        );
        assert_eq!(number(&fcurves[0][1], "key count"), 1.0, "{out}");
        assert_eq!(
            out["after"],
            json!(["Basis"]),
            "shape_key_remove left the basis: {out}"
        );
        assert_eq!(number(&out["count"], "key blocks left"), 1.0, "{out}");
    });
}

// ---------------------------------------------------------------- 7. materials, shader nodes, images

#[test]
fn materials_shader_nodes_images_and_world() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-materials");
        let out = s.run(
            r#"
            const material = D.materials.new("Mat");
            material.use_nodes = true;
            const tree = material.node_tree;
            const bsdf = tree.nodes.get("Principled BSDF");
            const rgb = tree.nodes.new("ShaderNodeRGB");
            const link = tree.links.new(rgb.outputs.get(0), bsdf.inputs.get(0));
            const sockets = bsdf.inputs.get(0).links.length;
            const fromNode = bsdf.inputs.get(0).links[0].from_node.name;
            const fromSocket = bsdf.inputs.get(0).links[0].from_socket.name;
            const rgbName = rgb.name;
            tree.links.remove(link);
            const afterRemove = bsdf.inputs.get(0).links.length;

            // Slots and per-face material indices.
            const grid = D.meshes.new("GridMe");
            const vertices = [];
            for (let y = 0; y < 3; y++) { for (let x = 0; x < 3; x++) { vertices.push([x, y, 0]); } }
            grid.from_pydata(vertices, [], [[0,1,4,3],[1,2,5,4],[3,4,7,6],[4,5,8,7]]);
            const gridOb = D.objects.new("Grid", grid);
            C.scene.collection.objects.link(gridOb);
            const second = D.materials.new("Mat2");
            grid.materials.append(material);
            grid.materials.append(second);
            grid.polygons.foreach_set("material_index", new Int32Array([0, 1, 0, 1]));
            const indices = new Int32Array(4);
            grid.polygons.foreach_get("material_index", indices);
            const slots = [grid.materials.length, grid.materials.get(0).name, grid.materials.get(1).name,
                           gridOb.material_slots.length];

            // A shader node group with an interface.
            const group = D.node_groups.new("ShaderGroup", "ShaderNodeTree");
            group.interface.new_socket("Color", {in_out: "INPUT", socket_type: "NodeSocketColor"});
            group.interface.new_socket("Value", {in_out: "OUTPUT", socket_type: "NodeSocketFloat"});
            const groupSockets = group.interface.items_tree.values()
              .map((socket) => [socket.name, socket.in_out, socket.socket_type]);

            // An image datablock, filled and used by a texture node.
            const image = D.images.new("Img", 2, 2);
            let pixelStatus;
            try {
              image.pixels.foreach_set(new Float32Array([1,0,0,1, 0,1,0,1, 0,0,1,1, 1,1,1,1]));
              pixelStatus = "ok";
            } catch (error) {
              pixelStatus = error.code + ": " + error.message;
            }
            image.pixels = new Float32Array([1,0,0,1, 0,1,0,1, 0,0,1,1, 1,1,1,1]);
            const imagePixels = Array.from(image.pixels).slice(0, 4);
            const texture = tree.nodes.new("ShaderNodeTexImage");
            texture.image = image;
            const imageInfo = [texture.image.name, image.size[0], image.size[1], imagePixels];

            // World shader nodes.
            const world = D.worlds.new("CapWorld");
            world.use_nodes = true;
            const worldTree = world.node_tree;
            const background = worldTree.nodes.get("Background");
            background.inputs.get(1).default_value = 0.5;
            worldTree.nodes.new("ShaderNodeTexSky");
            const worldInfo = [worldTree.nodes.length, worldTree.links.length,
                               background.inputs.get(1).default_value, world.use_nodes];

            return {
              nodes: tree.nodes.length,
              sockets: [sockets, fromNode, fromSocket, afterRemove, rgbName],
              indices: Array.from(indices),
              slots,
              groupSockets,
              imageInfo,
              pixelStatus,
              worldInfo,
            };
            "#,
        );

        let mut failures = Vec::new();
        if number(&out["sockets"][0], "socket links") != 1.0 {
            failures.push(format!("socket.links did not report the new link: {out}"));
        }
        if out["sockets"][1] != out["sockets"][4] {
            failures.push(format!("socket.links from_node is wrong: {out}"));
        }
        if text(&out["sockets"][2], "from socket") != "Color" {
            failures.push(format!("socket.links from_socket is wrong: {out}"));
        }
        if number(&out["sockets"][3], "links after remove") != 0.0 {
            failures.push(format!("links.remove left the socket linked: {out}"));
        }
        if nums(&out["indices"]) != [0.0, 1.0, 0.0, 1.0] {
            failures.push(format!("per-face material indices: {out}"));
        }
        let slots = out["slots"].as_array().expect("slots");
        if number(&slots[0], "material count") != 2.0
            || text(&slots[1], "first material") != "Mat"
            || text(&slots[2], "second material") != "Mat2"
            || number(&slots[3], "object slots") != 2.0
        {
            failures.push(format!("material slots: {out}"));
        }
        let sockets = out["groupSockets"].as_array().expect("group sockets");
        let has = |name: &str, direction: &str, kind: &str| {
            sockets.iter().any(|socket| {
                socket[0] == json!(name)
                    && socket[1] == json!(direction)
                    && socket[2] == json!(kind)
            })
        };
        if sockets.len() != 2
            || !has("Color", "INPUT", "NodeSocketColor")
            || !has("Value", "OUTPUT", "NodeSocketFloat")
        {
            failures.push(format!("node group interface: {out}"));
        }
        let image = out["imageInfo"].as_array().expect("image info");
        if text(&image[0], "texture image") != "Img"
            || number(&image[1], "image width") != 2.0
            || number(&image[2], "image height") != 2.0
            || nums(&image[3]) != [1.0, 0.0, 0.0, 1.0]
        {
            failures.push(format!("image texture node: {out}"));
        }
        if text(&out["pixelStatus"], "pixel status") != "ok" {
            failures.push(format!(
                "MISSING BINDING: Image.pixels has no foreach_set/foreach_get. \
                 Image.pixels is RNA FLOAT with a dynamic array length; the JS binding exposes \
                 it as a plain copied Array (whole-array assignment works, per-element writes \
                 and foreach_set do not): {}",
                text(&out["pixelStatus"], "pixel status")
            ));
        }
        if number(&out["worldInfo"][0], "world nodes") != 3.0
            || number(&out["worldInfo"][1], "world links") != 1.0
        {
            failures.push(format!("world node tree: {out}"));
        }
        if number(&out["worldInfo"][2], "background strength") != 0.5 {
            failures.push(format!("world background strength: {out}"));
        }
        assert!(
            failures.is_empty(),
            "materials/shader nodes: {}",
            failures.join("; ")
        );
    });
}

// ---------------------------------------------------------------- 8. geometry nodes

#[test]
fn geometry_nodes_modifier_evaluates() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-geonodes");
        let out = s.run(
            r#"
            const group = D.node_groups.new("Geo", "GeometryNodeTree");
            group.interface.new_socket("Geometry", {in_out: "INPUT", socket_type: "NodeSocketGeometry"});
            group.interface.new_socket("Geometry", {in_out: "OUTPUT", socket_type: "NodeSocketGeometry"});
            const input = group.nodes.new("NodeGroupInput");
            const output = group.nodes.new("NodeGroupOutput");
            const sphere = group.nodes.new("GeometryNodeMeshIcoSphere");
            sphere.inputs.get(0).default_value = 2;
            const join = group.nodes.new("GeometryNodeJoinGeometry");
            group.links.new(input.outputs.get(0), sphere.inputs.get(0));
            group.links.new(sphere.outputs.get(0), join.inputs.get(0));
            group.links.new(join.outputs.get(0), output.inputs.get(0));

            const mesh = D.meshes.new("GeoMe");
            mesh.from_pydata([[0, 0, 0], [1, 0, 0], [0, 1, 0]], [], [[0, 1, 2]]);
            const object = D.objects.new("Geo", mesh);
            C.scene.collection.objects.link(object);
            const modifier = object.modifiers.new("Geo", "NODES");
            modifier.node_group = group;
            const evaluated = object.evaluated_get(C.evaluated_depsgraph_get()).data;
            return {
              group: [group.name, group.bl_idname, group.interface.items_tree.length,
                      group.nodes.length, group.links.length],
              sockets: group.interface.items_tree.values().map((socket) => [socket.name, socket.in_out, socket.socket_type]),
              modifier: [modifier.type, modifier.node_group.name],
              evaluated: [evaluated.vertices.length, evaluated.polygons.length],
            };
            "#,
        );

        assert_eq!(
            text(&out["group"][1], "node tree type"),
            "GeometryNodeTree",
            "{out}"
        );
        assert_eq!(number(&out["group"][2], "interface sockets"), 2.0, "{out}");
        assert_eq!(number(&out["group"][3], "nodes"), 4.0, "{out}");
        assert_eq!(number(&out["group"][4], "links"), 3.0, "{out}");
        assert_eq!(text(&out["modifier"][0], "modifier type"), "NODES", "{out}");
        assert_eq!(text(&out["modifier"][1], "node group"), "Geo", "{out}");
        assert_eq!(
            nums(&out["evaluated"]),
            [12.0, 20.0],
            "an icosphere with subdivision 2 is evaluated by the modifier: {out}"
        );
        let sockets = out["sockets"].as_array().expect("sockets");
        assert_eq!(sockets.len(), 2, "{out}");
        assert!(
            sockets
                .iter()
                .any(|socket| socket[0] == json!("Geometry")
                    && socket[2] == json!("NodeSocketGeometry")),
            "{out}"
        );
    });
}

// ---------------------------------------------------------------- 9. lights & light linking

#[test]
fn lights_and_light_linking() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-lights");
        let out = s.run(
            r#"
            const receivers = D.collections.new("Receivers");
            C.scene.collection.children.link(receivers);
            const rows = {};
            for (const kind of ["POINT", "SUN", "SPOT", "AREA"]) {
              const light = D.lights.new("Light" + kind, kind);
              const object = D.objects.new("Light" + kind, light);
              C.scene.collection.objects.link(object);
              light.energy = kind === "SUN" ? 3 : 100;
              light.color.r = 0.2;
              light.color.g = 0.4;
              light.color.b = 0.6;
              object.light_linking.receiver_collection = receivers;
              rows[kind] = [light.type, light.energy, light.color.toArray(),
                            object.light_linking.receiver_collection.name];
            }
            const receiver = D.objects.new("Receiver", null);
            C.scene.collection.objects.link(receiver);
            receivers.objects.link(receiver);
            return {rows, receivers: [receivers.objects.length, receivers.objects.get(0).name]};
            "#,
        );

        for (kind, energy) in [
            ("POINT", 100.0),
            ("SUN", 3.0),
            ("SPOT", 100.0),
            ("AREA", 100.0),
        ] {
            let row = &out["rows"][kind];
            assert_eq!(text(&row[0], kind), kind, "{out}");
            close_to(&row[1], energy, kind);
            array_close(&row[2], &[0.2, 0.4, 0.6], kind);
            assert_eq!(text(&row[3], "receiver collection"), "Receivers", "{out}");
        }
        assert_eq!(number(&out["receivers"][0], "receivers"), 1.0, "{out}");
        assert_eq!(text(&out["receivers"][1], "receiver"), "Receiver", "{out}");
    });
}

// ---------------------------------------------------------------- 10. cameras

#[test]
fn cameras_projection_fit_and_rays() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-cameras");
        let out = s.run(
            r#"
            C.scene.render.resolution_x = 64;
            C.scene.render.resolution_y = 36;
            C.scene.render.resolution_percentage = 100;
            const mesh = D.meshes.new("CamCubeMe");
            mesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
                             [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const cube = D.objects.new("CamCube", mesh);
            C.scene.collection.objects.link(cube);
            const camera = D.cameras.new("Cam");
            const cameraObject = D.objects.new("Cam", camera);
            C.scene.collection.objects.link(cameraObject);
            cameraObject.location = [0, -8, 0];
            cameraObject.rotation_euler = [1.5707963, 0, 0];
            C.scene.camera = cameraObject;
            camera.type = "PERSP";
            camera.lens = 50;
            camera.dof.use_dof = true;
            camera.dof.focus_distance = 4;
            camera.dof.aperture_fstop = 2.8;
            const persp = [camera.type, camera.lens, camera.dof.use_dof,
                           camera.dof.focus_distance, camera.dof.aperture_fstop];

            const projected = (await ba.camera.project({objects: ["CamCube"], exact: true})).objects[0];
            const fitted = await ba.camera.fit({objects: ["CamCube"], fill: 0.5, mode: "distance", apply: true, exact: true});
            const zoomed = await ba.camera.fit({objects: ["CamCube"], fill: 0.25, mode: "lens", apply: true});
            camera.type = "ORTHO";
            camera.ortho_scale = 3.5;
            const ortho = [camera.type, camera.ortho_scale];

            const objectHit = cube.ray_cast([0, 0, 5], [0, 0, -1]);
            const sceneHit = C.scene.ray_cast(C.evaluated_depsgraph_get(), [0, 0, 5], [0, 0, -1]);
            return {
              persp, ortho,
              projected: [projected.in_frame, projected.visible_fraction, projected.frame_coverage,
                          projected.pixels, projected.source],
              fitted: [fitted.converged, fitted.applied, fitted.after.fill, cameraObject.location.toArray()],
              zoomed: [zoomed.mode, zoomed.before.lens, zoomed.after.lens, zoomed.after.fill, zoomed.applied],
              objectHit: [objectHit[0], objectHit[1], objectHit[3]],
              sceneHit: [sceneHit[0], sceneHit[4] === null ? null : sceneHit[4].name, sceneHit[1]],
            };
            "#,
        );

        let persp = out["persp"].as_array().expect("persp");
        assert_eq!(text(&persp[0], "camera type"), "PERSP", "{out}");
        close_to(&persp[1], 50.0, "lens");
        assert_eq!(persp[2], json!(true), "dof: {out}");
        close_to(&persp[3], 4.0, "focus distance");
        close_to(&persp[4], 2.8, "f-stop");
        assert_eq!(text(&out["ortho"][0], "ortho type"), "ORTHO", "{out}");
        close_to(&out["ortho"][1], 3.5, "ortho scale");
        assert_eq!(out["projected"][0], json!(true), "cube in frame: {out}");
        close_to(&out["projected"][1], 1.0, "visible fraction");
        assert!(
            number(&out["projected"][2], "coverage") > 0.01,
            "the cube covers frame area: {out}"
        );
        let pixels = nums(&out["projected"][3]);
        assert_eq!(pixels.len(), 4, "pixel bounds: {out}");
        assert!(pixels[2] > pixels[0] && pixels[3] > pixels[1], "{out}");
        assert_eq!(
            text(&out["projected"][4], "projection source"),
            "mesh",
            "{out}"
        );
        let fitted = out["fitted"].as_array().expect("fit");
        assert_eq!(fitted[0], json!(true), "distance fit converged: {out}");
        assert_eq!(fitted[1], json!(true), "distance fit applied: {out}");
        close_to(&fitted[2], 0.5, "distance fit fill");
        let location = nums(&out["fitted"][3]);
        assert!(
            (location[1] + 8.0).abs() > 0.5,
            "camera.fit moved the camera: {out}"
        );
        let zoomed = out["zoomed"].as_array().expect("zoom");
        assert_eq!(text(&zoomed[0], "fit mode"), "lens", "{out}");
        assert!(
            number(&zoomed[2], "fitted lens") < 50.0,
            "lens fit widened the lens to fill 25%: {out}"
        );
        close_to(&zoomed[3], 0.25, "lens fit fill");
        assert_eq!(zoomed[4], json!(true), "{out}");
        assert_eq!(out["objectHit"][0], json!(true), "object ray_cast: {out}");
        let hit = nums(&out["objectHit"][1]);
        assert!((hit[2] - 1.0).abs() < 0.01, "hit the top face: {out}");
        assert_eq!(out["sceneHit"][0], json!(true), "scene ray_cast: {out}");
        assert_eq!(
            text(&out["sceneHit"][1], "scene hit object"),
            "CamCube",
            "{out}"
        );
    });
}

// ---------------------------------------------------------------- 11. compositor

#[test]
fn compositor_node_group_is_bound() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-compositor");
        let out = s.run(
            r#"
            const mesh = D.meshes.new("CompMe");
            mesh.from_pydata([[-1,-1,0],[1,-1,0],[1,1,0],[-1,1,0]], [], [[0,1,2,3]]);
            C.scene.collection.objects.link(D.objects.new("Comp", mesh));
            const camera = D.cameras.new("CompCam");
            const cameraObject = D.objects.new("CompCam", camera);
            C.scene.collection.objects.link(cameraObject);
            cameraObject.location = [0, 0, 4];
            C.scene.camera = cameraObject;

            const group = D.node_groups.new("Comp", "CompositorNodeTree");
            group.interface.new_socket("Image", {in_out: "OUTPUT", socket_type: "NodeSocketColor"});
            const renderLayers = group.nodes.new("CompositorNodeRLayers");
            const invert = group.nodes.new("CompositorNodeInvert");
            const output = group.nodes.new("NodeGroupOutput");
            group.links.new(renderLayers.outputs.get(0), invert.inputs.get(0));
            group.links.new(invert.outputs.get(0), output.inputs.get(0));
            C.scene.compositing_node_group = group;
            C.scene.render.use_compositing = true;
            const valid = await ba.scene.validate({});
            return {
              bound: [C.scene.compositing_node_group.name, C.scene.render.use_compositing,
                      group.bl_idname, group.nodes.length, group.links.length],
              nodeTypes: group.nodes.values().map((node) => node.bl_idname),
              issues: valid.issues.map((issue) => issue.code),
            };
            "#,
        );

        assert_eq!(text(&out["bound"][0], "compositing group"), "Comp", "{out}");
        assert_eq!(out["bound"][1], json!(true), "{out}");
        assert_eq!(
            text(&out["bound"][2], "node tree type"),
            "CompositorNodeTree",
            "{out}"
        );
        assert_eq!(number(&out["bound"][3], "compositor nodes"), 3.0, "{out}");
        assert_eq!(number(&out["bound"][4], "compositor links"), 2.0, "{out}");
        let types = out["nodeTypes"].as_array().expect("node types");
        for expected in [
            "CompositorNodeRLayers",
            "CompositorNodeInvert",
            "NodeGroupOutput",
        ] {
            assert!(
                types.iter().any(|kind| kind == expected),
                "missing {expected}: {out}"
            );
        }
        let issues = out["issues"].as_array().expect("issues");
        assert!(
            !issues
                .iter()
                .any(|code| code == "compositor_unbound" || code == "compositor_disabled"),
            "the compositor is bound and enabled: {out}"
        );
    });
}

// ---------------------------------------------------------------- 12. physics bakes

#[test]
fn rigidbody_bake_to_keyframes_and_clear() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-bake");
        let out = s.run(
            r#"
            C.scene.frame_start = 1;
            C.scene.frame_end = 12;
            const size = 0.25;
            const boxMesh = D.meshes.new("BoxMe");
            boxMesh.from_pydata([[-size,-size,-size],[size,-size,-size],[size,size,-size],[-size,size,-size],
                                 [-size,-size,size],[size,-size,size],[size,size,size],[-size,size,size]], [],
                                [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const box = D.objects.new("Box", boxMesh);
            C.scene.collection.objects.link(box);
            box.location = [0, 0, 2];
            const floorMesh = D.meshes.new("FloorMe");
            floorMesh.from_pydata([[-5,-5,0],[5,-5,0],[5,5,0],[-5,5,0]], [], [[0,1,2,3]]);
            const floor = D.objects.new("Floor", floorMesh);
            C.scene.collection.objects.link(floor);
            await bpy.ops.rigidbody.world_add();
            C.view_layer.objects.active = box;
            box.select_set(true);
            await bpy.ops.rigidbody.object_add({type: "ACTIVE"});
            C.view_layer.objects.active = floor;
            floor.select_set(true);
            await bpy.ops.rigidbody.object_add({type: "PASSIVE"});
            C.scene.rigidbody_world.point_cache.frame_start = 1;
            C.scene.rigidbody_world.point_cache.frame_end = 12;

            const baked = await ba.bake.physics({kind: "RIGIDBODY", frame_start: 1, frame_end: 12, to_keyframes: true});
            const curves = box.animation_data.action.layers.get(0).strips.get(0).channelbags.get(0).fcurves;
            const drop = curves.filter((fc) => fc.data_path === "location" && fc.array_index === 2)[0];
            const first = drop.keyframe_points.get(0).co.toArray();
            const last = drop.keyframe_points.get(drop.keyframe_points.length - 1).co.toArray();
            return {
              baked: [baked.count, baked.baked.map((row) => [row.kind, row.frame_count, row.objects]),
                      baked.keys_inserted, baked.keyed_frames, baked.keyed],
              bodies: [box.rigid_body === null, floor.rigid_body === null],
              curves: curves.map((fc) => [fc.data_path, fc.array_index, fc.keyframe_points.length]),
              drop: [first, last],
            };
            "#,
        );

        assert_eq!(number(&out["baked"][0], "baked caches"), 1.0, "{out}");
        let row = &out["baked"][1][0];
        assert_eq!(text(&row[0], "bake kind"), "RIGIDBODY", "{out}");
        assert_eq!(number(&row[1], "frame count"), 12.0, "{out}");
        let owners = row[2].as_array().expect("owners");
        assert!(
            owners.contains(&json!("Box")) && owners.contains(&json!("Floor")),
            "{out}"
        );
        assert_eq!(number(&out["baked"][2], "keys inserted"), 72.0, "{out}");
        assert_eq!(number(&out["baked"][3], "keyed frames"), 12.0, "{out}");
        assert_eq!(
            number(&out["baked"][4][0]["channels"], "channels"),
            6.0,
            "{out}"
        );
        assert_eq!(number(&out["baked"][4][0]["keys"], "keys"), 72.0, "{out}");
        assert_eq!(
            out["bodies"],
            json!([true, false]),
            "ACTIVE body removed, PASSIVE kept: {out}"
        );
        let curves = out["curves"].as_array().expect("curves");
        assert_eq!(curves.len(), 6, "{out}");
        for curve in curves {
            assert_eq!(
                number(&curve[2], "baked keys"),
                12.0,
                "12 baked keys: {out}"
            );
        }
        let first = nums(&out["drop"][0]);
        let last = nums(&out["drop"][1]);
        assert_eq!(first[0], 1.0, "{out}");
        assert_eq!(last[0], 12.0, "{out}");
        assert!(
            last[1] < first[1] - 0.5,
            "the box fell during the bake: {out}"
        );

        // bake.clear frees a baked cache.
        s.ok("session.reset", json!({}));
        let cleared = s.run(
            r#"
            C.scene.frame_start = 1;
            C.scene.frame_end = 8;
            const size = 0.25;
            const boxMesh = D.meshes.new("ClearBoxMe");
            boxMesh.from_pydata([[-size,-size,-size],[size,-size,-size],[size,size,-size],[-size,size,-size],
                                 [-size,-size,size],[size,-size,size],[size,size,size],[-size,size,size]], [],
                                [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const box = D.objects.new("ClearBox", boxMesh);
            C.scene.collection.objects.link(box);
            box.location = [0, 0, 2];
            const floorMesh = D.meshes.new("ClearFloorMe");
            floorMesh.from_pydata([[-5,-5,0],[5,-5,0],[5,5,0],[-5,5,0]], [], [[0,1,2,3]]);
            const floor = D.objects.new("ClearFloor", floorMesh);
            C.scene.collection.objects.link(floor);
            await bpy.ops.rigidbody.world_add();
            C.view_layer.objects.active = box;
            box.select_set(true);
            await bpy.ops.rigidbody.object_add({type: "ACTIVE"});
            C.view_layer.objects.active = floor;
            floor.select_set(true);
            await bpy.ops.rigidbody.object_add({type: "PASSIVE"});
            C.scene.rigidbody_world.point_cache.frame_start = 1;
            C.scene.rigidbody_world.point_cache.frame_end = 8;
            const baked = await ba.bake.physics({kind: "RIGIDBODY", frame_start: 1, frame_end: 8});
            const clear = await ba.bake.clear({all: true});
            return {baked: [baked.count, baked.total_frames],
                    clear: [clear.cleared_count, clear.remaining_baked_point_caches,
                            clear.caches.map((cache) => [cache.object, cache.cleared])]};
            "#,
        );
        assert_eq!(nums(&cleared["baked"]), [1.0, 8.0], "{cleared}");
        assert!(
            number(&cleared["clear"][0], "cleared count") >= 1.0,
            "bake.clear removed the cache: {cleared}"
        );
        assert_eq!(
            number(&cleared["clear"][1], "remaining caches"),
            0.0,
            "{cleared}"
        );
        assert_eq!(
            cleared["clear"][2][0],
            json!(["ClearBox", true]),
            "{cleared}"
        );
    });
}

// ---------------------------------------------------------------- 13. assets & export

#[test]
fn assets_mark_library_load_and_export() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-assets");
        let root = temp_root().join("assets");
        std::fs::create_dir_all(&root).unwrap();
        let library = root.join("heroes.blend");
        let object_file = root.join("hero.obj");
        let glb_file = root.join("hero.glb");
        let library_text = library.to_string_lossy().into_owned();

        let out = s.run_with(
            r#"
            const mesh = D.meshes.new("HeroMe");
            mesh.from_pydata([[-1,-1,0],[1,-1,0],[1,1,0],[-1,1,0]], [], [[0,1,2,3]]);
            const hero = D.objects.new("Hero", mesh);
            const collection = D.collections.new("HeroCol");
            C.scene.collection.children.link(collection);
            collection.objects.link(hero);
            hero.asset_mark();
            hero.asset_data.description = "A hero prop";
            const first = await ba.session.save({path: params.library});
            const catalog = D.libraries.catalog(hero, "character/hero");
            const second = await ba.session.save({path: params.library});
            return {
              firstBytes: first.bytes, secondBytes: second.bytes, filepath: D.filepath,
              asset: [hero.asset_data.description, hero.asset_data.catalog_id, catalog.path, catalog.id],
            };
            "#,
            json!({"library": library_text}),
        );
        assert!(
            number(&out["firstBytes"], "first save") > 0.0
                && number(&out["secondBytes"], "second save") > 0.0,
            "{out}"
        );
        assert_eq!(text(&out["filepath"], "filepath"), library_text, "{out}");
        assert_eq!(
            text(&out["asset"][0], "description"),
            "A hero prop",
            "{out}"
        );
        assert_eq!(
            text(&out["asset"][2], "catalog path"),
            "character/hero",
            "{out}"
        );
        assert_eq!(out["asset"][1], out["asset"][3], "catalog id: {out}");
        let catalogs = root.join("blender_assets.cats.txt");
        let catalog_text = std::fs::read_to_string(&catalogs).expect("catalog file");
        assert!(
            catalog_text.contains(text(&out["asset"][3], "catalog id")),
            "catalog file records the id: {catalog_text}"
        );
        assert!(
            std::fs::metadata(&library).unwrap().len() > 0,
            "library saved"
        );

        s.ok("session.reset", json!({}));
        let loaded = s.run_with(
            r#"
            const listing = D.libraries.load(params.library);
            const assets = D.libraries.load(params.library, {assets_only: true});
            const appended = D.libraries.load(params.library, {collections: ["HeroCol"]});
            C.scene.collection.children.link(appended.collections[0]);
            const obj = await ba.asset.export({path: params.obj});
            const glb = await ba.asset.export({path: params.glb});
            return {
              listing: [listing.path, listing.objects, listing.collections, listing.assets.length,
                        listing.assets.map((asset) => [asset.type, asset.name, asset.description, asset.catalog]),
                        listing.catalogs.map((catalog) => [catalog.path, catalog.id])],
              assets: [assets.assets.length, assets.assets[0].name, assets.assets[0].description],
              appended: [appended.collections.map((collection) => collection.name), appended.not_in_scene,
                         appended.libraries],
              exports: [[obj.format, obj.bytes, obj.objects], [glb.format, glb.bytes, glb.objects]],
              scene: [C.scene.collection.children.get("HeroCol") !== null,
                      D.objects.keys().indexOf("Hero") >= 0],
            };
            "#,
            json!({"library": library_text, "obj": object_file.to_string_lossy(), "glb": glb_file.to_string_lossy()}),
        );

        assert_eq!(
            text(&loaded["listing"][0], "listing path"),
            library_text,
            "{loaded}"
        );
        assert_eq!(
            loaded["listing"][1],
            json!(["Hero"]),
            "library objects: {loaded}"
        );
        assert_eq!(
            loaded["listing"][2],
            json!(["HeroCol"]),
            "library collections: {loaded}"
        );
        assert_eq!(
            number(&loaded["listing"][3], "asset count"),
            1.0,
            "{loaded}"
        );
        assert_eq!(
            loaded["listing"][4][0],
            json!(["objects", "Hero", "A hero prop", "character/hero"]),
            "asset entry: {loaded}"
        );
        assert_eq!(
            text(&loaded["listing"][5][0][0], "catalog path"),
            "character/hero",
            "{loaded}"
        );
        assert_eq!(
            number(&loaded["assets"][0], "assets_only count"),
            1.0,
            "{loaded}"
        );
        assert_eq!(text(&loaded["assets"][1], "asset name"), "Hero", "{loaded}");
        assert_eq!(
            text(&loaded["assets"][2], "asset description"),
            "A hero prop",
            "{loaded}"
        );
        assert_eq!(
            loaded["appended"][0],
            json!(["HeroCol"]),
            "appended collection: {loaded}"
        );
        let absent = loaded["appended"][1].as_array().expect("not_in_scene");
        assert!(
            absent
                .iter()
                .any(|entry| entry["name"] == json!("HeroCol")
                    && entry["type"] == json!("collections")),
            "not_in_scene names the appended collection: {loaded}"
        );
        assert_eq!(
            loaded["exports"][0][0],
            json!("obj"),
            "OBJ export: {loaded}"
        );
        assert!(
            number(&loaded["exports"][0][1], "obj bytes") > 0.0,
            "{loaded}"
        );
        assert_eq!(loaded["exports"][0][2], json!(["Hero"]), "{loaded}");
        assert_eq!(
            loaded["exports"][1][0],
            json!("glb"),
            "GLB export: {loaded}"
        );
        assert!(
            number(&loaded["exports"][1][1], "glb bytes") > 0.0,
            "{loaded}"
        );
        assert_eq!(loaded["exports"][1][2], json!(["Hero"]), "{loaded}");
        assert_eq!(loaded["scene"], json!([true, true]), "{loaded}");
        assert!(
            object_file.is_file() && object_file.metadata().unwrap().len() > 0,
            "OBJ written"
        );
        assert!(
            glb_file.is_file() && glb_file.metadata().unwrap().len() > 0,
            "GLB written"
        );
        let glb = std::fs::read(&glb_file).unwrap();
        assert_eq!(&glb[0..4], b"glTF", "GLB magic");
    });
}

// ---------------------------------------------------------------- 14. inspect, undo, schema, render

#[test]
fn inspect_snapshot_schema_and_cpu_render() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-inspect");
        let root = temp_root().join("inspect");
        std::fs::create_dir_all(&root).unwrap();
        let blend = root.join("state.blend");
        let png = root.join("frame.png");
        let sheet = root.join("sheet.png");
        let out = s.run_with(
            r#"
            C.scene.render.engine = "CYCLES";
            C.scene.cycles.device = "CPU";
            C.scene.cycles.samples = 1;
            C.scene.render.resolution_x = 32;
            C.scene.render.resolution_y = 18;
            C.scene.render.resolution_percentage = 100;
            C.scene.frame_start = 1;
            C.scene.frame_end = 2;

            const plateMesh = D.meshes.new("PlateMe");
            plateMesh.from_pydata([[-1,-1,0],[1,-1,0],[1,1,0],[-1,1,0]], [], [[0,1,2,3]]);
            const plate = D.objects.new("Plate", plateMesh);
            C.scene.collection.objects.link(plate);
            const material = D.materials.new("Glow");
            material.use_nodes = true;
            const nodes = material.node_tree;
            nodes.nodes.clear();
            const emission = nodes.nodes.new("ShaderNodeEmission");
            emission.inputs.get(0).default_value = [0.8, 0.4, 0.2, 1];
            emission.inputs.get(1).default_value = 2;
            const output = nodes.nodes.new("ShaderNodeOutputMaterial");
            nodes.links.new(emission.outputs.get(0), output.inputs.get(0));
            plateMesh.materials.append(material);
            const camera = D.cameras.new("Cam");
            const cameraObject = D.objects.new("Cam", camera);
            C.scene.collection.objects.link(cameraObject);
            cameraObject.location = [0, 0, 4];
            C.scene.camera = cameraObject;

            const snapshot = await ba.snapshot.save({name: "cap-base"});
            const before = await ba.session.info({});
            C.scene.collection.objects.link(D.objects.new("Later", null));
            const diff = await ba.snapshot.diff({name: "cap-base"});
            const saved = await ba.session.save({path: params.blend});
            const info = await ba.session.info({});
            const inspected = await ba.scene.inspect({});
            const detail = await ba.scene.object_inspect({name: "Plate"});
            const valid = await ba.scene.validate({});

            // A second, overlapping solid for scene.overlaps.
            const blockerMesh = D.meshes.new("BlockerMe");
            blockerMesh.from_pydata([[-0.5,-0.5,-0.5],[0.5,-0.5,-0.5],[0.5,0.5,-0.5],[-0.5,0.5,-0.5],
                                     [-0.5,-0.5,0.5],[0.5,-0.5,0.5],[0.5,0.5,0.5],[-0.5,0.5,0.5]], [],
                                    [[0,1,2,3],[4,7,6,5],[0,4,5,1],[1,5,6,2],[2,6,7,3],[3,7,4,0]]);
            const blocker = D.objects.new("Blocker", blockerMesh);
            C.scene.collection.objects.link(blocker);
            const overlaps = await ba.scene.overlaps({objects: ["Plate", "Blocker"], gap: true});

            const search = await ba.schema.search({query: "Principled", category: "shader_node", limit: 3});
            const described = await ba.schema.describe({id: "ShaderNodeBsdfPrincipled"});
            const frame = await ba.render.frame({frame: 1, path: params.png, width: 32, height: 18,
                                                 samples: 1, device: "CPU"});
            const sheet = await ba.render.contact_sheet({frames: [1, 2], tile_width: 32, tile_height: 18,
                                                          samples: 1, gutter: 4, device: "CPU", path: params.sheet});
            const restored = await ba.snapshot.restore({name: "cap-base"});
            return {
              snapshot: [snapshot.name, snapshot.parent, snapshot.object_count, snapshot.bytes],
              before: [before.filepath, before.dirty, before.commands.length],
              diff: [diff.objects.added, diff.objects.removed, diff.unchanged, diff.snapshot],
              saved: [saved.path, saved.bytes],
              info: [info.filepath, info.dirty, info.file === undefined ? null : info.file.size,
                     info.file === undefined ? null : info.file.mtime, info.build.lib],
              inspected: [inspected.scene_name, inspected.engine, inspected.resolution,
                          inspected.objects.map((row) => [row.name, row.type, row.modifiers.length,
                                                           row.constraints.length, row.materials])],
              detail: [detail.name, detail.type, detail.mesh === null ? null : [detail.mesh.vertices,
                        detail.mesh.edges, detail.mesh.polygons, detail.mesh.has_uv],
                        detail.materials, detail.transform.location, detail.custom_props, detail.drivers.length],
              valid: [valid.ok, valid.issues.map((issue) => [issue.severity, issue.code])],
              overlaps: [overlaps.mode, overlaps.objects_checked, overlaps.overlap_count,
                         overlaps.pairs.map((pair) => [pair.a, pair.b])],
              search: [search.total_matches, search.items.map((item) => [item.id, item.kind])],
              described: [described.kind, described.id,
                          described.inputs.filter((input) => input.name === "Base Color")
                            .map((input) => [input.type])],
              frame: [frame.path, frame.width, frame.height, frame.engine, frame.device,
                      frame.file_format, frame.stats.is_blank, frame.camera],
              sheet: [sheet.path, sheet.width, sheet.height, sheet.cols, sheet.rows, sheet.frames,
                      sheet.preset, sheet.engine, sheet.stats.is_blank],
              restored: [restored.name, restored.object_count, D.objects.get("Later") === null,
                         D.objects.get("Plate") !== null],
            };
            "#,
            json!({
                "blend": blend.to_string_lossy(),
                "png": png.to_string_lossy(),
                "sheet": sheet.to_string_lossy(),
            }),
        );

        assert_eq!(
            text(&out["snapshot"][0], "snapshot name"),
            "cap-base",
            "{out}"
        );
        assert!(number(&out["snapshot"][3], "snapshot bytes") > 0.0, "{out}");
        assert_eq!(
            text(&out["before"][0], "filepath before saving"),
            "",
            "{out}"
        );
        assert_eq!(out["before"][1], json!(true), "{out}");
        assert!(number(&out["before"][2], "command count") > 0.0, "{out}");
        assert_eq!(
            out["diff"][0],
            json!(["Later"]),
            "snapshot.diff added: {out}"
        );
        assert_eq!(out["diff"][1], json!([]), "{out}");
        assert_eq!(text(&out["diff"][3], "diff snapshot"), "cap-base", "{out}");
        assert_eq!(
            text(&out["saved"][0], "saved path"),
            blend.to_string_lossy(),
            "{out}"
        );
        assert!(number(&out["saved"][1], "saved bytes") > 0.0, "{out}");
        assert_eq!(
            text(&out["info"][0], "info filepath"),
            blend.to_string_lossy(),
            "{out}"
        );
        assert_eq!(out["info"][1], json!(false), "saved scene is clean: {out}");
        assert!(
            number(&out["info"][2], "file size") > 0.0
                && number(&out["info"][3], "file mtime") > 0.0,
            "session.info.file: {out}"
        );
        assert!(
            std::path::Path::new(text(&out["info"][4], "loaded library"))
                .ends_with(blender_sys::lib_file_name()),
            "{out}"
        );

        assert_eq!(text(&out["inspected"][0], "scene name"), "Scene", "{out}");
        assert_eq!(text(&out["inspected"][1], "engine"), "CYCLES", "{out}");
        assert_eq!(nums(&out["inspected"][2]), [32.0, 18.0, 100.0], "{out}");
        let rows = out["inspected"][3].as_array().expect("rows");
        let names: Vec<&str> = rows.iter().map(|row| text(&row[0], "row name")).collect();
        assert!(
            names.contains(&"Plate") && names.contains(&"Later"),
            "{out}"
        );
        let plate = rows.iter().find(|row| row[0] == json!("Plate")).unwrap();
        assert_eq!(text(&plate[1], "plate type"), "MESH", "{out}");
        assert_eq!(number(&plate[2], "plate modifiers"), 0.0, "{out}");
        assert_eq!(number(&plate[3], "plate constraints"), 0.0, "{out}");
        assert_eq!(plate[4], json!(["Glow"]), "{out}");

        assert_eq!(text(&out["detail"][0], "detail name"), "Plate", "{out}");
        assert_eq!(text(&out["detail"][1], "detail type"), "MESH", "{out}");
        assert_eq!(number(&out["detail"][2][0], "mesh vertices"), 4.0, "{out}");
        assert_eq!(number(&out["detail"][2][1], "mesh edges"), 4.0, "{out}");
        assert_eq!(number(&out["detail"][2][2], "mesh polygons"), 1.0, "{out}");
        assert_eq!(out["detail"][2][3], json!(false), "no UV layer: {out}");
        assert_eq!(out["detail"][3], json!(["Glow"]), "{out}");
        array_close(&out["detail"][4], &[0.0, 0.0, 0.0], "plate location");
        assert_eq!(out["detail"][5], json!({}), "{out}");
        assert_eq!(number(&out["detail"][6], "plate drivers"), 0.0, "{out}");

        assert_eq!(
            out["valid"][0],
            json!(true),
            "healthy scene validates: {out}"
        );
        let issues = out["valid"][1].as_array().expect("issues");
        assert!(
            !issues.iter().any(|issue| issue[0] == json!("error")),
            "{out}"
        );

        assert_eq!(text(&out["overlaps"][0], "overlap mode"), "aabb", "{out}");
        assert_eq!(number(&out["overlaps"][1], "objects checked"), 2.0, "{out}");
        assert_eq!(number(&out["overlaps"][2], "overlap count"), 1.0, "{out}");
        let pairs = out["overlaps"][3].as_array().expect("pairs");
        assert_eq!(pairs.len(), 1, "{out}");
        assert_eq!(pairs[0], json!(["Plate", "Blocker"]), "{out}");

        assert!(number(&out["search"][0], "search matches") >= 1.0, "{out}");
        let items = out["search"][1].as_array().expect("search items");
        assert!(
            items
                .iter()
                .any(|item| item[0] == json!("ShaderNodeBsdfPrincipled")
                    && item[1] == json!("shader_node")),
            "{out}"
        );
        assert_eq!(
            text(&out["described"][0], "describe kind"),
            "shader_node",
            "{out}"
        );
        assert_eq!(
            text(&out["described"][1], "describe id"),
            "ShaderNodeBsdfPrincipled",
            "{out}"
        );
        assert_eq!(
            out["described"][2],
            json!([["NodeSocketColor"]]),
            "Base Color socket: {out}"
        );

        assert_eq!(
            text(&out["frame"][0], "render path"),
            png.to_string_lossy(),
            "{out}"
        );
        assert_eq!(number(&out["frame"][1], "frame width"), 32.0, "{out}");
        assert_eq!(number(&out["frame"][2], "frame height"), 18.0, "{out}");
        assert_eq!(text(&out["frame"][3], "engine"), "CYCLES", "{out}");
        assert_eq!(text(&out["frame"][4], "device"), "CPU", "{out}");
        assert_eq!(text(&out["frame"][5], "format"), "PNG", "{out}");
        assert_eq!(out["frame"][6], json!(false), "frame is not blank: {out}");
        assert_eq!(text(&out["frame"][7], "camera"), "Cam", "{out}");
        assert!(png.is_file(), "render.frame wrote {png:?}");

        assert_eq!(
            text(&out["sheet"][0], "sheet path"),
            sheet.to_string_lossy(),
            "{out}"
        );
        assert_eq!(
            number(&out["sheet"][1], "sheet width"),
            76.0,
            "two 32px tiles, a 4px gutter and a 4px sheet margin: {out}"
        );
        // 18px frame, 11px label band, and two 4px margins.
        assert_eq!(number(&out["sheet"][2], "sheet height"), 37.0, "{out}");
        assert_eq!(number(&out["sheet"][3], "columns"), 2.0, "{out}");
        assert_eq!(number(&out["sheet"][4], "rows"), 1.0, "{out}");
        assert_eq!(out["sheet"][5], json!([1, 2]), "{out}");
        assert_eq!(text(&out["sheet"][6], "preset"), "scene", "{out}");
        assert_eq!(text(&out["sheet"][7], "sheet engine"), "CYCLES", "{out}");
        assert_eq!(out["sheet"][8], json!(false), "sheet is not blank: {out}");
        assert!(sheet.is_file(), "render.contact_sheet wrote {sheet:?}");

        assert_eq!(
            text(&out["restored"][0], "restored snapshot"),
            "cap-base",
            "{out}"
        );
        assert_eq!(out["restored"][2], json!(true), "Later is undone: {out}");
        assert_eq!(
            out["restored"][3],
            json!(true),
            "Plate survives the restore: {out}"
        );
    });
}

// ---------------------------------------------- 15. deleted commands' replacements

/// Every deleted command whose replacement another test does not isolate by name: object.drop
/// (a scene ray_cast placing a raised cube flush on a floor at z=0), object.transform plus
/// transform_apply (the scale moved into the mesh data), object.set (rename, parent,
/// hide_render, a custom property, and moving an object between collections), the marker.*
/// commands (reading timeline_markers, moving a marker, the overview's markers and shots),
/// render.configure and compositor.configure, armature.inspect, material.list, nodegraph and
/// geonodes inspection (nodes, links, socket links, the interface tree), constraint.set,
/// config.set restoring a default (config.reset), session.info's snapshots (snapshot.list) and
/// D.orphans_purge. GPU-free, on the shared engine.
#[test]
fn every_deleted_command_replacement_proven() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-cap-replacements");

        // object.drop: a ray from under the raised cube finds the floor at z=0; the cube is
        // then placed so its underside sits on it.
        let dropped = s.run(
            r#"
            const floorMesh = D.meshes.new("FloorMe");
            floorMesh.from_pydata([[-5, -5, 0], [5, -5, 0], [5, 5, 0], [-5, 5, 0]], [], [[0, 1, 2, 3]]);
            const floor = D.objects.new("Floor", floorMesh);
            C.scene.collection.objects.link(floor);
            const boxMesh = D.meshes.new("DropBoxMe");
            boxMesh.from_pydata([[-1, -1, -1], [1, -1, -1], [1, 1, -1], [-1, 1, -1],
                                 [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]], [],
                                [[0, 1, 2, 3], [4, 7, 6, 5], [0, 4, 5, 1], [1, 5, 6, 2],
                                 [2, 6, 7, 3], [3, 7, 4, 0]]);
            const box = D.objects.new("DropBox", boxMesh);
            C.scene.collection.objects.link(box);
            box.location = [0.25, 0.5, 2.0];
            const hit = C.scene.ray_cast(C.evaluated_depsgraph_get(), [0.25, 0.5, 0.99], [0, 0, -1]);
            box.location[2] = hit[1][2] + 1.0;
            const top = C.scene.ray_cast(C.evaluated_depsgraph_get(), [0.25, 0.5, 4.0], [0, 0, -1]);
            return {hit: [hit[0], hit[1][2], hit[4] === null ? null : hit[4].name],
                    z: box.location[2], top: top[1][2],
                    on: top[4] === null ? null : top[4].name};
            "#,
        );
        assert_eq!(dropped["hit"][0], json!(true), "{dropped}");
        assert!(
            number(&dropped["hit"][1], "floor hit z").abs() < 1e-6,
            "{dropped}"
        );
        assert_eq!(
            text(&dropped["hit"][2], "floor hit object"),
            "Floor",
            "{dropped}"
        );
        close_to(&dropped["z"], 1.0, "the cube placed flush on the floor");
        close_to(&dropped["top"], 2.0, "the placed cube's top face");
        assert_eq!(
            text(&dropped["on"], "ray hit object"),
            "DropBox",
            "{dropped}"
        );

        // object.transform + bpy.ops.object.transform_apply: the transform moves into the
        // mesh data, which keeps the world placement the object had.
        let transformed = s.run(
            r#"
            const mesh = D.meshes.new("StretchMe");
            mesh.from_pydata([[-1, -1, -1], [1, -1, -1], [1, 1, -1], [-1, 1, -1],
                              [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]], [],
                             [[0, 1, 2, 3], [4, 7, 6, 5], [0, 4, 5, 1], [1, 5, 6, 2],
                              [2, 6, 7, 3], [3, 7, 4, 0]]);
            const ob = D.objects.new("Stretch", mesh);
            C.scene.collection.objects.link(ob);
            ob.location = [1, 2, 3];
            ob.scale = [2, 3, 4];
            for (const other of D.objects) { other.select_set(false); }
            ob.select_set(true);
            C.view_layer.objects.active = ob;
            const status = await bpy.ops.object.transform_apply({scale: true}, {object: ob});
            const co = new Float32Array(mesh.vertices.length * 3);
            mesh.vertices.foreach_get("co", co);
            const extent = [0, 0, 0];
            for (let i = 0; i < co.length; i++) { extent[i % 3] = Math.max(extent[i % 3], Math.abs(co[i])); }
            return {status, scale: ob.scale.toArray(), location: ob.location.toArray(), extent};
            "#,
        );
        assert_eq!(transformed["status"], json!(["FINISHED"]), "{transformed}");
        assert_eq!(transformed["scale"], json!([1, 1, 1]), "{transformed}");
        assert_eq!(transformed["location"], json!([0, 0, 0]), "{transformed}");
        // The unit cube's corners, scaled by 2/3/4 and shifted by the old [1, 2, 3].
        array_close(
            &transformed["extent"],
            &[3.0, 5.0, 7.0],
            "the applied transform in the mesh data",
        );

        // object.set: its name, parent, render visibility, a custom property and its
        // collection links, all written through the binding.
        let set = s.run(
            r#"
            const parent = D.objects.new("SetParent", null);
            C.scene.collection.objects.link(parent);
            const child = D.objects.new("SetChild", D.meshes.new("SetChildMe"));
            C.scene.collection.objects.link(child);
            child.name = "SetRenamed";
            child.parent = parent;
            child.hide_render = true;
            child["label"] = "hero";
            const other = D.collections.new("SetOther");
            C.scene.collection.children.link(other);
            C.scene.collection.objects.unlink(child);
            other.objects.link(child);
            return {name: child.name, parent: child.parent.name, hide_render: child.hide_render,
                    label: child["label"], linked: other.objects.keys(),
                    in_scene: C.scene.collection.objects.get("SetRenamed") === null};
            "#,
        );
        assert_eq!(text(&set["name"], "renamed object"), "SetRenamed", "{set}");
        assert_eq!(text(&set["parent"], "parent"), "SetParent", "{set}");
        assert_eq!(set["hide_render"], json!(true), "{set}");
        assert_eq!(text(&set["label"], "custom property"), "hero", "{set}");
        assert_eq!(set["linked"], json!(["SetRenamed"]), "{set}");
        assert_eq!(
            set["in_scene"],
            json!(true),
            "unlinked from the scene: {set}"
        );

        // marker.list / marker.move / marker.shots: the timeline markers, one moved, and the
        // overview reporting both the markers and the shots they bind.
        let markers = s.run(
            r#"
            C.scene.frame_start = 1;
            C.scene.frame_end = 30;
            for (const name of ["s010", "s020"]) {
              const camera = D.cameras.new(name + "Cam");
              C.scene.collection.objects.link(D.objects.new(name + "Cam", camera));
            }
            C.scene.timeline_markers.new("s010", {frame: 10}).camera = D.objects["s010Cam"];
            C.scene.timeline_markers.new("s020", {frame: 20}).camera = D.objects["s020Cam"];
            const listed = C.scene.timeline_markers.keys();
            const moved = C.scene.timeline_markers.get("s020");
            moved.frame = 25;
            const overview = await ba.scene.inspect({});
            return {listed,
                    frames: C.scene.timeline_markers.values().map((m) => [m.name, m.frame]),
                    markers: overview.markers.map((m) => [m.name, m.frame, m.camera]),
                    shots: overview.shots.map((shot) => [shot.camera, shot.frame_start, shot.frame_end])};
            "#,
        );
        assert_eq!(markers["listed"], json!(["s010", "s020"]), "{markers}");
        assert_eq!(
            markers["frames"],
            json!([["s010", 10], ["s020", 25]]),
            "{markers}"
        );
        assert_eq!(
            markers["markers"],
            json!([["s010", 10, "s010Cam"], ["s020", 25, "s020Cam"]]),
            "{markers}"
        );
        assert_eq!(
            markers["shots"],
            json!([["s010Cam", 1, 24], ["s020Cam", 25, 30]]),
            "{markers}"
        );

        // render.configure and compositor.configure: every setting the old commands took.
        let render = s.run(
            r#"
            C.scene.render.engine = "CYCLES";
            C.scene.render.resolution_x = 320;
            C.scene.render.resolution_y = 180;
            C.scene.render.resolution_percentage = 50;
            C.scene.cycles.samples = 7;
            C.scene.cycles.device = "CPU";
            C.scene.eevee.taa_render_samples = 16;
            C.scene.view_settings.view_transform = "Standard";
            C.scene.render.use_compositing = true;
            C.scene.render.compositor_device = "CPU";
            return {engine: C.scene.render.engine,
                    resolution: [C.scene.render.resolution_x, C.scene.render.resolution_y,
                                 C.scene.render.resolution_percentage],
                    samples: C.scene.cycles.samples, device: C.scene.cycles.device,
                    eevee: C.scene.eevee.taa_render_samples,
                    transform: C.scene.view_settings.view_transform,
                    compositing: C.scene.render.use_compositing,
                    compositor_device: C.scene.render.compositor_device};
            "#,
        );
        assert_eq!(text(&render["engine"], "engine"), "CYCLES", "{render}");
        assert_eq!(
            nums(&render["resolution"]),
            [320.0, 180.0, 50.0],
            "{render}"
        );
        assert_eq!(
            number(&render["samples"], "cycles samples"),
            7.0,
            "{render}"
        );
        assert_eq!(text(&render["device"], "cycles device"), "CPU", "{render}");
        assert_eq!(number(&render["eevee"], "eevee samples"), 16.0, "{render}");
        assert_eq!(
            text(&render["transform"], "view transform"),
            "Standard",
            "{render}"
        );
        assert_eq!(render["compositing"], json!(true), "{render}");
        assert_eq!(
            text(&render["compositor_device"], "compositor device"),
            "CPU",
            "{render}"
        );

        // armature.inspect: the bones the data has and the pose bones that move them.
        let armature = s.run(
            r#"
            const data = D.armatures.new("ProvenArm");
            const rig = D.objects.new("ProvenRig", data);
            C.scene.collection.objects.link(rig);
            C.view_layer.objects.active = rig;
            rig.select_set(true);
            await bpy.ops.object.mode_set({mode: "EDIT"}, {object: rig});
            const root = data.edit_bones.new("root");
            root.head = [0, 0, 0];
            root.tail = [0, 0, 1];
            const tip = data.edit_bones.new("tip");
            tip.head = [0, 0, 1];
            tip.tail = [0, 0, 2];
            tip.parent = root;
            tip.use_connect = true;
            await bpy.ops.object.mode_set({mode: "OBJECT"}, {object: rig});
            return {bones: data.bones.keys(), pose: rig.pose.bones.keys()};
            "#,
        );
        assert_eq!(armature["bones"], json!(["root", "tip"]), "{armature}");
        assert_eq!(armature["pose"], json!(["root", "tip"]), "{armature}");

        // material.list: D.materials by name.
        let materials = s.run(r#"D.materials.new("ProvenMat"); return D.materials.keys();"#);
        assert!(
            materials
                .as_array()
                .is_some_and(|names| names.contains(&json!("ProvenMat"))),
            "{materials}"
        );

        // nodegraph.inspect / geonodes.inspect: nodes, links, socket links and the interface.
        let graphs = s.run(
            r#"
            const ng = D.node_groups.new("ProvenGeo", "GeometryNodeTree");
            ng.interface.new_socket("Geometry", {in_out: "INPUT", socket_type: "NodeSocketGeometry"});
            ng.interface.new_socket("Geometry", {in_out: "OUTPUT", socket_type: "NodeSocketGeometry"});
            const input = ng.nodes.new("NodeGroupInput");
            const output = ng.nodes.new("NodeGroupOutput");
            const sphere = ng.nodes.new("GeometryNodeMeshIcoSphere");
            const join = ng.nodes.new("GeometryNodeJoinGeometry");
            ng.links.new(input.outputs.get(0), sphere.inputs.get(0));
            ng.links.new(sphere.outputs.get(0), join.inputs.get(0));
            ng.links.new(join.outputs.get(0), output.inputs.get(0));
            return {nodes: ng.nodes.length, links: ng.links.length,
                    sockets: ng.interface.items_tree.values()
                      .map((sock) => [sock.in_out, sock.name, sock.socket_type])
                      .sort((a, b) => (a[0] < b[0] ? -1 : 1)),
                    fed: sphere.outputs.get(0).links.length,
                    from: join.inputs.get(0).links[0].from_node.name,
                    into: sphere.outputs.get(0).links[0].to_socket.identifier};
            "#,
        );
        assert_eq!(number(&graphs["nodes"], "nodes"), 4.0, "{graphs}");
        assert_eq!(number(&graphs["links"], "links"), 3.0, "{graphs}");
        assert_eq!(
            graphs["sockets"],
            json!([
                ["INPUT", "Geometry", "NodeSocketGeometry"],
                ["OUTPUT", "Geometry", "NodeSocketGeometry"]
            ]),
            "{graphs}"
        );
        assert_eq!(number(&graphs["fed"], "sockets fed"), 1.0, "{graphs}");
        assert_eq!(
            text(&graphs["from"], "link source"),
            "Ico Sphere",
            "{graphs}"
        );
        assert_eq!(
            text(&graphs["into"], "link destination"),
            "Geometry",
            "{graphs}"
        );

        // constraint.set: mutating a constraint's influence and reading it back.
        let constraint = s.run(
            r#"
            const target = D.objects.new("FollowTarget", null);
            C.scene.collection.objects.link(target);
            const follower = D.objects.new("Follower", D.meshes.new("FollowerMe"));
            C.scene.collection.objects.link(follower);
            const copy = follower.constraints.new("COPY_LOCATION");
            copy.name = "Follow";
            copy.target = target;
            copy.influence = 0.25;
            return [copy.type, copy.name, copy.target.name, copy.influence];
            "#,
        );
        assert_eq!(
            constraint,
            json!(["COPY_LOCATION", "Follow", "FollowTarget", 0.25]),
            "{constraint}"
        );

        // config.set back to the documented default: what config.reset did.
        let config = s.run(
            r#"
            const defaults = (await ba.config.get({})).defaults;
            const key = "gpu_min_free_mib";
            const target = defaults[key] === 513 ? 512 : 513;
            const changed = await ba.config.set({[key]: target});
            const after = (await ba.config.get({})).config[key];
            const restored = await ba.config.set({[key]: defaults[key]});
            const back = (await ba.config.get({})).config[key];
            return {updated: changed.updated.includes(key), target, after,
                    default: defaults[key], back};
            "#,
        );
        assert_eq!(config["updated"], json!(true), "{config}");
        assert_eq!(config["after"], config["target"], "{config}");
        assert!(
            [512.0, 513.0].contains(&number(&config["target"], "target value")),
            "{config}"
        );
        assert_eq!(
            config["back"], config["default"],
            "restored to the default: {config}"
        );

        // session.info's snapshots list: what snapshot.list used to return.
        let snapshots = s.run(
            r#"
            await ba.snapshot.save({name: "proven-base"});
            const info = await ba.session.info({});
            return {names: info.snapshots.map((snap) => snap.name),
                    current: info.current_snapshot, count: info.snapshots_count};
            "#,
        );
        assert!(
            snapshots["names"]
                .as_array()
                .is_some_and(|names| names.contains(&json!("proven-base"))),
            "{snapshots}"
        );
        assert_eq!(
            text(&snapshots["current"], "current snapshot"),
            "proven-base",
            "{snapshots}"
        );
        assert!(
            number(&snapshots["count"], "snapshot count") >= 1.0,
            "{snapshots}"
        );

        // D.orphans_purge: an unlinked mesh is unused and goes, and the count says so.
        let purge = s.run(
            r#"
            D.meshes.new("OrphanMe");
            const before = D.meshes.get("OrphanMe") !== null;
            const removed = D.orphans_purge();
            return [before, removed, D.meshes.get("OrphanMe") === null];
            "#,
        );
        assert_eq!(purge[0], json!(true), "{purge}");
        assert!(
            number(&purge[1], "orphans removed") >= 1.0,
            "orphans_purge removed nothing: {purge}"
        );
        assert_eq!(purge[2], json!(true), "the orphan mesh is gone: {purge}");
    });
}
