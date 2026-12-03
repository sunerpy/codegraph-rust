//! Streamable-HTTP integration for the rmcp `CodeGraphHandler`.
//!
//! Starts an rmcp `StreamableHttpService` bound on `127.0.0.1:0` (ephemeral)
//! serving `CodeGraphHandler::http(<mini indexed fixture>)` in no_roots/pinned
//! mode, then drives it over raw HTTP POSTs to `/mcp` (the curl / Zed-url shape)
//! and asserts:
//!   (a) `initialize` → negotiated protocolVersion == "2024-11-05" and
//!       capabilities == `{"tools":{}}`;
//!   (b) `tools/call codegraph_search {"query":"McpServer"}` with NO projectPath
//!       (relies on the http-pinned default) → NON-EMPTY, non-error result;
//!   (c) `initialize` triggers NO server→client `roots/list` request (http mode
//!       is no_roots — a single JSON body comes back, never a roots request);
//!   (d) an unknown tool → `error.code == -32602`.
//!
//! The server runs in stateless `json_response` mode: every POST returns a
//! single `application/json` body (no SSE), because no_roots mode never emits a
//! server-initiated message — the exact shape a plain MCP url client consumes.
// rmcp is the sole MCP transport; this test exercises it unconditionally.

#[path = "support/parity.rs"]
mod parity;

use std::net::SocketAddr;
use std::time::Duration;

use parity::setup_mini_project;
use serde_json::{Value, json};

use codegraph_mcp::rmcp_handler::HostGuard;

/// Spawn the `StreamableHttpService` for the mini fixture on an ephemeral port,
/// returning the bound base URL (`http://127.0.0.1:PORT/mcp`) plus a guard whose
/// drop cancels the server. Runs inside the caller's tokio runtime. Uses the
/// OPEN default guard (mirrors a no-env production launch).
async fn spawn_http_server(
    project: std::path::PathBuf,
) -> (String, SocketAddr, tokio_util::sync::CancellationToken) {
    spawn_http_server_cfg(project, HostGuard::AllowAny).await
}

/// Builds the config through the production `build_http_config` path so the
/// guard under test is the real one; returns the bound `SocketAddr` so callers
/// can craft explicit `Host:` headers.
async fn spawn_http_server_cfg(
    project: std::path::PathBuf,
    guard: HostGuard,
) -> (String, SocketAddr, tokio_util::sync::CancellationToken) {
    spawn_http_server_declared(project, guard, None).await
}

/// Binds an ephemeral loopback listener but builds the host-guard from a
/// `declared` bind address (defaulting to the real one). A non-loopback
/// `declared` addr reproduces the production case where the bind is
/// `0.0.0.0`/a real interface: the bare loopback defaults do NOT cover a
/// `Host: <declared>` authority, so the guard must have learned it from the
/// bind address — exactly what `build_http_config` adds under `Strict`.
async fn spawn_http_server_declared(
    project: std::path::PathBuf,
    guard: HostGuard,
    declared: Option<SocketAddr>,
) -> (String, SocketAddr, tokio_util::sync::CancellationToken) {
    use rmcp::transport::streamable_http_server::StreamableHttpService;
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let guard_addr = declared.unwrap_or(addr);

    let ct = tokio_util::sync::CancellationToken::new();
    let config = codegraph_mcp::rmcp_handler::build_http_config(guard_addr, guard)
        .with_cancellation_token(ct.child_token());

    let service: StreamableHttpService<
        codegraph_mcp::rmcp_handler::CodeGraphHandler,
        LocalSessionManager,
    > = StreamableHttpService::new(
        move || {
            Ok(codegraph_mcp::rmcp_handler::CodeGraphHandler::http(
                project.clone(),
            ))
        },
        std::sync::Arc::new(LocalSessionManager::default()),
        config,
    );

    let router = axum::Router::new().nest_service("/mcp", service);

    tokio::spawn({
        let ct = ct.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { ct.cancelled_owned().await })
                .await;
        }
    });

    (format!("http://{addr}/mcp"), addr, ct)
}

