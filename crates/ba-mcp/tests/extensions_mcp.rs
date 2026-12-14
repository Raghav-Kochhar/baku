//! MCP extension discovery contract tests:
//! - +0 tokens per installed extension: initialize, server/discover, and tools/list are
//!   BYTE-IDENTICAL for 0, 1, and 100 installed extensions (both legacy and stateless, with
//!   and without outputSchema).
//! - ba_describe {topic:"extensions"} without query returns static usage only (zero disk scan).
//! - ba_describe {topic:"extensions", query} returns top <=3 bounded cards (<=512B/card, <=2KiB).
//! - blank/wildcard query returns QUERY_REQUIRED.
//! - ba_describe {command: hit.module, full: true} returns deep schema; stale -> INDEX_CHANGED.

use ba_ext::{build_integrity_table, install_from_map, remove};
use ba_mcp::client::{ClientError, RpcClient};
use ba_mcp::tools::DESCRIBE_TOOL;
use ba_mcp::{McpServer, SessionClientOptions};
use ba_spec::SpecRegistry;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("ba-mcp-ext-{tag}-{}-{n}", std::process::id()));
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

#[derive(Default)]
struct NoopDaemon;

impl RpcClient for NoopDaemon {
    fn call(&mut self, cmd: &str, _params: Value) -> Result<Value, ClientError> {
        Err(ClientError::new(
            "INTERNAL_ERROR",
            format!("unexpected daemon call '{cmd}' during local discovery"),
        ))
    }
}

fn make_ext(i: usize) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    files.insert(
        "esm/main.js".into(),
        format!("export async function run(ctx) {{ return {{ idx: {i}, phase: ctx.phase }}; }}\n")
            .into_bytes(),
    );
    files.insert(
        "schemas/main.json".into(),
        serde_json::to_vec(&json!({
            "type": "object",
            "properties": {"label": {"type": "string"}},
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
        "id": format!("acme.ext{i:03}"),
        "version": "1.0.0",
        "summary": format!("Domain pack {i:03} for scene automation."),
        "keywords": ["scene", "automation", format!("pack{i:03}")],
        "tags": ["scene", format!("group{}", i % 5)],
        "capabilities": [format!("pack.op{i:03}")],
        "cards": {
            "pack.run": {
                "cap": format!("pack.op{i:03}"),
                "usage": format!("Run pack {i:03} action."),
                "example": {"label": "demo"}
            }
        },
        "runtime": {"abi": "baku.ps-esm/1", "blender": "5.4"},
        "quickstart": {
            "pack.run": {"intents": [format!("run pack {i:03}"), "scene automation"]}
        },
        "operations": {
            "pack.run": {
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

fn legacy_wire_snapshot(project: &Path, output_schema: bool) -> (String, String) {
    let mut server =
        McpServer::try_new(Box::new(NoopDaemon), SpecRegistry::load_all()).expect("server");
    server.set_output_schema(output_schema);
    server.set_extensions_project(Some(project.to_path_buf()));
    let init = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-11-25"}
        }))
        .unwrap();
    let list = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .unwrap();
    (
        serde_json::to_string(&init).unwrap(),
        serde_json::to_string(&list).unwrap(),
    )
}

fn modern_wire_snapshot(project: &Path, output_schema: bool) -> (String, String) {
    let mut server =
        McpServer::try_new(Box::new(NoopDaemon), SpecRegistry::load_all()).expect("server");
    server.set_output_schema(output_schema);
    server.enable_routing(SessionClientOptions::default());
    server.set_extensions_project(Some(project.to_path_buf()));
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let discover = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover",
            "params": {"_meta": meta}
        }))
        .unwrap();
    let list = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {"_meta": meta}
        }))
        .unwrap();
    (
        serde_json::to_string(&discover).unwrap(),
        serde_json::to_string(&list).unwrap(),
    )
}

