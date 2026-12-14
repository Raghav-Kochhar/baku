use crate::schema::{CommandExample, CommandPlane, CommandSpec};
use ba_protocol::config::{
    CYCLES_DEVICES, DEFAULT_FILE_ROLLBACK_MAX_BYTES, DEFAULT_GPU_SLOTS, DEFAULT_MAX_GPU_SESSIONS,
    DEFAULT_MAX_PARKED_BYTES, DEFAULT_PARKED_TTL_SECS, DEFAULT_RENDER_STALL_SECS,
    DEFAULT_SCRIPT_MAX_SOURCE_BYTES, DEFAULT_SHADER_CACHE_SIZE, FILE_ROLLBACK_MAX_BYTES_CEILING,
    HOST_POLICY_KEYS, MAX_GPU_SESSIONS_CEILING, MAX_PARKED_BYTES_CEILING, PARKED_TTL_SECS_CEILING,
    SCRIPT_MAX_SOURCE_BYTES_CEILING, SHADER_CACHE_SIZE_CEILING,
};
use serde_json::{Value, json};

const CONFIG_KEYS: [&str; 21] = [
    "gpu",
    "default_engine",
    "cycles_device",
    "cache_dir",
    "default_timeout_ms",
    "idle_shutdown_secs",
    "render_stall_secs",
    "log_level",
    "shader_cache_size",
    "gpu_slots",
    "gpu_min_free_mib",
    "gpu_slot_prefix",
    "gpu_slots_for_cpu_renders",
    "gpu_priority",
    "script_max_source_bytes",
    "script_module_paths",
    "file_rollback_max_bytes",
    "tasks",
    "max_gpu_sessions",
    "max_parked_bytes",
    "parked_ttl_secs",
];

/// Keys config.set accepts. Host policy keys are read from the host config file only: a
/// session may not override a machine-wide limit.
fn session_keys() -> Vec<&'static str> {
    CONFIG_KEYS
        .iter()
        .copied()
        .filter(|key| !HOST_POLICY_KEYS.contains(key))
        .collect()
}

