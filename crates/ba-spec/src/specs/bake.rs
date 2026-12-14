//! Physics and simulation bake specs.
//!
//! Handler contract: bake each distinct point cache the request selects once, scoped to the
//! requested frame range, and report its owners and timings. Orchestration and validation
//! stay in Rust; the bake itself runs through the shim's `ba_bake_op_json`.

use crate::schema::{CommandExample, CommandPlane, CommandSpec};
use serde_json::{Value, json};

/// Simulation families that own a bakeable cache.
const BAKE_KINDS: &[&str] = &[
    "AUTO",
    "POINT_CACHE",
    "RIGIDBODY",
    "CLOTH",
    "FLUID",
    "PARTICLE",
    "GEONODES",
];

fn kind_schema() -> Value {
    json!({
        "type": "string",
        "enum": BAKE_KINDS,
        "default": "AUTO",
        "description": "Simulation family. AUTO: every simulation the objects own. POINT_CACHE: any bakeable point cache. RIGIDBODY: the scene rigid-body world. CLOTH, PARTICLE: per-object simulations. FLUID: fluid domains; flow and effector objects resolve through their domain, INVALID_STATE without one. GEONODES: geometry-nodes simulation zones."
    })
}

fn baked_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "object": {"type": "string", "description": "First owner of the cache."},
            "objects": {"type": "array", "items": {"type": "string"}, "description": "Every object this cache belongs to: the rigid-body world is one scene-level cache shared by all its bodies."},
            "kind": {"type": "string", "enum": BAKE_KINDS},
            "frame_start": {"type": "integer"},
            "frame_end": {"type": "integer"},
            "frame_count": {"type": "integer", "description": "Cached frames: (frame_end - frame_start) / frame_step + 1 for point caches; FLUID and GEONODES cache every frame of the range."},
            "elapsed_ms": {"type": "number"}
        },
        "required": ["object", "objects", "kind", "frame_start", "frame_end", "frame_count", "elapsed_ms"],
        "additionalProperties": false
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            name: "bake.physics".into(),
            category: "bake".into(),
            summary: "Bakes rigid-body, cloth, fluid, particle, point-cache and geometry-nodes simulations over a frame range. → bake.clear: free them.".into(),
            description: "The rigid-body world is one scene-level cache shared by every body in it: baked once, with its owners listed in the row's objects.\nInspect baked results with scene.object_inspect (objects/frames).\nFor kind=FLUID with solver=\"GPU\", prefer a high-level gpu_fluid.scenario (\"wall_splat_rivulets\", \"lake_splash\", \"swamp_plunge\", \"blood_spray\", \"fireball\", \"smoke_plume\") which automatically couples 3D MAC liquid + 2D thin-film rivulets / 2D shallow-water waves / sparse gas. For custom setups use 1 clean emitter strictly OUTSIDE all solid colliders (never stack overlapping spheres; overlap fails closed with a fix_hint).".into(),
            side_effects: "Writes point-cache files next to the .blend or under the Blender cache directory, may clear prior caches, evaluates the dependency graph and marks the scene dirty.".into(),
            cost_hint: "Expensive; grows with frame count, substeps and simulation complexity, and blocks the session until the bake finishes.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "objects": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "description": "Object names to bake; omit or pass an empty array to bake every simulation-bearing object in the scene."
                    },
                    "kind": kind_schema(),
                    "frame_start": {"type": "integer", "description": "First baked frame. Defaults to scene.frame_start."},
                    "frame_end": {"type": "integer", "description": "Last baked frame. Defaults to scene.frame_end."},
                    "frame_step": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 1, "description": "Cache sampling step in frames; ignored by FLUID and GEONODES."},
                    "overwrite": {
                        "type": "boolean",
                        "default": true,
                        "description": "Clear an existing cache for the same object and kind before baking."
                    },
                    "to_keyframes": {
                        "type": "boolean",
                        "default": false,
                        "description": "kind=RIGIDBODY only: after baking, write the ACTIVE bodies' motion as LINEAR location/rotation keys, one per sampled frame in each object's rotation mode and parent space, and remove those rigid bodies. PASSIVE bodies keep their own animation. VALIDATION_ERROR with another kind, INVALID_STATE without an ACTIVE body."
                    },
                    "solver": {
                        "type": "string",
                        "enum": ["MANTAFLOW", "GPU"],
                        "default": "MANTAFLOW",
                        "description": "Fluid backend for kind=FLUID. MANTAFLOW: Blender Mantaflow. GPU: Baku pure-Rust + standalone WGSL 3D GPU liquid/smoke/fire solver (real wall adhesion, surface tension, viscosity, anisotropic Marching Cubes, OpenVDB .vdb)."
                    },
                    "gpu_fluid": {
                        "type": "object",
                        "description": "GPU: scenario, mode, preset, resolution:[x,y,z], domain_min/max, fps, gravity, max_particles, emitters, gas_emitters, colliders. thin_film and shallow_water accept true, false or a partial grid config (e.g. {resolution:[128,128]}). sequence_dir writes sequence.json + every enabled layer. Optional layers:[\"liquid\",\"thin_film\"] selects a subset. liquid = .bfluid (custom_normal, velocity, whitewater), thin_film = closed rivulets (thickness in m, wet_mask), shallow_water = displaced waves (height in m, foam crest mask); both 2D tracks are lossless .ba_mseq grids. format:obj|ply adds mesh sidecars. vdb = gas/fire .vdb with include_velocity (default true); vdb_dir and bfluid_dir still work. preroll: warm-up steps; stride: sample every N, hold between samples. playback:keyed (default for multi-frame 2D or sequence_dir) creates a self-contained collection output_object (default FluidGPU) with <name>.<layer>.<frame:04> meshes, visibility keys and optional materials:{liquid:'Water',shallow_water:'Foam'} by existing material name. playback:last uploads the last nonempty mesh per layer; none writes only the cache. In script.run: ba.fluid.solve({scenario:'lake_splash',frames:24,sequence_dir:'lake'}); render.sequence can render the range directly. Import a CLI bake with ba.fluid.import_sequence({sequence_dir:'lake'}); seek into one mesh with ba.fluid.load_sequence_frame({sequence_dir:'lake',layer:'liquid',object:'Splash',frame:4})."
                    }
                },
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "count": {"type": "integer", "minimum": 0},
                    "baked": {"type": "array", "items": baked_item_schema(), "description": "One row per baked point cache, fluid domain or geometry-nodes simulation."},
                    "skipped": {
                        "type": "array",
                        "description": "Matched caches left as they were.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "object": {"type": "string"},
                                "kind": {"type": "string", "enum": BAKE_KINDS},
                                "reason": {"type": "string", "enum": ["already_baked"]}
                            },
                            "required": ["object", "kind", "reason"],
                            "additionalProperties": false
                        }
                    },
                    "errors": {"type": "array", "items": {"type": "string"}, "description": "Caches that matched but did not bake; when nothing baked or was skipped and this is non-empty the call fails with BLENDER_ERROR instead."},
                    "frame_start": {"type": "integer"},
                    "frame_end": {"type": "integer", "description": "Last frame of the requested range, inclusive."},
                    "frame_step": {"type": "integer", "minimum": 1},
                    "total_frames": {"type": "integer", "minimum": 0, "description": "Sum of frame_count over baked rows."},
                    "elapsed_ms": {"type": "number", "minimum": 0},
                    "types": {"type": "array", "items": {"type": "string"}, "description": "Simulation families kind selected, as lowercase internal names."},
                    "requested_objects": {"type": "array", "items": {"type": "string"}, "description": "Object filter from the request; empty means every object."},
                    "solver": {"type": "string", "enum": ["MANTAFLOW", "GPU"]},
                    "gpu_fluid": {"type": "object"},
                    "keys_inserted": {"type": "integer", "minimum": 0, "description": "Keys written by to_keyframes."},
                    "keyed_frames": {"type": "integer", "minimum": 0, "description": "Frames sampled by to_keyframes."},
                    "keyed": {
                        "type": "array",
                        "description": "One row per object keyed by to_keyframes.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "object": {"type": "string"},
                                "rotation_mode": {"type": "string"},
                                "channels": {"type": "integer", "minimum": 0, "description": "F-curves written: 3 location + 3 or 4 rotation components."},
                                "keys": {"type": "integer", "minimum": 0}
                            },
                            "required": ["object", "rotation_mode", "channels", "keys"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["count", "baked", "skipped", "errors", "frame_start", "frame_end", "frame_step", "total_frames", "elapsed_ms", "types", "requested_objects"],
                "additionalProperties": false
            }),
            examples: vec![
                CommandExample {
                    params: json!({"kind":"FLUID","solver":"GPU","frame_end":24,"gpu_fluid":{"scenario":"lake_splash","sequence_dir":"lake"}}),
                    note: "Key liquid + waves".into()
                },
                CommandExample {
                    params: json!({"objects": ["HeroCloth"], "kind": "CLOTH", "frame_start": 1, "frame_end": 48}),
                    note: "Bake 48 frames of cloth on one garment".into()
                },
                CommandExample {
                    params: json!({"kind": "RIGIDBODY"}),
                    note: "Bake the whole rigid-body world across the scene range".into()
                },
                CommandExample {
                    params: json!({"objects": ["Debris"], "kind": "GEONODES", "frame_start": 1, "frame_end": 96, "frame_step": 2}),
                    note: "Bake a geometry-nodes simulation every other frame".into()
                },
                CommandExample {
                    params: json!({"kind": "RIGIDBODY", "frame_start": 1, "frame_end": 48, "to_keyframes": true}),
                    note: "Bake the rigid-body world to location/rotation keys and remove the bodies".into()
                }
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "bake.clear".into(),
            category: "bake".into(),
            summary: "Frees baked simulation caches of objects or the whole scene. → bake.physics: bake.".into(),
            description: "Idempotent: objects without a cache are reported as skipped, not an error.\nAffected simulations re-evaluate live until baked again.\nsnapshot.save preserves the baked state before clearing.".into(),
            side_effects: "Deletes point-cache files/state, sets affected simulations to unbaked, marks the scene dirty.".into(),
            cost_hint: "Cheap, plus deleting cache files.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "objects": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "description": "Object names whose caches are freed. Omit to match every object."
                    },
                    "kind": kind_schema(),
                    "all": {
                        "type": "boolean",
                        "default": false,
                        "description": "Free every bakeable cache in the scene, ignoring objects and kind."
                    }
                },
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "caches": {
                        "type": "array",
                        "description": "One row per cleared point cache.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "object": {"type": "string", "description": "First owner of the cache."},
                                "objects": {"type": "array", "items": {"type": "string"}, "description": "Every object this cache belongs to."},
                                "type": {"type": "integer", "description": "Blender PTCacheID type id."},
                                "cleared": {"type": "boolean"}
                            },
                            "required": ["object", "type", "cleared"],
                            "additionalProperties": false
                        }
                    },
                    "cleared_count": {"type": "integer", "minimum": 0, "description": "Includes fluid domain and geometry-nodes simulation caches."},
                    "remaining_baked_point_caches": {"type": "integer", "minimum": 0, "description": "Baked point caches left after the call."},
                    "error_count": {"type": "integer", "minimum": 0},
                    "errors": {"type": "array", "items": {"type": "string"}},
                    "types": {"type": "array", "items": {"type": "string"}, "description": "Simulation families that were cleared."},
                    "requested_objects": {"type": "array", "items": {"type": "string"}, "description": "Object filter from the request; empty means every object."},
                    "elapsed_ms": {"type": "number", "minimum": 0}
                },
                "required": ["caches", "cleared_count", "remaining_baked_point_caches", "error_count", "errors", "types", "requested_objects", "elapsed_ms"],
                "additionalProperties": false
            }),
            examples: vec![
                CommandExample {
                    params: json!({"objects": ["HeroCloth"], "kind": "CLOTH"}),
                    note: "Free one cloth cache before rebaking".into()
                },
                CommandExample {
                    params: json!({"all": true}),
                    note: "Free every simulation cache in the scene".into()
                }
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
    ]
}
