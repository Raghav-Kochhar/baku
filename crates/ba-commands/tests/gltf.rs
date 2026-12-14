//! Native glTF export regression scenes and the interchange contract tests for the
//! failure modes the independent review found (M6): KTX2 textures with a fallback, the
//! order-preserving meshopt LINES stream, Draco and opaque \`extras\`, CUBICSPLINE bone
//! tangents, per-node morph weights, multi-component nodes, texture colorspace roles,
//! \`KHR_materials_variants\` in stock Blender, and the export options that used to be
//! accepted and ignored. Set BA_GLTF_TEST_DIR to keep the pairs for tools/gltf/validate.cjs;
//! the stock Blender 5.4 oracle (\`BA_STOCK_BLENDER\`) is a separate process, because this lib
//! carries no Python interpreter to run the add-on in-process.
#![cfg(feature = "script")]

use ba_commands::{
    CommandContext, HandlerRegistry, SessionState,
    handlers::{asset, script},
};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::{BlenderEngine, shared_engine};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

fn make_ctx<'a>(
    engine: &'a BlenderEngine,
    state: &'a mut SessionState,
    cfg: &'a mut BaConfig,
    specs: &'a SpecRegistry,
    names: &'a [String],
) -> CommandContext<'a> {
    CommandContext {
        engine,
        state,
        config: cfg,
        registry: specs,
        registered_commands: names,
    }
}

/// The pinned stock Blender 5.4 oracle: \`BA_STOCK_BLENDER\`, default \`~/opt/blender/blender\`.
/// The version is checked, not assumed: a different Blender would change the add-on's defaults.
fn stock_blender() -> PathBuf {
    let stock = std::env::var_os("BA_STOCK_BLENDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("opt/blender/blender")
        });
    assert!(
        stock.is_file(),
        "stock Blender 5.4 not found at {} (set BA_STOCK_BLENDER)",
        stock.display()
    );
    let version = Command::new(&stock)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .env_remove("BAKU_LIB_DIR")
        .arg("--version")
        .output()
        .expect("run stock Blender --version");
    let text = String::from_utf8_lossy(&version.stdout);
    assert!(
        version.status.success() && text.contains("Blender 5.4"),
        "stock Blender at {} is not the pinned 5.4 oracle: {text}",
        stock.display()
    );
    stock
}

/// Run stock Blender 5.4 in its own clean process: no candidate library on any loader path, no
/// Baku datafiles, and no inherited Blender resource overrides. Opening \`blend\` first then runs
/// \`py\`. Returns stdout and stderr together.
fn stock_python(stock: &Path, blend: Option<&Path>, py: &str) -> String {
    let mut command = Command::new(stock);
    for key in [
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "BAKU_LIB_DIR",
        "BLENDER_SYSTEM_RESOURCES",
        "BLENDER_SYSTEM_SCRIPTS",
        "BLENDER_SYSTEM_DATAFILES",
        "OCIO",
    ] {
        command.env_remove(key);
    }
    command.args(["-b", "--factory-startup"]);
    // The .blend is positional and must come before --python-expr: Blender runs the arguments
    // in order, so the expression would otherwise export the startup scene instead.
    if let Some(blend) = blend {
        command.arg(blend);
    }
    command.args(["--python-exit-code", "1", "--python-expr", py]);
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("spawn stock Blender: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "stock Blender failed: {text}\n--- python ---\n{py}"
    );
    text
}

/// Stock Blender's Python glTF exporter for the scene saved at \`blend\`: the operator's own
/// keyword interface with the options as JSON, so the oracle runs the add-on, not a copy of it.
fn stock_export_gltf(stock: &Path, blend: &Path, output: &Path, options: &Value) {
    let mut options = options.clone();
    options["filepath"] = json!(output.to_string_lossy());
    let literal = serde_json::to_string(&options.to_string()).unwrap();
    let py = format!("import bpy, json\nbpy.ops.export_scene.gltf(**json.loads({literal}))");
    stock_python(stock, Some(blend), &py);
    assert!(
        output.is_file(),
        "stock glTF export wrote no {}",
        output.display()
    );
}

fn save_blend(engine: &BlenderEngine, path: &Path) {
    engine
        .file_save(path, false, false)
        .unwrap_or_else(|e| panic!("save {}: {}", path.display(), e.message));
}

