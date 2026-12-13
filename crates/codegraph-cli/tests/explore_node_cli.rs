//! CLI integration tests for the `explore` and `node` subcommands, which reuse
//! the MCP `codegraph_explore` / `codegraph_node` engine.
//!
//! Drives the real `codegraph` binary against the committed mini fixture
//! (`crates/codegraph-bench/fixtures/mini`) in a private temp project.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph-cli is under crates/")
        .to_path_buf()
}

fn mini_fixture() -> PathBuf {
    workspace_root().join("crates/codegraph-bench/fixtures/mini")
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-cli-en-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

struct Run {
    stdout: String,
    stderr: String,
    ok: bool,
}

fn run_in(cwd: &Path, args: &[&str]) -> Run {
    let output = Command::new(bin())
        .args(args)
        .current_dir(cwd)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .output()
        .expect("run codegraph binary");
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        ok: output.status.success(),
    }
}

fn indexed_project(dir: &TestDir) -> PathBuf {
    let project = dir.path().join("mini");
    copy_tree(&mini_fixture(), &project);
    let p = project.to_str().unwrap();
    let run = run_in(dir.path(), &["init", p]);
    assert!(run.ok, "init failed: {} {}", run.stdout, run.stderr);
    project
}

#[test]
fn help_lists_explore_and_node_subcommands() {
    let dir = TestDir::new("help");
    let run = run_in(dir.path(), &["--help"]);
    assert!(run.ok, "--help must succeed: {}", run.stderr);
    assert!(
        run.stdout.contains("explore"),
        "top-level --help must list `explore`: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("node"),
        "top-level --help must list `node`: {}",
        run.stdout
    );

    // Neither subcommand may report `unrecognized subcommand`.
    let eh = run_in(dir.path(), &["explore", "--help"]);
    assert!(eh.ok, "explore --help must succeed: {}", eh.stderr);
    assert!(
        !eh.stderr.contains("unrecognized subcommand"),
        "explore must be a real subcommand: {}",
        eh.stderr
    );
    let nh = run_in(dir.path(), &["node", "--help"]);
    assert!(nh.ok, "node --help must succeed: {}", nh.stderr);
    assert!(
        !nh.stderr.contains("unrecognized subcommand"),
        "node must be a real subcommand: {}",
        nh.stderr
    );
    assert!(
        nh.stdout.contains("exact node ID"),
        "node help must advertise search-result IDs: {}",
        nh.stdout
    );

    let sh = run_in(dir.path(), &["search", "--help"]);
    assert!(sh.ok, "search --help must succeed: {}", sh.stderr);
    assert!(
        sh.stdout.contains("-p/--path") && sh.stdout.contains("positional"),
        "query help must distinguish the project path option: {}",
        sh.stdout
    );

    let status_help = run_in(dir.path(), &["status", "--help"]);
    assert!(
        status_help.ok,
        "status --help must succeed: {}",
        status_help.stderr
    );
    assert!(
        status_help.stdout.contains("optional positional"),
        "lifecycle help must identify its positional path: {}",
        status_help.stdout
    );
}

