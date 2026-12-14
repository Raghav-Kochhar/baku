use crate::{CommandContext, HandlerRegistry};
use ba_protocol::{CommandError, ErrorCode};
use ba_spec::ResetSpec;
use blender_sys::{BA_ERR_NOT_FOUND, ShimError};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// Milliseconds on [`clock`] when this session last finished work for a client.
static LAST_WORK_MS: AtomicU64 = AtomicU64::new(0);

/// Threads running work for a client right now (the actor's command or job). A
/// client asking meanwhile is told the session is not idle: a render that has been
/// running for minutes is not an idle session holding the GPU.
static WORKING: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

fn clock() -> &'static Instant {
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    CLOCK.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    clock().elapsed().as_millis() as u64
}

/// Note that the session last finished work for a client: a command ran on the actor
/// or a job finished. The daemon's idle shutdown and `idle_seconds` measure from here.
///
/// Liveness and monitoring calls are deliberately not work: `session.ping`,
/// `config.get` and `job.*` are answered on the control plane and
/// never reach this, so polling `ba daemon status` / `ba daemon list` neither keeps
/// an unused session (and its VRAM) alive nor reports it as freshly used.
pub fn mark_work() {
    LAST_WORK_MS.store(now_ms(), Ordering::SeqCst);
}

/// Work started on this thread: a command or a job. `idle_seconds` reads 0 for as
/// long as it runs, and after it finishes the idle window starts at that moment.
pub fn work_started() {
    WORKING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(std::thread::current().id());
}

/// The work `work_started` announced on this thread finished.
pub fn work_finished() {
    mark_work();
    let me = std::thread::current().id();
    let mut working = WORKING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = working.iter().position(|id| *id == me) {
        working.remove(index);
    }
}

fn busy_elsewhere() -> bool {
    let me = std::thread::current().id();
    WORKING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|id| *id != me)
}

/// Whether a command or job is running on a thread other than the caller's.
pub fn working() -> bool {
    busy_elsewhere()
}

/// How long this session has been idle: no command and no job since then, and 0 while
/// one is running (the thread running it reports the gap before it, so `session.info`
/// still answers how long it had been unused).
pub fn idle_for() -> Duration {
    if busy_elsewhere() {
        return Duration::ZERO;
    }
    Duration::from_millis(now_ms().saturating_sub(LAST_WORK_MS.load(Ordering::SeqCst)))
}

/// The network filesystem the daemon's runtime folder is on, when it is one (set at start).
static RUNTIME_FS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Record the network filesystem the runtime folder is on (None: a local one), for session.info.
pub fn set_runtime_fs(fs: Option<String>) {
    let _ = RUNTIME_FS.set(fs);
}

// The cache belongs to the author, not the last renderer to report GPU state.
static CACHE_FALLBACK: OnceLock<Value> = OnceLock::new();

pub fn set_cache_fallback(root: &Path, reason: String) {
    let _ = CACHE_FALLBACK.set(json!({"root":root,"reason":reason}));
}

/// [`idle_for`] in seconds, rounded like `uptime_s`.
pub fn idle_seconds() -> f64 {
    (idle_for().as_secs_f64() * 1000.0).round() / 1000.0
}

/// The hint on a refused operator.
pub const OP_REFUSED_HINT: &str = "Blender's own operators work, except the ones whose work is running Python, which this lib has no interpreter for: for those, use Baku's commands, the native bl_ops operators in script.run, D and C.";

pub fn map_shim_err(e: ShimError) -> CommandError {
    if e.code == blender_sys::BA_ERR_OP_REFUSED {
        return CommandError::new(ErrorCode::ValidationError, e.message).with_hint(OP_REFUSED_HINT);
    }
    let code = match e.code {
        BA_ERR_NOT_FOUND => ErrorCode::NotFound,
        2 => ErrorCode::ValidationError,
        4 => ErrorCode::InvalidState,
        6 => ErrorCode::DriverUnsafe,
        _ => ErrorCode::BlenderError,
    };
    CommandError::new(code, e.message)
}

