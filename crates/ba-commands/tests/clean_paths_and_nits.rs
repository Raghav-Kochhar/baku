//! Regression tests for SF1 (separator-neutral `blend_digest` with stock Blender `clean_paths()`)
//! and the three C++ NITs (`ba_shim.cc` POSIX path split, `ba_shim_health.cc` single-stat FIFO
//! check). GPU-free; requires the `script` feature for the JS RNA scene builder.
#![cfg(feature = "script")]

use ba_commands::blend_digest::{diff_id_digests, digest_blend, digest_blend_ids};
use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Session<'a> {
    eng: &'a BlenderEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a BlenderEngine, session: &str) -> Self {
        let mut s = Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(session),
            cfg: BaConfig::default(),
        };
        s.ok("session.reset", json!({}));
        s
    }

    fn call(&mut self, cmd: &str, params: Value) -> Result<Value, ba_protocol::CommandError> {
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

    fn run(&mut self, code: &str) -> Value {
        self.ok("script.run", json!({"code": code, "atomic": false}))
    }
}

/// Write a tiny valid 1x1 RGBA PNG file at `path`.
fn write_tiny_png(path: &Path) {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
    img.save(path).expect("write tiny PNG");
}

/// Write a minimal valid 16-bit mono 8 kHz PCM WAV file at `path`.
fn write_tiny_wav(path: &Path) {
    let samples: [i16; 8] = [0; 8];
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut buf = Vec::with_capacity((44 + data_bytes) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&8000u32.to_le_bytes()); // sample rate
    buf.extend_from_slice(&16000u32.to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, buf).expect("write tiny WAV");
}

/// Locate a real font file bundled with Blender's 5.4 resources (or system fonts) so
/// `D.fonts.load()` produces a non-builtin `VFont` whose `filepath` `clean_paths()` visits.
fn find_font_file() -> PathBuf {
    let mut dirs = Vec::new();
    if let Ok(res) = std::env::var("BLENDER_SYSTEM_RESOURCES") {
        dirs.push(PathBuf::from(res).join("datafiles/fonts"));
    }
    let lib = blender_sys::loaded_lib_path();
    if let Some(parent) = lib.parent() {
        dirs.push(parent.join("5.4/datafiles/fonts"));
        dirs.push(parent.join("../lib/5.4/datafiles/fonts"));
    }
    dirs.push(PathBuf::from("/usr/share/fonts"));

    for dir in dirs {
        if let Some(found) = find_first_font_in(&dir) {
            return found;
        }
    }
    panic!("could not find a font file (.woff2/.ttf/.otf) for VFont test");
}

fn find_first_font_in(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_first_font_in(&path) {
                return Some(found);
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(ext.to_ascii_lowercase().as_str(), "woff2" | "ttf" | "otf")
        {
            return Some(path);
        }
    }
    None
}

/// Locate Blender's real `5.4` resources directory (beside `libbaku` or via env) if present.
#[cfg(unix)]
fn find_blender_53_dir() -> Option<PathBuf> {
    if let Ok(res) = std::env::var("BLENDER_SYSTEM_RESOURCES") {
        let p = PathBuf::from(res);
        if p.is_dir() {
            return Some(p);
        }
    }
    let lib = blender_sys::loaded_lib_path();
    let parent = lib.parent()?;
    [parent.join("5.4"), parent.join("../lib/5.4")]
        .into_iter()
        .find(|cand| cand.is_dir())
}

