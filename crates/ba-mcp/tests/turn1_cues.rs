//! What a direct MCP client sees first (the instructions and the slim `--no-output-schema`
//! tools/list) carries the turn-1 cues: the primer's recipes, script_run's fs methods and the
//! parameter titles that become descriptions in inputSchema.

use ba_mcp::server::instructions;
use ba_mcp::tools::input_schema;
use ba_spec::SpecRegistry;

#[test]
fn the_instructions_carry_the_primer_recipes() {
    let text = instructions();
    for cue in [
        "fs.read, fs.write, fs.list",
        "One round = one script_run",
        "A job holds its session; work in another",
        "background:true is refused",
        "{code,fix_hint,retryable,details}",
        "Check details.rolled_back",
        "Blender 5.4 itself",
        "Actions, slots, keys",
        "render_contact_sheet",
        r#"Before Cycles, check geometry/motion with preset:"workbench" or render_contact_sheet"#,
        "Cuts/audio/MP4: ba edit; GPU pool: ba worker (topics edit, farm).",
        "render_sequence",
        "new name each round",
        "existing paths are refused",
        r#"save:"//take01.blend",preview:{reference:"//target.png"}"#,
        "post.preview.reference.guide",
        r#"attach:"none""#,
        "module_paths=[dir]",
        "m.row(i), m.col(i)",
        "im.pixels.foreach_get(px)",
        "ba.image.save({image:im.name,path})",
        "ba.camera.fit({reference:target, render:lastPng, apply:true})",
        r#"Turn 1: Search extensions first; reuse matches. ba_describe {topic:"extensions",query} → ba.extensions.use"#,
    ] {
        assert!(text.contains(cue), "instructions lost {cue:?}");
    }
}

#[test]
fn the_listed_schemas_describe_module_paths_points_and_reference() {
    let registry = SpecRegistry::load_all();
    let script = input_schema(registry.get("script.run").expect("script.run"));
    assert!(
        script["properties"]["module_paths"]["description"]
            .as_str()
            .is_some_and(|d| d.contains("[root]")),
        "{script}"
    );
    let fit = input_schema(registry.get("camera.fit").expect("camera.fit"));
    for key in ["points", "reference"] {
        assert!(
            fit["properties"][key]["description"].is_string(),
            "camera_fit {key} has no description: {fit}"
        );
    }
}
