//! What a Rust name a `use` binds, or a path writes, links to through the
//! real pipeline: `use` bindings by Rust's scopes and module paths along the
//! crate's module tree. Ports upstream's `rust-use-call`, `rust-use-scopes`,
//! `rust-crate-roots`, `rust-module-path-call` (#3014, `3f8e8b0f`),
//! `rust-use-path-module` (#2702), `rust-path-same-file` (#2711, #2713),
//! `rust-glob-use-items` (#2714), `rust-private-item-scope` and the Rust
//! cases of `reference-target-kind` (#2692), each at `461a5d87`, one project
//! per upstream fixture.

use crate::support::{Graph, Indexed, Project};

fn index(files: &[(&str, &str)]) -> Indexed {
    let mut project = Project::new();
    for (path, contents) in files {
        project = project.file(path, contents);
    }
    project.index()
}

/// `kind qualifiedName file:line` of a node.
fn described(graph: &Graph, id: &str) -> String {
    let node = graph.node(id).expect("an edge's target node");
    format!(
        "{} {} {}:{}",
        node.kind, node.qualified_name, node.file_path, node.start_line
    )
}

/// The `calls` targets of the function `name` in `file`, as `kind
/// qualifiedName file:line`, sorted (upstream `rust-use-call`'s `calls`).
fn calls(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let caller = graph
        .nodes
        .iter()
        .find(|node| node.file_path == file && node.name == name && node.kind == "function")
        .unwrap_or_else(|| panic!("no function {name} in {file}\n{}", graph.report()));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.source == caller.id)
        .map(|edge| described(graph, &edge.target))
        .collect();
    out.sort();
    out
}

/// The `kind` targets of the nodes of `file` (those named `name`, when
/// given), as `kind qualifiedName file:line`, sorted (upstream's
/// `describeEdges`).
fn edges_of(graph: &Graph, file: &str, kind: &str, name: Option<&str>) -> Vec<String> {
    let from: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && name.is_none_or(|name| node.name == name))
        .map(|node| node.id.as_str())
        .collect();
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind && from.contains(&edge.source.as_str()))
        .map(|edge| described(graph, &edge.target))
        .collect();
    out.sort();
    out
}

/// The files of the functions named `take` that the function `name` in
/// `file` calls, sorted (upstream `rust-use-scopes`' `takes`).
fn takes(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let caller = graph
        .nodes
        .iter()
        .find(|node| node.file_path == file && node.name == name && node.kind == "function")
        .unwrap_or_else(|| panic!("no function {name} in {file}\n{}", graph.report()));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.source == caller.id)
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|node| node.name == "take")
        .map(|node| node.file_path.clone())
        .collect();
    out.sort();
    out
}

/// What `name`, written in `file`, links to through an edge of one of
/// `kinds`, as `file@line` of each target, deduplicated and sorted
/// (upstream's `targetsOf`).
fn targets_of(graph: &Graph, file: &str, name: &str, kinds: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| kinds.contains(&edge.kind.as_str()))
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|node| node.file_path == file)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|node| node.name == name)
        .map(|node| format!("{}@{}", node.file_path, node.start_line))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What `file` links `name` to on `line`, as `kind qualifiedName
/// file@line`, deduplicated and sorted (upstream's `targetsOn`).
fn targets_on(graph: &Graph, file: &str, line: i64, name: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.line == Some(line))
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|node| node.file_path == file)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|node| node.name == name)
        .map(|node| {
            format!(
                "{} {} {}@{}",
                node.kind, node.qualified_name, node.file_path, node.start_line
            )
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn strings(items: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = items.iter().map(|item| (*item).to_string()).collect();
    out.sort();
    out
}

// ----- rust-use-call (#3014, PR #2308's cases) ------------------------------

const USE_CALL_UTIL: &str = "pub struct Buf;
impl Buf { pub fn take(&self) {} }
pub fn outer() {
    fn take() {}
    take();
}
pub fn take() {}
";

const USE_CALL_CALLER: &str = "use crate::util::take;
pub fn imported() { take(); }
pub fn shadowed() {
    fn take() {}
    take();
}
pub fn parameter(take: fn()) { take(); }
pub fn destructured((take, _): (fn(), i32)) { take(); }
pub fn type_label(callback: fn(take: i32)) { take(); }
pub fn generic<T: Fn(i32)>(callback: T) { take(); }
pub fn after_binding() {
    take();
    let take = || {};
    take();
}
";

const USE_CALL_SCOPED: &str = "pub fn first() {
    use crate::util::take;
    take();
}
pub fn second() {
    use crate::a::take;
    take();
}
";

const USE_CALL_OUTER_SHADOW: &str = "fn take() {}
pub fn imported_in_block() {
    use crate::util::take;
    take();
}
pub fn inner_import(take: fn()) {
    {
        use crate::util::take;
        take();
    }
}
pub fn before_binding() {
    use crate::util::take;
    take();
    let take = || {};
}
";

fn use_call_project() -> Indexed {
    index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nexternal = \"1\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod a;\npub mod util;\npub mod caller;\npub mod child;\npub mod method_only;\npub fn root_take() {}\npub enum Root { RootGood(i32) }\n",
        ),
        (
            "src/a.rs",
            "pub fn take() {}\npub fn consume() {}\npub fn selected() {}\npub enum Noise { take }\n",
        ),
        ("src/util.rs", USE_CALL_UTIL),
        (
            "src/method_only.rs",
            "pub struct Buf;\nimpl Buf { pub fn take(&self) {} }\n",
        ),
        ("src/caller.rs", USE_CALL_CALLER),
        (
            "src/alias.rs",
            "use crate::util::take as consume;\npub fn aliased() { consume(); }\n",
        ),
        (
            "src/group.rs",
            "use crate::{util::{take as selected}, a::{take as other}};\npub fn grouped() { selected(); }\npub fn second() { other(); }\n",
        ),
        (
            "src/child/mod.rs",
            "use super::util::take;\nuse self::util::take as local_take;\npub fn parent() { take(); }\npub fn child() { local_take(); }\n",
        ),
        ("src/child/util.rs", "pub fn take() {}\n"),
        ("src/scoped.rs", USE_CALL_SCOPED),
        ("src/outer_shadow.rs", USE_CALL_OUTER_SHADOW),
        (
            "src/tests_mod.rs",
            "pub fn tested_helper() {}\n#[cfg(test)]\nmod tests {\n    use super::tested_helper;\n    fn uses() { tested_helper(); }\n}\n",
        ),
        (
            "src/external.rs",
            "use external::take as consume;\npub fn external_call() { consume(); }\n",
        ),
        ("src/models.rs", "pub enum E { Good(i32) }\n"),
        (
            "src/model_decoy.rs",
            "pub enum E { Real(i32) }\nmod hidden { pub enum E { Good(i32) } }\n",
        ),
        (
            "src/model_decoy_call.rs",
            "use crate::model_decoy::E::Good;\npub fn model_decoy() { Good(1); }\n",
        ),
        (
            "src/variant.rs",
            "use crate::models::E::Good;\npub fn variant() { Good(1); }\n",
        ),
        (
            "src/variant_alias.rs",
            "use crate::models::E::Good as Build;\npub fn alias_variant() { Build(1); }\n",
        ),
        (
            "src/root_call.rs",
            "use crate::root_take as consume;\npub fn root_call() { consume(); }\n",
        ),
        (
            "src/root_variant.rs",
            "use crate::Root::RootGood;\npub fn root_variant() { RootGood(1); }\n",
        ),
        (
            "src/same_file.rs",
            "fn same_take() {}\nuse self::same_take as consume;\npub fn same_file() { consume(); }\n",
        ),
        (
            "src/inline_reexport.rs",
            "#[cfg(unix)]\nmod imp { pub fn lone() {} }\npub use imp::*;\nuse self::lone as aliased;\npub fn via_alias() { aliased(); }\npub fn via_path() { crate::inline_reexport::lone(); }\n",
        ),
        (
            "src/duplicate.rs",
            "#[cfg(unix)]\npub fn take() {}\n#[cfg(windows)]\npub fn take() {}\n",
        ),
        (
            "src/duplicate_call.rs",
            "use crate::duplicate::take;\npub fn duplicate_call() { take(); }\n",
        ),
        (
            "tests/bad_inline.rs",
            "mod hidden { mod support { pub mod panic; } }\nuse support::panic::test_panic;\npub fn bad_inline() { test_panic(); }\n",
        ),
        ("tests/support/panic.rs", "pub fn test_panic() {}\n"),
        (
            "src/sync.rs",
            "use crate::a::take;\npub fn synced() { take(); }\n",
        ),
        (
            "src/unicode.rs",
            "use crate::util::take;\npub fn unicode() { let crab = \"🦀Я\"; take(); }\n",
        ),
        (
            "src/unicode_scoped.rs",
            "pub fn unicode_scoped() { let crab = \"🦀Я\"; { use crate::util::take as consume; consume(); } }\n",
        ),
        (
            "crates/one/Cargo.toml",
            "[package]\nname = \"one\"\nversion = \"0.1.0\"\n",
        ),
        ("crates/one/src/lib.rs", "pub mod util;\n"),
        (
            "crates/one/src/util.rs",
            "pub fn take() {}\npub fn only_in_one() {}\n",
        ),
        (
            "crates/two/Cargo.toml",
            "[package]\nname = \"two\"\nversion = \"0.1.0\"\n",
        ),
        ("crates/two/src/lib.rs", "pub mod util;\npub mod caller;\n"),
        ("crates/two/src/util.rs", "pub fn take() {}\n"),
        (
            "crates/two/src/caller.rs",
            "use crate::util::take;\nuse one::util::only_in_one;\npub fn workspace_call() { take(); }\npub fn cross_crate() { only_in_one(); }\n",
        ),
    ])
}

const TAKE: &str = "function take src/util.rs:7";

/// Upstream #3014 (`rust-use-call.test.ts`, every case but the sync one):
/// a bare call a `use` binds reaches the item that `use`'s path names,
/// where the `use` is in scope — a block's own `use` before its module's,
/// a rename, an enum's variant — and nothing when a local binds the name.
#[test]
fn pr3014_a_bare_call_a_use_binds_reaches_what_the_use_names() {
    let project = use_call_project();
    let graph = project.graph();
    let report = graph.report();
    let a_take = "function take src/a.rs:1";
    for (file, function, expected) in [
        // Chooses the imported free function among same-name methods and functions.
        ("src/caller.rs", "imported", vec![TAKE]),
        // Follows an alias even when no declaration carries its local name.
        ("src/alias.rs", "aliased", vec![TAKE]),
        ("src/group.rs", "grouped", vec![TAKE]),
        ("src/group.rs", "second", vec![a_take]),
        // Anchors self and super imports on the current module.
        ("src/child/mod.rs", "parent", vec![TAKE]),
        (
            "src/child/mod.rs",
            "child",
            vec!["function take src/child/util.rs:1"],
        ),
        // Keeps block-local imports in their own scopes.
        ("src/scoped.rs", "first", vec![TAKE]),
        ("src/scoped.rs", "second", vec![a_take]),
        // Does not replace a local function or parameter with an imported function.
        (
            "src/caller.rs",
            "shadowed",
            vec!["function shadowed::take src/caller.rs:4"],
        ),
        ("src/caller.rs", "parameter", vec![]),
        ("src/caller.rs", "destructured", vec![]),
        ("src/caller.rs", "type_label", vec![TAKE]),
        ("src/caller.rs", "generic", vec![TAKE]),
        ("src/caller.rs", "after_binding", vec![TAKE]),
        // Lets a closer use shadow an outer declaration, and ignores later let bindings.
        ("src/outer_shadow.rs", "imported_in_block", vec![TAKE]),
        ("src/outer_shadow.rs", "inner_import", vec![TAKE]),
        ("src/outer_shadow.rs", "before_binding", vec![TAKE]),
        // Does not guess a target for an alias or an enum variant it cannot follow.
        ("src/external.rs", "external_call", vec![]),
        ("src/model_decoy_call.rs", "model_decoy", vec![]),
        // Leaves an import it cannot follow to the general resolution, as before.
        (
            "crates/two/src/caller.rs",
            "cross_crate",
            vec!["function only_in_one crates/one/src/util.rs:2"],
        ),
        (
            "src/tests_mod.rs",
            "uses",
            vec!["function tested_helper src/tests_mod.rs:1"],
        ),
        // Links nothing through a module its crate does not hold where the
        // `use` is written: `support` is declared only inside `hidden`.
        ("tests/bad_inline.rs", "bad_inline", vec![]),
        // Reaches an inline module's function through the module's re-export.
        (
            "src/inline_reexport.rs",
            "via_alias",
            vec!["function lone src/inline_reexport.rs:2"],
        ),
        (
            "src/inline_reexport.rs",
            "via_path",
            vec!["function lone src/inline_reexport.rs:2"],
        ),
        // Takes the first of two #[cfg] variants of the imported function.
        (
            "src/duplicate_call.rs",
            "duplicate_call",
            vec!["function take src/duplicate.rs:2"],
        ),
        // Keeps a variant attached to its imported enum, a renamed one too.
        (
            "src/variant.rs",
            "variant",
            vec!["enum_member E::Good src/models.rs:1"],
        ),
        (
            "src/variant_alias.rs",
            "alias_variant",
            vec!["enum_member E::Good src/models.rs:1"],
        ),
        (
            "src/root_variant.rs",
            "root_variant",
            vec!["enum_member Root::RootGood src/lib.rs:7"],
        ),
        // Binds crate-root functions and same-file aliases.
        (
            "src/root_call.rs",
            "root_call",
            vec!["function root_take src/lib.rs:6"],
        ),
        (
            "src/same_file.rs",
            "same_file",
            vec!["function same_take src/same_file.rs:1"],
        ),
        // Uses UTF-16 source columns after Cyrillic and emoji on the call line.
        ("src/unicode.rs", "unicode", vec![TAKE]),
        ("src/unicode_scoped.rs", "unicode_scoped", vec![TAKE]),
        // Resolves crate relative to the caller rather than another package.
        (
            "crates/two/src/caller.rs",
            "workspace_call",
            vec!["function take crates/two/src/util.rs:1"],
        ),
        // Before the sync case's edit.
        ("src/sync.rs", "synced", vec![a_take]),
    ] {
        assert_eq!(
            calls(graph, file, function),
            strings(&expected),
            "{file} {function}\n{report}"
        );
    }
}

/// Upstream #3014 ("refreshes the exact binding after a source edit and
/// sync").
#[test]
fn pr3014_a_use_edited_in_a_sync_rebinds_its_call() {
    let mut project = use_call_project();
    assert_eq!(
        calls(project.graph(), "src/sync.rs", "synced"),
        ["function take src/a.rs:1"]
    );
    project.write(
        "src/sync.rs",
        "use crate::util::take;\npub fn synced() { take(); }\n",
    );
    let graph = project.sync();
    assert_eq!(
        calls(graph, "src/sync.rs", "synced"),
        [TAKE],
        "{}",
        graph.report()
    );
}

// ----- rust-use-scopes (#3014) ----------------------------------------------

const SCOPES_BLOCKS: &str = "use crate::a::take;
pub fn outer() { take(); }
pub fn inner() { { use crate::b::take; take(); } }
pub fn sibling() { { use crate::b::take; } { take(); } }
pub fn after() { { use crate::b::take; } take(); }
pub fn two() { use crate::c::take; take(); }
pub fn three() { take(); }
";

const SCOPES_PARAMS: &str = "use crate::util::take;
pub fn root(take: fn()) { take(); }
pub fn body(take: fn()) { use crate::other::take; take(); }
pub fn block(take: fn()) { { use crate::other::take; take(); } }
pub fn closure() { let _ = |take: fn()| take(); }
pub fn nested(take: fn()) { fn inner() { take(); } }
";

const SCOPES_LETS: &str = "use crate::util::take;
use crate::util::noop;
pub fn outer_let() { let take = || {}; take(); }
pub fn initializer() { let take: fn() = { take(); noop }; }
pub fn inner_use() { let take = || {}; { use crate::other::take; take(); } }
pub fn inner_let() { { let take = || {}; take(); } }
pub fn if_let(v: Option<fn()>) { if let Some(take) = v { take(); } }
pub fn after_if_let(v: Option<fn()>) { if let Some(take) = v { } take(); }
pub fn holds_fn() { let take = take; take(); }
pub fn holds_generic() { let take = take::<u8>; take(); }
pub fn holds_path() { let take = crate::other::take; take(); }
";

const SCOPES_LITERALS: &str = "use crate::real::take;
// use crate::wrong::take;
/* use crate::wrong::take; */
const NORMAL: &str = \"use crate::wrong::take; { }\";
const RAW: &str = r##\"use crate::wrong::take; mod fake {\"##;
pub fn call() { take(); }
";

const SCOPES_MACROS: &str = "macro_rules! items { ($($i:item)*) => { $($i)* } }
items! {
    use crate::b::take;
}
pub fn call() { take(); }
pub fn local() { use crate::c::take; take(); }
";

const SCOPES_CFGS: &str = "cfg_if::cfg_if! {
    if #[cfg(unix)] {
        use crate::b::take;
    } else {
        use crate::b::take;
    }
}
pub fn call() { take(); }
pub fn local() { use crate::c::take; take(); }
";

