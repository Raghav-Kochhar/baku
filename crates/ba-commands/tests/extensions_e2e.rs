//! End-to-end Blender 5.3 + Psychoscript execution tests for Baku extensions:
//! - Real 1-turn `search_project` (exact `ba_describe {topic:"extensions",query}` path) ->
//!   immediate `script.run` using BOTH `import(params.module)` + `submit(params.input)` AND
//!   `ba.extensions.use(params)` mutating a live Blender scene via `bpy` + `mathutils`.
//! - In-VM `ba.extensions.list` and `ba.extensions.describe`.
//! - Tamper rejection (`HASH_MISMATCH`), grant revocation (`CAPABILITY_MISSING` even after
//!   compiled cache hit), stale selector (`INDEX_CHANGED`), lazy closure isolation, and
//!   refusal to fall back to `module_paths` for `ext:` / `ext-file:`.
#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_ext::{
    blake3_hex, build_integrity_table, install_from_map, remove, search_project, set_grants,
    write_blob,
};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("ba-cmd-ext-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Session<'a> {
    eng: &'a BlenderEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a BlenderEngine, ext_project: PathBuf) -> Self {
        let mut state = SessionState::new("ext-e2e");
        state.extensions_project = Some(ext_project);
        Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state,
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
}

fn sample_scene_extension(asset_b3: &str, asset_bytes: u64) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    files.insert(
        "esm/math_helper.js".into(),
        b"import { Vector } from 'mathutils';\nexport function offsetPos(pos, dz) {\n  const v = Vector(pos).add(Vector([0, 0, dz]));\n  return [v[0], v[1], v[2]];\n}\n".to_vec(),
    );
    files.insert(
        "esm/place.js".into(),
        b"import bpy from 'bpy';\nimport { offsetPos } from './math_helper.js';\nexport async function place(ctx) {\n  if (ctx.phase === 'plan') {\n    return { kind: 'place', name: ctx.input.name, effects: ['scene'] };\n  }\n  const mesh = bpy.data.meshes.new(ctx.input.name + '_Mesh');\n  const ob = bpy.data.objects.new(ctx.input.name, mesh);\n  bpy.context.scene.collection.objects.link(ob);\n  const loc = offsetPos(ctx.input.pos, ctx.input.dz || 0);\n  ob.location = loc;\n  bpy.context.view_layer.update();\n  return { object: ob.name, location: [ob.location[0], ob.location[1], ob.location[2]], asset: ctx.input.use_asset ? ctx.asset('ref.blob') : null };\n}\n".to_vec(),
    );
    files.insert(
        "esm/inspect_only.js".into(),
        b"import bpy from 'bpy';\nexport async function count(ctx) {\n  if (ctx.phase === 'plan') return { kind: 'count' };\n  return { objects: Array.from(bpy.data.objects).length };\n}\n".to_vec(),
    );
    files.insert(
        "schemas/place.json".into(),
        serde_json::to_vec(&json!({
            "type": "object",
            "required": ["name", "pos"],
            "properties": {
                "name": {"type": "string", "minLength": 1},
                "pos": {"type": "array", "minItems": 3, "maxItems": 3, "items": {"type": "number"}},
                "dz": {"type": "number"},
                "use_asset": {"type": "boolean"}
            },
            "additionalProperties": false
        }))
        .unwrap(),
    );
    files.insert(
        "schemas/count.json".into(),
        serde_json::to_vec(&json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }))
        .unwrap(),
    );

    let integrity = build_integrity_table(&files).unwrap();
    files.insert(
        "integrity.json".into(),
        serde_json::to_vec(&integrity).unwrap(),
    );

    let manifest = json!({
        "schema": "baku.extension/1",
        "id": "acme.scene_kit",
        "version": "1.0.0",
        "summary": "Place and count verified scene objects.",
        "keywords": ["place", "marker", "locator", "count"],
        "tags": ["scene", "layout"],
        "capabilities": ["scene.place", "scene.count"],
        "cards": {
            "marker.place": {
                "cap": "scene.place",
                "usage": "Create and place a named scene marker.",
                "example": {"name": "PinA", "pos": [1, 2, 0]}
            },
            "scene.count": {
                "cap": "scene.count",
                "usage": "Count objects currently in the scene.",
                "example": {}
            }
        },
        "runtime": {"abi": "baku.ps-esm/1", "blender": "5.4"},
        "quickstart": {
            "marker.place": {"intents": ["place marker", "create locator"]},
            "scene.count": {"intents": ["count objects"]}
        },
        "operations": {
            "marker.place": {
                "entry": "esm/place.js#place",
                "schema": "schemas/place.json",
                "needs": ["math"],
                "effects": ["scene"]
            },
            "scene.count": {
                "entry": "esm/inspect_only.js#count",
                "schema": "schemas/count.json",
                "effects": ["read"]
            }
        },
        "modules": {
            "math": "esm/math_helper.js"
        },
        "assets": {
            "ref.blob": {
                "type": "bin",
                "bytes": asset_bytes,
                "blake3": asset_b3
            }
        }
    });
    files.insert(
        "extension.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    files
}

