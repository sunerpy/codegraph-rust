//! How a command ends once the reader of its output is gone (Unix).
//!
//! Rust starts every program with SIGPIPE ignored, so a write to a pipe whose
//! reader closed fails with `EPIPE`, and `println!` panics on that failure:
//! `codegraph search … | head -1` printed "failed printing to stdout" and
//! exited with status 101. A command that writes only to its output, the
//! terminal and files restores the default disposition before it runs, and
//! ends as any Unix filter under `head` does: by SIGPIPE, without a message.
//!
//! A command that also writes to sockets keeps ignoring SIGPIPE, so a peer
//! that goes away stays a write error the command reports or recovers from:
//! `serve` (an MCP session ends on its own once its host stops reading; the
//! daemon and the HTTP server answer many peers), `ui` (an HTTP server),
//! `self-update` (an HTTPS client) and `uninit` (it asks the project's daemon
//! to drain over the daemon socket). Under the default disposition such a
//! write would end the whole process: std passes `MSG_NOSIGNAL` only on a
//! single-buffer socket write, so the vectored writes of hyper and rustls
//! raise SIGPIPE on Linux, and on macOS the daemon socket `interprocess`
//! opens has no `SO_NOSIGPIPE`.

use crate::Command;

/// Restore the default SIGPIPE disposition unless `command` writes to sockets.
///
/// Call it once, before the command writes anything.
pub(crate) fn end_by_sigpipe_unless_writing_to_sockets(command: &Command) {
    if writes_to_sockets(command) {
        return;
    }
    // SAFETY: `signal` only replaces the process's disposition for SIGPIPE.
    // Nothing in this process installed a handler for it (std set SIG_IGN at
    // startup), so no handler is lost, and every process this one starts gets
    // the default disposition from std either way.
    let previous = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    debug_assert_ne!(previous, libc::SIG_ERR, "SIGPIPE is a valid signal");
}

/// Whether `command` writes to sockets as well as to its output and files.
///
/// Every command is listed, so a new one cannot get a disposition by default.
fn writes_to_sockets(command: &Command) -> bool {
    match command {
        Command::Serve { .. }
        | Command::Ui { .. }
        | Command::SelfUpdate { .. }
        | Command::Uninit { .. } => true,
        Command::Init { .. }
        | Command::Index { .. }
        | Command::Sync { .. }
        | Command::Status { .. }
        | Command::Search { .. }
        | Command::Files { .. }
        | Command::Unlock { .. }
        | Command::Callers { .. }
        | Command::Callees { .. }
        | Command::Impact { .. }
        | Command::Implementations { .. }
        | Command::Affected { .. }
        | Command::Check { .. }
        | Command::Cycles { .. }
        | Command::Audit { .. }
        | Command::Export { .. }
        | Command::Explore { .. }
        | Command::Node { .. }
        | Command::Context { .. }
        | Command::Install { .. }
        | Command::Uninstall { .. }
        | Command::Skill { .. }
        | Command::Http { .. }
        | Command::Mcp { .. }
        | Command::Version
        | Command::Completions { .. }
        | Command::PromptHook { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::writes_to_sockets;
    use crate::{Cli, Command};

    fn command(args: &[&str]) -> Command {
        let argv = std::iter::once("codegraph").chain(args.iter().copied());
        Cli::try_parse_from(argv)
            .unwrap_or_else(|err| panic!("parse {args:?}: {err}"))
            .command
    }

    #[test]
    fn the_commands_that_write_to_sockets_keep_ignoring_sigpipe() {
        for args in [
            &["serve", "--mcp"][..],
            &["serve", "--http"],
            &["serve", "--http", "--detach"],
            &["ui"],
            &["self-update", "--check"],
            &["uninit", "--force"],
        ] {
            assert!(writes_to_sockets(&command(args)), "{args:?}");
        }
    }

    #[test]
    fn the_other_commands_end_by_sigpipe() {
        for args in [
            &["search", "add"][..],
            &["explore", "Counter add"],
            &["node", "Counter"],
            &["callers", "add"],
            &["implementations", "Store"],
            &["context", "add a counter"],
            &["files"],
            &["cycles"],
            &["status"],
            &["init"],
            &["index"],
            &["sync"],
            &["export"],
            &["version"],
            &["completions", "bash"],
            &["mcp", "list"],
            &["http", "list"],
            &["prompt-hook"],
        ] {
            assert!(!writes_to_sockets(&command(args)), "{args:?}");
        }
    }
}
