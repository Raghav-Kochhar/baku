//! M-EXT: model-based state-machine testing of Baku's extension host lifecycle.
//!
//! Drives randomized operation sequences against a real project directory (`baku.extensions.lock`,
//! CAS blob store, atomic index generations, selector resolver, and verifier) and asserts
//! step-by-step agreement with an independent reference model:
//! - Install new extension / Upgrade version / Reinstall identical root / Reject mutable republish
//! - SetGrants (grant/revoke effects) -> generation bump, stale selectors return `INDEX_CHANGED`,
//!   fresh selectors enforce `CAPABILITY_MISSING` when required effect is revoked
//! - Remove installed / unknown extension -> `EXT_NOT_INSTALLED` for missing, stale selectors fenced
//! - Search / DescribeSelector / ResolveSelector / Verify after every transition
//! - Tamper 1 CAS byte -> Verify & Resolve fail closed with `HASH_MISMATCH` -> Restore -> passes

use ba_ext::{
    ExtErrorCode, blake3_hex, build_integrity_table, describe_selector, install_from_map,
    load_lockfile, remove, resolve_selector, search_project, set_grants, verify_project,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tear_pbt::prelude::*;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("ba-tear-mbt-ext-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct ModelExt {
    version: String,
    pkg_root: String,
    grants: BTreeSet<String>,
    op_blob_b3: String,
    selector: String,
}

#[derive(Debug, Default)]
struct Model {
    generation: u64,
    installed: BTreeMap<String, ModelExt>,
    stale_selectors: Vec<String>,
}

#[derive(Debug, Clone)]
enum Step {
    Install { slot: usize, minor: u64, salt: u8 },
    SetGrants { slot: usize, grant_scene: bool },
    Remove { slot: usize },
    Search { slot: usize },
    ResolveCurrent { slot: usize },
    ResolveStale,
    VerifyAndTamper { slot: usize },
}

fn build_pkg_variant(id: &str, version: &str, salt: u8) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    files.insert(
        "esm/main.js".into(),
        format!(
            "export async function run(ctx) {{ return {{ salt: {salt}, phase: ctx.phase }}; }}\n"
        )
        .into_bytes(),
    );
    files.insert(
        "schemas/main.json".into(),
        serde_json::to_vec(&json!({
            "type": "object",
            "properties": {"x": {"type": "integer"}},
            "additionalProperties": false
        }))
        .unwrap(),
    );
    let integrity = build_integrity_table(&files).unwrap();
    files.insert(
        "integrity.json".into(),
        serde_json::to_vec(&integrity).unwrap(),
    );
    let manifest = json!({
        "schema": "baku.extension/1",
        "id": id,
        "version": version,
        "summary": format!("MBT extension {id} v{version}."),
        "keywords": ["mbt", id],
        "tags": ["mbt"],
        "capabilities": [format!("{id}.run")],
        "cards": {
            "op.run": {
                "cap": format!("{id}.run"),
                "usage": format!("Run {id}."),
                "example": {"x": 1}
            }
        },
        "runtime": {"abi": "baku.ps-esm/1", "blender": "5.4"},
        "operations": {
            "op.run": {
                "entry": "esm/main.js#run",
                "schema": "schemas/main.json",
                "effects": ["scene"]
            }
        }
    });
    files.insert(
        "extension.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    files
}

fn step_gen() -> Gen<Step> {
    let tag_gen = r#gen::u8_range(0..=6);
    let slot_gen = r#gen::usize_range(0..=3);
    let minor_gen = r#gen::u64_range(0..=2);
    let salt_gen = r#gen::u8_range(0..=2);
    let bool_gen = r#gen::bool();
    r#gen::tuple((tag_gen, slot_gen, minor_gen, salt_gen, bool_gen)).map(
        |(tag, slot, minor, salt, b)| match tag {
            0 | 1 => Step::Install { slot, minor, salt },
            2 => Step::SetGrants {
                slot,
                grant_scene: b,
            },
            3 => Step::Remove { slot },
            4 => Step::Search { slot },
            5 => Step::ResolveCurrent { slot },
            _ => {
                if b {
                    Step::ResolveStale
                } else {
                    Step::VerifyAndTamper { slot }
                }
            }
        },
    )
}