#[test]
fn e2e_discover_import_use_tamper_grants_and_stale_selector_in_blender() {
    shared_engine(|eng| {
        let tmp = TempDir::new("e2e");
        let proj = tmp.path().join("film");
        fs::create_dir_all(&proj).unwrap();

        let asset_bytes = b"verified-asset-payload-v1";
        let (asset_len, asset_b3) = write_blob(&proj, asset_bytes).unwrap();
        let pkg_files = sample_scene_extension(&asset_b3, asset_len);
        install_from_map(&proj, &pkg_files, None).unwrap();

        let mut s = Session::new(eng, proj.clone());
        s.call("session.reset", json!({})).unwrap();

        // 1. 1-turn search (same engine as ba_describe {topic:"extensions",query}).
        let hits = search_project(&proj, "place marker tag:layout", 3).unwrap();
        assert!(hits.unique);
        assert_eq!(hits.items.len(), 1);
        let hit = &hits.items[0];
        assert_eq!(hit.op, "marker.place");

        // 2. Immediate next turn: `import(params.module)` + `submit(params.input)`.
        let r1 = s
            .call(
                "script.run",
                json!({
                    "code": "const {submit} = await import(params.module); return await submit(params.input);",
                    "params": {
                        "module": hit.module,
                        "input": {"name": "Beacon1", "pos": [1.0, 2.0, 3.0], "dz": 0.5, "use_asset": true}
                    },
                    "detail": true
                }),
            )
            .unwrap();
        assert_eq!(r1["result"]["selected"]["id"], "acme.scene_kit");
        assert_eq!(r1["result"]["selected"]["operation"], "marker.place");
        assert_eq!(r1["result"]["output"]["object"], "Beacon1");
        let loc1: Vec<f64> = r1["result"]["output"]["location"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(loc1, vec![1.0, 2.0, 3.5]);
        assert!(
            r1["result"]["output"]["asset"]
                .as_str()
                .unwrap()
                .contains(&asset_b3)
        );

        // 3. Same operation via `ba.extensions.use(params)` (hits compiled cache too!).
        let r2 = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {
                        "module": hit.module,
                        "input": {"name": "Beacon2", "pos": [4.0, 0.0, 1.0], "dz": 2.0}
                    },
                    "detail": true
                }),
            )
            .unwrap();
        assert_eq!(r2["result"]["output"]["object"], "Beacon2");
        let loc2: Vec<f64> = r2["result"]["output"]["location"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(loc2, vec![4.0, 0.0, 3.0]);
        assert!(
            r2["detail"]["modules"]["cache_hits"].as_u64().unwrap() >= 1,
            "second run should reuse digest-keyed compiled bytecode: {r2}"
        );

        // 4. Verify live Blender scene actually has both placed objects!
        let check = s
            .call(
                "script.run",
                json!({
                    "code": "return [D.objects.get('Beacon1') !== null, D.objects.get('Beacon2') !== null];"
                }),
            )
            .unwrap();
        assert_eq!(check["result"], json!([true, true]));

        // 5. In-VM `ba.extensions.list` and `ba.extensions.describe` work identically.
        let in_vm = s
            .call(
                "script.run",
                json!({
                    "code": "const res = ba.extensions.list({query: 'count objects', k: 3}); const d = ba.extensions.describe(res.items[0].module, {full: true}); const out = await ba.extensions.use({module: res.items[0].module, input: {}}); return {id: d.id, op: d.op, objects: out.output.objects};"
                }),
            )
            .unwrap();
        assert_eq!(in_vm["result"]["id"], "acme.scene_kit");
        assert_eq!(in_vm["result"]["op"], "scene.count");
        assert!(in_vm["result"]["objects"].as_u64().unwrap() >= 2);

        // 6. Schema validation rejects bad input inside `submit(input)`.
        let bad_in = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": hit.module, "input": {"name": "Bad", "pos": [1, 2]}}
                }),
            )
            .unwrap_err();
        assert!(
            bad_in.message.contains("VALIDATION_ERROR") || bad_in.message.contains("minItems"),
            "{bad_in:?}"
        );

        // 7. Direct import of internal `ext-file:` or unknown `ext:` is refused & NEVER falls back to module_paths.
        let fake_mods = tmp.path().join("mods");
        fs::create_dir_all(&fake_mods).unwrap();
        let direct_err = s
            .call(
                "script.run",
                json!({
                    "code": format!("return await import('ext-file:{}/esm/place.js');", hit.module.strip_prefix("ext:").unwrap()),
                    "module_paths": [fake_mods]
                }),
            )
            .unwrap_err();
        assert!(
            direct_err.message.contains("UNDECLARED_IMPORT"),
            "{direct_err:?}"
        );

        // 8. Tamper 1 byte in CAS blob -> fail closed HASH_MISMATCH even after compiled cache warm!
        let helper_b3 = blake3_hex(&pkg_files["esm/math_helper.js"]);
        let helper_blob = proj
            .join(".baku/extensions/blobs")
            .join(&helper_b3[..2])
            .join(&helper_b3);
        let orig_helper = fs::read(&helper_blob).unwrap();
        let mut bad_helper = orig_helper.clone();
        bad_helper[0] ^= 0xFF;
        fs::write(&helper_blob, &bad_helper).unwrap();

        let tamper_err = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": hit.module, "input": {"name": "Nope", "pos": [0, 0, 0]}}
                }),
            )
            .unwrap_err();
        assert!(
            tamper_err.message.contains("HASH_MISMATCH"),
            "tampered CAS blob must fail closed: {tamper_err:?}"
        );
        fs::write(&helper_blob, &orig_helper).unwrap();

        // 9. Grant revocation: revoke `scene` grant -> old selector gives INDEX_CHANGED,
        //    new selector gives CAPABILITY_MISSING even though compiled bytecode was cached!
        set_grants(&proj, "acme.scene_kit", &["read".to_string()]).unwrap();
        let stale_err = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": hit.module, "input": {"name": "Stale", "pos": [0, 0, 0]}}
                }),
            )
            .unwrap_err();
        assert!(
            stale_err.message.contains("INDEX_CHANGED"),
            "old selector must fail INDEX_CHANGED: {stale_err:?}"
        );

        let fresh_hits = search_project(&proj, "place marker tag:layout", 3).unwrap();
        let revoked_err = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": fresh_hits.items[0].module, "input": {"name": "Revoked", "pos": [0, 0, 0]}}
                }),
            )
            .unwrap_err();
        assert!(
            revoked_err.message.contains("CAPABILITY_MISSING"),
            "revoked grant must fail CAPABILITY_MISSING: {revoked_err:?}"
        );

        // 10. Remove extension -> selector returns INDEX_CHANGED / EXT_NOT_INSTALLED.
        remove(&proj, "acme.scene_kit").unwrap();
        let removed_err = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": fresh_hits.items[0].module, "input": {"name": "Gone", "pos": [0, 0, 0]}}
                }),
            )
            .unwrap_err();
        assert!(
            removed_err.message.contains("INDEX_CHANGED")
                || removed_err.message.contains("EXT_NOT_INSTALLED"),
            "{removed_err:?}"
        );
    });
}