async fn post_json(client: &reqwest::Client, url: &str, body: Value) -> reqwest::Response {
    client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(serde_json::to_string(&body).unwrap())
        .send()
        .await
        .expect("http post")
}

async fn post_json_with_host(
    client: &reqwest::Client,
    url: &str,
    host: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Host", host)
        .body(serde_json::to_string(&body).unwrap())
        .send()
        .await
        .expect("http post")
}

async fn post_json_with_mcp_headers(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    protocol_version: Option<&str>,
    method: Option<&str>,
    name: Option<&str>,
) -> reqwest::Response {
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(value) = protocol_version {
        request = request.header("MCP-Protocol-Version", value);
    }
    if let Some(value) = method {
        request = request.header("Mcp-Method", value);
    }
    if let Some(value) = name {
        request = request.header("Mcp-Name", value);
    }
    request
        .body(serde_json::to_string(body).unwrap())
        .send()
        .await
        .expect("http post")
}

async fn assert_header_mismatch(response: reqwest::Response, expected_message: &str) {
    assert_eq!(
        response.status(),
        400,
        "header mismatch must return HTTP 400"
    );
    let body: Value = response.json().await.expect("header mismatch JSON body");
    assert_eq!(
        body["error"]["code"],
        json!(-32020),
        "header mismatch must use rmcp code -32020: {body}"
    );
    assert_eq!(
        body["error"]["message"],
        json!(expected_message),
        "unexpected header mismatch message: {body}"
    );
}

/// POSTs `body` byte for byte (it is malformed on purpose, so it cannot go
/// through `serde_json`) with the headers a real client sends, which pass the
/// 406 Accept and 415 Content-Type checks. Asserts HTTP 400 with an
/// `application/json` JSON-RPC reply and returns that reply parsed.
async fn post_malformed_body(client: &reqwest::Client, url: &str, body: &str) -> Value {
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body.to_owned())
        .send()
        .await
        .expect("http post");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = response.text().await.expect("body");
    assert_eq!(
        status, 400,
        "malformed body {body:?} must get HTTP 400 (got {status}): {text}"
    );
    assert!(
        content_type.starts_with("application/json"),
        "malformed body {body:?} must get an application/json reply, got {content_type:?}: {text}"
    );
    let reply: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("malformed body {body:?} must get a JSON reply ({e}): {text}"));
    assert_eq!(
        reply["jsonrpc"],
        json!("2.0"),
        "malformed body {body:?} must get a JSON-RPC 2.0 reply: {reply}"
    );
    reply
}

fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "inspector", "version": "0" }
        }
    })
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

/// (a) + (c) initialize over HTTP: negotiated protocolVersion 2024-11-05,
/// capabilities exactly `{"tools":{}}`, and the response is a SINGLE JSON
/// initialize result — no `roots/list` request frame (http mode is no_roots).
#[test]
fn http_initialize_negotiates_2024_11_05_and_no_roots() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "http-test", "version": "0" }
            }
        });
        let resp = post_json(&client, &url, init).await;
        assert_eq!(resp.status(), 200, "initialize must return 200");
        let ct_hdr = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(
            ct_hdr.contains("application/json"),
            "initialize response must be application/json (no SSE), got {ct_hdr}"
        );
        let body: Value = resp.json().await.expect("json body");

        // (c) the single frame IS the initialize result — NOT a server-initiated
        // roots/list request. A roots request would have method == "roots/list".
        assert_ne!(
            body["method"],
            json!("roots/list"),
            "http (no_roots) mode must NOT request roots/list"
        );
        assert_eq!(body["id"], json!(1), "response id echoes the request");

        let result = &body["result"];
        assert_eq!(
            result["protocolVersion"],
            json!("2024-11-05"),
            "negotiated protocolVersion must be 2024-11-05, got {}",
            result["protocolVersion"]
        );
        assert_eq!(
            result["capabilities"],
            json!({ "tools": {} }),
            "capabilities must be exactly {{\"tools\":{{}}}}, got {}",
            result["capabilities"]
        );

        ct.cancel();
    });
}

