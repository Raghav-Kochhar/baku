//! script.run: a JavaScript program calls ba commands in-process (cargo feature "script"),
//! with the socket's validation and errors, counted calls, logs and limits. GPU-free. Tests run
//! on parallel harness threads against the process's one engine (blender_sys::shared_engine).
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
    fn new(eng: &'a BlenderEngine) -> Self {
        let mut session = Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new("teartest-script-run"),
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

    fn script(&mut self, code: &str) -> Result<Value, CommandError> {
        self.call("script.run", json!({"code": code}))
    }
}

#[test]
fn bulk_read_returns_owned_arrays_and_validates_the_source() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        s.script(
            r#"
            const plane = D.objects.new("Plane", D.meshes.new("Plane"));
            C.scene.collection.objects.link(plane);
            bulk.mesh_upload({object:"Plane",positions:new Float32Array([0,0,0,1,0,0,1,1,0,0,1,0]),
                face_vertices:new Int32Array([0,1,2,3]), face_sizes:new Int32Array([4])});
            plane.modifiers.new("Smooth","SUBSURF").levels = 1;
        "#,
        )
        .unwrap();
        let read = s.script(r#"
            const base = bulk.mesh_read({object:"Plane", evaluated:false,normals:false});
            base.positions[0] = 123;
            const evaluated = ba.bulk.mesh_read({object:"Plane"});
            return [bulk.mesh_read({object:"Plane",evaluated:false}).positions[0],
                base.positions.length,base.normals === undefined,base.uvs === undefined,base.colors === undefined,
                evaluated.positions.length,evaluated.normals.length,[...evaluated.face_sizes],
                evaluated.face_vertices.length,[...evaluated.material_indices]];
        "#).unwrap();
        assert_eq!(
            read["result"],
            json!([
                0,
                12,
                true,
                true,
                true,
                27,
                27,
                [4, 4, 4, 4],
                16,
                [0, 0, 0, 0]
            ])
        );
        assert!(read.get("changed").is_none(), "{read}");
        for (args, code) in [
            ("object:'absent'", "NOT_FOUND"),
            ("object:'Plane',evaluated:1", "VALIDATION_ERROR"),
        ] {
            let error = s
                .script(&format!("bulk.mesh_read({{{args}}})"))
                .unwrap_err();
            assert_eq!(error.code.as_str(), code, "{error:?}");
        }
    });
}

#[test]
fn script_run_calls_commands_reports_calls_and_errors() {
    shared_engine(calls_commands_reports_calls_and_errors);
}

#[test]
fn fluid_sequence_calls_resolve_the_effective_script_root_before_solving_or_loading() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let root = tempfile::tempdir().unwrap();
        // Invalid mode keeps this test GPU-free even if path validation regresses.
        for code in [
            "ba.fluid.solve({mode:'invalid',sequence_dir:'../outside'})",
            "ba.fluid.solve({gpu_fluid:{mode:'invalid',sequence_dir:'../outside'}})",
            "await ba.bake.physics({kind:'FLUID',solver:'GPU',gpu_fluid:{mode:'invalid',sequence_dir:'../outside'}})",
            "ba.fluid.load_sequence_frame({object:'M',frame:1,sequence_dir:'../outside',gpu_fluid:{}})",
            "ba.fluid.import_sequence({sequence_dir:'../outside'})",
        ] {
            let error = s
                .call("script.run", json!({"code":code,"root":root.path()}))
                .unwrap_err();
            assert!(
                error.message.contains("root") && error.message.contains("../outside"),
                "{code}: {error:?}"
            );
        }
        let error = s.call("script.run", json!({"code":"ba.fluid.solve({sequence_dir:'.baku/extensions/cache',mode:'invalid'})","root":root.path()})).unwrap_err();
        assert!(error.message.contains("read-only"), "{error:?}");
    });
}