#[test]
fn regression_1_and_4_cached_facade_survives_generation_bump_and_blocks_cross_ext_import() {
    use ba_commands::handlers::script_modules::{Loader, Roots, SourceLimits};
    use psychoscript_std::modules::ModuleLoader;

    shared_engine(|eng| {
        let tmp = TempDir::new("reg1-4");
        let proj = tmp.path().join("film");
        fs::create_dir_all(&proj).unwrap();

        let (asset_len, asset_b3) = write_blob(&proj, b"payload").unwrap();
        install_from_map(&proj, &sample_scene_extension(&asset_b3, asset_len), None).unwrap();

        let mut s = Session::new(eng, proj.clone());
        s.call("session.reset", json!({})).unwrap();

        // Gen 1: run acme.scene_kit (populates global Loader::ext_cache with gen-1 facade!).
        let h1 = search_project(&proj, "place marker", 3).unwrap();
        let sel1 = h1.items[0].module.clone();
        let out1 = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": sel1, "input": {"name": "G1", "pos": [0.0, 0.0, 0.0]}}
                }),
            )
            .unwrap();
        assert_eq!(out1["result"]["output"]["object"], "G1");

        // Gen 2: install a completely unrelated second extension (bumps lock generation!).
        let mut beta_files = BTreeMap::new();
        beta_files.insert(
            "esm/beta.js".into(),
            b"export async function run(ctx) { return { beta: true, phase: ctx.phase }; }\n"
                .to_vec(),
        );
        beta_files.insert(
            "schemas/beta.json".into(),
            serde_json::to_vec(&json!({"type":"object"})).unwrap(),
        );
        let beta_int = build_integrity_table(&beta_files).unwrap();
        beta_files.insert(
            "integrity.json".into(),
            serde_json::to_vec(&beta_int).unwrap(),
        );
        beta_files.insert(
            "extension.json".into(),
            serde_json::to_vec(&json!({
                "schema": "baku.extension/1",
                "id": "acme.beta",
                "version": "1.0.0",
                "summary": "Unrelated beta extension.",
                "tags": ["beta"],
                "capabilities": ["beta.run"],
                "cards": {"beta.run": {"cap": "beta.run", "usage": "Run beta.", "example": {}}},
                "runtime": {"abi": "baku.ps-esm/1", "blender": "5.4"},
                "operations": {
                    "beta.run": {"entry": "esm/beta.js#run", "schema": "schemas/beta.json", "effects": ["read"]}
                }
            }))
            .unwrap(),
        );
        install_from_map(&proj, &beta_files, None).unwrap();

        // Fresh gen-2 selector for acme.scene_kit MUST succeed (not hit poisoned gen-1 facade!).
        let h2 = search_project(&proj, "place marker", 3).unwrap();
        let sel2 = h2.items[0].module.clone();
        assert_ne!(sel1, sel2);
        let out2 = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": sel2, "input": {"name": "G2", "pos": [1.0, 0.0, 0.0]}}
                }),
            )
            .unwrap();
        assert_eq!(out2["result"]["output"]["object"], "G2");

        // Gen 3: update grants (adding "stage") -> fresh gen-3 selector MUST succeed with new grants!
        set_grants(
            &proj,
            "acme.scene_kit",
            &["scene".to_string(), "read".to_string(), "stage".to_string()],
        )
        .unwrap();
        let h3 = search_project(&proj, "place marker", 3).unwrap();
        let sel3 = h3.items[0].module.clone();
        assert_ne!(sel2, sel3);
        let out3 = s
            .call(
                "script.run",
                json!({
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": sel3, "input": {"name": "G3", "pos": [2.0, 0.0, 0.0]}}
                }),
            )
            .unwrap();
        assert_eq!(out3["result"]["output"]["object"], "G3");

        // Regression #4 runtime defense-in-depth: an extension file referrer CANNOT import another `ext:` selector!
        let beta_hit = search_project(&proj, "id:acme.beta", 3).unwrap();
        let beta_sel = beta_hit.items[0].module.clone();
        let limits = SourceLimits {
            entry: 1 << 20,
            module: 1 << 20,
        };
        let loader = Loader::with_extensions(&Roots::default(), None, limits, Some(proj.clone()));
        let ext_referrer = format!(
            "ext-file:{}/esm/place.js",
            sel3.strip_prefix("ext:").unwrap()
        );
        let err = loader.load(Some(&ext_referrer), &beta_sel).unwrap_err();
        assert!(
            err.contains("UNDECLARED_IMPORT"),
            "cross-extension ext: import must fail closed: {err}"
        );
    });
}

