//! RS-11 render tests.
//!
//! The GPU-backed end-to-end suite is #[ignore]d while the RTX 5090 is reserved for model
//! training. Run it after training with:
//!
//! cargo test -p ba-commands --test rs11_render_fast -- --ignored --test-threads=1
//!
//! Non-render verification (PNG/TGA codecs, contact-sheet tiling,
//! parameter validation and the CPU-only scene-format guard) lives in the render handler's
//! unit tests and never touches the GPU.

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::{Value, json};

/// Optional external .blend (`BA_TEST_SCENE`) for checks on a larger scene of your own.
fn test_scene() -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(std::env::var_os("BA_TEST_SCENE")?);
    path.is_file().then_some(path)
}

#[test]
#[ignore = "needs GPU; run after training"]
fn rs11_gpu_render_suite() {
    let eng = BlenderEngine::init_default(true).expect("ba_init(GPU) failed");
    // The factory startup scene (cube, light, camera), or BA_TEST_SCENE when set.
    if let Some(scene) = test_scene() {
        let objects = eng.file_open(&scene).expect("open BA_TEST_SCENE");
        assert!(objects > 0, "BA_TEST_SCENE has no objects");
    }

    let out_dir = std::env::temp_dir().join("ba-rs11-gpu");
    std::fs::create_dir_all(&out_dir).unwrap();
    let p = |name: &str| out_dir.join(name).to_string_lossy().into_owned();

    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("rs11-gpu-suite");
    let mut cfg = BaConfig::default();
    let mut ok = |cmd: &str, params: Value| -> Value {
        handlers
            .dispatch(cmd, &params, &eng, &mut state, &mut cfg, &specs)
            .unwrap_or_else(|e| panic!("{cmd} {params} failed: {e:?}"))
    };

    // One warm EEVEE scene: all three preview modes on the 320x180 frame.
    let workbench = ok(
        "render.frame",
        json!({
            "preset": "workbench", "frame": 15, "width": 320, "height": 180,
            "samples": 1, "path": p("preview_workbench.png")
        }),
    );
    assert_eq!(workbench["width"], 320);
    assert_eq!(workbench["height"], 180);
    assert_eq!(
        workbench["stats"]["is_blank"], false,
        "workbench preview is blank"
    );
    assert_eq!(
        std::fs::read(workbench["preview"]["path"].as_str().unwrap()).unwrap(),
        std::fs::read(workbench["path"].as_str().unwrap()).unwrap()
    );

    let eevee_fast = ok(
        "render.frame",
        json!({
            "preset": "eevee_fast", "frame": 15, "width": 320, "height": 180,
            "samples": 4, "path": p("preview_eevee_fast.png")
        }),
    );
    assert_eq!(
        eevee_fast["stats"]["is_blank"], false,
        "EEVEE fast preview is blank"
    );

    let eevee_full = ok(
        "render.frame",
        json!({
            "preset": "eevee_full", "frame": 15, "width": 320, "height": 180,
            "samples": 4, "path": p("preview_eevee_full.png")
        }),
    );
    assert_eq!(
        eevee_full["stats"]["is_blank"], false,
        "EEVEE full preview is blank"
    );

    eprintln!(
        "RS11_BENCH scene_320x180 workbench_ms={} eevee_fast_ms={} eevee_full_ms={}",
        workbench["render_ms"], eevee_fast["render_ms"], eevee_full["render_ms"]
    );
    assert!(
        workbench["render_ms"].as_f64().unwrap() < 1000.0,
        "workbench preview unexpectedly slow"
    );

    // render.frame: tiny PNG (160x90) plus a JPEG variant.
    let frame = ok(
        "render.frame",
        json!({
            "frame": 15, "width": 160, "height": 90, "percentage": 100, "samples": 2,
            "engine": "BLENDER_EEVEE", "path": p("frame.png")
        }),
    );
    assert_eq!(frame["file_format"], "PNG");
    assert_eq!(frame["stats"]["is_blank"], false);
    assert_eq!(frame["width"], 160);

    let jpeg = ok(
        "render.frame",
        json!({
            "frame": 15, "width": 160, "height": 90, "samples": 2,
            "engine": "BLENDER_EEVEE", "device": "GPU",
            "file_format": "JPEG", "path": p("frame_jpeg")
        }),
    );
    assert_eq!(jpeg["file_format"], "JPEG");
    assert_eq!(jpeg["device"], "GPU");
    assert!(std::path::Path::new(jpeg["path"].as_str().unwrap()).is_file());
    assert_eq!(jpeg["preview"]["mime"], "image/jpeg");

    // Contact sheet: six uniform stepped frames -> ONE ba_render_anim call.
    let sheet = ok(
        "render.contact_sheet",
        json!({
            "count": 6, "frame_start": 1, "frame_end": 11, "detail": true,
            "tile_width": 320, "tile_height": 180, "samples": 2,
            "preset": "eevee_fast", "path": p("sheet.png")
        }),
    );
    assert_eq!(sheet["render_mode"], "anim");
    assert_eq!(sheet["frames"], json!([1, 3, 5, 7, 9, 11]));
    assert_eq!(sheet["anim_frames_rendered"], 6);
    assert_eq!(sheet["cols"], 3);
    assert_eq!(sheet["rows"], 2);
    assert_eq!(sheet["width"], 968);
    assert_eq!(sheet["height"], 410);
    assert_eq!(sheet["stats"]["is_blank"], false);

    // Non-uniform key frames still use one anim call when the gcd stays tight.
    let gcd_sheet = ok(
        "render.contact_sheet",
        json!({
            "frames": [1, 2, 4], "detail": true,
            "tile_width": 160, "tile_height": 90, "samples": 1,
            "preset": "workbench", "path": p("sheet_gcd.png")
        }),
    );
    assert_eq!(gcd_sheet["render_mode"], "anim");
    assert_eq!(gcd_sheet["frames"], json!([1, 2, 4]));

    // Sequence: four stepped frames in one chunk -> ONE ba_render_anim call.
    eng.rna_set_str("scene.render.engine", "BLENDER_WORKBENCH")
        .expect("scene engine");
    let seq = ok(
        "render.sequence",
        json!({
            "frame_start": 1, "frame_end": 7, "frame_step": 2,
            "out_dir": p("seq"), "chunk_size": 4, "detail": true,
            "width": 160, "height": 90, "samples": 2
        }),
    );
    assert_eq!(seq["frames_rendered"], 4);
    assert_eq!(seq["chunks"].as_array().unwrap().len(), 1);
    assert_eq!(seq["chunks"][0]["frame_start"], 1);
    assert_eq!(seq["chunks"][0]["frame_end"], 7);

    let seq_mp4 = ok(
        "render.sequence",
        json!({
            "frame_start": 1, "frame_end": 5, "frame_step": 2,
            "out_dir": p("seq_mp4"), "chunk_size": 3,
            "width": 160, "height": 90, "samples": 1,
            "encode_mp4": "sequence.mp4", "fps": 12
        }),
    );
    let video = seq_mp4["video_path"].as_str().expect("no video_path");
    assert!(std::path::Path::new(video).is_file());
    assert!(std::fs::metadata(video).unwrap().len() > 0);

    eprintln!(
        "RS11_BENCH contact_sheet_6x320x180 total_ms={} frame_ms={} compose_ms={}",
        sheet["elapsed_ms"], sheet["frame_ms"], sheet["compose_ms"]
    );
    eprintln!(
        "RS11_BENCH sequence_4x160x90 total_ms={} chunk_ms={}",
        seq["elapsed_ms"], seq["chunks"][0]["elapsed_ms"]
    );

    // Cycles on the session's compute device (resolved at start) proves GPU rendering
    // end-to-end; scene.cycles.device is what selects it.
    let cycles_frame = ok(
        "render.frame",
        json!({
            "frame": 15, "width": 160, "height": 90, "percentage": 100, "samples": 2,
            "engine": "CYCLES", "path": p("cycles_optix.png")
        }),
    );
    assert_eq!(
        cycles_frame["stats"]["is_blank"], false,
        "Cycles OptiX frame is blank"
    );
    eprintln!(
        "RS11_BENCH cycles_optix_160x90_ms={}",
        cycles_frame["render_ms"]
    );

    let _ = std::fs::remove_dir_all(&out_dir);
}
