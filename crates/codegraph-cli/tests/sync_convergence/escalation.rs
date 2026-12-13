//! `codegraph sync` rebuilds the whole index when it would re-extract most
//! of it file by file: at least max(200, ⌈N/2⌉) files, N the files the index
//! holds when the sync opens it. The watcher's syncs go file by file
//! whatever they are handed. Each case runs both drivers and compares each
//! with a fresh index, as the matrix does, and then checks which way the
//! last sync of each went: the CLI's by the line it prints and by its
//! phase-timing lines (a rebuild prints only `sync`).
//!
//! The projects come from one generator, a chain of modules each calling
//! the next, so that every file holds an edge a sync must keep right.

use std::collections::BTreeSet;
use std::ffi::OsStr;

use codegraph_core::types::Language;

use super::{Case, Change, LastSyncs, run_case_observing, support};

/// The CLI driver's thread pool: a rebuild needs more than one thread, so a
/// host with a single CPU must not decide the case.
const CLI_THREADS: &[(&str, &str)] = &[("RAYON_NUM_THREADS", "4")];

const PACKAGE: &str = "{\n  \"name\": \"matrix\",\n  \"dependencies\": {}\n}\n";
const PACKAGE_WITH_REACT: &str =
    "{\n  \"name\": \"matrix\",\n  \"dependencies\": {\n    \"react\": \"^18.0.0\"\n  }\n}\n";
const LUA_LOADER_CONFIG: &str =
    "[app]\nname = \"matrix\"\n\n[lua]\nloader_functions = [\"Require\"]\n";

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// The `index`th JavaScript module of the chain: it imports and calls the
/// next one's function, which the last module of a tree finds nowhere.
fn js_module(index: usize) -> (&'static str, &'static str) {
    let next = index + 1;
    (
        leak(format!("src/m{index:04}.js")),
        leak(format!(
            "import {{ f{next:04} }} from './m{next:04}.js';\n\nexport function \
             f{index:04}() {{\n  return f{next:04}();\n}}\n"
        )),
    )
}

/// The `index`th Lua module of the chain: it loads the next one through
/// `Require`, an import only once the settings name that loader.
fn lua_module(index: usize) -> (&'static str, &'static str) {
    let next = index + 1;
    (
        leak(format!("mod/m{index:04}.lua")),
        leak(format!(
            "Require(\"mod.m{next:04}\")\n\nlocal M = {{}}\n\nfunction M.f{index:04}()\n  \
             return {index}\nend\n\nreturn M\n"
        )),
    )
}

/// The `before` tree with `modules` of the chain in it.
fn with_modules(
    case: Case,
    modules: std::ops::Range<usize>,
    module: fn(usize) -> (&'static str, &'static str),
) -> Case {
    modules
        .map(module)
        .fold(case, |case, (path, contents)| case.file(path, contents))
}

/// `count` JavaScript modules, and React added to `package.json`: a new
/// framework, which every file is extracted again for.
fn framework_case(count: usize) -> Case {
    with_modules(
        Case::new(Change::ControlFile, &[Language::JavaScript]).file("package.json", PACKAGE),
        0..count,
        js_module,
    )
    .write("package.json", PACKAGE_WITH_REACT)
    .edge_throughout("function f0000", "calls", "function f0001")
    .detected_before("react", false)
    .detected_after("react", true)
}

/// 402 JavaScript modules, then `added` more, the first of which the last
/// module of the 402 imports.
fn added_modules_case(added: usize) -> Case {
    let before = with_modules(
        Case::new(Change::AddImportTarget, &[Language::JavaScript]),
        0..402,
        js_module,
    );
    (402..402 + added)
        .map(js_module)
        .fold(before, |case, (path, contents)| case.write(path, contents))
        .edge_before("function f0000", "calls", "function f0001")
        .edge_after("function f0401", "calls", "function f0402")
}

/// 200 Lua modules, and a loader named in `config.toml`: every Lua file is
/// extracted again.
fn lua_loader_case() -> Case {
    with_modules(
        Case::new(Change::ControlFile, &[Language::Lua]),
        0..200,
        lua_module,
    )
    .write(".codegraph/config.toml", LUA_LOADER_CONFIG)
    .edge_after("file:mod/m0000.lua", "imports", "file:mod/m0001.lua")
}

/// The lines `codegraph sync` printed that announce a rebuild.
fn rebuild_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("Rebuilding the index"))
        .collect()
}

/// The phases `codegraph sync` printed a timing line for.
fn sync_phases(stderr: &str) -> BTreeSet<&str> {
    stderr
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            (fields.next() == Some("codegraph-phase") && fields.next() == Some("sync"))
                .then(|| fields.next())
                .flatten()
        })
        .collect()
}