fn handle_ping(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let init_gpu = params
        .get("init_gpu")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if init_gpu && crate::render_executor::enabled() {
        crate::render_executor::probe(ctx.config)?;
    } else if init_gpu {
        if !ctx.engine.gpu_enabled() {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "init_gpu needs the GPU, but this daemon was started without GPU init (gpu = false)",
            )
            .with_hint(crate::handlers::render::GPU_OPT_IN_HINT));
        }
        let raw = ctx.engine.gpu_info_json().map_err(|e| {
            crate::handlers::gpu::remember_init_error(e.message.clone());
            map_shim_err(e)
        })?;
        crate::handlers::gpu::remember_info(&serde_json::from_str(&raw).unwrap_or(json!({})));
    }
    let gpu = crate::handlers::gpu::state(ctx.engine.gpu_enabled(), false);
    Ok(json!({
        "pong": true,
        "session_id": ctx.state.session_id,
        "blender_version": ctx.engine.version(),
        "uptime_s": (ctx.state.started_at.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        "idle_seconds": idle_seconds(),
        "gpu": gpu,
        "stopping": crate::handlers::jobs::stopping(),
        "protocol": ba_protocol::PROTOCOL_VERSION,
    }))
}

fn handle_info(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    // bpy.data.filepath is the only place the session's file lives: nothing caches a copy that
    // could drift from it (a snapshot or rollback opens a copy and puts the session's back).
    let filepath = ctx.engine.file_path();
    let mut info = json!({
        "session_id": ctx.state.session_id,
        "pid": std::process::id(),
        "blender_version": ctx.engine.version(),
        "uptime_s": (ctx.state.started_at.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        "idle_seconds": idle_seconds(),
        "gpu": crate::handlers::gpu::state(ctx.engine.gpu_enabled(), false),
        "command_count": ctx.state.command_count,
        "registered_commands": ctx.registered_commands.len(),
        "commands": ctx.registered_commands,
        "dirty": ctx.state.dirty,
        "filepath": filepath,
        "current_snapshot": ctx.state.current_snapshot,
        "snapshots_count": ctx.state.snapshots.len(),
        "snapshots": crate::handlers::snapshot::snapshot_rows(ctx.state),
        "build": build_info(),
    });
    if let Some(cache) = CACHE_FALLBACK.get() {
        info["gpu"]["cache_fallback"] = cache.clone();
    }
    if let Some(err) = ctx.state.inputs.inspection_error() {
        info["gpu"]["input_error"] = json!(err);
    }
    if let Some(file) = saved_file_state(&filepath) {
        info["file"] = file;
    }
    // Reported, never blocking: session liveness is a flock in the runtime folder, which a
    // network filesystem only emulates.
    if let Some(Some(fs)) = RUNTIME_FS.get() {
        info["runtime_fs"] = json!(fs);
    }
    if params.get("digest").and_then(Value::as_bool) == Some(true) {
        info["digest"] = scene_digest(ctx)?;
    }
    if params["producer"] == true {
        let bytes = ctx
            .engine
            .file_save_exact_bytes(ctx.state.scratch_dir.join("producer.blend"))
            .map_err(map_shim_err)?;
        let digest = crate::blend_digest::producer_digest(&bytes)
            .map_err(|e| CommandError::new(ErrorCode::InvalidState, e))?;
        let paths = serde_json::from_str(&ctx.engine.external_paths_json().map_err(map_shim_err)?)
            .map_err(|e| {
                CommandError::new(
                    ErrorCode::BlenderError,
                    format!("Cannot enumerate dependencies: {e}"),
                )
            })?;
        // The editor renders nothing on a GPU itself: what this session produced on one came from
        // the renderer that last ran its tasks. Read that, never reserve or start one here.
        let gpu = match crate::render_executor::identity() {
            None => json!("cpu session"),
            Some(None) => json!("gpu session, nothing rendered on a GPU yet"),
            Some(Some(identity)) if identity["error"].is_null() && identity.is_object() => identity,
            Some(Some(identity)) => {
                return Err(CommandError::new(
                    ErrorCode::InvalidState,
                    format!(
                        "The GPU renderer could not report its identity: {}",
                        identity["error"]
                            .as_str()
                            .unwrap_or("no identity in its reply")
                    ),
                )
                .with_hint("Omit recipe and publish with a plain put."));
            }
        };
        let context = json!([
            digest,
            info["build"],
            blender_sys::lib_patch(),
            info["blender_version"],
            filepath,
            ctx.config
        ]);
        info["producer"] = json!(ba_supervisor::tasks::Producer::capture(
            &context,
            &gpu,
            ctx.state.producer_generation,
            paths
        )?);
        // Readable, so a caller can tell why a recipe key changed: what `gpu` hashes.
        info["producer"]["renderer"] = gpu;
    }
    Ok(info)
}

/// Size and modification time of the .blend this session has open, read with one stat and
/// without touching the scene: an agent compares them with what it saw to tell whether
/// anything (another session, another tool) saved over the file since it last read it.
/// None when the session has no file or the path is gone.
fn saved_file_state(path: &str) -> Option<Value> {
    if path.is_empty() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    Some(json!({"size": meta.len(), "mtime": (mtime * 1e6).round() / 1e6}))
}

/// The contact-sheet tile cache's content digest of the scene (crate::blend_digest): one
/// hash for the scene and one per camera digested on its own, as 16 hex digits.
fn scene_digest(ctx: &CommandContext<'_>) -> Result<Value, CommandError> {
    let cameras: Vec<String> = crate::handlers::scene::scene_view(ctx.engine)?
        .of_type("CAMERA")
        .into_iter()
        .map(|camera| camera.name.clone())
        .collect();
    let digest = crate::shots::scene_digest(ctx.engine, &ctx.state.scratch_dir, &cameras)
        .map_err(|message| CommandError::new(ErrorCode::BlenderError, message))?;
    let cameras: serde_json::Map<String, Value> = digest
        .cameras
        .iter()
        .filter(|(_, camera)| camera.isolated)
        .map(|(name, camera)| (name.clone(), json!(format!("{:016x}", camera.local))))
        .collect();
    Ok(json!({"scene": format!("{:016x}", digest.global), "cameras": cameras}))
}

/// Daemon version/commit/date and the loaded lib with the hash of the patch it was built from, which
/// the lib itself reports.
fn build_info() -> Value {
    let (version, commit, date) = crate::BUILD
        .get()
        .copied()
        .unwrap_or(("unknown", "unknown", "unknown"));
    let lib = blender_sys::loaded_lib_path();
    let lib_patch = blender_sys::lib_patch().map(|hash| hash.chars().take(12).collect::<String>());
    json!({
        "version": version,
        "commit": commit,
        "date": date,
        "lib": lib.to_string_lossy(),
        "lib_patch": lib_patch,
    })
}

/// Only seed a *new* scene. AUTO follows scene.cycles.device before it ever
/// starts a renderer; Blender's factory CPU value otherwise bypasses Metal
/// and its shared kernel cache entirely. Never change an opened scene or a
/// script's subsequent choice, and keep the editor itself GPU-free.
pub fn init_scene_device(
    engine: &blender_sys::BlenderEngine,
    config: &ba_protocol::BaConfig,
) -> Result<(), CommandError> {
    if cfg!(target_os = "macos")
        && crate::render_executor::enabled()
        && matches!(config.cycles_device.as_str(), "AUTO" | "METAL")
    {
        engine
            .rna_set_str("scene.cycles.device", "GPU")
            .map_err(map_shim_err)?;
    }
    Ok(())
}

fn handle_reset(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    // The same ResetSpec the pending-reset path describes, so a reset reply does not
    // depend on whether a daemon produced it.
    let reset = ResetSpec::from_params(params);
    ctx.engine
        .file_reset(reset.width, reset.height, reset.samples, reset.fps)
        .map_err(map_shim_err)?;
    init_scene_device(ctx.engine, ctx.config)?;
    if reset.clear_snapshots {
        ctx.state.clear_snapshots();
    }
    // A fresh session's styles are the caller's own, authored here with D and C: they are trusted
    // like any other caller work. A file's are not, until session.open run_scripts says so. The
    // state carries the bit, so the next command derives the engine's from it.
    ctx.state.freestyle_scripts_trusted = true;
    ctx.engine.freestyle_set_allow_scripts(true);
    ctx.state.dirty = false;
    // A reset is a complete outcome, not a partial one: the registry must not put back the dirty
    // flag of the scene it replaced.
    crate::set_dirty_override(Some(false));
    Ok(reset.result())
}

/// The session as it was before a `session.open run_scripts` replaced it: the copy the open rolls
/// back to if a block fails, and everything a reopen cannot restore by itself — its flags and the
/// unsaved image pixels the exact save cannot carry (script::keep_unsaved_pixels).
struct PriorSession {
    copy: std::path::PathBuf,
    filepath: String,
    dirty: bool,
    /// Whether the prior scene's Freestyle style scripts were trusted; a rollback restores the
    /// scene's own permission, never an unconditional grant.
    freestyle_scripts_trusted: bool,
    /// The unsaved pixel buffers of the prior scene's images, as the pre-run copy has them.
    pixels: Vec<crate::handlers::script::KeptPixels>,
}

/// The objects in all of Main (bpy.data.objects), as a plain open reports them: not just the
/// active scene's objects, and never a silent 0 — a count that cannot be read is an error the
/// caller reports instead of a scene that looks empty.
fn live_object_count(ctx: &CommandContext<'_>) -> Result<usize, CommandError> {
    let raw = ctx.engine.scene_inspect_json().map_err(map_shim_err)?;
    let report: Value = serde_json::from_str(&raw).map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("scene.inspect returned invalid JSON: {e}"),
        )
    })?;
    report
        .get("objects_total")
        .and_then(Value::as_u64)
        .map(|count| count as usize)
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::InternalError,
                "scene.inspect reported no objects_total; the session cannot say how many objects Main holds",
            )
        })
}