/// 2026-07-28 has no `initialize` handshake (rmcp 3.5), so an `initialize`
/// asking for it falls back to 2024-11-05, still without `Mcp-Session-Id`.
#[test]
fn http_initialize_asking_2026_falls_back_without_a_session() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();
        let init = json!({
            "jsonrpc": "2.0",
            "id": 2026,
            "method": "initialize",
            "params": {
                "protocolVersion": "2026-07-28",
                "capabilities": {},
                "clientInfo": { "name": "http-test", "version": "0" }
            }
        });

        let response = post_json(&client, &url, init).await;
        assert_eq!(response.status(), 200, "initialize must return 200");
        assert!(
            response.headers().get("Mcp-Session-Id").is_none(),
            "initialize must not open a session: {:?}",
            response.headers()
        );
        let body: Value = response.json().await.expect("json body");
        assert_eq!(
            body["result"]["protocolVersion"],
            json!("2024-11-05"),
            "initialize asking for 2026-07-28 must fall back: {body}"
        );

        ct.cancel();
    });
}

/// Structural goldens observe neither HTTP response headers nor top-level
/// `resultType`, so lock both for stateless 2026-07-28 requests: the protocol
/// version and client capabilities ride in each request's `_meta`.
#[test]
fn http_2026_stateless_requests_carry_result_type_and_no_session() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();
        let meta = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let list = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": { "_meta": meta }
        });
        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "codegraph_search",
                "arguments": { "query": "add" },
                "_meta": meta
            }
        });
        for (body, method, name) in [
            (&list, "tools/list", None),
            (&call, "tools/call", Some("codegraph_search")),
        ] {
            let response = post_json_with_mcp_headers(
                &client,
                &url,
                body,
                Some("2026-07-28"),
                Some(method),
                name,
            )
            .await;
            assert_eq!(response.status(), 200, "{method} must succeed");
            assert!(
                response.headers().get("Mcp-Session-Id").is_none(),
                "2026-07-28 HTTP must be stateless and omit Mcp-Session-Id: {:?}",
                response.headers()
            );
            let reply: Value = response.json().await.expect("json body");
            assert_eq!(
                reply["result"]["resultType"],
                json!("complete"),
                "{method} at 2026-07-28 must carry resultType=complete: {reply}"
            );
        }

        ct.cancel();
    });
}

/// Structural goldens compare neither HTTP request headers nor top-level
/// `resultType`, so exercise SEP-2243 success and rejection on the real wire.
#[test]
fn http_sep_2243_headers_accept_match_and_reject_missing_or_mismatched() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();
        let call = json!({
            "jsonrpc": "2.0",
            "id": 2243,
            "method": "tools/call",
            "params": {
                "name": "codegraph_search",
                "arguments": { "query": "McpServer" },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        });

        let matching = post_json_with_mcp_headers(
            &client,
            &url,
            &call,
            Some("2026-07-28"),
            Some("tools/call"),
            Some("codegraph_search"),
        )
        .await;
        assert_eq!(matching.status(), 200, "matching headers must succeed");
        let matching_body: Value = matching.json().await.expect("matching JSON body");
        assert_eq!(
            matching_body["result"]["resultType"],
            json!("complete"),
            "matching 2026 headers must reach tools/call: {matching_body}"
        );

        let missing_protocol = post_json_with_mcp_headers(
            &client,
            &url,
            &call,
            None,
            Some("tools/call"),
            Some("codegraph_search"),
        )
        .await;
        assert_header_mismatch(
            missing_protocol,
            "request _meta protocolVersion requires MCP-Protocol-Version header",
        )
        .await;

        let mismatched_method = post_json_with_mcp_headers(
            &client,
            &url,
            &call,
            Some("2026-07-28"),
            Some("tools/list"),
            Some("codegraph_search"),
        )
        .await;
        assert_header_mismatch(
            mismatched_method,
            "Mcp-Method header `tools/list` does not match body method `tools/call`",
        )
        .await;

        let mismatched_name = post_json_with_mcp_headers(
            &client,
            &url,
            &call,
            Some("2026-07-28"),
            Some("tools/call"),
            Some("other_tool"),
        )
        .await;
        assert_header_mismatch(
            mismatched_name,
            "Mcp-Name header `other_tool` does not match body value `codegraph_search`",
        )
        .await;

        ct.cancel();
    });
}

