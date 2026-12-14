//! GPU admission end to end, GPU-free: two real daemons share one machine-wide GPU slot
//! (config gpu_slots = 1, gpu_slots_for_cpu_renders so their Cycles CPU renders take slots like
//! GPU renders do). A render queues while another process holds the slot, reports gpu_wait_ms,
//! a render waits with no deadline (session.ping answers meanwhile and shows its gpu_queue place),
//! a queued background render is cancellable with job.cancel, a synchronous one ends when its
//! client disconnects, and the slot is free again as soon as a render returns.

use ba_spec::SpecRegistry;
use ba_supervisor::ba_protocol::{Request, write_frame};
use ba_supervisor::gpu_slot;
use ba_supervisor::{SessionClient, SessionManager};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod common;

const PREFIX: &str = "teartest-gpu-admission";

struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The pid holding the session's life lock: its running daemon.
fn daemon_pid(manager: &SessionManager, session: &str) -> u32 {
    manager
        .liveness(session)
        .unwrap()
        .pid()
        .expect("a running daemon")
}

/// True while `pid` holds the session's life lock.
#[allow(dead_code)]
fn runs(manager: &SessionManager, session: &str, pid: u32) -> bool {
    manager.liveness(session).unwrap().pid() == Some(pid)
}

/// Waits up to `timeout` until `pid` no longer holds the session's life lock.
#[allow(dead_code)]
fn wait_exit(manager: &SessionManager, session: &str, pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while runs(manager, session, pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

struct Cleanup(SessionManager);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for record in self.0.list_records() {
            let _ = self.0.stop(&record.session_id);
        }
    }
}

fn manager(root: &Path, config: Value) -> SessionManager {
    manager_with(root, config, false)
}

fn manager_with(root: &Path, config: Value, gpu: bool) -> SessionManager {
    manager_full(root, config, gpu, 120)
}

fn manager_full(root: &Path, config: Value, gpu: bool, idle_shutdown_secs: u64) -> SessionManager {
    let config_file = root.join("config.json");
    std::fs::write(&config_file, config.to_string()).unwrap();
    let base = ba_supervisor::ba_protocol::BaConfig {
        cache_dir: Some(root.join("cache")),
        idle_shutdown_secs,
        ..Default::default()
    };
    let mut manager = SessionManager::new(Some(root.join("rt")), base);
    // The test's own slots: environment overrides (such as a machine-wide GPU test budget)
    // would win over the config file.
    let launcher = ba_supervisor::DaemonLauncher::new(env!("CARGO_BIN_EXE_ba-daemon"))
        .env("BAKU_CONFIG", config_file.as_os_str())
        .env(
            "BAKU_GPU_SLOTS",
            config["gpu_slots"].as_u64().unwrap_or(2).to_string(),
        )
        .env(
            "BAKU_GPU_MIN_FREE_MIB",
            config["gpu_min_free_mib"].as_u64().unwrap_or(0).to_string(),
        )
        .env(
            "BAKU_GPU_SLOT_PREFIX",
            config["gpu_slot_prefix"].as_str().unwrap_or_default(),
        );
    manager.set_daemon_launcher(if gpu {
        launcher
    } else {
        // Exercise the unknown-probe path on every machine.
        launcher.env("BAKU_GPU_MEMORY_PROBE", "none")
    });
    manager.set_init_gpu(gpu);
    manager
}

fn call(client: &SessionClient, cmd: &str, params: Value) -> Value {
    let result = client
        .call(cmd, params.clone())
        .unwrap_or_else(|e| panic!("{cmd} {params}: {e}"));
    if let Some(spec) = SpecRegistry::load_all().get(cmd)
        && cmd.starts_with("render.")
        && params.get("background").is_none()
    {
        let errors = ba_spec::validate_params(&result, &spec.result_schema);
        assert!(
            errors.is_empty(),
            "{cmd} result does not match its schema: {errors:?}\n{result}"
        );
    }
    result
}

fn job_state(client: &SessionClient, id: &str) -> Value {
    call(client, "job.status", json!({"job_id": id}))
}

/// Cycles' adaptive sampling off, so a frame really renders its samples.
fn no_adaptive() -> String {
    "C.scene.cycles.use_adaptive_sampling = false;\n".to_string()
}

