//! A GPU session compiles the Cycles kernels GPU renders load in the background once
//! session.ping init_gpu has started its isolated renderer, into Cycles' own cache, so the first
//! GPU render after a cold start doesn't pay the compile: commands answer while it runs, and once
//! `gpu.cycles_kernels` says ready the first render compiles no generic kernel. The CPU authoring
//! editor only reports the policy before that call. Cycles writes a kernel's archive
//! (`kernels/<device>/<kernel>/PSO_GENERIC/<md5>.bin`) before it counts as loaded, so the
//! archives on disk say what was compiled. The cache starts empty.
//!
//! Machine-generic: only Metal compiles kernels on first use; on another device the session
//! reports no `cycles_kernels`, which is what this checks instead.
//!
//! Run with: cargo test -p ba-daemon --test cycles_warm_kernels -- --ignored

use ba_protocol::{Request, Response, read_frame, write_frame};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

mod common;

fn connect(socket: &Path) -> ba_protocol::transport::Stream {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match ba_protocol::transport::connect(socket) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(300)))
                    .unwrap();
                return stream;
            }
            Err(error) => {
                assert!(Instant::now() < deadline, "daemon never listened: {error}");
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn ok(stream: &mut ba_protocol::transport::Stream, cmd: &str, params: Value) -> Value {
    let request = Request {
        id: Some(cmd.to_string()),
        cmd: cmd.to_string(),
        params: params.clone(),
        token: None,
        protocol: ba_protocol::PROTOCOL_VERSION,
        extensions: None,
    };
    write_frame(stream, &request).expect("write request");
    let response = Response::read(stream, &mut |_| {})
        .expect("read response")
        .expect("daemon closed the connection");
    assert!(response.ok, "{cmd} {params}: {:?}", response.error);
    response.result.unwrap_or(Value::Null)
}

/// The generic kernel archives in Cycles' cache under `cache` (XDG_CACHE_HOME).
fn generic_kernels(cache: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let Ok(devices) = fs::read_dir(cache.join("cycles").join("kernels")) else {
        return found;
    };
    for device in devices.flatten() {
        for kernel in fs::read_dir(device.path()).into_iter().flatten().flatten() {
            let generic = kernel.path().join("PSO_GENERIC");
            for archive in fs::read_dir(generic).into_iter().flatten().flatten() {
                found.insert(archive.path());
            }
        }
    }
    found
}

/// Stops the daemon when the client is done or has failed: session.ping doesn't count as
/// activity, so no idle limit both outlasts a slow warm-up and ends a failed test soon.
struct ShutdownOnDrop<'a>(&'a Path);

impl Drop for ShutdownOnDrop<'_> {
    fn drop(&mut self) {
        if let Ok(mut stream) = ba_protocol::transport::connect(self.0) {
            let request = Request {
                id: Some("shutdown".to_string()),
                cmd: "session.shutdown".to_string(),
                params: json!({}),
                token: None,
                protocol: ba_protocol::PROTOCOL_VERSION,
                extensions: None,
            };
            if write_frame(&mut stream, &request).is_ok() {
                let _ = read_frame::<_, Value>(&mut stream);
            }
        }
    }
}