fn handle_open(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    // Already home-expanded by HandlerRegistry::dispatch.
    let path = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let run_scripts = params
        .get("run_scripts")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // Preflight, before anything is replaced: a nested run_scripts would replace the running
    // program's VM state, and a build without the VM cannot run the file's programs at all — the
    // file must not be opened and then left with a failed open reported.
    if run_scripts && crate::handlers::script::in_script() {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "session.open run_scripts: a script.run program is already running on this thread, and a nested run would replace its VM state",
        )
        .with_hint(
            "Call session.open with run_scripts from its own request; inside a program, D.texts reads the open file's text blocks without running them.",
        ));
    }
    if run_scripts && !crate::handlers::script::scripts_available() {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "session.open run_scripts needs script.run's confined VM, and this ba-daemon was built without it (--no-default-features): nothing was opened",
        )
        .with_hint("Rebuild ba-daemon with its default features, or open the file without run_scripts to keep its scene and skip its programs."));
    }
    // The open is one transaction: with run_scripts, the session as it is now is copied first, so
    // a block that fails leaves it exactly as it was (its file, its dirty flag, its objects)
    // instead of a different file marked clean.
    let prior = if run_scripts {
        let copy = ctx.state.scratch_dir.join(format!(
            "session-open-prior-{}.blend",
            ctx.state.command_count
        ));
        if let Some(dir) = copy.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // The exact save does not carry dirty image buffers (a generated image reopens
        // regenerated, an edited file image as its file is): keep their pixels across the rollback
        // as script.run's own transaction does, before anything replaces the scene.
        let pixels = crate::handlers::script::keep_unsaved_pixels();
        let saved = ctx.engine.file_save_exact(&copy).map_err(|error| {
            map_shim_err(error).with_hint(
                "session.open run_scripts keeps a copy of this session to restore if a block fails, and could not make it: nothing was opened.",
            )
        });
        saved?;
        Some(PriorSession {
            copy,
            filepath: ctx.engine.file_path(),
            dirty: ctx.state.dirty,
            freestyle_scripts_trusted: ctx.state.freestyle_scripts_trusted,
            pixels,
        })
    } else {
        None
    };
    // The file's Freestyle styles run only when the caller asked for its scripts: an untrusted
    // file's styles are fail-closed, and the opt-in is what grants them. The bit is set only once
    // the file really opened (below): a failed open must leave the current scene's permission as
    // it was, not grant it to whatever the failed open left behind.
    let prior_trust = ctx.state.freestyle_scripts_trusted;
    // Opening never executes anything Blender itself would run: its text scripts (any language)
    // run only through run_scripts, in Baku's confined Psychoscript VM below.
    let objects = match ctx.engine.file_open(Path::new(path)) {
        Ok(objects) => objects,
        Err(error) => {
            // Nothing was opened: the prior copy is redundant, and the current scene keeps the
            // permission it already had.
            if let Some(prior) = &prior {
                let _ = std::fs::remove_file(&prior.copy);
            }
            ctx.state.freestyle_scripts_trusted = prior_trust;
            ctx.engine.freestyle_set_allow_scripts(prior_trust);
            return Err(map_shim_err(error));
        }
    };
    ctx.state.dirty = false;
    // The open succeeded: the scene is now the file's, and its styles are trusted only when the
    // caller opted in to its scripts.
    ctx.state.freestyle_scripts_trusted = run_scripts;
    ctx.engine.freestyle_set_allow_scripts(run_scripts);
    let mut result = json!({"path": path, "object_count": objects, "dirty": false});
    let Some(prior) = prior else {
        // A plain open: the file is loaded, nothing ran, and the session is clean.
        crate::set_dirty_override(Some(false));
        return Ok(result);
    };
    match crate::handlers::script::run_text_scripts(ctx) {
        Ok(ran) => {
            // From the live scene after the blocks, not from what the open returned: a block may
            // have added objects (or saved the file under another path).
            let filepath = ctx.engine.file_path();
            // Main's object count (bpy.data.objects), as a plain open reports it; the open's own
            // count is the fallback rather than a silent 0 if the report cannot be read.
            let object_count = live_object_count(ctx).unwrap_or(objects.max(0) as usize);
            let dirty = ctx.state.dirty;
            let _ = std::fs::remove_file(&prior.copy);
            result["scripts_ran"] = json!(ran);
            result["object_count"] = json!(object_count);
            result["filepath"] = json!((!filepath.is_empty()).then_some(filepath));
            result["dirty"] = json!(dirty);
            crate::set_dirty_override(Some(dirty));
            Ok(result)
        }
        Err(error) => Err(rollback_open(ctx, prior, error, &result)),
    }
}

