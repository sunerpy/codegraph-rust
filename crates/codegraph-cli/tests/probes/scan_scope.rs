//! What the scan keeps, and what that does to the graph, through the real
//! pipeline. Ports the graph halves of upstream's `unittests-directories`
//! (#2484), `src-build-folders` (#2681, #2687, #2695) and
//! `cpp-declaration-only-headers` (#3401) tests at `461a5d87`; their scope
//! halves are the scan-versus-watch tests of `codegraph-watch`
//! (`tests/scope/scan_watch_scope.rs`, a module of the
//! `include_scan_watch_parity` test binary).

use std::fs;
use std::path::Path;

use crate::support::{Graph, Project, assert_edge, assert_no_edge};

/// Whether the file system holding `root` tells apart two names that differ
/// only in case. NTFS and APFS do not by default: there a fixture path that
/// differs from another only in case lands in the other's folder.
fn tells_case_apart(root: &Path) -> bool {
    let probe = root.join("case-probe");
    fs::write(&probe, "").unwrap();
    let apart = !root.join("CASE-PROBE").exists();
    fs::remove_file(&probe).unwrap();
    apart
}

/// Every edge but `contains` leaving the nodes of `file`, as
/// `kind name@file`, sorted (upstream's `edgesFrom`).
fn edges_from(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind != "contains")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|node| node.file_path == file)
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} {}@{}",
                edge.kind, target.name, target.file_path
            ))
        })
        .collect();
    out.sort();
    out
}

/// The names of the nodes of `file`, file node excluded, sorted.
fn names_in(graph: &Graph, file: &str) -> Vec<String> {
    let mut names: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.kind != "file")
        .map(|node| node.name.clone())
        .collect();
    names.sort();
    names
}

/// The language the index records for `file`, if it holds the file.
fn file_language<'g>(graph: &'g Graph, file: &str) -> Option<&'g str> {
    graph
        .files
        .iter()
        .find(|row| row.path == file)
        .map(|row| row.language.as_str())
}

const TARGET_LOWERING_H: &str = "#pragma once\n\nnamespace llvm {\n\nclass TargetLoweringBase {\n public:\n  int getTypeToTransformTo(int VT) const { return VT * 2; }\n};\n\nclass TargetLowering : public TargetLoweringBase {};\n\n}  // namespace llvm\n";
const LEGALIZE_TYPES_H: &str = "#pragma once\n\n#include \"llvm/CodeGen/TargetLowering.h\"\n\nnamespace llvm {\n\nclass DAGTypeLegalizer {\n  const TargetLowering &TLI;\n\n public:\n  explicit DAGTypeLegalizer(const TargetLowering &T) : TLI(T) {}\n  int softenFloat(int VT);\n};\n\n}  // namespace llvm\n";
const LEGALIZE_FLOAT_TYPES_CPP: &str = "#include \"LegalizeTypes.h\"\n\nnamespace llvm {\n\nint DAGTypeLegalizer::softenFloat(int VT) {\n  return TLI.getTypeToTransformTo(VT);\n}\n\n}  // namespace llvm\n";
const SELECTION_DAG_TEST_BASE_H: &str = "#pragma once\n\n#include \"llvm/CodeGen/TargetLowering.h\"\n\nnamespace llvm {\n\nclass SelectionDAGTestBase {\n protected:\n  const TargetLowering *Lowering = nullptr;\n  int getTypeToTransformTo(int VT) { return Lowering->getTypeToTransformTo(VT); }\n};\n\n}  // namespace llvm\n";
const WASM_OBJECT_FILE_CPP: &str = "namespace llvm {\n\nstruct ReadContext {\n  const unsigned char *Ptr;\n  const unsigned char *End;\n};\n\nunsigned readByte(ReadContext &Ctx) {\n  if (Ctx.Ptr == Ctx.End) return 0;\n  return *Ctx.Ptr++;\n}\n\n}  // namespace llvm\n";
const RANDOM_IR_BUILDER_TEST_CPP: &str = "namespace {\n\nstruct LLVMContext {\n  int Kind = 0;\n};\n\nLLVMContext Ctx;\n\n}  // namespace\n\nint RandomIRBuilderTestKind() { return Ctx.Kind; }\n";
const LOGGING_CC: &str = "struct LogSeverityNames {\n  const char *Name;\n};\n\nconst char *SeverityName(const LogSeverityNames &Severity) {\n  return Severity.Name;\n}\n";
const LOG_SEVERITY_CONSTANTS_CC: &str = "struct Severity {\n  int Value;\n};\n\nstatic Severity Fatal{3};\n\nint main() { return Fatal.Value == 3 ? 0 : 1; }\n";

