//! GPU fluid bake handler: `bake.physics` with `solver: "GPU"`.
//!
//! The bake itself runs in the pure-Rust + standalone-WGSL `ba-fluid-gpu` solver,
//! never in Mantaflow. This module only translates the request: it builds a
//! `DomainConfig` (mode, preset, grid, bounds, gravity, fps, particle budget),
//! the emitters and the colliders from the flexible `gpu_fluid` JSON, steps a
//! `FluidSession` once per frame and shares the CLI's layered sequence writer.
//! Scene publication happens after the entire range has simulated successfully.
//!
//! Everything stays lazy: parsing, [`presets_json`] and [`shader_preset_json`]
//! (and building a session or its domain) never create a `wgpu` instance,
//! adapter or device. The GPU is acquired by `FluidSession::step_frame` on the
//! first simulated frame, so a daemon that never runs a GPU fluid bake never
//! initialises a graphics driver.

mod playback;

use crate::CommandContext;
use ba_fluid_gpu::bench_scene;
use ba_fluid_gpu::collider::Collider;
use ba_fluid_gpu::config::{
    BoundaryMask, DomainConfig, GasConfig, GasPreset, LiquidConfig, LiquidPreset, SolverMode,
};
use ba_fluid_gpu::emitter::{GasEmitter, LiquidEmitter};
use ba_fluid_gpu::sequence::{Binding, Layer, MANIFEST, Output, Sequence, Sidecar};
use ba_fluid_gpu::session::FluidSession;
use ba_fluid_gpu::{FluidError, MAX_GRID_RES, MIN_GRID_RES};
use ba_protocol::{CommandError, ErrorCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Grid the solver builds when `gpu_fluid.resolution` is absent.
const DEFAULT_RESOLUTION: [u32; 3] = [64, 64, 64];
/// Grid the canonical shorthand scenes build when `resolution` is absent.
const SCENE_RESOLUTION: [u32; 3] = [128, 128, 128];
/// Liquid particle budget the canonical shorthand scenes build with.
const SCENE_PARTICLES: u32 = 200_000;
/// Object the liquid surface is published to when `output_object` is absent.
///
/// The bake never writes over an object the request merely filtered on: `objects:
/// ["Hero"]` selects what to bake, not a mesh the solver may replace.
const DEFAULT_OUTPUT_OBJECT: &str = "FluidGPU";

/// Shape variants of `ba_fluid_gpu::emitter::LiquidEmitterShape`.
const LIQUID_SHAPES: [&str; 7] = [
    "Sphere",
    "Box",
    "Cylinder",
    "Jet",
    "CrownRing",
    "WallSplat",
    "MeshSurface",
];
/// Shape variants of `ba_fluid_gpu::emitter::GasEmitterShape`.
const GAS_SHAPES: [&str; 4] = ["Sphere", "Box", "Cylinder", "Jet"];
/// Shape variants of `ba_fluid_gpu::collider::ColliderShape`.
const COLLIDER_SHAPES: [&str; 6] = [
    "Plane",
    "Box",
    "Sphere",
    "Capsule",
    "Cylinder",
    "TriangleMesh",
];

/// Hint for an unknown liquid preset.
const LIQUID_PRESET_HINT: &str =
    "Liquid presets: arterial_blood, thick_blood, water, ooze, honey (gpu_fluid.preset).";
/// Hint for an unknown gas preset.
const GAS_PRESET_HINT: &str = "Gas presets: fire, smoke, explosion, steam (gpu_fluid.preset).";

// ---------------------------------------------------------------------------
// Preset introspection
// ---------------------------------------------------------------------------

/// Every built-in liquid, gas, adhesion and shader preset as one JSON value.
///
/// Pure data: no `wgpu` instance is created and no VRAM is allocated.
pub fn presets_json() -> Value {
    ba_fluid_gpu::list_presets_json()
}

/// One Cycles material preset (Beer-Lambert liquid or blackbody volume) by name.
///
/// Accepts the same aliases as `ba_fluid_gpu::materials::material_preset_by_name`
/// (`"Arterial Blood"`, `"arterial-blood"`, `"blood"`, `"fire"`, ...).
pub fn shader_preset_json(name: &str) -> Result<Value, CommandError> {
    let preset = ba_fluid_gpu::materials::material_preset_by_name(name).ok_or_else(|| {
        validation(
            format!("Unknown fluid material preset '{name}'"),
            "Use arterial_blood, thick_blood, water, ooze, honey, fire, smoke, explosion or steam.",
        )
    })?;
    serde_json::to_value(&preset).map_err(|error| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Cannot serialize fluid material preset '{name}': {error}"),
        )
    })
}

// ---------------------------------------------------------------------------
// Script entry point
// ---------------------------------------------------------------------------

/// Shared script boundary for introspection, solving and native playback.
///
/// Only `bake` can reach the GPU; the introspection actions are pure data.
///
/// `dirs` are the cache directories the run already resolved against its own fs roots
/// (`ba.fluid.solve` resolves `sequence_dir`/`vdb_dir`/`bfluid_dir`, flat or inside `gpu_fluid`, so a
/// run with a root writes its cache under it). A caller with no resolved directories
/// passes [`CacheDirs::default`] and the request's own paths are expanded instead.
pub fn run_gpu_fluid_script(
    ctx: &CommandContext<'_>,
    params: &Value,
    dirs: &CacheDirs,
) -> Result<Value, CommandError> {
    let empty = Value::Object(Map::new());
    let params = if params.is_null() { &empty } else { params };
    let Some(map) = params.as_object() else {
        return Err(validation(
            "'params' must be an object",
            "Pass {\"action\": \"presets\"}, {\"action\": \"shader_preset\", \"name\": \"arterial_blood\"} or {\"action\": \"bake\", \"frame_start\": 1, \"frame_end\": 24, \"gpu_fluid\": {...}}.",
        ));
    };
    let action = match get(map, "action") {
        None => "solve",
        Some(Value::String(action)) => action.trim(),
        Some(other) => {
            return Err(validation(
                format!("'action' must be a string, got {other}"),
                "Use action \"presets\", \"shader_preset\" or \"bake\".",
            ));
        }
    };
    match action {
        "presets" | "list_presets" => Ok(presets_json()),
        "shader_preset" | "preset" | "material" => {
            let Some(Value::String(name)) = get(map, "name").or_else(|| get(map, "preset")) else {
                return Err(validation(
                    "'name' is required for action \"shader_preset\"",
                    "Pass {\"action\": \"shader_preset\", \"name\": \"arterial_blood\"}.",
                ));
            };
            shader_preset_json(name)
        }
        "load_sequence_frame" | "import_sequence" => {
            let engine = ctx.engine;
            let dir = match &dirs.sequence_dir {
                Some(path) => path.clone(),
                None => directory(&engine.file_path(), map, "sequence_dir")?.ok_or_else(|| {
                    validation(
                        "Missing sequence_dir",
                        "Pass the directory containing sequence.json.",
                    )
                })?,
            };
            playback::load(engine, map, &dir, action == "import_sequence")
        }
        "bake" | "solve" => {
            let objects = match get(map, "objects") {
                None => Vec::new(),
                Some(value) => object_names(value)?,
            };
            let frame_start = match get(map, "frame_start") {
                None => 1,
                Some(value) => integer(value, "frame_start")?,
            };
            let frame_end = match get(map, "frame_end") {
                Some(value) => integer(value, "frame_end")?,
                None => match get(map, "frames") {
                    Some(value) => {
                        let count = integer(value, "frames")?;
                        if count < 1 {
                            return Err(validation("'frames' must be >= 1", "Pass frames >= 1."));
                        }
                        frame_start.checked_add(count - 1).ok_or_else(|| {
                            validation(
                                "Fluid frame range overflow",
                                "Choose a smaller frame_start or frames count.",
                            )
                        })?
                    }
                    None => frame_start,
                },
            };
            let gpu_fluid = match get(map, "gpu_fluid") {
                Some(v) => v.clone(),
                None => {
                    // Accept flat ba.fluid.solve({ scene, preset, resolution, output_object, ... }) directly
                    let mut flat = map.clone();
                    for meta in [
                        "action",
                        "objects",
                        "frame_start",
                        "frame_end",
                        "frames",
                        "overwrite",
                    ] {
                        flat.remove(meta);
                    }
                    Value::Object(flat)
                }
            };
            let overwrite = overwrite_flag(map, &gpu_fluid)?;
            run_gpu_fluid_bake(
                ctx,
                &objects,
                frame_start,
                frame_end,
                &gpu_fluid,
                overwrite,
                dirs,
            )
        }
        other => Err(validation(
            format!("Unknown fluid action '{other}'"),
            "Use action \"presets\", \"shader_preset\" or \"bake\".",
        )),
    }
}

// ---------------------------------------------------------------------------
// bake.physics solver=GPU
// ---------------------------------------------------------------------------

