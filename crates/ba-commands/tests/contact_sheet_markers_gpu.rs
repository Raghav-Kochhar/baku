//! render.contact_sheet over camera-bound timeline markers (variant grids).
//!
//! GPU-backed, so #[ignore]d like the RS-11 suite. Run with:
//!
//! cargo test -p ba-commands --test contact_sheet_markers_gpu -- --ignored --test-threads=1

#![cfg(feature = "script")]

use ba_commands::handlers::render::handle_contact_sheet;
use ba_commands::{CommandContext, HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::json;

/// Two flat-coloured planes far apart, one camera above each, and markers that switch
/// scene.camera per frame: 1 = red, 2 = blue, 3 = red again.
const SCENE: &str = r#"
const sc = C.scene;
for (const o of [...D.objects]) D.objects.remove(o, {do_unlink: true});
const plane = (name, x, color) => {
  const me = D.meshes.new(name);
  me.from_pydata([[-6, -6, 0], [6, -6, 0], [6, 6, 0], [-6, 6, 0]], [], [[0, 1, 2, 3]]);
  const ob = D.objects.new(name, me);
  sc.collection.objects.link(ob);
  ob.location = [x, 0, 0];
  ob.color = color;
  return ob;
};
const cam = (name, x) => {
  const ob = D.objects.new(name, D.cameras.new(name));
  sc.collection.objects.link(ob);
  ob.location = [x, 0, 10];
  return ob;
};
plane("Red", 0, [1, 0, 0, 1]);
plane("Blue", 100, [0, 0, 1, 1]);
const red = cam("CamRed", 0), blue = cam("CamBlue", 100);
sc.camera = red;
for (const [frame, name, ob] of [[1, "red cam", red], [2, "blue cam", blue], [3, "back to red", red]]) {
  sc.timeline_markers.new(name, {frame: frame}).camera = ob;
}
sc.display.shading.light = "FLAT";
sc.display.shading.color_type = "OBJECT";
sc.view_settings.view_transform = "Standard";
sc.frame_start = 1;
sc.frame_end = 3;
"#;

#[test]
#[ignore = "needs GPU"]
fn contact_sheet_tiles_follow_camera_markers_and_label_from_markers() {
    let eng = BlenderEngine::init_default(true).expect("ba_init(GPU) failed");
    eng.file_reset(320, 180, 1, 24).expect("file_reset");

    let out_dir = std::env::temp_dir().join("opencode/contact-sheet-markers");
    std::fs::create_dir_all(&out_dir).unwrap();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("contact-sheet-markers");
    let mut cfg = BaConfig::default();
    let handlers = HandlerRegistry::new();
    handlers
        .dispatch(
            "script.run",
            &json!({"code": SCENE}),
            &eng,
            &mut state,
            &mut cfg,
            &specs,
        )
        .expect("scene setup");
    let names = handlers.names();
    let mut ctx = CommandContext {
        engine: &eng,
        state: &mut state,
        config: &mut cfg,
        registry: &specs,
        registered_commands: &names,
    };

    let out = out_dir.join("markers.png");
    let sheet = handle_contact_sheet(
        &mut ctx,
        &json!({
            "frames": [1, 2, 3], "cols": 3, "tile_width": 160, "tile_height": 90,
            "gutter": 2, "preset": "workbench", "samples": 1,
            "labels_from_markers": true, "title": "Camera markers",
            "path": out.to_string_lossy()
        }),
    )
    .expect("render.contact_sheet failed");
    assert_eq!(
        sheet["labels"],
        json!(["red cam", "blue cam", "back to red"])
    );
    assert_eq!(sheet["title"], "Camera markers");
    let scale = sheet["label_scale"].as_u64().unwrap() as u32;
    let header = ba_imaging::title_strip_height(Some("Camera markers"), scale);
    assert_eq!(sheet["width"], 3 * 160 + 4 * 2);
    assert_eq!(sheet["label_position"], "above");
    let band = ba_imaging::label_band_height(ba_imaging::LabelPosition::Above, scale);
    assert_eq!(sheet["height"], header + band + 90 + 2 * 2);

    // Each tile shows its own marker camera: sample below the label strip.
    let img = image::open(&out).expect("open sheet").to_rgb8();
    let expect = ["red", "blue", "red"];
    for (i, want) in expect.iter().enumerate() {
        let x = 2 + i as u32 * 162 + 80;
        let y = header + band + 2 + 70;
        let [r, g, b] = img.get_pixel(x, y).0;
        let got = if r > 150 && b < 80 && g < 80 {
            "red"
        } else if b > 150 && r < 80 && g < 80 {
            "blue"
        } else {
            "other"
        };
        assert_eq!(got, *want, "tile {i} pixel {:?}", [r, g, b]);
    }

    // label_position "above": labels get their own band, the tile's top rows stay visible.
    let above_out = out_dir.join("above.png");
    let above = handle_contact_sheet(
        &mut ctx,
        &json!({
            "frames": [1, 2], "cols": 2, "tile_width": 160, "tile_height": 90,
            "gutter": 2, "preset": "workbench", "samples": 1,
            "labels": ["a", "b"], "label_scale": 2, "label_position": "above",
            "path": above_out.to_string_lossy()
        }),
    )
    .expect("label_position above failed");
    assert_eq!(above["label_position"], "above");
    assert_eq!(above["labels"], json!(["a", "b"]));
    let band = ba_imaging::label_band_height(ba_imaging::LabelPosition::Above, 2);
    assert_eq!(above["height"], band + 90 + 2 * 2);
    let img = image::open(&above_out).expect("open above sheet").to_rgb8();
    for (i, want_red) in [true, false].into_iter().enumerate() {
        // First tile row, left edge: covered by the strip with "over", visible here.
        let [r, _, b] = img.get_pixel(2 + i as u32 * 162 + 1, 2 + band).0;
        assert_eq!(r > 150 && b < 80, want_red, "tile {i} top row");
        assert_eq!(b > 150 && r < 80, !want_red, "tile {i} top row");
    }
    let bad = handle_contact_sheet(
        &mut ctx,
        &json!({"frames": [1], "label_position": "below", "preset": "workbench"}),
    )
    .unwrap_err();
    assert_eq!(bad.code, ba_protocol::ErrorCode::ValidationError);

    // Explicit labels override markers; camera switching is unchanged.
    let explicit = handle_contact_sheet(
        &mut ctx,
        &json!({
            "count": 3, "tile_width": 160, "tile_height": 90, "preset": "workbench",
            "labels": ["18mm wide", "35mm f/2.8 h=0.9m 30°", ""],
            "labels_from_markers": true,
            "path": out_dir.join("explicit.png").to_string_lossy()
        }),
    )
    .expect("explicit labels failed");
    assert_eq!(
        explicit["labels"],
        json!(["18mm wide", "35mm f/2.8 h=0.9m 30°", "F003"])
    );

    let mismatch = handle_contact_sheet(
        &mut ctx,
        &json!({"frames": [1, 2], "labels": ["only one"], "preset": "workbench"}),
    )
    .unwrap_err();
    assert_eq!(mismatch.code, ba_protocol::ErrorCode::ValidationError);
    assert!(mismatch.fix_hint.unwrap().contains("exactly 2"));
}
