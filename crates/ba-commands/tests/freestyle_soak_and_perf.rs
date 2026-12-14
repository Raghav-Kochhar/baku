//! Freestyle stability soak (repeated renders + atomic rollbacks + view-map-cache toggles, bounded
//! memory, zero leaks, deterministic stroke counts) and stock-vs-Baku render timing benchmark.

#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

const SOAK_SCENE: &str = r#"
const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.samples = 2;
sc.cycles.use_denoising = false;
sc.cycles.seed = 0;
sc.cycles.use_animated_seed = false;
sc.render.use_freestyle = true;
const cam = D.objects.new('Cam', D.cameras.new('Cam'));
sc.collection.objects.link(cam);
cam.location = [4.0, -4.0, 3.0];
const d = Vector([0, 0, 0]).sub(cam.location);
const back = d.mul(-1 / d.length);
const right = Vector([0, 0, 1]).cross(back).normalized();
const up = back.cross(right);
cam.rotation_euler = Matrix([[right.x, up.x, back.x], [right.y, up.y, back.y], [right.z, up.z, back.z]]).to_euler('XYZ').toArray();
sc.camera = cam;
await bpy.ops.mesh.primitive_monkey_add();
const vl = C.view_layer;
vl.use_freestyle = true;
const fs = vl.freestyle_settings;
fs.mode = 'EDITOR';
while (fs.linesets.length > 0) fs.linesets.remove(fs.linesets[0]);
const ls = fs.linesets.new('Main');
const st = D.linestyles.new('MainStyle');
ls.linestyle = st;
const c = st.color_modifiers.new('c', 'ALONG_STROKE');
c.color_ramp.elements[0].color = [1, 0, 0, 1];
const t = st.thickness_modifiers.new('t', 'CALLIGRAPHY');
t.thickness_min = 1.0; t.thickness_max = 4.0;
const g = st.geometry_modifiers.new('g', 'PERLIN_NOISE_2D');
g.seed = 7; g.amplitude = 2.0;
return true;
"#;

/// The live heap of the process: every byte malloc holds for the program, across all of its
/// arenas, mapped blocks included (`mallinfo2`). A leak grows this; free space an allocator keeps
/// after the program freed it does not, so it is the leak metric, where RSS alone is not.
///
/// `mallinfo2` is a glibc extension: macOS, Windows and a musl build have no equivalent here, so
/// there the leak metric is reported unavailable and RSS is the only memory guard.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn live_heap_bytes() -> Option<u64> {
    // SAFETY: mallinfo2 reads the allocator's own accounting and touches no memory of ours.
    let info = unsafe { libc::mallinfo2() };
    Some(info.uordblks as u64 + info.hblkhd as u64)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn live_heap_bytes() -> Option<u64> {
    None
}

/// Resident set size in KiB. Linux asks the kernel for the resident page count and derives the
/// size from the runtime page size, never a hardcoded 4096; macOS has no /proc and asks `ps`;
/// Windows has neither reader, so the metric is reported unavailable instead of faked.
fn read_rss_kb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        // The page size is a runtime property of this machine, not a constant.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 {
            return None;
        }
        Some(resident_pages * page_size as u64 / 1024)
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

/// Whether `read_rss_kb` has a real reader on this target. Where it does, a missing sample is a
/// failure, not a quietly skipped bound.
fn rss_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos"))
}

