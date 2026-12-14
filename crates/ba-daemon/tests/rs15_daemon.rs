//! RS-15 daemon end-to-end test: multi-client socket server, auth, config.*,
//! async jobs, FIFO ordering, live progress streaming, cancellation,
//! job.wait timeouts and idle shutdown.
//!
//! GPU-free by design: Blender is initialised with init_gpu = false and every job
//! here is either a normal data command or daemon.selftest (a CPU-only job that
//! publishes progress exactly like a render). Real render tests live in
//! rs15_gpu_prewarm.rs and are #[ignore]d.
//!
//! Blender can be initialised only once per OS process, so the daemon runs on the
//! test's main thread and all clients are driven from one helper thread. That is
//! also how production runs it (ba-daemon main thread == actor thread).

use ba_daemon::ServerOptions;
use ba_protocol::{ErrorCode, ProgressEvent, Request, Response, read_frame, write_frame};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

mod common;

const TOKEN: &str = "rs15-secret-token";

fn temp_root() -> PathBuf {
    common::root("rs15-e2e")
}

struct Client {
    stream: ba_protocol::transport::Stream,
    token: Option<String>,
    next_id: u64,
}

impl Client {
    fn connect(socket: &Path, token: Option<&str>) -> io::Result<Self> {
        let stream = ba_protocol::transport::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        stream.set_write_timeout(Some(Duration::from_secs(20)))?;
        Ok(Self {
            stream,
            token: token.map(str::to_string),
            next_id: 0,
        })
    }

