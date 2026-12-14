//! GPU admission for commands: a command that renders on the GPU takes one machine-wide GPU
//! slot (`ba_supervisor::gpu_slot`) at its first render and releases it when the command ends.
//!
//! `HandlerRegistry::dispatch` and the daemon's control path wrap every command in
//! [`run_command`]. Render entry points (the raw render calls in render.rs, the GPU shader
//! operators, bake) call [`acquire`]. One slot covers all of one
//! command's renders - the frames of a sequence or a contact sheet share it instead of
//! queueing one by one - and the render commands give it back with [`release_slot`] as soon as
//! their last frame is rendered, so the encode, the image statistics and the files are written
//! without it. It does nothing outside a
//! command, in a GPU-free daemon (unless config.gpu_slots_for_cpu_renders), with
//! config.gpu_slots = 0, when the command already holds its slot, or after [`skip_slot`] (a
//! render.* call with `device`: CPU renders on the CPU and needs no admission).
//!
//! The GPU process owns both its lifetime residency permit and its much
//! shorter render admission. A CPU author never reserves either for it.
//!
//! Waiting is a machine-wide fair queue (`gpu_slot::acquire`): first come first served within a
//! priority (config.gpu_priority by session), with no deadline. A wait ends when the render is
//! admitted or its command is cancelled ([`cmd_jobs::is_cancelled`]: job.cancel for a background
//! job, the client disconnecting for a synchronous request, or daemon shutdown); that fails it
//! with JOB_CANCELLED. While it waits, its place in the
//! queue and the slots' holders are logged on each change, shown as the job's stage gpu_wait
//! and, for any request, as `gpu_queue` in session.ping ([`waiting`]). The cap
//! (config.gpu_slots) and VRAM headroom (config.gpu_min_free_mib) are read again while waiting.
//!
//! VRAM headroom holds after admission: each render reserves what it may still allocate, the
//! daemon's expected peak ([`expected_peak_mib`]: the highest process VRAM a render here
//! reached, else [`DEFAULT_PEAK_MIB`]) minus what the process already holds, and a render is
//! admitted only while free VRAM minus every reservation minus its own stays at or above
//! config.gpu_min_free_mib (`gpu_slot::acquire`). While it renders, a sampler lowers the
//! reservation as the process allocates and raises the stored peak. Idle daemons reserve
//! nothing; what they hold is already missing from the card's free VRAM. A session's pool
//! workers are separate processes and are not sampled.
//! After a GPU render the daemon keeps its render data for the next one ([`holds_render_data`]).
//! It gives it back only when idle and a request elsewhere waits for VRAM that this would free
//! ([`vram_pressure`], the admission test itself); ba-daemon decides when, this module reports
//! it ([`note_release`]: `released` in [`state`]).
//! A synchronous request that waits holds the session's actor meanwhile (config.set and scene
//! commands queue behind it; session.ping and config.get still answer). Results of commands that
//! took a slot get `gpu_wait_ms` and a `gpu_slot` object.

use super::jobs as cmd_jobs;
use ba_protocol::{BaConfig, CommandError, ErrorCode};
use ba_supervisor::gpu_slot::{self, AcquireError, Admission, SlotRequest, VramCheck};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// GPU module info (backend, vendor, renderer) once session.ping init_gpu has read it.
static GPU_INFO: OnceLock<Value> = OnceLock::new();

/// Keep the GPU module info session.ping init_gpu read, for later [`state`] reports.
pub fn remember_info(info: &Value) {
    let _ = GPU_INFO.set(info.clone());
}

/// Whether the GPU module info has been read, so `backend` can name it.
pub fn info_known() -> bool {
    GPU_INFO.get().is_some()
}

/// This daemon's session id, written into the GPU slot it holds so other processes can name
/// it (ba-daemon sets it at start; in-process library use leaves it unset).
static SESSION: OnceLock<String> = OnceLock::new();

/// The author's session, including when this process holds a GPU replica.
#[cfg(feature = "farm")]
pub fn owner_session() -> Option<&'static str> {
    SESSION.get().map(String::as_str)
}

/// This daemon's life lock, named beside the session in the slot it holds.
static LIFE_LOCK: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Record the session id GPU slots are held under and its daemon's life lock; the first call
/// wins.
pub fn remember_session(session_id: impl Into<String>, life_lock: std::path::PathBuf) {
    let _ = SESSION.set(session_id.into());
    let _ = LIFE_LOCK.set(life_lock);
}

/// Why this daemon has the GPU or not (config, environment, device probe), set once at start.
static REASON: OnceLock<String> = OnceLock::new();

/// Why GPU initialisation failed, once it did.
static INIT_ERROR: OnceLock<String> = OnceLock::new();

/// Record why this daemon has the GPU or not; the first call wins (ba-daemon's decision over
/// an embedder's default).
pub fn set_reason(reason: impl Into<String>) {
    let _ = REASON.set(reason.into());
}

/// Record a failed GPU initialisation for later [`state`] reports (in reason when the daemon then runs
/// GPU-free).
pub fn remember_init_error(message: impl Into<String>) {
    let _ = INIT_ERROR.set(message.into());
}

/// Author-side capability and the last measured state of the separate
/// renderer. Even status calls must not initialize NVML on an editor.
static RENDERER: Mutex<Option<Value>> = Mutex::new(None);

pub fn renderer_state(mut state: Value, pid: Option<u32>) {
    // The renderer's identity keys task recipes (render_executor::identity), not this report.
    if let Some(map) = state.as_object_mut() {
        map.remove("identity");
    }
    state["worker_pid"] = json!(pid);
    state["authoring_enabled"] = json!(false);
    if !state["reason"].is_string() {
        state["reason"] = json!(REASON.get());
    }
    *RENDERER.lock().unwrap() = Some(state);
}