fn config_properties() -> Value {
    json!({
        "gpu": {
            "enum": ["auto", true, false],
            "default": "auto",
            "description": "Permit isolated GPU rendering in new sessions. auto detects a usable device. false: Cycles CPU only. BAKU_GPU wins. See session.info gpu.reason."
        },
        "default_engine": {
            "type": "string",
            "enum": ["BLENDER_EEVEE", "CYCLES", "BLENDER_WORKBENCH"],
            "description": "Engine used when a scene is reset or no explicit engine is given."
        },
        "cycles_device": {
            "type": "string",
            "enum": CYCLES_DEVICES,
            "default": "AUTO", "description": "Cycles compute device type, resolved at renderer startup and reported as session.info gpu.cycles_device. AUTO picks the first backend with a usable device in the order OPTIX, CUDA, HIP, ONEAPI, METAL, then CPU. OPTIX/CUDA need NVIDIA, HIP AMD, ONEAPI Intel, METAL Apple silicon. Which device a render uses is scene.cycles.device."
        },
        "cache_dir": {
            "type": ["string", "null"],
            "minLength": 1,
            "description": "Private local shader and kernel cache. null: <runtime folder>/shader-cache. To share across runtimes, use the same trusted local path, writable in each sandbox. BAKU_CACHE_DIR overrides the file; empty selects the runtime default. At startup this root overrides inherited XDG_CACHE_HOME, OPTIX_CACHE_PATH, CUDA_CACHE_PATH, __GL_SHADER_DISK_CACHE_PATH and MESA_SHADER_CACHE_DIR. A failed cache falls back to session scratch (session.info gpu.cache_fallback). Keep driver databases off network mounts."
        },
        "default_timeout_ms": {
            "type": "integer",
            "minimum": 1,
            "maximum": 86400000,
            "description": "Budget of a script.run that passes no timeout_ms: its own work, excluding frame, sheet and sequence renders, GPU admission and initial Cycles kernel compilation; a run past it stops with TIMEOUT and is rolled back. Nothing else bounds a command; clients wait as long as the daemon works on it. Without persist, config.set applies it to this session's next script.run. Env BAKU_DEFAULT_TIMEOUT_MS."
        },
        "idle_shutdown_secs": {
            "type": "integer",
            "minimum": 0,
            "maximum": 604800,
            "description": "Idle deadline, excluding status probes. Eligible GPU-enabled sessions park and exit; others shut down. Save first. 0 disables both."
        },
        "render_stall_secs": {
            "type": "integer",
            "minimum": 0,
            "maximum": 86400,
            "default": DEFAULT_RENDER_STALL_SECS,
            "description": "Stops a multi-frame GPU render that writes no frame for this long (or 10x its slowest frame, if longer) after its first, frame stats included; a single frame and the MP4 encode aren't timed. Ends with TIMEOUT; the scene stays open. GPU admission waits don't count. 0 disables."
        },
        "log_level": {
            "type": "string",
            "enum": ["error", "warn", "info", "debug", "trace"],
            "description": "Daemon log verbosity."
        },
        "shader_cache_size": {
            "type": "integer",
            "minimum": 0,
            "maximum": SHADER_CACHE_SIZE_CEILING,
            "default": DEFAULT_SHADER_CACHE_SIZE,
            "description": "Startup budget in bytes: half for NVIDIA GL/Vulkan or Mesa, one eighth each for OptiX and CUDA, the remainder for Blender SPIR-V (LRU at start and exit). Explicit kernel cache limits and driver opt-outs are honored. Driver granularity, overrides and independently managed kernel archives can affect total disk usage. 0 disables persistent caching; a fallback to session scratch otherwise keeps caching enabled."
        },
        "gpu_slots": {
            "type": "integer",
            "minimum": 0,
            "maximum": 64,
            "default": DEFAULT_GPU_SLOTS,
            "description": "Cap on concurrent GPU renders, machine-wide across every process with the same gpu_slot_prefix. A worker holds a slot only while rendering; beyond the cap renders wait in one fair queue (first come first served within a gpu_priority; no deadline: until admitted or cancelled by job.cancel or the client disconnecting), report their place as gpu_queue, and get gpu_wait_ms. 0 turns admission off. Env BAKU_GPU_SLOTS."
        },
        "gpu_min_free_mib": {
            "type": "integer",
            "minimum": 0,
            "maximum": 1048576,
            "default": 0,
            "description": "VRAM headroom that holds after admission: a render is admitted only while the card's free VRAM (other programs' and idle daemons' use counts) minus what running renders still have reserved minus its own reservation stays at or above this (MiB). A render reserves its session's expected peak (the highest it reached, else 3000 MiB) minus what the session already holds; it waits in the queue, holding no slot. A render alone on the card needs only this much free. 0 = no check. Where VRAM cannot be measured (NVIDIA via NVML only) the check is skipped with a VRAM_UNKNOWN warning. Env BAKU_GPU_MIN_FREE_MIB."
        },
        "gpu_slot_prefix": {
            "type": ["string", "null"],
            "minLength": 1,
            "description": "Lock file prefix of the GPU slots: slot n is an flock on '<prefix>-<n>.lock'. null = per-user default ~/.baku/gpu-slot (whatever BAKU_RUNTIME_DIR says). A shared path shares slots across users; a flock wrapper script's prefix with the same slot count counts both against one budget. Env BAKU_GPU_SLOT_PREFIX."
        },
        "gpu_slots_for_cpu_renders": {
            "type": "boolean",
            "default": false,
            "description": "Queue CPU renders too, except explicit device CPU. Env BAKU_GPU_SLOTS_FOR_CPU_RENDERS."
        },
        "tasks": {
            "type": "boolean",
            "default": true,
            "description": "Tasks shared by agents: ba task, put, wait, status (MCP tools too). false: none of them exists. Read at start. Env BAKU_TASKS."
        },
        "gpu_priority": {
            "type": "object",
            "additionalProperties": {"type": "integer", "minimum": -100, "maximum": 100},
            "default": {},
            "description": "GPU admission priority by session: an exact session name or a prefix ending in '*' (the longest match wins) to -100..100, default 0. A waiting render goes before every waiting render of lower priority; under constant higher-priority load a lower one waits. Persist it ({\"film-*\": 10}) so it covers every matching session, restarts included."
        },
        "script_max_source_bytes": {
            "type": "integer",
            "minimum": 1,
            "maximum": SCRIPT_MAX_SOURCE_BYTES_CEILING,
            "default": DEFAULT_SCRIPT_MAX_SOURCE_BYTES,
            "description": "Cap on a script.run program's UTF-8 source and on each module file it imports. Env BAKU_SCRIPT_MAX_SOURCE_BYTES."
        },
        "file_rollback_max_bytes": {
            "type": "integer",
            "minimum": 0,
            "maximum": FILE_ROLLBACK_MAX_BYTES_CEILING,
            "default": DEFAULT_FILE_ROLLBACK_MAX_BYTES,
            "description": "Cap on the previous contents kept of files image.save and fs.write overwrite, for script.run atomic and snapshot.restore."
        },
        "script_module_paths": {
            "type": "array",
            "items": {"type": "string"},
            "default": [],
            "description": "Read-only directories script.run imports module files from (import './x.js' relative to the importing file, or 'kit/rig.js' under a path); files are only read, never outside these directories. script.run module_paths overrides them per call. Env BAKU_SCRIPT_MODULE_PATHS (';' on Windows, ':' on Unix)."
        },
        "max_gpu_sessions": {
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_GPU_SESSIONS_CEILING,
            "default": DEFAULT_MAX_GPU_SESSIONS,
            "description": "Host limit on warm renderers. Retire the oldest idle replica first. Editors never need a permit."
        },
        "max_parked_bytes": {
            "type": "integer",
            "minimum": 0,
            "maximum": MAX_PARKED_BYTES_CEILING,
            "default": DEFAULT_MAX_PARKED_BYTES,
            "description": "Disk budget in bytes for parked scenes, snapshots and job results. Oldest replaceable copies expire first. 0 disables parking."
        },
        "parked_ttl_secs": {
            "type": "integer",
            "minimum": 0,
            "maximum": PARKED_TTL_SECS_CEILING,
            "default": DEFAULT_PARKED_TTL_SECS,
            "description": "On each park, expire older checkpoints after this many seconds, including unsaved edits. 0 disables expiry. User saves are never deleted."
        }
    })
}