/// A failed `session.open run_scripts`: the whole prior session comes back (its file, its dirty
/// flag and its objects), or, when that restore itself fails, the error says precisely what the
/// open left behind — so a caller never reads a half-open file as its old session.
fn rollback_open(
    ctx: &mut CommandContext<'_>,
    prior: PriorSession,
    mut error: CommandError,
    opened: &Value,
) -> CommandError {
    let restore_failure = match ctx.engine.file_open_copy(&prior.copy) {
        Ok(_) => None,
        Err(failure) => Some(map_shim_err(failure)),
    };
    let restored = restore_failure.is_none();
    let mut details = error.details.clone().unwrap_or_else(|| json!({}));
    if restored {
        // Put the session's own .blend path back, and report a failure to: it is not a detail a
        // caller can discover later, since every save and export resolves against it.
        let filepath_error = ctx
            .engine
            .file_set_filepath((!prior.filepath.is_empty()).then_some(prior.filepath.as_str()))
            .err()
            .map(map_shim_err);
        ctx.state.dirty = prior.dirty;
        ctx.state.eval_pending = None;
        // The prior scene is back, and its Freestyle styles are the ones it had — never an
        // unconditional trust the plain-opened file before the open never held.
        ctx.state.freestyle_scripts_trusted = prior.freestyle_scripts_trusted;
        ctx.engine
            .freestyle_set_allow_scripts(prior.freestyle_scripts_trusted);
        // The pixels the exact copy cannot carry: a dirty generated, packed or edited image comes
        // back as it was, and one whose buffer no longer fits is named rather than lost silently.
        let lost_pixels = crate::handlers::script::restore_unsaved_pixels(&prior.pixels);
        crate::set_dirty_override(Some(prior.dirty));
        details["rolled_back"] = json!(true);
        details["scene"] = json!({
            "filepath": (!prior.filepath.is_empty()).then_some(prior.filepath.clone()),
            "dirty": prior.dirty,
            "freestyle_scripts_trusted": prior.freestyle_scripts_trusted,
            "objects": live_object_count(ctx).ok(),
        });
        if !lost_pixels.is_empty() {
            details["pixels_not_restored"] = json!(lost_pixels);
        }
        if let Some(failure) = filepath_error {
            details["filepath_error"] = json!(failure.message);
        }
        error.fix_hint = Some(match error.fix_hint.take() {
            Some(hint) => format!(
                "{hint} The session was rolled back: {} is open again, as it was before the open.",
                if prior.filepath.is_empty() {
                    "an unsaved scene".to_string()
                } else {
                    prior.filepath.clone()
                }
            ),
            None => "The session was rolled back to before the open.".to_string(),
        });
    } else {
        // The open committed and the prior session could not be brought back: say exactly what is
        // open now, and keep the only copy of the prior scene instead of deleting it with the
        // evidence. Both failures are reported, so a caller can recover the file by hand.
        let filepath = ctx.engine.file_path();
        details["committed"] = json!(true);
        details["filepath"] = json!((!filepath.is_empty()).then_some(filepath));
        details["object_count"] = json!(live_object_count(ctx).ok());
        details["dirty"] = json!(ctx.state.dirty);
        details["freestyle_scripts_trusted"] = json!(ctx.state.freestyle_scripts_trusted);
        details["recovery_file"] = json!(prior.copy.to_string_lossy());
        if let Some(failure) = &restore_failure {
            details["restore_error"] = json!(failure.message);
        }
        details["opened"] = opened.clone();
        details["scripts_ran"] = details
            .get("scripts_ran")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let recovery = format!(
            " The scene before the open is kept at {} (details.recovery_file): open it with session.open to recover it.",
            prior.copy.display()
        );
        error.fix_hint = Some(match error.fix_hint.take() {
            Some(hint) => format!(
                "{hint} The open committed and the session could not be restored: the scene is now what the open loaded, and the blocks before the failure already ran.{recovery}"
            ),
            None => format!(
                "The open committed and the session could not be restored: the scene is now what the open loaded, and the blocks before the failure already ran.{recovery}"
            ),
        });
        crate::set_dirty_override(Some(true));
    }
    // The copy is deleted only once the session is back: a failed restore leaves it on disk as the
    // caller's recovery file, and the error names it.
    if restored {
        let _ = std::fs::remove_file(&prior.copy);
    }
    error.details = Some(details);
    error
}

