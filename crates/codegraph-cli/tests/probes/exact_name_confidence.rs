//! Exact-name matching scores a pick by the evidence that decided it: a lone
//! candidate, the one definition in the call site's own file and the caller's
//! own copy of a duplicated module are settled picks; a pick among unrelated
//! namesakes by how many folders the paths share is a guess (upstream
//! `cde4cd74`, `81559dcc` and `matchByExactName`; KNOWN_DIFFS #211).

use super::support::{Graph, Project};

/// Each `kind` edge from the one node `source` selects to a node named
/// `target`, as `<kind> <qualified name> @<file>:<line> <resolvedBy>
/// <confidence>`, sorted.
fn edges_to(graph: &Graph, source: &str, kind: &str, target: &str) -> Vec<String> {
    let sources = graph.nodes_matching(source);
    assert_eq!(
        sources.len(),
        1,
        "`{source}` selects {} nodes\n{}",
        sources.len(),
        graph.report()
    );
    let mut lines: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind && edge.source == sources[0].id)
        .filter_map(|edge| {
            let node = graph.node(&edge.target)?;
            (node.name == target).then(|| {
                format!(
                    "{} {} @{}:{} {} {}",
                    node.kind,
                    node.qualified_name,
                    node.file_path,
                    node.start_line,
                    edge.resolved_by().unwrap_or("-"),
                    edge.confidence()
                        .map_or_else(|| "-".to_string(), |confidence| confidence.to_string()),
                )
            })
        })
        .collect();
    lines.sort();
    lines
}

/// Upstream `same-file-match-confidence.test.ts` (`cde4cd74`, seven cases in
/// one tree): of several same-named candidates, the one definition in the
/// call site's own file is a settled pick and scores 0.9 as a lone candidate
/// does, however shallow the path, so it outranks a framework's naming guess
/// that sends the name to another file. A pick the file does not settle keeps
/// its proximity score: two candidates in the file, the caller itself, a
/// sibling class's method, a sibling enum's entry.
#[test]
fn same_file_match_scores_as_a_lone_candidate() {
    let project = Project::new()
        .file(
            "x.py",
            "def helper():\n    return 1\n\ndef main():\n    return helper()\n",
        )
        .file("pkg/other.py", "def helper():\n    return 2\n")
        .file(
            "a/b/c/x.py",
            "def helper():\n    return 1\n\ndef main():\n    return helper()\n",
        )
        .file("a/b/c/y.py", "def helper():\n    return 2\n")
        // Both branches of an `#ifdef` define `helper`: line distance picks one.
        .file(
            "x.c",
            "#ifdef FAST\nstatic int helper(void) { return 1; }\n#else\nstatic int helper(void) { return 2; }\n#endif\nint main(void) { return helper(); }\n",
        )
        .file("lib/other.c", "int helper(void) { return 3; }\n")
        // Recursion, or a receiver the call lost (`json.dumps` inside `dumps`).
        .file("recursion/x.py", "def walk(n):\n    return walk(n - 1)\n")
        .file("recursion/pkg/other.py", "def walk(n):\n    return 2\n")
        // The other `run` is one the file includes.
        .file(
            "x.cpp",
            "#include \"pkg/other.h\"\nstruct A {\n  int run() { return 1; }\n};\nint go() { return run(); }\n",
        )
        .file("pkg/other.h", "inline int run() { return 2; }\n")
        // ASP.NET's naming rule takes `ToastService` for the class in
        // Services/, but the component reads its own property named after
        // that class (C#'s "Color Color").
        .file("Startup.cs", "namespace App { public class Startup { } }\n")
        .file(
            "Services/ToastService.cs",
            "namespace App.Services {\n  public class ToastService { public event System.Action OnShow; }\n}\n",
        )
        .file(
            "Helpers/ToastComponent.cs",
            "using App.Services;\nnamespace App.Helpers {\n  public class ToastComponent {\n    ToastService ToastService { get; set; }\n    void OnInitialized() { ToastService.OnShow += Show; }\n    void Show() { }\n  }\n}\n",
        )
        // `Dns()` in one class is not the `Dns` entry of the enum beside it.
        .file(
            "src/app/Overrides.kt",
            "package app\n\nenum class Param { Dns }\n\nclass Override {\n  val value = Dns()\n}\n",
        )
        .file("src/app/Dns.kt", "package app\n\nclass Dns\n")
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edges_to(graph, "function main @x.py", "calls", "helper"),
        ["function helper @x.py:1 exact-match 0.9"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "function main @a/b/c/x.py", "calls", "helper"),
        ["function helper @a/b/c/x.py:1 exact-match 0.9"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "function main @x.c", "calls", "helper"),
        ["function helper @x.c:4 exact-match 0.4"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "function walk @recursion/x.py", "calls", "walk"),
        ["function walk @recursion/x.py:1 exact-match 0.4"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "function go", "calls", "run"),
        ["method A::run @x.cpp:3 exact-match 0.4"],
        "{report}"
    );
    assert_eq!(
        edges_to(
            graph,
            "method App.Helpers::ToastComponent::OnInitialized",
            "references",
            "ToastService"
        ),
        [
            "property App.Helpers::ToastComponent::ToastService @Helpers/ToastComponent.cs:4 exact-match 0.9"
        ],
        "{report}"
    );
    let raised: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            graph
                .node(&edge.target)
                .is_some_and(|node| node.qualified_name == "app::Param::Dns")
                && edge
                    .confidence()
                    .is_some_and(|confidence| confidence >= 0.9)
        })
        .map(|edge| graph.describe_edge(edge))
        .collect();
    assert_eq!(raised, Vec::<String>::new(), "{report}");
}

