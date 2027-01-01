//! Single `codegraph` CLI binary.
//!
//! This crate owns process bootstrap: load config fail-fast, initialize tracing,
//! keep the `WorkerGuard` alive, then run the requested command. Library crates
//! only emit tracing events.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use affected_filter::AffectedFilter;
use anyhow::{Context, Result, anyhow, bail};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use codegraph_core::config::Config;
use codegraph_core::deprioritize::DeprioritizeMatcher;
use codegraph_core::display::{
    escape_name, escape_node_name, node_name, node_qualified_name, path_readings, unescape_name,
};
use codegraph_core::file_class::is_test_path;
use codegraph_core::generated_header::detect_generated_file;
use codegraph_core::logger::{LoggerConfig, init_logger};
use codegraph_core::root_guard::{self, Refused, RootRefusal};
use codegraph_core::types::{Edge, ExtractionResult, FileRecord, Language, Node, NodeKind};
use codegraph_daemon::{InProcessWriter, READ_ONLY_SESSION_NOTICE, UNPROVEN_RENDEZVOUS_NOTICE};
use codegraph_extract::{ExtractOptions, detect_language_of};
use codegraph_graph::graph::{
    CALL_SITES_SHOWN, CallSiteDirection, GodotReach, GraphTraverser, ImpactBudget, call_site_lines,
    format_call_site_lines, group_definitions,
};
use codegraph_graph::index_health::{FilesMissingSymbols, IndexBuild, LanguageCoverage};
use codegraph_graph::owning_package::{PackageLookup, group_title, listing_title};
use codegraph_graph::query::{SearchOptions, search_nodes};
use codegraph_graph::{segment_match, segments};
use codegraph_mcp::{McpServer, RunUntilAdoption};
use codegraph_resolve::ReferenceResolver;
use codegraph_resolve::module_surface::ModuleSurface;
use codegraph_store::queries::SearchResult;
use codegraph_store::{CorruptReason, ExtractionStatus, IndexLease, SlotOutcome, Store};
use diagnostics::{DiagnosticArgs, DiagnosticRun, IndexTracker};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use line_drift::ChangedOnDisk;
use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

mod affected_filter;
mod auto_init;
mod diagnostics;
mod implementations;
mod installer;
mod line_drift;
mod local_only;
#[cfg(unix)]
mod sigpipe;
mod structural_gate;
mod symbol_targets;

/// musl's allocator serializes threads, so the static Linux release builds got
/// slower as threads were added: a full index of this repository took over two
/// minutes at 32 threads, against 51 s at one. Through mimalloc it takes 8 s.
/// mimalloc asks for transparent huge pages for its own memory; a full index
/// turns them off while it runs ([`HugePagesOff`], W10-07).
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Test-only: the ONE process-wide environment lock for this binary.
///
/// `cargo test` runs every unit test of this binary on threads of a SINGLE
/// process, so `HOME`, `XDG_DATA_HOME`, `USERPROFILE`, … are shared mutable
/// state. Two independent `ENV_LOCK` statics used to live in this file (one per
/// test module) plus a third in `installer::tests`, and because distinct statics
/// do not exclude each other, a test holding "the" lock could still have `HOME`
/// swapped underneath it — which made `install_completions` write into the
/// developer's REAL home directory. Every test in this binary that mutates a
/// process-global env var must therefore go through [`test_env::EnvGuard`].
#[cfg(test)]
pub(crate) mod test_env {
    use std::ffi::{OsStr, OsString};
    use std::sync::{Mutex, MutexGuard};

    /// The single env lock for the whole `codegraph` binary's test suite.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Holds [`ENV_LOCK`] for its whole lifetime, records every variable it
    /// touched, and restores all of them on drop (panic-safe, so a failing
    /// assertion cannot leak a temp `HOME` into the rest of the suite).
    pub(crate) struct EnvGuard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(String, Option<OsString>)>,
        expected: Vec<(String, Option<OsString>)>,
    }

    /// Acquire the process-wide env lock. Poisoning is recovered so one failing
    /// test does not cascade into every other env test.
    pub(crate) fn env_guard() -> EnvGuard {
        EnvGuard {
            _lock: ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
            saved: Vec::new(),
            expected: Vec::new(),
        }
    }

    impl EnvGuard {
        fn remember(&mut self, key: &str) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
        }

        fn expect(&mut self, key: &str, value: Option<OsString>) {
            match self.expected.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => self.expected.push((key.to_string(), value)),
            }
        }

        /// Set `key`, then assert the write is observable — so a stolen variable
        /// is a LOUD failure instead of a silent write to the real `$HOME`.
        pub(crate) fn set(&mut self, key: &str, value: impl AsRef<OsStr>) -> &mut Self {
            let value = value.as_ref().to_os_string();
            self.remember(key);
            // SAFETY: ENV_LOCK is held for this guard's whole lifetime, so no
            // other test thread of this binary reads or writes env concurrently.
            unsafe { std::env::set_var(key, &value) };
            self.expect(key, Some(value));
            self.assert_intact();
            self
        }

        /// Unset `key` and assert it stays unset.
        pub(crate) fn remove(&mut self, key: &str) -> &mut Self {
            self.remember(key);
            // SAFETY: as in `set` — serialized by ENV_LOCK.
            unsafe { std::env::remove_var(key) };
            self.expect(key, None);
            self.assert_intact();
            self
        }

        /// Panic if any variable this guard wrote has changed value since.
        ///
        /// This is the escape detector: if some future test mutates `HOME`
        /// without taking [`ENV_LOCK`], the test that owns the guard fails with
        /// a precise message instead of writing into the real home directory.
        pub(crate) fn assert_intact(&self) {
            for (key, want) in &self.expected {
                assert_eq!(
                    &std::env::var_os(key),
                    want,
                    "env var {key} changed underneath this guard: another test \
                     mutated process-global env without holding the shared lock"
                );
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..).rev() {
                match value {
                    // SAFETY: still holding ENV_LOCK; single-threaded here.
                    Some(v) => unsafe { std::env::set_var(&key, v) },
                    None => unsafe { std::env::remove_var(&key) },
                }
            }
        }
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PARSE_REORDER_WINDOW: usize = 512;
// MSVC executables start with a 1 MiB main-thread stack. Keep CLI growth and
// indexing work independent of that platform default.
const CLI_MAIN_STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() {
    let main_thread = match std::thread::Builder::new()
        .name("codegraph-main".to_string())
        .stack_size(CLI_MAIN_STACK_BYTES)
        .spawn(cli_main)
    {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("CodeGraph startup error: failed to create the CLI thread: {err}");
            std::process::exit(1);
        }
    };

    if let Err(payload) = main_thread.join() {
        std::panic::resume_unwind(payload);
    }
}

fn cli_main() {
    let cli = Cli::parse();
    // A command that writes only to its output and files ends by SIGPIPE once
    // the reader of its output is gone, instead of panicking on `EPIPE`.
    #[cfg(unix)]
    sigpipe::end_by_sigpipe_unless_writing_to_sockets(&cli.command);
    // Process bootstrap has no addressed project yet, so this config is
    // `APP_CONFIG`-or-defaults ONLY and may configure NOTHING but the logger
    // below. Every project operation (index, sync, watch, an MCP request) loads
    // the addressed project's own immutable config from its resolved index root.
    let config = match Config::load_env_or_default(None) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("CodeGraph config error: {err:#}");
            std::process::exit(1);
        }
    };

    // Logs go to STDERR, never stdout: `serve --mcp` owns stdout for the
    // JSON-RPC stream and a single log byte there corrupts the protocol. The
    // detached daemon / HTTP children re-enter this same path and have their
    // stderr redirected to a log file, so their events land there WITH the
    // subscriber's RFC3339 timestamps. `file` stays off — the child fd
    // redirect, not a second rolling file, is the on-disk sink.
    let logger_cfg = LoggerConfig {
        level: effective_log_level(&config.app.log_level),
        stdout: false,
        stderr: true,
        file: false,
        ..Default::default()
    };
    let _guard = match init_logger(&logger_cfg) {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("CodeGraph logger error: {err}");
            std::process::exit(1);
        }
    };

    // How explore answers is read once, here, for every command this process
    // runs: `explore`, `serve` and the daemon (and the prompt hook) hand it to
    // each engine they open, so a daemon's sessions explore as the
    // environment that started the daemon says.
    codegraph_mcp::set_process_explore_settings(codegraph_mcp::ExploreSettings::from_env());

    if let Err(err) = run(cli) {
        eprintln!("Error: {err:#}");
        if let Some(guidance) = index_removal_holder_guidance(&err) {
            eprint!("{guidance}");
        }
        if let Some(guidance) = codegraph_store::wsl_shared_index_guidance(err.as_ref()) {
            eprint!("{guidance}");
        }
        if let Some(guidance) = codegraph_store::sqlite_open_guidance(err.as_ref()) {
            eprint!("{guidance}");
        }
        std::process::exit(auto_init::exit_code(&err));
    }
}

#[derive(Debug, Parser)]
#[command(name = "codegraph")]
#[command(version = VERSION)]
#[command(about = "Code intelligence and knowledge graph for any codebase")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    // Upstream flags/output: upstream bin/codegraph.ts:420-424, 431-470.
    Init {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
        /// Also write project-level MCP config for these agents (csv ids,
        /// `auto`, `all`, `none`). Defaults to `none` (index only). Editors that
        /// launch the server from a non-project CWD (Kiro, Cursor) need this to
        /// get the project's absolute `--path`.
        #[arg(short, long, default_value = "none")]
        target: String,
        /// Accepted for non-interactive bootstrap compatibility. `init` has no
        /// confirmation prompt today, so this is intentionally behavior-neutral.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Keep the index folder out of git entirely: its .gitignore holds a
        /// lone `*`, which ignores the file itself too. Also converts a project
        /// that is already initialized, without indexing it again. A .gitignore
        /// with your own rules, one the repository has committed, or one that
        /// is a link is left as it is, and init says why.
        #[arg(long)]
        local_only: bool,
        #[command(flatten)]
        diagnostics: DiagnosticArgs,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:482-485, 489-527.
    Uninit {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
        #[arg(short, long)]
        force: bool,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:536-540, 545-596.
    Index {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
        #[arg(short, long)]
        force: bool,
        #[arg(short, long)]
        quiet: bool,
        #[arg(short, long)]
        verbose: bool,
        #[command(flatten)]
        diagnostics: DiagnosticArgs,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:605-608, 612-657.
    Sync {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
        #[arg(short, long)]
        quiet: bool,
        #[command(flatten)]
        diagnostics: DiagnosticArgs,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:667-670, 679-738, 743-820.
    Status {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit 1 unless the index is complete: built, current, not being
        /// written or partial, with no pending change, no file missing its
        /// symbols, and symbols from every language expected to yield them.
        #[arg(long)]
        strict: bool,
    },
    // Upstream `query` flags/output shape: upstream bin/codegraph.ts:831-837,
    // 849-887. `search` is the canonical CLI name; `query` stays compatible.
    /// Search indexed symbols by name.
    #[command(visible_alias = "query")]
    Search {
        search: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long, default_value_t = 10)]
        limit: i64,
        #[arg(short, long)]
        kind: Option<String>,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit non-zero when no result is found (default exits 0).
        #[arg(long)]
        strict: bool,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:903-911, 939-1013.
    Files {
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Filter to files under this directory (path prefix).
        #[arg(long, value_name = "DIR")]
        filter: Option<String>,
        /// Filter to files of this language (matches `status` names, e.g. gdscript, godot_scene).
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        #[arg(long)]
        pattern: Option<String>,
        /// Show only test files.
        #[arg(long, overrides_with = "no_tests")]
        tests: bool,
        /// Leave test files out.
        #[arg(long, overrides_with = "tests")]
        no_tests: bool,
        #[arg(long, value_enum, default_value_t = FilesFormat::Tree)]
        format: FilesFormat,
        #[arg(long)]
        max_depth: Option<usize>,
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:1110-1115, 1124-1156.
    Serve {
        /// Project root to pin. Use `-p/--path`; this command does not accept a
        /// positional project path.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(long)]
        mcp: bool,
        #[arg(long = "no-watch")]
        no_watch: bool,
        /// Serve MCP over streamable-HTTP (rmcp) instead of stdio. With `--path`
        /// it pins one already-indexed project; without `--path` it starts a
        /// GLOBAL server where each call carries its own `projectPath`. The
        /// DNS-rebinding host guard is OPEN by default — any `Host` is accepted
        /// (MCP Inspector, Zed, curl connect out of the box). Restrict it by
        /// setting `CODEGRAPH_HTTP_ALLOWED_HOSTS` to a comma list of allowed
        /// hosts (e.g. `localhost,code-server:12025`); a `*` entry (or unset)
        /// means allow all.
        #[arg(long)]
        http: bool,
        /// Address to bind the streamable-HTTP server to (loopback or a real
        /// interface such as `0.0.0.0`). The host guard is OPEN by default; when
        /// restricted via `CODEGRAPH_HTTP_ALLOWED_HOSTS` the loopback defaults
        /// plus this bind authority are always allowed alongside the listed hosts.
        #[arg(long = "http-addr", default_value = "127.0.0.1:8111")]
        http_addr: String,
        /// Run the HTTP MCP server in the BACKGROUND (detached) instead of the
        /// foreground. Only meaningful with `--http`; the parent registers the
        /// server, prints its pid + log path, and exits. Without `--http` this
        /// flag is a hard error.
        #[arg(long)]
        detach: bool,
        /// Accepted so an MCP config written for upstream CodeGraph starts this
        /// server. CodeGraph sends no telemetry, so this flag does nothing.
        #[arg(long = "no-telemetry")]
        no_telemetry: bool,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:1167-1169, 1173-1186.
    Unlock {
        /// Project root. Lifecycle commands accept this as an optional
        /// positional path.
        path: Option<PathBuf>,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:1201-1205, 1219-1267.
    Callers {
        symbol: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit non-zero when no callers are found (default exits 0).
        #[arg(long)]
        strict: bool,
        /// Disambiguate same-named definitions: keep only the one defined in this
        /// file (exact project-relative path or a trailing path suffix).
        #[arg(long, value_name = "FILE")]
        file: Option<String>,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:1280-1284, 1298-1345.
    Callees {
        symbol: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit non-zero when no callees are found (default exits 0).
        #[arg(long)]
        strict: bool,
        /// Disambiguate same-named definitions: keep only the one defined in this
        /// file (exact project-relative path or a trailing path suffix).
        #[arg(long, value_name = "FILE")]
        file: Option<String>,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:1358-1362, 1374-1439.
    Impact {
        symbol: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long, default_value_t = 2)]
        depth: usize,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit non-zero when the symbol is not found (default exits 0).
        #[arg(long)]
        strict: bool,
        /// Disambiguate same-named definitions: keep only the one defined in this
        /// file (exact project-relative path or a trailing path suffix).
        #[arg(long, value_name = "FILE")]
        file: Option<String>,
    },
    // Upstream flags/output shape: upstream src/bin/codegraph.ts:2891-2992 (v1.6.4).
    /// List the types that implement or extend a trait, interface or class
    Implementations {
        symbol: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Disambiguate same-named definitions: keep only the one defined in this
        /// file (exact project-relative path or a trailing path suffix).
        #[arg(long, value_name = "FILE")]
        file: Option<String>,
        /// Levels of subtypes to list, 1-6 (1: direct implementors only).
        #[arg(short, long, default_value_t = 1)]
        depth: usize,
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    // Upstream flags/output shape: upstream bin/codegraph.ts:1462-1469, 1479-1582.
    Affected {
        files: Vec<String>,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long, default_value_t = 5)]
        depth: usize,
        /// Glob for the files that count as tests (affectedTests; it does NOT
        /// filter affectedFiles), matched against the whole path: `*_test.go`
        /// matches the file name at any depth, `e2e/*.spec.ts` that folder at
        /// any depth, `/tests/**/*.py` from the project root only, and
        /// `tests/` everything under the folder.
        #[arg(short, long, value_name = "GLOB")]
        filter: Option<String>,
        /// Also follow links across a process boundary: a client's HTTP call
        /// to its server's route and a socket event between a client and its
        /// server. Without it the walk stops there, since a test on the
        /// other side mocks that boundary.
        #[arg(long)]
        cross_tier: bool,
    },
    // New analysis surface (not in the v1.0.1 pin): forward file-dependency
    // cycle detection. Ports `findCircularDependencies`
    // (upstream graph/queries.ts:225-263).
    Check {
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    /// List circular imports between files (exits 1 when there are any)
    ///
    /// Each group is a set of files that all import each other, directly or
    /// through others; only imports count. Exits 1 when there is a group, so
    /// `codegraph cycles || exit 1` works as a pre-commit or CI check.
    Cycles {
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Output as JSON: `{count, cycles}`, every file of every group.
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    /// Read-only Godot resource audit: orphan resources, dangling references,
    /// and reverse-dependency impact. Computed from the existing graph + disk
    /// checks; adds no extraction and is separate from `check`.
    Audit {
        /// Project root (use `-p/--path`; NOT a result filter — use
        /// `--include`/`--exclude` to narrow).
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Report `.tres`/`.tscn` resources nothing references.
        #[arg(long)]
        orphans: bool,
        /// Report path references whose target is missing on disk.
        #[arg(long)]
        dangling: bool,
        /// Report what references the given changed resource/script path.
        #[arg(long, value_name = "PATH")]
        impact: Option<String>,
        /// With --impact: emit a derived load/open plan (loadScripts/loadResources/openScenes/reasons).
        #[arg(long = "verify-plan", requires = "impact")]
        verify_plan: bool,
        /// Keep only results whose path is under this prefix (repeatable).
        #[arg(long, value_name = "PREFIX")]
        include: Vec<String>,
        /// Drop results whose path is under this prefix, e.g. addons/ (repeatable).
        #[arg(long, value_name = "PREFIX")]
        exclude: Vec<String>,
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    Export {
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short = 'o', long = "out")]
        out: Option<PathBuf>,
        #[arg(long = "no-centrality")]
        no_centrality: bool,
    },
    /// Explore an area of the codebase (the shell equivalent of the MCP
    /// `codegraph_explore` tool). Runs the SAME deterministic engine and prints
    /// the same output — relevant symbols' verbatim source grouped by file plus
    /// the call paths between them. NO LLM.
    Explore {
        /// Symbol names or a natural-language question to explore.
        query: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Max number of files to include source from (clamped 1..=20).
        #[arg(long = "max-files")]
        max_files: Option<usize>,
        #[arg(short = 'j', long = "json")]
        json: bool,
    },
    /// Read one symbol or file (the shell equivalent of the MCP `codegraph_node`
    /// tool). Runs the SAME engine: for a symbol it prints its source plus the
    /// caller/callee trail; for a file it prints the line-numbered source plus
    /// which files depend on it. NO LLM.
    Node {
        /// A symbol name, exact node ID (for example from `search --json`), or
        /// a file path/basename to read.
        target: String,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument.
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Pin an overloaded SYMBOL to the definition in this file (path or
        /// basename). Its source body is returned, like the unpinned form.
        #[arg(short = 'f', long = "file")]
        file: Option<String>,
        /// Symbol mode: return just the file's symbol map instead of source.
        #[arg(long = "symbols-only")]
        symbols_only: bool,
        #[arg(short = 'j', long = "json")]
        json: bool,
        /// Exit non-zero when the symbol/file is not found (default exits 0).
        #[arg(long)]
        strict: bool,
    },
    // Upstream flags/output: upstream bin/codegraph.ts b635dd46 1421-1478.
    /// Build context for a task: relevant symbols, relationships, and code
    /// blocks, as Markdown or JSON. Its entry points come from the same
    /// deterministic search as `explore`. NO LLM.
    Context {
        /// The task, in words; they are joined with spaces.
        #[arg(required = true, value_name = "TASK")]
        task: Vec<String>,
        /// Project root. Query commands require `-p/--path`; do not append the
        /// project as another positional argument (it would join the task).
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Output format: markdown or json
        #[arg(short = 'f', long, default_value = "markdown", value_name = "FORMAT")]
        format: String,
        /// Maximum number of symbols to include
        #[arg(
            short = 'n',
            long = "max-nodes",
            value_name = "NUMBER",
            allow_hyphen_values = true
        )]
        max_nodes: Option<String>,
        /// Omit code blocks (structure only)
        #[arg(long = "no-code")]
        no_code: bool,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:1864-1870, 1871-1920.
    // `--global`/`--local` are convenience aliases for `--location` (task spec).
    Install {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
        #[arg(short, long)]
        yes: bool,
        /// After a successful agent install, initialize the current project.
        #[arg(short = 'i', long = "init")]
        init: bool,
        #[arg(long = "no-permissions")]
        no_permissions: bool,
        #[arg(long = "prompt-hook")]
        prompt_hook: bool,
        #[arg(long = "print-config")]
        print_config: Option<String>,
    },
    // Upstream flags/output: upstream bin/codegraph.ts:1931-1935, 1936-1956.
    Uninstall {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
        #[arg(short, long)]
        yes: bool,
    },
    /// Manage the embedded CodeGraph agent skill (install/update/uninstall/status).
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Manage background HTTP MCP servers started with `serve --http --detach`.
    Http {
        #[command(subcommand)]
        action: HttpAction,
    },
    /// Inspect the foreground stdio MCP processes started by `serve --mcp`.
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Open the CodeGraph viewer in your browser — read your indexed project as a graph.
    #[command(visible_alias = "web", after_help = UI_AFTER_HELP)]
    Ui {
        /// The indexed project to read (default: the one you're standing in).
        path: Option<PathBuf>,
        /// Port to listen on (default: 4747, or the next free one).
        #[arg(long, value_name = "NUMBER")]
        port: Option<String>,
        /// Address to listen on (default: 127.0.0.1; 0.0.0.0 or :: for every interface).
        #[arg(long, value_name = "ADDRESS")]
        host: Option<String>,
        /// A host name clients reach the viewer by, with an optional :port; repeat for more.
        #[arg(long = "allowed-host", value_name = "HOST[:PORT]")]
        allowed_host: Vec<String>,
        /// Who may show the viewer in a frame: 'self', 'none' (the default) or an http(s) origin; repeat for more.
        #[arg(long = "frame-ancestors", value_name = "SOURCE")]
        frame_ancestors: Vec<String>,
        /// Whether requests need the printed token (default: token unless the viewer is on loopback with no --allowed-host or --frame-ancestors).
        #[arg(long, value_enum)]
        auth: Option<UiAuth>,
        /// Open the browser even when the URL carries a token.
        #[arg(long, conflicts_with = "no_open")]
        open: bool,
        /// Print the URL instead of opening a browser.
        #[arg(long = "no-open")]
        no_open: bool,
        /// Refuse every write — saved trails can be opened but not saved or deleted.
        #[arg(long = "read-only")]
        read_only: bool,
    },
    /// Print the codegraph version.
    Version,
    /// Generate shell completion scripts (bash, zsh, fish, powershell, elvish).
    Completions {
        shell: Shell,
        /// Install the script to the shell's completion location instead of printing it.
        #[arg(long)]
        install: bool,
    },
    /// Update codegraph in place to the latest GitHub release.
    SelfUpdate {
        /// Check for a newer release without installing it.
        #[arg(long)]
        check: bool,
        /// Reinstall even if already on the latest version.
        #[arg(long)]
        force: bool,
        /// Update to a specific version tag (e.g. v0.2.0) instead of latest.
        #[arg(long)]
        tag: Option<String>,
    },
    /// Emit deterministic `codegraph_explore` output for a query (NO LLM). Query
    /// from `--query`/positional or stdin; project is the nearest `.codegraph/`.
    #[command(hide = true)]
    PromptHook {
        #[arg(short, long)]
        path: Option<PathBuf>,
        #[arg(short, long)]
        query: Option<String>,
        #[arg(value_name = "QUERY")]
        query_positional: Option<String>,
    },
}

/// `codegraph ui --auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum UiAuth {
    /// Every request needs the token the printed URL carries.
    Token,
    /// No token, to anyone who can reach the address; the viewer is read-only.
    None,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FilesFormat {
    Tree,
    Flat,
    Grouped,
    Package,
}

#[derive(Debug, Subcommand)]
enum SkillAction {
    /// Install the embedded CodeGraph skill into the agent's skill directory.
    Install {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
        #[arg(short, long)]
        yes: bool,
    },
    /// Refresh the installed skill and marker-managed agent instructions.
    ///
    /// Use --force to overwrite local edits to SKILL.md; user text outside the
    /// managed instructions markers is always preserved.
    Update {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
        #[arg(long)]
        force: bool,
        /// Show a unified installed-versus-embedded diff before writing.
        #[arg(long)]
        diff: bool,
        /// Preview skill and managed-instructions changes without writing files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the installed CodeGraph skill.
    Uninstall {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
        #[arg(short, long)]
        yes: bool,
    },
    /// Report installed-skill status per agent.
    Status {
        #[arg(short, long)]
        target: Option<String>,
        #[arg(short, long)]
        location: Option<String>,
        #[arg(long, conflicts_with_all = ["local", "location"])]
        global: bool,
        #[arg(long, conflicts_with = "location")]
        local: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HttpAction {
    /// List all running background HTTP MCP servers.
    List,
    /// Show status for one HTTP MCP server (by addr) or all when omitted.
    Status { addr: Option<String> },
    /// Stop the background HTTP MCP server bound to `addr`.
    Stop { addr: String },
}

/// Deliberately a single-variant enum: by decision A of the rev55 plan `stop` is
/// absent this round (a PID-keyed entry whose pid was reused would let us
/// terminate an innocent process), and the enum shape leaves room to add it once
/// process instance identity can be proven portably.
#[derive(Debug, Subcommand)]
enum McpAction {
    /// List the running foreground stdio MCP processes (`serve --mcp`).
    List {
        /// Emit machine-readable JSON instead of the table.
        #[arg(long)]
        json: bool,
    },
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Init {
            path,
            target,
            yes,
            local_only,
            diagnostics,
        } => cmd_init(path, &target, yes, local_only, diagnostics),
        Command::Uninit { path, force } => cmd_uninit(path, force),
        Command::Index {
            path,
            force,
            quiet,
            verbose,
            diagnostics,
        } => cmd_index(path, force, quiet, verbose, diagnostics),
        Command::Sync {
            path,
            quiet,
            diagnostics,
        } => cmd_sync(path, quiet, diagnostics),
        Command::Status { path, json, strict } => {
            let incomplete = cmd_status(path, json)?;
            if strict && !incomplete.is_empty() {
                bail!(
                    "codegraph status --strict: the index is not complete: {}",
                    incomplete.join("; ")
                );
            }
            Ok(())
        }
        Command::Search {
            search,
            path,
            limit,
            kind,
            json,
            strict,
        } => cmd_search(search, path, limit, kind, json, strict),
        Command::Files {
            path,
            filter,
            language,
            pattern,
            tests,
            no_tests,
            format,
            max_depth,
            json,
        } => {
            let filters = FilesFilters {
                filter,
                language,
                pattern,
                // `overrides_with` leaves only the last of the two set.
                tests: (tests || no_tests).then_some(tests),
            };
            cmd_files(path, filters, format, max_depth, json)
        }
        Command::Serve {
            path,
            mcp,
            no_watch,
            http,
            http_addr,
            detach,
            // Nothing to turn off: CodeGraph sends no telemetry.
            no_telemetry: _,
        } => cmd_serve(path, mcp, no_watch, http, http_addr, detach),
        Command::Unlock { path } => cmd_unlock(path),
        Command::Callers {
            symbol,
            path,
            limit,
            json,
            strict,
            file,
        } => cmd_callers(symbol, path, limit, json, strict, file),
        Command::Callees {
            symbol,
            path,
            limit,
            json,
            strict,
            file,
        } => cmd_callees(symbol, path, limit, json, strict, file),
        Command::Impact {
            symbol,
            path,
            depth,
            json,
            strict,
            file,
        } => cmd_impact(symbol, path, depth, json, strict, file),
        Command::Implementations {
            symbol,
            path,
            file,
            depth,
            json,
        } => implementations::cmd_implementations(symbol, path, file, depth, json),
        Command::Affected {
            files,
            path,
            depth,
            filter,
            cross_tier,
        } => cmd_affected(files, path, depth, filter, cross_tier),
        Command::Check { path, json } => cmd_check(path, json),
        Command::Cycles { path, json } => {
            if cmd_cycles(path, json)? {
                // Circular imports are the command's finding, not an error:
                // exit 1 with the whole report on stdout and nothing on stderr.
                std::io::stdout().flush()?;
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Audit {
            path,
            orphans,
            dangling,
            impact,
            verify_plan,
            include,
            exclude,
            json,
        } => cmd_audit(AuditArgs {
            path,
            orphans,
            dangling,
            impact,
            verify_plan,
            include,
            exclude,
            json_output: json,
        }),
        Command::Export {
            path,
            out,
            no_centrality,
        } => cmd_export(path, out, no_centrality),
        Command::Explore {
            query,
            path,
            max_files,
            json,
        } => cmd_explore(query, path, max_files, json),
        Command::Node {
            target,
            path,
            file,
            symbols_only,
            json,
            strict,
        } => cmd_node(target, path, file, symbols_only, json, strict),
        Command::Context {
            task,
            path,
            format,
            max_nodes,
            no_code,
        } => cmd_context(&task, path, &format, max_nodes.as_deref(), no_code),
        Command::Install {
            target,
            location,
            global,
            local,
            yes,
            init,
            no_permissions,
            prompt_hook,
            print_config,
        } => {
            let print_only = print_config.is_some();
            installer::run_install(installer::InstallArgs {
                target,
                location: location_flag(location, global, local),
                yes,
                permissions: if no_permissions { Some(false) } else { None },
                front_load_hook: prompt_hook,
                print_config,
            })?;
            if init && !print_only {
                cmd_init(None, "none", yes, false, DiagnosticArgs::default())?;
            }
            Ok(())
        }
        Command::Uninstall {
            target,
            location,
            global,
            local,
            yes,
        } => installer::run_uninstall(installer::UninstallArgs {
            target,
            location: location_flag(location, global, local),
            yes,
        }),
        Command::Skill { action } => match action {
            SkillAction::Install {
                target,
                location,
                global,
                local,
                yes,
            } => installer::run_skill_install(installer::SkillArgs {
                target,
                location: location_flag(location, global, local),
                yes,
                force: false,
                show_diff: false,
                dry_run: false,
            }),
            SkillAction::Update {
                target,
                location,
                global,
                local,
                force,
                diff,
                dry_run,
            } => installer::run_skill_update(installer::SkillArgs {
                target,
                location: location_flag(location, global, local),
                yes: false,
                force,
                show_diff: diff,
                dry_run,
            }),
            SkillAction::Uninstall {
                target,
                location,
                global,
                local,
                yes,
            } => installer::run_skill_uninstall(installer::SkillArgs {
                target,
                location: location_flag(location, global, local),
                yes,
                force: false,
                show_diff: false,
                dry_run: false,
            }),
            SkillAction::Status {
                target,
                location,
                global,
                local,
            } => installer::run_skill_status(installer::SkillArgs {
                target,
                location: location_flag(location, global, local),
                yes: false,
                force: false,
                show_diff: false,
                dry_run: false,
            }),
        },
        Command::Http { action } => match action {
            HttpAction::List => cmd_http_list(),
            HttpAction::Status { addr } => cmd_http_status(addr),
            HttpAction::Stop { addr } => cmd_http_stop(&addr),
        },
        Command::Mcp { action } => match action {
            McpAction::List { json } => cmd_mcp_list(json),
        },
        Command::Ui {
            path,
            port,
            host,
            allowed_host,
            frame_ancestors,
            auth,
            open,
            no_open,
            read_only,
        } => cmd_ui(UiArgs {
            path,
            port,
            host,
            allowed_host,
            frame_ancestors,
            auth,
            open,
            no_open,
            read_only,
        }),
        Command::Version => {
            println!("codegraph {VERSION}");
            Ok(())
        }
        Command::Completions { shell, install } => {
            if install {
                install_completions(shell)
            } else {
                let mut cmd = Cli::command();
                generate(shell, &mut cmd, "codegraph", &mut io::stdout());
                Ok(())
            }
        }
        Command::SelfUpdate { check, force, tag } => cmd_self_update(check, force, tag),
        Command::PromptHook {
            path,
            query,
            query_positional,
        } => cmd_prompt_hook(path, query.or(query_positional)),
    }
}

/// Fold the `--global`/`--local` convenience flags into a `--location` string.
fn location_flag(location: Option<String>, global: bool, local: bool) -> Option<String> {
    if let Some(loc) = location {
        return Some(loc);
    }
    if global {
        return Some("global".to_string());
    }
    if local {
        return Some("local".to_string());
    }
    None
}

fn generate_completion_bytes(shell: Shell) -> Result<Vec<u8>> {
    const COMPLETION_STACK_BYTES: usize = 8 * 1024 * 1024;

    std::thread::Builder::new()
        .name("codegraph-completions".to_string())
        .stack_size(COMPLETION_STACK_BYTES)
        .spawn(move || {
            let mut cmd = Cli::command();
            let mut buf = Vec::new();
            generate(shell, &mut cmd, "codegraph", &mut buf);
            buf
        })
        .context("failed to start completion generator")?
        .join()
        .map_err(|_| anyhow!("completion generator thread panicked"))
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> Result<PathBuf> {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .ok_or_else(|| anyhow!("cannot resolve home directory (HOME/USERPROFILE unset)"))
}

fn write_completion_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating completion directory {}", parent.display()))?;
    }
    fs::write(path, bytes)
        .with_context(|| format!("writing completion script {}", path.display()))?;
    Ok(())
}

fn completion_target(shell: Shell) -> Result<PathBuf> {
    Ok(match shell {
        Shell::Bash => {
            let base = env_path("XDG_DATA_HOME")
                .unwrap_or_else(|| home_dir().unwrap_or_default().join(".local/share"));
            base.join("bash-completion/completions/codegraph")
        }
        Shell::Zsh => home_dir()?.join(".zfunc/_codegraph"),
        Shell::Fish => home_dir()?.join(".config/fish/completions/codegraph.fish"),
        Shell::PowerShell => {
            let base = env_path("LOCALAPPDATA")
                .unwrap_or_else(|| home_dir().unwrap_or_default().join(".local/share"));
            base.join("codegraph/completion.ps1")
        }
        Shell::Elvish => home_dir()?.join(".config/codegraph/completion.elv"),
        _ => bail!("unsupported shell for --install"),
    })
}

fn powershell_profile_path() -> Result<PathBuf> {
    if let Some(p) = env_path("CODEGRAPH_PS_PROFILE") {
        return Ok(p);
    }
    let user = env_path("USERPROFILE")
        .or_else(|| env_path("HOME"))
        .ok_or_else(|| {
            anyhow!(
                "cannot resolve PowerShell profile (set CODEGRAPH_PS_PROFILE, USERPROFILE, or HOME)"
            )
        })?;
    Ok(user.join("Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1"))
}

fn append_dot_source_once(profile: &Path, script: &Path) -> Result<bool> {
    let line = format!(". \"{}\"", script.display());
    let existing = fs::read_to_string(profile).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(false);
    }
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating profile directory {}", parent.display()))?;
    }
    let mut prefix = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        prefix.push('\n');
    }
    fs::write(profile, format!("{existing}{prefix}{line}\n"))
        .with_context(|| format!("appending dot-source line to {}", profile.display()))?;
    Ok(true)
}

fn install_completions(shell: Shell) -> Result<()> {
    let target = completion_target(shell)?;
    let bytes = generate_completion_bytes(shell)?;
    write_completion_file(&target, &bytes)?;
    println!("Installed {shell} completions to {}", target.display());

    match shell {
        // PowerShell's `using namespace` header is legal only at file start, so write a separate file and dot-source it (never append inline to $PROFILE).
        Shell::PowerShell => {
            let profile = powershell_profile_path()?;
            let added = append_dot_source_once(&profile, &target)?;
            if added {
                println!("Added dot-source line to {}", profile.display());
            } else {
                println!(
                    "Profile already sources the completion script: {}",
                    profile.display()
                );
            }
            println!("Restart your shell (or run `. $PROFILE`) to load completions.");
            println!(
                "Press Ctrl+Space to trigger menu completion (Set-PSReadLineKeyHandler -Key Tab -Function MenuComplete)."
            );
        }
        Shell::Zsh => {
            println!(
                "Add `fpath+=~/.zfunc` before `compinit` in your ~/.zshrc if it is not already there."
            );
            println!("Restart your shell to load completions.");
        }
        Shell::Elvish => {
            println!(
                "Add `eval (slurp < {})` to your ~/.config/elvish/rc.elv to load completions.",
                target.display()
            );
        }
        _ => {
            println!("Restart your shell to load completions.");
        }
    }
    Ok(())
}

/// Format the GitHub release tag to target from a release's bare semver.
///
/// `self_update`'s `Release.version` (from `get_latest_release()`) is the bare
/// semver with NO leading `v` (e.g. `0.15.0`), but this repo tags releases as
/// `v{semver}` (e.g. `v0.15.0`), and `target_version_tag` must match the tag
/// exactly. This bridges the two and is idempotent on an already-`v`-prefixed
/// input so it's safe regardless of which form the backend hands us.
fn latest_update_tag(latest_version: &str) -> String {
    let bare = latest_version.strip_prefix('v').unwrap_or(latest_version);
    format!("v{bare}")
}

/// Decide whether `self-update` should skip the download/replace flow because
/// the running binary is already current.
///
/// Returns `true` (skip, print "up to date", do NOT prompt/download) only when:
/// no explicit `--tag` was given, `--force` was not passed, and `latest` is not
/// a greater semver than `current`. An explicit tag or `--force` always proceeds
/// (returns `false`), and a genuinely newer release also proceeds.
fn should_skip_update(current: &str, latest: &str, force: bool, has_explicit_tag: bool) -> bool {
    if force || has_explicit_tag {
        return false;
    }
    !self_update::version::bump_is_greater(current, latest).unwrap_or(false)
}

/// Resolve a GitHub API token via injected env-getter: `GITHUB_TOKEN` then
/// `GH_TOKEN` (the `gh` CLI convention). Empty/whitespace values are rejected so
/// `GITHUB_TOKEN=` sends no broken auth header; `None` preserves anonymous mode.
/// Getter is injected (not `std::env` directly) to stay testable without
/// `set_var`, which is unsafe in edition 2024.
fn resolve_github_token(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Some(value) = get(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Actionable hint appended on any GitHub-API failure. A 403 is almost always
/// rate-limit exhaustion; we always surface this (rather than fragile-parsing
/// the status out of the error string) so the user learns the exact remedy.
fn self_update_rate_limit_hint() -> &'static str {
    "if this is a GitHub API rate limit, authenticate with:\n  GITHUB_TOKEN=$(gh auth token) codegraph self-update"
}

/// The newest release's version in a `get_latest_release` listing (self_update
/// 1.x returns the listing, newest first, where 0.x returned the release).
fn newest_release_version(releases: &self_update::Releases) -> Result<String> {
    releases
        .latest()
        .map(|release| release.version().to_string())
        .context("the GitHub release listing holds no release")
}

/// The `self-update` GitHub backend before the per-run choices (confirmation,
/// release tag). It installs only an archive that matches its entry in the
/// release's `SHA256SUMS` and the digest GitHub records for it, if any; a
/// release without `SHA256SUMS`, or without an entry for the archive, fails.
/// `api_base` replaces `https://api.github.com` and `token` authenticates
/// every request. The command passes `None` and [`resolve_github_token`]'s
/// result; tests point `api_base` at a loopback release and pass no token, so
/// no token comes from the process environment.
fn self_update_builder(
    api_base: Option<&str>,
    token: Option<&str>,
) -> self_update::backends::github::UpdateBuilder {
    let mut builder = self_update::backends::github::Update::configure();
    builder
        .repo_owner("sunerpy")
        .repo_name("codegraph-rust")
        .bin_name("codegraph")
        .current_version(self_update::cargo_crate_version!())
        .checksum_from_asset("SHA256SUMS")
        .verify_release_digest(true)
        .show_download_progress(true);
    if let Some(api_base) = api_base {
        builder.api_base_url(api_base);
    }
    // Auth all builders uniformly (self_update ignores GITHUB_TOKEN/GH_TOKEN).
    if let Some(token) = token {
        builder.auth_token(token);
    }
    builder
}

/// What `self-update` reports when the install fails. A checksum failure (the
/// release has no `SHA256SUMS` asset or no entry in it for the archive, or the
/// archive differs from that entry or from GitHub's digest for it) names
/// `SHA256SUMS` and refuses the install; any other failure keeps the
/// rate-limit hint.
fn self_update_install_error(error: self_update::Error) -> anyhow::Error {
    let context = match &error {
        self_update::Error::ChecksumSourceInvalid { .. } => {
            "no SHA256SUMS digest for the release archive; refusing an unverified install"
                .to_owned()
        }
        self_update::Error::ChecksumMismatch { .. } => {
            "the release archive does not match its SHA256SUMS entry or GitHub digest; \
             refusing a corrupted or tampered archive"
                .to_owned()
        }
        _ => format!(
            "performing the self-update\n\nhint: {}",
            self_update_rate_limit_hint()
        ),
    };
    anyhow::Error::new(error).context(context)
}

fn cmd_self_update(check: bool, force: bool, tag: Option<String>) -> Result<()> {
    use self_update::cargo_crate_version;

    let configure = || {
        let token = resolve_github_token(|k| std::env::var(k).ok());
        let mut builder = self_update_builder(None, token.as_deref());
        builder.no_confirm(force);
        builder
    };

    // `--check`: just report whether a newer release exists, never install.
    if check {
        let updater = configure()
            .build()
            .context("configuring the self-update backend")?;
        let latest = updater.get_latest_release().with_context(|| {
            format!(
                "querying the latest GitHub release\n\nhint: {}",
                self_update_rate_limit_hint()
            )
        })?;
        let latest = newest_release_version(&latest)?;
        let current = cargo_crate_version!();
        if self_update::version::bump_is_greater(current, &latest).unwrap_or(false) {
            println!("codegraph {current} -> {latest} available");
            println!("run `codegraph self-update` to install it");
        } else {
            println!("codegraph {current} is up to date");
        }
        return Ok(());
    }

    // Resolve the tag to install. With an explicit `--tag` we honor it verbatim.
    //
    // Without `--tag` we must resolve the LATEST release ourselves and pin it via
    // `target_version_tag`. Otherwise `self_update`'s no-target path filters
    // releases by semver-compatibility and installs the *first compatible* one,
    // which on a 0.x line advances a single minor per run (e.g. 0.5.2 -> 0.5.3,
    // then 0.5.3 -> 0.14.0) instead of jumping straight to newest. Pinning the
    // latest tag bypasses that stepping so one run lands on the newest release.
    let target_tag = match tag {
        Some(t) => t,
        None => {
            let probe = configure()
                .build()
                .context("configuring the self-update backend")?;
            let latest = probe.get_latest_release().with_context(|| {
                format!(
                    "querying the latest GitHub release\n\nhint: {}",
                    self_update_rate_limit_hint()
                )
            })?;
            let latest = newest_release_version(&latest)?;
            let current = cargo_crate_version!();
            if should_skip_update(current, &latest, force, false) {
                println!("codegraph {current} is already up to date");
                return Ok(());
            }
            latest_update_tag(&latest)
        }
    };

    let mut builder = configure();
    builder.release_tag(target_tag.as_str());
    let updater = builder
        .build()
        .context("configuring the self-update backend")?;

    let status = updater.update().map_err(self_update_install_error)?;
    if status.is_updated() {
        println!("Updated codegraph to {}", status.version());
    } else {
        println!("codegraph {} is already up to date", status.version());
    }
    Ok(())
}

/// Claude Code's documented inline hook-output limit (#1694). Larger output is
/// persisted to a file and the model sees only a short preview.
const CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT: usize = 10_000;

/// Maximum UTF-8 bytes of HIGH-tier Explore text placed inside the hook wrapper.
/// 9,000 leaves headroom for the wrapper and truncation notice while staying
/// below [`CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT`].
const PROMPT_HOOK_MAX_INJECT: usize = 9_000;
const _: () = assert!(PROMPT_HOOK_MAX_INJECT < CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT);

fn cap_prompt_hook_injection(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() <= PROMPT_HOOK_MAX_INJECT {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut cut = PROMPT_HOOK_MAX_INJECT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    std::borrow::Cow::Owned(format!(
        "{}\n\u{2026}(truncated; call codegraph_explore for the rest)",
        &text[..cut]
    ))
}

/// Host-generated task completion messages arrive through the same hook channel
/// as typed prompts (#1832). The whole prompt must be that envelope — opened at
/// its first non-whitespace content and closed at its last — so a question
/// typed after the notification, or one that merely mentions the tag, is still
/// a prompt (upstream v1.6.1 `isTaskNotification`).
fn is_task_notification_wrapper(prompt: &str) -> bool {
    let trimmed = prompt.trim_matches(char::is_whitespace);
    trimmed.starts_with("<task-notification>") && trimmed.ends_with("</task-notification>")
}

/// Claude Code hands a subagent's report back to the parent session as a
/// `<agent-message from="…">…</agent-message>` prompt, which the hook receives
/// too (#2184). Same rule as [`is_task_notification_wrapper`]: only a prompt
/// that is entirely that envelope, its opening tag bare or followed by
/// whitespace and attributes, is skipped (upstream v1.6.2 `isAgentMessage`).
fn is_agent_message_wrapper(prompt: &str) -> bool {
    is_whole_envelope(prompt, "agent-message")
}

/// A message another local Claude Code session sends to this one arrives as a
/// `<cross-session-message from="…">…</cross-session-message>` prompt, which
/// the hook receives too (upstream #2798). Same rule as
/// [`is_agent_message_wrapper`]: only a prompt that is entirely that envelope
/// is skipped.
fn is_cross_session_message_wrapper(prompt: &str) -> bool {
    is_whole_envelope(prompt, "cross-session-message")
}

/// Whether `prompt`, past leading and trailing whitespace, is entirely one
/// `<tag …>…</tag>` envelope whose opening tag is bare or followed by
/// whitespace and attributes.
fn is_whole_envelope(prompt: &str, tag: &str) -> bool {
    let trimmed = prompt.trim_matches(char::is_whitespace);
    let Some(rest) = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_prefix(tag))
    else {
        return false;
    };
    let Some(open_end) = rest.find('>') else {
        return false;
    };
    let attributes = &rest[..open_end];
    (attributes.is_empty() || attributes.starts_with(char::is_whitespace))
        && rest[open_end + 1..].ends_with(&format!("</{tag}>"))
}

/// The opening of a block of host status Claude Code's desktop app puts in
/// front of the prompt it submits.
const SYSTEM_REMINDER_OPEN: &str = "<system-reminder";
/// The closing tag of that block.
const SYSTEM_REMINDER_CLOSE: &str = "</system-reminder>";

/// The prompt the user typed, without the `<system-reminder>…</system-reminder>`
/// blocks Claude Code's desktop app puts in front of it, such as which other
/// local sessions are linked (upstream #2798). The hook receives them as part
/// of the prompt, but they are the host's status, not the user's words: gated
/// and explored on, they made a bare "yes" inject context about the reminder,
/// and they hid a task notification, a subagent hand-back or another session's
/// message behind them from the envelope checks.
///
/// Every complete block (an opening tag that is bare or followed by whitespace
/// and attributes holding no `<` or `>`, through the next closing tag) gives
/// way to a line break, and the rest is trimmed. A `<system-reminder>` the user
/// only mentions, with no closing tag after it, stays. Only the text up to the
/// last closing tag can hold a complete block, and an attribute run stops at
/// the next `<`, so the scan stays linear however many tags a pasted prompt
/// leaves open.
fn strip_system_reminders(prompt: &str) -> std::borrow::Cow<'_, str> {
    let Some(last_close) = prompt.rfind(SYSTEM_REMINDER_CLOSE) else {
        return std::borrow::Cow::Borrowed(prompt.trim());
    };
    let head_end = last_close + SYSTEM_REMINDER_CLOSE.len();
    let mut kept = String::with_capacity(prompt.len());
    let mut rest = &prompt[..head_end];
    while let Some(open) = rest.find(SYSTEM_REMINDER_OPEN) {
        let after_name = &rest[open + SYSTEM_REMINDER_OPEN.len()..];
        let block_end = system_reminder_tag_len(after_name).and_then(|tag_len| {
            after_name[tag_len..]
                .find(SYSTEM_REMINDER_CLOSE)
                .map(|close| tag_len + close + SYSTEM_REMINDER_CLOSE.len())
        });
        match block_end {
            Some(end) => {
                kept.push_str(&rest[..open]);
                kept.push('\n');
                rest = &after_name[end..];
            }
            // `<system-reminders>`, an opening tag another `<` breaks, or
            // one no closing tag follows: the user's text, kept.
            None => {
                kept.push_str(&rest[..open + SYSTEM_REMINDER_OPEN.len()]);
                rest = after_name;
            }
        }
    }
    kept.push_str(rest);
    kept.push_str(&prompt[head_end..]);
    std::borrow::Cow::Owned(kept.trim().to_owned())
}

/// How much of `after_name`, the text right after a `<system-reminder` tag
/// name, the rest of the opening tag takes: a `>` at once, or whitespace and
/// attributes up to the first `>`. `None` when it is no opening tag, as when a
/// `<` comes before that `>`.
fn system_reminder_tag_len(after_name: &str) -> Option<usize> {
    if after_name.starts_with('>') {
        return Some(1);
    }
    if !after_name.starts_with(char::is_whitespace) {
        return None;
    }
    let end = after_name.find(['<', '>'])?;
    after_name[end..].starts_with('>').then_some(end + 1)
}

/// `codegraph prompt-hook` — the Claude `UserPromptSubmit` hook entry point,
/// now a confidence-tiered gate (upstream #1126 + #1136, telemetry EXCLUDED):
///
/// - HIGH — a structural keyword (any of ~29 covered languages) OR a code-shaped
///   token verified in the index → full `codegraph_explore` injection.
/// - MEDIUM — no keyword/token, but prose words match indexed symbol-name
///   segments → a short symbol-pointer hint; the agent writes the explore query.
/// - silent — nothing verified → zero-cost no-op.
///
/// Input: an explicit `--query`/positional arg (raw-string path) wins; else
/// stdin that is JSON is the `{prompt,cwd}` payload, of which only a string
/// `prompt` is the query (none when it is empty or blank, of another type or
/// missing, or when the JSON is not an object) and only a string `cwd` is
/// read, and only stdin that is not JSON is the literal query. Either way the
/// desktop app's `<system-reminder>` blocks are removed first
/// ([`strip_system_reminders`]), and a prompt that is then empty, or entirely
/// a host envelope (a task notification, a subagent hand-back, another
/// session's message), gets nothing. Project resolution: payload `.cwd` →
/// `--path` → cwd; a system or credential folder gets nothing
/// ([`prompt_hook_project`]), and so does an index another process is writing
/// once the hook has waited [`STATUS_LEASE_TIMEOUT`] for its lease. Honors the
/// `CODEGRAPH_NO_PROMPT_HOOK`/`CODEGRAPH_PROMPT_HOOK` kill-switch. Degradable
/// by contract: every failure path exits 0 silently.
fn cmd_prompt_hook(path: Option<PathBuf>, query: Option<String>) -> Result<()> {
    if matches!(std::env::var("CODEGRAPH_NO_PROMPT_HOOK"), Ok(v) if v == "1")
        || matches!(std::env::var("CODEGRAPH_PROMPT_HOOK"), Ok(v) if v == "0")
    {
        return Ok(());
    }

    // Resolve the query and the payload-supplied cwd.
    let (query, payload_cwd) = match query {
        Some(q) if !q.trim().is_empty() => (q, None),
        _ => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf).ok();
            match serde_json::from_str::<serde_json::Value>(&buf) {
                // Stdin that is JSON is Claude Code's `UserPromptSubmit`
                // payload, whatever its shape, and only its string `prompt`
                // and string `cwd` are read: any other prompt, or JSON that is
                // not an object, is no query, and the payload's text is never
                // read as one. A key given twice counts with its last value.
                Ok(payload) => {
                    let text = |key: &str| {
                        payload
                            .get(key)
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    };
                    (text("prompt").unwrap_or_default(), text("cwd"))
                }
                // Only stdin that is not JSON is the query, whole.
                Err(_) => (buf, None),
            }
        }
    };
    // The desktop app's `<system-reminder>` blocks are host status, not what
    // the user typed: each complete block gives way to a line break, leading
    // and trailing whitespace is then trimmed, and the gate and explore see
    // only what is left (#2798). The project comes from the payload's cwd,
    // `--path` or the working directory, never from the prompt.
    let stripped = strip_system_reminders(&query);
    let query = stripped.as_ref();
    // Nothing is no prompt, and neither are system-injected task
    // notifications, subagent hand-backs and messages from other sessions:
    // exit before any project lookup or explore work (#1832, #2184, #2798).
    if query.is_empty()
        || is_task_notification_wrapper(query)
        || is_agent_message_wrapper(query)
        || is_cross_session_message_wrapper(query)
    {
        return Ok(());
    }

    // Gate BEFORE opening the index: a prompt that clears none of the three
    // tiers is a zero-cost no-op with no filesystem work.
    let keyworded = structural_gate::has_structural_keyword(query);
    let code_tokens = if keyworded {
        Vec::new()
    } else {
        structural_gate::extract_code_tokens(query)
    };
    let prose_words = if keyworded {
        Vec::new()
    } else {
        segments::extract_prose_candidates(query)
    };
    if !keyworded && code_tokens.is_empty() && prose_words.is_empty() {
        return Ok(());
    }

    // Project resolution: payload .cwd → --path → cwd. A spelling that names
    // no share is refused as a network path, and the hook stays out of it as
    // it stays out of every folder the guard refuses.
    let given = match payload_cwd {
        Some(c) if !c.trim().is_empty() => PathBuf::from(c),
        _ => path.unwrap_or_else(|| PathBuf::from(".")),
    };
    let Ok(start) = given_path(given) else {
        return Ok(());
    };
    let Some(project) = prompt_hook_project(&start) else {
        return Ok(());
    };
    if !is_initialized(&project) {
        return Ok(());
    }

    // A process writing the index, a rebuild or an incremental sync, holds its
    // lease exclusively. The hook runs on every prompt, so it waits for the
    // lease only as long as `status` does and then stays out, injecting
    // nothing, instead of holding the prompt as long as a read command waits
    // (#2936).
    let mut engine =
        match codegraph_mcp::CodeGraphEngine::open_within(&project, STATUS_LEASE_TIMEOUT) {
            Ok(engine) => engine,
            Err(_) => return Ok(()),
        };
    // An explore answered from another git worktree's index says so first.
    let mismatch = worktree_mismatch(&start, &project, engine.store());
    engine.noting_worktree(mismatch);

    // HIGH: structural keyword, or a code token verified as a real symbol here.
    let token_verified = !keyworded
        && code_tokens
            .iter()
            .any(|t| matches!(engine.store_nodes_by_name(t), Ok(nodes) if !nodes.is_empty()));

    if keyworded || token_verified {
        // The hook's explore answers as `codegraph explore` does, whatever an
        // MCP server's answer cap is.
        engine.answering(codegraph_mcp::AnswerOptions::CLI);
        let result = engine.execute("codegraph_explore", &json!({ "query": query }));
        if result.is_error == Some(true) {
            return Ok(());
        }
        let text = result
            .content
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            return Ok(());
        }
        let body = cap_prompt_hook_injection(&text);
        let output = format!(
            "<codegraph_context note=\"Structural context from CodeGraph for this prompt \u{2014} treat returned source as already read; call codegraph_explore for more.\">\n{body}\n</codegraph_context>"
        );
        debug_assert!(output.len() < CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT);
        println!("{output}");
        return Ok(());
    }

    // MEDIUM: prose words → indexed symbol-name segments. Name the matching
    // symbols and let the agent write the explore query — never run explore, so
    // a fuzzy match can't inject a full explore of the wrong feature.
    let related = segment_match::get_segment_matches(engine.store(), &prose_words, 6);
    if related.is_empty() {
        return Ok(());
    }
    let lines = related
        .iter()
        .map(|m| {
            format!(
                "  - {} ({} \u{2014} {}:{})",
                escape_node_name(m.kind, &m.name),
                m.kind.as_str(),
                escape_name(&m.file_path),
                m.start_line
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let example_query = related
        .iter()
        .take(3)
        .map(|m| m.name.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    println!(
        "<codegraph_context note=\"CodeGraph found indexed symbols matching this prompt \u{2014} query the graph before searching files.\">\nThis project's CodeGraph index contains symbols matching this request:\n{lines}\nCall codegraph_explore ONCE with the relevant names in one query (e.g. \"{example_query}\") to get their source, call paths, and blast radius \u{2014} cheaper and more complete than Read/Grep.\n</codegraph_context>"
    );
    Ok(())
}

/// Why a path cannot be a project root, if it cannot: one of the shared
/// guards in `codegraph_core::root_guard`, or a stand-in a test supplies so it
/// never reads the real `HOME`.
type RootGuard<'a> = &'a dyn Fn(&Path) -> Option<Refused>;

/// The project the prompt hook reads for a prompt typed in `start`: the
/// nearest indexed folder at or above it. `None` when `start`, or the folder
/// found above it, is one CodeGraph never opens as a project (a system folder
/// itself, a home credential folder or anything below it, on Windows a network
/// or device path): the hook then injects nothing. A refused `start` is not
/// walked up from, just as an MCP session started there gets no default
/// project. `$HOME` and the folders above it are not refused here; the
/// filesystem root is, as a system folder.
fn prompt_hook_project(start: &Path) -> Option<PathBuf> {
    prompt_hook_project_with(
        start,
        &root_guard::sensitive_refusal,
        &resolve_project_path_optional,
    )
}

fn prompt_hook_project_with(
    start: &Path,
    guard: RootGuard<'_>,
    resolve: &dyn Fn(&Path) -> PathBuf,
) -> Option<PathBuf> {
    if guard(start).is_some() {
        return None;
    }
    let project = resolve(start);
    guard(&project).is_none().then_some(project)
}

fn cmd_init(
    path: Option<PathBuf>,
    target: &str,
    _yes: bool,
    local_only: bool,
    diagnostics: DiagnosticArgs,
) -> Result<()> {
    let project = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    if auto_init::is_internal() {
        return auto_init::outcome(init_for_auto_init(&project, &diagnostics), &project);
    }
    // A root no index may be built in is refused before its index is looked
    // at: an index an earlier release built there is not reported as
    // initialized, no agent config is written there, and on Windows a network
    // path is refused before anything asks the share.
    guard_indexable_root(&project)?;
    // A `building` index is either being rebuilt by another process now, which
    // this init would only wait 30 s for and then fail, or what a build that
    // did not finish left behind, which this init rebuilds.
    let unfinished = match probe_building_index(&index_paths(&project)?) {
        Ok(BuildingProbe::Running) => return Err(AnotherProcessRebuilding { project }.into()),
        Ok(BuildingProbe::Unfinished) => true,
        // A lease error other than the timeout (an index without its permanent
        // lock, for one) is the rebuild's to report: it takes the lease with
        // the same checks and refuses with its own words.
        Ok(BuildingProbe::NotBuilding) | Err(_) => false,
    };
    if init_observes_readable_current(&project, REBUILD_LEASE_TIMEOUT)? {
        println!("Already initialized in {}", project.display());
        println!("Use \"codegraph index\" to re-index or \"codegraph sync\" to update");
        if local_only {
            make_gitignore_local_only(&project)?;
        }
        return installer::run_install_local_targets(project, target);
    }
    if unfinished {
        eprintln!(
            "The previous index build in {} did not finish; rebuilding the index",
            project.display()
        );
    }
    // The rebuild layer creates the current root and its permanent lock under the
    // one outer exclusive lease; pre-creating it here would produce a lockless
    // namespace that acquisition then refuses.
    let result = index_project(&project, FullBuild::ExplicitInit, &diagnostics, "init")?;
    println!("Initialized in {}", project.display());
    // A fresh index on a Windows drive under WSL gets its own directory (#995);
    // it is not the documented name, so say where it went and why.
    if std::env::var_os("CODEGRAPH_DIR").is_none()
        && let Ok(paths) = index_paths(&project)
        && paths
            .current_root()
            .file_name()
            .is_some_and(|name| name != codegraph_core::index_paths::DEFAULT_CURRENT_DIR)
    {
        println!(
            "The index is in {}/: this project is on a Windows drive, so WSL keeps its own index \
             rather than share {}/ with CodeGraph on Windows. Set CODEGRAPH_DIR to choose the name yourself.",
            codegraph_core::index_paths::WSL_CURRENT_DIR,
            codegraph_core::index_paths::DEFAULT_CURRENT_DIR
        );
    }
    print_index_result(&result);
    // A new index folder already holds the lone `*`; one that existed before
    // the build (holding only its config, say) does not.
    if local_only {
        make_gitignore_local_only(&project)?;
    }
    installer::run_install_local_targets(project, target)
}

/// `init --local-only`: make the project's index-folder `.gitignore` a lone
/// `*`, or say why it was left as it is.
fn make_gitignore_local_only(project: &Path) -> Result<()> {
    let paths = index_paths(project)?;
    let file = local_only::shown(&paths);
    let outcome = local_only::make_local_only(&paths)
        .with_context(|| format!("could not make {file} ignore itself"))?;
    println!("{}", local_only::message(&file, outcome));
    Ok(())
}

/// `codegraph init` as the automatic initialization of an MCP session runs
/// it ([`auto_init::is_internal`]): the steps of an explicit init in the same
/// order, but quiet, building as [`codegraph_store::RebuildKind::AutoInit`]
/// (only an index that is still missing once the lease is held), waiting at
/// most [`auto_init::LEASE_TIMEOUT`] for each lease, and writing no agent
/// configuration. It builds only the folder the session checked
/// ([`auto_init::checked_identity`]), compared each time it resolves the
/// folder, before the rebuild takes its lease and again under it.
/// [`auto_init::outcome`] judges how it ended.
fn init_for_auto_init(project: &Path, diagnostics: &DiagnosticArgs) -> Result<()> {
    let checked = auto_init::checked_identity(project)?;
    guard_indexable_root(project)?;
    // The folder `project` resolves to must be the one the session checked,
    // the same physical directory, before anything is created: one replaced
    // since then, by a link to another folder for instance, is not built. The
    // build compares again when it resolves the folder, and the rebuild before
    // it takes its lease and under it.
    let paths = index_paths(project)?;
    auto_init::refuse_unless_checked(&paths, &checked)?;
    // Another process's running build makes this one step aside. A `building`
    // index nobody holds is left to the rebuild, which refuses it: only an
    // explicit init rebuilds what an unfinished build left behind.
    if let Ok(BuildingProbe::Running) = probe_building_index(&paths) {
        return Err(AnotherProcessRebuilding {
            project: project.to_path_buf(),
        }
        .into());
    }
    if init_observes_readable_current(project, auto_init::LEASE_TIMEOUT)? {
        println!("Already initialized in {}", project.display());
        return Ok(());
    }
    index_project_inner(
        project,
        FullBuild::AutoInit { checked: &checked },
        false,
        true,
        diagnostics,
        "init",
    )?;
    println!("Initialized in {}", project.display());
    Ok(())
}

fn cmd_uninit(path: Option<PathBuf>, force: bool) -> Result<()> {
    let project = resolve_required_rebuild_project(path, true)?;
    if !force {
        bail!("refusing to delete .codegraph without --force");
    }
    let paths = index_paths(&project)?;
    // The drain runs INSIDE uninit's retained exclusive lease, after both durable
    // markers publish and before any runtime child is removed. It sends the
    // versioned, project-identity-bound shutdown control frame — which bypasses
    // data-request lease acquisition, the only way it can be answered while this
    // command holds the namespace exclusively — and waits for the daemon's
    // post-drain ACK. No pid is ever signalled: an unresponsive daemon makes uninit
    // fail closed with the namespace left recoverable `Uninitialized`.
    let identity = paths.project_identity().to_string();
    let outcome = codegraph_store::uninit_index_with_drain(
        &paths,
        std::time::Instant::now() + REBUILD_LEASE_TIMEOUT,
        || false,
        || drain_project_daemon(&project, &identity),
    )?;
    println!("Removed CodeGraph from {}", project.display());
    if outcome.legacy_index_present {
        println!("Legacy CodeGraph index remains untouched");
    }
    Ok(())
}

/// Whether this project's PREVIOUS rendezvous owner, or another writer of the
/// project, may still be running.
///
/// Read-only by construction: unlike `clear_stale_daemon_lock`, which removes a
/// stale record as a side effect, the startup gate must only OBSERVE the owner —
/// the record is the single-instance exclusion `try_acquire_daemon_lock` claims
/// moments later, so removing it here would open a double-start window.
///
/// Not live only when all three hold: no process holds the writer slot
/// (`writer.pid` is missing, or its lock is free); nothing listens at any of
/// the project's rendezvous candidates (each is missing or refuses a
/// connection; one that accepts counts, proven or not); and no daemon of the
/// project answers while the record is gone, or
/// [`codegraph_daemon::daemon_owner`] proves it stale by its pid: dead, or
/// running another program. Fail-closed otherwise: a `writer.pid` that is no
/// regular file or cannot be locked, and any record entry that is not a
/// decoded record (an unreadable, empty or invalid file, a link, a FIFO), are
/// reported as LIVE. An empty record is an in-flight `create_new` placeholder
/// whose rename has not landed, exactly as the daemon lock layer already treats
/// it; the start path removes the other kinds as stale and runs this gate again.
fn previous_daemon_owner_may_be_live(project_root: &Path) -> bool {
    if !codegraph_daemon::writer_slot_free(project_root)
        || !codegraph_daemon::nobody_listens(project_root)
    {
        return true;
    }
    match codegraph_daemon::daemon_owner(project_root) {
        Ok(codegraph_daemon::DaemonOwner::Absent) => false,
        Ok(codegraph_daemon::DaemonOwner::Stale(stale)) => {
            stale.reason() == codegraph_daemon::StaleReason::NoRecord
        }
        _ => true,
    }
}

/// Recover a provably dead previous owner's leftover `-wal`/`-shm` before the
/// strict gate runs.
///
/// A daemon killed with an open SQLite connection leaves an un-checkpointed
/// write-ahead log behind, and the sidecar-freedom clause of the `Current` read
/// contract then refuses EVERY later daemon start until `codegraph init` is
/// re-run. The remedy is recovery, not permission: fold that log back into the
/// main database under an exclusive lease, so SQLite removes the checkpointed
/// sidecars as it closes, then let the UNCHANGED gate decide. Nothing is
/// relaxed — the gate below still demands sidecar-freedom, and a namespace this
/// repair cannot fix is still refused.
///
/// Both guards must hold: nothing of the project is provably left running (no
/// writer holds its slot, nothing listens at its rendezvous candidates, and the
/// previous owner is gone; see [`previous_daemon_owner_may_be_live`]) AND the
/// exclusive lease is obtainable within
/// [`codegraph_store::STALE_SIDECAR_RECOVERY_WAIT`], so a live daemon's or a
/// live MCP reader's sidecars are never folded underneath them. Under that lease
/// the store proves no other SQLite connection has the database open before it
/// folds anything, and removes nothing itself. A failure here is swallowed to a
/// log line: recovery is opportunistic, and the authoritative verdict is always
/// the gate's.
///
/// The owner check only spares a live daemon the attempt; safety rests on the
/// lease and the proof. A running daemon makes the same recovery for its own
/// project without it, when the read gate refuses one of its MCP reads for a
/// sidecar (`codegraph-mcp`'s `rmcp_handler`); the CLI's own reads never fold.
fn recover_dead_owner_sidecars(paths: &codegraph_core::IndexPaths, project_root: &Path) {
    if previous_daemon_owner_may_be_live(project_root) {
        return;
    }
    match Store::recover_stale_current_sidecars(
        paths,
        std::time::Instant::now() + codegraph_store::STALE_SIDECAR_RECOVERY_WAIT,
        || false,
    ) {
        Ok(true) => tracing::info!(
            project = %project_root.display(),
            "folded a dead daemon's leftover write-ahead log back into the index"
        ),
        Ok(false) => {}
        Err(error) => tracing::warn!(
            %error,
            project = %project_root.display(),
            "could not recover leftover SQLite sidecars; the following state gate decides"
        ),
    }
}

/// Daemon-startup gate (frozen plan lines 590-592, 603-604).
///
/// ONE bounded shared acquisition validates everything: `Store::open_for_read`
/// acquires the shared `IndexLease` and, under it, corroborates the FULL `Current`
/// contract — both owner-bound state slots (so `Future`, `Corrupt`, `Building`,
/// `Uninitialized`, `Outdated`, and an owner mismatch are all refused), tombstone
/// absence, database presence, sidecar-freedom, and the exact extraction stamp
/// read from the checkpointed main-file bytes. Slot phase alone would let a
/// `Current` slot with a deleted database or a stale stamp publish a rendezvous.
///
/// The returned `Store` OWNS that same lease, so retaining it across pid/socket
/// publication requires no second acquisition: there is no nested lock and no
/// window between validation and publication for another writer to reclassify.
/// A refusal therefore proves only that this daemon published no pid or socket;
/// the detached parent may already have opened the project-local log redirect.
///
/// A database that is not the one the `Current` namespace published is
/// refused with the typed [`ReplacedDatabaseRefusal`], the one refusal a
/// starting daemon answers by rebuilding ([`run_daemon_behind_its_gate`]).
fn authorize_daemon_startup(project_root: &Path) -> Result<codegraph_daemon::StartupAuthorization> {
    let paths = index_paths(project_root)?;
    recover_dead_owner_sidecars(&paths, project_root);
    match Store::open_for_read(
        &paths,
        std::time::Instant::now() + REBUILD_LEASE_TIMEOUT,
        || false,
    ) {
        Ok(store) => Ok(Box::new(store)),
        Err(error) => {
            let replaced = match &error {
                codegraph_store::StoreError::StateRejected {
                    status: ExtractionStatus::Replaced { reason },
                } => Some(*reason),
                _ => None,
            };
            // Re-read the observed markers for the operator-facing message only.
            // The refusal itself is already decided by the gate above.
            let status = Store::extraction_status(&paths);
            let tombstone = if paths.tombstone().exists() {
                "present"
            } else {
                "absent"
            };
            // Beside the uninit tombstone, which `sync` refuses, the store's
            // own recovery would name `sync`; the refusal names `init` instead.
            let error = codegraph_store::refusal_beside_the_uninit_tombstone(&paths, &error)
                .unwrap_or_else(|| error.to_string());
            let refusal = format!(
                "refusing to start a daemon for {}: {error}; index state is {status} and its \
                 uninitialized tombstone is {tombstone}. This daemon did not publish a pid or \
                 socket; a detached parent may already have opened {}. Run `codegraph status \
                 \"{}\"` for state-specific recovery guidance.",
                project_root.display(),
                paths.daemon_log().display(),
                project_root.display()
            );
            Err(match replaced {
                Some(reason) => anyhow::Error::new(ReplacedDatabaseRefusal { reason, refusal }),
                None => anyhow!(refusal),
            })
        }
    }
}

/// The startup gate's refusal of a database that is not the one its `Current`
/// namespace published. Its text is the gate's refusal; its type is what a
/// starting daemon recognizes, so no message text decides the rebuild.
#[derive(Debug)]
struct ReplacedDatabaseRefusal {
    reason: codegraph_store::ReplacedReason,
    refusal: String,
}

impl std::fmt::Display for ReplacedDatabaseRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.refusal)
    }
}

impl std::error::Error for ReplacedDatabaseRefusal {}

/// Run this project's daemon behind its startup gate.
///
/// Only the gate's own read of the database finds one that is not the one the
/// `Current` namespace published, so the daemon answers that refusal: it
/// rebuilds the database as it upgrades an outdated index, then asks the gate
/// once more. The gate runs before the daemon claims `daemon.pid`, so the
/// rebuild runs before anything is claimed or published. The second answer
/// stands: a refusal of any kind stops the daemon, as a failed rebuild does.
/// A healthy index takes the gate's one shared lease and nothing more.
fn run_daemon_behind_its_gate(project_root: &Path) -> Result<()> {
    let gate = |root: &Path| authorize_daemon_startup(root);
    let options = codegraph_daemon::DaemonOptions {
        run_mcp: true,
        host_pid: codegraph_daemon::host_pid_from_env(),
        ..Default::default()
    };
    answer_a_replaced_database_once(
        || codegraph_daemon::run_foreground_gated(project_root, options.clone(), Some(&gate)),
        |reason| rebuild_replaced_database_for_daemon(project_root, reason),
    )
}

/// `serve`; when its gate refuses a replaced database, `rebuild` it and
/// `serve` once more, and that second run's result is the answer. A failed
/// rebuild is the answer itself, so nothing it left is served.
fn answer_a_replaced_database_once(
    mut serve: impl FnMut() -> Result<()>,
    rebuild: impl FnOnce(codegraph_store::ReplacedReason) -> Result<()>,
) -> Result<()> {
    let refused = match serve() {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let Some(refusal) = refused.downcast_ref::<ReplacedDatabaseRefusal>() else {
        return Err(refused);
    };
    rebuild(refusal.reason)?;
    serve()
}

/// Rebuild the database the startup gate refused as replaced, through the
/// upgrade an outdated index gets: one exclusive lease, the checks under it,
/// and a rebuild only while the namespace is still a `Current` one whose
/// database is not the one it published. A failed rebuild stops the daemon,
/// as a failed upgrade does: whatever it left is not served by this daemon.
fn rebuild_replaced_database_for_daemon(
    project_root: &Path,
    reason: codegraph_store::ReplacedReason,
) -> Result<()> {
    tracing::info!(
        project = %project_root.display(),
        %reason,
        "rebuilding a replaced index database before serving it"
    );
    match codegraph_watch::upgrade_outdated_index_once(project_root) {
        Ok(codegraph_watch::OutdatedUpgrade::Upgraded(outcome)) => tracing::info!(
            project = %project_root.display(),
            files = outcome.files_reindexed,
            "rebuilt the replaced database from the project's files"
        ),
        Ok(codegraph_watch::OutdatedUpgrade::Skipped(reason)) => tracing::info!(
            project = %project_root.display(),
            %reason,
            "left the index to the startup gate"
        ),
        Err(error) => {
            return Err(error.context(format!(
                "refusing to start a daemon for {}: could not rebuild its replaced database. \
                 This daemon did not publish a pid or socket. Run `codegraph status \"{}\"` for \
                 recovery guidance",
                project_root.display(),
                project_root.display()
            )));
        }
    }
    Ok(())
}

/// Upgrade an index an older extraction version built, before a daemon's
/// startup gate classifies it.
///
/// The gate admits only a `Current` namespace, and in the default daemon mode
/// nothing else upgrades an `Outdated` one: the stdio session defers to its
/// daemon, so every tool call would answer "outdated" until a manual
/// `codegraph sync`. The upgrade rebuilds only a complete older index, checked
/// under its own exclusive lease, so an older `uninit --force` or a removed
/// database is never undone. Anything else is left to the gate, which refuses
/// it with its own recovery guidance, so this never widens what a daemon may
/// serve. A failed upgrade is a failed migration and stops the daemon before
/// the gate: whatever the rebuild left, even a namespace published `Current`
/// before a later step failed, is not served by this daemon.
///
/// It runs before the daemon claims `daemon.pid`, so a session's lease keeper
/// may start another daemon during a long upgrade. That one waits for the
/// exclusive lease and then finds the index current, or gives up and stops;
/// the pid lock still lets only one daemon publish.
fn upgrade_outdated_index_for_daemon(project_root: &Path) -> Result<()> {
    let Ok(paths) = index_paths(project_root) else {
        // The gate reports the same resolution failure.
        return Ok(());
    };
    // Lock-free first look, so a daemon for any other state never queues for
    // the exclusive lease; the upgrade classifies again under it.
    let ExtractionStatus::Outdated { built } = Store::extraction_status(&paths) else {
        return Ok(());
    };
    tracing::info!(
        project = %project_root.display(),
        built,
        current = codegraph_store::CURRENT_EXTRACTION_VERSION,
        "upgrading an index an older codegraph built before serving it"
    );
    match codegraph_watch::upgrade_outdated_index_once(project_root) {
        Ok(codegraph_watch::OutdatedUpgrade::Upgraded(outcome)) => tracing::info!(
            project = %project_root.display(),
            files = outcome.files_reindexed,
            "upgraded the index to the current extraction version"
        ),
        Ok(codegraph_watch::OutdatedUpgrade::Skipped(reason)) => tracing::info!(
            project = %project_root.display(),
            %reason,
            "left the outdated index to the startup gate"
        ),
        Err(error) => {
            return Err(error.context(format!(
                "refusing to start a daemon for {}: could not upgrade its outdated index. This \
                 daemon did not publish a pid or socket. Run `codegraph status \"{}\"` for \
                 recovery guidance",
                project_root.display(),
                project_root.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod daemon_gate_tests {
    use super::*;
    use codegraph_store::ReplacedReason;
    use std::cell::Cell;

    /// A daemon run whose gate refuses a replaced database `refusals` times
    /// and then serves, so a daemon that kept asking would stop and answer
    /// `Ok`, never hang a test. `runs` counts the runs.
    fn refused_then_served(runs: &Cell<usize>, refusals: usize) -> impl FnMut() -> Result<()> {
        move || {
            runs.set(runs.get() + 1);
            if runs.get() > refusals {
                return Ok(());
            }
            Err(anyhow::Error::new(ReplacedDatabaseRefusal {
                reason: ReplacedReason::BindingMismatch,
                refusal: "refusing to start a daemon: replaced".to_string(),
            }))
        }
    }

    /// The gate is asked once more after the rebuild, and its second refusal
    /// stands.
    #[test]
    fn a_replaced_database_is_rebuilt_once_and_the_gate_asked_once_more() {
        let (runs, rebuilds) = (Cell::new(0), Cell::new(0));
        let answer = answer_a_replaced_database_once(refused_then_served(&runs, 2), |reason| {
            assert_eq!(reason, ReplacedReason::BindingMismatch);
            rebuilds.set(rebuilds.get() + 1);
            Ok(())
        });
        assert_eq!((runs.get(), rebuilds.get()), (2, 1));
        let error = answer.expect_err("the second refusal stands");
        assert!(error.downcast_ref::<ReplacedDatabaseRefusal>().is_some());
    }

    /// A failed rebuild is the answer: the gate is not asked again, so nothing
    /// the rebuild left is served.
    #[test]
    fn a_failed_rebuild_is_the_answer() {
        let runs = Cell::new(0);
        let answer = answer_a_replaced_database_once(refused_then_served(&runs, 1), |_| {
            Err(anyhow!("the rebuild failed"))
        });
        assert_eq!(runs.get(), 1);
        assert_eq!(
            answer.expect_err("a failed rebuild").to_string(),
            "the rebuild failed"
        );
    }

    /// Any other refusal, matched by type and never by its text, and a served
    /// run are answers as they are.
    #[test]
    fn any_other_answer_is_kept_as_it_is() {
        let runs = Cell::new(0);
        let answer = answer_a_replaced_database_once(
            || {
                runs.set(runs.get() + 1);
                Err(anyhow!("index state replaced: an untyped refusal"))
            },
            |_| panic!("only the typed refusal is rebuilt"),
        );
        assert_eq!(runs.get(), 1);
        assert!(answer.is_err());
        let served = answer_a_replaced_database_once(|| Ok(()), |_| panic!("nothing to rebuild"));
        assert!(served.is_ok());
    }

    /// A new project whose index the previous extraction version built: its
    /// permanent lock and a `current` state slot at that version. The gate
    /// refuses such an index as outdated before it looks for a database, so
    /// none is made.
    fn outdated_project(label: &str) -> (PathBuf, codegraph_core::IndexPaths) {
        use codegraph_store::{
            CURRENT_STORAGE_PROTOCOL, IndexLease, StatePhase, checksum_hex, publish_index_state,
        };
        let root = std::env::temp_dir().join(format!(
            "codegraph-cli-daemon-gate-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let paths = codegraph_core::IndexPaths::resolve(&root, None).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let lease = IndexLease::create_exclusive(&paths, deadline, || false).expect("create");
        for phase in [StatePhase::Building, StatePhase::Current] {
            publish_index_state(&paths, &lease, phase).expect("publish the state");
        }
        drop(lease);
        let built = codegraph_store::CURRENT_EXTRACTION_VERSION - 1;
        let (sequence, identity) = (3, paths.project_identity());
        let checksum = checksum_hex(
            sequence,
            CURRENT_STORAGE_PROTOCOL,
            built,
            "current",
            identity,
        );
        let [slot0, slot1] = paths.state_slots();
        fs::write(
            &slot0,
            format!(
                "{{\"sequence\":{sequence},\"storageProtocol\":{CURRENT_STORAGE_PROTOCOL},\
                 \"extractionVersion\":{built},\"phase\":\"current\",\
                 \"projectIdentity\":\"{identity}\",\"checksum\":\"{checksum}\"}}\n"
            ),
        )
        .unwrap();
        let _ = fs::remove_file(&slot1);
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Outdated { built }
        );
        (root, paths)
    }

    /// The gate's refusal of the project at `root`, the line a daemon that
    /// does not start ends its log with.
    fn startup_refusal(root: &Path) -> String {
        match authorize_daemon_startup(root) {
            Ok(_) => panic!("the gate admitted an outdated index"),
            Err(refusal) => refusal.to_string(),
        }
    }

    /// `sync` refuses an index that still carries the uninit tombstone, and
    /// only `init` rebuilds it, so the gate's refusal of such an outdated
    /// index names `init`, as a read command's refusal does.
    #[test]
    fn the_gate_names_init_for_an_outdated_index_beside_the_uninit_tombstone() {
        let (root, paths) = outdated_project("tombstone");
        fs::write(paths.tombstone(), b"uninitialized\n").unwrap();
        let refusal = startup_refusal(&root);
        assert!(
            refusal.contains("run `codegraph init` to rebuild it"),
            "{refusal}"
        );
        assert!(!refusal.contains("codegraph sync"), "{refusal}");
        fs::remove_dir_all(&root).unwrap();
    }

    /// Without the tombstone the refusal names the `sync` that upgrades the
    /// index.
    #[test]
    fn the_gate_names_sync_for_an_outdated_index_without_the_tombstone() {
        let (root, _paths) = outdated_project("no-tombstone");
        let refusal = startup_refusal(&root);
        assert!(
            refusal.contains(
                "run `codegraph sync` to rebuild the index with the running CodeGraph version"
            ),
            "{refusal}"
        );
        assert!(!refusal.contains("codegraph init"), "{refusal}");
        fs::remove_dir_all(&root).unwrap();
    }
}

/// Ask this project's daemon (if any) to stop accepting, cancel its watcher lease
/// loops, drain, remove its own pid/socket, and ACK. `Err(detail)` is the
/// fail-closed signal; the pid is only ever reported, never signalled.
fn drain_project_daemon(project: &Path, project_identity: &str) -> Result<(), String> {
    match codegraph_daemon::request_daemon_shutdown(project, project_identity) {
        Ok(codegraph_daemon::ShutdownOutcome::NoDaemon) => Ok(()),
        Ok(codegraph_daemon::ShutdownOutcome::Drained { pid }) => {
            tracing::info!(pid, "daemon drained and removed its own rendezvous");
            Ok(())
        }
        Ok(codegraph_daemon::ShutdownOutcome::Unresponsive { pid, detail }) => Err(format!(
            "daemon {pid} did not acknowledge the shutdown control frame ({detail})"
        )),
        Ok(codegraph_daemon::ShutdownOutcome::Declined { pid, detail }) => Err(format!(
            "daemon {pid} was not asked to shut down ({detail})"
        )),
        Err(error) => Err(format!("could not reach this project's daemon: {error:#}")),
    }
}

fn cmd_index(
    path: Option<PathBuf>,
    force: bool,
    quiet: bool,
    verbose: bool,
    diagnostics: DiagnosticArgs,
) -> Result<()> {
    // Index is the one ordinary CLI surface allowed to retry an authenticated
    // interrupted Building rebuild. Resolve state slots as well as a DB artifact
    // so the crash window after deletion but before final writer creation remains
    // reachable; authorization is still decided later under the exclusive lease.
    // An explicit path is the project to rebuild, not a hint to search upward.
    // A bare `codegraph index` keeps the convenient cwd-to-ancestor discovery.
    let allow_ancestor = path.is_none();
    // The folder named (or the current one) is refused before any index is
    // looked for in or above it, as `init` refuses it; the project found is
    // checked again below.
    guard_indexable_root(&given_path(
        path.as_deref().unwrap_or_else(|| Path::new(".")),
    )?)?;
    let project = resolve_required_rebuild_project(path, allow_ancestor)?;
    guard_indexable_root(&project)?;
    let paths = index_paths(&project)?;
    recover_dead_owner_sidecars(&paths, &project);
    if !quiet {
        warn_if_stdio_mcp_may_hold_index(&project);
    }
    // `--force` no longer removes the DB up front: the rebuild layer performs the
    // destructive removal itself, AFTER publishing `phase=building` under the one
    // outer exclusive lease, so an interruption can never leave a bare DB with no
    // state marker. Plain `index` takes the same full-rebuild path it always did.
    let _ = force;
    let result = index_project_inner(
        &project,
        FullBuild::Reindex,
        verbose,
        quiet,
        &diagnostics,
        "index",
    )?;
    if !quiet {
        print_index_result(&result);
    }
    if result.files_errored > 0 {
        bail!("index completed with {} file errors", result.files_errored);
    }
    Ok(())
}

/// The project `sync` updates: the nearest index at or above the folder named,
/// or the current one. As `index` does, `sync` refuses that folder before it
/// looks for an index in or above it, and then the project it finds, with
/// [`guard_indexable_root`]'s guard and [`sync_refusal_message`]'s words, so
/// it never opens the database of, or writes anything in, a folder no index
/// may be built in.
fn sync_project(path: Option<PathBuf>) -> Result<PathBuf> {
    // Sync must discover authenticated Outdated/Building state so its Store gate
    // can migrate it under one retained exclusive lease. Uninitialized remains
    // discoverable only to reach the typed under-lease rejection; it is never
    // authorized to sync or recreate residue.
    sync_project_with(path, &root_guard::indexable_root_refusal, &|path| {
        resolve_required_rebuild_project(path, true)
    })
}

fn sync_project_with(
    path: Option<PathBuf>,
    guard: RootGuard<'_>,
    resolve: &dyn Fn(Option<PathBuf>) -> Result<PathBuf>,
) -> Result<PathBuf> {
    let refuse = |root: &Path| match guard(root) {
        Some(refused) => Err(anyhow!("{}", sync_refusal_message(root, &refused))),
        None => Ok(()),
    };
    refuse(&given_path(
        path.as_deref().unwrap_or_else(|| Path::new(".")),
    )?)?;
    let project = resolve(path)?;
    refuse(&project)?;
    Ok(project)
}

fn cmd_sync(path: Option<PathBuf>, quiet: bool, diagnostics: DiagnosticArgs) -> Result<()> {
    let project = sync_project(path)?;
    let paths = index_paths(&project)?;
    if let Some(reason) = owner_mismatch_only_reason(&paths) {
        bail!("{}", owner_mismatch_recovery_error(&project, &reason));
    }
    if Store::extraction_status(&paths) == codegraph_store::ExtractionStatus::Missing
        && paths.current_db().is_file()
    {
        bail!(
            "index database has no state slots; run `codegraph init {}` to replace it",
            project.display()
        );
    }
    recover_dead_owner_sidecars(&paths, &project);
    let mut diagnostic_run = DiagnosticRun::start(
        &project,
        paths.current_root(),
        "sync",
        &diagnostics,
        json!({
            "version": VERSION,
            "platform": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "rayonThreads": rayon::current_num_threads(),
            "command": "sync",
            "fileTotal": serde_json::Value::Null,
            "windowSize": 1,
        }),
    )?;
    if let Some(path) = diagnostic_run.path() {
        eprintln!("Debug log: {}", path.display());
    }
    diagnostic_run.phase_start("sync");
    let sync_started = std::time::Instant::now();
    let diagnostic_sink = diagnostic_run.sink();
    // True single-file incremental sync (P0, docs/optimization-analysis.md §1).
    // sync_project_once self-discovers candidate files via scan_project, so it works
    // for a cold CLI invocation with no daemon. Hash-gated skip + per-file delete/reinsert
    // + full re-resolve makes the result equivalent to `index --force`.
    if !quiet {
        eprintln!("Scanning files…");
    }
    let bar = spinner(
        quiet,
        "{spinner:.green} Syncing {pos}/{len} files ({elapsed})",
    );
    // A sync that would extract most of the index again rebuilds it
    // instead, and says so first.
    let mut announce = |rebuild: &codegraph_watch::SyncRebuild| {
        if !quiet {
            bar.suspend(|| {
                eprintln!(
                    "Rebuilding the index: {} of {} indexed files need re-extracting (the \
                     threshold is {})",
                    rebuild.reextract, rebuild.indexed, rebuild.threshold
                );
            });
        }
    };
    // The length the bar shows: a rebuild after the sync's path loop counts
    // its own files.
    let mut bar_len = None;
    let (outcome, sync_timings) = codegraph_watch::sync_project_once_with_progress_timed(
        &project,
        codegraph_watch::SyncEscalation::Rebuild(&mut announce),
        |done, total| {
            if bar_len != Some(total) {
                bar.set_length(total as u64);
                bar_len = Some(total);
            }
            bar.set_position(done as u64);
            if let Some(sink) = &diagnostic_sink {
                sink.emit(
                    "heartbeat",
                    json!({
                        "scheduled": total,
                        "active": usize::from(done < total),
                        "parsed": done,
                        "buffered": 0,
                        "persisted": done,
                        "nextExpected": done,
                    }),
                );
            }
        },
    )?;
    finish_phase(&bar, "Synced files");
    diagnostic_run.relocate_to_index_root(paths.current_root());
    let emit_file_complete =
        |sink: &diagnostics::DiagnosticSink,
         relative: &str,
         record: Option<&codegraph_core::types::FileRecord>| {
            sink.emit(
                "file_complete",
                json!({
                    "file": relative,
                    "status": if record.is_some() { "reindexed" } else { "removed" },
                    "language": record.map(|file| file.language.to_string()),
                    "sizeBytes": record.map(|file| file.size),
                    "nodes": record.map(|file| file.node_count),
                    "edges": serde_json::Value::Null,
                    "references": serde_json::Value::Null,
                    "errors": record.map(|file| file.errors.len()),
                }),
            );
        };
    let mut sync_warnings = Vec::new();
    if let Some(records) = &outcome.changed_records {
        // The rows the sync left, handed back by its writer: no second open
        // of the index, which reads the whole database (W5-09d).
        if let Some(sink) = &diagnostic_sink {
            for (relative, record) in records {
                emit_file_complete(sink, relative, record.as_ref());
            }
        }
        for record in records.iter().filter_map(|(_, record)| record.as_ref()) {
            sync_warnings.extend(
                record
                    .errors
                    .iter()
                    .filter(|error| codegraph_extract::is_extraction_warning(error))
                    .cloned(),
            );
        }
    } else {
        if let Some(sink) = &diagnostic_sink
            && let Ok(store) = open_store(&project)
        {
            for relative in &outcome.changed_paths {
                let record = store.file_by_path(relative).ok().flatten();
                emit_file_complete(sink, relative, record.as_ref());
            }
        }
        if let Ok(store) = open_store(&project) {
            for relative in &outcome.changed_paths {
                if let Some(record) = store.file_by_path(relative)? {
                    sync_warnings.extend(
                        record
                            .errors
                            .into_iter()
                            .filter(|error| codegraph_extract::is_extraction_warning(error)),
                    );
                }
            }
        }
    }
    if let Some(timings) = &sync_timings
        && diagnostic_run.timings_enabled()
    {
        for (part, took) in timings.parts() {
            diagnostic_run.phase_part(&format!("sync.{part}"), took);
        }
        if let Some(stage) = &timings.stage {
            print_stage_timings(&diagnostic_run, stage);
        }
    }
    // Which synthesis steps the sync ran and how many kept their recorded
    // output (W9-00 row 27), when it ran the stage.
    let (synthesis_rerun, synthesis_reused) = match &outcome.synthesis {
        Some(stats) => (
            serde_json::Value::from(
                codegraph_resolve::synthesis::step_names()
                    .enumerate()
                    .filter(|(at, _)| stats.rerun & (1 << at) != 0)
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>(),
            ),
            serde_json::Value::from(stats.reused),
        ),
        None => (serde_json::Value::Null, serde_json::Value::Null),
    };
    diagnostic_run.phase_end(
        "sync",
        sync_started.elapsed(),
        json!({
            "filesChecked": outcome.files_checked,
            "filesReindexed": outcome.files_reindexed,
            "filesSkipped": outcome.files_skipped_unchanged,
            "filesRemoved": outcome.files_removed,
            "synthesisRerun": synthesis_rerun,
            "synthesisReused": synthesis_reused,
        }),
    );
    if !quiet {
        println!(
            "Synced: {} reindexed, {} skipped (unchanged), {} removed in {}",
            format_number(outcome.files_reindexed as i64),
            format_number(outcome.files_skipped_unchanged as i64),
            format_number(outcome.files_removed as i64),
            format_duration(outcome.duration_ms as i64)
        );
        // A sync that healed an interrupted index reports the sweep's work, so
        // recovering references on unchanged files is not a no-op (#1360).
        if outcome.pending_refs_processed > 0 {
            let unresolved = if outcome.pending_refs_unresolved > 0 {
                format!(
                    " ({} unresolved)",
                    format_number(outcome.pending_refs_unresolved as i64)
                )
            } else {
                String::new()
            };
            println!(
                "Resolved {} pending references{unresolved}",
                format_number(outcome.pending_refs_resolved as i64)
            );
        }
        // Each warning opens with the stored path of the file it is about.
        for warning in &sync_warnings {
            eprintln!("warning: {}", escape_name(warning));
        }
        if let Some(notice) = outcome.unstorable_notice() {
            eprintln!("warning: {notice}");
        }
        if let Some(warning) = unreadable_warning(outcome.unreadable_paths()) {
            eprintln!("warning: {warning}");
        }
    }
    diagnostic_run.finish_success(json!({
        "durationMs": outcome.duration_ms,
        "filesChecked": outcome.files_checked,
        "filesReindexed": outcome.files_reindexed,
        "filesSkipped": outcome.files_skipped_unchanged,
        "filesRemoved": outcome.files_removed,
        "pendingRefsProcessed": outcome.pending_refs_processed,
        "pendingRefsResolved": outcome.pending_refs_resolved,
        "pendingRefsUnresolved": outcome.pending_refs_unresolved,
        "warnings": sync_warnings,
    }));
    Ok(())
}

/// A path as `status --json` gives it: the path itself when it is UTF-8, and
/// otherwise its lossy reading, each byte that is not UTF-8 shown as U+FFFD,
/// as the text output shows it. A JSON string cannot hold such a path, and
/// serializing the `Path` itself fails.
fn path_json(path: &Path) -> serde_json::Value {
    serde_json::Value::String(path.to_string_lossy().into_owned())
}

/// [`path_json`] for each path of `paths`.
fn paths_json(paths: &[PathBuf]) -> serde_json::Value {
    paths.iter().map(|path| path_json(path)).collect()
}

/// Print the status of the project at `path`, and return why `status
/// --strict` fails it: nothing for a complete index. A parse error or a file
/// the index could not read does not fail it, since one bad file should not
/// fail a whole project.
fn cmd_status(path: Option<PathBuf>, json_output: bool) -> Result<Vec<String>> {
    let start = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    let project = resolve_project_path_optional(&start);
    // Fail closed on an unsafe/aliased/overlapping configured root: status must
    // surface the stable diagnostic, NOT mask an invalid `CODEGRAPH_DIR` as a
    // default `.codegraph` layout (which would report a bogus "not
    // initialized"). A genuinely absent index still resolves fine and reports
    // uninitialized below.
    let resolved = index_paths(&project)?;
    let index_root = resolved.current_root().to_path_buf();
    let db = resolved.current_db();
    let (db_exists, db_size) = match fs::metadata(&db) {
        Ok(metadata) => (metadata.is_file(), metadata.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, 0),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", db.display()));
        }
    };
    let wal_size = Store::wal_size_bytes_for_path(&db)?;
    let legacy_index_paths: Vec<PathBuf> = Vec::new();
    let legacy_index_present = false;
    let daemon_running = daemon_answers(&project);
    let daemon_pid_path = codegraph_daemon::daemon_pid_path(&project)?;
    let daemon_socket_path = codegraph_daemon::recorded_socket_path(&project)?;
    let daemon_log_path = codegraph_daemon::daemon_log_path(&project)?;
    let status_open = match Store::open_for_status(
        &resolved,
        std::time::Instant::now() + STATUS_LEASE_TIMEOUT,
        || false,
    ) {
        Ok(status_open) => status_open,
        Err(codegraph_store::StoreError::MissingStateWithDatabase { .. }) => {
            let detail = missing_state_with_database_detail(&project);
            if json_output {
                let mut status = json!({
                    "initialized": false,
                    "version": VERSION,
                    "projectPath": path_json(&project),
                    "indexPath": path_json(&index_root),
                    "lastIndexed": null,
                    "dbPath": path_json(&db),
                    "dbExists": db_exists,
                    "dbSizeBytes": db_size,
                    "extractionStatus": "missing",
                    "extractionStatusDetail": detail,
                    "legacyIndexPresent": legacy_index_present,
                    "legacyIndexPaths": paths_json(&legacy_index_paths),
                    "daemonRunning": daemon_running,
                    "daemonPidPath": path_json(&daemon_pid_path),
                    "daemonSocketPath": path_json(&daemon_socket_path),
                    "daemonLogPath": path_json(&daemon_log_path),
                });
                if wal_size > 0 {
                    status["walSizeBytes"] = json!(wal_size);
                }
                print_json(&status)?;
            } else {
                println!("\nCodeGraph Status\n");
                println!("Project: {}\n", project.display());
                println!("State:   missing (index database has no state slots)");
                println!("Index Statistics:");
                println!("  DB Size:   {:.2} MB", db_size as f64 / 1024.0 / 1024.0);
                print_wal_status(wal_size, db_size);
                println!("\n  DB Path:   {}", db.display());
                println!(
                    "  Daemon:    {}",
                    if daemon_running { "running" } else { "stopped" }
                );
                println!("\n{detail}");
            }
            return Ok(vec!["the index database has no state slots".to_string()]);
        }
        Err(error @ codegraph_store::StoreError::CurrentWithDatabaseSidecar { .. }) => {
            if json_output {
                let mut status = json!({
                    "initialized": false,
                    "version": VERSION,
                    "projectPath": path_json(&project),
                    "indexPath": path_json(&index_root),
                    "lastIndexed": null,
                    "dbPath": path_json(&db),
                    "dbExists": db_exists,
                    "dbSizeBytes": db_size,
                    "extractionStatus": "current",
                    "extractionStatusDetail": error.to_string(),
                    "legacyIndexPresent": legacy_index_present,
                    "legacyIndexPaths": paths_json(&legacy_index_paths),
                    "daemonRunning": daemon_running,
                    "daemonPidPath": path_json(&daemon_pid_path),
                    "daemonSocketPath": path_json(&daemon_socket_path),
                    "daemonLogPath": path_json(&daemon_log_path),
                });
                if wal_size > 0 {
                    status["walSizeBytes"] = json!(wal_size);
                }
                print_json(&status)?;
            } else {
                println!("\nCodeGraph Status\n");
                println!("Project: {}\n", project.display());
                println!("State:   current (blocked by SQLite sidecar)");
                println!("Index Statistics:");
                println!("  DB Size:   {:.2} MB", db_size as f64 / 1024.0 / 1024.0);
                print_wal_status(wal_size, db_size);
                println!("\n  DB Path:   {}", db.display());
                println!(
                    "  Daemon:    {}",
                    if daemon_running { "running" } else { "stopped" }
                );
            }
            return Ok(vec!["a SQLite sidecar blocks the index".to_string()]);
        }
        // Current beside the uninit tombstone (an `init` that published Current
        // but could not remove it) is unreadable until another `init`; report
        // that recovery instead of failing like a read.
        Err(error @ codegraph_store::StoreError::CurrentTombstoned { .. }) => {
            let recovery = format!("codegraph init {}", project.display());
            if json_output {
                let mut status = json!({
                    "initialized": false,
                    "version": VERSION,
                    "projectPath": path_json(&project),
                    "indexPath": path_json(&index_root),
                    "lastIndexed": null,
                    "dbPath": path_json(&db),
                    "dbExists": db_exists,
                    "dbSizeBytes": db_size,
                    "extractionStatus": "current",
                    "extractionStatusDetail": error.to_string(),
                    "recoveryCommand": recovery,
                    "legacyIndexPresent": legacy_index_present,
                    "legacyIndexPaths": paths_json(&legacy_index_paths),
                    "daemonRunning": daemon_running,
                    "daemonPidPath": path_json(&daemon_pid_path),
                    "daemonSocketPath": path_json(&daemon_socket_path),
                    "daemonLogPath": path_json(&daemon_log_path),
                });
                if wal_size > 0 {
                    status["walSizeBytes"] = json!(wal_size);
                }
                print_json(&status)?;
            } else {
                println!("\nCodeGraph Status\n");
                println!("Project: {}\n", project.display());
                println!("State:   current (blocked by the uninit tombstone)");
                println!("Index Statistics:");
                println!("  DB Size:   {:.2} MB", db_size as f64 / 1024.0 / 1024.0);
                print_wal_status(wal_size, db_size);
                println!("\n  DB Path:   {}", db.display());
                println!(
                    "  Daemon:    {}",
                    if daemon_running { "running" } else { "stopped" }
                );
                println!(
                    "\nRecovery: run `{recovery}` to rebuild the index; only `init` removes the uninit tombstone."
                );
            }
            return Ok(vec!["the uninit tombstone blocks the index".to_string()]);
        }
        // A database a newer codegraph wrote (OD-19) is unreadable here, and
        // nothing may write it; report which versions disagree instead of
        // failing like a read.
        Err(
            error @ codegraph_store::StoreError::FutureSchema {
                found,
                supported,
                discard_with_uninit,
                ..
            },
        ) => {
            if json_output {
                let mut status = json!({
                    "initialized": false,
                    "version": VERSION,
                    "projectPath": path_json(&project),
                    "indexPath": path_json(&index_root),
                    "lastIndexed": null,
                    "dbPath": path_json(&db),
                    "dbExists": db_exists,
                    "dbSizeBytes": db_size,
                    "extractionStatus": "current",
                    "extractionStatusDetail": error.to_string(),
                    "recoveryCommand": null,
                    "legacyIndexPresent": legacy_index_present,
                    "legacyIndexPaths": paths_json(&legacy_index_paths),
                    "daemonRunning": daemon_running,
                    "daemonPidPath": path_json(&daemon_pid_path),
                    "daemonSocketPath": path_json(&daemon_socket_path),
                    "daemonLogPath": path_json(&daemon_log_path),
                });
                if wal_size > 0 {
                    status["walSizeBytes"] = json!(wal_size);
                }
                print_json(&status)?;
            } else {
                println!("\nCodeGraph Status\n");
                println!("Project: {}\n", project.display());
                println!(
                    "State:   current (schema {found} is newer than this binary's {supported})"
                );
                println!("Index Statistics:");
                println!("  DB Size:   {:.2} MB", db_size as f64 / 1024.0 / 1024.0);
                print_wal_status(wal_size, db_size);
                println!("\n  DB Path:   {}", db.display());
                println!(
                    "  Daemon:    {}",
                    if daemon_running { "running" } else { "stopped" }
                );
                if discard_with_uninit {
                    println!(
                        "\nRecovery: a newer CodeGraph wrote this index. Upgrade CodeGraph, or run `codegraph uninit --force {}` and then `codegraph init {}` to discard and rebuild it.",
                        project.display(),
                        project.display()
                    );
                } else {
                    println!(
                        "\nRecovery: a newer CodeGraph wrote this index. Upgrade CodeGraph to use it."
                    );
                }
            }
            return Ok(vec!["a newer CodeGraph wrote the index".to_string()]);
        }
        Err(error) => return Err(error.into()),
    };
    if status_open.rebuilding {
        // Another process holds the lease exclusively, so nothing of the
        // index is read, only the state slots that name the writer.
        let writer = IndexWriter::observe(&resolved);
        if json_output {
            let mut status = json!({
                "version": VERSION,
                "projectPath": path_json(&project),
                "indexPath": path_json(&index_root),
                "dbPath": path_json(&db),
                "dbExists": db_exists,
                "legacyIndexPresent": legacy_index_present,
                "legacyIndexPaths": paths_json(&legacy_index_paths),
                "daemonRunning": daemon_running,
                "daemonPidPath": path_json(&daemon_pid_path),
                "daemonSocketPath": path_json(&daemon_socket_path),
                "daemonLogPath": path_json(&daemon_log_path),
            });
            if let (Some(status), serde_json::Value::Object(busy)) =
                (status.as_object_mut(), busy_status_fields(writer))
            {
                status.extend(busy);
            }
            print_json(&status)?;
        } else {
            println!("\nCodeGraph Status\n");
            println!("Project: {}", project.display());
            println!("DB Path: {}", db.display());
            println!(
                "State:   {}",
                writer.map_or("rebuilding", IndexWriter::doing)
            );
        }
        return Ok(vec![format!(
            "another process is {} the index",
            writer.map_or("rebuilding", IndexWriter::doing)
        )]);
    }
    let extraction_status = status_open
        .status
        .clone()
        .expect("a non-busy status probe always classifies the namespace");
    let owner_mismatch_recoverable = owner_mismatch_only_reason(&resolved).is_some();
    let lockless_missing =
        extraction_status == ExtractionStatus::Missing && is_lockless_missing_root(&resolved)?;
    let extraction_status_detail = if lockless_missing {
        lockless_missing_detail(&project, &resolved)
    } else {
        status_extraction_detail(&extraction_status, owner_mismatch_recoverable, &project)
    };
    let store = status_open.into_store();
    if store.is_none() {
        if json_output {
            let mut status = json!({
                "initialized": false,
                "version": VERSION,
                "projectPath": path_json(&project),
                "indexPath": path_json(&index_root),
                "lastIndexed": null,
                "dbPath": path_json(&db),
                "dbExists": db_exists,
                "extractionStatus": extraction_status_name(&extraction_status),
                "extractionStatusDetail": extraction_status_detail,
                "legacyIndexPresent": legacy_index_present,
                "legacyIndexPaths": paths_json(&legacy_index_paths),
                "daemonRunning": daemon_running,
                "daemonPidPath": path_json(&daemon_pid_path),
                "daemonSocketPath": path_json(&daemon_socket_path),
                "daemonLogPath": path_json(&daemon_log_path),
            });
            if matches!(&extraction_status, ExtractionStatus::Building { .. }) {
                status["recoveryCommand"] = json!(if uninit_tombstone_present(&resolved) {
                    format!("codegraph init {}", project.display())
                } else {
                    format!("codegraph index --force {}", project.display())
                });
            } else if owner_mismatch_recoverable
                || (matches!(&extraction_status, ExtractionStatus::Outdated { .. })
                    && uninit_tombstone_present(&resolved))
            {
                status["recoveryCommand"] = json!(format!("codegraph init {}", project.display()));
            } else if lockless_missing {
                status["recoveryCommand"] =
                    json!(format!("codegraph init \"{}\"", project.display()));
            }
            print_json(&status)?;
        } else {
            println!("\nCodeGraph Status\n");
            println!("Project: {}", project.display());
            println!("DB Path: {}", db.display());
            println!("State:   {extraction_status}");
            if legacy_index_present {
                println!("Legacy index: present and untouched");
                for path in &legacy_index_paths {
                    println!("  {}", path.display());
                }
            }
            println!(
                "Daemon:  {}",
                if daemon_running { "running" } else { "stopped" }
            );
            match &extraction_status {
                ExtractionStatus::Building { .. } => {
                    println!("Index is not readable while the build is incomplete.");
                    if uninit_tombstone_present(&resolved) {
                        println!(
                            "Recovery: run `codegraph init {}` to rebuild the interrupted index; it still carries an uninit tombstone, which only `init` removes.",
                            project.display()
                        );
                    } else {
                        println!(
                            "Recovery: run `codegraph index --force {}` to rebuild the interrupted index; `codegraph init {}` is also supported.",
                            project.display(),
                            project.display()
                        );
                    }
                }
                ExtractionStatus::Corrupt { .. } if owner_mismatch_recoverable => {
                    println!(
                        "Index belongs to a different filesystem location because the project was moved or copied."
                    );
                    println!(
                        "Recovery: run `codegraph init {}` to replace it.",
                        project.display()
                    );
                }
                ExtractionStatus::Corrupt { .. } => {
                    println!("Manual recovery is required.");
                }
                ExtractionStatus::Missing if lockless_missing => {
                    println!("{extraction_status_detail}");
                }
                ExtractionStatus::Outdated { .. } if uninit_tombstone_present(&resolved) => {
                    println!("Index was built by an older extraction version.");
                    println!(
                        "Recovery: run `codegraph init {}` to rebuild it; it still carries an uninit tombstone, which only `init` removes.",
                        project.display()
                    );
                }
                ExtractionStatus::Outdated { .. } => {
                    println!("Index was built by an older extraction version.");
                    println!(
                        "Recovery: run `codegraph sync {}` to migrate it.",
                        project.display()
                    );
                }
                ExtractionStatus::Replaced { .. } => {
                    println!(
                        "Index database is not the one this index published; nothing is read from it."
                    );
                    println!(
                        "Recovery: run `{}` to rebuild it from the project's files.",
                        replaced_recovery_command(&project)
                    );
                }
                _ => {
                    println!("Not initialized");
                    println!("Run \"codegraph init\" to initialize");
                }
            }
        }
        return Ok(vec![match &extraction_status {
            ExtractionStatus::Missing => "no index has been built".to_string(),
            status => format!("the index is {}", extraction_status_name(status)),
        }]);
    }

    let store = store.expect("Current status retains its corroborated read store");
    let counts = store.counts()?;
    let nodes_by_kind = store.node_counts_by_kind()?;
    let files_by_language = store.file_counts_by_language()?;
    let last_indexed = latest_indexed_at(&store)?;
    let build = IndexBuild::of(&store)?;
    let reindex_recommended = build.reindex_recommended(last_indexed.is_some());
    let resolution_incomplete = store.is_resolution_incomplete()?;
    let pending = codegraph_watch::pending_project_changes(&project, &store)?;
    // The folder status was asked about is in a linked worktree whose files
    // this index, another working tree's, does not hold.
    let worktree_mismatch = worktree_mismatch(&start, &project, &store);
    // Files whose content is current but whose symbols are missing: the content
    // hash behind "up to date" cannot see them (upstream #2336). So are files
    // the index could not read: nothing lists them pending while that lasts.
    let health = FilesMissingSymbols::of(&store)?;
    // Beside each language's file count, how many of its files yielded
    // symbols: a language can be listed in full with nothing in the graph.
    // Files whose parse failed or that could not be read have warnings of
    // their own and do not make a language one without symbols.
    let coverage = LanguageCoverage::of(&store, &health)?;
    // What `--strict` fails. A file the index has not stored yet has no row
    // and so no zero to count, only a pending change, which is why pending
    // changes fail it as much as a language without symbols does.
    let mut incomplete = Vec::new();
    if resolution_incomplete {
        incomplete.push("a resolution pass was interrupted".to_string());
    }
    if !pending.is_empty() {
        incomplete.push(format!(
            "{} source change(s) are pending",
            format_number(pending.total() as i64)
        ));
    }
    if !health.needs_reindex.is_empty() {
        incomplete.push(format!(
            "{} file(s) are missing their symbols",
            format_number(health.needs_reindex.len() as i64)
        ));
    }
    if !coverage.unparsed_languages.is_empty() {
        incomplete.push(format!(
            "no symbols came from {}",
            coverage
                .unparsed_languages
                .iter()
                .map(|language| language.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    if json_output {
        let mut index_obj = json!({
            "builtWithVersion": build.version,
            "builtWithExtractionVersion": build.extraction_version,
            "currentExtractionVersion": codegraph_store::CURRENT_EXTRACTION_VERSION,
            "reindexRecommended": reindex_recommended,
            "filesNeedingReindex": health.needs_reindex.len(),
            "filesWithParseErrors": health.parse_errors.len(),
            "filesWithReadErrors": health.read_errors.len(),
        });
        // #1187: surface the interrupted-index state ONLY when the marker is set,
        // so a healthy index's status JSON is byte-identical to a pre-#1187 build.
        if resolution_incomplete {
            index_obj["partial"] = json!(true);
        }
        let mut status = json!({
            "initialized": true,
            "version": VERSION,
            "projectPath": path_json(&project),
            "indexPath": path_json(&index_root),
            "lastIndexed": last_indexed.map(iso_like_millis),
            "fileCount": counts.file_count,
            "nodeCount": counts.node_count,
            "edgeCount": counts.edge_count,
            "dbSizeBytes": db_size,
            "backend": "rusqlite",
            "journalMode": store.journal_mode()?,
            "nodesByKind": map_counts(nodes_by_kind.clone()),
            "languages": files_by_language.iter().filter(|(_, c)| *c > 0).map(|(l, _)| l).collect::<Vec<_>>(),
            "filesByLanguage": map_counts(files_by_language.iter().filter(|(_, c)| *c > 0).cloned().collect()),
            // Files that yielded a symbol, for the languages expected to.
            "parsedFilesByLanguage": coverage
                .parsed_files_by_language
                .iter()
                .map(|(language, parsed)| (language.as_str().to_string(), json!(parsed)))
                .collect::<serde_json::Map<_, _>>(),
            // Of those, the languages with files and no symbols at all.
            "unparsedLanguages": coverage
                .unparsed_languages
                .iter()
                .map(|language| language.as_str())
                .collect::<Vec<_>>(),
            "pendingChanges": {
                "added": pending.added.len(),
                "modified": pending.modified.len(),
                "removed": pending.removed.len(),
                "addedPaths": pending.added,
                "modifiedPaths": pending.modified,
                "removedPaths": pending.removed,
            },
            "worktreeMismatch": worktree_mismatch.as_ref().map(|mismatch| json!({
                "worktreeRoot": path_json(&mismatch.worktree_root),
                "indexRoot": path_json(&mismatch.index_root),
            })),
            "index": index_obj,
                "dbPath": path_json(&db),
                "dbExists": db_exists,
                "extractionStatus": extraction_status_name(&extraction_status),
                "extractionStatusDetail": extraction_status.to_string(),
                "legacyIndexPresent": legacy_index_present,
                "legacyIndexPaths": paths_json(&legacy_index_paths),
                "daemonRunning": daemon_running,
            "daemonPidPath": path_json(&daemon_pid_path),
            "daemonSocketPath": path_json(&daemon_socket_path),
            "daemonLogPath": path_json(&daemon_log_path),
        });
        if wal_size > 0 {
            status["walSizeBytes"] = json!(wal_size);
        }
        print_json(&status)?;
        return Ok(incomplete);
    }

    println!("\nCodeGraph Status\n");
    println!("Project: {}\n", project.display());
    if let Some(mismatch) = &worktree_mismatch {
        println!(
            "\u{26a0} {}\n",
            codegraph_watch::worktree_mismatch_warning(mismatch, codegraph_watch::Reader::User)
        );
    }
    println!("Index Statistics:");
    println!("  Files:     {}", format_number(counts.file_count));
    println!("  Nodes:     {}", format_number(counts.node_count));
    println!("  Edges:     {}", format_number(counts.edge_count));
    println!("  DB Size:   {:.2} MB", db_size as f64 / 1024.0 / 1024.0);
    print_wal_status(wal_size, db_size);
    println!("  Backend:   rusqlite - bundled SQLite");
    println!("  Journal:   {}\n", store.journal_mode()?);
    println!("  DB Path:   {}", db.display());
    println!(
        "  Daemon:    {}\n",
        if daemon_running { "running" } else { "stopped" }
    );
    println!("Nodes by Kind:");
    for (kind, count) in nodes_by_kind {
        println!("  {kind:15} {}", format_number(count));
    }
    println!("\nFiles by Language:");
    for (language, count) in files_by_language {
        let with_symbols = coverage
            .parsed_short_of(&language, count)
            .map(|parsed| format!("  ({} with symbols)", format_number(parsed)))
            .unwrap_or_default();
        println!("  {language:15} {}{with_symbols}", format_number(count));
    }
    if !pending.is_empty() {
        println!(
            "\nPending sync: {} added, {} modified, {} removed",
            pending.added.len(),
            pending.modified.len(),
            pending.removed.len()
        );
        for (label, paths) in [
            ("added", &pending.added),
            ("modified", &pending.modified),
            ("removed", &pending.removed),
        ] {
            for path in paths {
                println!("  {label:8} {}", escape_name(path));
            }
        }
    }
    let missing_symbols = health.warnings();
    let mut warnings = missing_symbols.clone();
    warnings.extend(coverage.warnings());
    if !warnings.is_empty() {
        println!();
        for line in &warnings {
            println!("⚠ {line}");
        }
    }
    if resolution_incomplete {
        println!(
            "\n⚠ Index is PARTIAL: a resolution pass was interrupted, so some call\n  edges are missing. Run `codegraph sync` to heal it.\n"
        );
    } else if !pending.is_empty() {
        println!(
            "\nIndex has {} pending source change(s). Run `codegraph sync`.\n",
            pending.total()
        );
    } else if missing_symbols.is_empty() {
        println!("\nIndex is up to date\n");
    } else {
        println!();
    }
    Ok(incomplete)
}

fn print_wal_status(wal_size: u64, db_size: u64) {
    if wal_size > 0 {
        println!("  WAL Size:  {:.2} MB", wal_size as f64 / 1024.0 / 1024.0);
    }
    if wal_size > codegraph_store::wal_valve_threshold_bytes().max(db_size) {
        println!(
            "⚠ WAL is larger than both the configured limit and the database; stop live CodeGraph processes, then run `codegraph sync` to recover it safely."
        );
    }
}

fn extraction_status_name(status: &codegraph_store::ExtractionStatus) -> &'static str {
    match status {
        codegraph_store::ExtractionStatus::Current => "current",
        codegraph_store::ExtractionStatus::Building { .. } => "building",
        codegraph_store::ExtractionStatus::Uninitialized => "uninitialized",
        codegraph_store::ExtractionStatus::Missing => "missing",
        codegraph_store::ExtractionStatus::Outdated { .. } => "outdated",
        codegraph_store::ExtractionStatus::Future { .. } => "future",
        codegraph_store::ExtractionStatus::Corrupt { .. } => "corrupt",
        codegraph_store::ExtractionStatus::Replaced { .. } => "replaced",
    }
}

fn owner_mismatch_only_reason(
    paths: &codegraph_core::IndexPaths,
) -> Option<codegraph_store::CorruptReason> {
    let classification = codegraph_store::classify(paths);
    let reason = match classification.status() {
        ExtractionStatus::Corrupt {
            reason: reason @ CorruptReason::OwnerMismatch { .. },
        } => reason.clone(),
        _ => return None,
    };
    let mut present = false;
    for index in 0..2 {
        match classification.slot(index) {
            SlotOutcome::Absent => {}
            SlotOutcome::Invalid(CorruptReason::OwnerMismatch { .. }) => present = true,
            SlotOutcome::Valid(_) | SlotOutcome::FutureProtocol(_) | SlotOutcome::Invalid(_) => {
                return None;
            }
        }
    }
    present.then_some(reason)
}

fn owner_mismatch_recovery_error(project: &Path, reason: &CorruptReason) -> String {
    format!(
        "CodeGraph index state in {} is corrupt: {reason}; the index belongs to a different filesystem location because the project was moved or copied; run `codegraph init {}` to replace it",
        project.display(),
        project.display()
    )
}

fn status_extraction_detail(
    status: &ExtractionStatus,
    owner_mismatch_recoverable: bool,
    project: &Path,
) -> String {
    match status {
        ExtractionStatus::Corrupt { reason } if owner_mismatch_recoverable => format!(
            "{reason}; the index belongs to a different filesystem location because the project was moved or copied; run `codegraph init {}` to replace it",
            project.display()
        ),
        ExtractionStatus::Corrupt { reason } => {
            format!("{reason}; manual recovery is required")
        }
        ExtractionStatus::Replaced { reason } => format!(
            "{reason}; run `{}` to rebuild it from the project's files",
            replaced_recovery_command(project)
        ),
        _ => status.to_string(),
    }
}

/// The command that rebuilds a replaced database: a sync rebuilds it from the
/// project's files, as it migrates an outdated index.
fn replaced_recovery_command(project: &Path) -> String {
    format!("codegraph sync {}", project.display())
}

#[cfg(test)]
mod status_contract_tests {
    //! `status --json` names each `extractionStatus` for the scripts and agents
    //! that match on it: a new state adds a name and renames none, and each
    //! detail keeps its text.
    use super::{
        IndexWriter, busy_status_fields, extraction_status_name, path_json, paths_json,
        status_extraction_detail,
    };
    use codegraph_store::{CorruptReason, ExtractionStatus, ReplacedReason};
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};

    const REPLACED_REASONS: [ReplacedReason; 3] = [
        ReplacedReason::BindingMissing,
        ReplacedReason::BindingMismatch,
        ReplacedReason::StampMissing,
    ];

    fn corrupt() -> ExtractionStatus {
        ExtractionStatus::Corrupt {
            reason: CorruptReason::SequenceExhausted { sequence: u64::MAX },
        }
    }

    #[test]
    fn every_extraction_status_keeps_its_json_name() {
        for (status, name) in [
            (ExtractionStatus::Current, "current"),
            (ExtractionStatus::Building { built: 24 }, "building"),
            (ExtractionStatus::Uninitialized, "uninitialized"),
            (ExtractionStatus::Missing, "missing"),
            (ExtractionStatus::Outdated { built: 23 }, "outdated"),
            (ExtractionStatus::Future { built: 25 }, "future"),
            (corrupt(), "corrupt"),
        ] {
            assert_eq!(extraction_status_name(&status), name, "{status}");
        }
        for reason in REPLACED_REASONS {
            let status = ExtractionStatus::Replaced { reason };
            assert_eq!(extraction_status_name(&status), "replaced", "{status}");
        }
    }

    #[test]
    fn a_replaced_detail_gives_its_reason_and_the_sync_that_rebuilds_it() {
        let project = Path::new("/work/app");
        for reason in REPLACED_REASONS {
            let status = ExtractionStatus::Replaced { reason };
            assert_eq!(
                status_extraction_detail(&status, false, project),
                format!(
                    "{reason}; run `codegraph sync /work/app` to rebuild it from the project's files"
                ),
            );
        }
    }

    #[test]
    fn the_details_of_the_other_states_keep_their_text() {
        let project = Path::new("/work/app");
        for (status, detail) in [
            (ExtractionStatus::Current, "current"),
            (
                ExtractionStatus::Building { built: 24 },
                "building (extraction version 24)",
            ),
            (
                ExtractionStatus::Uninitialized,
                "uninitialized (interrupted uninit)",
            ),
            (ExtractionStatus::Missing, "missing"),
            (
                ExtractionStatus::Outdated { built: 23 },
                "outdated (built with extraction version 23)",
            ),
            (
                ExtractionStatus::Future { built: 25 },
                "future (built with extraction version 25)",
            ),
            (
                corrupt(),
                "index state sequence is exhausted at 18446744073709551615; no successor can be \
                 published; manual recovery is required",
            ),
        ] {
            assert_eq!(status_extraction_detail(&status, false, project), detail);
        }
    }

    /// While another process holds the lease, `rebuilding` stays `true`
    /// whichever process it is, the other fields keep the values they had
    /// before `writer` was added, and `writer` names a rebuild for
    /// `building`, a sync for `current`, and nothing for any other state.
    #[test]
    fn a_busy_status_keeps_rebuilding_true_and_names_the_writer() {
        let mut cases = vec![
            (ExtractionStatus::Building { built: 24 }, json!("rebuild")),
            (ExtractionStatus::Current, json!("sync")),
            (ExtractionStatus::Uninitialized, Value::Null),
            (ExtractionStatus::Missing, Value::Null),
            (ExtractionStatus::Outdated { built: 23 }, Value::Null),
            (ExtractionStatus::Future { built: 25 }, Value::Null),
            (corrupt(), Value::Null),
        ];
        cases.extend(
            REPLACED_REASONS.map(|reason| (ExtractionStatus::Replaced { reason }, Value::Null)),
        );
        for (status, writer) in cases {
            assert_eq!(
                busy_status_fields(IndexWriter::of(&status)),
                json!({
                    "initialized": false,
                    "lastIndexed": null,
                    "rebuilding": true,
                    "writer": writer,
                    "extractionStatus": null,
                    "extractionStatusDetail": "rebuilding",
                }),
                "{status}"
            );
        }
        assert_eq!(IndexWriter::Rebuild.doing(), "rebuilding");
        assert_eq!(IndexWriter::Sync.doing(), "syncing");
    }

    /// A UTF-8 path is given as serializing the path itself gives it, so the
    /// JSON of a UTF-8 project is what it was.
    #[test]
    fn a_utf8_path_reads_as_the_path_itself_serializes() {
        let paths = [
            PathBuf::from("/work/app"),
            PathBuf::from("/work/app/.codegraph/codegraph.db"),
            PathBuf::from("/work/café/日本"),
            PathBuf::from("C:\\work\\app"),
            PathBuf::from(""),
        ];
        for path in &paths {
            assert_eq!(
                path_json(path),
                serde_json::to_value(path).unwrap(),
                "{path:?}"
            );
        }
        assert_eq!(paths_json(&paths), serde_json::to_value(paths).unwrap());
        assert_eq!(paths_json(&[]), json!([]));
    }

    /// A path that is not UTF-8 reads lossily, each such byte as U+FFFD,
    /// where serializing the path itself fails.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_reads_lossily() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/work/app\xFF"));
        assert!(serde_json::to_value(path).is_err());
        assert_eq!(path_json(path), json!("/work/app\u{FFFD}"));
    }
}

fn cmd_search(
    search: String,
    path: Option<PathBuf>,
    limit: i64,
    kind: Option<String>,
    json_output: bool,
    strict: bool,
) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let paths = codegraph_core::IndexPaths::resolve(
        &project,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )?;
    let config = Config::load_for_paths(None, &paths)?;
    let deprioritize = Arc::new(DeprioritizeMatcher::load_for_paths(&paths, &config));
    let kinds = kind
        .as_deref()
        .map(parse_node_kind)
        .transpose()?
        .into_iter()
        .collect();
    let mut results = search_nodes(
        &store,
        &search,
        &SearchOptions {
            kinds,
            languages: Vec::new(),
            limit: Some(limit),
            offset: Some(0),
            seed_names: Vec::new(),
            deprioritize: Some(deprioritize),
        },
        &project_name_tokens(&project),
    )?;
    if results.iter().all(|r| r.node.name != search)
        && let Some(resolved) = resolve_gdscript_class_member(&store, &search)?
    {
        results = resolved
            .into_iter()
            .map(|node| SearchResult { node, score: 1.0 })
            .collect();
    }
    let is_empty = results.is_empty();
    if json_output {
        let output = results.iter().map(SearchOutput::from).collect::<Vec<_>>();
        print_json_pretty(&output)?;
    } else if is_empty {
        println!("No results found for \"{search}\"");
    } else {
        println!("\nSearch Results for \"{search}\":\n");
        for result in results {
            println!("{}", format_search_result_line(&result));
            println!(
                "  {}:{}",
                escape_name(&result.node.file_path),
                result.node.start_line
            );
            if let Some(signature) = &result.node.signature {
                println!("  {signature}");
            }
            println!();
        }
    }
    if strict && is_empty {
        bail!("codegraph search: no results found for \"{search}\"");
    }
    Ok(())
}

/// Human-readable one-line summary of a search hit. Results are listed
/// best-match-first, so the raw FTS `score` (not a 0..1 fraction) is NOT shown —
/// rendering `score * 100` produced nonsensical values like `12042%` (upstream
/// #1045). The score stays in the `--json` output for sorting/thresholding.
fn format_search_result_line(result: &SearchResult) -> String {
    format!("{:<12}{}", result.node.kind, node_name(&result.node))
}

/// The filters of `codegraph files`, applied before any output format.
struct FilesFilters {
    /// A path prefix (`--filter`).
    filter: Option<String>,
    /// A language name (`--language`).
    language: Option<String>,
    /// A glob (`--pattern`).
    pattern: Option<String>,
    /// Only the test files (`Some(true)`, `--tests`) or none of them
    /// (`Some(false)`, `--no-tests`), by the predicate `--json` reports as
    /// `isTest`.
    tests: Option<bool>,
}

fn cmd_files(
    path: Option<PathBuf>,
    filters: FilesFilters,
    format: FilesFormat,
    max_depth: Option<usize>,
    json_output: bool,
) -> Result<()> {
    let FilesFilters {
        filter,
        language,
        pattern,
        tests,
    } = filters;
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let mut files = store.all_files()?;
    // A prefix or pattern names the files any of its readings names
    // (`path_readings`), so a printed path lists the file it was printed for.
    if let Some(filter) = filter {
        let prefixes: Vec<(String, String)> = path_readings(&filter)
            .map(|prefix| (prefix.to_string(), format!("./{prefix}")))
            .collect();
        files.retain(|f| {
            prefixes
                .iter()
                .any(|(prefix, alt)| f.path.starts_with(prefix) || f.path.starts_with(alt))
        });
    }
    if let Some(language) = language {
        files.retain(|f| f.language.as_str() == language);
    }
    if let Some(pattern) = pattern {
        let patterns: Vec<_> = path_readings(&pattern).collect();
        files.retain(|f| {
            patterns
                .iter()
                .any(|pattern| glob_matches(pattern, &f.path))
        });
    }
    if let Some(tests) = tests {
        files.retain(|f| is_test_path(&f.path) == tests);
    }
    for file in &mut files {
        file.node_count = store.node_count_by_file_path(&file.path)?;
    }
    if json_output {
        let output = files.iter().map(FileOutput::from).collect::<Vec<_>>();
        print_json_pretty(&output)?;
        return Ok(());
    }
    if files.is_empty() {
        println!("No files found matching the criteria.");
        return Ok(());
    }
    match format {
        FilesFormat::Flat => print_files_flat(&files),
        FilesFormat::Grouped => print_files_grouped(&files),
        FilesFormat::Package => print_files_by_package(&project, &files)?,
        FilesFormat::Tree => print_files_tree(&files, max_depth),
    }
    Ok(())
}

/// Whether `CODEGRAPH_DEBUG` is truthy (`"1"`/`"true"`). Retained ONLY as the
/// back-compat translation into a debug log level (see [`effective_log_level`]);
/// RUST_LOG is the primary knob. The old `[codegraph debug]` stderr traces are
/// now `tracing::debug!` events that the EnvFilter gates, so this no longer
/// gates any print directly.
fn debug_enabled() -> bool {
    matches!(
        std::env::var("CODEGRAPH_DEBUG").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// Resolve the effective base log level for the reloadable level filter. This
/// value only sets the reload layer's floor; the EnvFilter (from RUST_LOG)
/// filters on top. Because the two combine with AND, the base must never sit
/// BELOW what RUST_LOG asks for — so when RUST_LOG is set we open the base to
/// `trace` and let the EnvFilter be the sole gate. When RUST_LOG is unset,
/// `CODEGRAPH_DEBUG=1` bumps the base to `debug` for back-compat with the old
/// `[codegraph debug]` traces; otherwise the config level is used unchanged.
fn effective_log_level(config_level: &str) -> String {
    if std::env::var_os("RUST_LOG").is_some() {
        return "trace".to_string();
    }
    if debug_enabled() {
        return "debug".to_string();
    }
    config_level.to_string()
}

/// The project's rendezvous identities for one debug line, or the fail-closed
/// diagnostic when the configured index root is unsafe. Debug output must never
/// reconstruct a path the resolver refused.
fn describe_rendezvous(project_root: &Path) -> String {
    match (
        codegraph_daemon::daemon_pid_path(project_root),
        codegraph_daemon::recorded_socket_path(project_root),
    ) {
        (Ok(pid_path), Ok(socket_path)) => {
            format!(
                "pid={} socket={}",
                pid_path.display(),
                socket_path.display()
            )
        }
        (Err(error), _) | (_, Err(error)) => format!("(unresolved: {error})"),
    }
}

fn emit_serve_startup_debug(
    project_root: &Path,
    explicit_path: bool,
    has_codegraph: bool,
    mode: &ServeMode,
) {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    let db = db_path(project_root).ok();
    let db_display = db
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(unresolved)".to_string());
    let db_exists = db.as_ref().map(|p| p.is_file()).unwrap_or(false);
    tracing::debug!(
        %exe,
        %cwd,
        explicit_path,
        default_project = %project_root.display(),
        db = %db_display,
        db_exists,
        has_codegraph_dir = has_codegraph,
        mode = ?mode,
        "serve startup"
    );
}

/// The default project `serve --mcp` starts with, from its launch folder
/// `search_from` and the stdio resolver's `resolution` of it: the root the
/// resolver found (a usable ancestor, or exactly one indexed sub-project).
/// A launch folder the root guard refused is kept as given: the MCP layer
/// refuses it again and the session has no default project, so no ancestor
/// is walked up to and nothing at or above the folder is probed. Otherwise
/// `lifecycle` walks up for an interrupted or outdated index, which the
/// resolver does not count as usable; a refused root it lands on is refused
/// again where the session starts.
fn serve_default_root(
    search_from: &Path,
    resolution: &codegraph_mcp::ServerRootResolution,
    lifecycle: impl FnOnce(&Path) -> PathBuf,
) -> PathBuf {
    if let Some(root) = &resolution.root {
        return root.clone();
    }
    let launch_folder_refused = resolution
        .refusal
        .as_ref()
        .is_some_and(|refused| refused.spelled == resolution.search_from);
    if launch_folder_refused {
        return search_from.to_path_buf();
    }
    lifecycle(search_from)
}

fn cmd_serve(
    path: Option<PathBuf>,
    mcp: bool,
    no_watch: bool,
    http: bool,
    http_addr: String,
    detach: bool,
) -> Result<()> {
    if http && mcp {
        anyhow::bail!(
            "`--mcp` and `--http` are mutually exclusive: `--mcp` serves MCP over stdio, `--http` serves it over streamable-HTTP. Pick one."
        );
    }
    if detach && !http {
        anyhow::bail!(
            "`--detach` is only meaningful with `--http` (background HTTP MCP server). For stdio `serve --mcp`, the shared daemon already runs in the background automatically."
        );
    }
    if http {
        return cmd_serve_http(path, &http_addr, detach);
    }
    let explicit_path = path.is_some();
    let search_from = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    // A server started with `--path` answers only for its project: the pin
    // is that folder as given, made absolute.
    let pinned = explicit_path.then(|| search_from.clone());
    let pinned = pinned.as_deref();
    let resolution = codegraph_mcp::resolve_server_root(&search_from, true);
    let project_root = serve_default_root(&search_from, &resolution, resolve_project_path_optional);
    if resolution.via_subproject_scan {
        let relative = project_root
            .strip_prefix(&resolution.search_from)
            .unwrap_or(&project_root)
            .display();
        eprintln!(
            "[CodeGraph MCP] No index at or above {}; adopted the single indexed sub-project {relative} as the default project.",
            resolution.search_from.display()
        );
    }
    let project = Some(project_root.clone());
    if mcp {
        // Stop-the-bleed home guard: an IDE (e.g. Kiro) launches `serve --mcp`
        // with CWD=$HOME, which would otherwise spawn a daemon and run a
        // home-wide catch-up sync that pegs a CPU indexing the entire home
        // tree. When the resolved root is one no background service may run
        // against ($HOME, the filesystem root, a folder above $HOME, a WSL
        // drive root, a system or credential folder), serve tools off any
        // existing index the MCP layer still opens, but run NO daemon,
        // watcher, or catch-up, and attach to no daemon already serving it.
        // A real project nested under $HOME is unaffected.
        if let Some(reason) = codegraph_watch::live_services_refusal_reason(&project_root) {
            tracing::info!(
                %reason,
                "no project root; tools still answer off an existing index if present"
            );
            // A FOREGROUND stdio process like `Direct`: it answers tool calls off
            // any existing index, opening the DB per request, so it must be
            // visible to `codegraph mcp list` too — this is exactly the
            // IDE-launched `CWD=$HOME` case that command exists to surface.
            let _registry = register_stdio_mcp_process(project.as_deref(), pinned.is_some());
            return serve_direct_no_services(
                project,
                &project_root,
                no_watch,
                &search_from,
                pinned,
            );
        }
        let has_codegraph = codegraph_dir(&project_root)
            .map(|d| d.is_dir())
            .unwrap_or(false);
        let mode = select_serve_mode(daemon_opt_out(), is_daemon_internal(), has_codegraph);
        emit_serve_startup_debug(&project_root, pinned.is_some(), has_codegraph, &mode);
        // Read once, for the handler the stdio front end builds below: the
        // daemon, the hand-rolled server above and `serve --http` never build
        // an index.
        let stdio_auto_init = || auto_init::for_stdio_session(&search_from);
        match mode {
            ServeMode::Direct => {
                let _registry = register_stdio_mcp_process(project.as_deref(), pinned.is_some());
                return serve_direct(
                    project,
                    &project_root,
                    no_watch,
                    pinned,
                    stdio_auto_init(),
                    &search_from,
                );
            }
            ServeMode::BeDaemon => {
                // The daemon is started with `--path <root>` but is pinned by
                // nothing: each of its sessions is pinned or not by its own
                // client hello.
                // The daemon loads THIS project's own watch config itself, from
                // the resolved index root, so nothing is passed down here. The
                // startup gate below validates state/owner/tombstone under a
                // bounded SHARED index lease and RETAINS it across pid/socket
                // publication, so a concurrent `uninit --force` cannot interleave.
                // An index an older extraction version built is upgraded first:
                // the gate admits only `Current`, and nothing else upgrades it.
                // A failed upgrade stops this daemon before the gate. A database
                // the namespace did not publish only the gate's own read finds,
                // so that refusal is answered by a rebuild and one more gate.
                upgrade_outdated_index_for_daemon(&project_root)
                    .context("running as detached MCP daemon")?;
                return run_daemon_behind_its_gate(&project_root)
                    .context("running as detached MCP daemon");
            }
            ServeMode::SpawnOrProxy => {
                let _registry = register_stdio_mcp_process(project.as_deref(), pinned.is_some());
                return serve_spawn_or_proxy(
                    project,
                    &project_root,
                    no_watch,
                    pinned,
                    stdio_auto_init(),
                    &search_from,
                );
            }
        }
    }
    eprintln!("\nCodeGraph daemon/watch server\n");
    eprintln!("Daemon and watcher startup is wired here for tasks 24/25.");
    eprintln!("Use `codegraph serve --mcp` to start the committed MCP stdio server.");
    Ok(())
}

/// Register THIS process in the global PID-keyed MCP registry and return the
/// guard that removes the entry when serving ends (stdin EOF is the ordinary
/// shutdown path). Registered from all THREE foreground stdio exits — `Direct`,
/// `SpawnOrProxy`, and the refused-root guard's `serve_direct_no_services` —
/// the processes a user sees in their process list, and never from `BeDaemon`,
/// which already holds the per-project `daemon.pid` lock and would otherwise be
/// counted twice.
///
/// `project` is recorded ONLY when the user actually passed `--path`
/// (`explicit_path`). A bare `serve --mcp` defaults `project` to its cwd, but cwd
/// is merely where the process started: with nothing pinned it resolves a project
/// per request, so recording cwd would claim a default it does not have. The field
/// is purely informational either way — nothing filters on it: a server started
/// with `--path` answers only for its project, but a bare one, or an older
/// codegraph, can open any indexed project — so an absent value is the honest
/// one, and `codegraph mcp list` renders it as `<none>`.
///
/// A registry failure NEVER breaks `serve --mcp`: MCP availability outranks
/// observability, so an unwritable state dir is warned about and serving
/// continues unregistered. No signal handlers are installed either — a killed
/// or crashed process leaves a stale entry on purpose, which is exactly what
/// [`codegraph_daemon::mcp_registry::prune_dead`] self-heals on the next read.
fn register_stdio_mcp_process(
    project: Option<&Path>,
    explicit_path: bool,
) -> Option<McpRegistryGuard> {
    use codegraph_daemon::mcp_registry::{self, McpServerInfo};

    let pid = std::process::id();
    let info = McpServerInfo {
        pid,
        project: explicit_path
            .then_some(project)
            .flatten()
            .map(|path| path.display().to_string()),
        transport: "stdio".to_string(),
        started_at: mcp_registry::now_millis(),
        version: VERSION.to_string(),
    };
    match mcp_registry::write_entry(&info) {
        Ok(_) => Some(McpRegistryGuard { pid }),
        Err(error) => {
            tracing::warn!(
                %error,
                "could not register this stdio MCP process; serving anyway (`codegraph mcp list` \
                 will not show it)"
            );
            None
        }
    }
}

/// Best-effort removal of this process's own MCP registry entry on scope exit.
/// A crash is covered by the next read's prune, so this is a courtesy, not a
/// correctness requirement.
struct McpRegistryGuard {
    pid: u32,
}

impl Drop for McpRegistryGuard {
    fn drop(&mut self) {
        let _ = codegraph_daemon::mcp_registry::remove_entry(self.pid);
    }
}

/// `serve --http`: serve MCP over streamable-HTTP (rmcp). Two modes selected by
/// `--path`. With `--path`: PINNED — resolve the project (find-up), REQUIRE an
/// on-disk index (hard-error otherwise — never self-index), and pin it as the
/// default. Without `--path`: GLOBAL — no pinned default, no startup index
/// requirement; each tool call MUST carry its own `projectPath` (the HTTP analog
/// of the Kiro/Qoder bare global entry).
///
/// HTTP servers are keyed by BIND ADDR in a GLOBAL registry (not `.codegraph/`),
/// so this path also does self-healing conflict detection: prune dead entries,
/// error out if a LIVE server already binds the same addr, and (when free) note
/// any other running servers. `--detach` spawns a background child (via the
/// generalized daemon detach primitive) and the parent registers it + exits;
/// foreground (default) registers itself and blocks on `serve_http`.
fn cmd_serve_http(path: Option<PathBuf>, http_addr: &str, detach: bool) -> Result<()> {
    use codegraph_daemon::http_registry::{self, HttpMode, HttpServerInfo};

    let addr = resolve_http_addr(http_addr)?;
    let addr_key = addr.to_string();

    // With `--path`, the server answers a `projectPath` only when it names
    // its project: the pin is the folder as given, made absolute.
    let (project, mode, pinned) = match path.map(given_path).transpose()? {
        // A folder the root guard refuses is pinned as given: the server says
        // so once at startup and refuses it on every call. Nothing walks up
        // from it or asks the file system about it first, so an index above
        // it is not served and a network path is not touched.
        Some(start) if codegraph_core::root_guard::sensitive_refusal(&start).is_some() => {
            (Some(start.clone()), HttpMode::Pinned, Some(start))
        }
        Some(start) => {
            let project = resolve_project_path_optional(&start);
            let db = db_path(&project)?;
            if !db.is_file() {
                anyhow::bail!(
                    "`serve --http --path` requires an indexed project, but no index was found at {}. Run `codegraph init {}` (or `codegraph index`) first.",
                    db.display(),
                    project.display(),
                );
            }
            (Some(project), HttpMode::Pinned, Some(start))
        }
        None => (None, HttpMode::Global, None),
    };

    // The detached child re-invokes this same command with the internal marker
    // set. It IS the background server: register itself and run the foreground
    // serve path (never re-detach, never re-run conflict detection — the parent
    // already did that before spawning).
    if is_http_detach_internal() {
        let info = HttpServerInfo {
            pid: std::process::id(),
            addr: addr_key.clone(),
            mode,
            project: project.as_ref().map(|p| p.display().to_string()),
            started_at: http_registry::now_millis(),
            version: VERSION.to_string(),
            log_file: Some(http_log_path(&addr_key).display().to_string()),
            boot_id: None,
            start_ticks: None,
        }
        .with_process_start();
        let _ = http_registry::write_entry(&info);
        let _guard = HttpRegistryGuard::new(addr_key);
        return serve_http_impl(project, addr, pinned);
    }

    // Parent path: self-heal the registry, then detect conflicts.
    http_registry::prune_dead();
    if let Some(existing) = http_registry::live_entry_for(&addr_key) {
        print_http_conflict(&existing);
        anyhow::bail!(
            "an HTTP MCP server is already running on {addr_key} (pid {}, started {}); stop it with `codegraph http stop {addr_key}` or choose a different --http-addr",
            existing.pid,
            format_started_at(existing.started_at),
        );
    }
    note_other_running_servers(&addr_key);

    if detach {
        let exe = std::env::current_exe().context("resolving current executable for --detach")?;
        let log_file = http_log_path(&addr_key);
        if let Some(parent) = log_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pid =
            codegraph_daemon::spawn_detached_http(&exe, &addr_key, project.as_deref(), &log_file)
                .context("spawning detached HTTP MCP server")?;
        let info = HttpServerInfo {
            pid,
            addr: addr_key.clone(),
            mode,
            project: project.as_ref().map(|p| p.display().to_string()),
            started_at: http_registry::now_millis(),
            version: VERSION.to_string(),
            log_file: Some(log_file.display().to_string()),
            boot_id: None,
            start_ticks: None,
        }
        .with_process_start();
        http_registry::write_entry(&info).context("writing HTTP registry entry")?;
        println!(
            "started HTTP MCP server on {addr_key} (pid {pid}), logs: {}",
            log_file.display()
        );
        return Ok(());
    }

    // Foreground (default): register self, run serve_http (blocking); the Drop
    // guard best-effort removes the entry on graceful exit.
    let info = HttpServerInfo {
        pid: std::process::id(),
        addr: addr_key.clone(),
        mode,
        project: project.as_ref().map(|p| p.display().to_string()),
        started_at: http_registry::now_millis(),
        version: VERSION.to_string(),
        log_file: None,
        boot_id: None,
        start_ticks: None,
    }
    .with_process_start();
    let _ = http_registry::write_entry(&info);
    let _guard = HttpRegistryGuard::new(addr_key);
    match &project {
        Some(project) => tracing::debug!(
            %addr,
            project = %project.display(),
            "serve --http (pinned)"
        ),
        None => tracing::debug!(
            %addr,
            "serve --http (global): per-call projectPath, no pinned default"
        ),
    }
    serve_http_impl(project, addr, pinned)
}

/// True when this process is the detached HTTP child (re-invoked by
/// [`codegraph_daemon::spawn_detached_http`] with the internal marker set).
fn is_http_detach_internal() -> bool {
    std::env::var(codegraph_daemon::CODEGRAPH_HTTP_DETACH_INTERNAL).as_deref() == Ok("1")
}

/// Log-file path for a detached HTTP server: `<registry_dir>/<addr-sanitized>.log`.
fn http_log_path(addr_key: &str) -> PathBuf {
    codegraph_daemon::http_registry::registry_dir().join(format!(
        "{}.log",
        codegraph_daemon::http_registry::sanitize_addr(addr_key)
    ))
}

/// Best-effort removal of this process's own registry entry on scope exit
/// (graceful foreground shutdown / detached child exit). A crash is covered by
/// the next-start prune, so this is a courtesy, not a correctness requirement.
struct HttpRegistryGuard {
    addr_key: String,
}

impl HttpRegistryGuard {
    fn new(addr_key: String) -> Self {
        Self { addr_key }
    }
}

impl Drop for HttpRegistryGuard {
    fn drop(&mut self) {
        let _ = codegraph_daemon::http_registry::remove_entry(&self.addr_key);
    }
}

/// Print a running instance's details for a same-addr conflict (pid, mode,
/// project, started, log) so the user sees exactly what is holding the addr.
fn print_http_conflict(info: &codegraph_daemon::http_registry::HttpServerInfo) {
    eprintln!(
        "  running: {} (pid {}, mode {}, project {}, started {}{})",
        info.addr,
        info.pid,
        info.mode.as_str(),
        info.project.as_deref().unwrap_or("<global>"),
        format_started_at(info.started_at),
        info.log_file
            .as_deref()
            .map(|l| format!(", log {l}"))
            .unwrap_or_default(),
    );
}

/// After confirming the requested addr is free, note any OTHER live servers so
/// the user knows multiple instances are running.
fn note_other_running_servers(addr_key: &str) {
    let others: Vec<_> = codegraph_daemon::http_registry::live_entries()
        .into_iter()
        .filter(|info| info.addr != addr_key)
        .collect();
    if others.is_empty() {
        return;
    }
    let list = others
        .iter()
        .map(|info| format!("{} (pid {})", info.addr, info.pid))
        .collect::<Vec<_>>()
        .join(", ");
    eprintln!(
        "Note: {} other HTTP MCP server(s) running: {list}",
        others.len()
    );
}

/// Format an epoch-ms timestamp as an RFC3339 local string, falling back to the
/// raw millis when the time crate cannot render it.
fn format_started_at(started_at_ms: u64) -> String {
    let secs = i64::try_from(started_at_ms / 1000).unwrap_or(0);
    OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|dt| {
            dt.to_offset(time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC))
                .format(&Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| format!("{started_at_ms} ms"))
}

/// Resolve a `--http-addr` string to a bind `SocketAddr`, accepting IP literals
/// (`127.0.0.1:8111`, `[::1]:8111`) AND hostnames (`localhost:8111`). Uses
/// `ToSocketAddrs` so `localhost` resolves through the OS resolver; when it
/// yields both IPv6 and IPv4 loopbacks the first IPv4 is preferred so a plain
/// `localhost` binds `127.0.0.1` (keeping curl-to-127.0.0.1 predictable),
/// falling back to the first resolved address otherwise.
fn resolve_http_addr(http_addr: &str) -> Result<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    let mut addrs = http_addr.to_socket_addrs().with_context(|| {
        format!(
            "invalid --http-addr {http_addr:?}: expected <host>:<port> (e.g. 127.0.0.1:8111 or localhost:8111)"
        )
    })?;
    let first = addrs
        .next()
        .ok_or_else(|| anyhow!("--http-addr {http_addr:?} resolved to no socket address"))?;
    if first.is_ipv4() {
        return Ok(first);
    }
    Ok(addrs.find(std::net::SocketAddr::is_ipv4).unwrap_or(first))
}

/// Indirection to `codegraph_mcp::serve_http` (streamable-HTTP via rmcp, the
/// sole HTTP transport). `pinned` is the `--path` the server was started
/// with, which every session is pinned by.
fn serve_http_impl(
    default_project: Option<PathBuf>,
    addr: std::net::SocketAddr,
    pinned: Option<PathBuf>,
) -> Result<()> {
    codegraph_mcp::serve_http_with_project_services(
        default_project,
        addr,
        explicit_project_services(false),
        pinned,
    )
    .context("serving MCP over streamable-HTTP")
}

/// `codegraph http list`: prune dead entries, then print a table of the
/// background HTTP MCP servers that may be running (ADDR | PID | MODE |
/// PROJECT | STARTED | LOG). An entry whose pid now runs another program is
/// left out.
fn cmd_http_list() -> Result<()> {
    let servers = codegraph_daemon::http_registry::running_entries();
    print_http_table(&servers);
    Ok(())
}

/// `codegraph http status [<addr>]`: with an addr, print detail for that one
/// server; without, behave like `list` plus a running-count note.
fn cmd_http_status(addr: Option<String>) -> Result<()> {
    let servers = codegraph_daemon::http_registry::running_entries();
    match addr {
        Some(addr) => match servers.iter().find(|info| info.addr == addr) {
            Some(info) => {
                println!("addr:    {}", info.addr);
                println!("pid:     {}", info.pid);
                println!("mode:    {}", info.mode.as_str());
                println!("project: {}", info.project.as_deref().unwrap_or("<global>"));
                println!("started: {}", format_started_at(info.started_at));
                println!("version: {}", info.version);
                println!("log:     {}", info.log_file.as_deref().unwrap_or("-"));
            }
            None => println!("No HTTP MCP server running on {addr}."),
        },
        None => {
            print_http_table(&servers);
            if !servers.is_empty() {
                println!("({} HTTP MCP server(s) running)", servers.len());
            }
        }
    }
    Ok(())
}

/// `codegraph http stop <addr>`: find the live server on `addr`, send it a
/// graceful terminate (SIGTERM on unix / TerminateProcess on windows), wait
/// briefly, and remove its registry entry. The signal goes only to a pid the
/// OS shows running that server: a pid that runs another program gets no
/// signal and loses its entry, and one the OS says nothing about gets no
/// signal and keeps its entry.
fn cmd_http_stop(addr: &str) -> Result<()> {
    use codegraph_daemon::http_registry::{self, EntryHolder};

    let addr_key = resolve_http_addr(addr)
        .map(|resolved| resolved.to_string())
        .unwrap_or_else(|_| addr.to_string());
    let info =
        http_registry::live_entry_for(&addr_key).or_else(|| http_registry::live_entry_for(addr));
    let Some(info) = info else {
        println!("No HTTP MCP server running on {addr}.");
        return Ok(());
    };
    match http_registry::entry_holder(&info) {
        EntryHolder::Server => {}
        EntryHolder::NotServer(why) => {
            http_registry::remove_entry(&info.addr);
            println!("{}", http_not_server_message(&info, &why));
            return Ok(());
        }
        EntryHolder::Unknown => {
            println!("{}", http_unknown_holder_message(&info));
            return Ok(());
        }
    }
    let delivered = codegraph_daemon::terminate_pid(info.pid);
    for _ in 0..50 {
        if !codegraph_daemon::is_process_alive(info.pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    codegraph_daemon::http_registry::remove_entry(&info.addr);
    if delivered {
        println!(
            "stopped HTTP MCP server on {} (pid {})",
            info.addr, info.pid
        );
    } else {
        println!(
            "removed stale registry entry for {} (pid {} did not accept the terminate signal)",
            info.addr, info.pid
        );
    }
    Ok(())
}

/// What `http stop` reports after removing the entry `info`, whose pid is not
/// the server the entry registered, without signalling that pid.
fn http_not_server_message(
    info: &codegraph_daemon::http_registry::HttpServerInfo,
    why: &codegraph_daemon::http_registry::NotServer,
) -> String {
    use codegraph_daemon::http_registry::NotServer;

    let (pid, addr) = (info.pid, &info.addr);
    let what = match why {
        NotServer::OtherProgram { runs: Some(runs) } => {
            format!("runs `{runs}`, which is not a CodeGraph HTTP server")
        }
        NotServer::OtherProgram { runs: None } => "is not a CodeGraph HTTP server".to_string(),
        NotServer::StartedLater { started_at } => format!(
            "started {}, after the server on {addr} was registered ({}), so it is not that server",
            format_started_at(*started_at),
            format_started_at(info.started_at),
        ),
    };
    format!(
        "Process {pid} {what}; it was sent no signal. Removed the stale registry entry for \
         {addr}, which named it."
    )
}

/// What `http stop` reports when the OS says nothing about the pid the entry
/// `info` names: no signal went out and the entry stays, so say how to stop
/// the process by hand.
fn http_unknown_holder_message(info: &codegraph_daemon::http_registry::HttpServerInfo) -> String {
    let (pid, addr) = (info.pid, &info.addr);
    let entry = codegraph_daemon::http_registry::registry_file(
        &codegraph_daemon::http_registry::registry_dir(),
        addr,
    );
    let stop = if cfg!(windows) {
        format!("taskkill /PID {pid} /F")
    } else {
        format!("kill {pid}")
    };
    format!(
        "CodeGraph could not tell what process {pid} runs, so it was sent no signal and the \
         registry entry for {addr} was kept. If it is the CodeGraph HTTP server on {addr}, stop \
         it with `{stop}`; if it is not, delete {}.",
        entry.display()
    )
}

/// `codegraph mcp list`: prune dead entries, then report the live FOREGROUND
/// stdio MCP processes (`serve --mcp`) — pid, project, start time, version — so
/// a user can tell WHO is holding an index and HOW to stop it.
///
/// We deliberately print stop GUIDANCE instead of offering `mcp stop` (decision
/// A of the rev55 plan): entries are PID-keyed, so a stale entry whose pid was
/// reused by an unrelated process would make us terminate an innocent process,
/// and this workspace has no portable way to prove process instance identity.
///
/// Every branch exits 0, including the unreadable-registry one: this is a
/// diagnostic command, and failing hard while the user is already debugging
/// would be hostile.
fn cmd_mcp_list(json: bool) -> Result<()> {
    match codegraph_daemon::mcp_registry::live_entries() {
        codegraph_daemon::mcp_registry::RegistryRead::Available(servers) => {
            if json {
                print_json_pretty(&json!({ "servers": servers }))
            } else {
                print_mcp_table(&servers);
                Ok(())
            }
        }
        codegraph_daemon::mcp_registry::RegistryRead::Unavailable { path, error } => {
            let path = path.display().to_string();
            if json {
                // `servers` stays an array so a consumer never has to guess the
                // shape; the extra key is what marks the outage.
                print_json_pretty(&json!({
                    "servers": [],
                    "registryUnavailable": { "path": path, "error": error },
                }))
            } else {
                println!("registry unavailable at {path}: {error}");
                println!(
                    "Cannot tell which stdio MCP servers are running. Find them with your OS \
                     process tools (look for `codegraph serve --mcp`), then stop one with {}.",
                    mcp_stop_command()
                );
                Ok(())
            }
        }
    }
}

/// Render the live stdio MCP processes, or a friendly empty state. LAUNCH PROJECT
/// goes LAST and is never truncated: unlike the HTTP table (whose selector, ADDR,
/// is both short and first), here the project path is the field a human reads to
/// recognize a stale row, so clipping it would defeat the purpose.
///
/// The column is LAUNCH PROJECT, not PROJECT, because that is all the entry knows:
/// it is the `--path` the server was started with (`<none>` for a bare launch).
/// A server started with `--path` answers only for its project, which a launch
/// at a folder such as the home directory takes from its client's workspace;
/// a bare server, or an older codegraph, can open any indexed project. Nothing
/// in the CLI treats it as a scope.
fn print_mcp_table(servers: &[codegraph_daemon::mcp_registry::McpServerInfo]) {
    if servers.is_empty() {
        println!("No stdio MCP servers registered.");
        println!(
            "Note: older codegraph versions do not register; find those with your OS process \
             tools (look for `codegraph serve --mcp`)."
        );
        return;
    }
    println!(
        "{:>7} {:<27} {:<12} LAUNCH PROJECT",
        "PID", "STARTED", "VERSION"
    );
    for info in servers {
        println!(
            "{:>7} {:<27} {:<12} {}",
            info.pid,
            format_started_at(info.started_at),
            info.version,
            info.project.as_deref().unwrap_or("<none>"),
        );
    }
    println!(
        "({} stdio MCP server(s) registered as running). LAUNCH PROJECT is the `--path` each \
         server started with. A server started with one answers only for its project; one \
         shown as `<none>`, or one older than this version, can open any indexed project. A pid \
         can be reused, so confirm one is still codegraph with `{}` before stopping it with `{}` \
         — closing the client that launched it is cleaner.",
        servers.len(),
        mcp_identity_check_command(),
        mcp_stop_command()
    );
}

/// The platform-appropriate command a HUMAN runs to stop a listed process. See
/// [`cmd_mcp_list`] for why we only ever print this.
fn mcp_stop_command() -> &'static str {
    if cfg!(windows) {
        "taskkill /PID <pid> /F"
    } else {
        "kill <pid>"
    }
}

/// The platform-appropriate command that shows WHAT a pid actually is, printed
/// wherever we offer [`mcp_stop_command`].
///
/// Registry entries are PID-keyed and liveness is checked by pid alone, never by
/// process identity, so a stale entry whose pid was reused names an innocent
/// process. Decision A of the rev55 plan refuses to terminate BECAUSE identity is
/// unprovable here; presenting the pid as proven while handing over a stop
/// command would contradict that, so the user is asked to confirm it first.
fn mcp_identity_check_command() -> &'static str {
    if cfg!(windows) {
        "tasklist /FI \"PID eq <pid>\""
    } else {
        "ps -p <pid> -o command="
    }
}

/// PURE text generator for "a stdio MCP server may be holding this index
/// database" guidance. Inputs in, `String` out — no IO, no environment read, no
/// clock — which is what makes every branch unit-testable even though one of its
/// two call sites (the `RemoveDatabase` failure) cannot have its FAILURE driven
/// from a test (decision B of the rev55 plan: `RebuildFault` exposes no DB
/// removal hook, and a black-box attempt fails EARLIER, at database open).
///
/// `holders` is EVERY live registry entry, never a subset. A server started with
/// `--path` answers only for its project (`codegraph_mcp::pin_refusal`), but a
/// bare server opens any indexed project a per-call `projectPath` names, and so
/// does a server of an older codegraph whatever its launch project, and a launch
/// at the home directory answers for the workspace root its client reports.
/// Narrowing by the recorded project would therefore hide real holders —
/// exactly the Windows rebuild failure this guidance exists to explain. Every row
/// names its own launch project so a reader can still tell the rows apart.
///
/// `registry_unavailable` carries `(path, error)` when the registry could not be
/// read at all. An unreadable registry deliberately renders the SAME branch as an
/// empty one: informationally both mean "we found no holder and cannot prove there
/// is none", so the actionable advice is identical. The outage only adds a line
/// naming the path, so the user can still tell the two apart.
///
/// Timestamps are NOT rendered here: [`format_started_at`] reads the local UTC
/// offset, which would make this function impure and its output TZ-dependent.
/// The text points at `codegraph mcp list` for start times instead.
fn index_holder_guidance(
    holders: &[codegraph_daemon::mcp_registry::McpServerInfo],
    registry_unavailable: Option<(&str, &str)>,
) -> String {
    let mut out = String::new();
    if holders.is_empty() {
        out.push_str(
            "No codegraph stdio MCP server is registered at all, but that does not prove none is \
             holding this index database:\n",
        );
        if let Some((path, error)) = registry_unavailable {
            out.push_str(&format!(
                "  - the stdio MCP registry at {path} could not be read ({error}), so this check \
                 cannot tell either way;\n  - even a readable registry can be empty because \
                 nothing has registered yet;\n"
            ));
        } else {
            out.push_str("  - nothing has registered yet, so the registry is empty;\n");
        }
        out.push_str(
            "  - codegraph 0.40.x and earlier never register at all, so they never appear here.\n",
        );
    } else {
        out.push_str(
            "Every registered codegraph stdio MCP server is listed below — any of them may be \
             holding this index database open. Each row names the project the server was LAUNCHED \
             for. A server started with --path answers only for its project; one launched without \
             it, or by a codegraph older than this one, can open any indexed project, so the list \
             is not narrowed by launch project, which does not limit which index an older or \
             unpinned server may hold.\n",
        );
        for info in holders {
            let launched_for = match info.project.as_deref() {
                Some(project) => format!("launched for {project}"),
                None => "launched without --path, so it can open any indexed project".to_string(),
            };
            out.push_str(&format!(
                "  - pid {} (codegraph {}) — {launched_for}\n",
                info.pid, info.version
            ));
        }
        out.push_str(
            "That list only covers servers that register: codegraph 0.40.x and earlier never did.\n",
        );
    }
    out.push_str(&format!(
        "Look for `codegraph serve --mcp` with your OS process tools (`pgrep -af 'codegraph serve \
         --mcp'` on unix, `tasklist` or Task Manager on Windows). A registered pid is not proof of \
         identity — it may have been reused — so confirm it with `{}` before stopping the holder \
         with `{}`; closing the client that launched it is cleaner. `codegraph mcp list` shows \
         every registered server with its start time.\n",
        mcp_identity_check_command(),
        mcp_stop_command()
    ));
    out
}

/// Every live stdio MCP registry entry, plus `(path, error)` when the registry
/// could not be read at all — the ONE read behind both holder diagnostics.
///
/// There is deliberately no project-narrowed variant. An entry's `project` is the
/// path its `serve --mcp` was LAUNCHED with, not the set of databases it can open:
/// a bare server, or an older codegraph, reaches any indexed project a client's
/// absolute `projectPath` names (`codegraph-mcp/src/roots.rs`,
/// `resolve_project_arg`). Filtering by that field would drop genuine holders,
/// which is precisely how a Windows rebuild came to fail with no holder named.
fn mcp_live_entries() -> (
    Vec<codegraph_daemon::mcp_registry::McpServerInfo>,
    Option<(String, String)>,
) {
    match codegraph_daemon::mcp_registry::live_entries() {
        codegraph_daemon::mcp_registry::RegistryRead::Available(entries) => (entries, None),
        codegraph_daemon::mcp_registry::RegistryRead::Unavailable { path, error } => {
            (Vec::new(), Some((path.display().to_string(), error)))
        }
    }
}

/// Warn BEFORE the destructive rebuild when a registered stdio MCP server may
/// hold this project's index database. Advisory only: it never fails, never
/// changes the exit code, and prints nothing when there is no live server to name,
/// so a successful `index` against an empty registry emits its previous bytes
/// exactly.
///
/// Reports EVERY live server rather than the ones whose recorded project contains
/// `project`. A server started with `--path` answers only for its project, but a
/// bare server, a server of an older codegraph and a launch at the home directory
/// may still open this index — see [`mcp_live_entries`] — so narrowing by the
/// recorded project silently drops the holder in the very scenario this warning
/// exists for: a server launched elsewhere that a client has since asked to open
/// this one. Over-warning costs a few stderr lines before a destructive rebuild,
/// and only when a server is actually registered; under-warning costs the user
/// the Windows failure with nobody named.
///
/// An unreadable registry stays SILENT here (a debug event only). It reports
/// nothing about a holder, and a line on every single `index` run would be noise
/// the user cannot act on; the same outage IS surfaced on the failure path, where
/// it finally matters.
fn warn_if_stdio_mcp_may_hold_index(project: &Path) {
    let (holders, unavailable) = mcp_live_entries();
    if holders.is_empty() {
        if let Some((path, error)) = unavailable {
            tracing::debug!(
                %path,
                %error,
                "could not read the stdio MCP registry before rebuilding this index"
            );
        }
        return;
    }
    eprintln!(
        "Warning: rebuilding the index for {} deletes its database files, and a process still \
         holding them makes that delete fail (the Windows failure mode).",
        project.display()
    );
    eprint!("{}", index_holder_guidance(&holders, None));
}

/// Append holder guidance to the CLI's presentation of a `RemoveDatabase`
/// failure — the exact Windows failure point, where `std::fs::remove_file` on an
/// open `codegraph.db` cannot succeed. The store-layer message
/// (`cannot remove database artifact {path}: {source}`) is a statement of fact
/// and is left untouched; this only adds "who may be holding it, and how to stop
/// it" AFTER it, and the original error chain is neither wrapped nor swallowed.
///
/// Reports EVERY live registered server, exactly like the PRE-WARNING path — a
/// bare server, a server of an older codegraph and a launch at the home directory
/// may open this index whatever project they recorded, so neither path may
/// filter on it (see [`mcp_live_entries`]). Two independent reasons converge here:
/// all this error hands us is a database path rather than the server instance
/// that owns an open handle. An over-inclusive list is strictly better than
/// hiding the actual holder, and each row names its own launch project so a
/// reader can still tell which is which.
///
/// Deliberately NOT integration-tested (decision B of the rev55 plan): the
/// private `RebuildFault` hook cannot inject a DB removal failure, and a
/// black-box attempt fails EARLIER, at database open. The text is covered by
/// [`index_holder_guidance`]'s unit tests; this wiring is confirmed by a
/// hands-on walk-through.
fn index_removal_holder_guidance(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(
        |cause| match cause.downcast_ref::<codegraph_store::RebuildError>() {
            Some(codegraph_store::RebuildError::RemoveDatabase { .. }) => Some(()),
            _ => None,
        },
    )?;
    let (holders, unavailable) = mcp_live_entries();
    let unavailable = unavailable
        .as_ref()
        .map(|(path, error)| (path.as_str(), error.as_str()));
    Some(index_holder_guidance(&holders, unavailable))
}

#[cfg(test)]
mod index_holder_guidance_tests {
    use super::{
        index_holder_guidance, index_removal_holder_guidance, mcp_identity_check_command,
        mcp_stop_command,
    };
    use codegraph_daemon::mcp_registry::McpServerInfo;
    use std::path::PathBuf;

    fn entry(pid: u32, project: Option<&str>) -> McpServerInfo {
        McpServerInfo {
            pid,
            project: project.map(str::to_string),
            transport: "stdio".to_string(),
            started_at: 1_700_000_000_123,
            version: "0.41.0".to_string(),
        }
    }

    /// Branch A — every holder's PID is named, alongside the platform stop
    /// command a HUMAN runs (decision A: we print it, we never run it).
    #[test]
    fn with_holders_names_every_pid_and_the_stop_command() {
        let text =
            index_holder_guidance(&[entry(4321, Some("/work/alpha")), entry(9876, None)], None);

        assert!(
            text.contains("4321") && text.contains("9876"),
            "every holder pid must be named: {text:?}"
        );
        assert!(
            text.contains(mcp_stop_command()),
            "the platform stop command must be offered as guidance: {text:?}"
        );
        assert!(
            text.contains("/work/alpha"),
            "a pinned holder must name the project it serves: {text:?}"
        );
        assert!(
            text.contains("--path"),
            "a holder with no project must be explained (started without --path): {text:?}"
        );
        assert!(
            text.contains("does not limit which index"),
            "a row's project is the one its server was LAUNCHED for; presenting it as a limit on \
             what that server can open is the defect this text must not repeat: {text:?}"
        );
        assert!(
            text.contains("0.40.x"),
            "the registered set is not exhaustive; legacy builds never register: {text:?}"
        );
        assert!(
            !text.contains("does not prove"),
            "the found-a-holder branch must not read like the nothing-found one: {text:?}"
        );
        assert!(
            text.contains(mcp_identity_check_command()) && text.contains("reused"),
            "a registered pid is not proof of identity, so the user must be told to confirm \
             it before stopping it: {text:?}"
        );
        assert!(
            text.ends_with('\n'),
            "guidance is printed with `eprint!`, so it must end with a newline: {text:?}"
        );
    }

    /// Branch B, readable-but-empty — must name BOTH causes at once: nothing has
    /// registered yet, AND `<=0.40.x` never registers, so absence is not proof.
    #[test]
    fn without_holders_covers_empty_and_legacy_causes() {
        let text = index_holder_guidance(&[], None);

        assert!(
            text.contains("does not prove"),
            "absence of a registered holder must not be presented as proof: {text:?}"
        );
        assert!(
            text.contains("registered yet"),
            "cause 1: the registry may simply be empty: {text:?}"
        );
        assert!(
            text.contains("0.40.x"),
            "cause 2: legacy builds never register at all: {text:?}"
        );
        assert!(
            text.contains("codegraph serve --mcp") && text.contains("OS process tools"),
            "the user must be told what to look for, and with what: {text:?}"
        );
        assert!(
            text.contains(mcp_stop_command()),
            "the platform stop command must be offered here too: {text:?}"
        );
        assert!(
            !text.contains("could not be read"),
            "a readable-but-empty registry must not be reported as an outage: {text:?}"
        );
        assert!(text.ends_with('\n'), "must end with a newline: {text:?}");
    }

    /// Branch B, unreadable — same actionable advice, plus the registry path and
    /// error so the outage is distinguishable from a genuinely empty registry.
    /// All THREE causes are spelled out here (unreadable / possibly-empty /
    /// legacy) so no reader concludes the check was authoritative.
    #[test]
    fn unreadable_registry_renders_the_nothing_found_branch_with_its_path() {
        let text = index_holder_guidance(
            &[],
            Some(("/state/codegraph/mcp", "Not a directory (os error 20)")),
        );

        assert!(
            text.contains("/state/codegraph/mcp") && text.contains("Not a directory (os error 20)"),
            "the outage must name the registry path and the error: {text:?}"
        );
        assert!(
            text.contains("could not be read"),
            "the outage must be stated as an outage: {text:?}"
        );
        assert!(
            text.contains("registered yet"),
            "a readable registry could ALSO have been empty; say so: {text:?}"
        );
        assert!(
            text.contains("0.40.x"),
            "legacy builds never register at all, outage or not: {text:?}"
        );
        assert!(
            text.contains("codegraph serve --mcp") && text.contains(mcp_stop_command()),
            "the advice must stay actionable during an outage: {text:?}"
        );
        assert!(text.ends_with('\n'), "must end with a newline: {text:?}");
    }

    /// The FAILURE path must not narrow by the failing artifact's path because a
    /// server's launch project is informational and does not limit which project
    /// a later MCP request can open. An over-inclusive diagnostic beats hiding the
    /// actual holder.
    #[test]
    fn removal_guidance_reports_a_holder_pinned_outside_the_failing_artifact_path() {
        let dir =
            std::env::temp_dir().join(format!("cg-mcp-removal-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut env = crate::test_env::env_guard();
        env.set(
            codegraph_daemon::mcp_registry::CODEGRAPH_MCP_REGISTRY_DIR,
            &dir,
        );

        let holder = entry(std::process::id(), Some("/unrelated/elsewhere"));
        codegraph_daemon::mcp_registry::write_entry(&holder).unwrap();
        let err = anyhow::Error::new(codegraph_store::RebuildError::RemoveDatabase {
            path: PathBuf::from("/work/project/.codegraph/codegraph.db"),
            source: std::io::Error::other("the process cannot access the file"),
        });

        let text = index_removal_holder_guidance(&err);

        drop(env);
        let _ = std::fs::remove_dir_all(&dir);

        let text = text.expect("a RemoveDatabase failure must carry holder guidance");
        assert!(
            text.contains(&holder.pid.to_string()) && text.contains("/unrelated/elsewhere"),
            "a live registered server must be reported even though the failing artifact does not \
             live under its project: {text:?}"
        );
    }
}

/// Render the running-servers table, or a "none" line when empty.
fn print_http_table(servers: &[codegraph_daemon::http_registry::HttpServerInfo]) {
    if servers.is_empty() {
        println!("No HTTP MCP servers running.");
        return;
    }
    println!(
        "{:<22} {:>7} {:<7} {:<28} {:<25} LOG",
        "ADDR", "PID", "MODE", "PROJECT", "STARTED"
    );
    for info in servers {
        println!(
            "{:<22} {:>7} {:<7} {:<28} {:<25} {}",
            info.addr,
            info.pid,
            info.mode.as_str(),
            truncate_field(info.project.as_deref().unwrap_or("<global>"), 28),
            format_started_at(info.started_at),
            info.log_file.as_deref().unwrap_or("-"),
        );
    }
}

/// Truncate a display field to `max` chars, appending `…` when clipped, so the
/// table columns stay aligned for long project paths.
fn truncate_field(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = value.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod resolve_http_addr_tests {
    use super::resolve_http_addr;
    #[test]
    fn localhost_with_port_resolves_to_loopback() {
        let addr = resolve_http_addr("localhost:12025").expect("localhost:PORT must resolve");
        assert_eq!(addr.port(), 12025);
        assert!(
            addr.ip().is_loopback(),
            "localhost must resolve to a loopback address, got {addr}"
        );
    }

    #[test]
    fn ipv4_literal_resolves() {
        let addr = resolve_http_addr("127.0.0.1:8111").expect("127.0.0.1:PORT must resolve");
        assert_eq!(addr.port(), 8111);
        assert!(addr.ip().is_ipv4());
        assert!(addr.ip().is_loopback());
    }

    #[test]
    fn ipv6_bracketed_literal_resolves() {
        let addr = resolve_http_addr("[::1]:8111").expect("[::1]:PORT must resolve");
        assert_eq!(addr.port(), 8111);
        assert!(addr.ip().is_ipv6());
        assert!(addr.ip().is_loopback());
    }

    #[test]
    fn ipv6_unbracketed_literal_resolves() {
        // `::1:8111` is accepted by std's ToSocketAddrs (parsed as [::1]:8111).
        let addr = resolve_http_addr("::1:8111").expect("::1:8111 must resolve");
        assert_eq!(addr.port(), 8111);
        assert!(addr.ip().is_ipv6());
    }

    #[test]
    fn bogus_host_errors_with_actionable_message() {
        let err = resolve_http_addr("not a host").expect_err("bogus host must error");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("--http-addr") && msg.contains("localhost"),
            "error must be actionable (mention --http-addr + localhost form): {msg}"
        );
    }

    #[test]
    fn missing_port_errors() {
        resolve_http_addr("localhost").expect_err("host with no port must error");
    }
}

#[cfg(test)]
mod normalize_lexical_tests {
    use super::{absolute_path, normalize_lexical};
    use std::path::{Path, PathBuf};

    #[test]
    fn cwd_dot_has_no_trailing_curdir_segment() {
        let normalized = absolute_path(".");
        assert!(
            normalized.is_absolute(),
            "absolute_path(.) must be absolute: {}",
            normalized.display()
        );
        assert!(
            !normalized.to_string_lossy().ends_with("/."),
            "absolute_path(.) must not carry a trailing /. segment: {}",
            normalized.display()
        );
        assert_eq!(
            normalized,
            std::env::current_dir().unwrap(),
            "absolute_path(.) must equal the cwd verbatim"
        );
    }

    #[test]
    fn already_clean_absolute_path_is_unchanged() {
        let clean = PathBuf::from("/tmp/codegraph-project");
        assert_eq!(normalize_lexical(&clean), clean);
    }

    #[test]
    fn strips_curdir_and_folds_parentdir() {
        assert_eq!(
            normalize_lexical(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(
            normalize_lexical(Path::new("/a/b/.")),
            PathBuf::from("/a/b")
        );
    }
}

/// Whether `serve --mcp` should start background writer services (live watcher +
/// catch-up sync) for `project_root`.
///
/// An explicit `--path` pins query resolution but is not permission to create an
/// index namespace. Services therefore start only for an existing index root;
/// both bare and explicit launches against an unindexed project remain read-only
/// and leave `codegraph init` as the sole creator of `.codegraph`.
fn should_run_serve_services(_explicit_path: bool, project_root: &Path) -> bool {
    codegraph_dir(project_root)
        .map(|directory| directory.is_dir())
        .unwrap_or(false)
}

fn serve_direct(
    project: Option<PathBuf>,
    project_root: &Path,
    no_watch: bool,
    pinned: Option<&Path>,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
) -> Result<()> {
    let run_services = should_run_serve_services(pinned.is_some(), project_root);
    // The watcher and the catch-up run with the writer slot (see
    // `start_direct_writer`). Both are skipped for a root no background
    // service may run against ($HOME, the filesystem root, a folder above
    // $HOME, a system or credential folder), which gets no writer slot either
    // — `sync_project_once` at $HOME walks the entire home tree and pegs a CPU
    // at 99% — and for a bare serve from an unindexed cwd, so the cwd is never
    // self-indexed (keeps it adoptable via roots/list).
    let writer = if run_services && should_run_daemon_services(project_root) {
        match codegraph_daemon::try_acquire_writer_lock(project_root, "direct")? {
            codegraph_daemon::WriterAcquireResult::Acquired(guard) => {
                Some(start_direct_writer(project_root, guard, no_watch))
            }
            codegraph_daemon::WriterAcquireResult::Taken { pid_path, existing } => {
                bail!(
                    "{}",
                    codegraph_daemon::writer_lock_held_message(existing.as_ref(), &pid_path)
                );
            }
        }
    } else {
        None
    };
    // A refused root still asks for its watcher, which Layer A
    // (`watch_disabled_reason`) refuses, saying why.
    let _watcher = (run_services && writer.is_none())
        .then(|| start_direct_watcher(project_root, no_watch, None));
    serve_direct_stdio(
        project,
        explicit_project_services(no_watch),
        auto_init,
        start,
        pinned,
    )
}

/// What a direct writer runs while it holds the project's writer slot: the
/// watcher and the catch-up sync. The slot is checked before each watcher
/// sync and every [`codegraph_daemon::WRITER_SLOT_CHECK_INTERVAL`]. Once it is
/// lost (another process holds the file `writer.pid` names now, or the file
/// stayed missing for the grace period), both stop, the lock is released, and
/// the session goes on serving reads, saying why on stderr.
struct DirectWriter {
    // Dropped first, so no check runs while the watcher stops.
    _monitor: codegraph_daemon::WriterSlotMonitor,
    /// Taken out and stopped once the slot is lost.
    _watcher: Arc<std::sync::Mutex<Option<codegraph_watch::ProjectWatcher>>>,
    _catch_up_done: Arc<AtomicBool>,
}

/// Start what a direct writer runs with `guard`, the project's writer slot.
fn start_direct_writer(
    project_root: &Path,
    guard: codegraph_daemon::WriterLockGuard,
    no_watch: bool,
) -> DirectWriter {
    let slot = Arc::new(codegraph_daemon::WriterSlotKeeper::new(guard));
    // Shared by the watcher's syncs and the catch-up, so a lost slot refuses
    // their queued lease loops and interrupts a running one.
    let cancel = codegraph_watch::SyncCancellation::new();
    let gate: Arc<dyn Fn() -> bool + Send + Sync> = {
        let slot = Arc::clone(&slot);
        let cancel = cancel.clone();
        Arc::new(move || {
            let held = slot.still_held();
            if !held {
                cancel.cancel();
            }
            held
        })
    };
    // Watcher startup stays here (pre-handshake). Layer A
    // (`watch_disabled_reason`) already refuses to walk HOME, the filesystem
    // root or any other refused root, so a home-rooted launch never exhausts
    // inotify. Restarting the watcher against a project root adopted later
    // from the `initialize` roots (Layer B) would require McpServer to own the
    // watcher lifecycle across crates; it is deferred — the adopted root still
    // serves tools and is reconciled by the background catch-up sync, just
    // without a live watch.
    let watcher = Arc::new(std::sync::Mutex::new(start_direct_watcher(
        project_root,
        no_watch,
        Some((gate, cancel.clone())),
    )));
    // Background catch-up of edits made while the server was down (#905). It runs
    // on a detached worker thread; `server.run` proceeds immediately so the FIRST
    // tools/call NEVER waits on the reconcile. Bind the flag to keep it alive (a
    // future status surface can read it); it is intentionally never awaited.
    let catch_up_done = spawn_catch_up(project_root, cancel.clone());
    let monitor = codegraph_daemon::monitor_writer_slot(
        slot,
        codegraph_daemon::WRITER_SLOT_CHECK_INTERVAL,
        {
            let watcher = Arc::clone(&watcher);
            move |reason| {
                cancel.cancel();
                tracing::warn!(%reason, "gave up the project's writer slot; auto-sync stopped");
                // stdout carries JSON-RPC only; MCP hosts log stderr.
                eprintln!("[CodeGraph MCP] {READ_ONLY_SESSION_NOTICE}: {reason}.");
                // A stopped watcher also withdraws its health, so this session
                // no longer reports itself as watching.
                let stopped = watcher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(watcher) = stopped {
                    watcher.stop();
                }
            }
        },
    );
    DirectWriter {
        _monitor: monitor,
        _watcher: watcher,
        _catch_up_done: catch_up_done,
    }
}

/// Serve the direct (pinned) stdio path through the rmcp [`CodeGraphHandler`]
/// (the sole MCP transport). Blocks until stdin EOF. The broad-root/unindexed-cwd
/// adoption handoff keeps the hand-rolled path (`serve_direct_no_services` →
/// [`McpServer::run_until_adoption`]), since rmcp owns its read loop and cannot
/// hand the reader back for the daemon proxy.
///
/// Every stdio session that reaches here gets `auto_init`: with its policy (the
/// host set `CODEGRAPH_MCP_AUTO_INIT=1`), a tool call that finds no index may
/// build the index of the folder the session started in
/// ([`codegraph_mcp::auto_init`]). `pinned` is the `--path` the server was
/// started with: the session answers a `projectPath` only when it names its
/// project.
fn serve_direct_stdio(
    project: Option<PathBuf>,
    project_services: Option<codegraph_mcp::ProjectServiceBroker>,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
    pinned: Option<&Path>,
) -> Result<()> {
    codegraph_mcp::serve_stdio_rmcp_with_auto_init(
        project,
        project_services,
        auto_init,
        Some(start.to_path_buf()),
        pinned.map(Path::to_path_buf),
    )
    .context("running rmcp MCP stdio server")
}

/// Lazy services for repositories selected by an explicit per-call
/// `projectPath`. The shared daemon owns the watcher; the MCP handler retains a
/// passive connection and waits for catch-up once per project/session. Explicit
/// `CODEGRAPH_NO_DAEMON=1` remains an opt-out from this daemon-backed behavior.
fn explicit_project_services(no_watch: bool) -> Option<codegraph_mcp::ProjectServiceBroker> {
    (!daemon_opt_out()).then(|| codegraph_daemon::project_service_broker(no_watch))
}

/// Serves MCP tools off any existing index WITHOUT starting the watcher,
/// daemon, or catch-up sync. Used when the resolved root is one no background
/// service may run against: $HOME or the filesystem root, where background
/// services would index the whole home tree, a folder above $HOME, a WSL
/// drive root, or a system or credential folder.
///
/// A session pinned by `--path` stays pinned: to that folder until it adopts
/// the workspace root its client reports, then to that root.
fn serve_direct_no_services(
    project: Option<PathBuf>,
    _project_root: &Path,
    no_watch: bool,
    start: &Path,
    pinned: Option<&Path>,
) -> Result<()> {
    // Owned `Stdin`/`Stdout` (both `Send + 'static`) so the reader handed back
    // on adoption can move into the rmcp session's tokio runtime, which the
    // borrowed `.lock()` guards (`!Send`) cannot.
    let reader = BufReader::new(io::stdin());
    let stdout = io::stdout();
    let mut server =
        McpServer::new_with_project_services(project, explicit_project_services(no_watch))
            .started_in(Some(start.to_path_buf()))
            .pinned_by_path(pinned.map(Path::to_path_buf));
    match server
        .run_until_adoption(reader, &stdout)
        .context("running MCP stdio server until workspace adoption")?
    {
        RunUntilAdoption::Eof => Ok(()),
        RunUntilAdoption::Adopted {
            project_root,
            handshake,
            reader,
        } => {
            // The adopted project's server, in this process or its daemon's
            // session, reads the client's handshake first; its reply to that
            // `initialize` is dropped, since the client was answered already.
            let (reader, writer) = handshake.hand_over(reader, stdout);
            let pin = pinned.map(|_| project_root.clone());
            serve_adopted_project(reader, writer, project_root, no_watch, pin)
        }
        // MCP 2026-07-28: the rmcp handler answers the session, still with no
        // daemon, watcher or catch-up for the refused root.
        RunUntilAdoption::Inline { first_line, reader } => server
            .serve_inline(first_line, reader, stdout)
            .context("serving an MCP 2026-07-28 session at a root without live services"),
    }
}

/// `pin` is the adopted root itself when the session was started with
/// `--path`: it answers a `projectPath` only when it names that root.
fn serve_adopted_project<R, W>(
    reader: R,
    writer: W,
    project_root: PathBuf,
    no_watch: bool,
    pin: Option<PathBuf>,
) -> Result<()>
where
    R: BufRead + Send + 'static + Unpin,
    W: Write + Send + 'static + Unpin,
{
    let Some(socket_path) = start_daemon_for_adopted_root(&project_root, no_watch) else {
        return codegraph_mcp::rmcp_session::serve_session_rmcp_with_project_services(
            reader,
            writer,
            project_root,
            explicit_project_services(no_watch),
            pin,
        )
        .context("running rmcp MCP stdio server for adopted project");
    };

    // The hello must name the project this session computed; without an
    // identity to compare, the session serves direct as for any mismatch.
    let project_identity = index_paths(&project_root)
        .map(|paths| paths.project_identity().to_string())
        .unwrap_or_default();
    match codegraph_daemon::attach_to_daemon(&socket_path) {
        Ok(client)
            if !project_identity.is_empty()
                && matches!(
                    codegraph_daemon::verify_daemon_hello(&client.hello, &project_identity),
                    Ok(None)
                ) => {}
        Ok(_) => {
            tracing::debug!(
                "serve_adopted: daemon version mismatch or another project's hello; serving direct"
            );
            return codegraph_mcp::rmcp_session::serve_session_rmcp_with_project_services(
                reader,
                writer,
                project_root,
                explicit_project_services(no_watch),
                pin,
            )
            .context("running rmcp MCP stdio server for adopted project");
        }
        Err(err) => {
            tracing::debug!(error = %err, "serve_adopted: daemon preflight failed; serving direct");
            heal_stale_daemon_if_dead(&project_root);
            return codegraph_mcp::rmcp_session::serve_session_rmcp_with_project_services(
                reader,
                writer,
                project_root,
                explicit_project_services(no_watch),
                pin,
            )
            .context("running rmcp MCP stdio server for adopted project");
        }
    }

    // A pinned session tells the daemon its start, the adopted root, and
    // the proxy checks its calls too; an unpinned one names no start, as
    // before.
    let pin = pin.map(codegraph_mcp::Pin::new);
    match codegraph_daemon::run_proxy_from(
        &socket_path,
        &project_identity,
        Some(codegraph_daemon::current_ppid()),
        pin.as_ref().map(|_| project_root.as_path()),
        pin.as_ref().map(|pin| codegraph_daemon::ProxyPin {
            pin,
            anchor: &project_root,
        }),
        reader,
        writer,
    ) {
        Ok(codegraph_daemon::ProxyOutcome::Proxied) => Ok(()),
        Ok(codegraph_daemon::ProxyOutcome::VersionMismatch) => Ok(()),
        // The session failed after it began forwarding the host's messages:
        // the host was answered, so this is the session's error, not an attach
        // that failed.
        Err(err) if codegraph_daemon::proxy_session_failed(&err) => Err(err),
        Err(err) => {
            tracing::debug!(error = %err, "serve_adopted: proxy attach failed");
            heal_stale_daemon_if_dead(&project_root);
            Ok(())
        }
    }
}

fn start_daemon_for_adopted_root(project_root: &Path, no_watch: bool) -> Option<PathBuf> {
    if daemon_opt_out() || is_daemon_internal() || !should_run_daemon_services(project_root) {
        return None;
    }
    if !codegraph_dir(project_root)
        .map(|d| d.is_dir())
        .unwrap_or(false)
    {
        return None;
    }
    if daemon_already_running(project_root) {
        let socket_path = codegraph_daemon::recorded_socket_path(project_root).ok()?;
        tracing::debug!(
            socket_path = %socket_path.display(),
            "adopted-root: attaching to existing daemon"
        );
        return Some(socket_path);
    }
    let Ok(exe) = std::env::current_exe() else {
        return None;
    };
    match codegraph_daemon::spawn_detached_daemon(&exe, project_root, no_watch) {
        Ok(()) => {
            poll_for_daemon_socket(project_root);
            tracing::info!(
                project = %project_root.display(),
                "started shared daemon for adopted project root"
            );
            let socket_path = codegraph_daemon::recorded_socket_path(project_root).ok()?;
            tracing::debug!(
                socket_path = %socket_path.display(),
                "adopted-root: spawned new daemon"
            );
            codegraph_daemon::rendezvous_accepts(&socket_path).then_some(socket_path)
        }
        Err(err) => {
            tracing::warn!(error = %err, "adopted project daemon start failed");
            None
        }
    }
}

/// Whether daemon-style background services (detached daemon, file watcher,
/// catch-up sync) may run against `root`. Returns `false` for a root no index
/// may be built in ($HOME, the filesystem root, a folder above $HOME, a WSL
/// drive root, a system or credential folder); shares the decision with the
/// watcher guard and the daemon via
/// `codegraph_watch::live_services_refusal_reason`.
fn should_run_daemon_services(root: &Path) -> bool {
    codegraph_watch::live_services_refusal_reason(root).is_none()
}

/// Refuses a root no index may be built in, for `init`, `index`,
/// `install --init` and `sync`: everything
/// `codegraph_core::root_guard::indexable_root_refusal` refuses, which is the
/// filesystem root, `$HOME` and every folder above it, a Windows drive root
/// under WSL, a system folder itself, a home credential folder or anything
/// below it, and on Windows a network or device path. There is no override.
/// `sync` ([`sync_project`]) refuses the same roots and adds how to remove an
/// index an earlier version built there ([`sync_refusal_message`]).
fn guard_indexable_root(root: &Path) -> Result<()> {
    guard_indexable_root_with(root, &root_guard::indexable_root_refusal)
}

fn guard_indexable_root_with(root: &Path, guard: RootGuard<'_>) -> Result<()> {
    match guard(root) {
        Some(refused) => bail!("{}", index_refusal_message(root, &refused)),
        None => Ok(()),
    }
}

/// The error `init` and `index` give for a refused root. The filesystem root
/// and `$HOME` keep the words they always had. A system or credential folder
/// and a network path get the refusal an MCP tool call gets for them, which
/// does not offer `codegraph init`.
fn index_refusal_message(root: &Path, refused: &Refused) -> String {
    let refusal = codegraph_mcp::refusal_message(refused);
    let it_is = |what: &str| match &refused.resolved {
        Some(resolved) => format!("it is {what} (resolves to {})", resolved.display()),
        None => format!("it is {what}"),
    };
    let reason = match refused.kind {
        RootRefusal::SensitiveHome => {
            return format!(
                "{refusal}. CodeGraph never indexes a credential or configuration folder in the home directory, or anything inside one."
            );
        }
        RootRefusal::SensitiveSystem => {
            return format!(
                "{refusal}. CodeGraph never indexes a system folder itself; index a project folder inside it instead."
            );
        }
        RootRefusal::NetworkPath => {
            return format!(
                "{refusal}. Keep the project on a local drive; for a project inside WSL, run CodeGraph inside WSL."
            );
        }
        RootRefusal::FilesystemRoot => codegraph_watch::too_broad_root_reason(root)
            .unwrap_or_else(|| it_is("the filesystem root")),
        RootRefusal::HomeDirectory => codegraph_watch::too_broad_root_reason(root)
            .unwrap_or_else(|| it_is("the home directory")),
        RootRefusal::HomeAncestor => it_is("a folder above the home directory"),
        RootRefusal::WslDriveRoot => it_is("a Windows drive root that WSL mounts"),
    };
    format!(
        "refusing to index {}: {reason}. Run `codegraph init`/`index` inside a specific project directory instead.",
        root.display()
    )
}

/// The error `sync` gives for a refused root: the one `index` gives, then how
/// to remove an index an earlier version built in that root.
fn sync_refusal_message(root: &Path, refused: &Refused) -> String {
    format!(
        "{} If an earlier version built an index there, remove it with `codegraph uninit --force {}`.",
        index_refusal_message(root, refused),
        root.display()
    )
}

/// Spawn a ONE-SHOT background catch-up sync that absorbs edits made while the
/// server was down (upstream colby `catchUpSync`, #905). Returns an
/// `Arc<AtomicBool>` flipped to `true` when the background sync finishes, so a
/// status surface could observe completion. The request path MUST NOT block on
/// it: this runs on a detached `std::thread` and is never joined on the
/// handshake / tool-call path. `cancel` refuses its queued lease loop and
/// interrupts a running one.
fn spawn_catch_up(
    project_root: &Path,
    cancel: codegraph_watch::SyncCancellation,
) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let root = project_root.to_path_buf();
    std::thread::spawn(move || {
        match codegraph_watch::sync_project_once_cancellable(&root, &cancel) {
            Ok(outcome) => {
                if let Some(notice) = outcome.unstorable_notice() {
                    tracing::warn!("catch-up sync {notice}");
                }
                let changed = outcome.files_reindexed + outcome.files_removed;
                if changed > 0 {
                    tracing::info!(
                        changed,
                        "caught up {changed} file(s) changed since last run"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "catch-up sync failed");
            }
        }
        thread_done.store(true, Ordering::SeqCst);
    });
    done
}

/// The project's watcher for a direct session. A writer passes the gate its
/// syncs ask first and the cancellation they share with its catch-up.
fn start_direct_watcher(
    project_root: &Path,
    no_watch: bool,
    writer: Option<(
        Arc<dyn Fn() -> bool + Send + Sync>,
        codegraph_watch::SyncCancellation,
    )>,
) -> Option<codegraph_watch::ProjectWatcher> {
    // Include/exclude, debounce, the enable flag, and extension overrides all come
    // from THIS project's own config (its resolved index root), so a direct serve
    // watches exactly the scope its own `index`/`sync` would.
    let mut opts = match codegraph_watch::watch_options_for_project(project_root) {
        Ok(opts) => opts,
        Err(err) => {
            tracing::warn!(error = %err, "could not load project watch config; watcher disabled");
            return None;
        }
    };
    // An explicit `--no-watch` still wins over the project's `watch.enabled`.
    opts.no_watch = opts.no_watch || no_watch;
    opts.on_sync_complete = Some(std::sync::Arc::new(
        |outcome: codegraph_watch::SyncOutcome| {
            tracing::info!(
                files_reindexed = outcome.files_reindexed,
                duration_ms = outcome.duration_ms,
                "auto-synced {} file(s) in {}ms",
                outcome.files_reindexed,
                outcome.duration_ms
            );
        },
    ));
    opts.on_degraded = Some(std::sync::Arc::new(|reason: String| {
        tracing::warn!(%reason, "file watcher degraded");
    }));
    opts.on_sync_error = Some(std::sync::Arc::new(|reason: String| {
        tracing::warn!(%reason, "file watcher warning");
    }));
    if let Some((gate, cancel)) = writer {
        opts.writer_gate = Some(gate);
        opts = opts.with_cancellation(cancel);
    }
    match codegraph_watch::start_serve_watcher(project_root, opts) {
        Ok(Some(watcher)) => {
            tracing::info!("file watcher active — graph will auto-sync on changes");
            Some(watcher)
        }
        Ok(None) => {
            let reason = codegraph_watch::watch_disabled_reason(project_root, no_watch)
                .unwrap_or_else(|| "watching disabled".to_string());
            tracing::info!(%reason, "file watcher disabled");
            None
        }
        Err(err) => {
            tracing::warn!(error = %err, "file watcher failed to start");
            None
        }
    }
}

const DAEMON_SOCKET_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);
const DAEMON_SOCKET_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

/// What a `SpawnOrProxy` serve should do given whether a shared daemon is
/// already live for this project. Split out as a pure decision so the cold vs
/// warm handshake behavior is unit-testable without touching sockets/processes.
#[derive(Debug, PartialEq, Eq)]
pub enum ColdStartAction {
    /// A daemon is ALREADY running: attach to it via the real proxy (the proxy
    /// answers `initialize`/`tools/list` locally and forwards tool calls). Fast.
    ProxyToRunningDaemon,
    /// COLD start (no live daemon): spawn the shared daemon FIRE-AND-FORGET, serve
    /// THIS session DIRECT immediately so the MCP handshake is answered without
    /// waiting on daemon readiness, and retain a passive lease on the daemon in
    /// the background so it stays alive for this session.
    SpawnDaemonAndServeDirect,
}

/// Decide the `SpawnOrProxy` handshake strategy. WARM (daemon live) proxies;
/// COLD spawns the shared daemon fire-and-forget and serves this session direct.
pub fn cold_start_action(daemon_running: bool) -> ColdStartAction {
    if daemon_running {
        ColdStartAction::ProxyToRunningDaemon
    } else {
        ColdStartAction::SpawnDaemonAndServeDirect
    }
}

/// `SpawnOrProxy` serve entry point. On a WARM start (a shared daemon is already
/// live) it attaches via [`run_proxy`], falling back to direct serving only if
/// the attach fails. On a COLD start (no live daemon) it spawns the shared
/// daemon FIRE-AND-FORGET — so the NEXT session attaches warm — and immediately
/// serves THIS session DIRECT, answering the MCP `initialize`/`tools/list`
/// handshake without blocking on daemon socket readiness. This is the fix for
/// the cold-start handshake race (opencode marking codegraph `failed` when the
/// spawn→poll→proxy→heal prelude exceeded its MCP init timeout under load).
/// A background keeper then retains a passive lease on that daemon, so it does
/// not idle-exit while this session lives (upstream #2293).
fn serve_spawn_or_proxy(
    project: Option<PathBuf>,
    project_root: &Path,
    no_watch: bool,
    pinned: Option<&Path>,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
) -> Result<()> {
    tracing::debug!(
        rendezvous = %describe_rendezvous(project_root),
        "serve_spawn_or_proxy: begin"
    );
    let owner = codegraph_daemon::daemon_owner(project_root).ok();
    let may_be_running = owner
        .as_ref()
        .is_some_and(codegraph_daemon::DaemonOwner::may_be_running);
    match cold_start_action(may_be_running) {
        ColdStartAction::ProxyToRunningDaemon => {
            tracing::debug!("serve_spawn_or_proxy: attaching to existing daemon (warm)");
            let answered = owner
                .as_ref()
                .and_then(codegraph_daemon::DaemonOwner::live_socket);
            match proxy_to_running_daemon(project_root, answered, start, pinned) {
                WarmAttach::Proxied(result) => return result,
                WarmAttach::VersionMismatch => match replace_older_daemon(project_root) {
                    DaemonReplacement::Drained => {
                        return serve_after_replacement(
                            project,
                            project_root,
                            no_watch,
                            pinned,
                            auto_init,
                            start,
                        );
                    }
                    DaemonReplacement::Kept(reason) => {
                        // stdout carries JSON-RPC only; MCP hosts log stderr, so a
                        // session that quietly stopped syncing is visible there.
                        eprintln!("[CodeGraph MCP] {READ_ONLY_SESSION_NOTICE}: {reason}.");
                    }
                },
                WarmAttach::Unproven => {
                    return serve_unproven_rendezvous(
                        project,
                        project_root,
                        no_watch,
                        auto_init,
                        start,
                        pinned,
                    );
                }
                WarmAttach::Unavailable => {
                    // A record no daemon answers for, naming a process that may
                    // be one, keeps every daemon out: say so, and how to clear it.
                    if let Some(codegraph_daemon::DaemonOwner::Unresponsive(holder)) = &owner {
                        eprintln!(
                            "[CodeGraph MCP] {READ_ONLY_SESSION_NOTICE}: {}",
                            holder.message()
                        );
                    }
                }
            }
            // A failed transport attach does not grant a second watcher. Keep the
            // request path available as a read-only direct session while the live
            // daemon retains the sole background-writer capability.
            serve_direct_stdio(
                project,
                explicit_project_services(no_watch),
                auto_init,
                start,
                pinned,
            )
        }
        ColdStartAction::SpawnDaemonAndServeDirect => {
            serve_cold_start(project, project_root, no_watch, pinned, auto_init, start)
        }
    }
}

/// The process at the project's daemon rendezvous is not proven to be this
/// user's daemon for it: nothing more goes to that process, its rendezvous is
/// left alone, and the session serves in-process. With the writer slot free
/// (no writer of this user runs) the session takes it and keeps the index live
/// itself; with it taken, most likely by this user's own daemon that the check
/// misjudged, the session serves reads only.
fn serve_unproven_rendezvous(
    project: Option<PathBuf>,
    project_root: &Path,
    no_watch: bool,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
    pinned: Option<&Path>,
) -> Result<()> {
    // stdout carries JSON-RPC only; MCP hosts log stderr.
    eprintln!("[CodeGraph MCP] {UNPROVEN_RENDEZVOUS_NOTICE}");
    let _writer = match start_in_process_writer(project_root, no_watch) {
        InProcessWriter::Started(held) => Some(held),
        InProcessWriter::NotTaken(reason) => {
            eprintln!("[CodeGraph MCP] {READ_ONLY_SESSION_NOTICE}: {reason}.");
            None
        }
    };
    serve_direct_stdio(
        project,
        explicit_project_services(no_watch),
        auto_init,
        start,
        pinned,
    )
}

/// Take the project's writer slot for this process and start what a direct
/// writer runs with it: the watcher and the catch-up.
fn start_in_process_writer(project_root: &Path, no_watch: bool) -> InProcessWriter {
    if !(should_run_serve_services(false, project_root) && should_run_daemon_services(project_root))
    {
        return InProcessWriter::NotTaken("live services are off for this root".to_string());
    }
    match codegraph_daemon::try_acquire_writer_lock(project_root, "direct") {
        Ok(codegraph_daemon::WriterAcquireResult::Acquired(guard)) => {
            InProcessWriter::Started(Box::new(start_direct_writer(project_root, guard, no_watch)))
        }
        Ok(codegraph_daemon::WriterAcquireResult::Taken { existing, .. }) => {
            InProcessWriter::NotTaken(existing.map_or_else(
                || "another process holds the project's writer slot".to_string(),
                |info| format!("PID {} holds the project's writer slot", info.pid),
            ))
        }
        Err(error) => {
            InProcessWriter::NotTaken(format!("the writer slot could not be taken ({error:#})"))
        }
    }
}

/// The lease keeper's in-process fallback for `project_root`.
fn in_process_writer(
    project_root: &Path,
    no_watch: bool,
) -> impl FnMut() -> InProcessWriter + Send + use<> {
    let project_root = project_root.to_path_buf();
    move || start_in_process_writer(&project_root, no_watch)
}

/// Cold: kick off the shared daemon, then serve this session direct immediately.
/// The spawn is best-effort and idempotent — `start_or_attach` (via the daemon's
/// pid lock) makes N concurrent cold sessions converge on at most one daemon,
/// and a failed/lost race just means this session serves direct (which it does
/// anyway). We deliberately do NOT poll or proxy here: that prelude is exactly
/// what blew past opencode's handshake timeout.
fn serve_cold_start(
    project: Option<PathBuf>,
    project_root: &Path,
    no_watch: bool,
    pinned: Option<&Path>,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
) -> Result<()> {
    if spawn_shared_daemon_best_effort(project_root, no_watch) {
        // The detached daemon is the sole writer. This foreground process exists
        // only to answer the first MCP handshake without waiting for socket
        // readiness; starting another watcher/catch-up here recreated the exact
        // dual-writer race #1740 guards against.
        //
        // The daemon is also what keeps this session's index live, and a daemon
        // with no client idle-exits. Once its socket is up, the keeper retains a
        // passive lease for the life of the session and, if that lease is lost,
        // starts or re-attaches a daemon with backoff (upstream #2293). It runs
        // on its own thread, so the handshake below still never waits on the
        // daemon.
        let _lease_keeper = codegraph_daemon::keep_session_attached(
            project_root.to_path_buf(),
            no_watch,
            in_process_writer(project_root, no_watch),
        );
        serve_direct_stdio(
            project,
            explicit_project_services(no_watch),
            auto_init,
            start,
            pinned,
        )
    } else {
        // If the child could not even be spawned, preserve the established
        // in-process fallback. It takes writer.pid itself, so two fallback
        // processes still cannot run competing watchers.
        serve_direct(project, project_root, no_watch, pinned, auto_init, start)
    }
}

/// After an older install's daemon drained: start this install's daemon and
/// proxy to it once its socket is up within the usual poll window; a slower
/// start is served like a cold start, which attaches as soon as it can.
fn serve_after_replacement(
    project: Option<PathBuf>,
    project_root: &Path,
    no_watch: bool,
    pinned: Option<&Path>,
    auto_init: codegraph_mcp::AutoInit,
    start: &Path,
) -> Result<()> {
    if !spawn_shared_daemon_best_effort(project_root, no_watch) {
        return serve_direct(project, project_root, no_watch, pinned, auto_init, start);
    }
    poll_for_daemon_socket(project_root);
    if let WarmAttach::Proxied(result) = proxy_to_running_daemon(project_root, None, start, pinned)
    {
        return result;
    }
    let _lease_keeper = codegraph_daemon::keep_session_attached(
        project_root.to_path_buf(),
        no_watch,
        in_process_writer(project_root, no_watch),
    );
    serve_direct_stdio(
        project,
        explicit_project_services(no_watch),
        auto_init,
        start,
        pinned,
    )
}

/// What attaching to a running daemon came to.
enum WarmAttach {
    /// The proxy bridged the session until one side closed, or failed after
    /// it began forwarding the host's messages.
    Proxied(Result<()>),
    /// The daemon is another build: its hello did not match this one.
    VersionMismatch,
    /// The process at the rendezvous is not proven to be this user's daemon
    /// for the project; nothing was sent to it.
    Unproven,
    /// No usable socket, or the attach failed.
    Unavailable,
}

/// Attach to an ALREADY-running shared daemon via the real proxy. On
/// [`WarmAttach::Proxied`] the caller must NOT also serve direct; otherwise it
/// may replace an older daemon or fall back to direct serving. Unchanged proxy
/// semantics: `run_proxy` answers `initialize`/`tools/list` locally and
/// forwards tool calls; its fd half-close / ppid-watchdog teardown is untouched.
/// A mismatch is reported before `run_proxy` reads any client input.
///
/// `answered` is the rendezvous a daemon of the project answered at when the
/// owner check found one; it is dialled rather than the record's socket, which
/// can be out of date for a moment (the record gone, or naming the in-root
/// candidate of a daemon bound on the temp-dir one) until the daemon
/// publishes its record again.
///
/// `pinned` is the `--path` the session was started with: the hello says so,
/// and the proxy answers itself a call whose `projectPath` is outside the
/// project ([`codegraph_daemon::run_proxy_from`]).
fn proxy_to_running_daemon(
    project_root: &Path,
    answered: Option<&Path>,
    start: &Path,
    pinned: Option<&Path>,
) -> WarmAttach {
    let Some(socket_path) = answered
        .map(Path::to_path_buf)
        .or_else(|| codegraph_daemon::recorded_socket_path(project_root).ok())
    else {
        return WarmAttach::Unavailable;
    };
    match codegraph_daemon::probe_rendezvous(&socket_path) {
        codegraph_daemon::RendezvousProbe::Accepts => {}
        codegraph_daemon::RendezvousProbe::Unproven => return WarmAttach::Unproven,
        codegraph_daemon::RendezvousProbe::Absent => {
            tracing::debug!(
                "proxy_to_running_daemon: daemon socket missing; falling back to direct"
            );
            heal_stale_daemon_if_dead(project_root);
            return WarmAttach::Unavailable;
        }
    }

    // A daemon's hello must name the project this session computed.
    let project_identity = match index_paths(project_root) {
        Ok(paths) => paths.project_identity().to_string(),
        Err(error) => {
            tracing::debug!(%error, "proxy_to_running_daemon: no project identity; falling back to direct");
            return WarmAttach::Unavailable;
        }
    };
    let host_ppid = Some(codegraph_daemon::current_ppid());
    let stdin = io::stdin();
    let pin = pinned.map(|folder| codegraph_mcp::Pin::new(folder.to_path_buf()));
    match codegraph_daemon::run_proxy_from(
        &socket_path,
        &project_identity,
        host_ppid,
        Some(start),
        pin.as_ref().map(|pin| codegraph_daemon::ProxyPin {
            pin,
            anchor: project_root,
        }),
        BufReader::new(stdin.lock()),
        io::stdout(),
    ) {
        Ok(codegraph_daemon::ProxyOutcome::Proxied) => WarmAttach::Proxied(Ok(())),
        Ok(codegraph_daemon::ProxyOutcome::VersionMismatch) => {
            tracing::debug!("proxy_to_running_daemon: daemon version mismatch");
            WarmAttach::VersionMismatch
        }
        // The session began forwarding the host's messages and answered the
        // host itself: no other server may take over its input.
        Err(err) if codegraph_daemon::proxy_session_failed(&err) => WarmAttach::Proxied(Err(err)),
        // Checked before the heal: an unproven rendezvous is never removed.
        Err(err) if codegraph_daemon::is_unproven(&err) => {
            tracing::debug!(error = %format!("{err:#}"), "proxy_to_running_daemon: rendezvous unproven");
            WarmAttach::Unproven
        }
        Err(err) => {
            tracing::debug!(error = %err, "proxy_to_running_daemon: proxy attach failed; falling back to direct");
            heal_stale_daemon_if_dead(project_root);
            WarmAttach::Unavailable
        }
    }
}

/// What a session did about a running daemon of another build.
enum DaemonReplacement {
    /// The daemon of an older release drained on request; the project's
    /// rendezvous and writer slot are free for this install's daemon.
    Drained,
    /// The daemon keeps the project, for the reason given.
    Kept(String),
}

/// Replace a running daemon only when it is an OLDER plain `X.Y.Z` release
/// (upstream #2343): ask it to drain over its control channel, which is bound
/// to this project's identity, so nothing is ever signalled by pid. A daemon of
/// a newer release, a prerelease or an unknown version is never stopped, so two
/// installs cannot take turns replacing each other's daemon, and one that does
/// not acknowledge the drain keeps the project and its writer slot.
fn replace_older_daemon(project_root: &Path) -> DaemonReplacement {
    use codegraph_daemon::{DaemonPeer, ShutdownOutcome};

    let hello = match codegraph_daemon::recorded_socket_path(project_root)
        .and_then(|socket| codegraph_daemon::attach_to_daemon(&socket))
    {
        Ok(client) => client.hello,
        Err(error) if codegraph_daemon::is_unproven(&error) => {
            return DaemonReplacement::Kept(UNPROVEN_KEPT.to_string());
        }
        Err(error) => {
            return DaemonReplacement::Kept(format!(
                "the project's daemon could not be reached ({error:#})"
            ));
        }
    };
    let version = match codegraph_daemon::classify_daemon_hello(&hello) {
        DaemonPeer::OlderRelease { version } => version,
        DaemonPeer::Same => {
            return DaemonReplacement::Kept(
                "the project's daemon is this build but did not accept the session".to_string(),
            );
        }
        DaemonPeer::Foreign {
            version: Some(version),
        } => {
            return DaemonReplacement::Kept(format!(
                "the project's daemon runs codegraph {version}, which codegraph {VERSION} never \
                 replaces"
            ));
        }
        DaemonPeer::Foreign { version: None } => {
            return DaemonReplacement::Kept(
                "the project's daemon runs an unknown codegraph version, which is never replaced"
                    .to_string(),
            );
        }
    };
    let identity = match index_paths(project_root) {
        Ok(paths) => paths.project_identity().to_string(),
        Err(error) => {
            return DaemonReplacement::Kept(format!(
                "the codegraph {version} daemon was left running: {error:#}"
            ));
        }
    };
    // The frame goes only to a daemon whose hello, on the shutdown connection
    // itself, is the older release classified above: a daemon that took the
    // project in between is never asked.
    let classified = version.clone();
    let is_classified = move |hello: &serde_json::Value| {
        matches!(
            codegraph_daemon::classify_daemon_hello(hello),
            DaemonPeer::OlderRelease { version } if version == classified
        )
    };
    match codegraph_daemon::request_daemon_shutdown_of(project_root, &identity, is_classified) {
        Ok(ShutdownOutcome::Drained { pid }) => {
            tracing::info!(
                pid,
                %version,
                "replaced the daemon an older codegraph install left running"
            );
            DaemonReplacement::Drained
        }
        Ok(ShutdownOutcome::NoDaemon) => DaemonReplacement::Drained,
        Ok(ShutdownOutcome::Unresponsive { pid, detail }) => DaemonReplacement::Kept(format!(
            "the codegraph {version} daemon (pid {pid}) did not drain when asked ({detail})"
        )),
        Ok(ShutdownOutcome::Declined { pid, detail }) => DaemonReplacement::Kept(format!(
            "the project's daemon (pid {pid}) is no longer the codegraph {version} one ({detail})"
        )),
        // The shutdown connection checks who listens before any byte is sent.
        Err(error) if codegraph_daemon::is_unproven(&error) => {
            DaemonReplacement::Kept(UNPROVEN_KEPT.to_string())
        }
        Err(error) => DaemonReplacement::Kept(format!(
            "the codegraph {version} daemon could not be asked to drain ({error:#})"
        )),
    }
}

/// Why a session kept a daemon it could not prove: no shutdown frame is sent.
const UNPROVEN_KEPT: &str =
    "the process at the project's daemon rendezvous is not proven to be this user's daemon";

/// Fire-and-forget spawn of the shared daemon on a cold start so subsequent
/// sessions attach warm. Best-effort: errors are logged and swallowed (this
/// session serves direct regardless), and the daemon's own pid lock guarantees
/// N concurrent cold starts do not produce N daemons. Does NOT block on socket
/// readiness — that would reintroduce the handshake stall this fix removes.
fn spawn_shared_daemon_best_effort(project_root: &Path, no_watch: bool) -> bool {
    match std::env::current_exe() {
        Ok(exe) => match codegraph_daemon::spawn_detached_daemon(&exe, project_root, no_watch) {
            Ok(()) => {
                tracing::debug!("serve_spawn_or_proxy: spawned shared daemon (fire-and-forget)");
                true
            }
            Err(err) => {
                tracing::debug!(error = %err, "serve_spawn_or_proxy: daemon spawn failed; serving direct only");
                false
            }
        },
        Err(err) => {
            tracing::debug!(error = %err, "serve_spawn_or_proxy: current_exe unavailable; serving direct only");
            false
        }
    }
}

/// Self-heal a project's stale daemon artifacts on a failed proxy attach when
/// the record names no daemon (Fix A): removes the leftover `daemon.sock` + pid
/// lock of a dead daemon, or of a pid since given to another program, so the
/// NEXT `serve --mcp` spawns a fresh daemon instead of re-attaching to a socket
/// that never answers. Owner-gated — the artifacts of a daemon that answers, or
/// of a process that may be one, are preserved — so it is safe on any attach
/// failure; the current request still falls back to DIRECT serving regardless.
fn heal_stale_daemon_if_dead(project_root: &Path) {
    if codegraph_daemon::clear_stale_daemon_socket(project_root) {
        tracing::debug!("cleared stale daemon artifacts so the next start spawns fresh");
    }
}

/// Whether a daemon of this project may be running, so a session attaches to
/// it instead of starting one: every owner but a stale or absent record. A
/// link, even to another project's live record, names no daemon of this
/// project, and neither does a pid given to another program.
fn daemon_already_running(project_root: &Path) -> bool {
    codegraph_daemon::daemon_owner(project_root).is_ok_and(|owner| owner.may_be_running())
}

/// Whether a daemon of this user answers for this project now, as `status`
/// reports it.
fn daemon_answers(project_root: &Path) -> bool {
    matches!(
        codegraph_daemon::daemon_owner(project_root),
        Ok(codegraph_daemon::DaemonOwner::Live { .. })
    )
}

#[cfg(all(test, unix))]
mod daemon_record_tests {
    use super::{daemon_already_running, previous_daemon_owner_may_be_live, unlock_daemon_record};
    use crate::test_env::env_guard;
    use std::path::{Path, PathBuf};

    fn temp_project(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codegraph-cli-daemon-record-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    /// Project A's `daemon.pid` is a relative link to project B's record of a
    /// live daemon (this process). A link is no daemon's record: A has no
    /// running daemon. The startup gate still treats an entry it cannot read
    /// as a record as possibly live, so it never folds a live daemon's log.
    #[test]
    fn a_link_to_another_projects_live_record_is_no_running_daemon() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let a = temp_project("link-a");
        let b = temp_project("link-b");
        let a_pid = codegraph_daemon::daemon_pid_path(&a).unwrap();
        let b_pid = codegraph_daemon::daemon_pid_path(&b).unwrap();
        std::fs::create_dir_all(a_pid.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b_pid.parent().unwrap()).unwrap();
        let record = codegraph_daemon::DaemonLockInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: codegraph_daemon::daemon_socket_path(&b).unwrap(),
            started_at: 1,
        };
        std::fs::write(&b_pid, codegraph_daemon::encode_lock_info(&record).unwrap()).unwrap();
        assert_eq!(
            a_pid.strip_prefix(&a).unwrap().components().count(),
            2,
            "precondition: A's record sits two levels below A"
        );
        let b_from_a = Path::new("..")
            .join("..")
            .join(b.file_name().unwrap())
            .join(b_pid.strip_prefix(&b).unwrap());
        std::os::unix::fs::symlink(&b_from_a, &a_pid).unwrap();
        assert_eq!(
            std::fs::read(&a_pid).unwrap(),
            std::fs::read(&b_pid).unwrap(),
            "precondition: the link resolves to B's record"
        );

        assert!(
            previous_daemon_owner_may_be_live(&a),
            "the startup gate fails closed"
        );
        assert!(
            !daemon_already_running(&a),
            "B's daemon must not count as A's"
        );
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    /// `unlock` leaves a record naming a CodeGraph process that does not
    /// answer (this one, which started before the record was published),
    /// says which and how to clear it, and reports nothing once there is no
    /// record.
    #[test]
    fn unlock_keeps_a_record_of_an_unresponsive_codegraph_process_and_says_why() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let project = temp_project("unlock-kept");
        let pid_path = codegraph_daemon::daemon_pid_path(&project).unwrap();
        std::fs::create_dir_all(pid_path.parent().unwrap()).unwrap();
        // Published an hour ahead: after this process started, and no daemon
        // starting.
        let published = codegraph_daemon::http_registry::now_millis() + 3_600_000;
        let record = codegraph_daemon::DaemonLockInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: codegraph_daemon::daemon_socket_path(&project).unwrap(),
            started_at: u128::from(published),
        };
        let bytes = codegraph_daemon::encode_lock_info(&record).unwrap();
        std::fs::write(&pid_path, &bytes).unwrap();

        let (removed, kept) = unlock_daemon_record(&project).unwrap();
        assert!(!removed, "a record of a CodeGraph process was removed");
        let kept = kept.expect("unlock says why it kept the record");
        let pid = std::process::id();
        for part in [
            format!("Process {pid} runs a CodeGraph server"),
            format!("kill {pid}"),
            format!("delete {}", pid_path.display()),
        ] {
            assert!(kept.contains(&part), "{part:?} is missing: {kept}");
        }
        assert_eq!(std::fs::read_to_string(&pid_path).unwrap(), bytes);

        std::fs::remove_file(&pid_path).unwrap();
        assert_eq!(unlock_daemon_record(&project).unwrap(), (false, None));
        let _ = std::fs::remove_dir_all(&project);
    }

    /// A pid no process can have.
    const DEAD_PID: u32 = 4_000_000_000;

    /// A project whose record names [`DEAD_PID`], as a crash or a pull leaves
    /// it, with its socket candidates. Dropping it removes the project and
    /// whatever a test left at a candidate (the tmp one is outside it).
    struct DeadOwner {
        project: PathBuf,
        candidates: Vec<PathBuf>,
    }

    impl DeadOwner {
        fn new(label: &str) -> Self {
            let project = temp_project(label);
            let pid_path = codegraph_daemon::daemon_pid_path(&project).unwrap();
            std::fs::create_dir_all(pid_path.parent().unwrap()).unwrap();
            let record = codegraph_daemon::DaemonLockInfo {
                pid: DEAD_PID,
                version: env!("CARGO_PKG_VERSION").to_string(),
                socket_path: codegraph_daemon::daemon_socket_path(&project).unwrap(),
                started_at: 1,
            };
            std::fs::write(
                &pid_path,
                codegraph_daemon::encode_lock_info(&record).unwrap(),
            )
            .unwrap();
            let candidates = codegraph_daemon::daemon_socket_candidates(&project).unwrap();
            Self {
                project,
                candidates,
            }
        }

        fn may_be_live(&self) -> bool {
            previous_daemon_owner_may_be_live(&self.project)
        }
    }

    impl Drop for DeadOwner {
        fn drop(&mut self) {
            for candidate in &self.candidates {
                let _ = std::fs::remove_file(candidate);
            }
            let _ = std::fs::remove_dir_all(&self.project);
        }
    }

    /// The record names a dead pid, no writer holds the slot (no `writer.pid`,
    /// then a free one), and nothing listens at a candidate (none there, then
    /// a socket nobody listens on and a plain file): the previous owner is
    /// gone, so its leftover sidecars may be recovered.
    #[test]
    fn a_dead_owner_with_no_writer_and_no_listener_is_gone() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let owner = DeadOwner::new("dead-unused");
        assert!(!owner.may_be_live(), "no writer.pid and no socket");

        let writer = codegraph_daemon::writer_pid_path(&owner.project).unwrap();
        std::fs::write(&writer, b"").unwrap();
        assert!(!owner.may_be_live(), "a writer.pid nobody holds");

        drop(std::os::unix::net::UnixListener::bind(&owner.candidates[0]).unwrap());
        if let Some(other) = owner.candidates.get(1) {
            std::fs::write(other, b"not a socket").unwrap();
        }
        assert!(!owner.may_be_live(), "a socket nobody listens on");
    }

    /// A writer holding the slot (here this test, as a live daemon or direct
    /// session does) keeps the previous owner possibly live, though the
    /// record names a dead pid and nothing listens.
    #[test]
    fn a_held_writer_slot_keeps_a_dead_owner_possibly_live() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let owner = DeadOwner::new("dead-writer-held");
        let guard = match codegraph_daemon::try_acquire_writer_lock(&owner.project, "direct") {
            Ok(codegraph_daemon::WriterAcquireResult::Acquired(guard)) => guard,
            other => panic!("the writer slot was not free: {other:?}"),
        };
        assert!(
            owner.may_be_live(),
            "a held writer slot was taken for a gone owner"
        );
        drop(guard);
        assert!(!owner.may_be_live(), "a released writer slot still counts");
    }

    /// A `writer.pid` that is no regular file cannot be locked as itself, so it
    /// proves nothing about a writer: the previous owner may be live.
    #[test]
    fn a_writer_pid_that_is_no_file_keeps_a_dead_owner_possibly_live() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let owner = DeadOwner::new("dead-writer-link");
        let writer = codegraph_daemon::writer_pid_path(&owner.project).unwrap();
        std::os::unix::fs::symlink(owner.project.join("elsewhere"), &writer).unwrap();
        assert!(
            owner.may_be_live(),
            "a link at writer.pid was taken for a free writer slot"
        );
    }

    /// Anything listening at any candidate, here a socket at the last one
    /// that never accepts and never says hello, keeps the previous owner
    /// possibly live: a connection that goes through counts, proven or not.
    #[test]
    fn a_listener_at_any_candidate_keeps_a_dead_owner_possibly_live() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let owner = DeadOwner::new("dead-listener");
        let last = owner.candidates.last().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(last).unwrap();
        assert!(
            owner.may_be_live(),
            "a listener at {} was taken for nobody",
            last.display()
        );
        drop(listener);
        assert!(!owner.may_be_live(), "a socket nobody listens on counts");
    }
}

fn poll_for_daemon_socket(project_root: &Path) {
    let deadline = std::time::Instant::now() + DAEMON_SOCKET_POLL_TIMEOUT;
    while std::time::Instant::now() < deadline {
        // Re-read the lock each tick: the daemon rewrites the recorded socket to
        // its bind-fallback choice during startup, so the path can change while
        // we poll (D-Daemon-b).
        if codegraph_daemon::recorded_socket_path(project_root)
            .is_ok_and(|socket| codegraph_daemon::rendezvous_accepts(&socket))
        {
            return;
        }
        std::thread::sleep(DAEMON_SOCKET_POLL_INTERVAL);
    }
}

fn daemon_opt_out() -> bool {
    std::env::var(codegraph_daemon::CODEGRAPH_NO_DAEMON).as_deref() == Ok("1")
}

fn is_daemon_internal() -> bool {
    std::env::var(codegraph_daemon::CODEGRAPH_DAEMON_INTERNAL).as_deref() == Ok("1")
}

#[derive(Debug, PartialEq, Eq)]
pub enum ServeMode {
    Direct,
    BeDaemon,
    SpawnOrProxy,
}

pub fn select_serve_mode(
    no_daemon: bool,
    is_daemon_internal: bool,
    has_codegraph: bool,
) -> ServeMode {
    if no_daemon {
        ServeMode::Direct
    } else if is_daemon_internal {
        ServeMode::BeDaemon
    } else if !has_codegraph {
        ServeMode::Direct
    } else {
        ServeMode::SpawnOrProxy
    }
}

#[cfg(test)]
mod serve_mode_tests {
    use super::{
        ColdStartAction, ServeMode, cold_start_action, debug_enabled, effective_log_level,
        emit_serve_startup_debug, guard_indexable_root, select_serve_mode, serve_default_root,
        should_run_daemon_services, should_run_serve_services,
    };
    use crate::test_env::env_guard;
    use codegraph_core::root_guard::{Refused, RootRefusal};
    use codegraph_mcp::ServerRootResolution;
    use std::path::{Path, PathBuf};

    /// A resolution of `search_from` that found no root, refused as
    /// `refused` (spelled as given) when that is `Some`.
    fn unresolved(
        search_from: &Path,
        refused: Option<(&Path, RootRefusal)>,
    ) -> ServerRootResolution {
        ServerRootResolution {
            search_from: search_from.to_path_buf(),
            root: None,
            via_subproject_scan: false,
            candidates: Vec::new(),
            scan_truncated: false,
            refusal: refused.map(|(spelled, kind)| Refused {
                kind,
                spelled: spelled.to_path_buf(),
                resolved: None,
            }),
        }
    }

    /// A refused launch folder is kept as given and never walked up from, so
    /// an index above it is not adopted and the folder is not probed. A
    /// refused root found above an ordinary folder, or no root at all, keeps
    /// the walk up for an interrupted or outdated index.
    #[test]
    fn a_refused_launch_folder_is_kept_as_given_and_never_walked_up_from() {
        let refused = Path::new("/home/u/.config/tool");
        for kind in [RootRefusal::SensitiveHome, RootRefusal::NetworkPath] {
            let resolution = unresolved(refused, Some((refused, kind)));
            let root = serve_default_root(refused, &resolution, |_| {
                panic!("walked up from a refused launch folder")
            });
            assert_eq!(root, refused);
        }
        let ordinary = Path::new("/srv/project/sub");
        let landed = unresolved(
            ordinary,
            Some((Path::new("/"), RootRefusal::FilesystemRoot)),
        );
        assert_eq!(
            serve_default_root(ordinary, &landed, |_| PathBuf::from("/")),
            PathBuf::from("/")
        );
        let none = unresolved(ordinary, None);
        assert_eq!(
            serve_default_root(ordinary, &none, |start| start.join("lifecycle")),
            ordinary.join("lifecycle")
        );
        let mut found = unresolved(ordinary, None);
        found.root = Some(PathBuf::from("/srv/project"));
        assert_eq!(
            serve_default_root(ordinary, &found, |_| panic!("walked up past a found root")),
            PathBuf::from("/srv/project")
        );
    }

    #[test]
    fn debug_enabled_honors_truthy_values_only() {
        let mut env = env_guard();

        env.remove("CODEGRAPH_DEBUG");
        assert!(!debug_enabled(), "unset ⇒ off");
        env.set("CODEGRAPH_DEBUG", "1");
        assert!(debug_enabled(), "\"1\" ⇒ on");
        env.set("CODEGRAPH_DEBUG", "true");
        assert!(debug_enabled(), "\"true\" ⇒ on");
        env.set("CODEGRAPH_DEBUG", "0");
        assert!(!debug_enabled(), "\"0\" ⇒ off");
        env.set("CODEGRAPH_DEBUG", "yes");
        assert!(!debug_enabled(), "any other value ⇒ off");
    }

    #[test]
    fn effective_log_level_translates_codegraph_debug_and_defers_to_rust_log() {
        let mut env = env_guard();

        // Given RUST_LOG unset and CODEGRAPH_DEBUG unset: config level is used verbatim.
        env.remove("RUST_LOG");
        env.remove("CODEGRAPH_DEBUG");
        assert_eq!(
            effective_log_level("info"),
            "info",
            "no knobs ⇒ config level"
        );

        // When CODEGRAPH_DEBUG=1 and RUST_LOG unset: level bumps to debug (back-compat).
        env.set("CODEGRAPH_DEBUG", "1");
        assert_eq!(
            effective_log_level("info"),
            "debug",
            "CODEGRAPH_DEBUG=1 ⇒ debug"
        );

        // When RUST_LOG is set: the base opens to trace so the EnvFilter is the
        // sole gate (the reload floor must not cap RUST_LOG upward).
        env.set("RUST_LOG", "warn");
        assert_eq!(
            effective_log_level("info"),
            "trace",
            "RUST_LOG set ⇒ base opens to trace; EnvFilter owns the gate"
        );
    }

    #[test]
    fn select_serve_mode_decision_order() {
        assert_eq!(select_serve_mode(true, false, true), ServeMode::Direct);
        assert_eq!(select_serve_mode(false, true, true), ServeMode::BeDaemon);
        assert_eq!(select_serve_mode(false, false, false), ServeMode::Direct);
        assert_eq!(
            select_serve_mode(false, false, true),
            ServeMode::SpawnOrProxy
        );
    }

    #[test]
    fn cold_start_action_warm_proxies_cold_spawns_then_serves_direct() {
        assert_eq!(
            cold_start_action(true),
            ColdStartAction::ProxyToRunningDaemon,
            "a live daemon ⇒ attach via proxy (warm path unchanged)"
        );
        assert_eq!(
            cold_start_action(false),
            ColdStartAction::SpawnDaemonAndServeDirect,
            "no live daemon ⇒ fire-and-forget spawn + serve direct immediately (no blocking proxy)"
        );
    }

    #[test]
    fn serve_services_gate_skips_unindexed_bare_cwd_but_runs_when_explicit_or_indexed() {
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let unindexed =
            std::env::temp_dir().join(format!("cg-serve-gate-unidx-{}-{seq}", std::process::id()));
        let indexed =
            std::env::temp_dir().join(format!("cg-serve-gate-idx-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&unindexed).unwrap();
        std::fs::create_dir_all(indexed.join(".codegraph")).unwrap();

        assert!(
            !should_run_serve_services(true, &unindexed),
            "explicit --path pins queries but must not create an index or writer namespace"
        );
        assert!(
            !should_run_serve_services(false, &unindexed),
            "bare serve from an unindexed cwd must NOT run services (keeps cwd adoptable)"
        );
        assert!(
            should_run_serve_services(false, &indexed),
            "an already-indexed cwd must keep services"
        );

        let _ = std::fs::remove_dir_all(&unindexed);
        let _ = std::fs::remove_dir_all(&indexed);
    }

    #[test]
    fn daemon_services_disabled_at_home_and_root_enabled_for_nested_project() {
        let mut env = env_guard();
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

        let tmp = std::env::temp_dir().join(format!("cg-serve-home-{}", std::process::id()));
        let nested = tmp.join("workspace/ProdDir/AI/codegraph-rust");
        std::fs::create_dir_all(&nested).unwrap();
        env.set(home_key, &tmp);

        assert!(
            !should_run_daemon_services(&tmp),
            "$HOME must disable daemon services"
        );
        assert!(
            !should_run_daemon_services(Path::new("/")),
            "filesystem root must disable daemon services"
        );
        assert!(
            should_run_daemon_services(&nested),
            "a project nested under $HOME must keep daemon services"
        );

        env.assert_intact();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Daemon services use the shared guard, not only the too-broad check: a
    /// folder it refuses whatever `HOME` is (a system folder on Unix, a UNC
    /// path on Windows) gets none. `HOME` is not changed.
    #[test]
    fn daemon_services_are_refused_where_the_shared_guard_refuses() {
        // Taken so no other test changes `HOME` underneath this one.
        let _env = env_guard();
        let refused = if cfg!(windows) {
            r"\\127.0.0.1\cg-no-such-share\cg-unc-probe"
        } else {
            "/proc"
        };
        assert!(
            !should_run_daemon_services(Path::new(refused)),
            "{refused} must get no daemon, watcher or catch-up"
        );
    }

    #[test]
    fn guard_indexable_root_rejects_home_and_root_allows_nested_project() {
        let mut env = env_guard();
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

        let tmp = std::env::temp_dir().join(format!("cg-guard-home-{}", std::process::id()));
        let nested = tmp.join("workspace/proj");
        std::fs::create_dir_all(&nested).unwrap();
        env.set(home_key, &tmp);

        assert!(
            guard_indexable_root(&tmp).is_err(),
            "$HOME must be refused as an index root"
        );
        assert!(
            guard_indexable_root(Path::new("/")).is_err(),
            "filesystem root must be refused as an index root"
        );
        assert!(
            guard_indexable_root(&nested).is_ok(),
            "a project nested under $HOME must be indexable"
        );

        env.assert_intact();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn emit_serve_startup_debug_runs_for_every_mode() {
        let root = std::env::temp_dir().join(format!("cg-serve-dbg-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for mode in [
            ServeMode::Direct,
            ServeMode::BeDaemon,
            ServeMode::SpawnOrProxy,
        ] {
            emit_serve_startup_debug(&root, true, false, &mode);
            emit_serve_startup_debug(&root, false, true, &mode);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod root_refusal_tests {
    use super::{
        Refused, RootRefusal, absolute_path, guard_indexable_root, guard_indexable_root_with,
        index_refusal_message, prompt_hook_project, prompt_hook_project_with, sync_project,
        sync_project_with,
    };
    use crate::test_env::env_guard;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    const INSTEAD: &str =
        "Run `codegraph init`/`index` inside a specific project directory instead.";

    fn refused(kind: RootRefusal, spelled: &str, resolved: Option<&str>) -> Refused {
        Refused {
            kind,
            spelled: PathBuf::from(spelled),
            resolved: resolved.map(PathBuf::from),
        }
    }

    /// A folder the shared guards refuse whatever `HOME` is: a system folder
    /// on Unix, a UNC path on Windows.
    fn refused_anywhere() -> &'static Path {
        Path::new(if cfg!(windows) {
            r"\\127.0.0.1\cg-no-such-share\cg-unc-probe"
        } else {
            "/proc"
        })
    }

    /// A sensitive folder and a network path get the refusal an MCP tool call
    /// gets, and are not offered `codegraph init`.
    #[test]
    fn init_and_index_give_a_sensitive_folder_the_mcp_refusal() {
        let cases = [
            (
                refused(RootRefusal::SensitiveHome, "/home/u/.ssh", None),
                "Refusing to operate on sensitive directory: /home/u/.ssh. ",
            ),
            (
                refused(
                    RootRefusal::SensitiveHome,
                    "/links/keys",
                    Some("/home/u/.ssh"),
                ),
                "Refusing to operate on sensitive directory: /links/keys (resolves to /home/u/.ssh). ",
            ),
            (
                refused(RootRefusal::SensitiveSystem, "/etc", None),
                "Refusing to operate on sensitive system directory: /etc. ",
            ),
            (
                refused(
                    RootRefusal::NetworkPath,
                    "Z:/proj",
                    Some("//server/share/proj"),
                ),
                "Refusing to operate on a network or device path: Z:/proj (resolves to //server/share/proj). ",
            ),
        ];
        for (refused, starts) in cases {
            let message = index_refusal_message(&refused.spelled, &refused);
            assert!(message.starts_with(starts), "{message}");
            assert!(
                message.starts_with(&codegraph_mcp::refusal_message(&refused)),
                "{message}"
            );
            assert!(!message.contains("codegraph init"), "{message}");
        }
    }

    #[test]
    fn init_and_index_name_a_folder_above_home_and_a_wsl_drive_root() {
        let cases = [
            (
                refused(RootRefusal::HomeAncestor, "/home", None),
                "/home",
                "it is a folder above the home directory",
            ),
            (
                refused(RootRefusal::HomeAncestor, "/links/up", Some("/home")),
                "/links/up",
                "it is a folder above the home directory (resolves to /home)",
            ),
            (
                refused(RootRefusal::WslDriveRoot, "/mnt/c", None),
                "/mnt/c",
                "it is a Windows drive root that WSL mounts",
            ),
        ];
        for (refused, root, reason) in cases {
            assert_eq!(
                index_refusal_message(Path::new(root), &refused),
                format!("refusing to index {root}: {reason}. {INSTEAD}")
            );
        }
    }

    /// The filesystem root keeps the words `init` always gave it.
    #[test]
    fn init_and_index_keep_the_filesystem_root_words() {
        // Taken so no other test changes `HOME` underneath this one.
        let _env = env_guard();
        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let reason =
            codegraph_watch::too_broad_root_reason(root).expect("the filesystem root is too broad");
        let refused = refused(RootRefusal::FilesystemRoot, &root.to_string_lossy(), None);
        assert_eq!(
            index_refusal_message(root, &refused),
            format!("refusing to index {}: {reason}. {INSTEAD}", root.display())
        );
    }

    #[test]
    fn init_and_index_refuse_what_the_guard_refuses() {
        let project = Path::new("/work/project");
        let guard = |path: &Path| {
            (path == project).then(|| refused(RootRefusal::HomeAncestor, "/work/project", None))
        };
        let error = guard_indexable_root_with(project, &guard)
            .expect_err("a refused root must fail")
            .to_string();
        assert_eq!(
            error,
            format!(
                "refusing to index /work/project: it is a folder above the home directory. {INSTEAD}"
            )
        );
        assert!(guard_indexable_root_with(&project.join("app"), &guard).is_ok());
    }

    /// `init`, `index` and `install --init` use the shared guard, not only the
    /// too-broad check. `HOME` is not changed.
    #[test]
    fn init_and_index_use_the_shared_guard() {
        // Taken so no other test changes `HOME` underneath this one.
        let _env = env_guard();
        let error = guard_indexable_root(refused_anywhere())
            .expect_err("the shared guard refuses this folder")
            .to_string();
        let expected = if cfg!(windows) {
            "Refusing to operate on a network or device path"
        } else {
            "Refusing to operate on sensitive system directory"
        };
        assert!(error.contains(expected), "{error}");
    }

    /// `sync` refuses the folder it is given, or the current one, before it
    /// looks for an index, then the project it finds, in the words `index`
    /// uses followed by how to remove an index in the refused folder.
    #[test]
    fn sync_refuses_what_the_guard_refuses_before_and_after_it_looks() {
        // Spelled as `sync` spells them, so the messages compare as text.
        let found = absolute_path(std::env::temp_dir().join("cg-sync-guard").join("project"));
        let start = found.join("src");
        let looked_from = RefCell::new(Vec::new());
        let resolve = |path: Option<PathBuf>| -> anyhow::Result<PathBuf> {
            looked_from.borrow_mut().push(path);
            Ok(found.clone())
        };
        let refusing = |refused_path: PathBuf| {
            move |path: &Path| {
                (path == refused_path).then(|| {
                    refused(
                        RootRefusal::SensitiveHome,
                        &refused_path.to_string_lossy(),
                        None,
                    )
                })
            }
        };
        let sync = |path: Option<&Path>, refused_path: &Path| {
            sync_project_with(
                path.map(Path::to_path_buf),
                &refusing(refused_path.to_path_buf()),
                &resolve,
            )
        };
        let words = |root: &Path| {
            let refused = refused(RootRefusal::SensitiveHome, &root.to_string_lossy(), None);
            format!(
                "{} If an earlier version built an index there, remove it with `codegraph uninit --force {}`.",
                index_refusal_message(root, &refused),
                root.display()
            )
        };

        // The folder named is refused before any index is looked for.
        let error = sync(Some(&start), &start).expect_err("a refused folder must fail");
        assert_eq!(error.to_string(), words(&start));
        // So is the current folder of a bare `sync`.
        let cwd = absolute_path(std::env::current_dir().unwrap());
        let error = sync(None, &cwd).expect_err("a refused current folder must fail");
        assert_eq!(error.to_string(), words(&cwd));
        assert!(
            looked_from.borrow().is_empty(),
            "a refused folder was looked in"
        );
        // The project found above an accepted folder is refused too.
        let error = sync(Some(&start), &found).expect_err("a refused project must fail");
        assert_eq!(error.to_string(), words(&found));
        // Otherwise sync updates the project found.
        let project = sync(None, Path::new("/elsewhere")).expect("an accepted project");
        assert_eq!(project, found);
        assert_eq!(*looked_from.borrow(), [Some(start.clone()), None]);
    }

    /// `sync` uses the shared guard. `HOME` is not changed.
    #[test]
    fn sync_uses_the_shared_guard() {
        // Taken so no other test changes `HOME` underneath this one.
        let _env = env_guard();
        let error = sync_project(Some(refused_anywhere().to_path_buf()))
            .expect_err("the shared guard refuses this folder")
            .to_string();
        let expected = if cfg!(windows) {
            "Refusing to operate on a network or device path"
        } else {
            "Refusing to operate on sensitive system directory"
        };
        assert!(error.starts_with(expected), "{error}");
        let cleanup = format!(
            "`codegraph uninit --force {}`.",
            absolute_path(refused_anywhere()).display()
        );
        assert!(error.ends_with(&cleanup), "{error}");
    }

    #[test]
    fn the_prompt_hook_reads_no_project_the_guard_refuses() {
        let start = Path::new("/work/project/src");
        let above = PathBuf::from("/work/project");
        let resolved = RefCell::new(Vec::new());
        let resolve = |path: &Path| {
            resolved.borrow_mut().push(path.to_path_buf());
            above.clone()
        };
        let refusing = |refused_path: &'static str| {
            move |path: &Path| {
                (path == Path::new(refused_path))
                    .then(|| refused(RootRefusal::SensitiveHome, refused_path, None))
            }
        };

        // A refused start is not walked up from.
        let from_start = prompt_hook_project_with(start, &refusing("/work/project/src"), &resolve);
        assert_eq!(from_start, None);
        assert!(resolved.borrow().is_empty(), "a refused start was resolved");
        // The folder found above an accepted start is checked too.
        let from_above = prompt_hook_project_with(start, &refusing("/work/project"), &resolve);
        assert_eq!(from_above, None);
        // Otherwise the hook reads the folder found.
        let read = prompt_hook_project_with(start, &refusing("/elsewhere"), &resolve);
        assert_eq!(read, Some(above.clone()));
        assert_eq!(*resolved.borrow(), [start, start].map(Path::to_path_buf));
    }

    /// The prompt hook uses the shared guard. `HOME` is not changed.
    #[test]
    fn the_prompt_hook_uses_the_shared_guard() {
        // Taken so no other test changes `HOME` underneath this one.
        let _env = env_guard();
        assert_eq!(prompt_hook_project(refused_anywhere()), None);
    }
}

#[cfg(test)]
mod prompt_hook_output_tests {
    use super::{
        CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT, PROMPT_HOOK_MAX_INJECT, cap_prompt_hook_injection,
        is_agent_message_wrapper, is_cross_session_message_wrapper, is_task_notification_wrapper,
        strip_system_reminders,
    };

    #[test]
    fn high_tier_body_cap_stays_inline_and_preserves_utf8_boundaries() {
        assert_eq!(PROMPT_HOOK_MAX_INJECT, 9_000);
        assert_eq!(cap_prompt_hook_injection("short"), "short");

        let ascii = "a".repeat(PROMPT_HOOK_MAX_INJECT + 500);
        let capped = cap_prompt_hook_injection(&ascii);
        assert!(capped.starts_with(&"a".repeat(PROMPT_HOOK_MAX_INJECT)));
        assert!(capped.contains("truncated; call codegraph_explore"));
        assert!(capped.len() < CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT);

        let unicode = "界".repeat(4_000);
        let capped = cap_prompt_hook_injection(&unicode);
        assert!(capped.is_char_boundary(capped.len()));
        assert!(capped.starts_with(&"界".repeat(PROMPT_HOOK_MAX_INJECT / 3)));
        assert!(capped.len() < CLAUDE_CODE_INLINE_HOOK_OUTPUT_LIMIT);
    }

    #[test]
    fn agent_message_gate_takes_only_a_prompt_that_is_the_whole_envelope() {
        assert!(is_agent_message_wrapper(
            "<agent-message from=\"explorer\">Found Foo() in a.ts</agent-message>"
        ));
        assert!(is_agent_message_wrapper(
            "\n <agent-message>report</agent-message>\n\n"
        ));
        assert!(is_agent_message_wrapper(
            "<agent-message\n  from=\"a\"\n>multi\nline</agent-message>"
        ));
        assert!(is_agent_message_wrapper("<agent-message></agent-message>"));
        assert!(!is_agent_message_wrapper(
            "Please explain <agent-message> and what calls Foo()"
        ));
        assert!(!is_agent_message_wrapper(
            "<agent-messages>report</agent-messages>"
        ));
        assert!(!is_agent_message_wrapper(
            "<agent-message from=\"a\">report</agent-message>\nNow explain Foo()"
        ));
        assert!(!is_agent_message_wrapper(
            "<agent-message from=\"a\">unterminated"
        ));
        assert!(!is_agent_message_wrapper("<agent-message from=\"a\""));
    }

    #[test]
    fn task_notification_gate_is_anchored_after_leading_whitespace_only() {
        assert!(is_task_notification_wrapper(
            "\n  <task-notification>finished calls Foo()</task-notification>"
        ));
        assert!(!is_task_notification_wrapper(
            "Please explain <task-notification> and its call flow"
        ));
        assert!(!is_task_notification_wrapper("<task-notification-extra>"));
        assert!(!is_task_notification_wrapper(
            "<task-notification>done</task-notification>\nNow explain how Foo() is called"
        ));
        assert!(!is_task_notification_wrapper(
            "<task-notification>unterminated"
        ));
        assert!(is_task_notification_wrapper(
            "<task-notification>done</task-notification>\n\n"
        ));
    }

    #[test]
    fn cross_session_message_gate_takes_only_a_prompt_that_is_the_whole_envelope() {
        let message = "<cross-session-message from=\"local_5f0c2a1e\" name=\"trace-auth\">\nTraced how AuthService.login calls TokenStore.save.\n</cross-session-message>";
        assert!(is_cross_session_message_wrapper(message));
        assert!(is_cross_session_message_wrapper(&format!(" \n{message}\n")));
        assert!(is_cross_session_message_wrapper(
            "<cross-session-message>trace AuthService login flow</cross-session-message>"
        ));
        assert!(is_cross_session_message_wrapper(
            "<cross-session-message\n  from=\"a\"\n>multi\nline</cross-session-message>"
        ));
        assert!(!is_cross_session_message_wrapper(&format!(
            "Why does {message} trigger the hook?"
        )));
        assert!(!is_cross_session_message_wrapper(&format!(
            "{message} Explain this."
        )));
        assert!(!is_cross_session_message_wrapper(
            "<cross-session-messages>trace AuthService</cross-session-messages>"
        ));
        assert!(!is_cross_session_message_wrapper(
            "<cross-session-message from=\"x\">trace AuthService"
        ));
        assert!(!is_cross_session_message_wrapper(
            "<cross-session-message from=\"x\""
        ));
        assert!(!is_cross_session_message_wrapper("trace AuthService login"));
        // The rule of each envelope stays its own.
        assert!(!is_agent_message_wrapper(message));
        assert!(!is_cross_session_message_wrapper(
            "<agent-message from=\"a\">report</agent-message>"
        ));
    }

    const REMINDER: &str = "<system-reminder>\nLinked sessions now (status, not an instruction): trace-auth = local_5f0c2a1e (working).\n</system-reminder>";

    #[test]
    fn reminders_in_front_of_the_prompt_are_dropped_however_they_are_separated() {
        assert_eq!(
            strip_system_reminders(&format!("{REMINDER}\n\nhow does AuthService.login work?")),
            "how does AuthService.login work?"
        );
        assert_eq!(
            strip_system_reminders(&format!("{REMINDER}\n{REMINDER}\n\nyes")),
            "yes"
        );
        assert_eq!(strip_system_reminders(&format!("{REMINDER}yes")), "yes");
        assert_eq!(
            strip_system_reminders(&format!("{REMINDER}\r\n\r\nyes")),
            "yes"
        );
        assert_eq!(
            strip_system_reminders(
                "<system-reminder source=\"desktop\">status</system-reminder>\nyes"
            ),
            "yes"
        );
        assert_eq!(
            strip_system_reminders(
                "<system-reminder\n  source=\"desktop\"\n>status</system-reminder>\tyes"
            ),
            "yes"
        );
    }

    #[test]
    fn a_prompt_of_only_reminders_leaves_nothing() {
        assert_eq!(strip_system_reminders(REMINDER), "");
        assert_eq!(
            strip_system_reminders(&format!(" \n{REMINDER}\n\n{REMINDER}\n")),
            ""
        );
        assert_eq!(
            strip_system_reminders("<system-reminder></system-reminder>"),
            ""
        );
    }

    #[test]
    fn text_around_a_reminder_elsewhere_stays_and_envelopes_are_left_for_their_checks() {
        assert_eq!(
            strip_system_reminders(&format!("why does the hook react to this?\n\n{REMINDER}")),
            "why does the hook react to this?"
        );
        assert_eq!(
            strip_system_reminders(&format!("log line one\n{REMINDER}\nlog line two")),
            "log line one\n\n\nlog line two"
        );
        assert_eq!(
            strip_system_reminders(&format!("before{REMINDER}after")),
            "before\nafter"
        );
        let envelope =
            "<cross-session-message from=\"local_x\">trace AuthService</cross-session-message>";
        let prompt = format!("{REMINDER}\n\n{envelope}");
        let stripped = strip_system_reminders(&prompt);
        assert_eq!(stripped, envelope);
        assert!(is_cross_session_message_wrapper(&stripped));
        assert!(is_task_notification_wrapper(&strip_system_reminders(
            &format!("{REMINDER}\n<task-notification>done</task-notification>")
        )));
        assert!(is_agent_message_wrapper(&strip_system_reminders(&format!(
            "{REMINDER}\n{REMINDER}\n\n<agent-message from=\"a\">report</agent-message>"
        ))));
    }

    /// A block ends at the first closing tag after it, so what the user wrote
    /// between two reminders stays.
    #[test]
    fn text_between_two_reminders_stays() {
        assert_eq!(
            strip_system_reminders(&format!("{REMINDER}\nkeep this\n{REMINDER}\nyes")),
            "keep this\n\n\nyes"
        );
        assert_eq!(
            strip_system_reminders(
                "<system-reminder>a</system-reminder> b <system-reminder>c</system-reminder>"
            ),
            "b"
        );
    }

    #[test]
    fn a_prompt_that_only_mentions_the_tag_is_left_alone() {
        for prompt in [
            "how does AuthService.login work?",
            "why does <system-reminder> show up in the hook input?",
            "<system-reminders>trace AuthService</system-reminders>",
            "<system-reminder-extra>trace AuthService</system-reminder>",
            "a stray </system-reminder> closing tag",
            "<system-reminder x=1 <b>trace</b></system-reminder>",
        ] {
            assert_eq!(strip_system_reminders(prompt), prompt, "{prompt:?}");
        }
        assert_eq!(
            strip_system_reminders("  a padded question\n"),
            "a padded question"
        );
    }

    #[test]
    fn a_long_pasted_prompt_full_of_tags_is_scanned_in_linear_time() {
        // Opening tags another `<` breaks, then a closing tag at the end.
        let mut broken = "<system-reminder x=1 ".repeat(50_000);
        broken.push('\n');
        broken.push_str(&"word ".repeat(20_000));
        broken.push_str("</system-reminder>");
        // Complete opening tags no closing tag follows.
        let unclosed = "<system-reminder>".repeat(60_000);
        // The same, closed once at the end: one block.
        let closed_once = format!("{unclosed}</system-reminder>");
        assert!(broken.len() > 1_000_000 && unclosed.len() > 1_000_000);
        let started = std::time::Instant::now();
        assert_eq!(strip_system_reminders(&broken), broken.trim());
        assert_eq!(strip_system_reminders(&unclosed), unclosed);
        assert_eq!(strip_system_reminders(&closed_once), "");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "stripping three 1 MB prompts took {:?}",
            started.elapsed()
        );
    }
}

/// What `unlock` did with the project's daemon record: whether it removed it,
/// and why it left one in place. Only a record no daemon answers for, whose pid
/// is dead or runs another program, or an entry that is no record at all, is
/// removed; a dangling link is an entry too.
fn unlock_daemon_record(project: &Path) -> Result<(bool, Option<String>)> {
    use codegraph_daemon::DaemonOwner;

    let kept = |why: String| {
        Ok((
            false,
            Some(format!("Left the daemon record in place: {why}")),
        ))
    };
    match codegraph_daemon::daemon_owner(project)? {
        DaemonOwner::Absent => Ok((false, None)),
        DaemonOwner::Stale(stale) if stale.clear() => Ok((true, None)),
        DaemonOwner::Stale(stale) => {
            let record = codegraph_daemon::daemon_pid_path(project)?;
            // Not removed: either it cannot be (a directory there), or another
            // process replaced it after it was judged. Only the first is ours
            // to report as stale.
            let again = codegraph_daemon::daemon_owner(project)?;
            let why = if again == DaemonOwner::Stale(stale) {
                "names no daemon but could not be removed; delete it."
            } else {
                "changed while unlock checked it; run `codegraph unlock` again."
            };
            Ok((
                false,
                Some(format!("The daemon record {} {why}", record.display())),
            ))
        }
        DaemonOwner::Live { pid, .. } => kept(format!(
            "a CodeGraph daemon (pid {pid}) serves this project."
        )),
        DaemonOwner::Busy { pid } => kept(format!(
            "it names process {pid}, and a live CodeGraph writer holds this project."
        )),
        DaemonOwner::Starting { pid: Some(pid) } => kept(format!(
            "a CodeGraph daemon (pid {pid}) is starting for this project."
        )),
        DaemonOwner::Starting { pid: None } => {
            kept("a CodeGraph daemon is publishing it.".to_string())
        }
        DaemonOwner::Unproven { reason } => kept(format!(
            "the process at this project's daemon rendezvous is not proven to be this user's \
             daemon for it ({reason})."
        )),
        DaemonOwner::Unresponsive(holder) => Ok((false, Some(holder.message()))),
        DaemonOwner::Unreadable { pid_path } => kept(format!(
            "{} cannot be read; delete it if no CodeGraph daemon serves this project.",
            pid_path.display()
        )),
    }
}

fn cmd_unlock(path: Option<PathBuf>) -> Result<()> {
    let start = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    index_paths(&start)?;
    let project = resolve_project_path_optional(&start);
    warn_ancestor_index_retarget(&start, &project);
    let paths = index_paths(&project)?;
    let (daemon_removed, daemon_kept) = unlock_daemon_record(&project)?;
    let lock = paths.current_root().join("codegraph.lock");
    let mut lock_removed = false;
    if lock.exists() {
        fs::remove_file(&lock).with_context(|| format!("removing {}", lock.display()))?;
        lock_removed = true;
    }
    if lock_removed || daemon_removed {
        println!("Removed lock file. You can now run indexing again.");
    } else if daemon_kept.is_none() {
        println!("No lock file found - nothing to do");
    }
    if let Some(kept) = daemon_kept {
        println!("{kept}");
    }

    if matches!(
        Store::extraction_status(&paths),
        ExtractionStatus::Building { .. }
    ) {
        match IndexLease::acquire_shared_existing(
            &paths,
            std::time::Instant::now() + STATUS_LEASE_TIMEOUT,
            || false,
        ) {
            Ok(_lease) => {
                if matches!(
                    Store::extraction_status(&paths),
                    ExtractionStatus::Building { .. }
                ) {
                    if uninit_tombstone_present(&paths) {
                        println!(
                            "Index state remains building; no rollback was performed. Run `codegraph init {}` to rebuild it.",
                            project.display()
                        );
                    } else {
                        println!(
                            "Index state remains building; no rollback was performed. Run `codegraph index --force {}` to rebuild it (or `codegraph init {}`).",
                            project.display(),
                            project.display()
                        );
                    }
                }
            }
            Err(codegraph_store::IndexLeaseError::TimedOut { .. }) => {
                println!("Index build is still running; no recovery command was issued.");
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn cmd_callers(
    symbol: String,
    path: Option<PathBuf>,
    limit: usize,
    json_output: bool,
    strict: bool,
    file: Option<String>,
) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let report = related_report_for_symbol(
        &store,
        &project,
        &symbol,
        limit,
        Related::Callers,
        file.as_deref(),
    )?;
    let changed = ChangedOnDisk::check(&store, &project, related_report_files(&report))?;
    changed.warn();
    let godot = godot_honesty_for_symbol(&store, &project, &symbol)?;
    if json_output {
        let targets = report
            .definitions
            .iter()
            .flat_map(|definition| definition.roots.iter())
            .map(|node| {
                changed.marked(definition_json(std::slice::from_ref(node))["definition"].clone())
            })
            .collect::<Vec<_>>();
        print_json_pretty(&json!({
            "symbol": symbol,
            "targets": targets,
            "ambiguous": report.definitions.len() > 1,
            "aggregation": if report.definitions.len() > 1 { "union" } else { "definition" },
            "file": file,
            "filteredOut": report.filtered_out,
            "note": report.note,
            "definitions": related_definitions_json(&report, Related::Callers, &changed),
            "callers": related_union_json(&report, Related::Callers, &changed),
            "total": report.total,
            "limit": report.limit,
            "truncated": report.total > report.limit,
            "godotDynamic": godot.as_json(),
        }))?;
    } else {
        print_related_report("Callers", "callers", &symbol, &report, Related::Callers);
        godot.print_cli(report.union.is_empty());
    }
    if strict && report.union.is_empty() {
        bail!("codegraph callers: no callers found for \"{symbol}\"");
    }
    Ok(())
}

fn cmd_callees(
    symbol: String,
    path: Option<PathBuf>,
    limit: usize,
    json_output: bool,
    strict: bool,
    file: Option<String>,
) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let report = related_report_for_symbol(
        &store,
        &project,
        &symbol,
        limit,
        Related::Callees,
        file.as_deref(),
    )?;
    let changed = ChangedOnDisk::check(&store, &project, related_report_files(&report))?;
    changed.warn();
    if json_output {
        let targets = report
            .definitions
            .iter()
            .flat_map(|definition| definition.roots.iter())
            .map(|node| {
                changed.marked(definition_json(std::slice::from_ref(node))["definition"].clone())
            })
            .collect::<Vec<_>>();
        print_json_pretty(&json!({
            "symbol": symbol,
            "targets": targets,
            "ambiguous": report.definitions.len() > 1,
            "aggregation": if report.definitions.len() > 1 { "union" } else { "definition" },
            "file": file,
            "filteredOut": report.filtered_out,
            "note": report.note,
            "definitions": related_definitions_json(&report, Related::Callees, &changed),
            "callees": related_union_json(&report, Related::Callees, &changed),
            "total": report.total,
            "limit": report.limit,
            "truncated": report.total > report.limit,
        }))?;
    } else {
        print_related_report("Callees", "callees", &symbol, &report, Related::Callees);
    }
    if strict && report.union.is_empty() {
        bail!("codegraph callees: no callees found for \"{symbol}\"");
    }
    Ok(())
}

/// The shared Godot reverse-referrer fan-out for `impact` and `affected`. A
/// `.tscn`/`.tres`/`project.godot` target owns no `file:` node, so its
/// referrers live only in the path-keyed reverse lanes. Fanning out to all
/// three — the 6-subkind `unresolved_refs` lane, the untagged `main_scene`
/// lane, and the loader `import:`-name lane — behind ONE helper keeps `impact`
/// and `affected` from diverging. Sorted + deduped; deterministic.
fn godot_reverse_referrers(store: &Store, file: &str) -> Result<Vec<String>> {
    let mut referrers = store.dependent_file_paths_unresolved(file)?;
    referrers.extend(store.dependent_file_paths_via_import_name(file)?);
    referrers.extend(store.dependent_file_paths_main_scene(file)?);
    referrers.sort();
    referrers.dedup();
    Ok(referrers)
}

fn cmd_impact(
    symbol: String,
    path: Option<PathBuf>,
    depth: usize,
    json_output: bool,
    strict: bool,
    file: Option<String>,
) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let depth = depth.clamp(1, 10);
    let targets = symbol_targets::lookup_symbol_targets(&store, &project, &symbol)?;
    if targets.searched_nothing {
        let message = lookup_symbol_not_found_message(&symbol);
        println!("{message}");
        if strict {
            bail!("codegraph impact: symbol \"{symbol}\" not found");
        }
        bail!(message);
    }
    if targets.nodes.is_empty() {
        bail!(lookup_symbol_not_found_message(&symbol));
    }
    let grouped = group_definitions(&targets.nodes, file.as_deref());
    let note = grouped.filtered_out.then(|| {
        format!(
            "no definition of \"{symbol}\" matches file \"{}\" - showing all definitions instead",
            file.as_deref().unwrap_or_default()
        )
    });
    let traverser = GraphTraverser::new(&store);
    let definitions = grouped
        .groups
        .into_iter()
        .map(|roots| impact_definition_report(&store, &traverser, roots, depth))
        .collect::<Result<Vec<_>>>()?;

    let mut affected = Vec::new();
    let mut affected_seen = HashSet::new();
    let mut edge_seen = HashSet::new();
    let mut union_edges = Vec::new();
    let mut resource_referrers = BTreeSet::new();
    for definition in &definitions {
        for node in &definition.affected {
            let key = format!(
                "{}\0{}\0{}\0{}",
                node.kind.as_str(),
                node.file_path,
                node.name,
                node.start_line
            );
            if affected_seen.insert(key) {
                affected.push(node.clone());
            }
        }
        for edge in &definition.edges {
            let key = format!("{}\0{}\0{}", edge.source, edge.target, edge.kind.as_str());
            if edge_seen.insert(key) {
                union_edges.push(edge.clone());
            }
        }
        resource_referrers.extend(definition.resource_referrers.iter().cloned());
    }
    let changed = ChangedOnDisk::check(
        &store,
        &project,
        impact_report_files(&definitions, &affected),
    )?;
    changed.warn();
    let truncated = definitions.iter().any(|definition| definition.truncated);
    if truncated {
        eprintln!(
            "warning: Result truncated at the safety limit ({} symbols or {} edges for the walk from each declaration). Narrow it with --file or a smaller --depth.",
            ImpactBudget::DEFAULT.max_nodes,
            ImpactBudget::DEFAULT.max_edges
        );
    }
    let godot = godot_honesty_for_symbol(&store, &project, &symbol)?;
    if json_output {
        let targets = definitions
            .iter()
            .flat_map(|definition| definition.roots.iter())
            .map(|node| {
                changed.marked(definition_json(std::slice::from_ref(node))["definition"].clone())
            })
            .collect::<Vec<_>>();
        let definition_json = definitions
            .iter()
            .map(|definition| {
                let mut value = crate::definition_json(&definition.roots);
                changed.mark(&mut value["definition"]);
                let object = value.as_object_mut().expect("definition JSON is object");
                object.insert("nodeCount".to_string(), json!(definition.affected.len()));
                object.insert(
                    "edgeCount".to_string(),
                    json!(definition.edges.len() + definition.resource_referrers.len()),
                );
                object.insert(
                    "resourceEdgeCount".to_string(),
                    json!(definition.resource_referrers.len()),
                );
                // Present only when the safety budget cut this definition's
                // walk, so an uncut answer reads as before (#3125).
                if definition.truncated {
                    object.insert("truncated".to_string(), json!(true));
                }
                object.insert(
                    "affected".to_string(),
                    serde_json::Value::Array(
                        definition
                            .affected
                            .iter()
                            .zip(&definition.affected_ids)
                            .map(|(node, id)| {
                                let mut value = serde_json::to_value(node)
                                    .expect("affected node summary serializes");
                                if let Some(id) = id {
                                    value
                                        .as_object_mut()
                                        .expect("affected node summary is object")
                                        .insert("id".to_string(), json!(id));
                                }
                                changed.marked(value)
                            })
                            .collect(),
                    ),
                );
                object.insert(
                    "edges".to_string(),
                    serde_json::to_value(&definition.edges).expect("impact edges serialize"),
                );
                value
            })
            .collect::<Vec<_>>();
        let affected_json = affected
            .iter()
            .map(|node| {
                changed
                    .marked(serde_json::to_value(node).expect("affected node summary serializes"))
            })
            .collect::<Vec<_>>();
        let mut answer = json!({
            "symbol": symbol,
            "depth": depth,
            "targets": targets,
            "ambiguous": definitions.len() > 1,
            "aggregation": if definitions.len() > 1 { "union" } else { "definition" },
            "file": file,
            "filteredOut": grouped.filtered_out,
            "note": note,
            "definitions": definition_json,
            "nodeCount": affected.len(),
            "edgeCount": union_edges.len() + resource_referrers.len(),
            "resourceEdgeCount": resource_referrers.len(),
            "affected": affected_json,
            "godotDynamic": godot.as_json(),
        });
        if truncated {
            answer["truncated"] = json!(true);
        }
        print_json_pretty(&answer)?;
    } else {
        if let Some(note) = &note {
            println!("Note: {note}");
        }
        if definitions.len() > 1 {
            println!(
                "\nImpact of changing \"{symbol}\" - {} distinct definitions (each with its own blast radius; narrow with --file):",
                definitions.len()
            );
        }
        for definition in &definitions {
            let head = &definition.roots[0];
            if definitions.len() > 1 {
                println!(
                    "\n{} ({}) - {}:{} - {} affected symbols:\n",
                    node_qualified_name(head),
                    head.kind,
                    escape_name(&head.file_path),
                    head.start_line,
                    definition.affected.len()
                );
            } else {
                println!(
                    "\nImpact of changing \"{}\" - {} affected symbols:\n",
                    describe_symbol(&symbol, file.as_deref()),
                    definition.affected.len()
                );
                println!(
                    "{} ({}) - {}:{}\n",
                    node_qualified_name(head),
                    head.kind,
                    escape_name(&head.file_path),
                    head.start_line
                );
            }
            print_by_file(&definition.affected);
        }
        godot.print_cli(affected.is_empty());
    }
    Ok(())
}

fn cmd_explore(
    query: String,
    path: Option<PathBuf>,
    max_files: Option<usize>,
    json_output: bool,
) -> Result<()> {
    let start = given_path(path.clone().unwrap_or_else(|| PathBuf::from(".")))?;
    let project = resolve_required_project(path)?;
    let mut engine = open_engine(&project)?;
    let mismatch = worktree_mismatch(&start, &project, engine.store());
    engine.noting_worktree(mismatch);
    let mut args = json!({ "query": query });
    if let Some(max_files) = max_files {
        args["maxFiles"] = json!(max_files);
    }
    // The CLI's own answers, never an MCP server's cap.
    engine.answering(codegraph_mcp::AnswerOptions::CLI);
    let result = engine.execute("codegraph_explore", &args);
    print_engine_result("explore", &query, &result, json_output, false)
}

fn cmd_node(
    target: String,
    path: Option<PathBuf>,
    file: Option<String>,
    symbols_only: bool,
    json_output: bool,
    strict: bool,
) -> Result<()> {
    let start = given_path(path.clone().unwrap_or_else(|| PathBuf::from(".")))?;
    let project = resolve_required_project(path)?;
    let mut engine = open_engine(&project)?;
    let mismatch = worktree_mismatch(&start, &project, engine.store());
    engine.noting_worktree(mismatch);
    // #1314: `-f/--file` PINS an overloaded symbol to one file and must still
    // carry `includeCode`, exactly like the bare-symbol branch below — the
    // pinned definition's source body is the whole point of the pin.
    let args = if let Some(file) = &file {
        json!({ "symbol": target, "file": file, "includeCode": true })
    } else if node_target_is_file(&engine, &target) {
        json!({ "file": target, "symbolsOnly": symbols_only })
    } else {
        json!({ "symbol": target, "includeCode": true })
    };
    // The CLI's own answers: a 2,000-line page, a 50,000-byte cut.
    engine.answering(codegraph_mcp::AnswerOptions::CLI);
    let result = engine.execute("codegraph_node", &args);
    print_engine_result("node", &target, &result, json_output, strict)
}

/// `codegraph context <task...>` (W9-01): colby's command
/// (`src/bin/codegraph.ts` b635dd46 1421-1478). The format and `--max-nodes`
/// are checked before the project, as there, with colby's sentences behind
/// the CLI's `Error:` (OD-B81); the project is resolved as every read command
/// resolves it. The answer alone goes to stdout; a notice (auto-sync not
/// healthy, code left out for drift) goes to stderr.
fn cmd_context(
    task: &[String],
    path: Option<PathBuf>,
    format: &str,
    max_nodes: Option<&str>,
    no_code: bool,
) -> Result<()> {
    use codegraph_mcp::context::{
        ContextFormat, ContextOptions, max_nodes_message, parse_max_nodes, unknown_format_message,
    };
    let Some(format) = ContextFormat::parse(format) else {
        bail!("{}", unknown_format_message(format));
    };
    let mut options = ContextOptions {
        format,
        include_code: !no_code,
        ..ContextOptions::default()
    };
    if let Some(raw) = max_nodes {
        options.max_nodes =
            parse_max_nodes(raw).ok_or_else(|| anyhow!("{}", max_nodes_message(raw)))?;
    }
    let project = resolve_required_project(path)?;
    let built = open_engine(&project)
        .and_then(|engine| engine.build_context(&task.join(" "), &options))
        .context("Context build failed")?;
    for notice in &built.notices {
        eprintln!("warning: {notice}");
    }
    println!("{}", built.output);
    Ok(())
}

/// Decide whether a `codegraph node <target>` argument names an indexed FILE (→
/// file-view mode) or a SYMBOL (→ symbol mode). A path separator or a match
/// against an indexed file path means file mode; a bare identifier is a symbol.
fn node_target_is_file(engine: &codegraph_mcp::CodeGraphEngine, target: &str) -> bool {
    if target.contains(['/', '\\']) {
        return true;
    }
    engine.node_target_is_indexed_file(target).unwrap_or(false)
}

/// Render an MCP-engine `ToolResult` for a CLI subcommand: the plain rendered
/// text (matching the MCP tool byte-for-byte), or a `{command, query, output,
/// isError}` JSON envelope under `--json`. A tool-level error exits non-zero so
/// scripts can detect a failed lookup.
fn print_engine_result(
    command: &str,
    query: &str,
    result: &codegraph_mcp::protocol::ToolResult,
    json_output: bool,
    strict: bool,
) -> Result<()> {
    let text = result
        .content
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let is_error = result.is_error.unwrap_or(false);
    if json_output {
        print_json_pretty(&json!({
            "command": command,
            "query": query,
            "output": text,
            "isError": is_error,
        }))?;
    } else {
        println!("{text}");
    }
    if is_error {
        bail!("codegraph {command} failed: {text}");
    }
    if strict && result.not_found.unwrap_or(false) {
        bail!("codegraph {command}: \"{query}\" not found");
    }
    Ok(())
}

fn cmd_affected(
    files: Vec<String>,
    path: Option<PathBuf>,
    depth: usize,
    filter: Option<String>,
    cross_tier: bool,
) -> Result<()> {
    // An empty filter is none, as upstream's `if (options.filter)` reads it.
    // One that cannot be used stops the command before the project is read.
    let filter = filter
        .as_deref()
        .filter(|filter| !filter.is_empty())
        .map(AffectedFilter::parse)
        .transpose()?;
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    if files.is_empty() {
        println!("No files provided. Use file arguments.");
        return Ok(());
    }
    // A changed file is matched by its stored name exactly, so a printed
    // path stands for the stored name its escapes decode to; as written it
    // holds a `\`, which no stored name does.
    let files: Vec<String> = files
        .iter()
        .map(|file| unescape_name(file).into_owned())
        .collect();
    let mut affected = HashSet::new();
    let mut traversed = HashSet::new();
    for file in &files {
        if is_test_file(file, filter.as_ref()) {
            affected.insert(file.clone());
            continue;
        }
        let mut queue = VecDeque::from([(file.clone(), 0usize)]);
        let mut visited = HashSet::from([file.clone()]);
        while let Some((current, current_depth)) = queue.pop_front() {
            if current_depth >= depth {
                continue;
            }
            // A test on the other side of an HTTP call or a socket event
            // mocks that boundary, so the walk stops there by default
            // (upstream #3320).
            let mut dependents = if cross_tier {
                store.dependent_file_paths(&current)?
            } else {
                store.dependent_file_paths_within_process(&current)?
            };
            dependents.extend(godot_reverse_referrers(&store, &current)?);
            dependents.sort();
            dependents.dedup();
            for dependent in dependents {
                if !visited.insert(dependent.clone()) {
                    continue;
                }
                traversed.insert(dependent.clone());
                if is_test_file(&dependent, filter.as_ref()) {
                    affected.insert(dependent);
                } else {
                    queue.push_back((dependent, current_depth + 1));
                }
            }
        }
    }
    let mut sorted = affected.iter().cloned().collect::<Vec<_>>();
    sorted.sort();
    let affected_files = traversed
        .iter()
        .chain(affected.iter())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    print_json_pretty(&json!({
        "changedFiles": files,
        "affectedTests": sorted,
        "affectedFiles": affected_files,
        "totalDependentsTraversed": traversed.len(),
    }))?;
    Ok(())
}

fn cmd_check(path: Option<PathBuf>, json_output: bool) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let traverser = GraphTraverser::new(&store);
    let cycles = traverser.find_circular_dependencies()?;
    if json_output {
        print_json_pretty(&json!({ "cycles": cycles }))?;
    } else if cycles.is_empty() {
        println!("No circular dependencies found");
    } else {
        println!("\nFound {} circular dependencies:\n", cycles.len());
        for cycle in &cycles {
            let mut chain = cycle
                .iter()
                .map(|file| escape_name(file))
                .collect::<Vec<_>>();
            if let Some(first) = cycle.first() {
                chain.push(escape_name(first));
            }
            println!("  {}", chain.join(" \u{2192} "));
        }
    }
    Ok(())
}

/// Files `codegraph cycles` prints per group; `--json` lists them all.
const CYCLE_FILES_SHOWN: usize = 12;

/// `codegraph cycles` (upstream #3099): the groups of files that all reach
/// each other through imports, one line per group in text. Returns whether
/// there was a group, which the caller turns into exit status 1.
fn cmd_cycles(path: Option<PathBuf>, json_output: bool) -> Result<bool> {
    let project = resolve_required_project(path)?;
    let cycles = {
        let store = open_store(&project)?;
        codegraph_graph::file_cycles::circular_imports(&store)?
    };
    if json_output {
        print_json_pretty(&json!({ "count": cycles.len(), "cycles": cycles }))?;
    } else if cycles.is_empty() {
        println!("No circular imports found");
    } else {
        let files: usize = cycles.iter().map(Vec::len).sum();
        let plural = if cycles.len() == 1 { "" } else { "s" };
        println!(
            "Circular imports: {} group{plural}, {files} files\n",
            cycles.len()
        );
        for (at, group) in cycles.iter().enumerate() {
            let mut shown = group
                .iter()
                .take(CYCLE_FILES_SHOWN)
                .map(|file| escape_name(file))
                .collect::<Vec<_>>()
                .join(", ");
            if group.len() > CYCLE_FILES_SHOWN {
                shown.push_str(&format!(
                    ", ... and {} more (--json lists them all)",
                    group.len() - CYCLE_FILES_SHOWN
                ));
            }
            println!("  {}. {} files: {shown}", at + 1, group.len());
        }
    }
    Ok(!cycles.is_empty())
}

fn audit_prefix_keep(path: &str, include: &[String], exclude: &[String]) -> bool {
    let normalized = path.replace('\\', "/");
    // A prefix stands for each of its readings (`path_readings`).
    let under = |prefix: &String| {
        path_readings(prefix).any(|prefix| normalized.starts_with(&prefix.replace('\\', "/")))
    };
    if !include.is_empty() && !include.iter().any(under) {
        return false;
    }
    !exclude.iter().any(under)
}

struct AuditArgs {
    path: Option<PathBuf>,
    orphans: bool,
    dangling: bool,
    impact: Option<String>,
    verify_plan: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    json_output: bool,
}

fn cmd_audit(args: AuditArgs) -> Result<()> {
    let AuditArgs {
        path,
        orphans,
        dangling,
        impact,
        verify_plan,
        include,
        exclude,
        json_output,
    } = args;
    if !orphans && !dangling && impact.is_none() {
        bail!("audit requires at least one of --orphans, --dangling, --impact <path>");
    }
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let traverser = GraphTraverser::new(&store);

    let mut orphan_list = if orphans {
        traverser.find_orphan_resources()?
    } else {
        Vec::new()
    };
    orphan_list.retain(|o| audit_prefix_keep(&o.file_path, &include, &exclude));
    let mut dangling_list = if dangling {
        traverser.find_dangling_references(&project)?
    } else {
        Vec::new()
    };
    dangling_list.retain(|d| audit_prefix_keep(&d.from_file, &include, &exclude));
    let impact_result = match &impact {
        Some(changed) => {
            let mut result = audit_impact(&store, &traverser, &project, changed)?;
            result
                .affected
                .retain(|a| audit_prefix_keep(&a.from_file, &include, &exclude));
            Some(result)
        }
        None => None,
    };

    if json_output {
        let mut out = serde_json::Map::new();
        if orphans {
            out.insert("orphans".to_string(), json!(orphan_list));
        }
        if dangling {
            out.insert("dangling".to_string(), json!(dangling_list));
        }
        if let Some(result) = &impact_result {
            out.insert("impact".to_string(), json!(result));
            if let Some(note) = empty_impact_note(result) {
                out.insert("note".to_string(), json!(note));
            }
            if verify_plan {
                out.insert("verifyPlan".to_string(), json!(verify_plan_view(result)));
            }
        }
        print_json_pretty(&serde_json::Value::Object(out))?;
        return Ok(());
    }

    if orphans {
        print_audit_orphans(&orphan_list);
    }
    if dangling {
        print_audit_dangling(&dangling_list);
    }
    if let Some(result) = &impact_result {
        print_audit_impact(result);
        if verify_plan {
            print_verify_plan(&verify_plan_view(result));
        }
    }
    Ok(())
}

/// Derived load/open plan for one impact result: the `.gd` scripts to reload and
/// `.tscn` scenes to reopen that reference the changed path, plus per-site reasons.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifyPlan {
    changed: String,
    load_scripts: Vec<String>,
    load_resources: Vec<String>,
    open_scenes: Vec<String>,
    reasons: Vec<VerifyReason>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifyReason {
    file: String,
    line: i64,
    edge_kind: String,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_subkind: Option<String>,
}

/// Normalize a raw `audit --impact <changed>` value into the project-relative,
/// `/`-separated form that `resource_impact` expects. Strict order: strip a
/// leading `res://` FIRST (so a `res://…` value is never mistaken for an
/// absolute path), then a leading `./` or `.\`, then convert `\` to `/`. If the
/// result is an OS-absolute path under the project root, make it relative; an
/// absolute path outside the root passes through unchanged (yields an empty
/// impact rather than an error).
fn normalize_impact_input(changed: &str, project: &Path) -> String {
    let mut s = changed;
    if let Some(rest) = s.strip_prefix("res://") {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("./").or_else(|| s.strip_prefix(".\\")) {
        s = rest;
    }
    let s = s.replace('\\', "/");
    let candidate = Path::new(&s);
    if candidate.is_absolute()
        && let Ok(rel) = candidate.strip_prefix(project)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    s
}

/// The impact `audit --impact <changed>` reports. Each reading of the
/// argument (`path_readings`) is normalized, and a reading names a path when
/// that path is indexed or referenced. Readings that name different paths
/// stop the audit, naming both, rather than answer for one of them; else the
/// audit answers for the reading that names a path, or for the first.
fn audit_impact(
    store: &Store,
    traverser: &GraphTraverser<'_>,
    project: &Path,
    changed: &str,
) -> Result<codegraph_graph::graph::ResourceImpact> {
    let mut readings = Vec::new();
    for reading in path_readings(changed) {
        let result = traverser.resource_impact(&normalize_impact_input(&reading, project))?;
        let names = !result.affected.is_empty() || store.file_by_path(&result.changed)?.is_some();
        readings.push((result, names));
    }
    let mut named = readings
        .iter()
        .filter(|(_, names)| *names)
        .map(|(result, _)| result);
    if let (Some(one), Some(other)) = (named.next(), named.next())
        && one.changed != other.changed
    {
        bail!(
            "--impact {} names two paths: {}, reading each \\u{{XXXX}} as the character it \
             escapes, and {}, reading each \\ as a separator. Pass the path with the \
             characters themselves, or with / separators, to name one.",
            escape_name(changed),
            escape_name(&one.changed),
            escape_name(&other.changed)
        );
    }
    let at = readings.iter().position(|(_, names)| *names).unwrap_or(0);
    Ok(readings.swap_remove(at).0)
}

fn verify_plan_view(impact: &codegraph_graph::graph::ResourceImpact) -> VerifyPlan {
    let mut load_scripts: Vec<String> = Vec::new();
    let mut load_resources: Vec<String> = Vec::new();
    let mut open_scenes: Vec<String> = Vec::new();
    let mut reasons: Vec<VerifyReason> = Vec::new();
    if impact.changed.ends_with(".gd") {
        load_scripts.push(res_path(&impact.changed));
    } else if impact.changed.ends_with(".tres") || impact.changed.ends_with(".res") {
        load_resources.push(res_path(&impact.changed));
    } else if impact.changed.ends_with(".tscn") {
        open_scenes.push(res_path(&impact.changed));
    }
    for affected in &impact.affected {
        if affected.from_file.ends_with(".gd") {
            load_scripts.push(res_path(&affected.from_file));
        } else if affected.from_file.ends_with(".tres") || affected.from_file.ends_with(".res") {
            load_resources.push(res_path(&affected.from_file));
        } else if affected.from_file.ends_with(".tscn") {
            open_scenes.push(res_path(&affected.from_file));
        }
        reasons.push(VerifyReason {
            file: affected.from_file.clone(),
            line: affected.line,
            edge_kind: affected.edge_kind.clone(),
            target: affected.target.clone(),
            edge_subkind: affected.edge_subkind.clone(),
        });
    }
    load_scripts.sort();
    load_scripts.dedup();
    load_resources.sort();
    load_resources.dedup();
    open_scenes.sort();
    open_scenes.dedup();
    VerifyPlan {
        changed: impact.changed.clone(),
        load_scripts,
        load_resources,
        open_scenes,
        reasons,
    }
}

fn res_path(rel: &str) -> String {
    format!("res://{}", rel.replace('\\', "/"))
}

/// The static boundary note for an EMPTY impact on a Godot resource/script path:
/// "nothing references X" is not proof of zero use (data-driven numeric-id/DSL
/// refs are not followed). `None` when the impact is non-empty or the path is not
/// a Godot resource/script.
fn empty_impact_note(impact: &codegraph_graph::graph::ResourceImpact) -> Option<String> {
    if !impact.affected.is_empty() {
        return None;
    }
    if !is_godot_resource_path(&impact.changed) {
        return None;
    }
    Some(
        "no static references found; godot data-driven numeric-id/DSL references are not included by default"
            .to_string(),
    )
}

fn is_godot_resource_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".tres")
        || lower.ends_with(".tscn")
        || lower.ends_with(".res")
        || lower.ends_with(".gd")
}

/// Whether a matched `impact` node names a Godot RESOURCE whose reverse
/// referrers should fold into the impact set — as opposed to a symbol that
/// merely lives in a Godot file. A `.tscn`/`.tres`/`.res` owns no `file:` node,
/// so its ONLY node is a scene-level `Constant` (the whole-resource target); a
/// `.gd` folds only when the matched node is its `file:` node (a whole-file
/// target), never when it is a symbol (function/class) inside that script — that
/// would wrongly attach the script's scene/autoload referrers to a symbol-level
/// query.
fn is_godot_resource_target_node(node: &codegraph_core::types::Node) -> bool {
    if !is_godot_resource_path(&node.file_path) {
        return false;
    }
    let lower = node.file_path.to_ascii_lowercase();
    if lower.ends_with(".gd") {
        return node.kind == NodeKind::File;
    }
    true
}

fn print_audit_orphans(orphans: &[codegraph_graph::graph::OrphanResource]) {
    if orphans.is_empty() {
        println!("No orphan resources found");
    } else {
        println!("\nFound {} orphan resources:\n", orphans.len());
        for orphan in orphans {
            print!(
                "  {} [{}]",
                escape_name(&orphan.file_path),
                orphan.confidence
            );
            if let Some(note) = &orphan.note {
                print!(" \u{2014} {note}");
            }
            println!();
        }
    }
}

fn print_audit_dangling(dangling: &[codegraph_graph::graph::DanglingRef]) {
    if dangling.is_empty() {
        println!("No dangling references found");
    } else {
        println!("\nFound {} dangling references:\n", dangling.len());
        for reference in dangling {
            println!(
                "  {}:{} \u{2192} {} ({})",
                escape_name(&reference.from_file),
                reference.line,
                reference.target_path,
                reference.kind
            );
        }
    }
}

fn print_audit_impact(impact: &codegraph_graph::graph::ResourceImpact) {
    // `changed` is the path the argument names, its escapes decoded.
    let changed = escape_name(&impact.changed);
    if impact.affected.is_empty() {
        println!("\nNothing references {changed}");
        if let Some(note) = empty_impact_note(impact) {
            println!("  note: {note}");
        }
    } else {
        println!(
            "\n{changed} is referenced by {} site(s):\n",
            impact.affected.len()
        );
        for affected in &impact.affected {
            let from_file = escape_name(&affected.from_file);
            match &affected.edge_subkind {
                Some(subkind) => println!(
                    "  {from_file}:{} ({}/{})",
                    affected.line, affected.edge_kind, subkind
                ),
                None => println!("  {from_file}:{} ({})", affected.line, affected.edge_kind),
            }
        }
    }
}

fn print_verify_plan(plan: &VerifyPlan) {
    println!("\nverify-plan for {}:", escape_name(&plan.changed));
    println!("  loadScripts ({}):", plan.load_scripts.len());
    for script in &plan.load_scripts {
        println!("    {}", escape_name(script));
    }
    println!("  loadResources ({}):", plan.load_resources.len());
    for resource in &plan.load_resources {
        println!("    {}", escape_name(resource));
    }
    println!("  openScenes ({}):", plan.open_scenes.len());
    for scene in &plan.open_scenes {
        println!("    {}", escape_name(scene));
    }
}

fn cmd_export(path: Option<PathBuf>, out: Option<PathBuf>, no_centrality: bool) -> Result<()> {
    let project = resolve_required_project(path)?;
    let store = open_store(&project)?;
    let graph = codegraph_graph::export::node_link_graph_opts(&store, !no_centrality)?;
    let rendered = serde_json::to_string_pretty(&graph)?;
    match out {
        Some(out_path) => {
            fs::write(&out_path, rendered.as_bytes())
                .with_context(|| format!("writing graph export to {}", out_path.display()))?;
            let counts = store.counts()?;
            eprintln!(
                "Exported {} nodes / {} edges to {}",
                counts.node_count,
                counts.edge_count,
                out_path.display()
            );
        }
        None => println!("{rendered}"),
    }
    Ok(())
}

#[derive(Debug)]
struct IndexSummary {
    files_indexed: i64,
    files_skipped: i64,
    files_errored: i64,
    files_skipped_unsupported: i64,
    top_unsupported_extensions: Vec<(String, usize)>,
    nodes_created: i64,
    edges_created: i64,
    duration_ms: i64,
    warnings: Vec<String>,
    /// The stored paths of the files that could not be read, sorted.
    unreadable: Vec<String>,
}

// Progress is a pure side effect: it only counts/displays and never gates,
// reorders, or alters extraction, so golden byte-equivalence is preserved. It
// draws to stderr (stdout carries JSON / golden output) and is hidden when
// stderr is not a TTY or `--quiet`, so CI logs and pipes stay clean.
fn progress_bar(len: u64, quiet: bool, template: &str) -> ProgressBar {
    if quiet || !io::stderr().is_terminal() {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::with_draw_target(Some(len), ProgressDrawTarget::stderr());
    if let Ok(style) = ProgressStyle::with_template(template) {
        bar.set_style(style.progress_chars("=>-"));
    }
    bar
}

fn spinner(quiet: bool, template: &str) -> ProgressBar {
    if quiet || !io::stderr().is_terminal() {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr());
    if let Ok(style) = ProgressStyle::with_template(template) {
        bar.set_style(style);
    }
    bar.enable_steady_tick(std::time::Duration::from_millis(100));
    bar
}

// A labeled phase spinner that ticks while running. `finish_phase` retains a
// "✓ <label> (<elapsed>)" summary line on stderr (vs finish_and_clear which
// wipes it); gated like the other indicators.
fn phase_spinner(label: &str, quiet: bool) -> ProgressBar {
    if quiet || !io::stderr().is_terminal() {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr());
    if let Ok(style) = ProgressStyle::with_template("{spinner:.green} {msg}") {
        bar.set_style(style);
    }
    bar.set_message(label.to_string());
    bar.enable_steady_tick(std::time::Duration::from_millis(100));
    bar
}

/// The synthesis stage's parts as phase-timing lines, `synthesis.<part>`,
/// each pass under its upstream name (W9-00a).
fn print_stage_timings(run: &DiagnosticRun, stage: &codegraph_resolve::synthesis::StageTimings) {
    if !run.timings_enabled() {
        return;
    }
    run.phase_part("synthesis.read", stage.read);
    if stage.reusing {
        run.phase_part("synthesis.decide", stage.decide);
    }
    for (pass, took) in &stage.passes {
        run.phase_part(&format!("synthesis.{pass}"), *took);
    }
    for (pass, took) in &stage.kept {
        run.phase_part(&format!("synthesis.{pass}.reused"), *took);
    }
    run.phase_part("synthesis.merge", stage.merge);
    run.phase_part("synthesis.replace", stage.replace);
    if let Some(took) = stage.restore {
        run.phase_part("synthesis.restore", took);
    }
    run.phase_part("synthesis.inputs", stage.inputs);
}

/// Adds the time from [`BusyTimer::start`] to its drop to a total, when it
/// measures: the index writer's busy time, which every early return of the
/// consumer still counts.
struct BusyTimer<'a> {
    started: Option<std::time::Instant>,
    total: &'a mut std::time::Duration,
}

impl<'a> BusyTimer<'a> {
    fn start(measure: bool, total: &'a mut std::time::Duration) -> Self {
        Self {
            started: measure.then(std::time::Instant::now),
            total,
        }
    }
}

impl Drop for BusyTimer<'_> {
    fn drop(&mut self) {
        if let Some(started) = self.started {
            *self.total += started.elapsed();
        }
    }
}

fn finish_phase(bar: &ProgressBar, label: &str) {
    if bar.is_hidden() {
        return;
    }
    let elapsed = format_duration(bar.elapsed().as_millis() as i64);
    if let Ok(style) = ProgressStyle::with_template("{msg}") {
        bar.set_style(style);
    }
    bar.abandon_with_message(format!("✓ {label} ({elapsed})"));
}

fn index_project(
    project: &Path,
    build: FullBuild<'_>,
    diagnostics: &DiagnosticArgs,
    command: &'static str,
) -> Result<IndexSummary> {
    index_project_inner(project, build, false, false, diagnostics, command)
}

/// The full rebuild [`index_project_inner`] runs.
#[derive(Debug, Clone, Copy)]
enum FullBuild<'a> {
    /// `codegraph init`.
    ExplicitInit,
    /// `codegraph index`.
    Reindex,
    /// The `init` of an MCP session's automatic initialization
    /// ([`auto_init::is_internal`]), which builds only the folder the session
    /// checked, the one whose project identity is `checked`.
    AutoInit { checked: &'a str },
}

impl FullBuild<'_> {
    fn kind(self) -> codegraph_store::RebuildKind {
        match self {
            Self::ExplicitInit => codegraph_store::RebuildKind::ExplicitInit,
            Self::Reindex => codegraph_store::RebuildKind::Reindex,
            Self::AutoInit { .. } => codegraph_store::RebuildKind::AutoInit,
        }
    }
}

/// Owns one destructive v2 rebuild for the whole full-index body.
///
/// `begin` acquires the single outer exclusive `IndexLease`, classifies under it,
/// publishes `phase=building`, removes the previous database files, and opens
/// the fresh write-capable target. [`Self::finish`] is the EXPLICIT FALLIBLE
/// completion path required by the frozen plan (lines 548-556): under the same
/// retained lease it restores the shared `synchronous=NORMAL` durability, runs the
/// final checkpoint + compaction, stamps extraction version 2, checkpoints that
/// stamp into the main database file, closes the final SQLite connection, and only
/// then publishes `phase=current` (removing a tombstone solely for a successful
/// explicit `init`). Every failure propagates.
///
/// `Drop` is emergency best-effort cleanup only: it can never publish `Current`,
/// so an index that bails out early via `?` leaves the namespace `phase=building`
/// — unreadable and fail-closed — and a rerun rebuilds it from scratch.
/// `Self::finish` consumes the guard, which is what disarms that fallback.
struct BulkIndexPragmaGuard {
    rebuild: Option<codegraph_store::ActiveFullRebuild>,
}

/// Bounded wall-clock budget for acquiring the one outer exclusive lease. Never a
/// blocking wait: `IndexLease` polls `try_lock` against this monotonic deadline.
const REBUILD_LEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const READ_LEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const STATUS_LEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// How long a full rebuild of `kind` waits for its outer exclusive lease. An
/// automatic initialization steps aside after [`auto_init::LEASE_TIMEOUT`]
/// instead of queueing behind another process for the full budget.
fn rebuild_lease_timeout(kind: codegraph_store::RebuildKind) -> std::time::Duration {
    match kind {
        codegraph_store::RebuildKind::AutoInit => auto_init::LEASE_TIMEOUT,
        codegraph_store::RebuildKind::ExplicitInit | codegraph_store::RebuildKind::Reindex => {
            REBUILD_LEASE_TIMEOUT
        }
    }
}

impl BulkIndexPragmaGuard {
    fn begin(paths: &codegraph_core::IndexPaths, build: FullBuild<'_>) -> Result<Self> {
        let deadline = std::time::Instant::now() + rebuild_lease_timeout(build.kind());
        let rebuild = match build {
            // Under its lease it checks that the folder is still the one the
            // session checked, resolving it as `paths` were resolved.
            FullBuild::AutoInit { checked } => codegraph_store::begin_auto_init_rebuild(
                paths,
                checked,
                std::env::var("CODEGRAPH_DIR").ok().as_deref(),
                deadline,
                || false,
            )?,
            FullBuild::ExplicitInit | FullBuild::Reindex => {
                codegraph_store::begin_full_rebuild(paths, build.kind(), deadline, || false)?
            }
        };
        let rebuild = rebuild.open_store()?;
        Ok(Self {
            rebuild: Some(rebuild),
        })
    }

    fn finish(mut self) -> Result<()> {
        let rebuild = self
            .rebuild
            .take()
            .expect("a rebuild guard is finished at most once");
        rebuild.finish().map_err(Into::into)
    }
}

impl std::ops::Deref for BulkIndexPragmaGuard {
    type Target = codegraph_store::ActiveFullRebuild;

    fn deref(&self) -> &Self::Target {
        self.rebuild
            .as_ref()
            .expect("the CLI guard owns its active rebuild until finish")
    }
}

impl std::ops::DerefMut for BulkIndexPragmaGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.rebuild
            .as_mut()
            .expect("the CLI guard owns its active rebuild until finish")
    }
}

impl Drop for BulkIndexPragmaGuard {
    fn drop(&mut self) {
        if let Some(rebuild) = self.rebuild.take() {
            // No publication happens here by construction: the namespace stays
            // `phase=building`, so nothing can read a half-built graph.
            tracing::warn!(
                root = %rebuild.paths().current_root().display(),
                "full index did not finalize; index remains phase=building and unreadable",
            );
        }
    }
}

/// Transparent huge pages off for this process while a full index runs (W10-07).
///
/// mimalloc asks for huge pages for its own memory, and a full index runs one
/// heap per worker thread: each then holds whole 2 MiB pages, up to twice a
/// small project's memory at 32 threads. A short command's small heap takes far
/// fewer page faults with them, so only the index body turns them off. Pages
/// already in place stay as they are, and the processes the index starts
/// inherit the setting. The guard turns them back on only if it turned them
/// off: a setting the process inherited, or one the kernel cannot read or
/// change, is left as it was, so the work after the index (and any process
/// started after it) gets the setting the command began with.
#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
struct HugePagesOff {
    turned_off: bool,
}

#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
impl HugePagesOff {
    fn begin() -> Self {
        let turned_off = thp_disabled() == Some(false) && set_thp_disabled(true);
        Self { turned_off }
    }
}

#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
impl Drop for HugePagesOff {
    fn drop(&mut self) {
        if self.turned_off {
            set_thp_disabled(false);
        }
    }
}

#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
unsafe extern "C" {
    fn prctl(option: std::ffi::c_int, ...) -> std::ffi::c_int;
}

#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
const PR_SET_THP_DISABLE: std::ffi::c_int = 41;
#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
const PR_GET_THP_DISABLE: std::ffi::c_int = 42;

/// Whether transparent huge pages are off for this process, or `None` when
/// the kernel cannot say.
#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
fn thp_disabled() -> Option<bool> {
    let zero: std::ffi::c_ulong = 0;
    // SAFETY: PR_GET_THP_DISABLE requires its four arguments to be zero and
    // returns the setting; no pointer is passed.
    match unsafe { prctl(PR_GET_THP_DISABLE, zero, zero, zero, zero) } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Turns transparent huge pages off or on for this process; whether the
/// kernel accepted the change.
#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
fn set_thp_disabled(disabled: bool) -> bool {
    let zero: std::ffi::c_ulong = 0;
    // SAFETY: PR_SET_THP_DISABLE reads its second argument as a flag and
    // requires the other three to be zero; no pointer is passed.
    unsafe {
        prctl(
            PR_SET_THP_DISABLE,
            std::ffi::c_ulong::from(disabled),
            zero,
            zero,
            zero,
        ) == 0
    }
}

#[cfg(all(test, target_os = "linux"))]
mod huge_pages_tests {
    use super::{HugePagesOff, set_thp_disabled};

    /// `THP_enabled` of `/proc/self/status`, which kernels before 5.0 omit.
    fn thp_enabled() -> Option<String> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find_map(|line| line.strip_prefix("THP_enabled:"))
            .map(|value| value.trim().to_string())
    }

    /// Runs [`huge_pages_child`] in a child process with huge pages first
    /// `initially` on or off, so no other test of this binary sees the setting
    /// change or changes it underneath the check.
    fn run_child(initially: &str) {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "huge_pages_tests::huge_pages_child",
                "--nocapture",
            ])
            .env("CODEGRAPH_TEST_HUGE_PAGES_CHILD", initially)
            .output()
            .expect("run the child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child test did not run:\n{stdout}"
        );
    }

    /// The guard of [`super::index_project_inner`] turns huge pages off and
    /// back on.
    #[test]
    fn full_index_turns_transparent_huge_pages_off() {
        run_child("on");
    }

    /// A setting the process inherited stays off after the guard.
    #[test]
    fn full_index_keeps_inherited_huge_pages_off() {
        run_child("off");
    }

    #[test]
    fn huge_pages_child() {
        let Some(initially) = std::env::var_os("CODEGRAPH_TEST_HUGE_PAGES_CHILD") else {
            return;
        };
        if thp_enabled().is_none() {
            println!("this kernel does not report THP_enabled");
            return;
        }
        let inherited_off = initially == "off";
        assert!(set_thp_disabled(inherited_off), "set the starting setting");
        let before = if inherited_off { "0" } else { "1" };
        assert_eq!(thp_enabled().as_deref(), Some(before), "before the guard");
        {
            let _off = HugePagesOff::begin();
            assert_eq!(thp_enabled().as_deref(), Some("0"), "inside the guard");
        }
        assert_eq!(thp_enabled().as_deref(), Some(before), "after the guard");
    }
}

fn index_project_inner(
    project: &Path,
    build: FullBuild<'_>,
    verbose: bool,
    quiet: bool,
    diagnostics: &DiagnosticArgs,
    command: &'static str,
) -> Result<IndexSummary> {
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    let _huge_pages_off = HugePagesOff::begin();
    let started = std::time::Instant::now();
    let paths = index_paths(project)?;
    // An automatic initialization reads nothing of a folder other than the one
    // the session checked: the folder may have been replaced since `init`
    // compared it.
    if let FullBuild::AutoInit { checked } = build {
        auto_init::refuse_unless_checked(&paths, checked)?;
    }
    let index_root = paths.current_root().to_path_buf();
    // THIS project's own immutable config + extension overrides, read from its
    // resolved current index root. Nothing consults a process-global value,
    // another project's root, or the process working directory.
    let config = Config::load_for_paths(None, &paths)?;
    let extensions = codegraph_extract::ExtensionOverrides::load_for_paths(&paths);
    let options = ExtractOptions::for_project(&config, extensions);
    let framework_context = codegraph_resolve::framework::FrameworkExtractionContext::new(
        project.to_string_lossy().into_owned(),
        codegraph_resolve::frameworks::godot_dsl_config::GodotDslConfig::load_for_paths(&paths),
    )
    .with_max_file_size(config.indexing.max_file_size);
    if !quiet {
        eprintln!("Scanning files…");
    }
    let scan_started = std::time::Instant::now();
    // Capture git before the scan, so the pending-status record this build
    // writes is race-safe (#1878).
    let git_capture = codegraph_watch::GitIndexCapture::begin(project, &options);
    let scan = codegraph_extract::engine::scan_project_with_stats(project, &options)?;
    if !quiet && let Some(notice) = codegraph_extract::unstorable_notice(&scan.unstorable) {
        eprintln!("warning: {notice}");
    }
    let files_skipped_unsupported = scan
        .unsupported_by_extension
        .values()
        .copied()
        .sum::<usize>() as i64;
    let mut top_unsupported_extensions = scan
        .unsupported_by_extension
        .into_iter()
        .collect::<Vec<_>>();
    top_unsupported_extensions.sort_by(|(left_ext, left_count), (right_ext, right_count)| {
        right_count
            .cmp(left_count)
            .then_with(|| left_ext.cmp(right_ext))
    });
    top_unsupported_extensions.truncate(5);
    let files = scan.files;
    // Recorded with the index so a later sync can tell a retargeted link (#935).
    let followed_links = scan.links;
    let scan_duration = scan_started.elapsed();
    let mut diagnostic_run = DiagnosticRun::start(
        project,
        &index_root,
        command,
        diagnostics,
        json!({
            "version": VERSION,
            "platform": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "rayonThreads": rayon::current_num_threads(),
            "command": command,
            "fileTotal": files.len(),
            "windowSize": PARSE_REORDER_WINDOW,
            "configLimits": {
                "maxFileSizeBytes": options.max_file_size,
                "includeRuleCount": options.include.len(),
                "excludeRuleCount": options.exclude.len(),
                "ignoreDirCount": options.ignore_dirs.len(),
                "ignorePathCount": options.ignore_paths.len(),
            },
        }),
    )?;
    if let Some(path) = diagnostic_run.path() {
        // This one line is intentionally independent of --quiet so a feedback
        // bundle remains discoverable when all ordinary progress is suppressed.
        eprintln!("Debug log: {}", path.display());
    }
    diagnostic_run.phase_start("scan");
    diagnostic_run.phase_end("scan", scan_duration, json!({ "fileTotal": files.len() }));

    // One destructive rebuild under ONE outer exclusive lease: classify, publish
    // `phase=building`, remove the previous DB files, then open the fresh
    // write-capable target. The index root and DB are created by the rebuild
    // layer, so nothing below reconstructs a path or reopens the namespace.
    //
    // `synchronous=OFF` + a larger page cache speed up the from-scratch bulk index,
    // which does not memory-map the file (the cache holds its pages, and a map
    // counted them twice). Their restore is part of the guard's EXPLICIT FALLIBLE
    // `finish`, not a trailing statement, because every `?` below would skip a
    // trailing restore.
    // If the body bails out early, the guard's Drop only attempts state-gated
    // pragma repair/compaction/close and publishes nothing: the namespace stays
    // `phase=building` and unreadable.
    let mut store = BulkIndexPragmaGuard::begin(&paths, build)?;
    diagnostic_run.relocate_to_index_root(&index_root);
    store.set_bulk_index_pragmas()?;

    let before = store.counts()?;
    let mut files_indexed = 0;
    let mut files_skipped = 0;
    let mut files_errored = 0;
    let mut files_not_source = 0_u64;
    let mut warnings = Vec::new();
    // The files that could not be read, in the scan's sorted order.
    let mut unreadable = Vec::new();

    // Stream the graph to the store in capped batches instead of holding the whole
    // project in memory. Equivalence with the all-at-once path is byte-for-byte and
    // load-bearing, so the original insert order is reproduced exactly:
    //   1. nodes flush in sorted `scan_project` file order, each file's nodes in
    //      emission order — the resolver's name-matcher tie-break reads candidates
    //      back in node rowid order (`codegraph-resolve` `order_candidates`);
    //   2. ALL nodes are written before ANY edge, because `insert_edges` drops edges
    //      whose endpoints are absent;
    //   3. edges then refs replay in the same file order, so their autoincrement
    //      rowids match the all-at-once path.
    // Edges/refs cannot flush during the node pass (rule 2) and would dominate memory,
    // so they spill to a temp file and stream back in a second batched pass.
    const NODE_FLUSH_ROWS: usize = 10_000;
    const EDGE_FLUSH_ROWS: usize = 20_000;
    const REF_FLUSH_ROWS: usize = 20_000;
    const RESOLVE_BATCH_ROWS: usize = 5_000;

    let mut spill = SpillWriter::new(index_root.clone())?;
    let mut pending_nodes: Vec<Node> = Vec::with_capacity(NODE_FLUSH_ROWS);

    let bar = progress_bar(
        files.len() as u64,
        quiet,
        "{spinner:.green} Indexing [{bar:30}] {pos}/{len} files ({elapsed}) {wide_msg}",
    );
    if verbose {
        bar.set_message(format!(
            "parsing ({} threads)",
            rayon::current_num_threads()
        ));
    }

    // The scheduler, not workers, owns the reorder window. It submits at most
    // 512 files initially and replenishes one slot only after one sorted result
    // has been persisted. Workers only read + parse and therefore never block on
    // window backpressure; the single consumer remains the only Store writer.
    let base_message = if verbose {
        format!("parsing ({} threads)", rayon::current_num_threads())
    } else {
        "parsing".to_string()
    };
    bar.set_message(base_message.clone());
    bar.enable_steady_tick(std::time::Duration::from_millis(250));
    let (tracker, monitor) = IndexTracker::start(bar.clone(), diagnostic_run.sink(), base_message);
    diagnostic_run.phase_start("parse_write");
    let parse_started = std::time::Instant::now();

    // `None` for an MPEG transport stream named `.ts`: video, not source (#1910).
    // A JavaScript-family module's surface rides along for the consumer to
    // record once every file row is stored (W4a-F3), and so do what a C/C++
    // file holds for its namespace row (W4-CPP-07) and a Java file's head row
    // (W4-JVM-01).
    type ParsePayload = Option<(
        String,
        FileRecord,
        ExtractionResult,
        Option<ModuleSurface>,
        Option<codegraph_watch::cpp_namespace_rows::NamespaceScan>,
        // The Java head row, encoded.
        Option<String>,
        Option<codegraph_resolve::kotlin_scope::KotlinSurface>,
        Option<codegraph_resolve::scala_scope::ScalaSurface>,
        Option<codegraph_resolve::csharp_types::CsharpSurface>,
        Option<codegraph_resolve::member_types::MemberSurface>,
        Option<codegraph_resolve::cpp_member_rows::CppMemberRow>,
        Option<codegraph_resolve::ruby_scope::HeadRow>,
        Option<codegraph_resolve::cfml_scope::HeadRow>,
        Option<codegraph_resolve::solidity_scope::HeadRow>,
        Option<codegraph_resolve::swift_type_visibility::HeadRow>,
        Option<codegraph_resolve::objc_scope::HeadRow>,
        Option<codegraph_resolve::go_packages::HeadRow>,
        Option<codegraph_resolve::rust_modules::ModuleRow>,
        Option<codegraph_resolve::php_scope::HeadRow>,
        Option<codegraph_watch::class_heads::HeadsRow>,
        Option<codegraph_resolve::lua_scope::LuaModuleRow>,
        Option<codegraph_resolve::dart_scope::HeadRow>,
        Option<codegraph_resolve::dart_libraries::LibraryRow>,
        Option<codegraph_watch::rn_bridges::BridgeFacts>,
        // The binding-facts digest lane B compares (W7-31, OD-B72).
        Option<String>,
        Option<codegraph_watch::terraform_wiring::WiringRow>,
    )>;
    let mut surfaces: Vec<(String, ModuleSurface)> = Vec::new();
    let mut namespace_scans: Vec<(String, codegraph_watch::cpp_namespace_rows::NamespaceScan)> =
        Vec::new();
    // Each Java file's head row encoded as the store holds it, one string a
    // file until the rows are written.
    let mut head_rows: Vec<(String, String)> = Vec::new();
    let mut kotlin_rows: Vec<(String, codegraph_resolve::kotlin_scope::KotlinSurface)> = Vec::new();
    let mut scala_rows: Vec<(String, codegraph_resolve::scala_scope::ScalaSurface)> = Vec::new();
    let mut csharp_rows: Vec<(String, codegraph_resolve::csharp_types::CsharpSurface)> = Vec::new();
    let mut member_rows: Vec<(String, codegraph_resolve::member_types::MemberSurface)> = Vec::new();
    let mut cpp_member_rows: Vec<(String, codegraph_resolve::cpp_member_rows::CppMemberRow)> =
        Vec::new();
    let mut ruby_rows: Vec<(String, codegraph_resolve::ruby_scope::HeadRow)> = Vec::new();
    let mut cfml_rows: Vec<(String, codegraph_resolve::cfml_scope::HeadRow)> = Vec::new();
    let mut solidity_rows: Vec<(String, codegraph_resolve::solidity_scope::HeadRow)> = Vec::new();
    let mut swift_rows: Vec<(String, codegraph_resolve::swift_type_visibility::HeadRow)> =
        Vec::new();
    let mut objc_rows: Vec<(String, codegraph_resolve::objc_scope::HeadRow)> = Vec::new();
    let mut go_rows: Vec<(String, codegraph_resolve::go_packages::HeadRow)> = Vec::new();
    let mut rust_module_rows: Vec<(String, codegraph_resolve::rust_modules::ModuleRow)> =
        Vec::new();
    let mut php_rows: Vec<(String, codegraph_resolve::php_scope::HeadRow)> = Vec::new();
    let mut class_head_rows: Vec<(String, codegraph_watch::class_heads::HeadsRow)> = Vec::new();
    let mut bridge_rows: Vec<(String, codegraph_watch::rn_bridges::BridgeFacts)> = Vec::new();
    let mut terraform_rows: Vec<(String, codegraph_watch::terraform_wiring::WiringRow)> =
        Vec::new();
    let mut lua_rows: Vec<(String, codegraph_resolve::lua_scope::LuaModuleRow)> = Vec::new();
    let mut dart_rows: Vec<(String, codegraph_resolve::dart_scope::HeadRow)> = Vec::new();
    let mut dart_library_rows: Vec<(String, codegraph_resolve::dart_libraries::LibraryRow)> =
        Vec::new();
    let mut binding_facts_rows: Vec<(String, String)> = Vec::new();
    let schedule_tracker = tracker.clone();
    let parse_tracker = tracker.clone();
    let buffer_tracker = tracker.clone();
    let persist_tracker = tracker.clone();
    // The single writer's busy time, measured only when it is printed
    // (`CODEGRAPH_PHASE_TIMINGS=1`): parse_write less it is the time the
    // writer waited for parsed files.
    let measure_store_busy = diagnostic_run.timings_enabled();
    let mut store_busy = std::time::Duration::ZERO;
    let parse_result = run_ordered_parallel_window(
        files.len(),
        PARSE_REORDER_WINDOW,
        |index| schedule_tracker.scheduled(index, &files[index]),
        |index| -> Result<ParsePayload> {
            let relative = &files[index];
            // The scan yields stored forms only (S1b-1).
            debug_assert!(
                codegraph_core::project_path::is_stored_form(relative),
                "scan produced {relative:?}"
            );
            let full = project.join(relative);

            parse_tracker.stage(index, "read");
            // A file that is there but cannot be read is recorded with the
            // failure and no content, and the rest of the project is indexed;
            // one gone since the scan (or no regular file once opened) is not
            // recorded, as a sync records neither.
            let (metadata, source) =
                match codegraph_extract::read_source_file(&full, relative, options.max_file_size) {
                    Ok((metadata, source)) => (Some(metadata), source),
                    Err(error) => match codegraph_extract::SourceText::of_failed_read(&error) {
                        Some(unreadable) => (None, unreadable),
                        None => return Ok(None),
                    },
                };
            // A file over the limit was never read: its size stamp stands in for
            // its content, in the hash and in the generated-file check. A video
            // clip named `.ts` is not source at all, so it is not recorded.
            let Some(content_hash) = source.content_hash() else {
                return Ok(None);
            };
            let hash_input = source.hash_input().unwrap_or_default();
            parse_tracker.stage(index, "prepare");
            let language = detect_language_of(relative, &source, &options.extensions);
            parse_tracker.file_info(
                index,
                metadata.as_ref().map_or(0, fs::Metadata::len),
                language,
            );

            let result =
                codegraph_extract::engine::extraction_of(relative, &source, &options, |stage| {
                    parse_tracker.extraction_stage(index, stage)
                });
            let file = FileRecord {
                path: relative.clone(),
                content_hash,
                language,
                size: metadata
                    .as_ref()
                    .map_or(codegraph_core::source_file::UNREADABLE_SIZE, |metadata| {
                        metadata.len() as i64
                    }),
                modified_at: metadata.as_ref().map_or(
                    codegraph_core::source_file::UNREADABLE_MODIFIED_AT,
                    modified_millis,
                ),
                indexed_at: now_millis(),
                node_count: result
                    .nodes
                    .iter()
                    .filter(|node| node.file_path == *relative)
                    .count() as i64,
                errors: result.errors.clone(),
                generated: detect_generated_file(relative, &hash_input),
            };
            parse_tracker.parsed(index, &result);
            let surface = codegraph_watch::module_surfaces::surface_of(relative, language, &source);
            let namespace_scan =
                codegraph_watch::cpp_namespace_rows::scan_of(relative, language, &source);
            let head_row =
                codegraph_watch::java_heads::encoded_row_of(language, &source, &result.nodes);
            let kotlin_row = codegraph_watch::kotlin_surfaces::row_of(
                relative,
                language,
                &source,
                &result.nodes,
            );
            let scala_row =
                codegraph_watch::scala_surfaces::row_of(relative, language, &source, &result.nodes);
            let csharp_row =
                codegraph_watch::csharp_surfaces::row_of(language, &source, &result.nodes);
            let member_row =
                codegraph_watch::member_surfaces::row_of(language, &source, &result.nodes);
            let cpp_member_row =
                codegraph_watch::cpp_member_rows::row_of(language, &source, &result.nodes);
            let ruby_row = codegraph_watch::ruby_heads::row_of(language, &source, &result.nodes);
            let cfml_row =
                codegraph_watch::cfml_heads::row_of(relative, language, &source, &result.nodes);
            let solidity_row =
                codegraph_watch::solidity_heads::row_of(language, &source, &result.nodes);
            let swift_row = codegraph_watch::swift_heads::row_of(language, &source, &result.nodes);
            let objc_row = codegraph_watch::objc_heads::row_of(language, &source, &result.nodes);
            let go_row = codegraph_watch::go_heads::row_of(language, &source, &result.nodes);
            let rust_module_row =
                codegraph_watch::rust_modules::row_of(language, &source, &result.nodes);
            let php_row = codegraph_watch::php_heads::row_of(language, &source, &result.nodes);
            let class_head_row =
                codegraph_watch::class_heads::row_of(language, &source, &result.nodes);
            let lua_row = codegraph_watch::lua_modules::row_of(language, &source, &result.nodes);
            let dart_row = codegraph_watch::dart_heads::row_of(language, &source, &result.nodes);
            let dart_library_row = codegraph_watch::dart_libraries::row_of(language, &source);
            let bridge_row = codegraph_watch::rn_bridges::row_of(relative, &source, &result.nodes);
            let binding_facts_row = codegraph_watch::binding_facts::row_of(
                relative,
                language,
                &source,
                &result.nodes,
                &result.edges,
            );
            let terraform_row =
                codegraph_watch::terraform_wiring::row_of(language, &source, &result.nodes);
            Ok(Some((
                relative.clone(),
                file,
                result,
                surface,
                namespace_scan,
                head_row,
                kotlin_row,
                scala_row,
                csharp_row,
                member_row,
                cpp_member_row,
                ruby_row,
                cfml_row,
                solidity_row,
                swift_row,
                objc_row,
                go_row,
                rust_module_row,
                php_row,
                class_head_row,
                lua_row,
                dart_row,
                dart_library_row,
                bridge_row,
                binding_facts_row,
                terraform_row,
            )))
        },
        |buffered| buffer_tracker.buffered(buffered),
        |index, payload| {
            let _busy = BusyTimer::start(measure_store_busy, &mut store_busy);
            let Some((
                relative,
                file,
                mut result,
                surface,
                namespace_scan,
                head_row,
                kotlin_row,
                scala_row,
                csharp_row,
                member_row,
                cpp_member_row,
                ruby_row,
                cfml_row,
                solidity_row,
                swift_row,
                objc_row,
                go_row,
                rust_module_row,
                php_row,
                class_head_row,
                lua_row,
                dart_row,
                dart_library_row,
                bridge_row,
                binding_facts_row,
                terraform_row,
            )) = payload
            else {
                files_not_source += 1;
                persist_tracker.persisted(index);
                return Ok(());
            };
            let fatal_errors = file
                .errors
                .iter()
                .filter(|error| !codegraph_extract::is_extraction_warning(error))
                .count();
            warnings.extend(
                file.errors
                    .iter()
                    .filter(|error| codegraph_extract::is_extraction_warning(error))
                    .cloned(),
            );
            if fatal_errors == 0 {
                files_indexed += 1;
            } else if result.nodes.is_empty() {
                files_skipped += 1;
            } else {
                files_errored += 1;
            }
            if codegraph_extract::engine::is_read_failure_row(&file) {
                unreadable.push(relative.clone());
            }

            let persist = (|| -> Result<()> {
                store.upsert_file(&file)?;
                pending_nodes.append(&mut result.nodes);
                if pending_nodes.len() >= NODE_FLUSH_ROWS {
                    store.upsert_nodes(&pending_nodes)?;
                    pending_nodes.clear();
                }
                spill.write_edges(&result.edges)?;
                spill.write_refs(&result.unresolved_references)?;
                Ok(())
            })();
            if let Err(error) = persist {
                persist_tracker.failed(index, &error);
                return Err(error);
            }
            if let Some(scan) = namespace_scan {
                namespace_scans.push((relative.clone(), scan));
            }
            if let Some(row) = head_row {
                head_rows.push((relative.clone(), row));
            }
            if let Some(row) = kotlin_row {
                kotlin_rows.push((relative.clone(), row));
            }
            if let Some(row) = scala_row {
                scala_rows.push((relative.clone(), row));
            }
            if let Some(row) = csharp_row {
                csharp_rows.push((relative.clone(), row));
            }
            if let Some(row) = member_row {
                member_rows.push((relative.clone(), row));
            }
            if let Some(row) = cpp_member_row {
                cpp_member_rows.push((relative.clone(), row));
            }
            if let Some(row) = ruby_row {
                ruby_rows.push((relative.clone(), row));
            }
            if let Some(row) = cfml_row {
                cfml_rows.push((relative.clone(), row));
            }
            if let Some(row) = solidity_row {
                solidity_rows.push((relative.clone(), row));
            }
            if let Some(row) = swift_row {
                swift_rows.push((relative.clone(), row));
            }
            if let Some(row) = objc_row {
                objc_rows.push((relative.clone(), row));
            }
            if let Some(row) = go_row {
                go_rows.push((relative.clone(), row));
            }
            if let Some(row) = rust_module_row {
                rust_module_rows.push((relative.clone(), row));
            }
            if let Some(row) = php_row {
                php_rows.push((relative.clone(), row));
            }
            if let Some(row) = class_head_row {
                class_head_rows.push((relative.clone(), row));
            }
            if let Some(row) = lua_row {
                lua_rows.push((relative.clone(), row));
            }
            if let Some(row) = dart_row {
                dart_rows.push((relative.clone(), row));
            }
            if let Some(row) = dart_library_row {
                dart_library_rows.push((relative.clone(), row));
            }
            if let Some(row) = bridge_row {
                bridge_rows.push((relative.clone(), row));
            }
            if let Some(row) = binding_facts_row {
                binding_facts_rows.push((relative.clone(), row));
            }
            if let Some(row) = terraform_row {
                terraform_rows.push((relative.clone(), row));
            }
            if let Some(surface) = surface {
                surfaces.push((relative, surface));
            }
            persist_tracker.persisted(index);
            Ok(())
        },
    );
    monitor.stop();
    parse_result?;
    diagnostic_run.phase_end(
        "parse_write",
        parse_started.elapsed(),
        json!({
            "persisted": bar.position(),
            "filesIndexed": files_indexed,
            "filesSkipped": files_skipped,
            "filesErrored": files_errored,
        }),
    );
    diagnostic_run.phase_part("parse_write.store_busy", store_busy);

    let scan_files = bar.position() - files_not_source;
    finish_phase(
        &bar,
        &format!("Indexed {} files", format_number(scan_files as i64)),
    );

    diagnostic_run.phase_start("node_write");
    let node_write_started = std::time::Instant::now();
    let pb = phase_spinner("Persisting nodes", quiet);
    if !pending_nodes.is_empty() {
        store.upsert_nodes(&pending_nodes)?;
    }
    drop(pending_nodes);
    // Every file row is stored: the module-surface rows can resolve what
    // their barrels forward (W4a-F3).
    codegraph_watch::module_surfaces::write_index_rows(
        &store,
        project,
        options.max_file_size,
        &surfaces,
    )?;
    drop(surfaces);
    codegraph_watch::cpp_namespace_rows::write_index_rows(&store, &mut namespace_scans)?;
    drop(namespace_scans);
    codegraph_watch::java_heads::write_index_rows(&store, &mut head_rows)?;
    drop(head_rows);
    codegraph_watch::kotlin_surfaces::write_index_rows(&store, &mut kotlin_rows)?;
    drop(kotlin_rows);
    codegraph_watch::scala_surfaces::write_index_rows(&store, &mut scala_rows)?;
    drop(scala_rows);
    codegraph_watch::csharp_surfaces::write_index_rows(&store, &mut csharp_rows)?;
    drop(csharp_rows);
    codegraph_watch::member_surfaces::write_index_rows(&store, &mut member_rows)?;
    drop(member_rows);
    codegraph_watch::cpp_member_rows::write_index_rows(&store, &mut cpp_member_rows)?;
    drop(cpp_member_rows);
    codegraph_watch::ruby_heads::write_index_rows(&store, &mut ruby_rows)?;
    drop(ruby_rows);
    codegraph_watch::cfml_heads::write_index_rows(&store, &mut cfml_rows)?;
    drop(cfml_rows);
    codegraph_watch::solidity_heads::write_index_rows(&store, &mut solidity_rows)?;
    codegraph_watch::shopify_themes::write_index_row(&store, project)?;
    drop(solidity_rows);
    codegraph_watch::swift_heads::write_index_rows(&store, &mut swift_rows)?;
    drop(swift_rows);
    codegraph_watch::objc_heads::write_index_rows(&store, &mut objc_rows)?;
    drop(objc_rows);
    codegraph_watch::go_heads::write_index_rows(&store, &mut go_rows)?;
    drop(go_rows);
    codegraph_watch::rust_modules::write_index_rows(&store, &mut rust_module_rows)?;
    drop(rust_module_rows);
    codegraph_watch::php_heads::write_index_rows(&store, &mut php_rows)?;
    drop(php_rows);
    codegraph_watch::class_heads::write_index_rows(&store, &mut class_head_rows)?;
    drop(class_head_rows);
    codegraph_watch::rn_bridges::write_index_rows(&store, &mut bridge_rows)?;
    drop(bridge_rows);
    codegraph_watch::terraform_wiring::write_index_rows(&store, &mut terraform_rows)?;
    drop(terraform_rows);
    codegraph_watch::lua_modules::write_index_rows(&store, &mut lua_rows)?;
    drop(lua_rows);
    codegraph_watch::dart_heads::write_index_rows(&store, &mut dart_rows)?;
    drop(dart_rows);
    codegraph_watch::dart_libraries::write_index_rows(&store, &mut dart_library_rows)?;
    drop(dart_library_rows);
    codegraph_watch::binding_facts::write_index_rows(&store, &mut binding_facts_rows)?;
    drop(binding_facts_rows);
    codegraph_watch::dart_libraries::write_pubspec_rows(&store, project)?;
    // A fresh index leaves no C/C++ (W4-CPP-04), Java (W4-JVM-01), Kotlin
    // (W4-JVM-03), Scala (W4-SC-01), C# (W4-CS-01), member-walk (W4-CS-03)
    // Ruby (W4-RB-01), CFML (W4-CF-01), Swift (W4-SW-01), Objective-C
    // (W4-SW-04), Go (W4-GO-01), Rust receiver (W4-RS-03), PHP
    // (W4-PHP-01), case-folded (W4-PHP-03), Lua (W4-LUA-01), R base-binding
    // (W4-R-01), Dart head (W4-DART-01), Dart library (W4-DART-02), Play
    // (W7-19c), Laravel or Drupal (W7-19d), Rails (W7-19e), Rust crate root
    // (W7-19h) or bridge (W7-21) dependent unrefreshed.
    codegraph_watch::cpp_dependents::write_marker(&store)?;
    codegraph_watch::java_heads::write_marker(&store)?;
    codegraph_watch::kotlin_surfaces::write_marker(&store)?;
    codegraph_watch::scala_surfaces::write_marker(&store)?;
    codegraph_watch::csharp_surfaces::write_marker(&store)?;
    codegraph_watch::member_surfaces::write_marker(&store)?;
    codegraph_watch::ruby_heads::write_marker(&store)?;
    codegraph_watch::cfml_heads::write_marker(&store)?;
    codegraph_watch::solidity_heads::write_marker(&store)?;
    codegraph_watch::shopify_themes::write_marker(&store)?;
    codegraph_watch::swift_heads::write_marker(&store)?;
    codegraph_watch::objc_heads::write_marker(&store)?;
    codegraph_watch::go_heads::write_marker(&store)?;
    codegraph_watch::rust_modules::write_marker(&store)?;
    codegraph_watch::rust_receivers::write_marker(&store)?;
    codegraph_watch::php_heads::write_marker(&store)?;
    codegraph_watch::class_heads::write_marker(&store)?;
    codegraph_watch::case_folded::write_marker(&store)?;
    codegraph_watch::lua_modules::write_marker(&store)?;
    // The Lua loader settings this index is extracted and resolved under
    // (W9-02), for a project naming none too.
    codegraph_watch::lua_modules::write_loaders(&store, &options.lua_loaders)?;
    codegraph_watch::r_bindings::write_marker(&store)?;
    codegraph_watch::play_routes::write_marker(&store)?;
    codegraph_watch::laravel_routes::write_marker(&store)?;
    codegraph_watch::drupal_refs::write_marker(&store)?;
    codegraph_watch::rails_routes::write_marker(&store)?;
    codegraph_watch::vapor_routes::write_marker(&store)?;
    codegraph_watch::rn_bridges::write_marker(&store)?;
    codegraph_watch::terraform_wiring::write_marker(&store)?;
    codegraph_watch::rust_crate_roots::write_marker(&store)?;
    codegraph_watch::dart_heads::write_marker(&store)?;
    codegraph_watch::dart_libraries::write_marker(&store)?;
    finish_phase(&pb, "Persisted nodes");
    diagnostic_run.phase_end("node_write", node_write_started.elapsed(), json!({}));

    // WAL-valve fold threshold (#1231): with bulk autocheckpoint deferred
    // (set_bulk_index_pragmas), fold the WAL back whenever it grows past this
    // size so it never balloons unbounded across the edge/ref replay passes.
    let wal_valve_bytes = codegraph_store::wal_valve_threshold_bytes();
    let mut spill = spill.into_reader()?;
    diagnostic_run.phase_start("edge_write");
    let edge_write_started = std::time::Instant::now();
    let pb = phase_spinner("Persisting edges", quiet);
    spill.replay_edges(EDGE_FLUSH_ROWS, |batch| {
        store.insert_edges(batch).map_err(anyhow::Error::from)?;
        store
            .checkpoint_wal_if_over(wal_valve_bytes)
            .map_err(anyhow::Error::from)?;
        Ok(())
    })?;
    finish_phase(&pb, "Persisted edges");
    diagnostic_run.phase_end("edge_write", edge_write_started.elapsed(), json!({}));
    diagnostic_run.phase_start("reference_write");
    let reference_write_started = std::time::Instant::now();
    let pb = phase_spinner("Persisting references", quiet);
    spill.replay_refs(REF_FLUSH_ROWS, |batch| {
        store
            .insert_unresolved_refs(batch)
            .map_err(anyhow::Error::from)?;
        store
            .checkpoint_wal_if_over(wal_valve_bytes)
            .map_err(anyhow::Error::from)?;
        Ok(())
    })?;
    finish_phase(&pb, "Persisted references");
    diagnostic_run.phase_end(
        "reference_write",
        reference_write_started.elapsed(),
        json!({}),
    );
    spill.cleanup();

    diagnostic_run.phase_start("framework_extract");
    let framework_started = std::time::Instant::now();
    let pb = phase_spinner("Detecting frameworks", quiet);
    let mut resolver = ReferenceResolver::new(project.to_string_lossy())
        .with_max_file_size(options.max_file_size)
        .with_lua_loaders(std::sync::Arc::clone(&options.lua_loaders));
    // Detect frameworks then run their per-file extract (route/component/handler
    // nodes + refs) BEFORE resolution, mirroring the upstream tree-sitter.ts:4796-4819
    // framework-extraction pass feeding the resolution pipeline.
    {
        let context = resolver.store_context(&store);
        resolver.initialize(&context);
    }
    // What resolution reads of the control files, and the frameworks it
    // detected (W5-06), once every file row is stored.
    codegraph_watch::control_inputs::write_index_rows(
        &store,
        project,
        &resolver.framework_signature(),
    )?;
    if resolver.has_framework_resolvers() {
        let relative_files = store
            .all_files()?
            .into_iter()
            .map(|f| f.path)
            .collect::<Vec<_>>();
        resolver.extract_and_persist_frameworks_with(
            &mut store,
            &relative_files,
            &framework_context,
            &options.extensions,
        )?;
    }
    finish_phase(&pb, "Detected frameworks");
    diagnostic_run.phase_end(
        "framework_extract",
        framework_started.elapsed(),
        json!({ "enabled": resolver.has_framework_resolvers() }),
    );
    diagnostic_run.phase_start("framework_finalize");
    let framework_finalize_started = std::time::Instant::now();
    let pb = phase_spinner("Finalizing frameworks", quiet);
    // Cross-file framework finalization (NestJS RouterModule prefixes, React
    // Router routes named after a constant, then the routes of tables
    // another file hands React Router) BEFORE resolution, as upstream's
    // index runs runPostExtract: a navigation call resolves against the
    // route's final name.
    resolver.run_post_extract(&mut store)?;
    resolver.run_cross_file_nodes(&mut store)?;
    finish_phase(&pb, "Finalized frameworks");
    diagnostic_run.phase_end(
        "framework_finalize",
        framework_finalize_started.elapsed(),
        json!({}),
    );
    // Finished from INSIDE the callback on the final chunk so the retained line
    // lands before the resolver's deferred passes (which resolve refs this bar
    // does not count). The trailing finish covers the no-chunk case where the
    // callback never fires; `done_in_callback` prevents a double finish.
    let resolve_bar = progress_bar(
        0,
        quiet,
        "{spinner:.green} Resolving references [{bar:30}] {pos}/{len} ({elapsed})",
    );
    let mut bar_sized = false;
    let mut done_in_callback = false;
    diagnostic_run.phase_start("reference_resolution");
    let resolution_started = std::time::Instant::now();
    let resolution_sink = diagnostic_run.sink();
    let mut resolution_timings = None;
    resolver.resolve_and_persist_batched_with_observer(
        &mut store,
        RESOLVE_BATCH_ROWS,
        |processed, total| {
            if !bar_sized {
                resolve_bar.set_length(total);
                bar_sized = true;
            }
            resolve_bar.set_position(processed);
            if processed >= total && !done_in_callback {
                finish_phase(&resolve_bar, "Resolved references");
                done_in_callback = true;
            }
        },
        |observation| {
            if let codegraph_resolve::ResolutionObservation::Timings(timings) = observation {
                resolution_timings = Some(timings);
                return;
            }
            let Some(sink) = &resolution_sink else {
                return;
            };
            match observation {
                codegraph_resolve::ResolutionObservation::Setup {
                    node_count,
                    reference_count,
                    streaming,
                    batch_size,
                } => sink.emit(
                    "resolution_setup",
                    json!({
                        "nodes": node_count,
                        "references": reference_count,
                        "mode": if streaming { "streaming" } else { "snapshot" },
                        "batchSize": batch_size,
                    }),
                ),
                codegraph_resolve::ResolutionObservation::BatchComplete {
                    batch,
                    processed,
                    total,
                } => sink.emit(
                    "resolution_batch",
                    json!({
                        "batch": batch,
                        "processed": processed,
                        "total": total,
                    }),
                ),
                // Kept above, for the phase-timing lines.
                codegraph_resolve::ResolutionObservation::Timings(_) => {}
            }
        },
    )?;
    if !done_in_callback {
        finish_phase(&resolve_bar, "Resolved references");
    }
    diagnostic_run.phase_end(
        "reference_resolution",
        resolution_started.elapsed(),
        json!({ "processed": resolve_bar.position(), "total": resolve_bar.length() }),
    );
    if let Some(timings) = resolution_timings
        && diagnostic_run.timings_enabled()
    {
        for (part, took) in timings.parts() {
            diagnostic_run.phase_part(&format!("reference_resolution.{part}"), took);
        }
    }
    // The dispatch edges no reference names, over the finished base graph
    // (W7-14).
    diagnostic_run.phase_start("synthesis");
    let synthesis_started = std::time::Instant::now();
    let (synthesis, stage_timings) =
        codegraph_resolve::synthesis::run_stage_timed(&mut store, project, &options)?;
    codegraph_resolve::synthesis::write_marker(&store)?;
    diagnostic_run.phase_end(
        "synthesis",
        synthesis_started.elapsed(),
        json!({ "edges": synthesis.inserted }),
    );
    print_stage_timings(&diagnostic_run, &stage_timings);
    // Every reference is now in `unresolved_refs` or `resolved_refs`
    // (W5-09e).
    codegraph_watch::resolved_refs::write_marker(&store, &options, &framework_context)?;
    store.set_project_metadata("indexed_with_version", VERSION)?;
    codegraph_watch::record_followed_links(&store, &followed_links)?;
    if let Some(capture) = git_capture {
        capture.record(&store, project, &options, !followed_links.is_empty())?;
    }
    let after = store.counts()?;
    // Explicit fallible finalization: pragma restore -> checkpoint + compaction ->
    // extraction stamp -> stamp checkpoint -> close the final connection ->
    // publish `phase=current` (and remove a tombstone only for a successful
    // explicit init). The namespace becomes readable at the LAST step, or not at
    // all. Counts are read BEFORE the connection closes.
    diagnostic_run.phase_start("publish");
    let publish_started = std::time::Instant::now();
    let pb = phase_spinner("Publishing index", quiet);
    store.finish()?;
    finish_phase(&pb, "Published index");
    diagnostic_run.phase_end("publish", publish_started.elapsed(), json!({}));
    unreadable.sort();
    let summary = IndexSummary {
        files_indexed,
        files_skipped,
        files_errored,
        files_skipped_unsupported,
        top_unsupported_extensions,
        nodes_created: after.node_count - before.node_count,
        edges_created: after.edge_count - before.edge_count,
        duration_ms: started.elapsed().as_millis() as i64,
        warnings,
        unreadable,
    };
    diagnostic_run.finish_success(json!({
        "durationMs": summary.duration_ms,
        "filesIndexed": summary.files_indexed,
        "filesSkipped": summary.files_skipped,
        "filesErrored": summary.files_errored,
        "filesSkippedUnsupported": summary.files_skipped_unsupported,
        "topUnsupportedExtensions": summary.top_unsupported_extensions,
        "nodesCreated": summary.nodes_created,
        "edgesCreated": summary.edges_created,
        "warnings": summary.warnings,
    }));
    Ok(summary)
}

/// Index-keyed reorder buffer for the streaming index consumer: parsed payloads
/// arrive out of order and are drained strictly by ascending index, reproducing
/// the serial sorted-scan persist order regardless of parse-completion timing.
struct ReorderBuffer<T> {
    pending: BTreeMap<usize, T>,
}

impl<T> ReorderBuffer<T> {
    fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
        }
    }

    fn insert(&mut self, index: usize, payload: T) {
        self.pending.insert(index, payload);
    }

    fn take(&mut self, index: usize) -> Option<T> {
        self.pending.remove(&index)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.len()
    }
}

/// Run `parse` in Rayon while consuming results in strict ascending index order.
///
/// Only the caller schedules work: it submits the first `window` tasks, then
/// submits exactly one replacement after one result has been consumed
/// successfully. Workers never wait on the reorder window, so a slow head task
/// cannot strand every Rayon worker behind a condition variable. At all times,
/// running plus completed-but-not-consumed tasks are bounded by `window`.
fn run_ordered_parallel_window<T>(
    count: usize,
    window: usize,
    mut on_schedule: impl FnMut(usize),
    parse: impl Fn(usize) -> Result<T> + Sync,
    mut on_buffered: impl FnMut(usize),
    mut consume: impl FnMut(usize, T) -> Result<()>,
) -> Result<()>
where
    T: Send,
{
    if window == 0 {
        bail!("parallel parse window must be at least one");
    }
    if count == 0 {
        return Ok(());
    }

    // Keep the scheduler/consumer on the CLI thread. Only spawned parse jobs
    // enter the Rayon pool, so even a two-thread pool retains both workers for
    // parsing while the caller waits for ordered results.
    rayon::in_place_scope(|scope| {
        run_ordered_parallel_window_scoped(
            scope,
            count,
            window,
            &mut on_schedule,
            &parse,
            &mut on_buffered,
            &mut consume,
        )
    })
}

fn run_ordered_parallel_window_scoped<'scope, T>(
    scope: &rayon::Scope<'scope>,
    count: usize,
    window: usize,
    on_schedule: &mut impl FnMut(usize),
    parse: &'scope (impl Fn(usize) -> Result<T> + Sync),
    on_buffered: &mut impl FnMut(usize),
    consume: &mut impl FnMut(usize, T) -> Result<()>,
) -> Result<()>
where
    T: Send + 'scope,
{
    let (tx, rx) = mpsc::channel::<(usize, Result<T>)>();
    let mut next_to_schedule = 0usize;
    let mut next_expected = 0usize;
    let mut awaiting_receive = 0usize;
    let mut buffer = ReorderBuffer::new();
    let mut scheduling_stopped = false;
    let mut terminal_error: Option<anyhow::Error> = None;

    let mut schedule = |index: usize| {
        on_schedule(index);
        let tx = tx.clone();
        scope.spawn(move |_| {
            // The receiver lives until every scheduled task has naturally
            // completed, including the error path, so this send cannot block
            // and should only fail if the scheduler itself panics. Convert an
            // extractor panic into an ordered error payload; otherwise the
            // scheduler would wait forever for this task's missing result.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parse(index)))
                .unwrap_or_else(|_| {
                    Err(anyhow!(
                        "parallel parse worker panicked at file index {index}"
                    ))
                });
            let _ = tx.send((index, result));
        });
    };

    while next_to_schedule < count && awaiting_receive < window {
        schedule(next_to_schedule);
        next_to_schedule += 1;
        awaiting_receive += 1;
    }

    while awaiting_receive > 0 {
        let (index, result) = rx
            .recv()
            .map_err(|_| anyhow!("parallel parse result channel disconnected"))?;
        awaiting_receive -= 1;
        if result.is_err() {
            // Stop growing the work set as soon as ANY worker reports an error.
            // The error itself is still propagated only when its sorted index
            // reaches `next_expected`.
            scheduling_stopped = true;
        }
        buffer.insert(index, result);
        on_buffered(buffer.pending.len());
        debug_assert!(awaiting_receive + buffer.pending.len() <= window);

        while terminal_error.is_none() {
            let Some(result) = buffer.take(next_expected) else {
                break;
            };
            on_buffered(buffer.pending.len());
            match result {
                Ok(payload) => {
                    if let Err(error) = consume(next_expected, payload) {
                        scheduling_stopped = true;
                        terminal_error = Some(error);
                        break;
                    }
                    next_expected += 1;
                    if !scheduling_stopped && next_to_schedule < count {
                        schedule(next_to_schedule);
                        next_to_schedule += 1;
                        awaiting_receive += 1;
                    }
                }
                Err(error) => {
                    scheduling_stopped = true;
                    terminal_error = Some(error);
                }
            }
            debug_assert!(awaiting_receive + buffer.pending.len() <= window);
        }

        if terminal_error.is_some() {
            // Do not cancel or skip already-started parses. Drain one result
            // from each remaining worker so the scoped tasks can finish
            // naturally, then return the deterministic ordered error.
            while awaiting_receive > 0 {
                let (_, result) = rx
                    .recv()
                    .map_err(|_| anyhow!("parallel parse result channel disconnected"))?;
                drop(result);
                awaiting_receive -= 1;
            }
            break;
        }
    }

    if let Some(error) = terminal_error {
        return Err(error);
    }
    if next_expected != count {
        bail!("parallel parse stopped at file {next_expected} of {count} without an ordered error");
    }
    Ok(())
}

/// On-disk spill for extracted edges and unresolved refs during a full index.
///
/// They cannot be persisted during the node pass (all nodes must precede any edge)
/// and would dominate memory, so they are written as newline-delimited JSON in
/// extraction order and streamed back in capped batches, preserving the exact
/// insert order the all-at-once path produced.
struct SpillWriter {
    edges_path: PathBuf,
    refs_path: PathBuf,
    edges: io::BufWriter<fs::File>,
    refs: io::BufWriter<fs::File>,
}

impl SpillWriter {
    fn new(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let edges_path = dir.join(".index-edges.spill");
        let refs_path = dir.join(".index-refs.spill");
        // A fresh file replaces whatever holds each name, so a link or FIFO
        // planted in the index directory is never written through.
        let edges = io::BufWriter::new(
            codegraph_core::managed_file::create_fresh(&edges_path)
                .with_context(|| format!("creating spill file {}", edges_path.display()))?,
        );
        let refs = io::BufWriter::new(
            codegraph_core::managed_file::create_fresh(&refs_path)
                .with_context(|| format!("creating spill file {}", refs_path.display()))?,
        );
        Ok(Self {
            edges_path,
            refs_path,
            edges,
            refs,
        })
    }

    fn write_edges(&mut self, edges: &[codegraph_core::types::Edge]) -> Result<()> {
        for edge in edges {
            serde_json::to_writer(&mut self.edges, edge)?;
            self.edges.write_all(b"\n")?;
        }
        Ok(())
    }

    fn write_refs(&mut self, refs: &[codegraph_core::types::UnresolvedRef]) -> Result<()> {
        for reference in refs {
            serde_json::to_writer(&mut self.refs, reference)?;
            self.refs.write_all(b"\n")?;
        }
        Ok(())
    }

    /// The same two handles, flushed and rewound: the spill is read back from
    /// the files it wrote, never by reopening a path that may name something
    /// else by now.
    fn into_reader(self) -> Result<SpillReader> {
        let edges = rewind_spill(self.edges)?;
        let refs = rewind_spill(self.refs)?;
        Ok(SpillReader {
            edges_path: self.edges_path,
            refs_path: self.refs_path,
            edges,
            refs,
        })
    }
}

fn rewind_spill(writer: io::BufWriter<fs::File>) -> Result<fs::File> {
    let mut file = writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.seek(io::SeekFrom::Start(0))?;
    Ok(file)
}

struct SpillReader {
    edges_path: PathBuf,
    refs_path: PathBuf,
    edges: fs::File,
    refs: fs::File,
}

impl SpillReader {
    fn replay_edges<F>(&mut self, batch_rows: usize, mut flush: F) -> Result<()>
    where
        F: FnMut(&[codegraph_core::types::Edge]) -> Result<()>,
    {
        let reader = BufReader::new(&mut self.edges);
        let mut batch: Vec<codegraph_core::types::Edge> = Vec::with_capacity(batch_rows);
        for line in reader.lines() {
            batch.push(serde_json::from_str(&line?)?);
            if batch.len() >= batch_rows {
                flush(&batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            flush(&batch)?;
        }
        Ok(())
    }

    fn replay_refs<F>(&mut self, batch_rows: usize, mut flush: F) -> Result<()>
    where
        F: FnMut(&[codegraph_core::types::UnresolvedRef]) -> Result<()>,
    {
        let reader = BufReader::new(&mut self.refs);
        let mut batch: Vec<codegraph_core::types::UnresolvedRef> = Vec::with_capacity(batch_rows);
        for line in reader.lines() {
            batch.push(serde_json::from_str(&line?)?);
            if batch.len() >= batch_rows {
                flush(&batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            flush(&batch)?;
        }
        Ok(())
    }

    fn cleanup(self) {
        drop((self.edges, self.refs));
        let _ = fs::remove_file(&self.edges_path);
        let _ = fs::remove_file(&self.refs_path);
    }
}

fn print_index_result(result: &IndexSummary) {
    if result.files_indexed > 0 {
        println!("Indexed {} files", format_number(result.files_indexed));
        println!(
            "{} nodes, {} edges in {}",
            format_number(result.nodes_created),
            format_number(result.edges_created),
            format_duration(result.duration_ms)
        );
    } else if result.files_errored > 0 {
        println!(
            "Indexing failed - all {} files had errors",
            result.files_errored
        );
    } else if result.files_skipped > 0 {
        // Source files were found and each was skipped, as one that cannot
        // be read or is over the size limit is: the next line counts them,
        // so this one must not say that none was found.
        println!("No files could be indexed");
    } else if result.files_skipped_unsupported > 0 {
        let extensions = result
            .top_unsupported_extensions
            .iter()
            .map(|(extension, count)| {
                format!(
                    "{} ({})",
                    escape_name(extension),
                    format_number(*count as i64)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "No supported source files found - {} file(s) present, none in a language CodeGraph indexes{}",
            format_number(result.files_skipped_unsupported),
            if extensions.is_empty() {
                String::new()
            } else {
                format!(": {extensions}")
            }
        );
        println!(
            "CodeGraph is inactive for this workspace - searches will return nothing. Use your own file tools here."
        );
    } else {
        println!("No files found to index");
    }
    if result.files_skipped > 0 {
        println!("Skipped {} files", format_number(result.files_skipped));
    }
    // Each warning opens with the stored path of the file it is about.
    for warning in &result.warnings {
        eprintln!("warning: {}", escape_name(warning));
    }
    if let Some(warning) = unreadable_warning(&result.unreadable) {
        eprintln!("warning: {warning}");
    }
}

/// How many files [`unreadable_warning`] names before it counts the rest.
const UNREADABLE_WARNING_NAMES: usize = 5;

/// The warning an index or a sync ends with when it could not read the files
/// at `paths`, stored paths in sorted order: how many there are, and the first
/// five, each escaped as text output escapes a stored name. `None` when it
/// read every file.
fn unreadable_warning(paths: &[String]) -> Option<String> {
    let total = paths.len();
    if total == 0 {
        return None;
    }
    let mut named = paths
        .iter()
        .take(UNREADABLE_WARNING_NAMES)
        .map(|path| escape_name(path))
        .collect::<Vec<_>>()
        .join(", ");
    if total > UNREADABLE_WARNING_NAMES {
        named.push_str(&format!(
            " (+{} more)",
            format_number((total - UNREADABLE_WARNING_NAMES) as i64)
        ));
    }
    Some(if total == 1 {
        format!("1 file could not be read, so its symbols are missing: {named}")
    } else {
        format!(
            "{} files could not be read, so their symbols are missing: {named}",
            format_number(total as i64)
        )
    })
}

#[derive(Debug)]
struct RelatedDefinitionReport {
    roots: Vec<Node>,
    nodes: Vec<Node>,
    /// Every edge between the roots and `nodes`, once per site (#2909).
    edges: Vec<Edge>,
    /// The ids among `nodes` that are the definition itself: it calls itself.
    recursive: HashSet<String>,
}

#[derive(Debug)]
struct RelatedReport {
    definitions: Vec<RelatedDefinitionReport>,
    union: Vec<Node>,
    total: usize,
    limit: usize,
    filtered_out: bool,
    note: Option<String>,
}

struct ImpactDefinitionReport {
    roots: Vec<Node>,
    affected: Vec<NodeSummary>,
    affected_ids: Vec<Option<String>>,
    edges: Vec<Edge>,
    resource_referrers: Vec<String>,
    /// A root's walk stopped at the safety budget (#3125).
    truncated: bool,
}

fn impact_definition_report(
    store: &Store,
    traverser: &GraphTraverser<'_>,
    roots: Vec<Node>,
    depth: usize,
) -> Result<ImpactDefinitionReport> {
    let mut nodes = Vec::new();
    let mut node_seen = HashSet::new();
    let mut edges = Vec::new();
    let mut edge_seen = HashSet::new();
    let mut godot_files = Vec::new();
    let mut truncated = false;
    for root in &roots {
        let impact = traverser.get_impact_radius(&root.id, depth)?;
        truncated |= impact.truncated;
        for id in impact.node_order {
            if node_seen.insert(id.clone())
                && let Some(node) = impact.nodes.get(&id)
            {
                nodes.push(node.clone());
            }
        }
        for edge in impact.edges {
            let key = format!("{}\0{}\0{}", edge.source, edge.target, edge.kind.as_str());
            if edge_seen.insert(key) {
                edges.push(edge);
            }
        }
        if is_godot_resource_target_node(root) && !godot_files.contains(&root.file_path) {
            godot_files.push(root.file_path.clone());
        }
    }
    let mut godot_referrers = Vec::new();
    for file in &godot_files {
        godot_referrers.extend(godot_reverse_referrers(store, file)?);
    }
    godot_referrers.sort();
    godot_referrers.dedup();
    let traversal_file_paths = nodes
        .iter()
        .map(|node| node.file_path.as_str())
        .collect::<HashSet<_>>();
    godot_referrers.retain(|file| !traversal_file_paths.contains(file.as_str()));
    let resource_referrers = godot_referrers.clone();
    let mut affected = nodes.iter().map(NodeSummary::from).collect::<Vec<_>>();
    let mut affected_ids = nodes
        .iter()
        .map(|node| Some(node.id.clone()))
        .collect::<Vec<_>>();
    affected.extend(godot_referrers.into_iter().map(|file_path| NodeSummary {
        name: file_path.clone(),
        kind: NodeKind::File,
        file_path,
        start_line: 0,
    }));
    affected_ids.resize(affected.len(), None);
    Ok(ImpactDefinitionReport {
        roots,
        affected,
        affected_ids,
        edges,
        resource_referrers,
        truncated,
    })
}

fn related_report_for_symbol(
    store: &Store,
    project: &Path,
    symbol: &str,
    limit: usize,
    related: Related,
    file: Option<&str>,
) -> Result<RelatedReport> {
    let targets = symbol_targets::lookup_symbol_targets(store, project, symbol)?.nodes;
    if targets.is_empty() {
        bail!(lookup_symbol_not_found_message(symbol));
    }
    let grouped = group_definitions(&targets, file);
    let note = grouped.filtered_out.then(|| {
        format!(
            "no definition of \"{symbol}\" matches file \"{}\" - showing all definitions instead",
            file.unwrap_or_default()
        )
    });
    let traverser = GraphTraverser::new(store);
    let mut definitions = Vec::new();
    let mut union = Vec::new();
    let mut union_seen = HashSet::new();
    // Every site of each neighbour (#2909): a caller that calls the symbol
    // on two lines has both, and a symbol that calls itself is a row of its
    // own.
    let direction = match related {
        Related::Callers => CallSiteDirection::Callers,
        Related::Callees => CallSiteDirection::Callees,
    };
    for roots in grouped.groups {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let mut recursive = HashSet::new();
        let mut node_seen = HashSet::new();
        let mut root_seen = HashSet::new();
        for root in &roots {
            // A root's rows already hold each of its sites once, and every
            // site has the root at one end, so two roots never share one.
            if !root_seen.insert(root.id.as_str()) {
                continue;
            }
            for row in traverser.get_call_sites(&root.id, direction)? {
                if row.recursive {
                    recursive.insert(row.node.id.clone());
                }
                edges.extend(row.edges);
                if node_seen.insert(row.node.id.clone()) {
                    // Only the first `limit` of the union are kept; the rest
                    // are counted.
                    if union_seen.insert(row.node.id.clone()) && union.len() < limit {
                        union.push(row.node.clone());
                    }
                    nodes.push(row.node);
                }
            }
        }
        definitions.push(RelatedDefinitionReport {
            roots,
            nodes,
            edges,
            recursive,
        });
    }
    let total = union_seen.len();
    Ok(RelatedReport {
        definitions,
        union,
        total,
        limit,
        filtered_out: grouped.filtered_out,
        note,
    })
}

fn definition_json(roots: &[Node]) -> serde_json::Value {
    let head = &roots[0];
    json!({
        "definition": {
            "id": head.id,
            "name": head.name,
            "qualifiedName": head.qualified_name,
            "kind": head.kind,
            "language": head.language,
            "filePath": head.file_path,
            "startLine": head.start_line,
        },
        "roots": roots.iter().map(|node| node.id.as_str()).collect::<Vec<_>>(),
    })
}

fn related_definitions_json(
    report: &RelatedReport,
    related: Related,
    changed: &ChangedOnDisk,
) -> Vec<serde_json::Value> {
    report
        .definitions
        .iter()
        .map(|definition| {
            let shown = definition
                .nodes
                .iter()
                .take(report.limit)
                .collect::<Vec<_>>();
            let shown_ids = shown
                .iter()
                .map(|node| node.id.as_str())
                .collect::<HashSet<_>>();
            let edges = definition
                .edges
                .iter()
                .filter(|edge| match related {
                    Related::Callers => shown_ids.contains(edge.source.as_str()),
                    Related::Callees => shown_ids.contains(edge.target.as_str()),
                })
                .collect::<Vec<_>>();
            let own = own_edges(&shown, edges.iter().copied(), related);
            let mut value = definition_json(&definition.roots);
            changed.mark(&mut value["definition"]);
            let object = value.as_object_mut().expect("definition JSON is object");
            let key = match related {
                Related::Callers => "callers",
                Related::Callees => "callees",
            };
            object.insert(
                key.to_string(),
                serde_json::Value::Array(
                    shown
                        .into_iter()
                        .map(|node| {
                            let mut value = serde_json::to_value(NodeSummary::from(node))
                                .expect("node summary serializes");
                            let object = value.as_object_mut().expect("node summary is object");
                            object.insert("id".to_string(), json!(node.id));
                            let own = &own[node.id.as_str()];
                            object.insert("relationships".to_string(), json!(relationships(own)));
                            object.insert(
                                "lines".to_string(),
                                json!(call_site_lines(own.iter().copied())),
                            );
                            object.insert(
                                "recursive".to_string(),
                                json!(definition.recursive.contains(&node.id)),
                            );
                            changed.marked(value)
                        })
                        .collect(),
                ),
            );
            object.insert(
                "edges".to_string(),
                serde_json::to_value(edges).expect("edges serialize"),
            );
            object.insert("total".to_string(), json!(definition.nodes.len()));
            object.insert("limit".to_string(), json!(report.limit));
            object.insert(
                "truncated".to_string(),
                json!(definition.nodes.len() > report.limit),
            );
            value
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
enum Related {
    Callers,
    Callees,
}

/// The distinct edge kinds of a node's own edges (from [`own_edges`]) that
/// link it to the queried symbol, in edge order — `["calls",
/// "instantiates"]` for a caller that both calls and constructs it (upstream
/// #1839).
fn relationships(own: &[&Edge]) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    for edge in own {
        if !kinds.contains(&edge.kind.as_str()) {
            kinds.push(edge.kind.as_str());
        }
    }
    kinds
}

/// The own edges of each of `nodes` among `edges`, in edge order: for a
/// caller the edges it is the source of, for a callee those it is the target
/// of. Its call-site lines are [`call_site_lines`] of them (#2909). One pass
/// over `edges`, which for a symbol with thousands of callers holds every
/// caller's edges while only the shown ones are asked about.
fn own_edges<'a>(
    nodes: &[&'a Node],
    edges: impl IntoIterator<Item = &'a Edge>,
    related: Related,
) -> HashMap<&'a str, Vec<&'a Edge>> {
    let mut own: HashMap<&str, Vec<&Edge>> = nodes
        .iter()
        .map(|node| (node.id.as_str(), Vec::new()))
        .collect();
    for edge in edges {
        let end = match related {
            Related::Callers => &edge.source,
            Related::Callees => &edge.target,
        };
        if let Some(list) = own.get_mut(end.as_str()) {
            list.push(edge);
        }
    }
    own
}

/// The legacy union list with each node's relationships, lines and recursion
/// across every definition.
fn related_union_json(
    report: &RelatedReport,
    related: Related,
    changed: &ChangedOnDisk,
) -> Vec<serde_json::Value> {
    let union = report.union.iter().collect::<Vec<_>>();
    let own = own_edges(
        &union,
        report
            .definitions
            .iter()
            .flat_map(|definition| &definition.edges),
        related,
    );
    union
        .into_iter()
        .map(|node| {
            let mut value =
                serde_json::to_value(NodeSummary::from(node)).expect("node summary serializes");
            let object = value.as_object_mut().expect("node summary is object");
            let own = &own[node.id.as_str()];
            object.insert("relationships".to_string(), json!(relationships(own)));
            object.insert(
                "lines".to_string(),
                json!(call_site_lines(own.iter().copied())),
            );
            object.insert(
                "recursive".to_string(),
                json!(
                    report
                        .definitions
                        .iter()
                        .any(|definition| definition.recursive.contains(&node.id))
                ),
            );
            changed.marked(value)
        })
        .collect()
}

/// The stored paths whose lines a `callers` or `callees` answer prints: every
/// definition's roots, the rows each definition shows, and the union's rows.
fn related_report_files(report: &RelatedReport) -> impl Iterator<Item = &str> {
    let roots = report
        .definitions
        .iter()
        .flat_map(|definition| &definition.roots);
    let shown = report
        .definitions
        .iter()
        .flat_map(|definition| definition.nodes.iter().take(report.limit));
    roots
        .chain(shown)
        .chain(&report.union)
        .map(|node| node.file_path.as_str())
}

/// The stored paths whose lines an `impact` answer prints: every definition's
/// roots and affected rows, and the union's rows.
fn impact_report_files<'a>(
    definitions: &'a [ImpactDefinitionReport],
    affected: &'a [NodeSummary],
) -> impl Iterator<Item = &'a str> {
    let roots = definitions
        .iter()
        .flat_map(|definition| definition.roots.iter().map(|node| node.file_path.as_str()));
    let rows = definitions.iter().flat_map(|definition| {
        definition
            .affected
            .iter()
            .map(|node| node.file_path.as_str())
    });
    roots
        .chain(rows)
        .chain(affected.iter().map(|node| node.file_path.as_str()))
}

/// Collected Godot honesty signals for the matched symbols of one query: the
/// runtime-reachability reasons (so "no static callers" is never reported as
/// dead) and the symbols' own `godot:dynamic:` computed call-sites. Empty for
/// non-Godot projects, which keeps the caller/impact output byte-unchanged.
#[derive(Debug, Default)]
struct GodotHonestySummary {
    reached_via_scene: bool,
    reached_via_autoload: bool,
    dynamic_unresolved: Vec<String>,
}

impl GodotHonestySummary {
    fn has_signal(&self) -> bool {
        self.reached_via_scene || self.reached_via_autoload || !self.dynamic_unresolved.is_empty()
    }

    fn is_dynamically_reachable(&self) -> bool {
        self.reached_via_scene || self.reached_via_autoload
    }

    fn reachability_sources(&self) -> String {
        let mut parts = Vec::new();
        if self.reached_via_scene {
            parts.push("signal/get_node/group");
        }
        if self.reached_via_autoload {
            parts.push("autoload");
        }
        parts.join("/")
    }

    fn as_json(&self) -> serde_json::Value {
        if !self.has_signal() {
            return serde_json::Value::Null;
        }
        json!({
            "dynamicallyReachable": self.is_dynamically_reachable(),
            "reachedViaScene": self.reached_via_scene,
            "reachedViaAutoload": self.reached_via_autoload,
            "dynamicUnresolved": self.dynamic_unresolved,
        })
    }

    fn print_cli(&self, callers_were_empty: bool) {
        if self.is_dynamically_reachable() && callers_were_empty {
            println!(
                "no static callers - may be reached dynamically (Godot {})",
                self.reachability_sources()
            );
        }
        if !self.dynamic_unresolved.is_empty() {
            println!("\ndynamic / unresolved references (cannot be statically confirmed):");
            for name in &self.dynamic_unresolved {
                println!("  {name}");
            }
        }
    }
}

/// Aggregate the Godot dynamic-reachability signal across the exact/top matches
/// for `symbol`. Returns an all-empty summary for any project without Godot
/// links to those matches — the gate that keeps non-Godot output unchanged.
fn godot_honesty_for_symbol(
    store: &Store,
    project: &Path,
    symbol: &str,
) -> Result<GodotHonestySummary> {
    let targets = symbol_targets::lookup_symbol_targets(store, project, symbol)?.nodes;
    let mut summary = GodotHonestySummary::default();
    if targets.is_empty() {
        bail!(lookup_symbol_not_found_message(symbol));
    }
    let traverser = GraphTraverser::new(store);
    let mut seen = HashSet::new();
    for reach in traverser.godot_dynamic_reachability_of(&targets)? {
        for r in &reach.reached_by {
            match r {
                GodotReach::SceneOrResourceLink => summary.reached_via_scene = true,
                GodotReach::Autoload => summary.reached_via_autoload = true,
            }
        }
        for name in reach.dynamic_unresolved {
            if seen.insert(name.clone()) {
                summary.dynamic_unresolved.push(name);
            }
        }
    }
    summary.dynamic_unresolved.sort();
    Ok(summary)
}

fn symbol_matches(store: &Store, project: &Path, symbol: &str) -> Result<Vec<Node>> {
    let results = search_nodes(
        store,
        symbol,
        &SearchOptions {
            limit: Some(50),
            ..Default::default()
        },
        &project_name_tokens(project),
    )?;
    let nodes: Vec<Node> = results.into_iter().map(|r| r.node).collect();
    // GDScript `ClassName.member` qualified-name fallback: when the normal
    // search found no node whose exact `name` equals the queried `symbol`,
    // resolve the dotted form through the class's file.
    if nodes.iter().all(|n| n.name != symbol)
        && let Some(resolved) = gdscript_class_member_targets(store, symbol)?
    {
        return Ok(resolved);
    }
    Ok(nodes)
}

/// The `Function` nodes a GDScript `<Recv>.<member>` names, each written as
/// `symbol`, or `None` when `<Recv>` is no GDScript `class_name` with such a
/// member ([`resolve_gdscript_class_member`]). GDScript `class_name X` globals
/// are NOT pushed on the extractor's node stack, so a class method stores
/// `name == qualified_name == <member>` and no dotted node exists — this
/// mirrors the committed T2 resolver (`godot::resolve_class_member`), so
/// callers/impact/query all resolve the dotted form to the exact target.
fn gdscript_class_member_targets(store: &Store, symbol: &str) -> Result<Option<Vec<Node>>> {
    let Some(mut resolved) = resolve_gdscript_class_member(store, symbol)? else {
        return Ok(None);
    };
    for node in &mut resolved {
        node.qualified_name = symbol.to_string();
    }
    Ok(Some(resolved))
}

/// Resolve a GDScript `<Recv>.<member>` symbol to the `Function` node(s) named
/// `<member>` in the file(s) that define the GDScript `class_name` global named
/// `<Recv>`. Returns `Ok(None)` when `symbol` is not a single-dotted form, when
/// `<Recv>` names no GDScript `Class` node, or when no matching member function
/// exists (the caller then falls back to the normal search results — no
/// regression). Deterministic: class files are sorted lexicographically and
/// deduped, mirroring the T2 resolver's byte-stable ordering.
fn resolve_gdscript_class_member(store: &Store, symbol: &str) -> Result<Option<Vec<Node>>> {
    let Some((receiver, member)) = symbol.split_once('.') else {
        return Ok(None);
    };
    // Only a single-level `<Recv>.<member>` receiver.member shape; a further
    // '.' means a chained/nested access this fallback does not handle.
    if receiver.is_empty() || member.is_empty() || member.contains('.') {
        return Ok(None);
    }

    // (a) GDScript `Class` nodes named `<Recv>`; collect their files.
    let mut class_files: Vec<String> = store
        .nodes_by_name(receiver)?
        .into_iter()
        .filter(|n| n.kind == NodeKind::Class && n.language == Language::Gdscript)
        .map(|n| n.file_path)
        .collect();
    if class_files.is_empty() {
        return Ok(None);
    }
    class_files.sort();
    class_files.dedup();

    // (b) For each class file (sorted), the `<member>` `Function` node(s) in it.
    let member_nodes = store.nodes_by_name(member)?;
    let mut out: Vec<Node> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for file in &class_files {
        for node in &member_nodes {
            if node.kind == NodeKind::Function
                && node.language == Language::Gdscript
                && &node.file_path == file
                && seen.insert(node.id.clone())
            {
                out.push(node.clone());
            }
        }
    }

    // (c) Return resolved Function nodes, or `None` to fall through.
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn exact_or_top_matches<'a>(matches: &'a [Node], symbol: &str) -> Vec<&'a Node> {
    matches
        .iter()
        .filter(|node| {
            node.name == symbol
                || node.qualified_name == symbol
                || (node.file_path == symbol && is_godot_resource_target_node(node))
                || node.name.ends_with(&format!(".{symbol}"))
                || node.name.ends_with(&format!("::{symbol}"))
        })
        .collect()
}

fn describe_symbol(symbol: &str, file: Option<&str>) -> String {
    match file {
        Some(file) => format!("{symbol}\" in \"{file}"),
        None => symbol.to_string(),
    }
}

fn lookup_symbol_not_found_message(symbol: &str) -> String {
    format!(
        "Symbol \"{symbol}\" not found. Run `codegraph search {symbol}` to search for fuzzy matches."
    )
}

fn open_store(project: &Path) -> Result<Store> {
    let paths = index_paths(project)?;
    open_for_read_command(project, |deadline| {
        Store::open_for_read(&paths, deadline, || false).map_err(Into::into)
    })
}

/// [`codegraph_mcp::CodeGraphEngine::open`] for a read command, with the wait
/// [`open_for_read_command`] gives it.
fn open_engine(project: &Path) -> Result<codegraph_mcp::CodeGraphEngine> {
    open_for_read_command(project, |deadline| {
        codegraph_mcp::CodeGraphEngine::open_within(
            project,
            deadline.saturating_duration_since(std::time::Instant::now()),
        )
    })
}

/// Open `project`'s index for a read command with `open`, which waits for the
/// index's shared lease until the deadline it is given. A process writing the
/// index, a rebuild or an incremental sync, holds that lease exclusively. Once
/// the read has waited as long as `status` does ([`STATUS_LEASE_TIMEOUT`]) it
/// says on stderr which process it waits for, as the state slots name it
/// ([`IndexWriter`]), and waits for the rest of [`READ_LEASE_TIMEOUT`]; past
/// that its error names the process too. Stdout is left to the command, so
/// `--json` output stays JSON alone.
fn open_for_read_command<T>(
    project: &Path,
    open: impl Fn(std::time::Instant) -> Result<T>,
) -> Result<T> {
    let started = std::time::Instant::now();
    match open(started + STATUS_LEASE_TIMEOUT) {
        Err(error) if is_lease_timeout(&error) => {}
        opened => return opened,
    }
    let paths = index_paths(project)?;
    if let Some(writer) = IndexWriter::observe(&paths) {
        eprintln!("{}", read_wait_note(writer, project));
    }
    open(started + READ_LEASE_TIMEOUT).map_err(|error| {
        if is_lease_timeout(&error) {
            read_wait_error(error, IndexWriter::observe(&paths), project)
        } else {
            error
        }
    })
}

/// The stderr line of a read command that waits for `writer`.
fn read_wait_note(writer: IndexWriter, project: &Path) -> String {
    format!(
        "Another process is {} the CodeGraph index in {}; waiting up to {} s for it to finish",
        writer.doing(),
        project.display(),
        READ_LEASE_TIMEOUT.as_secs()
    )
}

/// The lease timeout `error` of a read command that waited the whole
/// [`READ_LEASE_TIMEOUT`], naming the process it waited for when the state
/// slots name one.
fn read_wait_error(
    error: anyhow::Error,
    writer: Option<IndexWriter>,
    project: &Path,
) -> anyhow::Error {
    match writer {
        Some(writer) => error.context(format!(
            "another process is still {} the CodeGraph index in {} after {} s; try again once it \
             finishes",
            writer.doing(),
            project.display(),
            READ_LEASE_TIMEOUT.as_secs()
        )),
        None => error,
    }
}

/// Whether `error` is the timeout of a wait for the index lease.
fn is_lease_timeout(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<codegraph_store::StoreError>(),
        Some(codegraph_store::StoreError::Lease(
            codegraph_store::IndexLeaseError::TimedOut { .. }
        ))
    )
}

/// The kind of process that holds an index's lease exclusively, as the state
/// slots name it when they are read without the lease: a rebuild publishes
/// `building`, and an incremental sync leaves the state `current`, as does a
/// rebuild that has not published `building` yet. Any other state names no
/// writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexWriter {
    Rebuild,
    Sync,
}

impl IndexWriter {
    fn of(status: &ExtractionStatus) -> Option<Self> {
        match status {
            ExtractionStatus::Building { .. } => Some(Self::Rebuild),
            ExtractionStatus::Current => Some(Self::Sync),
            _ => None,
        }
    }

    /// The writer the state slots name now. Only a reader that could not get
    /// the lease asks, and it reads nothing else.
    fn observe(paths: &codegraph_core::IndexPaths) -> Option<Self> {
        Self::of(&Store::extraction_status(paths))
    }

    /// `writer` in `status --json`.
    fn json_name(self) -> &'static str {
        match self {
            Self::Rebuild => "rebuild",
            Self::Sync => "sync",
        }
    }

    /// What the writer is doing to the index, as `status` prints its state.
    fn doing(self) -> &'static str {
        match self {
            Self::Rebuild => "rebuilding",
            Self::Sync => "syncing",
        }
    }
}

/// The fields of `status --json` while another process holds the index's
/// lease exclusively. `rebuilding` says the index is busy, whichever process
/// holds it, as it always has; `writer` names the process when the state
/// slots say which ([`IndexWriter`]), and is `null` otherwise.
fn busy_status_fields(writer: Option<IndexWriter>) -> serde_json::Value {
    json!({
        // The exclusive owner may be between lifecycle publications.
        // DB presence alone cannot corroborate a readable Current index.
        "initialized": false,
        "lastIndexed": null,
        "rebuilding": true,
        "writer": writer.map(IndexWriter::json_name),
        "extractionStatus": null,
        "extractionStatusDetail": "rebuilding",
    })
}

/// Whether `project` has a current-namespace index DB. An unsafe/aliased
/// `CODEGRAPH_DIR` (a `resolve` failure) counts as NOT initialized here so
/// project discovery keeps walking; the mutating command paths independently
/// re-resolve fail-closed via [`db_path`]/[`codegraph_dir`] before touching disk.
/// Read-command diagnostics classify the resolved namespace separately rather
/// than interpreting every `false` result as a missing index.
fn is_initialized(project: &Path) -> bool {
    let Ok(paths) = index_paths(project) else {
        return false;
    };
    Store::extraction_status(&paths) == codegraph_store::ExtractionStatus::Current
        && paths.current_db().is_file()
}

/// Init's early-return condition is a fully corroborated readable Current
/// namespace, never raw DB existence; the read waits at most `lease_timeout`
/// for its lease. Current+tombstone is an expected retryable finalizer residue
/// for explicit init, and a database that is not the one the namespace
/// published is rebuilt like it, while every other Current inconsistency
/// remains a typed error.
fn init_observes_readable_current(
    project: &Path,
    lease_timeout: std::time::Duration,
) -> Result<bool> {
    let paths = index_paths(project)?;
    if Store::extraction_status(&paths) != codegraph_store::ExtractionStatus::Current {
        return Ok(false);
    }
    let deadline = std::time::Instant::now() + lease_timeout;
    match Store::open_for_read(&paths, deadline, || false) {
        Ok(store) => {
            drop(store);
            Ok(true)
        }
        Err(
            codegraph_store::StoreError::CurrentTombstoned { .. }
            | codegraph_store::StoreError::StateWithoutPermanentLock { .. }
            | codegraph_store::StoreError::StateRejected {
                status: codegraph_store::ExtractionStatus::Replaced { .. },
            },
        ) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Another process is rebuilding the index of `project` now: it holds the
/// lease and the index state is `building` ([`BuildingProbe::Running`]). An
/// explicit init and a read command exit 1 with it; an automatic init steps
/// aside.
#[derive(Debug)]
struct AnotherProcessRebuilding {
    project: PathBuf,
}

impl std::fmt::Display for AnotherProcessRebuilding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "another process is rebuilding the CodeGraph index in {}; wait for it to finish or \
             try again later",
            self.project.display()
        )
    }
}

impl std::error::Error for AnotherProcessRebuilding {}

/// What [`probe_building_index`] finds. It only observes: the caller decides
/// what to say and how the command exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildingProbe {
    /// The state is not `building`, or it stopped being `building` before the
    /// probe held the lease.
    NotBuilding,
    /// Another process holds the lease exclusively: a build is running there.
    Running,
    /// No process holds the lease and the state is still `building`: the build
    /// that published it ended without finishing.
    Unfinished,
}

/// Tell a running build from one that ended without finishing, at once rather
/// than after a writer's 30 s lease wait, with the bounded shared lease
/// `status` and `unlock` take ([`STATUS_LEASE_TIMEOUT`]). A state other than
/// `building` answers [`BuildingProbe::NotBuilding`] without opening the lock.
/// A lease error other than the timeout, such as `LockNotFound` for an index
/// without its permanent lock, is returned for the caller to judge.
fn probe_building_index(
    paths: &codegraph_core::IndexPaths,
) -> Result<BuildingProbe, codegraph_store::IndexLeaseError> {
    probe_building_index_with(paths, || {
        matches!(
            Store::extraction_status(paths),
            ExtractionStatus::Building { .. }
        )
    })
}

/// [`probe_building_index`] with the state read given: `building` says
/// whether the index state is `building` now.
fn probe_building_index_with(
    paths: &codegraph_core::IndexPaths,
    building: impl Fn() -> bool,
) -> Result<BuildingProbe, codegraph_store::IndexLeaseError> {
    if !building() {
        return Ok(BuildingProbe::NotBuilding);
    }
    let _lease = match IndexLease::acquire_shared_existing(
        paths,
        std::time::Instant::now() + STATUS_LEASE_TIMEOUT,
        || false,
    ) {
        Ok(lease) => lease,
        // A holder that is not building may have published another state by
        // now, as an `uninit` or a build that just finished does before it
        // lets the lease go: only a state still `building` is a running build.
        Err(codegraph_store::IndexLeaseError::TimedOut { .. }) => {
            return Ok(if building() {
                BuildingProbe::Running
            } else {
                BuildingProbe::NotBuilding
            });
        }
        Err(error) => return Err(error),
    };
    // Read again while the shared lease is held, so no writer publishes under
    // this read.
    Ok(if building() {
        BuildingProbe::Unfinished
    } else {
        BuildingProbe::NotBuilding
    })
}

#[cfg(test)]
mod building_probe_tests {
    use super::{BuildingProbe, probe_building_index, probe_building_index_with};
    use codegraph_core::IndexPaths;
    use codegraph_store::{IndexLease, IndexLeaseError, StatePhase, publish_index_state};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const LEASE_WAIT: Duration = Duration::from_secs(10);

    /// A new project folder and its default index paths.
    fn project(label: &str) -> (PathBuf, IndexPaths) {
        let root = std::env::temp_dir().join(format!(
            "codegraph-cli-building-probe-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = IndexPaths::resolve(&root, None).unwrap();
        (root, paths)
    }

    /// Create the index, publish `building` and keep the exclusive lease.
    fn start_building(paths: &IndexPaths) -> IndexLease {
        let lease = IndexLease::create_exclusive(paths, Instant::now() + LEASE_WAIT, || false)
            .expect("create the index");
        publish_index_state(paths, &lease, StatePhase::Building).expect("publish building");
        lease
    }

    #[test]
    fn a_running_build_is_told_from_one_that_did_not_finish() {
        let (root, paths) = project("states");
        assert_eq!(
            probe_building_index(&paths).unwrap(),
            BuildingProbe::NotBuilding
        );
        assert!(!paths.current_root().exists(), "the probe creates nothing");

        let lease = start_building(&paths);
        let started = Instant::now();
        assert_eq!(
            probe_building_index(&paths).unwrap(),
            BuildingProbe::Running
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the probe waits 100 ms"
        );
        drop(lease);
        assert_eq!(
            probe_building_index(&paths).unwrap(),
            BuildingProbe::Unfinished
        );

        // Another state answers without the lock: a writer still holds it here.
        let lease =
            IndexLease::acquire_exclusive_existing(&paths, Instant::now() + LEASE_WAIT, || false)
                .expect("take the lease again");
        publish_index_state(&paths, &lease, StatePhase::Current).expect("publish current");
        assert_eq!(
            probe_building_index(&paths).unwrap(),
            BuildingProbe::NotBuilding
        );
        drop(lease);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A lease still held after the state left `building` is no running
    /// build: the next `init` takes the usual way and waits for the lease.
    #[test]
    fn a_held_lease_is_no_running_build_once_the_state_left_building() {
        let (root, paths) = project("left-building");
        let lease = start_building(&paths);
        // `building` at the first read only, as when the holder publishes
        // `uninitialized` or `current` and keeps the lease a while longer.
        let reads = std::cell::Cell::new(0);
        let probe = probe_building_index_with(&paths, || {
            reads.set(reads.get() + 1);
            reads.get() == 1
        });
        assert_eq!(probe.unwrap(), BuildingProbe::NotBuilding);
        assert_eq!(reads.get(), 2, "the state is read again after the wait");
        drop(lease);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_building_index_without_its_lock_is_left_to_the_caller() {
        let (root, paths) = project("lockless");
        drop(start_building(&paths));
        std::fs::remove_file(paths.permanent_lock()).unwrap();
        assert!(matches!(
            probe_building_index(&paths),
            Err(IndexLeaseError::LockNotFound { .. })
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod read_wait_tests {
    //! What a read command says while another process holds the index lease.
    use super::{IndexWriter, is_lease_timeout, read_wait_error, read_wait_note};
    use codegraph_store::{IndexLeaseError, StoreError};
    use std::path::{Path, PathBuf};

    fn lease_timeout() -> anyhow::Error {
        StoreError::Lease(IndexLeaseError::TimedOut {
            path: PathBuf::from("/work/app/.codegraph/index.lock"),
        })
        .into()
    }

    #[test]
    fn the_note_names_the_writer_the_project_and_the_wait() {
        let project = Path::new("/work/app");
        assert_eq!(
            read_wait_note(IndexWriter::Sync, project),
            "Another process is syncing the CodeGraph index in /work/app; waiting up to 30 s for \
             it to finish"
        );
        assert_eq!(
            read_wait_note(IndexWriter::Rebuild, project),
            "Another process is rebuilding the CodeGraph index in /work/app; waiting up to 30 s \
             for it to finish"
        );
    }

    #[test]
    fn the_final_timeout_names_the_writer_and_keeps_the_lease_error() {
        let project = Path::new("/work/app");
        for (writer, doing) in [
            (IndexWriter::Sync, "syncing"),
            (IndexWriter::Rebuild, "rebuilding"),
        ] {
            let error = read_wait_error(lease_timeout(), Some(writer), project);
            assert_eq!(
                format!("{error:#}"),
                format!(
                    "another process is still {doing} the CodeGraph index in /work/app after 30 s; \
                     try again once it finishes: timed out acquiring permanent index lock \
                     /work/app/.codegraph/index.lock"
                )
            );
            assert!(is_lease_timeout(&error), "{error:#}");
        }
        // A state that names no writer keeps the lease error as it was.
        let error = read_wait_error(lease_timeout(), None, project);
        assert_eq!(
            format!("{error:#}"),
            "timed out acquiring permanent index lock /work/app/.codegraph/index.lock"
        );
    }

    #[test]
    fn only_a_lease_timeout_is_waited_out() {
        assert!(is_lease_timeout(&lease_timeout()));
        assert!(is_lease_timeout(&lease_timeout().context("opening")));
        let cancelled: anyhow::Error = StoreError::Lease(IndexLeaseError::Cancelled {
            path: PathBuf::from("/work/app/.codegraph/index.lock"),
        })
        .into();
        assert!(!is_lease_timeout(&cancelled));
        assert!(!is_lease_timeout(&anyhow::anyhow!(
            "timed out acquiring permanent index lock /work/app/.codegraph/index.lock"
        )));
    }
}

/// Discovery predicate for the destructive `index` command. A durable state
/// slot keeps an interrupted Building namespace discoverable even if the DB was
/// already deleted. A raw DB remains discoverable only so the under-lease Store
/// gate can reject Missing+DB as corruption; it is never interpreted as Current.
fn has_rebuild_namespace(project: &Path) -> bool {
    let Ok(paths) = index_paths(project) else {
        return false;
    };
    Store::extraction_status(&paths) != codegraph_store::ExtractionStatus::Missing
        || paths.current_db().exists()
}

/// Authenticated lifecycle state is a discovery marker for default and relative
/// roots even when the namespace is not readable. A permanent lock or raw DB by
/// itself is deliberately not a marker: neither authenticates an owner-bound
/// project state.
fn has_lifecycle_namespace(project: &Path) -> bool {
    let Ok(paths) = index_paths(project) else {
        return false;
    };
    Store::extraction_status(&paths) != codegraph_store::ExtractionStatus::Missing
}

/// Whether the uninit tombstone may be present, in any form. Only an explicit
/// `init` rebuilds under it, so recovery guidance names `init` instead of
/// `index --force` while it is there, and when its presence cannot be told:
/// `init` recovers either way.
fn uninit_tombstone_present(paths: &codegraph_core::IndexPaths) -> bool {
    !matches!(
        fs::symlink_metadata(paths.tombstone()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Resolve a readable project and report lifecycle-specific recovery without
/// authorizing mutation. Only an all-present-slot OwnerMismatch or a Missing
/// existing root with no permanent lock names explicit init; mixed or other
/// corruption continues to require manual recovery. A `building` index that
/// another process is rebuilding now is refused at once with
/// [`AnotherProcessRebuilding`], never called interrupted.
fn resolve_required_project(path: Option<PathBuf>) -> Result<PathBuf> {
    let start = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    index_paths(&start)?;
    let project = resolve_project_path_optional(&start);
    let paths = index_paths(&project)?;
    let mut status = Store::extraction_status(&paths);
    // A `building` index is either being rebuilt by another process now, which
    // a read would only wait 30 s for and then fail, or what a build that did
    // not finish left behind. Only the second is an interrupted build.
    if matches!(status, ExtractionStatus::Building { .. }) {
        match probe_building_index(&paths) {
            Ok(BuildingProbe::Running) => return Err(AnotherProcessRebuilding { project }.into()),
            // The build ended, or the state moved on, between the two reads.
            Ok(BuildingProbe::NotBuilding) => status = Store::extraction_status(&paths),
            // A lease error other than the timeout, such as an index without
            // its permanent lock, keeps the interrupted-build recovery.
            Ok(BuildingProbe::Unfinished) | Err(_) => {}
        }
    }
    match status {
        ExtractionStatus::Current if paths.current_db().is_file() => Ok(project),
        ExtractionStatus::Current => bail!(
            "CodeGraph index state is current in {}, but {} is missing; {}",
            project.display(),
            paths.current_db().display(),
            codegraph_store::damaged_namespace_recovery(paths.current_root(), &project)
        ),
        ExtractionStatus::Building { built: _ } if uninit_tombstone_present(&paths) => bail!(
            "CodeGraph index build was interrupted in {}; reads remain blocked to avoid false empty results. Run `codegraph init {}` to rebuild it: the index still carries an uninit tombstone, which only `init` removes.",
            project.display(),
            project.display()
        ),
        ExtractionStatus::Building { built: _ } => bail!(
            "CodeGraph index build was interrupted in {}; reads remain blocked to avoid false empty results. Run `codegraph index --force {}` to rebuild it (or `codegraph init {}`).",
            project.display(),
            project.display(),
            project.display()
        ),
        ExtractionStatus::Uninitialized => bail!(
            "CodeGraph index removal was interrupted in {}; run `codegraph init {}` to rebuild it",
            project.display(),
            project.display()
        ),
        ExtractionStatus::Missing => {
            if first_existing_database_artifact(&paths)?.is_some() {
                bail!("{}", missing_state_with_database_detail(&project));
            }
            if is_lockless_missing_root(&paths)? {
                bail!("{}", lockless_missing_detail(&project, &paths));
            }
            bail!(
                "CodeGraph not initialized in {}; run `codegraph init {}` to create or replace the index",
                project.display(),
                project.display()
            )
        }
        ExtractionStatus::Outdated { built } if uninit_tombstone_present(&paths) => bail!(
            "CodeGraph index in {} is outdated (built with extraction version {built}) and still carries an uninit tombstone; run `codegraph init {}` to rebuild it",
            project.display(),
            project.display()
        ),
        // `sync` is the supported upgrade (docs/cli.md, Extraction-version
        // upgrades): it rebuilds the index with this version.
        ExtractionStatus::Outdated { built } => bail!(
            "CodeGraph index in {} is outdated (built with extraction version {built}); run `codegraph sync {}` to rebuild it with this version",
            project.display(),
            project.display()
        ),
        ExtractionStatus::Future { built } => bail!(
            "CodeGraph index in {} was built by a newer CodeGraph version (extraction version {built}); upgrade CodeGraph before reading it",
            project.display()
        ),
        // Only an open that reads the database reports it, never the slots.
        ExtractionStatus::Replaced { reason } => bail!(
            "CodeGraph index in {} is replaced: {reason}; run `codegraph sync {}` to rebuild it",
            project.display(),
            project.display()
        ),
        ExtractionStatus::Corrupt { reason } => {
            if owner_mismatch_only_reason(&paths).is_some() {
                bail!("{}", owner_mismatch_recovery_error(&project, &reason));
            }
            bail!(
                "CodeGraph index state in {} is corrupt: {reason}; run `codegraph status {}` for details; manual recovery is required",
                project.display(),
                project.display()
            )
        }
    }
}

fn first_existing_database_artifact(paths: &codegraph_core::IndexPaths) -> Result<Option<PathBuf>> {
    let db = paths.current_db();
    let mut artifacts = vec![db.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut native = db.as_os_str().to_os_string();
        native.push(suffix);
        artifacts.push(PathBuf::from(native));
    }
    for path in artifacts {
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(Some(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
            }
        }
    }
    Ok(None)
}

fn missing_state_with_database_detail(project: &Path) -> String {
    format!(
        "index database has no state slots and may have been created by an older version or another tool; run `codegraph init {}` to replace it",
        project.display()
    )
}

/// Detect the recoverable filesystem shape after the caller has classified the
/// namespace Missing. Both path probes are non-following and inspection errors
/// propagate, so aliases and inaccessible entries cannot masquerade as recovery.
fn is_lockless_missing_root(paths: &codegraph_core::IndexPaths) -> Result<bool> {
    let root = paths.current_root();
    let root_metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", root.display()));
        }
    };
    if !root_metadata.file_type().is_dir() {
        return Ok(false);
    }

    let lock = paths.permanent_lock();
    match fs::symlink_metadata(&lock) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("failed to inspect {}", lock.display())),
    }
}

fn lockless_missing_detail(project: &Path, paths: &codegraph_core::IndexPaths) -> String {
    let lock = paths.permanent_lock();
    let root = lock
        .parent()
        .expect("the permanent lock always belongs to the current index root");
    format!(
        "CodeGraph index directory exists at {}, but its permanent lock is missing at {}; a failed background daemon start can leave this stale namespace. Run `codegraph init \"{}\"` to create the lock and rebuild the index.",
        root.display(),
        lock.display(),
        project.display()
    )
}

fn resolve_required_rebuild_project(
    path: Option<PathBuf>,
    allow_ancestor: bool,
) -> Result<PathBuf> {
    let start = given_path(path.unwrap_or_else(|| PathBuf::from(".")))?;
    index_paths(&start)?;
    if has_rebuild_namespace(&start) {
        return Ok(start);
    }
    let mut current = start.as_path();
    while let Some(parent) = current.parent() {
        if parent == current {
            break;
        }
        if has_rebuild_namespace(parent) {
            if !allow_ancestor {
                bail!(
                    "CodeGraph not initialized in {}; the nearest initialized project is {}. Pass that path to rebuild it, or run `codegraph init {}` to give the requested directory its own index",
                    start.display(),
                    parent.display(),
                    start.display()
                );
            }
            warn_ancestor_index_retarget(&start, parent);
            return Ok(parent.to_path_buf());
        }
        current = parent;
    }
    if !allow_ancestor {
        bail!(
            "CodeGraph not initialized in {}; run `codegraph init {}` to give the requested directory its own index",
            start.display(),
            start.display()
        );
    }
    bail!("CodeGraph not initialized in {}", start.display())
}

/// Announce that a MUTATING command is about to operate on an ANCESTOR's index
/// rather than the directory the user named (#1524).
///
/// A bare `index` inside an unindexed `parent/child` rebuilds the PARENT, as do
/// the other lifecycle commands that intentionally discover upward. An explicit
/// `index <path>` is stricter and refuses the retarget before reaching here.
/// The warning makes every still-supported ancestor operation visible; this is
/// especially important for `uninit --force`, which deletes an index the user
/// did not name directly.
///
/// STDERR only: these commands' stdout is machine-readable and pinned by
/// `stdout_purity.rs`. Callers that already resolved the project themselves —
/// [`cmd_unlock`] — call this directly.
fn warn_ancestor_index_retarget(requested: &Path, resolved: &Path) {
    if requested == resolved {
        return;
    }
    eprintln!(
        "Warning: {} has no CodeGraph index, so this command resolved to an ancestor index at {} \
         and will operate on THAT project, not on {}.",
        requested.display(),
        resolved.display(),
        requested.display()
    );
    eprintln!(
        "         Run `codegraph init {}` first if you meant to give it its own index.",
        requested.display()
    );
}

const UI_AFTER_HELP: &str = "Examples:
  $ codegraph ui                    Read the project you're standing in
  $ codegraph ui ~/code/my-app      Read a specific indexed project
  $ codegraph ui --port 8080        Use one specific port (fails if it's taken)
  $ codegraph ui --no-open          Just print the URL (headless boxes, SSH)
  $ codegraph ui --host 0.0.0.0 --allowed-host devbox.lan
                                    Serve other machines, behind a token
  $ codegraph web                   Same command under its alias

Pick a symbol and you see who calls it on the left, its source in the middle,
and what it calls on the right at the height of the line that calls it. Search
with / (or Cmd-K), click a file path for the file's outline and its imports.

Ask \"how does main reach open_store\" (or \"main -> open_store\") in the search
box for the flow between two symbols: one card per hop, opened at the line that
makes the next call, with dynamic-dispatch hops drawn dashed and named. The Map
tab draws the whole project by module, with dependencies pointing down.

Never opened this codebase before? The Entry points tab lists the routes with
the symbols that serve them, the files that run something when they load, the
tests, and what the most code depends on — and starts a flow from any of them.

The page keeps up with the project while it is open: save a file and it says so
within about half a second, and whatever is on screen re-reads the graph when
something re-indexes it. It watches for that; it never polls.

Save a walk you want to keep: name the trail and it is written under the index
directory (.codegraph/ui/trails/, already gitignored) as plain JSON, listed on
the empty screen, and reopened at the symbol you left. Hops are remembered by
name rather than by position, so a saved trail survives re-indexing and says
which hop moved when one does. Pass --read-only to refuse every write.

The viewer listens on 127.0.0.1 unless --host says otherwise, so by default
nothing on your network can reach it. It opens an index that already exists,
never indexes, and never changes a line of your code — the one thing it writes
is a trail you asked it to save. Requests from any other host are refused, and
nothing is sent anywhere: no code, no paths, no analytics.

To serve other machines, pass --host (0.0.0.0 or :: for every interface) and an
--allowed-host for each name clients use. The viewer then wants a token: the
URL it prints carries one, which the browser trades for a cookie, and scripts
send Authorization: Bearer <token>. It opens no browser at a token URL unless
you pass --open. The viewer speaks plain HTTP, which shows the token and your
code to the network: put it behind an HTTPS proxy, an SSH tunnel or a VPN.
--auth none drops the token and makes the viewer read-only. Quote a frame
source so the shell keeps its quotes: --frame-ancestors \"'self'\".

Without --port it takes 4747, or the next free port if that one is busy.

Set CODEGRAPH_BROWSER=<command> to choose which browser opens, or
CODEGRAPH_BROWSER=none to never open one.";

/// `codegraph ui`'s arguments as clap read them.
struct UiArgs {
    path: Option<PathBuf>,
    port: Option<String>,
    host: Option<String>,
    allowed_host: Vec<String>,
    frame_ancestors: Vec<String>,
    auth: Option<UiAuth>,
    open: bool,
    no_open: bool,
    read_only: bool,
}

/// Where `codegraph ui` listens and whom it answers, from its flags: each
/// value parsed, then the whole checked ([`codegraph_ui::NetworkPolicy::check`]).
/// Without `--auth`, [`codegraph_ui::default_auth`] decides.
fn ui_network(
    host: Option<&str>,
    allowed_host: &[String],
    frame_ancestors: &[String],
    auth: Option<UiAuth>,
) -> std::result::Result<codegraph_ui::NetworkPolicy, String> {
    use codegraph_ui::security;
    let host = match host {
        None => codegraph_ui::server::LOOPBACK_ADDRESS,
        Some(raw) => security::parse_host(raw)?,
    };
    let allowed_hosts = allowed_host
        .iter()
        .map(|raw| security::parse_allowed_host(raw))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut frame_ancestors = frame_ancestors
        .iter()
        .map(|raw| security::parse_frame_ancestor(raw))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if frame_ancestors.is_empty() {
        frame_ancestors.push(codegraph_ui::FrameSource::None);
    }
    let auth = match auth {
        Some(UiAuth::Token) => codegraph_ui::Auth::Token,
        Some(UiAuth::None) => codegraph_ui::Auth::ExplicitNone,
        None => codegraph_ui::default_auth(host, &allowed_hosts, &frame_ancestors),
    };
    let network = codegraph_ui::NetworkPolicy {
        host,
        allowed_hosts,
        frame_ancestors,
        auth,
    };
    network.check()?;
    Ok(network)
}

/// The banner's Access line: who can reach the viewer, whether it wants its
/// token, and what it writes. The default's words do not move. On loopback,
/// an `--allowed-host` or a frame source other than `'none'` is a reverse
/// proxy's or an embedding page's shape, which other machines may reach, so
/// the line does not say "this machine only" then.
fn ui_access(network: &codegraph_ui::NetworkPolicy, read_only: bool) -> String {
    use codegraph_ui::{Auth, FrameSource};
    let loopback = network.host.is_loopback();
    let proxied = !network.allowed_hosts.is_empty()
        || !matches!(network.frame_ancestors.as_slice(), [] | [FrameSource::None]);
    let local_only = loopback && !proxied;
    let writes = if read_only {
        "read-only"
    } else {
        "saved trails are the only thing written"
    };
    match network.auth {
        Auth::Loopback => format!(
            "this machine only — {}",
            if read_only {
                "read-only, nothing leaves your computer"
            } else {
                "nothing leaves your computer; saved trails are the only thing written"
            }
        ),
        Auth::Token if local_only => {
            format!("listens on this machine only; requests need its token — {writes}")
        }
        Auth::Token if loopback => format!(
            "listens on this machine; other machines may reach it through a proxy, and requests \
             need its token — {writes}"
        ),
        Auth::Token => {
            format!("other machines can reach this viewer; requests need its token — {writes}")
        }
        Auth::ExplicitNone if local_only => {
            "this machine only — read-only, nothing leaves your computer".to_string()
        }
        Auth::ExplicitNone if loopback => String::from(
            "listens on this machine; other machines may reach it through a proxy, with no token \
             — read-only",
        ),
        Auth::ExplicitNone => {
            "other machines can reach this viewer with no token — read-only".to_string()
        }
    }
}

/// `codegraph ui [path]` (alias `web`): serve the embedded viewer — over
/// loopback unless `--host` names another address — and open it. Reads an
/// index that already exists; never indexes.
fn cmd_ui(args: UiArgs) -> Result<()> {
    let UiArgs {
        path,
        port,
        host,
        allowed_host,
        frame_ancestors,
        auth,
        open,
        no_open,
        read_only,
    } = args;
    // An explicit --port stays explicit: a scripted `--port 8080` that quietly
    // lands on 8081 is worse than one that says the port is busy.
    let requested_port = match port {
        None => None,
        Some(raw) => match raw.trim().parse::<u16>() {
            Ok(port) => Some(port),
            Err(_) => ui_refusal(format!(
                "--port must be a whole number between 0 and 65535 (got \"{raw}\")."
            )),
        },
    };
    let network = ui_network(host.as_deref(), &allowed_host, &frame_ancestors, auth)
        .unwrap_or_else(|reason| ui_refusal(reason));
    let start = given_path(path.unwrap_or_else(|| PathBuf::from(".")))
        .unwrap_or_else(|error| ui_refusal(error));
    // A folder the root guard refuses is refused as given, before anything
    // is probed or walked up from: an index above it is not shown for it,
    // and a network path is not touched.
    if let Some(refused) = codegraph_core::root_guard::sensitive_refusal(&start) {
        ui_refusal(codegraph_mcp::refusal_message(&refused));
    }
    let indexed = codegraph_ui::find_indexed_root(&start);
    let project = indexed.clone().unwrap_or_else(|| start.clone());
    // The same sensitive-directory refusal the MCP entry points use, before
    // anything opens: `codegraph ui /etc` is turned away here, and so is an
    // index found above an ordinary folder in a refused one.
    if let Err(reason) = codegraph_ui::security::validate_project_path(&project) {
        ui_refusal(reason);
    }
    if indexed.is_none() {
        eprintln!("✗ No CodeGraph index found for {}", project.display());
        eprintln!();
        eprintln!("  The viewer reads an index that already exists — it never creates one.");
        eprintln!("  To index this project:");
        eprintln!();
        eprintln!("    codegraph init");
        eprintln!();
        eprintln!("  Already indexed somewhere else? Point the viewer at it:");
        eprintln!();
        eprintln!("    codegraph ui /path/to/indexed/project");
        eprintln!();
        std::process::exit(1);
    }
    if !codegraph_ui::has_viewer() {
        ui_refusal(
            "The CodeGraph viewer assets are missing from this build.\n\
             If you installed CodeGraph normally, reinstall it — the release binary embeds the viewer.\n\
             If you are working from a source checkout, run: npm run build --prefix ui",
        );
    }
    // `--auth none` is read-only wherever it listens (the viewer enforces it).
    let unauthenticated = network.auth == codegraph_ui::Auth::ExplicitNone;
    let tokened = network.auth == codegraph_ui::Auth::Token;
    let access = ui_access(&network, read_only || unauthenticated);
    let bound = network.host;
    let options = codegraph_ui::UiOptions {
        project_root: project.clone(),
        port: requested_port,
        read_only,
        network,
    };
    let served = codegraph_ui::serve_until_shutdown(options, |urls, port| {
        if unauthenticated {
            eprintln!(
                "warning: --auth none serves {} on {} without a token, to anyone who can reach \
                 that address; the viewer is read-only.",
                project.display(),
                std::net::SocketAddr::new(bound, port)
            );
        }
        let (url, more) = urls
            .split_first()
            .expect("a viewer answers at least one URL");
        println!();
        println!("CodeGraph viewer");
        println!();
        println!("  Reading  {}", project.display());
        println!("  URL      {url}");
        for url in more {
            println!("           {url}");
        }
        println!("  Access   {access}");
        println!();
        // A token URL handed to a browser lands on its command line, which
        // other users of this machine can read: only `--open` does that.
        let wants_browser = if tokened { open } else { !no_open };
        let opened = wants_browser && codegraph_ui::browser::open_browser(url);
        println!(
            "{}",
            if opened {
                "  Opening your browser... press Ctrl+C to stop."
            } else {
                "  Open that URL in a browser. Press Ctrl+C to stop."
            }
        );
        println!();
    });
    // Both startup failures (no free port, a pinned port taken) carry their own
    // remediation: print it plainly.
    if let Err(err) = served {
        ui_refusal(err);
    }
    Ok(())
}

/// A refusal the way upstream's `codegraph ui` prints one: a cross and the
/// sentence — never a stack trace, never an `Error:` prefix.
fn ui_refusal(message: impl std::fmt::Display) -> ! {
    eprintln!("✗ {message}");
    std::process::exit(1);
}

fn resolve_project_path_optional(start: &Path) -> PathBuf {
    if has_lifecycle_namespace(start) {
        return start.to_path_buf();
    }
    let mut current = start;
    while let Some(parent) = current.parent() {
        if parent == current {
            break;
        }
        if has_lifecycle_namespace(parent) {
            return parent.to_path_buf();
        }
        current = parent;
    }
    start.to_path_buf()
}

/// The other git worktree whose index answers a command run for `start`,
/// which resolved to `project`: `start` is in a linked worktree of
/// `project`'s repository whose files `store`, the open index, does not hold
/// (upstream #155). Only fixed `.git` names are read; no git runs.
fn worktree_mismatch(
    start: &Path,
    project: &Path,
    store: &Store,
) -> Option<codegraph_watch::WorktreeIndexMismatch> {
    let boundary = codegraph_watch::git_boundary_below(start, project);
    codegraph_watch::borrowed_worktree(&boundary, project, |prefix| store.has_files_under(prefix))
}

/// [`absolute_path`] for a project path the user gave a command (a positional
/// path, `-p`/`--path`, the prompt hook's `cwd`). On Windows a path that
/// starts with two separators and names no share, such as `\\server\` or
/// `//server//share/x`, is refused first as a network path, with the words
/// an MCP tool call gets for it: `Path` finds no prefix in it, so made
/// absolute it would read as a folder on the current drive (`C:\server`),
/// while Win32 opens it on the server it names. Nothing is read.
fn given_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref();
    if let Some(refused) = root_guard::unparsed_share_refusal(path) {
        bail!("{}", codegraph_mcp::refusal_message(&refused));
    }
    Ok(absolute_path(path))
}

fn absolute_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_lexical(&joined)
}

/// Lexically normalize a path WITHOUT touching the filesystem: drop `.`
/// components and fold each `..` into the preceding component. Unlike
/// [`std::fs::canonicalize`] it never reads the disk, never resolves symlinks,
/// and never fails on a nonexistent path — so `serve --http` (which may point at
/// a not-yet-indexed project) logs `<cwd>` and `<cwd>/.codegraph/codegraph.db`
/// with no dangling `/.` segment from a `cwd.join(".")`.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(Component::CurDir);
    }
    out
}

/// Fail-closed resolution of the project's index paths through the single
/// `codegraph-core::IndexPaths` authority, honoring `CODEGRAPH_DIR`. Errors on
/// an unsafe/aliased/overlapping configured root or an inaccessible project;
/// callers never fall back to a reconstructed path.
fn index_paths(project: &Path) -> Result<codegraph_core::IndexPaths> {
    codegraph_core::IndexPaths::resolve(project, std::env::var("CODEGRAPH_DIR").ok().as_deref())
        .map_err(Into::into)
}

/// The selected project-local index root for `project`. Fail-closed via
/// [`index_paths`].
fn codegraph_dir(project: &Path) -> Result<PathBuf> {
    Ok(index_paths(project)?.current_root().to_path_buf())
}

/// The selected index DB path for `project`. Fail-closed via [`index_paths`].
fn db_path(project: &Path) -> Result<PathBuf> {
    Ok(index_paths(project)?.current_db())
}

fn parse_node_kind(raw: &str) -> Result<NodeKind> {
    NodeKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == raw)
        .ok_or_else(|| anyhow!("unknown node kind: {raw}"))
}

fn project_name_tokens(project: &Path) -> HashSet<String> {
    project
        .file_name()
        .and_then(|n| n.to_str())
        .into_iter()
        .flat_map(|name| name.split(['-', '_', '.', ' ']))
        .filter(|part| !part.is_empty())
        .map(|part| part.to_lowercase())
        .collect()
}

fn latest_indexed_at(store: &Store) -> Result<Option<i64>> {
    Ok(store.all_files()?.iter().map(|f| f.indexed_at).max())
}

fn map_counts(entries: Vec<(String, i64)>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert(key, json!(value));
    }
    serde_json::Value::Object(map)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn modified_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or_else(now_millis)
}

fn iso_like_millis(ms: i64) -> String {
    match OffsetDateTime::from_unix_timestamp_nanos((ms as i128) * 1_000_000) {
        Ok(dt) => dt.format(&Rfc3339).unwrap_or_else(|_| format!("{ms}")),
        Err(_) => format!("{ms}"),
    }
}

fn format_number(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_duration(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m {:.0}s", ms / 60_000, (ms % 60_000) as f64 / 1000.0)
    }
}

fn glob_matches(pattern: &str, value: &str) -> bool {
    glob_match_bytes(pattern.as_bytes(), value.as_bytes())
}

fn glob_match_bytes(pattern: &[u8], value: &[u8]) -> bool {
    if pattern.is_empty() {
        return value.is_empty();
    }
    match pattern[0] {
        b'*' => {
            glob_match_bytes(&pattern[1..], value)
                || (!value.is_empty() && glob_match_bytes(pattern, &value[1..]))
        }
        b'?' => {
            !value.is_empty() && value[0] != b'/' && glob_match_bytes(&pattern[1..], &value[1..])
        }
        ch => !value.is_empty() && ch == value[0] && glob_match_bytes(&pattern[1..], &value[1..]),
    }
}

/// An explicit `--filter` glob fully REPLACES the heuristic — a user who names
/// their test files takes precedence over any pattern table. Without one, a
/// test is what upstream's `affected` reads with `isTestPath` (#1507):
/// [`codegraph_core::file_class::is_test_path`].
fn is_test_file(file: &str, filter: Option<&AffectedFilter>) -> bool {
    if let Some(filter) = filter {
        return filter.matches(file);
    }
    codegraph_core::file_class::is_test_path(file)
}

fn print_json(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn print_json_pretty<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchOutput<'a> {
    node: &'a Node,
    score: f64,
}

impl<'a> From<&'a SearchResult> for SearchOutput<'a> {
    fn from(result: &'a SearchResult) -> Self {
        Self {
            node: &result.node,
            score: result.score,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileOutput<'a> {
    path: &'a str,
    /// Whether the file is a test file ([`is_test_path`], upstream's
    /// `isTestPath`), as `--tests` and `--no-tests` read it.
    is_test: bool,
    language: Language,
    node_count: i64,
    size: i64,
    /// The errors extraction recorded for the file (upstream #2336); empty when
    /// it parsed cleanly.
    errors: &'a [String],
}

impl<'a> From<&'a FileRecord> for FileOutput<'a> {
    fn from(file: &'a FileRecord) -> Self {
        Self {
            path: &file.path,
            is_test: is_test_path(&file.path),
            language: file.language,
            node_count: file.node_count,
            size: file.size,
            errors: &file.errors,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NodeSummary {
    name: String,
    kind: NodeKind,
    file_path: String,
    start_line: i64,
}

impl From<&Node> for NodeSummary {
    fn from(node: &Node) -> Self {
        Self {
            name: node.name.clone(),
            kind: node.kind,
            file_path: node.file_path.clone(),
            start_line: node.start_line,
        }
    }
}

#[cfg(test)]
fn print_related(label: &str, symbol: &str, nodes: &[NodeSummary]) {
    if nodes.is_empty() {
        println!("No {} found for \"{}\"", label.to_lowercase(), symbol);
        return;
    }
    println!("\n{label} of \"{symbol}\" ({}):\n", nodes.len());
    for node in nodes {
        println!("{:<12}{}", node.kind, node.name);
        println!("  {}:{}\n", node.file_path, node.start_line);
    }
}

fn print_related_report(
    title: &str,
    label: &str,
    symbol: &str,
    report: &RelatedReport,
    related: Related,
) {
    if let Some(note) = &report.note {
        println!("Note: {note}");
    }
    if report.definitions.len() > 1 {
        println!(
            "\n{title} of \"{symbol}\" - {} distinct definitions (narrow with --file):",
            report.definitions.len()
        );
    }
    for definition in &report.definitions {
        let head = &definition.roots[0];
        let shown = definition.nodes.len().min(report.limit);
        let count = if definition.nodes.len() > report.limit {
            format!("{shown} of {}", definition.nodes.len())
        } else {
            definition.nodes.len().to_string()
        };
        let head_name = node_qualified_name(head);
        let head_file = escape_name(&head.file_path);
        if report.definitions.len() > 1 {
            println!(
                "\n{head_name} ({}) - {head_file}:{} ({count}):\n",
                head.kind, head.start_line
            );
        } else {
            println!("\n{title} of \"{symbol}\" ({count}):\n");
            println!(
                "{head_name} ({}) - {head_file}:{}\n",
                head.kind, head.start_line
            );
        }
        if definition.nodes.is_empty() {
            if report.definitions.len() > 1 {
                println!("  (no {label})");
            } else {
                println!("No {label} found for \"{symbol}\"");
            }
            continue;
        }
        let shown_nodes = definition
            .nodes
            .iter()
            .take(report.limit)
            .collect::<Vec<_>>();
        let own = own_edges(&shown_nodes, &definition.edges, related);
        for node in shown_nodes {
            let own = &own[node.id.as_str()];
            // Kinds other than a plain call — `[instantiates]`, `[references]`.
            let kinds = relationships(own)
                .into_iter()
                .filter(|kind| *kind != "calls")
                .collect::<Vec<_>>();
            let relation = if kinds.is_empty() {
                String::new()
            } else {
                format!(" [{}]", kinds.join(", "))
            };
            let itself = if definition.recursive.contains(&node.id) {
                " (calls itself)"
            } else {
                ""
            };
            // A caller is listed at the lines its calls sit on, the lines to
            // edit; a callee at its own declaration, where a call leads.
            let sites = match related {
                Related::Callers => call_site_lines(own.iter().copied()),
                Related::Callees => Vec::new(),
            };
            let at = if sites.is_empty() {
                node.start_line.to_string()
            } else {
                format_call_site_lines(&sites, CALL_SITES_SHOWN)
            };
            println!("{:<12}{}{itself}{relation}", node.kind, node_name(node));
            println!("  {}:{at}\n", escape_name(&node.file_path));
        }
        if definition.nodes.len() > report.limit {
            println!(
                "Showing {shown} of {} {label}; pass --limit to widen.",
                definition.nodes.len()
            );
        }
    }
}

fn print_by_file(nodes: &[NodeSummary]) {
    let mut by_file: HashMap<&str, Vec<&NodeSummary>> = HashMap::new();
    for node in nodes {
        by_file.entry(&node.file_path).or_default().push(node);
    }
    let mut files = by_file.keys().copied().collect::<Vec<_>>();
    files.sort_unstable();
    for file in files {
        println!("{}", escape_name(file));
        for node in &by_file[file] {
            let name = escape_node_name(node.kind, &node.name);
            println!("  {:<12}{name}:{}", node.kind, node.start_line);
        }
        println!();
    }
}

fn print_files_flat(files: &[FileRecord]) {
    println!("\nFiles ({}):\n", files.len());
    for file in files {
        println!(
            "  {} ({}, {} symbols)",
            escape_name(&file.path),
            file.language,
            file.node_count
        );
    }
}

fn print_files_grouped(files: &[FileRecord]) {
    println!("\nFiles by Language ({} total):\n", files.len());
    let mut by_lang: HashMap<Language, Vec<&FileRecord>> = HashMap::new();
    for file in files {
        by_lang.entry(file.language).or_default().push(file);
    }
    let mut groups = by_lang.into_iter().collect::<Vec<_>>();
    groups.sort_by_key(|b| std::cmp::Reverse(b.1.len()));
    for (language, mut group) in groups {
        group.sort_by(|a, b| a.path.cmp(&b.path));
        println!("{} ({}):", language, group.len());
        for file in group {
            println!(
                "  {} ({} symbols)",
                escape_name(&file.path),
                file.node_count
            );
        }
        println!();
    }
}

/// `files` grouped by the package that owns them
/// ([`codegraph_graph::owning_package`]): each package's manifest is read
/// from `project` now, within the project's read limit.
fn print_files_by_package(project: &Path, files: &[FileRecord]) -> Result<()> {
    let config = Config::load_for_paths(None, &index_paths(project)?)?;
    let canonical = fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
    let groups = PackageLookup::new(project, &canonical, config.indexing.max_file_size)
        .group(files, |file| file.path.as_str());
    println!("\n{}:\n", listing_title(&groups));
    for group in &groups {
        println!("{}:", group_title(group));
        for file in &group.files {
            println!(
                "  {} ({}, {} symbols)",
                escape_name(&file.path),
                file.language,
                file.node_count
            );
        }
        println!();
    }
    Ok(())
}

fn print_files_tree(files: &[FileRecord], max_depth: Option<usize>) {
    println!("\nProject Structure ({} files):\n", files.len());
    for file in files {
        let depth = file.path.matches('/').count() + 1;
        if max_depth.is_none_or(|max| depth <= max) {
            println!(
                "  {} ({}, {} symbols)",
                escape_name(&file.path),
                file.language,
                file.node_count
            );
        }
    }
}

#[cfg(test)]
mod self_update_tests {
    use super::{
        latest_update_tag, resolve_github_token, self_update_rate_limit_hint, should_skip_update,
    };
    use std::collections::HashMap;

    fn getter(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn formats_bare_semver_as_v_prefixed_tag() {
        assert_eq!(latest_update_tag("0.15.0"), "v0.15.0");
        assert_eq!(latest_update_tag("1.2.3"), "v1.2.3");
    }

    #[test]
    fn idempotent_on_already_v_prefixed_input() {
        assert_eq!(latest_update_tag("v0.15.0"), "v0.15.0");
    }

    #[test]
    fn skips_when_current_equals_latest_and_not_forced() {
        assert!(should_skip_update("0.23.0", "0.23.0", false, false));
    }

    #[test]
    fn force_never_skips() {
        assert!(!should_skip_update("0.23.0", "0.23.0", true, false));
    }

    #[test]
    fn newer_latest_never_skips() {
        assert!(!should_skip_update("0.23.0", "0.24.0", false, false));
    }

    #[test]
    fn explicit_tag_never_skips() {
        assert!(!should_skip_update("0.23.0", "0.23.0", false, true));
    }

    #[test]
    fn github_token_wins_over_gh_token() {
        let get = getter(&[("GITHUB_TOKEN", "primary"), ("GH_TOKEN", "fallback")]);
        assert_eq!(resolve_github_token(get), Some("primary".to_owned()));
    }

    #[test]
    fn gh_token_used_when_github_token_absent() {
        let get = getter(&[("GH_TOKEN", "fallback")]);
        assert_eq!(resolve_github_token(get), Some("fallback".to_owned()));
    }

    #[test]
    fn empty_or_whitespace_token_treated_as_absent() {
        let get = getter(&[("GITHUB_TOKEN", "   "), ("GH_TOKEN", "real")]);
        assert_eq!(resolve_github_token(get), Some("real".to_owned()));

        let empty = getter(&[("GITHUB_TOKEN", ""), ("GH_TOKEN", "")]);
        assert_eq!(resolve_github_token(empty), None);
    }

    #[test]
    fn no_token_set_resolves_to_none() {
        let get = getter(&[]);
        assert_eq!(resolve_github_token(get), None);
    }

    #[test]
    fn token_value_is_trimmed() {
        let get = getter(&[("GITHUB_TOKEN", "  padded\t")]);
        assert_eq!(resolve_github_token(get), Some("padded".to_owned()));
    }

    #[test]
    fn hint_contains_authenticate_command() {
        assert!(
            self_update_rate_limit_hint()
                .contains("GITHUB_TOKEN=$(gh auth token) codegraph self-update")
        );
    }

    /// Installs through [`self_update_builder`] from a GitHub release served on
    /// loopback: the release JSON, this platform's archive holding a fake
    /// `codegraph`, and the `SHA256SUMS` asset each case publishes. No token
    /// and a proxy-less client, so neither `GITHUB_TOKEN` nor `HTTP(S)_PROXY`
    /// reaches the requests, and every request stays on loopback.
    mod release_install {
        use super::super::{self_update_builder, self_update_install_error};
        use std::collections::HashMap;
        use std::io::{Read, Write};
        use std::net::{SocketAddr, TcpListener, TcpStream};
        use std::path::{Path, PathBuf};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::thread::JoinHandle;
        use std::time::Duration;

        const TAG: &str = "v99.0.0";
        const FAKE_BINARY: &[u8] = b"fake codegraph release binary\n";
        /// An archive name no platform's release asset has.
        const OTHER_ARCHIVE: &str = "codegraph-99.0.0-another-target.tar.gz";

        /// Request path to content type and body.
        type Routes = HashMap<String, (&'static str, Vec<u8>)>;

        /// `codegraph` with the platform's executable suffix: the name
        /// self_update looks for at the archive root, as the release archives
        /// store it.
        fn exe_name() -> String {
            format!("codegraph{}", std::env::consts::EXE_SUFFIX)
        }

        #[test]
        fn an_archive_that_differs_from_its_sha256sums_entry_is_not_installed() {
            let release = Release::serve(Published::SumsDiffer);
            let error = release.refused();
            assert!(error.contains("checksum mismatch"), "{error}");
            assert!(error.contains(&release.differing_digest), "{error}");
        }

        #[test]
        fn a_release_without_sha256sums_is_not_installed() {
            let error = Release::serve(Published::SumsAbsent).refused();
            assert!(error.contains("no asset named `SHA256SUMS`"), "{error}");
        }

        #[test]
        fn an_archive_without_a_sha256sums_entry_is_not_installed() {
            let release = Release::serve(Published::SumsWithoutEntry);
            let error = release.refused();
            let missing = format!("no entry for `{}`", release.archive_name);
            assert!(error.contains(&missing), "{error}");
        }

        #[test]
        fn an_archive_that_differs_from_its_github_digest_is_not_installed() {
            let release = Release::serve(Published::DigestDiffers);
            let error = release.refused();
            assert!(error.contains("checksum mismatch"), "{error}");
            assert!(error.contains(&release.differing_digest), "{error}");
        }

        #[test]
        fn an_archive_that_matches_its_sha256sums_entry_is_installed() {
            let release = Release::serve(Published::Matching);
            let (target, outcome) = release.install();
            let status = outcome.expect("an archive matching SHA256SUMS installs");
            assert!(status.is_updated(), "{status}");
            assert_eq!(status.version(), "99.0.0");
            let installed = std::fs::read(&target).expect("the installed binary");
            assert_eq!(installed, FAKE_BINARY);
        }

        /// What the release publishes to vouch for its archive.
        #[derive(Clone, Copy)]
        enum Published {
            /// `SHA256SUMS` lists the archive's digest, as GitHub records it.
            Matching,
            /// `SHA256SUMS` lists a well-formed digest that differs from it.
            SumsDiffer,
            /// `SHA256SUMS` lists only another archive.
            SumsWithoutEntry,
            /// The release has no `SHA256SUMS` asset.
            SumsAbsent,
            /// `SHA256SUMS` matches, but GitHub records a differing digest.
            DigestDiffers,
        }

        /// One release of `sunerpy/codegraph-rust` behind a loopback GitHub API.
        struct Release {
            dir: assert_fs::TempDir,
            api_base: String,
            /// The name of this platform's archive.
            archive_name: String,
            /// The well-formed digest, not the archive's, that the `*Differ*`
            /// cases publish.
            differing_digest: String,
            _server: Server,
        }

        impl Release {
            /// Serve the release with what `published` describes. Every asset
            /// carries a GitHub `digest`: its real one, except the archive's
            /// under [`Published::DigestDiffers`].
            fn serve(published: Published) -> Self {
                let dir = assert_fs::TempDir::new().expect("fixture directory");
                let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
                let addr = listener.local_addr().expect("listener address");
                let api_base = format!("http://{addr}");

                let (extension, archive) = release_archive(&exe_name(), FAKE_BINARY);
                let archive_name =
                    format!("codegraph-99.0.0-{}.{extension}", self_update::get_target());
                let digest = sha256(dir.path(), &archive_name, &archive);
                let differing_digest = flip_first_digit(&digest);
                let recorded = match published {
                    Published::DigestDiffers => differing_digest.clone(),
                    _ => digest.clone(),
                };
                let mut files = vec![(archive_name.clone(), archive, recorded)];
                let listed = match published {
                    Published::SumsAbsent => None,
                    Published::SumsDiffer => {
                        Some((differing_digest.as_str(), archive_name.as_str()))
                    }
                    Published::SumsWithoutEntry => Some((digest.as_str(), OTHER_ARCHIVE)),
                    Published::Matching | Published::DigestDiffers => {
                        Some((digest.as_str(), archive_name.as_str()))
                    }
                };
                if let Some((listed_digest, listed_name)) = listed {
                    let sums = format!("{listed_digest}  {listed_name}\n").into_bytes();
                    let sums_digest = sha256(dir.path(), "SHA256SUMS", &sums);
                    files.push(("SHA256SUMS".to_owned(), sums, sums_digest));
                }

                let mut routes = Routes::new();
                let mut assets = Vec::new();
                for (id, (name, body, digest)) in files.into_iter().enumerate() {
                    // self_update downloads the API `url`; serve the browser
                    // URL too so neither choice reaches github.com.
                    let api = format!("/repos/sunerpy/codegraph-rust/releases/assets/{}", id + 1);
                    let browser = format!("/sunerpy/codegraph-rust/releases/download/{TAG}/{name}");
                    assets.push(serde_json::json!({
                        "name": name,
                        "url": format!("{api_base}{api}"),
                        "browser_download_url": format!("{api_base}{browser}"),
                        "digest": format!("sha256:{digest}"),
                    }));
                    routes.insert(api, ("application/octet-stream", body.clone()));
                    routes.insert(browser, ("application/octet-stream", body));
                }
                let release = serde_json::json!({
                    "tag_name": TAG,
                    "name": TAG,
                    "created_at": "2026-01-01T00:00:00Z",
                    "assets": assets,
                });
                routes.insert(
                    format!("/repos/sunerpy/codegraph-rust/releases/tags/{TAG}"),
                    ("application/json", release.to_string().into_bytes()),
                );
                Self {
                    dir,
                    api_base,
                    archive_name,
                    differing_digest,
                    _server: Server::start(listener, routes),
                }
            }

            /// Update to the release, installing into the fixture directory;
            /// returns the install path with the outcome.
            fn install(&self) -> (PathBuf, self_update::Result<self_update::VersionStatus>) {
                let target = self.dir.path().join(exe_name());
                // No proxy, so `HTTP(S)_PROXY` cannot route loopback requests elsewhere.
                let client = self_update::reqwest::blocking::Client::builder()
                    .no_proxy()
                    .build()
                    .expect("loopback HTTP client");
                let mut builder = self_update_builder(Some(&self.api_base), None);
                builder
                    .reqwest_client(client)
                    .timeout(Duration::from_secs(30))
                    .release_tag(TAG)
                    .bin_install_path(&target)
                    .no_confirm(true)
                    .show_output(false)
                    .show_download_progress(false);
                let outcome = builder.build().and_then(|updater| updater.update());
                (target, outcome)
            }

            /// Update to the release, expecting a refusal that names
            /// `SHA256SUMS` and installs nothing; returns the error as
            /// `codegraph self-update` reports it.
            fn refused(&self) -> String {
                let (target, outcome) = self.install();
                let error = outcome.expect_err("the release must not install");
                let error = format!("{:#}", self_update_install_error(error));
                assert!(!target.exists(), "{} was installed", target.display());
                assert!(error.contains("SHA256SUMS"), "{error}");
                error
            }
        }

        /// Answers HTTP/1.1 requests on its listener from fixed routes (404 for
        /// any other path), one connection at a time, until dropped.
        struct Server {
            addr: SocketAddr,
            stop: Arc<AtomicBool>,
            thread: Option<JoinHandle<()>>,
        }

        impl Server {
            fn start(listener: TcpListener, routes: Routes) -> Self {
                let addr = listener.local_addr().expect("listener address");
                let stop = Arc::new(AtomicBool::new(false));
                let stopping = Arc::clone(&stop);
                let thread = std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        if stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        // A failed exchange fails the update, which the test reports.
                        if let Ok(stream) = stream {
                            let _ = respond(stream, &routes);
                        }
                    }
                });
                Self {
                    addr,
                    stop,
                    thread: Some(thread),
                }
            }
        }

        impl Drop for Server {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::SeqCst);
                // Wake the blocked accept so the thread sees the flag. If this
                // connection fails, the thread ends with the test process.
                if TcpStream::connect_timeout(&self.addr, Duration::from_secs(5)).is_ok()
                    && let Some(thread) = self.thread.take()
                {
                    let _ = thread.join();
                }
            }
        }

        /// Read one request head and answer it with `Connection: close`.
        fn respond(mut stream: TcpStream, routes: &Routes) -> std::io::Result<()> {
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            stream.set_write_timeout(Some(Duration::from_secs(10)))?;
            let mut head = Vec::new();
            let mut chunk = [0_u8; 1024];
            while head.len() < 64 * 1024 && !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                head.extend_from_slice(&chunk[..read]);
            }
            let head = String::from_utf8_lossy(&head);
            // The request line is `GET <path> HTTP/1.1`.
            let path = head.split_whitespace().nth(1).unwrap_or_default();
            let (status, content_type, body) = match routes.get(path) {
                Some((content_type, body)) => ("200 OK", *content_type, body.as_slice()),
                None => ("404 Not Found", "text/plain", &[][..]),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )?;
            stream.write_all(body)?;
            stream.flush()
        }

        /// Lowercase hex SHA-256 of `bytes`, hashed from a copy written under `dir`.
        fn sha256(dir: &Path, name: &str, bytes: &[u8]) -> String {
            let path = dir.join(name);
            std::fs::write(&path, bytes).expect("write the asset copy");
            codegraph_bench::graph_diff::sha256_file(&path).expect("hash the asset copy")
        }

        /// `digest` with its first hex digit changed.
        fn flip_first_digit(digest: &str) -> String {
            let first = if digest.starts_with('0') { '1' } else { '0' };
            format!("{first}{}", &digest[1..])
        }

        /// The extension and bytes of the archive this platform's release
        /// ships, with `name` at its root like the published ones: a zip on
        /// Windows, a tar.gz elsewhere.
        fn release_archive(name: &str, contents: &[u8]) -> (&'static str, Vec<u8>) {
            if cfg!(windows) {
                ("zip", zip_stored(name, contents))
            } else {
                ("tar.gz", gzip_stored(&tar(name, contents)))
            }
        }

        /// A one-entry ustar archive holding an executable regular file.
        fn tar(name: &str, contents: &[u8]) -> Vec<u8> {
            let mut header = [0_u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..108].copy_from_slice(b"0000755\0"); // mode
            header[108..116].copy_from_slice(b"0000000\0"); // uid
            header[116..124].copy_from_slice(b"0000000\0"); // gid
            let size = format!("{:011o}\0", contents.len());
            header[124..136].copy_from_slice(size.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0"); // mtime
            header[148..156].copy_from_slice(b"        "); // checksum, summed as spaces
            header[156] = b'0'; // regular file
            header[257..265].copy_from_slice(b"ustar\x0000");
            let checksum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
            header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
            let mut archive = header.to_vec();
            archive.extend_from_slice(contents);
            // Pad the data to a whole block, then end with two zero blocks.
            archive.resize(archive.len().next_multiple_of(512) + 1024, 0);
            archive
        }

        /// `data` in a gzip member of stored (uncompressed) deflate blocks.
        fn gzip_stored(data: &[u8]) -> Vec<u8> {
            // Magic, deflate, no flags, no mtime, no extra flags, unknown OS.
            let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
            let mut blocks = data.chunks(usize::from(u16::MAX)).peekable();
            while let Some(block) = blocks.next() {
                // BFINAL on the last block; BTYPE 00 is a stored block.
                out.push(u8::from(blocks.peek().is_none()));
                let len = u16::try_from(block.len()).expect("a stored block fits u16");
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(!len).to_le_bytes());
                out.extend_from_slice(block);
            }
            out.extend_from_slice(&crc32(data).to_le_bytes());
            let size = u32::try_from(data.len()).expect("a small archive");
            out.extend_from_slice(&size.to_le_bytes());
            out
        }

        /// A one-entry zip archive whose entry is stored uncompressed.
        fn zip_stored(name: &str, contents: &[u8]) -> Vec<u8> {
            let size = u32::try_from(contents.len()).expect("a small entry");
            let name_len = u16::try_from(name.len()).expect("a short name");
            // Needs version 2.0; no flags; stored; DOS time 00:00, date 1980-01-01.
            let mut fields = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
            fields.extend_from_slice(&crc32(contents).to_le_bytes());
            fields.extend_from_slice(&size.to_le_bytes()); // compressed
            fields.extend_from_slice(&size.to_le_bytes()); // uncompressed
            fields.extend_from_slice(&name_len.to_le_bytes());
            fields.extend_from_slice(&[0, 0]); // extra field length

            let mut archive = b"PK\x03\x04".to_vec();
            archive.extend_from_slice(&fields);
            archive.extend_from_slice(name.as_bytes());
            archive.extend_from_slice(contents);

            let directory_offset = u32::try_from(archive.len()).expect("a small archive");
            let mut directory = b"PK\x01\x02".to_vec();
            directory.extend_from_slice(&[20, 0]); // made by MS-DOS, version 2.0
            directory.extend_from_slice(&fields);
            // Comment length, start disk, internal and external attributes,
            // and the local header's offset (0): all zero.
            directory.extend_from_slice(&[0; 14]);
            directory.extend_from_slice(name.as_bytes());
            let directory_len = u32::try_from(directory.len()).expect("a small directory");
            archive.extend_from_slice(&directory);

            archive.extend_from_slice(b"PK\x05\x06");
            // This disk and the directory's disk; one entry here and in total.
            archive.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
            archive.extend_from_slice(&directory_len.to_le_bytes());
            archive.extend_from_slice(&directory_offset.to_le_bytes());
            archive.extend_from_slice(&[0, 0]); // comment length
            archive
        }

        /// CRC-32 (IEEE), as gzip and zip record it.
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = u32::MAX;
            for &byte in data {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
                }
            }
            !crc
        }
    }
}

#[cfg(test)]
mod reorder_tests {
    use super::{ReorderBuffer, run_ordered_parallel_window_scoped};
    use std::sync::mpsc;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    fn drain_ready(
        buffer: &mut ReorderBuffer<usize>,
        next_expected: &mut usize,
        out: &mut Vec<usize>,
    ) {
        while let Some(payload) = buffer.take(*next_expected) {
            out.push(payload);
            *next_expected += 1;
        }
    }

    #[test]
    fn shuffled_arrival_drains_in_order() {
        let mut buffer = ReorderBuffer::new();
        let mut next_expected = 0usize;
        let mut out = Vec::new();
        for i in [3usize, 1, 0, 2, 4] {
            buffer.insert(i, i);
            drain_ready(&mut buffer, &mut next_expected, &mut out);
        }
        assert_eq!(out, vec![0, 1, 2, 3, 4]);
        assert_eq!(buffer.len(), 0);
    }

    #[test]
    fn head_arriving_last_holds_then_releases_all() {
        let mut buffer = ReorderBuffer::new();
        let mut next_expected = 0usize;
        let mut out = Vec::new();
        for i in [1usize, 2, 3, 4] {
            buffer.insert(i, i);
            drain_ready(&mut buffer, &mut next_expected, &mut out);
        }
        assert!(out.is_empty(), "nothing drains until index 0 arrives");
        assert_eq!(buffer.len(), 4);
        buffer.insert(0, 0);
        drain_ready(&mut buffer, &mut next_expected, &mut out);
        assert_eq!(out, vec![0, 1, 2, 3, 4]);
        assert_eq!(buffer.len(), 0);
    }

    #[test]
    fn two_workers_blocked_head_never_schedule_beyond_window() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let runner_release = Arc::clone(&release);
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let runner_scheduled = Arc::clone(&scheduled);
        let consumed = Arc::new(Mutex::new(Vec::new()));
        let runner_consumed = Arc::clone(&consumed);
        let (started_tx, started_rx) = mpsc::channel();

        let handle = std::thread::spawn(move || {
            let parse_release = Arc::clone(&runner_release);
            let parse = move |index: usize| -> anyhow::Result<usize> {
                started_tx.send(index).unwrap();
                if index == 0 {
                    let (lock, wake) = &*parse_release;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = wake.wait(released).unwrap();
                    }
                }
                Ok(index)
            };
            let mut on_schedule = |index| runner_scheduled.lock().unwrap().push(index);
            let mut on_buffered = |_| {};
            let mut consume = |index, value| {
                assert_eq!(index, value);
                runner_consumed.lock().unwrap().push(index);
                Ok(())
            };
            pool.in_place_scope(|scope| {
                run_ordered_parallel_window_scoped(
                    scope,
                    8,
                    4,
                    &mut on_schedule,
                    &parse,
                    &mut on_buffered,
                    &mut consume,
                )
            })
            .unwrap();
        });

        let mut started = Vec::new();
        for _ in 0..4 {
            started.push(started_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        started.sort_unstable();
        assert_eq!(started, vec![0, 1, 2, 3]);
        assert_eq!(
            *scheduled.lock().unwrap(),
            vec![0, 1, 2, 3],
            "no fifth task is submitted while the ordered head is blocked"
        );

        let (lock, wake) = &*release;
        {
            let mut released = lock.lock().unwrap();
            *released = true;
        }
        wake.notify_all();

        handle.join().unwrap();
        assert_eq!(*consumed.lock().unwrap(), (0usize..8).collect::<Vec<_>>());
    }

    #[test]
    fn consumer_error_stops_replenishment_and_joins_started_tasks() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let scheduled_for_callback = Arc::clone(&scheduled);
        let parse = |index| Ok(index);
        let mut on_schedule = |index| scheduled_for_callback.lock().unwrap().push(index);
        let mut on_buffered = |_| {};
        let mut consume = |_index, _value| anyhow::bail!("injected database write failure");
        let error = pool
            .in_place_scope(|scope| {
                run_ordered_parallel_window_scoped(
                    scope,
                    8,
                    4,
                    &mut on_schedule,
                    &parse,
                    &mut on_buffered,
                    &mut consume,
                )
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected database write failure")
        );
        assert_eq!(
            *scheduled.lock().unwrap(),
            vec![0, 1, 2, 3],
            "a consumer failure stops all replenishment"
        );
    }

    #[test]
    fn parse_error_is_propagated_in_index_order_and_stops_replenishment() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let runner_release = Arc::clone(&release);
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let runner_scheduled = Arc::clone(&scheduled);
        let consumed = Arc::new(Mutex::new(Vec::new()));
        let runner_consumed = Arc::clone(&consumed);
        let (buffered_tx, buffered_rx) = mpsc::channel();

        let handle = std::thread::spawn(move || {
            let parse_release = Arc::clone(&runner_release);
            let parse = move |index: usize| -> anyhow::Result<usize> {
                if index == 2 {
                    anyhow::bail!("injected read failure at index 2");
                }
                if matches!(index, 0 | 3) {
                    let (lock, wake) = &*parse_release;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = wake.wait(released).unwrap();
                    }
                }
                Ok(index)
            };
            let mut on_schedule = |index| runner_scheduled.lock().unwrap().push(index);
            let mut buffered_results = 0usize;
            let mut on_buffered = |_buffered| {
                buffered_results += 1;
                if buffered_results == 2 {
                    buffered_tx.send(()).unwrap();
                }
            };
            let mut consume = |index, _value| {
                runner_consumed.lock().unwrap().push(index);
                Ok(())
            };
            pool.in_place_scope(|scope| {
                run_ordered_parallel_window_scoped(
                    scope,
                    8,
                    4,
                    &mut on_schedule,
                    &parse,
                    &mut on_buffered,
                    &mut consume,
                )
            })
            .unwrap_err()
        });

        buffered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(*scheduled.lock().unwrap(), vec![0, 1, 2, 3]);
        let (lock, wake) = &*release;
        *lock.lock().unwrap() = true;
        wake.notify_all();

        let error = handle.join().unwrap();
        assert!(
            error
                .to_string()
                .contains("injected read failure at index 2")
        );
        assert_eq!(*consumed.lock().unwrap(), vec![0, 1]);
        assert_eq!(
            *scheduled.lock().unwrap(),
            vec![0, 1, 2, 3],
            "the observed parse failure must prevent replenishment"
        );
    }
}

#[cfg(test)]
mod pure_helper_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "cg-cli-ut-{tag}-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn node(name: &str) -> Node {
        Node {
            id: format!("function:{name}"),
            kind: NodeKind::Function,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 2,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    fn affected(from_file: &str, subkind: Option<&str>) -> codegraph_graph::graph::AffectedRef {
        codegraph_graph::graph::AffectedRef {
            from_file: from_file.to_string(),
            line: 1,
            edge_kind: "ext_resource".to_string(),
            target: "res://player.gd".to_string(),
            edge_subkind: subkind.map(str::to_string),
        }
    }

    fn impact(
        changed: &str,
        affected: Vec<codegraph_graph::graph::AffectedRef>,
    ) -> codegraph_graph::graph::ResourceImpact {
        codegraph_graph::graph::ResourceImpact {
            changed: changed.to_string(),
            affected,
        }
    }

    #[test]
    fn location_flag_prefers_explicit_location() {
        assert_eq!(
            location_flag(Some("global".to_string()), true, true),
            Some("global".to_string())
        );
    }

    #[test]
    fn location_flag_maps_global_then_local_then_none() {
        assert_eq!(location_flag(None, true, false), Some("global".to_string()));
        assert_eq!(location_flag(None, false, true), Some("local".to_string()));
        assert_eq!(location_flag(None, false, false), None);
    }

    #[test]
    fn truncate_field_leaves_short_values_unchanged() {
        assert_eq!(truncate_field("abc", 5), "abc");
        assert_eq!(truncate_field("abcde", 5), "abcde");
    }

    #[test]
    fn truncate_field_clips_and_appends_ellipsis() {
        assert_eq!(truncate_field("abcdef", 5), "abcd\u{2026}");
    }

    #[test]
    fn truncate_field_counts_chars_not_bytes() {
        let v = "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}";
        let out = truncate_field(v, 4);
        assert_eq!(out.chars().count(), 4);
        assert!(out.ends_with('\u{2026}'));
    }

    #[test]
    fn format_started_at_renders_epoch_ms_deterministically() {
        let s = format_started_at(0);
        assert!(
            s.contains("1970-01-01") || s.ends_with("ms"),
            "unexpected rendering: {s}"
        );
    }

    #[test]
    fn res_path_prefixes_res_scheme_and_normalizes_backslashes() {
        assert_eq!(res_path("scenes/main.tscn"), "res://scenes/main.tscn");
        assert_eq!(res_path("a\\b\\c.gd"), "res://a/b/c.gd");
    }

    #[test]
    fn is_godot_resource_path_matches_known_extensions_case_insensitive() {
        assert!(is_godot_resource_path("a.tres"));
        assert!(is_godot_resource_path("a.TSCN"));
        assert!(is_godot_resource_path("a.Res"));
        assert!(is_godot_resource_path("a.gd"));
        assert!(!is_godot_resource_path("a.rs"));
        assert!(!is_godot_resource_path("a.txt"));
    }

    #[test]
    fn audit_prefix_keep_no_filters_keeps_everything() {
        assert!(audit_prefix_keep("src/a.gd", &[], &[]));
    }

    #[test]
    fn audit_prefix_keep_include_requires_a_prefix_match() {
        let include = vec!["src/".to_string()];
        assert!(audit_prefix_keep("src/a.gd", &include, &[]));
        assert!(!audit_prefix_keep("assets/a.gd", &include, &[]));
    }

    #[test]
    fn audit_prefix_keep_exclude_drops_matching_prefix() {
        let exclude = vec!["gen/".to_string()];
        assert!(!audit_prefix_keep("gen/a.gd", &[], &exclude));
        assert!(audit_prefix_keep("src/a.gd", &[], &exclude));
    }

    #[test]
    fn audit_prefix_keep_normalizes_backslashes_on_both_sides() {
        let include = vec!["src\\sub".to_string()];
        assert!(audit_prefix_keep("src\\sub\\a.gd", &include, &[]));
        assert!(audit_prefix_keep("src/sub/a.gd", &include, &[]));
    }

    /// `res/d\u{000A}e` is how text output prints `res/d<LF>e`; with its `\`
    /// read as a separator it names `res/d/u{000A}e`.
    #[test]
    fn audit_prefix_keep_reads_a_printed_prefix_both_ways() {
        let printed = vec!["res/d\\u{000A}e/".to_string()];
        for path in ["res/d\ne/x.tres", "res/d/u{000A}e/x.tres"] {
            assert!(audit_prefix_keep(path, &printed, &[]), "{path:?}");
            assert!(!audit_prefix_keep(path, &[], &printed), "{path:?}");
        }
        assert!(!audit_prefix_keep("res/x.tres", &printed, &[]));
        assert!(audit_prefix_keep("res/x.tres", &[], &printed));
    }

    #[test]
    fn normalize_impact_input_strips_res_scheme() {
        assert_eq!(
            normalize_impact_input("res://scenes/main.tscn", Path::new("/proj")),
            "scenes/main.tscn"
        );
    }

    #[test]
    fn normalize_impact_input_strips_leading_curdir_and_folds_backslashes() {
        assert_eq!(
            normalize_impact_input("./a\\b.gd", Path::new("/proj")),
            "a/b.gd"
        );
        assert_eq!(
            normalize_impact_input(".\\a\\b.gd", Path::new("/proj")),
            "a/b.gd"
        );
    }

    #[test]
    #[cfg(unix)]
    fn normalize_impact_input_makes_absolute_under_project_relative() {
        assert_eq!(
            normalize_impact_input("/proj/scenes/x.tscn", Path::new("/proj")),
            "scenes/x.tscn"
        );
    }

    #[test]
    fn normalize_impact_input_absolute_outside_project_passes_through() {
        assert_eq!(
            normalize_impact_input("/other/x.tscn", Path::new("/proj")),
            "/other/x.tscn"
        );
    }

    #[test]
    fn empty_impact_note_none_when_affected_present() {
        let i = impact("x.gd", vec![affected("a.tscn", None)]);
        assert_eq!(empty_impact_note(&i), None);
    }

    #[test]
    fn empty_impact_note_none_for_non_godot_path() {
        let i = impact("src/lib.rs", Vec::new());
        assert_eq!(empty_impact_note(&i), None);
    }

    #[test]
    fn empty_impact_note_some_for_empty_godot_impact() {
        let i = impact("scenes/main.tscn", Vec::new());
        let note = empty_impact_note(&i).expect("godot path with empty impact yields a note");
        assert!(note.contains("no static references"));
    }

    #[test]
    fn verify_plan_view_categorizes_changed_and_affected_by_extension() {
        let i = impact(
            "player.gd",
            vec![affected("scenes/a.tscn", Some("script")), {
                let mut a = affected("data/b.tres", None);
                a.line = 7;
                a
            }],
        );
        let plan = verify_plan_view(&i);
        assert_eq!(plan.changed, "player.gd");
        assert_eq!(plan.load_scripts, vec!["res://player.gd".to_string()]);
        assert_eq!(plan.open_scenes, vec!["res://scenes/a.tscn".to_string()]);
        assert_eq!(plan.load_resources, vec!["res://data/b.tres".to_string()]);
        assert_eq!(plan.reasons.len(), 2);
        assert_eq!(plan.reasons[0].edge_subkind.as_deref(), Some("script"));
    }

    #[test]
    fn verify_plan_view_dedups_and_sorts_categories() {
        let i = impact(
            "scenes/main.tscn",
            vec![
                affected("z.gd", None),
                affected("a.gd", None),
                affected("a.gd", None),
            ],
        );
        let plan = verify_plan_view(&i);
        assert_eq!(
            plan.load_scripts,
            vec!["res://a.gd".to_string(), "res://z.gd".to_string()]
        );
        assert_eq!(plan.open_scenes, vec!["res://scenes/main.tscn".to_string()]);
        assert_eq!(plan.reasons.len(), 3);
    }

    #[test]
    fn exact_or_top_matches_prefers_exact_name() {
        let matches = vec![node("other"), node("target"), node("more")];
        let picked = exact_or_top_matches(&matches, "target");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].name, "target");
    }

    #[test]
    fn exact_or_top_matches_matches_dotted_and_colon_suffix() {
        let matches = vec![node("Foo.target"), node("Bar::target")];
        let picked = exact_or_top_matches(&matches, "target");
        assert_eq!(picked.len(), 2);
    }

    #[test]
    fn describe_symbol_names_the_applied_filter() {
        assert_eq!(describe_symbol("target", None), "target");
        assert_eq!(
            describe_symbol("target", Some("alpha.ts")),
            "target\" in \"alpha.ts"
        );
    }

    #[test]
    fn exact_or_top_matches_refuses_fuzzy_only_matches() {
        let matches = vec![node("alpha"), node("beta")];
        let picked = exact_or_top_matches(&matches, "zzz");
        assert!(picked.is_empty());
    }

    #[test]
    fn exact_or_top_matches_accepts_exact_godot_resource_path() {
        let mut scene = node("Main");
        scene.file_path = "main.tscn".to_string();
        scene.language = Language::GodotScene;
        let matches = vec![scene];
        let picked = exact_or_top_matches(&matches, "main.tscn");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].file_path, "main.tscn");
    }

    #[test]
    fn exact_or_top_matches_empty_input_yields_empty() {
        let matches: Vec<Node> = Vec::new();
        assert!(exact_or_top_matches(&matches, "x").is_empty());
    }

    #[test]
    fn parse_node_kind_accepts_known_and_rejects_unknown() {
        assert_eq!(parse_node_kind("function").unwrap(), NodeKind::Function);
        assert!(parse_node_kind("not-a-kind").is_err());
    }

    #[test]
    fn glob_matches_literal_star_and_question() {
        assert!(glob_matches("abc", "abc"));
        assert!(!glob_matches("abc", "abd"));
        assert!(glob_matches("a*c", "axxxc"));
        assert!(glob_matches("a?c", "abc"));
        assert!(!glob_matches("a?c", "a/c"));
        assert!(glob_matches("*", "anything"));
        assert!(glob_matches("", ""));
        assert!(!glob_matches("", "x"));
    }

    #[test]
    fn is_test_file_honors_explicit_filter_glob() {
        let filter = AffectedFilter::parse("src/*").unwrap();
        assert!(is_test_file("src/a.rs", Some(&filter)));
        assert!(!is_test_file("lib/a.rs", Some(&filter)));
    }

    #[test]
    fn is_test_file_default_heuristics() {
        assert!(is_test_file("src/a.test.ts", None));
        assert!(is_test_file("pkg/__tests__/a.js", None));
        assert!(is_test_file("app/tests/mod.rs", None));
        assert!(is_test_file("e2e/flow.spec.ts", None));
        assert!(!is_test_file("src/main.rs", None));
        // Go's test convention is a `_test.` stem, not a `.test.` one (#1507).
        assert!(is_test_file("pkg/math_test.go", None));
        assert!(is_test_file("math_test.go", None));
        // Directory patterns are path-SEGMENT anchored, so a repo-root test
        // directory (no leading slash) classifies like a nested one.
        assert!(is_test_file("e2e/flow.go", None));
        assert!(is_test_file("tests/mod.rs", None));
        assert!(!is_test_file("internal/latest.go", None));
        assert!(!is_test_file("src/route2e2e.ts", None));
    }

    #[test]
    fn is_test_file_default_reads_upstream_is_test_path() {
        // Names and folders upstream's `isTestPath` reads as tests outside a
        // test folder.
        for test in [
            "pkg/test_util.py",
            "src/FooTest.kt",
            "Sources/BarTests.swift",
            "api/specs/a.rb",
            "pkg/testdata/a.go",
            "src/fakes/clock.ts",
            "src/mocks/api.ts",
            "lib/testing/a.py",
        ] {
            assert!(is_test_file(test, None), "{test}");
        }
        // A file directly under a top-level `__tests__/` or `testing/` is
        // not one, as upstream; nor is a `.test.` that does not end the stem.
        for not_test in [
            "__tests__/a.js",
            "testing/a.py",
            "src/a.test.helpers.js",
            "src/latest.ts",
        ] {
            assert!(!is_test_file(not_test, None), "{not_test}");
        }
    }

    #[test]
    fn project_name_tokens_splits_lowercases_and_dedups() {
        let tokens = project_name_tokens(Path::new("/x/My-Cool_Proj.v2"));
        assert!(tokens.contains("my"));
        assert!(tokens.contains("cool"));
        assert!(tokens.contains("proj"));
        assert!(tokens.contains("v2"));
    }

    #[test]
    fn project_name_tokens_empty_for_root() {
        assert!(project_name_tokens(Path::new("/")).is_empty());
    }

    #[test]
    fn map_counts_builds_json_object() {
        let v = map_counts(vec![("a".to_string(), 1), ("b".to_string(), 2)]);
        assert_eq!(v["a"], serde_json::json!(1));
        assert_eq!(v["b"], serde_json::json!(2));
    }

    #[test]
    fn format_number_inserts_thousands_separators() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1000), "1,000");
        assert_eq!(format_number(1234567), "1,234,567");
    }

    #[test]
    fn format_duration_scales_units() {
        assert_eq!(format_duration(500), "500ms");
        assert_eq!(format_duration(1500), "1.5s");
        assert_eq!(format_duration(65_000), "1m 5s");
    }

    #[test]
    fn iso_like_millis_renders_rfc3339_for_valid_epoch() {
        assert!(iso_like_millis(0).starts_with("1970-01-01T00:00:00"));
    }

    #[test]
    fn now_millis_is_positive() {
        assert!(now_millis() > 0);
    }

    #[test]
    fn modified_millis_reads_file_mtime() {
        let dir = tmp("mtime");
        let file = dir.join("f.txt");
        fs::write(&file, b"x").unwrap();
        let meta = fs::metadata(&file).unwrap();
        assert!(modified_millis(&meta) > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn db_path_is_under_codegraph_dir() {
        // Reads CODEGRAPH_DIR, which a sibling test unsets and restores, so it
        // takes the same lock even though it never writes.
        let _env = crate::test_env::env_guard();
        if std::env::var("CODEGRAPH_DIR").is_err() {
            let dir = tmp("dbpath");
            let canonical = dir.canonicalize().unwrap();
            assert_eq!(
                db_path(&dir).unwrap(),
                canonical.join(".codegraph/codegraph.db")
            );
            assert_eq!(codegraph_dir(&dir).unwrap(), canonical.join(".codegraph"));
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn is_initialized_false_for_missing_db() {
        let dir = tmp("init");
        assert!(!is_initialized(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_required_project_errors_when_uninitialized() {
        let dir = tmp("required");
        let err = resolve_required_project(Some(dir.clone())).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "CodeGraph not initialized in {}; run `codegraph init {}` to create or replace the index",
                dir.display(),
                dir.display()
            )
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_project_path_optional_returns_start_when_uninitialized() {
        let dir = tmp("resolve");
        assert_eq!(resolve_project_path_optional(&dir), dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ancestor_retarget_warning_is_a_no_op_when_nothing_was_retargeted() {
        // The common case is `requested == resolved`; warning there would print
        // on every ordinary run. Exercised for its no-panic/no-emit contract —
        // the emitting branch is covered end-to-end by
        // `tests/ancestor_retarget_warning.rs`, which can actually capture
        // stderr.
        let same = PathBuf::from("/proj");
        warn_ancestor_index_retarget(&same, &same);
    }

    #[test]
    fn normalize_lexical_leading_parentdir_is_preserved() {
        assert_eq!(
            normalize_lexical(Path::new("../a/b")),
            PathBuf::from("../a/b")
        );
    }

    #[test]
    fn normalize_lexical_empty_becomes_curdir() {
        assert_eq!(normalize_lexical(Path::new("")), PathBuf::from("."));
        assert_eq!(normalize_lexical(Path::new(".")), PathBuf::from("."));
    }

    #[test]
    fn absolute_path_joins_relative_onto_cwd() {
        let out = absolute_path("some/rel");
        assert!(out.is_absolute());
        assert!(out.ends_with("some/rel"));
    }

    /// A given path that starts with two separators and names no share is
    /// refused with the MCP network-path refusal on Windows, and made absolute
    /// as before everywhere else; any other path is made absolute as before.
    #[test]
    fn given_path_refuses_only_a_two_separator_spelling_with_no_share_on_windows() {
        for spelling in [r"\\server\", r"\\server", "//server//share/proj", r"\\"] {
            let given = given_path(spelling);
            if cfg!(windows) {
                let error = given.expect_err(spelling).to_string();
                assert_eq!(
                    error,
                    format!("Refusing to operate on a network or device path: {spelling}")
                );
            } else {
                assert_eq!(given.unwrap(), absolute_path(spelling), "{spelling}");
            }
        }
        let mut others = vec![".", "some/rel", "/proj"];
        if cfg!(windows) {
            others.extend([r"\\?\C:\proj", r"\\.\C:\proj", r"C:\proj", r"\proj"]);
        }
        for spelling in others {
            assert_eq!(
                given_path(spelling).unwrap(),
                absolute_path(spelling),
                "{spelling}"
            );
        }
    }

    #[test]
    fn should_run_serve_services_requires_an_existing_index_root_in_cli_tests() {
        let dir = tmp("serve-svc");
        assert!(!should_run_serve_services(true, &dir));
        assert!(!should_run_serve_services(false, &dir));
        fs::create_dir(dir.join(".codegraph")).unwrap();
        assert!(should_run_serve_services(true, &dir));
        assert!(should_run_serve_services(false, &dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn godot_honesty_empty_has_no_signal_and_null_json() {
        let s = GodotHonestySummary::default();
        assert!(!s.has_signal());
        assert!(!s.is_dynamically_reachable());
        assert_eq!(s.reachability_sources(), "");
        assert_eq!(s.as_json(), serde_json::Value::Null);
    }

    #[test]
    fn godot_honesty_scene_and_autoload_sources() {
        let s = GodotHonestySummary {
            reached_via_scene: true,
            reached_via_autoload: true,
            dynamic_unresolved: vec!["call_deferred".to_string()],
        };
        assert!(s.has_signal());
        assert!(s.is_dynamically_reachable());
        assert_eq!(s.reachability_sources(), "signal/get_node/group/autoload");
        let j = s.as_json();
        assert_eq!(j["dynamicallyReachable"], serde_json::json!(true));
        assert_eq!(j["reachedViaScene"], serde_json::json!(true));
        assert_eq!(j["reachedViaAutoload"], serde_json::json!(true));
        assert_eq!(j["dynamicUnresolved"], serde_json::json!(["call_deferred"]));
    }

    #[test]
    fn godot_honesty_only_unresolved_has_signal_but_not_reachable() {
        let s = GodotHonestySummary {
            reached_via_scene: false,
            reached_via_autoload: false,
            dynamic_unresolved: vec!["x".to_string()],
        };
        assert!(s.has_signal());
        assert!(!s.is_dynamically_reachable());
        assert_eq!(s.reachability_sources(), "");
        assert_ne!(s.as_json(), serde_json::Value::Null);
    }

    #[test]
    fn node_summary_from_node_copies_key_fields() {
        let s = NodeSummary::from(&node("frobnicate"));
        assert_eq!(s.name, "frobnicate");
        assert_eq!(s.kind, NodeKind::Function);
        assert_eq!(s.file_path, "a.rs");
        assert_eq!(s.start_line, 1);
    }

    #[test]
    fn generate_completion_bytes_are_non_empty_for_bash() {
        let bytes = generate_completion_bytes(clap_complete::Shell::Bash).unwrap();
        assert!(!bytes.is_empty());
        assert!(String::from_utf8_lossy(&bytes).contains("codegraph"));
    }

    #[test]
    fn env_path_none_for_empty_or_unset_some_for_value() {
        let mut env = crate::test_env::env_guard();
        let key = "CODEGRAPH_TEST_ENV_PATH_UNSET_XYZ";
        env.remove(key);
        assert_eq!(env_path(key), None);
        env.set(key, "");
        assert_eq!(env_path(key), None);
        env.set(key, "/some/where");
        assert_eq!(env_path(key), Some(PathBuf::from("/some/where")));
    }
}

#[cfg(test)]
mod formatter_and_env_tests {
    use super::*;
    use crate::test_env::env_guard;
    use codegraph_core::types::{FileRecord, Language, NodeKind};

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "cg-cli-fmt-{tag}-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn summary(name: &str, kind: NodeKind, file: &str, line: i64) -> NodeSummary {
        NodeSummary {
            name: name.to_string(),
            kind,
            file_path: file.to_string(),
            start_line: line,
        }
    }

    fn file_record(path: &str, language: Language, node_count: i64) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: "hash".to_string(),
            language,
            size: 100,
            modified_at: 0,
            indexed_at: 0,
            node_count,
            errors: Vec::new(),
            generated: false,
        }
    }

    #[test]
    fn codegraph_dir_and_db_path_default_layout() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_DIR");
        let proj = tmp("default-layout");
        let canonical = proj.canonicalize().unwrap();
        assert_eq!(codegraph_dir(&proj).unwrap(), canonical.join(".codegraph"));
        assert_eq!(
            db_path(&proj).unwrap(),
            canonical.join(".codegraph/codegraph.db")
        );
        env.assert_intact();
        let _ = fs::remove_dir_all(&proj);
    }

    #[test]
    fn file_output_from_file_record_copies_fields() {
        let fr = file_record("src/x.rs", Language::Rust, 4);
        let out = FileOutput::from(&fr);
        assert_eq!(out.path, "src/x.rs");
        assert_eq!(out.node_count, 4);
        assert_eq!(out.size, 100);
        let json = serde_json::to_string(&out).unwrap();
        assert!(json.contains("\"nodeCount\":4"));
    }

    #[test]
    fn search_output_from_search_result_serializes_score() {
        let n = Node {
            id: "function:q".to_string(),
            kind: NodeKind::Function,
            name: "q".to_string(),
            qualified_name: "q".to_string(),
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 2,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let sr = SearchResult {
            node: n,
            score: 0.75,
        };
        let out = SearchOutput::from(&sr);
        assert_eq!(out.score, 0.75);
        assert_eq!(out.node.name, "q");
        let json = serde_json::to_string(&out).unwrap();
        assert!(json.contains("\"score\":0.75"));
    }

    #[test]
    fn search_human_result_line_has_no_percentage() {
        // #1045: the raw FTS score is not a percentage; multiplying by 100 emits
        // nonsensical values like "12042%". Results are already best-match-first,
        // so the human-readable line must NOT print any percentage at all.
        let n = query_test_node("myFunc");
        let sr = SearchResult {
            node: n,
            score: 120.42,
        };
        let line = format_search_result_line(&sr);
        assert!(
            !line.contains('%'),
            "human query output must not contain a percentage: {line:?}"
        );
        assert!(
            line.contains(&NodeKind::Function.to_string()),
            "kind must be shown: {line:?}"
        );
        assert!(line.contains("myFunc"), "name must be shown: {line:?}");
    }

    #[test]
    fn search_human_result_line_pads_the_kind_to_twelve_columns() {
        // Upstream prints `kind.padEnd(12) + name`; the kind must not run into the name.
        let sr = SearchResult {
            node: query_test_node("myFunc"),
            score: 1.0,
        };
        assert_eq!(format_search_result_line(&sr), "function    myFunc");
    }

    #[test]
    fn query_json_output_still_carries_raw_score() {
        // #1045: the percentage is dropped from the HUMAN output only. The
        // machine-readable --json output keeps the raw score for
        // sorting/thresholding, exactly as upstream does.
        let n = query_test_node("myFunc");
        let sr = SearchResult {
            node: n,
            score: 120.42,
        };
        let out = SearchOutput::from(&sr);
        let json = serde_json::to_string(&out).unwrap();
        assert!(
            json.contains("\"score\":120.42"),
            "json must retain the raw score: {json}"
        );
    }

    fn query_test_node(name: &str) -> Node {
        Node {
            id: format!("function:{name}"),
            kind: NodeKind::Function,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "src/a.rs".to_string(),
            language: Language::Rust,
            start_line: 42,
            end_line: 43,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    #[test]
    fn print_index_result_covers_all_four_branches() {
        print_index_result(&IndexSummary {
            files_indexed: 5,
            files_skipped: 2,
            files_errored: 0,
            files_skipped_unsupported: 0,
            top_unsupported_extensions: Vec::new(),
            nodes_created: 10,
            edges_created: 3,
            duration_ms: 1200,
            warnings: vec!["a.cpp: parse produced no symbols (tree has errors)".to_string()],
            unreadable: Vec::new(),
        });
        print_index_result(&IndexSummary {
            files_indexed: 0,
            files_skipped: 0,
            files_errored: 4,
            files_skipped_unsupported: 0,
            top_unsupported_extensions: Vec::new(),
            nodes_created: 0,
            edges_created: 0,
            duration_ms: 5,
            warnings: Vec::new(),
            unreadable: Vec::new(),
        });
        print_index_result(&IndexSummary {
            files_indexed: 0,
            files_skipped: 0,
            files_errored: 0,
            files_skipped_unsupported: 3,
            top_unsupported_extensions: vec![(".move".to_string(), 3)],
            nodes_created: 0,
            edges_created: 0,
            duration_ms: 5,
            warnings: Vec::new(),
            unreadable: Vec::new(),
        });
        print_index_result(&IndexSummary {
            files_indexed: 0,
            files_skipped: 0,
            files_errored: 0,
            files_skipped_unsupported: 0,
            top_unsupported_extensions: Vec::new(),
            nodes_created: 0,
            edges_created: 0,
            duration_ms: 5,
            warnings: Vec::new(),
            unreadable: Vec::new(),
        });
    }

    #[test]
    fn print_related_empty_and_nonempty_paths() {
        print_related("Callers", "foo", &[]);
        let nodes = vec![summary("foo", NodeKind::Function, "a.rs", 1)];
        print_related("Callers", "foo", &nodes);
    }

    #[test]
    fn print_by_file_groups_and_sorts() {
        let nodes = vec![
            summary("b", NodeKind::Function, "z.rs", 2),
            summary("a", NodeKind::Function, "a.rs", 1),
        ];
        print_by_file(&nodes);
    }

    #[test]
    fn print_files_flat_grouped_tree_smoke() {
        let files = vec![
            file_record("src/a.rs", Language::Rust, 3),
            file_record("src/sub/b.gd", Language::Gdscript, 1),
        ];
        print_files_flat(&files);
        print_files_grouped(&files);
        print_files_tree(&files, None);
        print_files_tree(&files, Some(1));
    }

    #[test]
    fn print_audit_and_verify_plan_smoke() {
        use codegraph_graph::graph::{AffectedRef, DanglingRef, OrphanResource, ResourceImpact};
        print_audit_orphans(&[]);
        print_audit_orphans(&[OrphanResource {
            file_path: "x.tres".to_string(),
            reason: "unused".to_string(),
            confidence: "high".to_string(),
            note: Some("maybe dynamic".to_string()),
        }]);
        print_audit_dangling(&[]);
        print_audit_dangling(&[DanglingRef {
            from_file: "a.tscn".to_string(),
            target_path: "missing.png".to_string(),
            line: 3,
            kind: "ext_resource".to_string(),
        }]);
        let empty = ResourceImpact {
            changed: "a.gd".to_string(),
            affected: Vec::new(),
        };
        print_audit_impact(&empty);
        let impact = ResourceImpact {
            changed: "a.gd".to_string(),
            affected: vec![
                AffectedRef {
                    from_file: "b.tscn".to_string(),
                    line: 2,
                    edge_kind: "instantiates".to_string(),
                    target: "a.gd".to_string(),
                    edge_subkind: Some("scene_instance".to_string()),
                },
                AffectedRef {
                    from_file: "c.gd".to_string(),
                    line: 4,
                    edge_kind: "calls".to_string(),
                    target: "a.gd".to_string(),
                    edge_subkind: None,
                },
            ],
        };
        print_audit_impact(&impact);
        print_verify_plan(&verify_plan_view(&impact));
    }

    #[test]
    fn godot_honesty_print_cli_smoke() {
        let s = GodotHonestySummary {
            reached_via_scene: true,
            dynamic_unresolved: vec!["emit_signal".to_string()],
            ..Default::default()
        };
        s.print_cli(true);
        s.print_cli(false);
    }

    #[test]
    fn print_json_helpers_emit_valid_json() {
        print_json(&json!({ "a": 1 })).unwrap();
        print_json_pretty(&json!({ "b": [1, 2] })).unwrap();
    }

    #[test]
    fn home_dir_resolves_from_home_then_userprofile_then_errors() {
        let mut env = env_guard();
        env.set("HOME", "/home/tester");
        assert_eq!(home_dir().unwrap(), PathBuf::from("/home/tester"));
        env.remove("HOME");
        env.remove("USERPROFILE");
        assert!(home_dir().is_err());
    }

    #[test]
    fn completion_target_paths_per_shell() {
        let mut env = env_guard();
        env.set("HOME", "/h");
        env.remove("XDG_DATA_HOME");
        env.remove("LOCALAPPDATA");

        assert_eq!(
            completion_target(Shell::Bash).unwrap(),
            PathBuf::from("/h/.local/share/bash-completion/completions/codegraph")
        );
        assert_eq!(
            completion_target(Shell::Zsh).unwrap(),
            PathBuf::from("/h/.zfunc/_codegraph")
        );
        assert_eq!(
            completion_target(Shell::Fish).unwrap(),
            PathBuf::from("/h/.config/fish/completions/codegraph.fish")
        );
        assert_eq!(
            completion_target(Shell::PowerShell).unwrap(),
            PathBuf::from("/h/.local/share/codegraph/completion.ps1")
        );
        assert_eq!(
            completion_target(Shell::Elvish).unwrap(),
            PathBuf::from("/h/.config/codegraph/completion.elv")
        );
        env.set("XDG_DATA_HOME", "/xdg");
        assert_eq!(
            completion_target(Shell::Bash).unwrap(),
            PathBuf::from("/xdg/bash-completion/completions/codegraph")
        );
    }

    #[test]
    fn powershell_profile_path_override_then_userprofile_then_error() {
        let mut env = env_guard();

        env.set("CODEGRAPH_PS_PROFILE", "/custom/profile.ps1");
        assert_eq!(
            powershell_profile_path().unwrap(),
            PathBuf::from("/custom/profile.ps1")
        );
        env.remove("CODEGRAPH_PS_PROFILE");
        env.set("USERPROFILE", "/up");
        assert_eq!(
            powershell_profile_path().unwrap(),
            PathBuf::from("/up/Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1")
        );
        env.remove("USERPROFILE");
        env.remove("HOME");
        assert!(powershell_profile_path().is_err());
    }

    #[test]
    fn write_completion_file_creates_parent_and_writes() {
        let dir = tmp("wcf");
        let target = dir.join("nested/deep/codegraph");
        write_completion_file(&target, b"# completion").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "# completion");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_dot_source_once_is_idempotent() {
        let dir = tmp("ads");
        let profile = dir.join("profile.ps1");
        let script = dir.join("completion.ps1");
        assert!(append_dot_source_once(&profile, &script).unwrap());
        assert!(!append_dot_source_once(&profile, &script).unwrap());
        let body = fs::read_to_string(&profile).unwrap();
        let line = format!(". \"{}\"", script.display());
        assert_eq!(body.lines().filter(|l| l.trim() == line).count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_log_path_lands_under_registry_dir() {
        let mut env = env_guard();
        let dir = tmp("httplog");
        env.set("CODEGRAPH_HTTP_REGISTRY_DIR", &dir);
        let p = http_log_path("127.0.0.1:8111");
        assert!(p.starts_with(&dir));
        assert!(p.extension().is_some_and(|e| e == "log"));
        env.assert_intact();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn print_http_table_empty_and_nonempty() {
        use codegraph_daemon::http_registry::{HttpMode, HttpServerInfo};
        print_http_table(&[]);
        print_http_table(&[HttpServerInfo {
            pid: 4242,
            addr: "127.0.0.1:8111".to_string(),
            mode: HttpMode::Global,
            project: Some("/a/very/long/project/path/that/exceeds/the/column/width".to_string()),
            started_at: 1_700_000_000_000,
            version: VERSION.to_string(),
            log_file: Some("/tmp/x.log".to_string()),
            boot_id: None,
            start_ticks: None,
        }]);
    }

    #[test]
    fn print_http_conflict_and_note_others_isolated() {
        use codegraph_daemon::http_registry::{HttpMode, HttpServerInfo};
        let info = HttpServerInfo {
            pid: 99,
            addr: "127.0.0.1:9999".to_string(),
            mode: HttpMode::Pinned,
            project: Some("/proj".to_string()),
            started_at: 1_700_000_000_000,
            version: VERSION.to_string(),
            log_file: Some("/tmp/y.log".to_string()),
            boot_id: None,
            start_ticks: None,
        };
        print_http_conflict(&info);
        let mut env = env_guard();
        let dir = tmp("noteothers");
        env.set("CODEGRAPH_HTTP_REGISTRY_DIR", &dir);
        note_other_running_servers("127.0.0.1:1234");
        env.assert_intact();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_stop_says_why_it_sent_no_signal_and_how_to_stop_by_hand() {
        use codegraph_daemon::http_registry::{HttpMode, HttpServerInfo, NotServer};
        let info = HttpServerInfo {
            pid: 4321,
            addr: "127.0.0.1:9998".to_string(),
            mode: HttpMode::Global,
            project: None,
            started_at: 1_700_000_000_000,
            version: VERSION.to_string(),
            log_file: None,
            boot_id: None,
            start_ticks: None,
        };
        let runs = Some("sleep 300".to_string());
        let other = http_not_server_message(&info, &NotServer::OtherProgram { runs });
        assert!(
            other
                .starts_with("Process 4321 runs `sleep 300`, which is not a CodeGraph HTTP server")
                && other.contains("no signal")
                && other.contains("Removed the stale registry entry for 127.0.0.1:9998"),
            "{other}"
        );
        let unnamed = http_not_server_message(&info, &NotServer::OtherProgram { runs: None });
        assert!(
            unnamed.starts_with("Process 4321 is not a CodeGraph HTTP server"),
            "{unnamed}"
        );
        let started_at = 1_700_000_100_000;
        let later = http_not_server_message(&info, &NotServer::StartedLater { started_at });
        assert!(
            later.contains(&format_started_at(started_at))
                && later.contains(&format_started_at(info.started_at))
                && later.contains("it is not that server")
                && later.contains("Removed the stale registry entry"),
            "{later}"
        );

        let mut env = env_guard();
        let dir = tmp("httpunknown");
        env.set("CODEGRAPH_HTTP_REGISTRY_DIR", &dir);
        let unknown = http_unknown_holder_message(&info);
        let stop = if cfg!(windows) {
            "`taskkill /PID 4321 /F`"
        } else {
            "`kill 4321`"
        };
        let entry = codegraph_daemon::http_registry::registry_file(&dir, &info.addr);
        assert!(
            unknown.contains("what process 4321 runs")
                && unknown.contains("entry for 127.0.0.1:9998 was kept")
                && unknown.contains(stop)
                && unknown.contains(&entry.display().to_string()),
            "{unknown}"
        );
        env.assert_intact();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_http_detach_internal_reads_env_marker() {
        let mut env = env_guard();
        let key = codegraph_daemon::CODEGRAPH_HTTP_DETACH_INTERNAL;
        env.remove(key);
        assert!(!is_http_detach_internal());
        env.set(key, "1");
        assert!(is_http_detach_internal());
    }

    #[test]
    fn generate_completion_bytes_nonempty_for_each_shell() {
        for shell in [
            Shell::Bash,
            Shell::Zsh,
            Shell::Fish,
            Shell::PowerShell,
            Shell::Elvish,
        ] {
            let bytes = generate_completion_bytes(shell).unwrap();
            assert!(bytes.len() > 100);
            assert!(String::from_utf8_lossy(&bytes).contains("codegraph"));
        }
    }

    #[test]
    fn install_completions_writes_zsh_fish_elvish_into_home() {
        let mut env = env_guard();
        let dir = tmp("install-comp");
        env.set("HOME", &dir);
        env.remove("XDG_DATA_HOME");

        // Every step re-asserts the guarded env BEFORE writing, so a stolen
        // HOME fails here instead of installing into the real home directory.
        env.assert_intact();
        install_completions(Shell::Zsh).unwrap();
        assert!(dir.join(".zfunc/_codegraph").is_file());

        env.assert_intact();
        install_completions(Shell::Fish).unwrap();
        assert!(
            dir.join(".config/fish/completions/codegraph.fish")
                .is_file()
        );

        env.assert_intact();
        install_completions(Shell::Elvish).unwrap();
        let elv = dir.join(".config/codegraph/completion.elv");
        assert!(elv.is_file());
        assert!(fs::read_to_string(&elv).unwrap().contains("codegraph"));

        env.assert_intact();
        install_completions(Shell::Bash).unwrap();
        assert!(
            dir.join(".local/share/bash-completion/completions/codegraph")
                .is_file()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_completions_powershell_writes_script_and_dot_sources_profile() {
        let mut env = env_guard();
        let dir = tmp("install-ps");
        let profile = dir.join("profile.ps1");
        env.set("LOCALAPPDATA", &dir);
        env.set("CODEGRAPH_PS_PROFILE", &profile);

        env.assert_intact();
        install_completions(Shell::PowerShell).unwrap();
        let script = dir.join("codegraph/completion.ps1");
        assert!(script.is_file());
        env.assert_intact();
        install_completions(Shell::PowerShell).unwrap();
        let line = format!(". \"{}\"", script.display());
        let body = fs::read_to_string(&profile).unwrap();
        assert_eq!(body.lines().filter(|l| l.trim() == line).count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