/// Upstream #3014 (`rust-use-scopes.test.ts`, all six cases): a `use` in a
/// block binds its name in that block alone, a nested block's own `use`
/// comes before its function's and its module's, a parameter, a `let`
/// (after its statement) or a closure's parameter is the local a call
/// reaches unless a `use` in a block inside it is nearer, a `let` holding a
/// function by its path is that function, a `use` in a comment or a string
/// binds nothing, and one in a macro's braces at the module's level is the
/// module's.
#[test]
fn pr3014_a_use_binds_its_name_in_its_scope_and_a_local_hides_it() {
    let take = "pub fn take() {}\npub fn noop() {}\n";
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod c;\npub mod other;\npub mod util;\npub mod real;\npub mod wrong;\npub mod blocks;\npub mod params;\npub mod lets;\npub mod literals;\npub mod macros;\npub mod cfgs;\n",
        ),
        ("src/a.rs", take),
        ("src/b.rs", take),
        ("src/c.rs", take),
        ("src/other.rs", take),
        ("src/util.rs", take),
        ("src/real.rs", take),
        ("src/wrong.rs", take),
        ("src/blocks.rs", SCOPES_BLOCKS),
        ("src/params.rs", SCOPES_PARAMS),
        ("src/lets.rs", SCOPES_LETS),
        ("src/literals.rs", SCOPES_LITERALS),
        ("src/macros.rs", SCOPES_MACROS),
        ("src/cfgs.rs", SCOPES_CFGS),
    ]);
    let graph = project.graph();
    let report = graph.report();
    for (file, function, expected) in [
        // A block's own use wins where it is, and no further.
        ("src/blocks.rs", "outer", vec!["src/a.rs"]),
        ("src/blocks.rs", "inner", vec!["src/b.rs"]),
        ("src/blocks.rs", "sibling", vec!["src/a.rs"]),
        ("src/blocks.rs", "after", vec!["src/a.rs"]),
        ("src/blocks.rs", "two", vec!["src/c.rs"]),
        ("src/blocks.rs", "three", vec!["src/a.rs"]),
        // A parameter, unless a use in the body or a block in it is nearer.
        ("src/params.rs", "root", vec![]),
        ("src/params.rs", "body", vec!["src/other.rs"]),
        ("src/params.rs", "block", vec!["src/other.rs"]),
        ("src/params.rs", "closure", vec![]),
        // A nested `fn` sees no parameter of the function around it.
        ("src/params.rs", "inner", vec!["src/util.rs"]),
        // A let from its statement on, in its own block.
        ("src/lets.rs", "outer_let", vec![]),
        ("src/lets.rs", "initializer", vec!["src/util.rs"]),
        ("src/lets.rs", "inner_use", vec!["src/other.rs"]),
        ("src/lets.rs", "inner_let", vec![]),
        ("src/lets.rs", "if_let", vec![]),
        ("src/lets.rs", "after_if_let", vec!["src/util.rs"]),
        // The function a let holds by its path (serde's `let test = test::<i8>;`).
        ("src/lets.rs", "holds_fn", vec!["src/util.rs"]),
        ("src/lets.rs", "holds_generic", vec!["src/util.rs"]),
        ("src/lets.rs", "holds_path", vec!["src/other.rs"]),
        // No use in a comment or a string.
        ("src/literals.rs", "call", vec!["src/real.rs"]),
        // A use in a macro's braces at the module's level is the module's.
        ("src/macros.rs", "call", vec!["src/b.rs"]),
        ("src/macros.rs", "local", vec!["src/c.rs"]),
        ("src/cfgs.rs", "call", vec!["src/b.rs"]),
        ("src/cfgs.rs", "local", vec!["src/c.rs"]),
    ] {
        assert_eq!(
            takes(graph, file, function),
            strings(&expected),
            "{file} {function}\n{report}"
        );
    }
}

// ----- rust-crate-roots (#3014) ---------------------------------------------

/// Upstream #3014 (`rust-crate-roots.test.ts`, both cases): the root a
/// path's `crate::` names is the one the manifest places — a `[[bin]]` with
/// a `path` of its own — and a package whose manifest writes its `name`
/// after an array is still that package.
#[test]
fn pr3014_crate_names_the_root_its_manifest_places() {
    let bin = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"ripgrep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nbench = false\npath = \"crates/core/main.rs\"\nname = \"rg\"\n",
        ),
        (
            "crates/core/main.rs",
            "mod flags;\nmod messages;\n\nfn main() {\n    let _ = messages::errored();\n}\n",
        ),
        (
            "crates/core/messages.rs",
            "pub fn errored() -> bool {\n    false\n}\n",
        ),
        (
            "crates/core/flags/mod.rs",
            "pub mod parse;\npub mod doc;\n\npub enum Category {\n    Input,\n}\n",
        ),
        (
            "crates/core/flags/parse.rs",
            "pub fn lookup() -> usize {\n    1\n}\n",
        ),
        (
            "crates/core/flags/doc.rs",
            "use crate::flags::Category;\n\npub fn generate() -> usize {\n    crate::flags::parse::lookup()\n}\n",
        ),
        // Namesakes the paths must not reach.
        (
            "crates/core/flags/doc/parse.rs",
            "pub fn lookup() -> usize {\n    2\n}\n",
        ),
        (
            "crates/core/other.rs",
            "pub fn errored() -> bool {\n    true\n}\npub enum Category {\n    Output,\n}\n",
        ),
    ]);
    let graph = bin.graph();
    let report = graph.report();
    assert_eq!(
        edges_of(graph, "crates/core/flags/doc.rs", "calls", Some("generate")),
        ["function lookup crates/core/flags/parse.rs:1"],
        "{report}"
    );
    assert_eq!(
        edges_of(graph, "crates/core/flags/doc.rs", "imports", None),
        ["enum Category crates/core/flags/mod.rs:4"],
        "{report}"
    );
    assert_eq!(
        edges_of(graph, "crates/core/main.rs", "calls", Some("main")),
        ["function errored crates/core/messages.rs:1"],
        "{report}"
    );

    let member = index(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"core-lib\"]\n"),
        (
            "core-lib/Cargo.toml",
            "[package]\ncategories = [\"asynchronous\", \"network-programming\"]\ndescription = \"Core types\"\nedition = \"2021\"\nname = \"core-lib\"\nversion = \"0.1.0\"\n",
        ),
        ("core-lib/src/lib.rs", "pub mod body;\npub mod other;\n"),
        (
            "core-lib/src/body.rs",
            "pub struct Body;\n\n#[cfg(test)]\nmod tests {\n    use crate::body::Body;\n}\n",
        ),
        ("core-lib/src/other.rs", "pub struct Body;\n"),
    ]);
    let graph = member.graph();
    assert_eq!(
        edges_of(graph, "core-lib/src/body.rs", "imports", None),
        ["struct Body core-lib/src/body.rs:1"],
        "{}",
        graph.report()
    );
}

// ----- rust-module-path-call (#3014, 3f8e8b0f) -----------------------------

const MODULE_PATH_LIB: &str = "mod util;
mod only;
mod a;
mod caller;
mod importer;
mod handle;
mod worker;
mod twice;
mod inline_reexport;
mod fs;
mod uses_std;
mod b;
mod x;
mod types;
mod type_;
mod decoy_list;
mod uses_config;
mod walks;
mod plat;

pub struct Config;

pub fn root_fn() -> usize {
    0
}

pub fn via_self() -> usize {
    self::util::take(1)
}
";

const MODULE_PATH_TESTED: &str = "mod shared;

pub fn tested_helper() -> usize {
    4
}

#[cfg(test)]
mod tests {
    use super::tested_helper;

    fn via_inline_super() -> usize {
        super::shared::helper() + tested_helper()
    }
}
";

const MODULE_PATH_WALKS: &str = "pub fn via_reexport() -> usize {
    crate::types::make_list()
}

pub fn via_glob() -> usize {
    crate::type_::list()
}

pub fn via_macro_reexport() -> usize {
    crate::plat::open()
}

pub fn via_block_std() {
    use std::fs;
    let _ = fs::read(\"config.toml\");
}
";

const MODULE_PATH_TWICE: &str = "#[cfg(test)]
mod tests {
    pub fn pick() -> usize {
        0
    }
}

pub fn pick() -> usize {
    1
}

pub fn via_twice() -> usize {
    crate::twice::pick()
}
";

const MODULE_PATH_INLINE_REEXPORT: &str = "#[cfg(unix)]
mod imp {
    pub fn lone() {}
}
pub use imp::*;

pub fn via_inline() {
    crate::inline_reexport::lone();
}
";

const MODULE_PATH_USES_STD: &str = "use std::fs;

pub fn loads() {
    let _ = fs::read(\"config.toml\");
}
";

const MODULE_PATH_UTIL: &str = "pub struct Buf;

impl Buf {
    pub fn take(&self, n: usize) -> usize {
        n
    }
}

pub trait Take {
    fn take(&self) -> usize;
}

fn outer() -> usize {
    fn take() -> usize {
        0
    }
    take()
}

pub fn take(n: usize) -> usize {
    n
}
";

const MODULE_PATH_ONLY: &str = "pub struct Only;

impl Only {
    pub fn grab(&self) -> usize {
        0
    }
}
";

const MODULE_PATH_DEEP: &str = "pub struct Deep;

impl Deep {
    pub fn get(&self) -> usize {
        0
    }
}

pub fn get() -> usize {
    1
}
";

const MODULE_PATH_WORKER: &str = "pub use crate::handle::Handle;
mod dump;

pub trait Lock {
    type Handle;
}

pub struct Guard;

impl Lock for Guard {
    type Handle = u8;
}
";

const MODULE_PATH_CALLER: &str = "use crate::util;

pub fn via_crate() -> usize {
    crate::util::take(1)
}

pub fn via_super() -> usize {
    super::util::take(1)
}

pub fn via_module() -> usize {
    util::take(1)
}

pub fn via_nested() -> usize {
    crate::a::b::get()
}

pub fn via_method_only() -> usize {
    crate::only::grab()
}

pub fn via_missing() -> usize {
    crate::nowhere::take(1)
}
";

/// The `calls` targets of the first node named `name` in `file` (upstream
/// `rust-module-path-call`'s `callsFrom`).
fn calls_from(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let from = graph
        .nodes
        .iter()
        .find(|node| node.file_path == file && node.name == name)
        .unwrap_or_else(|| panic!("no {name} in {file}\n{}", graph.report()));
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.source == from.id)
        .map(|edge| described(graph, &edge.target))
        .collect();
    out.sort();
    out
}

/// Upstream #3014 and `3f8e8b0f` (`rust-module-path-call.test.ts`, all 12
/// cases): a call or `use` through a module path is the free item that
/// module declares, passes on or globs in, walked along the crate's modules
/// from the one the path is written in; never a method, an associated type
/// or a function's local item; nothing for a module the project lacks or one
/// a `use` takes from std.
#[test]
fn pr3014_a_module_path_reaches_the_item_its_module_holds() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", MODULE_PATH_LIB),
        (
            "src/b/mod.rs",
            "pub mod c;\npub fn helper() -> usize {\n    1\n}\n",
        ),
        (
            "src/b/c.rs",
            "pub fn helper() -> usize {\n    2\n}\npub fn via_bare_super() -> usize {\n    super::helper()\n}\npub fn via_bare_crate() -> usize {\n    crate::root_fn()\n}\n",
        ),
        (
            "src/x/mod.rs",
            "pub mod tested;\npub mod shared;\npub struct Config;\npub fn root_fn() -> usize {\n    9\n}\n",
        ),
        ("src/x/shared.rs", "pub fn helper() -> usize {\n    3\n}\n"),
        ("src/x/tested.rs", MODULE_PATH_TESTED),
        (
            "src/x/tested/shared.rs",
            "pub fn helper() -> usize {\n    5\n}\n",
        ),
        (
            "src/types/mod.rs",
            "mod list;\npub use self::list::make_list;\n",
        ),
        (
            "src/types/list.rs",
            "pub fn make_list() -> usize {\n    6\n}\n",
        ),
        (
            "src/decoy_list.rs",
            "pub fn make_list() -> usize {\n    7\n}\n",
        ),
        (
            "src/type_/mod.rs",
            "pub mod prelude;\npub use prelude::*;\n\npub struct Type;\n\nimpl Type {\n    pub fn list() -> usize {\n        8\n    }\n}\n",
        ),
        (
            "src/type_/prelude.rs",
            "pub fn list() -> usize {\n    9\n}\n",
        ),
        ("src/uses_config.rs", "use crate::{Config};\n"),
        (
            "src/plat/mod.rs",
            "cfg_if::cfg_if! {\n    if #[cfg(unix)] {\n        mod unix;\n        pub use self::unix::open;\n    }\n}\n",
        ),
        ("src/plat/unix.rs", "pub fn open() -> usize {\n    10\n}\n"),
        ("src/decoy_open.rs", "pub fn open() -> usize {\n    11\n}\n"),
        ("src/walks.rs", MODULE_PATH_WALKS),
        ("src/twice.rs", MODULE_PATH_TWICE),
        ("src/inline_reexport.rs", MODULE_PATH_INLINE_REEXPORT),
        (
            "src/fs/mod.rs",
            "pub fn read(path: &str) -> usize {\n    path.len()\n}\n",
        ),
        ("src/uses_std.rs", MODULE_PATH_USES_STD),
        ("src/util.rs", MODULE_PATH_UTIL),
        ("src/only.rs", MODULE_PATH_ONLY),
        ("src/a/mod.rs", "pub mod b;\n"),
        ("src/a/b.rs", MODULE_PATH_DEEP),
        ("src/importer.rs", "use crate::util::take;\n"),
        ("src/handle.rs", "pub struct Handle;\n"),
        ("src/worker.rs", MODULE_PATH_WORKER),
        ("src/worker/dump.rs", "use super::Handle;\n"),
        ("src/caller.rs", MODULE_PATH_CALLER),
    ]);
    let graph = project.graph();
    let report = graph.report();
    let take = "function take src/util.rs:20";
    for (file, function, expected) in [
        // The free function the module declares, never a method or local fn.
        ("src/caller.rs", "via_crate", vec![take]),
        ("src/caller.rs", "via_super", vec![take]),
        ("src/caller.rs", "via_module", vec![take]),
        ("src/lib.rs", "via_self", vec![take]),
        // A nested module path walks to its file.
        (
            "src/caller.rs",
            "via_nested",
            vec!["function get src/a/b.rs:9"],
        ),
        // Nothing when the module declares no such free function, or is not indexed.
        ("src/caller.rs", "via_method_only", vec![]),
        ("src/caller.rs", "via_missing", vec![]),
        // The module's own item before a namesake in a module it declares inline.
        (
            "src/twice.rs",
            "via_twice",
            vec!["function pick src/twice.rs:8"],
        ),
        // An inline module's item the module passes on, from the module's own file.
        (
            "src/inline_reexport.rs",
            "via_inline",
            vec!["function lone src/inline_reexport.rs:3"],
        ),
        // A path through a module a `use` takes from std is std's.
        ("src/uses_std.rs", "loads", vec![]),
        ("src/walks.rs", "via_block_std", vec![]),
        // `super` and `crate` with no module between them and the item.
        (
            "src/b/c.rs",
            "via_bare_super",
            vec!["function helper src/b/mod.rs:2"],
        ),
        (
            "src/b/c.rs",
            "via_bare_crate",
            vec!["function root_fn src/lib.rs:23"],
        ),
        // `super` in an inline module is the module of its file.
        (
            "src/x/tested.rs",
            "via_inline_super",
            vec![
                "function helper src/x/tested/shared.rs:1",
                "function tested_helper src/x/tested.rs:3",
            ],
        ),
        // An item the module passes on with a `pub use`, or a glob of one.
        (
            "src/walks.rs",
            "via_reexport",
            vec!["function make_list src/types/list.rs:1"],
        ),
        (
            "src/walks.rs",
            "via_glob",
            vec!["function list src/type_/prelude.rs:1"],
        ),
        (
            "src/walks.rs",
            "via_macro_reexport",
            vec!["function open src/plat/unix.rs:1"],
        ),
    ] {
        assert_eq!(
            calls_from(graph, file, function),
            strings(&expected),
            "{file} {function}\n{report}"
        );
    }
    // A use of the function binds to it.
    assert_eq!(
        edges_of(graph, "src/importer.rs", "imports", None),
        [take],
        "{report}"
    );
    // A use never binds an associated type of the module's impl or trait.
    let dump = edges_of(graph, "src/worker/dump.rs", "imports", None);
    assert!(
        !dump.iter().any(|target| target.contains("src/worker.rs")),
        "{dump:?}\n{report}"
    );
    // `super` in an inline module: the use of its file's item.
    assert_eq!(
        edges_of(graph, "src/x/tested.rs", "imports", None),
        ["function tested_helper src/x/tested.rs:3"],
        "{report}"
    );
    // `use crate::{Item}` binds the crate root's item.
    assert_eq!(
        edges_of(graph, "src/uses_config.rs", "imports", None),
        ["struct Config src/lib.rs:21"],
        "{report}"
    );
}

// ----- rust-use-path-module (#2702) -----------------------------------------

const TOKIO_SYNC_MOD: &str = "macro_rules! cfg_sync {
    ($($item:item)*) => { $( $item )* }
}

cfg_sync! {
    mod mutex;
    pub use mutex::{Mutex, MutexGuard};

    pub(crate) mod notify;

    pub mod broadcast;
    pub mod watch;
}

pub mod futures {
    pub use super::notify::Notified;

    pub struct Ready;
}
";

const TOKIO_SYNC_WATCH: &str = "macro_rules! sender {
    () => { pub struct Sender; }
}

sender!();

pub struct Receiver<T> {
    shared: T,
}

pub fn channel<T>(init: T) -> Receiver<T> {
    Receiver { shared: init }
}
";