/// (b) tools/call codegraph_search with NO projectPath resolves against the
/// http-pinned default project → NON-EMPTY, non-error result.
#[test]
fn http_tools_call_search_uses_pinned_default_non_empty() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "codegraph_search",
                "arguments": { "query": "McpServer" }
            }
        });
        let resp = post_json(&client, &url, call).await;
        assert_eq!(resp.status(), 200, "tools/call must return 200");
        let body: Value = resp.json().await.expect("json body");
        assert_eq!(body["id"], json!(2), "response id echoes the request");

        let result = &body["result"];
        assert_ne!(
            result["isError"],
            json!(true),
            "search must not be an error: {body}"
        );
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            !text.trim().is_empty(),
            "search result text must be non-empty: {body}"
        );
        assert!(
            !text.contains("No indexed project resolved"),
            "pinned default must resolve without projectPath: {text}"
        );

        ct.cancel();
    });
}

/// (d) an unknown tool → JSON-RPC error with code -32602.
#[test]
fn http_unknown_tool_returns_minus_32602() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let call = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        });
        let resp = post_json(&client, &url, call).await;
        let body: Value = resp.json().await.expect("json body");
        assert_eq!(
            body["error"]["code"],
            json!(-32602),
            "unknown tool must map to -32602, got {body}"
        );

        ct.cancel();
    });
}

/// A POST whose body is not a JSON-RPC message gets HTTP 400 with a JSON-RPC
/// error instead of a plain-text 415: `-32700` without an id when the body is
/// not JSON, `-32600` echoing the id when it is JSON but not a valid message.
#[test]
fn http_malformed_body_gets_a_json_rpc_error_with_400() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let parse_error = post_malformed_body(&client, &url, "{").await;
        assert_eq!(
            parse_error["error"]["code"],
            json!(-32700),
            "a body that is not JSON must get a parse error: {parse_error}"
        );
        // rmcp omits the key (MCP 2026-07-28 "Error Responses"); JSON-RPC 2.0
        // writes null. Both say the request id could not be read.
        assert!(
            matches!(parse_error.get("id"), None | Some(Value::Null)),
            "a parse error cannot carry a request id: {parse_error}"
        );

        let invalid =
            post_malformed_body(&client, &url, r#"{"jsonrpc":"1.0","id":7,"method":"ping"}"#).await;
        assert_eq!(
            invalid["error"]["code"],
            json!(-32600),
            "JSON that is not a JSON-RPC 2.0 message must get an invalid request: {invalid}"
        );
        assert_eq!(
            invalid["id"],
            json!(7),
            "an invalid request whose id can be read must echo it: {invalid}"
        );

        ct.cancel();
    });
}

/// Sanity: the ephemeral server is actually reachable within a short deadline
/// (guards against a bind/serve regression producing a hang).
#[test]
fn http_server_binds_and_is_reachable() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05", "capabilities": {} }
        });
        let resp = post_json(&client, &url, init).await;
        assert_eq!(resp.status(), 200);
        ct.cancel();
    });
}