#[tear_pbt::test]
fn m_ext_lifecycle_state_machine() {
    let ids = ["mbt.a", "mbt.b", "mbt.c", "mbt.d"];
    property(r#gen::vec(step_gen(), 1..=25), |_cx, steps| {
        let tmp = TempDir::new("mbt");
        let proj = tmp.path().join("project");
        fs::create_dir_all(&proj).unwrap();
        let mut model = Model::default();

        for step in steps {
            match step {
                Step::Install { slot, minor, salt } => {
                    let id = ids[slot];
                    let ver = format!("1.{minor}.0");
                    let files = build_pkg_variant(id, &ver, salt);
                    let op_b3 = blake3_hex(&files["esm/main.js"]);
                    let res = install_from_map(&proj, &files, None);

                    // Check if model predicts mutable-republish rejection.
                    let existing_same_ver_diff_content = model
                        .installed
                        .get(id)
                        .is_some_and(|e| e.version == ver && e.op_blob_b3 != op_b3);

                    if existing_same_ver_diff_content {
                        prop_assert_eq!(res.unwrap_err().code, ExtErrorCode::HashMismatch);
                    } else {
                        let receipt = res.unwrap();
                        model.generation += 1;
                        prop_assert_eq!(receipt.generation, model.generation);

                        // All previously issued selectors are now stale!
                        for ext in model.installed.values() {
                            model.stale_selectors.push(ext.selector.clone());
                        }
                        // Refresh selectors for every currently installed extension.
                        let mut grants = BTreeSet::new();
                        grants.insert("scene".to_string());
                        model.installed.insert(
                            id.to_string(),
                            ModelExt {
                                version: ver,
                                pkg_root: receipt.pkg,
                                grants,
                                op_blob_b3: op_b3,
                                selector: String::new(),
                            },
                        );
                        refresh_model_selectors(&proj, &mut model);
                    }
                }
                Step::SetGrants { slot, grant_scene } => {
                    let id = ids[slot];
                    let grants: Vec<String> = if grant_scene {
                        vec!["scene".to_string()]
                    } else {
                        vec!["read".to_string()]
                    };
                    let res = set_grants(&proj, id, &grants);
                    if !model.installed.contains_key(id) {
                        prop_assert_eq!(res.unwrap_err().code, ExtErrorCode::ExtNotInstalled);
                    } else {
                        let gen_after = res.unwrap();
                        model.generation += 1;
                        prop_assert_eq!(gen_after, model.generation);
                        for ext in model.installed.values() {
                            model.stale_selectors.push(ext.selector.clone());
                        }
                        let entry = model.installed.get_mut(id).unwrap();
                        entry.grants = grants.into_iter().collect();
                        refresh_model_selectors(&proj, &mut model);
                    }
                }
                Step::Remove { slot } => {
                    let id = ids[slot];
                    let res = remove(&proj, id);
                    if !model.installed.contains_key(id) {
                        prop_assert_eq!(res.unwrap_err().code, ExtErrorCode::ExtNotInstalled);
                    } else {
                        let receipt = res.unwrap();
                        model.generation += 1;
                        prop_assert_eq!(receipt.generation, model.generation);
                        for ext in model.installed.values() {
                            model.stale_selectors.push(ext.selector.clone());
                        }
                        model.installed.remove(id);
                        refresh_model_selectors(&proj, &mut model);
                    }
                }
                Step::Search { slot } => {
                    let id = ids[slot];
                    let reply = search_project(&proj, &format!("id:{id}"), 3).unwrap();
                    if let Some(expected) = model.installed.get(id) {
                        prop_assert_eq!(reply.items.len(), 1);
                        prop_assert!(reply.unique);
                        prop_assert_eq!(&reply.items[0].version, &expected.version);
                        prop_assert_eq!(&reply.items[0].module, &expected.selector);
                    } else {
                        prop_assert!(reply.items.is_empty());
                        prop_assert!(!reply.unique);
                    }
                }
                Step::ResolveCurrent { slot } => {
                    let id = ids[slot];
                    if let Some(expected) = model.installed.get(id) {
                        let desc = describe_selector(&proj, &expected.selector, true).unwrap();
                        prop_assert_eq!(desc["id"].as_str(), Some(id));
                        let resolved = resolve_selector(&proj, &expected.selector);
                        if expected.grants.contains("scene") {
                            let ok = resolved.unwrap();
                            prop_assert_eq!(ok.pkg.clone(), expected.pkg_root.clone());
                            prop_assert_eq!(ok.generation, model.generation);
                            // Facade cache key must embed current selector + generation so
                            // generation bumps can never serve a stale cached facade!
                            prop_assert!(ok.facade_cache_key().contains(&expected.selector));
                            // Undeclared effect ("render") must always be refused by check_plan!
                            prop_assert_eq!(
                                ok.check_plan(&proj, &json!({"effects": ["render"]}))
                                    .unwrap_err()
                                    .code,
                                ExtErrorCode::CapabilityMissing
                            );
                        } else {
                            prop_assert_eq!(
                                resolved.unwrap_err().code,
                                ExtErrorCode::CapabilityMissing
                            );
                        }
                    }
                }
                Step::ResolveStale => {
                    // Any selector from a prior generation must be rejected with INDEX_CHANGED!
                    let live: BTreeSet<&str> = model
                        .installed
                        .values()
                        .map(|e| e.selector.as_str())
                        .collect();
                    if let Some(stale) = model
                        .stale_selectors
                        .iter()
                        .rev()
                        .find(|s| !live.contains(s.as_str()))
                    {
                        let r = resolve_selector(&proj, stale);
                        prop_assert_eq!(r.unwrap_err().code, ExtErrorCode::IndexChanged);
                        let d = describe_selector(&proj, stale, true);
                        prop_assert_eq!(d.unwrap_err().code, ExtErrorCode::IndexChanged);
                    }
                }
                Step::VerifyAndTamper { slot } => {
                    let id = ids[slot];
                    let v = verify_project(&proj).unwrap();
                    prop_assert!(v.ok);
                    prop_assert_eq!(v.generation, model.generation);
                    prop_assert_eq!(v.extensions_verified, model.installed.len());

                    if let Some(ext) = model.installed.get(id) {
                        let blob = proj
                            .join(".baku/extensions/blobs")
                            .join(&ext.op_blob_b3[..2])
                            .join(&ext.op_blob_b3);
                        let orig = fs::read(&blob).unwrap();
                        let mut bad = orig.clone();
                        bad[0] ^= 0x01;
                        fs::write(&blob, &bad).unwrap();
                        let v_bad = verify_project(&proj);
                        let r_bad = resolve_selector(&proj, &ext.selector);
                        fs::write(&blob, &orig).unwrap();
                        prop_assert_eq!(v_bad.unwrap_err().code, ExtErrorCode::HashMismatch);
                        prop_assert_eq!(r_bad.unwrap_err().code, ExtErrorCode::HashMismatch);
                    }
                }
            }

            // Global lockfile invariant after EVERY step.
            if model.generation > 0 {
                let lock = load_lockfile(&proj).unwrap().unwrap();
                prop_assert_eq!(lock.generation, model.generation);
                prop_assert_eq!(lock.extensions.len(), model.installed.len());
            }
        }
    })
    .check();
}

fn refresh_model_selectors(proj: &Path, model: &mut Model) {
    let keys: Vec<String> = model.installed.keys().cloned().collect();
    for id in keys {
        let reply = search_project(proj, &format!("id:{id}"), 3).unwrap();
        assert_eq!(reply.items.len(), 1);
        model.installed.get_mut(&id).unwrap().selector = reply.items[0].module.clone();
    }
}