const TOKIO_SIGNAL_MOD: &str = "use crate::sync::futures::{Notified, Ready};
use crate::sync::watch::{channel, Receiver, Sender};
use crate::sync::Mutex;
use crate::gen::Thing;

pub fn make(lock: Mutex<u8>) -> Receiver<()> {
    channel(())
}

pub fn send(tx: Sender) {}

pub fn wait(n: Notified, r: Ready, t: Thing) {}
";

const TOKIO_PIPE: &str = "pub struct Receiver {
    fd: i32,
}

pub struct Sender {
    fd: i32,
}

pub fn channel() -> Receiver {
    Receiver { fd: 0 }
}
";

fn use_path_tokio() -> Indexed {
    index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"tokio\", \"tokio-stream\"]\n",
        ),
        (
            "tokio/Cargo.toml",
            "[package]\nname = \"tokio\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "tokio/src/lib.rs",
            "pub mod fs;\npub mod net;\npub mod signal;\npub mod sync;\nmod loom;\n",
        ),
        // Namesakes in modules that sort ahead of `sync`.
        (
            "tokio/src/fs/mod.rs",
            "pub struct Ready;\n\npub struct Notified;\n",
        ),
        ("tokio/src/loom/mod.rs", "pub(crate) struct Mutex<T>(T);\n"),
        ("tokio/src/net/mod.rs", "pub mod unix;\n"),
        ("tokio/src/net/unix/mod.rs", "pub mod pipe;\n"),
        ("tokio/src/net/unix/pipe.rs", TOKIO_PIPE),
        ("tokio/src/sync/mod.rs", TOKIO_SYNC_MOD),
        (
            "tokio/src/sync/mutex.rs",
            "pub struct Mutex<T> {\n    value: T,\n}\n\npub struct MutexGuard;\n",
        ),
        ("tokio/src/sync/notify.rs", "pub struct Notified;\n"),
        (
            "tokio/src/sync/broadcast.rs",
            "use super::Mutex;\n\npub fn tail(lock: Mutex<u64>) {}\n",
        ),
        ("tokio/src/sync/watch.rs", TOKIO_SYNC_WATCH),
        ("tokio/src/signal/mod.rs", TOKIO_SIGNAL_MOD),
        // Generated at build time: the path's module has no file to read.
        ("tokio/src/signal/thing.rs", "pub struct Thing;\n"),
        (
            "tokio/tests/sync_watch.rs",
            "use tokio::sync::watch::Receiver;\n\nfn rx(r: Receiver<u8>) -> Receiver<u8> {\n    r\n}\n",
        ),
        (
            "tokio-stream/Cargo.toml",
            "[package]\nname = \"tokio-stream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ntokio = { path = \"../tokio\" }\n",
        ),
        ("tokio-stream/src/lib.rs", "pub mod wrappers;\n"),
        (
            "tokio-stream/src/wrappers/mod.rs",
            "mod watch;\npub use watch::stream;\n",
        ),
        (
            "tokio-stream/src/wrappers/watch.rs",
            "use tokio::sync::watch::Receiver;\n\npub fn stream<T>(rx: Receiver<T>) -> Receiver<T> {\n    rx\n}\n",
        ),
    ])
}

/// Upstream #2702 (`rust-use-path-module.test.ts`, the first fixture's
/// cases but the sync one): a name a `use` binds is the item of the module
/// its path walks — its own items, what it re-exports (macro-wrapped too)
/// and the modules declared inline — from tokio's own files, its tests and
/// a crate that depends on it; nothing for a module with no such item, or
/// for a module the project does not hold.
#[test]
fn pr2702_a_name_a_use_binds_is_the_item_of_the_module_its_path_walks() {
    let project = use_path_tokio();
    let graph = project.graph();
    let report = graph.report();
    let watch = vec!["tokio/src/sync/watch.rs@7"];
    for (file, name, kinds, expected) in [
        (
            "tokio/src/signal/mod.rs",
            "Receiver",
            &["references"][..],
            watch.clone(),
        ),
        (
            "tokio/tests/sync_watch.rs",
            "Receiver",
            &["references"][..],
            watch.clone(),
        ),
        (
            "tokio-stream/src/wrappers/watch.rs",
            "Receiver",
            &["references"][..],
            watch.clone(),
        ),
        // What the module re-exports, inside a macro too.
        (
            "tokio/src/signal/mod.rs",
            "Mutex",
            &["references"][..],
            vec!["tokio/src/sync/mutex.rs@1"],
        ),
        // `use super::Mutex` starts from the parent module.
        (
            "tokio/src/sync/broadcast.rs",
            "Mutex",
            &["references"][..],
            vec!["tokio/src/sync/mutex.rs@1"],
        ),
        // Into a module declared inline, and what it re-exports.
        (
            "tokio/src/signal/mod.rs",
            "Ready",
            &["references"][..],
            vec!["tokio/src/sync/mod.rs@18"],
        ),
        (
            "tokio/src/signal/mod.rs",
            "Notified",
            &["references"][..],
            vec!["tokio/src/sync/notify.rs@1"],
        ),
        // A call the same way.
        (
            "tokio/src/signal/mod.rs",
            "channel",
            &["calls"][..],
            vec!["tokio/src/sync/watch.rs@11"],
        ),
        // Nothing when the module holds no such item the index knows.
        (
            "tokio/src/signal/mod.rs",
            "Sender",
            &["references"][..],
            vec![],
        ),
        // Nothing when the path's module is none the project holds: no
        // file, declaration or `use` gives `crate::gen`, and `signal`'s
        // own `thing.rs` is no item of it.
        (
            "tokio/src/signal/mod.rs",
            "Thing",
            &["references"][..],
            vec![],
        ),
    ] {
        assert_eq!(
            targets_of(graph, file, name, kinds),
            strings(&expected),
            "{file} {name}\n{report}"
        );
    }
}

/// Upstream #2702 ("reads an edited `use` afresh on sync").
#[test]
fn pr2702_an_edited_use_is_read_afresh_on_sync() {
    let mut project = use_path_tokio();
    project.write(
        "tokio/src/sync/broadcast.rs",
        "use crate::loom::Mutex;\n\npub fn tail(lock: Mutex<u64>) {}\n",
    );
    let graph = project.sync();
    assert_eq!(
        targets_of(
            graph,
            "tokio/src/sync/broadcast.rs",
            "Mutex",
            &["references"]
        ),
        ["tokio/src/loom/mod.rs@1"],
        "{}",
        graph.report()
    );
}

/// Upstream #2702 (the second fixture, "what a Rust module re-exports, when
/// its names have more than one meaning"): a name `use`d as a macro still
/// comes in as a trait through a glob; a re-export of another crate's type
/// leaves the project's, another cfg's, in scope; a module whose file a
/// `#[path]` names says nothing about its items.
#[test]
fn pr2702_a_reexported_name_with_more_than_one_meaning() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"clap\", \"clap_builder\", \"clap_derive\"]\n",
        ),
        (
            "clap/Cargo.toml",
            "[package]\nname = \"clap\"\nversion = \"0.1.0\"\n\n[dependencies]\nclap_builder = { path = \"../clap_builder\" }\nclap_derive = { path = \"../clap_derive\" }\n",
        ),
        (
            "clap/src/lib.rs",
            "pub use clap_builder::*;\n\n#[cfg(feature = \"derive\")]\npub use clap_derive::{Parser, ValueEnum};\n",
        ),
        (
            "clap_builder/Cargo.toml",
            "[package]\nname = \"clap_builder\"\nversion = \"0.1.0\"\n",
        ),
        (
            "clap_builder/src/lib.rs",
            "mod derive;\n\npub use crate::derive::{Parser, ValueEnum};\n",
        ),
        (
            "clap_builder/src/derive.rs",
            "pub trait Parser {}\n\npub trait ValueEnum {}\n",
        ),
        (
            "clap_derive/Cargo.toml",
            "[package]\nname = \"clap_derive\"\nversion = \"0.1.0\"\n\n[lib]\nproc-macro = true\n",
        ),
        (
            "clap_derive/src/lib.rs",
            "use proc_macro::TokenStream;\n\n#[proc_macro_derive(ValueEnum)]\npub fn value_enum(input: TokenStream) -> TokenStream {\n    input\n}\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nclap = { path = \"../clap\" }\nglobal-hotkey = \"0.6\"\n",
        ),
        (
            "app/src/lib.rs",
            "mod desktop;\nmod mobile_shortcut;\nmod shell;\nmod shortcut;\nmod sys;\nmod user;\n",
        ),
        (
            "app/src/shell.rs",
            "use clap::ValueEnum;\n\npub enum Shell {\n    Bash,\n}\n\nimpl ValueEnum for Shell {}\n",
        ),
        // One cfg re-exports another crate's type, the other the project's.
        (
            "app/src/shortcut.rs",
            "#[cfg(not(target_os = \"ios\"))]\npub use global_hotkey::HotKey;\n\n#[cfg(target_os = \"ios\")]\npub use crate::mobile_shortcut::*;\n",
        ),
        ("app/src/mobile_shortcut.rs", "pub struct HotKey;\n"),
        (
            "app/src/desktop.rs",
            "use crate::shortcut::HotKey;\n\npub fn register(key: HotKey) {}\n",
        ),
        // A module a `#[path]` puts in another file on one target.
        (
            "app/src/sys/mod.rs",
            "#[cfg(target_os = \"ios\")]\n#[path = \"ios.rs\"]\nmod imp;\n\n#[cfg(not(target_os = \"ios\"))]\nmod imp;\n\npub use imp::Handle;\n",
        ),
        ("app/src/sys/imp.rs", "pub use std::fs::File as Handle;\n"),
        ("app/src/sys/ios.rs", "pub struct Handle;\n"),
        (
            "app/src/user.rs",
            "use crate::sys::Handle;\n\npub fn open(handle: Handle) {}\n",
        ),
    ]);
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        targets_of(graph, "app/src/shell.rs", "ValueEnum", &["implements"]),
        ["clap_builder/src/derive.rs@3"],
        "{report}"
    );
    assert_eq!(
        targets_of(graph, "app/src/desktop.rs", "HotKey", &["references"]),
        ["app/src/mobile_shortcut.rs@1"],
        "{report}"
    );
    assert_eq!(
        targets_of(graph, "app/src/user.rs", "Handle", &["references"]),
        ["app/src/sys/ios.rs@1"],
        "{report}"
    );
}

// ----- rust-path-same-file (#2711, #2713) -----------------------------------

const SAME_FILE_EXHAUSTIVENESS: &str = "use crate::ast;

pub enum Pattern {
    Variable,
}

pub fn check(pattern: &ast::Pattern) -> bool {
    true
}

pub fn own() -> Pattern {
    Pattern::Variable
}
";

const SAME_FILE_ERROR: &str = "use std::{error, fmt, io};

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub struct Error;

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Ok(())
    }
}

impl error::Error for Error {}
";

const SAME_FILE_POSITION: &str = "pub enum Source {
    Record { first: bool },
}

pub enum Builder {
    Record { fields: usize },
}

pub fn source() -> Source {
    Source::Record { first: true }
}

mod inner {
    pub struct Cell;
}

pub fn cell() -> inner::Cell {
    inner::Cell
}

mod flat {
pub struct Flat;
}

pub fn flat() -> flat::Flat {
    flat::Flat
}

mod outer {
    pub struct Shell;
    pub mod deep {
        pub struct Shell;
    }
}

pub fn shell() -> outer::Shell {
    todo!()
}
";

/// Upstream #2711 and #2713 (`rust-path-same-file.test.ts`, all seven
/// cases): a name written through a path is an item of what the path names
/// — a module, a type or a crate — and an item of the file the path is
/// written in only when the path leads there: an inline `mod` of the file,
/// read from its braces, the item's own type, or the file's own module.
#[test]
fn pr2711_a_path_names_the_module_type_or_crate_it_writes() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"rt\"\nversion = \"0.1.0\"\n\n[dependencies]\nmio = \"1\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod ast;\npub mod error;\npub mod exhaustiveness;\npub mod interest;\npub mod os_str;\npub mod position;\n",
        ),
        (
            "src/ast.rs",
            "pub enum Pattern {\n    Int,\n    Discard,\n}\n",
        ),
        ("src/exhaustiveness.rs", SAME_FILE_EXHAUSTIVENESS),
        ("src/error/mod.rs", SAME_FILE_ERROR),
        (
            "src/interest.rs",
            "pub struct Interest(usize);\n\nimpl Interest {\n    pub fn to_mio(self) -> mio::Interest {\n        todo!()\n    }\n}\n",
        ),
        (
            "src/os_str.rs",
            "pub struct OsStr;\n\nimpl OsStr {\n    pub fn as_os_str(&self) -> &std::ffi::OsStr {\n        todo!()\n    }\n}\n",
        ),
        ("src/position.rs", SAME_FILE_POSITION),
    ]);
    let graph = project.graph();
    let report = graph.report();
    for (file, line, name, expected) in [
        (
            "src/exhaustiveness.rs",
            7,
            "Pattern",
            vec!["enum Pattern src/ast.rs@1"],
        ),
        (
            "src/exhaustiveness.rs",
            11,
            "Pattern",
            vec!["enum Pattern src/exhaustiveness.rs@3"],
        ),
        // std through `io::`, `fmt::` and `error::`, whatever the file is called.
        ("src/error/mod.rs", 8, "Error", vec![]),
        ("src/error/mod.rs", 14, "Result", vec![]),
        ("src/error/mod.rs", 19, "Error", vec![]),
        // An outside crate through its own name or `std::`.
        ("src/interest.rs", 4, "Interest", vec![]),
        ("src/os_str.rs", 4, "OsStr", vec![]),
        // The variant of the enum the path writes.
        (
            "src/position.rs",
            10,
            "Record",
            vec!["enum_member Source::Record src/position.rs@2"],
        ),
        // Still an inline module's item.
        (
            "src/position.rs",
            17,
            "Cell",
            vec!["struct Cell src/position.rs@14"],
        ),
        // An inline module read from its braces.
        (
            "src/position.rs",
            25,
            "Flat",
            vec!["struct Flat src/position.rs@22"],
        ),
        (
            "src/position.rs",
            36,
            "Shell",
            vec!["struct Shell src/position.rs@30"],
        ),
    ] {
        assert_eq!(
            targets_on(graph, file, line, name),
            strings(&expected),
            "{file}:{line} {name}\n{report}"
        );
    }
}

/// Upstream #2711 (the second fixture): through a module a `use` binds, a
/// path names an item of a crate that `use`'s path can reach — tokio's
/// `io::Handle` under `use crate::runtime::io` is its own, not tokio-test's.
#[test]
fn pr2711_a_path_through_a_used_module_names_an_item_its_crate_reaches() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"rt\", \"rt-test\"]\n",
        ),
        (
            "rt/Cargo.toml",
            "[package]\nname = \"rt\"\nversion = \"0.1.0\"\n\n[dev-dependencies]\nrt-test = { path = \"../rt-test\" }\n",
        ),
        ("rt/src/lib.rs", "pub mod runtime;\n"),
        ("rt/src/runtime/mod.rs", "pub mod io;\npub mod signal;\n"),
        ("rt/src/runtime/io/mod.rs", "pub struct Handle;\n"),
        (
            "rt/src/runtime/signal.rs",
            "use crate::runtime::io;\n\npub struct Handle;\n\npub fn new(io_handle: &io::Handle) -> Handle {\n    Handle\n}\n",
        ),
        (
            "rt-test/Cargo.toml",
            "[package]\nname = \"rt-test\"\nversion = \"0.1.0\"\n\n[dependencies]\nrt = { path = \"../rt\" }\n",
        ),
        ("rt-test/src/lib.rs", "pub mod io;\n"),
        ("rt-test/src/io.rs", "pub struct Handle;\n"),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_on(graph, "rt/src/runtime/signal.rs", 5, "Handle"),
        [
            "struct Handle rt/src/runtime/io/mod.rs@1",
            "struct Handle rt/src/runtime/signal.rs@3",
        ],
        "{}",
        graph.report()
    );
}

// ----- rust-glob-use-items (#2714) ------------------------------------------

const GLOB_DIOXUS_LIB: &str = "pub use dioxus_core::Ok;
pub use dioxus_hooks as hooks;

pub mod error;
pub mod types;

pub mod prelude {
    pub use crate::hooks::*;
    pub use crate::macros::*;
    pub use dioxus_core::{Element, ScopeId};
}
";

const GLOB_APP_MAIN: &str = "mod a;
mod error;
mod run;
mod types;

use dioxus::prelude::*;

fn app(scope: ScopeId) -> Element {
    let count = use_signal(0);
    use_effect();
    None
}

fn parse() -> Result<u8, ()> {
    Ok(1)
}

fn main() {}
";