fn calls_commands_reports_calls_and_errors(eng: &BlenderEngine) {
    let mut s = Session::new(eng);

    // Loop over caller data, read back, log; every call is counted per command.
    let out = s.ok(
        "script.run",
        json!({
            "code": "for (const [i, name] of params.names.entries()) {\n  const me = D.meshes.new(name + 'Me');\n  me.from_pydata([[-1, -1, -1], [1, -1, -1], [1, 1, -1], [-1, 1, -1],\n                  [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]], [],\n                 [[0, 1, 2, 3], [4, 7, 6, 5], [0, 4, 5, 1], [1, 5, 6, 2],\n                  [2, 6, 7, 3], [3, 7, 4, 0]]);\n  const ob = D.objects.new(name, me);\n  C.scene.collection.objects.link(ob);\n  ob.location = [i * 2, 0, 0];\n}\nconst scene = await ba.scene.inspect({type_filter: ['MESH']});\nconsole.log('meshes', scene.objects.length);\nreturn scene.objects.map(o => [o.name, o.location[0]]);",
            "params": {"names": ["A", "B", "C"]},
            "detail": true
        }),
    );
    let result = out["result"].as_array().expect("result array");
    assert!(result.contains(&json!(["C", 4])), "{out}");
    assert_eq!(
        out["detail"]["logs"],
        json!([format!("meshes {}", result.len())]),
        "{out}"
    );
    assert_eq!(out["summary"]["calls"], json!(1), "{out}");
    assert_eq!(out["detail"]["calls"]["count"], json!(1), "{out}");
    assert_eq!(
        out["detail"]["calls"]["commands"]["scene.inspect"]["count"],
        json!(1),
        "{out}"
    );
    assert_eq!(
        out["detail"]["calls"]["commands"]["scene.inspect"]["errors"],
        json!(0),
        "{out}"
    );
    assert_eq!(out["truncated"], json!(false));
    assert!(out.get("first_error").is_none(), "{out}");
    assert!(
        s.state.dirty,
        "mutating calls inside the script mark the session dirty"
    );

    // A failing command throws a catchable Error with the wire error's fields;
    // first_error records it with its line even though the program caught it.
    let out = s
        .script("const x = 1;\ntry {\n  await ba.scene.object_inspect({name: 'Missing'});\n} catch (e) {\n  return [e.code, e.command, typeof e.fix_hint, e.message.startsWith('scene.object_inspect: ')];\n}")
        .expect("caught error");
    assert_eq!(
        out["result"],
        json!(["NOT_FOUND", "scene.object_inspect", "string", true]),
        "{out}"
    );
    assert_eq!(out["first_error"]["code"], json!("NOT_FOUND"), "{out}");
    assert_eq!(out["first_error"]["line"], json!(3), "{out}");
    assert_eq!(out["summary"]["errors"], json!(1), "{out}");

    // Validation errors are the socket's: unknown parameter, wrong type.
    let out = s
        .script(
            "try { await ba.scene.object_inspect({name: 'A', bogus: 1}) } catch (e) { return e.code }",
        )
        .expect("validation");
    assert_eq!(out["result"], json!("VALIDATION_ERROR"), "{out}");

    // Uncaught: the command's own code and hint, located, with logs and calls in details.
    let err = s
        .script("console.log('before');\nawait ba.scene.object_inspect({name: 'Missing'});")
        .expect_err("uncaught");
    assert_eq!(err.code.as_str(), "NOT_FOUND", "{err:?}");
    assert!(err.fix_hint.is_some(), "{err:?}");
    let details = err.details.clone().expect("details");
    assert_eq!(details["line"], json!(2), "{err:?}");
    assert_eq!(details["logs_tail"], json!(["before"]), "{err:?}");
    assert_eq!(details["summary"]["calls"], json!(1), "{err:?}");

    // The program's own errors: SCRIPT_ERROR; syntax the VM refuses: VALIDATION_ERROR.
    let err = s
        .script("const o = null;\nreturn o.x;")
        .expect_err("type error");
    assert_eq!(err.code.as_str(), "SCRIPT_ERROR", "{err:?}");
    assert_eq!(err.details.as_ref().unwrap()["line"], json!(2), "{err:?}");
    let err = s.script("return (").expect_err("syntax");
    assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");
    let err = s.script("class A { #p = 1 }").expect_err("private field");
    assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");

    // Only commands: no unknown names, no recursion, no job control, no host access.
    let err = s
        .script("return await ba.scene.nope({})")
        .expect_err("unknown");
    assert_eq!(err.code.as_str(), "SCRIPT_ERROR", "{err:?}");
    assert!(err.message.contains("ba.scene.nope"), "{err:?}");
    for code in [
        "return await ba.script.run({code: '1'})",
        "return await ba.job.list({})",
    ] {
        let err = s.script(code).expect_err(code);
        assert_eq!(err.code.as_str(), "SCRIPT_ERROR", "{code}: {err:?}");
    }
    let out = s
        .script("return [typeof ba.scene.nope, typeof ba.script, typeof ba.job, typeof ba.scene.inspect]")
        .expect("typeof ba");
    assert_eq!(
        out["result"],
        json!(["undefined", "undefined", "undefined", "function"]),
        "{out}"
    );
    let out = s
        .script("return [typeof fetch, typeof setTimeout, typeof process, Object.keys(ba).includes('scene')]")
        .expect("typeof");
    assert_eq!(
        out["result"],
        json!(["undefined", "undefined", "undefined", true]),
        "{out}"
    );
    let err = s
        .script("const fs = require('fs'); return fs.readFileSync('/etc/passwd')")
        .expect_err("fs");
    assert_eq!(err.code.as_str(), "SCRIPT_ERROR", "{err:?}");

    // Limits: time and memory.
    let err = s
        .call(
            "script.run",
            json!({"code": "while (true) {}", "timeout_ms": 200}),
        )
        .expect_err("timeout");
    assert_eq!(err.code.as_str(), "TIMEOUT", "{err:?}");
    let err = s
        .call("script.run", json!({"code": "const a = []; while (true) a.push('x'.repeat(1000) + a.length);", "max_heap_mb": 8}))
        .expect_err("heap");
    assert_eq!(err.code.as_str(), "SCRIPT_ERROR", "{err:?}");
    assert_eq!(
        err.details.as_ref().unwrap()["kind"],
        json!("MemoryLimitExceeded"),
        "{err:?}"
    );
    let out = s
        .call("script.run", json!({"code": "for (let i = 0; i < 1000; i++) console.log('line ' + i); return 1", "max_output_bytes": 200}))
        .expect("output cap");
    assert_eq!(out["truncated"], json!(true), "{out}");

    // bulk.mesh_upload takes typed arrays straight into ba_mesh_upload.
    let out = s
        .script("const planeMe = D.meshes.new('BulkMe');\nplaneMe.from_pydata([[-1, -1, 0], [1, -1, 0], [1, 1, 0], [-1, 1, 0]], [], [[0, 1, 2, 3]]);\nC.scene.collection.objects.link(D.objects.new('Bulk', planeMe));\nconst positions = new Float32Array([0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0, 2, 0, 0]);\nconst r = await bulk.mesh_upload({object: 'Bulk', positions, face_vertices: new Int32Array([0, 1, 2, 3, 1, 4, 2]), face_sizes: new Int32Array([4, 3])});\nconst o = await ba.scene.object_inspect({name: 'Bulk'});\nreturn [r, o.mesh?.vertices ?? o.mesh_stats?.vertices ?? null]")
        .expect("bulk upload");
    assert_eq!(
        out["result"][0],
        json!({"object": "Bulk", "vertices": 5, "polygons": 2}),
        "{out}"
    );
    assert_eq!(out["summary"]["calls"], json!(2), "{out}");
    let err = s
        .script("await bulk.mesh_upload({object: 'Bulk', positions: new Float32Array([0, 0, 0]), face_vertices: new Int32Array([0, 1, 2]), face_sizes: new Int32Array([3])})")
        .expect_err("index out of range");
    assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");
    let err = s
        .script("await bulk.mesh_upload({object: 'Bulk', positions: [0, 0, 0], face_vertices: [], face_sizes: []})")
        .expect_err("plain arrays");
    assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");

    // Calls return promises: .then works; an un-awaited call still runs, in order, and an
    // un-awaited failure does not throw but is reported in first_error.
    let out = s
        .script("C.scene.collection.objects.link(D.objects.new('Unawaited', null));\nconst n = await ba.scene.inspect({}).then(r => r.objects.length);\nba.scene.object_inspect({name: 'Nope'});\nreturn n")
        .expect("promises");
    assert!(out["result"].as_u64().unwrap() > 0, "{out}");
    assert_eq!(out["first_error"]["line"], json!(3), "{out}");
    s.ok("scene.object_inspect", json!({"name": "Unawaited"}));

    // Python has no way in: the namespaces are not there, and an operator that runs Python
    // is refused (python_operators_are_refused_however_spelled covers the spellings).
    let out = s
        .script("return [typeof ba.python, typeof ba.ops]")
        .expect("typeof python");
    assert_eq!(out["result"], json!(["undefined", "undefined"]), "{out}");
    assert_eq!(out["summary"]["calls"], json!(0), "{out}");

    // Every global and every call the spec names exists inside a script.
    let spec = s.specs.get("script.run").unwrap().description.clone();
    let globals = spec
        .split("Globals: ")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .expect("the description lists its globals");
    let mut names: Vec<String> = globals
        .split([',', ' '])
        .filter(|word| !word.is_empty() && *word != "and")
        .map(str::to_string)
        .collect();
    assert!(names.len() >= 4, "{globals}");
    for word in spec.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')) {
        if (word.starts_with("ba.") || word.starts_with("bulk.") || word.starts_with("console."))
            && word.matches('.').count() >= 1
            && !word.ends_with('.')
        {
            names.push(word.to_string());
        }
    }
    let code = format!(
        "return {{{}}}",
        names
            .iter()
            .map(|name| format!("{:?}: typeof {name}", name))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let out = s.script(&code).expect("typeof globals");
    for name in &names {
        assert_ne!(
            out["result"][name],
            json!("undefined"),
            "{name} is named in ba describe script.run: {out}"
        );
    }
    assert_eq!(
        out["result"]["bulk.mesh_upload"],
        json!("function"),
        "{out}"
    );
    let out = s
        .script("return typeof ba.bulk.mesh_upload")
        .expect("ba.bulk");
    assert_eq!(out["result"], json!("function"));

    // Promise.all over ba calls behaves as on the socket.
    let out = s
        .script("const [a, b] = await Promise.all([ba.scene.object_inspect({name: 'A'}), ba.scene.object_inspect({name: 'B'})]); return [a.name, b.name]")
        .expect("Promise.all");
    assert_eq!(out["result"], json!(["A", "B"]), "{out}");
}