fn client_scenario(socket: &Path, cache: &Path) {
    let _shutdown = ShutdownOnDrop(socket);
    let mut stream = connect(socket);
    let gpu = ok(&mut stream, "session.ping", json!({}))["gpu"].clone();
    assert_eq!(gpu["enabled"], true, "{gpu}");
    assert_eq!(gpu["backend"], "lazy", "{gpu}");
    assert_eq!(gpu["cycles_device"], "AUTO", "{gpu}");
    assert_eq!(
        ok(&mut stream, "session.info", json!({}))["gpu"]["authoring_enabled"],
        false
    );
    assert!(
        gpu.get("worker_pid").is_some_and(Value::is_null),
        "no renderer yet: {gpu}"
    );

    // The isolated renderer starts now, and the warm-up runs in it, not in the editor.
    let gpu = ok(&mut stream, "session.ping", json!({"init_gpu": true}))["gpu"].clone();
    assert_eq!(gpu["enabled"], true, "{gpu}");
    assert_ne!(gpu["backend"], "lazy", "{gpu}");
    assert!(gpu["worker_pid"].is_u64(), "the renderer's pid: {gpu}");
    if gpu["cycles_device"] != "METAL" {
        assert!(
            gpu.get("cycles_kernels").is_none(),
            "nothing to compile: {gpu}"
        );
        return;
    }
    let state = gpu["cycles_kernels"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        state == "compiling" || state == "ready",
        "a Metal session warms Cycles' kernels from the start: {gpu}"
    );

    // Commands answer while the kernels compile: the warm-up is still compiling once the reply
    // is in (a command that waited for it would find it ready).
    if state == "compiling" {
        ok(&mut stream, "script.run", json!({"code": "return 1;"}));
        let after = ok(&mut stream, "session.ping", json!({}))["gpu"].clone();
        assert_eq!(
            after["cycles_kernels"], "compiling",
            "the command was answered only after the warm-up: {after}"
        );
    }

    // Ready without any render (a cold system shader cache takes minutes).
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        let gpu = ok(&mut stream, "session.ping", json!({}))["gpu"].clone();
        match gpu["cycles_kernels"].as_str() {
            Some("ready") => break,
            Some("compiling") => {}
            _ => panic!("the warm-up did not finish: {gpu}"),
        }
        assert!(Instant::now() < deadline, "kernels still compiling: {gpu}");
        thread::sleep(Duration::from_millis(500));
    }
    let warmed = generic_kernels(cache);
    assert!(
        !warmed.is_empty(),
        "the warm-up wrote nothing to Cycles' cache"
    );

    let frame = ok(
        &mut stream,
        "render.frame",
        json!({"path": cache.join("frame.png"), "engine": "CYCLES", "device": "AUTO",
               "width": 64, "height": 36, "samples": 2}),
    );
    assert_eq!(frame["device"], "METAL", "{frame}");
    assert!(frame.get("device_fallback_reason").is_none());
    let compiled: Vec<_> = generic_kernels(cache)
        .difference(&warmed)
        .cloned()
        .collect();
    assert!(
        compiled.is_empty(),
        "the first render compiled generic kernels the warm-up should have: {compiled:?}"
    );
}

#[test]
#[ignore = "needs the GPU"]
fn the_first_gpu_render_finds_the_kernels_compiled() {
    let root = common::root("warm-kernels");
    let cache = root.join("cache");
    fs::create_dir_all(&cache).unwrap();
    let socket = root.join("ba.sock");
    let config_path = root.join("config.json");
    fs::write(
        &config_path,
        json!({"gpu": true, "gpu_slots": 1, "gpu_min_free_mib": 0,
               "gpu_slot_prefix": root.join("slot"), "cycles_device": "AUTO"})
        .to_string(),
    )
    .unwrap();

    let mut daemon = std::process::Command::new(env!("CARGO_BIN_EXE_ba-daemon"))
        .args(["--gpu", "--session", "device-check", "--socket"])
        .arg(&socket)
        .env("BAKU_RUNTIME_DIR", &root)
        .env("BAKU_CACHE_DIR", &cache)
        .env("BAKU_CONFIG", &config_path)
        .env_remove("BAKU_GPU_SLOT_PREFIX")
        .env_remove("BAKU_TOKEN")
        .spawn()
        .unwrap();
    let result = std::panic::catch_unwind(|| client_scenario(&socket, &cache));
    if let Ok(mut stream) = ba_protocol::transport::connect(&socket) {
        let _ = write_frame(&mut stream, &Request::new("session.shutdown", json!({})));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            let _ = daemon.kill();
            let _ = daemon.wait();
            panic!("editor failed to exit");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = fs::remove_dir_all(root);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