/// Upstream `unittests-directories.test.ts`'s tree: LLVM's `unittests/` and
/// one of glog's `*_unittest/` test programs beside production code.
fn unittests_project() -> crate::support::Indexed {
    Project::new()
        .file("include/llvm/CodeGen/TargetLowering.h", TARGET_LOWERING_H)
        .file("lib/CodeGen/SelectionDAG/LegalizeTypes.h", LEGALIZE_TYPES_H)
        .file(
            "lib/CodeGen/SelectionDAG/LegalizeFloatTypes.cpp",
            LEGALIZE_FLOAT_TYPES_CPP,
        )
        .file(
            "unittests/CodeGen/SelectionDAGTestBase.h",
            SELECTION_DAG_TEST_BASE_H,
        )
        .file("lib/Object/WasmObjectFile.cpp", WASM_OBJECT_FILE_CPP)
        .file(
            "unittests/FuzzMutate/RandomIRBuilderTest.cpp",
            RANDOM_IR_BUILDER_TEST_CPP,
        )
        .file("src/logging.cc", LOGGING_CC)
        .file(
            "src/log_severity_unittest/glog_log_severity_constants.cc",
            LOG_SEVERITY_CONSTANTS_CC,
        )
        .index()
}

/// Upstream #2484: a `unittests/` or `foo_unittest/` tree is a test suite,
/// so no name production code writes reaches a declaration of one.
#[test]
fn pr2484_production_code_never_resolves_into_a_unit_tests_declarations() {
    let project = unittests_project();
    let graph = project.graph();
    for file in ["lib/Object/WasmObjectFile.cpp", "src/logging.cc"] {
        let into_tests: Vec<String> = edges_from(graph, file)
            .into_iter()
            .filter(|edge| edge.contains("unittest"))
            .collect();
        assert!(
            into_tests.is_empty(),
            "{file} reaches into a unit test: {into_tests:?}\n{}",
            graph.report()
        );
    }
}

/// Upstream #2484: a test fixture's method of the same name no longer keeps
/// a production call from resolving to the production method. Upstream
/// types `TLI` by the data member its class declares; until the caller's
/// class's data members type a receiver here, the lone production
/// candidate shares no word with `TLI` and the call stays unresolved.
#[test]
#[ignore = "B-C04: the receiver `TLI` is a data member of the caller's class (A 12)"]
fn pr2484_a_test_fixtures_method_no_longer_keeps_a_production_call_from_resolving() {
    let project = unittests_project();
    assert_edge!(
        project,
        "method llvm::DAGTypeLegalizer::softenFloat" => calls => "method llvm::TargetLoweringBase::getTypeToTransformTo"
    );
    assert_no_edge!(
        project,
        "method llvm::DAGTypeLegalizer::softenFloat" => calls => "method llvm::SelectionDAGTestBase::getTypeToTransformTo"
    );
}

const SRC_BUILD_PACKAGE_JSON: &str = "{\"name\":\"ui\",\"private\":true,\"dependencies\":{\"react\":\"^18\",\"react-router\":\"^7\"}}\n";
const SRC_BUILD_TSCONFIG: &str =
    "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@/*\":[\"./src/*\"]}}}\n";
const SRC_BUILD_ROUTES: &str = "import { createBrowserRouter } from 'react-router';\n\nexport const router = createBrowserRouter([\n  { path: '/p/:project/builders/:bucket/:builder', lazy: () => import('@/build/pages/builder_page') },\n  { path: '/b/:buildId', lazy: () => import('@/build/legacy/build_page') },\n]);\n";
const BUILDER_PAGE: &str = "export function BuilderPage() {\n  return null;\n}\n\nexport function Component() {\n  return <BuilderPage />;\n}\n";
const BUILD_PAGE: &str = "export const BuildPage = () => null;\n\nexport function Component() {\n  return <BuildPage />;\n}\n";

/// What each route renders, as `route -> name@file`, sorted.
fn route_links(graph: &Graph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "references")
        .filter_map(|edge| {
            let route = graph
                .node(&edge.source)
                .filter(|node| node.kind == "route")?;
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} -> {}@{}",
                route.name, target.name, target.file_path
            ))
        })
        .collect();
    out.sort();
    out
}