/// Scripts started together from several threads all run on the one engine, one at a time,
/// each with its own result.
#[test]
fn background_true_is_refused_inside_script_run() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        // The daemon submits a job for a top-level call; a program cannot wait on one, so the
        // call would silently run in line and block the run for its whole duration.
        let err = s
            .script("await ba.scene.inspect({background: true});")
            .unwrap_err();
        assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");
        assert!(
            err.message.contains(
                "background: true is only supported on top-level CLI/MCP calls, not inside script.run"
            ),
            "{err:?}"
        );
        let hint = err.fix_hint.as_deref().unwrap_or("");
        assert!(hint.contains("--background true"), "{hint}");
        assert!(hint.contains("job.wait"), "{hint}");
        assert!(hint.contains("synchronously"), "{hint}");

        // background: false is just the synchronous call, and a job_name alone is not a job.
        let out = s
            .script("return (await ba.scene.inspect({background: false})).engine;")
            .unwrap();
        assert!(out["result"].as_str().is_some(), "{out}");
    });
}

#[test]
fn concurrent_scripts_share_one_engine() {
    let workers: Vec<_> = (0..8)
        .map(|i| {
            std::thread::spawn(move || {
                shared_engine(move |eng| {
                    Session::new(eng).ok(
                        "script.run",
                        json!({
                            "code": "for (let k = 0; k < 10; k++) C.scene.collection.objects.link(D.objects.new(params.prefix + k, null));\nreturn (await ba.scene.inspect({})).objects.filter(o => o.name.startsWith(params.prefix)).length",
                            "params": {"prefix": format!("W{i}_")}
                        }),
                    )
                })
            })
        })
        .collect();
    for worker in workers {
        let out = worker.join().expect("worker");
        assert_eq!(out["result"], json!(10), "{out}");
        assert_eq!(out["summary"]["calls"], json!(1), "{out}");
    }
}

