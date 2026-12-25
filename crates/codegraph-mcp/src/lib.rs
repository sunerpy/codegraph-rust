//! codegraph-mcp — stdio JSON-RPC 2.0 MCP server.
//!
//! Implements `initialize` / `tools/list` / `tools/call` over newline-delimited
//! stdio (`upstream mcp/{session,transport}.ts`) and the 8 upstream
//! tools (`upstream mcp/tools.ts`): `codegraph_search`,
//! `codegraph_callers`, `codegraph_callees`, `codegraph_impact`,
//! `codegraph_node`, `codegraph_explore`, `codegraph_status`,
//! `codegraph_files`. Each tool delegates to the committed crates
//! (codegraph-graph traversal/query, codegraph-store) with tool logic kept
//! sync. Output is byte-aligned to the upstream at Tier-2 structural; the un-ported
//! explore heuristics are documented in `KNOWN_DIFFS.md`.
//!
//! The same engine builds the CLI's `codegraph context` answer
//! ([`engine::CodeGraphEngine::build_context`], [`context`]); upstream has no
//! context tool either.

pub mod auto_init;
pub mod context;
pub mod dynamic_boundaries;
pub mod engine;
pub mod explore_budget;
pub(crate) mod explore_gather;
pub(crate) mod explore_one_symbol;
pub(crate) mod explore_rank;
pub(crate) mod git_boundary;
pub(crate) mod handover;
pub(crate) mod host_output;
pub mod instructions;
pub(crate) mod mcp_env;
pub mod opencode;
pub mod outside_root;
pub mod project_services;
pub mod protocol;
pub(crate) mod query_paths;
pub mod rmcp_handler;
pub mod rmcp_session;
pub(crate) mod roots;
pub mod schemas;
pub mod server;
pub(crate) mod server_info;

pub use auto_init::{AutoInit, AutoInitPolicy, AutoInitializer, BuildExit, BuildWaiter};
pub use engine::{AnswerOptions, CodeGraphEngine};
pub use explore_one_symbol::{
    EXPLORE_ONE_SYMBOL_ENV, ExploreSettings, set_process_explore_settings,
};
pub use handover::{AnsweredHandshake, WithoutReplyTo};
pub use host_output::output_reader_gone;
pub use mcp_env::NodeIds;
pub use project_services::{
    MAX_SESSION_PROJECT_SERVICES, ProjectService, ProjectServiceBroker, ProjectServiceHandle,
    ProjectServiceStarter,
};
pub use rmcp_handler::{
    negotiated_initialize_version, request_declares_protocol_version, serve_http,
    serve_http_with_project_services, serve_stdio_rmcp, serve_stdio_rmcp_with_auto_init,
    serve_stdio_rmcp_with_project_services, tool_error_call_result,
};
pub use roots::{
    Pin, PinScope, ServerRootResolution, pin_refusal, refusal_message, resolve_server_root,
};
pub use server::{McpServer, RunUntilAdoption, initialize_result, initialize_result_for};