pub fn state(enabled: bool, compact: bool) -> Value {
    if let Some(mut state) = RENDERER.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        if compact && let Some(map) = state.as_object_mut() {
            map.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "enabled"
                        | "backend"
                        | "renderer"
                        | "cycles_device"
                        | "cycles_kernels"
                        | "worker_pid"
                ) || (k == "reason" && !enabled)
            });
        }
        return state;
    }
    let cycles_device = super::render::last_cycles_device().unwrap_or_else(|| "CPU".into());
    let mut reason = REASON.get().cloned();
    if enabled && let Some(why) = super::render::cycles_device_reason() {
        reason = Some(match reason {
            Some(before) => format!("{before}; {why}"),
            None => why,
        });
    }
    if !enabled {
        if let Some(error) = INIT_ERROR.get() {
            reason = Some(match reason {
                Some(before) => format!("{before}; {error}"),
                None => error.clone(),
            });
        }
        let mut out = json!({"enabled": false, "backend": "NONE", "cycles_device": "CPU"});
        if let Some(reason) = reason {
            out["reason"] = json!(reason);
        }
        return out;
    }
    if let Some(error) = INIT_ERROR.get() {
        return json!({
            "enabled": true,
            "backend": "failed",
            "cycles_device": cycles_device,
            "reason": format!("init failed: {error}"),
        });
    }
    let mut out = Map::new();
    out.insert("enabled".into(), json!(true));
    out.insert("cycles_device".into(), json!(cycles_device));
    let kernels = blender_sys::cycles_kernels_state();
    if kernels != "none" {
        out.insert("cycles_kernels".into(), json!(kernels));
    }
    if !compact && let Some(reason) = reason {
        out.insert("reason".into(), json!(reason));
    }
    if !compact && let Some(released) = RELEASED.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        out.insert("released".into(), released);
    }
    let Some(Value::Object(info)) = GPU_INFO.get() else {
        out.insert("backend".into(), json!("lazy"));
        return Value::Object(out);
    };
    for (key, value) in info {
        if !compact || key == "backend" || key == "renderer" {
            out.insert(key.clone(), value.clone());
        }
    }
    if !compact && let Some(mib) = own_vram_mib() {
        out.insert("vram_mib".into(), json!(mib));
    }
    Value::Object(out)
}

/// GPU admission settings of one command (None from [`settings`] = no admission).
#[derive(Debug, Clone)]
pub struct Settings {
    slots: usize,
    min_free_mib: u64,
    prefix: PathBuf,
    /// This session's admission priority (config.gpu_priority).
    priority: i32,
    /// config.gpu_slots_for_cpu_renders: renders that stay on the CPU queue like GPU ones.
    cpu_renders: bool,
    /// Free VRAM probe (MiB).
    probe: fn() -> Option<u64>,
    /// This process's VRAM (MiB), for its reservation and stored peak.
    used: fn() -> Option<u64>,
}

/// Admission settings for a command in this daemon, or None when its renders take no slot.
pub fn settings(config: &BaConfig, gpu_engine: bool) -> Option<Settings> {
    settings_for(config, gpu_engine, false)
}

/// [`settings`] for a daemon that is (`pool_worker`) or is not a pool worker: workers render
/// under their session's slot.
pub fn settings_for(config: &BaConfig, gpu_engine: bool, pool_worker: bool) -> Option<Settings> {
    if pool_worker || config.gpu_slots == 0 || !(gpu_engine || config.gpu_slots_for_cpu_renders) {
        return None;
    }
    Some(Settings {
        slots: config.gpu_slots,
        min_free_mib: config.gpu_min_free_mib,
        prefix: ba_supervisor::gpu_slot_prefix(config),
        priority: SESSION
            .get()
            .map_or(0, |session| config.gpu_priority_of(session)),
        cpu_renders: config.gpu_slots_for_cpu_renders,
        probe: gpu_slot::system_free_mib,
        used: own_vram_mib,
    })
}

/// The process VRAM (MiB) a render in this daemon is expected to reach before any render here
/// was measured. Measured on an NVIDIA card (driver 620): a 1080p EEVEE scene
/// peaked at 1549 MiB and a heavier one at 2615 MiB in one daemon, and production daemons held
/// 2-3 GB after rendering; 3000 covers them.
pub const DEFAULT_PEAK_MIB: u64 = 3000;

/// How often a holder reads its own VRAM while it renders (one NVML process-list call).
const SAMPLE_EVERY: Duration = Duration::from_millis(250);

/// The highest process VRAM (MiB) this daemon reached while holding a slot; 0 = none measured.
/// The highest rather than the latest: Blender keeps a daemon's textures, shaders and batch
/// caches between renders, and a lighter render after a heavy one would make the latest
/// undersize the next heavy one; a daemon whose GPU caches were freed allocates up to its old
/// peak again.
static PEAK_MIB: AtomicU64 = AtomicU64::new(0);

/// The process VRAM the next render here is expected to reach (MiB).
pub fn expected_peak_mib() -> u64 {
    match PEAK_MIB.load(Ordering::SeqCst) {
        0 => DEFAULT_PEAK_MIB,
        peak => peak,
    }
}

/// This process's VRAM on every GPU (MiB): 0 when NVML lists it nowhere, None without NVML.
fn own_vram_mib() -> Option<u64> {
    ba_supervisor::vram::process_vram_mib()
        .map(|by_pid| by_pid.get(&std::process::id()).copied().unwrap_or(0))
}