#[test]
fn startup_and_tools_list_are_byte_identical_for_0_1_and_100_extensions() {
    let tmp = TempDir::new("byte-identical");
    let proj0 = tmp.path().join("p0");
    let proj1 = tmp.path().join("p1");
    let proj100 = tmp.path().join("p100");
    fs::create_dir_all(&proj0).unwrap();
    fs::create_dir_all(&proj1).unwrap();
    fs::create_dir_all(&proj100).unwrap();

    // 1 extension
    install_from_map(&proj1, &make_ext(0), None).unwrap();
    // 100 extensions
    for i in 0..100 {
        install_from_map(&proj100, &make_ext(i), None).unwrap();
    }

    for output_schema in [true, false] {
        let l0 = legacy_wire_snapshot(&proj0, output_schema);
        let l1 = legacy_wire_snapshot(&proj1, output_schema);
        let l100 = legacy_wire_snapshot(&proj100, output_schema);
        assert_eq!(
            l0.0, l1.0,
            "legacy initialize diverged (0 vs 1, output_schema={output_schema})"
        );
        assert_eq!(
            l0.0, l100.0,
            "legacy initialize diverged (0 vs 100, output_schema={output_schema})"
        );
        assert_eq!(
            l0.1, l1.1,
            "legacy tools/list diverged (0 vs 1, output_schema={output_schema})"
        );
        assert_eq!(
            l0.1, l100.1,
            "legacy tools/list diverged (0 vs 100, output_schema={output_schema})"
        );

        let m0 = modern_wire_snapshot(&proj0, output_schema);
        let m1 = modern_wire_snapshot(&proj1, output_schema);
        let m100 = modern_wire_snapshot(&proj100, output_schema);
        assert_eq!(m0.0, m1.0, "modern server/discover diverged (0 vs 1)");
        assert_eq!(m0.0, m100.0, "modern server/discover diverged (0 vs 100)");
        assert_eq!(m0.1, m1.1, "modern tools/list diverged (0 vs 1)");
        assert_eq!(m0.1, m100.1, "modern tools/list diverged (0 vs 100)");
    }
}

#[test]
fn mcp_ba_describe_extensions_1_turn_search_static_help_and_deep_help() {
    let tmp = TempDir::new("describe");
    let proj = tmp.path().join("proj");
    for i in 0..5 {
        install_from_map(&proj, &make_ext(i), None).unwrap();
    }

    let mut server =
        McpServer::try_new(Box::new(NoopDaemon), SpecRegistry::load_all()).expect("server");
    server.set_extensions_project(Some(proj.clone()));
    server.handle_message(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    }));

    // 1. No query -> static usage text only (zero disk scan).
    let static_resp = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": DESCRIBE_TOOL, "arguments": {"topic": "extensions"}}
        }))
        .unwrap();
    assert_eq!(static_resp["result"]["isError"], false);
    assert_eq!(
        static_resp["result"]["structuredContent"]["topic"],
        "extensions"
    );
    assert!(
        static_resp["result"]["structuredContent"]["guide"]
            .as_str()
            .unwrap()
            .contains("ba.extensions.use")
    );

    // 2. Blank / wildcard -> QUERY_REQUIRED.
    for bad in ["", "   ", "*", "pack*"] {
        let err = server
            .handle_message(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": DESCRIBE_TOOL, "arguments": {"topic": "extensions", "query": bad}}
            }))
            .unwrap();
        assert_eq!(err["result"]["isError"], true, "query {bad:?}");
        assert_eq!(err["result"]["structuredContent"]["code"], "QUERY_REQUIRED");
    }

    // 3. Broad query across 5 matches -> top 3 max, more: true, <=2 KiB reply, <=512B/card.
    let broad = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": DESCRIBE_TOOL, "arguments": {"topic": "extensions", "query": "tag:scene"}}
        }))
        .unwrap();
    assert_eq!(broad["result"]["isError"], false);
    let sc = &broad["result"]["structuredContent"];
    assert_eq!(sc["items"].as_array().unwrap().len(), 3);
    assert_eq!(sc["more"], true);
    assert_eq!(sc["unique"], false);
    assert!(serde_json::to_string(sc).unwrap().len() <= 2048);
    for card in sc["items"].as_array().unwrap() {
        assert!(serde_json::to_string(card).unwrap().len() <= 512);
    }

    // 4. Narrow query -> unique: true, 1 hit, immediate selector.
    let narrow = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {"name": DESCRIBE_TOOL, "arguments": {"topic": "extensions", "query": "cap:pack.op003"}}
        }))
        .unwrap();
    let nsc = &narrow["result"]["structuredContent"];
    assert_eq!(nsc["items"].as_array().unwrap().len(), 1);
    assert_eq!(nsc["unique"], true);
    let selector = nsc["items"][0]["module"].as_str().unwrap().to_string();

    // 5. Optional deep help on selected hit only.
    let deep = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {"name": DESCRIBE_TOOL, "arguments": {"command": selector, "full": true}}
        }))
        .unwrap();
    assert_eq!(deep["result"]["isError"], false);
    assert_eq!(deep["result"]["structuredContent"]["id"], "acme.ext003");
    assert!(deep["result"]["structuredContent"]["schema"]["properties"]["label"].is_object());

    // 6. Remove extension -> stale selector returns INDEX_CHANGED!
    remove(&proj, "acme.ext003").unwrap();
    let stale = server
        .handle_message(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": DESCRIBE_TOOL, "arguments": {"command": selector, "full": true}}
        }))
        .unwrap();
    assert_eq!(stale["result"]["isError"], true);
    assert_eq!(
        stale["result"]["structuredContent"]["code"],
        "INDEX_CHANGED"
    );
}