fn config_object() -> Value {
    let required: Vec<Value> = CONFIG_KEYS
        .iter()
        .map(|key| Value::String((*key).to_string()))
        .collect();
    json!({
        "type": "object",
        "description": "Effective daemon configuration: file values plus environment overrides.",
        "properties": config_properties(),
        "required": required,
        "additionalProperties": false
    })
}

pub fn specs() -> Vec<CommandSpec> {
    let key_enum: Vec<Value> = session_keys()
        .iter()
        .map(|key| Value::String((*key).to_string()))
        .collect();

    vec![
        CommandSpec {
            name: "config.get".into(),
            category: "config".into(),
            summary: "Effective configuration and defaults. → session.info: session state.".into(),
            description: "Use config.set for session values. max_gpu_sessions, max_parked_bytes and parked_ttl_secs are host policy: edit the host config file.".into(),
            side_effects: "".into(),
            cost_hint: "Cheap.".into(),
            params_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "config": config_object(),
                    "defaults": config_object()
                },
                "required": ["config", "defaults"]
            }),
            examples: vec![
                CommandExample { params: json!({}), note: "Read the effective config and defaults.".into() },
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Control,
        },
        CommandSpec {
            name: "config.set".into(),
            category: "config".into(),
            summary: "Configure this session. persist:true updates all daemons. → script.run: scene settings.".into(),
            description: "Values are validated against documented types and ranges.\nOne config truth: every daemon re-reads the config file when it changes (before each command, while idle and while queued for the GPU), so persist reaches running daemons too. Without persist the keys apply to this session only and stay over later file changes until it ends.\ngpu, cache_dir and shader_cache_size are read when a daemon starts (they choose its GPU backend and cache environment).\ndefault_engine does not retarget the open scene's render engine.\nHost policy keys are read only from the host config file and rejected here.".into(),
            side_effects: "Live config of this session daemon; with persist the set keys in the user config file (e.g. ~/.config/baku/config.json), which every running daemon then reads; never scene data.".into(),
            cost_hint: "Cheap.".into(),
            params_schema: {
                let mut props = match config_properties() {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                for key in HOST_POLICY_KEYS {
                    props.remove(*key);
                }
                props.insert(
                    "persist".into(),
                    json!({"type": "boolean", "default": false, "description": "Merge the keys set here into the user config file, keeping its other keys: every running and new daemon on this machine uses them (keys a session set without persist stay its own)."}),
                );
                props.insert(
                    "apply_engine".into(),
                    json!({"type": "boolean", "default": true, "description": "Apply cycles_device to a running renderer. A named GPU backend requires one; false stores a session preference only. Persisting a named backend requires validation. Never starts a renderer."}),
                );
                json!({
                    "type": "object",
                    "properties": Value::Object(props),
                    "minProperties": 1,
                    "additionalProperties": false
                })
            },
            result_schema: json!({
                "type": "object",
                "properties": {
                    "updated": {"type": "array", "items": {"type": "string", "enum": key_enum.clone()}, "description": "Keys that were changed."},
                    "config": config_object()
                },
                "required": ["updated", "config"]
            }),
            // The first example's keys lead the short signature: 23 parameters don't all fit,
            // and script_module_paths is the one an agent most needs to know about.
            examples: vec![
                CommandExample { params: json!({"script_module_paths": []}), note: "No module directories for script.run imports.".into() },
                CommandExample { params: json!({"log_level": "debug"}), note: "Verbose logs.".into() },
                CommandExample { params: json!({"default_timeout_ms": 1800000, "idle_shutdown_secs": 0}), note: "Allow 30-minute commands and keep the daemon alive.".into() },
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
    ]
}