/// While the slot is held, read this process's VRAM every [`SAMPLE_EVERY`]: raise the stored
/// peak and lower the reservation to what the render may still allocate. One last reading after
/// release catches a render shorter than a sample. Ends when the reservation is dropped.
fn sample_while_held(
    reservation: std::sync::Weak<gpu_slot::Reservation>,
    peak: u64,
    used: fn() -> Option<u64>,
) {
    let spawned = std::thread::Builder::new()
        .name("gpu-vram-sampler".into())
        .spawn(move || {
            loop {
                std::thread::sleep(SAMPLE_EVERY);
                let held = reservation.upgrade();
                if let Some(mib) = used() {
                    PEAK_MIB.fetch_max(mib, Ordering::SeqCst);
                    if let Some(held) = &held {
                        held.update(peak.saturating_sub(mib));
                    }
                }
                if held.is_none() {
                    return;
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("[baku] warning: no VRAM sampler for this render: {error}");
    }
}

/// One wait in progress: the thread waiting, when it started, and its last place in the queue
/// ({position, queued, waiting_for, priority, holders}).
struct Wait {
    thread: std::thread::ThreadId,
    started: std::time::Instant,
    row: Value,
}

impl Wait {
    /// The row with `waited_ms` as of now: the place changes only now and then, the time always.
    fn now(&self) -> Value {
        let mut row = self.row.clone();
        row["waited_ms"] = json!(self.started.elapsed().as_millis() as u64);
        row
    }
}

/// The waits in progress in this process, for session.ping and job views while the actor waits
/// (a daemon has one actor thread, so one at most).
static WAITING: Mutex<Vec<Wait>> = Mutex::new(Vec::new());

/// The GPU wait this daemon is in right now ([`WAITING`]), with `waited_ms` up to date.
pub fn waiting() -> Option<Value> {
    let waits = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    waits.first().map(Wait::now)
}

/// Publish (or with None, end) the current thread's wait, which began at `started`.
fn set_waiting(started: std::time::Instant, row: Option<Value>) {
    let thread = std::thread::current().id();
    let mut waits = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    waits.retain(|wait| wait.thread != thread);
    if let Some(row) = row {
        waits.push(Wait {
            thread,
            started,
            row,
        });
    }
}

/// The current cap and headroom from the live config (ba-daemon), so a queued request follows a
/// changed setting.
fn live_admission() -> Option<(usize, u64)> {
    super::config::live_config().map(|(_, c)| (c.gpu_slots, c.gpu_min_free_mib))
}

struct Scope {
    settings: Option<Settings>,
    held: Option<Admission>,
    waited: Duration,
    kernel_compile: Duration,
    report: Option<Map<String, Value>>,
}

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

static VRAM_UNKNOWN_WARNED: AtomicBool = AtomicBool::new(false);

/// A GPU render was admitted here since the daemon last gave its render data back.
static HOLDS_RENDER_DATA: AtomicBool = AtomicBool::new(false);

/// The last time this daemon gave its GPU render data back, for [`state`].
static RELEASED: Mutex<Option<Value>> = Mutex::new(None);

/// Whether this daemon keeps GPU render data from an earlier render (until it gives it back).
pub fn holds_render_data() -> bool {
    HOLDS_RENDER_DATA.load(Ordering::SeqCst)
}

pub fn last_release() -> Value {
    RELEASED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or(Value::Null)
}

/// The most VRAM (MiB) a request waiting for VRAM in this daemon's GPU queue still misses, by
/// the admission test itself (`gpu_slot::vram_pressure`); None when nobody waits for VRAM, the
/// daemon takes no GPU slots, or the card cannot be read.
pub fn vram_pressure(config: &BaConfig) -> Option<u64> {
    let settings = settings(config, true)?;
    let mut probe = settings.probe;
    gpu_slot::vram_pressure(&settings.prefix, &mut probe)
        .ok()
        .flatten()
}

/// Record that this daemon gave its render data back: `freed_mib` of VRAM (None when it
/// cannot be measured) in `elapsed_ms`, while a request waited for `missing_mib`.
pub fn note_release(freed_mib: Option<u64>, elapsed_ms: f64, missing_mib: u64) {
    HOLDS_RENDER_DATA.store(false, Ordering::SeqCst);
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    *RELEASED.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({
        "at_ms": at_ms,
        "freed_mib": freed_mib,
        "elapsed_ms": (elapsed_ms * 100.0).round() / 100.0,
        "missing_mib": missing_mib,
    }));
}

/// This process's VRAM (MiB): 0 when NVML lists it nowhere, None without NVML.
pub fn process_vram_mib() -> Option<u64> {
    own_vram_mib()
}

/// Only one clock runs at a time. A slot or compilation wait interrupts
/// the enclosing render clock so the summary never counts time twice.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Render,
    Slot,
    Kernels,
}

#[derive(Default, Clone, Copy)]
struct WaitTimes {
    rendering: bool,
    renders: Duration,
    slots: Duration,
    kernels: Duration,
    active: Option<(WaitKind, Instant)>,
}

impl WaitTimes {
    fn finish(&mut self, now: Instant) {
        if let Some((kind, start)) = self.active.take() {
            let elapsed = now.saturating_duration_since(start);
            match kind {
                WaitKind::Render => self.renders += elapsed,
                WaitKind::Slot => self.slots += elapsed,
                WaitKind::Kernels => self.kernels += elapsed,
            }
        }
    }
}

/// The watcher and actor see the same clock, including an in-progress wait.
#[derive(Default)]
pub struct AdmissionWait(Mutex<WaitTimes>);

impl AdmissionWait {
    fn snapshot(&self) -> WaitTimes {
        let mut times = *self.0.lock().unwrap_or_else(|e| e.into_inner());
        times.finish(Instant::now());
        times
    }

    pub fn total(&self) -> Duration {
        let times = self.snapshot();
        times.slots + times.kernels + times.renders
    }

    pub fn slot_wait(&self) -> Duration {
        self.snapshot().slots
    }

    pub fn kernel_compile(&self) -> Duration {
        self.snapshot().kernels
    }

    fn set(&self, active: Option<(WaitKind, Instant)>) {
        let mut times = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = active.map_or_else(Instant::now, |(_, start)| start);
        times.finish(now);
        times.active = active.or_else(|| times.rendering.then_some((WaitKind::Render, now)));
    }

    pub fn render_time(&self) -> Duration {
        self.snapshot().renders
    }
}

/// Pause only the script budget, including during a blocking local render
/// or renderer IPC. Cancellation and the renderer's watchdog remain live.
pub(super) struct RenderClock(Option<std::sync::Arc<AdmissionWait>>);

pub(super) fn render_clock(start: Instant) -> RenderClock {
    let meter = METER.with_borrow(|m| m.clone()).filter(|meter| {
        let mut times = meter.0.lock().unwrap_or_else(|e| e.into_inner());
        if times.rendering {
            return false;
        }
        times.rendering = true;
        times.active = Some((WaitKind::Render, start));
        true
    });
    RenderClock(meter)
}

impl Drop for RenderClock {
    fn drop(&mut self) {
        if let Some(meter) = &self.0 {
            let mut times = meter.0.lock().unwrap_or_else(|e| e.into_inner());
            times.finish(Instant::now());
            times.rendering = false;
        }
    }
}

thread_local! {
    /// The meter of the run on this thread, if any ([`with_admission_wait`]).
    static METER: RefCell<Option<std::sync::Arc<AdmissionWait>>> = const { RefCell::new(None) };
}

pub const KERNEL_COMPILE: &str = "kernel_compile";

/// Propagate a render lane's wait to the author's script budget. Only slot
/// waits have a queue position. Drop clears both on cancellation or IPC loss.
#[derive(Default)]
pub struct RendererWait(Option<(WaitKind, Instant)>);

impl RendererWait {
    pub fn update(&mut self, row: Option<Value>) {
        self.progress("", row);
    }

    pub fn progress(&mut self, stage: &str, row: Option<Value>) {
        self.progress_at(stage, row, Instant::now());
    }

    pub(super) fn progress_at(&mut self, stage: &str, row: Option<Value>, now: Instant) {
        let kind = if stage == KERNEL_COMPILE {
            Some(WaitKind::Kernels)
        } else {
            row.as_ref().map(|_| WaitKind::Slot)
        };
        if self.0.map(|(kind, _)| kind) != kind {
            if let Some((WaitKind::Slot, start)) = self.0 {
                set_waiting(start, None);
            }
            self.0 = kind.map(|kind| (kind, now));
            METER.with_borrow(|meter| {
                if let Some(meter) = meter {
                    meter.set(self.0);
                }
            });
        }
        if let Some((WaitKind::Slot, start)) = self.0 {
            set_waiting(start, row);
        }
    }
}
impl Drop for RendererWait {
    fn drop(&mut self) {
        self.update(None)
    }
}

/// Metal warms asynchronously. Wait before taking a slot, while its state
/// still distinguishes compilation from real frame work. A failed warm-up
/// leaves the ordinary render path responsible for reporting device errors.
pub(super) fn wait_for_kernels() -> Result<(), CommandError> {
    if blender_sys::cycles_kernels_state() != "compiling" {
        return Ok(());
    }
    let start = std::time::Instant::now();
    let mut wait = RendererWait::default();
    wait.progress_at(KERNEL_COMPILE, None, start);
    cmd_jobs::stage(KERNEL_COMPILE);
    while blender_sys::cycles_kernels_state() == "compiling" {
        if cmd_jobs::is_cancelled() {
            return Err(CommandError::new(
                ErrorCode::JobCancelled,
                "Cancelled waiting for Cycles kernels",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(wait);
    SCOPE.with_borrow_mut(|scope| {
        if let Some(scope) = scope {
            scope.kernel_compile += start.elapsed();
        }
    });
    cmd_jobs::stage("running");
    Ok(())
}

/// Run `f` with `meter` counting this thread's GPU admission waits.
pub fn with_admission_wait<T>(meter: std::sync::Arc<AdmissionWait>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<std::sync::Arc<AdmissionWait>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            METER.with(|m| *m.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(METER.with(|m| m.borrow_mut().replace(meter)));
    f()
}

/// Clears the scope even if the handler panics.
struct ScopeGuard;

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        SCOPE.with(|s| s.borrow_mut().take());
    }
}

/// Run one command with GPU admission. The slot the command took (if any) is released when
/// `f` returns, and an object result gets `gpu_wait_ms` and `gpu_slot`. Nested calls run
/// inside the outer command's scope.
pub fn run_command(
    settings: Option<Settings>,
    f: impl FnOnce() -> Result<Value, CommandError>,
) -> Result<Value, CommandError> {
    if SCOPE.with(|s| s.borrow().is_some()) {
        return f();
    }
    SCOPE.with(|s| {
        *s.borrow_mut() = Some(Scope {
            settings,
            held: None,
            waited: Duration::ZERO,
            kernel_compile: Duration::ZERO,
            report: None,
        })
    });
    let guard = ScopeGuard;
    let mut result = f();
    let scope = SCOPE.with(|s| s.borrow_mut().take());
    drop(guard);
    let Some(mut scope) = scope else {
        return result;
    };
    drop(scope.held.take());
    if let Ok(Value::Object(map)) = &mut result {
        let ms = |duration: Duration| json!((duration.as_secs_f64() * 1e6).round() / 1000.0);
        if !scope.kernel_compile.is_zero() {
            map.insert("kernel_compile_ms".into(), ms(scope.kernel_compile));
        }
        if let Some(report) = scope.report {
            map.insert("gpu_wait_ms".into(), ms(scope.waited));
            map.insert("gpu_slot".into(), Value::Object(report));
        }
    }
    result
}

/// This command's renders do not use the GPU, so they take no slot and never queue for
/// admission, and the result carries no gpu_slot. The one place for that rule: call it from
/// wherever it is decided that the rendering runs on the CPU (render.* `device`: CPU, a Cycles
/// render whose compute device is the CPU, in a GPU session or because there is none). A slot
/// already in hand is kept until the command ends.
pub fn skip_slot() {
    SCOPE.with(|s| {
        if let Some(scope) = s.borrow_mut().as_mut() {
            scope.settings = None;
        }
    });
}

/// Whether this machine asks renders that stay on the CPU to queue for a GPU slot like the
/// GPU ones (config.gpu_slots_for_cpu_renders). A caller that decided to render on the CPU
/// asks this before [`skip_slot`], so the setting keeps its meaning; a per-call `device`: CPU
/// overrides it, because that parameter promises not to wait.
pub fn cpu_renders_queue() -> bool {
    SCOPE.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(|scope| scope.settings.as_ref())
            .is_some_and(|settings| settings.cpu_renders)
    })
}

/// Give the command's GPU slot back now: its rendering is done, so the result's encode, stats
/// and files are written without holding the GPU. The result still reports the slot it had and
/// how long it queued. Call it after the command's last render; another render after it queues
/// for admission again.
pub fn release_slot() {
    SCOPE.with(|s| {
        if let Some(scope) = s.borrow_mut().as_mut() {
            drop(scope.held.take());
        }
    });
}

/// Take a GPU slot for the rest of the current command, queueing until one is free.
pub fn acquire() -> Result<(), CommandError> {
    let pending = SCOPE.with(|s| match s.borrow().as_ref() {
        // A slot in hand covers the command's renders until [`release_slot`]. A render after a
        // release queues again rather than rendering unadmitted.
        Some(scope) if scope.held.is_none() => scope.settings.clone(),
        _ => None,
    });
    acquire_with(pending)
}

/// The editor can be CPU-only while the script invokes a wgpu solver.
/// Borrow an existing slot, or release our own before a subsequent render
/// dispatches to a separate process (which must acquire its own slot).
pub(super) struct SolverSlot(bool);

impl Drop for SolverSlot {
    fn drop(&mut self) {
        if self.0 {
            release_slot();
        }
    }
}

pub(super) fn solver_slot(config: &BaConfig) -> Result<SolverSlot, CommandError> {
    if SCOPE.with(|s| {
        s.borrow()
            .as_ref()
            .is_some_and(|scope| scope.held.is_some())
    }) {
        return Ok(SolverSlot(false));
    }
    acquire_with(settings(config, true))?;
    Ok(SolverSlot(true))
}

fn acquire_with(pending: Option<Settings>) -> Result<(), CommandError> {
    let Some(settings) = pending else {
        return Ok(());
    };
    let mut request = SlotRequest::new(settings.slots, settings.min_free_mib, &settings.prefix);
    request.holder = SESSION.get().cloned();
    request.holder_lock = LIFE_LOCK.get().cloned();
    request.priority = settings.priority;
    request.refresh = Some(live_admission);
    // What this render may still allocate: the expected peak minus what this process holds.
    let peak = expected_peak_mib();
    request.expected_mib = peak.saturating_sub((settings.used)().unwrap_or(0));
    let mut probe = settings.probe;
    let started = std::time::Instant::now();
    let meter = METER.with(|m| m.borrow().clone());
    if let Some(meter) = &meter {
        meter.set(Some((WaitKind::Slot, started)));
    }
    let mut waited = false;
    let result = gpu_slot::acquire(&request, &mut probe, cmd_jobs::is_cancelled, |waiting| {
        set_waiting(started, Some(note_wait(waiting, &settings)));
        cmd_jobs::stage("gpu_wait");
        waited = true;
    });
    if let Some(meter) = &meter {
        meter.set(None);
    }
    set_waiting(started, None);
    let admission = match result {
        // Admitted after a wait: the job runs again, and says so.
        Ok(admission) => {
            if waited {
                cmd_jobs::stage("running");
            }
            admission
        }
        Err(error) => return Err(acquire_error(error, &settings)),
    };
    let mut warnings = Vec::new();
    if admission.vram_check == VramCheck::Unknown
        && !VRAM_UNKNOWN_WARNED.swap(true, Ordering::SeqCst)
    {
        let message = format!(
            "Free VRAM could not be measured (GPU memory probe: {}; only NVIDIA via NVML is supported), so gpu_min_free_mib ({} MiB) is not checked before renders; GPU slots still apply.",
            ba_supervisor::vram::backend().name(),
            settings.min_free_mib
        );
        eprintln!("[baku] warning: {message}");
        warnings.push(json!({"code": "VRAM_UNKNOWN", "message": message}));
    }
    let report = json!({
        "slot": admission.slot.index,
        "slots": admission.slots,
        "lock": admission.slot.path,
        "waited_for": admission.waited_for.map(|r| r.as_str()),
        "min_free_mib": settings.min_free_mib,
        "free_vram_mib": admission.free_mib,
        "reserved_mib": admission.reservation.as_ref().map(|_| request.expected_mib),
        "others_reserved_mib": admission.others_reserved_mib,
        "vram_check": admission.vram_check.as_str(),
        "warnings": warnings,
    });
    if let Some(reservation) = &admission.reservation {
        sample_while_held(Arc::downgrade(reservation), peak, settings.used);
    }
    HOLDS_RENDER_DATA.store(true, Ordering::SeqCst);
    SCOPE.with(|s| {
        if let Some(scope) = s.borrow_mut().as_mut() {
            scope.waited += admission.waited;
            if let Value::Object(report) = report {
                scope.report = Some(report);
            }
            scope.held = Some(admission);
        }
    });
    Ok(())
}

/// Who holds the GPU slots right now, for the waiting log and gpu_queue: one row per
/// taken slot with the holding session and, read like `ba daemon list` does, how long it has
/// been idle and its GPU state. Best effort and cheap: a holder that left no record (an flock
/// wrapper) is reported as a taken slot alone, and a session whose record or probe cannot be
/// read keeps only what was readable. With `probe_sessions` it also asks each holding session
/// for its idle time and GPU state; the probes run together and give up at
/// [`HOLDER_PROBE`], so a failing render's error costs one of them at worst. The log written
/// when a wait starts probes nobody.
fn holders(settings: &Settings, probe_sessions: bool) -> Vec<Value> {
    let own = SESSION.get().map(String::as_str);
    let mut rows: Vec<Map<String, Value>> = gpu_slot::slot_states(&settings.prefix, settings.slots)
        .into_iter()
        .filter(|state| state.taken)
        .map(|state| {
            let mut row = Map::new();
            row.insert("slot".into(), json!(state.index));
            if let Some(holder) = state.holder {
                row.insert("pid".into(), json!(holder.pid));
                if let Some(held) = holder.held_s {
                    row.insert("held_s".into(), json!(held));
                }
                if let Some(session) = &holder.session {
                    row.insert("session_id".into(), json!(session));
                    if Some(session.as_str()) == own {
                        row.insert("self".into(), json!(true));
                    }
                }
            }
            row
        })
        .collect();
    if probe_sessions {
        let names: Vec<(usize, String)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.contains_key("self"))
            .filter_map(|(index, row)| Some((index, row.get("session_id")?.as_str()?.to_string())))
            .collect();
        for (index, status) in probe_holders(&names) {
            let row = &mut rows[index];
            if let Some(idle) = status.idle_seconds {
                row.insert("idle_seconds".into(), json!(idle));
            }
            if let Some(gpu) = status.gpu {
                row.insert("gpu".into(), gpu);
            }
        }
    }
    rows.into_iter().map(Value::Object).collect()
}

/// Longest a holder's `session.ping` probe may take. A session answers it on the control plane
/// even while it renders, so a slow one is a session worth leaving out rather than waiting for.
const HOLDER_PROBE: Duration = Duration::from_millis(300);

/// Each holder's `ba daemon status` line, probed in parallel; sessions this runtime directory
/// does not know, and ones that do not answer in time, are left out.
fn probe_holders(names: &[(usize, String)]) -> Vec<(usize, ba_supervisor::SessionStatus)> {
    if names.is_empty() {
        return Vec::new();
    }
    let manager = ba_supervisor::SessionManager::new(None, BaConfig::default());
    std::thread::scope(|scope| {
        let probes: Vec<_> = names
            .iter()
            .map(|(index, session)| {
                let manager = &manager;
                scope.spawn(move || {
                    manager.read_record(session)?;
                    let status = manager.status_within(session, HOLDER_PROBE).ok()?;
                    Some((*index, status))
                })
            })
            .collect();
        probes
            .into_iter()
            .filter_map(|probe| probe.join().ok().flatten())
            .collect()
    })
}

/// [`holders`] in one line for a message: "slot 1 session 'shots' (pid 12, held 94 s, idle 0 s)".
fn holders_text(rows: &[Value]) -> String {
    let parts: Vec<String> = rows
        .iter()
        .map(|row| {
            let mut text = format!("slot {}", row["slot"]);
            if let Some(session) = row.get("session_id").and_then(Value::as_str) {
                text.push_str(&format!(" session '{session}'"));
            }
            let mut facts = Vec::new();
            if let Some(pid) = row.get("pid") {
                facts.push(format!("pid {pid}"));
            }
            if let Some(held) = row.get("held_s") {
                facts.push(format!("held {held} s"));
            }
            if let Some(idle) = row.get("idle_seconds") {
                facts.push(format!("idle {idle} s"));
            }
            if facts.is_empty() {
                facts.push("holder unknown".into());
            }
            format!("{text} ({})", facts.join(", "))
        })
        .collect();
    parts.join("; ")
}

/// Log where a waiting render stands (its place in the queue, or the VRAM it waits for) and who
/// holds the slots, and return that as the `gpu_queue` row session.ping and job views show.
fn note_wait(waiting: gpu_slot::Waiting, settings: &Settings) -> Value {
    let held = holders(settings, false);
    let who = if held.is_empty() {
        "no holder recorded".to_string()
    } else {
        holders_text(&held)
    };
    let place = match waiting.reason {
        gpu_slot::WaitReason::Slot => format!(
            "queued for a GPU slot at {} of {} (priority {}, cap {})",
            waiting.position, waiting.queued, settings.priority, settings.slots
        ),
        gpu_slot::WaitReason::Vram => format!(
            "first in the queue at {} of {}, waiting until {} MiB of VRAM stay free beyond the running renders' reservations (config.gpu_min_free_mib)",
            waiting.position, waiting.queued, settings.min_free_mib
        ),
    };
    eprintln!(
        "[baku] {place}, until admitted or cancelled ({}-<n>.lock): {who}",
        settings.prefix.display()
    );
    json!({
        "waiting_for": waiting.reason.as_str(),
        "position": waiting.position,
        "queued": waiting.queued,
        "priority": settings.priority,
        "holders": held,
    })
}

fn acquire_error(error: AcquireError, settings: &Settings) -> CommandError {
    let prefix = settings.prefix.display();
    match error {
        AcquireError::Cancelled {
            waited,
            waiting_for,
        } => {
            let by = if cmd_jobs::request_gone() {
                "the client disconnected"
            } else if cmd_jobs::stopping() {
                "the daemon is shutting down"
            } else {
                "job.cancel"
            };
            CommandError::new(
                ErrorCode::JobCancelled,
                format!(
                    "Cancelled ({by}) while waiting {} ms for a GPU {}",
                    waited.as_millis(),
                    waiting_for.as_str()
                ),
            )
            .with_details(json!({
                "gpu_wait_ms": waited.as_millis() as u64,
                "waiting_for": waiting_for.as_str(),
                "cancelled_by": by,
            }))
        }
        AcquireError::Io(error) => CommandError::new(
            ErrorCode::InternalError,
            format!("Cannot lock a GPU slot or queue file under {prefix}: {error}"),
        )
        .with_hint("Check that config.gpu_slot_prefix points into a writable directory."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn gpu_state_says_whether_the_session_has_the_gpu() {
        // Nothing resolved in this unit test process: a session without a compute device
        // renders Cycles on the CPU, and that is what is reported.
        assert_eq!(
            state(false, true),
            json!({"enabled": false, "backend": "NONE", "cycles_device": "CPU"})
        );
        assert_eq!(
            state(true, false),
            json!({"enabled": true, "backend": "lazy", "cycles_device": "CPU"})
        );
        set_reason("config gpu=false");
        assert_eq!(
            state(false, true),
            json!({"enabled": false, "backend": "NONE", "cycles_device": "CPU", "reason": "config gpu=false"})
        );
        remember_info(
            &json!({"backend": "VULKAN", "vendor": "V", "renderer": "R", "version": "1"}),
        );
        assert_eq!(
            state(true, true),
            json!({"enabled": true, "backend": "VULKAN", "renderer": "R", "cycles_device": "CPU"})
        );
        assert_eq!(state(true, false)["vendor"], "V");
        assert_eq!(state(false, false)["backend"], "NONE");
        // Once the GPU module has been read, backend names it instead of "lazy".
        assert!(info_known());
    }

    #[test]
    fn skipping_admission_takes_no_slot_and_the_cpu_setting_decides_who_asks() {
        // skip_slot states that this command's rendering takes no GPU slot and waits for none.
        let (settings, _tmp) = test_settings("skip-default", 1);
        let prefix = settings.prefix.clone();
        let result = run_command(Some(settings), || {
            skip_slot();
            acquire()?;
            assert!(
                gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
                "no slot was taken"
            );
            Ok(json!({"path": "/x.png"}))
        })
        .unwrap();
        assert_eq!(result, json!({"path": "/x.png"}), "{result}");

        // A slot already in hand is kept until the command ends.
        let (settings, _tmp2) = test_settings("skip-after-hold", 1);
        let prefix = settings.prefix.clone();
        run_command(Some(settings), || {
            acquire()?;
            skip_slot();
            assert!(
                gpu_slot::try_acquire(&prefix, 1).unwrap().is_none(),
                "the slot it took is held to the end of the command"
            );
            Ok(json!({}))
        })
        .unwrap();

        // config.gpu_slots_for_cpu_renders asks CPU renders to queue like GPU ones, so a
        // caller that only noticed the rendering is on the CPU asks first and leaves it alone.
        let (settings, _tmp3) = test_settings("skip-cpu-queue", 1);
        let queued = run_command(
            Some(Settings {
                cpu_renders: true,
                ..settings
            }),
            || {
                assert!(cpu_renders_queue(), "the setting is visible to the caller");
                acquire()?;
                Ok(json!({}))
            },
        )
        .unwrap();
        assert_eq!(queued["gpu_slot"]["slot"], 1, "{queued}");
        // Without it, nobody is asked to queue.
        let (settings, _tmp4) = test_settings("skip-cpu-noqueue", 1);
        run_command(Some(settings), || {
            assert!(!cpu_renders_queue());
            Ok(json!({}))
        })
        .unwrap();
    }

    /// The test's slot directory, removed when the test ends (also on panic), so the suite
    /// leaves nothing behind in the temp directory.
    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_settings(tag: &str, slots: usize) -> (Settings, Tmp) {
        let dir = std::env::temp_dir().join(format!(
            "ba-gpu-admission-unit-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let settings = Settings {
            slots,
            min_free_mib: 0,
            prefix: dir.join("slot"),
            priority: 0,
            cpu_renders: false,
            probe: || None,
            used: || None,
        };
        (settings, Tmp(dir))
    }

    /// The reservations in a slot prefix's queue directory, as other processes read them (MiB).
    fn reserved_in(prefix: &std::path::Path) -> Vec<u64> {
        std::fs::read_dir(gpu_slot::queue_dir(prefix))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".reserve"))
            .map(|e| {
                std::fs::read_to_string(e.path())
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap()
            })
            .collect()
    }

    static USED: AtomicU64 = AtomicU64::new(0);

    /// A first render reserves the default peak minus what the process holds; growing past it
    /// raises the stored peak (its reservation falls to nothing), and the next render here
    /// expects the new peak.
    #[test]
    fn a_render_past_its_reservation_raises_the_stored_peak() {
        let (base, _dir) = test_settings("peak", 2);
        let s = Settings {
            min_free_mib: 4000,
            probe: || Some(10_000),
            used: || Some(USED.load(Ordering::SeqCst)),
            ..base
        };
        let prefix = s.prefix.clone();
        assert_eq!(
            expected_peak_mib(),
            DEFAULT_PEAK_MIB,
            "nothing measured yet"
        );
        USED.store(500, Ordering::SeqCst);
        let grown = DEFAULT_PEAK_MIB + 2000;
        let result = run_command(Some(s), || {
            acquire()?;
            assert_eq!(reserved_in(&prefix), [DEFAULT_PEAK_MIB - 500]);
            USED.store(grown, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while expected_peak_mib() != grown || reserved_in(&prefix) != [0] {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the peak was not raised"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(json!({}))
        })
        .unwrap();
        assert_eq!(result["gpu_slot"]["reserved_mib"], DEFAULT_PEAK_MIB - 500);
        assert_eq!(result["gpu_slot"]["vram_check"], "ok");
        assert!(reserved_in(&prefix).is_empty(), "released with the slot");
        // A lighter reading afterwards keeps the highest peak.
        USED.store(1000, Ordering::SeqCst);
        PEAK_MIB.fetch_max(1000, Ordering::SeqCst);
        assert_eq!(expected_peak_mib(), grown);
    }

    #[test]
    fn settings_follow_config_and_gpu_mode() {
        let config = BaConfig::default();
        assert_eq!(config.gpu_slots, 2);
        assert!(
            settings_for(&config, false, false).is_none(),
            "GPU-free renders take no slot"
        );
        let gpu = settings_for(&config, true, false).expect("GPU session takes slots");
        assert_eq!(gpu.slots, 2);
        assert_eq!(gpu.prefix, ba_supervisor::default_gpu_slot_prefix());
        assert!(
            settings_for(&config, true, true).is_none(),
            "pool workers render under their session's slot"
        );
        let cpu = BaConfig {
            gpu_slots_for_cpu_renders: true,
            gpu_slot_prefix: Some(PathBuf::from("/x/slot")),
            ..BaConfig::default()
        };
        assert_eq!(
            settings_for(&cpu, false, false).unwrap().prefix,
            PathBuf::from("/x/slot")
        );
        let off = BaConfig {
            gpu_slots: 0,
            ..BaConfig::default()
        };
        assert!(settings_for(&off, true, false).is_none());
    }

    #[test]
    fn acquire_outside_a_command_is_a_no_op() {
        acquire().unwrap();
    }

    #[test]
    fn cpu_editor_solver_shares_render_admission_and_releases_before_dispatch() {
        let (s, _dir) = test_settings("solver-slot", 1);
        let config = BaConfig {
            gpu_slots: 1,
            gpu_slot_prefix: Some(s.prefix.clone()),
            gpu_min_free_mib: 0,
            ..Default::default()
        };
        let result = run_command(None, || {
            let slot = solver_slot(&config)?;
            assert!(gpu_slot::try_acquire(&s.prefix, 1).unwrap().is_none());
            drop(solver_slot(&config)?);
            assert!(gpu_slot::try_acquire(&s.prefix, 1).unwrap().is_none());
            drop(slot);
            assert!(gpu_slot::try_acquire(&s.prefix, 1).unwrap().is_some());
            Ok(json!({}))
        })
        .unwrap();
        assert_eq!(result["gpu_slot"]["slot"], 1);
        assert!(result["gpu_wait_ms"].is_number());
    }

    #[test]
    fn command_holds_one_slot_until_it_ends_and_reports_it() {
        let (s, _dir) = test_settings("holds", 1);
        let prefix = s.prefix.clone();
        let result = run_command(Some(s), || {
            acquire()?;
            acquire()?; // already held: no second slot, no wait
            assert!(
                gpu_slot::try_acquire(&prefix, 1).unwrap().is_none(),
                "the slot is held during the command"
            );
            Ok(json!({"path": "/x.png"}))
        })
        .unwrap();
        assert_eq!(result["path"], "/x.png");
        assert!(result["gpu_slot"]["slot"].is_u64(), "{result}");
        assert_eq!(result["gpu_slot"]["slot"], 1);
        assert_eq!(result["gpu_slot"]["slots"], 1);
        assert_eq!(result["gpu_slot"]["vram_check"], "off");
        assert_eq!(result["gpu_slot"]["waited_for"], Value::Null);
        assert!(result["gpu_wait_ms"].is_number());
        assert!(
            gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
            "released when the command ended"
        );
    }

    /// The slot is given back after the command's last render, so the result's encode, stats
    /// and files are written without it; a render after that queues for admission again.
    #[test]
    fn release_slot_hands_it_back_before_the_command_ends() {
        let (s, _dir) = test_settings("release", 1);
        let prefix = s.prefix.clone();
        let result = run_command(Some(s), || {
            acquire()?;
            assert!(gpu_slot::try_acquire(&prefix, 1).unwrap().is_none());
            super::release_slot();
            assert!(
                gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
                "free while the result is written"
            );
            // A later render in the same command takes a slot again.
            acquire()?;
            assert!(gpu_slot::try_acquire(&prefix, 1).unwrap().is_none());
            Ok(json!({}))
        })
        .unwrap();
        assert_eq!(result["gpu_slot"]["slot"], 1, "{result}");
        assert!(gpu_slot::try_acquire(&prefix, 1).unwrap().is_some());
    }

    /// Nothing leaks a slot: a failing command, and one whose handler panics, both give it back.
    #[test]
    fn a_failed_or_panicking_command_leaves_no_slot_held() {
        let (s, _dir) = test_settings("failure", 1);
        let prefix = s.prefix.clone();
        let error = run_command(Some(s.clone()), || {
            acquire()?;
            Err(CommandError::new(ErrorCode::BlenderError, "render failed"))
        })
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::BlenderError);
        assert!(
            gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
            "a failed render holds nothing"
        );
        let panicked = std::panic::catch_unwind(|| {
            run_command(Some(s), || {
                acquire()?;
                panic!("render blew up");
            })
        });
        assert!(panicked.is_err());
        assert!(
            gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
            "a panicking render holds nothing"
        );
    }

    #[test]
    fn commands_without_renders_get_no_gpu_fields() {
        let (s, _dir) = test_settings("no-render", 1);
        let result = run_command(Some(s), || Ok(json!({"ok": 1}))).unwrap();
        assert_eq!(result, json!({"ok": 1}));
    }

    /// A synchronous request waits for as long as the GPU is busy, then gets its slot: there is
    /// no deadline that fails healthy work.
    #[test]
    fn a_synchronous_wait_lasts_until_a_slot_frees() {
        let (s, _dir) = test_settings("no-deadline", 1);
        let other = gpu_slot::try_acquire(&s.prefix, 1).unwrap().unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(other);
        });
        let result = run_command(Some(s), || {
            acquire()?;
            Ok(json!({}))
        })
        .unwrap();
        releaser.join().unwrap();
        assert_eq!(result["gpu_slot"]["waited_for"], "slot", "{result}");
        assert!(result["gpu_wait_ms"].as_f64().unwrap() >= 300.0, "{result}");
        // Parallel unit tests may have their own live waits in this process.
        let waits = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            waits
                .iter()
                .all(|w| w.thread != std::thread::current().id()),
            "this command no longer reports a wait once admitted"
        );
    }

    /// While it waits, the request's place in the queue and the holders are published for
    /// session.ping, naming the holding session.
    #[test]
    fn a_waiting_request_publishes_its_queue_place_and_the_holders() {
        let (s, _dir) = test_settings("published", 1);
        let other = gpu_slot::try_acquire_as(&s.prefix, 1, Some("shots-a"), None)
            .unwrap()
            .unwrap();
        let watcher = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            // Other tests in this process wait too: look for this one's holder.
            let seen = loop {
                let found = waits()
                    .into_iter()
                    .find(|row| row["holders"][0]["session_id"] == "shots-a");
                if let Some(row) = found {
                    break row;
                }
                assert!(std::time::Instant::now() < deadline, "no wait published");
                std::thread::sleep(Duration::from_millis(5));
            };
            drop(other);
            seen
        });
        run_command(Some(s), || {
            acquire()?;
            Ok(json!({}))
        })
        .unwrap();
        let row = watcher.join().unwrap();
        assert_eq!(row["waiting_for"], "slot", "{row}");
        assert_eq!(
            (row["position"].clone(), row["queued"].clone()),
            (json!(1), json!(1)),
            "{row}"
        );
        assert_eq!(row["holders"][0]["session_id"], "shots-a", "{row}");
    }

    /// Every wait in this process as session.ping would show it (tests run several at once).
    fn waits() -> Vec<Value> {
        WAITING.lock().unwrap().iter().map(Wait::now).collect()
    }

    /// waited_ms counts the whole wait as it goes, also while the place in the queue stays the
    /// same (it was the time of the last change of place, so 0 for a request first in line).
    #[test]
    fn waited_ms_grows_while_the_place_in_the_queue_stays() {
        let (s, _dir) = test_settings("waited", 1);
        let other = gpu_slot::try_acquire_as(&s.prefix, 1, Some("shots-w"), None)
            .unwrap()
            .unwrap();
        let watcher = std::thread::spawn(move || {
            let mine = || {
                waits()
                    .into_iter()
                    .find(|row| row["holders"][0]["session_id"] == "shots-w")
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let first = loop {
                if let Some(row) = mine() {
                    break row;
                }
                assert!(std::time::Instant::now() < deadline, "no wait published");
                std::thread::sleep(Duration::from_millis(5));
            };
            std::thread::sleep(Duration::from_millis(300));
            let later = mine().expect("still waiting");
            drop(other);
            (first, later)
        });
        run_command(Some(s), || {
            acquire()?;
            Ok(json!({}))
        })
        .unwrap();
        let (first, later) = watcher.join().unwrap();
        assert_eq!(first["position"], later["position"], "{first} {later}");
        let (a, b) = (
            first["waited_ms"].as_u64().unwrap(),
            later["waited_ms"].as_u64().unwrap(),
        );
        assert!(
            b >= a + 300,
            "waited_ms {a} then {b} after 300 ms in the same place"
        );
    }

    /// A synchronous request whose client disconnects stops waiting and takes no slot.
    #[test]
    fn a_disconnected_client_cancels_its_wait() {
        let (s, _dir) = test_settings("gone", 1);
        let prefix = s.prefix.clone();
        let other = gpu_slot::try_acquire(&prefix, 1).unwrap().unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&gone);
        let disconnector = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });
        let error = cmd_jobs::with_request_cancel(gone, || {
            run_command(Some(s), || {
                acquire()?;
                Ok(json!({}))
            })
        })
        .unwrap_err();
        disconnector.join().unwrap();
        assert_eq!(error.code, ErrorCode::JobCancelled, "{}", error.message);
        let details = error.details.unwrap();
        assert_eq!(details["cancelled_by"], "the client disconnected");
        assert!(details["gpu_wait_ms"].as_u64().unwrap() >= 150);
        drop(other);
        assert!(
            gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
            "no slot left held"
        );
    }

    #[test]
    fn queued_job_is_cancelled_by_its_scope() {
        let (s, _dir) = test_settings("cancel", 1);
        let _other = gpu_slot::try_acquire(&s.prefix, 1).unwrap().unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        // The job is cancelled 250 ms into its wait (from its gpu_wait stage), so the reported
        // wait covers those 250 ms however the threads are scheduled.
        let (waiting, wait_began) = std::sync::mpsc::channel();
        let waiting = Mutex::new(waiting);
        let scope = Arc::new(cmd_jobs::JobScope::new(
            "job-1",
            Arc::clone(&flag),
            move |event| {
                if event.stage == "gpu_wait" {
                    let _ = waiting.lock().unwrap().send(());
                }
            },
        ));
        let f = Arc::clone(&flag);
        let canceller = std::thread::spawn(move || {
            wait_began.recv().unwrap();
            std::thread::sleep(Duration::from_millis(250));
            f.store(true, Ordering::SeqCst);
        });
        let error = cmd_jobs::with_job_scope(scope, || {
            run_command(Some(s), || {
                acquire()?;
                Ok(json!({}))
            })
        })
        .unwrap_err();
        canceller.join().unwrap();
        assert_eq!(error.code, ErrorCode::JobCancelled, "{}", error.message);
        let details = error.details.unwrap();
        assert_eq!(details["cancelled_by"], "job.cancel");
        assert!(details["gpu_wait_ms"].as_u64().unwrap() >= 200);
    }

    #[test]
    fn the_session_priority_comes_from_the_config_map() {
        let config = BaConfig {
            gpu_priority: [
                ("film-*".to_string(), 10),
                ("film-a".to_string(), 3),
                ("p*".to_string(), -5),
            ]
            .into_iter()
            .collect(),
            ..BaConfig::default()
        };
        assert_eq!(
            config.gpu_priority_of("film-b"),
            10,
            "the longest prefix wins"
        );
        assert_eq!(config.gpu_priority_of("film-a"), 3, "an exact name wins");
        assert_eq!(config.gpu_priority_of("pbench"), -5);
        assert_eq!(config.gpu_priority_of("other"), 0);
    }
}
