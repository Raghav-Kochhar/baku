//! bulk.*: script.run's functions that take or give typed arrays without JSON. They are script
//! functions, not commands: `ba describe` and `ba.describe` resolve them, and the script
//! validates each call's argument against these schemas. "Float32Array" and "Int32Array" are
//! the typed-array types.

use crate::schema::{CommandExample, CommandPlane, CommandSpec};
use serde_json::{Value, json};

fn mode(description: &str) -> Value {
    json!({
        "type": "string",
        "enum": ["REPLACE", "ADD", "SUBTRACT"],
        "default": "REPLACE",
        "description": description
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            name: "bulk.mesh_upload".into(),
            category: "bulk".into(),
            summary: "Replaces a mesh object's geometry from flat typed arrays.".into(),
            description: "Called in script.run as await bulk.mesh_upload({...}) (also ba.bulk).".into(),
            side_effects: "Replaces the mesh's vertices, edges and faces.".into(),
            cost_hint: "Linear in the array sizes; no JSON.".into(),
            params_schema: json!({
                "type": "object",
                "required": ["object", "positions", "face_vertices", "face_sizes"],
                "additionalProperties": false,
                "properties": {
                    "object": {"type": "string", "description": "Mesh object name."},
                    "positions": {"type": "Float32Array", "description": "x, y, z per vertex."},
                    "face_vertices": {"type": "Int32Array", "description": "Every face's vertex indices, face after face."},
                    "face_sizes": {"type": "Int32Array", "description": "Vertices per face, at least 3 each, summing to face_vertices' length."},
                    "material_indices": {"type": "Int32Array", "description": "One non-negative material slot index per face."},
                    "uvs": {"type": "Float32Array", "description": "UV pairs in face_vertices order (two floats per corner)."},
                    "uv_name": {"type": "string", "default": "UVMap", "description": "UV layer for uvs."},
                    "colors": {"type": "Float32Array", "description": "Linear FLOAT_COLOR RGBA, four floats per face corner or vertex."},
                    "color_domain": {"type": "string", "enum": ["CORNER", "POINT"], "default": "CORNER", "description": "CORNER follows face_vertices; POINT follows positions."},
                    "color_name": {"type": "string", "default": "Color", "description": "Color attribute for colors."},
                    "smooth": {"type": "boolean", "default": false, "description": "Smooth shading."}
                }
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "object": {"type": "string"},
                    "vertices": {"type": "integer"},
                    "polygons": {"type": "integer"}
                }
            }),
            examples: vec![CommandExample {
                params: json!({"object": "Tri", "positions": "new Float32Array([0,0,0, 1,0,0, 0,1,0])", "face_vertices": "new Int32Array([0,1,2])", "face_sizes": "new Int32Array([3])"}),
                note: "One triangle.".into(),
            }],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "bulk.vertex_groups".into(),
            category: "bulk".into(),
            summary: "Writes vertex-group weights from typed arrays, removes and clears groups.".into(),
            description: "Called in script.run as await bulk.vertex_groups({...}) (also ba.bulk). Order: clear, remove, then groups (a missing group is created). A zero weight leaves the vertex unassigned.".into(),
            side_effects: "Creates, changes and removes the object's vertex groups.".into(),
            cost_hint: "Linear in the weights; no JSON.".into(),
            params_schema: json!({
                "type": "object",
                "required": ["object"],
                "additionalProperties": false,
                "properties": {
                    "object": {"type": "string", "description": "Mesh object name."},
                    "groups": {
                        "type": "array",
                        "description": "Groups to write.",
                        "items": {
                            "type": "object",
                            "required": ["name", "weights"],
                            "additionalProperties": false,
                            "properties": {
                                "name": {"type": "string"},
                                "weights": {"type": ["Float32Array", "number"], "description": "One weight per vertex, or with indices one per index or one number for all of them."},
                                "indices": {"type": "Int32Array", "description": "The vertices weights are for; omit for every vertex."},
                                "mode": mode("This group's mode; defaults to the call's mode.")
                            }
                        }
                    },
                    "mode": mode("How weights combine with existing ones."),
                    "remove": {"type": "array", "items": {"type": "string"}, "description": "Group names to remove."},
                    "clear": {"type": "boolean", "default": false, "description": "Remove every group first."}
                }
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "object": {"type": "string"},
                    "vertices": {"type": "integer"},
                    "groups": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "index": {"type": "integer"}, "assigned": {"type": "integer", "description": "Vertices in the group."}}}},
                    "removed": {"type": "array", "items": {"type": "string"}}
                }
            }),
            examples: vec![
                CommandExample {
                    params: json!({"object": "Skin", "groups": [{"name": "spine", "weights": "new Float32Array(vertexCount)"}]}),
                    note: "One weight per vertex.".into(),
                },
                CommandExample {
                    params: json!({"object": "Skin", "groups": [{"name": "head", "indices": "new Int32Array([0, 1, 2])", "weights": 1.0}]}),
                    note: "One weight for the listed vertices.".into(),
                },
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "bulk.vertex_group_weights".into(),
            category: "bulk".into(),
            summary: "Reads vertex-group weights as one Float32Array per group.".into(),
            description: "Called in script.run as await bulk.vertex_group_weights({...}) (also ba.bulk). An unassigned vertex reads 0.".into(),
            side_effects: "None.".into(),
            cost_hint: "Linear in vertices times groups; no JSON.".into(),
            params_schema: json!({
                "type": "object",
                "required": ["object"],
                "additionalProperties": false,
                "properties": {
                    "object": {"type": "string", "description": "Mesh object name."},
                    "groups": {"type": "array", "items": {"type": "string"}, "description": "Group names to read; omit for every group."}
                }
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "vertices": {"type": "integer"},
                    "groups": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "weights": {"type": "Float32Array", "description": "One weight per vertex."}}}}
                }
            }),
            examples: vec![CommandExample {
                params: json!({"object": "Skin", "groups": ["spine"]}),
                note: "One group's weights.".into(),
            }],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
    ]
}