    fn connect_retry(socket: &Path, token: Option<&str>) -> Self {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match Self::connect(socket, token) {
                Ok(client) => return client,
                Err(error) => {
                    if Instant::now() >= deadline {
                        panic!(
                            "daemon never accepted a connection on {:?}: {}",
                            socket, error
                        );
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    fn call(&mut self, cmd: &str, params: Value) -> Response {
        let token = self.token.clone();
        self.call_as(token, cmd, params)
    }

    fn call_as(&mut self, token: Option<String>, cmd: &str, params: Value) -> Response {
        self.next_id += 1;
        let request = Request {
            id: Some(format!("req-{}", self.next_id)),
            cmd: cmd.to_string(),
            params,
            token,
            protocol: ba_protocol::PROTOCOL_VERSION,
            extensions: None,
        };
        write_frame(&mut self.stream, &request).expect("write request");
        Response::read(&mut self.stream, &mut |frame| {
            panic!("{cmd}: expected a Response frame, got {frame}")
        })
        .expect("read response frame")
        .expect("daemon closed the connection")
    }

    /// job.wait with stream_progress: ProgressEvent frames, then the Response.
    fn call_stream(&mut self, cmd: &str, params: Value) -> (Vec<ProgressEvent>, Response) {
        self.next_id += 1;
        let request = Request {
            id: Some(format!("req-{}", self.next_id)),
            cmd: cmd.to_string(),
            params,
            token: self.token.clone(),
            protocol: ba_protocol::PROTOCOL_VERSION,
            extensions: None,
        };
        write_frame(&mut self.stream, &request).expect("write stream request");
        let mut events = Vec::new();
        loop {
            let value: Value = read_frame(&mut self.stream)
                .expect("read stream frame")
                .expect("daemon closed the stream");
            if value.get("keepalive").is_some() {
                continue;
            }
            if value.get("ok").is_some() {
                let response: Response = serde_json::from_value(value).expect("response decodes");
                return (events, response);
            }
            let event: ProgressEvent = serde_json::from_value(value.clone())
                .unwrap_or_else(|e| panic!("bad progress event {}: {}", value, e));
            events.push(event);
        }
    }
}

fn ok(response: Response, what: &str) -> Value {
    if !response.ok {
        panic!("{} failed: {:?}", what, response.error);
    }
    response.result.unwrap_or(Value::Null)
}

fn err_code(response: Response) -> ErrorCode {
    match response.error {
        Some(error) => error.code,
        None => panic!("expected an error body, got a successful response"),
    }
}

fn job_id_from(value: &Value) -> String {
    value["job_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no job_id in {}", value))
        .to_string()
}

fn wait_until_running(client: &mut Client, job_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let view = ok(
            client.call("job.status", json!({ "job_id": job_id })),
            "job.status",
        );
        match view["state"].as_str() {
            Some("running") => return,
            Some("succeeded") | Some("failed") | Some("cancelled") => {
                panic!(
                    "job {} finished while we waited for it to run: {}",
                    job_id, view
                )
            }
            _ => {}
        }
        assert!(Instant::now() < deadline, "job {} never started", job_id);
        thread::sleep(Duration::from_millis(10));
    }
}

fn client_scenario(socket: &Path, config_path: &Path) {
    let cold_start = Instant::now();
    let mut keeper = Client::connect_retry(socket, Some(TOKEN));
    let first_ping = ok(
        keeper.call("session.ping", json!({})),
        "session.ping (cold)",
    );
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "RS15 cold start -> first ping: {:.1} ms (gpu={})",
        cold_ms, first_ping["gpu"]["backend"]
    );

    // --- auth ------------------------------------------------------------
    let denied = keeper.call_as(Some("wrong".to_string()), "session.ping", json!({}));
    assert!(!denied.ok, "wrong token must be rejected");
    assert_eq!(err_code(denied), ErrorCode::AuthError);
    let missing = keeper.call_as(None, "session.ping", json!({}));
    assert_eq!(err_code(missing), ErrorCode::AuthError);

    // --- session basics ---------------------------------------------------
    let ping_rounds = 50;
    let ping_started = Instant::now();
    for _ in 0..ping_rounds {
        ok(
            keeper.call("session.ping", json!({})),
            "session.ping (timed)",
        );
    }
    eprintln!(
        "RS15 ping round-trip over one socket: {:.3} ms/req ({} reqs)",
        ping_started.elapsed().as_secs_f64() * 1000.0 / ping_rounds as f64,
        ping_rounds
    );
    let ping = ok(keeper.call("session.ping", json!({})), "session.ping");
    assert_eq!(ping["pong"], true);
    assert_eq!(ping["session_id"], "rs15-test");
    assert!(
        ping["blender_version"]
            .as_str()
            .unwrap_or("")
            .starts_with("5.4")
    );
    assert_eq!(
        ping["gpu"],
        json!({"enabled": false, "worker_pid": null, "backend": "NONE", "cycles_device": "CPU", "reason": "started without --gpu"}),
        "a GPU-free session says so and stays uninitialised"
    );

    // --- config.get / set ------------------------------------------------
    let config = ok(keeper.call("config.get", json!({})), "config.get");
    assert_eq!(config["path"], config_path.to_string_lossy().as_ref());
    assert_eq!(config["config"]["gpu_slots"], 2);
    // The configured mode; whether this daemon has the GPU is session.ping gpu.enabled.
    assert_eq!(config["config"]["gpu"], "auto");
    assert_eq!(config["config"]["idle_shutdown_secs"], 600);
    assert_eq!(config["exists"], false);

    let set = ok(
        keeper.call("config.set", json!({ "gpu_slots": 3, "persist": true })),
        "config.set gpu_slots",
    );
    assert_eq!(set["config"]["gpu_slots"], 3);
    assert_eq!(set["persisted"], true);
    assert_eq!(set["path"], config_path.to_string_lossy().as_ref());
    let on_disk: Value =
        serde_json::from_str(&fs::read_to_string(config_path).expect("config written"))
            .expect("config JSON");
    assert_eq!(on_disk["gpu_slots"], 3);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(config_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "config file must be 0600");
    }

    let before = fs::read(config_path).expect("config written");
    let flat = ok(
        keeper.call(
            "config.set",
            json!({ "default_engine": "BLENDER_WORKBENCH" }),
        ),
        "config.set flat",
    );
    assert_eq!(flat["config"]["default_engine"], "BLENDER_WORKBENCH");
    assert_eq!(
        flat["persisted"], false,
        "config.set is session-scoped by default"
    );
    assert_eq!(
        fs::read(config_path).unwrap(),
        before,
        "config.set without persist: true must leave the file byte-identical"
    );