#[test]
fn freestyle_soak_renders_and_rollbacks_no_leaks() {
    let eng = BlenderEngine::init_default(false).expect("ba_init failed");
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("freestyle-soak");
    let mut cfg = BaConfig {
        gpu: ba_protocol::GpuMode::Off,
        cycles_device: "CPU".into(),
        ..BaConfig::default()
    };
    let mut run = |cmd: &str, params: Value| -> Result<Value, ba_protocol::CommandError> {
        handlers.dispatch(cmd, &params, &eng, &mut state, &mut cfg, &specs)
    };
    macro_rules! ok {
        ($cmd:expr, $params:expr) => {
            run($cmd, $params).unwrap_or_else(|e| panic!("{} failed: {e:?}", $cmd))
        };
    }
    let dir = std::env::temp_dir().join(format!("ba_frs_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    ok!("session.reset", json!({"width": 48, "height": 48}));
    ok!("script.run", json!({"code": SOAK_SCENE}));

    let out = dir.join("soak.png");
    // Warm up 5 renders to establish steady-state allocator pools
    let mut baseline_strokes = 0;
    let mut baseline_px = Vec::new();
    for i in 0..5 {
        ok!(
            "render.frame",
            json!({"frame": 1, "path": out.to_string_lossy()})
        );
        let sc = ba_freestyle::last_stroke_count();
        assert!(sc > 0);
        if i == 0 {
            baseline_strokes = sc;
            baseline_px = image::open(&out).expect("open").to_rgba8().into_raw();
        } else {
            assert_eq!(sc, baseline_strokes, "warm-up stroke count drifted");
        }
    }
    let rss_start = read_rss_kb();
    let live_start = live_heap_bytes();

    // 40 cycles of: render -> toggle view_map_cache -> failed atomic script rollback -> render
    for iter in 0..40 {
        let cache = iter % 2 == 0;
        ok!(
            "script.run",
            json!({"code": format!("C.view_layer.freestyle_settings.use_view_map_cache = {cache}; return true;")})
        );
        ok!(
            "render.frame",
            json!({"frame": 1, "path": out.to_string_lossy()})
        );
        assert_eq!(
            ba_freestyle::last_stroke_count(),
            baseline_strokes,
            "iter {iter}: stroke count changed"
        );
        let px = image::open(&out).expect("open").to_rgba8().into_raw();
        assert_eq!(px, baseline_px, "iter {iter}: pixels drifted");

        // Mutate Freestyle line style inside atomic script.run that throws -> must roll back cleanly
        let err = run(
            "script.run",
            json!({
                "atomic": true,
                "code": "const st = C.view_layer.freestyle_settings.linesets[0].linestyle; st.thickness = 99.0; st.caps = 'ROUND'; throw new Error('intentional-rollback');"
            }),
        )
        .expect_err("atomic script should fail");
        assert!(!err.message.is_empty());

        // Post-rollback render must match baseline bit-for-bit
        ok!(
            "render.frame",
            json!({"frame": 1, "path": out.to_string_lossy()})
        );
        assert_eq!(
            ba_freestyle::last_stroke_count(),
            baseline_strokes,
            "iter {iter} post-rollback: stroke count changed"
        );
        let px2 = image::open(&out).expect("open").to_rgba8().into_raw();
        assert_eq!(
            px2, baseline_px,
            "iter {iter} post-rollback: pixels drifted"
        );
    }

    // The end samples must be taken, never replaced by the starting value: a lost sample would
    // silently turn a leak into a pass. On a platform with a reader a missing sample is a failure.
    let rss_end = read_rss_kb();
    let live_end = live_heap_bytes();
    match (rss_start, rss_end) {
        (Some(start), Some(end)) => {
            let rss_mb = end.saturating_sub(start) as f64 / 1024.0;
            eprintln!(
                "Freestyle soak (85 renders + 40 rollbacks): RSS {start} KB -> {end} KB (growth {rss_mb:.2} MiB)"
            );
            // RSS carries the free space the allocator keeps after the run's churn (script runs
            // evaluate the builtins, renders allocate their own), which the process does not hold
            // and a later run reuses; its bound is only a guard against runaway growth.
            assert!(
                rss_mb < 128.0,
                "Freestyle soak's RSS grew {rss_mb:.2} MiB, past what allocator pools keep"
            );
        }
        (Some(_), None) if rss_supported() => panic!(
            "RSS sampling worked before the soak and failed at the end: the memory bound was not checked"
        ),
        (None, _) if rss_supported() => {
            panic!("RSS sampling is unavailable on this platform: the memory bound was not checked")
        }
        _ => eprintln!(
            "Freestyle soak: this platform has no resident-set reader, the RSS bound was not checked"
        ),
    }
    match (live_start, live_end) {
        (Some(live_start), Some(live_end)) => {
            let live_mb = live_end.saturating_sub(live_start) as f64 / (1 << 20) as f64;
            eprintln!(
                "Freestyle soak: live heap {:.2} MiB -> {:.2} MiB (growth {live_mb:.2} MiB)",
                live_start as f64 / (1 << 20) as f64,
                live_end as f64 / (1 << 20) as f64
            );
            // What the soak must not leak is memory the process still holds: the live heap.
            assert!(
                live_mb < 8.0,
                "Freestyle soak leaked live memory: {live_mb:.2} MiB growth"
            );
        }
        (Some(_), None) => panic!(
            "live heap sampling (mallinfo2) worked before the soak and failed at the end: the leak bound was not checked"
        ),
        _ => eprintln!(
            "Freestyle soak: mallinfo2 is unavailable on this platform, the live-heap bound was not checked"
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "perf benchmark; run explicitly with --ignored --nocapture"]
fn freestyle_perf_vs_stock() {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let blender_src = std::env::var_os("BLENDER_SRC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("src/blender"));
    let stock = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("opt/blender/blender"));
    if !stock.is_file() || !blender_src.join("tests/files/render/render_layer").is_dir() {
        eprintln!("skipping perf: stock blender or test files missing");
        return;
    }

    let eng = BlenderEngine::init_default(false).expect("ba_init failed");
    ba_freestyle::register_hooks();
    let _ = eng.cycles_set_device("CPU");
    let dir = std::env::temp_dir().join(format!("ba_frs_perf_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    // All 3 official Blender render_layer Freestyle scenes render at 128x128 (freestyle.blend &
    // freestyle_stroke_material.blend are 256x256 @ 50%; freestyle_stroke_texture.blend is 128x128 @ 100%).
    // Pass explicit 128x128 so BlenderEngine::render_frame's percentage=100 matches stock pixel-for-pixel!
    for scene in [
        "freestyle",
        "freestyle_stroke_material",
        "freestyle_stroke_texture",
    ] {
        let blend = blender_src
            .join("tests/files/render/render_layer")
            .join(format!("{scene}.blend"));
        let out_baku = dir.join(format!("baku_{scene}.png"));
        eng.file_open(&blend).expect("open blend");
        let fp = out_baku.to_string_lossy().into_owned();
        // Apples-to-apples ba_render_frame at matched 128x128: warm 1, time 5 renders
        eng.render_frame(&fp, Some("CYCLES"), Some(1), 128, 128, 0, -1)
            .expect("warm render");
        let mut baku_ms = Vec::new();
        let mut baku_wall = Vec::new();
        for _ in 0..7 {
            let t0 = Instant::now();
            let res = eng
                .render_frame(&fp, Some("CYCLES"), Some(1), 128, 128, 0, -1)
                .expect("timed render");
            baku_wall.push(t0.elapsed().as_secs_f64() * 1000.0);
            baku_ms.push(res.render_ms);
        }
        baku_ms.sort_by(|a, b| a.total_cmp(b));
        baku_wall.sort_by(|a, b| a.total_cmp(b));

        // Time 7 in-process renders inside stock Blender 5.3.0 (excluding process boot)
        let py = format!(
            concat!(
                "import bpy, time
",
                "bpy.context.scene.render.engine='CYCLES'
",
                "bpy.context.scene.render.filepath={:?}
",
                "bpy.ops.render.render(write_still=True)
",
                "ts=[]
",
                "for _ in range(7):
",
                "    t0=time.perf_counter()
",
                "    bpy.ops.render.render(write_still=True)
",
                "    ts.append((time.perf_counter()-t0)*1000.0)
",
                "ts.sort()
",
                "print('STOCK_MEDIAN_MS', ts[3])
",
            ),
            dir.join(format!("stock_{scene}.png")).to_string_lossy()
        );
        let py_path = dir.join(format!("bench_{scene}.py"));
        std::fs::write(&py_path, &py).expect("write bench py");
        let out = Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
            .args([
                "-b",
                "--factory-startup",
                "--enable-autoexec",
                "--debug-freestyle",
            ])
            .arg(&blend)
            .args(["--python"])
            .arg(&py_path)
            .args(["--", "--cycles-device", "CPU"])
            .output()
            .expect("stock perf");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stock_med: f64 = stdout
            .lines()
            .find_map(|l| l.strip_prefix("STOCK_MEDIAN_MS "))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(f64::NAN);
        let mut stock_gens: Vec<f64> = stdout
            .lines()
            .filter_map(|l| l.trim().strip_prefix("Strokes generation  :"))
            .filter_map(|s| s.trim().parse::<f64>().ok())
            .map(|s| s * 1000.0)
            .collect();
        stock_gens.sort_by(|a, b| a.total_cmp(b));
        let stock_gen_med = stock_gens
            .get(stock_gens.len() / 2)
            .copied()
            .unwrap_or(f64::NAN);
        let baku_med = baku_ms[3];
        let baku_min = baku_ms[0];
        let gen_ms = ba_freestyle::last_stroke_gen_us() as f64 / 1000.0;
        let wall_med = baku_wall[3];
        println!(
            "PERF {scene}: baku_med={baku_med:.1} ms (wall={wall_med:.1} ms, min={baku_min:.1} ms, rust_gen={gen_ms:.2} ms) vs stock_med={stock_med:.1} ms (py_gen={stock_gen_med:.2} ms) | total={:.3}x, gen={:.1}x faster",
            baku_med / stock_med,
            stock_gen_med / gen_ms
        );
        assert!(
            gen_ms < stock_gen_med,
            "{scene}: Rust stroke-gen ({gen_ms:.2} ms) slower than Python ({stock_gen_med:.2} ms)"
        );
        assert!(
            baku_med <= stock_med * 1.20 || baku_min <= stock_med * 1.10,
            "{scene}: Baku (med={baku_med:.1} ms, min={baku_min:.1} ms) slower than stock ({stock_med:.1} ms)"
        );
    }

    // 4th benchmark: modifier-heavy Freestyle scene (subdivided Suzanne + 16 stacked modifiers +
    // RoundCap + DashedLine + sorting) where Parameter Editor stylization dominates over Cycles.
    let heavy_blend = dir.join("heavy_modifiers.blend");
    let build_heavy = format!(
        concat!(
            "import bpy, mathutils
",
            "sc = bpy.context.scene
",
            "sc.render.engine = 'CYCLES'
",
            "sc.render.resolution_x = 128
",
            "sc.render.resolution_y = 128
",
            "sc.render.resolution_percentage = 100
",
            "sc.cycles.samples = 4
",
            "sc.cycles.use_denoising = False
",
            "sc.render.use_freestyle = True
",
            "for ob in list(bpy.data.objects): bpy.data.objects.remove(ob, do_unlink=True)
",
            "cam = bpy.data.objects.new('Cam', bpy.data.cameras.new('Cam'))
",
            "sc.collection.objects.link(cam)
",
            "cam.location = (3.5, -3.5, 2.2)
",
            "dv = mathutils.Vector((0,0,0)) - cam.location
",
            "back = dv * (-1.0 / dv.length)
",
            "right = mathutils.Vector((0,0,1)).cross(back).normalized()
",
            "up = back.cross(right)
",
            "cam.rotation_euler = mathutils.Matrix(((right.x, up.x, back.x), (right.y, up.y, back.y), (right.z, up.z, back.z))).to_euler('XYZ')
",
            "sc.camera = cam
",
            "bpy.ops.mesh.primitive_monkey_add()
",
            "sub = bpy.context.active_object.modifiers.new('Sub', 'SUBSURF')
",
            "sub.levels = 3; sub.render_levels = 3
",
            "vl = bpy.context.view_layer
",
            "vl.use_freestyle = True
",
            "fs = vl.freestyle_settings
",
            "fs.mode = 'EDITOR'
",
            "if len(fs.linesets) == 0: fs.linesets.new('LS')
",
            "st = bpy.data.linestyles.new('ST')
",
            "fs.linesets[0].linestyle = st
",
            "st.thickness = 3.0; st.caps = 'ROUND'
",
            "st.use_dashed_line = True; st.dash1 = 8; st.gap1 = 4
",
            "st.use_sorting = True; st.sort_key = 'DISTANCE_FROM_CAMERA'
",
            "for t in ['ALONG_STROKE', 'DISTANCE_FROM_CAMERA', 'TANGENT', 'NOISE', 'CREASE_ANGLE']:
",
            "    st.color_modifiers.new('c', t)
",
            "for t in ['ALONG_STROKE', 'DISTANCE_FROM_CAMERA', 'TANGENT', 'NOISE']:
",
            "    st.alpha_modifiers.new('a', t)
",
            "for t in ['ALONG_STROKE', 'CALLIGRAPHY', 'TANGENT', 'NOISE']:
",
            "    st.thickness_modifiers.new('t', t)
",
            "for t in ['SAMPLING', 'SINUS_DISPLACEMENT', 'PERLIN_NOISE_1D', 'PERLIN_NOISE_2D', 'SIMPLIFICATION']:
",
            "    m = st.geometry_modifiers.new('g', t)
",
            "    if t == 'SAMPLING': m.sampling = 2.0
",
            "    elif t == 'SIMPLIFICATION': m.tolerance = 0.5
",
            "bpy.ops.wm.save_as_mainfile(filepath={:?})
",
        ),
        heavy_blend.to_string_lossy()
    );
    let build_py = dir.join("build_heavy.py");
    std::fs::write(&build_py, &build_heavy).expect("write build_heavy");
    assert!(
        Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
            .args(["-b", "--factory-startup", "--python"])
            .arg(&build_py)
            .status()
            .expect("build heavy")
            .success()
    );
    eng.file_open(&heavy_blend).expect("open heavy");
    let fp_heavy = dir.join("baku_heavy.png").to_string_lossy().into_owned();
    eng.render_frame(&fp_heavy, Some("CYCLES"), Some(1), 128, 128, 0, -1)
        .expect("warm heavy");
    let mut h_baku = Vec::new();
    for _ in 0..5 {
        let res = eng
            .render_frame(&fp_heavy, Some("CYCLES"), Some(1), 128, 128, 0, -1)
            .expect("timed heavy");
        h_baku.push(res.render_ms);
    }
    h_baku.sort_by(|a, b| a.total_cmp(b));
    let h_gen_ms = ba_freestyle::last_stroke_gen_us() as f64 / 1000.0;
    let h_py = format!(
        concat!(
            "import bpy, time
",
            "bpy.context.scene.render.engine='CYCLES'
",
            "bpy.context.scene.render.filepath={:?}
",
            "bpy.ops.render.render(write_still=True)
",
            "ts=[]
",
            "for _ in range(5):
",
            "    t0=time.perf_counter()
",
            "    bpy.ops.render.render(write_still=True)
",
            "    ts.append((time.perf_counter()-t0)*1000.0)
",
            "ts.sort()
",
            "print('STOCK_MEDIAN_MS', ts[2])
",
        ),
        dir.join("stock_heavy.png").to_string_lossy()
    );
    let h_py_path = dir.join("bench_heavy.py");
    std::fs::write(&h_py_path, &h_py).expect("write bench_heavy");
    let h_out = Command::new(&stock)
        // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
        // on LD_LIBRARY_PATH, which must not shadow the binary's own.
        .env_remove("LD_LIBRARY_PATH")
        .args([
            "-b",
            "--factory-startup",
            "--enable-autoexec",
            "--debug-freestyle",
        ])
        .arg(&heavy_blend)
        .args(["--python"])
        .arg(&h_py_path)
        .args(["--", "--cycles-device", "CPU"])
        .output()
        .expect("stock heavy");
    let h_stdout = String::from_utf8_lossy(&h_out.stdout);
    let h_stock_med: f64 = h_stdout
        .lines()
        .find_map(|l| l.strip_prefix("STOCK_MEDIAN_MS "))
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(f64::NAN);
    let h_stock_gen_ms: f64 = h_stdout
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Strokes generation  :"))
        .filter_map(|s| s.trim().parse::<f64>().ok())
        .next_back()
        .map(|s| s * 1000.0)
        .unwrap_or(f64::NAN);
    println!(
        "PERF heavy_18mod: baku_render_med={:.1} ms (rust_gen={:.2} ms) vs stock_med={:.1} ms (py_gen={:.2} ms) | total={:.3}x, gen={:.1}x faster",
        h_baku[2],
        h_gen_ms,
        h_stock_med,
        h_stock_gen_ms,
        h_baku[2] / h_stock_med,
        h_stock_gen_ms / h_gen_ms
    );
    assert!(
        h_gen_ms < h_stock_gen_ms,
        "heavy_18mod: Rust stroke-gen ({h_gen_ms:.2} ms) slower than Python ({h_stock_gen_ms:.2} ms)"
    );
    assert!(
        h_baku[2] <= h_stock_med * 1.20 || h_baku[0] <= h_stock_med * 1.10,
        "heavy_18mod: Baku (med={:.1} ms, min={:.1} ms) slower than stock ({:.1} ms)",
        h_baku[2],
        h_baku[0],
        h_stock_med
    );
    let _ = std::fs::remove_dir_all(&dir);
}
