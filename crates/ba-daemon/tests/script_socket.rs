//! script.run over the daemon socket (cargo feature "script"): one request runs many
//! commands in-process; a background script.run is a job; an uncaught command error keeps
//! its code; concurrent clients, plain requests and mid-call cancels share one session.
//! GPU-free: the daemon runs on this test's main thread with init_gpu = false.
#![cfg(feature = "script")]

use ba_daemon::ServerOptions;
use ba_protocol::{ErrorCode, Request, Response, write_frame};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

mod common;

fn temp_root() -> PathBuf {
    common::root("script-socket")
}

fn connect(socket: &Path) -> ba_protocol::transport::Stream {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match ba_protocol::transport::connect(socket) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(20)))
                    .unwrap();
                return stream;
            }
            Err(error) => {
                assert!(Instant::now() < deadline, "daemon never listened: {error}");
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn call(stream: &mut ba_protocol::transport::Stream, cmd: &str, params: Value) -> Response {
    let request = Request {
        id: Some(cmd.to_string()),
        cmd: cmd.to_string(),
        params,
        token: None,
        protocol: ba_protocol::PROTOCOL_VERSION,
        extensions: None,
    };
    write_frame(stream, &request).expect("write request");
    Response::read(stream, &mut |_| {})
        .expect("read response")
        .expect("daemon closed the connection")
}

fn ok(stream: &mut ba_protocol::transport::Stream, cmd: &str, params: Value) -> Value {
    let response = call(stream, cmd, params);
    assert!(response.ok, "{cmd}: {:?}", response.error);
    response.result.unwrap()
}

fn client_scenario(socket: &Path) {
    let mut stream = connect(socket);
    ok(&mut stream, "session.reset", json!({}));
    let out = ok(
        &mut stream,
        "script.run",
        json!({"code": "for (let i = 0; i < 20; i++) {\n  const ob = D.objects.new('E' + i, null);\n  C.scene.collection.objects.link(ob);\n}\nreturn (await ba.scene.inspect({detail: true})).objects.length"}),
    );
    assert_eq!(out["result"], json!(20), "{out}");
    assert_eq!(out["summary"]["calls"], json!(1), "{out}");
    // The objects persist in the session after the script.
    let scene = ok(&mut stream, "scene.object_inspect", json!({"name": "E19"}));
    assert_eq!(scene["name"], json!("E19"));

    // An uncaught command error fails the request with that command's code.
    let failed = call(
        &mut stream,
        "script.run",
        json!({"code": "await ba.scene.object_inspect({name: 'Nope'})"}),
    );
    let error = failed.error.expect("uncaught NOT_FOUND");
    assert_eq!(error.code, ErrorCode::NotFound, "{error:?}");
    assert_eq!(
        error.details.as_ref().unwrap()["first_error"]["command"],
        json!("scene.object_inspect")
    );

    // As a background job: job.wait returns the script's result.
    let job = ok(
        &mut stream,
        "script.run",
        json!({"code": "return (await ba.scene.object_inspect({name: 'E3'})).name", "background": true}),
    );
    let done = ok(
        &mut stream,
        "job.wait",
        json!({"job_id": job["job_id"], "timeout_ms": 10000}),
    );
    assert_eq!(done["state"], json!("succeeded"), "{done}");
    assert_eq!(done["result"]["result"], json!("E3"), "{done}");
    // job.cancel stops a background script promptly, computing or between calls, also when
    // it lands before the program's first step.
    for (code, after) in [
        ("while (true) {}", Duration::from_millis(100)),
        (
            "while (true) await ba.scene.object_inspect({name: 'E1'});",
            Duration::from_millis(100),
        ),
        ("while (true) {}", Duration::ZERO),
        ("while (true) {}", Duration::ZERO),
        ("while (true) {}", Duration::ZERO),
    ] {
        let job = ok(
            &mut stream,
            "script.run",
            json!({"code": code, "background": true}),
        );
        thread::sleep(after);
        ok(&mut stream, "job.cancel", json!({"job_id": job["job_id"]}));
        let done = ok(
            &mut stream,
            "job.wait",
            json!({"job_id": job["job_id"], "timeout_ms": 10000}),
        );
        assert_eq!(done["state"], json!("cancelled"), "{code}: {done}");
    }
    // The session still serves requests afterwards.
    ok(&mut stream, "scene.object_inspect", json!({"name": "E2"}));
    concurrent_clients(socket);
    ok(&mut stream, "scene.object_inspect", json!({"name": "E2"}));
    mesh_attributes_round_trip(&mut stream);
    evaluated_mesh(&mut stream, socket.parent().unwrap());
    a_runs_edits_survive_save_and_reopen(socket);
    a_frame_read_is_evaluated_on_the_first_call(socket);
    a_program_file_runs_through_path(socket, socket.parent().expect("socket dir"));
    ok(&mut stream, "session.shutdown", json!({}));
}

/// A background script whose every call is a large `bulk.mesh_upload`, so a cancel mostly
/// lands while one of its calls is running on the actor.
const SLOW_CALLS: &str = "const ob = D.objects.new(params.name, D.meshes.new(params.name));
C.scene.collection.objects.link(ob);
const n = 300, positions = new Float32Array((n + 1) * (n + 1) * 3);
for (let y = 0; y <= n; y++) for (let x = 0; x <= n; x++) positions.set([x, y, 0], (y * (n + 1) + x) * 3);
const face_vertices = new Int32Array(n * n * 4), face_sizes = new Int32Array(n * n).fill(4);
for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) {
  const v = y * (n + 1) + x;
  face_vertices.set([v, v + 1, v + n + 2, v + n + 1], (y * n + x) * 4);
}
while (true) await bulk.mesh_upload({object: params.name, positions, face_vertices, face_sizes});";