/// The CLI's last sync rebuilt the index, printing `line` once, and the
/// watcher's went file by file.
#[track_caller]
fn expect_rebuilt(name: &str, syncs: &LastSyncs<'_>, indexed: usize, line: &str) {
    let stderr = syncs.cli_stderr;
    assert_eq!(
        syncs.before_files, indexed,
        "[{name}] the before index holds {} files",
        syncs.before_files
    );
    assert_eq!(
        rebuild_lines(stderr),
        [line],
        "[{name}] `codegraph sync` must announce one rebuild\n--- stderr\n{stderr}"
    );
    assert_eq!(
        sync_phases(stderr),
        BTreeSet::from(["sync"]),
        "[{name}] a rebuilding `codegraph sync` times the sync alone\n--- stderr\n{stderr}"
    );
}

/// Both drivers' last syncs went file by file.
#[track_caller]
fn expect_file_by_file(name: &str, syncs: &LastSyncs<'_>, indexed: usize) {
    let stderr = syncs.cli_stderr;
    assert_eq!(
        syncs.before_files, indexed,
        "[{name}] the before index holds {} files",
        syncs.before_files
    );
    assert!(
        rebuild_lines(stderr).is_empty(),
        "[{name}] `codegraph sync` must not rebuild\n--- stderr\n{stderr}"
    );
    assert!(
        sync_phases(stderr).contains("sync.files"),
        "[{name}] a file-by-file `codegraph sync` times its parts\n--- stderr\n{stderr}"
    );
}

#[test]
fn a_framework_change_over_the_threshold_rebuilds() {
    let name = "a_framework_change_over_the_threshold_rebuilds";
    run_case_observing(name, &framework_case(200), CLI_THREADS, |syncs| {
        expect_rebuilt(
            name,
            syncs,
            200,
            "Rebuilding the index: 200 of 200 indexed files need re-extracting (the threshold \
             is 200)",
        );
    });
}

#[test]
fn a_framework_change_under_the_threshold_syncs_file_by_file() {
    let name = "a_framework_change_under_the_threshold_syncs_file_by_file";
    run_case_observing(name, &framework_case(199), CLI_THREADS, |syncs| {
        expect_file_by_file(name, syncs, 199);
    });
}

#[test]
fn added_files_at_the_threshold_rebuild() {
    let name = "added_files_at_the_threshold_rebuild";
    run_case_observing(name, &added_modules_case(201), CLI_THREADS, |syncs| {
        expect_rebuilt(
            name,
            syncs,
            402,
            "Rebuilding the index: 201 of 402 indexed files need re-extracting (the threshold \
             is 201)",
        );
    });
}

#[test]
fn added_files_under_the_threshold_sync_file_by_file() {
    let name = "added_files_under_the_threshold_sync_file_by_file";
    run_case_observing(name, &added_modules_case(200), CLI_THREADS, |syncs| {
        expect_file_by_file(name, syncs, 402);
    });
}

#[test]
fn a_lua_loader_change_over_the_threshold_rebuilds() {
    let name = "a_lua_loader_change_over_the_threshold_rebuilds";
    run_case_observing(name, &lua_loader_case(), CLI_THREADS, |syncs| {
        expect_rebuilt(
            name,
            syncs,
            200,
            "Rebuilding the index: 200 of 200 indexed files need re-extracting (the threshold \
             is 200)",
        );
    });
}

/// `--quiet` keeps the rebuild's line off stderr, and the rebuild still
/// happens: the sync times itself alone.
#[test]
fn a_quiet_rebuild_prints_no_line() {
    let (path, contents) = js_module(0);
    let mut project = support::Project::named("quiet")
        .file(path, contents)
        .index();
    for (path, contents) in (1..=200).map(js_module) {
        project.write(path, contents);
    }
    let root = project.root().to_path_buf();
    let output = support::codegraph_env(
        &root,
        [OsStr::new("sync"), OsStr::new("--quiet"), root.as_os_str()],
        &[
            ("CODEGRAPH_PHASE_TIMINGS", OsStr::new("1")),
            ("RAYON_NUM_THREADS", OsStr::new("4")),
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.is_empty(), "--quiet stdout: {stdout}");
    assert!(
        rebuild_lines(&stderr).is_empty(),
        "--quiet prints no rebuild line\n--- stderr\n{stderr}"
    );
    assert_eq!(
        sync_phases(&stderr),
        BTreeSet::from(["sync"]),
        "the quiet sync rebuilds the index\n--- stderr\n{stderr}"
    );
    assert_eq!(project.reload().files.len(), 201);
}