/// Cycles on the CPU at a tiny size; samples set how long one frame takes.
fn scene(samples: u32) -> String {
    format!(
        "const sc = C.scene;\n\
         sc.render.engine = 'CYCLES';\n\
         sc.cycles.samples = {samples};\n\
         sc.cycles.device = 'CPU';\n\
         sc.cycles.use_denoising = false;\n\
         sc.render.resolution_x = 64;\n\
         sc.render.resolution_y = 36;\n\
         sc.render.resolution_percentage = 100;\n\
         sc.frame_start = 1;\n\
         sc.frame_end = 8;\n\
         return true;"
    )
}

#[test]
fn two_daemons_share_one_gpu_slot() {
    let root = common::root("adm");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({
            "gpu_slots": 1,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
            "gpu_min_free_mib": 1000,
        }),
    );
    let _cleanup = Cleanup(manager.clone());
    let a = manager
        .ensure_running(&format!("{PREFIX}-a"))
        .expect("daemon a");
    let b = manager
        .ensure_running(&format!("{PREFIX}-b"))
        .expect("daemon b");
    call(
        &a,
        "script.run",
        json!({"code": scene(512), "timeout_ms": 120_000}),
    );
    call(
        &b,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();

    // Uncontended: the render takes slot 1 at once and reports it; the probe is unknown, so the
    // VRAM check is skipped with one VRAM_UNKNOWN warning per daemon.
    let first = call(&b, "render.frame", json!({"path": out("b0.png")}));
    assert_eq!(first["gpu_slot"]["slot"], 1, "{first}");
    assert_eq!(first["gpu_slot"]["slots"], 1);
    assert_eq!(first["gpu_slot"]["waited_for"], Value::Null);
    assert_eq!(first["gpu_slot"]["vram_check"], "unknown");
    assert_eq!(
        first["gpu_slot"]["warnings"][0]["code"], "VRAM_UNKNOWN",
        "{first}"
    );
    assert!(first["gpu_wait_ms"].is_number(), "{first}");
    let second = call(&b, "render.frame", json!({"path": out("b1.png")}));
    assert_eq!(
        second["gpu_slot"]["warnings"],
        json!([]),
        "warned once: {second}"
    );
    // Released as soon as the render returned.
    assert!(gpu_slot::try_acquire(&prefix, 1).unwrap().is_some());
    // Commands that do not render take no slot and get no GPU fields.
    let inspect = call(&b, "scene.inspect", json!({}));
    assert!(inspect.get("gpu_wait_ms").is_none());

    // Another process (here the test, like a flock wrapper) holds the slot: a background render
    // queues, and job.cancel stops it before it ever renders.
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let job = call(
        &b,
        "render.frame",
        json!({"path": out("queued.png"), "background": true}),
    );
    let id = job["job_id"].as_str().unwrap().to_string();
    // Until it waits for the slot: a job reaches its GPU wait after it starts.
    let deadline = Instant::now() + Duration::from_secs(60);
    let view = loop {
        let view = job_state(&b, &id);
        if view["stage"] == "gpu_wait" {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "the job never waited for the slot: {view}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(view["state"], "running", "{view}");
    assert_eq!(view["stage"], "gpu_wait", "{view}");
    assert!(!Path::new(&out("queued.png")).exists());
    call(&b, "job.cancel", json!({"job_id": id}));
    let done = call(&b, "job.wait", json!({"job_id": id, "timeout_ms": 20000}));
    assert_eq!(done["state"], "cancelled", "{done}");
    assert!(!Path::new(&out("queued.png")).exists());

    // A synchronous render waits for as long as the slot is held, with no deadline of its own:
    // here 2 s more once it is seen waiting, so its wait is longer than that. Meanwhile
    // session.ping answers on the control plane and shows where the render stands in the queue
    // and who holds the slot.
    let releaser = {
        let b = b.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(60);
            let ping = loop {
                let ping = b
                    .call("session.ping", json!({}))
                    .expect("ping during the wait");
                if ping["gpu_queue"] != Value::Null {
                    break ping;
                }
                assert!(Instant::now() < deadline, "the render never queued: {ping}");
                std::thread::sleep(Duration::from_millis(20));
            };
            std::thread::sleep(Duration::from_secs(2));
            drop(held);
            ping
        })
    };
    let waited = call(&b, "render.frame", json!({"path": out("waited.png")}));
    let ping = releaser.join().unwrap();
    assert_eq!(waited["gpu_slot"]["waited_for"], "slot", "{waited}");
    assert!(
        waited["gpu_wait_ms"].as_f64().unwrap() >= 2000.0,
        "{waited}"
    );
    let queue = &ping["gpu_queue"];
    assert_eq!(queue["waiting_for"], "slot", "{ping}");
    assert_eq!(
        (queue["position"].clone(), queue["queued"].clone()),
        (json!(1), json!(1)),
        "{ping}"
    );
    assert_eq!(queue["holders"][0]["slot"], 1, "{ping}");
    assert_eq!(
        b.call("session.ping", json!({})).unwrap()["gpu_queue"],
        Value::Null,
        "no wait once admitted"
    );

    // A client that gives up disconnects (no client waits on a deadline: a working daemon sends
    // keepalives), and the daemon stops waiting: nothing renders for it once the slot frees, and
    // the next request is served at once.
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let mut stream = b.open_stream().expect("connect to b");
    let request = Request::new("render.frame", json!({"path": out("gone.png")}))
        .with_id("gone")
        .with_token(b.token());
    write_frame(&mut stream, &request).expect("send render.frame");
    let deadline = Instant::now() + Duration::from_secs(30);
    while b.call("session.ping", json!({})).unwrap()["gpu_queue"] == Value::Null {
        assert!(Instant::now() < deadline, "the render never queued");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(10);
    while b.call("session.ping", json!({})).unwrap()["gpu_queue"] != Value::Null {
        assert!(Instant::now() < deadline, "the abandoned wait never ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(held);
    let after = call(&b, "render.frame", json!({"path": out("after.png")}));
    assert_eq!(after["gpu_slot"]["waited_for"], Value::Null, "{after}");
    assert!(
        !Path::new(&out("gone.png")).exists(),
        "nothing rendered for a gone client"
    );

    // Two daemons: a's slow sequence holds the slot; b's render queues until a's is done.
    let job = call(
        &a,
        "render.sequence",
        json!({"out_dir": out("seq-a"), "frame_start": 1, "frame_end": 4, "background": true}),
    );
    let a_id = job["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = job_state(&a, &a_id);
        if view["state"] == "running" && gpu_slot::try_acquire(&prefix, 1).unwrap().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "a never took the slot: {view}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let queued = call(&b, "render.frame", json!({"path": out("b2.png")}));
    // b could not render until a's frames were done. It may get in while a writes its result:
    // the slot comes back when a's last frame is rendered, not when its command returns.
    assert_eq!(queued["gpu_slot"]["waited_for"], "slot", "{queued}");
    assert!(queued["gpu_wait_ms"].as_f64().unwrap() > 0.0, "{queued}");
    let a_result = call(&a, "job.wait", json!({"job_id": a_id, "timeout_ms": 30000}));
    assert_eq!(a_result["state"], "succeeded", "{a_result}");
    assert_eq!(a_result["result"]["gpu_slot"]["slot"], 1, "{a_result}");
    assert!(gpu_slot::try_acquire(&prefix, 1).unwrap().is_some());
}

/// Two GPU daemons, one slot, the machine's real VRAM probe: a GPU render queues behind the
/// other daemon's, and the uncontended acquire cost (with and without the VRAM check) is printed.
#[test]
#[ignore = "needs the GPU"]
fn gpu_daemons_queue_for_one_slot() {
    let root = common::root("adm-gpu");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager_with(
        &tmp.0,
        json!({"gpu_slots": 1, "gpu_slot_prefix": prefix, "gpu_min_free_mib": 1}),
        true,
    );
    let _cleanup = Cleanup(manager.clone());
    let a = manager
        .ensure_running(&format!("{PREFIX}-gpu-a"))
        .expect("daemon a");
    let b = manager
        .ensure_running(&format!("{PREFIX}-gpu-b"))
        .expect("daemon b");
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();
    let preview = |name: &str| {
        call(
            &b,
            "render.frame",
            json!({"preset": "workbench", "width": 320, "height": 180, "path": out(name)}),
        )
    };

    preview("warm.png");
    let checked = preview("checked.png");
    let probe = ba_supervisor::vram::backend();
    let expected = if probe == ba_supervisor::GpuMemoryBackend::None {
        "unknown"
    } else {
        "ok"
    };
    assert_eq!(checked["gpu_slot"]["vram_check"], expected, "{checked}");
    if expected == "ok" {
        assert!(checked["gpu_slot"]["free_vram_mib"].as_u64().unwrap() > 0);
    }
    call(
        &b,
        "config.set",
        json!({"gpu_min_free_mib": 0, "persist": false}),
    );
    let unchecked = preview("unchecked.png");
    assert_eq!(unchecked["gpu_slot"]["vram_check"], "off", "{unchecked}");
    eprintln!(
        "GPU_ADMISSION_BENCH uncontended gpu_wait_ms: with VRAM check ({}) {} ms, without {} ms; render_ms {}",
        probe.name(),
        checked["gpu_wait_ms"],
        unchecked["gpu_wait_ms"],
        unchecked["render_ms"]
    );

    // a's Cycles GPU sequence holds the slot; b's preview queues until it is done.
    call(
        &a,
        "script.run",
        json!({"code": "const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'GPU';
sc.cycles.samples = 2048;
sc.cycles.use_denoising = false;
sc.render.resolution_x = 320;
sc.render.resolution_y = 180;
return true;", "timeout_ms": 120_000}),
    );
    let job = call(
        &a,
        "render.sequence",
        json!({"out_dir": out("seq-a"), "frame_start": 1, "frame_end": 6, "background": true}),
    );
    let a_id = job["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let view = job_state(&a, &a_id);
        if view["state"] == "running" && gpu_slot::try_acquire(&prefix, 1).unwrap().is_none() {
            break;
        }
        assert!(
            !ba_commands_terminal(&view),
            "a finished before b could queue: {view}"
        );
        assert!(Instant::now() < deadline, "a never took the slot: {view}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let queued = preview("queued.png");
    // As above: b waited for a's frames, and may have got in while a wrote its result.
    assert_eq!(queued["gpu_slot"]["waited_for"], "slot", "{queued}");
    let a_result = call(&a, "job.wait", json!({"job_id": a_id}));
    assert_eq!(a_result["state"], "succeeded", "{a_result}");
    eprintln!(
        "GPU_ADMISSION_BENCH queued preview gpu_wait_ms {} behind a {} ms sequence",
        queued["gpu_wait_ms"], a_result["result"]["elapsed_ms"]
    );
}

/// No path leaves a slot behind, and a session that renders without the GPU never takes one:
/// a render cancelled while it holds the slot frees it, and a GPU-free session (the default,
/// without gpu_slots_for_cpu_renders) renders with no admission at all.
#[test]
fn a_cancelled_render_frees_its_slot_and_gpu_free_takes_none() {
    let root = common::root("adm-free");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();
    let manager = manager(
        &tmp.0,
        json!({
            "gpu_slots": 1,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
        }),
    );
    let _cleanup = Cleanup(manager.clone());
    let a = manager
        .ensure_running(&format!("{PREFIX}-cancel"))
        .expect("daemon");
    // Adaptive sampling off, so the frame renders long enough to be cancelled mid-render.
    call(
        &a,
        "script.run",
        json!({"code": format!("{}{}", no_adaptive(), scene(8192)), "timeout_ms": 120_000}),
    );
    let job = call(
        &a,
        "render.sequence",
        json!({"out_dir": out("seq"), "frame_start": 1, "frame_end": 4, "background": true}),
    );
    let id = job["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let view = job_state(&a, &id);
        if view["state"] == "running" && gpu_slot::try_acquire(&prefix, 1).unwrap().is_none() {
            break;
        }
        assert!(
            !ba_commands_terminal(&view),
            "the render finished before it could be cancelled: {view}"
        );
        assert!(
            Instant::now() < deadline,
            "the render never started: {view}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    call(&a, "job.cancel", json!({"job_id": id}));
    let done = call(&a, "job.wait", json!({"job_id": id, "timeout_ms": 60000}));
    assert_eq!(done["state"], "cancelled", "{done}");
    assert!(
        gpu_slot::try_acquire(&prefix, 1).unwrap().is_some(),
        "a cancelled render leaves no slot held"
    );

    // A GPU-free session renders Cycles on the CPU and takes no slot: its result has no
    // admission fields, and it renders while another process holds every slot.
    let free_root = tmp.0.join("free");
    std::fs::create_dir_all(&free_root).unwrap();
    let free = manager_full(
        &free_root,
        json!({"gpu_slots": 1, "gpu_slot_prefix": prefix}),
        false,
        120,
    );
    let _free_cleanup = Cleanup(free.clone());
    let b = free
        .ensure_running(&format!("{PREFIX}-gpu-free"))
        .expect("GPU-free daemon");
    call(
        &b,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let frame = call(&b, "render.frame", json!({"path": out("free.png")}));
    assert!(frame.get("gpu_slot").is_none(), "no slot taken: {frame}");
    assert!(frame.get("gpu_wait_ms").is_none(), "no wait: {frame}");
    assert!(Path::new(&out("free.png")).is_file());
    drop(held);
}

/// Two slots, three sessions rendering: each render waits for a slot of a running render, not
/// for the sessions' lifetime, and all three finish. The waits are printed, not asserted.
#[test]
fn renders_queue_one_render_deep_not_one_session_deep() {
    let root = common::root("adm-three");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({
            "gpu_slots": 2,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
        }),
    );
    let _cleanup = Cleanup(manager.clone());
    let sessions: Vec<SessionClient> = (0..3)
        .map(|index| {
            let client = manager
                .ensure_running(&format!("{PREFIX}-three-{index}"))
                .expect("daemon");
            call(
                &client,
                "script.run",
                json!({"code": format!("{}{}", no_adaptive(), scene(256)), "timeout_ms": 120_000}),
            );
            // Warm: the first render of a session loads kernels, which is not what is measured.
            call(
                &client,
                "render.frame",
                json!({"path": tmp.0.join(format!("warm{index}.png"))}),
            );
            client
        })
        .collect();

    let results: Vec<Value> = std::thread::scope(|scope| {
        let handles: Vec<_> = sessions
            .iter()
            .enumerate()
            .map(|(index, client)| {
                let path = tmp.0.join(format!("three{index}.png"));
                scope.spawn(move || {
                    client
                        .call("render.frame", json!({"path": path}))
                        .expect("render")
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (index, result) in results.iter().enumerate() {
        eprintln!(
            "SLOT_QUEUE session {index}: gpu_wait_ms {} waited_for {} render_ms {} elapsed_ms {}",
            result["gpu_wait_ms"],
            result["gpu_slot"]["waited_for"],
            result["render_ms"],
            result["elapsed_ms"]
        );
        assert!(result["gpu_slot"]["slot"].is_u64(), "{result}");
    }
    let waited = results
        .iter()
        .filter(|r| r["gpu_slot"]["waited_for"] == "slot")
        .count();
    assert!(waited <= 1, "two slots admit two of the three at once");
    assert!(
        gpu_slot::try_acquire(&prefix, 2).unwrap().is_some(),
        "the slots are free once the renders returned"
    );
}

/// render.frame's per-call device: CPU renders on the CPU, so it takes no GPU slot and never
/// waits for admission - it goes ahead while every slot is held, where the same call without
/// the override queues.
#[test]
fn a_cpu_render_needs_no_admission() {
    let root = common::root("adm-cpu");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({
            "gpu_slots": 1,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
        }),
    );
    let _cleanup = Cleanup(manager.clone());
    let a = manager
        .ensure_running(&format!("{PREFIX}-cpu"))
        .expect("daemon");
    call(
        &a,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();
    let _held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");

    // Without the override the render queues for the held slot (cancelled here).
    let queued = call(
        &a,
        "render.frame",
        json!({"path": out("waited.png"), "background": true}),
    );
    let queued_id = queued["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    while job_state(&a, &queued_id)["stage"] != "gpu_wait" {
        assert!(Instant::now() < deadline, "the render never queued");
        std::thread::sleep(Duration::from_millis(50));
    }
    call(&a, "job.cancel", json!({"job_id": queued_id}));
    call(
        &a,
        "job.wait",
        json!({"job_id": queued_id, "timeout_ms": 20000}),
    );

    // With device CPU it renders while the only slot is still held (`_held`): a render that
    // waited for admission could not finish before it is released. Its result has no GPU
    // admission fields.
    let cpu = call(
        &a,
        "render.frame",
        json!({"path": out("cpu.png"), "device": "CPU"}),
    );
    assert_eq!(cpu["device"], "CPU", "{cpu}");
    assert!(cpu.get("gpu_slot").is_none(), "no slot taken: {cpu}");
    assert!(cpu.get("gpu_wait_ms").is_none(), "no wait: {cpu}");
    assert!(Path::new(&out("cpu.png")).is_file());

    // A background job is admitted the same way: no slot, no queueing.
    let job = call(
        &a,
        "render.frame",
        json!({"path": out("cpu-job.png"), "device": "CPU", "background": true}),
    );
    let done = call(
        &a,
        "job.wait",
        json!({"job_id": job["job_id"], "timeout_ms": 30000}),
    );
    assert_eq!(done["state"], "succeeded", "{done}");
    assert!(done["result"].get("gpu_slot").is_none(), "{done}");
}

/// A waiting render names the session holding the slot (job.status gpu_queue), so nobody needs
/// to look for lock files to find out who to ask.
#[test]
fn a_waiting_render_names_the_holding_session() {
    let root = common::root("adm-who");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({
            "gpu_slots": 1,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
        }),
    );
    let _cleanup = Cleanup(manager.clone());
    let holder_session = format!("{PREFIX}-holder");
    let a = manager.ensure_running(&holder_session).expect("daemon a");
    let b = manager
        .ensure_running(&format!("{PREFIX}-waiter"))
        .expect("daemon b");
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();
    // Adaptive sampling off, so a's first frame really renders its samples and outlasts b's
    // wait; the job is cancelled below.
    call(
        &a,
        "script.run",
        json!({"code": format!("{}{}", no_adaptive(), scene(4096)), "timeout_ms": 120_000}),
    );
    call(
        &b,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );

    let job = call(
        &a,
        "render.sequence",
        json!({"out_dir": out("seq-a"), "frame_start": 1, "frame_end": 8, "background": true}),
    );
    let a_id = job["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = job_state(&a, &a_id);
        if view["state"] == "running" && gpu_slot::try_acquire(&prefix, 1).unwrap().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "a never took the slot: {view}");
        std::thread::sleep(Duration::from_millis(20));
    }

    let waiting = call(
        &b,
        "render.frame",
        json!({"path": out("busy.png"), "background": true}),
    );
    let b_id = waiting["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    let view = loop {
        let view = job_state(&b, &b_id);
        if view.get("gpu_queue").is_some() {
            break view;
        }
        assert!(Instant::now() < deadline, "no gpu_queue reported: {view}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let queue = &view["gpu_queue"];
    assert_eq!(queue["position"], 1, "{view}");
    let holder = &queue["holders"][0];
    assert_eq!(holder["slot"], 1, "{view}");
    assert_eq!(holder["session_id"], holder_session.as_str(), "{view}");
    assert_eq!(
        holder["pid"],
        daemon_pid(&manager, &holder_session),
        "{view}"
    );
    assert!(holder["held_s"].is_number(), "{view}");
    call(&b, "job.cancel", json!({"job_id": b_id}));
    call(&b, "job.wait", json!({"job_id": b_id, "timeout_ms": 20000}));
    call(&a, "job.cancel", json!({"job_id": a_id}));
    let a_result = call(&a, "job.wait", json!({"job_id": a_id, "timeout_ms": 60000}));
    assert_eq!(a_result["state"], "cancelled", "{a_result}");
}

/// Short enough for a fast test, long enough that a slow host cannot mistake a started
/// daemon for an idle one.
const IDLE_SECS: u64 = 3;

/// A queued background render waits as long as the GPU is busy, with no deadline: job.cancel
/// stops it, an uncancelled one keeps its daemon up (past the idle limit) and renders once the
/// slot frees, and the daemon idles out after that.
#[test]
fn a_queued_background_render_waits_until_admitted() {
    let root = common::root("adm-bg");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager_full(
        &tmp.0,
        json!({
            "gpu_slots": 1,
            "gpu_slots_for_cpu_renders": true,
            "gpu_slot_prefix": prefix,
        }),
        false,
        IDLE_SECS,
    );
    let _cleanup = Cleanup(manager.clone());
    let session = format!("{PREFIX}-bg");
    let a = manager.ensure_running(&session).expect("daemon");
    let pid = daemon_pid(&manager, &session);
    call(
        &a,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let queue_up = |name: &str| {
        let job = call(
            &a,
            "render.frame",
            json!({"path": out(name), "background": true}),
        );
        let id = job["job_id"].as_str().unwrap().to_string();
        let deadline = Instant::now() + Duration::from_secs(30);
        while job_state(&a, &id)["stage"] != "gpu_wait" {
            assert!(Instant::now() < deadline, "the job never queued");
            std::thread::sleep(Duration::from_millis(20));
        }
        id
    };

    let id = queue_up("cancelled.png");
    call(&a, "job.cancel", json!({"job_id": id}));
    let done = call(&a, "job.wait", json!({"job_id": id, "timeout_ms": 20000}));
    assert_eq!(done["state"], "cancelled", "{done}");

    // Nobody cancels this one: it is still waiting well past the idle limit, its daemon alive.
    let id = queue_up("queued.png");
    std::thread::sleep(Duration::from_secs(2 * IDLE_SECS));
    let view = job_state(&a, &id);
    assert_eq!(
        (view["state"].clone(), view["stage"].clone()),
        (json!("running"), json!("gpu_wait")),
        "{view}"
    );
    assert!(
        runs(&manager, &session, pid),
        "the daemon stays up while its job waits"
    );
    drop(held);
    let done = call(&a, "job.wait", json!({"job_id": id, "timeout_ms": 60000}));
    assert_eq!(done["state"], "succeeded", "{done}");
    assert!(
        done["result"]["gpu_wait_ms"].as_f64().unwrap() >= (2000 * IDLE_SECS) as f64,
        "{done}"
    );
    assert!(Path::new(&out("queued.png")).is_file());

    // Done: the session is idle and its idle shutdown fires.
    let bound = Duration::from_secs(10 * IDLE_SECS);
    let gone = Instant::now() + bound;
    while runs(&manager, &session, pid) {
        assert!(
            Instant::now() < gone,
            "daemon {pid} still runs {bound:?} after its job, with a {IDLE_SECS}s idle limit"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn ba_commands_terminal(view: &Value) -> bool {
    matches!(
        view["state"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}

/// Holds the GPU slot until session `client`'s script has run `ms` with its render queued, then
/// frees it.
fn release_after_wait(
    client: &SessionClient,
    held: impl Send + 'static,
    ms: u64,
) -> std::thread::JoinHandle<()> {
    let client = client.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let ping = call(&client, "session.ping", json!({}));
            if !ping["gpu_queue"].is_null()
                && ping["running"]["ms"].as_u64().is_some_and(|run| run >= ms)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the render never queued for {ms} ms: {ping}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(held);
    })
}

/// A script's budget (timeout_ms) bounds its own work: what its renders wait for GPU admission is
/// left out and reported; its own work past the budget still times out, and the error splits the
/// elapsed time into work and wait.
#[test]
fn a_script_budget_leaves_out_gpu_queue_wait() {
    const BUDGET: u64 = 1500;
    let root = common::root("gpu-budget");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({"gpu_slots": 1, "gpu_slots_for_cpu_renders": true, "gpu_slot_prefix": prefix}),
    );
    let _cleanup = Cleanup(manager.clone());
    let b = manager
        .ensure_running(&format!("{PREFIX}-budget"))
        .expect("daemon");
    call(
        &b,
        "script.run",
        json!({"code": scene(1), "timeout_ms": 120_000}),
    );
    let out = |name: &str| tmp.0.join(name).to_string_lossy().into_owned();

    // The render waits in the queue past the script's budget: the script still completes, and its
    // summary reports the wait.
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let release = release_after_wait(&b, held, 3 * BUDGET);
    let code = format!(
        "await ba.render.frame({{path: {:?}}});\nreturn 'done';",
        out("queued.png")
    );
    let done = call(
        &b,
        "script.run",
        json!({"code": code, "timeout_ms": BUDGET}),
    );
    release.join().unwrap();
    assert_eq!(done["result"], "done", "{done}");
    assert!(
        done["summary"]["gpu_wait_ms"].as_f64().unwrap() > BUDGET as f64,
        "{done}"
    );

    let summary = &done["summary"];
    let render = summary["render_ms"].as_f64().unwrap();
    let queued = summary["gpu_wait_ms"].as_f64().unwrap();
    assert!(
        render > 0. && render + queued <= summary["elapsed_ms"].as_f64().unwrap() + 0.01,
        "{summary}"
    );

    // Its own work past the budget, after a queue wait, times out; the error splits the elapsed
    // time.
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let release = release_after_wait(&b, held, BUDGET);
    let code = format!(
        "await ba.render.frame({{path: {:?}}});\nwhile (true) {{}}",
        out("then-work.png")
    );
    let error = match b.call("script.run", json!({"code": code, "timeout_ms": BUDGET})) {
        Err(ba_supervisor::SupervisorError::Remote(error)) => error,
        other => panic!("expected the run's TIMEOUT: {other:?}"),
    };
    release.join().unwrap();
    assert_eq!(error.code.as_str(), "TIMEOUT", "{error:?}");
    let details = error.details.expect("details");
    assert_eq!(details["timeout_ms"], BUDGET, "{details}");
    assert_eq!(details["timeout_from"], "timeout_ms", "{details}");
    let number = |key: &str| {
        details[key]
            .as_f64()
            .unwrap_or_else(|| panic!("{key}: {details}"))
    };
    assert!(number("gpu_wait_ms") > 0.0, "{details}");
    assert!(number("work_ms") >= BUDGET as f64, "{details}");
    assert!(
        (number("elapsed_ms") - number("work_ms") - number("gpu_wait_ms") - number("render_ms"))
            .abs()
            < 0.01,
        "{details}"
    );
}

/// A job admitted after a wait for the GPU says it runs again: its stage leaves gpu_wait.
#[test]
fn a_job_admitted_after_a_wait_reports_it_runs() {
    let root = common::root("adm-st");
    let tmp = Tmp(root);
    let prefix = tmp.0.join("slots").join("gpu-slot");
    let manager = manager(
        &tmp.0,
        json!({"gpu_slots": 1, "gpu_slots_for_cpu_renders": true, "gpu_slot_prefix": prefix}),
    );
    let _cleanup = Cleanup(manager.clone());
    let a = manager
        .ensure_running(&format!("{PREFIX}-stage"))
        .expect("daemon");
    // A frame that renders until it is cancelled.
    let code = format!("{}{}", no_adaptive(), scene(1_000_000));
    call(
        &a,
        "script.run",
        json!({"code": code, "timeout_ms": 120_000}),
    );
    let held = gpu_slot::try_acquire(&prefix, 1)
        .unwrap()
        .expect("slot free");
    let path = tmp.0.join("long.png").to_string_lossy().into_owned();
    let job = call(
        &a,
        "render.frame",
        json!({"path": path, "background": true}),
    );
    let id = job["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    while job_state(&a, &id)["stage"] != "gpu_wait" {
        assert!(Instant::now() < deadline, "the job never queued");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(held);
    // Admitted: session.ping shows no queue, and the job's stage says it runs.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = job_state(&a, &id);
        let queued = !call(&a, "session.ping", json!({}))["gpu_queue"].is_null();
        if !queued && view["stage"] == "running" {
            assert_eq!(view["state"], "running", "{view}");
            break;
        }
        assert!(Instant::now() < deadline, "admitted, still says: {view}");
        std::thread::sleep(Duration::from_millis(20));
    }
    call(&a, "job.cancel", json!({"job_id": id}));
    let done = call(&a, "job.wait", json!({"job_id": id, "timeout_ms": 60000}));
    assert_eq!(done["state"], "cancelled", "{done}");
}
