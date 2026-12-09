//! Parity: the golden MCP fixtures through the rmcp stdio handler.
//!
//! For EACH fixture of `GOLDEN_FIXTURES` (`reference/golden/mcp/<name>.json`),
//! drive the request through the rmcp stdio handler, from a client named as the
//! request's `clientInfo` names it, and assert structural parity against the
//! GOLDEN response itself —
//! `assert_parity(fixture, golden_response, run_rmcp_stdio(req))`. The golden
//! JSON is the baseline; the golden files remain the invariant.

#[path = "support/parity.rs"]
mod parity;

use parity::{
    GOLDEN_FIXTURES, OPENCODE_CLIENT_NAMES, OTHER_CLIENT_NAMES, assert_opencode_instructions,
    assert_opencode_tools, assert_parity, load_golden, run_rmcp_stdio, run_rmcp_stdio_as,
    setup_mini_project,
};
use serde_json::{Value, json};

#[test]
fn every_golden_fixture_reaches_parity_over_rmcp_stdio() {
    let project = setup_mini_project();
    for fixture in GOLDEN_FIXTURES {
        let (req, golden_resp) = load_golden(fixture);
        let new = run_rmcp_stdio(project.path(), req);
        assert_parity(fixture, &golden_resp, &new, fixture);
    }
}

/// What an rmcp session answers a client named `client`: its `initialize`
/// result and its `tools/list` result.
fn rmcp_handshake(project: &std::path::Path, client: &str) -> (Value, Value) {
    let initialize = run_rmcp_stdio_as(
        project,
        client,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
    );
    let tools = run_rmcp_stdio_as(
        project,
        client,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    );
    (initialize["result"].clone(), tools["result"].clone())
}

/// An OpenCode client of an rmcp session reads every tool name the way
/// OpenCode lists it, in the instructions and the tool descriptions, as the
/// hand-rolled server's client does; every other client reads the plain text.
#[test]
fn an_opencode_client_of_an_rmcp_session_reads_the_tool_names_the_way_opencode_lists_them() {
    let project = setup_mini_project();
    let (plain_initialize, plain_tools) = rmcp_handshake(project.path(), "golden");
    let plain_instructions = plain_initialize["instructions"]
        .as_str()
        .expect("plain instructions");
    let (_, golden_initialize) = load_golden("initialize");
    assert_eq!(
        plain_instructions, golden_initialize["result"]["instructions"],
        "the golden client reads the golden instructions"
    );
    for client in OPENCODE_CLIENT_NAMES {
        let (initialize, tools) = rmcp_handshake(project.path(), client);
        let ctx = format!("rmcp session, clientInfo.name {client:?}");
        assert_opencode_instructions(
            plain_instructions,
            initialize["instructions"].as_str().expect("instructions"),
            &ctx,
        );
        assert_opencode_tools(&plain_tools["tools"], &tools["tools"], &ctx);
    }
    for client in OTHER_CLIENT_NAMES {
        let (initialize, tools) = rmcp_handshake(project.path(), client);
        assert_eq!(initialize, plain_initialize, "{client}: initialize");
        assert_eq!(tools, plain_tools, "{client}: tools/list");
    }
}

/// The `_meta` of a 2026-07-28 request from a client named `client`.
fn per_request_meta(client: &str) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": client, "version": "0"}
    })
}

/// The replies of an rmcp session to 2026-07-28 requests from a client
/// named `client`: `server/discover`, then `tools/list`.
fn per_request_session(project: &std::path::Path, client: &str) -> (Value, Value) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
               "params": {"_meta": per_request_meta(client)}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list",
               "params": {"_meta": per_request_meta(client)}}),
    ];
    let project = project.to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async move {
        let within = std::time::Duration::from_secs(20);
        let (client_io, server_io) = tokio::io::duplex(1 << 20);
        let served = tokio::spawn(codegraph_mcp::rmcp_session::serve_session_rmcp_async(
            server_io, project,
        ));
        let (read, mut write) = tokio::io::split(client_io);
        let mut lines = tokio::io::BufReader::new(read).lines();
        let mut results = Vec::new();
        for request in requests {
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            write.flush().await.unwrap();
            loop {
                let line = tokio::time::timeout(within, lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("no reply to {request} within {within:?}"))
                    .unwrap()
                    .unwrap_or_else(|| panic!("the session ended before replying to {request}"));
                let reply: Value = serde_json::from_str(&line).unwrap();
                if reply.get("method").is_none() && reply["id"] == request["id"] {
                    assert!(reply.get("error").is_none(), "{request}: {reply}");
                    results.push(reply["result"].clone());
                    break;
                }
            }
        }
        drop(write);
        drop(lines);
        let _ = tokio::time::timeout(within, served).await;
        (results[0].clone(), results[1].clone())
    })
}

/// MCP 2026-07-28 has no `initialize`: a request names its client in `_meta`.
/// An OpenCode client reads the tool names OpenCode's way there too, in the
/// instructions `server/discover` gives and in the tool descriptions; every
/// other client reads the plain text.
#[test]
fn an_opencode_client_of_the_per_request_lifecycle_reads_the_tool_names_the_way_opencode_lists_them()
 {
    let project = setup_mini_project();
    let (plain_discover, plain_tools) = per_request_session(project.path(), "golden");
    let plain_instructions = plain_discover["instructions"]
        .as_str()
        .expect("discover gives the instructions");
    let (_, golden_initialize) = load_golden("initialize");
    assert_eq!(
        plain_instructions, golden_initialize["result"]["instructions"],
        "discover gives the golden instructions"
    );
    for client in OPENCODE_CLIENT_NAMES {
        let (discover, tools) = per_request_session(project.path(), client);
        let ctx = format!("2026-07-28, clientInfo.name {client:?}");
        assert_opencode_instructions(
            plain_instructions,
            discover["instructions"].as_str().expect("instructions"),
            &ctx,
        );
        assert_opencode_tools(&plain_tools["tools"], &tools["tools"], &ctx);
        let mut rest = discover.clone();
        rest["instructions"] = plain_discover["instructions"].clone();
        assert_eq!(
            rest, plain_discover,
            "{ctx}: discover beyond its instructions"
        );
    }
    for client in OTHER_CLIENT_NAMES {
        let (discover, tools) = per_request_session(project.path(), client);
        assert_eq!(discover, plain_discover, "{client}: discover");
        assert_eq!(tools, plain_tools, "{client}: tools/list");
    }
}