/// Cache directories the caller already resolved.
///
/// Scripts with a root resolve directories there. For top-level calls paths
/// are expanded according to Blender's `//` rule instead.
#[derive(Debug, Default, Clone)]
pub struct CacheDirs {
    /// A resolved `vdb_dir`, when the caller resolved one.
    pub vdb_dir: Option<PathBuf>,
    /// A resolved `bfluid_dir`, when the caller resolved one.
    pub bfluid_dir: Option<PathBuf>,
    /// Layered sequence root (read by the two playback actions).
    pub sequence_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Playback {
    Keyed,
    Last,
    None,
}

/// One fully configured GPU fluid bake, ready for a lazy `FluidSession`.
struct GpuFluidPlan {
    domain: DomainConfig,
    liquid: Vec<LiquidEmitter>,
    gas: Vec<GasEmitter>,
    colliders: Vec<Collider>,
    thin_film: Option<ba_fluid_gpu::thin_film::ThinFilmConfig>,
    shallow_water: Option<ba_fluid_gpu::shallow_water::ShallowWaterConfig>,
    allow_overlap: bool,
    output_object: String,
    vdb_dir: Option<PathBuf>,
    bfluid_dir: Option<PathBuf>,
    output: Output,
    playback: Option<Playback>,
    materials: BTreeMap<Layer, String>,
}

/// Simulate `frame_start..=frame_end` with the GPU fluid solver and return a
/// `bake.physics` result object.
///
/// `gpu_fluid` is read flexibly (see `gpu_fluid_plan`): every key is optional,
/// and emitters/colliders accept both the crate's serialized form and a friendly
/// `{"shape": {"type": "sphere", ...}}` tag.
///
/// With `overwrite: false` a cache that already holds every requested frame is left
/// exactly as it is and reported as skipped, and the scene is never touched before the
/// whole range has simulated and its cache files have been written.
pub fn run_gpu_fluid_bake(
    ctx: &CommandContext<'_>,
    objects: &[String],
    frame_start: i64,
    frame_end: i64,
    gpu_fluid: &Value,
    overwrite: bool,
    dirs: &CacheDirs,
) -> Result<Value, CommandError> {
    let (frame_count, first_frame) = frame_window(frame_start, frame_end)?;

    let engine = ctx.engine;
    let blend_file = engine.file_path();
    let plan = gpu_fluid_plan(&blend_file, gpu_fluid, dirs)?;
    let GpuFluidPlan {
        domain,
        mut liquid,
        mut gas,
        colliders,
        thin_film,
        shallow_water,
        allow_overlap,
        output_object,
        vdb_dir,
        bfluid_dir,
        output,
        playback,
        materials,
    } = plan;
    let mode = domain.mode;
    let include_velocity = output.include_velocity;
    let layered = thin_film.is_some() || shallow_water.is_some();
    // Presets already use solver time (the wall/lake impact fires exactly once
    // at step 0). Only caller-authored windows are in scene coordinates.
    let origin = first_frame.saturating_sub(output.preroll);
    if gpu_fluid.get("emitters").is_some_and(|v| !v.is_null()) {
        for emitter in &mut liquid {
            if !shift_window(&mut emitter.start_frame, &mut emitter.end_frame, origin) {
                emitter.enabled = false;
            }
        }
    }
    if gpu_fluid.get("gas_emitters").is_some_and(|v| !v.is_null()) {
        for emitter in &mut gas {
            if !shift_window(&mut emitter.start_frame, &mut emitter.end_frame, origin) {
                emitter.enabled = false;
            }
        }
    }

    let resolution = domain.resolution;
    let domain_min = domain.domain_min;
    let domain_max = domain.domain_max;
    let gravity = domain.gravity;
    let fps = domain.fps;
    let max_particles = domain.liquid.max_particles;
    let preset = json!({"liquid": domain.liquid.preset, "gas": domain.gas.preset});

    // A brand-new session is completely lazy: no instance, adapter or device exists
    // until step_frame. init_domain and add_* only validate and store plain data.
    let mut session = FluidSession::new();
    session.init_domain(domain).map_err(fluid_error)?;
    for emitter in liquid {
        session.add_emitter(emitter).map_err(fluid_error)?;
    }
    for emitter in gas {
        session.add_gas_emitter(emitter).map_err(fluid_error)?;
    }
    for collider in colliders {
        session.add_obstacle(collider).map_err(fluid_error)?;
    }
    if let Some(film_cfg) = thin_film {
        session.attach_thin_film(film_cfg).map_err(fluid_error)?;
    }
    if let Some(sw_cfg) = shallow_water {
        session.attach_shallow_water(sw_cfg).map_err(fluid_error)?;
    }
    if !allow_overlap {
        session.validate_scene_strict().map_err(fluid_error)?;
    }
    let liquid_emitters = session.liquid_emitters().len();
    let gas_emitters = session.gas_emitters().len();
    let collider_count = session.obstacles().len();

    let mut sequence =
        Sequence::new(&session, first_frame, frame_end as u32, output).map_err(fluid_error)?;
    if vdb_dir.is_none() {
        sequence.layers.remove(&Layer::Vdb);
    }
    let layers: Vec<_> = sequence.layers.keys().copied().collect();
    let has_mesh = layers.iter().any(|&layer| layer != Layer::Vdb);
    let playback = if !has_mesh {
        Playback::None
    } else if let Some(playback) = playback {
        playback
    } else if frame_count > 1
        && (layered || gpu_fluid.get("sequence_dir").is_some_and(Value::is_string))
    {
        Playback::Keyed
    } else {
        Playback::Last
    };
    if playback != Playback::None {
        sequence.binding = Some(Binding {
            output_object: output_object.clone(),
            keyed: playback == Playback::Keyed,
            materials: materials.clone(),
        });
    }
    let root = if has_mesh {
        bfluid_dir.as_deref()
    } else {
        vdb_dir.as_deref()
    };
    if !overwrite
        && let Some(dir) = root
        && dir.join(MANIFEST).exists()
    {
        let existing = Sequence::open(dir).map_err(fluid_error)?;
        if existing.recipe != sequence.recipe
            || existing.binding != sequence.binding
            || !existing.layers.keys().eq(sequence.layers.keys())
        {
            return Err(validation(
                "Cached fluid recipe does not match this solve",
                "Choose a new directory or set overwrite: true.",
            ));
        }
        existing
            .verify(dir, vdb_dir.as_deref())
            .map_err(fluid_error)?;
        let layers = existing.summary();
        return Ok(json!({
            "count": 0, "baked": [], "skipped": [{
                "object": output_object, "kind": "FLUID", "reason": "already_baked",
            }],
            "errors": [], "frame_start": frame_start, "frame_end": frame_end,
            "frame_step": 1, "total_frames": 0, "types": ["fluid"],
            "requested_objects": objects, "solver": "GPU",
            "gpu_fluid": {
                "mode": mode, "output_object": output_object, "overwrite": false,
                "manifest": dir.join(MANIFEST), "layers": layers,
                "vdb": vdb_dir.as_ref().map(|dir| json!({"dir":dir, "frames":layers["vdb"]["frames"]})),
                "bfluid": bfluid_dir.as_ref().map(|dir| json!({"dir":dir, "frames":layers["liquid"]["frames"]})),
            },
            "elapsed_ms": 0.0,
        }));
    }
    // Stage a keyed bake without a requested cache on scratch disk, keeping
    // only one decoded sample in memory. The resulting .blend is self-contained.
    let scratch = (playback == Playback::Keyed && bfluid_dir.is_none())
        .then(tempfile::tempdir)
        .transpose()
        .map_err(|e| fluid_error(e.into()))?;
    let mesh_dir = bfluid_dir
        .as_deref()
        .or_else(|| scratch.as_ref().map(|d| d.path()));
    if let Some(dir) = &vdb_dir
        && layers.contains(&Layer::Vdb)
    {
        create_dir("vdb_dir", dir)?;
    }
    if let Some(dir) = mesh_dir
        && has_mesh
    {
        create_dir("sequence_dir", dir)?;
    }

    let slot = super::gpu::solver_slot(ctx.config)?;
    // Drop GPU buffers before releasing admission, including on cancellation.
    let mut session = session;
    let started = Instant::now();
    let mut step_ms = 0.0f64;
    let mut mesh_ms = 0.0f64;
    let mut peak_particles = 0u32;
    let mut peak_whitewater = 0u32;
    let mut peak_bricks = 0u32;
    let mut max_temp_k = 0.0f32;
    let mut surface_frames = 0u32;
    let mut final_surfaces = BTreeMap::new();
    let mut live_counts = BTreeMap::<Layer, u32>::new();
    let mut vertices = 0usize;
    let mut triangles = 0usize;
    let mut overflow = false;
    let steps = sequence.steps().map_err(fluid_error)?;
    for step in 0..steps {
        if super::jobs::is_cancelled() {
            return Err(fluid_error(FluidError::Cancelled));
        }
        let telemetry = session.step_frame().map_err(fluid_error)?;
        if let Some(liquid) = &telemetry.liquid {
            step_ms += liquid.step_ms;
            peak_particles = peak_particles.max(liquid.particle_count);
            peak_whitewater = peak_whitewater.max(liquid.whitewater_count);
        }
        if let Some(gas) = &telemetry.gas {
            step_ms += gas.step_ms;
            peak_bricks = peak_bricks.max(gas.active_bricks);
            max_temp_k = max_temp_k.max(gas.max_temp_k);
        }
        let Some(frame) = sequence.frame_at(step) else {
            continue;
        };
        for &layer in &layers {
            let dir = if layer == Layer::Vdb {
                vdb_dir.as_deref()
            } else {
                mesh_dir
            };
            let Some(surface) = sequence
                .capture(&mut session, layer, frame, dir)
                .map_err(fluid_error)?
            else {
                continue;
            };
            let mesh = &surface.mesh;
            mesh_ms += mesh.extract_ms;
            if mesh.is_empty() {
                continue;
            }
            *live_counts.entry(layer).or_default() += 1;
            if layer == Layer::Liquid {
                surface_frames += 1;
                vertices = mesh.vertex_count();
                triangles = mesh.triangle_count();
                overflow |= mesh.vertex_overflow || mesh.triangle_overflow;
            }
            if playback == Playback::Last {
                final_surfaces.insert(layer, surface);
            }
        }
    }

    let adapter = session.adapter_summary();
    drop(session);
    drop(slot);

    if mode == SolverMode::Liquid && layers == [Layer::Liquid] && surface_frames == 0 {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            format!(
                "The GPU liquid bake produced no surface mesh over frames {frame_start}..{frame_end}"
            ),
        )
        .with_hint("Check that the emitters lie inside domain_min..domain_max, that their frame window overlaps the bake range, and that the preset actually seeds particles.")
        .with_details(json!({
            "mode": "liquid",
            "resolution": resolution,
            "frame_start": frame_start,
            "frame_end": frame_end,
            "emitters": liquid_emitters,
            "colliders": collider_count,
        })));
    }

    if let Some(dir) = root {
        sequence.seal(dir).map_err(fluid_error)?;
    }
    let publish_start = Instant::now();
    let published = match playback {
        Playback::Keyed => playback::keyed(
            engine,
            mesh_dir.expect("keyed bake stages its frames"),
            &sequence,
            &output_object,
            &materials,
        )?,
        Playback::Last if !final_surfaces.is_empty() => {
            playback::last(engine, &output_object, final_surfaces, &materials)?
        }
        _ => vec![],
    };
    let publish_ms = round_ms(publish_start.elapsed().as_secs_f64() * 1000.0);
    let mut layers = sequence.summary();
    if mesh_dir.is_none() {
        for &layer in sequence.layers.keys().filter(|&&l| l != Layer::Vdb) {
            layers[layer.name()]["frames"] = json!(frame_count.div_ceil(sequence.output.stride));
            layers[layer.name()]["nonempty"] = json!(live_counts.get(&layer).copied().unwrap_or(0));
        }
    }
    let elapsed_ms = round_ms(started.elapsed().as_secs_f64() * 1000.0);
    let frames = f64::from(steps);
    let adapter = adapter.map(|summary| {
        json!({
            "name": summary.name,
            "backend": summary.backend,
            "device_type": summary.device_type,
        })
    });
    let details = json!({
        "mode": mode,
        "preset": preset,
        "resolution": resolution,
        "domain_min": domain_min,
        "domain_max": domain_max,
        "gravity": gravity,
        "fps": fps,
        "max_particles": max_particles,
        "emitters": liquid_emitters,
        "gas_emitters": gas_emitters,
        "colliders": collider_count,
        "output_object": output_object,
        "playback": playback,
        "collection": (playback == Playback::Keyed).then_some(&output_object),
        "publish_ms": publish_ms, "steps": steps,
        "sequence_dir": root, "manifest": root.map(|d| d.join(MANIFEST)),
        "layers": layers, "preroll":sequence.output.preroll, "stride":sequence.output.stride,
        "mesh": {
            "frames": surface_frames,
            "uploads": published.len(),
            "vertices": vertices,
            "triangles": triangles,
            "overflow": overflow,
            "avg_ms": mesh_ms / frames,
        },
        "vdb": vdb_dir.as_ref().filter(|_| sequence.layers.contains_key(&Layer::Vdb)).map(|dir| json!({
            "dir": dir.display().to_string(),
            "frames": layers["vdb"]["frames"],
            "bytes": layers["vdb"]["bytes"],
            "include_velocity": include_velocity,
        })),
        "bfluid": bfluid_dir.as_ref().filter(|_| sequence.layers.contains_key(&Layer::Liquid)).map(|dir| json!({
            "dir": dir.display().to_string(),
            "frames": layers["liquid"]["frames"],
            "bytes": layers["liquid"]["bytes"],
        })),
        "adapter": adapter,
        "liquid": {
            "particles_peak": peak_particles,
            "whitewater_peak": peak_whitewater,
        },
        "gas": {
            "active_bricks_peak": peak_bricks,
            "max_temp_k": max_temp_k,
        },
        "avg_step_ms": step_ms / frames,
        "avg_frame_ms": elapsed_ms / frames,
    });

    Ok(json!({
        "count": 1,
        "baked": [json!({
            "object": output_object,
            "objects": published,
            "kind": "FLUID",
            "frame_start": frame_start,
            "frame_end": frame_end,
            "frame_count": frame_count,
            "elapsed_ms": elapsed_ms,
        })],
        "skipped": [],
        "errors": [],
        "frame_start": frame_start,
        "frame_end": frame_end,
        "frame_step": 1,
        "total_frames": frame_count,
        "types": ["fluid"],
        "requested_objects": objects,
        "solver": "GPU",
        "gpu_fluid": details,
        "elapsed_ms": elapsed_ms,
    }))
}

