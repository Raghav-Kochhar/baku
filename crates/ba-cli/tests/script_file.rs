//! ba script FILE against a live GPU-free daemon: the entry file's relative imports resolve
//! next to it, --module_paths takes a path list (relative paths made absolute), and errors
//! name the file.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn ba(dir: &Path, runtime: &Path, session: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ba"))
        .args(args)
        .current_dir(dir)
        .env("BAKU_SESSION", session)
        .env("HOME", runtime)
        .env("USERPROFILE", runtime)
        .env("BAKU_CONFIG", runtime.join("config.json"))
        .env("BAKU_GPU", "0")
        .env("BAKU_RUNTIME_DIR", runtime)
        .env_remove("BAKU_SCRIPT_MODULE_PATHS")
        .output()
        .unwrap()
}

#[test]
fn script_file_imports_next_to_it_takes_module_paths_and_names_itself_in_errors() {
    let base = ba_test_support::test_root().join(format!("ba-script-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (prod, kit, runtime) = (base.join("prod"), base.join("kit"), base.join("rt"));
    for dir in [&prod.join("lib"), &kit, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(prod.join("lib/shots.js"), "export const shots = () => 3;\n").unwrap();
    std::fs::write(kit.join("rig.js"), "export default 'rig';\n").unwrap();
    std::fs::write(
        prod.join("main.js"),
        "import { shots } from './lib/shots.js';\nimport rig from 'rig.js';\nreturn [shots(), rig];\n",
    )
    .unwrap();
    std::fs::write(prod.join("bad.js"), "const a = 1;\nnull.boom;\n").unwrap();
    let session = format!("script-file-{}", std::process::id());

    // Relative FILE, relative --module_paths (a path list): both resolved in the CLI's directory.
    let separator = if cfg!(windows) { ';' } else { ':' };
    let with_a_missing_dir =
        format!("kit{separator}does-not-matter-if-empty-entries{separator}{separator}");
    let out = ba(
        &base,
        &runtime,
        &session,
        &[
            "script",
            "prod/main.js",
            "--module_paths",
            &with_a_missing_dir,
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The second path does not exist: the daemon names it.
    assert!(!out.status.success(), "{stdout}\n{stderr}");
    assert!(
        format!("{stdout}{stderr}").contains("does-not-matter-if-empty-entries"),
        "{stdout}\n{stderr}"
    );
    let out = ba(
        &base,
        &runtime,
        &session,
        &["script", "prod/main.js", "--module_paths", "kit"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let value: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    let result = value
        .get("result")
        .and_then(|r| r.get("result"))
        .or(value.get("result"));
    assert_eq!(result, Some(&serde_json::json!([3, "rig"])), "{stdout}");

    // An absolute entry can import siblings without widening --root.
    let outputs = base.join("outputs");
    std::fs::create_dir(&outputs).unwrap();
    let entry = prod.join("render.js");
    let target = prod.join("escape.txt");
    let path = serde_json::to_string(&target).unwrap();
    std::fs::write(
        &entry,
        format!(
            r#"
        import {{ shots }} from './lib/shots.js';
        fs.write("count", String(shots()));
        let denied = false;
        try {{ fs.write({path}, "bad"); }} catch (e) {{ denied = true; }}
        if (!denied || fs.read("count") !== "3") throw new Error("wrong fs roots");
    "#
        ),
    )
    .unwrap();
    let run = ba(
        &base,
        &runtime,
        &session,
        &[
            "script",
            entry.to_str().unwrap(),
            "--root",
            outputs.to_str().unwrap(),
        ],
    );
    assert!(run.status.success(), "{run:?}");
    assert_eq!(std::fs::read_to_string(outputs.join("count")).unwrap(), "3");
    assert!(!target.exists());

    // An error names the file and line.
    let out = ba(&base, &runtime, &session, &["script", "prod/bad.js"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    let bad = std::fs::canonicalize(prod.join("bad.js")).unwrap();
    let error: Value = serde_json::from_str(&text).expect("JSON error");
    let details = &error["error"]["details"];
    assert_eq!(details["file"], serde_json::json!(bad), "{text}");
    assert_eq!(details["line"], 2, "{text}");
    // The message names the site as <file>:<line>: too (a Windows path's drive colon makes the
    // structured fields the portable check).
    #[cfg(unix)]
    assert!(text.contains(&format!("{}:2:", bad.display())), "{text}");

    let _ = ba(
        &base,
        &runtime,
        &session,
        &["daemon", "stop", "--session", &session],
    );
    let _ = std::fs::remove_dir_all(&base);
}