/// Upstream #2714 (`rust-glob-use-items.test.ts`, all five cases): a name
/// only a glob brings in is an item of the module the glob walks to, through
/// another crate's re-exports and a crate passed on as a module; each
/// module passes on only what it re-exports; `use super::*` brings in the
/// parent's items, not a sibling module's; a glob over another crate's
/// module is that module, not a namesake of this crate's.
#[test]
fn pr2714_a_name_a_glob_brings_in_is_an_item_of_the_globbed_module() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"core\", \"dioxus\", \"hooks\", \"rsx\"]\n",
        ),
        (
            "dioxus/Cargo.toml",
            "[package]\nname = \"dioxus\"\nversion = \"0.1.0\"\n\n[dependencies]\ndioxus-core = { path = \"../core\" }\ndioxus-hooks = { path = \"../hooks\" }\n",
        ),
        ("dioxus/src/lib.rs", GLOB_DIOXUS_LIB),
        (
            "dioxus/src/error.rs",
            "pub type Result<T> = std::result::Result<T, String>;\n",
        ),
        ("dioxus/src/types.rs", "pub struct Config;\n"),
        (
            "core/Cargo.toml",
            "[package]\nname = \"dioxus-core\"\nversion = \"0.1.0\"\n",
        ),
        (
            "core/src/lib.rs",
            "pub type Element = Option<u8>;\n\npub struct ScopeId(pub usize);\n\n#[allow(non_snake_case)]\npub fn Ok<T>(value: T) -> Result<T, ()> {\n    Result::Ok(value)\n}\n",
        ),
        (
            "hooks/Cargo.toml",
            "[package]\nname = \"dioxus-hooks\"\nversion = \"0.1.0\"\n\n[dependencies]\ndioxus-core = { path = \"../core\" }\n",
        ),
        (
            "hooks/src/lib.rs",
            "mod use_effect;\nmod use_signal;\n\npub use use_effect::*;\npub use use_signal::*;\n",
        ),
        (
            "hooks/src/use_effect.rs",
            "use dioxus_core::*;\n\npub fn use_effect() {}\n",
        ),
        (
            "hooks/src/use_signal.rs",
            "pub fn use_signal<T>(init: T) -> T {\n    init\n}\n",
        ),
        // Namesakes nothing brings in.
        (
            "rsx/Cargo.toml",
            "[package]\nname = \"dioxus-rsx\"\nversion = \"0.1.0\"\n",
        ),
        (
            "rsx/src/lib.rs",
            "pub struct Element;\n\npub struct ScopeId;\n\npub fn use_signal() {}\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndioxus = { path = \"../dioxus\" }\n",
        ),
        ("app/src/main.rs", GLOB_APP_MAIN),
        ("app/src/a/mod.rs", "mod b;\nmod c;\n\npub fn helper() {}\n"),
        (
            "app/src/a/b.rs",
            "use super::*;\n\npub fn run() {\n    helper();\n}\n",
        ),
        // A sibling's function: `use super::*` brings in the module `c`, not what it declares.
        ("app/src/a/c.rs", "pub fn helper() {}\n"),
        (
            "app/src/error.rs",
            "pub type Result<T> = std::result::Result<T, ()>;\n",
        ),
        ("app/src/types.rs", "pub struct Config;\n"),
        (
            "app/src/run.rs",
            "use crate::error::*;\nuse dioxus::types::*;\n\npub fn go(config: Config) -> Result<()> {\n    Ok(())\n}\n",
        ),
    ]);
    let graph = project.graph();
    let report = graph.report();
    for (file, name, kinds, expected) in [
        (
            "app/src/main.rs",
            "Element",
            &["references"][..],
            vec!["core/src/lib.rs@1"],
        ),
        (
            "app/src/main.rs",
            "ScopeId",
            &["references"][..],
            vec!["core/src/lib.rs@3"],
        ),
        (
            "app/src/main.rs",
            "use_signal",
            &["calls"][..],
            vec!["hooks/src/use_signal.rs@1"],
        ),
        (
            "app/src/main.rs",
            "use_effect",
            &["calls"][..],
            vec!["hooks/src/use_effect.rs@3"],
        ),
        // `Ok(1)` is std's: the prelude never re-exports dioxus-core's `Ok`.
        ("app/src/main.rs", "Ok", &["calls"][..], vec![]),
        (
            "app/src/a/b.rs",
            "helper",
            &["calls"][..],
            vec!["app/src/a/mod.rs@4"],
        ),
        (
            "app/src/run.rs",
            "Config",
            &["references"][..],
            vec!["dioxus/src/types.rs@1"],
        ),
        (
            "app/src/run.rs",
            "Result",
            &["references"][..],
            vec!["app/src/error.rs@1"],
        ),
    ] {
        assert_eq!(
            targets_of(graph, file, name, kinds),
            strings(&expected),
            "{file} {name}\n{report}"
        );
    }
}

// ----- rust-private-item-scope (#2692) --------------------------------------

const PRIVATE_PATCH: &str = "mod jump;

type Result<T, E = PatchError> = std::result::Result<T, E>;

pub struct PatchError;

fn checksum(bytes: &[u8]) -> u32 {
    bytes.len() as u32
}

pub fn apply(bytes: &[u8]) -> Result<u32> {
    Ok(checksum(bytes))
}
";

const PRIVATE_NOTIFY_TEST: &str = "use facade::Thing;
use helper::task::spawn;

#[test]
fn notified() {
    let _task = spawn(());
}

fn keep(thing: Thing) -> Thing {
    thing
}
";

/// Upstream #2692 (`rust-private-item-scope.test.ts`, the first fixture's
/// four cases): a type alias records its visibility, and a private item is
/// out of scope outside its module and the modules inside it — dioxus's
/// private `type Result` in `src/codegen/patch.rs` never takes `use
/// crate::Result`.
#[test]
fn pr2692_a_private_item_stays_in_its_module() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/main.rs",
            "mod error;\nmod codegen;\nmod serve;\nmod watch;\n\npub(crate) use error::*;\npub(crate) use codegen::*;\n\nfn main() {}\n",
        ),
        (
            "src/error.rs",
            "pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;\n\npub struct Error;\n",
        ),
        (
            "src/codegen/mod.rs",
            "mod patch;\n\npub(crate) use patch::*;\n",
        ),
        ("src/codegen/patch.rs", PRIVATE_PATCH),
        // A module inside `patch` sees its private items.
        (
            "src/codegen/patch/jump.rs",
            "use super::*;\n\npub fn jump(bytes: &[u8]) -> Result<u32> {\n    Ok(checksum(bytes))\n}\n",
        ),
        (
            "src/serve.rs",
            "use crate::Result;\n\npub fn serve() -> Result<()> {\n    Ok(())\n}\n",
        ),
        (
            "src/watch.rs",
            "use crate::{Error, Result};\n\npub fn watch() -> Result<(), Error> {\n    Ok(())\n}\n\nfn checksum(bytes: &[u8]) -> u32 {\n    bytes.len() as u32\n}\n\npub fn scan(bytes: &[u8]) -> u32 {\n    checksum(bytes)\n}\n",
        ),
    ]);
    let graph = project.graph();
    let report = graph.report();
    let aliases = |file: &str| -> Vec<Option<String>> {
        graph
            .nodes
            .iter()
            .filter(|node| node.file_path == file && node.kind == "type_alias")
            .map(|node| node.visibility.clone())
            .collect()
    };
    assert_eq!(aliases("src/error.rs"), [Some("public".to_string())]);
    assert_eq!(
        aliases("src/codegen/patch.rs"),
        [Some("private".to_string())]
    );
    for (file, name, kinds, expected) in [
        (
            "src/serve.rs",
            "Result",
            &["references"][..],
            "src/error.rs@1",
        ),
        (
            "src/watch.rs",
            "Result",
            &["references"][..],
            "src/error.rs@1",
        ),
        (
            "src/codegen/patch.rs",
            "Result",
            &["references"][..],
            "src/codegen/patch.rs@3",
        ),
        (
            "src/codegen/patch/jump.rs",
            "Result",
            &["references"][..],
            "src/codegen/patch.rs@3",
        ),
        (
            "src/codegen/patch/jump.rs",
            "checksum",
            &["calls"][..],
            "src/codegen/patch.rs@7",
        ),
        ("src/watch.rs", "checksum", &["calls"][..], "src/watch.rs@7"),
        (
            "src/codegen/patch.rs",
            "checksum",
            &["calls"][..],
            "src/codegen/patch.rs@7",
        ),
    ] {
        assert_eq!(
            targets_of(graph, file, name, kinds),
            [expected],
            "{file} {name}\n{report}"
        );
    }
}

/// Upstream #2692 (the second fixture, "a name a Rust `use` binds, across a
/// workspace"): a `use` path's name is an item of the crate the path names,
/// or one that crate re-exports from a crate it depends on (renamed, outside
/// the members), and a private item stays in its own module.
#[test]
fn pr2692_a_name_a_use_binds_is_an_item_of_the_crate_its_path_names() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"examples\", \"facade\", \"helper\"]\n\n[workspace.dependencies]\nhelper = { path = \"helper\" }\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nfacade = { path = \"../facade\" }\n\n[dev-dependencies]\nhelper.workspace = true\n",
        ),
        ("app/src/lib.rs", "mod io;\n"),
        ("app/src/io/mod.rs", "mod blocking;\n"),
        // A private namesake nearer the test than the crate it names.
        (
            "app/src/io/blocking.rs",
            "fn spawn<F: FnOnce()>(f: F) {\n    f()\n}\n\npub(crate) fn run() {\n    spawn(|| {});\n}\n",
        ),
        ("app/tests/notify.rs", PRIVATE_NOTIFY_TEST),
        // Nothing depends on the examples crate: its `pub fn spawn` is no one else's.
        (
            "examples/Cargo.toml",
            "[package]\nname = \"examples\"\nversion = \"0.1.0\"\n\n[dependencies]\napp = { path = \"../app\" }\n",
        ),
        (
            "examples/custom.rs",
            "mod runtime {\n    pub fn spawn<T>(task: T) -> T {\n        task\n    }\n}\n\nfn main() {\n    runtime::spawn(());\n}\n",
        ),
        // A facade re-exports a crate it depends on: renamed, and no member of the workspace.
        (
            "facade/Cargo.toml",
            "[package]\nname = \"facade\"\nversion = \"0.1.0\"\n\n[dependencies]\nshared = { package = \"shared-types\", path = \"../types\" }\n",
        ),
        ("facade/src/lib.rs", "pub use shared::Thing;\n"),
        (
            "helper/Cargo.toml",
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        ),
        ("helper/src/lib.rs", "pub mod task;\n"),
        (
            "helper/src/task.rs",
            "pub fn spawn<T>(task: T) -> T {\n    task\n}\n",
        ),
        (
            "types/Cargo.toml",
            "[package]\nname = \"shared-types\"\nversion = \"0.1.0\"\n",
        ),
        ("types/src/lib.rs", "pub struct Thing;\n"),
    ]);
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        targets_of(graph, "app/tests/notify.rs", "spawn", &["calls"]),
        ["helper/src/task.rs@1"],
        "{report}"
    );
    assert_eq!(
        targets_of(graph, "app/tests/notify.rs", "Thing", &["references"]),
        ["types/src/lib.rs@1"],
        "{report}"
    );
    assert_eq!(
        targets_of(graph, "app/src/io/blocking.rs", "spawn", &["calls"]),
        ["app/src/io/blocking.rs@1"],
        "{report}"
    );
}

// ----- this port's negatives -------------------------------------------------

/// Two globs that both bring in an item of one name don't compile, and leave
/// the bare name unlinked, whichever module sorts first.
#[test]
fn two_globs_bringing_in_one_name_link_neither() {
    for (first, second) in [("alpha", "beta"), ("beta", "alpha")] {
        let lib = format!("mod {first};\nmod {second};\nmod run;\n");
        let run = format!(
            "use crate::{first}::*;\nuse crate::{second}::*;\n\npub fn run() {{\n    helper();\n}}\n"
        );
        let project = index(&[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            ),
            ("src/lib.rs", &lib),
            ("src/alpha.rs", "pub fn helper() {}\n"),
            ("src/beta.rs", "pub fn helper() {}\n"),
            ("src/run.rs", &run),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/run.rs", "run"),
            Vec::<String>::new(),
            "{first}, {second}\n{}",
            graph.report()
        );
    }
}

/// A path dependency that leaves the project root is an outside crate: a
/// `use` of it never names the project's namesake, and its manifest is not
/// read.
#[test]
fn a_path_dependency_outside_the_root_is_an_outside_crate() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nshared = { path = \"../shared\" }\n",
        ),
        ("src/lib.rs", "mod thing;\nmod run;\n"),
        ("src/thing.rs", "pub struct Thing;\n"),
        (
            "src/run.rs",
            "use shared::Thing;\n\npub fn keep(thing: Thing) -> Thing {\n    thing\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/run.rs", "Thing", &["references"]),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// A private module item is out of reach from outside its module through a
/// path too: `crate::patch::checksum` from another module names nothing.
#[test]
fn a_private_item_is_out_of_reach_from_outside_its_module() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "mod patch;\nmod run;\n"),
        (
            "src/patch.rs",
            "fn checksum() -> u32 {\n    0\n}\n\npub fn apply() -> u32 {\n    checksum()\n}\n",
        ),
        (
            "src/run.rs",
            "use crate::patch::checksum;\n\npub fn run() -> u32 {\n    checksum()\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/run.rs", "run"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    assert_eq!(
        calls(graph, "src/patch.rs", "apply"),
        ["function checksum src/patch.rs:1"],
        "{}",
        graph.report()
    );
}

const APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";

/// [`APP_MANIFEST`] in the 2021 edition, whose `use` paths start from the
/// module they are written in.
const APP_2021_MANIFEST: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// Upstream #2711, #3014: a path from `std` or `core` is the standard
/// library's, beside a project module of the name its head or its next
/// segment spells, and in the file of a namesake too: `core::take()` in a
/// crate root that declares `mod core`, `std::mem::Discriminant` beside
/// `src/mem.rs` and `std::ffi::OsStr` in `src/ffi.rs`, which declares an
/// `OsStr`, stay unresolved.
#[test]
fn a_path_from_a_std_root_is_the_standard_librarys_beside_a_module_of_its_name() {
    let project = index(&[
        ("Cargo.toml", APP_MANIFEST),
        (
            "src/lib.rs",
            "mod core;\nmod ffi;\nmod mem;\nmod run;\n\npub fn go() {\n    core::take();\n}\n",
        ),
        ("src/core.rs", "pub fn take() {}\n"),
        (
            "src/ffi.rs",
            "pub struct OsStr;\n\npub fn wrap(s: &std::ffi::OsStr) -> usize {\n    0\n}\n",
        ),
        ("src/mem.rs", "pub struct Discriminant;\n"),
        (
            "src/run.rs",
            "pub fn hold(d: std::mem::Discriminant<u8>) -> usize {\n    0\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/lib.rs", "go"),
            targets_of(graph, "src/run.rs", "Discriminant", &["references"]),
            targets_of(graph, "src/ffi.rs", "OsStr", &["references"]),
        ),
        (
            Vec::<String>::new(),
            Vec::<String>::new(),
            Vec::<String>::new()
        ),
        "{}",
        graph.report()
    );
}

/// Upstream #2711, #2714, #3014: a path from a crate the manifest depends
/// on, and a glob over one, are that crate's, beside a project module of its
/// name: `mio::Interest` is not `src/net/mio.rs`'s, `serde::to_string()` is
/// not the crate root's `mod serde`'s, and `use serde::*` brings in nothing
/// of `src/util/serde.rs`.
#[test]
fn a_path_from_a_dependency_is_that_crates_beside_a_module_of_its_name() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nmio = \"1\"\nserde = \"1\"\n",
        ),
        ("src/lib.rs", "mod net;\nmod serde;\nmod util;\nmod run;\n"),
        ("src/net.rs", "pub mod mio;\n"),
        ("src/net/mio.rs", "pub struct Interest;\n"),
        ("src/serde.rs", "pub fn to_string() {}\n"),
        ("src/util.rs", "pub mod serde;\n"),
        ("src/util/serde.rs", "pub fn to_text() {}\n"),
        (
            "src/run.rs",
            "use serde::*;\n\npub fn wait(i: mio::Interest) {}\n\npub fn go() {\n    to_text();\n}\n\npub fn send() {\n    serde::to_string();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            targets_of(graph, "src/run.rs", "Interest", &["references"]),
            calls(graph, "src/run.rs", "go"),
            calls(graph, "src/run.rs", "send"),
        ),
        (
            Vec::<String>::new(),
            Vec::<String>::new(),
            Vec::<String>::new()
        ),
        "{}",
        graph.report()
    );
}

/// Upstream #3014: the import a `use` records under its first segment
/// (`use log::info;` records `log`) is no item of the module: a glob of the
/// module still brings in the crate's own `log`.
#[test]
fn an_import_a_use_records_is_no_item_of_its_module() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlog = \"0.4\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod util;\npub mod a;\n\npub fn go() {\n    crate::a::log();\n}\n",
        ),
        ("src/util.rs", "pub fn log() {}\n"),
        (
            "src/a.rs",
            "use log::info;\npub use crate::util::*;\n\npub fn f() {\n    info!(\"x\");\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/lib.rs", "go"),
        ["function log src/util.rs:1"],
        "{}",
        graph.report()
    );
}