// ---------------------------------------------------------------------------
// Request parsing
// ---------------------------------------------------------------------------

/// Validate the requested frame window and return `(frame_count, first_frame)`.
///
/// Both ends must fit the solver's `u32` clock, and the inclusive count is derived with
/// checked arithmetic: `frame_end` at `u32::MAX` makes `0..=frame_end` one frame longer
/// than a `u32` holds, which used to wrap the count instead of failing.
fn frame_window(frame_start: i64, frame_end: i64) -> Result<(u32, u32), CommandError> {
    if frame_start < 0 {
        return Err(validation(
            format!("frame_start ({frame_start}) must be >= 0 for solver=GPU"),
            "The GPU solver starts at frame 0; pass frame_start: 0 or later.",
        ));
    }
    if frame_end < frame_start {
        return Err(validation(
            format!("frame_end ({frame_end}) must be >= frame_start ({frame_start})"),
            "For a single-frame bake pass frame_start: 12, frame_end: 12.",
        ));
    }
    let convert = |label: &str, frame: i64| {
        u32::try_from(frame).map_err(|_| {
            validation(
                format!("{label} ({frame}) is beyond the GPU solver's frame range"),
                "Bake a range inside 0..=4294967295.",
            )
        })
    };
    let first = convert("frame_start", frame_start)?;
    let last = convert("frame_end", frame_end)?;
    let count = (last - first).checked_add(1).ok_or_else(|| {
        validation(
            format!(
                "The frame range {first}..={last} holds more frames than the GPU solver can count"
            ),
            "Bake at most 4294967295 frames.",
        )
    })?;
    Ok((count, first))
}

// ---------------------------------------------------------------------------
// Cache resume, emitter windows and overwrite
// ---------------------------------------------------------------------------

/// Move an explicit emitter window onto the bake's frame range.
///
/// Emitters count frames from the session's own clock, which starts at 0, so a bake over
/// `12..=12` steps session frame 0 and a window written for the scene (`start_frame:
/// 12`) would never match. Shifting the window down by the range's first frame makes it
/// mean scene frames again; a window that had already closed before the range emits on
/// no frame at all, which `false` reports so the caller can disable the emitter.
fn shift_window(start_frame: &mut u32, end_frame: &mut Option<u32>, frame_start: u32) -> bool {
    if end_frame.is_some_and(|end| end < frame_start) {
        return false;
    }
    *start_frame = start_frame.saturating_sub(frame_start);
    if let Some(end) = end_frame {
        *end = end.saturating_sub(frame_start);
    }
    true
}

/// `overwrite` for a script bake: the flat `ba.fluid.solve({overwrite: false})` form,
/// or the nested `gpu_fluid.overwrite`; the default bakes and rewrites.
fn overwrite_flag(map: &Map<String, Value>, gpu_fluid: &Value) -> Result<bool, CommandError> {
    let value = get(map, "overwrite").or_else(|| {
        gpu_fluid
            .as_object()
            .and_then(|object| get(object, "overwrite"))
    });
    match value {
        None => Ok(true),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(other) => Err(validation(
            format!("'overwrite' must be a boolean, got {other}"),
            "Pass overwrite: true (default) to rewrite existing cache frames, or false to keep a complete cache and report it skipped.",
        )),
    }
}

