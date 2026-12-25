//! A deprioritize rule in the project's `config.toml` that globset cannot
//! compile, whose braces nest so deep that globset would overflow the stack
//! building it, or so long that compiling it would take memory without bound,
//! is ignored with a warning, and `codegraph search`, which loads the rules on
//! every run, still answers.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon, no watcher and none of the switches a developer's shell may set
//! that change which configuration is read or how much is logged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// What the log says for each glob or rule it leaves out.
const IGNORED: &str = "ignoring invalid deprioritize glob";

/// What that line adds for a rule left out for its length.
const TOO_LONG: &str = "rule longer than 4096 bytes";

/// Braces nested 90 deep that hold two elements and a comma on every level:
/// the glob parses, and its regex nests too deeply to compile.
fn uncompilable_rule() -> String {
    format!("{}a{}", "{a,b".repeat(90), "}".repeat(90))
}

/// Braces nested 30,000 deep with a comma on every level, 120,001 bytes:
/// globset builds the regex of a glob by recursion, one level per level of
/// braces, so building this one overflows the stack of the CLI thread of a
/// test build, which ends the process.
fn deeply_nested_rule() -> String {
    format!("{}a{}", "{a,".repeat(30_000), "}".repeat(30_000))
}

/// A literal path of 5,000 two-byte characters, 10,002 bytes. globset matches
/// a literal path and what is under it with an automaton whose size grows
/// with the literal's length and the number of different bytes in it.
fn long_rule() -> String {
    format!("a/{}", "é".repeat(5_000))
}

/// The mini fixture's source, indexed, in a scratch directory of its own whose
/// project `config.toml` holds one deprioritize rule.
struct Fixture {
    base: PathBuf,
    project: String,
}

impl Fixture {
    fn with_rule(rule: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-deprioritize-rules-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        let fixture = Self {
            project: project.to_str().expect("a UTF-8 temp path").to_string(),
            base,
        };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        copy_tree(&mini_fixture(), &project);
        let init = fixture.run(&["init", &fixture.project]);
        assert!(init.status.success(), "init: {}", describe(&init));

        // A rule holding a `"` or a `\` would need escaping in TOML.
        assert!(!rule.contains(['"', '\\']));
        let paths = IndexPaths::resolve(&project, None).expect("the project's index paths");
        fs::write(
            paths.config_toml(),
            format!(
                "[app]\nname = \"deprioritize-rules\"\n\n[indexing]\ndeprioritize = [\"{rule}\"]\n"
            ),
        )
        .unwrap();
        fixture
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher. Without `APP_CONFIG` the project's own
    /// `config.toml` is read, without `CODEGRAPH_DIR` the index is the one
    /// `init` built, and without `CODEGRAPH_DEBUG` and `RUST_LOG` the log
    /// level is the default `info`, which writes warnings to stderr.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `search add` ends well, lists `add` from `src/math.ts` and logs that
    /// it left the rule out, on a line that also says `why` when given.
    #[track_caller]
    fn assert_search_answers(&self, why: Option<&str>) {
        let search = self.run(&["search", "add", "-p", &self.project]);
        assert!(search.status.success(), "search: {}", describe(&search));
        let stdout = String::from_utf8_lossy(&search.stdout);
        assert!(
            stdout.contains("src/math.ts:1"),
            "search: {}",
            describe(&search)
        );
        let stderr = String::from_utf8_lossy(&search.stderr);
        if let Some(why) = why {
            assert!(
                stderr
                    .lines()
                    .any(|line| line.contains(IGNORED) && line.contains(why)),
                "search logs {IGNORED:?} with {why:?}: {}",
                describe(&search)
            );
        }
        assert!(stderr.contains(IGNORED), "search: {}", describe(&search));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn mini_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("codegraph-cli is under crates/")
        .join("codegraph-bench/fixtures/mini")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&source, &target);
        } else {
            fs::copy(&source, &target).unwrap();
        }
    }
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

#[test]
fn a_rule_globset_cannot_compile_is_ignored_with_a_warning() {
    Fixture::with_rule(&uncompilable_rule()).assert_search_answers(None);
}

#[test]
fn a_rule_too_deeply_nested_for_globset_to_build_is_ignored_with_a_warning() {
    Fixture::with_rule(&deeply_nested_rule()).assert_search_answers(None);
}

#[test]
fn a_rule_too_long_to_match_in_bounded_memory_is_ignored_with_a_warning() {
    Fixture::with_rule(&long_rule()).assert_search_answers(Some(TOO_LONG));
}