/// Upstream #3014: a `use` path read as a 2015 path, from the crate's root
/// (here, as the manifest writes no `edition`, every bare one is):
/// `use util::helper;` in `src/other/a.rs` is the root's `util`, not
/// `src/other/util.rs`.
#[test]
fn a_use_path_the_module_cant_walk_starts_from_the_crate_root() {
    let project = index(&[
        ("Cargo.toml", APP_MANIFEST),
        ("src/lib.rs", "mod util;\nmod other;\n"),
        ("src/util.rs", "pub fn helper() {}\n"),
        ("src/other.rs", "pub mod util;\npub mod a;\n"),
        ("src/other/util.rs", "pub fn helper() {}\n"),
        (
            "src/other/a.rs",
            "use util::helper;\n\npub fn go() {\n    helper();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/other/a.rs", "helper", &["imports"]),
        ["src/util.rs@1"],
        "{}",
        graph.report()
    );
}

/// [`APP_MANIFEST`] with the 2015 edition written.
const APP_2015_MANIFEST: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2015\"\n";

/// A bare path to `util::helper` written in `src/other.rs`, the root's
/// `util` beside it: a module's `use`, a block's, a block's `use` of the
/// path's head, a glob, and a call through the path itself.
const OTHER_USE: &str = "use util::helper;\n\npub fn go() {\n    helper();\n}\n";
const OTHER_BLOCK_USE: &str = "pub fn go() {\n    use util::helper;\n    helper();\n}\n";
const OTHER_BLOCK_HEAD_USE: &str = "pub fn go() {\n    use util;\n    util::helper();\n}\n";
const OTHER_GLOB: &str = "use util::*;\n\npub fn go() {\n    helper();\n}\n";
const OTHER_PATH: &str = "pub fn go() {\n    util::helper();\n}\n";

/// A crate whose root declares `util` and `other`, `src/other.rs` being
/// `other` (and declaring a `util` of its own with `own`), under
/// `manifest` (none for a tree no manifest covers).
fn edition_project(manifest: Option<&str>, other: &str, own: bool) -> Indexed {
    let other = if own {
        format!("pub mod util;\n{other}")
    } else {
        other.to_string()
    };
    let mut files = vec![
        ("src/lib.rs", "mod util;\nmod other;\n".to_string()),
        ("src/util.rs", "pub fn helper() {}\n".to_string()),
        ("src/other.rs", other),
    ];
    if let Some(manifest) = manifest {
        files.push(("Cargo.toml", manifest.to_string()));
    }
    if own {
        files.push(("src/other/util.rs", "pub fn helper() {}\n".to_string()));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    index(&files)
}

const ROOT_HELPER: &str = "function helper src/util.rs:1";
const OWN_HELPER: &str = "function helper src/other/util.rs:1";

/// Rust 2015 reads every bare `use` path from the crate's root, a block's
/// and a glob's too, so in a crate whose manifest writes no `edition`, or
/// `"2015"`, `use util::helper;` in `src/other.rs` is the root's `util`
/// though `other` declares one of its own.
#[test]
fn a_bare_use_path_of_a_2015_crate_starts_from_the_crates_root() {
    for manifest in [APP_MANIFEST, APP_2015_MANIFEST] {
        for (other, own) in [
            (OTHER_USE, true),
            (OTHER_BLOCK_USE, true),
            (OTHER_BLOCK_HEAD_USE, true),
            (OTHER_GLOB, true),
            (OTHER_USE, false),
        ] {
            let project = edition_project(Some(manifest), other, own);
            let graph = project.graph();
            assert_eq!(
                calls(graph, "src/other.rs", "go"),
                [ROOT_HELPER],
                "{manifest:?} {other:?} own util: {own}\n{}",
                graph.report()
            );
        }
    }
}

/// From the 2018 edition on, and in a tree no manifest covers, a bare
/// `use` path starts from the module it is written in, and only there:
/// `use util::helper;` in `src/other.rs` is `other`'s own `util`, and
/// nothing where `other` declares none. An `edition` no Rust release names
/// reads as a later one. Nor is a `use` the module can't follow (beside an
/// outside crate's glob) read again from the root.
#[test]
fn a_bare_use_path_of_a_later_crate_starts_from_its_module() {
    let manifests = [
        Some("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n"),
        Some(APP_2021_MANIFEST),
        Some("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition= \"2024\"\n"),
        Some("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2027\"\n"),
        None,
    ];
    for manifest in manifests {
        for (other, own, expected) in [
            (OTHER_USE, true, vec![OWN_HELPER]),
            (OTHER_BLOCK_USE, true, vec![OWN_HELPER]),
            (OTHER_BLOCK_HEAD_USE, true, vec![OWN_HELPER]),
            (OTHER_GLOB, true, vec![OWN_HELPER]),
            (OTHER_USE, false, vec![]),
            (OTHER_BLOCK_USE, false, vec![]),
        ] {
            let project = edition_project(manifest, other, own);
            let graph = project.graph();
            assert_eq!(
                calls(graph, "src/other.rs", "go"),
                strings(&expected),
                "{manifest:?} {other:?} own util: {own}\n{}",
                graph.report()
            );
        }
    }
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nserde = \"1\"\n",
        ),
        ("src/lib.rs", "mod util;\nmod other;\n"),
        ("src/util.rs", "pub fn helper() {}\n"),
        (
            "src/other.rs",
            "use serde::*;\nuse util::helper;\n\npub fn go() {\n    helper();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/other.rs", "helper", &["imports"]),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// What a module passes on by a `use`, of an item or of a module, is where
/// that `use`'s path starts: `crate::other::helper()` through `other`'s
/// `pub use util::helper;`, and `u::helper()` through its `use util as u;`,
/// are the root's `helper` in a 2015 crate and `other`'s own from 2018 on.
#[test]
fn what_a_use_passes_on_is_where_its_path_starts_by_the_edition() {
    for (manifest, expected) in [(APP_MANIFEST, ROOT_HELPER), (APP_2021_MANIFEST, OWN_HELPER)] {
        let project = index(&[
            ("Cargo.toml", manifest),
            ("src/lib.rs", "mod util;\nmod other;\nmod run;\n"),
            ("src/util.rs", "pub fn helper() {}\n"),
            (
                "src/other.rs",
                "pub mod util;\npub use util::helper;\nuse util as u;\n\npub fn go() {\n    \
                 u::helper();\n}\n",
            ),
            ("src/other/util.rs", "pub fn helper() {}\n"),
            (
                "src/run.rs",
                "pub fn run() {\n    crate::other::helper();\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            (
                calls(graph, "src/run.rs", "run"),
                calls(graph, "src/other.rs", "go"),
            ),
            (strings(&[expected]), strings(&[expected])),
            "{manifest:?}\n{}",
            graph.report()
        );
    }
}

/// A path written outside a `use` starts from the module it is written in
/// in every edition: `util::helper()` in `src/other.rs` is `other`'s own
/// `util`, and nothing where `other` declares none, 2015 included.
#[test]
fn a_path_outside_a_use_starts_from_its_module_in_every_edition() {
    for manifest in [APP_MANIFEST, APP_2021_MANIFEST] {
        for (own, expected) in [(true, vec![OWN_HELPER]), (false, vec![])] {
            let project = edition_project(Some(manifest), OTHER_PATH, own);
            let graph = project.graph();
            assert_eq!(
                calls(graph, "src/other.rs", "go"),
                strings(&expected),
                "{manifest:?} own util: {own}\n{}",
                graph.report()
            );
        }
    }
}

/// A member that inherits its edition (`edition.workspace = true`, or
/// `edition = { workspace = true }`) reads it from its workspace root's
/// `[workspace.package]`; one the root does not write reads as 2018 or
/// later, and a member that writes no `edition` is a 2015 crate whatever
/// its workspace says.
#[test]
fn a_crate_that_inherits_its_edition_reads_its_workspaces() {
    let workspace = |edition: &str| format!("[workspace]\nmembers = [\"app\"]\n{edition}");
    let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    let root = "function helper app/src/util.rs:1";
    let own = "function helper app/src/other/util.rs:1";
    for (root_manifest, member, expected) in [
        (
            workspace("\n[workspace.package]\nedition = \"2015\"\n"),
            format!("{package}edition.workspace = true\n"),
            root,
        ),
        (
            workspace("\n[workspace.package]\nedition = \"2015\"\n"),
            format!("{package}edition = {{ workspace = true }}\n"),
            root,
        ),
        (
            workspace("\n[workspace.package]\nedition = \"2021\"\n"),
            format!("{package}edition.workspace = true\n"),
            own,
        ),
        (
            workspace(""),
            format!("{package}edition.workspace = true\n"),
            own,
        ),
        (
            workspace("\n[workspace.package]\nedition = \"2021\"\n"),
            package.to_string(),
            root,
        ),
    ] {
        let project = index(&[
            ("Cargo.toml", &root_manifest),
            ("app/Cargo.toml", &member),
            ("app/src/lib.rs", "mod util;\nmod other;\n"),
            ("app/src/util.rs", "pub fn helper() {}\n"),
            ("app/src/other.rs", &format!("pub mod util;\n{OTHER_USE}")),
            ("app/src/other/util.rs", "pub fn helper() {}\n"),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "app/src/other.rs", "go"),
            [expected],
            "{root_manifest:?} {member:?}\n{}",
            graph.report()
        );
    }
}

/// Upstream #3014: a `use` in the function binds a path's head there, ahead
/// of the module's own: `gzip::write()` under `use crate::store::gzip;` is
/// `src/store/gzip.rs`'s, though `src/net/gzip.rs` is a module of that name
/// too.
#[test]
fn a_head_a_block_use_binds_walks_from_that_use() {
    let project = index(&[
        ("Cargo.toml", APP_MANIFEST),
        ("src/lib.rs", "mod store;\nmod net;\nmod run;\n"),
        ("src/store.rs", "pub mod gzip;\n"),
        ("src/store/gzip.rs", "pub fn write() {}\n"),
        ("src/net.rs", "pub mod gzip;\n"),
        ("src/net/gzip.rs", "pub fn write() {}\n"),
        (
            "src/run.rs",
            "pub fn go() {\n    use crate::store::gzip;\n    gzip::write();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/run.rs", "go"),
        ["function write src/store/gzip.rs:1"],
        "{}",
        graph.report()
    );
}

/// Upstream #2692: a private item is out of scope outside its module ahead
/// of the ranking, so where the `use` path can't be walked (a `#[path]`
/// module) the crate's `pub(crate)` alias still wins over a private one the
/// ranking would take first (`src/audit.rs`), which the visibility gate after
/// it would then drop, leaving the name unresolved.
#[test]
fn a_private_item_leaves_the_name_to_a_visible_one_where_the_walk_stops() {
    let project = index(&[
        ("Cargo.toml", APP_MANIFEST),
        (
            "src/lib.rs",
            "#[path = \"failure/mod.rs\"]\nmod error;\nmod audit;\nmod serve;\n",
        ),
        (
            "src/failure/mod.rs",
            "pub(crate) type Result<T> = std::result::Result<T, ()>;\n",
        ),
        (
            "src/audit.rs",
            "type Result<T> = std::result::Result<T, u8>;\n\npub fn apply() -> Result<()> {\n    Ok(())\n}\n",
        ),
        (
            "src/serve.rs",
            "use crate::error::Result;\n\npub fn serve() -> Result<()> {\n    Ok(())\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            targets_of(graph, "src/serve.rs", "Result", &["references"]),
            targets_of(graph, "src/audit.rs", "Result", &["references"]),
        ),
        (
            strings(&["src/failure/mod.rs@1"]),
            strings(&["src/audit.rs@1"])
        ),
        "{}",
        graph.report()
    );
}

/// Upstream #2692: where a `use` path can't be walked (a `#[path]` module
/// whose `Handle` a macro declares), the name it binds, and a path through
/// the module it binds, still belong to the crate the path names: neither
/// is the `helper` member's `io::Handle`.
#[test]
fn a_use_the_walk_cant_follow_never_names_another_crates_item() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"helper\"]\n",
        ),
        ("app/Cargo.toml", APP_MANIFEST),
        (
            "app/src/lib.rs",
            "#[path = \"rt/io/mod.rs\"]\npub mod io;\nmod bound;\nmod pathed;\n",
        ),
        (
            "app/src/rt/io/mod.rs",
            "macro_rules! cfg_io {\n    ($($item:item)*) => { $($item)* };\n}\n\ncfg_io! {\n    pub struct Handle;\n}\n",
        ),
        (
            "app/src/bound.rs",
            "use crate::io::Handle;\n\npub fn hold(h: Handle) {}\n",
        ),
        (
            "app/src/pathed.rs",
            "use crate::io;\n\npub fn hold(h: io::Handle) {}\n",
        ),
        (
            "helper/Cargo.toml",
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        ),
        ("helper/src/lib.rs", "pub mod io;\n"),
        ("helper/src/io.rs", "pub struct Handle;\n"),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            targets_of(graph, "app/src/bound.rs", "Handle", &["references"]),
            targets_of(graph, "app/src/pathed.rs", "Handle", &["references"]),
        ),
        (Vec::<String>::new(), Vec::<String>::new()),
        "{}",
        graph.report()
    );
}

// ----- a block's `use` and a sibling function -------------------------------

const BLOCK_USE_SIBLING: &str = "use crate::b::*;

pub fn first() {
    use crate::a::take;
    take();
}

pub fn second() {
    take();
}
";

/// A `use` in one function's body binds its name there alone: a sibling
/// function's bare call of the name reaches what the module's glob brings
/// in, never the item the other function's `use` names, while that
/// function's own call still reaches its `use`'s item (colby's
/// `rustUseItemsAt` falls back to every `use` of the file; KNOWN_DIFFS).
#[test]
fn a_use_in_a_function_binds_nothing_in_a_sibling_function() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod run;\n"),
        ("src/a.rs", "pub fn take() {}\n"),
        ("src/b.rs", "pub fn take() {}\n"),
        ("src/run.rs", BLOCK_USE_SIBLING),
    ]);
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        takes(graph, "src/run.rs", "second"),
        strings(&["src/b.rs"]),
        "{report}"
    );
    assert_eq!(
        takes(graph, "src/run.rs", "first"),
        strings(&["src/a.rs"]),
        "{report}"
    );
}

const BLOCK_USE_MACRO_ITEM: &str = "macro_rules! make {
    () => {
        fn take() {}
    };
}

make!();

pub fn first() {
    use crate::a::take;
    take();
}

pub fn second() {
    take();
}
";

/// Where only another function's `use` binds a name and no glob brings it
/// in, a sibling function's bare call reaches no item of another file:
/// what it calls (here a function a macro writes) is the module's own.
#[test]
fn a_use_in_a_function_leaves_a_sibling_without_a_glob_to_its_module() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", "pub mod a;\npub mod run;\n"),
        ("src/a.rs", "pub fn take() {}\n"),
        ("src/run.rs", BLOCK_USE_MACRO_ITEM),
    ]);
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        takes(graph, "src/run.rs", "second"),
        strings(&[]),
        "{report}"
    );
    assert_eq!(
        takes(graph, "src/run.rs", "first"),
        strings(&["src/a.rs"]),
        "{report}"
    );
}

// ----- a `use` tree of any length, and one that can't be read --------------

const LONG_USE_RUN: &str = "use crate::prelude::Widget;

pub fn make(widget: Widget) -> Widget {
    widget
}
";

fn long_use_project(prelude: &str, types: &str) -> Indexed {
    index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod types;\npub mod decoy;\npub mod prelude;\npub mod run;\n",
        ),
        ("src/types.rs", types),
        ("src/decoy.rs", "pub struct Widget;\n"),
        ("src/prelude.rs", prelude),
        ("src/run.rs", LONG_USE_RUN),
    ])
}

/// A `use` tree runs to its `;` however long it is: a re-export listing
/// 150 names past 2,000 bytes (`pub use crate::types::{Widget, …};`) is
/// what a `use` of one of them through its module reaches, ahead of a
/// namesake elsewhere (colby's `use` pattern reads at most 2,000 bytes;
/// KNOWN_DIFFS).
#[test]
fn a_use_tree_past_two_thousand_bytes_is_read_whole() {
    let names: Vec<String> = (0..150)
        .map(|index| format!("GeneratedType{index:03}"))
        .collect();
    let prelude = format!("pub use crate::types::{{Widget, {}}};\n", names.join(", "));
    assert!(prelude.len() > 2_000, "{}", prelude.len());
    let mut types = String::from("pub struct Widget;\n");
    for name in &names {
        types.push_str(&format!("pub struct {name};\n"));
    }
    let project = long_use_project(&prelude, &types);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/run.rs", "Widget", &["references"]),
        strings(&["src/types.rs@1"]),
        "{}",
        graph.report()
    );
}

/// A `use` whose `;` never comes leaves its file's modules unread: what
/// they hold can't be told, so a name a `use` binds through them links
/// nothing, not even the one `Widget` the project declares.
#[test]
fn a_use_cut_short_leaves_a_name_bound_through_its_module_unlinked() {
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod types;\npub mod prelude;\npub mod run;\n",
        ),
        ("src/types.rs", "pub struct Widget;\n"),
        ("src/prelude.rs", "pub use crate::types::Widget\n"),
        ("src/run.rs", LONG_USE_RUN),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/run.rs", "Widget", &["references"]),
        strings(&[]),
        "{}",
        graph.report()
    );
}

/// A `use` tree whose braces don't pair before its `;` can't be read: its
/// file's modules are left unread, and a name bound through them links
/// nothing, neither what the half-read path walks to nor a namesake by name
/// matching (`src/decoy.rs`).
#[test]
fn a_use_tree_whose_braces_dont_pair_leaves_a_name_bound_through_its_module_unlinked() {
    let project = long_use_project("pub use crate::types::{Widget; }\n", "pub struct Gadget;\n");
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/run.rs", "Widget", &["references"]),
        strings(&[]),
        "{}",
        graph.report()
    );
}

/// A `use` line whose tree nests `depth` groups: `use a::{a::{…x}…};`.
fn nested_use_line(depth: usize) -> String {
    format!("use {}x{};", "a::{".repeat(depth), "}".repeat(depth))
}