/// Resolve `gpu_fluid` into a fully validated plan (no GPU work).
fn gpu_fluid_plan(
    blend_file: &str,
    params: &Value,
    dirs: &CacheDirs,
) -> Result<GpuFluidPlan, CommandError> {
    let empty = Value::Object(Map::new());
    let params = if params.is_null() { &empty } else { params };
    let Some(map) = params.as_object() else {
        return Err(validation(
            "'gpu_fluid' must be an object",
            "Pass gpu_fluid: {\"mode\": \"liquid\", \"preset\": \"arterial_blood\", \"resolution\": [64, 64, 64]} or omit it.",
        ));
    };

    let scene = match get(map, "scenario").or_else(|| get(map, "scene")) {
        None => None,
        Some(Value::String(raw)) => Some(Scene::parse(raw).ok_or_else(|| {
            validation(
                format!("Unknown fluid scenario/scene '{raw}'"),
                "Use scenario: \"wall_splat_rivulets\", \"lake_splash\", \"swamp_plunge\", \"blood_spray\", \"fireball\" or \"smoke_plume\" (aliases: \"blood_wall_splat\", \"adhesion_probe\"), or drop it to build a custom domain.",
            )
        })?),
        Some(other) => {
            return Err(validation(
                format!("'scenario'/'scene' must be a string, got {other}"),
                "Use scenario: \"wall_splat_rivulets\", \"lake_splash\", \"swamp_plunge\", \"blood_spray\", \"fireball\" or \"smoke_plume\".",
            ));
        }
    };
    let scene_mode = scene.map(|scene| {
        if scene.is_gas() {
            SolverMode::Gas
        } else {
            SolverMode::Liquid
        }
    });
    let mode = match get(map, "mode") {
        None => scene_mode.unwrap_or(SolverMode::Liquid),
        Some(Value::String(raw)) => {
            let mode = parse_mode(raw)?;
            if let Some(scene) = scene
                && !scene.supports(mode)
            {
                return Err(validation(
                    format!("mode \"{raw}\" cannot run the \"{}\" scene", scene.label()),
                    "blood_wall_splat and adhesion_probe are liquid scenes, fireball is a gas scene; mode \"coupled\" runs either.",
                ));
            }
            mode
        }
        Some(other) => {
            return Err(validation(
                format!("'mode' must be a string, got {other}"),
                "Use mode: \"liquid\", \"gas\" or \"coupled\".",
            ));
        }
    };

    let mut domain = DomainConfig::default();
    let mut liquid: Vec<LiquidEmitter> = Vec::new();
    let mut gas: Vec<GasEmitter> = Vec::new();
    let mut colliders: Vec<Collider> = Vec::new();
    let mut thin_film: Option<ba_fluid_gpu::thin_film::ThinFilmConfig> = None;
    let mut shallow_water: Option<ba_fluid_gpu::shallow_water::ShallowWaterConfig> = None;
    match scene {
        None => {
            domain.resolution = DEFAULT_RESOLUTION;
            domain.boundaries = match mode {
                SolverMode::Liquid => BoundaryMask::all_closed(),
                SolverMode::Gas => BoundaryMask::open_sides_and_top(),
                SolverMode::Coupled => BoundaryMask::open_top(),
            };
        }
        Some(Scene::Scenario(preset)) => {
            let bundle = bench_scene::build_scenario(preset, SCENE_RESOLUTION, SCENE_PARTICLES);
            domain = bundle.domain;
            liquid = bundle.liquid_emitters;
            gas = bundle.gas_emitters;
            colliders = bundle.colliders;
            thin_film = bundle.thin_film;
            shallow_water = bundle.shallow_water;
        }
        Some(Scene::BloodWallSplat) => {
            let (built, emitters, obstacles) =
                bench_scene::blood_wall_splat_and_crown_splash(SCENE_RESOLUTION, SCENE_PARTICLES);
            domain = built;
            liquid = emitters;
            colliders = obstacles;
        }
        Some(Scene::AdhesionProbe) => {
            let (built, emitters, obstacles) = bench_scene::vertical_wall_adhesion_probe(true);
            domain = built;
            liquid = emitters;
            colliders = obstacles;
        }
    }
    domain.mode = mode;
    // A coupled solve meshes the liquid phase, so choosing it enables meshing: the fireball
    // scene builds with meshing off (a gas-only bake has no surface), which must not carry
    // over and silently deny the coupled bake its surface.
    if mode == SolverMode::Coupled {
        domain.meshing.enabled = true;
    }

    if let Some(value) = get(map, "preset") {
        let Some(raw) = value.as_str() else {
            return Err(validation(
                format!("'preset' must be a string, got {value}"),
                "Liquid presets: arterial_blood, thick_blood, water, ooze, honey. Gas presets: fire, smoke, explosion, steam.",
            ));
        };
        match mode {
            SolverMode::Gas => {
                let Some(preset) = gas_preset(raw) else {
                    return Err(validation(
                        format!("Unknown gas preset '{raw}'"),
                        GAS_PRESET_HINT,
                    ));
                };
                domain.gas = GasConfig::from_preset(preset);
            }
            SolverMode::Liquid => {
                let Some(preset) = liquid_preset(raw) else {
                    return Err(validation(
                        format!("Unknown liquid preset '{raw}'"),
                        LIQUID_PRESET_HINT,
                    ));
                };
                domain.liquid = LiquidConfig::from_preset(preset);
            }
            SolverMode::Coupled => {
                if let Some(preset) = liquid_preset(raw) {
                    domain.liquid = LiquidConfig::from_preset(preset);
                } else if let Some(preset) = gas_preset(raw) {
                    domain.gas = GasConfig::from_preset(preset);
                } else {
                    return Err(validation(
                        format!("Unknown fluid preset '{raw}'"),
                        "Liquid presets: arterial_blood, thick_blood, water, ooze, honey. Gas presets: fire, smoke, explosion, steam.",
                    ));
                }
            }
        }
    }

    if let Some(value) = get(map, "resolution") {
        domain.resolution = resolution(value)?;
    }
    if let Some(value) = get(map, "domain_min") {
        domain.domain_min = vec3(value, "domain_min")?;
    }
    if let Some(value) = get(map, "domain_max") {
        domain.domain_max = vec3(value, "domain_max")?;
    }
    if let Some(value) = get(map, "gravity") {
        domain.gravity = vec3(value, "gravity")?;
    }
    if let Some(value) = get(map, "fps") {
        domain.fps = number(value, "fps")?;
    }
    if let Some(value) = get(map, "max_particles") {
        domain.liquid.max_particles = count(value, "max_particles")?;
    }

    if let Some(value) = get(map, "emitters") {
        liquid = liquid_emitters(value)?;
    }
    if let Some(value) = get(map, "gas_emitters") {
        gas = gas_emitters(value)?;
    }
    if let Some(value) = get(map, "colliders") {
        colliders = colliders_from(value)?;
    }
    thin_film = configure_patch(map, "thin_film", thin_film)?;
    shallow_water = configure_patch(map, "shallow_water", shallow_water)?;
    if mode == SolverMode::Gas && (thin_film.is_some() || shallow_water.is_some()) {
        return Err(validation(
            "2D surfaces require a liquid domain",
            "Use mode: \"liquid\" or \"coupled\".",
        ));
    }

    // Only an explicit `gpu_fluid.output_object` names the object the surface replaces.
    // The `objects` filter says what to bake, never consent to overwriting one of those
    // meshes: without `output_object` the surface goes to its own dedicated object.
    let output_object = output_name(map, "output_object")?;
    finish_plan(
        domain,
        liquid,
        gas,
        colliders,
        thin_film,
        shallow_water,
        output_object,
        cache_dirs(blend_file, map, dirs, mode)?,
        map,
    )
}

fn option<T: DeserializeOwned>(
    map: &Map<String, Value>,
    key: &str,
) -> Result<Option<T>, CommandError> {
    get(map, key)
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|e| {
                validation(
                    format!("Invalid {key}: {e}"),
                    "See ba describe bake.physics --full.",
                )
            })
        })
        .transpose()
}

fn output_name(map: &Map<String, Value>, key: &str) -> Result<String, CommandError> {
    let name: String = option(map, key)?.unwrap_or_else(|| DEFAULT_OUTPUT_OBJECT.to_owned());
    let name = name.trim();
    if name.is_empty() || name.len() > 255 || name.contains('\0') {
        return Err(validation(
            format!("Invalid '{key}'"),
            "Use a non-empty Blender object name (max 255 bytes).",
        ));
    }
    Ok(name.to_owned())
}