/// Reproduces the MCP Inspector 403: an explicit `Host: 127.0.0.1:<port>` (the
/// bind authority WITH its port) must be accepted, returning a 200 + JSON-RPC
/// initialize result — not "Forbidden: Host header is not allowed".
#[test]
fn http_explicit_host_ip_port_is_allowed() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let host = format!("127.0.0.1:{}", addr.port());
        let resp = post_json_with_host(&client, &url, &host, initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "Host: {host} must be accepted (got {status}): {text}"
        );
        let body: Value = serde_json::from_str(&text).expect("json body");
        assert_eq!(
            body["result"]["protocolVersion"],
            json!("2024-11-05"),
            "explicit-Host initialize must negotiate 2024-11-05: {body}"
        );

        ct.cancel();
    });
}

/// The Inspector also sends `Host: localhost:<port>`; the loopback bind must
/// accept the `localhost:<port>` authority too.
#[test]
fn http_explicit_host_localhost_port_is_allowed() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let host = format!("localhost:{}", addr.port());
        let resp = post_json_with_host(&client, &url, &host, initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "Host: {host} must be accepted (got {status}): {text}"
        );
        let body: Value = serde_json::from_str(&text).expect("json body");
        assert_eq!(
            body["result"]["protocolVersion"],
            json!("2024-11-05"),
            "explicit-Host initialize must negotiate 2024-11-05: {body}"
        );

        ct.cancel();
    });
}

/// NEW DEFAULT: the host guard is OPEN. With no env / `HostGuard::AllowAny`, an
/// arbitrary non-loopback `Host` (e.g. the MCP Inspector's `code-server:12025`
/// or `evil.example.com`) must be ACCEPTED — 200, not 403. This is the reversal
/// of the previous strict default: strictness is now opt-in via
/// `CODEGRAPH_HTTP_ALLOWED_HOSTS` (see the strict-mode tests below).
#[test]
fn http_arbitrary_host_allowed_by_default() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) = spawn_http_server(project.path().to_path_buf()).await;
        let client = reqwest::Client::new();

        let resp = post_json_with_host(&client, &url, "evil.example.com", initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "OPEN default must accept an arbitrary Host (got {status}): {text}"
        );

        ct.cancel();
    });
}

/// STRICT opt-in: with `HostGuard::Strict` and no extra hosts, an arbitrary
/// non-loopback `Host` is rejected with 403 — DNS-rebinding protection is intact
/// once opted in — while a loopback `Host` matching the bind authority is 200.
#[test]
fn http_strict_mode_rejects_unlisted_host() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, addr, ct) =
            spawn_http_server_cfg(project.path().to_path_buf(), HostGuard::Strict(vec![])).await;
        let client = reqwest::Client::new();

        let evil = post_json_with_host(&client, &url, "evil.example.com", initialize_body()).await;
        assert_eq!(
            evil.status(),
            403,
            "strict mode must reject an unlisted arbitrary Host"
        );

        let host = format!("127.0.0.1:{}", addr.port());
        let ok = post_json_with_host(&client, &url, &host, initialize_body()).await;
        assert_eq!(
            ok.status(),
            200,
            "strict mode must still accept the loopback bind authority"
        );

        ct.cancel();
    });
}

/// THE user's scenario: a strict allowlist carrying `code-server:12025` accepts
/// `Host: code-server:12025` (200) while still rejecting an unlisted host (403).
#[test]
fn http_allowed_hosts_list_accepts_listed_host() {
    rt().block_on(async {
        let project = setup_mini_project();
        let guard = HostGuard::Strict(vec!["code-server:12025".to_string()]);
        let (url, _addr, ct) = spawn_http_server_cfg(project.path().to_path_buf(), guard).await;
        let client = reqwest::Client::new();

        let listed =
            post_json_with_host(&client, &url, "code-server:12025", initialize_body()).await;
        let status = listed.status();
        let text = listed.text().await.expect("body");
        assert_eq!(
            status, 200,
            "a listed Host: code-server:12025 must be accepted (got {status}): {text}"
        );

        let evil = post_json_with_host(&client, &url, "evil.example.com", initialize_body()).await;
        assert_eq!(
            evil.status(),
            403,
            "an unlisted Host must still be rejected under a concrete allowlist"
        );

        ct.cancel();
    });
}