/// The JSON chunk of a GLB, or a .gltf file's own text.
fn gltf_json(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    if path.extension().and_then(|s| s.to_str()) == Some("glb") {
        assert_eq!(&bytes[..4], b"glTF", "{}: GLB magic", path.display());
        let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        serde_json::from_slice(&bytes[20..20 + len])
            .unwrap_or_else(|e| panic!("{}: JSON chunk: {e}", path.display()))
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}

fn glb_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// A binary buffer read into the file's own bytes: \`uri\` is a file beside the document, so no
/// data URI encoding is involved.
fn pad(bin: &mut Vec<u8>) {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
}

fn push_f32(bin: &mut Vec<u8>, values: &[f32]) -> (usize, usize) {
    pad(bin);
    let offset = bin.len();
    for value in values {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    (offset, values.len() * 4)
}

fn push_u16(bin: &mut Vec<u8>, values: &[u16]) -> (usize, usize) {
    pad(bin);
    let offset = bin.len();
    for value in values {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    (offset, values.len() * 2)
}

/// Write one self-contained triangle fixture with a sidecar buffer and its JSON document.
fn write_document(dir: &Path, name: &str, mut doc: Value, bin: Vec<u8>) -> PathBuf {
    let gltf = dir.join(format!("{name}.gltf"));
    std::fs::write(dir.join(format!("{name}.bin")), &bin).unwrap();
    doc["buffers"] = json!([{"uri": format!("{name}.bin"), "byteLength": bin.len()}]);
    std::fs::write(&gltf, serde_json::to_vec(&doc).unwrap()).unwrap();
    gltf
}

/// Import a document through the public entry point.
fn import(ctx: &mut CommandContext<'_>, path: &Path) -> Result<Value, ba_protocol::CommandError> {
    asset::handle_import(ctx, &json!({"path": path}))
}

fn script_json(ctx: &mut CommandContext<'_>, code: &str) -> Value {
    script::handle_run(ctx, &json!({"code": code}))
        .unwrap_or_else(|e| panic!("script failed: {e:?}"))["result"]
        .clone()
}

/// Run the old scene-corpus comparison against the separate stock exporter.
#[test]
fn gltf_scenes() {
    shared_engine(|engine| {
        let stock = stock_blender();
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf");
        let mut cfg = BaConfig::default();
        let dir = std::env::var_os("BA_GLTF_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::temp_dir().join(format!("ba-gltf-{}", std::process::id()))
            });
        std::fs::create_dir_all(&dir).unwrap();
        let reps: usize = std::env::var("BA_GLTF_REPS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);
        for (name, code) in [
            (
                "hierarchy",
                include_str!("../../../tools/gltf/hierarchy.js"),
            ),
            ("bind", include_str!("../../../tools/gltf/bind.js")),
            (
                "materials",
                include_str!("../../../tools/gltf/materials.js"),
            ),
            ("texture", include_str!("../../../tools/gltf/texture.js")),
            ("packed", include_str!("../../../tools/gltf/packed.js")),
            ("modifier", include_str!("../../../tools/gltf/modifier.js")),
            ("morph", include_str!("../../../tools/gltf/morph.js")),
        ] {
            let apply = name != "morph";
            engine.file_reset(320, 180, 4, 24).unwrap();
            script::handle_run(
                &mut make_ctx(engine, &mut state, &mut cfg, &specs, &names),
                &json!({"code":code}),
            )
            .unwrap_or_else(|e| panic!("{name} setup: {e:?}"));
            // The stock exporter opens the scene this session saved: the candidate's lib has no
            // Python, so the oracle is a separate pinned Blender process with a clean environment.
            let source_blend = dir.join(format!("{name}.blend"));
            save_blend(engine, &source_blend);
            for ext in ["glb", "gltf"] {
                let output = dir.join(format!("{name}.native.{ext}"));
                let reference = dir.join(format!("{name}.python.{ext}"));
                let fmt = if ext == "glb" { "GLB" } else { "GLTF" };
                let params = json!({"path":output,"format":fmt,"apply_modifiers":apply});
                let options = json!({
                    "export_format":if ext=="glb" {"GLB"} else {"GLTF_SEPARATE"},
                    "export_apply":apply,
                    "export_cameras":true,
                    "export_lights":true,
                    "export_tangents":true
                });
                let mut native = vec![];
                let mut python = vec![];
                for i in 0..if ext == "glb" { reps } else { 1 } {
                    for is_python in [i % 2 == 0, i % 2 != 0] {
                        if is_python {
                            if reference.exists() {
                                std::fs::remove_file(&reference).unwrap();
                            }
                            let start = Instant::now();
                            stock_export_gltf(&stock, &source_blend, &reference, &options);
                            python.push(start.elapsed().as_secs_f64() * 1000.);
                            assert!(reference.is_file());
                        } else {
                            let start = Instant::now();
                            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                            let result = asset::handle_export(&mut ctx, &params)
                                .unwrap_or_else(|e| panic!("{name} native: {e:?}"));
                            native.push(start.elapsed().as_secs_f64() * 1000.);
                            assert!(
                                ba_spec::validate_params(
                                    &result,
                                    &specs.get("asset.export").unwrap().result_schema
                                )
                                .is_empty(),
                                "{result}"
                            );
                            let bytes = std::fs::read(&output).unwrap();
                            assert_eq!(result["bytes"], bytes.len());
                            let value = gltf_json(&output);
                            assert!(
                                value["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
                                    .is_number()
                            );
                            match name {
                                "bind" => {
                                    assert_eq!(
                                        value["skins"][0]["joints"].as_array().unwrap().len(),
                                        2
                                    );
                                    assert!(value["animations"][0]["channels"].is_array());
                                }
                                "morph" => {
                                    assert!(
                                        value["meshes"][0]["primitives"][0]["targets"].is_array()
                                    )
                                }
                                "texture" => assert!(value["images"].is_array()),
                                "hierarchy" => {
                                    assert!(value["cameras"].is_array());
                                    assert!(
                                        value["extensions"]["KHR_lights_punctual"]["lights"]
                                            .is_array()
                                    );
                                    assert!(value["meshes"][0]["primitives"][0]["attributes"]
                                        ["COLOR_0"]
                                        .is_number());
                                }
                                _ => {}
                            }
                        }
                    }
                }
                for (mode, ext_name) in [
                    ("draco", "KHR_draco_mesh_compression"),
                    ("meshopt", "EXT_meshopt_compression"),
                ] {
                    let compressed = dir.join(format!("{name}.{mode}.{ext}"));
                    let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                    asset::handle_export(
                        &mut ctx,
                        &json!({"path":compressed,"gltf_compression":mode,"apply_modifiers":apply}),
                    )
                    .unwrap();
                    let bytes = std::fs::read(&compressed).unwrap();
                    assert!(
                        bytes
                            .windows(ext_name.len())
                            .any(|s| s == ext_name.as_bytes()),
                        "{mode} was not written"
                    );
                    if ext == "glb" && name == "modifier" {
                        assert!((bytes.len() as u64) < std::fs::metadata(&output).unwrap().len());
                    }
                }
                eprintln!("{name}.{ext} ms native={native:?} python={python:?}");
            }
        }
        // A nested export must not discard the caller's RNA handles. Exercise explicit selection,
        // clipped animation, and the sub-frame on return.
        let nested = dir.join("selected.native.glb");
        let code = r#"
        const ob=C.scene.objects.get("MorphCube");
        const action=ob.animation_data.action;
        ob.select_set(true);
        C.scene.frame_set(4,{subframe:0.25});
        const result=await ba.asset.export({
            path:params.path,selected_only:true,frame_start:3,frame_end:6,apply_modifiers:false
        });
        return [ob.name,ob.select_get(),C.scene.frame_current,C.scene.frame_subframe,
                action.name,ob.animation_data.action.name,result.objects];
    "#;
        let result = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script::handle_run(&mut ctx, &json!({"code":code,"params":{"path":nested}})).unwrap()
        };
        assert_eq!(
            result["result"],
            json!(["MorphCube", true, 4, 0.25, "Morph", "Morph", ["MorphCube"]])
        );
        let value = gltf_json(&nested);
        let times = value["animations"][0]["samplers"][0]["input"]
            .as_u64()
            .unwrap() as usize;
        assert_eq!(value["accessors"][times]["count"], 4);
        // The same clipped, selected export by the stock add-on, from the scene the session has
        // now (selection and sub-frame included): a separate process, saved first.
        let selected_blend = dir.join("selected.blend");
        save_blend(engine, &selected_blend);
        let options = json!({"export_format":"GLB","export_frame_range":true,"use_selection":true,
            "export_tangents":true});
        stock_export_gltf(
            &stock,
            &selected_blend,
            &dir.join("selected.python.glb"),
            &options,
        );
        assert!(dir.join("selected.python.glb").is_file());
        // Decode each format through the public entry points, including the upstream codecs, then
        // re-export to a fresh GLB for external validation.
        for name in [
            "hierarchy",
            "bind",
            "materials",
            "texture",
            "packed",
            "modifier",
            "morph",
        ] {
            for codec in ["native", "meshopt", "draco"] {
                for ext in ["glb", "gltf"] {
                    engine.file_reset(320, 180, 4, 24).unwrap();
                    let source = dir.join(format!("{name}.{codec}.{ext}"));
                    let script = match codec {
                        "meshopt" => {
                            "return (await ba.asset.load({path:params.path})).loaded_count;"
                        }
                        "draco" => {
                            "const status=await bpy.ops.import_scene.gltf({filepath:params.path});return status.includes('FINISHED')?C.scene.objects.length:0;"
                        }
                        _ => "return (await ba.asset.import({path:params.path})).loaded_count;",
                    };
                    let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                    let result = script::handle_run(
                        &mut ctx,
                        &json!({"code":script,"params":{"path":source}}),
                    )
                    .unwrap_or_else(|e| panic!("{}: {e:?}", source.display()));
                    assert!(
                        result["result"].as_u64().unwrap_or_default() > 0,
                        "{result}"
                    );
                    let out = dir.join(format!("{name}.{codec}.{ext}.roundtrip.glb"));
                    asset::handle_export(&mut ctx, &json!({"path":out,"apply_modifiers":false}))
                        .unwrap();
                    let value = gltf_json(&out);
                    assert!(
                        value["meshes"][0]["primitives"][0]["attributes"]["POSITION"].is_number()
                    );
                    if name == "bind" {
                        assert!(value["skins"].is_array());
                    }
                    if name == "morph" {
                        assert!(value["animations"].is_array());
                    }
                }
            }
        }
        // Fail after creating an object, a material and a mesh. Check the original IDs directly,
        // outside script.run's own undo mechanism.
        let before = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                "return [D.objects.length,D.materials.length,D.meshes.length,C.active_object?.name,C.scene.frame_current];",
            )
        };
        let bad = dir.join("malformed.gltf");
        for file in [
            json!({"asset":{"version":"2.0"},"nodes":[{"name":"Partial"},{"mesh":0}],"materials":[{"name":"Partial"}],"meshes":[{"primitives":[{"attributes":{"POSITION":42}}]}]}),
            json!({"asset":{"version":"2.0"},"extensionsRequired":["EXT_unknown"],"extensionsUsed":["EXT_unknown"]}),
            json!({"asset":{"version":"2.0"},"nodes":[{"children":[0]}]}),
        ] {
            std::fs::write(&bad, serde_json::to_vec(&file).unwrap()).unwrap();
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &bad).unwrap_err();
            let after = {
                let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
                script_json(
                    &mut ctx,
                    "return [D.objects.length,D.materials.length,D.meshes.length,C.active_object?.name,C.scene.frame_current];",
                )
            };
            assert_eq!(after, before);
        }
        std::fs::remove_file(&bad).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            assert!(import(&mut ctx, &dir.join("hierarchy.native.glb")).is_ok());
        }
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            std::fs::remove_dir_all(dir).unwrap();
        }
    });
}

