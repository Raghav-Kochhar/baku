//! session.info reports the hash of the patch the loaded library was built from: the library itself
//! carries it (tools/build-blender.sh builds the patch's sha256 into it), so the tests' lib, built from
//! this tree's patches/blender-5.4-ba-lib.patch, reports that file's hash.

use std::process::Command;

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::json;

#[cfg(windows)]
fn sha256(path: &std::path::Path) -> String {
    let out = Command::new("powershell.exe")
        .env("PATCH_FILE", path)
        .args([
            "-NoProfile",
            "-Command",
            "(Get-FileHash -LiteralPath $env:PATCH_FILE -Algorithm SHA256).Hash",
        ])
        .output()
        .expect("Get-FileHash");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .to_ascii_lowercase()
}

#[cfg(unix)]
fn sha256(path: &std::path::Path) -> String {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(path)
                .output()
        })
        .expect("sha256sum or shasum");
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .expect("a hash")
        .to_string()
}

#[test]
fn session_info_reports_the_libs_patch() {
    let patch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../patches/blender-5.4-ba-lib.patch");
    let want = sha256(&patch);

    let eng = BlenderEngine::init_default(false).expect("ba_init failed");
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("teartest-lib-patch");
    let mut cfg = BaConfig {
        gpu: ba_protocol::GpuMode::Off,
        cycles_device: "CPU".into(),
        ..BaConfig::default()
    };
    let info = handlers
        .dispatch(
            "session.info",
            &json!({}),
            &eng,
            &mut state,
            &mut cfg,
            &specs,
        )
        .expect("session.info");
    assert_eq!(
        info["build"]["lib_patch"],
        json!(want[..12]),
        "the loaded lib ({}) reports the patch it was built from: {}",
        info["build"]["lib"],
        info["build"]
    );
}