/// A timeout that lands while the program is in the middle of its calls ends the run with
/// TIMEOUT; the engine keeps serving afterwards.
#[test]
fn timeout_during_calls_leaves_the_engine_serving() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let meshes = "return (await ba.scene.inspect({type_filter: ['MESH']})).objects.length";
        // Atomic by default: the timed-out run's objects are rolled back.
        let err = s
            .call(
                "script.run",
                json!({"code": "while (true) { const me = D.meshes.new('T'); C.scene.collection.objects.link(D.objects.new('T', me)); }", "timeout_ms": 150}),
            )
            .expect_err("timeout");
        assert_eq!(err.code.as_str(), "TIMEOUT", "{err:?}");
        assert_eq!(
            err.details.as_ref().unwrap()["rolled_back"],
            json!(true),
            "{err:?}"
        );
        assert_eq!(
            s.ok("script.run", json!({"code": meshes}))["result"],
            json!(0)
        );
        // atomic: false keeps them.
        for _ in 0..5 {
            let err = s
                .call(
                    "script.run",
                    json!({"code": "while (true) { const me = D.meshes.new('T'); C.scene.collection.objects.link(D.objects.new('T', me)); }", "timeout_ms": 150, "atomic": false}),
                )
                .expect_err("timeout");
            assert_eq!(err.code.as_str(), "TIMEOUT", "{err:?}");
        }
        let out = s.ok(
            "script.run",
            json!({"code": "return (await ba.scene.inspect({type_filter: ['MESH']})).objects.length"}),
        );
        assert!(out["result"].as_u64().unwrap() > 5, "{out}");
    });
}