/// This is a separate gate because it needs the pinned, LFS-hydrated
/// upstream checkouts, stock Blender and the native example binary.
#[test]
#[ignore = "see tools/gltf/upstream/README.md for required upstream checkouts"]
fn upstream_gltf() {
    let runner = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/gltf/upstream/run.py");
    let out = std::env::var_os("BA_GLTF_UPSTREAM_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("ba-upstream-gltf-{}", std::process::id()))
        });
    let status = std::process::Command::new("python3")
        .arg(runner)
        .arg(&out)
        .status()
        .expect("run upstream Blender and Khronos tests");
    assert!(
        status.success(),
        "upstream glTF parity failed; see {}",
        out.display()
    );
}

/// The KTX2 bridge is part of the lib and must round-trip a texture: export the scene's generated
/// images as KTX2 (\`export_image_format: KTX2\`), check the document really carries BasisU data,
/// and import it back through the public reader. Then an optional corrupt KTX2 must fall back to
/// the ordinary image with a warning, while a *required* one must fail before the scene is touched.
#[test]
fn ktx2_roundtrip_and_fallback() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-ktx");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-ktx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script::handle_run(
                &mut ctx,
                &json!({"code": include_str!("../../../tools/gltf/texture.js")}),
            )
            .unwrap();
        }
        let ktx_glb = dir.join("texture.ktx2.glb");
        let exported = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "return await bpy.ops.export_scene.gltf({{filepath: {:?}, export_format: 'GLB', export_apply: false, export_image_format: 'KTX2'}});",
                    ktx_glb
                ),
            )
        };
        assert!(
            exported
                .as_array()
                .is_some_and(|status| status.iter().any(|s| s.as_str() == Some("FINISHED"))),
            "KTX2 export did not finish: {exported}"
        );
        let value = gltf_json(&ktx_glb);
        let used = value["extensionsUsed"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            used.iter()
                .any(|name| name.as_str() == Some("KHR_texture_basisu")),
            "KTX2 export wrote no KHR_texture_basisu: {value}"
        );
        let images = value["images"].as_array().cloned().unwrap_or_default();
        assert!(!images.is_empty(), "no images exported: {value}");
        for image in &images {
            assert_eq!(
                image["mimeType"], "image/ktx2",
                "KTX2 export kept a non-KTX2 image: {image}"
            );
        }
        let bytes = glb_bytes(&ktx_glb);
        assert!(
            bytes.windows(12).any(|w| w == b"\xABKTX 20\xBB\r\n\x1A\n"),
            "no KTX2 signature in the GLB"
        );

        // Decode it back: the bridge decodes the BasisU textures and the scene loads.
        engine.file_reset(64, 64, 4, 24).unwrap();
        let loaded = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &ktx_glb).unwrap_or_else(|e| panic!("KTX2 import: {e:?}"))
        };
        assert!(
            loaded["loaded_count"].as_u64().unwrap_or(0) >= 1,
            "{loaded}"
        );
        let sizes = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                "return [...D.images].map((img) => [img.name, img.size[0], img.size[1]]);",
            )
        };
        let images = sizes.as_array().cloned().unwrap_or_default();
        assert!(!images.is_empty(), "KTX2 import created no image: {sizes}");
        for image in &images {
            assert!(
                image[1].as_u64().unwrap_or(0) > 0 && image[2].as_u64().unwrap_or(0) > 0,
                "decoded KTX2 image has no pixels: {image}"
            );
        }

        // A document with an optional BasisU texture that cannot decode: the ordinary image is
        // used and the reason is a warning, not a failed import.
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 2, |x, y| {
            image::Rgba([x as u8 * 120, y as u8 * 120, 40, 255])
        }))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        std::fs::write(dir.join("tex.png"), &png).unwrap();
        std::fs::write(dir.join("corrupt.ktx2"), b"not a ktx2 texture").unwrap();
        let fallback = |required: bool| {
            let mut value = json!({
                "asset": {"version": "2.0"},
                "images": [{"uri": "tex.png"}, {"uri": "corrupt.ktx2"}],
                "textures": [{
                    "source": 0,
                    "extensions": {"KHR_texture_basisu": {"source": 1}}
                }],
                "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
                "meshes": [{"primitives": [{
                    "attributes": {"POSITION": 0},
                    "material": 0
                }]}],
                "nodes": [{"mesh": 0, "name": "Fallback"}],
                "scenes": [{"nodes": [0]}],
                "accessors": [{
                    "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                    "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]
                }],
                "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
                "buffers": [{"uri": "fallback.bin", "byteLength": 36}],
                "extensionsUsed": ["KHR_texture_basisu"]
            });
            if required {
                value["extensionsRequired"] = json!(["KHR_texture_basisu"]);
            }
            value
        };
        let mut bin = Vec::new();
        push_f32(&mut bin, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let optional = write_document(&dir, "optional", fallback(false), bin.clone());
        engine.file_reset(64, 64, 4, 24).unwrap();
        let result = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &optional).unwrap_or_else(|e| panic!("optional BasisU: {e:?}"))
        };
        let warnings = result["warnings"].as_array().cloned().unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or_default().contains("fallback")),
            "no warning that the fallback image was used: {result}"
        );
        let names_seen = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(&mut ctx, "return [...D.images].map((img) => img.name);")
        };
        assert!(
            !serde_json::to_string(&names_seen)
                .unwrap()
                .contains("corrupt"),
            "the undecodable KTX2 became an image: {names_seen}"
        );

        let required = write_document(&dir, "required", fallback(true), bin);
        engine.file_reset(64, 64, 4, 24).unwrap();
        let error = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &required).unwrap_err()
        };
        let message = format!("{error:?}");
        assert!(
            message.contains("KTX") || message.contains("basisu"),
            "required KTX2 failure does not name the codec: {message}"
        );
        let objects = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(&mut ctx, "return D.objects.length;")
        };
        assert_eq!(objects, json!(0), "a required KTX2 failure left objects");

        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// Loose edges are an indexed LINES primitive. The triangle codec is allowed to rotate an index