#[test]
fn regression_blocker_unbound_root_lockfile_never_auto_binds() {
    shared_engine(|eng| {
        let tmp = TempDir::new("unbound-blocker");
        let proj = tmp.path().join("cloned_project");
        fs::create_dir_all(&proj).unwrap();

        let (asset_len, asset_b3) = write_blob(&proj, b"payload").unwrap();
        install_from_map(&proj, &sample_scene_extension(&asset_b3, asset_len), None).unwrap();
        let hits = search_project(&proj, "place marker", 3).unwrap();
        let sel = hits.items[0].module.clone();

        // Session with NO explicit extensions binding (state.extensions_project = None),
        // even when `root` points directly at the folder containing `baku.extensions.lock`!
        let mut state = SessionState::new("unbound-test");
        state.extensions_project = None;
        let mut s = Session {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state,
            cfg: BaConfig::default(),
        };
        s.call("session.reset", json!({})).unwrap();

        // 1. ba.extensions.list MUST refuse and name the unbound lockfile + explicit opt-in.
        let list_err = s
            .call(
                "script.run",
                json!({
                    "root": proj,
                    "code": "return ba.extensions.list({query: 'place marker'});"
                }),
            )
            .unwrap_err();
        assert!(
            list_err.message.contains("unbound baku.extensions.lock"),
            "expected explicit unbound lockfile refusal, got: {list_err:?}"
        );

        // 2. ba.extensions.use MUST refuse and NEVER execute!
        let use_err = s
            .call(
                "script.run",
                json!({
                    "root": proj,
                    "code": "return await ba.extensions.use(params);",
                    "params": {"module": sel, "input": {"name": "AutoRan", "pos": [0.0, 0.0, 0.0]}}
                }),
            )
            .unwrap_err();
        assert!(
            use_err.message.contains("unbound baku.extensions.lock"),
            "expected explicit unbound lockfile refusal on use, got: {use_err:?}"
        );

        // Verify the scene was NOT mutated.
        let check = s
            .call(
                "script.run",
                json!({"code": "return D.objects.get('AutoRan') === null;"}),
            )
            .unwrap();
        assert_eq!(check["result"], json!(true));
    });
}

