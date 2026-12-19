//! Daemon, state-file and session tests of the C-early batch, in one test
//! binary: on Windows every test binary is linked on its own, so the batch's
//! test files are modules of a few targets instead of one binary each.

#[cfg(windows)]
mod daemon_handles;
mod daemon_identity;
mod daemon_state_files;
mod mcp_daemon_gone;
#[cfg(unix)]
mod mcp_home_adoption;
mod mcp_stdout_closed;
mod mcp_tool_arguments;
mod session_harness;