fn handle_save(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    // Already home-expanded by HandlerRegistry::dispatch.
    let path = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let copy = params
        .get("copy")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let compress = params
        .get("compress")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if let Some(parent) = Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let bytes = ctx
        .engine
        .file_save(Path::new(path), copy, compress)
        .map_err(map_shim_err)?;
    // Save Copy doesn't update the open file. Autopack can change what
    // lives in memory even when no edit preceded the save.
    ctx.state.dirty = copy && (ctx.state.dirty || crate::mirror::may_autopack(ctx.engine));
    let mut result = json!({"path": path, "bytes": bytes});
    if let Some(problems) = crate::handlers::scene::problems(reopen_loss_issues(ctx), None) {
        result["problems"] = problems;
    }
    Ok(result)
}

/// One kind of reopen loss the shim's "reopen_losses" reports, as its save warning.
struct LossKind {
    key: &'static str,
    code: &'static str,
    what: &'static str,
    /// The fix hint, given the first item listed.
    fix: fn(&Value) -> String,
    describe: fn(&Value) -> String,
}

/// An item as `Type 'name'`, plus its `field` when given.
fn loss_named(item: &Value, field: &str) -> String {
    let named = format!(
        "{} '{}'",
        item["type"].as_str().unwrap_or(""),
        item["name"].as_str().unwrap_or("")
    );
    match item.get(field).and_then(Value::as_str) {
        Some(value) if field == "copy_of" => format!("{named} (copy of '{value}')"),
        Some(value) => format!("{named} {value}"),
        None => named,
    }
}