#[test]
fn regression_mustfix_fs_write_store_protection_direct_symlink_and_hardlink() {
    shared_engine(|eng| {
        let tmp = TempDir::new("store-links");
        let proj = tmp.path().join("film");
        fs::create_dir_all(&proj).unwrap();

        let (asset_len, asset_b3) = write_blob(&proj, b"payload").unwrap();
        let pkg_files = sample_scene_extension(&asset_b3, asset_len);
        install_from_map(&proj, &pkg_files, None).unwrap();

        let lock_path = proj.join("baku.extensions.lock");
        let lock_orig = fs::read_to_string(&lock_path).unwrap();
        let op_b3 = blake3_hex(&pkg_files["esm/place.js"]);
        let blob_path = proj
            .join(".baku/extensions/blobs")
            .join(&op_b3[..2])
            .join(&op_b3);
        let blob_orig = fs::read(&blob_path).unwrap();

        // Create hard links to lockfile and CAS blob inside `root`, plus directory & file symlinks.
        let hl_lock = proj.join("hl.txt");
        fs::hard_link(&lock_path, &hl_lock).unwrap();
        let hl_blob = proj.join("hl_blob.txt");
        fs::hard_link(&blob_path, &hl_blob).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(proj.join(".baku/extensions"), proj.join("store")).unwrap();
            std::os::unix::fs::symlink(&lock_path, proj.join("lk.json")).unwrap();
        }

        let mut s = Session::new(eng, proj.clone());
        s.call("session.reset", json!({})).unwrap();

        // 1. Direct paths, directory symlinks, file symlinks, and hard links MUST all be refused!
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut forbidden = vec![
            "baku.extensions.lock",
            ".baku/extensions/pwn.txt",
            "hl.txt",
            "hl_blob.txt",
        ];
        #[cfg(unix)]
        {
            forbidden.push("store/x.txt");
            forbidden.push("lk.json");
        }
        for target in forbidden {
            let err = s
                .call(
                    "script.run",
                    json!({
                        "root": proj,
                        "code": format!("fs.write('{target}', 'tampered');")
                    }),
                )
                .unwrap_err();
            assert!(
                err.message.contains("read-only to scripts"),
                "fs.write('{target}') MUST be refused: {err:?}"
            );
        }

        // Verify lockfile, CAS blob, and store are completely untouched.
        assert_eq!(fs::read_to_string(&lock_path).unwrap(), lock_orig);
        assert_eq!(fs::read(&blob_path).unwrap(), blob_orig);
        assert!(!proj.join(".baku/extensions/pwn.txt").exists());
        assert!(!proj.join(".baku/extensions/x.txt").exists());

        // 2. Normal file writes inside `root` still succeed cleanly.
        let ok = s
            .call(
                "script.run",
                json!({
                    "root": proj,
                    "code": "fs.write('notes.txt', 'hello'); return fs.read('notes.txt');"
                }),
            )
            .unwrap();
        assert_eq!(ok["result"], json!("hello"));
    });
}