/// Upstream `same-module-copy-resolution.test.ts` (`81559dcc`, six cases in
/// one tree): a module kept in two copies (`rc2/…`, `rcpro2/…`; Android
/// build flavors) gives every name in it one candidate per copy, and on a
/// deep tree directory proximity, capped, scores both alike. The caller's own
/// copy, when it is uniquely closest, wins and scores 0.8; an equidistant
/// caller, a match of the caller itself and a single candidate keep the pick
/// and score they had.
#[test]
fn a_call_reaches_the_callers_own_copy_of_a_duplicated_module() {
    const ROOT: &str = "a/b/c/d/e/f";
    const FLAVORS: &str = "platform/apps/mobile/android/app/src";
    let mut project = Project::new();
    for copy in ["rc2", "rcpro2"] {
        let kotlin = format!("{FLAVORS}/{copy}/kotlin/com/app/util");
        let java = format!("{FLAVORS}/{copy}/java/com/app/util");
        project = project
            .file(
                &format!("{ROOT}/{copy}/util.py"),
                "def compute():\n    return 1\n",
            )
            .file(
                &format!("{ROOT}/{copy}/main.py"),
                "def run():\n    return compute()\n",
            )
            .file(
                &format!("{ROOT}/{copy}/walk.py"),
                "def walk(n):\n    return walk(n - 1)\n",
            )
            .file(
                &format!("{kotlin}/Util.kt"),
                "package com.app.util\n\nfun compute(): Int = 1\n",
            )
            .file(
                &format!("{kotlin}/Main.kt"),
                "package com.app.util\n\nfun run(): Int = compute()\n",
            )
            .file(
                &format!("{java}/Util.java"),
                "package com.app.util;\n\npublic class Util {\n  public int compute() { return 1; }\n}\n",
            )
            .file(
                &format!("{java}/Main.java"),
                "package com.app.util;\n\npublic class Main {\n  int run() { return new Util().compute(); }\n}\n",
            );
    }
    let project = project
        .file(
            &format!("{ROOT}/rc2/only.py"),
            "def solo():\n    return 2\n",
        )
        .file(
            &format!("{ROOT}/rc2/solo_caller.py"),
            "def use_solo():\n    return solo()\n",
        )
        // Equidistant from both copies.
        .file(
            &format!("{ROOT}/top.py"),
            "def top():\n    return compute()\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    for copy in ["rc2", "rcpro2"] {
        assert_eq!(
            edges_to(
                graph,
                &format!("function run @{ROOT}/{copy}/main.py"),
                "calls",
                "compute"
            ),
            [format!(
                "function compute @{ROOT}/{copy}/util.py:1 exact-match 0.8"
            )],
            "{report}"
        );
        let kotlin = format!("{FLAVORS}/{copy}/kotlin/com/app/util");
        assert_eq!(
            edges_to(
                graph,
                &format!("function com.app.util::run @{kotlin}/Main.kt"),
                "calls",
                "compute"
            ),
            [format!(
                "function com.app.util::compute @{kotlin}/Util.kt:3 exact-match 0.8"
            )],
            "{report}"
        );
        let java = format!("{FLAVORS}/{copy}/java/com/app/util");
        assert_eq!(
            edges_to(
                graph,
                &format!("method com.app.util::Main::run @{java}/Main.java"),
                "instantiates",
                "Util"
            ),
            [format!(
                "class com.app.util::Util @{java}/Util.java:3 exact-match 0.8"
            )],
            "{report}"
        );
        // The caller's own copy being the caller says nothing of which copy.
        assert_eq!(
            edges_to(
                graph,
                &format!("function walk @{ROOT}/{copy}/walk.py"),
                "calls",
                "walk"
            ),
            [format!(
                "function walk @{ROOT}/{copy}/walk.py:1 exact-match 0.7"
            )],
            "{report}"
        );
    }
    let top = edges_to(
        graph,
        &format!("function top @{ROOT}/top.py"),
        "calls",
        "compute",
    );
    assert_eq!(top.len(), 1, "{report}");
    assert!(
        ["rc2", "rcpro2"]
            .iter()
            .any(|copy| top[0]
                == format!("function compute @{ROOT}/{copy}/util.py:1 exact-match 0.7")),
        "{top:?}\n{report}"
    );
    assert_eq!(
        edges_to(
            graph,
            &format!("function use_solo @{ROOT}/rc2/solo_caller.py"),
            "calls",
            "solo"
        ),
        [format!(
            "function solo @{ROOT}/rc2/only.py:1 exact-match 0.9"
        )],
        "{report}"
    );
}