const LOSS_KINDS: [LossKind; 4] = [
    LossKind {
        key: "override_copies",
        code: "override_copy_dropped",
        what: "copies of library-override data are dropped on reopen and their users get the \
               original override back",
        fix: |_| "make_local() the copy right after copy(), before assigning it".into(),
        describe: |item| loss_named(item, "copy_of"),
    },
    LossKind {
        key: "override_properties",
        code: "override_property_dropped",
        what: "custom properties of library overrides revert on reopen (not overridable, or not \
               in the library)",
        fix: |_| {
            "mark an existing one overridable before saving: \
             id.property_overridable_library_set('[\"name\"]', true); a new one is kept only on \
             local data (make_local()) or in the library"
                .into()
        },
        describe: |item| loss_named(item, "property"),
    },
    LossKind {
        key: "override_stale_operations",
        code: "override_stale_rule",
        what: "edits of library overrides revert on reopen, overruled by the override rule the \
               override was created with",
        fix: |item| {
            let quoted = |key: &str| Value::from(item[key].as_str().unwrap_or("")).to_string();
            format!(
                "Before saving, remove each rule listed, as for the first: const props = \
                 D.{}.get({}).override_library.properties; props.remove([...props].find((p) => \
                 p.rna_path === {})); the save then records the edit afresh.",
                item["collection"].as_str().unwrap_or(""),
                quoted("name"),
                quoted("property")
            )
        },
        describe: |item| loss_named(item, "property"),
    },
    LossKind {
        key: "missing_libraries",
        code: "missing_library",
        what: "linked libraries point to missing files, so their data is missing on reopen",
        fix: |_| "set Library.filepath to the file's location".into(),
        describe: |item| {
            format!(
                "'{}' ({})",
                item["name"].as_str().unwrap_or(""),
                item["filepath"].as_str().unwrap_or("")
            )
        },
    },
];