/// A `*` entry parses to `HostGuard::AllowAny`, so any `Host` is accepted (200).
#[test]
fn http_allowed_hosts_star_allows_any() {
    rt().block_on(async {
        let project = setup_mini_project();
        let guard = codegraph_mcp::rmcp_handler::parse_allowed_hosts(Some("a,*,b"));
        assert_eq!(guard, HostGuard::AllowAny, "'a,*,b' must parse to AllowAny");
        let (url, _addr, ct) = spawn_http_server_cfg(project.path().to_path_buf(), guard).await;
        let client = reqwest::Client::new();

        let resp = post_json_with_host(&client, &url, "evil.example.com", initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "a '*' allowlist must accept an arbitrary Host (got {status}): {text}"
        );

        ct.cancel();
    });
}

/// With the escape hatch enabled (mapped to `AllowAny`), even an arbitrary
/// `Host` is accepted (for users fronting the server with their own proxy/auth).
#[test]
fn http_allow_any_host_env_disables_guard() {
    rt().block_on(async {
        let project = setup_mini_project();
        let (url, _addr, ct) =
            spawn_http_server_cfg(project.path().to_path_buf(), HostGuard::AllowAny).await;
        let client = reqwest::Client::new();

        let resp = post_json_with_host(&client, &url, "evil.example.com", initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "allow-any-host must accept an arbitrary Host (got {status}): {text}"
        );

        ct.cancel();
    });
}

/// The genuine non-loopback bind reproduction (`0.0.0.0:<port>`, the "serve for a
/// remote client behind SSH-forward/proxy" case) under STRICT mode. The bare
/// loopback defaults do NOT cover `Host: 0.0.0.0:<port>`, so without the bind
/// address in the allowlist this is a 403. `build_http_config` adds
/// `addr.to_string()` to the strict defaults, so the exact bind authority is 200.
#[test]
fn http_non_loopback_bind_authority_is_allowed() {
    rt().block_on(async {
        let project = setup_mini_project();
        let declared: SocketAddr = "0.0.0.0:12026".parse().unwrap();
        let (url, _addr, ct) = spawn_http_server_declared(
            project.path().to_path_buf(),
            HostGuard::Strict(vec![]),
            Some(declared),
        )
        .await;
        let client = reqwest::Client::new();

        let resp = post_json_with_host(&client, &url, "0.0.0.0:12026", initialize_body()).await;
        let status = resp.status();
        let text = resp.text().await.expect("body");
        assert_eq!(
            status, 200,
            "Host matching the non-loopback bind authority must be accepted (got {status}): {text}"
        );

        ct.cancel();
    });
}

/// Unit tests for the pure `parse_allowed_hosts` — kept env-free to avoid the
/// process-global env-race flakiness. Covers every branch of the parsing rules.
#[test]
fn parse_allowed_hosts_covers_all_branches() {
    use codegraph_mcp::rmcp_handler::parse_allowed_hosts;

    assert_eq!(parse_allowed_hosts(None), HostGuard::AllowAny, "unset");
    assert_eq!(parse_allowed_hosts(Some("")), HostGuard::AllowAny, "empty");
    assert_eq!(
        parse_allowed_hosts(Some("   ")),
        HostGuard::AllowAny,
        "whitespace-only"
    );
    assert_eq!(parse_allowed_hosts(Some("*")), HostGuard::AllowAny, "star");
    assert_eq!(
        parse_allowed_hosts(Some("a,*,b")),
        HostGuard::AllowAny,
        "any '*' entry wins"
    );
    assert_eq!(
        parse_allowed_hosts(Some("localhost,code-server:12025")),
        HostGuard::Strict(vec![
            "localhost".to_string(),
            "code-server:12025".to_string()
        ]),
        "concrete list"
    );
    assert_eq!(
        parse_allowed_hosts(Some(" a , b ")),
        HostGuard::Strict(vec!["a".to_string(), "b".to_string()]),
        "entries are trimmed and empties dropped"
    );
}