/// Partial overrides inherit the scenario (e.g. swamp drag), not generic lake defaults.
fn configure_patch<T: Default + serde::Serialize + DeserializeOwned>(
    map: &Map<String, Value>,
    key: &str,
    preset: Option<T>,
) -> Result<Option<T>, CommandError> {
    match get(map, key) {
        None => Ok(preset),
        Some(Value::Bool(false)) => Ok(None),
        Some(Value::Bool(true)) => Ok(Some(preset.unwrap_or_default())),
        Some(value @ Value::Object(_)) => {
            let fields = with_defaults(json!(preset.unwrap_or_default()), value);
            serde_json::from_value(fields).map(Some).map_err(|e| {
                validation(
                    format!("Invalid {key}: {e}"),
                    "Pass true, false, or supported 2D solver fields.",
                )
            })
        }
        _ => Err(validation(
            format!("Invalid {key}"),
            "Pass true, false or a configuration object.",
        )),
    }
}

/// The `vdb_dir` / `bfluid_dir` of a plan.
///
/// A directory the caller already resolved (`dirs`) wins; otherwise the request's own
/// `vdb_dir` / `bfluid_dir` is expanded (Blender's `//` rule).
fn cache_dirs(
    blend_file: &str,
    map: &Map<String, Value>,
    dirs: &CacheDirs,
    mode: SolverMode,
) -> Result<(Option<PathBuf>, Option<PathBuf>), CommandError> {
    let vdb_dir = match dirs.vdb_dir.clone() {
        Some(dir) => Some(dir),
        None => directory(blend_file, map, "vdb_dir")?,
    };
    let bfluid_dir = match dirs.bfluid_dir.clone() {
        Some(dir) => Some(dir),
        None => directory(blend_file, map, "bfluid_dir")?,
    };
    let sequence = match &dirs.sequence_dir {
        Some(path) => Some(path.clone()),
        None => directory(blend_file, map, "sequence_dir")?,
    };
    if sequence.is_some() && bfluid_dir.is_some() {
        return Err(validation(
            "Conflicting cache directories",
            "Pass sequence_dir or bfluid_dir, not both.",
        ));
    }
    let volume = sequence
        .as_ref()
        .filter(|_| mode != SolverMode::Liquid)
        .cloned();
    let mesh = sequence.filter(|_| mode != SolverMode::Gas);
    Ok((vdb_dir.or(volume), bfluid_dir.or(mesh)))
}

/// Validate the domain and finish the plan.
// The parsed parts of one bake plan, assembled at its single call site.
#[allow(clippy::too_many_arguments)]
fn finish_plan(
    domain: DomainConfig,
    liquid: Vec<LiquidEmitter>,
    gas: Vec<GasEmitter>,
    colliders: Vec<Collider>,
    thin_film: Option<ba_fluid_gpu::thin_film::ThinFilmConfig>,
    shallow_water: Option<ba_fluid_gpu::shallow_water::ShallowWaterConfig>,
    output_object: String,
    caches: (Option<PathBuf>, Option<PathBuf>),
    map: &Map<String, Value>,
) -> Result<GpuFluidPlan, CommandError> {
    let (vdb_dir, bfluid_dir) = caches;
    if vdb_dir.is_some() && domain.mode == SolverMode::Liquid {
        return Err(validation(
            "'vdb_dir' needs mode \"gas\" or \"coupled\"",
            "Gas, smoke, fire and explosion frames are the OpenVDB sequence; liquid surfaces go to output_object and bfluid_dir.",
        ));
    }
    if bfluid_dir.is_some() && domain.mode == SolverMode::Gas {
        return Err(validation(
            "'bfluid_dir' needs mode \"liquid\" or \"coupled\"",
            "A gas-only solve has no liquid surface to cache; write the volume with vdb_dir.",
        ));
    }
    let include_velocity = match get(map, "include_velocity") {
        None => true,
        Some(Value::Bool(include)) => *include,
        Some(other) => {
            return Err(validation(
                format!("'include_velocity' must be a boolean, got {other}"),
                "Pass include_velocity: true (default) to write the velocity grid into each .vdb frame.",
            ));
        }
    };
    let allow_overlap = match get(map, "allow_overlap") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(other) => {
            return Err(validation(
                format!("'allow_overlap' must be a boolean, got {other}"),
                "Pass allow_overlap: true only if you intentionally overlap emitters/colliders.",
            ));
        }
    };
    let sidecar = match get(map, "format").and_then(Value::as_str) {
        Some("obj") => Some(Sidecar::Obj),
        Some("ply") => Some(Sidecar::Ply),
        Some("bfluid") if domain.mode != SolverMode::Gas => None,
        Some("vdb") if domain.mode == SolverMode::Gas => None,
        None if get(map, "format").is_none() => None,
        _ => {
            return Err(validation(
                "Invalid fluid format",
                "Choose bfluid, obj, ply for meshes or vdb for gas.",
            ));
        }
    };
    let output = Output {
        include_velocity,
        sidecar,
        layers: option(map, "layers")?,
        preroll: option(map, "preroll")?.unwrap_or(0),
        stride: option(map, "stride")?.unwrap_or(1),
        ..Output::default()
    };
    let playback = option(map, "playback")?;
    if (sidecar.is_some() || playback == Some(Playback::None))
        && bfluid_dir.is_none()
        && domain.mode != SolverMode::Gas
    {
        return Err(validation(
            "Disk export needs a directory",
            "Set sequence_dir to the destination directory.",
        ));
    }
    if output
        .layers
        .as_ref()
        .is_some_and(|layers| layers.contains(&Layer::Vdb))
        && vdb_dir.is_none()
    {
        return Err(validation(
            "The vdb layer needs a directory",
            "Pass vdb_dir or sequence_dir.",
        ));
    }
    if domain.mode == SolverMode::Gas && (sidecar.is_some() || playback == Some(Playback::Keyed)) {
        return Err(validation(
            "Gas has no mesh playback",
            "Use vdb_dir to export gas.",
        ));
    }
    domain.validate().map_err(fluid_error)?;
    Ok(GpuFluidPlan {
        domain,
        liquid,
        gas,
        colliders,
        thin_film,
        shallow_water,
        allow_overlap,
        output_object,
        vdb_dir,
        bfluid_dir,
        output,
        playback,
        materials: option(map, "materials")?.unwrap_or_default(),
    })
}

/// Canonical high-level scenarios & legacy shorthand scenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scene {
    Scenario(bench_scene::ScenarioPreset),
    BloodWallSplat,
    AdhesionProbe,
}

impl Scene {
    fn parse(raw: &str) -> Option<Self> {
        if let Some(preset) = bench_scene::ScenarioPreset::parse(raw) {
            return Some(Self::Scenario(preset));
        }
        Some(match normalize_key(raw).as_str() {
            "bloodwallsplat" | "blood" => Self::BloodWallSplat,
            "adhesionprobe" | "adhesion" => Self::AdhesionProbe,
            _ => return None,
        })
    }

    fn is_gas(self) -> bool {
        matches!(self, Self::Scenario(s) if s.is_gas())
    }

    fn supports(self, mode: SolverMode) -> bool {
        if self.is_gas() {
            mode != SolverMode::Liquid
        } else {
            mode != SolverMode::Gas
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Scenario(s) => s.name(),
            Self::BloodWallSplat => "blood_wall_splat",
            Self::AdhesionProbe => "adhesion_probe",
        }
    }
}

// ---------------------------------------------------------------------------
// Emitters and colliders
// ---------------------------------------------------------------------------

/// Liquid emitters from `gpu_fluid.emitters` (defaults fill every omitted key).
fn liquid_emitters(value: &Value) -> Result<Vec<LiquidEmitter>, CommandError> {
    let items = as_array(value, "emitters")?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let defaults = json!({
            "id": format!("liquid_emitter_{}", index + 1),
            "initial_velocity": [0.0, 0.0, 0.0],
            "continuous": false,
            "particles_per_cell": 2,
            "start_frame": 0,
            "end_frame": null,
            "jitter": 0.25,
            "enabled": true,
        });
        let filled = with_defaults(defaults, item);
        let tagged = tagged_shape(&filled, &LIQUID_SHAPES, "emitters", index)?;
        out.push(from_json(tagged, "emitters", index)?);
    }
    Ok(out)
}

/// Gas emitters from `gpu_fluid.gas_emitters` (defaults fill every omitted key).
fn gas_emitters(value: &Value) -> Result<Vec<GasEmitter>, CommandError> {
    let items = as_array(value, "gas_emitters")?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let defaults = json!({
            "id": format!("gas_emitter_{}", index + 1),
            "density": 1.0,
            "temperature_k": 1800.0,
            "fuel": 1.0,
            "speed": 2.0,
            "emission_rate": 1.0,
            "start_frame": 0,
            "end_frame": null,
            "enabled": true,
        });
        let filled = with_defaults(defaults, item);
        let tagged = tagged_shape(&filled, &GAS_SHAPES, "gas_emitters", index)?;
        out.push(from_json(tagged, "gas_emitters", index)?);
    }
    Ok(out)
}