#[cfg(unix)]
#[test]
fn init_survives_a_one_mib_launcher_stack() {
    let dir = TestDir::new("small-launcher-stack");
    let project = dir.path().join("mini");
    copy_tree(&mini_fixture(), &project);

    let output = Command::new("sh")
        .arg("-c")
        .arg("ulimit -s 1024; exec \"$1\" init \"$2\"")
        .arg("codegraph-small-stack")
        .arg(bin())
        .arg(&project)
        .current_dir(dir.path())
        .env("CODEGRAPH_NO_DAEMON", "1")
        .output()
        .expect("run codegraph with a one MiB launcher stack");

    assert!(
        output.status.success(),
        "init must not depend on the platform main-thread stack size: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn explore_returns_nonempty_structured_output() {
    let dir = TestDir::new("explore");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    let run = run_in(dir.path(), &["explore", "Counter", "-p", p]);
    assert!(run.ok, "explore must succeed: {}", run.stderr);
    // A query naming one symbol gets that symbol's own answer (upstream
    // #3407): its definition, then what depends on it.
    assert!(
        run.stdout
            .starts_with("**`Counter`** (class) — defined at `src/math.ts:5`"),
        "explore output must open with the definition: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("**Instantiated by**"),
        "explore output must list what depends on it: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("Counter"),
        "explore output must mention the queried symbol: {}",
        run.stdout
    );
}

#[test]
fn explore_json_envelope_is_valid() {
    let dir = TestDir::new("explore-json");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    let run = run_in(dir.path(), &["explore", "Counter", "-p", p, "--json"]);
    assert!(run.ok, "explore --json must succeed: {}", run.stderr);
    let v: serde_json::Value = serde_json::from_str(&run.stdout).expect("explore emits JSON");
    assert_eq!(v["command"], serde_json::json!("explore"));
    assert_eq!(v["isError"], serde_json::json!(false));
    assert!(
        v["output"].as_str().unwrap().contains("— defined at"),
        "explore JSON output must carry the rendered text: {}",
        run.stdout
    );
}

#[test]
fn node_symbol_returns_source_and_trail() {
    let dir = TestDir::new("node-symbol");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    let run = run_in(dir.path(), &["node", "Counter", "-p", p]);
    assert!(run.ok, "node <symbol> must succeed: {}", run.stderr);
    assert!(
        run.stdout.contains("Counter"),
        "node output must name the symbol: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("Location:"),
        "node symbol output must carry the location line: {}",
        run.stdout
    );
}

#[test]
fn search_json_node_id_round_trips_through_node() {
    let dir = TestDir::new("node-id");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    let search = run_in(
        dir.path(),
        &["search", "Counter", "-p", p, "--json", "--strict"],
    );
    assert!(search.ok, "search --json must succeed: {}", search.stderr);
    let results: serde_json::Value =
        serde_json::from_str(&search.stdout).expect("search emits JSON");
    let id = results[0]["node"]["id"]
        .as_str()
        .expect("search result carries node.id");

    let node = run_in(dir.path(), &["node", id, "-p", p, "--strict"]);
    assert!(
        node.ok,
        "node <search-result-id> must succeed: {}",
        node.stderr
    );
    assert!(
        node.stdout.contains("## Counter (class)"),
        "node ID must render the named target, not the opaque ID: {}",
        node.stdout
    );
    assert!(
        node.stdout.contains("src/math.ts"),
        "node ID must preserve the target location: {}",
        node.stdout
    );
}

#[test]
fn node_file_returns_numbered_source() {
    let dir = TestDir::new("node-file");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    let run = run_in(dir.path(), &["node", "src/math.ts", "-p", p]);
    assert!(run.ok, "node <file> must succeed: {}", run.stderr);
    assert!(
        run.stdout.contains("src/math.ts"),
        "node file output must name the file: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("export function add"),
        "node file output must include the verbatim source: {}",
        run.stdout
    );
}

#[test]
fn node_file_accepts_pasted_line_and_range_selectors() {
    let dir = TestDir::new("node-file-ranges");
    let project = indexed_project(&dir);
    let p = project.to_str().unwrap();

    // Full paths exercise file mode directly; basenames also prove the CLI does
    // not misroute a line-suffixed indexed file to symbol lookup.
    for target in [
        "src/math.ts:5-6",
        "math.ts:5-6",
        "src/math.ts#L5-L6",
        "math.ts#L5-6",
    ] {
        let run = run_in(dir.path(), &["node", target, "-p", p]);
        assert!(run.ok, "node {target} must succeed: {}", run.stderr);
        assert!(
            run.stdout.contains("5\texport class Counter {")
                && run.stdout.contains("6\t  private value = 0;"),
            "node {target} must render the inclusive requested range: {}",
            run.stdout
        );
        assert!(
            !run.stdout.contains("4\t") && !run.stdout.contains("7\t"),
            "node {target} must not leak adjacent lines: {}",
            run.stdout
        );
    }

    let pointer = run_in(dir.path(), &["node", "math.ts:8", "-p", p]);
    assert!(
        pointer.ok,
        "single-line pointer must succeed: {}",
        pointer.stderr
    );
    assert!(
        pointer
            .stdout
            .contains("8\t  increment(step: number = 1): number {")
            && !pointer.stdout.contains("7\t"),
        "a single-line suffix must start the read at that line: {}",
        pointer.stdout
    );
}