/// Build the JS snippet that assigns a `\` separator to every path kind visited by Blender's
/// `clean_paths()` (`BKE_bpath_foreach_path_main` + `Scene.r.pic`).
fn set_backslash_paths_js(lib_bs_path: &str) -> String {
    let lib_json = serde_json::to_string(lib_bs_path).unwrap();
    format!(
        r#"
        D.images.get('Img').filepath = '//tex\\albedo.png';
        D.libraries[0].filepath = {lib_json};
        D.sounds[0].filepath = '//sfx\\click.wav';
        D.movieclips[0].filepath = '//clip\\frame.png';
        D.cache_files[0].filepath = '//cache\\anim.abc';
        for (const f of D.fonts) {{
            if (f.filepath && f.filepath !== '<builtin>') {{
                f.filepath = '//fonts\\ui.woff2';
            }}
        }}
        D.volumes.get('Vol').filepath = '//vol\\cloud.vdb';
        D.texts.get('Note').filepath = '//scripts\\note.txt';
        D.cameras.get('CustomCam').custom_filepath = '//cam\\lens.osl';

        D.objects.get('HostCloth').modifiers.get('Cloth').point_cache.filepath = '//cache\\cloth';
        D.objects.get('HostFluid').modifiers.get('Fluid').domain_settings.cache_directory = '//fluid\\cache';
        const gn = D.objects.get('HostGN').modifiers.get('GN');
        gn.bake_directory = '//gn\\shared';
        gn.bakes[1].directory = '//gn\\custom';
        D.objects.get('HostMC').modifiers.get('MC').filepath = '//cache\\anim.mdd';
        D.objects.get('HostOcean').modifiers.get('Ocean').filepath = '//cache\\ocean';

        const mat = D.materials.get('Mat');
        mat.node_tree.nodes.get('IES').filepath = '//ies\\lamp.ies';
        mat.node_tree.nodes.get('OSL').filepath = '//osl\\shader.osl';

        C.scene.render.filepath = '//out\\frame_';
        const strip = C.scene.sequence_editor && C.scene.sequence_editor.strips.get('SeqImg');
        if (strip) {{
            strip.directory = '//seq\\dir/';
        }}
        return 1;
        "#
    )
}

/// Read back every path kind to verify `clean_paths()` actually rewrote `\` -> `/` on POSIX.
#[cfg(unix)]
fn read_all_paths(s: &mut Session<'_>) -> BTreeMap<String, String> {
    let val = s.run(
        r#"
        let fontPath = '';
        for (const f of D.fonts) {
            if (f.filepath && f.filepath !== '<builtin>') {
                fontPath = f.filepath;
            }
        }
        const gn = D.objects.get('HostGN').modifiers.get('GN');
        const mat = D.materials.get('Mat');
        const strip = C.scene.sequence_editor && C.scene.sequence_editor.strips.get('SeqImg');
        const out = {
            image: D.images.get('Img').filepath,
            library: D.libraries[0].filepath,
            sound: D.sounds[0].filepath,
            movieclip: D.movieclips[0].filepath,
            cachefile: D.cache_files[0].filepath,
            vfont: fontPath,
            volume: D.volumes.get('Vol').filepath,
            text: D.texts.get('Note').filepath,
            camera: D.cameras.get('CustomCam').custom_filepath,
            pointcache: D.objects.get('HostCloth').modifiers.get('Cloth').point_cache.filepath,
            fluid: D.objects.get('HostFluid').modifiers.get('Fluid').domain_settings.cache_directory,
            gn_bake_dir: gn.bake_directory,
            gn_custom_bake_dir: gn.bakes[1].directory,
            meshcache: D.objects.get('HostMC').modifiers.get('MC').filepath,
            ocean: D.objects.get('HostOcean').modifiers.get('Ocean').filepath,
            ies: mat.node_tree.nodes.get('IES').filepath,
            osl: mat.node_tree.nodes.get('OSL').filepath,
            render_pic: C.scene.render.filepath,
        };
        if (strip) {
            out.strip_dir = strip.directory;
        }
        return out;
        "#,
    );
    let obj = val["result"]
        .as_object()
        .expect("read_all_paths result object");
    obj.iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
        .collect()
}

#[cfg(unix)]
fn assert_all_paths_cleaned(paths: &BTreeMap<String, String>, context: &str) {
    assert!(
        paths.len() >= 18,
        "{context}: expected at least 18 path kinds, got {}",
        paths.len()
    );
    for (kind, value) in paths {
        assert!(!value.is_empty(), "{context}: {kind} path is empty");
        // clean_paths() passes BKE_BPATH_FOREACH_PATH_SKIP_MULTIFILE, which skips PointCache.
        if kind == "pointcache" {
            continue;
        }
        assert!(
            !value.contains('\\'),
            "{context}: expected clean_paths() to rewrite `\\` -> `/` for {kind}, got {value:?}"
        );
    }
}