/// Colliders from `gpu_fluid.colliders` (defaults fill every omitted key).
fn colliders_from(value: &Value) -> Result<Vec<Collider>, CommandError> {
    let items = as_array(value, "colliders")?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let defaults = json!({
            "id": format!("collider_{}", index + 1),
            "linear_velocity": [0.0, 0.0, 0.0],
            "angular_velocity": [0.0, 0.0, 0.0],
            "sticky": false,
            "friction_override": null,
            "adhesion_override": null,
            "enabled": true,
        });
        let filled = with_defaults(defaults, item);
        let tagged = tagged_shape(&filled, &COLLIDER_SHAPES, "colliders", index)?;
        out.push(from_json(tagged, "colliders", index)?);
    }
    Ok(out)
}

/// Overlay `given` onto `defaults` (both must be objects to merge).
fn with_defaults(defaults: Value, given: &Value) -> Value {
    let (Value::Object(mut out), Value::Object(given)) = (defaults, given) else {
        return given.clone();
    };
    for (key, item) in given {
        let merged = match out.get(key) {
            Some(existing) if existing.is_object() && item.is_object() => {
                with_defaults(existing.clone(), item)
            }
            _ => item.clone(),
        };
        out.insert(key.clone(), merged);
    }
    Value::Object(out)
}

/// Rewrite a friendly `{"shape": {"type": "sphere", ...}}` into the crate's
/// externally tagged `{"shape": {"Sphere": {...}}}` form, leaving an already
/// tagged shape alone.
fn tagged_shape(
    value: &Value,
    variants: &[&str],
    key: &str,
    index: usize,
) -> Result<Value, CommandError> {
    let Some(object) = value.as_object() else {
        return Err(validation(
            format!("{key}[{index}] must be an object, got {value}"),
            "Each entry is an object with a shape, e.g. {\"shape\": {\"type\": \"sphere\", \"center\": [0, 0, 1], \"radius\": 0.25}}.",
        ));
    };
    let Some(shape) = object.get("shape").and_then(Value::as_object) else {
        // Missing or malformed shapes are reported by the typed deserialiser.
        return Ok(value.clone());
    };
    let friendly = shape
        .get("type")
        .or_else(|| shape.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let (tag, friendly) = match friendly {
        Some(tag) => (tag, true),
        None if shape.len() == 1 => match shape.keys().next() {
            Some(tag) => (tag.clone(), false),
            None => return Ok(value.clone()),
        },
        None => return Ok(value.clone()),
    };
    let Some(variant) = canonical_variant(&tag, variants) else {
        return Err(validation(
            format!("{key}[{index}]: unknown shape '{tag}'"),
            format!("Use one of {variants:?} (e.g. \"type\": \"sphere\")."),
        ));
    };
    let fields = if friendly {
        let mut fields = shape.clone();
        fields.remove("type");
        fields.remove("kind");
        fields
    } else {
        // Already externally tagged: the variant's value holds the fields.
        match shape.get(&tag) {
            Some(Value::Object(fields)) => fields.clone(),
            Some(_) | None => return Ok(value.clone()),
        }
    };
    let mut shape = Map::new();
    shape.insert(variant.to_string(), Value::Object(fields));
    let mut out = object.clone();
    out.insert("shape".to_string(), Value::Object(shape));
    Ok(Value::Object(out))
}

/// The shape variant named by `tag`, matched case-, `-`- and `_`-insensitively.
fn canonical_variant<'a>(tag: &str, variants: &[&'a str]) -> Option<&'a str> {
    let key = normalize_key(tag);
    variants
        .iter()
        .copied()
        .find(|variant| normalize_key(variant) == key)
}

/// Lowercase ASCII alphanumerics only, so `crown_ring`, `Crown Ring` and
/// `crownRing` all name the same thing.
fn normalize_key(raw: &str) -> String {
    raw.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn from_json<T: DeserializeOwned>(
    value: Value,
    key: &str,
    index: usize,
) -> Result<T, CommandError> {
    serde_json::from_value(value).map_err(|error| {
        validation(
            format!("{key}[{index}]: {error}"),
            format!("{key}[{index}] takes the ba-fluid-gpu emitter/collider fields, e.g. {{\"shape\": {{\"type\": \"sphere\", \"center\": [0, 0, 1], \"radius\": 0.25}}}}."),
        )
    })
}

// ---------------------------------------------------------------------------
// Presets and modes
// ---------------------------------------------------------------------------

fn parse_mode(raw: &str) -> Result<SolverMode, CommandError> {
    Ok(match normalize_key(raw).as_str() {
        "liquid" => SolverMode::Liquid,
        "gas" => SolverMode::Gas,
        "coupled" => SolverMode::Coupled,
        _ => {
            return Err(validation(
                format!("Unknown fluid mode '{raw}'"),
                "Use mode: \"liquid\", \"gas\" or \"coupled\".",
            ));
        }
    })
}

fn liquid_preset(name: &str) -> Option<LiquidPreset> {
    Some(match normalize_key(name).as_str() {
        "arterialblood" | "blood" => LiquidPreset::ArterialBlood,
        "thickblood" => LiquidPreset::ThickBlood,
        "water" => LiquidPreset::Water,
        "ooze" => LiquidPreset::Ooze,
        "honey" => LiquidPreset::Honey,
        _ => return None,
    })
}

fn gas_preset(name: &str) -> Option<GasPreset> {
    Some(match normalize_key(name).as_str() {
        "fire" => GasPreset::Fire,
        "smoke" => GasPreset::Smoke,
        "explosion" => GasPreset::Explosion,
        "steam" => GasPreset::Steam,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Parameter readers
// ---------------------------------------------------------------------------

/// A present, non-null value of `key`.
fn get<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| !value.is_null())
}

fn as_array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], CommandError> {
    value.as_array().map(Vec::as_slice).ok_or_else(|| {
        validation(
            format!("'{key}' must be an array, got {value}"),
            format!("Pass {key}: [ ... ] or omit it."),
        )
    })
}

fn object_names(value: &Value) -> Result<Vec<String>, CommandError> {
    let items = as_array(value, "objects")?;
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(validation(
                format!("'objects' must contain only strings, got {item}"),
                "Object names are exact Blender object names, e.g. \"FluidGPU\".",
            ));
        };
        if name.trim().is_empty() {
            return Err(validation(
                "'objects' contains an empty object name",
                "Use exact non-empty object names, or omit objects.",
            ));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

fn integer(value: &Value, key: &str) -> Result<i64, CommandError> {
    value.as_i64().ok_or_else(|| {
        validation(
            format!("'{key}' must be an integer, got {value}"),
            "Frames are whole numbers, e.g. frame_start: 1.",
        )
    })
}

fn number(value: &Value, key: &str) -> Result<f32, CommandError> {
    let parsed = value.as_f64().ok_or_else(|| {
        validation(
            format!("'{key}' must be a number, got {value}"),
            format!("{key} is a scalar, e.g. {key}: 24."),
        )
    })?;
    let parsed = parsed as f32;
    if !parsed.is_finite() {
        return Err(validation(
            format!("'{key}' must be finite, got {value}"),
            format!("{key} is a finite scalar, e.g. {key}: 24."),
        ));
    }
    Ok(parsed)
}

fn count(value: &Value, key: &str) -> Result<u32, CommandError> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            validation(
                format!("'{key}' must be a non-negative integer, got {value}"),
                format!("{key} is a whole particle/iteration count, e.g. {key}: 500000."),
            )
        })
}

fn vec3(value: &Value, key: &str) -> Result<[f32; 3], CommandError> {
    let items = as_array(value, key)?;
    if items.len() != 3 {
        return Err(validation(
            format!("'{key}' must hold exactly 3 numbers, got {}", items.len()),
            format!("Pass {key}: [x, y, z], e.g. [0.0, 0.0, -9.81]."),
        ));
    }
    let mut out = [0.0f32; 3];
    for (axis, item) in items.iter().enumerate() {
        out[axis] = number(item, key)?;
    }
    Ok(out)
}

fn resolution(value: &Value) -> Result<[u32; 3], CommandError> {
    let items = as_array(value, "resolution")?;
    if items.len() != 3 {
        return Err(validation(
            format!(
                "'resolution' must hold exactly 3 integers, got {}",
                items.len()
            ),
            "Pass resolution: [nx, ny, nz], e.g. [64, 64, 64].",
        ));
    }
    let mut out = [0u32; 3];
    for (axis, item) in items.iter().enumerate() {
        let dimension = count(item, "resolution")?;
        if !(MIN_GRID_RES..=MAX_GRID_RES).contains(&dimension) {
            return Err(validation(
                format!(
                    "resolution[{axis}]={dimension} must be in {MIN_GRID_RES}..={MAX_GRID_RES}"
                ),
                "Each axis is a multiple of 8 between 8 and 512, e.g. [64, 64, 64].",
            ));
        }
        out[axis] = dimension;
    }
    Ok(out)
}

