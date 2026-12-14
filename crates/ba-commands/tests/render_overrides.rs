//! Per-call render overrides that must not leak into the scene: render.frame's camera
//! (scene.camera and camera-bound markers restored) and the effective settings
//! render.sequence reports. Cycles on the CPU, so it runs without a GPU.

#![cfg(feature = "script")]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError, ErrorCode};
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::{Value, json};

/// Three emissive planes far apart (red, green, blue), a camera above each, black world.
const SCENE: &str = r#"
const sc = C.scene;
for (const o of [...D.objects]) D.objects.remove(o, {do_unlink: true});
sc.world = sc.world || D.worlds.new("World");
sc.world.use_nodes = true;
sc.world.node_tree.nodes["Background"].inputs["Strength"].default_value = 0;
for (const [name, x, color] of [["R", 0, [1, 0, 0, 1]], ["G", 100, [0, 1, 0, 1]], ["B", 200, [0, 0, 1, 1]]]) {
  const me = D.meshes.new(name);
  me.from_pydata([[-6, -6, 0], [6, -6, 0], [6, 6, 0], [-6, 6, 0]], [], [[0, 1, 2, 3]]);
  const ob = D.objects.new(name, me);
  sc.collection.objects.link(ob);
  ob.location.x = x;
  const mat = D.materials.new(name);
  const nt = mat.node_tree;
  nt.nodes.clear();
  const em = nt.nodes.new("ShaderNodeEmission");
  em.inputs["Color"].default_value = color;
  const out = nt.nodes.new("ShaderNodeOutputMaterial");
  nt.links.new(em.outputs[0], out.inputs[0]);
  me.materials.append(mat);
  const cam = D.objects.new("Cam" + name, D.cameras.new("Cam" + name));
  sc.collection.objects.link(cam);
  cam.location = [x, 0, 10];
}
sc.camera = D.objects.get("CamR");
"#;

/// Dominant channel (0 = red, 1 = green, 2 = blue) at the image centre.
fn centre_colour(path: &str) -> usize {
    let img = image::open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"))
        .to_rgb8();
    let px = img.get_pixel(img.width() / 2, img.height() / 2).0;
    (0..3).max_by_key(|c| px[*c]).unwrap()
}