#[test]
fn allow_any_host_env_parses_truthy_values() {
    use codegraph_mcp::rmcp_handler::{ALLOW_ANY_HOST_ENV, http_allow_any_host_from_env};

    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    for (raw, expect) in [
        ("1", true),
        ("true", true),
        ("YES", true),
        ("on", true),
        ("0", false),
        ("false", false),
        ("", false),
        ("banana", false),
    ] {
        // SAFETY: serialized by ENV_LOCK; single-threaded within this test body.
        unsafe {
            if raw.is_empty() {
                std::env::remove_var(ALLOW_ANY_HOST_ENV);
            } else {
                std::env::set_var(ALLOW_ANY_HOST_ENV, raw);
            }
        }
        assert_eq!(
            http_allow_any_host_from_env(),
            expect,
            "CODEGRAPH_HTTP_ALLOW_ANY_HOST={raw:?} must resolve to {expect}"
        );
    }
    // SAFETY: serialized by ENV_LOCK; restore to unset so no other test observes it.
    unsafe {
        std::env::remove_var(ALLOW_ANY_HOST_ENV);
    }
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The per-request debug middleware must be a TRANSPARENT passthrough: it logs
/// (side effect on STDERR) but returns `next.run(req)`'s response byte-identical
/// — same status, same headers, same body. This unit test drives
/// `debug_log_requests` directly (no server spawn) and asserts the status the
/// inner handler produced survives the layer unchanged. RED before the
/// middleware exists.
#[test]
fn debug_log_requests_is_transparent_passthrough() {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::routing::post;
    use tower::util::ServiceExt;

    rt().block_on(async {
        // A tiny inner router that returns a fixed 418 body; the middleware must
        // pass that exact status + body through untouched.
        let app = axum::Router::new()
            .route(
                "/mcp",
                post(|| async { (StatusCode::IM_A_TEAPOT, "brewed") }),
            )
            .layer(axum::middleware::from_fn(
                codegraph_mcp::rmcp_handler::debug_log_requests,
            ));

        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("Host", "127.0.0.1:9")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.expect("middleware passthrough");
        assert_eq!(
            resp.status(),
            StatusCode::IM_A_TEAPOT,
            "middleware must pass the inner status through unchanged"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            &bytes[..],
            b"brewed",
            "middleware must pass the inner body through unchanged"
        );
    });
}

/// Serve the handlers `make` builds over streamable HTTP on an ephemeral
/// loopback port, with the open host guard.
async fn spawn_http_handler(
    make: impl Fn() -> codegraph_mcp::rmcp_handler::CodeGraphHandler + Send + Sync + 'static,
) -> (String, tokio_util::sync::CancellationToken) {
    use rmcp::transport::streamable_http_server::StreamableHttpService;
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ct = tokio_util::sync::CancellationToken::new();
    let config = codegraph_mcp::rmcp_handler::build_http_config(addr, HostGuard::AllowAny)
        .with_cancellation_token(ct.child_token());
    let service: StreamableHttpService<
        codegraph_mcp::rmcp_handler::CodeGraphHandler,
        LocalSessionManager,
    > = StreamableHttpService::new(
        move || Ok(make()),
        std::sync::Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = axum::Router::new().nest_service("/mcp", service);
    tokio::spawn({
        let ct = ct.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { ct.cancelled_owned().await })
                .await;
        }
    });
    (format!("http://{addr}/mcp"), ct)
}

