//! session.info reports the hash of the patch the loaded library was built from: the library itself
//! carries it (tools/build-blender.sh builds the patch's sha256 into it), so the tests' lib, built from
//! this tree's shim and (on macOS) Metal patches, reports their combined hash.

use sha2::{Digest, Sha256};

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::json;

#[test]
fn session_info_reports_the_libs_patch() {
    let patches = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../patches");
    let mut hash = Sha256::new();
    hash.update(std::fs::read(patches.join("blender-5.4-ba-lib.patch")).unwrap());
    if cfg!(target_os = "macos") && std::env::var("BAKU_METAL_M5").as_deref() != Ok("0") {
        hash.update(std::fs::read(patches.join("blender-5.4-metal-m5.patch")).unwrap());
    }
    let want = format!("{:x}", hash.finalize());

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