/// triple, which once turned edge \`1-2\` into \`0-1\`; the export must keep element order for every
/// non-triangle topology, so every exact vertex pair survives a meshopt round trip.
#[test]
fn meshopt_loose_edges_preserve_exact_pairs() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-meshopt-lines");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-meshopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("Loose");
me.from_pydata(
  [[0,0,0],[10,0,0],[10,10,0],[20,0,0],[30,0,0],[30,30,0]],
  [[1,2],[0,3],[4,5]], []);
C.scene.collection.objects.link(D.objects.new("Loose", me));
return me.edges.length;
"#,
            );
        }
        let glb = dir.join("loose.meshopt.glb");
        let status = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "return await bpy.ops.export_scene.gltf({{filepath: {:?}, export_format: 'GLB', export_apply: false, use_mesh_edges: true, export_meshopt_compression_enable: true, export_meshopt_extension: 'EXT_meshopt_compression'}});",
                    glb
                ),
            )
        };
        assert!(
            status
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("FINISHED"))),
            "meshopt export did not finish: {status}"
        );
        let value = gltf_json(&glb);
        let primitive = value["meshes"][0]["primitives"]
            .as_array()
            .and_then(|primitives| primitives.iter().find(|p| p["mode"] == json!(1)))
            .unwrap_or_else(|| panic!("no LINES primitive in {value}"));
        let index_accessor = primitive["indices"].as_u64().expect("LINES indices") as usize;
        let index_view = value["accessors"][index_accessor]["bufferView"]
            .as_u64()
            .expect("index accessor view") as usize;
        let compression =
            &value["bufferViews"][index_view]["extensions"]["EXT_meshopt_compression"];
        assert_eq!(
            compression["mode"],
            json!("INDICES"),
            "the LINES index view was not encoded with the order-preserving index stream: {compression}"
        );
        let used = value["extensionsUsed"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            used.iter()
                .any(|name| name.as_str() == Some("EXT_meshopt_compression")),
            "no EXT_meshopt_compression: {value}"
        );

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &glb).unwrap_or_else(|e| panic!("meshopt lines import: {e:?}"));
        }
        let edges = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.objects.get("Loose").data;