/// Counts the builds it is asked to start; each waits until the test ends.
struct CountingInitializer {
    starts: std::sync::atomic::AtomicUsize,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl codegraph_mcp::AutoInitializer for CountingInitializer {
    fn install_replaced(&self) -> bool {
        false
    }

    fn start(
        &self,
        _project: &std::path::Path,
        _identity: &str,
    ) -> std::io::Result<codegraph_mcp::BuildWaiter> {
        self.starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let release = self.release.lock().unwrap().take();
        Ok(Box::new(move || {
            if let Some(release) = release {
                let _ = release.recv();
            }
            codegraph_mcp::BuildExit::Failed {
                detail: "the test ended".to_string(),
            }
        }))
    }
}

/// `serve --http` never builds an index: a pinned and a global HTTP handler
/// answer a call for an unindexed git repository root with the consent
/// answer and create no index root, while a stdio handler with automatic
/// initialization on starts a build for the same folder.
#[test]
fn http_handlers_never_build_an_index() {
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = parity::TestProject::from_path(
        std::env::temp_dir().join(format!("cg-mcp-http-auto-{}-{seq}", std::process::id())),
    );
    let project = root.path().to_path_buf();
    std::fs::create_dir_all(project.join(".git/objects")).unwrap();
    std::fs::create_dir_all(project.join(".git/refs")).unwrap();
    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let call = |arguments: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "codegraph_status", "arguments": arguments }
        })
    };
    rt().block_on(async {
        let client = reqwest::Client::new();
        let pinned = project.clone();
        let (url, ct) = spawn_http_handler(move || {
            codegraph_mcp::rmcp_handler::CodeGraphHandler::http_with_project_services(
                pinned.clone(),
                None,
            )
        })
        .await;
        let body: Value = post_json(&client, &url, call(json!({})))
            .await
            .json()
            .await
            .unwrap();
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.starts_with("No indexed project resolved.") && !text.contains("Automatic"),
            "pinned: {body}"
        );
        ct.cancel();

        let (url, ct) = spawn_http_handler(|| {
            codegraph_mcp::rmcp_handler::CodeGraphHandler::new_with_project_services(None, None)
        })
        .await;
        let arguments = json!({ "projectPath": project.to_str().unwrap() });
        let body: Value = post_json(&client, &url, call(arguments))
            .await
            .json()
            .await
            .unwrap();
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            body["result"]["isError"] == json!(true)
                && text.contains("No indexed project found for projectPath")
                && !text.contains("Automatic"),
            "global: {body}"
        );
        ct.cancel();
    });
    assert!(
        !project.join(".codegraph").exists(),
        "HTTP created an index root"
    );

    // The folder qualifies: a stdio handler with automatic initialization
    // starts a build there.
    let (release, released) = std::sync::mpsc::channel();
    let initializer = std::sync::Arc::new(CountingInitializer {
        starts: std::sync::atomic::AtomicUsize::new(0),
        release: std::sync::Mutex::new(Some(released)),
    });
    let auto_init = codegraph_mcp::AutoInit {
        policy: Some(codegraph_mcp::AutoInitPolicy {
            launch_root: project.clone(),
            wait: Duration::ZERO,
        }),
        initializer: initializer.clone(),
    };
    let text = rt().block_on(async {
        use rmcp::ServiceExt;
        let handler = codegraph_mcp::rmcp_handler::CodeGraphHandler::serve_with_roots_and_auto_init(
            Some(project.clone()),
            Some(project.clone()),
            None,
            auto_init,
        );
        let (client_io, server_io) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(async move {
            if let Ok(running) = handler.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let client = rmcp::model::ClientConfig::default()
            .serve(client_io)
            .await
            .unwrap();
        let params = rmcp::model::CallToolRequestParams::new("codegraph_status".to_string());
        let result = client.call_tool(params).await.unwrap();
        let _ = client.cancel().await;
        let _ = server.await;
        result
            .content
            .first()
            .and_then(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default()
    });
    drop(release);
    assert!(
        text.starts_with("CodeGraph is building the index for "),
        "{text}"
    );
    assert_eq!(
        initializer.starts.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}