/// Several connections at once: foreground scripts from four clients, plain requests from
/// another while they run, and background scripts cancelled mid-call from a third. Every
/// script keeps its own result and the session keeps serving.
fn concurrent_clients(socket: &Path) {
    let mut workers: Vec<thread::JoinHandle<()>> = (0..4)
        .map(|client| {
            let socket = socket.to_path_buf();
            thread::spawn(move || {
                let mut stream = connect(&socket);
                for round in 0..3 {
                    let out = ok(
                        &mut stream,
                        "script.run",
                        json!({
                            "code": "for (let k = 0; k < 10; k++) {\n  const ob = D.objects.new(params.prefix + k, null);\n  C.scene.collection.objects.link(ob);\n}\nreturn (await ba.scene.inspect({detail: true})).objects.filter(o => o.name.startsWith(params.prefix)).length",
                            "params": {"prefix": format!("C{client}_{round}_")}
                        }),
                    );
                    assert_eq!(out["result"], json!(10), "{out}");
                    assert_eq!(out["summary"]["calls"], json!(1), "{out}");
                }
            })
        })
        .collect();
    let plain_socket = socket.to_path_buf();
    workers.push(thread::spawn(move || {
        let mut stream = connect(&plain_socket);
        for k in 0..20 {
            let name = format!("P{k}");
            ok(
                &mut stream,
                "script.run",
                json!({"code": format!("const ob = D.objects.new('{name}', null);\nC.scene.collection.objects.link(ob);\nreturn true;")}),
            );
            let found = ok(&mut stream, "scene.object_inspect", json!({"name": name}));
            assert_eq!(found["name"], json!(name));
        }
    }));
    let cancel_socket = socket.to_path_buf();
    workers.push(thread::spawn(move || {
        let mut stream = connect(&cancel_socket);
        // Building the arrays takes about half a second in a debug build; cancel after that.
        for (round, delay_ms) in [600u64, 800, 1000].into_iter().enumerate() {
            let job = ok(
                &mut stream,
                "script.run",
                json!({"code": SLOW_CALLS, "params": {"name": format!("Grid{round}")}, "background": true}),
            );
            thread::sleep(Duration::from_millis(delay_ms));
            ok(&mut stream, "job.cancel", json!({"job_id": job["job_id"]}));
            let done = ok(
                &mut stream,
                "job.wait",
                json!({"job_id": job["job_id"], "timeout_ms": 15000}),
            );
            assert_eq!(done["state"], json!("cancelled"), "{done}");
        }
    }));
    let panics: Vec<_> = workers
        .into_iter()
        .filter_map(|worker| worker.join().err())
        .collect();
    if let Some(panic) = panics.into_iter().next() {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn script_run_over_the_socket() {
    let root = temp_root();
    let socket = root.join("ba.sock");
    let client_socket = socket.clone();
    let clients = thread::spawn(move || client_scenario(&client_socket));
    let served = ba_daemon::serve_session_with(ServerOptions {
        socket_path: socket.clone(),

        runtime_root: socket.parent().unwrap().to_path_buf(),
        session_id: "teartest-script-socket".to_string(),
        token: None,
        gpu: false,
        idle_shutdown: Some(Duration::from_secs(1)),
        config_path: Some(root.join("config.json")),
        max_jobs_retained: 16,
        log_level: Some("error".to_string()),
    });
    let client_result = clients.join();
    assert!(
        served.is_ok(),
        "daemon returned an error: {:?}",
        served.err()
    );
    if let Err(panic) = client_result {
        std::panic::resume_unwind(panic);
    }
    let _ = fs::remove_dir_all(&root);
}

/// A program file runs through script.run {path}: the daemon reads it, so an MCP or code-mode
/// caller needs no shell to ship a file, and the CLI maps onto the same parameter. Exactly
/// one of code or path. The root confines fs independently of an absolute entry.
fn a_program_file_runs_through_path(socket: &Path, root: &Path) {
    let mut stream = connect(socket);
    let dir = root.join("progs");
    fs::create_dir_all(&dir).unwrap();
    let prog = dir.join("prog.js");
    fs::write(
        &prog,
        "import { two } from './lib/x.js';\nreturn {n: 40 + two, p: params.p};",
    )
    .unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/x.js"), "export const two = 2;").unwrap();

    // path alone runs the file, with its relative imports resolving next to it.
    let out = ok(
        &mut stream,
        "script.run",
        json!({"path": prog.to_string_lossy(), "params": {"p": 7}}),
    );
    assert_eq!(out["result"], json!({"n": 42, "p": 7}), "{out}");

    // Code with the same source is the other way to pass the same program.
    let same = ok(
        &mut stream,
        "script.run",
        json!({"code": "return {n: 42, p: params.p};", "params": {"p": 7}}),
    );
    assert_eq!(same["result"], out["result"], "{same}");

    // Both: a validation error, not a precedence rule.
    let both = call(
        &mut stream,
        "script.run",
        json!({"path": prog.to_string_lossy(), "code": "return 1"}),
    );
    let error = both.error.expect("code and path together are refused");
    assert_eq!(error.code, ErrorCode::ValidationError, "{error:?}");
    assert!(error.message.contains("both given"), "{error:?}");

    // Neither: also an error, naming both ways.
    let none = call(&mut stream, "script.run", json!({}));
    let error = none.error.expect("no program is refused");
    assert_eq!(error.code, ErrorCode::ValidationError, "{error:?}");

    // Relative program paths resolve under root.
    let under = ok(
        &mut stream,
        "script.run",
        json!({"path": "progs/prog.js", "root": root.to_string_lossy(), "params": {"p": 1}}),
    );
    assert_eq!(under["result"]["n"], json!(42), "{under}");
    let outputs = root.join("outputs");
    fs::create_dir_all(&outputs).unwrap();
    let outside = ok(
        &mut stream,
        "script.run",
        json!({"path":prog,"root":outputs,"params":{"p":7}}),
    );
    assert_eq!(outside["result"], out["result"]);
    for op in ["read", "write"] {
        let code = format!(
            "fs.{op}(params.file{});",
            if op == "write" { ", 'bad'" } else { "" }
        );
        let probe = dir.join("probe.js");
        fs::write(&probe, code).unwrap();
        let denied = call(
            &mut stream,
            "script.run",
            json!({"path":probe,"root":outputs,"params":{"file":prog}}),
        );
        assert!(denied.error.unwrap().message.contains("outside"));
    }
}

/// A read of a frame reports that frame's evaluated values on the FIRST call, scene already
/// on the frame included: a write that animation overrides is still in the original datablock
/// until the frame is evaluated, and reporting it would be the frame's value for nobody.
fn a_frame_read_is_evaluated_on_the_first_call(socket: &Path) {
    let mut stream = connect(socket);
    ok(&mut stream, "session.reset", json!({}));
    // Key visibility and a transform, leaving the raw writes of the last edit behind.
    ok(
        &mut stream,
        "script.run",
        json!({"code": "
bpy.ops.mesh.primitive_cube_add();
C.active_object.name = 'V';
const ob = D.objects['V'];
ob.hide_render = false; ob.keyframe_insert('hide_render', {frame: 1});
ob.hide_render = true;  ob.keyframe_insert('hide_render', {frame: 10});
ob.location = [0, 0, 0]; ob.keyframe_insert('location', 2, 1);
ob.location = [0, 0, 5]; ob.keyframe_insert('location', 2, 10);
return C.scene.frame_current;"}),
    );

    // The scene is on frame 1, which is the first frame read: it must still be evaluated.
    let first = ok(
        &mut stream,
        "scene.object_inspect",
        json!({"name": "V", "frame": 1}),
    );
    assert_eq!(first["hide_render"], json!(false), "{first}");
    assert_eq!(first["transform"]["location"][2], json!(0.0), "{first}");
    // Another frame, then the same one again: every call agrees with the keys.
    let ten = ok(
        &mut stream,
        "scene.object_inspect",
        json!({"name": "V", "frame": 10}),
    );
    assert_eq!(ten["hide_render"], json!(true), "{ten}");
    assert_eq!(ten["transform"]["location"][2], json!(5.0), "{ten}");
    let again = ok(
        &mut stream,
        "scene.object_inspect",
        json!({"name": "V", "frame": 1}),
    );
    assert_eq!(again["hide_render"], first["hide_render"], "{again}");
    assert_eq!(
        again["transform"]["location"][2], first["transform"]["location"][2],
        "{again}"
    );

    // A raw write in a later run does not leak into the next frame read either.
    ok(
        &mut stream,
        "script.run",
        json!({"code": "const ob = D.objects['V'];\nob.location = [0, 0, 77];\nob.keyframe_insert('location', 2, 20);", "atomic": false}),
    );
    let after = ok(
        &mut stream,
        "scene.object_inspect",
        json!({"name": "V", "frame": 1}),
    );
    assert_eq!(after["transform"]["location"][2], json!(0.0), "{after}");
}

/// Many kinds of edit in one run survive a save and a reopen: the file is the state, so what
/// a run reported must still be there after a round trip.
fn a_runs_edits_survive_save_and_reopen(socket: &Path) {
    let mut stream = connect(socket);
    ok(&mut stream, "session.reset", json!({}));
    let code = "
// Build: a cube parented to an empty control, a constraint, a driver on its scale, and the
// control's lift property with its UI range.
bpy.ops.mesh.primitive_cube_add({location: [1, 2, 3]});
C.active_object.name = 'Hero';
const hero = D.objects['Hero'];
const ctrl = D.objects.new('Ctrl', null);
C.scene.collection.objects.link(ctrl);
hero.parent = ctrl;
const copy = hero.constraints.new('COPY_LOCATION');
copy.name = 'CL';
copy.target = ctrl;
copy.influence = 0.5;
const driver = hero.driver_add('scale', 0);
driver.driver.type = 'SCRIPTED';
driver.driver.expression = 'max(0.1, v)';
const variable = driver.driver.variables.new();
variable.name = 'v';
variable.type = 'SINGLE_PROP';
variable.targets[0].id = ctrl;
variable.targets[0].data_path = '[\"lift\"]';
ctrl['lift'] = 0.25;
ctrl.id_properties_ui('lift').update({min: -1, max: 1, description: 'Lift'});
// Keys: 400 points written in one foreach_set, then one update.
ctrl.animation_data_create();
ctrl.animation_data.action = D.actions.new('CtrlAction');
const fc = ctrl.animation_data.action.fcurve_ensure_for_datablock(ctrl, 'location', {index: 2});
const n = 400, co = new Float32Array(n * 2);
for (let i = 0; i < n; i++) { co[i * 2] = i + 1; co[i * 2 + 1] = Math.sin(i / 20); }
fc.keyframe_points.add(n);
fc.keyframe_points.foreach_set('co', co);
fc.update();
ctrl['audit_note'] = 'audit';
return 'built';";
    let built = ok(&mut stream, "script.run", json!({"code": code}));
    assert_eq!(built["result"], json!("built"), "{built}");

    let blend =
        std::env::temp_dir().join(format!("ba-script-roundtrip-{}.blend", std::process::id()));
    let saved = ok(
        &mut stream,
        "session.save",
        json!({"path": blend.to_string_lossy()}),
    );
    assert!(saved["bytes"].as_u64().unwrap_or(0) > 0, "{saved}");

    // Reopen the file and read every edit back.
    ok(
        &mut stream,
        "session.open",
        json!({"path": blend.to_string_lossy()}),
    );
    let hero = ok(&mut stream, "scene.object_inspect", json!({"name": "Hero"}));
    assert_eq!(hero["parent"], json!("Ctrl"), "{hero}");
    assert_eq!(hero["constraints"][0]["name"], json!("CL"), "{hero}");
    assert_eq!(hero["constraints"][0]["influence"], json!(0.5), "{hero}");
    assert_eq!(hero["drivers"][0]["data_path"], json!("scale"), "{hero}");
    let ctrl = ok(&mut stream, "scene.object_inspect", json!({"name": "Ctrl"}));
    let lift = &ctrl["custom_props"]["lift"];
    assert_eq!(lift["value"], json!(0.25), "{ctrl}");
    // The control's UI metadata round-trips with it.
    assert_eq!(lift["min"], json!(-1.0), "{ctrl}");
    assert_eq!(lift["max"], json!(1.0), "{ctrl}");
    assert_eq!(lift["description"], json!("Lift"), "{ctrl}");
    assert_eq!(
        ctrl["custom_props"]["audit_note"]["value"],
        json!("audit"),
        "{ctrl}"
    );
    assert_eq!(ctrl["fcurves"][0]["data_path"], json!("location"), "{ctrl}");
    assert_eq!(ctrl["fcurves"][0]["keyframe_count"], json!(400), "{ctrl}");
    let _ = fs::remove_file(&blend);
}

/// Read a subdivided quad, then replace it with a Geometry Nodes cube.
fn evaluated_mesh(stream: &mut ba_protocol::transport::Stream, root: &Path) {
    let out = ok(
        stream,
        "script.run",
        json!({"detail":true,"code": r#"
        const ob = D.objects.new("Readback", D.meshes.new("Readback"));
        C.scene.collection.objects.link(ob);
        ob.data.materials.append(D.materials.new("A"));
        ob.data.materials.append(D.materials.new("B"));
        bulk.mesh_upload({
            object:"Readback", positions:new Float32Array([0,0,0,1,0,0,1,1,0,0,1,0]),
            face_vertices:new Int32Array([0,1,2,3]), face_sizes:new Int32Array([4]),
            material_indices:new Int32Array([1]), uvs:new Float32Array([0,0,1,0,1,1,0,1]),
            colors:new Float32Array(16).fill(1)
        });
        ob.modifiers.new("smooth","SUBSURF").levels=1;
        const m=await bulk.mesh_read({object:"Readback",evaluated:true});
        return {
            typed: m.positions instanceof Float32Array && m.normals instanceof Float32Array
                && m.face_vertices instanceof Int32Array && m.face_sizes instanceof Int32Array
                && m.material_indices instanceof Int32Array && m.uvs instanceof Float32Array
                && m.colors instanceof Float32Array,
            vertices: m.positions.length/3, sizes: [...m.face_sizes], corners: m.face_vertices.length,
            normals: m.normals.length===27 && [...m.normals].every((n,i)=>Math.abs(n-(i%3===2?1:0))<1e-6),
            materials: [...m.material_indices], uv: [m.uv_name,m.uvs.length,Math.abs(Math.max(...m.uvs)-1)<1e-6],
            colors: [m.color_domain,m.colors.length,Math.abs(m.colors[3]-1)<1e-6]
        };
    "#}),
    );
    eprintln!(
        "SUBSURF read: {} ms",
        out["detail"]["calls"]["commands"]["bulk.mesh_read"]["elapsed_ms"]
    );
    assert_eq!(
        out["result"],
        json!({
            "typed":true, "vertices":9, "sizes":[4,4,4,4], "corners":16, "normals":true,
            "materials":[1,1,1,1], "uv":["UVMap",32,true], "colors":["CORNER",64,true]
        })
    );
    let gn = ok(
        stream,
        "script.run",
        json!({"code":r#"
        const ob = D.objects.get("Readback");
        const ng = D.node_groups.new("Generate", "GeometryNodeTree");
        ng.interface.new_socket("Geometry", {in_out:"OUTPUT",socket_type:"NodeSocketGeometry"});
        const cube = ng.nodes.new("GeometryNodeMeshCube");
        const output = ng.nodes.new("NodeGroupOutput");
        ng.links.new(cube.outputs.get("Mesh"),output.inputs.get("Geometry"));
        ob.modifiers.new("Generate","NODES").node_group=ng;
        const m = bulk.mesh_read({object:"Readback"});
        return [m.positions.length/3,m.face_sizes.length,m.face_vertices.length];
    "#}),
    );
    assert_eq!(gn["result"], json!([8, 6, 24]));
    let glb = ok(
        stream,
        "asset.export",
        json!({"objects":["Readback"],"path":root.join("evaluated.glb")}),
    );
    assert_eq!(glb["gltf"]["triangles"], 12, "{glb}");
}

/// Two triangles sharing vertices but with independent UV/color corners.
fn mesh_attributes_round_trip(stream: &mut ba_protocol::transport::Stream) {
    let out = ok(
        stream,
        "script.run",
        json!({"code": r#"
const me = D.meshes.new("Panel");
const ob = D.objects.new("Panel", me);
C.scene.collection.objects.link(ob);
me.materials.append(D.materials.new("Red"));
me.materials.append(D.materials.new("Green"));
await bulk.mesh_upload({
    object: "Panel",
    positions: new Float32Array([0,0,0, 1,0,0, 1,1,0, 0,1,0]),
    face_vertices: new Int32Array([0,1,2, 0,2,3]),
    face_sizes: new Int32Array([3,3]),
    material_indices: new Int32Array([1,0]),
    uvs: new Float32Array([0,0, 1,0, 1,1, 0.5,0, 1,1, 0,1]),
    colors: new Float32Array([1,0,0,1, 1,0,0,1, 1,0,0,1, 0,1,0,0.5, 0,1,0,1, 0,1,0,1])
});
const data = D.objects["Panel"].data;
const color = data.color_attributes["Color"];
return {
    materials: [...data.polygons].map(p => data.materials[p.material_index].name),
    uv: [...data.uv_layers["UVMap"].uv[3].vector],
    domain: color.domain, first: [...color.data[0].color], seam: [...color.data[3].color]
};
"#}),
    );
    assert_eq!(out["summary"]["calls"], 1, "{out}");
    assert_eq!(
        out["result"],
        json!({"materials":["Green","Red"], "uv":[0.5,0],
        "domain":"CORNER", "first":[1,0,0,1], "seam":[0,1,0,0.5]})
    );

    // Replacing the same mesh also supports named layers and the vertex domain.
    let points = ok(
        stream,
        "script.run",
        json!({"code": r#"
const attributes = {
    object: "Panel",
    positions: new Float32Array([0,0,0, 1,0,0, 1,1,0, 0,1,0]),
    face_vertices: new Int32Array([0,1,2, 0,2,3]),
    face_sizes: new Int32Array([3,3]),
    uv_name: "Layout", uvs: new Float32Array(12),
    color_name: "Tint", color_domain: "POINT",
    colors: new Float32Array([1,0,0,1, 0,1,0,1, 0,0,1,1, 0,0,0,1])
};
await bulk.mesh_upload(attributes);
let failure;
try { await bulk.mesh_upload({...attributes, colors: new Float32Array(24)}); }
catch (e) { failure = e.code; }
const data = D.objects["Panel"].data;
const tint = data.color_attributes["Tint"];
return [failure, data.uv_layers["Layout"].name, tint.domain, tint.data.length, [...tint.data[2].color]];
"#}),
    );
    assert_eq!(
        points["result"],
        json!(["VALIDATION_ERROR", "Layout", "POINT", 4, [0, 0, 1, 1]])
    );
}
