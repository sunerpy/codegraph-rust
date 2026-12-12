//! CLI integration tests for the `files` subcommand's `--filter` (path prefix)
//! and `--language` filters, plus the symbol-count display reconciliation (P2):
//! `.tscn`/`.tres` files must show their live `nodes`-table count, not a stale 0.
//!
//! Drives the real `codegraph` binary against the committed
//! `tests/fixtures/godot_audit/` project.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/godot_audit")
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-cli-files-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn cli(args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .output()
        .expect("run codegraph binary");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

fn indexed_project(label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("godot_audit");
    copy_tree(&fixture(), &project);
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    let (out, err, ok) = cli(&["index", "--force", p]);
    assert!(ok, "index --force failed: stdout={out} stderr={err}");
    (dir, project)
}

fn files_json(p: &str, extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["files", "-p", p, "--json"];
    args.extend_from_slice(extra);
    let (stdout, err, ok) = cli(&args);
    assert!(ok, "files failed: stderr={err}");
    serde_json::from_str(&stdout).expect("files emits valid JSON")
}

fn paths_of(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .expect("files array")
        .iter()
        .map(|f| f["path"].as_str().expect("path").to_string())
        .collect()
}

#[test]
fn language_filter_keeps_only_matching_gdscript() {
    // Given the indexed godot_audit fixture,
    let (_dir, project) = indexed_project("lang-gd");
    let p = project.to_str().unwrap();
    // When files runs with --language gdscript,
    let value = files_json(p, &["--language", "gdscript"]);
    // Then only .gd files remain.
    let paths = paths_of(&value);
    assert!(
        !paths.is_empty() && paths.iter().all(|path| path.ends_with(".gd")),
        "expected only .gd files, got: {paths:?}"
    );
}

#[test]
fn language_filter_keeps_only_matching_godot_resource() {
    // Given the indexed fixture,
    let (_dir, project) = indexed_project("lang-tres");
    let p = project.to_str().unwrap();
    // When files runs with --language godot_resource,
    let value = files_json(p, &["--language", "godot_resource"]);
    // Then only .tres files remain.
    let paths = paths_of(&value);
    assert!(
        !paths.is_empty() && paths.iter().all(|path| path.ends_with(".tres")),
        "expected only .tres files, got: {paths:?}"
    );
}

#[test]
fn unknown_language_yields_empty_result_and_no_stderr_hint() {
    // Given the indexed fixture,
    let (_dir, project) = indexed_project("lang-unknown");
    let p = project.to_str().unwrap();
    // When files runs with a language no file uses,
    let (stdout, stderr, ok) = cli(&["files", "-p", p, "--language", "nosuchlang", "--json"]);
    assert!(ok, "files must still succeed: stderr={stderr}");
    // Then the JSON result is empty and no unknown-language hint is printed to
    // stderr (the one-time "logger initialized" line is not a hint).
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        value.as_array().expect("array").is_empty(),
        "unknown language must yield an empty result, got: {value}"
    );
    assert!(
        !stderr.contains("nosuchlang") && !stderr.to_lowercase().contains("language"),
        "unknown language must emit no stderr hint, got: {stderr:?}"
    );
}

#[test]
fn filter_is_a_path_prefix_not_a_language() {
    // Given the indexed fixture with a planted subdir file,
    let (_dir, project) = indexed_project("filter-prefix");
    let sub = project.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::copy(project.join("orphan.tres"), sub.join("nested.tres")).unwrap();
    let p = project.to_str().unwrap();
    let (_o, _e, ok) = cli(&["index", "--force", p]);
    assert!(ok, "reindex failed");
    // When files runs with --filter sub,
    let value = files_json(p, &["--filter", "sub"]);
    // Then only files under sub/ remain (prefix semantics).
    let paths = paths_of(&value);
    assert!(
        !paths.is_empty() && paths.iter().all(|path| path.starts_with("sub/")),
        "expected only files under sub/, got: {paths:?}"
    );
}

#[test]
fn scene_symbol_count_matches_query_not_zero() {
    // Given the indexed fixture whose main.tscn has at least one scene node,
    let (_dir, project) = indexed_project("symbol-count");
    let p = project.to_str().unwrap();
    // When we read main.tscn's displayed symbol count via files --json,
    let value = files_json(p, &[]);
    let scene = value
        .as_array()
        .expect("array")
        .iter()
        .find(|f| f["path"].as_str() == Some("main.tscn"))
        .expect("main.tscn in files output");
    let displayed = scene["nodeCount"].as_i64().expect("nodeCount");
    // Then the displayed count is non-zero — the bug showed 0 for scene files
    // even though the nodes table holds the scene's marker nodes (which query
    // and search also read).
    assert!(
        displayed > 0,
        "main.tscn must show a non-zero symbol count, got {displayed}"
    );
}