/// A `use` tree 64 groups deep is read; one 65 deep can't be, as one whose
/// braces don't pair: its file's modules are left unread, and a name bound
/// through them links nothing, not even the one `Widget` it re-exports.
#[test]
fn a_use_tree_past_64_groups_deep_leaves_a_name_bound_through_its_module_unlinked() {
    for (depth, found) in [(64, strings(&["src/types.rs@1"])), (65, strings(&[]))] {
        let prelude = format!(
            "pub use crate::types::Widget;\n{}\n",
            nested_use_line(depth)
        );
        let project = long_use_project(&prelude, "pub struct Widget;\n");
        let graph = project.graph();
        assert_eq!(
            targets_of(graph, "src/run.rs", "Widget", &["references"]),
            found,
            "{depth}\n{}",
            graph.report()
        );
    }
}

/// A `use` tree 30,000 groups deep, as deep as the extractor's own
/// deep-nesting contract, in code and on a line of a string, leaves
/// `codegraph init` to finish, and the crate's other names link.
#[test]
fn a_use_tree_30000_groups_deep_leaves_init_to_finish() {
    let deep = nested_use_line(30_000);
    let in_code =
        format!("use crate::types::Shape;\npub struct Deep;\nimpl Shape for Deep {{}}\n{deep}\n");
    let in_string = format!(
        "use crate::types::Shape;\npub struct Quoted;\nimpl Shape for Quoted {{}}\n\
         pub const TEXT: &str = r#\"\n{deep}\n\"#;\n"
    );
    let project = index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod types;\npub mod deep;\npub mod quoted;\npub mod run;\n",
        ),
        ("src/types.rs", "pub struct Widget;\npub trait Shape {}\n"),
        ("src/deep.rs", &in_code),
        ("src/quoted.rs", &in_string),
        (
            "src/run.rs",
            "use crate::types::Widget;\n\npub fn make(widget: Widget) -> Widget {\n    widget\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        targets_of(graph, "src/run.rs", "Widget", &["references"]),
        strings(&["src/types.rs@1"]),
        "{}",
        graph.report()
    );
    assert_eq!(
        targets_of(graph, "src/quoted.rs", "Shape", &["implements"]),
        strings(&["src/types.rs@2"]),
        "{}",
        graph.report()
    );
}

// ----- inline modules and `use` trees past the readers' limits ---------------

/// `pub mod a {` `depth` times around `inner`, then the closing braces, on
/// one line.
fn nested_mods(depth: usize, inner: &str) -> String {
    format!(
        "{}{inner}{}\n",
        "pub mod a {".repeat(depth),
        "}".repeat(depth)
    )
}

/// `use a::a::…::{x0, …};`: `prefix` segments before a group of `members`.
fn wide_use(prefix: usize, members: usize) -> String {
    let members: Vec<String> = (0..members).map(|i| format!("x{i}")).collect();
    format!("use {}{{{}}};\n", "a::".repeat(prefix), members.join(", "))
}

/// A crate whose `src/deep.rs` holds `deep`, beside a `Widget` and a
/// `make` in `src/types.rs`, their namesakes in `src/decoy.rs`, and
/// `src/run.rs`, which names both through `crate::types`.
fn deep_file_project(deep: &str) -> Indexed {
    index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        (
            "src/lib.rs",
            "pub mod types;\npub mod decoy;\npub mod deep;\npub mod run;\n",
        ),
        ("src/types.rs", "pub struct Widget;\npub fn make() {}\n"),
        ("src/decoy.rs", "pub struct Widget;\npub fn make() {}\n"),
        ("src/deep.rs", deep),
        (
            "src/run.rs",
            "use crate::types::Widget;\n\npub fn build(widget: Widget) -> Widget {\n    \
             crate::types::make();\n    widget\n}\n",
        ),
    ])
}

/// What a sync must leave as a fresh index does: every node, edge,
/// unresolved reference and file, described and sorted, and every module
/// row with the lane's marker.
fn index_state(project: &Indexed) -> (Vec<String>, Vec<(String, String)>) {
    let graph = project.graph();
    let mut rows: Vec<String> = graph
        .nodes
        .iter()
        .map(|node| format!("node {}", graph.describe(&node.id)))
        .chain(
            graph
                .edges
                .iter()
                .map(|edge| format!("edge {}", graph.describe_edge(edge))),
        )
        .chain(
            graph
                .unresolved
                .iter()
                .map(|reference| format!("ref {}", graph.describe_ref(reference))),
        )
        .chain(
            graph
                .files
                .iter()
                .map(|file| format!("file {} ({})", file.path, file.language)),
        )
        .collect();
    rows.sort();
    let modules = crate::support::project_metadata_with_prefix(&project.db(), "rust_module");
    (rows, modules)
}

/// `deep`, a file whose inline modules or `use` tree go past the readers'
/// limits, in a fresh index and through a sync each way: `codegraph init`
/// finishes, the file's module row holds at most 16 bytes per byte of the
/// file (a real file's row holds under 3 past its 88-byte frame; one that
/// grows with the square of the nesting or of the tree is past it long
/// before the default 1 MiB file limit), the crate's other names link as they do
/// beside a small file, and a sync into the file and out of it leaves what
/// a fresh index leaves.
fn assert_deep_file_indexes_and_syncs(label: &str, deep: &str) {
    const SMALL: &str = "pub struct Z;\n";
    let fresh = deep_file_project(deep);
    let graph = fresh.graph();
    let row = crate::support::project_metadata_with_prefix(&fresh.db(), "rust_module:src/deep.rs");
    let row_bytes: usize = row.iter().map(|(_, value)| value.len()).sum();
    assert!(
        row_bytes <= 16 * deep.len(),
        "{label}: a {}-byte file has a {row_bytes}-byte module row",
        deep.len()
    );
    assert_eq!(
        targets_of(graph, "src/run.rs", "Widget", &["references"]),
        strings(&["src/types.rs@1"]),
        "{label}\n{}",
        graph.report()
    );
    assert_eq!(
        targets_of(graph, "src/run.rs", "make", &["calls"]),
        strings(&["src/types.rs@2"]),
        "{label}\n{}",
        graph.report()
    );
    let mut into = deep_file_project(SMALL);
    into.write("src/deep.rs", deep);
    into.sync();
    assert!(
        index_state(&into) == index_state(&fresh),
        "{label}: a sync into the file diverges from a fresh index\nsynced:\n{}\nfresh:\n{}",
        into.graph().report(),
        graph.report()
    );
    let mut out = deep_file_project(deep);
    out.write("src/deep.rs", SMALL);
    out.sync();
    let small = deep_file_project(SMALL);
    assert!(
        index_state(&out) == index_state(&small),
        "{label}: a sync out of the file diverges from a fresh index\nsynced:\n{}\nfresh:\n{}",
        out.graph().report(),
        small.graph().report()
    );
}

/// Inline modules 25,000 deep (300 KB): their module row grew with the
/// square of the depth, past what SQLite stores, and `codegraph init`
/// failed.
#[test]
fn inline_modules_25000_deep_index_and_sync_as_a_fresh_index() {
    assert_deep_file_indexes_and_syncs("nested", &nested_mods(25_000, "pub struct Z;"));
}

/// `use a::a::…(4,000 segments)::{x0, …, x3999};` (39 KB): each binding
/// held its whole path, so the row held 4,000 paths of 4,001 segments.
#[test]
fn a_use_tree_4000_segments_by_4000_members_indexes_and_syncs_as_a_fresh_index() {
    assert_deep_file_indexes_and_syncs("wide", &wide_use(4_000, 4_000));
}

/// The wide tree in the innermost of 25,000 inline modules.
#[test]
fn a_wide_use_tree_in_inline_modules_25000_deep_indexes_and_syncs_as_a_fresh_index() {
    let inner = format!("{}pub struct Z;", wide_use(4_000, 4_000));
    assert_deep_file_indexes_and_syncs("nested wide", &nested_mods(25_000, &inner));
}

/// A module whose name is 1,024 bytes long holding one tree of 997,000
/// globs `*` (998 KB, under the default 1 MiB file limit): the row wrote
/// the module's path in every glob's entry, past what SQLite stores, and
/// `codegraph init` failed with the index left building.
#[test]
fn a_million_globs_in_a_module_with_a_long_name_index_and_sync_as_a_fresh_index() {
    let deep = format!(
        "pub mod {} {{use a::{{{}}};}}\n",
        "a".repeat(1024),
        "*".repeat(997_000)
    );
    assert_deep_file_indexes_and_syncs("globs", &deep);
}

/// A module whose name is 1,000 bytes long holding 3,000 restricted
/// functions (74 KB): the row wrote the module's path in each function's
/// entries, one for the module it is in and one for its reach.
#[test]
fn many_items_in_a_module_with_a_long_name_index_and_sync_as_a_fresh_index() {
    let items: String = (0..3_000)
        .map(|i| format!("pub(crate) fn f{i}() {{}}\n"))
        .collect();
    let deep = format!("pub mod {} {{\n{items}}}\n", "a".repeat(1000));
    assert_deep_file_indexes_and_syncs("items", &deep);
}

/// Inline modules 64 deep are told: a call path from another file walks
/// into the 64th to the function it holds. At 65 deep the 65th can't be
/// told, so the path links nothing, not even a namesake; a path written in
/// it from the crate's root still links.
#[test]
fn an_inline_module_past_64_deep_is_no_module_a_path_walks_into() {
    for (depth, found) in [(64, strings(&["src/deep.rs@1"])), (65, strings(&[]))] {
        let deep = nested_mods(
            depth,
            "pub fn z() {}\npub fn go() {\n    crate::types::make();\n}\n",
        );
        let run = format!(
            "pub fn reach() {{\n    crate::deep::{}z();\n}}\n",
            "a::".repeat(depth)
        );
        let project = index(&[
            ("Cargo.toml", APP_2021_MANIFEST),
            (
                "src/lib.rs",
                "pub mod types;\npub mod decoy;\npub mod deep;\npub mod run;\n",
            ),
            ("src/types.rs", "pub struct Widget;\npub fn make() {}\n"),
            ("src/decoy.rs", "pub fn z() {}\npub fn make() {}\n"),
            ("src/deep.rs", &deep),
            ("src/run.rs", &run),
        ]);
        let graph = project.graph();
        assert_eq!(
            targets_of(graph, "src/run.rs", "z", &["calls"]),
            found,
            "{depth}\n{}",
            graph.report()
        );
        assert_eq!(
            targets_of(graph, "src/deep.rs", "make", &["calls"]),
            strings(&["src/types.rs@2"]),
            "{depth}\n{}",
            graph.report()
        );
    }
}

// ----- a module whose contents can't be told --------------------------------

/// A path that walks to a module whose braces don't close names nothing:
/// what the module holds can't be told, and the path is not read again as
/// a 2015 path from the crate's root, where a module of the head's name
/// holds the item (`src/sync.rs`). The answer is the one the module gives
/// when its braces close and it holds no such item.
#[test]
fn a_path_into_a_module_that_cant_be_told_takes_no_crate_root_namesake() {
    for sync in [
        "mod inner;\npub use inner::*;\n",
        "mod inner;\npub use inner::*;\n\nfn broken() {\n",
    ] {
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod sync;\nmod a;\n"),
            ("src/sync.rs", "pub fn x() {}\n"),
            (
                "src/a.rs",
                "mod sync;\n\npub fn go() {\n    sync::x();\n}\n",
            ),
            ("src/a/sync.rs", sync),
            ("src/a/sync/inner.rs", "pub fn y() {}\n"),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/a.rs", "go"),
            Vec::<String>::new(),
            "src/a/sync.rs = {sync:?}\n{}",
            graph.report()
        );
    }
}

/// A bare name a file's glob would bring in, from a module whose braces
/// don't close, links nothing: what the glob brings in can't be told, and
/// the name is not given to an item of another module the glob's last
/// segment names (`src/other/sync.rs`). The answer is the one the glob
/// gives when the module's braces close and it brings in no such item.
#[test]
fn a_glob_over_a_module_that_cant_be_told_brings_in_no_namesake_by_its_name() {
    for sync in [
        "mod mutex;\npub use mutex::*;\n",
        "mod mutex;\npub use mutex::*;\n\nfn broken() {\n",
    ] {
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod sync;\nmod other;\nmod run;\n"),
            ("src/sync/mod.rs", sync),
            ("src/sync/mutex.rs", "pub fn take() {}\n"),
            ("src/other/mod.rs", "pub mod sync;\n"),
            ("src/other/sync.rs", "pub fn helper() {}\n"),
            (
                "src/run.rs",
                "use crate::sync::*;\n\npub fn go() {\n    helper();\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/run.rs", "go"),
            Vec::<String>::new(),
            "src/sync/mod.rs = {sync:?}\n{}",
            graph.report()
        );
    }
}

/// A name a `use` binds through a module whose braces don't close, or one
/// of whose `use`s can't be read, links nothing: what the module holds
/// can't be told, and the name is not left to name matching, which would
/// reach a namesake elsewhere (`src/sync.rs`, `src/decoy.rs`,
/// `src/z.rs`, `src/other.rs`). The answer is the one the module gives
/// when it can be told and holds no such item: a `use` at the module's
/// level or in the function, a rename, a type, a bare name a glob over the
/// module would bring in beside another function's `use` of it, and a
/// `use` of an item written inside a macro's braces.
#[test]
fn a_name_a_use_binds_through_a_module_that_cant_be_told_links_nothing() {
    const SYNC: &str = "mod inner;\npub use inner::*;\n";
    const SYNC_UNCLOSED: &str = "mod inner;\npub use inner::*;\n\nfn broken() {\n";
    const CUT: [&str; 2] = [
        "mod inner;\npub use inner::y;\n",
        "mod inner;\npub use inner::y\n",
    ];
    let sync_shapes = [
        (
            "use crate::a::sync::x;\n\npub fn go() {\n    x();\n}\n",
            [SYNC, SYNC_UNCLOSED],
        ),
        (
            "pub fn go() {\n    use crate::a::sync::x;\n    x();\n}\n",
            [SYNC, SYNC_UNCLOSED],
        ),
        (
            "use crate::a::sync::x as consume;\n\npub fn go() {\n    consume();\n}\n",
            [SYNC, SYNC_UNCLOSED],
        ),
        (
            "use crate::a::sync::x;\n\npub fn go() {\n    x();\n}\n",
            CUT,
        ),
    ];
    for (run, states) in sync_shapes {
        for sync in states {
            let project = index(&[
                ("Cargo.toml", APP_MANIFEST),
                ("src/lib.rs", "mod sync;\nmod a;\nmod run;\n"),
                ("src/sync.rs", "pub fn x() {}\npub fn consume() {}\n"),
                ("src/a.rs", "pub mod sync;\n"),
                ("src/a/sync.rs", sync),
                ("src/a/sync/inner.rs", "pub fn y() {}\n"),
                ("src/run.rs", run),
            ]);
            let graph = project.graph();
            assert_eq!(
                calls(graph, "src/run.rs", "go"),
                Vec::<String>::new(),
                "src/a/sync.rs = {sync:?}, src/run.rs = {run:?}\n{}",
                graph.report()
            );
        }
    }
    for sync in [SYNC, SYNC_UNCLOSED] {
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod decoy;\nmod a;\nmod run;\n"),
            ("src/decoy.rs", "pub struct Widget;\n"),
            ("src/a.rs", "pub mod sync;\n"),
            ("src/a/sync.rs", sync),
            ("src/a/sync/inner.rs", "pub struct Gadget;\n"),
            (
                "src/run.rs",
                "use crate::a::sync::Widget;\n\npub fn go() -> Option<Widget> {\n    None\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            targets_of(graph, "src/run.rs", "Widget", &["references"]),
            strings(&[]),
            "src/a/sync.rs = {sync:?}\n{}",
            graph.report()
        );
    }
    for sync in [
        "mod mutex;\npub use mutex::*;\n",
        "mod mutex;\npub use mutex::*;\n\nfn broken() {\n",
    ] {
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod sync;\nmod z;\nmod run;\n"),
            ("src/sync/mod.rs", sync),
            ("src/sync/mutex.rs", "pub fn take() {}\n"),
            ("src/z.rs", "pub fn helper() {}\n"),
            (
                "src/run.rs",
                "use crate::sync::*;\n\nfn other() {\n    use crate::z::helper;\n    helper();\n}\n\n\
                 pub fn go() {\n    helper();\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/run.rs", "go"),
            Vec::<String>::new(),
            "src/sync/mod.rs = {sync:?}\n{}",
            graph.report()
        );
        assert_eq!(
            calls(graph, "src/run.rs", "other"),
            strings(&["function helper src/z.rs:1"]),
            "src/sync/mod.rs = {sync:?}\n{}",
            graph.report()
        );
    }
    for rt in [
        "cfg_rt! {\n    pub fn spawn() {}\n}\n\npub fn block_on() {}\n",
        "cfg_rt! {\n    pub fn spawn() {}\n}\n\npub fn block_on() {}\n\nfn broken() {\n",
    ] {
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod rt;\nmod other;\nmod run;\n"),
            ("src/rt.rs", rt),
            ("src/other.rs", "pub fn spawn() {}\n"),
            (
                "src/run.rs",
                "use crate::rt::spawn;\n\npub fn go() {\n    spawn();\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/run.rs", "go"),
            Vec::<String>::new(),
            "src/rt.rs = {rt:?}\n{}",
            graph.report()
        );
    }
}