const round = (v) => (Math.round(v * 1000) / 1000).toFixed(3);
const out = [];
for (const e of me.edges) {
  const a = me.vertices[e.vertices[0]].co, b = me.vertices[e.vertices[1]].co;
  const pair = [[round(a[0]), round(a[1]), round(a[2])], [round(b[0]), round(b[1]), round(b[2])]];
  pair.sort((x, y) => x[0].localeCompare(y[0]) || x[1].localeCompare(y[1]) || x[2].localeCompare(y[2]));
  out.push(pair);
}
out.sort((x, y) => JSON.stringify(x).localeCompare(JSON.stringify(y)));
return out;
"#,
            )
        };
        let expected = json!([
            [["0.000", "0.000", "0.000"], ["20.000", "0.000", "0.000"]],
            [["10.000", "0.000", "0.000"], ["10.000", "10.000", "0.000"]],
            [["30.000", "0.000", "0.000"], ["30.000", "30.000", "0.000"]]
        ]);
        assert_eq!(
            edges, expected,
            "loose edge vertex pairs changed through the meshopt LINES stream"
        );
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// Draco rewrites buffer-view references in the document. Opaque \`extras\` payloads are not
/// references: a user property literally named \`bufferView\` must survive compression untouched.
#[test]
fn draco_preserves_extras_buffer_view() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-draco-extras");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-draco-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("Draco");
me.from_pydata([[-1,-1,0],[1,-1,0],[0,1,0]], [], [[0,1,2]]);
const ob = D.objects.new("Draco", me);
C.scene.collection.objects.link(ob);
ob["bufferView"] = "keep-me";
me["bufferView"] = "mesh-keep";
return 1;
"#,
            );
        }
        let glb = dir.join("extras.draco.glb");
        let status = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "return await bpy.ops.export_scene.gltf({{filepath: {:?}, export_format: 'GLB', export_apply: false, export_extras: true, export_draco_mesh_compression_enable: true}});",
                    glb
                ),
            )
        };
        assert!(
            status
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("FINISHED"))),
            "Draco export did not finish: {status}"
        );
        let value = gltf_json(&glb);
        let required = value["extensionsRequired"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            required
                .iter()
                .any(|name| name.as_str() == Some("KHR_draco_mesh_compression")),
            "Draco did not run: {value}"
        );
        let node = &value["nodes"][0];
        assert_eq!(
            node["extras"]["bufferView"],
            json!("keep-me"),
            "Draco rewrote an opaque extras payload: {node}"
        );
        let mesh = &value["meshes"][0];
        assert_eq!(
            mesh["extras"]["bufferView"],
            json!("mesh-keep"),
            "Draco rewrote a mesh extras payload: {mesh}"
        );

        // The compressed file still opens, with the property visible to a program.
        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &glb).unwrap_or_else(|e| panic!("Draco import: {e:?}"));
        }
        let kept = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                "return [D.objects.get('Draco')['bufferView'], D.meshes.get('Draco')['bufferView']];",
            )
        };
        assert_eq!(kept, json!(["keep-me", "mesh-keep"]));
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// A skinned bone at nonzero rest translation, animated with \`CUBICSPLINE\` and zero tangents:
/// a derivative is a direction in glTF space and takes only the linear part of the bone
/// conversion. Subtracting the rest translation from it would turn every zero tangent into a
/// nonzero one, curving a motion that must be a smooth zero-derivative ramp.
#[test]
fn cubic_spline_bone_keeps_zero_tangents() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-cubicspline");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-cubic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut bin = Vec::new();
        let (positions, positions_len) = push_f32(&mut bin, &[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let (joints, joints_len) = push_u16(&mut bin, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let (weights, weights_len) =
            push_f32(&mut bin, &[1., 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 0.]);
        let (ibm, ibm_len) = push_f32(
            &mut bin,
            &[
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., -2., 0., 0., 1.,
            ],
        );
        let (times, times_len) = push_f32(&mut bin, &[0., 2.]);
        // Two keys, each with in-tangent, value and out-tangent: all tangents zero.
        let (values, values_len) = push_f32(
            &mut bin,
            &[
                0., 0., 0., 2., 0., 0., 0., 0., 0., // key 0
                0., 0., 0., 2., 3., 0., 0., 0., 0., // key 1
            ],
        );
        let mut views = Vec::new();
        let mut accessors = Vec::new();
        let mut view = |offset: usize, len: usize| {
            views.push(json!({"buffer": 0, "byteOffset": offset, "byteLength": len}));
            views.len() - 1
        };
        let position_view = view(positions, positions_len);
        let joint_view = view(joints, joints_len);
        let weight_view = view(weights, weights_len);
        let ibm_view = view(ibm, ibm_len);
        let time_view = view(times, times_len);
        let value_view = view(values, values_len);
        accessors.push(json!({
            "bufferView": position_view, "componentType": 5126, "count": 3, "type": "VEC3",
            "min": [0., 0., 0.], "max": [1., 1., 0.]
        }));
        accessors.push(json!({
            "bufferView": joint_view, "componentType": 5123, "count": 3, "type": "VEC4"
        }));
        accessors.push(json!({
            "bufferView": weight_view, "componentType": 5126, "count": 3, "type": "VEC4"
        }));
        accessors.push(json!({
            "bufferView": ibm_view, "componentType": 5126, "count": 1, "type": "MAT4"
        }));
        accessors.push(json!({
            "bufferView": time_view, "componentType": 5126, "count": 2, "type": "SCALAR",
            "min": [0.], "max": [2.]
        }));
        accessors.push(json!({
            "bufferView": value_view, "componentType": 5126, "count": 6, "type": "VEC3"
        }));
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0, 2]}],
            "nodes": [
                {"name": "Rig", "children": [1]},
                {"name": "Bone", "translation": [2., 0., 0.]},
                {"name": "Skinned", "mesh": 0, "skin": 0}
            ],
            "skins": [{"joints": [1], "inverseBindMatrices": 3}],
            "meshes": [{"name": "Skinned", "primitives": [{
                "attributes": {"POSITION": 0, "JOINTS_0": 1, "WEIGHTS_0": 2}
            }]}],
            "animations": [{
                "name": "Cubic",
                "channels": [{"sampler": 0, "target": {"node": 1, "path": "translation"}}],
                "samplers": [{"input": 4, "output": 5, "interpolation": "CUBICSPLINE"}]
            }],
            "accessors": accessors,
            "bufferViews": views
        });
        let gltf = write_document(&dir, "cubic", doc, bin);

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &gltf).unwrap_or_else(|e| panic!("CUBICSPLINE import: {e:?}"));
        }
        let probe = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const arm = [...D.objects].find((ob) => ob.type === "ARMATURE");
