//! GPU Cycles parity tests (CUDA/OptiX on Linux, Metal on macOS) for native Rust Cycles
//! registration: verifies GPU renders and GPU bakes match stock Blender 5.4.0 pixel-for-pixel.
//!
//! Run through the GPU slot queue:
//!   cargo test -p ba-commands --test gpu_cycles_native_parity -- --ignored

#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

fn stock_blender() -> PathBuf {
    let p = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("opt/blender/blender")
        });
    assert!(p.is_file(), "stock Blender not found at {}", p.display());
    p
}

fn read_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let img = image::open(path)
        .unwrap_or_else(|e| panic!("open {}: {e}", path.display()))
        .to_rgba8();
    let (w, h) = img.dimensions();
    (w, h, img.into_raw())
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

#[test]
#[ignore = "needs GPU and stock Blender"]
fn gpu_cycles_render_and_bake_match_stock() {
    let stock = stock_blender();
    let eng = BlenderEngine::init_default(true).expect("ba_init(gpu) failed");
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("gpu-cycles-native-parity");
    let slot_prefix = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".baku/gpu-slot"))
        .filter(|p| p.parent().is_some_and(|d| d.is_dir()));
    let mut cfg = BaConfig {
        gpu: ba_protocol::GpuMode::On,
        cycles_device: "AUTO".into(),
        gpu_slot_prefix: slot_prefix,
        ..BaConfig::default()
    };

    let dir = std::env::temp_dir().join(format!("ba_gpu_cycles_parity_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    #[cfg(target_os = "macos")]
    let backends: &[&str] = &["METAL"];
    #[cfg(not(target_os = "macos"))]
    let backends: &[&str] = &["CUDA", "OPTIX"];

    for &backend in backends {
        if ba_commands::handlers::render::activate_cycles_device(&eng, backend).is_err() {
            eprintln!("skipping unavailable backend {backend}");
            continue;
        }
        cfg.cycles_device = backend.into();

        let mut ok = |cmd: &str, params: Value| -> Value {
            handlers
                .dispatch(cmd, &params, &eng, &mut state, &mut cfg, &specs)
                .unwrap_or_else(|e| panic!("[{backend}] {cmd} failed: {e:?}"))
        };

        // --- GPU Render Parity ---
        ok("session.reset", json!({"width": 64, "height": 48}));
        ok(
            "script.run",
            json!({
                "code": r#"
const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'GPU';
sc.cycles.samples = 8;
sc.cycles.use_denoising = false;
sc.cycles.use_adaptive_sampling = false;
sc.cycles.seed = 19;
sc.cycles.use_animated_seed = false;
sc.render.dither_intensity = 0.0;
sc.view_settings.view_transform = 'Standard';

await bpy.ops.mesh.primitive_monkey_add();
const ob = C.active_object;
const mat = D.materials.new('M');
mat.use_nodes = true;
mat.node_tree.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [0.8, 0.3, 0.2, 1.0];
mat.node_tree.nodes.get('Principled BSDF').inputs.get('Metallic').default_value = 0.6;
mat.node_tree.nodes.get('Principled BSDF').inputs.get('Roughness').default_value = 0.2;
ob.data.materials.append(mat);

const l = D.lights.new('Key', 'AREA');
l.energy = 200.0;
const lo = D.objects.new('Key', l);
sc.collection.objects.link(lo);
lo.location = [3.0, -3.0, 4.0];

const cam = D.objects.new('Cam', D.cameras.new('Cam'));
sc.collection.objects.link(cam);
cam.location = [0.0, -4.5, 1.2];
cam.rotation_euler = [1.35, 0.0, 0.0];
sc.camera = cam;
return true;
"#
            }),
        );

        let blend = dir.join(format!("gpu_{backend}.blend"));
        let ours_png = dir.join(format!("gpu_ours_{backend}.png"));
        let stock_png = dir.join(format!("gpu_stock_{backend}.png"));
        ok("session.save", json!({"path": blend.to_str().unwrap()}));

        let res = ok(
            "render.frame",
            json!({"path": ours_png.to_str().unwrap(), "engine": "CYCLES", "file_format": "PNG"}),
        );
        assert_eq!(
            res["device"], backend,
            "expected render on {backend}, got {res}"
        );

        let st = Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("BLENDER_SYSTEM_RESOURCES")
            .env_remove("BLENDER_SYSTEM_SCRIPTS")
            .env_remove("BLENDER_SYSTEM_DATAFILES")
            .env_remove("OCIO")
            .args([
                "-b",
                "--factory-startup",
                blend.to_str().unwrap(),
                "-E",
                "CYCLES",
                "--python-expr",
                &format!(
                    "import bpy; s=bpy.context.scene; s.render.filepath={:?}; s.render.image_settings.file_format='PNG'; bpy.ops.render.render(write_still=True)",
                    stock_png.to_str().unwrap()
                ),
                "--",
                "--cycles-device",
                backend,
            ])
            .output()
            .expect("stock gpu render");
        assert!(
            st.status.success(),
            "stock {backend} render failed: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        let (_, _, ob) = read_rgba(&ours_png);
        let (_, _, sb) = read_rgba(&stock_png);
        assert_eq!(
            max_channel_diff(&ob, &sb),
            0,
            "{backend} GPU render differed from stock Blender 5.4.0"
        );

        // --- GPU Bake Parity ---
        ok("session.reset", json!({"width": 32, "height": 32}));
        ok(
            "script.run",
            json!({
                "code": r#"
const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'GPU';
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
nt.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [0.6, 0.4, 0.2, 1.0];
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
        let bake_blend = dir.join(format!("gpu_bake_{backend}.blend"));
        ok(
            "session.save",
            json!({"path": bake_blend.to_str().unwrap()}),
        );

        let ours_resp = ok(
            "script.run",
            json!({
                "code": "const cube = D.objects.get('BakeCube'); cube.select_set(true); C.view_layer.objects.active = cube; await bpy.ops.object.bake({type: 'COMBINED'}); const px = D.images.get('bake_result').pixels; const out = []; for (let i = 0; i < px.length; i++) out.push(Math.round(px[i] * 10000)); return out;"
            }),
        );
        let ours_px: Vec<i64> = if let Some(rf) = ours_resp["result_file"].as_str() {
            serde_json::from_str(&std::fs::read_to_string(rf).unwrap()).unwrap()
        } else {
            serde_json::from_value(ours_resp["result"].clone()).unwrap()
        };
        let st_bake = Command::new(&stock)
            // A stock Blender loads its own libs: cargo test puts our no-Python libusd_ms
            // on LD_LIBRARY_PATH, which must not shadow the binary's own.
            .env_remove("LD_LIBRARY_PATH")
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
                "import bpy, json; ob=bpy.data.objects['BakeCube']; ob.select_set(True); bpy.context.view_layer.objects.active=ob; bpy.ops.object.bake(type='COMBINED'); px=list(bpy.data.images['bake_result'].pixels); print('BAKE_PX:' + json.dumps([round(x*10000) for x in px]))",
                "--",
                "--cycles-device",
                backend,
            ])
            .output()
            .expect("stock gpu bake");
        assert!(
            st_bake.status.success(),
            "stock {backend} bake failed: {}",
            String::from_utf8_lossy(&st_bake.stderr)
        );
        let st_out = String::from_utf8_lossy(&st_bake.stdout);
        let line = st_out
            .lines()
            .find_map(|l| l.strip_prefix("BAKE_PX:"))
            .unwrap_or_else(|| panic!("no BAKE_PX for {backend}: {st_out}"));
        let stock_px: Vec<i64> = serde_json::from_str(line).unwrap();
        assert_eq!(
            ours_px, stock_px,
            "{backend} GPU bake float pixels differed from stock Blender 5.4.0"
        );
        eprintln!(
            "GPU {backend} PARITY PASSED: render bit-identical (0 diff) & bake float-identical to stock Blender 5.4.0!"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