    let invalid = keeper.call("config.set", json!({ "gpu_slots": 999 }));
    assert_eq!(err_code(invalid), ErrorCode::ValidationError);
    let unknown_key = keeper.call("config.set", json!({ "nope": 1 }));
    assert_eq!(err_code(unknown_key), ErrorCode::ValidationError);
    // Config keys are parameters of their own: no nested map, no key/value pair.
    for removed in [
        json!({ "values": { "gpu_slots": 1 } }),
        json!({ "key": "gpu_slots", "value": 1 }),
    ] {
        let refused = keeper.call("config.set", removed);
        assert_eq!(err_code(refused), ErrorCode::ValidationError);
    }

    // Every documented config.set example must work through the real daemon front
    // door, and 'updated' lists the keys it set.
    let specs = ba_spec::SpecRegistry::load_all();
    let spec = specs.get("config.set").expect("config.set spec");
    for (index, example) in spec.examples.iter().enumerate() {
        let what = format!("config.set documented example {index}: {}", example.params);
        let result = ok(keeper.call("config.set", example.params.clone()), &what);
        let updated = result["updated"]
            .as_array()
            .unwrap_or_else(|| panic!("{what}: 'updated' must be an array: {result}"));
        let mut expected: Vec<&str> = example
            .params
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "persist" | "apply_engine"))
            .collect();
        let mut got: Vec<&str> = updated.iter().filter_map(Value::as_str).collect();
        expected.sort_unstable();
        got.sort_unstable();
        assert_eq!(got, expected, "{what}: 'updated' must list the keys set");
    }

    // --- jobs: empty queue ------------------------------------------------
    let empty = ok(keeper.call("job.list", json!({})), "job.list");
    assert_eq!(empty["count"], 0);
    assert_eq!(empty["backend"], "ba-daemon");
    let missing = keeper.call("job.status", json!({ "job_id": "job-999999" }));
    assert_eq!(err_code(missing), ErrorCode::NotFound);

    // --- async job with live per-step progress ---------------------------
    let submitted = ok(
        keeper.call(
            "daemon.selftest",
            json!({
                "steps": 6,
                "step_ms": 40,
                "background": true,
                "job_name": "progress-smoke"
            }),
        ),
        "submit selftest",
    );
    assert_eq!(submitted["accepted"], true);
    assert_eq!(submitted["background"], true);
    assert_eq!(submitted["state"], "queued");
    let progress_job = job_id_from(&submitted);
    let accept_hint = submitted["hint"].as_str().unwrap_or("");
    assert!(
        accept_hint.starts_with(&format!("Call job.wait {{\"job_id\": \"{progress_job}\"}}")),
        "the accept hint names job.wait for this job first: {accept_hint}"
    );
    assert!(
        accept_hint.contains("later scene commands wait")
            && accept_hint.contains("another session"),
        "the accept hint says the job occupies the session: {accept_hint}"
    );
    // The CLI's form of the switch is a separate line (ba-mcp names ba_session_use instead).
    assert_eq!(submitted["session"], "rs15-test");
    assert_eq!(
        submitted["cli"],
        format!(
            "ba --session <other> <command> works in another session meanwhile; ba --session \
             rs15-test job.wait --job_id {progress_job} waits for this job."
        )
    );

    let progress_started = Instant::now();
    let mut watcher = Client::connect_retry(socket, Some(TOKEN));
    let (events, finished) = watcher.call_stream(
        "job.wait",
        json!({
            "job_id": progress_job,
            "stream_progress": true,
            "timeout_ms": 10_000
        }),
    );
    let finished = ok(finished, "job.wait stream");
    assert_eq!(finished["state"], "succeeded");
    assert_eq!(finished["progress"], 1.0);
    assert_eq!(finished["result"]["steps"], 6);
    assert_eq!(finished["name"], "progress-smoke");
    assert_eq!(finished["timed_out"], false);

    assert!(
        events.len() >= 5,
        "expected live progress, got {:?}",
        events
    );
    assert!(events.iter().all(|event| event.job_id == progress_job));
    assert!(
        events.iter().any(|event| event.stage == "queued"),
        "queued event missing"
    );
    assert!(events.iter().any(|event| event.stage == "running"));
    let step_events: Vec<&ProgressEvent> = events.iter().filter(|e| e.stage == "step").collect();
    assert!(step_events.len() >= 3, "per-step events: {:?}", events);
    assert_eq!(step_events[0].total_frames, 6);
    assert_eq!(step_events.last().unwrap().frames_done, 6);
    assert!(
        step_events
            .windows(2)
            .all(|pair| pair[0].frames_done <= pair[1].frames_done),
        "progress must be monotonic: {:?}",
        step_events
    );
    assert!((step_events.last().unwrap().progress - 1.0).abs() < 1e-3);
    assert!(events.iter().any(|event| event.stage == "succeeded"));
    eprintln!(
        "RS15 async job: {} steps in {:.1} ms, {} live events",
        finished["result"]["steps"],
        progress_started.elapsed().as_secs_f64() * 1000.0,
        events.len()
    );

    // --- submission order + queue positions ------------------------------
    let blocker = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 100, "step_ms": 20, "background": true }),
        ),
        "submit blocker",
    ));
    wait_until_running(&mut keeper, &blocker);

    let low = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 8, "step_ms": 10, "background": true }),
        ),
        "submit low",
    ));
    let high = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 8, "step_ms": 10, "background": true }),
        ),
        "submit high",
    ));
    let queued = ok(
        keeper.call("job.list", json!({ "state": "queued" })),
        "job.list queued",
    );
    let queued_jobs = queued["jobs"].as_array().expect("jobs array");
    assert_eq!(queued_jobs.len(), 2, "blocker is running: {:?}", queued);
    let high_view = queued_jobs
        .iter()
        .find(|job| job["job_id"] == high.as_str())
        .expect("high queued");
    let low_view = queued_jobs
        .iter()
        .find(|job| job["job_id"] == low.as_str())
        .expect("low queued");
    // The queue runs in submission order.
    assert_eq!(low_view["queue_position"], 0, "first submitted runs first");
    assert_eq!(high_view["queue_position"], 1);

    // Cancel a job while it is still queued: it must never start.
    let doomed = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 50, "step_ms": 10, "background": true }),
        ),
        "submit doomed",
    ));
    let cancelled = ok(
        keeper.call("job.cancel", json!({ "job_id": doomed })),
        "job.cancel queued",
    );
    assert_eq!(cancelled["job_id"], doomed);
    assert_eq!(cancelled["cancelled"], true);
    assert_eq!(cancelled["state"], "cancelled");
    let doomed_view = ok(
        keeper.call("job.status", json!({ "job_id": doomed })),
        "job.status doomed",
    );
    assert!(doomed_view["started_at"].is_null());
    assert_eq!(doomed_view["error"]["code"], "JOB_CANCELLED");

    // Multi-client while one client waits: status/list answer from any thread.
    let (_, blocker_done) = watcher.call_stream(
        "job.wait",
        json!({ "job_id": blocker, "stream_progress": true, "timeout_ms": 15 }),
    );
    assert!(blocker_done.ok, "short wait must not error");
    assert_eq!(blocker_done.result.as_ref().unwrap()["timed_out"], true);
    let status_when_busy = ok(
        keeper.call("job.status", json!({ "job_id": blocker })),
        "job.status while blocking",
    );
    assert_eq!(status_when_busy["state"], "running");
    let list_when_busy = ok(
        keeper.call("job.list", json!({})),
        "job.list while blocking",
    );
    assert!(list_when_busy["running"].as_u64().unwrap() >= 1);

    // Cancel the running blocker; it must stop quickly and be marked cancelled.
    let cancelled_blocker = ok(
        keeper.call("job.cancel", json!({ "job_id": blocker })),
        "job.cancel running",
    );
    assert_eq!(cancelled_blocker["cancelled"], true);
    assert_eq!(cancelled_blocker["state"], "running");
    let blocker_final = ok(
        keeper.call(
            "job.wait",
            json!({ "job_id": blocker, "timeout_ms": 10_000 }),
        ),
        "job.wait cancelled blocker",
    );
    assert_eq!(blocker_final["state"], "cancelled");
    assert!(blocker_final["progress"].as_f64().unwrap() < 1.0);

    // The first submitted job ran first.
    let high_final = ok(
        keeper.call("job.wait", json!({ "job_id": high, "timeout_ms": 10_000 })),
        "job.wait high",
    );
    let low_final = ok(
        keeper.call("job.wait", json!({ "job_id": low, "timeout_ms": 10_000 })),
        "job.wait low",
    );
    assert_eq!(high_final["state"], "succeeded");
    assert_eq!(low_final["state"], "succeeded");
    assert!(
        low_final["started_at"].as_f64().unwrap() <= high_final["started_at"].as_f64().unwrap(),
        "low ({}) must start before high ({})",
        low_final["started_at"],
        high_final["started_at"]
    );

    // --- cancel a running job --------------------------------------------
    let long = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 200, "step_ms": 10, "background": true }),
        ),
        "submit long",
    ));
    wait_until_running(&mut keeper, &long);
    let cancel_long = ok(
        keeper.call("job.cancel", json!({ "job_id": long })),
        "job.cancel long",
    );
    assert_eq!(cancel_long["cancelled"], true);
    assert_eq!(cancel_long["state"], "running");
    let long_final = ok(
        keeper.call("job.wait", json!({ "job_id": long, "timeout_ms": 10_000 })),
        "job.wait long",
    );
    assert_eq!(long_final["state"], "cancelled");
    assert_eq!(long_final["error"]["code"], "JOB_CANCELLED");
    assert!(long_final["frames_done"].as_i64().unwrap() < 200);

    // --- wait timeout leaves the job running ------------------------------
    let sleeper = job_id_from(&ok(
        keeper.call(
            "daemon.selftest",
            json!({ "steps": 100, "step_ms": 20, "background": true }),
        ),
        "submit sleeper",
    ));
    wait_until_running(&mut keeper, &sleeper);
    let timed = ok(
        keeper.call("job.wait", json!({ "job_id": sleeper, "timeout_ms": 120 })),
        "job.wait timeout",
    );
    assert_eq!(timed["state"], "running");
    assert_eq!(timed["timed_out"], true);
    assert!(
        timed["hint"]
            .as_str()
            .unwrap_or("")
            .starts_with("Job still running; call job.wait again")
    );
    ok(
        keeper.call("job.cancel", json!({ "job_id": sleeper })),
        "cancel sleeper",
    );
    let sleeper_final = ok(
        keeper.call(
            "job.wait",
            json!({ "job_id": sleeper, "timeout_ms": 10_000 }),
        ),
        "wait sleeper",
    );
    assert_eq!(sleeper_final["state"], "cancelled");

    // --- list filters and limits -----------------------------------------
    let succeeded = ok(
        keeper.call("job.list", json!({ "state": "succeeded" })),
        "job.list succeeded",
    );
    assert!(succeeded["count"].as_u64().unwrap() >= 2);
    assert!(
        succeeded["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job["state"] == "succeeded")
    );
    let limited = ok(
        keeper.call("job.list", json!({ "limit": 1 })),
        "job.list limit",
    );
    assert_eq!(limited["count"], 1);
    assert!(limited["matched"].as_u64().unwrap() > 1);
    let by_cmd = ok(
        keeper.call("job.list", json!({ "cmd": "daemon.selftest" })),
        "job.list cmd",
    );
    assert_eq!(by_cmd["count"], by_cmd["matched"]);
    assert!(by_cmd["count"].as_u64().unwrap() >= 4);

    let by_state = ok(
        keeper.call(
            "job.list",
            json!({ "state": ["succeeded", "cancelled"], "limit": 1000 }),
        ),
        "job.list state array",
    );
    assert!(by_state["count"].as_u64().unwrap() >= 3);
    assert!(
        by_state["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|job| { matches!(job["state"].as_str(), Some("succeeded" | "cancelled")) }),
        "state array must be honoured: {}",
        by_state
    );
    let none = ok(
        keeper.call("job.list", json!({ "state": ["queued", "failed"] })),
        "job.list unmatched state",
    );
    assert_eq!(
        none["count"], 0,
        "a state filter matching nothing must return an empty list: {}",
        none
    );
    assert_eq!(none["matched"], 0);

    // A synchronous scene command still works alongside the job machinery.
    let reset = ok(
        keeper.call(
            "session.reset",
            json!({ "width": 160, "height": 90, "samples": 2 }),
        ),
        "session.reset",
    );
    assert_eq!(reset["object_count"], 0);
    let info = ok(keeper.call("session.info", json!({})), "session.info");
    // session.info reports the count before its own increment: reset (pings are
    // control plane and answered off the actor, so they are not counted).
    assert!(info["command_count"].as_u64().unwrap() >= 1);
    assert!(
        info["registered_commands"].as_u64().unwrap() >= 10,
        "session handlers + config/job handlers must be registered"
    );
    // The daemon reports its version and the commit it was built from, and the loaded lib's patch
    // record.
    let build = &info["build"];
    assert_eq!(build["version"], env!("BA_BUILD_VERSION"), "{build}");
    let commit = build["commit"].as_str().unwrap();
    assert!(
        commit.trim_end_matches("-dirty").len() >= 7
            && commit
                .trim_end_matches("-dirty")
                .chars()
                .all(|c| c.is_ascii_hexdigit()),
        "build.commit is a git short hash: {build}"
    );
    assert!(build["lib"].as_str().unwrap().contains("baku"), "{build}");
    assert!(
        build["lib_patch"].is_null() || build["lib_patch"].as_str().unwrap().len() == 12,
        "{build}"
    );

    // --- idle shutdown ----------------------------------------------------
    // Every client (including the keeper) closes; the daemon must exit and
    // release Blender/VRAM after idle_shutdown (2 s) with no jobs left.
    let final_list = ok(
        keeper.call("job.list", json!({ "state": "running" })),
        "job.list running",
    );
    assert_eq!(final_list["count"], 0, "no job may still be running");
    drop(watcher);
    drop(keeper);

    let idle_started = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !socket.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "RS15 idle shutdown after {:.2} s (configured 2 s)",
        idle_started.elapsed().as_secs_f64()
    );
    assert!(
        !socket.exists(),
        "idle daemon must remove its socket after shutting down"
    );
    assert!(
        Client::connect(socket, Some(TOKEN)).is_err(),
        "no daemon may still be listening after idle shutdown"
    );
}

#[test]
fn rs15_daemon_end_to_end_without_gpu() {
    let root = temp_root();
    let socket = root.join("ba-rs15.sock");
    let config_path = root.join("config.json");

    let client_socket = socket.clone();
    let client_config = config_path.clone();
    let clients = thread::spawn(move || client_scenario(&client_socket, &client_config));

    // Blender init (init_gpu = false) happens on this thread, exactly once.
    let served = ba_daemon::serve_session_with(ServerOptions {
        socket_path: socket.clone(),

        runtime_root: socket.parent().unwrap().to_path_buf(),
        session_id: "rs15-test".to_string(),
        token: Some(TOKEN.to_string()),
        gpu: false,
        idle_shutdown: Some(Duration::from_secs(2)),
        config_path: Some(config_path),
        max_jobs_retained: 64,
        log_level: Some("error".to_string()),
    });

    let client_result = clients.join();
    assert!(
        served.is_ok(),
        "daemon returned an error: {:?}",
        served.err()
    );
    client_result.expect("client scenario failed");
    assert!(!socket.exists(), "socket file must not survive shutdown");

    let _ = fs::remove_dir_all(&root);
}