// ---------------------------------------------------------------------------
// `files --format package` (upstream #3090, `owning-package.test.ts`) and the
// test-file marks of `files --json` (upstream #1877,
// `cli-files-test-classification.test.ts`).
// ---------------------------------------------------------------------------

/// Write `files` under a fresh project and index it with `init`.
fn project_with(label: &str, files: &[(&str, &str)]) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("proj");
    for (rel, content) in files {
        let path = project.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
    }
    index(&project);
    (dir, project)
}

fn index(project: &Path) {
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
}

/// The stdout of a `files` run that must succeed.
fn files_text(project: &Path, extra: &[&str]) -> String {
    let mut args = vec!["files", "-p", project.to_str().unwrap()];
    args.extend_from_slice(extra);
    let (stdout, stderr, ok) = cli(&args);
    assert!(
        ok,
        "files {extra:?} failed: stdout={stdout} stderr={stderr}"
    );
    stdout
}

/// The files of a monorepo: a member with a `package.json`, one with a
/// `composer.json`, a folder no manifest names, and a root `package.json`
/// that names nothing.
const MONOREPO: &[(&str, &str)] = &[
    ("package.json", "{\"type\":\"module\"}"),
    ("packages/web/package.json", "{\"name\":\"@acme/web\"}"),
    (
        "packages/web/src/app.ts",
        "export function app() { return 1; }\n",
    ),
    ("packages/api/composer.json", "{\"name\":\"acme/api\"}"),
    (
        "packages/api/src/Api.php",
        "<?php\nfunction api() { return 1; }\n",
    ),
    ("tools/x.lua", "local function x() return 1 end\n"),
];

/// The section of `listing` that `heading` opens: its lines up to the next
/// blank line.
fn section<'a>(listing: &'a str, heading: &str) -> Vec<&'a str> {
    let mut lines = listing.lines();
    assert!(
        lines.any(|line| line == heading),
        "no section {heading:?} in:\n{listing}"
    );
    lines.take_while(|line| !line.is_empty()).collect()
}

#[test]
fn files_format_package_groups_by_owning_package_with_the_unowned_last() {
    let (_dir, project) = project_with("package-groups", MONOREPO);
    let listing = files_text(&project, &["--format", "package"]);

    assert!(
        listing.starts_with("\nFiles by Package (3 files, 2 packages):\n\n"),
        "{listing}"
    );
    let headings: Vec<&str> = listing
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(' '))
        .collect();
    assert_eq!(
        headings,
        [
            "Files by Package (3 files, 2 packages):",
            "@acme/web in packages/web (1 file):",
            "acme/api in packages/api (1 file):",
            "no owning package (1 file):",
        ],
        "{listing}"
    );
    let web = section(&listing, "@acme/web in packages/web (1 file):");
    assert_eq!(web.len(), 1, "{listing}");
    assert!(
        web[0].starts_with("  packages/web/src/app.ts (typescript, "),
        "{listing}"
    );
    let api = section(&listing, "acme/api in packages/api (1 file):");
    assert_eq!(api.len(), 1, "{listing}");
    assert!(
        api[0].starts_with("  packages/api/src/Api.php (php, "),
        "{listing}"
    );
    let unowned = section(&listing, "no owning package (1 file):");
    assert_eq!(unowned.len(), 1, "{listing}");
    assert!(unowned[0].starts_with("  tools/x.lua (lua, "), "{listing}");
}

#[test]
fn files_format_package_walks_past_a_manifest_that_names_nothing() {
    let mut files = MONOREPO.to_vec();
    // The `{"type":"module"}` that marks a folder of ES modules. (A build's
    // `dist/` is left out of the index, so this one is `esm/`.)
    files.push(("packages/web/esm/package.json", "{\"type\":\"module\"}"));
    files.push((
        "packages/web/esm/index.js",
        "export function built() { return 1; }\n",
    ));
    let (_dir, project) = project_with("package-nameless", &files);
    let listing = files_text(&project, &["--format", "package"]);

    let web = section(&listing, "@acme/web in packages/web (2 files):");
    assert!(
        web[0].starts_with("  packages/web/esm/index.js (javascript, ")
            && web[1].starts_with("  packages/web/src/app.ts (typescript, "),
        "{listing}"
    );
    assert!(
        listing.contains("Files by Package (4 files, 2 packages):"),
        "{listing}"
    );
}