fn directory(
    blend_file: &str,
    map: &Map<String, Value>,
    key: &str,
) -> Result<Option<PathBuf>, CommandError> {
    let Some(value) = get(map, key) else {
        return Ok(None);
    };
    let Some(raw) = value.as_str() else {
        return Err(validation(
            format!("'{key}' must be a directory path, got {value}"),
            format!("Pass {key}: \"//fluid_frames\" or an absolute path, or omit it."),
        ));
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let expanded = crate::expand_path(raw, blend_file)?;
    Ok(Some(PathBuf::from(expanded)))
}

fn create_dir(label: &str, dir: &Path) -> Result<(), CommandError> {
    std::fs::create_dir_all(dir).map_err(|error| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("cannot create {label} '{}': {error}", dir.display()),
        )
        .with_hint("Pass a directory this machine can write to, or omit the directory to skip writing frames.")
    })
}

// ---------------------------------------------------------------------------
// Errors and numbers
// ---------------------------------------------------------------------------

fn validation(message: impl Into<String>, hint: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::ValidationError, message).with_hint(hint)
}

fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// Map a solver failure onto the protocol's error codes, keeping the reason.
fn fluid_error(error: FluidError) -> CommandError {
    let kind = fluid_error_kind(&error);
    let (code, hint) = match &error {
        FluidError::InvalidConfig(_) | FluidError::InvalidGeometry(_) => {
            (ErrorCode::ValidationError, None)
        }
        FluidError::InvalidState(_) => (ErrorCode::InvalidState, None),
        FluidError::Cancelled => (
            ErrorCode::JobCancelled,
            Some("The bake was cancelled; run it again to finish the frame range."),
        ),
        FluidError::MemoryBudgetExceeded { .. } => (
            ErrorCode::ValidationError,
            Some("Lower resolution or max_particles, or raise the domain's memory budget."),
        ),
        FluidError::GpuUnavailable(_) => (
            ErrorCode::InvalidState,
            Some(
                "Run it on a machine with a working Vulkan, Metal or DX12 adapter, or use solver: \"MANTAFLOW\".",
            ),
        ),
        FluidError::GpuExecution(_) => (ErrorCode::InternalError, None),
        FluidError::BufferOverflow { .. } => (
            ErrorCode::InternalError,
            Some("Lower resolution or max_particles so the GPU buffers fit the adapter."),
        ),
        FluidError::Io(_) => (ErrorCode::InternalError, None),
    };
    let mut error = CommandError::new(code, error.to_string())
        .with_details(json!({"source": "ba-fluid-gpu", "kind": kind}));
    if let Some(hint) = hint {
        error = error.with_hint(hint);
    }
    error
}

