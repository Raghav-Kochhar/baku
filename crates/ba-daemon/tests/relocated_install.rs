//! An install is relocatable: a prefix laid out as
//!
//! - Unix: <prefix>/bin/ba-daemon and <prefix>/lib (libbaku with Blender's lib/ and its data dir);
//!   the daemon finds libbaku through its RUNPATH $ORIGIN/../lib.
//! - Windows: <prefix>/bin/ba-daemon.exe with baku.dll and every runtime DLL beside it (the
//!   loader searches the executable's own folder), and <prefix>/lib/5.3 (Blender's data dir).
//!
//! Copied anywhere, it runs with no environment pointing at it: the daemon loads the prefix's
//! library, takes Blender's data from beside it (AgX needs the data dir's colour management
//! config) and renders a frame. GPU-free.
//!
//! The tree is built from the library this test loaded, with symlinks dereferenced (a lane's lib
//! dir links into the installed one) and files hard-linked, in the target dir's temp folder.

use ba_supervisor::SessionClient;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Copy `from` to `to` as plain directories and hard-linked files, following symlinks. A link
/// back to a directory it is in (a loop, not part of the tree) is left out.
fn link_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    let here = std::fs::canonicalize(from).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let Ok(real) = std::fs::canonicalize(&src) else {
            continue;
        };
        if here.starts_with(&real) {
            continue;
        }
        if real.is_dir() {
            link_tree(&src, &dst);
        } else {
            std::fs::hard_link(&real, &dst)
                .or_else(|_| std::fs::copy(&real, &dst).map(|_| ()))
                .unwrap_or_else(|e| panic!("{} -> {}: {e}", real.display(), dst.display()));
        }
    }
}

/// The daemon's file name in the prefix's bin: ba-daemon on Unix, ba-daemon.exe on Windows.
fn daemon_exe_name() -> &'static str {
    if cfg!(windows) {
        "ba-daemon.exe"
    } else {
        "ba-daemon"
    }
}

#[test]
fn a_prefix_copied_anywhere_runs_without_environment() {
    let root =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reloc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let prefix = root.join("prefix");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_ba-daemon"),
        prefix.join("bin").join(daemon_exe_name()),
    )
    .unwrap();
    // This test launches a separate executable. MSVC can discard all unused imports
    // of baku.dll from the test itself, so take the development tree used by Cargo.
    #[cfg(windows)]
    let lib = std::env::var_os("BAKU_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap().join("opt/baku/lib"));
    #[cfg(unix)]
    let lib = blender_sys::loaded_lib_path().parent().unwrap().to_owned();
    #[cfg(unix)]
    link_tree(&lib, &prefix.join("lib"));
    #[cfg(windows)]
    {
        // bin/: baku.dll and every runtime DLL from the lib's root, as the release package lays
        // it out; lib/: Blender's data dir (5.3) only, where the shim looks beside bin.
        for entry in std::fs::read_dir(&lib).unwrap().flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            {
                std::fs::copy(&path, prefix.join("bin").join(entry.file_name())).unwrap();
            }
        }
        for folder in ["usd", "materialx"] {
            link_tree(&lib.join(folder), &prefix.join("bin").join(folder));
        }
        link_tree(&lib.join("5.4"), &prefix.join("lib").join("5.4"));
    }
    let prefix = std::fs::canonicalize(&prefix).unwrap();

    let home = root.join("home");
    let runtime = root.join("rt");
    std::fs::create_dir_all(&home).unwrap();
    // Short: socket paths must fit in 107 bytes (Linux and Windows) or 103 (macOS).
    let socket = std::env::temp_dir().join(format!("ba-reloc-{}.sock", std::process::id()));
    let log = std::fs::File::create(root.join("daemon.log")).unwrap();
    let mut command = Command::new(prefix.join("bin").join(daemon_exe_name()));
    // Unix: nothing in the environment points at the prefix. Windows cannot clear it (the loader
    // needs SystemRoot), so only the Baku overrides are removed there.
    #[cfg(unix)]
    command
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin");
    #[cfg(windows)]
    command
        .env(
            "PATH",
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32"),
        )
        .env_remove("BAKU_LIB_DIR")
        .env_remove("BAKU_GPU")
        .env("HOME", &home)
        .env("USERPROFILE", &home);
    let mut daemon = command
        .env("BAKU_RUNTIME_DIR", &runtime)
        .env("BAKU_TOKEN", "t")
        .args([
            "--session",
            "reloc",
            "--no-gpu",
            "--idle-shutdown",
            "0",
            "--socket",
        ])
        .arg(&socket)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("start the relocated ba-daemon");
    let client = SessionClient::new(socket.clone(), "t");
    let started = Instant::now();
    while client.ping().is_err() {
        if let Ok(Some(status)) = daemon.try_wait() {
            panic!(
                "the relocated ba-daemon exited ({status}): {}",
                std::fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the relocated ba-daemon never answered"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let info = client.call("session.info", json!({})).unwrap();
    let loaded = Path::new(info["build"]["lib"].as_str().unwrap_or_default()).to_path_buf();
    let loaded = std::fs::canonicalize(&loaded).unwrap_or(loaded);
    #[cfg(unix)]
    let expected = prefix.join("lib").join(blender_sys::lib_file_name());
    #[cfg(windows)]
    let expected = prefix.join("bin").join(blender_sys::lib_file_name());
    let expected = std::fs::canonicalize(&expected).unwrap_or(expected);
    assert_eq!(loaded, expected, "{info}");
    client
        .call(
            "script.run",
            json!({"code": "const sc = C.scene;
sc.render.engine = 'CYCLES';
sc.cycles.device = 'CPU';
sc.cycles.samples = 1;
sc.render.resolution_x = 32;
sc.render.resolution_y = 18;
sc.view_settings.view_transform = 'AgX';
return sc.view_settings.view_transform;"}),
        )
        .unwrap();
    let png = root.join("frame.png");
    let frame = client.call("render.frame", json!({"path": png})).unwrap();
    assert!(png.is_file(), "{frame}");
    client.call("session.shutdown", json!({})).unwrap();
    assert!(daemon.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&root);
}
