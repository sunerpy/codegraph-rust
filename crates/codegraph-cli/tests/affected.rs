//! CLI integration tests for the `affected` subcommand's file-listing output.
//!
//! P3 (Feishu liaison rev15): `affected <file>` counted non-test dependents via
//! `totalDependentsTraversed` but never LISTED them — its only file-listing
//! field, `affectedTests`, held test-file dependents only. These tests lock the
//! additive `affectedFiles` field: the sorted+deduped union of every traversed
//! dependent plus the test files, so `affected` output agrees with
//! `impact`/`audit`. The `affected` command has no `--json` flag; it always
//! emits JSON on stdout.
//!
//! Drives the real `codegraph` binary against the committed
//! `tests/fixtures/godot_audit/` project.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/godot_audit")
}

fn go_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/go_test_convention")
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
            "codegraph-cli-affected-{label}-{}-{}",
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
    indexed_fixture(label, "godot_audit", &fixture())
}

fn indexed_fixture(label: &str, name: &str, src: &Path) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join(name);
    copy_tree(src, &project);
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    let (out, err, ok) = cli(&["index", "--force", p]);
    assert!(ok, "index --force failed: stdout={out} stderr={err}");
    (dir, project)
}

fn affected_json(p: &str, file: &str, extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["affected", file, "-p", p];
    args.extend_from_slice(extra);
    let (stdout, err, ok) = cli(&args);
    assert!(ok, "affected failed: stdout={stdout} stderr={err}");
    // `affected` always emits JSON on stdout (no --json flag); the logger's
    // one-time init line goes to stderr, so stdout is pure JSON.
    serde_json::from_str(&stdout).expect("affected emits valid JSON on stdout")
}

#[test]
fn impact_and_affected_of_main_scene_list_project_godot() {
    // Given the indexed godot_audit fixture, where project.godot declares
    // `run/main_scene="res://main.tscn"` (an untagged main_scene ref).
    let (_dir, project) = indexed_project("main-scene");
    let p = project.to_str().unwrap();

    // When impact runs on the main scene, project.godot is surfaced as a
    // referrer (P2 — the untagged main_scene reverse lane).
    let (impact_out, err, ok) = cli(&["impact", "main.tscn", "-p", p]);
    assert!(ok, "impact failed: stdout={impact_out} stderr={err}");
    assert!(
        impact_out.contains("project.godot"),
        "impact main.tscn must list project.godot: {impact_out}"
    );

    // And affected agrees at its own entrypoint (both route the shared helper).
    let value = affected_json(p, "main.tscn", &["--depth", "5"]);
    let affected_files = string_array(&value, "affectedFiles");
    assert!(
        affected_files.contains(&"project.godot".to_string()),
        "affected main.tscn must list project.godot: {affected_files:?}"
    );
}

fn string_array(value: &serde_json::Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} must be a JSON array, got: {value}"))
        .iter()
        .map(|v| v.as_str().expect("array element is a string").to_string())
        .collect()
}

#[test]
fn affected_lists_affected_files() {
    // Given the indexed godot_audit fixture, where main.tscn attaches
    // res://player.gd via ext_resource (so player.gd's dependent is main.tscn).
    let (_dir, project) = indexed_project("lists-files");
    let p = project.to_str().unwrap();

    // When affected runs on the attached script (always JSON on stdout),
    let value = affected_json(p, "player.gd", &["--depth", "5"]);

    // Then affectedFiles is non-empty and contains the dependent scene,
    let affected_files = string_array(&value, "affectedFiles");
    assert!(
        affected_files.contains(&"main.tscn".to_string()),
        "affectedFiles must list the dependent main.tscn, got: {affected_files:?}"
    );

    // and the existing fields are unchanged: affectedTests stays empty (the
    // dependent is not a test file) and totalDependentsTraversed is positive.
    let affected_tests = string_array(&value, "affectedTests");
    assert!(
        affected_tests.is_empty(),
        "affectedTests must stay [] for a non-test dependent, got: {affected_tests:?}"
    );
    let traversed = value["totalDependentsTraversed"]
        .as_u64()
        .expect("totalDependentsTraversed is a number");
    assert!(
        traversed > 0,
        "totalDependentsTraversed must stay positive, got {traversed}"
    );

    // and affectedFiles is sorted + deduped (deterministic output).
    let mut sorted_dedup = affected_files.clone();
    sorted_dedup.sort();
    sorted_dedup.dedup();
    assert_eq!(
        affected_files, sorted_dedup,
        "affectedFiles must be sorted and deduped, got: {affected_files:?}"
    );
}