fn assert_ids_equal(
    before: &BTreeMap<(String, String), u64>,
    after: &BTreeMap<(String, String), u64>,
    context: &str,
) {
    let diff = diff_id_digests(before, after);
    assert!(
        diff.is_empty(),
        "{context}: datablock digests diverged after clean_paths(): {diff:?}"
    );
    assert_eq!(before, after, "{context}: raw ID digest maps diverged");
}

#[test]
fn sf1_clean_paths_round_trips_preserve_every_id_digest() {
    shared_engine(|eng| {
        let tmp = tempfile::tempdir().expect("tempdir");
        let png = tmp.path().join("frame.png");
        let wav = tmp.path().join("click.wav");
        write_tiny_png(&png);
        write_tiny_wav(&wav);
        let font = find_font_file();

        // Build a tiny external library .blend in `tmp/sub/lib.blend`, and on Unix also create a
        // sibling symlink literally named `sub\lib.blend` so Blender opens the same real library
        // both before and after `clean_paths()` rewrites `\` -> `/`.
        let lib_sub = tmp.path().join("sub");
        std::fs::create_dir_all(&lib_sub).expect("mkdir sub");
        let lib_real = lib_sub.join("lib.blend");
        let mut s = Session::new(eng, "sf1-clean-paths");
        s.run(
            "const me = D.meshes.new('LibMesh');\
             const ob = D.objects.new('LibCube', me);\
             C.scene.collection.objects.link(ob);\
             return 1;",
        );
        s.ok("session.save", json!({"path": lib_real.to_string_lossy()}));

        #[cfg(unix)]
        let lib_bs_path = {
            let bs_link = tmp.path().join("sub\\lib.blend");
            std::os::unix::fs::symlink(&lib_real, &bs_link).expect("symlink lib with backslash");
            bs_link.to_string_lossy().into_owned()
        };
        #[cfg(not(unix))]
        let lib_bs_path = lib_real.to_string_lossy().replace('/', "\\");

        // Fresh scene populated with every path-bearing datablock/modifier/node/strip kind.
        s.ok("session.reset", json!({}));
        s.ok(
            "asset.load",
            json!({
                "path": lib_real.to_string_lossy(),
                "datablocks": {"objects": ["LibCube"]},
                "link": true,
            }),
        );

        let setup_js = format!(
            r#"
            const img = D.images.load({png});
            img.name = 'Img';
            D.sounds.load({wav});
            D.movieclips.load({png});
            await bpy.ops.cachefile.open({{filepath: '//cache\\anim.abc'}});
            D.fonts.load({font});
            D.volumes.new('Vol');
            D.texts.new('Note');
            const cam = D.cameras.new('CustomCam');
            cam.custom_filepath = '//cam\\lens.osl';

            const me = D.meshes.new('HostMesh');
            me.from_pydata(
                [[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]],
                [],
                [[0,1,2,3],[4,5,6,7],[0,1,5,4],[2,3,7,6],[0,3,7,4],[1,2,6,5]],
            );
            const mk = (name) => {{
                const o = D.objects.new(name, me);
                C.scene.collection.objects.link(o);
                return o;
            }};
            const obCloth = mk('HostCloth');
            const cloth = obCloth.modifiers.new('Cloth', 'CLOTH');
            cloth.point_cache.use_disk_cache = true;
            cloth.point_cache.use_external = true;

            const obFluid = mk('HostFluid');
            const fluid = obFluid.modifiers.new('Fluid', 'FLUID');
            fluid.fluid_type = 'DOMAIN';

            const gnTree = D.node_groups.new('GN', 'GeometryNodeTree');
            gnTree.nodes.new('GeometryNodeBake');
            gnTree.nodes.new('GeometryNodeBake');
            const obGn = mk('HostGN');
            const gn = obGn.modifiers.new('GN', 'NODES');
            gn.node_group = gnTree;
            gn.bakes[0].use_custom_path = false;
            gn.bakes[1].use_custom_path = true;

            const obMc = mk('HostMC');
            obMc.modifiers.new('MC', 'MESH_CACHE');

            const obOcean = mk('HostOcean');
            obOcean.modifiers.new('Ocean', 'OCEAN');

            const mat = D.materials.new('Mat');
            mat.use_nodes = true;
            const ies = mat.node_tree.nodes.new('ShaderNodeTexIES');
            ies.name = 'IES';
            ies.mode = 'EXTERNAL';
            const osl = mat.node_tree.nodes.new('ShaderNodeScript');
            osl.name = 'OSL';
            osl.mode = 'EXTERNAL';
            me.materials.append(mat);

            C.scene.sequence_editor_create();
            return 1;
            "#,
            png = serde_json::to_string(&png.to_string_lossy()).unwrap(),
            wav = serde_json::to_string(&wav.to_string_lossy()).unwrap(),
            font = serde_json::to_string(&font.to_string_lossy()).unwrap(),
        );
        s.run(&setup_js);
        let stock_bin = std::env::var_os("BA_STOCK_BLENDER")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let home = PathBuf::from(std::env::var_os("HOME")?);
                [
                    home.join("src/build_linux/bin/blender"),
                    home.join("work/no-python/stock-blender/blender-5.4.0-linux-x64/blender"),
                ]
                .into_iter()
                .find(|p| p.is_file())
            });
        if let Some(stock) = stock_bin {
            let seq_seed = tmp.path().join("seq_seed.blend");
            let py = format!(
                "import bpy; ed=bpy.context.scene.sequence_editor_create();                  ed.strips.new_image('SeqImg', r'{}', 1, 1);                  bpy.ops.wm.save_as_mainfile(filepath=r'{}')",
                png.display(),
                seq_seed.display()
            );
            let st = std::process::Command::new(&stock)
                .args(["--background", "--factory-startup", "--python-expr", &py])
                .status();
            if st.is_ok_and(|x| x.success()) && seq_seed.is_file() {
                s.ok("session.open", json!({"path": seq_seed.to_string_lossy()}));
                s.ok(
                    "asset.load",
                    json!({
                        "path": lib_real.to_string_lossy(),
                        "datablocks": {"objects": ["LibCube"]},
                        "link": true,
                    }),
                );
                s.run(&setup_js);
            }
        }

        let set_bs = set_backslash_paths_js(&lib_bs_path);
        let save_path = tmp.path().join("exact.blend");
        let after_path = tmp.path().join("after.blend");

        // -----------------------------------------------------------------
        // 1. file_save_exact -> file_open_copy
        // -----------------------------------------------------------------
        s.run(&set_bs);
        eng.file_save_exact(&save_path).expect("file_save_exact");
        let before_bytes = std::fs::read(&save_path).expect("read exact.blend");
        let before_ids = digest_blend_ids(&before_bytes).expect("digest before ids");
        let before_scene = digest_blend(&before_bytes, &[]).expect("digest before scene");

        eng.file_open_copy(&save_path).expect("file_open_copy");
        #[cfg(unix)]
        assert_all_paths_cleaned(&read_all_paths(&mut s), "file_open_copy");

        let after_bytes = eng
            .file_save_exact_bytes(&after_path)
            .expect("file_save_exact_bytes after open_copy");
        let after_ids = digest_blend_ids(&after_bytes).expect("digest after ids");
        let after_scene = digest_blend(&after_bytes, &[]).expect("digest after scene");
        assert_ids_equal(&before_ids, &after_ids, "file_save_exact -> file_open_copy");
        assert_eq!(
            before_scene.global, after_scene.global,
            "file_save_exact -> file_open_copy: scene global digest diverged"
        );

        // -----------------------------------------------------------------
        // 2. snapshot.save -> snapshot.restore (+ snapshot.diff)
        // -----------------------------------------------------------------
        s.run(&set_bs);
        let before_snap_bytes = eng
            .file_save_exact_bytes(&after_path)
            .expect("save bytes before snapshot");
        let before_snap_ids = digest_blend_ids(&before_snap_bytes).expect("ids before snapshot");
        s.ok("snapshot.save", json!({"name": "slashes"}));
        // Mutate something so restore does real work.
        s.run("D.objects.get('HostCloth').location.x = 7.5; return 1;");
        s.ok("snapshot.restore", json!({"name": "slashes"}));
        #[cfg(unix)]
        assert_all_paths_cleaned(&read_all_paths(&mut s), "snapshot.restore");

        let diff = s.ok("snapshot.diff", json!({"name": "slashes"}));
        assert_eq!(
            diff["summary"]["changed"],
            json!(0),
            "snapshot.restore should produce 0 changed datablocks: {diff}"
        );
        assert_eq!(diff["summary"]["added"], json!(0), "{diff}");
        assert_eq!(diff["summary"]["removed"], json!(0), "{diff}");

        let after_snap_bytes = eng
            .file_save_exact_bytes(&after_path)
            .expect("save bytes after snapshot.restore");
        let after_snap_ids = digest_blend_ids(&after_snap_bytes).expect("ids after snapshot");
        assert_ids_equal(
            &before_snap_ids,
            &after_snap_ids,
            "snapshot.save -> snapshot.restore",
        );

        // -----------------------------------------------------------------
        // 3. Failing atomic script.run rollback
        // -----------------------------------------------------------------
        s.run(&set_bs);
        let before_atomic_bytes = eng
            .file_save_exact_bytes(&after_path)
            .expect("save bytes before failing atomic run");
        let before_atomic_ids =
            digest_blend_ids(&before_atomic_bytes).expect("ids before failing atomic run");

        let err = s.call(
            "script.run",
            json!({
                "code": "D.objects.get('HostCloth').location.y = 42.0; throw new Error('force rollback');",
                "atomic": true,
            }),
        );
        assert!(err.is_err(), "failing atomic script.run must error");
        #[cfg(unix)]
        assert_all_paths_cleaned(&read_all_paths(&mut s), "failing atomic rollback");

        let after_atomic_bytes = eng
            .file_save_exact_bytes(&after_path)
            .expect("save bytes after failing atomic rollback");
        let after_atomic_ids =
            digest_blend_ids(&after_atomic_bytes).expect("ids after failing atomic rollback");
        assert_ids_equal(
            &before_atomic_ids,
            &after_atomic_ids,
            "failing atomic script.run rollback",
        );

        // -----------------------------------------------------------------
        // 4. Renderer exact base staging + load digest verification
        //    (mirrors render_executor.rs + ba-daemon/src/renderer.rs:562-578)
        // -----------------------------------------------------------------
        s.run(&set_bs);
        let render_base = tmp.path().join(".render.blend");
        let staged_bytes = eng
            .file_save_exact_bytes(&render_base)
            .expect("stage renderer exact base");
        let expected_global = digest_blend(&staged_bytes, &[])
            .expect("digest staged base")
            .global;
        let expected_ids = digest_blend_ids(&staged_bytes).expect("ids staged base");
        std::fs::write(&render_base, &staged_bytes).expect("write .render.blend");

        eng.file_open_copy(&render_base)
            .expect("renderer open exact base");
        #[cfg(unix)]
        assert_all_paths_cleaned(&read_all_paths(&mut s), "renderer exact base");

        let loaded_bytes = eng
            .file_save_exact_bytes(&render_base)
            .expect("renderer re-save exact base");
        let got_global = digest_blend(&loaded_bytes, &[])
            .expect("digest loaded base")
            .global;
        let got_ids = digest_blend_ids(&loaded_bytes).expect("ids loaded base");
        assert_eq!(
            got_global, expected_global,
            "renderer exact base global digest mismatch: expected {expected_global:016x}, got {got_global:016x}"
        );
        assert_ids_equal(&expected_ids, &got_ids, "renderer exact base");
    });
}

