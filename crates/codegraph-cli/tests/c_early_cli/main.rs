//! CLI and MCP-session tests of the C-early batch, in one test binary: on
//! Windows every test binary is linked on its own, so the batch's test files
//! are modules of a few targets instead of one binary each.

mod affected_filter;
mod cli_line_drift;
mod mcp_auto_init;
#[cfg(target_os = "linux")]
mod non_utf8_args;