/// A module that passes `x` on by two `use`s under `cfg`s, one from a
/// module that holds it and one from a module that holds none: when the
/// second module's braces don't close, it gives no item, and the first
/// `use`'s `x` is still what a `use` of `crate::m::x` and the path
/// `crate::m::x()` name, as while it can be told.
#[test]
fn a_use_into_a_module_that_cant_be_told_leaves_its_sibling_uses_item() {
    for q in ["pub fn y() {}\n", "pub fn y() {}\n\nfn broken() {\n"] {
        for run in [
            "use crate::m::x;\n\npub fn go() {\n    x();\n}\n",
            "pub fn go() {\n    crate::m::x();\n}\n",
        ] {
            let project = index(&[
                ("Cargo.toml", APP_MANIFEST),
                ("src/lib.rs", "mod m;\nmod p;\nmod q;\nmod run;\n"),
                (
                    "src/m.rs",
                    "#[cfg(unix)]\npub use crate::p::x;\n#[cfg(windows)]\npub use crate::q::x;\n",
                ),
                ("src/p.rs", "pub fn x() {}\n"),
                ("src/q.rs", q),
                ("src/run.rs", run),
            ]);
            let graph = project.graph();
            assert_eq!(
                calls(graph, "src/run.rs", "go"),
                strings(&["function x src/p.rs:1"]),
                "src/q.rs = {q:?}, src/run.rs = {run:?}\n{}",
                graph.report()
            );
        }
    }
}

/// A walk through a module the project does not hold, or one whose file is
/// empty, finds nothing, so neither falls back to matching the name: `src/
/// sync.rs` empty or gone, `use crate::sync::LIMIT;` in `go`'s block shadows
/// the file's own `LIMIT`; `src/sys.rs` empty or gone, the `Widget` that
/// `use super::Widget;` names is no item of `prelude`'s; `src/io.rs` empty or
/// gone, the root's `helper` that its inline `util` passes on is none.
#[test]
fn a_lookup_through_a_module_the_project_does_not_hold_links_nothing() {
    for gone in [false, true] {
        let with = |files: &[(&'static str, &'static str)], module: &'static str| {
            let mut files = files.to_vec();
            if !gone {
                files.push((module, ""));
            }
            index(&files)
        };
        let project = with(
            &[
                ("Cargo.toml", APP_MANIFEST),
                ("src/lib.rs", ""),
                (
                    "src/prelude/mod.rs",
                    "const LIMIT: u8 = 1;\nfn go() {\n    use crate::sync::LIMIT;\n    LIMIT();\n}\n",
                ),
            ],
            "src/sync.rs",
        );
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/prelude/mod.rs", "go"),
            Vec::<String>::new(),
            "src/sync.rs gone: {gone}\n{}",
            graph.report()
        );
        let project = with(
            &[
                ("Cargo.toml", APP_MANIFEST),
                ("src/lib.rs", ""),
                (
                    "src/prelude/mod.rs",
                    "pub use crate::sys::*;\npub mod util {\n    pub(crate) struct Widget;\n    \
                     fn go() {\n        use super::Widget;\n        Widget();\n    }\n}\n",
                ),
            ],
            "src/sys.rs",
        );
        let graph = project.graph();
        assert_eq!(
            edges_of(graph, "src/prelude/mod.rs", "instantiates", Some("go")),
            Vec::<String>::new(),
            "src/sys.rs gone: {gone}\n{}",
            graph.report()
        );
        let project = with(
            &[
                ("Cargo.toml", APP_MANIFEST),
                (
                    "src/lib.rs",
                    "use io::*;\nmod util {\n    pub use super::helper;\n    pub fn work() {\n        \
                     helper();\n    }\n}\n",
                ),
                ("src/prelude.rs", "pub(crate) fn helper() {}\n"),
            ],
            "src/io.rs",
        );
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/lib.rs", "work"),
            Vec::<String>::new(),
            "src/io.rs gone: {gone}\n{}",
            graph.report()
        );
    }
}

/// A glob of a module the project does not hold brings in nothing, whether
/// the module that writes it can be told or not: `sync::take()` in `src/a.rs`
/// walks to its own `sync`, which globs `nowhere`, and is no 2015 path to the
/// root's `sync`; `use super::spawn;` below `sys`, which globs `sys::io`,
/// links no `spawn` of its own file.
#[test]
fn a_glob_of_a_module_the_project_does_not_hold_brings_in_nothing() {
    for open in ["", "\nfn broken() {\n"] {
        let a_sync = format!("pub use nowhere::*;\n{open}");
        let project = index(&[
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod a;\nmod sync;\n"),
            ("src/sync.rs", "pub fn take() {}\n"),
            (
                "src/a.rs",
                "mod sync;\n\npub fn go() {\n    sync::take();\n}\n",
            ),
            ("src/a/sync.rs", &a_sync),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/a.rs", "go"),
            Vec::<String>::new(),
            "src/a/sync.rs = {a_sync:?}\n{}",
            graph.report()
        );
        let sys = format!("pub(crate) use sys::io::*;\n{open}");
        let project = index(&[
            ("Cargo.toml", APP_2021_MANIFEST),
            ("src/sys.rs", &sys),
            (
                "src/sys/sync/mod.rs",
                "fn spawn() {}\npub fn work() {\n    use super::spawn;\n    spawn();\n}\n",
            ),
        ]);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/sys/sync/mod.rs", "work"),
            Vec::<String>::new(),
            "src/sys.rs = {sys:?}\n{}",
            graph.report()
        );
    }
}

/// A module a `use` binds through a module the project does not hold is
/// none: `util::take()` in `src/a.rs`, under `use crate::sync::util;` with
/// `src/sync.rs` empty or gone, is no 2015 path to the root's `util`.
#[test]
fn a_module_a_use_binds_through_a_module_the_project_does_not_hold_is_none() {
    for gone in [false, true] {
        let mut files = vec![
            ("Cargo.toml", APP_MANIFEST),
            ("src/lib.rs", "mod a;\nmod util;\n"),
            ("src/util.rs", "pub fn take() {}\n"),
            (
                "src/a.rs",
                "use crate::sync::util;\n\npub fn go() {\n    util::take();\n}\n",
            ),
        ];
        if !gone {
            files.push(("src/sync.rs", ""));
        }
        let project = index(&files);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/a.rs", "go"),
            Vec::<String>::new(),
            "src/sync.rs gone: {gone}\n{}",
            graph.report()
        );
    }
}

/// Two globs of modules the project does not hold, each walked through the
/// other's step, bring in nothing: the root's `Guard` that `use
/// crate::Guard;` names is none, and no other module's `Guard` is matched.
#[test]
fn globs_of_modules_the_project_does_not_hold_that_lead_to_each_other_bring_in_nothing() {
    let project = index(&[
        ("Cargo.toml", APP_MANIFEST),
        ("src/lib.rs", "pub use sync::*;\npub use task::*;\n"),
        ("src/b/mod.rs", "struct Guard;\n"),
        (
            "src/b/task/mod.rs",
            "mod inner {\n    pub(crate) use crate::{helper, Guard};\n    \
             pub(crate) fn go() {\n        Guard();\n    }\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        edges_of(graph, "src/b/task/mod.rs", "instantiates", Some("go")),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// A path whose head a `use` takes from the standard library leaves the
/// project, and keeps name matching: `use Poll::Ready;` under `use
/// std::task::Poll;` reaches no module the project holds, and `Ready(1)` is
/// matched by its name, as before.
#[test]
fn a_path_through_a_name_the_standard_librarys_use_binds_keeps_name_matching() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        ("src/lib.rs", "mod ready;\nmod run;\n"),
        ("src/ready.rs", "pub struct Ready(pub u8);\n"),
        (
            "src/run.rs",
            "use std::task::Poll;\n\npub fn go() {\n    use Poll::Ready;\n    Ready(1);\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        edges_of(graph, "src/run.rs", "instantiates", Some("go")),
        strings(&["struct Ready src/ready.rs:1"]),
        "{}",
        graph.report()
    );
}

/// A glob of a module the path's module is inside (`use super::*;`) brings
/// in every module that one declares or passes on, as Rust's does:
/// `util::take()` under `use super::*;` in `src/a.rs` is the root's `util`;
/// `task::yield_now()` in an inline `mod group` of tokio's
/// `runtime/tests/loom_multi_thread.rs`, under `use super::*;`, is the
/// `task` its file's `use crate::task;` names, not `runtime`'s own `task`.
/// The glob's import is private to `a`: `crate::a::util::take()` in
/// `src/run.rs` reads no glob past the path's head, and links nothing; nor
/// does a glob of a module the path's module is not inside bring in that
/// module's private `mod util;` (`use crate::prelude::*;` in `src/b.rs`).
#[test]
fn a_module_a_glob_of_an_outer_module_brings_in_is_the_one_that_module_holds() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        (
            "src/lib.rs",
            "mod a;\nmod b;\nmod prelude;\nmod run;\nmod util;\n",
        ),
        ("src/util.rs", "pub fn take() {}\n"),
        (
            "src/a.rs",
            "use super::*;\n\npub fn go() {\n    util::take();\n}\n",
        ),
        (
            "src/run.rs",
            "pub fn run() {\n    crate::a::util::take();\n}\n",
        ),
        ("src/prelude/mod.rs", "mod util;\n"),
        ("src/prelude/util.rs", "pub fn take() {}\n"),
        (
            "src/b.rs",
            "use crate::prelude::*;\n\npub fn work() {\n    util::take();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/a.rs", "go"),
            calls(graph, "src/run.rs", "run"),
            calls(graph, "src/b.rs", "work"),
        ),
        (
            strings(&["function take src/util.rs:1"]),
            Vec::<String>::new(),
            Vec::<String>::new()
        ),
        "{}",
        graph.report()
    );
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        ("src/lib.rs", "mod runtime;\nmod task;\n"),
        (
            "src/task/mod.rs",
            "mod yield_now;\npub use yield_now::yield_now;\n",
        ),
        ("src/task/yield_now.rs", "pub fn yield_now() {}\n"),
        ("src/runtime/mod.rs", "mod task;\nmod tests;\n"),
        ("src/runtime/task.rs", "pub fn yield_now() {}\n"),
        (
            "src/runtime/tests.rs",
            "use crate::task;\n\nmod group {\n    use super::*;\n\n    pub fn go() {\n        \
             task::yield_now();\n    }\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/runtime/tests.rs", "go"),
        strings(&["function yield_now src/task/yield_now.rs:1"]),
        "{}",
        graph.report()
    );
}

/// A 2015 crate reads a bare glob's path from its root too: `use other::*;`
/// in an inline `mod tests` of `src/other.rs` is `crate::other`, the module
/// around it, which brings in `other`'s own `util` for `util::helper()`.
#[test]
fn a_2015_glob_of_the_module_around_brings_in_its_modules() {
    let project = edition_project(
        Some(APP_MANIFEST),
        "pub mod tests {\n    use other::*;\n\n    pub fn go() {\n        util::helper();\n    }\n}\n",
        true,
    );
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/other.rs", "go"),
        [OWN_HELPER],
        "{}",
        graph.report()
    );
}

// Upstream `rust-glob-module-paths` (#3334, `1ddbe699`): a path whose first
// segment is a module that a glob `use` brings in walks to that module, as
// Rust looks the name up: the module's own items, then its `use`s, then its
// globs. A glob sees all of a module it is written inside (`use super::*`),
// and only the `pub` part of any other. A `use` written in a function binds
// the module there alone, ahead of the file's own.

/// Upstream's fixture manifest, with `extra` after its `[package]`.
fn repro_manifest(extra: &str) -> String {
    format!("[package]\nname = \"repro\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}")
}

const GZIP: &str = "pub fn read() -> u8 {\n    1\n}\n\npub fn write() {}\n";

/// The issue repro (#3253): `gzip::write()` in an inline `mod tests` whose
/// `use super::*;` brings the module in.
#[test]
fn pr3334_a_glob_of_the_parent_brings_its_module_in_for_an_inline_test_module() {
    let manifest = repro_manifest("");
    let project = index(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "pub mod store;\n"),
        (
            "src/store/mod.rs",
            "pub mod gzip;\n\npub fn load() -> u8 {\n    gzip::read()\n}\n\n#[cfg(test)]\nmod tests {\n    \
             use super::*;\n\n    #[test]\n    fn writes() {\n        gzip::write();\n        let _ = \
             load();\n    }\n}\n",
        ),
        ("src/store/gzip.rs", GZIP),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/store/mod.rs", "load"),
            calls(graph, "src/store/mod.rs", "writes"),
        ),
        (
            strings(&["function read src/store/gzip.rs:1"]),
            strings(&[
                "function load src/store/mod.rs:3",
                "function write src/store/gzip.rs:5",
            ]),
        ),
        "{}",
        graph.report()
    );
}

/// From a test module in a file of its own, from a private module, and
/// through an inline module.
#[test]
fn pr3334_a_glob_of_the_parent_brings_its_modules_in_for_a_file_test_module() {
    let manifest = repro_manifest("");
    let project = index(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "pub mod store;\n"),
        (
            "src/store/mod.rs",
            "mod gzip;\n\npub mod helper {\n    pub fn run() {}\n}\n\n#[cfg(test)]\nmod tests;\n",
        ),
        ("src/store/gzip.rs", GZIP),
        (
            "src/store/tests.rs",
            "use super::*;\n\n#[test]\nfn writes_from_file() {\n    gzip::write();\n    helper::run();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/store/tests.rs", "writes_from_file"),
        strings(&[
            "function run src/store/mod.rs:4",
            "function write src/store/gzip.rs:5",
        ]),
        "{}",
        graph.report()
    );
}

/// Through a glob of another module, but only to what that module makes
/// public: `hidden` is the dependency crate there, since `store`'s private
/// module is not what `use crate::store::*;` passes on.
#[test]
fn pr3334_a_glob_of_another_module_brings_in_only_its_public_modules() {
    let manifest = repro_manifest("\n[dependencies]\nhidden = \"1\"\n");
    let project = index(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "pub mod store;\npub mod other;\n"),
        ("src/store/mod.rs", "pub mod gzip;\nmod hidden;\n"),
        ("src/store/gzip.rs", GZIP),
        ("src/store/hidden.rs", "pub fn reveal() {}\n"),
        (
            "src/other.rs",
            "use crate::store::*;\n\npub fn outside() {\n    gzip::write();\n    hidden::reveal();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "src/other.rs", "outside"),
        strings(&["function write src/store/gzip.rs:5"]),
        "{}",
        graph.report()
    );
}

/// A module a `use` inside the function binds, ahead of the file's own
/// `use` of that name.
#[test]
fn pr3334_a_function_use_binds_a_paths_head_ahead_of_the_files() {
    let manifest = repro_manifest("");
    let project = index(&[
        ("Cargo.toml", &manifest),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod store;\npub mod c;\n",
        ),
        ("src/a.rs", "pub fn write() {}\n"),
        ("src/b.rs", "pub fn write() {}\n"),
        ("src/store/mod.rs", "pub mod gzip;\n"),
        ("src/store/gzip.rs", GZIP),
        (
            "src/c.rs",
            "use crate::a as m;\n\npub fn explicit() {\n    use crate::store::gzip;\n    gzip::write();\n}\n\n\
             pub fn shadowed() {\n    use crate::b as m;\n    m::write();\n}\n\npub fn file_level() {\n    \
             m::write();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/c.rs", "explicit"),
            calls(graph, "src/c.rs", "shadowed"),
            calls(graph, "src/c.rs", "file_level"),
        ),
        (
            strings(&["function write src/store/gzip.rs:5"]),
            strings(&["function write src/b.rs:1"]),
            strings(&["function write src/a.rs:1"]),
        ),
        "{}",
        graph.report()
    );
}

/// A walk through modules that glob each other ends, and links nothing a
/// glob does not bring in.
#[test]
fn pr3334_modules_that_glob_each_other_end_the_walk() {
    let manifest = repro_manifest("");
    let project = index(&[
        ("Cargo.toml", &manifest),
        ("src/lib.rs", "pub mod store;\n"),
        (
            "src/store/mod.rs",
            "pub use self::inner::*;\n\npub mod inner {\n    pub use super::*;\n\n    pub fn run() {\n        \
             missing::call();\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    \
             fn nothing() {\n        absent::call();\n    }\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/store/mod.rs", "run"),
            calls(graph, "src/store/mod.rs", "nothing"),
        ),
        (Vec::<String>::new(), Vec::<String>::new()),
        "{}",
        graph.report()
    );
}

/// A glob brings in the modules of another module at a path's head and,
/// for a `pub` glob, past it: `gzip::write()` under `use crate::net::*;`,
/// whose `pub use crate::store::*;` passes on `store`'s `pub mod gzip;`,
/// and `crate::net::gzip::write()`, are `store`'s `gzip`, though another
/// module's `write` matches the name. A private glob of `web` passes
/// nothing on past the head to a path written outside `web`
/// (`crate::web::gzip::write()` links nothing), but does to one written
/// inside it (`super::gzip::write()` in `web`'s `inner`).
#[test]
fn a_glob_of_another_module_brings_in_its_public_modules_at_and_past_the_head() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        (
            "src/lib.rs",
            "pub mod net;\npub mod web;\nmod other;\nmod run;\nmod store;\n",
        ),
        ("src/store/mod.rs", "pub mod gzip;\n"),
        ("src/store/gzip.rs", "pub fn write() {}\n"),
        ("src/other.rs", "pub fn write() {}\n"),
        ("src/net/mod.rs", "pub use crate::store::*;\n"),
        ("src/web/mod.rs", "use crate::store::*;\nmod inner;\n"),
        (
            "src/web/inner.rs",
            "pub fn inside() {\n    super::gzip::write();\n}\n",
        ),
        (
            "src/run.rs",
            "use crate::net::*;\n\npub fn head() {\n    gzip::write();\n}\n\npub fn past() {\n    \
             crate::net::gzip::write();\n}\n\npub fn private() {\n    crate::web::gzip::write();\n}\n",
        ),
    ]);
    let graph = project.graph();
    let gzip = strings(&["function write src/store/gzip.rs:1"]);
    assert_eq!(
        (
            calls(graph, "src/run.rs", "head"),
            calls(graph, "src/run.rs", "past"),
            calls(graph, "src/run.rs", "private"),
            calls(graph, "src/web/inner.rs", "inside"),
        ),
        (gzip.clone(), gzip.clone(), Vec::<String>::new(), gzip),
        "{}",
        graph.report()
    );
}