#[test]
fn affected_files_superset_of_tests() {
    // Given the indexed fixture with a PLANTED test-named scene that also
    // attaches player.gd, so player.gd has BOTH a test dependent and a
    // non-test dependent (main.tscn). The planted scene name matches
    // is_test_file's ".test." rule (a copy of main.tscn, which ext_resource
    // attaches res://player.gd).
    let (_dir, project) = indexed_project("superset");
    fs::copy(project.join("main.tscn"), project.join("player.test.tscn")).unwrap();
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["index", "--force", p]);
    assert!(ok, "reindex failed: stdout={out} stderr={err}");

    // When affected runs on the shared script,
    let value = affected_json(p, "player.gd", &["--depth", "5"]);

    // Then affectedTests is non-empty (the planted .test. scene qualifies),
    let affected_tests = string_array(&value, "affectedTests");
    assert!(
        affected_tests
            .iter()
            .any(|f| f.contains(".test.") && f.ends_with(".tscn")),
        "affectedTests must include the planted .test. scene, got: {affected_tests:?}"
    );

    // and affectedFiles is a superset of affectedTests (⊇) AND includes the
    // non-test dependent main.tscn.
    let affected_files = string_array(&value, "affectedFiles");
    for test_file in &affected_tests {
        assert!(
            affected_files.contains(test_file),
            "affectedFiles must be a superset of affectedTests; missing {test_file:?} in {affected_files:?}"
        );
    }
    assert!(
        affected_files.contains(&"main.tscn".to_string()),
        "affectedFiles must also list the non-test dependent main.tscn, got: {affected_files:?}"
    );
}

/// Tier 1 item 1 (upstream #1507), end-to-end: Go names its tests `*_test.go`,
/// so a predicate keyed on `.test.` never classifies one. The dependent WAS
/// reachable — `affectedFiles` listed `math_test.go` — while `affectedTests`
/// came back `[]`, i.e. `affected` reported Go's entire test convention as "no
/// coverage". The same run also pins the repo-root `e2e/` directory, which the
/// original `contains("/e2e/")` shape missed for want of a leading slash.
#[test]
fn affected_classifies_go_test_convention_and_root_e2e_dir() {
    // Given an indexed Go module where math_test.go calls Add/Double from
    // math.go, and a repo-root e2e/flow.go calls Double as well.
    let (_dir, project) = indexed_fixture("go-test-conv", "go_test_convention", &go_fixture());
    let p = project.to_str().unwrap();

    // When affected runs on the implementation file,
    let value = affected_json(p, "math.go", &["--depth", "5"]);

    // Then both dependents are reachable (this held before the fix too — the
    // defect was classification, not traversal),
    let affected_files = string_array(&value, "affectedFiles");
    for expected in ["math_test.go", "e2e/flow.go"] {
        assert!(
            affected_files.contains(&expected.to_string()),
            "affectedFiles must list {expected}, got: {affected_files:?}"
        );
    }

    // and both are reported as TESTS rather than as production dependents.
    let affected_tests = string_array(&value, "affectedTests");
    assert!(
        affected_tests.contains(&"math_test.go".to_string()),
        "Go's `_test.go` convention must count as test coverage, got: {affected_tests:?}"
    );
    assert!(
        affected_tests.contains(&"e2e/flow.go".to_string()),
        "a repo-root e2e/ directory must count as test coverage, got: {affected_tests:?}"
    );

    // and affectedFiles stays a superset of affectedTests.
    for test_file in &affected_tests {
        assert!(
            affected_files.contains(test_file),
            "affectedFiles must be a superset of affectedTests; missing {test_file:?} in {affected_files:?}"
        );
    }
}

/// The explicit `--filter` glob keeps overriding the heuristic: under a filter
/// that matches nothing in the project, `math_test.go` must NOT be classified
/// as a test even though the widened heuristic would now claim it.
#[test]
fn affected_filter_glob_still_overrides_the_heuristic() {
    let (_dir, project) = indexed_fixture("go-filter", "go_test_convention", &go_fixture());
    let p = project.to_str().unwrap();

    let value = affected_json(p, "math.go", &["--depth", "5", "--filter", "*_never.go"]);

    let affected_tests = string_array(&value, "affectedTests");
    assert!(
        affected_tests.is_empty(),
        "an explicit --filter that matches nothing must suppress the heuristic, got: {affected_tests:?}"
    );
    // Traversal is unaffected: the dependents are still listed.
    let affected_files = string_array(&value, "affectedFiles");
    assert!(
        affected_files.contains(&"math_test.go".to_string()),
        "a filtered-out test file must remain reachable, got: {affected_files:?}"
    );
}