/// What reopening the file just written will not bring back (the shim's "reopen_losses"): one
/// warning per kind with its count and a few names, none when nothing is lost.
fn reopen_loss_issues(ctx: &CommandContext<'_>) -> Vec<Value> {
    let Some(losses) = ctx
        .engine
        .library_json("reopen_losses", &json!({"limit": 3}).to_string())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    for kind in &LOSS_KINDS {
        let Some(loss) = losses.get(kind.key) else {
            continue;
        };
        let total = loss["total"].as_u64().unwrap_or(0);
        let items = loss["items"].as_array().cloned().unwrap_or_default();
        let mut listed: Vec<String> = items.iter().map(kind.describe).collect();
        if total > items.len() as u64 {
            listed.push(format!("{} more", total - items.len() as u64));
        }
        issues.push(json!({
            "severity": "warning",
            "code": kind.code,
            "object": items.first().and_then(|item| item["name"].as_str()),
            "count": total,
            "message": format!("{total} {}: {}", kind.what, listed.join(", ")),
            "fix_hint": items.first().map(kind.fix),
        }));
    }
    issues
}
fn handle_shutdown(ctx: &mut CommandContext<'_>, _params: &Value) -> Result<Value, CommandError> {
    ctx.state.shutdown_requested = true;
    Ok(json!({"bye": true, "session_id": ctx.state.session_id, "pid": std::process::id()}))
}

pub fn register(reg: &mut HandlerRegistry) {
    reg.register("session.ping", handle_ping);
    reg.register("session.info", handle_info);
    reg.register("session.reset", handle_reset);
    reg.register("session.open", handle_open);
    reg.register("session.save", handle_save);
    reg.register("session.shutdown", handle_shutdown);
}