fn fluid_error_kind(error: &FluidError) -> &'static str {
    match error {
        FluidError::InvalidConfig(_) => "invalid_config",
        FluidError::InvalidState(_) => "invalid_state",
        FluidError::MemoryBudgetExceeded { .. } => "memory_budget_exceeded",
        FluidError::GpuUnavailable(_) => "gpu_unavailable",
        FluidError::GpuExecution(_) => "gpu_execution",
        FluidError::BufferOverflow { .. } => "buffer_overflow",
        FluidError::InvalidGeometry(_) => "invalid_geometry",
        FluidError::Cancelled => "cancelled",
        FluidError::Io(_) => "io",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_fluid_gpu::collider::ColliderShape;
    use ba_fluid_gpu::emitter::{GasEmitterShape, LiquidEmitterShape};

    fn plan(params: Value) -> Result<GpuFluidPlan, CommandError> {
        gpu_fluid_plan("", &params, &CacheDirs::default())
    }

    fn validation_error(params: Value) -> CommandError {
        let error = plan(params).err().expect("expected a validation error");
        assert_eq!(error.code, ErrorCode::ValidationError, "{error:?}");
        error
    }

    #[test]
    fn presets_and_shader_presets_are_pure_data() {
        assert!(!ba_fluid_gpu::gpu_context::is_gpu_initialized());
        let presets = presets_json();
        assert_eq!(presets["crate"], "ba-fluid-gpu");
        assert_eq!(presets["liquid_presets"].as_array().map(Vec::len), Some(6));
        assert_eq!(presets["gas_presets"].as_array().map(Vec::len), Some(5));
        assert_eq!(
            presets["adhesion_presets"].as_array().map(Vec::len),
            Some(5)
        );
        assert_eq!(
            presets["shaders"].as_array().map(Vec::len),
            Some(ba_fluid_gpu::shaders::SHADER_COUNT)
        );

        let blood = shader_preset_json("Arterial Blood").unwrap();
        assert_eq!(blood["kind"], "liquid");
        assert_eq!(blood["name"], "arterial_blood");
        assert_eq!(shader_preset_json("fire").unwrap()["kind"], "volume");
        assert_eq!(shader_preset_json("honey").unwrap()["name"], "honey");
        let error = shader_preset_json("lava").unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationError);
        assert!(error.message.contains("lava"));
        // Neither call above may have created a wgpu instance, adapter or device.
        assert!(!ba_fluid_gpu::gpu_context::is_gpu_initialized());
    }

    #[test]
    fn omitted_gpu_fluid_is_a_64_cube_arterial_blood_bake() {
        let plan = plan(Value::Null).unwrap();
        assert_eq!(plan.domain.mode, SolverMode::Liquid);
        assert_eq!(plan.domain.resolution, DEFAULT_RESOLUTION);
        assert_eq!(plan.domain.liquid.preset, LiquidPreset::ArterialBlood);
        assert_eq!(plan.domain.boundaries, BoundaryMask::all_closed());
        assert_eq!(plan.domain.fps, 24.0);
        assert_eq!(plan.output_object, "FluidGPU");
        assert!(plan.liquid.is_empty());
        assert!(plan.gas.is_empty());
        assert!(plan.colliders.is_empty());
        assert!(plan.vdb_dir.is_none());
        assert!(plan.bfluid_dir.is_none());
        assert!(plan.output.include_velocity);
    }

    #[test]
    fn preset_and_domain_overrides_reach_the_config() {
        let plan = plan(json!({
            "preset": "Thick Blood",
            "resolution": [32, 24, 16],
            "domain_min": [-2.0, -2.0, 0.0],
            "domain_max": [2.0, 2.0, 4.0],
            "gravity": [0.0, 0.0, -3.5],
            "fps": 48,
            "max_particles": 9000,
        }))
        .unwrap();
        assert_eq!(plan.domain.resolution, [32, 24, 16]);
        assert_eq!(plan.domain.domain_min, [-2.0, -2.0, 0.0]);
        assert_eq!(plan.domain.domain_max, [2.0, 2.0, 4.0]);
        assert_eq!(plan.domain.gravity, [0.0, 0.0, -3.5]);
        assert_eq!(plan.domain.fps, 48.0);
        assert_eq!(plan.domain.liquid.preset, LiquidPreset::ThickBlood);
        assert_eq!(plan.domain.liquid.max_particles, 9_000);
        assert!(plan.domain.liquid.viscosity > 0.3);
    }

    #[test]
    fn gas_mode_opens_the_top_and_parses_gas_emitters() {
        let plan = plan(json!({
            "mode": "Gas",
            "preset": "smoke",
            "gas_emitters": [{
                "shape": {"type": "sphere", "center": [0.0, 0.0, 1.0], "radius": 0.2},
                "temperature_k": 450.0,
            }],
        }))
        .unwrap();
        assert_eq!(plan.domain.mode, SolverMode::Gas);
        assert_eq!(plan.domain.gas.preset, GasPreset::Smoke);
        assert_eq!(plan.domain.boundaries, BoundaryMask::open_sides_and_top());
        assert_eq!(plan.gas.len(), 1);
        assert!(matches!(plan.gas[0].shape, GasEmitterShape::Sphere { .. }));
        assert_eq!(plan.gas[0].id, "gas_emitter_1");
        assert_eq!(plan.gas[0].temperature_k, 450.0);
        assert_eq!(plan.gas[0].emission_rate, 1.0);
        assert!(plan.gas[0].enabled);
    }

    #[test]
    fn liquid_emitters_accept_friendly_and_serialized_shapes() {
        let plan = plan(json!({
            "emitters": [
                {
                    "shape": {
                        "type": "wall_splat",
                        "origin": [0.0, 0.0, 1.0],
                        "target_normal": [1.0, 0.0, 0.0],
                        "radius": 0.2,
                        "speed": 3.0,
                        "spread_angle_rad": 0.2,
                    },
                },
                {
                    "shape": {"Sphere": {"center": [0.0, 0.0, 1.0], "radius": 0.25}},
                    "jitter": 0.5,
                },
            ],
        }))
        .unwrap();
        assert_eq!(plan.liquid.len(), 2);
        assert!(matches!(
            plan.liquid[0].shape,
            LiquidEmitterShape::WallSplat { .. }
        ));
        assert!(matches!(
            plan.liquid[1].shape,
            LiquidEmitterShape::Sphere { .. }
        ));
        assert_eq!(plan.liquid[0].id, "liquid_emitter_1");
        assert_eq!(plan.liquid[1].jitter, 0.5);
        assert!(!plan.liquid[1].continuous);
        assert_eq!(plan.liquid[1].particles_per_cell, 2);
    }

    #[test]
    fn colliders_accept_friendly_shapes_and_fill_defaults() {
        let plan = plan(json!({
            "colliders": [{
                "shape": {"type": "box", "center": [0.7, 0.0, 1.0], "half_extents": [0.15, 0.95, 1.0]},
                "sticky": true,
            }],
        }))
        .unwrap();
        assert_eq!(plan.colliders.len(), 1);
        assert!(matches!(plan.colliders[0].shape, ColliderShape::Box { .. }));
        assert!(plan.colliders[0].sticky);
        assert_eq!(plan.colliders[0].id, "collider_1");
        assert_eq!(plan.colliders[0].linear_velocity, [0.0, 0.0, 0.0]);
        assert!(plan.colliders[0].friction_override.is_none());
    }

    #[test]
    fn scenes_build_their_canonical_setup() {
        let blood = plan(json!({"scene": "blood_wall_splat"})).unwrap();
        assert_eq!(blood.domain.mode, SolverMode::Liquid);
        assert_eq!(blood.domain.resolution, SCENE_RESOLUTION);
        assert_eq!(blood.liquid.len(), 3);
        assert_eq!(blood.colliders.len(), 1);
        // The wall splat is the arterial jet: a nozzle at the back of the domain firing
        // (+X) into the sticky glass wall, not a disc lying on the wall itself.
        let splat = blood
            .liquid
            .iter()
            .find(|emitter| emitter.id == "wall_splat_burst")
            .expect("the canonical wall splat emitter");
        let LiquidEmitterShape::Jet {
            origin,
            direction,
            radius,
        } = splat.shape
        else {
            panic!("the wall splat is a Jet, got {:?}", splat.shape);
        };
        assert!(origin[0] < 0.55, "{origin:?} starts behind the wall");
        assert!(direction[0] > 0.0, "{direction:?} fires +X into the wall");
        assert!(radius > 0.0);
        assert!(splat.continuous);
        assert_eq!(splat.end_frame, Some(12));

        let fireball = plan(json!({"scene": "fireball", "resolution": [48, 48, 48]})).unwrap();
        assert_eq!(fireball.domain.mode, SolverMode::Gas);
        assert_eq!(fireball.domain.gas.preset, GasPreset::Explosion);
        assert_eq!(fireball.domain.resolution, [48, 48, 48]);
        assert_eq!(fireball.gas.len(), 1);
        assert_eq!(fireball.colliders.len(), 1);

        let adhesion = plan(json!({"scene": "adhesion_probe", "preset": "ooze"})).unwrap();
        assert_eq!(adhesion.domain.liquid.preset, LiquidPreset::Ooze);
        assert_eq!(adhesion.domain.resolution, [48, 48, 48]);
        assert_eq!(adhesion.liquid.len(), 1);
    }

    #[test]
    fn a_coupled_bake_enables_liquid_meshing() {
        // The fireball scene disables meshing (a gas-only bake has no surface); running it
        // coupled wants the liquid surface, so choosing Coupled turns meshing back on.
        let coupled = plan(json!({"scene": "fireball", "mode": "coupled"})).unwrap();
        assert_eq!(coupled.domain.mode, SolverMode::Coupled);
        assert!(coupled.domain.meshing.enabled);
        let gas = plan(json!({"scene": "fireball"})).unwrap();
        assert_eq!(gas.domain.mode, SolverMode::Gas);
        assert!(!gas.domain.meshing.enabled);
    }

    #[test]
    fn output_object_is_never_a_requested_object_unless_named() {
        // `objects: ["Hero"]` filters what to bake; it is not permission to replace the
        // Hero mesh with the surface, so the surface gets its own object instead.
        let explicit = gpu_fluid_plan("", &json!({}), &CacheDirs::default()).unwrap();
        assert_eq!(explicit.output_object, DEFAULT_OUTPUT_OBJECT);
        assert_eq!(explicit.output_object, "FluidGPU");
        let chosen = gpu_fluid_plan(
            "",
            &json!({"output_object": "Splash"}),
            &CacheDirs::default(),
        )
        .unwrap();
        assert_eq!(chosen.output_object, "Splash");
        assert_eq!(
            gpu_fluid_plan("", &json!({"output_object": " "}), &CacheDirs::default())
                .err()
                .map(|error| error.code),
            Some(ErrorCode::ValidationError)
        );
    }

    #[test]
    fn blend_relative_cache_directories_are_expanded() {
        let plan = gpu_fluid_plan(
            "/tmp/hero.blend",
            &json!({"mode": "gas", "vdb_dir": "//fluid_cache"}),
            &CacheDirs::default(),
        )
        .unwrap();
        assert_eq!(plan.vdb_dir.as_deref(), Some(Path::new("/tmp/fluid_cache")));
        assert!(plan.bfluid_dir.is_none());
        // A caller-resolved directory wins over the request's own string.
        let resolved = CacheDirs {
            vdb_dir: Some(PathBuf::from("/work/run/vdb")),
            bfluid_dir: None,
            sequence_dir: None,
        };
        let plan = gpu_fluid_plan(
            "/tmp/hero.blend",
            &json!({"mode": "gas", "vdb_dir": "//fluid_cache"}),
            &resolved,
        )
        .unwrap();
        assert_eq!(plan.vdb_dir.as_deref(), Some(Path::new("/work/run/vdb")));
    }

    #[test]
    fn incompatible_modes_and_unknown_values_are_validation_errors() {
        for params in [
            json!({"mode": "plasma"}),
            json!({"mode": "gas", "preset": "arterial_blood"}),
            json!({"mode": "liquid", "preset": "fire"}),
            json!({"scene": "blood_wall_splat", "mode": "gas"}),
            json!({"scene": "fireball", "mode": "liquid"}),
            json!({"scene": "unknown"}),
            json!({"preset": "lava"}),
            json!({"resolution": [7, 64, 64]}),
            json!({"resolution": [64, 64]}),
            json!({"domain_max": [-1.0, 1.0, 2.0]}),
            json!({"gravity": [0.0, 0.0, "down"]}),
            json!({"emitters": [{"shape": {"type": "blob"}}]}),
            json!({"colliders": ["wall"]}),
            json!({"vdb_dir": "/tmp/vdb"}),
            json!({"mode": "gas", "bfluid_dir": "/tmp/cache"}),
            json!({"max_particles": 0}),
        ] {
            validation_error(params);
        }
    }

    #[test]
    fn frame_window_rejects_negative_and_inverted_ranges() {
        assert_eq!(frame_window(1, 24).unwrap(), (24, 1));
        assert_eq!(frame_window(0, 0).unwrap(), (1, 0));
        assert_eq!(frame_window(12, 12).unwrap(), (1, 12));
        for (start, end) in [(-1, 4), (4, 3)] {
            let error = frame_window(start, end).unwrap_err();
            assert_eq!(error.code, ErrorCode::ValidationError);
        }
        // 0..=u32::MAX holds one frame more than a u32 counts, and a frame_end past
        // u32::MAX is outside the solver's clock: both are refused, never wrapped.
        for (start, end) in [(0, i64::from(u32::MAX)), (0, i64::from(u32::MAX) + 1)] {
            let error = frame_window(start, end).unwrap_err();
            assert_eq!(error.code, ErrorCode::ValidationError, "{start}..={end}");
        }
        assert_eq!(
            frame_window(0, i64::from(u32::MAX) - 1).unwrap(),
            (u32::MAX, 0)
        );
    }

    #[test]
    fn emitter_windows_shift_onto_the_bake_range() {
        // A bake over 12..=12 steps session frame 0: a window starting at scene frame
        // 12 emits on that first stepped frame instead of never matching.
        let mut start = 12u32;
        let mut end = Some(12u32);
        assert!(shift_window(&mut start, &mut end, 12));
        assert_eq!((start, end), (0, Some(0)));

        // A window that had already closed before the range emits on nothing.
        let mut start = 2u32;
        let mut end = Some(5u32);
        assert!(!shift_window(&mut start, &mut end, 6));

        // An open-ended window keeps its length, clamped onto the first baked frame.
        let mut start = 3u32;
        let mut end = None;
        assert!(shift_window(&mut start, &mut end, 1));
        assert_eq!((start, end), (2, None));
    }

    #[test]
    fn layers_inherit_preset_values_and_reject_typos() {
        let p = plan(json!({"scene":"swamp_plunge","shallow_water":{"resolution":[32,64]},"layers":["shallow_water"]})).unwrap();
        let cfg = p.shallow_water.unwrap();
        assert_eq!(cfg.resolution, [32, 64]);
        assert_eq!(
            cfg.drag_rate,
            ba_fluid_gpu::shallow_water::ShallowWaterConfig::swamp_plunge().drag_rate
        );
        assert_eq!(p.output.layers, Some(vec![Layer::ShallowWater]));
        for invalid in [
            json!({"layers":["rivulets"]}),
            json!({"thin_film":{"viscosyty":0.07}}),
            json!({"playback":"movie"}),
        ] {
            assert_eq!(validation_error(invalid).code, ErrorCode::ValidationError);
        }
    }
}