#[test]
fn files_format_package_reads_an_oversized_or_malformed_manifest_as_naming_nothing() {
    let pad = "x".repeat(1_048_576);
    let huge = format!("{{\"name\":\"huge\",\"pad\":\"{pad}\"}}");
    let mut files = MONOREPO.to_vec();
    files.push(("packages/web/big/package.json", huge.as_str()));
    files.push((
        "packages/web/big/b.ts",
        "export function b() { return 2; }\n",
    ));
    files.push(("packages/api/lib/composer.json", "{ \"name\": "));
    files.push((
        "packages/api/lib/Lib.php",
        "<?php\nfunction lib() { return 1; }\n",
    ));
    let (_dir, project) = project_with("package-bad-manifests", &files);
    let listing = files_text(&project, &["--format", "package"]);

    assert!(!listing.contains("huge"), "{listing}");
    let web = section(&listing, "@acme/web in packages/web (2 files):");
    assert!(
        web[0].starts_with("  packages/web/big/b.ts (typescript, "),
        "{listing}"
    );
    let api = section(&listing, "acme/api in packages/api (2 files):");
    assert!(
        api[0].starts_with("  packages/api/lib/Lib.php (php, "),
        "{listing}"
    );
}

#[test]
fn files_json_is_the_same_with_or_without_format_package() {
    let (_dir, project) = project_with("package-json", MONOREPO);
    let plain = files_text(&project, &["--json"]);
    let package = files_text(&project, &["--json", "--format", "package"]);
    assert_eq!(plain, package);
    let value: serde_json::Value = serde_json::from_str(&plain).expect("files emits JSON");
    assert_eq!(value.as_array().map(Vec::len), Some(3), "{plain}");
}

#[test]
fn files_format_package_prints_the_same_bytes_twice() {
    let (_dir, project) = project_with("package-twice", MONOREPO);
    let first = files_text(&project, &["--format", "package"]);
    let second = files_text(&project, &["--format", "package"]);
    assert_eq!(first, second);
    assert!(first.contains("Files by Package"), "{first}");
}

/// A `package.json` that is a link to a file outside the project is not
/// read: the folder is judged by the manifests above it.
#[cfg(unix)]
#[test]
fn files_format_package_does_not_read_a_manifest_linked_out_of_the_project() {
    let (dir, project) = project_with(
        "package-linked",
        &[
            ("package.json", "{\"name\":\"workspace-root\"}"),
            ("linked/a.ts", "export function a() { return 1; }\n"),
        ],
    );
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("package.json"), "{\"name\":\"from-outside\"}").unwrap();
    std::os::unix::fs::symlink(
        outside.join("package.json"),
        project.join("linked/package.json"),
    )
    .unwrap();
    let listing = files_text(&project, &["--format", "package"]);

    assert!(!listing.contains("from-outside"), "{listing}");
    let root = section(&listing, "workspace-root (1 file):");
    assert!(
        root[0].starts_with("  linked/a.ts (typescript, "),
        "{listing}"
    );
}

/// The same through a directory junction, which Windows follows without a
/// symbolic-link privilege: the scan indexes the file behind it, and the
/// manifest beside that file is not read.
#[cfg(windows)]
#[test]
fn files_format_package_does_not_read_a_manifest_behind_a_junction_out_of_the_project() {
    let dir = TestDir::new("package-junction");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("package.json"),
        "{\"name\":\"workspace-root\"}",
    )
    .unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("package.json"), "{\"name\":\"from-outside\"}").unwrap();
    fs::write(outside.join("a.ts"), "export function a() { return 1; }\n").unwrap();
    let linked = project.join("linked");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&linked)
        .arg(&outside)
        .output()
        .expect("run mklink");
    assert!(status.status.success(), "mklink /J: {status:?}");
    index(&project);
    let listing = files_text(&project, &["--format", "package"]);
    // The junction goes first: removing the project through it would empty
    // the outside folder.
    fs::remove_dir(&linked).unwrap();

    assert!(!listing.contains("from-outside"), "{listing}");
    let root = section(&listing, "workspace-root (1 file):");
    assert!(
        root[0].starts_with("  linked/a.ts (typescript, "),
        "{listing}"
    );
}

/// A source file and its test, as upstream's case has them.
const APP_AND_TEST: &[(&str, &str)] = &[
    ("src/app.ts", "export function app() { return 1; }\n"),
    (
        "src/app.test.ts",
        "import { app } from \"./app\";\napp();\n",
    ),
];