/// Upstream #2681 (`src-build-folders.test.ts`, "a JS/TS feature kept in
/// src/build"): luci-go milo keeps its whole `build` feature in `src/build/`
/// and lazily routes into it. The folder's TypeScript is indexed, so the
/// routes link, and a sync reads an edit, a new page and new build output
/// there by the same rule as the full index: the page and the edit come in,
/// the JavaScript and the declarations a build wrote stay out.
#[test]
fn pr2681_a_feature_kept_in_src_build_is_indexed_and_its_lazy_routes_link() {
    let mut project = Project::new()
        .file("package.json", SRC_BUILD_PACKAGE_JSON)
        .file("tsconfig.json", SRC_BUILD_TSCONFIG)
        .file("src/core/routes/routes.ts", SRC_BUILD_ROUTES)
        .file(
            "src/build/pages/builder_page/index.ts",
            "export * from './builder_page';\n",
        )
        .file(
            "src/build/pages/builder_page/builder_page.tsx",
            BUILDER_PAGE,
        )
        .file(
            "src/build/legacy/build_page/index.ts",
            "export * from './build_page';\n",
        )
        .file("src/build/legacy/build_page/build_page.tsx", BUILD_PAGE)
        .index();
    assert_eq!(
        route_links(project.graph()),
        [
            "/b/:buildId -> Component@src/build/legacy/build_page/build_page.tsx",
            "/p/:project/builders/:bucket/:builder -> Component@src/build/pages/builder_page/builder_page.tsx",
        ],
        "{}",
        project.graph().report()
    );
    assert!(
        names_in(
            project.graph(),
            "src/build/pages/builder_page/builder_page.tsx"
        )
        .contains(&"BuilderPage".to_string()),
        "{}",
        project.graph().report()
    );

    project
        .write(
            "src/build/pages/builder_page/builder_page.tsx",
            &BUILDER_PAGE.replace("BuilderPage", "BuilderView"),
        )
        .write(
            "src/build/pages/search_page/search_page.tsx",
            "export function Component() {\n  return null;\n}\n",
        )
        .write(
            "src/build/pages/bundle.js",
            "export function bundled() {}\n",
        )
        .write(
            "src/build/pages/types.d.ts",
            "export declare function bundled(): void;\n",
        );
    let graph = project.sync();
    assert!(
        names_in(graph, "src/build/pages/builder_page/builder_page.tsx")
            .contains(&"BuilderView".to_string()),
        "{}",
        graph.report()
    );
    assert!(
        file_language(graph, "src/build/pages/search_page/search_page.tsx").is_some(),
        "{}",
        graph.report()
    );
    for output in ["src/build/pages/bundle.js", "src/build/pages/types.d.ts"] {
        assert_eq!(
            file_language(graph, output),
            None,
            "{output} is build output\n{}",
            graph.report()
        );
    }
}

/// Upstream #2687 (`src-build-folders.test.ts`, "a module kept in a build
/// folder below src"): Go's `src/go/build` and a .NET solution's
/// `src/Build/` project are source, which their toolchains never write
/// into, so they are indexed.
#[test]
fn pr2687_a_go_or_csharp_module_kept_in_a_build_folder_below_src_is_indexed() {
    let project = Project::new()
        .file(
            "src/go/build/build.go",
            "package build\n\nfunc Import(path string) error {\n\treturn nil\n}\n",
        )
        .file(
            "tools/src/build/BuildManager.cs",
            "namespace Tools.Build\n{\n    public class BuildManager\n    {\n        public void Run() { }\n    }\n}\n",
        );
    // `tools/src/Build/` is a folder beside `tools/src/build/` only where the
    // file system tells names apart by case; elsewhere the file lands in
    // `tools/src/build/`.
    let apart = tells_case_apart(project.root());
    let project = if apart {
        project.file(
            "tools/src/Build/Upper.cs",
            "namespace Tools.Upper\n{\n    public class Upper\n    {\n        public void Go() { }\n    }\n}\n",
        )
    } else {
        println!(
            "the file system ignores case: tools/src/Build/Upper.cs, which would land in tools/src/build/, is not written or checked"
        );
        project
    };
    let project = project.index();
    let graph = project.graph();
    assert!(
        names_in(graph, "src/go/build/build.go").contains(&"Import".to_string()),
        "{}",
        graph.report()
    );
    let manager = names_in(graph, "tools/src/build/BuildManager.cs");
    for name in ["BuildManager", "Run"] {
        assert!(
            manager.contains(&name.to_string()),
            "{name}: {manager:?}\n{}",
            graph.report()
        );
    }
    // A folder named `Build` was never one the default `build` entry names,
    // so it was indexed before too.
    if apart {
        assert!(
            names_in(graph, "tools/src/Build/Upper.cs").contains(&"Upper".to_string()),
            "{}",
            graph.report()
        );
    }
}