#[cfg(unix)]
#[test]
fn nit3_scene_validate_reports_fifo_image_as_not_a_file() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    shared_engine(|eng| {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fifo = tmp.path().join("pipe.png");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).expect("fifo CString");
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

        let mut s = Session::new(eng, "nit3-fifo");
        let js = format!(
            "const img = D.images.new('FifoImg', 4, 4);\
             img.source = 'FILE';\
             img.filepath = {};\
             return img.filepath;",
            serde_json::to_string(&fifo.to_string_lossy()).unwrap()
        );
        s.run(&js);

        let report = s.ok("scene.validate", json!({}));
        let issues = report["issues"].as_array().expect("issues array");
        let fifo_issue = issues
            .iter()
            .find(|issue| {
                issue["code"] == json!("missing_image") && issue["object"] == json!("FifoImg")
            })
            .unwrap_or_else(|| {
                panic!("scene.validate did not report missing_image for FIFO: {report}")
            });
        let msg = fifo_issue["message"].as_str().unwrap_or("");
        assert!(
            msg.contains("not_a_file"),
            "expected reason `not_a_file` in scene.validate issue, got: {fifo_issue}"
        );

        let raw_facts = eng
            .inspect_op_json("health_facts", r#"{"limit": 0}"#)
            .expect("health_facts");
        let facts: Value = serde_json::from_str(&raw_facts).expect("parse health_facts JSON");
        let entry = facts["missing_images"]
            .as_array()
            .expect("missing_images array")
            .iter()
            .find(|m| m["name"] == json!("FifoImg"))
            .unwrap_or_else(|| panic!("FifoImg absent from health_facts: {facts}"));
        assert_eq!(entry["reason"], json!("not_a_file"), "{entry}");
    });
}

