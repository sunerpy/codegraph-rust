//! A stored row whose file lies outside the project root, over the MCP
//! protocol: `codegraph_node` (file and symbol views) and `codegraph_explore`
//! answer with the usual result shape, never as an error, and serve none of
//! that file's text.
//!
//! A scan stores no such row, so the index is built through the Store, as a
//! database swapped into a project would hold it, then finalized as Current.
//! Each project lives in `<tmp>/cg-mcp-outside-<pid>-<nanos>-<seq>/`, with the
//! project root in `repo/` and the outside file in `outside/`.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use codegraph_core::node_id::hash_content;
use codegraph_core::types::{FileRecord, Language};
use codegraph_mcp::McpServer;
use codegraph_store::Store;
use serde_json::{Value, json};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const MARKER: &str = "OUTSIDE-MCP-MARKER-8803";
const STORED: &str = "../outside/secret.ts";

/// Owns the sandbox and removes it on drop.
struct Sandbox {
    base: PathBuf,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Sandbox {
    fn repo(&self) -> PathBuf {
        self.base.join("repo")
    }
}

/// A Current index of `repo` holding `outside/secret.ts` under [`STORED`], with
/// the file's real hash, size and modification time, so it is fresh.
fn sandbox() -> Sandbox {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "cg-mcp-outside-{}-{nanos}-{seq}",
        std::process::id()
    ));
    let sandbox = Sandbox { base };
    let outside = sandbox.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(sandbox.repo().join(".codegraph")).unwrap();
    let text =
        format!("export function outsideMarkerFn(): string {{\n  return \"{MARKER}\";\n}}\n");
    fs::write(outside.join("secret.ts"), &text).unwrap();

    // Extracted where it lies, then stored under the escaping name.
    let mut result = codegraph_extract::extract_file(&outside, "secret.ts").unwrap();
    for node in &mut result.nodes {
        node.file_path = STORED.to_string();
    }
    for reference in &mut result.unresolved_references {
        reference.file_path = STORED.to_string();
    }
    let metadata = fs::metadata(outside.join("secret.ts")).unwrap();
    let mut store = Store::open(&sandbox.repo().join(".codegraph").join("codegraph.db")).unwrap();
    store
        .upsert_file(&FileRecord {
            path: STORED.to_string(),
            content_hash: hash_content(&text),
            language: Language::TypeScript,
            size: metadata.len() as i64,
            modified_at: metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            indexed_at: 0,
            node_count: result.nodes.len() as i64,
            errors: Vec::new(),
            generated: false,
        })
        .unwrap();
    store.upsert_nodes(&result.nodes).unwrap();
    store.insert_edges(&result.edges).unwrap();
    store
        .insert_unresolved_refs(&result.unresolved_references)
        .unwrap();
    drop(store);
    let paths = codegraph_core::IndexPaths::resolve(&sandbox.repo(), None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
    sandbox
}

/// One `tools/call` frame through the server for `project`, and its response.
fn call(project: &Path, id: u64, tool: &str, mut arguments: Value) -> Value {
    arguments
        .as_object_mut()
        .unwrap()
        .insert("projectPath".to_string(), json!(project.to_str().unwrap()));
    let request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    });
    let input = format!("{}\n", serde_json::to_string(&request).unwrap());
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(project.to_path_buf()));
    server
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    serde_json::from_str(text.lines().next().expect("one response line")).expect("response json")
}

#[test]
fn outside_root_rows_keep_the_result_shape_and_serve_no_source() {
    let sandbox = sandbox();
    let repo = sandbox.repo();
    let calls = [
        ("codegraph_node", json!({ "file": STORED })),
        (
            "codegraph_node",
            json!({ "file": STORED, "symbolsOnly": true }),
        ),
        (
            "codegraph_node",
            json!({ "symbol": "outsideMarkerFn", "includeCode": true }),
        ),
        ("codegraph_explore", json!({ "query": "outsideMarkerFn" })),
    ];
    let mut served = Vec::new();
    for (id, (tool, arguments)) in (1u64..).zip(calls) {
        let what = format!("{tool} {arguments}");
        let response = call(&repo, id, tool, arguments);
        assert_eq!(response["jsonrpc"], "2.0", "{what}: {response:#}");
        assert_eq!(response["id"], json!(id), "{what}: {response:#}");
        assert!(response.get("error").is_none(), "{what}: {response:#}");
        let result = &response["result"];
        let content = result["content"].as_array().expect("a content array");
        assert_eq!(content.len(), 1, "{what}: {response:#}");
        assert_eq!(content[0]["type"], "text", "{what}: {response:#}");
        assert_ne!(
            result.get("isError"),
            Some(&json!(true)),
            "{what}: {response:#}"
        );
        let text = content[0]["text"].as_str().expect("a text item");
        if tool == "codegraph_node" {
            // The stored row was found: its path heads the view.
            assert!(text.contains(STORED), "{what}: {text}");
        }
        if text.contains(MARKER) {
            served.push(format!("{what} serves the outside file:\n{text}"));
        }
    }
    assert!(served.is_empty(), "{}", served.join("\n\n"));
}