/// Upstream #2484 (`cli-affected-test-conventions.test.ts` at `461a5d87`,
/// the case that commit added): a file in LLVM's `unittests/` tree is a test
/// whatever its name, so `affected` reports it for the header and the
/// source it exercises.
#[test]
fn affected_reports_a_file_in_an_llvm_unittests_tree() {
    let dir = TestDir::new("llvm-unittests");
    let project = dir.path().join("llvm");
    for (relative, text) in [
        (
            "include/llvm/ADT/FoldingSet.h",
            "#pragma once\n\nint FoldingSetSize();\n",
        ),
        (
            "lib/Support/FoldingSet.cpp",
            "#include \"llvm/ADT/FoldingSet.h\"\n\nint FoldingSetSize() { return 0; }\n",
        ),
        (
            "unittests/ADT/FoldingSet.cpp",
            "#include \"llvm/ADT/FoldingSet.h\"\n\nvoid SizesTheSet() { FoldingSetSize(); }\n",
        ),
    ] {
        let path = project.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");

    let mut args = vec![
        "affected",
        "include/llvm/ADT/FoldingSet.h",
        "lib/Support/FoldingSet.cpp",
        "-p",
        p,
    ];
    args.push("--depth");
    args.push("5");
    let (stdout, err, ok) = cli(&args);
    assert!(ok, "affected failed: stdout={stdout} stderr={err}");
    let value: serde_json::Value =
        serde_json::from_str(&stdout).expect("affected emits valid JSON on stdout");
    let affected_files = string_array(&value, "affectedFiles");
    assert!(
        affected_files.contains(&"unittests/ADT/FoldingSet.cpp".to_string()),
        "the unit test depends on what it tests: {affected_files:?}"
    );
    assert_eq!(
        string_array(&value, "affectedTests"),
        ["unittests/ADT/FoldingSet.cpp"],
        "a file in a unittests/ tree is a test, whatever its name"
    );
}

/// Upstream's `cli-affected-cross-tier.test.ts` (#3402) fixture, verbatim: an
/// Express route with a test that calls its handler, and a client that
/// `fetch`es that route with a test that calls the client. The tier pass links
/// the client's call onto the route, an edge whose metadata carries a `tier`.
fn indexed_cross_tier_project(label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("shop");
    let write = |rel: &str, content: &str| {
        let path = project.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(
        "package.json",
        r#"{"name":"shop","dependencies":{"express":"^4.0.0"}}"#,
    );
    write(
        "server/routes.js",
        "const app = require('express')()\n\
         function listItems (req, res) { res.json([]) }\n\
         app.get('/api/items', listItems)\n\
         module.exports = { listItems }\n",
    );
    write(
        "server/routes.test.js",
        "const { listItems } = require('./routes')\n\
         test('lists items', () => listItems({}, { json () {} }))\n",
    );
    write(
        "client/api.js",
        "export async function loadItems () { return fetch('/api/items') }\n",
    );
    write(
        "client/api.test.js",
        "import { loadItems } from './api'\n\
         test('loads items', () => loadItems())\n",
    );
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    (dir, project)
}

/// A server change selects only the server's test by default: the client's
/// test mocks the HTTP boundary it calls across, so it is not affected
/// (upstream #3320). Before, the walk followed the tier edge from the client's
/// call onto the route and listed the client's test too.
#[test]
fn affected_stops_at_a_process_boundary_by_default() {
    let (_dir, project) = indexed_cross_tier_project("tier-default");
    let p = project.to_str().unwrap();

    let value = affected_json(p, "server/routes.js", &[]);

    assert_eq!(
        string_array(&value, "affectedTests"),
        ["server/routes.test.js"],
        "a server change must not select the client's test by default: {value}"
    );
}

/// `--cross-tier` follows the client's call to the route again, so both tests
/// are selected, as upstream's flag does.
#[test]
fn affected_cross_tier_follows_the_client_call_to_the_route() {
    let (_dir, project) = indexed_cross_tier_project("tier-cross");
    let p = project.to_str().unwrap();

    let value = affected_json(p, "server/routes.js", &["--cross-tier"]);

    assert_eq!(
        string_array(&value, "affectedTests"),
        ["client/api.test.js", "server/routes.test.js"],
        "--cross-tier must follow the HTTP call across the boundary: {value}"
    );
    assert_eq!(
        string_array(&value, "affectedFiles"),
        [
            "client/api.js",
            "client/api.test.js",
            "server/routes.test.js"
        ],
        "--cross-tier must list every file the walk reached: {value}"
    );
    assert_eq!(value["totalDependentsTraversed"], 3, "{value}");
}

/// A change to the client itself selects the client's test with or without
/// `--cross-tier`: the tier edge leaves the client, so nothing on the server
/// depends on it, as in upstream.
#[test]
fn affected_of_the_client_selects_its_own_test_with_or_without_cross_tier() {
    let (_dir, project) = indexed_cross_tier_project("tier-client");
    let p = project.to_str().unwrap();

    for extra in [&[][..], &["--cross-tier"][..]] {
        let value = affected_json(p, "client/api.js", extra);
        assert_eq!(
            string_array(&value, "affectedTests"),
            ["client/api.test.js"],
            "args {extra:?}: {value}"
        );
        assert_eq!(
            string_array(&value, "affectedFiles"),
            ["client/api.test.js"],
            "args {extra:?}: {value}"
        );
        assert_eq!(
            value["totalDependentsTraversed"], 1,
            "args {extra:?}: {value}"
        );
    }
}

/// The default result's contract: the four keys keep their names and shapes,
/// and a walk stopped at the process boundary neither lists nor counts the
/// files beyond it.
#[test]
fn affected_default_lists_and_counts_only_the_files_inside_the_process() {
    let (_dir, project) = indexed_cross_tier_project("tier-contract");
    let p = project.to_str().unwrap();

    let value = affected_json(p, "server/routes.js", &[]);

    let mut keys = value
        .as_object()
        .expect("affected prints a JSON object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        [
            "affectedFiles",
            "affectedTests",
            "changedFiles",
            "totalDependentsTraversed"
        ],
        "{value}"
    );
    assert_eq!(string_array(&value, "changedFiles"), ["server/routes.js"]);
    assert_eq!(
        string_array(&value, "affectedFiles"),
        ["server/routes.test.js"],
        "{value}"
    );
    assert_eq!(value["totalDependentsTraversed"], 1, "{value}");
}

/// The default test reading is upstream's `isTestPath`, which `affected` reads
/// (upstream #1507): a Python `test_*.py` outside a test folder and a JVM
/// `FooTest.kt` are tests. Before, the walk reached both and listed them in
/// `affectedFiles` but not as tests.
#[test]
fn affected_counts_test_named_python_and_kotlin_files_as_tests() {
    let dir = TestDir::new("test-path");
    let project = dir.path().join("mixed");
    let write = |rel: &str, content: &str| {
        let path = project.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write("pkg/__init__.py", "");
    write("pkg/util.py", "def helper():\n    return 1\n");
    write(
        "pkg/test_util.py",
        "from pkg.util import helper\n\n\ndef test_helper():\n    assert helper() == 1\n",
    );
    write(
        "src/Foo.kt",
        "package shop\n\nclass Foo {\n    fun bar(): Int = 1\n}\n",
    );
    write(
        "src/FooTest.kt",
        "package shop\n\nclass FooTest {\n    fun testBar() {\n        val foo = Foo()\n        foo.bar()\n    }\n}\n",
    );
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");

    for (changed, test) in [
        ("pkg/util.py", "pkg/test_util.py"),
        ("src/Foo.kt", "src/FooTest.kt"),
    ] {
        let value = affected_json(p, changed, &[]);
        assert!(
            string_array(&value, "affectedFiles").contains(&test.to_string()),
            "the walk must reach {test} from {changed}: {value}"
        );
        assert_eq!(
            string_array(&value, "affectedTests"),
            [test],
            "{test} must count as a test of {changed}: {value}"
        );
    }
}

/// Writes `files` into a new project and indexes it.
fn indexed_project_of(label: &str, files: &[(&str, &str)]) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("app");
    for (rel, content) in files {
        let path = project.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let p = project.to_str().unwrap();
    let (out, err, ok) = cli(&["init", p]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    (dir, project)
}

/// The fields of an `affected` answer the walk decides.
fn walk_result(value: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "affectedTests": value["affectedTests"],
        "affectedFiles": value["affectedFiles"],
        "totalDependentsTraversed": value["totalDependentsTraversed"],
    })
}

/// A mock beside the code it stands in for, and a helper directly under a
/// top-level `__tests__/` folder: `src/mocks/db.js` wraps `src/db.js` for
/// `src/app.test.js`, and `__tests__/helpers.js` wraps it for
/// `src/seed.test.js`.
const MOCK_AND_TOP_LEVEL_HELPER: &[(&str, &str)] = &[
    ("src/db.js", "export function query () { return 1 }\n"),
    (
        "src/mocks/db.js",
        "import { query } from '../db'\n\
         export function fakeQuery () { return query() }\n",
    ),
    (
        "src/app.test.js",
        "import { fakeQuery } from './mocks/db'\n\
         test('app', () => fakeQuery())\n",
    ),
    (
        "__tests__/helpers.js",
        "import { query } from '../src/db'\n\
         export function seed () { return query() }\n",
    ),
    (
        "src/seed.test.js",
        "import { seed } from '../__tests__/helpers'\n\
         test('seed', () => seed())\n",
    ),
];

/// The walk does not go on past a test, so the default test reading decides
/// where it stops, in both directions. A file under `mocks/` is a test now:
/// the walk stops there and `src/app.test.js`, which reaches the change only
/// through it, is not selected. A helper directly under a top-level
/// `__tests__/` is no test now: the walk goes on through it to
/// `src/seed.test.js`. Before, the answer was the other way round, the mock
/// walked through and the helper selected as a test. A `--filter` glob that
/// names the tests walks through both.
#[test]
fn affected_stops_at_a_mock_and_walks_through_a_top_level_tests_helper() {
    let (_dir, project) = indexed_project_of("mock-walk", MOCK_AND_TOP_LEVEL_HELPER);
    let p = project.to_str().unwrap();

    let value = affected_json(p, "src/db.js", &[]);
    assert_eq!(
        walk_result(&value),
        serde_json::json!({
            "affectedTests": ["src/mocks/db.js", "src/seed.test.js"],
            "affectedFiles": ["__tests__/helpers.js", "src/mocks/db.js", "src/seed.test.js"],
            "totalDependentsTraversed": 3,
        }),
        "{value}"
    );

    let value = affected_json(p, "src/db.js", &["--filter", "*.test.js"]);
    assert_eq!(
        walk_result(&value),
        serde_json::json!({
            "affectedTests": ["src/app.test.js", "src/seed.test.js"],
            "affectedFiles": [
                "__tests__/helpers.js",
                "src/app.test.js",
                "src/mocks/db.js",
                "src/seed.test.js"
            ],
            "totalDependentsTraversed": 4,
        }),
        "{value}"
    );
}

/// A change to a file the default reading counts as a test selects only that
/// file: the walk does not start from a test. Before, the mock under `mocks/`
/// was walked through to the test that uses it.
#[test]
fn affected_of_a_mock_selects_only_the_mock() {
    let (_dir, project) = indexed_project_of("mock-changed", MOCK_AND_TOP_LEVEL_HELPER);
    let p = project.to_str().unwrap();

    let value = affected_json(p, "src/mocks/db.js", &[]);
    assert_eq!(
        walk_result(&value),
        serde_json::json!({
            "affectedTests": ["src/mocks/db.js"],
            "affectedFiles": ["src/mocks/db.js"],
            "totalDependentsTraversed": 0,
        }),
        "{value}"
    );
}

/// A production file whose name reads as a test, as okhttp's `ConnectionSpec`
/// does, is a test to the default reading, as to upstream's `isTestPath`, so
/// the walk stops at it and `src/client.test.js`, which reaches `src/tls.js`
/// only through it, is not selected. Before, the walk went on through
/// `src/ConnectionSpec.js` and `src/client.js` to `src/client.test.js`.
#[test]
fn affected_stops_at_a_production_file_whose_name_reads_as_a_test() {
    let (_dir, project) = indexed_project_of(
        "spec-name",
        &[
            ("src/tls.js", "export function handshake () { return 1 }\n"),
            (
                "src/ConnectionSpec.js",
                "import { handshake } from './tls'\n\
                 export function connect () { return handshake() }\n",
            ),
            (
                "src/client.js",
                "import { connect } from './ConnectionSpec'\n\
                 export function request () { return connect() }\n",
            ),
            (
                "src/client.test.js",
                "import { request } from './client'\n\
                 test('request', () => request())\n",
            ),
        ],
    );
    let p = project.to_str().unwrap();

    let value = affected_json(p, "src/tls.js", &[]);
    assert_eq!(
        walk_result(&value),
        serde_json::json!({
            "affectedTests": ["src/ConnectionSpec.js"],
            "affectedFiles": ["src/ConnectionSpec.js"],
            "totalDependentsTraversed": 1,
        }),
        "{value}"
    );
}