/// Upstream #2695 (`src-build-folders.test.ts`, the Rust half): dioxus keeps
/// a module in `src/build/`, which Cargo never writes into (its output is
/// `target/`), so it is indexed and the crate's calls into it resolve.
#[test]
#[ignore = "B-RS1: A 64 keeps a private item to its module"]
fn pr2695_a_rust_module_kept_in_a_build_folder_below_src_is_indexed() {
    let project = Project::new()
        .file(
            "crates/cli/Cargo.toml",
            "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n",
        )
        .file(
            "crates/cli/src/main.rs",
            "mod build;\n\nfn main() {\n    build::BuildRequest::new().run();\n}\n",
        )
        .file(
            "crates/cli/src/build/mod.rs",
            "pub struct BuildRequest;\n\nimpl BuildRequest {\n    pub fn new() -> Self {\n        BuildRequest\n    }\n\n    pub fn run(&self) {}\n}\n",
        )
        .index();
    let names = names_in(project.graph(), "crates/cli/src/build/mod.rs");
    for name in ["BuildRequest", "new", "run"] {
        assert!(
            names.contains(&name.to_string()),
            "{name}: {names:?}\n{}",
            project.graph().report()
        );
    }
}

/// The shape that made upstream hold Rust back a release (#2687's test kept
/// `crates/cli/src/build/mod.rs` out until #2695): dioxus's private
/// `type Result` in `src/build/patch.rs` must not take a use of the crate's
/// own `pub(crate) type Result` away from it once `src/build/` is indexed.
#[test]
#[ignore = "B-RS1: A 64 keeps a private item to its module"]
fn pr2695_a_private_type_in_src_build_never_takes_the_crates_own_name() {
    let project = Project::new()
        .file(
            "Cargo.toml",
            "[package]\nname = \"dx\"\nversion = \"0.1.0\"\n",
        )
        .file(
            "src/lib.rs",
            "mod build;\nmod serve;\n\npub struct Error;\n\npub(crate) type Result<T, E = Error> = std::result::Result<T, E>;\n",
        )
        .file(
            "src/serve.rs",
            "use crate::Result;\n\npub fn serve() -> Result<()> {\n    Ok(())\n}\n",
        )
        .file("src/build/mod.rs", "mod patch;\n")
        .file(
            "src/build/patch.rs",
            "type Result<T> = std::result::Result<T, String>;\n\nfn patch() -> Result<()> {\n    Ok(())\n}\n",
        )
        .index();
    assert_no_edge!(
        project,
        "function serve" => references => "Result @src/build/patch.rs"
    );
    assert_no_edge!(project, "file:src/serve.rs" => imports => "Result @src/build/patch.rs");
}

const PDB_DIA_SESSION_H: &str = "#pragma once\n\nextern CComPtr<IDiaDataSource> g_pDiaDataSource;\nextern CComPtr<IDiaSession> g_pDiaSession;\nextern bool g_dia_available;\n\nbool init_dia_session();\nqstring get_dia_type_declaration(IDiaSymbol* type, int depth = 0);\n";
const PROGRAM_H: &str = "#pragma once\n\nHRESULT GetMaxVersionVsInstallationPath(bstr_t& bstrVsInstallationPath, ULONGLONG& ullVersion, qvector<qstring>* installation_paths = nullptr);\n";
const OLD_PDB_H: &str = "// helper functions provided by the new pdb plugin\nbool apply_name(ea_t ea, const qstring &name, int maybe_func);\nvoid load_vc_til(void);\n";

/// Upstream #3401 (`cpp-declaration-only-headers.test.ts`, "indexing a
/// declaration-only C++ .h"): headers that only declare, with C++'s
/// template types, references and default arguments, are indexed as C++
/// without a parse warning; a C header stays C. Their `extern` variables
/// are no nodes here, a namespace-scope C++ variable being none.
#[test]
fn pr3401_declaration_only_cpp_headers_are_indexed_as_cpp() {
    let project = Project::new()
        .file("PdbDiaSession.h", PDB_DIA_SESSION_H)
        .file("Program.h", PROGRAM_H)
        .file("oldpdb.h", OLD_PDB_H)
        .file(
            "plain_c.h",
            "#include <stdio.h>\nint add(int a, int b);\nextern int counter;\n",
        )
        .index();
    let graph = project.graph();
    for (file, language) in [
        ("PdbDiaSession.h", "cpp"),
        ("Program.h", "cpp"),
        ("oldpdb.h", "cpp"),
        ("plain_c.h", "c"),
    ] {
        assert_eq!(
            file_language(graph, file),
            Some(language),
            "{file}\n{}",
            graph.report()
        );
    }
    for file in &graph.files {
        assert!(
            !file.errors.to_string().contains("tree has errors"),
            "{} warns: {}",
            file.path,
            file.errors
        );
    }
}