#[cfg(unix)]
#[test]
fn nit1_posix_program_path_with_backslash_resolves_system_resources() {
    const CHILD_ENV: &str = "BA_TEST_NIT1_PROG_PATH";
    const EXPECTED_ENV: &str = "BA_TEST_NIT1_EXPECTED_RES";

    if let (Ok(prog), Ok(expected)) = (std::env::var(CHILD_ENV), std::env::var(EXPECTED_ENV)) {
        // Fresh subprocess before `ba_init`: `BLENDER_SYSTEM_RESOURCES` is unset so
        // `maybe_set_system_resources(program_path)` must resolve `<dir>/5.4` using only `/`.
        assert!(
            std::env::var_os("BLENDER_SYSTEM_RESOURCES").is_none(),
            "BLENDER_SYSTEM_RESOURCES must be unset in child"
        );
        let _eng = BlenderEngine::init(&prog, false).expect("ba_init with backslash path");
        let got = std::env::var("BLENDER_SYSTEM_RESOURCES")
            .expect("maybe_set_system_resources did not set BLENDER_SYSTEM_RESOURCES");
        assert_eq!(
            got, expected,
            "POSIX program path containing `\\` must split only on `/`"
        );
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    // Both a directory name containing `\` AND a binary name containing `\` (the latter fails
    // under `find_last_of("/\\")` on POSIX because `\\` in the basename hides the directory's `5.4`).
    let dir_with_bs = tmp.path().join("dir\\with\\bs");
    std::fs::create_dir_all(&dir_with_bs).expect("mkdir dir with backslash");
    let res_54 = dir_with_bs.join("5.4");
    if let Some(real_54) = find_blender_53_dir() {
        std::os::unix::fs::symlink(&real_54, &res_54).expect("symlink 5.4");
    } else {
        std::fs::create_dir_all(&res_54).expect("mkdir 5.4");
    }
    let prog = dir_with_bs.join("baku\\bin");

    let exe = std::env::current_exe().expect("current_exe");
    let out = std::process::Command::new(&exe)
        .args([
            "--exact",
            "nit1_posix_program_path_with_backslash_resolves_system_resources",
            "--nocapture",
        ])
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env(CHILD_ENV, &prog)
        .env(EXPECTED_ENV, &res_54)
        .output()
        .expect("spawn NIT 1 child test");

    assert!(
        out.status.success(),
        "NIT 1 child failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