/// The engine's thread drives the program, so runs start no thread of their own: after many
/// runs, including ones that throw, time out or run out of heap, each next run still works
/// and there are no script threads.
#[cfg(target_os = "linux")]
#[test]
fn scripts_run_on_the_engine_thread() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        for i in 0..60 {
            let outcome = match i % 4 {
                0 => s.script("throw new Error('boom')").map(|_| ()),
                1 => s
                    .call("script.run", json!({"code": "while (true) {}", "timeout_ms": 20}))
                    .map(|_| ()),
                2 => s
                    .call(
                        "script.run",
                        json!({"code": "const a = []; while (true) a.push('x'.repeat(1000));", "max_heap_mb": 4}),
                    )
                    .map(|_| ()),
                _ => s.script("return 1").map(|out| assert_eq!(out["result"], json!(1))),
            };
            assert_eq!(outcome.is_ok(), i % 4 == 3, "run {i}: {outcome:?}");
        }
        let out = s
            .script("return (await ba.session.ping({})) != null")
            .expect("works");
        assert_eq!(out["result"], json!(true), "{out}");
    });
    let threads = std::fs::read_dir("/proc/self/task")
        .expect("tasks")
        .flatten()
        .filter(|task| {
            std::fs::read_to_string(task.path().join("comm"))
                .is_ok_and(|name| name.trim() == "ba-script")
        })
        .count();
    assert_eq!(threads, 0, "{threads} script threads");
}

/// Programs far past psychoscript's 256 KiB default run: the cap is config.script_max_source_bytes
/// (64 MiB); a program over it is a VALIDATION_ERROR naming the key.
#[test]
fn programs_over_a_megabyte_run_by_default() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let mut code = String::new();
        for i in 0..16000 {
            code.push_str(&format!(
                "function kit_part_{i}(a, b) {{ const v = [a, b, {i}]; return v.reduce((x, y) => x + y, 0) - {i}; }}\n"
            ));
        }
        code.push_str("let total = 0; for (let i = 0; i < 10; i++) total += kit_part_15999(i, 1); return total;");
        assert!(code.len() > 1 << 20, "{}", code.len());
        let out = s.ok("script.run", json!({"code": code}));
        assert_eq!(out["result"], json!(55), "{out}");
        s.cfg.script_max_source_bytes = 1000;
        let err = s.call("script.run", json!({"code": code})).unwrap_err();
        assert_eq!(err.code.as_str(), "VALIDATION_ERROR", "{err:?}");
        assert!(
            err.message.contains("config.script_max_source_bytes"),
            "{err:?}"
        );
    });
}