/// #211: the one candidate the scope filters leave is the match, counted
/// after them as upstream counts it. A bare Swift call reaches no other
/// type's method, a bare JavaScript call no class's method, and an
/// Objective-C message to `self` only the sender's hierarchy, so each
/// namesake beside the one they leave no longer turns that one into a
/// proximity guess. But exact-name matching declines a survivor in another
/// language when either language has no code family (KEEP-RUST): a GDScript
/// `extends Node` is no Rust `struct Node`, once its same-named enum entry is
/// filtered out. Fuzzy matching after it links only a function, method or
/// class, so the `extends` stays unresolved.
#[test]
fn a_lone_survivor_of_the_scope_filters_scores_as_a_lone_candidate() {
    let project = Project::new()
        .file("Sources/App/Util.swift", "func tally() -> Int { 1 }\n")
        .file(
            "Sources/App/Other.swift",
            "final class Other {\n    func tally() -> Int { 2 }\n}\n",
        )
        .file(
            "Sources/App/Main.swift",
            "func report() -> Int {\n    return tally()\n}\n",
        )
        .file("src/lib/util.js", "function helper() {\n  return 1;\n}\n")
        .file(
            "src/lib/widget.js",
            "class Widget {\n  helper() {\n    return 2;\n  }\n}\n",
        )
        .file("src/main.js", "function start() {\n  return helper();\n}\n")
        .file(
            "Base.h",
            "#import <Foundation/Foundation.h>\n\n@interface Base : NSObject\n- (id)objectAtIndex:(NSUInteger)index;\n@end\n",
        )
        .file(
            "Base.m",
            "#import \"Base.h\"\n\n@implementation Base\n- (id)objectAtIndex:(NSUInteger)index {\n    return nil;\n}\n@end\n",
        )
        .file(
            "Foo.h",
            "#import \"Base.h\"\n\n@interface Foo : Base\n- (id)first;\n@end\n",
        )
        .file(
            "Foo.m",
            "#import \"Foo.h\"\n\n@implementation Foo\n- (id)first {\n    return [self objectAtIndex:0];\n}\n@end\n",
        )
        .file(
            "Bar.m",
            "#import <Foundation/Foundation.h>\n\n@implementation Bar\n- (id)objectAtIndex:(NSUInteger)index {\n    return nil;\n}\n@end\n",
        )
        .file("project.godot", "[application]\nconfig/name=\"x\"\n")
        .file(
            "scripts/effect_manager.gd",
            "extends Node\n\nfunc start():\n\tpass\n",
        )
        .file("crate/src/types.rs", "pub struct Node {\n    pub id: u32,\n}\n")
        .file(
            "crate/src/main.rs",
            "pub enum Command {\n    Node,\n    Exit,\n}\n\nfn main() {}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edges_to(graph, "function report", "calls", "tally"),
        ["function tally @Sources/App/Util.swift:1 exact-match 0.9"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "function start @src/main.js", "calls", "helper"),
        ["function helper @src/lib/util.js:1 exact-match 0.9"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "method Foo::first", "calls", "objectAtIndex:"),
        ["method Base::objectAtIndex: @Base.m:4 exact-match 0.9"],
        "{report}"
    );
    assert_eq!(
        edges_to(graph, "file:scripts/effect_manager.gd", "extends", "Node"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        graph
            .unresolved_matching("file:scripts/effect_manager.gd", "extends", "Node")
            .len(),
        1,
        "{report}"
    );
}

/// The decline takes only a survivor the scope filters cut out of several
/// candidates: a candidate alone from the start scores 0.5 in another
/// language family, as upstream's lone candidate does, though the
/// reference's language has no code family. A GDScript `extends Node`
/// reaches the one `Node` of the project, a Rust struct.
#[test]
fn a_candidate_alone_from_the_start_scores_0_5_in_another_language() {
    let project = Project::new()
        .file("project.godot", "[application]\nconfig/name=\"x\"\n")
        .file(
            "scripts/effect_manager.gd",
            "extends Node\n\nfunc start():\n\tpass\n",
        )
        .file(
            "crate/src/types.rs",
            "pub struct Node {\n    pub id: u32,\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        edges_to(graph, "file:scripts/effect_manager.gd", "extends", "Node"),
        ["struct Node @crate/src/types.rs:1 exact-match 0.5"],
        "{}",
        graph.report()
    );
}

/// An Objective-C C call `GoFunc(1)` beside a Go function and a Go method of
/// the name: C call syntax is no message, so the scope filters leave the
/// function. `export` is the function's file.
fn objc_call_into_go(export: &str) -> Project {
    const DIR: &str = "bridge/lib/a/b";
    Project::new()
        .file("go.mod", "module example.com/bridge\n\ngo 1.22\n")
        .file(&format!("{DIR}/export.go"), export)
        .file(
            &format!("{DIR}/t.go"),
            "package main\n\ntype T struct{}\n\nfunc (t *T) GoFunc() {}\n",
        )
        .file(
            &format!("{DIR}/caller.m"),
            "#import <Foundation/Foundation.h>\n\nvoid call(void) {\n  GoFunc(1);\n}\n",
        )
}

/// #211: a survivor the scope filters cut out of several candidates, in
/// another code family than the reference's, scores 0.5 as upstream's does,
/// and the language gate keeps it across a bridge: the Go function cgo
/// exports to C is the Objective-C call's target.
#[test]
fn a_survivor_from_another_code_family_crosses_a_bridge_at_0_5() {
    let project = objc_call_into_go(
        "package main\n\nimport \"C\"\n\n//export GoFunc\nfunc GoFunc(x C.int) C.int { return x }\n\nfunc main() {}\n",
    )
    .index();
    let graph = project.graph();
    assert_eq!(
        edges_to(graph, "function call", "calls", "GoFunc"),
        ["function GoFunc @bridge/lib/a/b/export.go:6 exact-match 0.5"],
        "{}",
        graph.report()
    );
}

/// Without a bridge the language gate drops that survivor: an Objective-C
/// call does not reach a Go function cgo does not export.
#[test]
fn a_survivor_from_another_code_family_without_a_bridge_stays_unresolved() {
    let project = objc_call_into_go(
        "package main\n\nfunc GoFunc(x int) int { return x }\n\nfunc main() {}\n",
    )
    .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edges_to(graph, "function call", "calls", "GoFunc"),
        Vec::<String>::new(),
        "{report}"
    );
    assert_eq!(
        graph
            .unresolved_matching("function call", "calls", "GoFunc")
            .len(),
        1,
        "{report}"
    );
}