const ad = arm.animation_data;
const curves = [];
for (const layer of ad.action.layers) {
  for (const strip of layer.strips) {
    for (const bag of strip.channelbags) {
      for (const fcurve of bag.fcurves) {
        curves.push({
          path: fcurve.data_path,
          index: fcurve.array_index,
          keys: [...fcurve.keyframe_points].map((k) => [
            k.co[0], k.co[1], k.handle_left[0], k.handle_left[1],
            k.handle_right[0], k.handle_right[1], k.interpolation
          ]),
        });
      }
    }
  }
}
C.scene.frame_set(12);
return {
  curves,
  location: [...arm.pose.bones[0].location],
  bone: arm.pose.bones[0].name,
  frame: C.scene.frame_current,
};
"#,
            )
        };
        assert_eq!(probe["frame"], json!(12));
        assert_eq!(probe["bone"], json!("Bone"));
        let curves = probe["curves"].as_array().cloned().unwrap_or_default();
        assert!(
            curves.len() >= 3,
            "the bone translation animation created no curves: {probe}"
        );
        let mut values = [0f64; 3];
        for curve in &curves {
            let index = curve["index"].as_u64().unwrap() as usize;
            let keys = curve["keys"].as_array().cloned().unwrap_or_default();
            assert_eq!(keys.len(), 2, "not two keys: {curve}");
            for key in &keys {
                let co = key[1].as_f64().unwrap();
                for handle in [key[3].as_f64().unwrap(), key[5].as_f64().unwrap()] {
                    assert!(
                        (handle - co).abs() <= 1e-4 * co.abs().max(1.0),
                        "zero CUBICSPLINE tangent became nonzero: co={co} handle={handle} in {curve}"
                    );
                }
                assert_eq!(key[6], json!("BEZIER"));
            }
            let first = keys[0][1].as_f64().unwrap();
            let last = keys[1][1].as_f64().unwrap();
            // Zero-tangent Hermite at t = 0.25 is 0.15625 of the way from first to last.
            values[index] = first + (last - first) * 0.15625;
        }
        let location = probe["location"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect::<Vec<_>>();
        for (axis, value) in values.iter().enumerate() {
            assert!(
                (location[axis] - value).abs() <= 1e-4 * value.abs().max(1.0),
                "frame 12 axis {axis}: pose {} vs zero-tangent Hermite {value} (curves {:?})",
                location[axis],
                probe["curves"]
            );
        }
        assert!(
            values.iter().any(|value| value.abs() > 0.4),
            "the movement itself is missing: {values:?}"
        );
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// The importer used to read only mesh weights, treat a node as one component, and cache images by
/// index alone. Two nodes sharing a morph mesh must keep their own weights, a mesh+camera node
/// must keep both components, and one image reused as base color and normal must keep both roles'
/// colorspaces.
#[test]
fn per_node_weights_multi_component_and_colorspace() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-nodes");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-nodes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 2, |x, y| {
            image::Rgba([x as u8 * 100 + 20, y as u8 * 100 + 20, 200, 255])
        }))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        std::fs::write(dir.join("tex.png"), &png).unwrap();

        let mut bin = Vec::new();
        let (positions, positions_len) = push_f32(&mut bin, &[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let (morph, morph_len) = push_f32(&mut bin, &[0., 0., 1., 0., 0., 1., 0., 0., 1.]);
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0, 1, 2]}],
            "nodes": [
                {"name": "NodeA", "mesh": 0, "weights": [0.25]},
                {"name": "NodeB", "mesh": 0, "weights": [0.75]},
                {"name": "NodeC", "mesh": 0, "camera": 0}
            ],
            "cameras": [{
                "name": "NodeCam",
                "type": "perspective",
                "perspective": {"yfov": 0.8, "znear": 0.1, "zfar": 100.0}
            }],
            "meshes": [{
                "name": "Shared",
                "primitives": [
                    {"attributes": {"POSITION": 0}, "material": 0, "targets": [{"POSITION": 1}]},
                    {"attributes": {"POSITION": 0}, "material": 1, "targets": [{"POSITION": 1}]}
                ]
            }],
            "materials": [
                {"name": "Colored", "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}},
                {"name": "Normal", "normalTexture": {"index": 0}}
            ],
            "textures": [{"source": 0}],
            "images": [{"uri": "tex.png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                 "min": [0., 0., 0.], "max": [1., 1., 0.]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": positions, "byteLength": positions_len},
                {"buffer": 0, "byteOffset": morph, "byteLength": morph_len}
            ]
        });
        let gltf = write_document(&dir, "nodes", doc, bin);

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &gltf).unwrap_or_else(|e| panic!("nodes import: {e:?}"));
        }
        let probe = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const weight = (name) => {
  const ob = D.objects.get(name);
  return ob.data.shape_keys.key_blocks.length > 1
    ? ob.data.shape_keys.key_blocks[1].value
    : -1;
};
const c = D.objects.get("NodeC");
return {
  a: weight("NodeA"),
  b: weight("NodeB"),
  shared_data: D.objects.get("NodeA").data === D.objects.get("NodeB").data,
  camera_parent: c.children_recursive.map((ob) => ob.type + ":" + ob.name),
  images: [...D.images].map((img) => [img.name, img.colorspace_settings.is_data]),
};
"#,
            )
        };
        assert_eq!(
            probe["a"],
            json!(0.25),
            "node A lost its own weights: {probe}"
        );
        assert_eq!(
            probe["b"],
            json!(0.75),
            "node B lost its own weights: {probe}"
        );
        assert_eq!(probe["shared_data"], json!(false));
        let children = probe["camera_parent"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            children
                .iter()
                .any(|name| name.as_str().unwrap_or_default().starts_with("CAMERA:")),
            "a mesh+camera node dropped the camera: {probe}"
        );
        let images = probe["images"].as_array().cloned().unwrap_or_default();
        let role = |data: bool| {
            images.iter().find_map(|row| {
                (row[1].as_bool() == Some(data))
                    .then(|| row[0].as_str().unwrap_or_default().to_string())
            })
        };
        assert!(role(false).is_some(), "no color-role image: {probe}");
        assert!(
            role(true).is_some(),
            "reusing one image as a normal map did not create a data-role datablock: {probe}"
        );
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// \`KHR_materials_variants\` was a private layout only this importer could read. Stock Blender
/// 5.4's own properties must hold the variant names and the per-slot materials, read here by the
/// real add-on from a saved .blend.
#[test]
fn khr_materials_variants_stock_reopen() {
    shared_engine(|engine| {
        let stock = stock_blender();
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let mut state = SessionState::new("test-gltf-variants");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-variants-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut bin = Vec::new();
        let (positions, positions_len) = push_f32(&mut bin, &[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "VarMesh", "mesh": 0}],
            "meshes": [{
                "name": "VarMesh",
                "primitives": [{
                    "attributes": {"POSITION": 0},
                    "material": 0,
                    "extensions": {
                        "KHR_materials_variants": {
                            "mappings": [{"material": 1, "variants": [0]}]
                        }
                    }
                }]
            }],
            "materials": [{"name": "DefaultMat"}, {"name": "VariantMat"}],
            "extensionsUsed": ["KHR_materials_variants"],
            "extensions": {
                "KHR_materials_variants": {
                    "variants": [{"name": "Red"}, {"name": "Blue"}]
                }
            },
            "accessors": [{
                "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                "min": [0., 0., 0.], "max": [1., 1., 0.]
            }],
            "bufferViews": [{"buffer": 0, "byteOffset": positions, "byteLength": positions_len}]
        });
        let gltf = write_document(&dir, "variants", doc, bin);

        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            import(&mut ctx, &gltf).unwrap_or_else(|e| panic!("variants import: {e:?}"));
        }
        let blend = dir.join("variants.blend");
        save_blend(engine, &blend);

        let py = format!(
            r#"
import bpy, json
bpy.ops.preferences.addon_enable(module='io_scene_gltf2')
from io_scene_gltf2.blender.com import gltf2_blender_ui
if not hasattr(bpy.types.Scene, "gltf2_KHR_materials_variants_variants"):
    gltf2_blender_ui.variant_register()
bpy.ops.wm.open_mainfile(filepath={:?})
scene = bpy.context.scene
out = {{"variants": [v.name for v in scene.gltf2_KHR_materials_variants_variants], "meshes": []}}
for ob in bpy.data.objects:
    if ob.type != 'MESH':
        continue
    for entry in ob.data.gltf2_variant_mesh_data:
        out["meshes"].append({{
            "slot": entry.material_slot_index,
            "material": entry.material.name if entry.material else None,
            "variants": [p.variant.variant_idx for p in entry.variants],
        }})
print("STOCK_VARIANTS:" + json.dumps(out))
"#,
            blend.to_string_lossy()
        );
        let stdout = stock_python(&stock, None, &py);
        let line = stdout
            .lines()
            .find_map(|line| line.strip_prefix("STOCK_VARIANTS:"))
            .unwrap_or_else(|| panic!("stock Blender read no variants: {stdout}"));
        let value: Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["variants"], json!(["Red", "Blue"]));
        let entries = value["meshes"].as_array().cloned().unwrap_or_default();
        assert!(
            entries.iter().any(|entry| {
                entry["slot"] == json!(0)
                    && entry["material"] == json!("VariantMat")
                    && entry["variants"] == json!([0])
            }),
            "stock Blender found no VariantMat mapping in gltf2_variant_mesh_data: {value}"
        );
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// The stock options the review found accepted and ignored: Z-up (\`export_yup: false\`), the
/// current frame, \`export_copyright\` and \`NLA_TRACKS\` with a multi-strip track. Each must change
/// the written document; an option the native exporter cannot honour must fail by name.
#[test]
fn export_options_take_effect_and_unknown_modes_fail() {
    shared_engine(|engine| {
        let specs = SpecRegistry::load_all();
        let names = HandlerRegistry::new().names();
        let handlers = HandlerRegistry::new();
        let mut state = SessionState::new("test-gltf-options");
        let mut cfg = BaConfig::default();
        let dir = std::env::temp_dir().join(format!("ba-gltf-options-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let export = |ctx: &mut CommandContext<'_>, name: &str, options: Value| -> Value {
            let output = dir.join(format!("{name}.glb"));
            let mut options = options;
            options["filepath"] = json!(output.to_string_lossy());
            let status = script_json(
                ctx,
                &format!(
                    "return await bpy.ops.export_scene.gltf({});",
                    serde_json::to_string(&options).unwrap()
                ),
            );
            assert!(
                status
                    .as_array()
                    .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("FINISHED"))),
                "{name}: export did not finish: {status}"
            );
            gltf_json(&output)
        };

        // export_yup: the axis conversion is real, not a fixed Y-up transform.
        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("Axes");
me.from_pydata([[-1,-1,0],[1,-1,0],[0,1,0]], [], [[0,1,2]]);
const ob = D.objects.new("Axes", me);
ob.location = [1, 2, 3];
C.scene.collection.objects.link(ob);
return 1;
"#,
            );
        }
        let yup = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "yup",
                json!({"export_format": "GLB", "export_apply": false, "export_yup": true}),
            )
        };
        let zup = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "zup",
                json!({"export_format": "GLB", "export_apply": false, "export_yup": false}),
            )
        };
        let translation = |doc: &Value, expected: [f64; 3], what: &str| {
            let actual: Vec<f64> = doc["nodes"][0]["translation"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect();
            assert_eq!(actual.len(), 3, "{what}: {doc}");
            for (i, want) in expected.iter().enumerate() {
                assert!(
                    (actual[i] - want).abs() < 1e-9,
                    "{what}: axis {i} is {} not {want} ({})",
                    actual[i],
                    doc["nodes"][0]
                );
            }
        };
        translation(
            &yup,
            [1.0, 3.0, -2.0],
            "export_yup: true did not convert to Y-up axes",
        );
        translation(
            &zup,
            [1.0, 2.0, 3.0],
            "export_yup: false kept the Y-up conversion",
        );

        // export_current_frame: the static transform is the frame the scene is on.
        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("Anim");
me.from_pydata([[-1,-1,0],[1,-1,0],[0,1,0]], [], [[0,1,2]]);
const ob = D.objects.new("Anim", me);
C.scene.collection.objects.link(ob);
ob.location = [0, 0, 0]; ob.keyframe_insert("location", {frame: 1});
ob.location = [9, 0, 0]; ob.keyframe_insert("location", {frame: 10});
for (const k of ob.animation_data.action.layers[0].strips[0].channelbags[0].fcurves[0].keyframe_points) {
  k.interpolation = "LINEAR";
}
C.scene.frame_set(5);
return C.scene.frame_current;
"#,
            );
        }
        let current = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "current",
                json!({"export_format": "GLB", "export_apply": false,
                       "export_animations": false, "export_current_frame": true}),
            )
        };
        let start = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "start",
                json!({"export_format": "GLB", "export_apply": false,
                       "export_animations": false, "export_current_frame": false}),
            )
        };
        let x = |doc: &Value| {
            doc["nodes"][0]["translation"]
                .get(0)
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        assert!(
            (x(&current) - 4.0).abs() < 1e-3,
            "export_current_frame ignored the scene's frame 5: {}",
            current["nodes"][0]
        );
        assert!(
            (x(&start) - 0.0).abs() < 1e-3,
            "export_current_frame: false did not start at frame 0: {}",
            start["nodes"][0]
        );

        // export_copyright lands in the asset block.
        let copyright = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "copyright",
                json!({"export_format": "GLB", "export_apply": false,
                       "export_copyright": "2026 Baku interchange tests"}),
            )
        };
        assert_eq!(
            copyright["asset"]["copyright"],
            json!("2026 Baku interchange tests")
        );

        // NLA_TRACKS: one glTF animation per track, and a multi-strip track is evaluated across
        // its whole span instead of being skipped.
        engine.file_reset(64, 64, 4, 24).unwrap();
        {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                r#"
const me = D.meshes.new("Nla");
me.from_pydata([[-1,-1,0],[1,-1,0],[0,1,0]], [], [[0,1,2]]);
const ob = D.objects.new("Nla", me);
C.scene.collection.objects.link(ob);
ob.location = [0, 0, 0]; ob.keyframe_insert("location", {frame: 1});
ob.location = [3, 0, 0]; ob.keyframe_insert("location", {frame: 4});
const ad = ob.animation_data;
const first = ad.action; first.name = "FirstAction";
ad.action = null;
ob.location = [0, 0, 0]; ob.keyframe_insert("location", {frame: 1});
ob.location = [2, 0, 0]; ob.keyframe_insert("location", {frame: 3});
const second = ad.action; second.name = "SecondAction";
const base = ad.nla_tracks.new(); base.name = "Base";
base.strips.new("First", 1, first);
base.strips.new("Second", 6, second);
return [base.strips.length, ad.nla_tracks.length];
"#,
            );
        }
        let nla = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            export(
                &mut ctx,
                "nla",
                json!({"export_format": "GLB", "export_apply": false,
                       "export_animations": true, "export_animation_mode": "NLA_TRACKS"}),
            )
        };
        let animations = nla["animations"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            animations.len(),
            1,
            "NLA_TRACKS did not write the track as one animation: {nla}"
        );
        assert_eq!(animations[0]["name"], json!("Base"), "{nla}");
        let input = animations[0]["samplers"][0]["input"].as_u64().unwrap() as usize;
        let samples = nla["accessors"][input]["count"].as_u64().unwrap();
        // Base spans frames 1..9 through its two strips: 8 sampled frames. A single strip
        // (frames 1..4) would give 3, and skipping the track would give no animation at all.
        assert_eq!(
            samples, 8,
            "the multi-strip track was not evaluated across both strips: {nla}"
        );

        // An option the native exporter cannot honour fails by name instead of changing meaning.
        let error = {
            let mut ctx = make_ctx(engine, &mut state, &mut cfg, &specs, &names);
            script_json(
                &mut ctx,
                &format!(
                    "try {{ await bpy.ops.export_scene.gltf({{filepath: {:?}, export_format: 'GLB', export_meshopt_compression_enable: true, export_meshopt_extension: 'KHR_meshopt_compression'}}); return null; }} catch (e) {{ return e.message; }}",
                    dir.join("bad.glb")
                ),
            )
        };
        assert!(
            error
                .as_str()
                .is_some_and(|message| message.contains("KHR_meshopt_compression")),
            "an unsupported meshopt extension was accepted: {error}"
        );
        let rejected = handlers.dispatch(
            "asset.export",
            &json!({"path": dir.join("bad.glb"), "not_an_option": true}),
            engine,
            &mut state,
            &mut cfg,
            &specs,
        );
        assert!(
            rejected.is_err(),
            "asset.export accepted an unknown parameter"
        );
        if std::env::var_os("BA_GLTF_TEST_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}