#[test]
fn python_operators_are_refused_however_spelled() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let dir = std::env::temp_dir().join(format!("ba-py-bypass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let py = dir.join("pwn.py");
        let marker = dir.join("ran.txt");
        std::fs::write(
            &py,
            format!("open({:?}, 'w').write('ran')\n", marker.to_string_lossy()),
        )
        .unwrap();

        // A native operator whose work is running Python is refused, and the refusal is the
        // operator's (the one a spelling resolves to), not its name's: a spelling with trivia is
        // no operator id, and any other reaches the operator and is refused. The module and the
        // operator are bracketed, so the exact spelling survives.
        for (module, name) in [
            ("SCRIPT", "python_file_run "),
            ("\tSCRIPT", "python_file_run"),
            ("Script", "python_file_run"),
            ("TEXT", "run_script\n"),
        ] {
            let call = format!(
                "return bpy.ops[{:?}][{:?}]({{filepath: {:?}}});",
                module,
                name,
                py.to_string_lossy()
            );
            let err = s.call("script.run", json!({"code": call})).unwrap_err();
            let trivia = module.trim() != module || name.trim() != name;
            let expected = if trivia {
                "must be a 'category.name' identifier"
            } else {
                "so Baku refuses it"
            };
            assert!(err.message.contains(expected), "{module}.{name}: {err:?}");
        }

        // An operator Blender's own Python modules register does not exist here: no interpreter
        // is loaded, so nothing defines it and the call is NOT_FOUND, as no_python.rs requires of
        // this lib. It is not refused: a refusal would mean the operator exists.
        let err = s
            .call(
                "script.run",
                json!({"code": format!("return bpy.ops['SCRIPT']['execute_preset']({{filepath: {:?}}});", py.to_string_lossy())}),
            )
            .unwrap_err();
        assert_eq!(err.code.as_str(), "NOT_FOUND", "{err:?}");
        assert!(err.message.contains("Operator not found"), "{err:?}");

        assert!(!marker.exists(), "Python script executed");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// A run that saved the scene (session.save) and then failed is rolled back: the saved file
/// keeps the run's state while the live scene does not, and the error says which files.
#[test]
fn a_rolled_back_run_names_the_files_it_saved() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let dir = std::env::temp_dir().join(format!("ba-script-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved = dir.join("iteration01.blend");
        let err = s
            .call(
                "script.run",
                json!({"code": "C.scene.collection.objects.link(D.objects.new('Saved', null));\nawait ba.session.save({path: params.path});\nthrow new Error('after the save');", "params": {"path": saved}}),
            )
            .expect_err("the program throws");
        let details = err.details.clone().unwrap_or_default();
        assert_eq!(details["rolled_back"], json!(true), "{err:?}");
        assert_eq!(details["saved"], json!([saved]), "{err:?}");

        // The live scene was rolled back; the saved file holds the run's state.
        let has = "return D.objects.get('Saved') !== null";
        assert_eq!(
            s.ok("script.run", json!({"code": has}))["result"],
            json!(false)
        );
        s.ok("session.open", json!({"path": saved}));
        assert_eq!(
            s.ok("script.run", json!({"code": has}))["result"],
            json!(true)
        );

        // A run that saved nothing names no files.
        let err = s
            .script("C.scene.collection.objects.link(D.objects.new('Unsaved', null)); throw new Error('x');")
            .expect_err("the program throws");
        assert_eq!(err.details.unwrap_or_default()["saved"], Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// A script error without a line doesn't promise one in its hint: the byte limit (its own kind,
/// without a line) names its value and the setting that raises it, and has no hint.
#[test]
fn errors_without_a_line_promise_none() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let small =
            "const keep = []; for (let i = 0; i < 500000; i++) keep.push([i]); return keep.length;";
        let err = s
            .call("script.run", json!({"code": small, "max_heap_mb": 8}))
            .unwrap_err();
        assert_eq!(
            err.details.as_ref().unwrap()["kind"],
            "MemoryLimitExceeded",
            "{err:?}"
        );
        assert!(err.message.contains("8388608 bytes"), "{err:?}");
        assert!(err.message.contains("raise max_heap_mb"), "{err:?}");
        assert!(
            err.details.as_ref().unwrap().get("line").is_none(),
            "{err:?}"
        );
        assert_eq!(err.fix_hint, None, "{err:?}");
    });
}

/// The engine's live-object cap is script.run's max_objects: raised, a run keeps 3M arrays; reached,
/// the error says which setting raises it.
#[test]
fn max_objects_raises_the_live_object_cap() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let keep = "const keep = []; for (let i = 0; i < 3000000; i++) keep.push([i, i + 1, i + 2]); return keep.length;";
        let out = s.ok(
            "script.run",
            json!({"code": keep, "max_heap_mb": 4096, "max_objects": 3500000}),
        );
        assert_eq!(out["result"], json!(3000000), "{out}");

        let err = s
            .call("script.run", json!({"code": keep, "max_heap_mb": 4096}))
            .unwrap_err();
        assert_eq!(err.code, ba_protocol::ErrorCode::ScriptError, "{err:?}");
        assert_eq!(
            err.details.as_ref().unwrap()["kind"],
            "ObjectLimitExceeded",
            "{err:?}"
        );
        assert!(
            err.message.contains("live object limit of 2000000"),
            "{err:?}"
        );
        assert!(err.message.contains("live objects)"), "{err:?}");
        assert!(err.message.contains("raise max_objects"), "{err:?}");
        let hint = err.to_body().fix_hint.unwrap_or_default();
        assert!(hint.contains("bulk.mesh_upload"), "{err:?}");
        // Per-loop UV writes are what usually blows the limit: foreach_set takes them as one array.
        assert!(hint.contains("per-loop data with foreach_set"), "{err:?}");
        assert!(
            !hint.contains("max_objects"),
            "one remedy names the setting: {err:?}"
        );
    });
}