/// One Blender per process, so every case shares one test.
#[test]
fn render_overrides_leave_the_scene_unchanged() {
    let eng = BlenderEngine::init_default(false).expect("ba_init failed");
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("teartest-r2-render-overrides");
    let mut cfg = BaConfig {
        gpu: ba_protocol::GpuMode::Off,
        cycles_device: "CPU".into(),
        ..BaConfig::default()
    };
    let dir = std::env::temp_dir().join(format!("ba_r2_overrides_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("frame.png").to_string_lossy().into_owned();

    let mut call = |cmd: &str, params: Value| -> Result<Value, CommandError> {
        let res = handlers.dispatch(cmd, &params, &eng, &mut state, &mut cfg, &specs)?;
        let errors = ba_spec::validate_params(&res, &specs.get(cmd).unwrap().result_schema);
        assert!(
            errors.is_empty(),
            "{cmd} result vs schema: {errors:?}\n{res}"
        );
        Ok(res)
    };
    macro_rules! ok {
        ($cmd:expr, $params:expr) => {
            call($cmd, $params).unwrap_or_else(|e| panic!("{} failed: {e:?}", $cmd))
        };
    }

    ok!("session.reset", json!({"width": 32, "height": 18}));
    ok!("script.run", json!({"code": SCENE}));
    ok!(
        "script.run",
        json!({"code": "const r = C.scene.render;\nr.engine = 'CYCLES';\nC.scene.cycles.samples = 1;\nC.scene.view_settings.view_transform = 'Standard';\nr.resolution_x = 32;\nr.resolution_y = 18"})
    );

    // camera renders through another camera for this call only.
    let frame = ok!("render.frame", json!({"path": out, "camera": "CamG"}));
    assert_eq!(
        (&frame["camera"], &frame["camera_source"]),
        (&json!("CamG"), &json!("override"))
    );
    assert_eq!(centre_colour(&out), 1, "rendered through CamG");
    let active = ok!(
        "script.run",
        json!({"code": "return C.scene.camera ? C.scene.camera.name : null"})
    );
    assert_eq!(active["result"], "CamR", "scene.camera restored");
    let plain = ok!("render.frame", json!({"path": out}));
    assert_eq!(
        (&plain["camera"], &plain["camera_source"]),
        (&json!("CamR"), &json!("scene"))
    );
    assert_eq!(centre_colour(&out), 0, "back to the scene camera");

    // A camera-bound marker would switch the camera at render time: the override wins and the
    // marker keeps its camera.
    ok!(
        "script.run",
        json!({"code": "C.scene.timeline_markers.new('m', {frame: 1}).camera = D.objects.get('CamB')"})
    );
    ok!(
        "render.frame",
        json!({"path": out, "frame": 1, "camera": "CamG"})
    );
    assert_eq!(centre_colour(&out), 1, "override beats the marker");
    let markers = ok!(
        "script.run",
        json!({"code": "return C.scene.timeline_markers.map(m => ({name: m.name, camera: m.camera ? m.camera.name : null}))"})
    );
    assert_eq!(
        markers["result"][0]["camera"], "CamB",
        "marker camera restored"
    );
    let marked = ok!("render.frame", json!({"path": out, "frame": 1}));
    assert_eq!(
        (&marked["camera"], &marked["camera_source"]),
        (&json!("CamB"), &json!("marker"))
    );
    assert_eq!(centre_colour(&out), 2, "the marker still switches cameras");

    // film_transparent renders this call with a transparent film and leaves the scene opaque; the
    // PNG's channels follow the scene's colour mode (RGBA by default), as stock's do.
    let png_colour_type = |path: &str| std::fs::read(path).unwrap()[25];
    ok!(
        "render.frame",
        json!({"path": out, "film_transparent": true})
    );
    assert_eq!(
        png_colour_type(&out),
        6,
        "the scene's RGBA with film_transparent"
    );
    let film = ok!(
        "script.run",
        json!({"code": "return C.scene.render.film_transparent"})
    );
    assert_eq!(film["result"], false, "film_transparent restored");
    ok!("render.frame", json!({"path": out}));
    assert_eq!(png_colour_type(&out), 6, "the scene's RGBA without it");

    let missing = call("render.frame", json!({"path": out, "camera": "Nope"})).unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    assert_eq!(missing.message, "Camera 'Nope' not found");
    let not_camera = call("render.frame", json!({"path": out, "camera": "G"})).unwrap_err();
    assert_eq!(not_camera.code, ErrorCode::ValidationError);

    // render.sequence reports what the frames rendered with.
    let seq = ok!(
        "render.sequence",
        json!({"frame_start": 1, "frame_end": 2, "out_dir": dir.join("seq").to_string_lossy(), "samples": 2, "percentage": 50})
    );
    assert_eq!(seq["engine"], "CYCLES");
    assert_eq!(seq["samples"], 2);
    assert_eq!(seq["resolution"], json!([32, 18, 50]));
    assert_eq!(seq["device"], "CPU");

    // device picks the processor for one Cycles render and restores the scene's own device.
    // (Admission is a daemon matter: that device CPU takes no GPU slot and never waits is
    // tested in ba-daemon's gpu_admission.)
    ok!(
        "script.run",
        json!({"code": "C.scene.cycles.device = 'GPU'"})
    );
    let cpu = ok!("render.frame", json!({"path": out, "device": "CPU"}));
    assert_eq!(cpu["device"], "CPU", "{cpu}");
    assert_eq!(cpu["warnings"], json!([]));
    let scene_device = ok!(
        "script.run",
        json!({"code": "return C.scene.cycles.device"})
    );
    assert_eq!(
        scene_device["result"], "GPU",
        "the scene's own device is restored"
    );
    let auto = ok!("render.frame", json!({"path": out, "device": "AUTO"}));
    assert_eq!(auto["device"], "CPU", "AUTO is this session's device");
    assert!(
        auto["warnings"][0]
            .as_str()
            .unwrap()
            .contains("GPU rendering is disabled"),
        "{auto}"
    );
    let seq = ok!(
        "render.sequence",
        json!({"frame_start": 1, "frame_end": 1, "out_dir": dir.join("seq-cpu").to_string_lossy(), "samples": 1, "device": "CPU"})
    );
    assert_eq!(seq["device"], "CPU", "{seq}");
    assert_eq!(
        ok!(
            "script.run",
            json!({"code": "return C.scene.cycles.device"})
        )["result"],
        "GPU"
    );

    // EEVEE accepts GPU, reaching the GPU-free session gate. CPU is still invalid.
    let gpu = call(
        "render.frame",
        json!({"path": out, "engine":"BLENDER_EEVEE", "device":"GPU"}),
    )
    .unwrap_err();
    assert_eq!(gpu.code, ErrorCode::InvalidState, "{gpu:?}");
    let eevee = call(
        "render.frame",
        json!({"path": out, "engine": "BLENDER_EEVEE", "device": "CPU"}),
    )
    .unwrap_err();
    assert_eq!(eevee.code, ErrorCode::ValidationError, "{eevee:?}");
    assert!(
        eevee.message.contains("device CPU applies to Cycles")
            && eevee
                .message
                .contains("BLENDER_EEVEE (the engine parameter)"),
        "{}",
        eevee.message
    );
    let preset = call(
        "render.frame",
        json!({"path": out, "preset": "eevee_fast", "device": "CPU"}),
    )
    .unwrap_err();
    assert!(
        preset.message.contains("BLENDER_EEVEE (preset eevee_fast)"),
        "{}",
        preset.message
    );
    let sheet = call(
        "render.contact_sheet",
        json!({"frames": [1], "preset": "workbench", "device": "CPU"}),
    )
    .unwrap_err();
    assert!(
        sheet
            .message
            .contains("BLENDER_WORKBENCH (preset workbench)"),
        "{}",
        sheet.message
    );
    let gpu = call("render.frame", json!({"path": out, "device": "GPU"})).unwrap_err();
    assert_eq!(gpu.code, ErrorCode::InvalidState, "{gpu:?}");
    assert!(gpu.message.contains("device GPU needs the GPU"), "{gpu:?}");
    assert!(
        gpu.fix_hint.as_deref().unwrap_or("").contains("gpu.reason"),
        "{gpu:?}"
    );
    assert_eq!(
        ok!(
            "script.run",
            json!({"code": "return C.scene.cycles.device"})
        )["result"],
        "GPU",
        "a refused device leaves the scene alone"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