/// From outside, a glob reads a module's `mod` declarations by their
/// visibility: a `pub(crate) mod` file and a `pub mod` inline module come
/// in, a private inline module and a file the module never declares do
/// not, though each holds the only `write` of that path.
#[test]
fn a_glob_of_another_module_reads_the_visibility_of_its_mod_declarations() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        ("src/lib.rs", "mod run;\nmod store;\n"),
        (
            "src/store/mod.rs",
            "pub(crate) mod gzip;\n\npub mod open {\n    pub fn write() {}\n}\n\nmod shut {\n    pub fn \
             write() {}\n}\n",
        ),
        ("src/store/gzip.rs", "pub fn write() {}\n"),
        ("src/store/loose.rs", "pub fn write() {}\n"),
        (
            "src/run.rs",
            "use crate::store::*;\n\npub fn crate_wide() {\n    gzip::write();\n}\n\npub fn open_inline() \
             {\n    open::write();\n}\n\npub fn shut_inline() {\n    shut::write();\n}\n\npub fn undeclared() \
             {\n    loose::write();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/run.rs", "crate_wide"),
            calls(graph, "src/run.rs", "open_inline"),
            calls(graph, "src/run.rs", "shut_inline"),
            calls(graph, "src/run.rs", "undeclared"),
        ),
        (
            strings(&["function write src/store/gzip.rs:1"]),
            strings(&["function write src/store/mod.rs:4"]),
            Vec::<String>::new(),
            Vec::<String>::new(),
        ),
        "{}",
        graph.report()
    );
}

/// From outside, a glob passes on the modules its module binds by a `pub`
/// `use` only: `tools::write()` under `use crate::store::*;` is `extra`'s
/// `tools` while `store` writes `pub use crate::extra::tools;`, and links
/// nothing while the `use` is private.
#[test]
fn a_glob_of_another_module_passes_on_only_the_modules_its_pub_uses_bind() {
    let linked = |store: &str| {
        let project = index(&[
            ("Cargo.toml", APP_2021_MANIFEST),
            ("src/lib.rs", "mod extra;\nmod run;\nmod store;\n"),
            ("src/extra/mod.rs", "pub mod tools;\n"),
            ("src/extra/tools.rs", "pub fn write() {}\n"),
            ("src/store/mod.rs", store),
            (
                "src/run.rs",
                "use crate::store::*;\n\npub fn go() {\n    tools::write();\n}\n",
            ),
        ]);
        let graph = project.graph();
        (calls(graph, "src/run.rs", "go"), graph.report())
    };
    let (public, report) = linked("pub use crate::extra::tools;\n");
    assert_eq!(public, ["function write src/extra/tools.rs:1"], "{report}");
    let (private, report) = linked("use crate::extra::tools;\n");
    assert_eq!(private, Vec::<String>::new(), "{report}");
}

// ----- a package's other roots and its library --------------------------------

/// A package `app` with a library (`pub mod enc;`), `src/main.rs` and two
/// binaries, one of them `src/bin/app.rs`, named like the package. Each
/// root but the library's writes `use app::enc::…`, which names the
/// package's library (in Rust 2015 through its `extern crate app;`): a file
/// beside a root is no module of it unless the root declares it, so neither
/// `src/bin/app.rs` nor the library's `src/app.rs` is the `app` of a path.
fn package_with_a_bin_named_like_it(manifest: &str, extern_crate: &str) -> Indexed {
    let app = format!(
        "{extern_crate}use app::enc::compress;\n\nfn main() {{\n    compress();\n    \
         app::enc::compress();\n}}\n"
    );
    let other = format!(
        "{extern_crate}use app::enc::{{compress, Params}};\n\nfn main() {{\n    compress();\n    \
         let _p = Params;\n}}\n"
    );
    let main =
        format!("{extern_crate}use app::enc::compress;\n\nfn main() {{\n    compress();\n}}\n");
    index(&[
        ("Cargo.toml", manifest),
        ("src/lib.rs", "pub mod enc;\n"),
        ("src/enc.rs", "pub fn compress() {}\npub struct Params;\n"),
        ("src/bin/app.rs", &app),
        ("src/bin/other.rs", &other),
        ("src/main.rs", &main),
    ])
}

#[test]
fn a_bin_reaches_its_package_library_by_the_package_name_beside_a_bin_of_that_name() {
    for (manifest, extern_crate) in [
        (APP_MANIFEST, "extern crate app;\n"),
        (APP_2021_MANIFEST, ""),
    ] {
        let project = package_with_a_bin_named_like_it(manifest, extern_crate);
        let graph = project.graph();
        assert_eq!(
            (
                calls(graph, "src/bin/other.rs", "main"),
                calls(graph, "src/bin/app.rs", "main"),
                calls(graph, "src/main.rs", "main"),
            ),
            (
                strings(&["function compress src/enc.rs:1"]),
                strings(&[
                    "function compress src/enc.rs:1",
                    "function compress src/enc.rs:1",
                ]),
                strings(&["function compress src/enc.rs:1"]),
            ),
            "{manifest}\n{}",
            graph.report()
        );
    }
}

/// `src/main.rs` beside a library that declares `pub mod app;`, an example
/// beside `examples/app.rs` and a test beside `tests/app.rs`: `app` is the
/// package's library in each, `app::app::start` its module's function.
#[test]
fn a_root_beside_a_file_named_like_the_package_reaches_the_library() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        ("src/lib.rs", "pub mod enc;\npub mod app;\n"),
        ("src/enc.rs", "pub fn compress() {}\n"),
        ("src/app.rs", "pub fn start() {}\n"),
        (
            "src/main.rs",
            "use app::enc::compress;\n\nfn main() {\n    compress();\n    app::app::start();\n}\n",
        ),
        (
            "examples/demo.rs",
            "use app::enc::compress;\n\nfn main() {\n    compress();\n}\n",
        ),
        ("examples/app.rs", "fn main() {}\n"),
        (
            "tests/it.rs",
            "use app::enc::compress;\n\n#[test]\nfn t() {\n    compress();\n}\n",
        ),
        ("tests/app.rs", "#[test]\nfn u() {}\n"),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/main.rs", "main"),
            calls(graph, "examples/demo.rs", "main"),
            calls(graph, "tests/it.rs", "t"),
        ),
        (
            strings(&[
                "function compress src/enc.rs:1",
                "function start src/app.rs:1",
            ]),
            strings(&["function compress src/enc.rs:1"]),
            strings(&["function compress src/enc.rs:1"]),
        ),
        "{}",
        graph.report()
    );
}

/// A module a binary declares is still its module: `mod helper;` in
/// `src/bin/tool/main.rs` is `src/bin/tool/helper.rs`, and `tests/it.rs`'s
/// `mod common;` is `tests/common/mod.rs`.
#[test]
fn a_module_a_bin_or_a_test_declares_is_still_its_module() {
    let project = index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        ("src/lib.rs", "pub fn lib_only() {}\n"),
        (
            "src/bin/tool/main.rs",
            "mod helper;\nuse helper::run;\n\nfn main() {\n    run();\n    helper::stop();\n}\n",
        ),
        (
            "src/bin/tool/helper.rs",
            "pub fn run() {}\npub fn stop() {}\n",
        ),
        (
            "tests/it.rs",
            "mod common;\n\n#[test]\nfn t() {\n    common::setup();\n}\n",
        ),
        ("tests/common/mod.rs", "pub fn setup() {}\n"),
    ]);
    let graph = project.graph();
    assert_eq!(
        (
            calls(graph, "src/bin/tool/main.rs", "main"),
            calls(graph, "tests/it.rs", "t"),
        ),
        (
            strings(&[
                "function run src/bin/tool/helper.rs:1",
                "function stop src/bin/tool/helper.rs:2",
            ]),
            strings(&["function setup tests/common/mod.rs:1"]),
        ),
        "{}",
        graph.report()
    );
}

// ----- how far a restricted `pub` reaches through a glob ----------------------

/// `src/run.rs` globs `crate::outer::mid` and `crate::other`, each with a
/// module `sync` holding `lock` and a `take`; `mid`'s are written as `mid`
/// gives. `src/outer/peer.rs`, inside `outer`, globs `super::mid` alone.
fn restricted_reach_project(mid: &str) -> Indexed {
    index(&[
        ("Cargo.toml", APP_2021_MANIFEST),
        (
            "src/lib.rs",
            "pub mod outer;\npub mod other;\npub mod x;\npub mod run;\n",
        ),
        ("src/outer/mod.rs", "pub mod mid;\npub mod peer;\n"),
        ("src/outer/mid.rs", mid),
        ("src/outer/mid/sync.rs", "pub fn lock() {}\n"),
        (
            "src/outer/peer.rs",
            "use super::mid::*;\n\npub fn near() {\n    sync::lock();\n    take();\n}\n",
        ),
        ("src/x.rs", "pub fn take() {}\n"),
        ("src/other.rs", "pub mod sync;\npub fn take() {}\n"),
        ("src/other/sync.rs", "pub fn lock() {}\n"),
        (
            "src/run.rs",
            "use crate::outer::mid::*;\nuse crate::other::*;\n\npub fn go() {\n    sync::lock();\n    \
             take();\n}\n",
        ),
    ])
}

/// `pub(super)`, `pub(self)` and `pub(in crate::outer)` don't reach
/// `run`, so its globs bring in `other`'s `sync` and `take` alone; they
/// reach `peer` but for `pub(self)`, as no `pub` does. A `use` and an item
/// read alike.
#[test]
fn a_restricted_pub_reaches_through_a_glob_only_as_far_as_it_says() {
    let other = strings(&[
        "function lock src/other/sync.rs:1",
        "function take src/other.rs:2",
    ]);
    let mid_use = strings(&[
        "function lock src/outer/mid/sync.rs:1",
        "function take src/x.rs:1",
    ]);
    let mid_item = strings(&[
        "function lock src/outer/mid/sync.rs:1",
        "function take src/outer/mid.rs:2",
    ]);
    for (mid, near) in [
        (
            "pub(super) mod sync;\npub(super) use crate::x::take;\n",
            &mid_use,
        ),
        (
            "pub(in crate::outer) mod sync;\npub(in crate::outer) use crate::x::take;\n",
            &mid_use,
        ),
        ("pub(super) mod sync;\npub(super) fn take() {}\n", &mid_item),
        (
            "pub(in crate::outer) mod sync;\npub(in crate::outer) fn take() {}\n",
            &mid_item,
        ),
        (
            "pub(self) mod sync;\npub(self) use crate::x::take;\n",
            &Vec::new(),
        ),
        ("pub(self) mod sync;\npub(self) fn take() {}\n", &Vec::new()),
        ("mod sync;\nuse crate::x::take;\n", &Vec::new()),
    ] {
        let project = restricted_reach_project(mid);
        let graph = project.graph();
        assert_eq!(
            (
                calls(graph, "src/run.rs", "go"),
                calls(graph, "src/outer/peer.rs", "near")
            ),
            (other.clone(), near.clone()),
            "{mid}\n{}",
            graph.report()
        );
    }
}

/// `pub` and `pub(crate)` reach `run`: two globs bring in two `sync`s and
/// two `take`s, which link neither.
#[test]
fn a_crate_wide_pub_reaches_every_module_of_the_crate_through_a_glob() {
    for mid in [
        "pub mod sync;\npub use crate::x::take;\n",
        "pub(crate) mod sync;\npub(crate) use crate::x::take;\n",
        "pub(crate) mod sync;\npub(crate) fn take() {}\n",
    ] {
        let project = restricted_reach_project(mid);
        let graph = project.graph();
        assert_eq!(
            calls(graph, "src/run.rs", "go"),
            Vec::<String>::new(),
            "{mid}\n{}",
            graph.report()
        );
    }
}

/// A `pub(crate)` item reaches no other crate: `b`'s globs of `a::util` and
/// `a::other` bring in `other`'s `take` alone.
#[test]
fn a_crate_wide_pub_reaches_no_other_crate_through_a_glob() {
    let project = index(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
        ),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("a/src/lib.rs", "pub mod util;\npub mod other;\n"),
        ("a/src/util.rs", "pub(crate) fn take() {}\n"),
        ("a/src/other.rs", "pub fn take() {}\n"),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\na = \
             { path = \"../a\" }\n",
        ),
        (
            "b/src/lib.rs",
            "use a::util::*;\nuse a::other::*;\n\npub fn go() {\n    take();\n}\n",
        ),
    ]);
    let graph = project.graph();
    assert_eq!(
        calls(graph, "b/src/lib.rs", "go"),
        strings(&["function take a/src/other.rs:1"]),
        "{}",
        graph.report()
    );
}

/// `src/m.rs` imports from `src/a.rs` as `imports` says; `src/m/child.rs`,
/// inside `m`, and `src/r.rs`, outside it, each call `x` and `zz::w`
/// through `m`, and the name `y` `m` may bind by a `use` that renames it
/// again (`use super::y as cy;`); `r` binds `crate::m::x` so too.
fn import_privacy_project(imports: &str) -> Indexed {
    index(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", "pub mod a;\npub mod m;\npub mod r;\n"),
        (
            "src/a.rs",
            "pub fn x() {}\npub mod zz {\n    pub fn w() {}\n}\n",
        ),
        ("src/m.rs", &format!("{imports}pub mod child;\n")),
        (
            "src/m/child.rs",
            "use super::y as cy;\n\npub fn inside() {\n    super::x();\n    super::zz::w();\n    \
             crate::m::x();\n    cy();\n}\n",
        ),
        (
            "src/r.rs",
            "use crate::m::x as mx;\nuse crate::m::y as my;\n\npub fn outside() {\n    \
             crate::m::x();\n    crate::m::zz::w();\n    mx();\n    my();\n}\n",
        ),
    ])
}

/// What `inside` and `outside` call, each target once.
fn import_privacy_calls(imports: &str) -> (Vec<String>, Vec<String>) {
    let project = import_privacy_project(imports);
    let graph = project.graph();
    let mut inside = calls(graph, "src/m/child.rs", "inside");
    inside.dedup();
    let mut outside = calls(graph, "src/r.rs", "outside");
    outside.dedup();
    (inside, outside)
}

/// A `use`, a rename and a glob with no `pub` are `m`'s own, as Rust
/// keeps a private import to its module and the modules inside it: a path
/// from `m`'s child reads them, one from outside `m` none — neither its
/// last segment, a step through a module the `use` binds, nor a `use` of
/// its own through `m`.
#[test]
fn a_path_from_outside_a_module_reads_none_of_its_private_imports() {
    let x = "function x src/a.rs:1";
    let w = "function w src/a.rs:3";
    for (imports, inside) in [
        ("use crate::a::x;\n", vec![x]),
        ("use crate::a::x as y;\n", vec![x]),
        ("use crate::a::zz;\n", vec![w]),
        ("use crate::a::*;\n", vec![x, w]),
        ("use crate::a::{x, zz};\n", vec![x, w]),
    ] {
        let (found_inside, found_outside) = import_privacy_calls(imports);
        assert_eq!(
            (found_inside, found_outside),
            (strings(&inside), Vec::<String>::new()),
            "{imports}{}",
            import_privacy_project(imports).graph().report()
        );
    }
}

/// A `pub(self)` glob is read as a `pub` one is: a step from outside `m`
/// through the module it brings in walks on.
#[test]
fn a_pub_self_glob_brings_a_module_in_for_a_step_from_outside() {
    let (_, outside) = import_privacy_calls("pub(self) use crate::a::*;\n");
    assert_eq!(
        outside,
        strings(&["function w src/a.rs:3", "function x src/a.rs:1"]),
        "{}",
        import_privacy_project("pub(self) use crate::a::*;\n")
            .graph()
            .report()
    );
}

/// A `use`, a rename, a module `use`, a glob or a group `use` with a `pub`
/// of any form (`pub(crate)`, `pub(super)`, `pub(in crate::m)`, `pub(self)`)
/// is read from outside its module as from inside it, however far Rust
/// lets the restricted ones reach.
#[test]
fn a_pub_import_of_any_reach_is_read_from_outside_its_module() {
    let x = "function x src/a.rs:1";
    let w = "function w src/a.rs:3";
    for vis in [
        "pub",
        "pub(crate)",
        "pub(super)",
        "pub(in crate::m)",
        "pub(self)",
    ] {
        for (import, found) in [
            ("use crate::a::x;", vec![x]),
            ("use crate::a::x as y;", vec![x]),
            ("use crate::a::zz;", vec![w]),
            ("use crate::a::*;", vec![x, w]),
            ("use crate::a::{x, zz};", vec![x, w]),
        ] {
            // A `pub(self)` glob: a_pub_self_glob_brings_a_module_in_for_a_step_from_outside.
            if vis == "pub(self)" && import.ends_with("*;") {
                continue;
            }
            let imports = format!("{vis} {import}\n");
            let (inside, outside) = import_privacy_calls(&imports);
            assert_eq!(
                (inside, outside),
                (strings(&found), strings(&found)),
                "{imports}{}",
                import_privacy_project(&imports).graph().report()
            );
        }
    }
}