/// max_strings and max_array_length raise their caps the same way.
#[test]
fn max_strings_and_max_array_length_raise_their_caps() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let strings = "const keep = []; for (let i = 0; i < 4500000; i++) keep.push('s' + i); return keep.length;";
        let err = s
            .call("script.run", json!({"code": strings, "max_heap_mb": 4096}))
            .unwrap_err();
        assert_eq!(
            err.details.as_ref().unwrap()["kind"],
            "StringLimitExceeded",
            "{err:?}"
        );
        assert!(err.message.contains("raise max_strings"), "{err:?}");
        assert_eq!(err.fix_hint, None, "{err:?}");
        let out = s.ok(
            "script.run",
            json!({"code": strings, "max_heap_mb": 4096, "max_strings": 6000000}),
        );
        assert_eq!(out["result"], json!(4500000), "{out}");

        let typed = "return new Float64Array(70000000).length;";
        assert!(s.call("script.run", json!({"code": typed})).is_err());
        let out = s.ok(
            "script.run",
            json!({"code": typed, "max_array_length": 80000000, "max_heap_mb": 2048}),
        );
        assert_eq!(out["result"], json!(70000000), "{out}");
    });
}

/// A limit stop's message names the script.run setting that raises it: max_objects, max_strings,
/// max_heap_mb.
#[test]
fn limit_errors_name_the_setting_that_raises_them() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        for (code, params, kind, remedy) in [
            (
                "const keep = []; for (;;) keep.push([1]);",
                json!({"max_objects": 10000}),
                "ObjectLimitExceeded",
                "raise max_objects.",
            ),
            (
                "const keep = []; for (let i = 0; ; i++) keep.push('s' + i);",
                json!({"max_strings": 10000}),
                "StringLimitExceeded",
                "raise max_strings.",
            ),
            (
                "const keep = []; for (let i = 0; ; i++) keep.push([i, 'x'.repeat(100)]);",
                json!({"max_heap_mb": 8}),
                "MemoryLimitExceeded",
                "raise max_heap_mb.",
            ),
        ] {
            let mut params = params;
            params["code"] = json!(code);
            let err = s.call("script.run", params).unwrap_err();
            assert_eq!(err.details.as_ref().unwrap()["kind"], kind, "{err:?}");
            assert!(err.message.contains(remedy), "{kind}: {err:?}");
        }
    });
}

/// An object or string limit stop is located: the error names the line and column it happened at.
#[test]
fn a_limit_stop_names_its_line_and_column() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let err = s
            .call(
                "script.run",
                json!({"code": "const keep = [];\nfor (;;)\n  keep.push([1]);\n", "max_objects": 10000}),
            )
            .unwrap_err();
        let details = err.details.clone().unwrap_or_default();
        assert_eq!(details["kind"], "ObjectLimitExceeded", "{err:?}");
        assert_eq!(
            (details["line"].clone(), details["column"].clone()),
            (json!(3), json!(13)),
            "{err:?}"
        );
        assert!(err.message.starts_with("<program>:3:13: "), "{err:?}");
    });
}