/// A survivor in the reference's own language scores as a lone candidate,
/// though the language has no code family: a GDScript `extends BaseThing`
/// reaches the one class of the name once the enum entry beside it is
/// filtered out.
#[test]
fn a_survivor_in_the_references_own_language_scores_as_a_lone_candidate() {
    let project = Project::new()
        .file("project.godot", "[application]\nconfig/name=\"x\"\n")
        .file(
            "scripts/base_thing.gd",
            "class_name BaseThing\nextends Node\n\nfunc hello():\n\tpass\n",
        )
        .file(
            "scripts/kinds.gd",
            "extends Node\n\nenum Kind { BaseThing, Other }\n",
        )
        .file(
            "scripts/child.gd",
            "extends BaseThing\n\nfunc start():\n\tpass\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        edges_to(graph, "file:scripts/child.gd", "extends", "BaseThing"),
        ["class BaseThing @scripts/base_thing.gd:1 exact-match 0.9"],
        "{}",
        graph.report()
    );
}

/// Upstream `name-match-language-family.test.ts` (#3052, its four cases in
/// one tree): the one candidate of a name is judged by language family, so
/// a TSX component's call to the one TypeScript helper of the name is no
/// cross-language guess; and C, C++ and Objective-C, whose files share one
/// table of names, rank as one language, so an Objective-C or C++ call into
/// C reaches the one definition, or the nearer of two. TypeScript and TSX
/// still rank as their own languages: a `.ts` file's
/// `this.app.store.scheduleCapture()` means the `.ts` Store's method, not
/// the `.tsx` App's beside it.
#[test]
fn name_matching_reads_language_families() {
    let project = Project::new()
        .file(
            "web/ui/Row.tsx",
            "export function Row() { return <div>{formatDate(new Date())}</div>; }\n",
        )
        .file(
            "web/lib/fmt.ts",
            "function formatDate(d: Date) { return d.toISOString(); }\n",
        )
        .file(
            "web/components/App.tsx",
            "export class App {\n  store = new Store();\n  scheduleCapture() { return 1; }\n  render() { return <div />; }\n}\n",
        )
        .file(
            "web/components/App.clipboard.ts",
            "export class AppClipboard {\n  constructor(private app: any) {}\n  paste() {\n    this.app.store.scheduleCapture();\n  }\n}\n",
        )
        .file(
            "web/store/store.ts",
            "export class Store {\n  scheduleCapture() { return 2; }\n}\n",
        )
        .file(
            "native/app/init.c",
            "void inputError(int code) { (void)code; }\n",
        )
        .file(
            "native/app/posix_thread.c",
            "void setTls(int *slot) { (void)slot; }\n",
        )
        .file(
            "native/win/win32_thread.c",
            "void setTls(int *slot) { (void)slot; }\n",
        )
        .file(
            "native/app/window.m",
            "#import <Foundation/Foundation.h>\n\nvoid makeCurrent(int *slot) {\n  setTls(slot);\n  inputError(1);\n}\n",
        )
        .file("native/app/clock.c", "long getTime(void) { return 1; }\n")
        .file("native/win/clock_win.c", "long getTime(void) { return 2; }\n")
        .file("native/app/main.cpp", "long run() {\n  return getTime();\n}\n")
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edges_to(graph, "function Row", "calls", "formatDate"),
        ["function formatDate @web/lib/fmt.ts:1 exact-match 0.9"],
        "{report}"
    );
    let paste = edges_to(
        graph,
        "method AppClipboard::paste",
        "calls",
        "scheduleCapture",
    );
    assert_eq!(paste.len(), 1, "{report}");
    assert!(
        paste[0].starts_with("method Store::scheduleCapture @web/store/store.ts:2 "),
        "{paste:?}\n{report}"
    );
    assert_eq!(
        edges_to(graph, "function makeCurrent", "calls", "inputError"),
        ["function inputError @native/app/init.c:1 exact-match 0.9"],
        "{report}"
    );
    let set_tls = edges_to(graph, "function makeCurrent", "calls", "setTls");
    assert_eq!(set_tls.len(), 1, "{report}");
    assert!(
        set_tls[0].starts_with("function setTls @native/app/posix_thread.c:1 exact-match "),
        "{set_tls:?}\n{report}"
    );
    let get_time = edges_to(
        graph,
        "function run @native/app/main.cpp",
        "calls",
        "getTime",
    );
    assert_eq!(get_time.len(), 1, "{report}");
    assert!(
        get_time[0].starts_with("function getTime @native/app/clock.c:1 exact-match "),
        "{get_time:?}\n{report}"
    );
}
