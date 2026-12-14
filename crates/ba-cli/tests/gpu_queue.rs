//! Both slots are held with the real supervisor API. A solver must queue
//! before touching wgpu, so this test never needs a graphics adapter.
#![cfg(unix)]

use ba_supervisor::gpu_slot;
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn solver_and_external_command_share_the_render_queue() {
    let root = ba_test_support::test_root().join(format!("ba-gpu-cli-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let prefix = root.join("slot");
    let command = |session: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ba"));
        cmd.args(["--session", session])
            .env("BAKU_CONFIG", root.join("config.json"))
            .env("BAKU_GPU_SLOT_PREFIX", &prefix)
            .env("BAKU_GPU_SLOTS", "2")
            .env("BAKU_GPU_MIN_FREE_MIB", "0")
            .env_remove("BA_GPU_SLOT_HELD")
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        cmd
    };
    let queued = |session: &str, args: &[&str]| {
        let mut child = command(session).args(args).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let wait: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
        assert_eq!(wait["stage"], "gpu_wait");
        child
    };
    let first = gpu_slot::try_acquire_as(&prefix, 2, Some("render-a"), None)
        .unwrap()
        .unwrap();
    let second = gpu_slot::try_acquire_as(&prefix, 2, Some("render-b"), None)
        .unwrap()
        .unwrap();
    let mut solver = queued("solver", &["fluid", "solve", "--frames", "1"]);
    let external = queued(
        "inference",
        &[
            "gpu",
            "run",
            "--",
            "sh",
            "-c",
            r#"test -f "$BA_GPU_SLOT_HELD" && echo "$1" && exit 23"#,
            "sh",
            "--session",
        ],
    );
    let status = command("watch").args(["gpu", "status"]).output().unwrap();
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["slots"][0]["holder"]["session"], "render-a");
    assert_eq!(report["slots"][1]["holder"]["session"], "render-b");
    assert_eq!(report["queue"][0]["session"], "solver");
    assert_eq!(report["queue"][1]["session"], "inference");
    solver.kill().unwrap();
    solver.wait().unwrap();
    drop(first);
    let done = external.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(23));
    assert_eq!(done.stdout, b"--session\n");
    assert!(gpu_slot::queue_holders(&prefix).unwrap().is_empty());
    drop(second);
    assert!(
        gpu_slot::slot_states(&prefix, 2)
            .iter()
            .all(|slot| !slot.taken)
    );
    std::fs::remove_dir_all(root).unwrap();
}