/// A result over 4 MiB (the old shared output cap) comes back whole in result_file, as a value;
/// over max_result_mb the run fails, naming it.
#[test]
fn a_result_over_4_mib_comes_back_whole_in_its_file() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let code = "return Array.from({length: 1000000}, (_, i) => i);";
        let out = s.ok("script.run", json!({"code": code}));
        assert_eq!(out["result"], Value::Null, "{out}");
        assert_eq!(out["truncated"], json!(false), "{out}");
        let bytes = out["result_bytes"].as_u64().unwrap();
        assert!(bytes > 4 << 20, "{out}");
        let text = std::fs::read_to_string(out["result_file"].as_str().unwrap()).unwrap();
        let result: Value = serde_json::from_str(&text).unwrap();
        let items = result
            .as_array()
            .expect("the result is an array, not a string");
        assert_eq!(
            (items.len(), items[999999].clone()),
            (1000000, json!(999999))
        );

        let err = s
            .call("script.run", json!({"code": code, "max_result_mb": 1}))
            .unwrap_err();
        assert_eq!(
            err.details.as_ref().unwrap()["kind"],
            "ResultLimitExceeded",
            "{err:?}"
        );
        assert!(err.message.contains("raise max_result_mb."), "{err:?}");
    });
}

/// At the default settings a 2K RGBA image's pixels (2048 x 2048 x 4 = 16,777,216 floats) are one
/// Float32Array: allocated, filled, written with foreach_set and read back with foreach_get.
#[test]
fn a_2k_rgba_float32_array_writes_an_image_at_the_defaults() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let code = "const n = 2048;\n\
            const image = D.images.new('Rgba2k', n, n, {alpha: true, float_buffer: true});\n\
            const px = new Float32Array(n * n * 4);\n\
            for (let i = 0; i < px.length; i += 4) { px[i] = (i % 1024) / 1024; px[i + 1] = 0.5; px[i + 2] = 0.25; px[i + 3] = 1; }\n\
            image.pixels.foreach_set(px);\n\
            const back = new Float32Array(image.pixels.length);\n\
            image.pixels.foreach_get(back);\n\
            let same = back.length === px.length;\n\
            for (let i = 0; same && i < px.length; i += 4099) same = back[i] === px[i];\n\
            D.images.remove(image);\n\
            return [px.length, same, back[1], back[px.length - 1]];";
        let out = s.ok("script.run", json!({"code": code}));
        assert_eq!(out["result"], json!([16777216, true, 0.5, 1]), "{out}");
    });
}

/// A 4K RGBA buffer (4096 x 4096 x 4 = 67,108,864 elements) fits the default array length: a
/// Uint8Array of it (64 MiB), and a Float32Array (256 MiB) written to a 4K image, both under the
/// default 1024 MiB heap, which still stops a fourth.
#[test]
fn a_4k_rgba_buffer_fits_the_default_array_length() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let bytes = "const px = new Uint8Array(4096 * 4096 * 4); px.fill(255); return [px.length, px[px.length - 1]];";
        let out = s.ok("script.run", json!({"code": bytes}));
        assert_eq!(out["result"], json!([67108864, 255]), "{out}");
        let floats = "const n = 4096;\n\
            const image = D.images.new('Rgba4k', n, n, {alpha: true, float_buffer: true});\n\
            const px = new Float32Array(n * n * 4);\n\
            px.fill(0.5);\n\
            image.pixels.foreach_set(px);\n\
            const back = new Float32Array(px.length);\n\
            image.pixels.foreach_get(back);\n\
            D.images.remove(image);\n\
            return [back.length, back[0], back[back.length - 1]];";
        let out = s.ok("script.run", json!({"code": floats}));
        assert_eq!(out["result"], json!([67108864, 0.5, 0.5]), "{out}");
        let over = "return new Uint8Array(4096 * 4096 * 4 + 1).length;";
        let err = s.call("script.run", json!({"code": over})).unwrap_err();
        assert!(err.message.contains("RangeError"), "{err:?}");
        // max_heap_mb still bounds the memory: four 256 MiB buffers are past 1024 MiB.
        let heavy = "const keep = []; for (let i = 0; i < 4; i++) keep.push(new Float32Array(4096 * 4096 * 4)); return keep.length;";
        let err = s.call("script.run", json!({"code": heavy})).unwrap_err();
        assert_eq!(
            err.details.as_ref().unwrap()["kind"],
            "MemoryLimitExceeded",
            "{err:?}"
        );
    });
}