#[test]
fn files_json_marks_test_files_and_the_tests_flags_filter_by_the_mark() {
    let (_dir, project) = project_with("tests-json", APP_AND_TEST);
    let p = project.to_str().unwrap();
    let all = files_json(p, &[]);
    let marks: Vec<(String, serde_json::Value)> = all
        .as_array()
        .expect("files array")
        .iter()
        .map(|file| {
            (
                file["path"].as_str().unwrap().to_string(),
                file["isTest"].clone(),
            )
        })
        .collect();
    assert_eq!(
        marks,
        [
            ("src/app.test.ts".to_string(), serde_json::json!(true)),
            ("src/app.ts".to_string(), serde_json::json!(false)),
        ],
        "{all}"
    );
    assert_eq!(paths_of(&files_json(p, &["--tests"])), ["src/app.test.ts"]);
    assert_eq!(paths_of(&files_json(p, &["--no-tests"])), ["src/app.ts"]);
}

/// `isTest` is added to a `files --json` row; the row's other keys and their
/// values stay as they were.
#[test]
fn files_json_keeps_every_other_key_and_value_of_a_row_beside_is_test() {
    let (_dir, project) = project_with("tests-json-keys", APP_AND_TEST);
    let p = project.to_str().unwrap();
    let all = files_json(p, &[]);
    let row = all
        .as_array()
        .expect("files array")
        .iter()
        .find(|file| file["path"] == "src/app.ts")
        .unwrap_or_else(|| panic!("no src/app.ts row in {all}"));
    let keys: std::collections::BTreeSet<&str> = row
        .as_object()
        .expect("row object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["errors", "isTest", "language", "nodeCount", "path", "size"].into(),
        "{row}"
    );
    let size = fs::metadata(project.join("src/app.ts")).unwrap().len();
    assert_eq!(row["language"], "typescript", "{row}");
    assert_eq!(row["size"], serde_json::json!(size), "{row}");
    assert_eq!(row["errors"], serde_json::json!([]), "{row}");
    assert_eq!(row["nodeCount"], serde_json::json!(2), "{row}");
    assert_eq!(row["isTest"], serde_json::json!(false), "{row}");
    assert_eq!(
        paths_of(&files_json(p, &["--tests", "--no-tests"])),
        ["src/app.ts"]
    );
    assert_eq!(
        paths_of(&files_json(p, &["--no-tests", "--tests"])),
        ["src/app.test.ts"]
    );
}

#[test]
fn files_tests_flags_filter_every_output_format() {
    let (_dir, project) = project_with("tests-formats", APP_AND_TEST);
    for format in ["tree", "flat", "grouped", "package"] {
        let tests = files_text(&project, &["--tests", "--format", format]);
        assert!(
            tests.contains("src/app.test.ts") && !tests.contains("app.ts "),
            "--tests --format {format}:\n{tests}"
        );
        let source = files_text(&project, &["--no-tests", "--format", format]);
        assert!(
            source.contains("src/app.ts ") && !source.contains("app.test.ts"),
            "--no-tests --format {format}:\n{source}"
        );
    }
}

#[test]
fn files_says_so_when_the_tests_filter_leaves_no_files() {
    let (_dir, project) = project_with("tests-none", APP_AND_TEST);
    let listing = files_text(&project, &["--tests", "--filter", "src/app.ts"]);
    assert_eq!(listing, "No files found matching the criteria.\n");
}

#[test]
fn node_marks_a_test_file_in_its_header() {
    let (_dir, project) = project_with("tests-node", APP_AND_TEST);
    let p = project.to_str().unwrap();
    for extra in [&["--symbols-only"][..], &[]] {
        let mut args = vec!["node", "src/app.test.ts", "-p", p];
        args.extend_from_slice(extra);
        let (stdout, stderr, ok) = cli(&args);
        assert!(ok, "node {extra:?} failed: {stderr}");
        assert!(
            stdout.starts_with("**src/app.test.ts** · test file — "),
            "node {extra:?}:\n{stdout}"
        );
        let mut args = vec!["node", "src/app.ts", "-p", p];
        args.extend_from_slice(extra);
        let (stdout, stderr, ok) = cli(&args);
        assert!(ok, "node {extra:?} failed: {stderr}");
        assert!(
            stdout.starts_with("**src/app.ts** — ") && !stdout.contains("test file"),
            "node {extra:?}:\n{stdout}"
        );
    }
}
