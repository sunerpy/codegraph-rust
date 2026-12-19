//! The Rust cases of the plan's PR-RS1: calls in an expression macro's
//! arguments, `use` bindings by scope and module paths through the crate's
//! module tree. `cases.rs` re-exports them, so `main.rs` registers them in its
//! `matrix!` list like the rest.

use codegraph_core::types::Language;

use crate::{Case, Change};

const RUST_APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";

/// [`RUST_APP_MANIFEST`] in the 2021 edition, whose `use` paths start from
/// the module they are written in, as the cases written in that edition's
/// paths read them.
const RUST_APP_2021_MANIFEST: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// [`RUST_APP_2021_MANIFEST`] with a library root its manifest places at
/// `lib/root.rs`, a file named neither `lib.rs` nor `main.rs`.
const RUST_APP_2021_CUSTOM_LIB_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib/root.rs\"\n";

/// [`RUST_APP_2021_MANIFEST`] with a binary root its manifest places at
/// `tools/x.rs`.
const RUST_APP_2021_CUSTOM_BIN_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"x\"\npath = \"tools/x.rs\"\n";

/// [`RUST_APP_2021_MANIFEST`] with a library root its manifest places at
/// `lib/lib.rs`.
const RUST_APP_2021_LIB_RS_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib/lib.rs\"\n";

/// [`RUST_APP_2021_MANIFEST`] with Cargo's target discovery off and a
/// test target its manifest places at `tests/mod.rs`, as RustCrypto's
/// crates write it.
const RUST_APP_2021_MOD_RS_TEST_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nautotests = false\nautobenches = false\nautoexamples = false\n\n[[test]]\nname = \"mod\"\npath = \"tests/mod.rs\"\n";

/// [`RUST_APP_2021_MOD_RS_TEST_MANIFEST`] with a bench target at
/// `benches/mod.rs` instead.
const RUST_APP_2021_MOD_RS_BENCH_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nautotests = false\nautobenches = false\nautoexamples = false\n\n[[bench]]\nname = \"mod\"\npath = \"benches/mod.rs\"\n";

/// [`RUST_APP_2021_MOD_RS_TEST_MANIFEST`] with an example target at
/// `examples/ex/mod.rs` instead.
const RUST_APP_2021_MOD_RS_EXAMPLE_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nautotests = false\nautobenches = false\nautoexamples = false\n\n[[example]]\nname = \"ex\"\npath = \"examples/ex/mod.rs\"\n";

/// [`RUST_APP_2021_MOD_RS_TEST_MANIFEST`] with the test target at
/// `tests/integration/mod.rs` instead.
const RUST_APP_2021_NESTED_MOD_RS_TEST_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nautotests = false\nautobenches = false\nautoexamples = false\n\n[[test]]\nname = \"integration\"\npath = \"tests/integration/mod.rs\"\n";

/// Upstream #3384: a call a sync writes into an expression macro's
/// arguments links as a fresh index links it.
pub fn rust_call_appears_in_a_macros_arguments() -> Case {
    Case::new(Change::BodyEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\n")
        .file("src/util.rs", "pub fn label() -> u8 {\n    1\n}\n")
        .file(
            "src/run.rs",
            "use crate::util::label;\n\npub fn run() {\n    println!(\"{}\", 1);\n}\n",
        )
        .write(
            "src/run.rs",
            "use crate::util::label;\n\npub fn run() {\n    println!(\"{}\", label());\n}\n",
        )
        .no_edge_before("function run", "calls", "function label")
        .edge_after("function run", "calls", "function label @src/util.rs")
}

/// Upstream #2720: a turbofish call a sync writes reaches the function it
/// wraps, as a fresh index links it.
pub fn rust_turbofish_call_appears() -> Case {
    Case::new(Change::BodyEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\n")
        .file("src/util.rs", "pub fn parse<T>() -> u8 {\n    1\n}\n")
        .file(
            "src/run.rs",
            "use crate::util::parse;\n\npub fn run() -> u8 {\n    0\n}\n",
        )
        .write(
            "src/run.rs",
            "use crate::util::parse;\n\npub fn run() -> u8 {\n    parse::<u16>()\n}\n",
        )
        .no_edge_before("function run", "calls", "function parse")
        .edge_after("function run", "calls", "function parse @src/util.rs")
}

/// Upstream #3014: a module the crate root gains inline (`mod util { … }`
/// in `lib.rs`) is the one `crate::util::` names, ahead of `src/util.rs`, so
/// an unchanged file's path call moves to it.
pub fn rust_module_path_moves_to_an_inline_module_the_root_gains() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod run;\n")
        .file("src/util.rs", "pub fn helper() -> u8 {\n    1\n}\n")
        .file(
            "src/run.rs",
            "pub fn run() -> u8 {\n    crate::util::helper()\n}\n",
        )
        .write(
            "src/lib.rs",
            "mod run;\n\nmod util {\n    pub fn helper() -> u8 {\n        2\n    }\n}\n",
        )
        .edge_before("function run", "calls", "function helper @src/util.rs")
        .edge_after("function run", "calls", "function helper @src/lib.rs")
        .no_edge_after("function run", "calls", "function helper @src/util.rs")
}

/// The inline module leaves the root again: the path call is `src/util.rs`'s.
pub fn rust_module_path_leaves_an_inline_module_the_root_loses() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod run;\n\nmod util {\n    pub fn helper() -> u8 {\n        2\n    }\n}\n",
        )
        .file("src/util.rs", "pub fn helper() -> u8 {\n    1\n}\n")
        .file(
            "src/run.rs",
            "pub fn run() -> u8 {\n    crate::util::helper()\n}\n",
        )
        .write("src/lib.rs", "mod run;\n")
        .edge_before("function run", "calls", "function helper @src/lib.rs")
        .edge_after("function run", "calls", "function helper @src/util.rs")
}

/// Upstream #3014: a block's `use` renamed by a sync binds the new name to
/// the item its path names.
pub fn rust_block_use_rename_rebinds_its_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\n")
        .file("src/util.rs", "pub fn take() {}\npub fn give() {}\n")
        .file(
            "src/run.rs",
            "pub fn run() {\n    use crate::util::take as consume;\n    consume();\n}\n",
        )
        .write(
            "src/run.rs",
            "pub fn run() {\n    use crate::util::give as consume;\n    consume();\n}\n",
        )
        .edge_before("function run", "calls", "function take")
        .edge_after("function run", "calls", "function give")
        .no_edge_after("function run", "calls", "function take")
}

const RUST_SPAWN_WORKSPACE: &str = "[workspace]\nmembers = [\"app\", \"examples\", \"helper\"]\n";
const RUST_SPAWN_APP_WITH: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = { path = \"../helper\" }\n";
const RUST_SPAWN_APP_WITHOUT: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";

/// Upstream #2692: a manifest that drops a dependency takes its crate's items
/// out of the reach of a `use` naming it.
pub fn rust_use_leaves_a_crate_its_manifest_stops_depending_on() -> Case {
    Case::new(Change::ControlFile, &[Language::Rust])
        .file("Cargo.toml", RUST_SPAWN_WORKSPACE)
        .file("app/Cargo.toml", RUST_SPAWN_APP_WITH)
        .file("app/src/lib.rs", "pub fn run() {}\n")
        .file(
            "app/tests/notify.rs",
            "use helper::task::spawn;\n\n#[test]\nfn notified() {\n    let _task = spawn(());\n}\n",
        )
        .file(
            "examples/Cargo.toml",
            "[package]\nname = \"examples\"\nversion = \"0.1.0\"\n",
        )
        .file(
            "examples/src/lib.rs",
            "pub fn spawn<T>(task: T) -> T {\n    task\n}\n",
        )
        .file(
            "helper/Cargo.toml",
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        )
        .file("helper/src/lib.rs", "pub mod task;\n")
        .file(
            "helper/src/task.rs",
            "pub fn spawn<T>(task: T) -> T {\n    task\n}\n",
        )
        .write("app/Cargo.toml", RUST_SPAWN_APP_WITHOUT)
        .edge_before(
            "function notified",
            "calls",
            "function spawn @helper/src/task.rs",
        )
        .no_edge_before(
            "function notified",
            "calls",
            "function spawn @examples/src/lib.rs",
        )
}

/// And a manifest that gains it brings them back in.
pub fn rust_use_reaches_a_crate_its_manifest_starts_depending_on() -> Case {
    Case::new(Change::ControlFile, &[Language::Rust])
        .file("Cargo.toml", RUST_SPAWN_WORKSPACE)
        .file("app/Cargo.toml", RUST_SPAWN_APP_WITHOUT)
        .file("app/src/lib.rs", "pub fn run() {}\n")
        .file(
            "app/tests/notify.rs",
            "use helper::task::spawn;\n\n#[test]\nfn notified() {\n    let _task = spawn(());\n}\n",
        )
        .file(
            "examples/Cargo.toml",
            "[package]\nname = \"examples\"\nversion = \"0.1.0\"\n",
        )
        .file(
            "examples/src/lib.rs",
            "pub fn spawn<T>(task: T) -> T {\n    task\n}\n",
        )
        .file(
            "helper/Cargo.toml",
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        )
        .file("helper/src/lib.rs", "pub mod task;\n")
        .file(
            "helper/src/task.rs",
            "pub fn spawn<T>(task: T) -> T {\n    task\n}\n",
        )
        .write("app/Cargo.toml", RUST_SPAWN_APP_WITH)
        .edge_after(
            "function notified",
            "calls",
            "function spawn @helper/src/task.rs",
        )
        .no_edge_after(
            "function notified",
            "calls",
            "function spawn @examples/src/lib.rs",
        )
}

const RUST_GLOB_CHAIN_MAIN: &str =
    "use dioxus::prelude::*;\n\nfn app() {\n    let _count = use_signal(0);\n}\n\nfn main() {}\n";
const RUST_GLOB_CHAIN_HOOKS_WITH: &str = "mod use_signal;\n\npub use use_signal::*;\n";
const RUST_GLOB_CHAIN_HOOKS_WITHOUT: &str = "mod use_signal;\n";

fn rust_glob_chain(hooks_before: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"dioxus\", \"hooks\", \"rsx\"]\n",
        )
        .file(
            "dioxus/Cargo.toml",
            "[package]\nname = \"dioxus\"\nversion = \"0.1.0\"\n\n[dependencies]\ndioxus-hooks = { path = \"../hooks\" }\n",
        )
        .file(
            "dioxus/src/lib.rs",
            "pub use dioxus_hooks as hooks;\n\npub mod prelude {\n    pub use crate::hooks::*;\n}\n",
        )
        .file(
            "hooks/Cargo.toml",
            "[package]\nname = \"dioxus-hooks\"\nversion = \"0.1.0\"\n",
        )
        .file("hooks/src/lib.rs", hooks_before)
        .file(
            "hooks/src/use_signal.rs",
            "pub fn use_signal<T>(init: T) -> T {\n    init\n}\n",
        )
        .file(
            "rsx/Cargo.toml",
            "[package]\nname = \"dioxus-rsx\"\nversion = \"0.1.0\"\n",
        )
        .file("rsx/src/lib.rs", "pub fn use_signal() {}\n")
        .file(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndioxus = { path = \"../dioxus\" }\n",
        )
        .file("app/src/main.rs", RUST_GLOB_CHAIN_MAIN)
}

/// Upstream #2714: a module in the middle of a glob chain stops passing a
/// name on (`pub use use_signal::*` goes), so a file that globs the chain's
/// head no longer reaches it, though no node of that name changed.
pub fn rust_glob_chain_middle_module_drops_its_glob() -> Case {
    rust_glob_chain(RUST_GLOB_CHAIN_HOOKS_WITH)
        .write("hooks/src/lib.rs", RUST_GLOB_CHAIN_HOOKS_WITHOUT)
        .edge_before(
            "function app",
            "calls",
            "function use_signal @hooks/src/use_signal.rs",
        )
        .no_edge_after(
            "function app",
            "calls",
            "function use_signal @hooks/src/use_signal.rs",
        )
        .no_edge_after(
            "function app",
            "calls",
            "function use_signal @rsx/src/lib.rs",
        )
}

/// And the middle module starts passing it on again.
pub fn rust_glob_chain_middle_module_gains_its_glob() -> Case {
    rust_glob_chain(RUST_GLOB_CHAIN_HOOKS_WITHOUT)
        .write("hooks/src/lib.rs", RUST_GLOB_CHAIN_HOOKS_WITH)
        .no_edge_before(
            "function app",
            "calls",
            "function use_signal @hooks/src/use_signal.rs",
        )
        .edge_after(
            "function app",
            "calls",
            "function use_signal @hooks/src/use_signal.rs",
        )
}

const RUST_NAMED_REEXPORT_MAIN: &str =
    "use crate::types::make_list;\n\npub fn run() -> usize {\n    make_list()\n}\n";

/// Upstream #2702: a module's named re-export (`pub use self::list::make_list`)
/// that a sync adds is what an unchanged file's `use` of the name reaches,
/// ahead of a namesake elsewhere.
pub fn rust_use_reaches_a_name_its_module_starts_passing_on() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod types;\nmod decoy;\nmod run;\n")
        .file("src/types/mod.rs", "mod list;\n")
        .file(
            "src/types/list.rs",
            "pub fn make_list() -> usize {\n    6\n}\n",
        )
        .file("src/decoy.rs", "pub fn make_list() -> usize {\n    7\n}\n")
        .file("src/run.rs", RUST_NAMED_REEXPORT_MAIN)
        .write(
            "src/types/mod.rs",
            "mod list;\npub use self::list::make_list;\n",
        )
        .no_edge_before(
            "function run",
            "calls",
            "function make_list @src/types/list.rs",
        )
        .edge_after(
            "function run",
            "calls",
            "function make_list @src/types/list.rs",
        )
        .no_edge_after("function run", "calls", "function make_list @src/decoy.rs")
}

/// Upstream #2702: a module whose file a `#[path]` names says nothing about
/// its items, so a sync that adds the attribute leaves the name to name
/// matching, and one that removes it reads the module's file again.
pub fn rust_use_through_a_module_that_gains_a_path_attribute() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sys;\nmod user;\n")
        .file("src/sys/mod.rs", "mod imp;\n\npub use imp::Handle;\n")
        .file("src/sys/imp.rs", "pub use std::fs::File as Handle;\n")
        .file("src/sys/ios.rs", "pub struct Handle;\n")
        .file(
            "src/user.rs",
            "use crate::sys::Handle;\n\npub fn open(handle: Handle) {}\n",
        )
        .write(
            "src/sys/mod.rs",
            "#[path = \"ios.rs\"]\nmod imp;\n\npub use imp::Handle;\n",
        )
        .no_edge_before("function open", "references", "struct Handle")
        .edge_after(
            "function open",
            "references",
            "struct Handle @src/sys/ios.rs",
        )
}

static RUST_PARKED_CONSUME_CALLS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut text = String::new();
    for index in 0..501 {
        text.push_str(&format!("pub fn n{index}() {{\n    consume();\n}}\n"));
    }
    text
});

/// Upstream #3014: a renamed `use` (`use crate::util::take as consume;`)
/// whose module gains the item it names reaches it, past the tail ceiling:
/// 501 parked calls elsewhere share the tail `consume`.
pub fn rust_renamed_use_reaches_an_item_its_module_gains_past_the_tail_ceiling() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\nmod noise;\n")
        .file("src/util.rs", "pub fn other() {}\n")
        .file(
            "src/run.rs",
            "use crate::util::take as consume;\n\npub fn run() {\n    consume();\n}\n",
        )
        .file("src/noise.rs", RUST_PARKED_CONSUME_CALLS.as_str())
        .write("src/util.rs", "pub fn other() {}\npub fn take() {}\n")
        .edge_after("function run", "calls", "function take @src/util.rs")
}

static RUST_PARKED_HELPER_PATHS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut text = String::new();
    for index in 0..501 {
        text.push_str(&format!(
            "pub fn n{index}() {{\n    crate::nowhere::helper();\n}}\n"
        ));
    }
    text
});

/// Upstream #3014: a module-path call (`crate::util::helper()`) reaches a
/// name its module starts passing on (`pub use self::inner::helper;`), past
/// the tail ceiling: 501 parked module-path calls elsewhere share the tail
/// `helper`, and no node named `helper` changes.
pub fn rust_module_path_reaches_a_name_its_module_starts_passing_on_past_the_tail_ceiling() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\nmod noise;\n")
        .file("src/util/mod.rs", "mod inner;\n")
        .file("src/util/inner.rs", "pub fn helper() {}\n")
        .file(
            "src/run.rs",
            "pub fn run() {\n    crate::util::helper();\n}\n",
        )
        .file("src/noise.rs", RUST_PARKED_HELPER_PATHS.as_str())
        .write(
            "src/util/mod.rs",
            "mod inner;\npub use self::inner::helper;\n",
        )
        .no_edge_before("function run", "calls", "function helper")
        .edge_after(
            "function run",
            "calls",
            "function helper @src/util/inner.rs",
        )
}

/// Upstream #3014: an inline module renamed into the name a path walks
/// (`mod util2 { … }` becomes `mod util { … }`) shadows `src/util.rs`, though
/// no node of the file changes: the path call moves to the inline module's.
pub fn rust_module_path_moves_to_an_inline_module_renamed_into_its_name() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod run;\n\nmod util2 {\n    pub fn helper() -> u8 {\n        2\n    }\n}\n",
        )
        .file("src/util.rs", "pub fn helper() -> u8 {\n    1\n}\n")
        .file(
            "src/run.rs",
            "pub fn run() -> u8 {\n    crate::util::helper()\n}\n",
        )
        .write(
            "src/lib.rs",
            "mod run;\n\nmod util {\n    pub fn helper() -> u8 {\n        2\n    }\n}\n",
        )
        .edge_before("function run", "calls", "function helper @src/util.rs")
        .edge_after("function run", "calls", "function helper @src/lib.rs")
        .no_edge_after("function run", "calls", "function helper @src/util.rs")
}

/// Upstream #3014: `mod util;` in the crate root becomes an empty inline
/// `mod util { }`, which shadows `src/util.rs`, though no node of either
/// file changes: the path call into the file's module stops linking.
pub fn rust_module_path_loses_its_file_module_to_an_empty_inline_module() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\n")
        .file("src/util.rs", "pub fn take() {}\n")
        .file(
            "src/run.rs",
            "pub fn run() {\n    crate::util::take();\n}\n",
        )
        .write("src/lib.rs", "mod util {\n}\nmod run;\n")
        .edge_before("function run", "calls", "function take @src/util.rs")
        .no_edge_after("function run", "calls", "function take")
}

/// Upstream #3014: an inline module's braces leave an item of the crate root
/// on the lines it keeps (`mod inner {` gains a `//`), so the item's node
/// stays as it was while its module changes (an item between keeps the
/// comment from being its docstring), and the path call to `crate::take`,
/// unresolved before, has no edge into the file to re-resolve by: it links
/// to the item.
pub fn rust_module_path_reaches_an_item_an_inline_module_unwraps_in_place() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod run;\nmod inner {\npub struct Marker;\npub fn take() {}\n}\n",
        )
        .file("src/run.rs", "pub fn run() {\n    crate::take();\n}\n")
        .write(
            "src/lib.rs",
            "mod run;\n// mod inner {\npub struct Marker;\npub fn take() {}\n// }\n",
        )
        .no_edge_before("function run", "calls", "function take")
        .edge_after("function run", "calls", "function take @src/lib.rs")
}

const RUST_TWO_TAKES_LIB: &str = "mod a;\nmod b;\nmod prelude;\nmod run;\n";

/// Upstream #3014: a module-level `use` that binds a module under another
/// name (`pub use crate::a as m;`) and moves to another module (`crate::b`)
/// moves a path written through it (`crate::prelude::m::take()`) to the
/// item of the new module, though no node named `take` changes.
pub fn rust_module_path_follows_a_renamed_module_use_to_its_new_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", RUST_TWO_TAKES_LIB)
        .file("src/a.rs", "pub fn take() {}\n")
        .file("src/b.rs", "pub fn take() {}\n")
        .file("src/prelude.rs", "pub use crate::a as m;\n")
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::prelude::m::take();\n}\n",
        )
        .write("src/prelude.rs", "pub use crate::b as m;\n")
        .edge_before("function go", "calls", "function take @src/a.rs")
        .edge_after("function go", "calls", "function take @src/b.rs")
        .no_edge_after("function go", "calls", "function take @src/a.rs")
}

/// Upstream #3014: a module re-exported by its own name (`pub use
/// crate::a::inner;`) that moves to another module's `inner` moves the
/// path an unchanged file writes through its `use` of it (`inner::take()`).
pub fn rust_module_path_follows_a_reexported_module_to_its_new_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", RUST_TWO_TAKES_LIB)
        .file("src/a.rs", "pub mod inner;\n")
        .file("src/a/inner.rs", "pub fn take() {}\n")
        .file("src/b.rs", "pub mod inner;\n")
        .file("src/b/inner.rs", "pub fn take() {}\n")
        .file("src/prelude.rs", "pub use crate::a::inner;\n")
        .file(
            "src/run.rs",
            "use crate::prelude::inner;\n\npub fn go() {\n    inner::take();\n}\n",
        )
        .write("src/prelude.rs", "pub use crate::b::inner;\n")
        .edge_before("function go", "calls", "function take @src/a/inner.rs")
        .edge_after("function go", "calls", "function take @src/b/inner.rs")
        .no_edge_after("function go", "calls", "function take @src/a/inner.rs")
}

/// Upstream #3014: a glob over a module a `use` renames (`use
/// crate::prelude::m::*;`) brings in the items of the module the rename
/// moves to.
pub fn rust_glob_follows_a_renamed_module_use_to_its_new_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", RUST_TWO_TAKES_LIB)
        .file("src/a.rs", "pub fn take() {}\n")
        .file("src/b.rs", "pub fn take() {}\n")
        .file("src/prelude.rs", "pub use crate::a as m;\n")
        .file(
            "src/run.rs",
            "use crate::prelude::m::*;\n\npub fn go() {\n    take();\n}\n",
        )
        .write("src/prelude.rs", "pub use crate::b as m;\n")
        .edge_before("function go", "calls", "function take @src/a.rs")
        .edge_after("function go", "calls", "function take @src/b.rs")
        .no_edge_after("function go", "calls", "function take @src/a.rs")
}

/// Upstream #3014: a rename of a module that is itself a rename (`pub use
/// crate::prelude::m as n;`, `m` being `crate::a`) moving to another rename
/// (`k`, being `crate::b`) moves a path written through it.
pub fn rust_module_path_follows_a_rename_of_a_renamed_module_to_its_new_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod a;\nmod b;\nmod facade;\nmod prelude;\nmod run;\n",
        )
        .file("src/a.rs", "pub fn take() {}\n")
        .file("src/b.rs", "pub fn take() {}\n")
        .file(
            "src/prelude.rs",
            "pub use crate::a as m;\npub use crate::b as k;\n",
        )
        .file("src/facade.rs", "pub use crate::prelude::m as n;\n")
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::facade::n::take();\n}\n",
        )
        .write("src/facade.rs", "pub use crate::prelude::k as n;\n")
        .edge_before("function go", "calls", "function take @src/a.rs")
        .edge_after("function go", "calls", "function take @src/b.rs")
        .no_edge_after("function go", "calls", "function take @src/a.rs")
}

/// Upstream #3014: a module file that declares no item of its own (`src/a.rs`
/// holding only `pub mod b;`) and appears is the step a module path
/// (`crate::a::b::take()`) walks through, though the item it reaches is
/// another file's and no node named `take` changes.
pub fn rust_module_path_reaches_an_item_below_a_module_file_that_appears() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod run;\n")
        .file("src/a/b.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::a::b::take();\n}\n")
        .write("src/a.rs", "pub mod b;\n")
        .no_edge_before("function go", "calls", "function take")
        .edge_after("function go", "calls", "function take @src/a/b.rs")
}

/// The module file goes again: the module path walks nowhere.
pub fn rust_module_path_leaves_an_item_below_a_module_file_that_goes() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod run;\n")
        .file("src/a.rs", "pub mod b;\n")
        .file("src/a/b.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::a::b::take();\n}\n")
        .remove("src/a.rs")
        .edge_before("function go", "calls", "function take @src/a/b.rs")
        .no_edge_after("function go", "calls", "function take")
}

/// Upstream #3014: the crate root starts declaring a module (`mod x;` in
/// `lib.rs`, with its file `src/x.rs`, which holds only `pub mod y;`), and a
/// module path through it (`crate::x::y::take()`) reaches the item below.
pub fn rust_module_path_reaches_a_module_the_root_starts_declaring() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod run;\n")
        .file("src/x/y.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::x::y::take();\n}\n")
        .write("src/lib.rs", "mod run;\nmod x;\n")
        .write("src/x.rs", "pub mod y;\n")
        .no_edge_before("function go", "calls", "function take")
        .edge_after("function go", "calls", "function take @src/x/y.rs")
}

/// The crate root stops declaring the module (`mod x;` and `src/x.rs`
/// go): the module path walks nowhere.
pub fn rust_module_path_leaves_a_module_the_root_stops_declaring() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod run;\nmod x;\n")
        .file("src/x.rs", "pub mod y;\n")
        .file("src/x/y.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::x::y::take();\n}\n")
        .write("src/lib.rs", "mod run;\n")
        .remove("src/x.rs")
        .edge_before("function go", "calls", "function take @src/x/y.rs")
        .no_edge_after("function go", "calls", "function take")
}

/// A module that re-exports an item from inside a macro's braces, as tokio's
/// `src/sync/mod.rs` writes its `cfg_sync! { … }`: the file has no node
/// that names the item.
const RUST_SYNC_MODULE: &str = "cfg_sync! {\n    mod mutex;\n    pub use mutex::take;\n}\n";
const RUST_SYNC_MODULE_UNCLOSED: &str =
    "cfg_sync! {\n    mod mutex;\n    pub use mutex::take;\n}\n\nfn broken() {\n";

/// Upstream #3014: a module that re-exports an item and declares none of
/// its own stops closing its braces (an unclosed `fn broken() {` at its
/// end): its `use`s can't be followed, so a module path through it
/// (`crate::sync::take()`) names nothing, as on a fresh index, though no
/// node named `take` changes.
pub fn rust_module_path_leaves_a_module_whose_braces_stop_closing() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod run;\n")
        .file("src/sync/mod.rs", RUST_SYNC_MODULE)
        .file("src/sync/mutex.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::sync::take();\n}\n")
        .write("src/sync/mod.rs", RUST_SYNC_MODULE_UNCLOSED)
        .edge_before("function go", "calls", "function take @src/sync/mutex.rs")
        .no_edge_after("function go", "calls", "function take")
}

/// The braces close again: the path through the module, and a name a `use`
/// takes through it (`use crate::sync::take;`), reach the item it
/// re-exports as before.
pub fn rust_module_path_returns_to_a_module_whose_braces_close_again() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod run;\nmod import;\n")
        .file("src/sync/mod.rs", RUST_SYNC_MODULE)
        .file("src/sync/mutex.rs", "pub fn take() {}\n")
        .file("src/run.rs", "pub fn go() {\n    crate::sync::take();\n}\n")
        .file(
            "src/import.rs",
            "use crate::sync::take;\n\npub fn call() {\n    take();\n}\n",
        )
        .write("src/sync/mod.rs", RUST_SYNC_MODULE_UNCLOSED)
        .then()
        .write("src/sync/mod.rs", RUST_SYNC_MODULE)
        .edge_throughout("function go", "calls", "function take @src/sync/mutex.rs")
        .edge_throughout("function call", "calls", "function take @src/sync/mutex.rs")
}

/// Upstream #3014: an item a `use` renames (`use crate::util::take as
/// consume;`) becomes a function in place (`pub type take` → `pub fn take`):
/// the file's row names the same items before and after, so only the node
/// that came takes the rename's call with it, which then links.
pub fn rust_renamed_call_links_once_its_item_becomes_a_function() -> Case {
    Case::new(Change::BodyEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod run;\n")
        .file("src/util.rs", "pub type take = u8;\n")
        .file(
            "src/run.rs",
            "use crate::util::take as consume;\n\npub fn go() {\n    consume();\n}\n",
        )
        .write("src/util.rs", "pub fn take() {}\n")
        .edge_after("function go", "calls", "function take @src/util.rs")
}

/// A module that passes on what its globs bring in: `mutex`'s items through
/// a `pub` glob, to a path from anywhere, and `lock`'s through a private
/// one, to a path from a module inside it (`super::hold()`).
const RUST_GLOB_SYNC_MODULE: &str =
    "mod mutex;\nmod lock;\nmod child;\npub use mutex::*;\nuse lock::*;\n";
const RUST_GLOB_SYNC_MODULE_UNCLOSED: &str =
    "mod mutex;\nmod lock;\nmod child;\npub use mutex::*;\nuse lock::*;\n\nfn broken() {\n";

fn rust_glob_sync_module(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod run;\n")
        .file("src/sync/mod.rs", sync_module)
        .file("src/sync/mutex.rs", "pub fn take() {}\n")
        .file("src/sync/lock.rs", "pub fn hold() {}\n")
        .file(
            "src/sync/child.rs",
            "pub fn wait() {\n    super::hold();\n}\n",
        )
        .file("src/run.rs", "pub fn go() {\n    crate::sync::take();\n}\n")
}

/// Upstream #3014: a module whose globs bring an item in stops closing its
/// braces: its globs can't be followed, so the paths through it name
/// nothing, as on a fresh index, though no node of the items' names
/// changes and the module's own items and `use` names are not theirs.
pub fn rust_module_path_leaves_a_glob_whose_module_stops_closing_its_braces() -> Case {
    rust_glob_sync_module(RUST_GLOB_SYNC_MODULE)
        .write("src/sync/mod.rs", RUST_GLOB_SYNC_MODULE_UNCLOSED)
        .edge_before("function go", "calls", "function take @src/sync/mutex.rs")
        .edge_before("function wait", "calls", "function hold @src/sync/lock.rs")
        .no_edge_after("function go", "calls", "function take")
        .no_edge_after("function wait", "calls", "function hold")
}

/// The braces close again: the paths reach what the globs bring in.
pub fn rust_module_path_returns_to_a_glob_whose_module_closes_its_braces_again() -> Case {
    rust_glob_sync_module(RUST_GLOB_SYNC_MODULE_UNCLOSED)
        .write("src/sync/mod.rs", RUST_GLOB_SYNC_MODULE)
        .no_edge_before("function go", "calls", "function take")
        .no_edge_before("function wait", "calls", "function hold")
        .edge_after("function go", "calls", "function take @src/sync/mutex.rs")
        .edge_after("function wait", "calls", "function hold @src/sync/lock.rs")
}

/// A chain of `pub` globs, `prelude` → `sync` → `mutex` → `guard`, whose
/// middle module `sync` holds nothing but its glob.
const RUST_GLOB_CHAIN_SYNC: &str = "mod mutex;\npub use mutex::*;\n";
const RUST_GLOB_CHAIN_SYNC_UNCLOSED: &str = "mod mutex;\npub use mutex::*;\n\nfn broken() {\n";

fn rust_glob_chain_through_sync(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod prelude;\nmod sync;\nmod run;\n")
        .file("src/prelude.rs", "pub use crate::sync::*;\n")
        .file("src/sync/mod.rs", sync_module)
        .file("src/sync/mutex.rs", "mod guard;\npub use guard::*;\n")
        .file("src/sync/mutex/guard.rs", "pub fn take() {}\n")
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::prelude::take();\n}\n",
        )
}

/// Upstream #3014: the middle module of a glob chain stops closing its
/// braces: a path through the module that globs it, to an item two globs
/// below it, names nothing, as on a fresh index.
pub fn rust_glob_chain_middle_module_stops_closing_its_braces() -> Case {
    rust_glob_chain_through_sync(RUST_GLOB_CHAIN_SYNC)
        .write("src/sync/mod.rs", RUST_GLOB_CHAIN_SYNC_UNCLOSED)
        .edge_before(
            "function go",
            "calls",
            "function take @src/sync/mutex/guard.rs",
        )
        .no_edge_after("function go", "calls", "function take")
}

/// And its braces close again: the path reaches the item down the chain.
pub fn rust_glob_chain_middle_module_closes_its_braces_again() -> Case {
    rust_glob_chain_through_sync(RUST_GLOB_CHAIN_SYNC_UNCLOSED)
        .write("src/sync/mod.rs", RUST_GLOB_CHAIN_SYNC)
        .no_edge_before("function go", "calls", "function take")
        .edge_after(
            "function go",
            "calls",
            "function take @src/sync/mutex/guard.rs",
        )
}

/// A module that globs its parent (`use super::*;`), which binds an item by
/// a private `use` (`use util::take;` in the crate root): a module inside
/// it names the item through it (`super::take()`), as Rust lets a module
/// inside another name what that one imports.
const RUST_PARENT_GLOB_SYNC: &str = "mod child;\nuse super::*;\n";
const RUST_PARENT_GLOB_SYNC_UNCLOSED: &str = "mod child;\nuse super::*;\n\nfn broken() {\n";
const RUST_PARENT_GLOB_SYNC_WITHOUT: &str = "mod child;\n";

fn rust_parent_glob(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod util;\nmod sync;\nuse util::take;\n")
        .file("src/util.rs", "pub fn take() {}\n")
        .file("src/sync/mod.rs", sync_module)
        .file(
            "src/sync/child.rs",
            "pub fn wait() {\n    super::take();\n}\n",
        )
}

/// Upstream #3014: the module that globs its parent stops closing its
/// braces: the name its glob takes from the parent's private `use` is gone
/// from the path through it.
pub fn rust_module_path_leaves_a_parent_glob_whose_module_stops_closing_its_braces() -> Case {
    rust_parent_glob(RUST_PARENT_GLOB_SYNC)
        .write("src/sync/mod.rs", RUST_PARENT_GLOB_SYNC_UNCLOSED)
        .edge_before("function wait", "calls", "function take @src/util.rs")
        .no_edge_after("function wait", "calls", "function take")
}

/// The braces close again: the path reaches the item the parent's private
/// `use` binds.
pub fn rust_module_path_returns_to_a_parent_glob_whose_module_closes_its_braces_again() -> Case {
    rust_parent_glob(RUST_PARENT_GLOB_SYNC_UNCLOSED)
        .write("src/sync/mod.rs", RUST_PARENT_GLOB_SYNC)
        .no_edge_before("function wait", "calls", "function take")
        .edge_after("function wait", "calls", "function take @src/util.rs")
}

/// The module gains the glob of its parent: the path through it reaches
/// the item the parent's private `use` binds.
pub fn rust_module_path_reaches_a_private_use_through_a_parent_glob_that_comes() -> Case {
    rust_parent_glob(RUST_PARENT_GLOB_SYNC_WITHOUT)
        .write("src/sync/mod.rs", RUST_PARENT_GLOB_SYNC)
        .no_edge_before("function wait", "calls", "function take")
        .edge_after("function wait", "calls", "function take @src/util.rs")
}

/// And the glob goes: the path names nothing.
pub fn rust_module_path_leaves_a_private_use_through_a_parent_glob_that_goes() -> Case {
    rust_parent_glob(RUST_PARENT_GLOB_SYNC)
        .write("src/sync/mod.rs", RUST_PARENT_GLOB_SYNC_WITHOUT)
        .edge_before("function wait", "calls", "function take @src/util.rs")
        .no_edge_after("function wait", "calls", "function take")
}

/// A module (`src/a/sync.rs`) that holds no `x` and globs a module that
/// holds none either, beside a crate-root module of the same name that does
/// (`src/sync.rs`): `sync::x()` in `src/a.rs` walks to the first, never to
/// the second.
const RUST_UNTOLD_PATH_SYNC: &str = "mod inner;\npub use inner::*;\n";
const RUST_UNTOLD_PATH_SYNC_UNCLOSED: &str = "mod inner;\npub use inner::*;\n\nfn broken() {\n";

fn rust_untold_path(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod a;\n")
        .file("src/sync.rs", "pub fn x() {}\n")
        .file(
            "src/a.rs",
            "mod sync;\n\npub fn go() {\n    sync::x();\n}\n",
        )
        .file("src/a/sync.rs", sync_module)
        .file("src/a/sync/inner.rs", "pub fn y() {}\n")
}

/// Upstream #3014: the module a path walks to stops closing its braces, so
/// what it holds can't be told; the path still names nothing, as it did
/// before, and as on a fresh index, rather than a crate-root module of the
/// head's name.
pub fn rust_module_path_into_a_module_that_stops_closing_its_braces_takes_no_root_namesake() -> Case
{
    rust_untold_path(RUST_UNTOLD_PATH_SYNC)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function x @src/sync.rs")
}

/// The braces close again: the module holds no `x`, and the path names
/// nothing.
pub fn rust_module_path_into_a_module_that_closes_its_braces_again_takes_no_root_namesake() -> Case
{
    rust_untold_path(RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC)
        .no_edge_after("function go", "calls", "function x @src/sync.rs")
}

/// A glob over `crate::sync` (`src/sync/mod.rs`), which brings in no
/// `helper`, beside another module named `sync` that holds one
/// (`src/other/sync.rs`): the bare `helper()` the globbing file writes is
/// neither.
const RUST_UNTOLD_GLOB_SYNC: &str = "mod mutex;\npub use mutex::*;\n";
const RUST_UNTOLD_GLOB_SYNC_UNCLOSED: &str = "mod mutex;\npub use mutex::*;\n\nfn broken() {\n";

fn rust_untold_glob(sync_module: &'static str) -> Case {
    rust_untold_glob_with(
        sync_module,
        "use crate::sync::*;\n\npub fn go() {\n    helper();\n}\n",
    )
}

fn rust_untold_glob_with(sync_module: &'static str, run: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod other;\nmod run;\n")
        .file("src/sync/mod.rs", sync_module)
        .file("src/sync/mutex.rs", "pub fn take() {}\n")
        .file("src/other/mod.rs", "pub mod sync;\n")
        .file("src/other/sync.rs", "pub fn helper() {}\n")
        .file("src/run.rs", run)
}

/// Upstream #2714: the globbed module stops closing its braces, so what
/// the glob brings in can't be told; the bare name still links nothing, as
/// it did before, and as on a fresh index, rather than an item of another
/// module the glob's last segment names.
pub fn rust_glob_over_a_module_that_stops_closing_its_braces_takes_no_namesake_module() -> Case {
    rust_untold_glob(RUST_UNTOLD_GLOB_SYNC)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function helper @src/other/sync.rs")
}

/// The braces close again: the glob brings in no `helper`, and the name
/// links nothing.
pub fn rust_glob_over_a_module_that_closes_its_braces_again_takes_no_namesake_module() -> Case {
    rust_untold_glob(RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC)
        .no_edge_after("function go", "calls", "function helper @src/other/sync.rs")
}

/// A module (`src/a/sync.rs`) that passes `x` on by a `use` from a module
/// that holds none (`src/a/sync/inner.rs`), beside a crate-root module of
/// the head's name that does (`src/sync.rs`): `sync::x()` in `src/a.rs`
/// names neither.
const RUST_UNTOLD_USE_INNER: &str = "pub fn y() {}\n";
const RUST_UNTOLD_USE_INNER_UNCLOSED: &str = "pub fn y() {}\n\nfn broken() {\n";

fn rust_untold_use(inner_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod a;\n")
        .file("src/sync.rs", "pub fn x() {}\n")
        .file(
            "src/a.rs",
            "mod sync;\n\npub fn go() {\n    sync::x();\n}\n",
        )
        .file("src/a/sync.rs", "mod inner;\npub use inner::x;\n")
        .file("src/a/sync/inner.rs", inner_module)
}

/// Upstream #3014: the module a `use` of the walked module passes the name
/// on from stops closing its braces; the path still names nothing, as on a
/// fresh index, rather than a crate-root module of the head's name.
pub fn rust_module_use_from_a_module_that_stops_closing_its_braces_takes_no_root_namesake() -> Case
{
    rust_untold_use(RUST_UNTOLD_USE_INNER)
        .write("src/a/sync/inner.rs", RUST_UNTOLD_USE_INNER_UNCLOSED)
        .no_edge_before("function go", "calls", "function x @src/sync.rs")
}

/// The braces close again: the `use` passes on nothing, and the path names
/// nothing.
pub fn rust_module_use_from_a_module_that_closes_its_braces_again_takes_no_root_namesake() -> Case {
    rust_untold_use(RUST_UNTOLD_USE_INNER_UNCLOSED)
        .write("src/a/sync/inner.rs", RUST_UNTOLD_USE_INNER)
        .no_edge_after("function go", "calls", "function x @src/sync.rs")
}

/// The glob over `crate::sync` beside a second glob the walk can't follow
/// (`use io::*;`, its `io` the standard library's by `use std::io;`): what
/// the globs bring in can't be followed whatever `sync` holds, so the bare
/// name is left to the module names the globs end in, `src/other/sync.rs`'s
/// `helper`, with the braces of `sync` closing or not.
fn rust_untold_glob_beside_an_unfollowed_one(sync_module: &'static str) -> Case {
    rust_untold_glob_with(
        sync_module,
        "use crate::sync::*;\nuse std::io;\nuse io::*;\n\npub fn go() {\n    helper();\n}\n",
    )
}

/// Upstream #2714: the globbed module stops closing its braces beside a
/// glob that can't be followed: the name keeps the module-name fallback,
/// as on a fresh index.
pub fn rust_glob_beside_an_unfollowed_one_keeps_its_namesake_module_as_braces_stop_closing() -> Case
{
    rust_untold_glob_beside_an_unfollowed_one(RUST_UNTOLD_GLOB_SYNC)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .edge_before("function go", "calls", "function helper @src/other/sync.rs")
        .edge_after("function go", "calls", "function helper @src/other/sync.rs")
}

/// And the braces close again: the fallback is the same.
pub fn rust_glob_beside_an_unfollowed_one_keeps_its_namesake_module_as_braces_close_again() -> Case
{
    rust_untold_glob_beside_an_unfollowed_one(RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC)
        .edge_before("function go", "calls", "function helper @src/other/sync.rs")
        .edge_after("function go", "calls", "function helper @src/other/sync.rs")
}

/// A module (`src/a/sync.rs`) that holds no `x` and globs a module that
/// holds none either, beside a crate-root module that does (`src/sync.rs`):
/// a `x` a `use` binds through the first (`use crate::a::sync::x;`) is
/// neither.
fn rust_untold_use_binding(sync_module: &'static str, run: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod a;\nmod run;\n")
        .file("src/sync.rs", "pub fn x() {}\npub fn consume() {}\n")
        .file("src/a.rs", "pub mod sync;\n")
        .file("src/a/sync.rs", sync_module)
        .file("src/a/sync/inner.rs", "pub fn y() {}\n")
        .file("src/run.rs", run)
}

const RUST_UNTOLD_USE_RUN: &str = "use crate::a::sync::x;\n\npub fn go() {\n    x();\n}\n";
const RUST_UNTOLD_BLOCK_USE_RUN: &str = "pub fn go() {\n    use crate::a::sync::x;\n    x();\n}\n";
const RUST_UNTOLD_RENAMED_USE_RUN: &str =
    "use crate::a::sync::x as consume;\n\npub fn go() {\n    consume();\n}\n";

/// Upstream #3014: the module a `use` walks through stops closing its
/// braces, so what it holds can't be told; the name the `use` binds still
/// links nothing, as it did before, and as on a fresh index, rather than a
/// namesake elsewhere by name matching.
pub fn rust_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC, RUST_UNTOLD_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function x @src/sync.rs")
}

/// The braces close again: the module holds no `x`, and the name links
/// nothing.
pub fn rust_use_through_a_module_that_closes_its_braces_again_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC_UNCLOSED, RUST_UNTOLD_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC)
        .no_edge_after("function go", "calls", "function x @src/sync.rs")
}

/// The same `use` written in the function's body.
pub fn rust_block_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC, RUST_UNTOLD_BLOCK_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function x @src/sync.rs")
}

/// And its braces close again.
pub fn rust_block_use_through_a_module_that_closes_its_braces_again_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC_UNCLOSED, RUST_UNTOLD_BLOCK_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC)
        .no_edge_after("function go", "calls", "function x @src/sync.rs")
}

/// A rename of the item (`use crate::a::sync::x as consume;`): the
/// renamed call links nothing, never the crate root's `consume`.
pub fn rust_renamed_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC, RUST_UNTOLD_RENAMED_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function consume @src/sync.rs")
}

/// And its braces close again.
pub fn rust_renamed_use_through_a_module_that_closes_its_braces_again_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_UNTOLD_PATH_SYNC_UNCLOSED, RUST_UNTOLD_RENAMED_USE_RUN)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC)
        .no_edge_after("function go", "calls", "function consume @src/sync.rs")
}

/// A type a `use` binds through the same module (`use
/// crate::a::sync::Widget;`), beside a project namesake (`src/decoy.rs`).
fn rust_untold_type_use(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod decoy;\nmod a;\nmod run;\n")
        .file("src/decoy.rs", "pub struct Widget;\n")
        .file("src/a.rs", "pub mod sync;\n")
        .file("src/a/sync.rs", sync_module)
        .file("src/a/sync/inner.rs", "pub struct Gadget;\n")
        .file(
            "src/run.rs",
            "use crate::a::sync::Widget;\n\npub fn go() -> Option<Widget> {\n    None\n}\n",
        )
}

/// The module stops closing its braces: the type the `use` binds is no
/// namesake's.
pub fn rust_type_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake() -> Case {
    rust_untold_type_use(RUST_UNTOLD_PATH_SYNC)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .no_edge_before("function go", "references", "struct Widget @src/decoy.rs")
}

/// And its braces close again.
pub fn rust_type_use_through_a_module_that_closes_its_braces_again_takes_no_namesake() -> Case {
    rust_untold_type_use(RUST_UNTOLD_PATH_SYNC_UNCLOSED)
        .write("src/a/sync.rs", RUST_UNTOLD_PATH_SYNC)
        .no_edge_after("function go", "references", "struct Widget @src/decoy.rs")
}

/// A file that globs `crate::sync` and binds `helper` only in another
/// function's `use`: a bare `helper()` outside that block is what the glob
/// brings in, which is none, never the `use`'s item by name matching.
fn rust_untold_glob_beside_a_block_use(sync_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod sync;\nmod z;\nmod run;\n")
        .file("src/sync/mod.rs", sync_module)
        .file("src/sync/mutex.rs", "pub fn take() {}\n")
        .file("src/z.rs", "pub fn helper() {}\n")
        .file(
            "src/run.rs",
            "use crate::sync::*;\n\nfn other() {\n    use crate::z::helper;\n    helper();\n}\n\n\
             pub fn go() {\n    helper();\n}\n",
        )
}

/// Upstream #2714: the globbed module stops closing its braces, so what
/// the glob brings in can't be told; the bare name still links nothing.
pub fn rust_glob_beside_a_block_use_over_a_module_that_stops_closing_its_braces_takes_no_namesake()
-> Case {
    rust_untold_glob_beside_a_block_use(RUST_UNTOLD_GLOB_SYNC)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .no_edge_before("function go", "calls", "function helper @src/z.rs")
}

/// And its braces close again.
pub fn rust_glob_beside_a_block_use_over_a_module_that_closes_its_braces_again_takes_no_namesake()
-> Case {
    rust_untold_glob_beside_a_block_use(RUST_UNTOLD_GLOB_SYNC_UNCLOSED)
        .write("src/sync/mod.rs", RUST_UNTOLD_GLOB_SYNC)
        .no_edge_after("function go", "calls", "function helper @src/z.rs")
}

/// A module that writes its item inside a macro's braces (`cfg_rt! { pub
/// fn spawn() {} }`, which no node names), beside a project namesake
/// (`src/other.rs`): `use crate::rt::spawn;` binds neither.
const RUST_MACRO_ITEM_RT: &str = "cfg_rt! {\n    pub fn spawn() {}\n}\n\npub fn block_on() {}\n";
const RUST_MACRO_ITEM_RT_UNCLOSED: &str =
    "cfg_rt! {\n    pub fn spawn() {}\n}\n\npub fn block_on() {}\n\nfn broken() {\n";

fn rust_untold_macro_item_use(rt_module: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod rt;\nmod other;\nmod run;\n")
        .file("src/rt.rs", rt_module)
        .file("src/other.rs", "pub fn spawn() {}\n")
        .file(
            "src/run.rs",
            "use crate::rt::spawn;\n\npub fn go() {\n    spawn();\n}\n",
        )
}

/// The module stops closing its braces: the call still links nothing.
pub fn rust_use_of_a_macro_item_through_a_module_that_stops_closing_its_braces_takes_no_namesake()
-> Case {
    rust_untold_macro_item_use(RUST_MACRO_ITEM_RT)
        .write("src/rt.rs", RUST_MACRO_ITEM_RT_UNCLOSED)
        .no_edge_before("function go", "calls", "function spawn @src/other.rs")
}

/// And its braces close again.
pub fn rust_use_of_a_macro_item_through_a_module_that_closes_its_braces_again_takes_no_namesake()
-> Case {
    rust_untold_macro_item_use(RUST_MACRO_ITEM_RT_UNCLOSED)
        .write("src/rt.rs", RUST_MACRO_ITEM_RT)
        .no_edge_after("function go", "calls", "function spawn @src/other.rs")
}

/// A walked module whose `use` loses its `;` (`pub use inner::y`) can't be
/// told either.
const RUST_USE_READ_SYNC: &str = "mod inner;\npub use inner::y;\n";
const RUST_USE_CUT_SYNC: &str = "mod inner;\npub use inner::y\n";

/// The walked module's `use` stops reading: the name the `use` binds
/// through it links nothing.
pub fn rust_use_through_a_module_whose_use_stops_reading_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_USE_READ_SYNC, RUST_UNTOLD_USE_RUN)
        .write("src/a/sync.rs", RUST_USE_CUT_SYNC)
        .no_edge_before("function go", "calls", "function x @src/sync.rs")
}

/// And the `use` reads again.
pub fn rust_use_through_a_module_whose_use_reads_again_takes_no_namesake() -> Case {
    rust_untold_use_binding(RUST_USE_CUT_SYNC, RUST_UNTOLD_USE_RUN)
        .write("src/a/sync.rs", RUST_USE_READ_SYNC)
        .no_edge_after("function go", "calls", "function x @src/sync.rs")
}

/// A module that passes on an item under another name (`pub(crate) use
/// crate::blocking::spawn_blocking as run;` in `src/io/mod.rs`), which a
/// path through it calls (`crate::io::run()`); some other `run` is
/// declared too (`src/task.rs`).
const RUST_RENAMED_REEXPORT_IO: &str =
    "mod file;\npub(crate) use crate::blocking::spawn_blocking as run;\n";
const RUST_RENAMED_REEXPORT_IO_UNCLOSED: &str =
    "mod file;\npub(crate) use crate::blocking::spawn_blocking as run;\n\nfn broken() {\n";

/// Upstream #3014: the module stops closing its braces, so what it holds
/// can't be told, and the path through its rename links nothing, as on a
/// fresh index: the edge to the renamed item goes.
pub fn rust_module_path_through_a_rename_leaves_its_item_as_the_braces_stop_closing() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod io;\nmod blocking;\nmod task;\n")
        .file("src/blocking.rs", "pub fn spawn_blocking() {}\n")
        .file("src/task.rs", "pub fn run() {}\n")
        .file(
            "src/io/file.rs",
            "pub fn go() {\n    crate::io::run();\n}\n",
        )
        .file("src/io/mod.rs", RUST_RENAMED_REEXPORT_IO)
        .write("src/io/mod.rs", RUST_RENAMED_REEXPORT_IO_UNCLOSED)
        .edge_before(
            "function go",
            "calls",
            "function spawn_blocking @src/blocking.rs",
        )
        .no_edge_after("function go", "calls", "function spawn_blocking")
}

/// Tokio's shape: the rename sits in an inline module inside a macro's
/// braces (`cfg_io_blocking! { mod sys { pub(crate) use
/// crate::blocking::spawn_blocking as run; } }`), its item is re-exported
/// along a chain (`crate::blocking` → `crate::runtime` →
/// `runtime/blocking/pool.rs`), and a method calls it through a `use` of
/// the inline module (`use crate::io::sys; sys::run()`).
const RUST_RENAMED_REEXPORT_SYS_IO: &str = "pub(crate) mod blocking;\n\ncfg_io_blocking! {\n    mod sys {\n        pub(crate) use crate::blocking::spawn_blocking as run;\n    }\n}\n";
const RUST_RENAMED_REEXPORT_SYS_IO_UNCLOSED: &str = "pub(crate) mod blocking;\n\ncfg_io_blocking! {\n    mod sys {\n        pub(crate) use crate::blocking::spawn_blocking as run;\n    }\n}\n\nfn broken() {\n";

/// The module holding the inline module stops closing its braces: the
/// method's call through the rename links nothing, as on a fresh index.
pub fn rust_inline_module_rename_leaves_its_item_as_the_braces_stop_closing() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "mod io;\nmod blocking;\nmod runtime;\nmod scheduler;\n",
        )
        .file(
            "src/blocking.rs",
            "cfg_rt! {\n    pub(crate) use crate::runtime::spawn_blocking;\n}\n",
        )
        .file(
            "src/runtime/mod.rs",
            "cfg_rt! {\n    mod blocking;\n    pub(crate) use blocking::spawn_blocking;\n}\n",
        )
        .file(
            "src/runtime/blocking/mod.rs",
            "mod pool;\npub(crate) use pool::{spawn_blocking, BlockingPool};\n",
        )
        .file(
            "src/runtime/blocking/pool.rs",
            "pub(crate) struct BlockingPool;\n\npub(crate) fn spawn_blocking() {}\n",
        )
        .file("src/scheduler.rs", "pub(crate) fn run() {}\n")
        .file(
            "src/io/blocking.rs",
            "use crate::io::sys;\n\npub(crate) struct Blocking;\n\nimpl Blocking {\n    \
             fn poll_read(&mut self) {\n        sys::run();\n    }\n}\n",
        )
        .file("src/io/mod.rs", RUST_RENAMED_REEXPORT_SYS_IO)
        .write("src/io/mod.rs", RUST_RENAMED_REEXPORT_SYS_IO_UNCLOSED)
        .edge_before(
            "method Blocking::poll_read",
            "calls",
            "function spawn_blocking @src/runtime/blocking/pool.rs",
        )
        .no_edge_after(
            "method Blocking::poll_read",
            "calls",
            "function spawn_blocking",
        )
}

/// Two modules that each declare an inline module `inner` holding a
/// `take` (`src/a.rs`, `src/b.rs`), one of which `src/prelude.rs`
/// re-exports by name; `src/run.rs` calls `crate::prelude::inner::take()`.
fn rust_reexported_inline_module(prelude: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod b;\nmod prelude;\nmod run;\n")
        .file("src/a.rs", "pub mod inner {\n    pub fn take() {}\n}\n")
        .file("src/b.rs", "pub mod inner {\n    pub fn take() {}\n}\n")
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::prelude::inner::take();\n}\n",
        )
        .file("src/prelude.rs", prelude)
}

/// Upstream #3014: the re-export moves from `a`'s inline module to `b`'s;
/// the path through it follows, as on a fresh index, though no file is
/// named like the module.
pub fn rust_module_path_follows_a_reexported_inline_module_to_its_new_module() -> Case {
    rust_reexported_inline_module("pub use crate::a::inner;\n")
        .write("src/prelude.rs", "pub use crate::b::inner;\n")
        .edge_before("function go", "calls", "function take @src/a.rs")
        .edge_after("function go", "calls", "function take @src/b.rs")
}

/// A module (`src/prelude.rs`) that starts or stops globbing another
/// file's inline module (`pub use crate::a::inner::*;`, `inner` declared in
/// `src/a.rs`), which a file that globs the first in turn reads: its bare
/// `take()` is what the chain brings in.
const RUST_INLINE_GLOB_PRELUDE: &str = "pub fn other() {}\n";
const RUST_INLINE_GLOB_PRELUDE_GLOBBING: &str = "pub fn other() {}\npub use crate::a::inner::*;\n";

fn rust_glob_over_an_inline_module(a: &'static str, prelude: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod z;\nmod prelude;\nmod run;\n")
        .file("src/a.rs", a)
        .file("src/z.rs", "pub fn take() {}\n")
        .file(
            "src/run.rs",
            "use crate::prelude::*;\n\npub fn go() {\n    take();\n}\n",
        )
        .file("src/prelude.rs", prelude)
}

const RUST_INLINE_MODULE_ITEM: &str = "pub mod inner {\n    pub fn take() {}\n}\n";
const RUST_INLINE_MODULE_USE: &str = "pub mod inner {\n    pub use crate::z::take;\n}\n";

/// Upstream #2714: the glob over the inline module appears; the bare name
/// reaches the inline module's item, as on a fresh index.
pub fn rust_glob_reaches_an_inline_module_of_another_file_that_it_starts_globbing() -> Case {
    rust_glob_over_an_inline_module(RUST_INLINE_MODULE_ITEM, RUST_INLINE_GLOB_PRELUDE)
        .write("src/prelude.rs", RUST_INLINE_GLOB_PRELUDE_GLOBBING)
        .no_edge_before("function go", "calls", "function take @src/a.rs")
        .edge_after("function go", "calls", "function take @src/a.rs")
}

/// The glob goes: the bare name links nothing.
pub fn rust_glob_leaves_an_inline_module_of_another_file_that_it_stops_globbing() -> Case {
    rust_glob_over_an_inline_module(RUST_INLINE_MODULE_ITEM, RUST_INLINE_GLOB_PRELUDE_GLOBBING)
        .write("src/prelude.rs", RUST_INLINE_GLOB_PRELUDE)
        .edge_before("function go", "calls", "function take @src/a.rs")
        .no_edge_after("function go", "calls", "function take @src/a.rs")
}

/// The inline module passes `take` on by a `use` of its own (`pub use
/// crate::z::take;` inside `mod inner`): what the glob brings in is read at
/// the inline module's level, not the file's.
pub fn rust_glob_reaches_a_use_of_an_inline_module_of_another_file_that_it_starts_globbing() -> Case
{
    rust_glob_over_an_inline_module(RUST_INLINE_MODULE_USE, RUST_INLINE_GLOB_PRELUDE)
        .write("src/prelude.rs", RUST_INLINE_GLOB_PRELUDE_GLOBBING)
        .no_edge_before("function go", "calls", "function take @src/z.rs")
        .edge_after("function go", "calls", "function take @src/z.rs")
}

/// A module (`src/m.rs`) that passes `x` on by two `use`s under `cfg`s,
/// one from a module that holds it (`src/p.rs`) and one from a module that
/// holds none (`src/q.rs`); `src/run.rs` reaches it through a `use` or a
/// path.
const RUST_CFG_REEXPORTS_M: &str =
    "#[cfg(unix)]\npub use crate::p::x;\n#[cfg(windows)]\npub use crate::q::x;\n";
const RUST_CFG_REEXPORTS_Q: &str = "pub fn y() {}\n";
const RUST_CFG_REEXPORTS_Q_UNCLOSED: &str = "pub fn y() {}\n\nfn broken() {\n";
const RUST_CFG_REEXPORTS_USE_RUN: &str = "use crate::m::x;\n\npub fn go() {\n    x();\n}\n";
const RUST_CFG_REEXPORTS_PATH_RUN: &str = "pub fn go() {\n    crate::m::x();\n}\n";

fn rust_cfg_reexports(q: &'static str, run: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod m;\nmod p;\nmod q;\nmod run;\n")
        .file("src/m.rs", RUST_CFG_REEXPORTS_M)
        .file("src/p.rs", "pub fn x() {}\n")
        .file("src/q.rs", q)
        .file("src/run.rs", run)
}

/// Upstream #3014: the module one of the `use`s reaches stops closing its
/// braces, so it gives no item; the other `use` still passes `p`'s `x`
/// on, and the name a `use` binds through `m` links it, as on a fresh
/// index.
pub fn rust_use_through_a_module_whose_other_use_stops_being_told_keeps_its_item() -> Case {
    rust_cfg_reexports(RUST_CFG_REEXPORTS_Q, RUST_CFG_REEXPORTS_USE_RUN)
        .write("src/q.rs", RUST_CFG_REEXPORTS_Q_UNCLOSED)
        .edge_before("function go", "calls", "function x @src/p.rs")
}

/// And its braces close again.
pub fn rust_use_through_a_module_whose_other_use_is_told_again_keeps_its_item() -> Case {
    rust_cfg_reexports(RUST_CFG_REEXPORTS_Q_UNCLOSED, RUST_CFG_REEXPORTS_USE_RUN)
        .write("src/q.rs", RUST_CFG_REEXPORTS_Q)
        .edge_after("function go", "calls", "function x @src/p.rs")
}

/// The same through a path (`crate::m::x()`).
pub fn rust_module_path_through_a_module_whose_other_use_stops_being_told_keeps_its_item() -> Case {
    rust_cfg_reexports(RUST_CFG_REEXPORTS_Q, RUST_CFG_REEXPORTS_PATH_RUN)
        .write("src/q.rs", RUST_CFG_REEXPORTS_Q_UNCLOSED)
        .edge_before("function go", "calls", "function x @src/p.rs")
}

/// And its braces close again.
pub fn rust_module_path_through_a_module_whose_other_use_is_told_again_keeps_its_item() -> Case {
    rust_cfg_reexports(RUST_CFG_REEXPORTS_Q_UNCLOSED, RUST_CFG_REEXPORTS_PATH_RUN)
        .write("src/q.rs", RUST_CFG_REEXPORTS_Q)
        .edge_after("function go", "calls", "function x @src/p.rs")
}

/// `src/task.rs` holds `helper` and reaches it through the crate root
/// (`crate::helper()`): what the root brings in decides the edge, which
/// stays inside the one file no edit touches.
const RUST_SAME_FILE_TASK: &str = "pub fn helper() {}\n\npub fn go() {\n    crate::helper();\n}\n";

fn rust_path_back_into_its_own_file(root: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", root)
        .file("src/task.rs", RUST_SAME_FILE_TASK)
}

/// Upstream #3014: the root's glob over `task` goes, so `crate::helper()`
/// in `task` itself names nothing, as on a fresh index.
pub fn rust_module_path_back_into_its_own_file_leaves_its_item_as_the_roots_glob_goes() -> Case {
    rust_path_back_into_its_own_file("mod task;\nuse crate::task::*;\n")
        .write("src/lib.rs", "mod task;\n")
        .edge_before("function go", "calls", "function helper @src/task.rs")
        .no_edge_after("function go", "calls", "function helper")
}

/// The same through the root's `use crate::task::helper;`.
pub fn rust_module_path_back_into_its_own_file_leaves_its_item_as_the_roots_use_goes() -> Case {
    rust_path_back_into_its_own_file("mod task;\nuse crate::task::helper;\n")
        .write("src/lib.rs", "mod task;\n")
        .edge_before("function go", "calls", "function helper @src/task.rs")
        .no_edge_after("function go", "calls", "function helper")
}

/// A `use` back into its own file (`use crate::x;` in `src/b.rs`, which
/// holds `x`) through the root's `use b::x;`, which goes.
pub fn rust_use_back_into_its_own_file_leaves_its_item_as_the_roots_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod b;\nuse b::x;\n")
        .file("src/b.rs", "use crate::x;\n\npub(crate) fn x() {}\n")
        .write("src/lib.rs", "mod b;\n")
        .edge_before("file:src/b.rs", "imports", "function x @src/b.rs")
        .no_edge_after("file:src/b.rs", "imports", "function x")
}

/// The root stops closing its braces, so its glob over another file's
/// inline module (`inner::prelude`) is no longer followed: `crate::x()`
/// in that module links nothing, as on a fresh index.
pub fn rust_module_path_back_into_its_own_file_leaves_its_item_as_the_root_stops_closing() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod inner;\npub use crate::inner::prelude::*;\n",
        )
        .file(
            "src/inner.rs",
            "pub mod prelude {\n    pub fn x() {}\n\n    pub fn go() {\n        crate::x();\n    }\n}\n",
        )
        .write(
            "src/lib.rs",
            "mod inner;\npub use crate::inner::prelude::*;\n\nfn broken() {\n",
        )
        .edge_before("function go", "calls", "function x @src/inner.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/run.rs` calls `take` through a `let` that holds its path
/// (`let f = crate::a::take; f();`): the reference is named `f`, and the
/// item it reaches is `src/a.rs`'s `take`.
const RUST_LET_HELD_RUN: &str = "pub fn go() {\n    let f = crate::a::take;\n    f();\n}\n";

fn rust_let_held_path(change: Change, a: &'static str) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod run;\n")
        .file("src/run.rs", RUST_LET_HELD_RUN);
    if a.is_empty() {
        case
    } else {
        case.file("src/a.rs", a)
    }
}

/// Upstream #3014: `src/a.rs` gains `take`, and the call through the
/// `let` links it, as on a fresh index.
pub fn rust_let_held_path_links_an_item_that_appears() -> Case {
    rust_let_held_path(Change::AddImportTarget, "pub fn other() {}\n")
        .write("src/a.rs", "pub fn other() {}\n\npub fn take() {}\n")
        .edge_after("function go", "calls", "function take @src/a.rs")
}

/// `src/a.rs` closes its braces again.
pub fn rust_let_held_path_links_an_item_whose_module_closes_its_braces_again() -> Case {
    rust_let_held_path(Change::ReexportEdit, "pub fn take() {}\n\nfn broken() {\n")
        .write("src/a.rs", "pub fn take() {}\n")
        .no_edge_before("function go", "calls", "function take")
        .edge_after("function go", "calls", "function take @src/a.rs")
}

/// `take` leaves the macro that wrapped it (`cfg_rt! { … }`), which gave it
/// no node.
pub fn rust_let_held_path_links_an_item_that_leaves_a_macro() -> Case {
    rust_let_held_path(Change::AddImportTarget, "cfg_rt! { pub fn take() {} }\n")
        .write("src/a.rs", "pub fn take() {}\n")
        .edge_after("function go", "calls", "function take @src/a.rs")
}

/// The module's file appears.
pub fn rust_let_held_path_links_an_item_whose_file_appears() -> Case {
    rust_let_held_path(Change::AddImportTarget, "")
        .write("src/a.rs", "pub fn take() {}\n")
        .edge_after("function go", "calls", "function take @src/a.rs")
}

/// Upstream #3014: an inline module of the root gains `pub use super::*;`,
/// which is the root's own module, so `use crate::prelude::x;` in
/// `src/run.rs` links the root's `x`, as on a fresh index.
pub fn rust_use_through_a_glob_of_super_in_an_inline_module_links_its_item_as_the_glob_appears()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod run;\n\npub fn x() {}\n\npub mod prelude {\n}\n",
        )
        .file(
            "src/run.rs",
            "use crate::prelude::x;\n\npub fn go() {\n    x();\n}\n",
        )
        .write(
            "src/lib.rs",
            "mod run;\n\npub fn x() {}\n\npub mod prelude {\n    pub use super::*;\n}\n",
        )
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/lib.rs")
}

/// `src/sys/prelude.rs` globs `super::super`, the crate root two levels
/// up; `crate::sys::prelude::spawn()` in `src/run.rs` reaches the root's
/// `spawn` through it.
fn rust_glob_of_super_super(prelude: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod run;\nmod sys;\n\npub(crate) fn spawn() {}\n",
        )
        .file("src/sys.rs", "pub mod prelude;\n")
        .file("src/sys/prelude.rs", prelude)
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::sys::prelude::spawn();\n}\n",
        )
}

/// The glob goes: the path links nothing, as on a fresh index.
pub fn rust_module_path_through_a_glob_of_super_super_leaves_its_item_as_the_glob_goes() -> Case {
    rust_glob_of_super_super("pub use super::super::*;\n")
        .write("src/sys/prelude.rs", "pub fn other() {}\n")
        .edge_before("function go", "calls", "function spawn @src/lib.rs")
        .no_edge_after("function go", "calls", "function spawn")
}

/// The glob comes: the path links the root's `spawn`.
pub fn rust_module_path_through_a_glob_of_super_super_links_its_item_as_the_glob_appears() -> Case {
    rust_glob_of_super_super("pub fn other() {}\n")
        .write("src/sys/prelude.rs", "pub use super::super::*;\n")
        .no_edge_before("function go", "calls", "function spawn")
        .edge_after("function go", "calls", "function spawn @src/lib.rs")
}

/// `crate::prelude::sync::x()` in `src/run.rs`, which holds an `x` of its
/// own: `prelude`'s inline `sync` globs `crate::run`, so the path links
/// `run`'s `x` while `sync` declares none.
const RUST_ITEM_INTO_AN_INLINE_MODULE_RUN: &str =
    "pub fn x() {}\n\npub fn go() {\n    crate::prelude::sync::x();\n}\n";

/// Upstream #3014: `prelude`'s `x` moves into its inline `sync`, whose own
/// item comes ahead of what its glob brings in, so the path moves to it,
/// as on a fresh index; the file's row of items and modules is the same
/// before and after.
pub fn rust_module_path_follows_an_item_into_an_inline_module_ahead_of_its_glob() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod prelude;\nmod run;\n")
        .file("src/run.rs", RUST_ITEM_INTO_AN_INLINE_MODULE_RUN)
        .file(
            "src/prelude.rs",
            "pub fn x() {}\n\npub mod sync {\n    pub use crate::run::*;\n}\n",
        )
        .write(
            "src/prelude.rs",
            "pub mod sync {\n    pub use crate::run::*;\n\n    pub fn x() {}\n}\n",
        )
        .edge_before("function go", "calls", "function x @src/run.rs")
        .edge_after("function go", "calls", "function x @src/prelude.rs")
}

/// `src/sync/prelude.rs` reaches the root's `helper` through `super::super`,
/// a walk up through `sync`'s module, which `src/sync/mod.rs` gives.
fn rust_walk_up_through_a_module_file(prelude: &'static str, sync: bool) -> Case {
    let case = Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod sync;\n\npub fn helper() {}\n")
        .file("src/sync/prelude.rs", prelude);
    if sync {
        case.file("src/sync/mod.rs", "mod prelude;\n")
    } else {
        case
    }
}

const RUST_WALK_UP_USE: &str = "use super::super::helper;\n";
const RUST_WALK_UP_PATH: &str = "pub fn go() {\n    super::super::helper();\n}\n";

/// Upstream #3014: `src/sync/mod.rs` goes, so the walk can't climb out of
/// `sync`, and `use super::super::helper;` in `src/sync/prelude.rs` links
/// nothing, as on a fresh index.
pub fn rust_use_up_through_a_module_leaves_its_item_as_the_modules_file_goes() -> Case {
    rust_walk_up_through_a_module_file(RUST_WALK_UP_USE, true)
        .remove("src/sync/mod.rs")
        .edge_before(
            "file:src/sync/prelude.rs",
            "imports",
            "function helper @src/lib.rs",
        )
        .no_edge_after("file:src/sync/prelude.rs", "imports", "function helper")
}

/// And the file comes: the `use` links the root's `helper`.
pub fn rust_use_up_through_a_module_links_its_item_as_the_modules_file_comes() -> Case {
    rust_walk_up_through_a_module_file(RUST_WALK_UP_USE, false)
        .write("src/sync/mod.rs", "mod prelude;\n")
        .no_edge_before("file:src/sync/prelude.rs", "imports", "function helper")
        .edge_after(
            "file:src/sync/prelude.rs",
            "imports",
            "function helper @src/lib.rs",
        )
}

/// The same through a path (`super::super::helper()`).
pub fn rust_module_path_up_through_a_module_leaves_its_item_as_the_modules_file_goes() -> Case {
    rust_walk_up_through_a_module_file(RUST_WALK_UP_PATH, true)
        .remove("src/sync/mod.rs")
        .edge_before("function go", "calls", "function helper @src/lib.rs")
        .no_edge_after("function go", "calls", "function helper")
}

/// And the file comes.
pub fn rust_module_path_up_through_a_module_links_its_item_as_the_modules_file_comes() -> Case {
    rust_walk_up_through_a_module_file(RUST_WALK_UP_PATH, false)
        .write("src/sync/mod.rs", "mod prelude;\n")
        .no_edge_before("function go", "calls", "function helper")
        .edge_after("function go", "calls", "function helper @src/lib.rs")
}

// A lookup of a name that a changed module does not hold: in one state the
// walk reaches that module (empty, or one that can't be told), in the other
// it can't follow a step into the project's modules. Each pair is a break and
// its cold restore; the assertions pin only the state the walk can follow or
// tell.

/// `use crate::sync::LIMIT;` in `go`'s block, where `src/sync.rs` is empty
/// or gone; the file's own `LIMIT` is what the `use` would shadow.
fn rust_block_use_from_an_empty_module(change: Change, sync: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file(
            "src/prelude/mod.rs",
            "const LIMIT: u8 = 1;\nfn go() {\n    use crate::sync::LIMIT;\n    LIMIT();\n}",
        );
    if sync {
        case.file("src/sync.rs", "")
    } else {
        case
    }
}

/// `src/sync.rs` goes: a sync gives what a fresh index gives.
pub fn rust_block_use_from_an_empty_module_converges_as_its_file_goes() -> Case {
    rust_block_use_from_an_empty_module(Change::DeleteImportedModule, true)
        .remove("src/sync.rs")
        .no_edge_before("function go", "calls", "variable LIMIT")
}

/// And comes back.
pub fn rust_block_use_from_an_empty_module_converges_as_its_file_comes() -> Case {
    rust_block_use_from_an_empty_module(Change::AddImportTarget, false)
        .write("src/sync.rs", "")
        .no_edge_after("function go", "calls", "variable LIMIT")
}

/// `use super::Widget;` in a block of `prelude`'s inline `util`, whose
/// `Widget` `prelude` does not hold; `prelude` globs `crate::sys`, which is
/// empty or gone.
fn rust_use_of_super_through_a_glob_of_an_empty_module(change: Change, sys: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file(
            "src/prelude/mod.rs",
            "pub use crate::sys::*;\npub mod util {\n    pub(crate) struct Widget;\n    \
             fn go() {\n        use super::Widget;\n        Widget();\n    }\n}",
        );
    if sys {
        case.file("src/sys.rs", "")
    } else {
        case
    }
}

/// `src/sys.rs` goes.
pub fn rust_use_of_super_through_a_glob_of_an_empty_module_converges_as_its_file_goes() -> Case {
    rust_use_of_super_through_a_glob_of_an_empty_module(Change::DeleteImportedModule, true)
        .remove("src/sys.rs")
        .no_edge_before("function go", "instantiates", "struct Widget")
}

/// And comes back.
pub fn rust_use_of_super_through_a_glob_of_an_empty_module_converges_as_its_file_comes() -> Case {
    rust_use_of_super_through_a_glob_of_an_empty_module(Change::AddImportTarget, false)
        .write("src/sys.rs", "")
        .no_edge_after("function go", "instantiates", "struct Widget")
}

/// `use crate::{helper, Guard};` in an inline module of `src/b/task/mod.rs`,
/// where the root holds no `Guard` and globs `sync`, which is empty or gone;
/// `src/b/mod.rs` holds a private `Guard`.
fn rust_use_of_the_root_through_its_glob_of_an_empty_module(change: Change, sync: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "pub use sync::*;")
        .file("src/b/mod.rs", "struct Guard;")
        .file(
            "src/b/task/mod.rs",
            "mod inner {\n    pub(crate) use crate::{helper, Guard};\n    \
             pub(crate) fn go() {\n        Guard();\n    }\n}",
        );
    if sync {
        case.file("src/sync.rs", "")
    } else {
        case
    }
}

/// `src/sync.rs` goes.
pub fn rust_use_of_the_root_through_its_glob_of_an_empty_module_converges_as_its_file_goes() -> Case
{
    rust_use_of_the_root_through_its_glob_of_an_empty_module(Change::DeleteImportedModule, true)
        .remove("src/sync.rs")
        .no_edge_before("function go", "instantiates", "struct Guard")
}

/// And comes back.
pub fn rust_use_of_the_root_through_its_glob_of_an_empty_module_converges_as_its_file_comes() -> Case
{
    rust_use_of_the_root_through_its_glob_of_an_empty_module(Change::AddImportTarget, false)
        .write("src/sync.rs", "")
        .no_edge_after("function go", "instantiates", "struct Guard")
}

/// The root renames `task::helper` and `prelude::take` to `consume`;
/// `src/prelude.rs` holds no `take`, and gains or loses `use sync::*;`, a
/// glob of a module the project does not hold.
const RUST_TWO_RENAMES_ROOT: &str = "use self::task::{helper as consume, Guard};\n\
     use prelude::{take as consume, Guard};\npub fn work() {\n    consume();\n}\n\
     mod task {\n    pub fn helper() {}\n}";

fn rust_renamed_use_beside_a_glob_that_cant_be_followed(
    change: Change,
    prelude: &'static str,
) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", RUST_TWO_RENAMES_ROOT)
        .file("src/prelude.rs", prelude)
}

/// The glob appears.
pub fn rust_renamed_use_converges_as_a_glob_that_cant_be_followed_appears() -> Case {
    rust_renamed_use_beside_a_glob_that_cant_be_followed(Change::ReexportEdit, "")
        .write("src/prelude.rs", "use sync::*;")
        .edge_before("function work", "calls", "function helper @src/lib.rs")
}

/// And goes.
pub fn rust_renamed_use_converges_as_a_glob_that_cant_be_followed_goes() -> Case {
    rust_renamed_use_beside_a_glob_that_cant_be_followed(Change::ReexportEdit, "use sync::*;")
        .write("src/prelude.rs", "")
        .edge_after("function work", "calls", "function helper @src/lib.rs")
}

/// `use super::sync::util::take;` in `src/b/mod.rs`; `sync::util` globs
/// `super::super::sync::io`, whose file is empty or gone; `src/prelude/`
/// holds a `take`.
fn rust_use_through_a_glob_of_super_super(change: Change, io: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file(
            "src/b/mod.rs",
            "pub fn go() {\n    use super::sync::util::take;\n    take();\n}",
        )
        .file("src/prelude/mod.rs", "pub(crate) fn take() {}")
        .file("src/sync/mod.rs", "")
        .file("src/sync/util/mod.rs", "use super::super::sync::io::*;");
    if io {
        case.file("src/sync/io.rs", "")
    } else {
        case
    }
}

/// `src/sync/io.rs` goes.
pub fn rust_use_through_a_glob_of_super_super_converges_as_the_globbed_modules_file_goes() -> Case {
    rust_use_through_a_glob_of_super_super(Change::DeleteImportedModule, true)
        .remove("src/sync/io.rs")
        .no_edge_before("function go", "calls", "function take")
}

/// And comes back.
pub fn rust_use_through_a_glob_of_super_super_converges_as_the_globbed_modules_file_comes() -> Case
{
    rust_use_through_a_glob_of_super_super(Change::AddImportTarget, false)
        .write("src/sync/io.rs", "")
        .no_edge_after("function go", "calls", "function take")
}

/// `pub use super::helper;` in the root's inline `util`, where the root
/// holds no `helper` and globs `io`, whose file is empty or gone;
/// `src/prelude.rs` holds a `helper`.
fn rust_use_of_super_beside_the_roots_glob(change: Change, io: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "use io::*;\nmod util {\n    pub use super::helper;\n    pub fn work() {\n        \
             helper();\n    }\n}",
        )
        .file("src/prelude.rs", "pub(crate) fn helper() {}");
    if io { case.file("src/io.rs", "") } else { case }
}

/// `src/io.rs` goes.
pub fn rust_use_of_super_in_an_inline_module_converges_as_the_roots_globbed_file_goes() -> Case {
    rust_use_of_super_beside_the_roots_glob(Change::DeleteImportedModule, true)
        .remove("src/io.rs")
        .no_edge_before("function work", "calls", "function helper")
}

/// And comes back.
pub fn rust_use_of_super_in_an_inline_module_converges_as_the_roots_globbed_file_comes() -> Case {
    rust_use_of_super_beside_the_roots_glob(Change::AddImportTarget, false)
        .write("src/io.rs", "")
        .no_edge_after("function work", "calls", "function helper")
}

/// The root binds `Widget` by two `use`s, `self::io::prelude`'s, which holds
/// it, and `self::sys`'s, whose file is empty or gone; `src/b.rs` passes the
/// root's `Widget` on.
fn rust_use_of_a_name_two_uses_bind(change: Change, sys: bool) -> Case {
    let case = Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "pub(crate) use self::io::prelude::{take, Widget};\nuse self::sys::{x, Widget};",
        )
        .file("src/b.rs", "pub use super::{spawn, Widget};")
        .file("src/io.rs", "")
        .file("src/io/prelude.rs", "pub struct Widget;");
    if sys {
        case.file("src/sys.rs", "")
    } else {
        case
    }
}

/// `src/sys.rs` goes.
pub fn rust_use_of_a_name_two_uses_bind_converges_as_one_modules_file_goes() -> Case {
    rust_use_of_a_name_two_uses_bind(Change::DeleteImportedModule, true)
        .remove("src/sys.rs")
        .edge_before(
            "file:src/b.rs",
            "imports",
            "struct Widget @src/io/prelude.rs",
        )
}

/// And comes back.
pub fn rust_use_of_a_name_two_uses_bind_converges_as_one_modules_file_comes() -> Case {
    rust_use_of_a_name_two_uses_bind(Change::AddImportTarget, false)
        .write("src/sys.rs", "")
        .edge_after(
            "file:src/b.rs",
            "imports",
            "struct Widget @src/io/prelude.rs",
        )
}

/// `use super::spawn;` in a block of `src/sys/sync/mod.rs`, where `sys`
/// holds no `spawn` and globs `sys::io`, a module the project does not hold;
/// `src/sys.rs` stops or starts closing its braces.
const RUST_SYS_GLOB: &str = "pub(crate) use sys::io::*;";
const RUST_SYS_GLOB_OPEN: &str = "pub(crate) use sys::io::*;\nfn broken() {";

fn rust_block_use_of_super_beside_a_glob_that_cant_be_followed(sys: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/sys.rs", sys)
        .file(
            "src/sys/sync/mod.rs",
            "fn spawn() {}\npub fn work() {\n    use super::spawn;\n    spawn();\n}",
        )
}

/// `src/sys.rs` stops closing its braces.
pub fn rust_block_use_of_super_converges_as_its_module_stops_closing_its_braces() -> Case {
    rust_block_use_of_super_beside_a_glob_that_cant_be_followed(RUST_SYS_GLOB)
        .write("src/sys.rs", RUST_SYS_GLOB_OPEN)
        .no_edge_after("function work", "calls", "function spawn")
}

/// And closes them again.
pub fn rust_block_use_of_super_converges_as_its_module_closes_its_braces_again() -> Case {
    rust_block_use_of_super_beside_a_glob_that_cant_be_followed(RUST_SYS_GLOB_OPEN)
        .write("src/sys.rs", RUST_SYS_GLOB)
        .no_edge_before("function work", "calls", "function spawn")
}

/// `use self::sync::io::x;` in the root, where `src/sync/mod.rs` declares an
/// inline `io` whose braces don't close, or nothing; `src/inner/` holds an
/// `x`.
fn rust_use_through_an_inline_module_that_cant_be_told(sync: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/inner/mod.rs", "pub fn x() {}")
        .file(
            "src/lib.rs",
            "use self::sync::io::x;\nfn work() {\n    x();\n}",
        )
        .file("src/sync/mod.rs", sync)
}

/// The inline `io` goes, and with it the open brace.
pub fn rust_use_through_an_inline_module_converges_as_the_module_goes_with_its_open_brace() -> Case
{
    rust_use_through_an_inline_module_that_cant_be_told("pub mod io {")
        .write("src/sync/mod.rs", "")
        .no_edge_before("function work", "calls", "function x")
}

/// And comes back.
pub fn rust_use_through_an_inline_module_converges_as_the_module_comes_with_its_open_brace() -> Case
{
    rust_use_through_an_inline_module_that_cant_be_told("")
        .write("src/sync/mod.rs", "pub mod io {")
        .no_edge_after("function work", "calls", "function x")
}

/// `use super::b::x;` in `src/inner/mod.rs`, where `b` holds no `x` and
/// globs `inner` from itself, a module the project does not hold; `src/b.rs`
/// stops or starts closing its braces; the root holds an `x`.
const RUST_B_GLOB: &str = "use inner::*;";
const RUST_B_GLOB_OPEN: &str = "use inner::*;\nfn broken() {";

fn rust_use_into_a_module_beside_a_glob_that_cant_be_followed(b: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/b.rs", b)
        .file(
            "src/inner/mod.rs",
            "use super::b::x;\npub fn go() {\n    x();\n}",
        )
        .file("src/lib.rs", "pub(crate) fn x() {}")
}

/// `src/b.rs` stops closing its braces.
pub fn rust_use_into_a_module_with_a_glob_that_cant_be_followed_converges_as_it_stops_closing()
-> Case {
    rust_use_into_a_module_beside_a_glob_that_cant_be_followed(RUST_B_GLOB)
        .write("src/b.rs", RUST_B_GLOB_OPEN)
        .no_edge_after("function go", "calls", "function x")
}

/// And closes them again.
pub fn rust_use_into_a_module_with_a_glob_that_cant_be_followed_converges_as_it_closes_again()
-> Case {
    rust_use_into_a_module_beside_a_glob_that_cant_be_followed(RUST_B_GLOB_OPEN)
        .write("src/b.rs", RUST_B_GLOB)
        .no_edge_before("function go", "calls", "function x")
}

/// `sync::take()` in `src/a.rs`, whose own `sync` holds no `take` and globs
/// `nowhere`, a module the project does not hold; `src/a/sync.rs` stops or
/// starts closing its braces; the root's `sync` holds a `take`.
const RUST_A_SYNC_GLOB: &str = "pub use nowhere::*;\n";
const RUST_A_SYNC_GLOB_OPEN: &str = "pub use nowhere::*;\n\nfn broken() {\n";

fn rust_module_path_through_a_glob_that_cant_be_followed(a_sync: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "mod a;\nmod sync;\n")
        .file("src/sync.rs", "pub fn take() {}\n")
        .file(
            "src/a.rs",
            "mod sync;\n\npub fn go() {\n    sync::take();\n}\n",
        )
        .file("src/a/sync.rs", a_sync)
}

/// `src/a/sync.rs` stops closing its braces.
pub fn rust_module_path_through_a_glob_that_cant_be_followed_converges_as_it_stops_closing() -> Case
{
    rust_module_path_through_a_glob_that_cant_be_followed(RUST_A_SYNC_GLOB)
        .write("src/a/sync.rs", RUST_A_SYNC_GLOB_OPEN)
        .no_edge_after("function go", "calls", "function take")
}

/// And closes them again.
pub fn rust_module_path_through_a_glob_that_cant_be_followed_converges_as_it_closes_again() -> Case
{
    rust_module_path_through_a_glob_that_cant_be_followed(RUST_A_SYNC_GLOB_OPEN)
        .write("src/a/sync.rs", RUST_A_SYNC_GLOB)
        .no_edge_before("function go", "calls", "function take")
}

// The edition a manifest gives its crate decides where a bare `use` path
// starts: a 2015 crate's (no `edition`, or `"2015"`) from its root, a later
// one's from the module it is written in. `src/other.rs` declares a `util`
// of its own beside the root's, and `use util::helper;` there names the
// root's `helper` in the first and `other`'s in the second. A manifest's
// change re-resolves the project's Rust files (W5-06). Each pair is a change
// and its cold restore.

/// The crate's files, at the project's root or in `app/`.
const RUST_EDITION_FILES: [&str; 4] = [
    "src/lib.rs",
    "src/util.rs",
    "src/other.rs",
    "src/other/util.rs",
];
const RUST_EDITION_MEMBER_FILES: [&str; 4] = [
    "app/src/lib.rs",
    "app/src/util.rs",
    "app/src/other.rs",
    "app/src/other/util.rs",
];

/// The crate under `manifest`, a workspace root's `root` beside it when
/// given.
fn rust_edition_crate(manifest: &'static str, root: Option<&'static str>) -> Case {
    let case = Case::new(Change::ControlFile, &[Language::Rust]);
    let (case, [lib, util, other, own]) = match root {
        Some(root) => (
            case.file("Cargo.toml", root)
                .file("app/Cargo.toml", manifest),
            RUST_EDITION_MEMBER_FILES,
        ),
        None => (case.file("Cargo.toml", manifest), RUST_EDITION_FILES),
    };
    case.file(lib, "mod util;\nmod other;\n")
        .file(util, "pub fn helper() {}\n")
        .file(
            other,
            "pub mod util;\nuse util::helper;\n\npub fn go() {\n    helper();\n}\n",
        )
        .file(own, "pub fn helper() {}\n")
}

const RUST_EDITION_2015: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2015\"\n";
const RUST_EDITION_INHERITED: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition.workspace = true\n";
const RUST_WORKSPACE_2015: &str =
    "[workspace]\nmembers = [\"app\"]\n\n[workspace.package]\nedition = \"2015\"\n";
const RUST_WORKSPACE_2021: &str =
    "[workspace]\nmembers = [\"app\"]\n\n[workspace.package]\nedition = \"2021\"\n";

/// The manifest gains `edition = "2021"`: the `use` leaves the root's
/// `helper` for `other`'s own.
pub fn rust_use_path_starts_from_its_module_as_the_manifest_gains_an_edition() -> Case {
    rust_edition_crate(RUST_APP_MANIFEST, None)
        .write("Cargo.toml", RUST_APP_2021_MANIFEST)
        .edge_before("function go", "calls", "function helper @src/util.rs")
        .no_edge_before("function go", "calls", "function helper @src/other/util.rs")
        .edge_after("function go", "calls", "function helper @src/other/util.rs")
        .no_edge_after("function go", "calls", "function helper @src/util.rs")
}

/// It loses the `edition` again: the `use` is the root's once more.
pub fn rust_use_path_starts_from_the_root_as_the_manifest_loses_its_edition() -> Case {
    rust_edition_crate(RUST_APP_2021_MANIFEST, None)
        .write("Cargo.toml", RUST_APP_MANIFEST)
        .edge_before("function go", "calls", "function helper @src/other/util.rs")
        .no_edge_before("function go", "calls", "function helper @src/util.rs")
        .edge_after("function go", "calls", "function helper @src/util.rs")
        .no_edge_after("function go", "calls", "function helper @src/other/util.rs")
}

/// `edition = "2015"` becomes `"2021"`.
pub fn rust_use_path_starts_from_its_module_as_the_edition_moves_from_2015_to_2021() -> Case {
    rust_edition_crate(RUST_EDITION_2015, None)
        .write("Cargo.toml", RUST_APP_2021_MANIFEST)
        .edge_before("function go", "calls", "function helper @src/util.rs")
        .no_edge_before("function go", "calls", "function helper @src/other/util.rs")
        .edge_after("function go", "calls", "function helper @src/other/util.rs")
        .no_edge_after("function go", "calls", "function helper @src/util.rs")
}

/// And `"2021"` becomes `"2015"`.
pub fn rust_use_path_starts_from_the_root_as_the_edition_moves_from_2021_to_2015() -> Case {
    rust_edition_crate(RUST_APP_2021_MANIFEST, None)
        .write("Cargo.toml", RUST_EDITION_2015)
        .edge_before("function go", "calls", "function helper @src/other/util.rs")
        .no_edge_before("function go", "calls", "function helper @src/util.rs")
        .edge_after("function go", "calls", "function helper @src/util.rs")
        .no_edge_after("function go", "calls", "function helper @src/other/util.rs")
}

/// A member inheriting its edition (`edition.workspace = true`): the
/// workspace root's `[workspace.package]` moves from `"2015"` to `"2021"`,
/// and only the root's manifest changes.
pub fn rust_use_path_starts_from_its_module_as_the_inherited_edition_moves_to_2021() -> Case {
    rust_edition_crate(RUST_EDITION_INHERITED, Some(RUST_WORKSPACE_2015))
        .write("Cargo.toml", RUST_WORKSPACE_2021)
        .edge_before("function go", "calls", "function helper @app/src/util.rs")
        .no_edge_before(
            "function go",
            "calls",
            "function helper @app/src/other/util.rs",
        )
        .edge_after(
            "function go",
            "calls",
            "function helper @app/src/other/util.rs",
        )
        .no_edge_after("function go", "calls", "function helper @app/src/util.rs")
}

/// And from `"2021"` back to `"2015"`.
pub fn rust_use_path_starts_from_the_root_as_the_inherited_edition_moves_to_2015() -> Case {
    rust_edition_crate(RUST_EDITION_INHERITED, Some(RUST_WORKSPACE_2021))
        .write("Cargo.toml", RUST_WORKSPACE_2015)
        .edge_before(
            "function go",
            "calls",
            "function helper @app/src/other/util.rs",
        )
        .no_edge_before("function go", "calls", "function helper @app/src/util.rs")
        .edge_after("function go", "calls", "function helper @app/src/util.rs")
        .no_edge_after(
            "function go",
            "calls",
            "function helper @app/src/other/util.rs",
        )
}

// A path's head finds a module through a glob of a module it is inside
// (`use super::*;`), and that module's own glob of the module around it
// reaches further out: when the outer glob comes or goes, the paths written
// below it find another module at their head, though no file of theirs
// changes.

/// `sys::take()` in `src/util/task/mod.rs`, whose `use super::*;` reads
/// `util`; `util` globs the crate root, which declares `sys`, or does not.
fn rust_module_path_through_a_glob_of_super(change: Change, util: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod sys;\nmod util;\n")
        .file("src/sys/mod.rs", "pub(crate) fn take() {}\n")
        .file("src/util/mod.rs", util)
        .file(
            "src/util/task/mod.rs",
            "use super::*;\n\npub fn work() {\n    sys::take();\n}\n",
        )
}

/// `util` gains `use super::*;`: the head `sys` is the root's module.
pub fn rust_glob_of_super_links_the_roots_module_as_the_parent_globs_the_root() -> Case {
    rust_module_path_through_a_glob_of_super(Change::ReexportEdit, "mod task;\n")
        .write("src/util/mod.rs", "mod task;\n\nuse super::*;\n")
        .no_edge_before("function work", "calls", "function take")
        .edge_after("function work", "calls", "function take @src/sys/mod.rs")
}

/// And loses it.
pub fn rust_glob_of_super_leaves_the_roots_module_as_the_parent_stops_globbing_it() -> Case {
    rust_module_path_through_a_glob_of_super(Change::ReexportEdit, "mod task;\n\nuse super::*;\n")
        .write("src/util/mod.rs", "mod task;\n")
        .edge_before("function work", "calls", "function take @src/sys/mod.rs")
        .no_edge_after("function work", "calls", "function take")
}

// A lookup through a module that a `#[path]` attribute, or a `cfg_attr`
// that sets one, declares: the walk can't tell the module's file, so a
// fresh index falls back to matching the name; without the attribute the
// walk reads the file, which holds no such item, and the name links
// nothing. A sync touches the items of the files the module's name gives,
// not the names looked up through it. The assertions pin only the state the
// walk follows.

/// `use super::task::x;` in a block of `src/util.rs`, whose inline `sync`
/// holds an `x`; the root declares `task` as `lib` writes it.
fn rust_block_use_through_a_path_module(change: Change, lib: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", lib)
        .file(
            "src/util.rs",
            "pub(crate) fn go() {\n    use super::task::x;\n    x();\n}\n\n\
             pub(crate) mod sync {\n    pub fn x() {}\n}\n",
        )
}

/// The `#[path]` goes and the module's file moves to `src/task.rs`.
pub fn rust_block_use_through_a_path_module_converges_as_its_path_attribute_goes() -> Case {
    rust_block_use_through_a_path_module(
        Change::ReexportEdit,
        "mod util;\n#[path = \"task_imp.rs\"]\nmod task;\n",
    )
    .file("src/task_imp.rs", "pub fn other() {}\n")
    .write("src/lib.rs", "mod util;\nmod task;\n")
    .rename("src/task_imp.rs", "src/task.rs")
    .no_edge_after("function go", "calls", "function x")
}

/// And comes back.
pub fn rust_block_use_through_a_path_module_converges_as_its_path_attribute_comes() -> Case {
    rust_block_use_through_a_path_module(Change::ReexportEdit, "mod util;\nmod task;\n")
        .file("src/task.rs", "pub fn other() {}\n")
        .write(
            "src/lib.rs",
            "mod util;\n#[path = \"task_imp.rs\"]\nmod task;\n",
        )
        .rename("src/task.rs", "src/task_imp.rs")
        .no_edge_before("function go", "calls", "function x")
}

/// A `cfg_attr` that sets the module's path goes; `src/task.rs` stays.
pub fn rust_block_use_through_a_path_module_converges_as_a_cfg_attr_path_goes() -> Case {
    rust_block_use_through_a_path_module(
        Change::ReexportEdit,
        "mod util;\n#[cfg_attr(windows, path = \"task_win.rs\")]\nmod task;\n",
    )
    .file("src/task.rs", "pub fn other() {}\n")
    .write("src/lib.rs", "mod util;\nmod task;\n")
    .no_edge_after("function go", "calls", "function x")
}

/// And comes back.
pub fn rust_block_use_through_a_path_module_converges_as_a_cfg_attr_path_comes() -> Case {
    rust_block_use_through_a_path_module(Change::ReexportEdit, "mod util;\nmod task;\n")
        .file("src/task.rs", "pub fn other() {}\n")
        .write(
            "src/lib.rs",
            "mod util;\n#[cfg_attr(windows, path = \"task_win.rs\")]\nmod task;\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

// A step to a module its module does not declare, where that module globs
// a module it is not inside (or, past a path's head, any module): which
// modules such a glob brings in is not read, so the walk can't follow the
// step and a fresh index falls back to matching the name. Where the module
// declares one of that name that holds no such item, the name links
// nothing. A sync touches the items of the module that came or went and
// what the glob brings in, not the names looked up through the step. The
// assertions pin only the state the walk follows.

/// `use self::sync::io::x;` at the root; `sync` globs `inner`, which holds
/// an `x`, beside its inline module written as `sync` gives it.
fn rust_use_past_a_module_with_a_glob(change: Change, sync: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "mod inner;\nmod sync;\n\nuse self::sync::io::x;\n\nfn work() {\n    x();\n}\n",
        )
        .file("src/inner/mod.rs", "pub fn x() {}\n")
        .file("src/sync/mod.rs", sync)
}

/// The inline `io` is renamed `task`.
pub fn rust_use_past_a_module_with_a_glob_converges_as_its_inline_module_is_renamed() -> Case {
    rust_use_past_a_module_with_a_glob(
        Change::ReexportEdit,
        "pub use super::inner::*;\n\npub mod io {}\n",
    )
    .write(
        "src/sync/mod.rs",
        "pub use super::inner::*;\n\npub mod task {}\n",
    )
    .no_edge_before("function work", "calls", "function x")
}

/// And back to `io`.
pub fn rust_use_past_a_module_with_a_glob_converges_as_its_inline_module_is_named_back() -> Case {
    rust_use_past_a_module_with_a_glob(
        Change::ReexportEdit,
        "pub use super::inner::*;\n\npub mod task {}\n",
    )
    .write(
        "src/sync/mod.rs",
        "pub use super::inner::*;\n\npub mod io {}\n",
    )
    .no_edge_after("function work", "calls", "function x")
}

/// `use sync::Guard;` in `src/util/mod.rs`, which globs its sibling `b`;
/// the empty `src/util/sync.rs` goes. The root holds a `Guard`.
pub fn rust_use_beside_a_glob_of_a_sibling_converges_as_its_empty_module_file_goes() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod b;\nmod util;\n\nstruct Guard;\n")
        .file("src/b/mod.rs", "pub fn other() {}\n")
        .file(
            "src/util/mod.rs",
            "mod sync;\n\nuse super::b::*;\nuse sync::Guard;\n\nfn go() {\n    Guard();\n}\n",
        )
        .file("src/util/sync.rs", "")
        .remove("src/util/sync.rs")
        .no_edge_before("function go", "instantiates", "struct Guard")
}

/// `use crate::util::Guard;` in `src/sys/mod.rs`, `util` passing on
/// `sync::Guard`, which names no module of `util`'s; `util` gains or loses
/// a glob of its sibling `b`. The root holds a `Guard`.
fn rust_use_through_a_module_with_a_glob_of_a_sibling(change: Change, util: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "mod b;\nmod sys;\nmod util;\n\nstruct Guard;\n",
        )
        .file("src/b/mod.rs", "pub fn other() {}\n")
        .file("src/util/mod.rs", util)
        .file(
            "src/sys/mod.rs",
            "use crate::util::Guard;\n\nfn go() {\n    Guard();\n}\n",
        )
}

/// `util` gains `use super::b::*;`.
pub fn rust_use_through_a_module_converges_as_it_gains_a_glob_of_a_sibling() -> Case {
    rust_use_through_a_module_with_a_glob_of_a_sibling(
        Change::ReexportEdit,
        "pub(crate) use sync::Guard;\n",
    )
    .write(
        "src/util/mod.rs",
        "use super::b::*;\npub(crate) use sync::Guard;\n",
    )
    .no_edge_before("function go", "instantiates", "struct Guard")
}

/// And loses it.
pub fn rust_use_through_a_module_converges_as_it_loses_its_glob_of_a_sibling() -> Case {
    rust_use_through_a_module_with_a_glob_of_a_sibling(
        Change::ReexportEdit,
        "use super::b::*;\npub(crate) use sync::Guard;\n",
    )
    .write("src/util/mod.rs", "pub(crate) use sync::Guard;\n")
    .no_edge_after("function go", "instantiates", "struct Guard")
}

// A walk that reaches a module whose file a `#[path]` attribute or a
// `cfg_attr` path sets through a `use`, a glob or a cut `use` written
// elsewhere: the walk can't follow such a module, so a fresh index falls
// back to matching the name in one state and gives the walk's answer in the
// other. The edit changes no file's `#[path]` set, so a sync re-resolves
// only what the names it touches reach, not the names looked up through
// the module. Known gaps until B-RS2 ports upstream #3064 and #3184 and the
// walk reads such a module's file; the assertions pin only the state the
// walk follows.

/// `use self::inner::take;` in a block of the root, whose `take` the name
/// matches; `inner` globs its `#[path]` module `prelude`, and the glob goes.
pub fn rust_block_use_converges_as_a_glob_through_a_path_module_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod inner;\n\npub fn take() {}\n\npub fn go() {\n    use self::inner::take;\n    take();\n}\n",
        )
        .file(
            "src/inner.rs",
            "#[path = \"imp/prelude.rs\"]\nmod prelude;\npub use self::prelude::*;\n",
        )
        .file("src/imp/prelude.rs", "pub fn other() {}\n")
        .write("src/inner.rs", "#[path = \"imp/prelude.rs\"]\nmod prelude;\n")
        .no_edge_after("function go", "calls", "function take")
}

/// `use inner::spawn;` in `src/util.rs` of a 2015 crate, whose root holds a
/// `spawn` and globs through `inner`'s `cfg_attr`-path `io`; `inner` gains
/// a glob of the root's `sync`, which the root does not declare.
pub fn rust_use_converges_as_a_glob_comes_beside_a_cfg_attr_path_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "mod inner;\nmod util;\n\npub use crate::inner::io::inner::*;\n\npub fn spawn() {}\n",
        )
        .file(
            "src/inner.rs",
            "#[cfg_attr(windows, path = \"io_win.rs\")]\npub mod io;\n",
        )
        .file("src/inner/io.rs", "pub fn other() {}\n")
        .file(
            "src/util.rs",
            "use inner::spawn;\n\npub fn go() {\n    spawn();\n}\n",
        )
        .write(
            "src/inner.rs",
            "#[cfg_attr(windows, path = \"io_win.rs\")]\npub mod io;\npub use super::sync::*;\n",
        )
        .no_edge_before("function go", "calls", "function spawn")
}

/// `use super::super::a::take;` in a block of an inline `mod a` of
/// `src/log_win.rs`, walking to the root's `a`: the file `src/a.rs`, which
/// holds no `take`, until it goes; then the step falls to the root's `use
/// self::log::a::*;`, which walks through the `cfg_attr`-path `log`.
pub fn rust_block_use_converges_as_a_module_file_goes_beside_a_glob_of_a_cfg_attr_path_module()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "#[cfg_attr(windows, path = \"log_win.rs\")]\npub(crate) mod log;\nuse self::log::a::*;\n",
        )
        .file(
            "src/log_win.rs",
            "mod a {\n    pub(crate) fn take() {}\n\n    pub fn go() {\n        use super::super::a::take;\n        \
             take();\n    }\n}\n",
        )
        .file("src/a.rs", "pub fn other() {}\n")
        .remove("src/a.rs")
        .no_edge_before("function go", "calls", "function take")
}

/// `use log::take;` at the root of a 2015 crate; `log` holds the glob `pub
/// use sync::*;` of the root's `cfg_attr`-path `sync`, and a second `use`
/// of `log` is cut short, so its contents can't be told. A `take`
/// elsewhere matches the name. The glob is `pub`: a path from outside a
/// module reads none of its private imports, as Rust keeps them to the
/// module and those inside it.
pub fn rust_use_converges_as_a_use_is_cut_short_beside_a_glob_of_a_cfg_attr_path_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file(
            "src/lib.rs",
            "#[cfg_attr(windows, path = \"sync_win.rs\")]\npub mod sync;\nmod log;\nmod imp;\n\n\
             use log::take;\n\npub fn go() {\n    take();\n}\n",
        )
        .file("src/sync.rs", "pub fn other() {}\n")
        .file("src/imp/mod.rs", "pub fn take() {}\n")
        .file("src/log/mod.rs", "pub use sync::*;\n")
        .write("src/log/mod.rs", "pub use sync::*;\nuse log::*")
        .no_edge_after("function go", "calls", "function take")
}

// A glob of any module brings in the modules it may see there: all of a
// module it is written inside, the public ones of any other, past a
// path's head for a `pub` glob. A glob that comes or goes moves what a
// path's head finds in the module it is written in and in the modules
// below it that glob that one, and, for a `pub` glob, what a path through
// the module finds from anywhere; a `mod` line that becomes `pub` or stops
// being so moves what a glob from outside brings in.

/// `gzip::write()` in `src/util/tests.rs` under `use super::*;`; `util`
/// gains or loses a glob of its sibling `store`, which declares `pub mod
/// gzip;`.
fn rust_head_below_a_glob_of_a_sibling(change: Change, util: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod store;\nmod util;\n")
        .file("src/store/mod.rs", "pub mod gzip;\n")
        .file("src/store/gzip.rs", "pub fn write() {}\n")
        .file("src/util/mod.rs", util)
        .file(
            "src/util/tests.rs",
            "use super::*;\n\npub fn go() {\n    gzip::write();\n}\n",
        )
}

/// `util` gains `use crate::store::*;`.
pub fn rust_path_head_below_a_module_converges_as_it_gains_a_glob_of_a_sibling() -> Case {
    rust_head_below_a_glob_of_a_sibling(Change::ReexportEdit, "mod tests;\n")
        .write("src/util/mod.rs", "use crate::store::*;\nmod tests;\n")
        .no_edge_before("function go", "calls", "function write")
        .edge_after("function go", "calls", "function write @src/store/gzip.rs")
}

/// And loses it.
pub fn rust_path_head_below_a_module_converges_as_it_loses_its_glob_of_a_sibling() -> Case {
    rust_head_below_a_glob_of_a_sibling(Change::ReexportEdit, "use crate::store::*;\nmod tests;\n")
        .write("src/util/mod.rs", "mod tests;\n")
        .edge_before("function go", "calls", "function write @src/store/gzip.rs")
        .no_edge_after("function go", "calls", "function write")
}

/// `crate::net::gzip::write()` in `src/run.rs`; `net` gains or loses `pub
/// use crate::store::*;`, which passes on `store`'s `pub mod gzip;`.
fn rust_path_past_a_pub_glob(change: Change, net: &'static str) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod net;\nmod run;\nmod store;\n")
        .file("src/store/mod.rs", "pub mod gzip;\n")
        .file("src/store/gzip.rs", "pub fn write() {}\n")
        .file("src/net/mod.rs", net)
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::net::gzip::write();\n}\n",
        )
}

/// `net` gains the `pub` glob.
pub fn rust_path_past_a_module_converges_as_it_gains_a_pub_glob() -> Case {
    rust_path_past_a_pub_glob(Change::ReexportEdit, "pub fn other() {}\n")
        .write(
            "src/net/mod.rs",
            "pub use crate::store::*;\n\npub fn other() {}\n",
        )
        .no_edge_before("function go", "calls", "function write")
        .edge_after("function go", "calls", "function write @src/store/gzip.rs")
}

/// And loses it.
pub fn rust_path_past_a_module_converges_as_it_loses_its_pub_glob() -> Case {
    rust_path_past_a_pub_glob(
        Change::ReexportEdit,
        "pub use crate::store::*;\n\npub fn other() {}\n",
    )
    .write("src/net/mod.rs", "pub fn other() {}\n")
    .edge_before("function go", "calls", "function write @src/store/gzip.rs")
    .no_edge_after("function go", "calls", "function write")
}

/// `gzip::write()` in `src/other.rs` under `use crate::store::*;`;
/// `store` declares `gzip` as `store` writes it.
fn rust_head_through_a_glob_of_a_module_whose_mod_line(
    change: Change,
    store: &'static str,
) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod other;\nmod store;\n")
        .file("src/store/mod.rs", store)
        .file("src/store/gzip.rs", "pub fn write() {}\n")
        .file(
            "src/other.rs",
            "use crate::store::*;\n\npub fn go() {\n    gzip::write();\n}\n",
        )
}

/// `mod gzip;` becomes `pub mod gzip;`.
pub fn rust_path_head_through_a_glob_converges_as_a_mod_line_becomes_pub() -> Case {
    rust_head_through_a_glob_of_a_module_whose_mod_line(Change::ReexportEdit, "mod gzip;\n")
        .write("src/store/mod.rs", "pub mod gzip;\n")
        .no_edge_before("function go", "calls", "function write")
        .edge_after("function go", "calls", "function write @src/store/gzip.rs")
}

/// And private again.
pub fn rust_path_head_through_a_glob_converges_as_a_mod_line_stops_being_pub() -> Case {
    rust_head_through_a_glob_of_a_module_whose_mod_line(Change::ReexportEdit, "pub mod gzip;\n")
        .write("src/store/mod.rs", "mod gzip;\n")
        .edge_before("function go", "calls", "function write @src/store/gzip.rs")
        .no_edge_after("function go", "calls", "function write")
}

/// `open::write()` in `src/other.rs` under `use crate::store::*;`, `store`'s
/// inline `open` turning `pub` and back.
pub fn rust_path_head_through_a_glob_converges_as_an_inline_module_becomes_pub() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "mod other;\nmod store;\n")
        .file("src/store/mod.rs", "mod open {\n    pub fn write() {}\n}\n")
        .file(
            "src/other.rs",
            "use crate::store::*;\n\npub fn go() {\n    open::write();\n}\n",
        )
        .write(
            "src/store/mod.rs",
            "pub mod open {\n    pub fn write() {}\n}\n",
        )
        .no_edge_before("function go", "calls", "function write")
        .edge_after("function go", "calls", "function write @src/store/mod.rs")
}

/// `crate::net::gzip::write()` in `src/run.rs`; `net` gains `pub use
/// crate::store::*;`, and `store` passes on `deep`'s `pub mod gzip;` by a
/// `pub` glob of its own.
pub fn rust_path_past_a_module_converges_as_it_gains_a_pub_glob_of_a_glob() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "mod deep;\npub mod net;\nmod run;\nmod store;\n",
        )
        .file("src/deep/mod.rs", "pub mod gzip;\n")
        .file("src/deep/gzip.rs", "pub fn write() {}\n")
        .file("src/store/mod.rs", "pub use crate::deep::*;\n")
        .file("src/net/mod.rs", "pub fn other() {}\n")
        .file(
            "src/run.rs",
            "pub fn go() {\n    crate::net::gzip::write();\n}\n",
        )
        .write(
            "src/net/mod.rs",
            "pub use crate::store::*;\n\npub fn other() {}\n",
        )
        .no_edge_before("function go", "calls", "function write")
        .edge_after("function go", "calls", "function write @src/deep/gzip.rs")
}

// A module that comes or goes in a module with a glob shadows, or no
// longer shadows, the module of its name the glob brings in: a path whose
// head a glob of that module finds walks the one or the other.

/// `pub use task::io::Widget;` in `src/io/b/mod.rs` under `pub use
/// crate::util::*;`; `util`'s `pub use super::*;` brings in the root's
/// `task`, whose `io` holds `Widget`, until `util` declares an inline `pub
/// mod task` of its own, which holds no `io`.
fn rust_head_through_a_glob_shadowed_by_an_inline_module(util: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod io;\npub mod task;\npub mod util;\n")
        .file("src/task/mod.rs", "pub mod io;\n")
        .file("src/task/io.rs", "pub struct Widget;\n")
        .file("src/util/mod.rs", util)
        .file("src/io/mod.rs", "pub mod b;\n")
        .file(
            "src/io/b/mod.rs",
            "pub use crate::util::*;\npub use task::io::Widget;\n",
        )
}

const RUST_UTIL_GLOB_OF_SUPER: &str = "pub use super::*;\n";
const RUST_UTIL_GLOB_OF_SUPER_WITH_TASK: &str =
    "pub use super::*;\n\npub mod task {\n    pub const LIMIT: u8 = 1;\n}\n";

/// `util` gains the inline `task`.
pub fn rust_use_through_a_glob_converges_as_an_inline_module_comes_to_shadow_it() -> Case {
    rust_head_through_a_glob_shadowed_by_an_inline_module(RUST_UTIL_GLOB_OF_SUPER)
        .write("src/util/mod.rs", RUST_UTIL_GLOB_OF_SUPER_WITH_TASK)
        .edge_before(
            "file:src/io/b/mod.rs",
            "imports",
            "struct Widget @src/task/io.rs",
        )
        .no_edge_after("file:src/io/b/mod.rs", "imports", "struct Widget")
}

/// And loses it.
pub fn rust_use_through_a_glob_converges_as_a_shadowing_inline_module_goes() -> Case {
    rust_head_through_a_glob_shadowed_by_an_inline_module(RUST_UTIL_GLOB_OF_SUPER_WITH_TASK)
        .write("src/util/mod.rs", RUST_UTIL_GLOB_OF_SUPER)
        .no_edge_before("file:src/io/b/mod.rs", "imports", "struct Widget")
        .edge_after(
            "file:src/io/b/mod.rs",
            "imports",
            "struct Widget @src/task/io.rs",
        )
}

/// The file of a `pub mod task;` that `util` declares goes, which held no
/// `io`: the glob's `task` is no longer shadowed.
pub fn rust_use_through_a_glob_converges_as_a_shadowing_module_file_goes() -> Case {
    rust_head_through_a_glob_shadowed_by_an_inline_module("pub use super::*;\npub mod task;\n")
        .file("src/util/task.rs", "pub const LIMIT: u8 = 1;\n")
        .remove("src/util/task.rs")
        .no_edge_before("file:src/io/b/mod.rs", "imports", "struct Widget")
        .edge_after(
            "file:src/io/b/mod.rs",
            "imports",
            "struct Widget @src/task/io.rs",
        )
}

/// A private `mod task;` line comes to hide the root's `task` from a glob
/// outside `util`, the file staying absent.
pub fn rust_use_through_a_glob_converges_as_a_private_mod_line_comes_to_hide_it() -> Case {
    rust_head_through_a_glob_shadowed_by_an_inline_module(RUST_UTIL_GLOB_OF_SUPER)
        .write("src/util/mod.rs", "pub use super::*;\nmod task;\n")
        .edge_before(
            "file:src/io/b/mod.rs",
            "imports",
            "struct Widget @src/task/io.rs",
        )
        .no_edge_after("file:src/io/b/mod.rs", "imports", "struct Widget")
}

/// As [`rust_use_through_a_glob_converges_as_an_inline_module_comes_to_shadow_it`],
/// the shadowed `task` two globs away: `util` globs `outer`, whose `pub
/// use crate::deep::*;` brings in deep's `pub mod task;`.
pub fn rust_use_through_two_globs_converges_as_an_inline_module_comes_to_shadow_it() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod deep;\npub mod io;\npub mod outer;\npub mod util;\n",
        )
        .file("src/deep/mod.rs", "pub mod task;\n")
        .file("src/deep/task/mod.rs", "pub mod io;\n")
        .file("src/deep/task/io.rs", "pub struct Widget;\n")
        .file("src/outer.rs", "pub use crate::deep::*;\n")
        .file("src/util/mod.rs", "pub use crate::outer::*;\n")
        .file("src/io/mod.rs", "pub mod b;\n")
        .file(
            "src/io/b/mod.rs",
            "pub use crate::util::*;\npub use task::io::Widget;\n",
        )
        .write(
            "src/util/mod.rs",
            "pub use crate::outer::*;\n\npub mod task {\n    pub const LIMIT: u8 = 1;\n}\n",
        )
        .edge_before(
            "file:src/io/b/mod.rs",
            "imports",
            "struct Widget @src/deep/task/io.rs",
        )
        .no_edge_after("file:src/io/b/mod.rs", "imports", "struct Widget")
}

/// The same two globs away, for a call: `task::io::make()` in
/// `src/io/b/mod.rs`, whose import resolution no sync re-reads.
pub fn rust_call_through_two_globs_converges_as_an_inline_module_comes_to_shadow_it() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod deep;\npub mod io;\npub mod outer;\npub mod util;\n",
        )
        .file("src/deep/mod.rs", "pub mod task;\n")
        .file("src/deep/task/mod.rs", "pub mod io;\n")
        .file("src/deep/task/io.rs", "pub fn make() {}\n")
        .file("src/outer.rs", "pub use crate::deep::*;\n")
        .file("src/util/mod.rs", "pub use crate::outer::*;\n")
        .file("src/io/mod.rs", "pub mod b;\n")
        .file(
            "src/io/b/mod.rs",
            "pub use crate::util::*;\n\npub fn go() {\n    task::io::make();\n}\n",
        )
        .write(
            "src/util/mod.rs",
            "pub use crate::outer::*;\n\npub mod task {\n    pub const LIMIT: u8 = 1;\n}\n",
        )
        .edge_before("function go", "calls", "function make @src/deep/task/io.rs")
        .no_edge_after("function go", "calls", "function make")
}

// A file beside a binary's or a test's root is no module of it unless the
// root declares it: a binary or a test named like the package comes or
// goes, and `use app::enc::compress;` in another root stays the library's.

const RUST_BIN_USES_THE_LIBRARY: &str =
    "use app::enc::compress;\n\nfn main() {\n    compress();\n}\n";
const RUST_BIN_USES_THE_LIBRARY_2015: &str =
    "extern crate app;\nuse app::enc::compress;\n\nfn main() {\n    compress();\n}\n";
const RUST_TEST_USES_THE_LIBRARY: &str =
    "use app::enc::compress;\n\n#[test]\nfn t() {\n    compress();\n}\n";
const RUST_TEST_USES_THE_LIBRARY_2015: &str =
    "extern crate app;\nuse app::enc::compress;\n\n#[test]\nfn t() {\n    compress();\n}\n";

/// A library with `pub mod enc;`, `src/bin/other.rs` and `tests/it.rs`, each
/// calling the library's `compress` through `use app::enc::compress;`.
fn rust_package_with_a_bin_and_a_test(
    change: Change,
    manifest: &'static str,
    bin: &'static str,
    test: &'static str,
) -> Case {
    Case::new(change, &[Language::Rust])
        .file("Cargo.toml", manifest)
        .file("src/lib.rs", "pub mod enc;\n")
        .file("src/enc.rs", "pub fn compress() {}\n")
        .file("src/bin/other.rs", bin)
        .file("tests/it.rs", test)
}

/// `src/bin/app.rs` goes (Rust 2021).
pub fn rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_goes() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::DeleteImportedModule,
        RUST_APP_2021_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY,
        RUST_TEST_USES_THE_LIBRARY,
    )
    .file("src/bin/app.rs", "fn main() {}\n")
    .remove("src/bin/app.rs")
    .edge_after(
        "function main @src/bin/other.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

/// `src/bin/app.rs` goes (Rust 2015).
pub fn rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_goes_2015() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::DeleteImportedModule,
        RUST_APP_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY_2015,
        RUST_TEST_USES_THE_LIBRARY_2015,
    )
    .file("src/bin/app.rs", "fn main() {}\n")
    .remove("src/bin/app.rs")
    .edge_after(
        "function main @src/bin/other.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

/// `tests/app.rs` goes (Rust 2021).
pub fn rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_goes() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::DeleteImportedModule,
        RUST_APP_2021_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY,
        RUST_TEST_USES_THE_LIBRARY,
    )
    .file("tests/app.rs", "#[test]\nfn u() {}\n")
    .remove("tests/app.rs")
    .edge_after(
        "function t @tests/it.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

/// `tests/app.rs` goes (Rust 2015).
pub fn rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_goes_2015() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::DeleteImportedModule,
        RUST_APP_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY_2015,
        RUST_TEST_USES_THE_LIBRARY_2015,
    )
    .file("tests/app.rs", "#[test]\nfn u() {}\n")
    .remove("tests/app.rs")
    .edge_after(
        "function t @tests/it.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

/// `src/bin/app.rs` comes: the other binary's call keeps the library's
/// `compress`.
pub fn rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_comes() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::AddCompetitor,
        RUST_APP_2021_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY,
        RUST_TEST_USES_THE_LIBRARY,
    )
    .write("src/bin/app.rs", "fn main() {}\n")
    .edge_before(
        "function main @src/bin/other.rs",
        "calls",
        "function compress @src/enc.rs",
    )
    .edge_after(
        "function main @src/bin/other.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

/// `tests/app.rs` comes: the other test's call keeps the library's
/// `compress`.
pub fn rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_comes() -> Case {
    rust_package_with_a_bin_and_a_test(
        Change::AddCompetitor,
        RUST_APP_2021_MANIFEST,
        RUST_BIN_USES_THE_LIBRARY,
        RUST_TEST_USES_THE_LIBRARY,
    )
    .write("tests/app.rs", "#[test]\nfn u() {}\n")
    .edge_before(
        "function t @tests/it.rs",
        "calls",
        "function compress @src/enc.rs",
    )
    .edge_after(
        "function t @tests/it.rs",
        "calls",
        "function compress @src/enc.rs",
    )
}

// A `mod` line of a binary's root comes or goes: the file it names becomes
// a module of the binary, or stops being one, though the file stays. A
// path through the binary's root in that file (`crate::helper::stop`) and
// in the file below it (`crate::helper::inner::deep`) walks the module, or
// finds none.

const RUST_BIN_WITH_HELPER: &str = "mod helper;\n\nfn main() {\n    helper::run();\n}\n";
const RUST_BIN_WITHOUT_HELPER: &str = "fn main() {}\n";

fn rust_bin_with_a_helper_file(main: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn lib_only() {}\n")
        .file("src/bin/tool/main.rs", main)
        .file(
            "src/bin/tool/helper.rs",
            "pub mod inner;\n\npub fn run() {\n    crate::helper::stop();\n}\n\npub fn stop() {}\n",
        )
        .file(
            "src/bin/tool/helper/inner.rs",
            "pub fn deep() {}\n\npub fn call() {\n    crate::helper::inner::deep();\n}\n",
        )
}

/// The binary loses `mod helper;`.
pub fn rust_bin_module_path_converges_as_its_mod_line_goes() -> Case {
    rust_bin_with_a_helper_file(RUST_BIN_WITH_HELPER)
        .write("src/bin/tool/main.rs", RUST_BIN_WITHOUT_HELPER)
        .edge_before(
            "function run @src/bin/tool/helper.rs",
            "calls",
            "function stop @src/bin/tool/helper.rs",
        )
        .edge_before(
            "function call @src/bin/tool/helper/inner.rs",
            "calls",
            "function deep @src/bin/tool/helper/inner.rs",
        )
        .no_edge_after(
            "function run @src/bin/tool/helper.rs",
            "calls",
            "function stop @src/bin/tool/helper.rs",
        )
        .no_edge_after(
            "function call @src/bin/tool/helper/inner.rs",
            "calls",
            "function deep @src/bin/tool/helper/inner.rs",
        )
}

/// And gains it.
pub fn rust_bin_module_path_converges_as_its_mod_line_comes() -> Case {
    rust_bin_with_a_helper_file(RUST_BIN_WITHOUT_HELPER)
        .write("src/bin/tool/main.rs", RUST_BIN_WITH_HELPER)
        .no_edge_before(
            "function run @src/bin/tool/helper.rs",
            "calls",
            "function stop @src/bin/tool/helper.rs",
        )
        .edge_after(
            "function run @src/bin/tool/helper.rs",
            "calls",
            "function stop @src/bin/tool/helper.rs",
        )
        .edge_after(
            "function call @src/bin/tool/helper/inner.rs",
            "calls",
            "function deep @src/bin/tool/helper/inner.rs",
        )
}

// A restricted `pub` changes reach: what `src/run.rs`'s globs of
// `crate::outer::mid` and `crate::other` bring in changes with it, though
// no node changes. `mid`'s `pub(super)` reaches `outer` alone; `pub` and
// `pub(crate)` reach `run`, where two globs of one name link neither.

fn rust_run_globs_mid_and_other(mid: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod outer;\npub mod other;\npub mod x;\npub mod run;\n",
        )
        .file("src/outer/mod.rs", "pub mod mid;\n")
        .file("src/outer/mid.rs", mid)
        .file("src/outer/mid/sync.rs", "pub fn lock() {}\n")
        .file("src/x.rs", "pub fn take() {}\n")
        .file("src/other.rs", "pub mod sync;\npub fn take() {}\n")
        .file("src/other/sync.rs", "pub fn lock() {}\n")
        .file(
            "src/run.rs",
            "use crate::outer::mid::*;\nuse crate::other::*;\n\npub fn go() {\n    sync::lock();\n    \
             take();\n}\n",
        )
}

/// An item's `pub(super)` becomes `pub`.
pub fn rust_glob_converges_as_an_items_restricted_pub_widens() -> Case {
    rust_run_globs_mid_and_other("pub fn helper() {}\npub(super) fn take() {}\n")
        .write("src/outer/mid.rs", "pub fn helper() {}\npub fn take() {}\n")
        .edge_before("function go", "calls", "function take @src/other.rs")
        .no_edge_after("function go", "calls", "function take")
}

/// An item's `pub` becomes `pub(super)`.
pub fn rust_glob_converges_as_an_items_pub_is_restricted() -> Case {
    rust_run_globs_mid_and_other("pub fn helper() {}\npub fn take() {}\n")
        .write(
            "src/outer/mid.rs",
            "pub fn helper() {}\npub(super) fn take() {}\n",
        )
        .no_edge_before("function go", "calls", "function take")
        .edge_after("function go", "calls", "function take @src/other.rs")
}

/// A `use`'s `pub(super)` becomes `pub`.
pub fn rust_glob_converges_as_a_uses_restricted_pub_widens() -> Case {
    rust_run_globs_mid_and_other("pub(super) use crate::x::take;\n")
        .write("src/outer/mid.rs", "pub use crate::x::take;\n")
        .edge_before("function go", "calls", "function take @src/other.rs")
        .no_edge_after("function go", "calls", "function take")
}

/// A `use`'s `pub(crate)` becomes `pub(super)`.
pub fn rust_glob_converges_as_a_uses_crate_pub_narrows() -> Case {
    rust_run_globs_mid_and_other("pub(crate) use crate::x::take;\n")
        .write("src/outer/mid.rs", "pub(super) use crate::x::take;\n")
        .no_edge_before("function go", "calls", "function take")
        .edge_after("function go", "calls", "function take @src/other.rs")
}

/// A module's `pub(super)` becomes `pub`.
pub fn rust_glob_converges_as_a_modules_restricted_pub_widens() -> Case {
    rust_run_globs_mid_and_other("pub(super) mod sync;\n")
        .write("src/outer/mid.rs", "pub mod sync;\n")
        .edge_before("function go", "calls", "function lock @src/other/sync.rs")
        .no_edge_after("function go", "calls", "function lock")
}

// A glob at the crate root comes or goes: `src/a.rs`'s `use super::*;`
// reads the root's names, so `list::link()` there walks the module `list`
// the root's glob brings in, or finds none. The sync touches what a path
// finds through the modules the glob brings in, by name; where it can't
// read them (a glob from the standard library), the files below the root
// re-resolve whole.

const RUST_ROOT_WITHOUT_GLOB: &str = "pub mod a;\npub mod b;\npub mod other;\npub mod util;\n";
const RUST_ROOT_WITH_UTIL_GLOB: &str =
    "pub mod a;\npub mod b;\npub mod other;\npub mod util;\n\nuse crate::util::*;\n";

fn rust_root_glob_read_below(root: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", root)
        .file("src/util/mod.rs", "pub(crate) mod list;\npub fn util_fn() {}\n")
        .file("src/util/list.rs", "pub fn other_fn() {}\npub fn deep() {}\n")
        .file("src/other.rs", "pub mod list;\n")
        .file("src/other/list.rs", "pub fn link() {}\n")
        .file(
            "src/a.rs",
            "use super::*;\n\npub fn go() {\n    list::deep();\n    list::link();\n    helper::run();\n}\n",
        )
        .file("src/b.rs", "pub fn run() {}\n")
}

/// The root gains `use crate::util::*;`: `list::deep()` reaches util's
/// `list`.
pub fn rust_path_below_the_root_converges_as_the_root_gains_a_glob() -> Case {
    rust_root_glob_read_below(RUST_ROOT_WITHOUT_GLOB)
        .write("src/lib.rs", RUST_ROOT_WITH_UTIL_GLOB)
        .no_edge_before("function go", "calls", "function deep")
        .edge_after("function go", "calls", "function deep @src/util/list.rs")
}

/// And loses it.
pub fn rust_path_below_the_root_converges_as_the_root_loses_its_glob() -> Case {
    rust_root_glob_read_below(RUST_ROOT_WITH_UTIL_GLOB)
        .write("src/lib.rs", RUST_ROOT_WITHOUT_GLOB)
        .edge_before("function go", "calls", "function deep @src/util/list.rs")
        .no_edge_after("function go", "calls", "function deep")
}

/// The root, with `use crate::other::*;`, gains `use crate::util::*;`:
/// two globs bring in two modules `list`, so `list::link()`, which
/// reached other's `list`, falls to name matching.
pub fn rust_path_below_the_root_converges_as_a_second_glob_brings_a_namesake() -> Case {
    rust_root_glob_read_below(
        "pub mod a;\npub mod b;\npub mod other;\npub mod util;\n\nuse crate::other::*;\n",
    )
    .write(
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod other;\npub mod util;\n\nuse crate::other::*;\nuse \
         crate::util::*;\n",
    )
    .edge_before("function go", "calls", "function link @src/other/list.rs")
}

/// The root gains a glob of an outside crate, whose modules a walk can't
/// follow: `use helper::run;` in `src/a.rs`, under its `use super::*;`,
/// names a module only that crate may fill, which is no module of the
/// project, so `run()` links nothing, as before the glob; the files below
/// the root re-resolve whole.
pub fn rust_use_below_the_root_converges_as_the_root_gains_an_outside_glob() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\
             futures = \"0.3\"\n",
        )
        .file("src/lib.rs", "pub mod a;\npub mod b;\n")
        .file(
            "src/a.rs",
            "use super::*;\nuse helper::run;\n\npub fn go() {\n    run();\n}\n",
        )
        .file("src/b.rs", "pub fn run() {}\n")
        .write("src/lib.rs", "pub mod a;\npub mod b;\n\nuse futures::*;\n")
        .no_edge_before("function go", "calls", "function run")
        .no_edge_after("function go", "calls", "function run")
}

/// The root, which binds `io` by `use std::io;`, gains `use io::*;`, a
/// glob the walk can't follow, though the project holds a module `io`
/// elsewhere: `run()` in `src/a.rs` links nothing, as above.
pub fn rust_use_below_the_root_converges_as_the_root_globs_a_std_bound_name() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod net;\n\nuse std::io;\n",
        )
        .file("src/net/mod.rs", "pub mod io;\n")
        .file("src/net/io.rs", "pub fn read() {}\n")
        .file(
            "src/a.rs",
            "use super::*;\nuse helper::run;\n\npub fn go() {\n    run();\n}\n",
        )
        .file("src/b.rs", "pub fn run() {}\n")
        .write(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod net;\n\nuse std::io;\nuse io::*;\n",
        )
        .no_edge_before("function go", "calls", "function run")
        .no_edge_after("function go", "calls", "function run")
}

/// The same root gains `use io::*;` beside `use std::io;`: a bare `x()` in
/// `src/a.rs`, under its `use super::*;`, which the root's modules brought
/// nothing in for, now meets a glob the walk can't follow and falls to name
/// matching, which links `src/b.rs`'s `x`. No name the glob brings in tells
/// that; the files below the root re-resolve whole.
pub fn rust_bare_name_below_the_root_converges_as_the_root_globs_a_std_bound_name() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod net;\n\nuse std::io;\n",
        )
        .file("src/net/mod.rs", "pub mod io;\n")
        .file("src/net/io.rs", "pub fn read() {}\n")
        .file("src/a.rs", "use super::*;\n\npub fn go() {\n    x();\n}\n")
        .file("src/b.rs", "pub fn x() {}\n")
        .write(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod net;\n\nuse std::io;\nuse io::*;\n",
        )
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/b.rs")
}

/// `src/outer/child/mod.rs` gains `use super::*;`, a glob of the module
/// around it, which sees `outer`'s every module, the file `hidden.rs` it
/// declares no `mod` line for included: `hidden::secret()` in
/// `src/outer/child/leaf.rs`, under its own `use super::*;`, reaches it.
pub fn rust_path_below_a_module_converges_as_it_globs_its_parent_with_an_undeclared_file() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod outer;\n")
        .file("src/outer/mod.rs", "pub mod child;\n")
        .file("src/outer/hidden.rs", "pub fn secret() {}\n")
        .file("src/outer/child/mod.rs", "pub mod leaf;\n")
        .file(
            "src/outer/child/leaf.rs",
            "use super::*;\n\npub fn go() {\n    hidden::secret();\n}\n",
        )
        .write("src/outer/child/mod.rs", "pub mod leaf;\nuse super::*;\n")
        .no_edge_before("function go", "calls", "function secret")
        .edge_after(
            "function go",
            "calls",
            "function secret @src/outer/hidden.rs",
        )
}

// A glob of a module from inside it (`use super::*;`, `use super::super::*;`)
// brings in every module a library's module holds by its file, `mod` line or
// not: `src/c/q.rs` (or `src/c/q/mod.rs`), for which `src/c.rs` writes none,
// is `c`'s `q`. In the module that gains or loses that glob, a glob of
// `crate::e` (or of `crate::f`, which passes `e`'s names on) brings in `e`'s
// inline `q`, which holds `x`: with both globs two modules `q` stand, so a
// path below through `q` (`q::x()`, `super::q::x()`, `use super::q::x;`),
// which reached `e`'s `q` through the one glob, links nothing.

const RUST_UNDECLARED_BESIDE_NAMESAKE_LIB: &str = "pub mod c;\npub mod e;\n";
const RUST_UNDECLARED_BESIDE_REEXPORTED_NAMESAKE_LIB: &str = "pub mod c;\npub mod e;\npub mod f;\n";
const RUST_NAMESAKE_Q_HOLDS_X: &str = "pub mod q {\n    pub fn x() {}\n}\n";
const RUST_UNDECLARED_SUB_WITHOUT_PARENT_GLOB: &str = "pub mod w;\nuse crate::e::*;\n";
const RUST_UNDECLARED_SUB_WITH_PARENT_GLOB: &str = "pub mod w;\nuse crate::e::*;\nuse super::*;\n";
const RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB: &str = "pub mod w;\nuse crate::e::*;\n";
const RUST_UNDECLARED_DEEP_SUB_WITH_GLOB: &str =
    "pub mod w;\nuse crate::e::*;\nuse super::super::*;\n";
const RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB_THROUGH_F: &str = "pub mod w;\nuse crate::f::*;\n";
const RUST_UNDECLARED_DEEP_SUB_WITH_GLOB_THROUGH_F: &str =
    "pub mod w;\nuse crate::f::*;\nuse super::super::*;\n";
const RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB: &str = "use super::*;\n\npub fn go() {\n    q::x();\n}\n";

/// `src/c/sub.rs` beside `src/c/q.rs`, which `src/c.rs` declares no `mod`
/// line for; `src/c/sub/w.rs` calls `q::x()` under its `use super::*;`.
fn rust_undeclared_file_beside_a_namesake(sub: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/q.rs", "pub fn y() {}\n")
        .file("src/c/sub.rs", sub)
        .file("src/c/sub/w.rs", RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
}

/// `src/c/sub.rs` gains `use super::*;`, which brings in `c`'s undeclared
/// `q` beside `e`'s: `q::x()` in `src/c/sub/w.rs` stops linking `e`'s `x`.
pub fn rust_path_below_a_module_converges_as_it_globs_its_parent_whose_undeclared_file_has_a_namesake()
-> Case {
    rust_undeclared_file_beside_a_namesake(RUST_UNDECLARED_SUB_WITHOUT_PARENT_GLOB)
        .write("src/c/sub.rs", RUST_UNDECLARED_SUB_WITH_PARENT_GLOB)
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// And loses it: `q::x()` links `e`'s `x` again.
pub fn rust_path_below_a_module_converges_as_it_stops_globbing_its_parent_whose_undeclared_file_has_a_namesake()
-> Case {
    rust_undeclared_file_beside_a_namesake(RUST_UNDECLARED_SUB_WITH_PARENT_GLOB)
        .write("src/c/sub.rs", RUST_UNDECLARED_SUB_WITHOUT_PARENT_GLOB)
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// Two levels down: `src/c/mid/sub.rs` beside `src/c/q/mod.rs`, which no
/// `mod` line declares; `src/f.rs` passes `e`'s names on by `pub use
/// crate::e::*;`, and `sub` globs `crate::f`. `src/c/mid/sub/w/g.rs` calls
/// `q::x()` under its `use super::*;`, as `w` does of `sub`.
fn rust_undeclared_mod_rs_two_up_beside_a_reexported_namesake(sub: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_REEXPORTED_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod mid;\n")
        .file("src/c/mid.rs", "pub mod sub;\n")
        .file("src/c/q/mod.rs", "pub fn y() {}\n")
        .file("src/c/mid/sub.rs", sub)
        .file("src/c/mid/sub/w.rs", "pub mod g;\nuse super::*;\n")
        .file("src/c/mid/sub/w/g.rs", RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .file("src/f.rs", "pub use crate::e::*;\n")
}

/// `src/c/mid/sub.rs` gains `use super::super::*;`, a glob of `c`, which
/// brings in its undeclared `q/mod.rs`: `q::x()` in `src/c/mid/sub/w/g.rs`
/// stops linking `e`'s `x`.
pub fn rust_path_two_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_mod_rs_has_a_namesake()
-> Case {
    rust_undeclared_mod_rs_two_up_beside_a_reexported_namesake(
        RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB_THROUGH_F,
    )
    .write(
        "src/c/mid/sub.rs",
        RUST_UNDECLARED_DEEP_SUB_WITH_GLOB_THROUGH_F,
    )
    .edge_before("function go", "calls", "function x @src/e.rs")
    .no_edge_after("function go", "calls", "function x")
}

/// And loses it.
pub fn rust_path_two_below_a_module_converges_as_it_stops_globbing_a_grandparent_whose_undeclared_mod_rs_has_a_namesake()
-> Case {
    rust_undeclared_mod_rs_two_up_beside_a_reexported_namesake(
        RUST_UNDECLARED_DEEP_SUB_WITH_GLOB_THROUGH_F,
    )
    .write(
        "src/c/mid/sub.rs",
        RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB_THROUGH_F,
    )
    .no_edge_before("function go", "calls", "function x")
    .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/c/mid/sub.rs`, which globs `crate::f`, gains `use super::super::*;`
/// beside `src/c/q/mod.rs`: `use super::q::x;` in `src/c/mid/sub/w.rs`
/// stops importing `e`'s `x`.
pub fn rust_use_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_mod_rs_has_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_REEXPORTED_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod mid;\n")
        .file("src/c/mid.rs", "pub mod sub;\n")
        .file("src/c/q/mod.rs", "pub fn y() {}\n")
        .file(
            "src/c/mid/sub.rs",
            RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB_THROUGH_F,
        )
        .file(
            "src/c/mid/sub/w.rs",
            "use super::q::x;\n\npub fn go() {\n    x();\n}\n",
        )
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .file("src/f.rs", "pub use crate::e::*;\n")
        .write(
            "src/c/mid/sub.rs",
            RUST_UNDECLARED_DEEP_SUB_WITH_GLOB_THROUGH_F,
        )
        .edge_before("file:src/c/mid/sub/w.rs", "imports", "function x @src/e.rs")
        .no_edge_after("file:src/c/mid/sub/w.rs", "imports", "function x")
}

/// `src/c/mid/sub.rs`, which globs `crate::e`, loses `use super::super::*;`
/// beside `src/c/q.rs`: `super::q::x()` in `src/c/mid/sub/w.rs` links
/// `e`'s `x` again.
pub fn rust_path_below_a_module_converges_as_it_stops_globbing_a_grandparent_whose_undeclared_file_has_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod mid;\n")
        .file("src/c/mid.rs", "pub mod sub;\n")
        .file("src/c/q.rs", "pub fn y() {}\n")
        .file("src/c/mid/sub.rs", RUST_UNDECLARED_DEEP_SUB_WITH_GLOB)
        .file(
            "src/c/mid/sub/w.rs",
            "pub fn go() {\n    super::q::x();\n}\n",
        )
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .write("src/c/mid/sub.rs", RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB)
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// The same `use super::q::x;` beside a root that holds `x` too and a
/// `src/c/q.rs` that holds only `Y`: the glob of `c` that `src/c/mid/sub.rs`
/// gains drops the import, and the call `x()` keeps a name-matched edge of
/// another confidence.
pub fn rust_use_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_file_has_a_namesake_beside_a_root_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod c;\npub mod e;\npub fn x() {}\n")
        .file("src/c.rs", "pub mod mid;\n")
        .file("src/c/mid.rs", "pub mod sub;\n")
        .file("src/c/q.rs", "pub struct Y;\n")
        .file("src/c/mid/sub.rs", RUST_UNDECLARED_DEEP_SUB_WITHOUT_GLOB)
        .file(
            "src/c/mid/sub/w.rs",
            "use super::q::x;\n\npub fn go() {\n    x();\n}\n",
        )
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .write("src/c/mid/sub.rs", RUST_UNDECLARED_DEEP_SUB_WITH_GLOB)
        .edge_before("file:src/c/mid/sub/w.rs", "imports", "function x @src/e.rs")
        .no_edge_after("file:src/c/mid/sub/w.rs", "imports", "function x")
}

// A module `q` comes or goes in `c` (an inline module, a `pub mod` line, a
// file a glob from inside sees), and another module reaches `c`'s `q` by a
// glob of `c` (directly or through a module that globs `c` and passes it on)
// or by a `use` of it, beside its glob of `crate::e`, which brings in `e`'s
// inline `q` and its `x`. With `c`'s `q`, two modules `q` stand, or the
// `use` binds `c`'s, so `q::x()` there, which reached `e`'s `q`, links
// nothing; without it, `q::x()` links `e`'s `x`.

const RUST_C_WITHOUT_Q: &str = "pub fn cfn() {}\n";
const RUST_C_WITH_INLINE_Q: &str = "pub fn cfn() {}\npub mod q {\n    pub fn y() {}\n}\n";
const RUST_Q_FILE: &str = "pub fn y() {}\n";
const RUST_N_USES_C_Q_BESIDE_A_GLOB_OF_E: &str =
    "use crate::c::q;\nuse crate::e::*;\n\npub fn go() {\n    q::x();\n}\n";

/// `src/n.rs` (`n`) beside `src/c.rs` (`c`) and `src/e.rs`.
fn rust_namesake_beside_a_module_of_c(c: &'static str, n: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod c;\npub mod e;\npub mod n;\n")
        .file("src/c.rs", c)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .file("src/n.rs", n)
}

/// `src/n.rs` globs `crate::c` and `crate::e`.
fn rust_two_globs_where_one_may_bring_a_namesake(c: &'static str) -> Case {
    rust_namesake_beside_a_module_of_c(
        c,
        "use crate::c::*;\nuse crate::e::*;\n\npub fn go() {\n    q::x();\n}\n",
    )
}

/// `src/c.rs` gains `pub mod q { … }`: `q::x()` in `src/n.rs` stops linking
/// `e`'s `x`.
pub fn rust_path_through_two_globs_converges_as_an_inline_module_comes_to_one_of_them() -> Case {
    rust_two_globs_where_one_may_bring_a_namesake(RUST_C_WITHOUT_Q)
        .write("src/c.rs", RUST_C_WITH_INLINE_Q)
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// And loses it.
pub fn rust_path_through_two_globs_converges_as_an_inline_module_leaves_one_of_them() -> Case {
    rust_two_globs_where_one_may_bring_a_namesake(RUST_C_WITH_INLINE_Q)
        .write("src/c.rs", RUST_C_WITHOUT_Q)
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/c.rs` gains `pub mod q;` beside its file `src/c/q.rs`, which a glob
/// from outside `c` sees only so declared.
pub fn rust_path_through_two_globs_converges_as_a_pub_mod_line_comes_to_one_of_them() -> Case {
    rust_two_globs_where_one_may_bring_a_namesake(RUST_C_WITHOUT_Q)
        .file("src/c/q.rs", RUST_Q_FILE)
        .write("src/c.rs", "pub fn cfn() {}\npub mod q;\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// The same with `e`'s `q` a file, `src/e/q.rs`, that `src/e.rs` declares
/// `pub`: a module of the name the project holds as a file is a namesake
/// too.
pub fn rust_path_through_two_globs_converges_as_an_inline_module_comes_beside_a_namesake_file()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod c;\npub mod e;\npub mod n;\n")
        .file("src/c.rs", RUST_C_WITHOUT_Q)
        .file("src/e.rs", "pub mod q;\n")
        .file("src/e/q.rs", "pub fn x() {}\n")
        .file(
            "src/n.rs",
            "use crate::c::*;\nuse crate::e::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .write("src/c.rs", RUST_C_WITH_INLINE_Q)
        .edge_before("function go", "calls", "function x @src/e/q.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// The same with `e`'s `q` the module `src/k.rs` that `src/e.rs` passes on
/// renamed, by `pub use crate::k as q;`: a module a `use` renames to the
/// name is a namesake too.
pub fn rust_path_through_two_globs_converges_as_an_inline_module_comes_beside_a_renamed_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod c;\npub mod e;\npub mod k;\npub mod n;\n",
        )
        .file("src/c.rs", RUST_C_WITHOUT_Q)
        .file("src/e.rs", "pub use crate::k as q;\n")
        .file("src/k.rs", "pub fn x() {}\n")
        .file(
            "src/n.rs",
            "use crate::c::*;\nuse crate::e::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .write("src/c.rs", RUST_C_WITH_INLINE_Q)
        .edge_before("function go", "calls", "function x @src/k.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/c/sub.rs` globs `crate::e` and, by `use super::*;`, `c`;
/// `src/c/sub/w.rs` calls `q::x()` under its `use super::*;`.
fn rust_glob_of_the_parent_beside_a_namesake(c: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", c)
        .file("src/c/sub.rs", RUST_UNDECLARED_SUB_WITH_PARENT_GLOB)
        .file("src/c/sub/w.rs", RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
}

/// The file `src/c/q.rs` comes, which `src/c.rs` declares no `mod` line
/// for: the glob of `c` brings it in beside `e`'s `q`.
pub fn rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_comes_beside_a_namesake()
-> Case {
    rust_glob_of_the_parent_beside_a_namesake("pub mod sub;\n")
        .write("src/c/q.rs", RUST_Q_FILE)
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// And goes.
pub fn rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_goes_beside_a_namesake()
-> Case {
    rust_glob_of_the_parent_beside_a_namesake("pub mod sub;\n")
        .file("src/c/q.rs", RUST_Q_FILE)
        .remove("src/c/q.rs")
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/c.rs` gains a private inline `mod q { … }`, which the glob of `c`
/// from inside it sees.
pub fn rust_path_below_a_glob_of_the_parent_converges_as_a_private_inline_module_comes_beside_a_namesake()
-> Case {
    rust_glob_of_the_parent_beside_a_namesake("pub mod sub;\n")
        .write("src/c.rs", "pub mod sub;\nmod q {\n    pub fn y() {}\n}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/c/sub2.rs` passes on all of `c` by `pub use super::*;`, and
/// `src/c/sub.rs` globs `crate::c::sub2` beside `crate::e`: the file
/// `src/c/q.rs` that comes reaches `sub` through `sub2`.
pub fn rust_path_through_a_glob_of_a_glob_converges_as_an_undeclared_file_comes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod sub;\npub mod sub2;\n")
        .file("src/c/sub2.rs", "pub use super::*;\n")
        .file(
            "src/c/sub.rs",
            "pub mod w;\nuse crate::e::*;\nuse crate::c::sub2::*;\n",
        )
        .file("src/c/sub/w.rs", RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .write("src/c/q.rs", RUST_Q_FILE)
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// Two levels below the globs: `src/c/sub/w/g.rs` calls `q::x()` under its
/// `use super::*;`, as `w` globs `sub`; the file `src/c/q.rs` goes.
pub fn rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_goes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/q.rs", RUST_Q_FILE)
        .file("src/c/sub.rs", RUST_UNDECLARED_SUB_WITH_PARENT_GLOB)
        .file("src/c/sub/w.rs", "pub mod g;\nuse super::*;\n")
        .file("src/c/sub/w/g.rs", RUST_CALLS_Q_X_UNDER_A_PARENT_GLOB)
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .remove("src/c/q.rs")
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/n.rs` binds `q` by `use crate::c::q;` beside its glob of
/// `crate::e`; `src/c.rs` gains `pub mod q { … }`, which the `use` now
/// binds ahead of the glob's `q`.
pub fn rust_path_beside_a_use_of_a_module_converges_as_the_module_comes_beside_a_globbed_namesake()
-> Case {
    rust_namesake_beside_a_module_of_c(RUST_C_WITHOUT_Q, RUST_N_USES_C_Q_BESIDE_A_GLOB_OF_E)
        .write("src/c.rs", RUST_C_WITH_INLINE_Q)
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/c/sub.rs` binds `q` by `use super::q;` beside its glob of
/// `crate::e`; the file `src/c/q.rs` goes, so the `use` binds nothing and
/// the glob's `q` counts.
pub fn rust_path_beside_a_use_of_the_parents_module_converges_as_its_file_goes_beside_a_globbed_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", RUST_UNDECLARED_BESIDE_NAMESAKE_LIB)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/q.rs", RUST_Q_FILE)
        .file(
            "src/c/sub.rs",
            "use super::q;\nuse crate::e::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .file("src/e.rs", RUST_NAMESAKE_Q_HOLDS_X)
        .remove("src/c/q.rs")
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

// A glob the walk can't follow comes or goes in a module with a glob whose
// path starts from the module's own names (`pub use b::*;` in the inline
// `b::b`): looking up that path's head there meets the new glob, so the
// first glob can't be followed either, and a lookup through the module
// from outside it (`use self::b::b::x;` in a function of `src/lib.rs`)
// falls to name matching. `x` lives in a macro of `b::b` (no node), the
// root's `x` is the namesake. The state the walk follows is pinned: no
// edge to the root's `x`.

const RUST_DEP_MANIFEST_2018: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \
                                      \"2018\"\n\n[dependencies]\nfutures = \"1\"\n";
const RUST_LIB_USES_THROUGH_B_B: &str =
    "fn x() {}\npub fn go() {\n    use self::b::b::x;\n    x();\n}\n";
const RUST_B_B_RELATIVE_GLOB: &str = "pub mod b {\n    pub use b::*;\n}\n";

fn rust_use_through_a_module_with_a_relative_glob(b: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", RUST_LIB_USES_THROUGH_B_B)
        .file("src/b.rs", b)
}

/// `b::b` gains `pub(crate) use futures::*;`, a glob of an outside crate.
pub fn rust_use_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_one()
-> Case {
    rust_use_through_a_module_with_a_relative_glob(RUST_B_B_RELATIVE_GLOB)
        .write(
            "src/b.rs",
            "pub mod b {\n    pub use b::*;\n    pub(crate) use futures::*;\n}\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

/// And loses it.
pub fn rust_use_through_a_module_converges_as_it_loses_an_outside_glob_beside_a_relative_one()
-> Case {
    rust_use_through_a_module_with_a_relative_glob(
        "pub mod b {\n    pub use b::*;\n    pub(crate) use futures::*;\n}\n",
    )
    .write("src/b.rs", RUST_B_B_RELATIVE_GLOB)
    .no_edge_after("function go", "calls", "function x")
}

/// `b::b`, which binds `io` by `use std::io;`, gains `pub(crate) use
/// io::*;`.
pub fn rust_use_through_a_module_converges_as_it_gains_a_std_bound_glob_beside_a_relative_one()
-> Case {
    rust_use_through_a_module_with_a_relative_glob(
        "pub mod b {\n    pub use b::*;\n    use std::io;\n}\n",
    )
    .write(
        "src/b.rs",
        "pub mod b {\n    pub use b::*;\n    use std::io;\n    pub(crate) use io::*;\n}\n",
    )
    .no_edge_before("function go", "calls", "function x")
}

/// `b::b` gains a private `use futures::*;`, which the head of its own
/// `pub use b::*;` still meets.
pub fn rust_use_through_a_module_converges_as_it_gains_a_private_outside_glob_beside_a_relative_one()
-> Case {
    rust_use_through_a_module_with_a_relative_glob(RUST_B_B_RELATIVE_GLOB)
        .write(
            "src/b.rs",
            "pub mod b {\n    pub use b::*;\n    use futures::*;\n}\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

/// `b::b` binds `x` by `pub use b::x;`, whose head is none of `b::b`'s
/// own, and gains `pub(crate) use futures::*;`, which may bring `b` in.
pub fn rust_use_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_use()
-> Case {
    rust_use_through_a_module_with_a_relative_glob("pub mod b {\n    pub use b::x;\n}\n")
        .write(
            "src/b.rs",
            "pub mod b {\n    pub use b::x;\n    pub(crate) use futures::*;\n}\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

// A step past a path's head that names nothing of the project in its
// module, which the module may hold only from outside the project once it
// gains a glob of an outside crate or a standard library `use` of the
// name: `use crate::m::q::x;` in `src/d.rs`, with no `q` in `src/m.rs`
// and a namesake `pub fn x()` at the root. The state the walk follows is
// pinned: no edge to the root's `x`.

const RUST_LIB_DECLARES_M_AND_D: &str = "pub mod m;\npub mod d;\npub fn x() {}\n";
const RUST_D_USES_THROUGH_M_Q: &str = "pub fn go() {\n    use crate::m::q::x;\n    x();\n}\n";

fn rust_use_past_a_step_the_module_lacks(m: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", RUST_LIB_DECLARES_M_AND_D)
        .file("src/d.rs", RUST_D_USES_THROUGH_M_Q)
        .file("src/m.rs", m)
}

/// `src/m.rs` gains `pub(crate) use futures::*;`, which may bring `q` in.
pub fn rust_use_past_a_step_converges_as_its_module_gains_an_outside_glob() -> Case {
    rust_use_past_a_step_the_module_lacks("pub fn other() {}\n")
        .write(
            "src/m.rs",
            "pub fn other() {}\npub(crate) use futures::*;\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

/// `src/m.rs` gains `use std::q;`, which binds the step's name from the
/// standard library.
pub fn rust_use_past_a_step_converges_as_its_module_binds_it_from_std() -> Case {
    rust_use_past_a_step_the_module_lacks("pub fn other() {}\n")
        .write("src/m.rs", "use std::q;\npub fn other() {}\n")
        .no_edge_before("function go", "calls", "function x")
}

/// `src/m.rs` brings `q` in by `pub use crate::c::*;` (`src/c.rs`'s `q`
/// holds no `x`) and gains `pub(crate) use futures::*;`, which may bring
/// another `q` in.
pub fn rust_use_past_a_step_converges_as_its_module_gains_an_outside_glob_beside_a_project_one()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file(
            "src/lib.rs",
            "pub mod m;\npub mod d;\npub mod c;\npub fn x() {}\n",
        )
        .file("src/d.rs", RUST_D_USES_THROUGH_M_Q)
        .file("src/c.rs", "pub mod q {\n    pub fn y() {}\n}\n")
        .file("src/m.rs", "pub use crate::c::*;\n")
        .write(
            "src/m.rs",
            "pub use crate::c::*;\npub(crate) use futures::*;\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

/// A glob written outside the module looks through it too: `src/d.rs`
/// writes `use crate::b::b::*;` and calls `x()`, `src/other/b.rs` holds a
/// namesake `x` in a module named like the glob's last segment, and `b::b`
/// gains `pub(crate) use futures::*;` beside `pub use b::*;`.
pub fn rust_glob_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_one()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", "pub mod b;\npub mod d;\npub mod other;\n")
        .file(
            "src/d.rs",
            "use crate::b::b::*;\npub fn go() {\n    x();\n}\n",
        )
        .file("src/other.rs", "pub mod b;\n")
        .file("src/other/b.rs", "pub fn x() {}\n")
        .file("src/b.rs", RUST_B_B_RELATIVE_GLOB)
        .write(
            "src/b.rs",
            "pub mod b {\n    pub use b::*;\n    pub(crate) use futures::*;\n}\n",
        )
        .no_edge_before("function go", "calls", "function x")
}

/// `src/m.rs` gains `pub use futures::q;`, which binds the step's name from
/// an outside crate.
pub fn rust_use_past_a_step_converges_as_its_module_binds_it_from_an_outside_crate() -> Case {
    rust_use_past_a_step_the_module_lacks("pub fn other() {}\n")
        .write("src/m.rs", "pub use futures::q;\npub fn other() {}\n")
        .no_edge_before("function go", "calls", "function x")
}

// A module that reaches a name of `src/m.rs` through a glob or a `use` of
// its own, written outside `src/m.rs`, while `src/m.rs` holds nothing of
// the name and then gains what only the standard library or an outside
// crate fills: the module's `use q::x;` and its namesake `pub fn x()` at
// the root. The state where `src/m.rs` holds no `q` is pinned: no edge to
// the root's `x`.

const RUST_N_GLOBS_M: &str = "use crate::m::*;\npub fn go() {\n    use q::x;\n    x();\n}\n";
const RUST_W_USES_M_Q: &str = "use crate::m::q;\npub fn go() {\n    use q::x;\n    x();\n}\n";

fn rust_name_reached_through_m(lib: &'static str, path: &'static str, head: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", lib)
        .file(path, head)
        .file("src/m.rs", "pub fn other() {}\n")
}

/// `src/n.rs` globs `src/m.rs` (`use crate::m::*;`), which gains
/// `pub(crate) use futures::*;`.
pub fn rust_glob_of_a_module_converges_as_it_gains_an_outside_glob() -> Case {
    rust_name_reached_through_m(
        "pub mod m;\npub mod n;\npub fn x() {}\n",
        "src/n.rs",
        RUST_N_GLOBS_M,
    )
    .write(
        "src/m.rs",
        "pub fn other() {}\npub(crate) use futures::*;\n",
    )
    .no_edge_before("function go", "calls", "function x")
}

/// `src/n.rs` globs `src/m.rs`, which gains `pub use std::q;`.
pub fn rust_glob_of_a_module_converges_as_it_binds_a_name_from_std() -> Case {
    rust_name_reached_through_m(
        "pub mod m;\npub mod n;\npub fn x() {}\n",
        "src/n.rs",
        RUST_N_GLOBS_M,
    )
    .write("src/m.rs", "pub fn other() {}\npub use std::q;\n")
    .no_edge_before("function go", "calls", "function x")
}

/// `src/w.rs` binds `q` by `use crate::m::q;`, and `src/m.rs` gains
/// `pub(crate) use futures::*;`.
pub fn rust_use_of_a_module_step_converges_as_it_gains_an_outside_glob() -> Case {
    rust_name_reached_through_m(
        "pub mod m;\npub mod w;\npub fn x() {}\n",
        "src/w.rs",
        RUST_W_USES_M_Q,
    )
    .write(
        "src/m.rs",
        "pub fn other() {}\npub(crate) use futures::*;\n",
    )
    .no_edge_before("function go", "calls", "function x")
}

// A module below `src/m.rs` that reaches a name of it through `super::`
// while `src/m.rs` holds nothing of the name and then binds it by a
// private `use` from the standard library or an outside crate:
// `src/m/sub.rs` writes `use super::q::x;`, or `use super::*;` and `use
// q::x;`, and calls `x()` beside a namesake `pub fn x()` at the root. The
// state where `src/m.rs` holds no `q` is pinned: no edge to the root's
// `x`.

fn rust_name_reached_through_the_parent(sub: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", "pub mod m;\npub fn x() {}\n")
        .file("src/m/sub.rs", sub)
        .file("src/m.rs", "pub mod sub;\n")
}

/// `src/m.rs` gains `use std::q;`; `src/m/sub.rs` writes `use
/// super::q::x;`.
pub fn rust_use_through_the_parent_converges_as_it_binds_the_step_from_std() -> Case {
    rust_name_reached_through_the_parent("pub fn go() {\n    use super::q::x;\n    x();\n}\n")
        .write("src/m.rs", "pub mod sub;\nuse std::q;\n")
        .no_edge_before("function go", "calls", "function x")
}

/// `src/m.rs` gains `use futures::q;`; `src/m/sub.rs` globs it by `use
/// super::*;` and writes `use q::x;`.
pub fn rust_glob_of_the_parent_converges_as_it_binds_a_name_from_an_outside_crate() -> Case {
    rust_name_reached_through_the_parent(
        "use super::*;\npub fn go() {\n    use q::x;\n    x();\n}\n",
    )
    .write("src/m.rs", "pub mod sub;\nuse futures::q;\n")
    .no_edge_before("function go", "calls", "function x")
}

// A `use` that binds a module name from the standard library, coming
// beside a glob that brings in the project's module of that name, which it
// shadows: `src/m.rs` globs `crate::c::*` (`src/c.rs`'s `q` holds `x`) and
// gains `use std::q;`. The state the glob's module is walked in is pinned:
// the call links `c::q`'s `x`.

const RUST_C_Q_HOLDS_X: &str = "pub mod q {\n    pub fn x() {}\n}\n";

/// `src/d.rs` writes `use crate::m::q::x;`; `src/m.rs` gains `pub use
/// std::q;`.
pub fn rust_use_past_a_step_converges_as_a_std_use_shadows_a_globbed_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file(
            "src/lib.rs",
            "pub mod m;\npub mod d;\npub mod c;\npub fn x() {}\n",
        )
        .file("src/d.rs", RUST_D_USES_THROUGH_M_Q)
        .file("src/c.rs", RUST_C_Q_HOLDS_X)
        .file("src/m.rs", "pub use crate::c::*;\n")
        .write("src/m.rs", "pub use std::q;\npub use crate::c::*;\n")
        .edge_before("function go", "calls", "function x @src/c.rs")
}

/// `src/m/sub.rs` writes `use super::q::x;`; `src/m.rs`, which globs
/// `crate::c::*` privately, gains `use std::q;`.
pub fn rust_use_through_the_parent_converges_as_a_std_use_shadows_a_globbed_module() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_DEP_MANIFEST_2018)
        .file("src/lib.rs", "pub mod m;\npub mod c;\npub fn x() {}\n")
        .file(
            "src/m/sub.rs",
            "pub fn go() {\n    use super::q::x;\n    x();\n}\n",
        )
        .file("src/c.rs", RUST_C_Q_HOLDS_X)
        .file("src/m.rs", "pub mod sub;\nuse crate::c::*;\n")
        .write("src/m.rs", "pub mod sub;\nuse std::q;\nuse crate::c::*;\n")
        .edge_before("function go", "calls", "function x @src/c.rs")
}

// A glob that comes or goes in a module brings in a module `q`, which a
// module that globs it gets beside its own glob of `crate::e`, whose
// inline `q` holds `y`: with the first glob, two modules `q` stand there
// and `q::y()` links nothing; without it, `e`'s `y`.

const RUST_E_Q_HOLDS_Y: &str = "pub mod q {\n    pub fn y() {}\n}\n";

fn rust_glob_beside_a_readers_namesake() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\n")
        .file("src/e.rs", RUST_E_Q_HOLDS_Y)
        .file("src/p/mod.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/q.rs", "pub fn x() {}\n")
}

/// `src/p/m/mod.rs` gains `use super::*;`, which brings in `p`'s `q`;
/// `src/p/m/c.rs` globs it by `use super::*;`.
pub fn rust_path_below_a_module_converges_as_its_glob_brings_a_namesake_of_a_readers_glob() -> Case
{
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "use super::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// And loses it.
pub fn rust_path_below_a_module_converges_as_its_glob_of_a_readers_namesake_goes() -> Case {
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\nuse super::*;\n")
        .file(
            "src/p/m/c.rs",
            "use super::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\n")
        .no_edge_before("function go", "calls", "function y")
        .edge_after("function go", "calls", "function y @src/e.rs")
}

/// `src/p/m/mod.rs` gains `use crate::p::*;`; `src/p/m/c.rs` globs it by
/// `use crate::p::m::*;`.
pub fn rust_path_below_a_module_converges_as_its_crate_glob_brings_a_namesake_of_a_readers_glob()
-> Case {
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "use crate::p::m::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/p/m/c/g.rs` globs `src/p/m/c.rs`, which globs the module that
/// gains `use super::*;`.
pub fn rust_path_two_below_a_module_converges_as_its_glob_brings_a_namesake_of_a_readers_glob()
-> Case {
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\nuse super::*;\n")
        .file(
            "src/p/m/c/g.rs",
            "use super::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/p/m/mod.rs` gains `pub use super::*;`; `src/o.rs`, outside it,
/// globs it.
pub fn rust_path_outside_a_module_converges_as_its_pub_glob_brings_a_namesake_of_a_readers_glob()
-> Case {
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file(
            "src/o.rs",
            "use crate::p::m::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\npub use super::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// The crate root gains `use crate::util::*;`, which brings in util's
/// `q`; `src/a.rs` globs the root by `use super::*;`.
pub fn rust_path_below_the_root_converges_as_its_glob_brings_a_namesake_of_a_readers_glob() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod a;\npub mod e;\npub mod util;\n")
        .file("src/e.rs", RUST_E_Q_HOLDS_Y)
        .file("src/util/mod.rs", "pub mod q;\n")
        .file("src/util/q.rs", "pub fn x() {}\n")
        .file(
            "src/a.rs",
            "use super::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod util;\n\nuse crate::util::*;\n",
        )
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/p/m/c.rs` globs its parent by `use super::*;` and passes it on by
/// `pub use crate::p::m::*;`; `src/o.rs`, outside it, globs `c`, and
/// `src/p/m/mod.rs` gains `use super::*;`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_a_namesake_a_child_passes_on() -> Case
{
    rust_glob_beside_a_readers_namesake()
        .file("src/p/m/mod.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "use super::*;\npub use crate::p::m::*;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::c::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

// A glob comes or goes in `src/p/m/mod.rs`, below the crate root:
// `use super::*;` brings in `p`'s items and modules, `q` (holding `x`)
// among them. A path below the module, or one that reaches it otherwise,
// finds them through it, or no longer does.

const RUST_P_MOD: &str = "pub mod m;\npub mod q;\npub fn helper() {}\n";
const RUST_M_MOD: &str = "pub mod c;\n";
const RUST_M_MOD_GLOBBED: &str = "pub mod c;\nuse super::*;\n";

fn rust_inner_glob(p_mod: &'static str, m_mod: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\n")
        .file("src/e.rs", RUST_E_Q_HOLDS_Y)
        .file("src/p/mod.rs", p_mod)
        .file("src/p/q.rs", "pub fn x() {}\n")
        .file("src/p/m/mod.rs", m_mod)
}

/// `super::q::x()` in `src/p/m/c.rs` as its parent gains `use super::*;`.
pub fn rust_path_below_a_module_converges_as_it_gains_a_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_module_converges_as_it_loses_its_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file("src/p/m/c.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("function go", "calls", "function x @src/p/q.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `q::x()` under `src/p/m/c.rs`'s own `use super::*;`.
pub fn rust_path_under_a_childs_glob_converges_as_its_parent_gains_a_glob() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file(
            "src/p/m/c.rs",
            "use super::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `q::x()` in `src/p/m/c/g.rs`, under its glob of `c`, which globs the
/// module that loses `use super::*;`.
pub fn rust_path_two_below_a_module_converges_as_it_loses_its_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file("src/p/m/c.rs", "pub mod g;\nuse super::*;\n")
        .file(
            "src/p/m/c/g.rs",
            "use super::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("function go", "calls", "function x @src/p/q.rs")
}

/// The glob is `use crate::p::*;`.
pub fn rust_path_below_a_module_converges_as_it_gains_a_crate_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .write("src/p/m/mod.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// The glob is `use self::s::*;`, of a module `s` that declares its own
/// `q`.
pub fn rust_path_below_a_module_converges_as_it_gains_a_self_glob_of_its_child() -> Case {
    rust_inner_glob(RUST_P_MOD, "pub mod c;\npub mod s;\n")
        .file("src/p/m/s.rs", "pub mod q;\n")
        .file("src/p/m/s/q.rs", "pub fn x() {}\n")
        .file("src/p/m/c.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\npub mod s;\nuse self::s::*;\n",
        )
        .edge_after("function go", "calls", "function x @src/p/m/s/q.rs")
}

/// `super::r::w()`, where `src/p/r.rs` is a module of `p` by its file
/// alone.
pub fn rust_step_below_a_module_converges_as_it_globs_its_parent_with_an_undeclared_file() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/r.rs", "pub fn w() {}\n")
        .file("src/p/m/c.rs", "pub fn go() {\n    super::r::w();\n}\n")
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function w @src/p/r.rs")
}

/// `crate::p::m::helper()` in `src/o.rs`, outside the module: a lookup of a
/// path's last segment sees the module's `pub` glob. The glob it gains is
/// `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_outside_a_module_converges_as_it_gains_a_glob_bringing_an_item() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::p::m::helper();\n}\n")
        .write("src/p/m/mod.rs", "pub mod c;\npub use super::*;\n")
        .edge_after("function go", "calls", "function helper @src/p/mod.rs")
}

/// `let f = super::q::x; f();` in `src/p/m/c.rs`.
pub fn rust_held_path_below_a_module_converges_as_it_gains_a_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file(
            "src/p/m/c.rs",
            "pub fn go() {\n    let f = super::q::x;\n    f();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `super::k::w()` in `src/p/m/c.rs` reaches its own `w` through `p`'s
/// module `k`, which passes it on.
pub fn rust_path_to_its_own_file_below_a_module_converges_as_it_loses_a_glob_of_its_parent() -> Case
{
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file("src/p/k.rs", "pub use crate::p::m::c::w;\n")
        .file(
            "src/p/m/c.rs",
            "pub fn w() {}\n\npub fn go() {\n    super::k::w();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("function go", "calls", "function w @src/p/m/c.rs")
        .no_edge_after("function go", "calls", "function w")
}

/// The module globs `crate::e` already: `super::q::y()`, which reached
/// `e`'s `q`, meets two modules `q`.
pub fn rust_path_below_a_module_converges_as_its_glob_of_its_parent_meets_its_own_namesake() -> Case
{
    rust_inner_glob(RUST_P_MOD, "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub fn go() {\n    super::q::y();\n}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .edge_before("function go", "calls", "function y @src/e.rs")
        .no_edge_after("function go", "calls", "function y")
}

/// The module's own `pub use q::x;` finds `q` through the glob it gains;
/// `src/o.rs` calls `crate::p::m::x()`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_the_head_of_its_use() -> Case {
    rust_inner_glob(RUST_P_MOD, "pub mod c;\npub use q::x;\n")
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::p::m::x();\n}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\npub use q::x;\nuse super::*;\n",
        )
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs`'s `pub use super::q::x;`; `src/o.rs` calls
/// `crate::p::m::c::x()`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_use_its_step() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q::x;\n")
        .file("src/o.rs", "pub fn go() {\n    crate::p::m::c::x();\n}\n")
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs`'s `pub use super::q;`; `src/o.rs` calls
/// `crate::p::m::c::q::x()`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_module_use_its_step() -> Case
{
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs`'s `pub use super::*;` passes on what the module's glob
/// brings in; `src/o.rs` calls `crate::p::m::c::q::x()`.
pub fn rust_path_outside_a_module_converges_as_a_glob_reaches_a_childs_pub_glob() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::*;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// And through `src/p/m/c/g.rs`'s `pub use super::*;` of `c`, which globs
/// its parent privately.
pub fn rust_path_outside_a_module_converges_as_a_glob_reaches_a_grandchilds_pub_glob() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub mod g;\nuse super::*;\n")
        .file("src/p/m/c/g.rs", "pub use super::*;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::g::q::x();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `use super::q::x as z; z();` in `src/p/m/c.rs`.
pub fn rust_renamed_use_below_a_module_converges_as_it_gains_a_glob_of_its_parent() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file(
            "src/p/m/c.rs",
            "use super::q::x as z;\n\npub fn go() {\n    z();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

// A glob that comes or goes in `src/p/m/mod.rs` brings in `p`'s module
// `q`, which a `use` in another module binds through `p::m` beside that
// module's own glob of `crate::e`, whose `q` holds `y`: with the glob the
// `use` binds `p`'s `q` and `q::y()` links nothing; without it, the `use`
// binds nothing and `q::y()` links `e`'s `y`.

/// `src/p/m/c.rs` writes `use super::q;`; the module gains `use
/// super::*;`.
pub fn rust_path_beside_a_use_through_a_module_converges_as_its_glob_brings_the_module() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file(
            "src/p/m/c.rs",
            "use super::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// And loses it.
pub fn rust_path_beside_a_use_through_a_module_converges_as_its_glob_of_the_module_goes() -> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file(
            "src/p/m/c.rs",
            "use super::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .no_edge_before("function go", "calls", "function y")
        .edge_after("function go", "calls", "function y @src/e.rs")
}

/// `src/p/m/c/g.rs` writes `use super::super::q;`.
pub fn rust_path_two_below_beside_a_use_through_a_module_converges_as_its_glob_brings_the_module()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub mod g;\n")
        .file(
            "src/p/m/c/g.rs",
            "use super::super::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/o.rs`, outside the module, writes `use crate::p::m::q;`; the
/// module loses `pub(crate) use super::*;`.
pub fn rust_path_outside_beside_a_use_through_a_module_converges_as_its_crate_glob_goes() -> Case {
    rust_inner_glob(RUST_P_MOD, "pub mod c;\npub(crate) use super::*;\n")
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file(
            "src/o.rs",
            "use crate::p::m::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .no_edge_before("function go", "calls", "function y")
        .edge_after("function go", "calls", "function y @src/e.rs")
}

/// `src/o.rs` writes `use crate::p::m::c::q;`, which `src/p/m/c.rs`
/// passes on by `pub use super::q;`; the module gains `use super::*;`.
pub fn rust_path_outside_beside_a_use_a_child_passes_on_converges_as_its_glob_brings_the_module()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::c::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
}

// The same, where `p` binds `fmt` by `use std::fmt;`, which the lane can't
// follow through `p::m`'s glob of it: the files below `p::m` re-resolve
// whole, and a module outside it that reads what the glob brings in still
// meets the namesakes beside it.

const RUST_P_MOD_WITH_STD: &str = "pub mod m;\npub mod q;\nuse std::fmt;\n";

/// `src/o.rs` writes `use crate::p::m::q;`; the module loses `pub(crate)
/// use super::*;`.
pub fn rust_path_outside_beside_a_use_through_a_module_converges_as_its_crate_glob_of_a_std_user_goes()
-> Case {
    rust_inner_glob(
        RUST_P_MOD_WITH_STD,
        "pub mod c;\npub(crate) use super::*;\n",
    )
    .file("src/p/m/c.rs", "pub fn idle() {}\n")
    .file(
        "src/o.rs",
        "use crate::p::m::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
    )
    .write("src/p/m/mod.rs", RUST_M_MOD)
    .edge_after("function go", "calls", "function y @src/e.rs")
}

/// `src/o.rs` writes `use crate::p::m::c::q;` of `src/p/m/c.rs`'s `pub use
/// super::q;`; the module gains `use super::*;`.
pub fn rust_path_outside_beside_a_use_a_child_passes_on_converges_as_its_glob_of_a_std_user_comes()
-> Case {
    rust_inner_glob(RUST_P_MOD_WITH_STD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::c::q;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/o.rs` globs the module, which gains `pub use super::*;`.
pub fn rust_path_outside_a_module_converges_as_its_pub_glob_of_a_std_user_brings_a_namesake() -> Case
{
    rust_inner_glob(RUST_P_MOD_WITH_STD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file(
            "src/o.rs",
            "use crate::p::m::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", "pub mod c;\npub use super::*;\n")
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `src/o.rs` globs `src/p/m/c.rs`, which passes its parent on by `pub use
/// crate::p::m::*;`; the module gains `use super::*;`.
pub fn rust_path_outside_a_module_converges_as_a_glob_of_a_std_user_brings_a_namesake_a_child_passes_on()
-> Case {
    rust_inner_glob(RUST_P_MOD_WITH_STD, RUST_M_MOD)
        .file("src/p/m/c.rs", "use super::*;\npub use crate::p::m::*;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::c::*;\nuse crate::e::*;\n\npub fn go() {\n    q::y();\n}\n",
        )
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
}

/// `p` passes `e`'s `q` on as `eq` after its `use std::fmt;`; `src/o.rs`
/// calls `crate::p::m::c::eq::y()` through `src/p/m/c.rs`'s `pub use
/// super::eq;`, and the module gains `use super::*;`.
pub fn rust_path_outside_a_module_converges_as_a_glob_of_a_std_user_brings_a_renamed_module() -> Case
{
    rust_inner_glob(
        "pub mod m;\npub mod q;\nuse std::fmt;\npub use crate::e::q as eq;\n",
        RUST_M_MOD,
    )
    .file("src/p/m/c.rs", "pub use super::eq;\n")
    .file(
        "src/o.rs",
        "pub fn go() {\n    crate::p::m::c::eq::y();\n}\n",
    )
    .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("function go", "calls", "function y")
    .edge_after("function go", "calls", "function y @src/e.rs")
}

/// `p` globs its module `k`, which passes on `fmt` by `pub use
/// std::fmt;`, before it passes `e`'s `q` on as `eq`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_a_renamed_module_past_a_std_users_glob()
-> Case {
    rust_inner_glob(
        "pub mod k;\npub mod m;\npub mod q;\nuse crate::p::k::*;\npub use crate::e::q as eq;\n",
        RUST_M_MOD,
    )
    .file("src/p/k.rs", "pub use std::fmt;\n")
    .file("src/p/m/c.rs", "pub use super::eq;\n")
    .file(
        "src/o.rs",
        "pub fn go() {\n    crate::p::m::c::eq::y();\n}\n",
    )
    .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("function go", "calls", "function y")
    .edge_after("function go", "calls", "function y @src/e.rs")
}

// A private glob that comes or goes in `p::m` brings in `p`'s module `q`,
// and another glob in the module or below it reads `q` through it: the
// module's own `use q::*;`, or a child's `use super::q::*;`. A lookup of a
// path's last segment, or of a `use`'s name, reads a module's globs from
// anywhere, so `src/o.rs`, outside the module, finds `q`'s `x` through both
// globs by a path, by a `use`, or by a glob of the child, or no longer
// does. Beside the module's glob of `crate::e`, whose `q` holds an `x` too,
// two modules `q` stand with the glob and `x` links nothing; without it,
// `e`'s `x`.

const RUST_O_GO_CALLS_C_X: &str = "pub fn go() {\n    crate::p::m::c::x();\n}\n";
const RUST_O_GO_USES_C_X: &str = "use crate::p::m::c::x;\n\npub fn go() {\n    x();\n}\n";
const RUST_O_GO_CALLS_M_X: &str = "pub fn go() {\n    crate::p::m::x();\n}\n";
const RUST_O_GO_CALLS_C_Y: &str = "pub fn go() {\n    crate::p::m::c::y();\n}\n";
const RUST_O_GO_CALLS_C_R_W: &str = "pub fn go() {\n    crate::p::m::c::r::w();\n}\n";
const RUST_M_MOD_BESIDE_E: &str = "pub mod c;\nuse crate::e::*;\n";
const RUST_M_MOD_BESIDE_E_GLOBBED: &str = "pub mod c;\nuse crate::e::*;\nuse super::*;\n";
const RUST_C_IDLE: &str = "pub fn cf() {}\n";
const RUST_O_CALLS_M_X: &str = "pub fn go_o() {\n    crate::p::m::x();\n}\n";
const RUST_O_CALLS_C_X: &str = "pub fn go_o() {\n    crate::p::m::c::x();\n}\n";
const RUST_O_USES_C_X: &str = "use crate::p::m::c::x;\n\npub fn go_o() {\n    x();\n}\n";
const RUST_O_GLOBS_C: &str = "use crate::p::m::c::*;\n\npub fn go_o() {\n    x();\n}\n";

/// `p` in `src/p.rs` holds `m` (`src/p/m.rs`, with its child `c`) and `q`,
/// whose `x` `e`'s inline `q` holds a namesake of.
fn rust_glob_through(m: &'static str, c: &'static str, o: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\n")
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/q.rs", "pub fn x() {}\n")
        .file("src/p/m.rs", m)
        .file("src/p/m/c.rs", c)
        .file("src/o.rs", o)
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`, which reads `q` through the
/// glob `src/p/m/mod.rs` gains; `src/o.rs` calls `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_CALLS_C_X)
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`, which reads `q` through the
/// glob `src/p/m/mod.rs` loses; `src/o.rs` calls `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_CALLS_C_X)
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("function go", "calls", "function x @src/p/q.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// The same, read by `use crate::p::m::c::x; x();` in `src/o.rs`, as
/// `src/p/m/mod.rs` gains the glob.
pub fn rust_use_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_USES_C_X)
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .no_edge_before("file:src/o.rs", "imports", "function x")
        .edge_after("file:src/o.rs", "imports", "function x @src/p/q.rs")
}

/// The same, read by `use crate::p::m::c::x; x();` in `src/o.rs`, as
/// `src/p/m/mod.rs` loses the glob.
pub fn rust_use_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_GLOBBED)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_USES_C_X)
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("file:src/o.rs", "imports", "function x @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function x")
}

/// `src/p/m/mod.rs` globs `crate::e` too, whose `q` holds `y`, which
/// `src/o.rs` calls by `crate::p::m::c::y()`: without the glob `c`'s glob
/// reads `e`'s `q`; with it two modules `q` stand and `y` links nothing.
pub fn rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_BESIDE_E)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_CALLS_C_Y)
        .write("src/p/m/mod.rs", RUST_M_MOD_BESIDE_E_GLOBBED)
        .edge_before("function go", "calls", "function y @src/e.rs")
        .no_edge_after("function go", "calls", "function y")
}

/// And as the module loses the glob.
pub fn rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_inner_glob(RUST_P_MOD, RUST_M_MOD_BESIDE_E_GLOBBED)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_CALLS_C_Y)
        .write("src/p/m/mod.rs", RUST_M_MOD_BESIDE_E)
        .no_edge_before("function go", "calls", "function y")
        .edge_after("function go", "calls", "function y @src/e.rs")
}

/// [`rust_inner_glob`]'s tree, where `p`'s `q` declares `r`
/// (`src/p/q/r.rs`, holding `w`), which `src/o.rs` reaches by
/// `crate::p::m::c::r::w()` through `src/p/m/c.rs`'s `pub use super::q::*;`.
fn rust_glob_through_a_module_holding_r(m_mod: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\n")
        .file("src/e.rs", RUST_E_Q_HOLDS_Y)
        .file("src/p/mod.rs", RUST_P_MOD)
        .file("src/p/q.rs", "pub mod r;\npub fn x() {}\n")
        .file("src/p/q/r.rs", "pub fn w() {}\n")
        .file("src/p/m/mod.rs", m_mod)
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/o.rs", RUST_O_GO_CALLS_C_R_W)
}

/// `src/o.rs` calls `crate::p::m::c::r::w()` as `src/p/m/mod.rs` gains the
/// glob.
pub fn rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_a_module_through()
-> Case {
    rust_glob_through_a_module_holding_r(RUST_M_MOD)
        .write("src/p/m/mod.rs", RUST_M_MOD_GLOBBED)
        .no_edge_before("function go", "calls", "function w")
        .edge_after("function go", "calls", "function w @src/p/q/r.rs")
}

/// And as the module loses the glob.
pub fn rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_a_module_through()
-> Case {
    rust_glob_through_a_module_holding_r(RUST_M_MOD_GLOBBED)
        .write("src/p/m/mod.rs", RUST_M_MOD)
        .edge_before("function go", "calls", "function w @src/p/q/r.rs")
        .no_edge_after("function go", "calls", "function w")
}

/// `src/p/m/mod.rs` writes `pub use q::*;`, which reads `q` through the glob it
/// gains; `src/o.rs` calls `crate::p::m::x()`.
pub fn rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_its_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file("src/o.rs", RUST_O_GO_CALLS_M_X)
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\npub use q::*;\nuse super::*;\n",
        )
        .no_edge_before("function go", "calls", "function x")
        .edge_after("function go", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/mod.rs` writes `pub use q::*;`, which reads `q` through the glob it
/// loses; `src/o.rs` calls `crate::p::m::x()`.
pub fn rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_its_pub_glob_reads_through()
-> Case {
    rust_inner_glob(RUST_P_MOD, "pub mod c;\npub use q::*;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub fn idle() {}\n")
        .file("src/o.rs", RUST_O_GO_CALLS_M_X)
        .write("src/p/m/mod.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go", "calls", "function x @src/p/q.rs")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/p/m.rs` writes `pub use q::*;` and gains `use super::*;`; `src/o.rs` calls
/// `crate::p::m::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_its_glob_reads_through() -> Case {
    rust_glob_through("pub mod c;\npub use q::*;\n", RUST_C_IDLE, RUST_O_CALLS_M_X)
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .no_edge_before("function go_o", "calls", "function x")
        .edge_after("function go_o", "calls", "function x @src/p/q.rs")
}

/// `src/p/m.rs` writes `pub use q::*;` beside `use crate::e::*;` and loses `use
/// super::*;`; `src/o.rs` calls `crate::p::m::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_its_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        "pub mod c;\nuse crate::e::*;\npub use q::*;\nuse super::*;\n",
        RUST_C_IDLE,
        RUST_O_CALLS_M_X,
    )
    .write(
        "src/p/m.rs",
        "pub mod c;\nuse crate::e::*;\npub use q::*;\n",
    )
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs` writes `pub use self::q::*;` and loses `use super::*;`; `src/o.rs`
/// calls `crate::p::m::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_its_self_glob_reads_through() -> Case {
    rust_glob_through(
        "pub mod c;\npub use self::q::*;\nuse super::*;\n",
        RUST_C_IDLE,
        RUST_O_CALLS_M_X,
    )
    .write("src/p/m.rs", "pub mod c;\npub use self::q::*;\n")
    .edge_before("function go_o", "calls", "function x @src/p/q.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

/// `src/p/m.rs` writes `pub use self::q::*;` beside `use crate::e::*;` and gains
/// `use super::*;`; `src/o.rs` calls `crate::p::m::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_its_self_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        "pub mod c;\nuse crate::e::*;\npub use self::q::*;\n",
        RUST_C_IDLE,
        RUST_O_CALLS_M_X,
    )
    .write(
        "src/p/m.rs",
        "pub mod c;\nuse crate::e::*;\npub use self::q::*;\nuse super::*;\n",
    )
    .edge_before("function go_o", "calls", "function x @src/e.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

/// `src/p/m.rs` writes `pub use q::*;` and gains `use super::*;`; `src/o.rs`
/// calls `crate::p::m::x()`.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_its_pub_glob_reads_through() -> Case {
    rust_glob_through("pub mod c;\npub use q::*;\n", RUST_C_IDLE, RUST_O_CALLS_M_X)
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .no_edge_before("function go_o", "calls", "function x")
        .edge_after("function go_o", "calls", "function x @src/p/q.rs")
}

/// `src/p/m.rs` writes `pub use q::*;` beside `use crate::e::*;` and loses `use
/// super::*;`; `src/o.rs` calls `crate::p::m::x()`.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_its_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        "pub mod c;\nuse crate::e::*;\npub use q::*;\nuse super::*;\n",
        RUST_C_IDLE,
        RUST_O_CALLS_M_X,
    )
    .write(
        "src/p/m.rs",
        "pub mod c;\nuse crate::e::*;\npub use q::*;\n",
    )
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/e.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` gains `use
/// super::*;`; `src/o.rs` reads `crate::p::m::c::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_glob_reads_through() -> Case {
    rust_glob_through(
        RUST_M_MOD,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` globs `crate::e` and
/// loses `use super::*;`; `src/o.rs` reads `crate::p::m::c::x()`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E_GLOBBED,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/e.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` loses `use
/// super::*;`; `src/o.rs` reads `use crate::p::m::c::x; x();`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_glob_reads_through() -> Case {
    rust_glob_through(
        RUST_M_MOD_GLOBBED,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD)
    .edge_before("file:src/o.rs", "imports", "function x @src/p/q.rs")
    .no_edge_after("file:src/o.rs", "imports", "function x")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` globs `crate::e` and
/// gains `use super::*;`; `src/o.rs` reads `use crate::p::m::c::x; x();`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E_GLOBBED)
    .edge_before("file:src/o.rs", "imports", "function x @src/e.rs")
    .no_edge_after("file:src/o.rs", "imports", "function x")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` loses `use
/// super::*;`; `src/o.rs` reads `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through() -> Case
{
    rust_glob_through(
        RUST_M_MOD_GLOBBED,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD)
    .edge_before("function go_o", "calls", "function x @src/p/q.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` globs `crate::e`
/// and gains `use super::*;`; `src/o.rs` reads `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E_GLOBBED)
    .edge_before("function go_o", "calls", "function x @src/e.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` gains `use
/// super::*;`; `src/o.rs` reads `use crate::p::m::c::x; x();`.
pub fn rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through() -> Case
{
    rust_glob_through(
        RUST_M_MOD,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("file:src/o.rs", "imports", "function x")
    .edge_after("file:src/o.rs", "imports", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` globs `crate::e`
/// and loses `use super::*;`; `src/o.rs` reads `use crate::p::m::c::x; x();`.
pub fn rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E_GLOBBED,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E)
    .no_edge_before("file:src/o.rs", "imports", "function x")
    .edge_after("file:src/o.rs", "imports", "function x @src/e.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` gains `use
/// super::*;`; `src/o.rs` reads `use crate::p::m::c::*; x();`.
pub fn rust_glob_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through() -> Case
{
    rust_glob_through(
        RUST_M_MOD,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_GLOBS_C,
    )
    .write("src/p/m.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs` writes `pub use super::q::*;`; `src/p/m.rs` globs `crate::e`
/// and loses `use super::*;`; `src/o.rs` reads `use crate::p::m::c::*; x();`.
pub fn rust_glob_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E_GLOBBED,
        "pub use super::q::*;\npub fn cf() {}\n",
        RUST_O_GLOBS_C,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/e.rs")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` gains `use
/// super::*;`; `src/o.rs` reads `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through()
-> Case {
    rust_glob_through(
        RUST_M_MOD,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_GLOBBED)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/p/q.rs")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` globs
/// `crate::e` and loses `use super::*;`; `src/o.rs` reads
/// `crate::p::m::c::x()`.
pub fn rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E_GLOBBED,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_CALLS_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E)
    .no_edge_before("function go_o", "calls", "function x")
    .edge_after("function go_o", "calls", "function x @src/e.rs")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` loses `use
/// super::*;`; `src/o.rs` reads `use crate::p::m::c::x; x();`.
pub fn rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through()
-> Case {
    rust_glob_through(
        RUST_M_MOD_GLOBBED,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD)
    .edge_before("file:src/o.rs", "imports", "function x @src/p/q.rs")
    .no_edge_after("file:src/o.rs", "imports", "function x")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` globs
/// `crate::e` and gains `use super::*;`; `src/o.rs` reads `use
/// crate::p::m::c::x; x();`.
pub fn rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_USES_C_X,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E_GLOBBED)
    .edge_before("file:src/o.rs", "imports", "function x @src/e.rs")
    .no_edge_after("file:src/o.rs", "imports", "function x")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` loses `use
/// super::*;`; `src/o.rs` reads `use crate::p::m::c::*; x();`.
pub fn rust_glob_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through()
-> Case {
    rust_glob_through(
        RUST_M_MOD_GLOBBED,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_GLOBS_C,
    )
    .write("src/p/m.rs", RUST_M_MOD)
    .edge_before("function go_o", "calls", "function x @src/p/q.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

/// `src/p/m/c.rs` writes `pub(crate) use super::q::*;`; `src/p/m.rs` globs
/// `crate::e` and gains `use super::*;`; `src/o.rs` reads `use
/// crate::p::m::c::*; x();`.
pub fn rust_glob_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake()
-> Case {
    rust_glob_through(
        RUST_M_MOD_BESIDE_E,
        "pub(crate) use super::q::*;\npub fn cf() {}\n",
        RUST_O_GLOBS_C,
    )
    .write("src/p/m.rs", RUST_M_MOD_BESIDE_E_GLOBBED)
    .edge_before("function go_o", "calls", "function x @src/e.rs")
    .no_edge_after("function go_o", "calls", "function x")
}

// `p`'s module `q` passes on `crate::z` by `pub use crate::z;`, so a path
// through `q` walks on into `z` (`q::z::w()`, `q::z::s::v()` through `z`'s
// file module `s`). A glob that comes or goes and brings `q` in, a `use`
// that binds `q`, or the paths through them, find what `z` holds there, or
// no longer do.

const RUST_P_Q_PASSES_Z: &str = "pub use crate::z;\n";
const RUST_M_PLAIN: &str = "pub mod c;\n";
const RUST_M_GLOBBED: &str = "pub mod c;\nuse super::*;\n";

/// `src/p.rs` holds `m` (with its child `c`) and `q`; `z` holds `w` and its
/// file module `s`, which holds `v`.
fn rust_path_through_a_passed_on_module(
    q: &'static str,
    m: &'static str,
    c: &'static str,
    o: &'static str,
) -> Case {
    rust_path_through_a_passed_on_module_of(q, m, c, o, "pub mod s;\npub fn w() {}\n")
}

/// The same, with `src/z.rs` as `z` gives.
fn rust_path_through_a_passed_on_module_of(
    q: &'static str,
    m: &'static str,
    c: &'static str,
    o: &'static str,
    z: &'static str,
) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file("src/z.rs", z)
        .file("src/z/s.rs", "pub fn v() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/q.rs", q)
        .file("src/p/m.rs", m)
        .file("src/p/m/c.rs", c)
        .file("src/o.rs", o)
}

/// `super::q::z::w()` in `src/p/m/c.rs` as `src/p/m.rs` gains `use
/// super::*;`.
pub fn rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_module_on() -> Case
{
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_PLAIN,
        "pub fn go() {\n    super::q::z::w();\n}\n",
        "pub fn idle() {}\n",
    )
    .write("src/p/m.rs", RUST_M_GLOBBED)
    .no_edge_before("function go", "calls", "function w")
    .edge_after("function go", "calls", "function w @src/z.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_module_converges_as_its_glob_of_a_module_passing_a_module_on_goes() -> Case
{
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_GLOBBED,
        "pub fn go() {\n    super::q::z::w();\n}\n",
        "pub fn idle() {}\n",
    )
    .write("src/p/m.rs", RUST_M_PLAIN)
    .edge_before("function go", "calls", "function w @src/z.rs")
    .no_edge_after("function go", "calls", "function w")
}

/// `super::q::z::s::v()`, into the passed-on module's file module.
pub fn rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_module_tree_on()
-> Case {
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_PLAIN,
        "pub fn go() {\n    super::q::z::s::v();\n}\n",
        "pub fn idle() {}\n",
    )
    .write("src/p/m.rs", RUST_M_GLOBBED)
    .no_edge_before("function go", "calls", "function v")
    .edge_after("function go", "calls", "function v @src/z/s.rs")
}

/// `q` passes `z` on as `zz`: `super::q::zz::w()`.
pub fn rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_renamed_module_on()
-> Case {
    rust_path_through_a_passed_on_module(
        "pub use crate::z as zz;\n",
        RUST_M_PLAIN,
        "pub fn go() {\n    super::q::zz::w();\n}\n",
        "pub fn idle() {}\n",
    )
    .write("src/p/m.rs", RUST_M_GLOBBED)
    .no_edge_before("function go", "calls", "function w")
    .edge_after("function go", "calls", "function w @src/z.rs")
}

/// `z` passes its file module `s` on as `t`, which `q`'s `z` passes on in
/// turn: `super::q::z::t::v()`, as the module loses the glob.
pub fn rust_path_below_a_module_converges_as_its_glob_of_a_module_passing_a_chain_of_modules_on_goes()
-> Case {
    rust_path_through_a_passed_on_module_of(
        RUST_P_Q_PASSES_Z,
        RUST_M_GLOBBED,
        "pub fn go() {\n    super::q::z::t::v();\n}\n",
        "pub fn idle() {}\n",
        "pub mod s;\npub use self::s as t;\npub fn w() {}\n",
    )
    .write("src/p/m.rs", RUST_M_PLAIN)
    .edge_before("function go", "calls", "function v @src/z/s.rs")
    .no_edge_after("function go", "calls", "function v")
}

/// `src/o.rs` calls `crate::p::m::q::z::w()` as `src/p/m.rs` gains `pub use
/// super::*;`.
pub fn rust_path_outside_a_module_converges_as_its_pub_glob_brings_a_module_passing_a_module_on()
-> Case {
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_PLAIN,
        "pub fn idle() {}\n",
        "pub fn go() {\n    crate::p::m::q::z::w();\n}\n",
    )
    .write("src/p/m.rs", "pub mod c;\npub use super::*;\n")
    .no_edge_before("function go", "calls", "function w")
    .edge_after("function go", "calls", "function w @src/z.rs")
}

/// `src/o.rs` calls `crate::p::m::c::q::z::w()` through `src/p/m/c.rs`'s
/// `pub use super::q;`, as `src/p/m.rs` gains `use super::*;`.
pub fn rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_use_of_a_module_passing_a_module_on()
-> Case {
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_PLAIN,
        "pub use super::q;\n",
        "pub fn go() {\n    crate::p::m::c::q::z::w();\n}\n",
    )
    .write("src/p/m.rs", RUST_M_GLOBBED)
    .no_edge_before("function go", "calls", "function w")
    .edge_after("function go", "calls", "function w @src/z.rs")
}

/// `src/o.rs` calls `crate::p::m::c::z::w()` through `src/p/m/c.rs`'s `pub
/// use super::q::*;`, as `src/p/m.rs` loses `use super::*;`.
pub fn rust_path_outside_a_module_converges_as_a_glob_of_a_childs_glob_of_a_module_passing_a_module_on_goes()
-> Case {
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_GLOBBED,
        "pub use super::q::*;\n",
        "pub fn go() {\n    crate::p::m::c::z::w();\n}\n",
    )
    .write("src/p/m.rs", RUST_M_PLAIN)
    .edge_before("function go", "calls", "function w @src/z.rs")
    .no_edge_after("function go", "calls", "function w")
}

/// The crate root gains `pub use crate::p::q as pq;`; `src/o.rs` calls
/// `crate::pq::z::w()`.
pub fn rust_path_converges_as_a_use_binds_a_module_passing_a_module_on() -> Case {
    rust_path_through_a_passed_on_module(
        RUST_P_Q_PASSES_Z,
        RUST_M_PLAIN,
        "pub fn idle() {}\n",
        "pub fn go() {\n    crate::pq::z::w();\n}\n",
    )
    .write(
        "src/lib.rs",
        "pub mod o;\npub mod p;\npub mod z;\npub use crate::p::q as pq;\n",
    )
    .no_edge_before("function go", "calls", "function w")
    .edge_after("function go", "calls", "function w @src/z.rs")
}

// A `use` binds a module (`pub use crate::a as aa;`) and a path walks on
// through it into that module's file modules (`crate::m::aa::r::fr()`,
// `src/a/r.rs`): as the `use` comes or goes, what the path finds there does
// too.

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::m::aa::r::fr()`, through `a` into its file module `r`
/// (`src/a/r.rs`), beside a namesake `fr` in `src/f.rs`.
pub fn rust_path_into_a_bound_modules_file_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::m::aa::r::fr()`, through `a` into its file module `r`
/// (`src/a/r.rs`), beside a namesake `fr` in `src/f.rs`.
pub fn rust_path_into_a_bound_modules_file_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// The same with no other `fr` in the project, as `src/m.rs` gains the `use`.
pub fn rust_path_into_a_bound_modules_file_module_converges_without_a_namesake_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// The same with no other `fr` in the project, as `src/m.rs` loses the `use`.
pub fn rust_path_into_a_bound_modules_file_module_converges_without_a_namesake_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` gains a private `use crate::a as aa;`; its child `src/m/k.rs`
/// calls `super::aa::r::fr()` and `src/o.rs` calls `crate::m::aa::r::fr()`.
/// `go` is outside `src/m.rs` and reads none of its private imports, as
/// Rust keeps them to the module and those inside it: it links `fr` in
/// neither state.
pub fn rust_path_into_a_privately_bound_modules_file_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub mod k;\npub fn keep() {}\n")
        .file("src/m/k.rs", "pub fn gk() {\n    super::aa::r::fr();\n}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write(
            "src/m.rs",
            "pub mod k;\nuse crate::a as aa;\npub fn keep() {}\n",
        )
        .no_edge_before("function gk", "calls", "function fr @src/a/r.rs")
        .edge_after("function gk", "calls", "function fr @src/a/r.rs")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses a private `use crate::a as aa;`; its child `src/m/k.rs`
/// calls `super::aa::r::fr()` and `src/o.rs` calls `crate::m::aa::r::fr()`.
/// `go` is outside `src/m.rs` and reads none of its private imports, as
/// Rust keeps them to the module and those inside it: it links `fr` in
/// neither state.
pub fn rust_path_into_a_privately_bound_modules_file_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file(
            "src/m.rs",
            "pub mod k;\nuse crate::a as aa;\npub fn keep() {}\n",
        )
        .file("src/m/k.rs", "pub fn gk() {\n    super::aa::r::fr();\n}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub mod k;\npub fn keep() {}\n")
        .edge_before("function gk", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function gk", "calls", "function fr @src/a/r.rs")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` gains `pub use crate::a;`; `src/o.rs` calls
/// `crate::m::a::r::fr()`.
pub fn rust_path_into_a_module_a_use_binds_by_its_name_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::a::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a;`; `src/o.rs` calls
/// `crate::m::a::r::fr()`.
pub fn rust_path_into_a_module_a_use_binds_by_its_name_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::a::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// The crate root gains `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::aa::r::fr()`.
pub fn rust_path_into_a_module_the_crate_root_binds_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::aa::r::fr();\n}\n")
        .write(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\npub use crate::a as aa;\n",
        )
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// The crate root loses `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::aa::r::fr()`.
pub fn rust_path_into_a_module_the_crate_root_binds_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\npub use crate::a as aa;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::aa::r::fr();\n}\n")
        .write(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;` over `src/a/mod.rs`; `src/o.rs`
/// calls `crate::m::aa::r::fr()`.
pub fn rust_path_into_a_bound_mod_rs_modules_file_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a/mod.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;` over `src/a/mod.rs`; `src/o.rs`
/// calls `crate::m::aa::r::fr()`.
pub fn rust_path_into_a_bound_mod_rs_modules_file_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a/mod.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::aa::r::fr();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::m::aa::r::s::fr()`, two file modules down (`src/a/r/s.rs`).
pub fn rust_path_two_file_modules_into_a_bound_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub mod s;\n")
        .file("src/a/r/s.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::m::aa::r::s::fr();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function fr @src/a/r/s.rs")
        .edge_after("function go", "calls", "function fr @src/a/r/s.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/o.rs` calls
/// `crate::m::aa::r::s::fr()`, two file modules down (`src/a/r/s.rs`).
pub fn rust_path_two_file_modules_into_a_bound_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub mod s;\n")
        .file("src/a/r/s.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::m::aa::r::s::fr();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function fr @src/a/r/s.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r/s.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/o.rs` reads `use
/// crate::m::aa::r::fr; fr();`.
pub fn rust_use_into_a_bound_modules_file_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "use crate::m::aa::r::fr;\n\npub fn go() {\n    fr();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("file:src/o.rs", "imports", "function fr @src/a/r.rs")
        .edge_after("file:src/o.rs", "imports", "function fr @src/a/r.rs")
        .no_edge_before("function go", "calls", "function fr @src/a/r.rs")
        .edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/o.rs` reads `use
/// crate::m::aa::r::fr; fr();`.
pub fn rust_use_into_a_bound_modules_file_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod f;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "use crate::m::aa::r::fr;\n\npub fn go() {\n    fr();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("file:src/o.rs", "imports", "function fr @src/a/r.rs")
        .no_edge_after("file:src/o.rs", "imports", "function fr @src/a/r.rs")
        .edge_before("function go", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go", "calls", "function fr @src/a/r.rs")
}

/// `src/os.rs` gains `#[cfg(unix)] pub use self::unix as sys;`; `src/o.rs`
/// calls `crate::os::sys::fd::fr()` (`src/os/unix/fd.rs`).
pub fn rust_path_into_a_platform_alias_modules_file_module_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn fr() {}\n")
        .file("src/lib.rs", "pub mod os;\npub mod o;\npub mod f;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::os::sys::fd::fr();\n}\n",
        )
        .file("src/os.rs", "pub mod unix;\n")
        .file("src/os/unix.rs", "pub mod fd;\n")
        .file("src/os/unix/fd.rs", "pub fn fr() {}\n")
        .write(
            "src/os.rs",
            "pub mod unix;\n#[cfg(unix)]\npub use self::unix as sys;\n",
        )
        .no_edge_before("function go", "calls", "function fr @src/os/unix/fd.rs")
        .edge_after("function go", "calls", "function fr @src/os/unix/fd.rs")
}

/// `src/os.rs` loses `#[cfg(unix)] pub use self::unix as sys;`; `src/o.rs`
/// calls `crate::os::sys::fd::fr()` (`src/os/unix/fd.rs`).
pub fn rust_path_into_a_platform_alias_modules_file_module_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn fr() {}\n")
        .file("src/lib.rs", "pub mod os;\npub mod o;\npub mod f;\n")
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::os::sys::fd::fr();\n}\n",
        )
        .file(
            "src/os.rs",
            "pub mod unix;\n#[cfg(unix)]\npub use self::unix as sys;\n",
        )
        .file("src/os/unix.rs", "pub mod fd;\n")
        .file("src/os/unix/fd.rs", "pub fn fr() {}\n")
        .write("src/os.rs", "pub mod unix;\n")
        .edge_before("function go", "calls", "function fr @src/os/unix/fd.rs")
        .no_edge_after("function go", "calls", "function fr @src/os/unix/fd.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;` beside the modules `f` and `zz`;
/// `src/o.rs` calls `crate::m::aa::r::fr()`.
pub fn rust_path_into_a_bound_modules_file_module_converges_beside_other_modules_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub fn keep() {}\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go2", "calls", "function fr @src/a/r.rs")
        .edge_after("function go2", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;` beside the modules `f` and `zz`;
/// `src/o.rs` calls `crate::m::aa::r::fr()`.
pub fn rust_path_into_a_bound_modules_file_module_converges_beside_other_modules_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub fn keep() {}\n")
        .file("src/a/r.rs", "pub fn fr() {}\n")
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go2", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go2", "calls", "function fr @src/a/r.rs")
}

// A path through a module finds what the module's own level gives it
// from anywhere, private `use`s and globs too (`use crate::e::*;`, `use
// crate::e::x;`, `use crate::zz;` walked on as `zz::w`), and a glob written
// inside a module sees all of it. As a `use` that binds such a module, or a
// glob that brings it in, comes or goes, what such a path finds there moves.

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/a.rs` holds the glob `pub
/// use crate::e::*;`, and `src/a/r.rs` and `src/o.rs` call `crate::m::aa::x()`,
/// which finds `e`'s `x` through it. Its glob is `pub`: a path from outside a
/// module reads none of its private imports, as Rust keeps them to the module
/// and those inside it.
pub fn rust_path_reading_a_bound_modules_private_glob_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::*;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::aa::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::aa::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
        .no_edge_before("function go2", "calls", "function x @src/e.rs")
        .edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/a.rs` holds the glob `pub
/// use crate::e::*;`, and `src/a/r.rs` and `src/o.rs` call `crate::m::aa::x()`,
/// which finds `e`'s `x` through it. Its glob is `pub`: a path from outside a
/// module reads none of its private imports, as Rust keeps them to the module
/// and those inside it.
pub fn rust_path_reading_a_bound_modules_private_glob_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::*;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::aa::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::aa::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
        .edge_before("function go2", "calls", "function x @src/e.rs")
        .no_edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/m.rs` gains `pub use crate::a;`; `src/a.rs` holds the glob `pub use
/// crate::e::*;`, read by `crate::m::a::x()` in `src/a/r.rs` and `src/o.rs`.
/// Its glob is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_passed_on_modules_private_glob_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::*;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::a::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::a::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
        .no_edge_before("function go2", "calls", "function x @src/e.rs")
        .edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/m.rs` loses `pub use crate::a;`; `src/a.rs` holds the glob `pub use
/// crate::e::*;`, read by `crate::m::a::x()` in `src/a/r.rs` and `src/o.rs`.
/// Its glob is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_passed_on_modules_private_glob_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::*;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::a::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::a::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
        .edge_before("function go2", "calls", "function x @src/e.rs")
        .no_edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/a.rs` holds the `pub use
/// crate::e::x;`, read by `crate::m::aa::x()`. Its `use` is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_reading_a_bound_modules_private_use_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::x;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::aa::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::aa::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
        .no_edge_before("function go2", "calls", "function x @src/e.rs")
        .edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/a.rs` holds the `pub use
/// crate::e::x;`, read by `crate::m::aa::x()`. Its `use` is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_reading_a_bound_modules_private_use_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\npub use crate::e::x;\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::m::aa::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e;\npub mod f;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file("src/o.rs", "pub fn go2() {\n    crate::m::aa::x();\n}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
        .edge_before("function go2", "calls", "function x @src/e.rs")
        .no_edge_after("function go2", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs` gains `use super::*;`, which brings `a` in; `src/p/a/r.rs`
/// holds the glob `pub use crate::e::*;`, and `src/p/m/k.rs` calls
/// `super::a::r::x()`. Its glob is `pub`: a path from outside a module reads
/// none of its private imports, as Rust keeps them to the module and those
/// inside it.
pub fn rust_path_below_reading_a_brought_modules_file_modules_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod p;\npub mod e;\npub mod f;\n")
        .file("src/p.rs", "pub mod a;\npub mod m;\n")
        .file("src/p/a.rs", "pub mod r;\n")
        .file("src/p/a/r.rs", "pub use crate::e::*;\npub fn keep() {}\n")
        .file("src/p/m.rs", "pub mod k;\npub fn keep() {}\n")
        .file("src/p/m/k.rs", "pub fn go() {\n    super::a::r::x();\n}\n")
        .write(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs` loses `use super::*;`, which brings `a` in; `src/p/a/r.rs`
/// holds the glob `pub use crate::e::*;`, and `src/p/m/k.rs` calls
/// `super::a::r::x()`. Its glob is `pub`: a path from outside a module reads
/// none of its private imports, as Rust keeps them to the module and those
/// inside it.
pub fn rust_path_below_reading_a_brought_modules_file_modules_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod p;\npub mod e;\npub mod f;\n")
        .file("src/p.rs", "pub mod a;\npub mod m;\n")
        .file("src/p/a.rs", "pub mod r;\n")
        .file("src/p/a/r.rs", "pub use crate::e::*;\npub fn keep() {}\n")
        .file(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\npub fn keep() {}\n",
        )
        .file("src/p/m/k.rs", "pub fn go() {\n    super::a::r::x();\n}\n")
        .write("src/p/m.rs", "pub mod k;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a/p/m.rs`, which writes `pub use a::*;`, gains `use crate::*;`, which
/// brings in its ancestor `a`; from inside `a` that glob sees `a`'s private
/// glob `use crate::e::*;`, and `src/a/r.rs` calls `crate::a::p::m::x()`.
pub fn rust_path_reading_a_brought_ancestors_private_glob_through_a_glob_inside_it_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod p;\npub mod r;\nuse crate::e::*;\n")
        .file("src/a/p.rs", "pub mod m;\n")
        .file("src/a/p/m.rs", "pub use a::*;\npub fn keep() {}\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::a::p::m::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e;\npub mod f;\n")
        .write(
            "src/a/p/m.rs",
            "use crate::*;\npub use a::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a/p/m.rs`, which writes `pub use a::*;`, loses `use crate::*;`, which
/// brings in its ancestor `a`; from inside `a` that glob sees `a`'s private
/// glob `use crate::e::*;`, and `src/a/r.rs` calls `crate::a::p::m::x()`.
pub fn rust_path_reading_a_brought_ancestors_private_glob_through_a_glob_inside_it_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod p;\npub mod r;\nuse crate::e::*;\n")
        .file("src/a/p.rs", "pub mod m;\n")
        .file(
            "src/a/p/m.rs",
            "use crate::*;\npub use a::*;\npub fn keep() {}\n",
        )
        .file("src/a/r.rs", "pub fn go() {\n    crate::a::p::m::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e;\npub mod f;\n")
        .write("src/a/p/m.rs", "pub use a::*;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m/mod.rs` gains `use super::*;`, which brings `q` in; its child `c`
/// writes `pub use super::q;`, `q` holds the glob `pub use crate::e::*;`, and
/// `src/o.rs` calls `crate::p::m::c::q::x()`. Its glob is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_reading_the_private_glob_of_a_brought_module_a_child_passes_on_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .file("src/p/q.rs", "pub use crate::e::*;\npub fn keep() {}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m/mod.rs` loses `use super::*;`, which brings `q` in; its child `c`
/// writes `pub use super::q;`, `q` holds the glob `pub use crate::e::*;`, and
/// `src/o.rs` calls `crate::p::m::c::q::x()`. Its glob is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_reading_the_private_glob_of_a_brought_module_a_child_passes_on_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .file("src/p/q.rs", "pub use crate::e::*;\npub fn keep() {}\n")
        .write("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// The same with `q`'s `pub use crate::e::x;`, as `src/p/m/mod.rs` gains the
/// glob. Its `use` is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_the_private_use_of_a_brought_module_a_child_passes_on_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .file("src/p/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// The same with `q`'s `pub use crate::e::x;`, as `src/p/m/mod.rs` loses the
/// glob. Its `use` is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_the_private_use_of_a_brought_module_a_child_passes_on_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go() {\n    crate::p::m::c::q::x();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .file("src/p/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/a.rs` holds the private
/// `use crate::zz;`, and `src/a/r.rs` calls `crate::m::aa::zz::w()`.
pub fn rust_path_walking_a_bound_modules_private_module_use_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\nuse crate::zz;\npub fn keep() {}\n")
        .file(
            "src/a/r.rs",
            "pub fn go() {\n    crate::m::aa::zz::w();\n}\npub fn fr() {}\n",
        )
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function w @src/zz.rs")
        .edge_after("function go", "calls", "function w @src/zz.rs")
        .no_edge_before("function go2", "calls", "function fr @src/a/r.rs")
        .edge_after("function go2", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/a.rs` holds the private
/// `use crate::zz;`, and `src/a/r.rs` calls `crate::m::aa::zz::w()`.
pub fn rust_path_walking_a_bound_modules_private_module_use_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\nuse crate::zz;\npub fn keep() {}\n")
        .file(
            "src/a/r.rs",
            "pub fn go() {\n    crate::m::aa::zz::w();\n}\npub fn fr() {}\n",
        )
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function w @src/zz.rs")
        .no_edge_after("function go", "calls", "function w @src/zz.rs")
        .edge_before("function go2", "calls", "function fr @src/a/r.rs")
        .no_edge_after("function go2", "calls", "function fr @src/a/r.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `a`'s inline module `inner`
/// holds the glob `pub use crate::zz::*;`, and `src/a/r.rs` calls
/// `crate::m::aa::inner::w()`. Its glob is `pub`: a path from outside a module
/// reads none of its private imports, as Rust keeps them to the module and
/// those inside it.
pub fn rust_path_reading_a_bound_modules_inline_private_glob_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/a.rs",
            "pub mod r;\npub mod inner {\n    pub use crate::zz::*;\n}\npub fn keep() {}\n",
        )
        .file(
            "src/a/r.rs",
            "pub fn go() {\n    crate::m::aa::inner::w();\n}\n",
        )
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("function go", "calls", "function w @src/zz.rs")
        .edge_after("function go", "calls", "function w @src/zz.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `a`'s inline module `inner`
/// holds the glob `pub use crate::zz::*;`, and `src/a/r.rs` calls
/// `crate::m::aa::inner::w()`. Its glob is `pub`: a path from outside a module
/// reads none of its private imports, as Rust keeps them to the module and
/// those inside it.
pub fn rust_path_reading_a_bound_modules_inline_private_glob_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/a.rs",
            "pub mod r;\npub mod inner {\n    pub use crate::zz::*;\n}\npub fn keep() {}\n",
        )
        .file(
            "src/a/r.rs",
            "pub fn go() {\n    crate::m::aa::inner::w();\n}\n",
        )
        .file("src/f.rs", "pub fn w() {}\npub fn fr() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod f;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "pub fn go2() {\n    crate::m::aa::r::fr();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go", "calls", "function w @src/zz.rs")
        .no_edge_after("function go", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in; `q` holds
/// `pub(self) use crate::e2::*;`, and `src/p/m/k.rs` calls `super::q::x()`.
pub fn rust_path_below_reading_a_brought_modules_private_glob_converges_as_the_glob_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::q::x();\n}\n")
        .file(
            "src/p/q.rs",
            "pub(self) use crate::e2::*;\npub fn keep() {}\n",
        )
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go_k", "calls", "function x @src/e2.rs")
        .edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` loses `use super::*;`, which brings `q` in; `q` holds
/// `pub(self) use crate::e2::*;`, and `src/p/m/k.rs` calls `super::q::x()`.
pub fn rust_path_below_reading_a_brought_modules_private_glob_converges_as_the_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::q::x();\n}\n")
        .file(
            "src/p/q.rs",
            "pub(self) use crate::e2::*;\npub fn keep() {}\n",
        )
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function x @src/e2.rs")
        .no_edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`, which brings `q` in; `q` holds the
/// `pub use crate::e2::x;`, and `src/p/m/k.rs` calls `super::q::x()`. Its `use`
/// is `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_below_reading_a_brought_modules_private_use_converges_as_the_glob_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::q::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse crate::p::*;\n")
        .no_edge_before("function go_k", "calls", "function x @src/e2.rs")
        .edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`, which brings `q` in; `q` holds the
/// `pub use crate::e2::x;`, and `src/p/m/k.rs` calls `super::q::x()`. Its `use`
/// is `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_below_reading_a_brought_modules_private_use_converges_as_the_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::p::*;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::q::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function x @src/e2.rs")
        .no_edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` gains `use super::q;`, which its child `c` passes on by `pub
/// use super::q;`; `q` holds the `pub use crate::zz;`, and `src/o.rs` calls
/// `crate::p::m::c::q::zz::w()`. Its `use` is `pub`: a path from outside a
/// module reads none of its private imports, as Rust keeps them to the module
/// and those inside it.
pub fn rust_path_walking_the_private_module_use_of_a_bound_module_a_child_passes_on_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod zz;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .no_edge_before("function go_o", "calls", "function w @src/zz.rs")
        .edge_after("function go_o", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` loses `use super::q;`, which its child `c` passes on by `pub
/// use super::q;`; `q` holds the `pub use crate::zz;`, and `src/o.rs` calls
/// `crate::p::m::c::q::zz::w()`. Its `use` is `pub`: a path from outside a
/// module reads none of its private imports, as Rust keeps them to the module
/// and those inside it.
pub fn rust_path_walking_the_private_module_use_of_a_bound_module_a_child_passes_on_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod zz;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_o", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_o", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`, which brings `q` in for its child
/// `c`'s `pub use super::q;`; `q` holds the private `use crate::zz;`, and `q`'s
/// own file module `inq` calls `crate::p::m::c::q::zz::w()`.
pub fn rust_path_inside_a_brought_module_walking_its_private_module_use_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod inq;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`, which brings `q` in for its child
/// `c`'s `pub use super::q;`; `q` holds the private `use crate::zz;`, and `q`'s
/// own file module `inq` calls `crate::p::m::c::q::zz::w()`.
pub fn rust_path_inside_a_brought_module_walking_its_private_module_use_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod inq;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs`, which writes `pub use q as qq;`, gains `use super::*;`, which
/// brings `q` in; `q` holds the `pub use crate::zz;`, and `src/o.rs` calls
/// `crate::p::m::qq::zz::w()`. Its `use` is `pub`: a path from outside a module
/// reads none of its private imports, as Rust keeps them to the module and
/// those inside it.
pub fn rust_path_walking_a_renamed_brought_modules_private_module_use_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod zz;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::p::m::qq::zz::w();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q as qq;\n")
        .file("src/p/q.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub use q as qq;\nuse super::*;\n")
        .no_edge_before("function go_o", "calls", "function w @src/zz.rs")
        .edge_after("function go_o", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs`, which writes `pub use q as qq;`, loses `use super::*;`, which
/// brings `q` in; `q` holds the `pub use crate::zz;`, and `src/o.rs` calls
/// `crate::p::m::qq::zz::w()`. Its `use` is `pub`: a path from outside a module
/// reads none of its private imports, as Rust keeps them to the module and
/// those inside it.
pub fn rust_path_walking_a_renamed_brought_modules_private_module_use_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod zz;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::p::m::qq::zz::w();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q as qq;\nuse super::*;\n")
        .file("src/p/q.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub use q as qq;\n")
        .edge_before("function go_o", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_o", "calls", "function w @src/zz.rs")
}

/// `src/m.rs` gains `pub use crate::a as aa;`; `src/a.rs` holds the `pub use
/// crate::e2::x;`, and `src/o.rs` reads `use crate::m::aa::x; x();`. Its `use`
/// is `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_use_reading_a_bound_modules_private_use_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .file("src/e2.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e2;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "use crate::m::aa::x;\npub fn go_o() {\n    x();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .no_edge_before("file:src/o.rs", "imports", "function x @src/e2.rs")
        .edge_after("file:src/o.rs", "imports", "function x @src/e2.rs")
        .no_edge_before("function go_o", "calls", "function x @src/e2.rs")
        .edge_after("function go_o", "calls", "function x @src/e2.rs")
}

/// `src/m.rs` loses `pub use crate::a as aa;`; `src/a.rs` holds the `pub use
/// crate::e2::x;`, and `src/o.rs` reads `use crate::m::aa::x; x();`. Its `use`
/// is `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_use_reading_a_bound_modules_private_use_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .file("src/e2.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod e2;\npub mod m;\npub mod o;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a as aa;\n")
        .file(
            "src/o.rs",
            "use crate::m::aa::x;\npub fn go_o() {\n    x();\n}\n",
        )
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("file:src/o.rs", "imports", "function x @src/e2.rs")
        .no_edge_after("file:src/o.rs", "imports", "function x @src/e2.rs")
        .edge_before("function go_o", "calls", "function x @src/e2.rs")
        .no_edge_after("function go_o", "calls", "function x @src/e2.rs")
}

/// `src/m.rs` gains `pub use crate::a;`; `src/a.rs` holds the private `use
/// crate::e2::{x, y};`, and `src/a/r.rs` reads `use crate::m::a::x; x();`.
pub fn rust_use_inside_reading_a_passed_on_modules_private_group_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\nuse crate::e2::{x, y};\n")
        .file(
            "src/a/r.rs",
            "use crate::m::a::x;\npub fn go_r() {\n    x();\n}\n",
        )
        .file("src/e2.rs", "pub fn x() {}\npub fn y() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e2;\npub mod m;\n")
        .file("src/m.rs", "pub fn keep() {}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .no_edge_before("file:src/a/r.rs", "imports", "function x @src/e2.rs")
        .edge_after("file:src/a/r.rs", "imports", "function x @src/e2.rs")
        .no_edge_before("function go_r", "calls", "function x @src/e2.rs")
        .edge_after("function go_r", "calls", "function x @src/e2.rs")
}

/// `src/m.rs` loses `pub use crate::a;`; `src/a.rs` holds the private `use
/// crate::e2::{x, y};`, and `src/a/r.rs` reads `use crate::m::a::x; x();`.
pub fn rust_use_inside_reading_a_passed_on_modules_private_group_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\nuse crate::e2::{x, y};\n")
        .file(
            "src/a/r.rs",
            "use crate::m::a::x;\npub fn go_r() {\n    x();\n}\n",
        )
        .file("src/e2.rs", "pub fn x() {}\npub fn y() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e2;\npub mod m;\n")
        .file("src/m.rs", "pub fn keep() {}\npub use crate::a;\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("file:src/a/r.rs", "imports", "function x @src/e2.rs")
        .no_edge_after("file:src/a/r.rs", "imports", "function x @src/e2.rs")
        .edge_before("function go_r", "calls", "function x @src/e2.rs")
        .no_edge_after("function go_r", "calls", "function x @src/e2.rs")
}

/// `src/m.rs` gains `pub use super::a as aa;`; `src/a.rs` holds the `pub use
/// crate::zz;`, and `src/o.rs` calls `crate::m::aa::zz::w()`. Its `use` is
/// `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_walking_a_super_bound_modules_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::m::aa::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\npub use super::a as aa;\n")
        .no_edge_before("function go_o", "calls", "function w @src/zz.rs")
        .edge_after("function go_o", "calls", "function w @src/zz.rs")
}

/// `src/m.rs` loses `pub use super::a as aa;`; `src/a.rs` holds the `pub use
/// crate::zz;`, and `src/o.rs` calls `crate::m::aa::zz::w()`. Its `use` is
/// `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_walking_a_super_bound_modules_private_module_use_converges_as_the_use_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::zz;\npub fn keep() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod m;\npub mod o;\npub mod zz;\n",
        )
        .file("src/m.rs", "pub fn keep() {}\npub use super::a as aa;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::m::aa::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/m.rs", "pub fn keep() {}\n")
        .edge_before("function go_o", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_o", "calls", "function w @src/zz.rs")
}

// Two shapes beside them that converge already: a glob of the ancestor's
// `pub` glob, and a child's `pub` glob of the brought module, which from
// outside it sees only what the module passes on.

/// `src/a/p/m.rs`, which writes `pub use a::*;`, gains `use crate::*;`, which
/// brings in its ancestor `a`, whose glob `pub use crate::e::*;` passes `x` on;
/// `src/a/r.rs` calls `crate::a::p::m::x()`.
pub fn rust_path_reading_a_brought_ancestors_pub_glob_through_a_glob_inside_it_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod p;\npub mod r;\npub use crate::e::*;\n")
        .file("src/a/p.rs", "pub mod m;\n")
        .file("src/a/p/m.rs", "pub use a::*;\npub fn keep() {}\n")
        .file("src/a/r.rs", "pub fn go() {\n    crate::a::p::m::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e;\npub mod f;\n")
        .write(
            "src/a/p/m.rs",
            "use crate::*;\npub use a::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a/p/m.rs`, which writes `pub use a::*;`, loses `use crate::*;`, which
/// brings in its ancestor `a`, whose glob `pub use crate::e::*;` passes `x` on;
/// `src/a/r.rs` calls `crate::a::p::m::x()`.
pub fn rust_path_reading_a_brought_ancestors_pub_glob_through_a_glob_inside_it_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod p;\npub mod r;\npub use crate::e::*;\n")
        .file("src/a/p.rs", "pub mod m;\n")
        .file(
            "src/a/p/m.rs",
            "use crate::*;\npub use a::*;\npub fn keep() {}\n",
        )
        .file("src/a/r.rs", "pub fn go() {\n    crate::a::p::m::x();\n}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod e;\npub mod f;\n")
        .write("src/a/p/m.rs", "pub use a::*;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m/mod.rs` gains `use super::*;`, which brings `q` in; its child `c`
/// writes `pub use super::q::*;`, which from outside `q` sees only what `q`
/// passes on, not its private glob `use crate::e::*;`: `crate::p::m::c::x()`
/// in `src/o.rs` links `x` in neither state.
pub fn rust_path_through_a_childs_pub_glob_of_a_brought_modules_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::p::m::c::x();\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .file("src/p/q.rs", "use crate::e::*;\npub fn keep() {}\n")
        .write(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .no_edge_before("function go", "calls", "function x")
        .no_edge_after("function go", "calls", "function x")
}

/// `src/p/m/mod.rs` loses `use super::*;`, which brings `q` in; its child `c`
/// writes `pub use super::q::*;`, which from outside `q` sees only what `q`
/// passes on, not its private glob `use crate::e::*;`: `crate::p::m::c::x()`
/// in `src/o.rs` links `x` in neither state.
pub fn rust_path_through_a_childs_pub_glob_of_a_brought_modules_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod p;\npub mod e;\npub mod f;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::p::m::c::x();\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\n")
        .file(
            "src/p/m/mod.rs",
            "pub mod c;\nuse super::*;\npub fn keep() {}\n",
        )
        .file("src/p/q.rs", "use crate::e::*;\npub fn keep() {}\n")
        .write("src/p/m/mod.rs", "pub mod c;\npub fn keep() {}\n")
        .no_edge_before("function go", "calls", "function x")
        .no_edge_after("function go", "calls", "function x")
}

// What a path finds below a module a glob brings in, through the private
// `use` of a module a `use` of the glob's module binds, and through a
// `pub` glob or a `pub use` that passes a module on in a file below it.

/// `src/p/m.rs` gains `use crate::e::*;`, whose `pub use crate::p::q as qq;` it
/// brings in; `q` holds the `pub use crate::e2::x;`, and `src/p/m/k.rs` calls
/// `super::qq::x()`. Its `use` is `pub`: a path from outside a module reads
/// none of its private imports, as Rust keeps them to the module and those
/// inside it.
pub fn rust_path_below_reading_the_private_use_of_a_module_a_glob_brings_by_a_use_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::p::q as qq;\n")
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::qq::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse crate::e::*;\n")
        .no_edge_before("function go_k", "calls", "function x @src/e2.rs")
        .edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` loses `use crate::e::*;`, whose `pub use crate::p::q as qq;` it
/// brings in; `q` holds the `pub use crate::e2::x;`, and `src/p/m/k.rs` calls
/// `super::qq::x()`. Its `use` is `pub`: a path from outside a module reads
/// none of its private imports, as Rust keeps them to the module and those
/// inside it.
pub fn rust_path_below_reading_the_private_use_of_a_module_a_glob_brings_by_a_use_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::p::q as qq;\n")
        .file("src/e2.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod e2;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::e::*;\n")
        .file("src/p/m/k.rs", "pub fn go_k() {\n    super::qq::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e2::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function x @src/e2.rs")
        .no_edge_after("function go_k", "calls", "function x @src/e2.rs")
}

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in; `q`'s file module
/// `s` writes `pub use crate::e::*;`, `e` passes on `crate::z`, and
/// `src/p/m/k.rs` calls `super::q::s::z::w()`.
pub fn rust_path_below_through_a_pub_glob_below_a_brought_module_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::z;\n")
        .file("src/lib.rs", "pub mod e;\npub mod p;\npub mod z;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::s::z::w();\n}\n",
        )
        .file("src/p/q.rs", "pub mod s;\n")
        .file("src/p/q/s.rs", "pub use crate::e::*;\n")
        .file("src/z.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/z.rs")
        .edge_after("function go_k", "calls", "function w @src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`, which brings `q` in; `q`'s file module
/// `s` writes `pub use crate::e::*;`, `e` passes on `crate::z`, and
/// `src/p/m/k.rs` calls `super::q::s::z::w()`.
pub fn rust_path_below_through_a_pub_glob_below_a_brought_module_converges_as_the_glob_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::z;\n")
        .file("src/lib.rs", "pub mod e;\npub mod p;\npub mod z;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::s::z::w();\n}\n",
        )
        .file("src/p/q.rs", "pub mod s;\n")
        .file("src/p/q/s.rs", "pub use crate::e::*;\n")
        .file("src/z.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @src/z.rs")
        .no_edge_after("function go_k", "calls", "function w @src/z.rs")
}

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in; `q`'s file module
/// `s` writes `pub use crate::z;`, and `src/p/m/k.rs` calls
/// `super::q::s::z::w()`.
pub fn rust_path_below_through_a_pub_use_below_a_brought_module_converges_as_the_glob_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod z;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::s::z::w();\n}\n",
        )
        .file("src/p/q.rs", "pub mod s;\n")
        .file("src/p/q/s.rs", "pub use crate::z;\n")
        .file("src/z.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/z.rs")
        .edge_after("function go_k", "calls", "function w @src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`, which brings `q` in; `q`'s file module
/// `s` writes `pub use crate::z;`, and `src/p/m/k.rs` calls
/// `super::q::s::z::w()`.
pub fn rust_path_below_through_a_pub_use_below_a_brought_module_converges_as_the_glob_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod z;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::s::z::w();\n}\n",
        )
        .file("src/p/q.rs", "pub mod s;\n")
        .file("src/p/q/s.rs", "pub use crate::z;\n")
        .file("src/z.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @src/z.rs")
        .no_edge_after("function go_k", "calls", "function w @src/z.rs")
}

// A name no walk finds may link to the file of a module of its name, by
// the Rust framework resolver's module convention (`z()` to `src/z.rs`).
// As a `use`, a glob or a function makes the walk find `z`, or no longer,
// the edge moves between that file and the item.

/// `src/p/m.rs` gains `pub use super::*;`; `use crate::p::m::z; z();` in
/// `src/o.rs`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_pub_glob_of_its_name_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q::*;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub use q::*;\npub use super::*;\n")
        .edge_before("function go", "calls", "file:src/z.rs")
        .no_edge_after("function go", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "function z @src/p/q.rs")
        .edge_after("function go", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `pub use super::q::z;`; `src/o.rs` reads `use
/// crate::p::m::z; z();`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_use_of_its_name_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn mf() {}\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub fn mf() {}\npub use super::q::z;\n")
        .edge_before("function go", "calls", "file:src/z.rs")
        .no_edge_after("function go", "calls", "file:src/z.rs")
        .no_edge_before("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "function z @src/p/q.rs")
        .edge_after("function go", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`; `use crate::p::m::z; z();` in
/// `src/o.rs`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_glob_of_its_name_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q::*;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub use q::*;\nuse super::*;\n")
        .edge_before("function go", "calls", "file:src/z.rs")
        .no_edge_after("function go", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "function z @src/p/q.rs")
        .edge_after("function go", "calls", "function z @src/p/q.rs")
}

/// `src/p.rs` loses `pub fn z() {}`; `src/o.rs` calls `z()`, which the crate
/// root's `src/z.rs` is named like.
pub fn rust_bare_call_linked_to_a_module_file_converges_as_a_function_of_its_name_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file("src/o.rs", "pub fn go() {\n    z();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\npub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p.rs", "pub fn pf() {}\n")
        .edge_before("function go", "calls", "file:src/z.rs")
        .no_edge_after("function go", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `{ use crate::p::m::c::ci::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s inline module `ci`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_an_inline_childs_crate_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::ci::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub(crate) use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::c::ci::*; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub(crate)
/// use super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub(crate) use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::*;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_s", "calls", "file:src/z.rs")
        .no_edge_after("function go_s", "calls", "file:src/z.rs")
        .no_edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .edge_after("function go_s", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `{ use crate::p::m::c::ci::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::ci::z; z(); }\n}\n",
        )
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `use crate::p::m::c::ci::*; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::*;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .edge_before("function go_s", "calls", "file:src/z.rs")
        .no_edge_after("function go_s", "calls", "file:src/z.rs")
        .no_edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .edge_after("function go_s", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::c::ci::z; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::z;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_s", "calls", "file:src/z.rs")
        .no_edge_after("function go_s", "calls", "file:src/z.rs")
        .no_edge_before("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .edge_after("function go_s", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `use crate::p::m::c::z; z();` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go_i", "calls", "file:src/z.rs")
        .no_edge_after("function go_i", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .edge_after("function go_i", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/p/s.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_of_its_parent_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "pub fn go_s() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .edge_before("function go_s", "calls", "file:src/z.rs")
        .no_edge_after("function go_s", "calls", "file:src/z.rs")
        .no_edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .edge_after("function go_s", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `use crate::p::m::c::z; z();` in
/// `src/z/y/w.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::c::z;\npub fn go_w() {\n    z();\n}\n",
        )
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::c::z; z();` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_i", "calls", "file:src/z.rs")
        .no_edge_after("function go_i", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .edge_after("function go_i", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `{ use crate::p::m::c::g::z; z(); }`
/// in `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::c::g::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/p/s.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_of_its_parent_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::g::z;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_s", "calls", "file:src/z.rs")
        .no_edge_after("function go_s", "calls", "file:src/z.rs")
        .no_edge_before("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .edge_after("function go_s", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::g::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go_i", "calls", "file:src/z.rs")
        .no_edge_after("function go_i", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .edge_after("function go_i", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::c::g::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/z/y/w.rs` reads `z` through `c`'s child `g`'s glob `use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_a_deep_module_through_a_grandchilds_private_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::c::g::z;\npub fn go_w() {\n    z();\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`,
/// which holds a `z`, beside the crate root's module `src/z.rs`. Where that
/// walk finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`,
/// which holds a `z`, beside the crate root's module `src/z.rs`. Where that
/// walk finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes_2()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::z; z();` in `src/o.rs`
/// reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`, which
/// holds a `z`, beside the crate root's module `src/z.rs`. Where that walk
/// finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `pub mod z; use crate::p::m::z; z();` in
/// `src/lib.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_the_crate_root_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\nuse crate::p::m::z;\npub fn go_root() {\n    z();\n}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n")
        .edge_before("function go_root", "calls", "file:src/z.rs")
        .no_edge_after("function go_root", "calls", "file:src/z.rs")
        .no_edge_before("file:src/lib.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/lib.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go_root", "calls", "function z @src/p/q.rs")
        .edge_after("function go_root", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\npub use q::*;\nuse crate::p::*;\n",
        )
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `use crate::p::m::*; z();` in
/// `src/z/y/w.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which
/// holds a `z`, beside the crate root's module `src/z.rs`. Where that walk
/// finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_deep_module_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::*;\npub fn go_w() {\n    z();\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .edge_before("function go_w", "calls", "file:src/z.rs")
        .no_edge_after("function go_w", "calls", "file:src/z.rs")
        .no_edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .edge_after("function go_w", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod c;\npub use q::*;\nuse crate::p::*;\n",
        )
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::q;\n")
        .edge_before("function go_o", "calls", "file:src/z.rs")
        .no_edge_after("function go_o", "calls", "file:src/z.rs")
        .no_edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .edge_after("function go_o", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds a
/// `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_glob_of_its_parent_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` gains `use super::q;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds a
/// `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_use_of_q_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::q;\n")
        .edge_before("function go_b", "calls", "file:src/z.rs")
        .no_edge_after("function go_b", "calls", "file:src/z.rs")
        .no_edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .edge_after("function go_b", "calls", "function z @src/p/q.rs")
}

// The same shapes in the other direction, where the edge leaves the item
// for the module's file and the sync re-resolves it already.

/// `src/p/m.rs` loses `pub use super::*;`; `use crate::p::m::z; z();` in
/// `src/o.rs`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_pub_glob_of_its_name_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q::*;\npub use super::*;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub use q::*;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "file:src/z.rs")
        .edge_after("function go", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `pub use super::q::z;`; `src/o.rs` reads `use
/// crate::p::m::z; z();`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_use_of_its_name_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn mf() {}\npub use super::q::z;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub fn mf() {}\n")
        .edge_before("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "file:src/z.rs")
        .edge_after("function go", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`; `use crate::p::m::z; z();` in
/// `src/o.rs`.
pub fn rust_use_linked_to_a_module_file_converges_as_a_glob_of_its_name_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub use q::*;\nuse super::*;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub use q::*;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "file:src/z.rs")
        .edge_after("function go", "calls", "file:src/z.rs")
}

/// `src/p.rs` gains `pub fn z() {}`; `src/o.rs` calls `z()`, which the crate
/// root's `src/z.rs` is named like.
pub fn rust_bare_call_linked_to_a_module_file_converges_as_a_function_of_its_name_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file("src/o.rs", "pub fn go() {\n    z();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/p.rs", "pub fn pf() {}\npub fn z() {}\n")
        .no_edge_before("function go", "calls", "file:src/z.rs")
        .edge_after("function go", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `{ use crate::p::m::c::ci::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s inline module `ci`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_an_inline_childs_crate_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::ci::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub(crate) use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::c::ci::*; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub(crate)
/// use super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub(crate) use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::*;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "file:src/z.rs")
        .edge_after("function go_s", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `{ use crate::p::m::c::ci::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::ci::z; z(); }\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `use crate::p::m::c::ci::*; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::q;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::*;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "file:src/z.rs")
        .edge_after("function go_s", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::c::ci::z; z();` in
/// `src/p/s.rs` reads `z` through `c`'s inline module `ci`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file(
            "src/p/m/c.rs",
            "pub mod ci {\n    pub use super::super::q::*;\n}\npub fn cf() {}\n",
        )
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::ci::z;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "file:src/z.rs")
        .edge_after("function go_s", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `use crate::p::m::c::z; z();` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "file:src/z.rs")
        .edge_after("function go_i", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/p/s.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_of_its_parent_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "pub fn go_s() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "file:src/z.rs")
        .edge_after("function go_s", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `{ use crate::p::m::c::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::z; z(); }\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `use crate::p::m::c::z; z();` in
/// `src/z/y/w.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;`
/// of `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::c::z;\npub fn go_w() {\n    z();\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::c::z; z();` in
/// `src/o.rs` reads `z` through `m`'s child `c`'s glob `pub use super::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub use super::q::*;\npub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "file:src/z.rs")
        .edge_after("function go_i", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `{ use crate::p::m::c::g::z; z(); }`
/// in `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::c::g::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::q;\n",
        )
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/p/s.rs` reads `z` through `c`'s child `g`'s glob `pub(crate) use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_of_its_parent_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub(crate) use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file(
            "src/p/s.rs",
            "use crate::p::m::c::g::z;\npub fn go_s() {\n    z();\n}\n",
        )
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/p/s.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_s", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_s", "calls", "file:src/z.rs")
        .edge_after("function go_s", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::c::g::z; z(); }` in
/// `src/z/y/w.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_deep_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "pub fn go_w() {\n    { use crate::p::m::c::g::z; z(); }\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_an_inline_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n")
        .file("src/o.rs", "pub mod inner {\n    use crate::p::m::c::g::z;\n    pub fn go_i() {\n        z();\n    }\n}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_i", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_i", "calls", "file:src/z.rs")
        .edge_after("function go_i", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/o.rs` reads `z` through `c`'s child `g`'s glob `pub use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::c::g::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::e::*;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `use crate::p::m::c::g::z; z();` in
/// `src/z/y/w.rs` reads `z` through `c`'s child `g`'s glob `use
/// super::super::q::*;` of `q`, which holds a `z`, beside the crate root's
/// module `src/z.rs`. Where that walk finds nothing, the call links to the file
/// `src/z.rs` by the Rust module fallback, else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_use_from_a_deep_module_through_a_grandchilds_private_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub mod g;\npub fn cf() {}\n")
        .file("src/p/m/c/g.rs", "pub use super::super::q::*;\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::c::g::z;\npub fn go_w() {\n    z();\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/z/y/w.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`,
/// which holds a `z`, beside the crate root's module `src/z.rs`. Where that
/// walk finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`,
/// which holds a `z`, beside the crate root's module `src/z.rs`. Where that
/// walk finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes_2()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::z; z();` in `src/o.rs`
/// reads `z` through `m`'s glob `pub(crate) use self::q::*;` of `q`, which
/// holds a `z`, beside the crate root's module `src/z.rs`. Where that walk
/// finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "use crate::p::m::z;\npub fn go_o() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n",
        )
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `pub mod z; use crate::p::m::z; z();` in
/// `src/lib.rs` reads `z` through `m`'s glob `pub(crate) use self::q::*;` of
/// `q`, which holds a `z`, beside the crate root's module `src/z.rs`. Where
/// that walk finds nothing, the call links to the file `src/z.rs` by the Rust
/// module fallback, else to `q`'s `z`.
pub fn rust_module_fallback_use_from_the_crate_root_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod o;\npub mod p;\npub mod z;\nuse crate::p::m::z;\npub fn go_root() {\n    z();\n}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub(crate) use self::q::*;\n")
        .edge_before("file:src/lib.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/lib.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go_root", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_root", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_root", "calls", "file:src/z.rs")
        .edge_after("function go_root", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\npub use q::*;\nuse crate::p::*;\n",
        )
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `use crate::p::m::*; z();` in
/// `src/z/y/w.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which
/// holds a `z`, beside the crate root's module `src/z.rs`. Where that walk
/// finds nothing, the call links to the file `src/z.rs` by the Rust module
/// fallback, else to `q`'s `z`.
pub fn rust_module_fallback_glob_from_a_deep_module_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file(
            "src/z/y/w.rs",
            "use crate::p::m::*;\npub fn go_w() {\n    z();\n}\n",
        )
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_w", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_w", "calls", "file:src/z.rs")
        .edge_after("function go_w", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use crate::p::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file(
            "src/p/m.rs",
            "pub mod c;\npub use q::*;\nuse crate::p::*;\n",
        )
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds
/// a `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
pub fn rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::q;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_o", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_o", "calls", "file:src/z.rs")
        .edge_after("function go_o", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::*;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds a
/// `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_glob_of_its_parent_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

/// `src/p/m.rs` loses `use super::q;`. `{ use crate::p::m::z; z(); }` in
/// `src/o.rs` reads `z` through `m`'s glob `pub use q::*;` of `q`, which holds a
/// `z`, beside the crate root's module `src/z.rs`. Where that walk finds
/// nothing, the call links to the file `src/z.rs` by the Rust module fallback,
/// else to `q`'s `z`.
/// Its glob is `pub`: a path from outside a module reads none of its
/// private imports, as Rust keeps them to the module and those inside it.
pub fn rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_use_of_q_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod o;\npub mod p;\npub mod z;\npub mod f;\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_b() {\n    { use crate::p::m::z; z(); }\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\npub mod s;\n")
        .file("src/p/m.rs", "pub mod c;\npub use q::*;\nuse super::q;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file("src/p/q.rs", "pub fn x() {}\npub fn z() {}\n")
        .file("src/p/s.rs", "pub fn sf() {}\n")
        .file("src/z.rs", "pub mod y;\n")
        .file("src/z/y.rs", "pub mod w;\n")
        .file("src/z/y/w.rs", "pub fn wf() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub use q::*;\n")
        .edge_before("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go_b", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go_b", "calls", "file:src/z.rs")
        .edge_after("function go_b", "calls", "file:src/z.rs")
}

// The module convention's file edge for a module's `mod.rs` and for a
// workspace member crate's root.

/// `src/p/m.rs` gains `pub use super::q::z;`; `src/o.rs` reads `use
/// crate::p::m::z; z();`, which the crate root's `src/z/mod.rs` is named like.
pub fn rust_use_linked_to_a_mod_rs_module_file_converges_as_a_use_of_its_name_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn mf() {}\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z/mod.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub fn mf() {}\npub use super::q::z;\n")
        .edge_before("function go", "calls", "file:src/z/mod.rs")
        .no_edge_after("function go", "calls", "file:src/z/mod.rs")
        .no_edge_before("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "function z @src/p/q.rs")
        .edge_after("function go", "calls", "function z @src/p/q.rs")
}

/// `src/p/m.rs` loses `pub use super::q::z;`; `src/o.rs` reads `use
/// crate::p::m::z; z();`, which the crate root's `src/z/mod.rs` is named like.
pub fn rust_use_linked_to_a_mod_rs_module_file_converges_as_a_use_of_its_name_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\npub mod z;\n")
        .file(
            "src/o.rs",
            "use crate::p::m::z;\n\npub fn go() {\n    z();\n}\n",
        )
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn mf() {}\npub use super::q::z;\n")
        .file("src/p/q.rs", "pub fn z() {}\n")
        .file("src/z/mod.rs", "pub fn zf() {}\n")
        .write("src/p/m.rs", "pub fn mf() {}\n")
        .edge_before("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/p/m.rs", "imports", "function z @src/p/q.rs")
        .edge_before("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .no_edge_after("file:src/o.rs", "imports", "function z @src/p/q.rs")
        .edge_before("function go", "calls", "function z @src/p/q.rs")
        .no_edge_after("function go", "calls", "function z @src/p/q.rs")
        .no_edge_before("function go", "calls", "file:src/z/mod.rs")
        .edge_after("function go", "calls", "file:src/z/mod.rs")
}

/// `src/p.rs` gains `pub fn z() {}`; `src/o.rs` calls `z()`, which the
/// workspace member crate `z` (`z/src/lib.rs`) is named like.
pub fn rust_bare_call_linked_to_a_workspace_crate_root_converges_as_a_function_of_its_name_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"z\"]\n")
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub fn go() {\n    z();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .file("z/Cargo.toml", "[package]\nname = \"z\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
        .file("z/src/lib.rs", "pub fn zf() {}\n")
        .write("src/p.rs", "pub fn pf() {}\npub fn z() {}\n")
        .no_edge_before("function go", "calls", "file:z/src/lib.rs")
        .edge_after("function go", "calls", "file:z/src/lib.rs")
}

/// `src/p.rs` loses `pub fn z() {}`; `src/o.rs` calls `z()`, which the
/// workspace member crate `z` (`z/src/lib.rs`) is named like.
pub fn rust_bare_call_linked_to_a_workspace_crate_root_converges_as_a_function_of_its_name_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"z\"]\n")
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub fn go() {\n    z();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\npub fn z() {}\n")
        .file("z/Cargo.toml", "[package]\nname = \"z\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
        .file("z/src/lib.rs", "pub fn zf() {}\n")
        .write("src/p.rs", "pub fn pf() {}\n")
        .edge_before("function go", "calls", "file:z/src/lib.rs")
        .no_edge_after("function go", "calls", "file:z/src/lib.rs")
}

// A path through a module whose own reach a structural edit moves (an
// inline module that shadows a file module or a brought one, a binary's
// `mod` line, a `mod` line turning `pub`) finds what the module's
// private `use`s give too.

/// The crate root gains `pub mod a { … }`, inline, in place of `src/a.rs`,
/// which holds the `pub use crate::e::x;`; `src/o.rs` calls `crate::a::x()`.
/// Its `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_file_modules_private_use_converges_as_an_inline_module_shadows_it_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::x();\n}\n")
        .write(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod o;\npub mod a {\n    pub fn keep() {}\n}\n",
        )
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// The crate root loses `pub mod a { … }`, inline, for `src/a.rs`, which holds
/// the `pub use crate::e::x;`; `src/o.rs` calls `crate::a::x()`. Its `use` is
/// `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_file_modules_private_use_converges_as_an_inline_module_shadows_it_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod o;\npub mod a {\n    pub fn keep() {}\n}\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::x();\n}\n")
        .write(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs`, which globs `super`, gains an inline `mod q { … }` that
/// shadows the `q` the glob brings in, which holds the `pub use crate::e::x;`;
/// `src/p/m/k.rs` calls `super::q::x()`. Its `use` is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_below_reading_a_brought_modules_private_use_converges_as_a_module_shadows_it_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod f;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file("src/p/m/k.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\nmod q {\n    pub fn keep() {}\n}\n",
        )
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs`, which globs `super`, loses an inline `mod q { … }` that
/// shadows the `q` the glob brings in, which holds the `pub use crate::e::x;`;
/// `src/p/m/k.rs` calls `super::q::x()`. Its `use` is `pub`: a path from
/// outside a module reads none of its private imports, as Rust keeps them to
/// the module and those inside it.
pub fn rust_path_below_reading_a_brought_modules_private_use_converges_as_a_module_shadows_it_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod f;\npub mod p;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\nmod q {\n    pub fn keep() {}\n}\n",
        )
        .file("src/p/m/k.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .file("src/p/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// The binary root `src/bin/tool/main.rs` gains `mod helper;`, whose file holds
/// the `pub use app::e::x;`; its module `other` calls `crate::helper::x()`. Its
/// `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_in_a_binary_reading_a_modules_private_use_converges_as_its_mod_line_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/bin/tool/helper.rs",
            "pub use app::e::x;\npub fn keep() {}\n",
        )
        .file("src/bin/tool/main.rs", "mod other;\nfn main() {}\n")
        .file(
            "src/bin/tool/other.rs",
            "pub fn go() {\n    crate::helper::x();\n}\n",
        )
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod f;\n")
        .write(
            "src/bin/tool/main.rs",
            "mod other;\nmod helper;\nfn main() {}\n",
        )
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// The binary root `src/bin/tool/main.rs` loses `mod helper;`, whose file holds
/// the `pub use app::e::x;`; its module `other` calls `crate::helper::x()`. Its
/// `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_in_a_binary_reading_a_modules_private_use_converges_as_its_mod_line_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/bin/tool/helper.rs",
            "pub use app::e::x;\npub fn keep() {}\n",
        )
        .file(
            "src/bin/tool/main.rs",
            "mod other;\nmod helper;\nfn main() {}\n",
        )
        .file(
            "src/bin/tool/other.rs",
            "pub fn go() {\n    crate::helper::x();\n}\n",
        )
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod e;\npub mod f;\n")
        .write("src/bin/tool/main.rs", "mod other;\nfn main() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/t.rs` turns `mod q;` into `pub mod q;`, so the glob `use crate::t::*;`
/// in `src/o.rs` brings `q` in, or no longer; `q` holds the `pub use
/// crate::e::x;`, and `src/o.rs` calls `q::x()`. Its `use` is `pub`: a path
/// from outside a module reads none of its private imports, as Rust keeps them
/// to the module and those inside it.
pub fn rust_glob_reading_a_modules_private_use_converges_as_its_mod_line_turns_pub() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod t;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "use crate::t::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .file("src/t.rs", "mod q;\n")
        .file("src/t/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write("src/t.rs", "pub mod q;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/t.rs` turns `pub mod q;` back into `mod q;`, so the glob `use
/// crate::t::*;` in `src/o.rs` brings `q` in, or no longer; `q` holds the `pub
/// use crate::e::x;`, and `src/o.rs` calls `q::x()`. Its `use` is `pub`: a path
/// from outside a module reads none of its private imports, as Rust keeps them
/// to the module and those inside it.
pub fn rust_glob_reading_a_modules_private_use_converges_as_its_mod_line_turns_private() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod t;\npub mod o;\n",
        )
        .file(
            "src/o.rs",
            "use crate::t::*;\n\npub fn go() {\n    q::x();\n}\n",
        )
        .file("src/t.rs", "pub mod q;\n")
        .file("src/t/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write("src/t.rs", "mod q;\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a.rs` (`pub mod r;`) comes, which `crate::a::r::x()` in `src/o.rs`
/// walks through into `src/a/r.rs`, whose `pub use crate::e::x;` gives `x`. Its
/// `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_child_files_private_use_converges_as_its_parent_file_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a/r.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::r::x();\n}\n")
        .write("src/a.rs", "pub mod r;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a.rs` (`pub mod r;`) goes, which `crate::a::r::x()` in `src/o.rs` walks
/// through into `src/a/r.rs`, whose `pub use crate::e::x;` gives `x`. Its `use`
/// is `pub`: a path from outside a module reads none of its private imports, as
/// Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_child_files_private_use_converges_as_its_parent_file_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod r;\n")
        .file("src/a/r.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::r::x();\n}\n")
        .remove("src/a.rs")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a.rs` (`mod r;`, private) comes, which `crate::a::r::x()` in `src/o.rs`
/// walks through into `src/a/r.rs`, whose `pub use crate::e::x;` gives `x`. Its
/// `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_private_child_files_private_use_converges_as_its_parent_file_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a/r.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::r::x();\n}\n")
        .write("src/a.rs", "mod r;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/a.rs` (`mod r;`, private) goes, which `crate::a::r::x()` in `src/o.rs`
/// walks through into `src/a/r.rs`, whose `pub use crate::e::x;` gives `x`. Its
/// `use` is `pub`: a path from outside a module reads none of its private
/// imports, as Rust keeps them to the module and those inside it.
pub fn rust_path_reading_a_private_child_files_private_use_converges_as_its_parent_file_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "mod r;\n")
        .file("src/a/r.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod a;\npub mod o;\n",
        )
        .file("src/o.rs", "pub fn go() {\n    crate::a::r::x();\n}\n")
        .remove("src/a.rs")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs`, which globs `super`, gains an inline `mod q { … }` that
/// shadows the `q` the glob brings in by `src/p.rs`'s `pub use crate::w::q;`,
/// which holds the `pub use crate::e::x;`; `src/p/m/k.rs` calls
/// `super::q::x()`. Its `use` is `pub`: a path from outside a module reads none
/// of its private imports, as Rust keeps them to the module and those inside
/// it.
pub fn rust_path_below_reading_a_use_bound_brought_modules_private_use_converges_as_a_module_shadows_it_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod p;\npub mod w;\n",
        )
        .file("src/p.rs", "pub mod m;\npub use crate::w::q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file("src/p/m/k.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .file("src/w.rs", "pub mod q;\n")
        .file("src/w/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\nmod q {\n    pub fn keep() {}\n}\n",
        )
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/p/m.rs`, which globs `super`, loses an inline `mod q { … }` that
/// shadows the `q` the glob brings in by `src/p.rs`'s `pub use crate::w::q;`,
/// which holds the `pub use crate::e::x;`; `src/p/m/k.rs` calls
/// `super::q::x()`. Its `use` is `pub`: a path from outside a module reads none
/// of its private imports, as Rust keeps them to the module and those inside
/// it.
pub fn rust_path_below_reading_a_use_bound_brought_modules_private_use_converges_as_a_module_shadows_it_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub fn x() {}\n")
        .file("src/f.rs", "pub fn x() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e;\npub mod f;\npub mod p;\npub mod w;\n",
        )
        .file("src/p.rs", "pub mod m;\npub use crate::w::q;\n")
        .file(
            "src/p/m.rs",
            "pub mod k;\nuse super::*;\nmod q {\n    pub fn keep() {}\n}\n",
        )
        .file("src/p/m/k.rs", "pub fn go() {\n    super::q::x();\n}\n")
        .file("src/w.rs", "pub mod q;\n")
        .file("src/w/q.rs", "pub use crate::e::x;\npub fn keep() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

// A path written outside a module that would walk on through that
// module's `use` with no `pub` of a module (`use crate::zz;` in
// `src/p/q.rs`, `super::q::zz::w()` in `src/p/m/k.rs`): Rust keeps the
// `use` to `q` and the modules inside it, so the path names nothing in
// either state, however the glob that brings `q` in comes or goes.

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in; `q` holds `use
/// crate::zz;`, and `src/p/m/k.rs`, outside `q`, calls `super::q::zz::w()`.
pub fn rust_path_below_a_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse super::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use crate::e::*;`, which brings `qq` in by `src/e.rs`'s
/// `pub use crate::p::q as qq;`; `q` holds `use crate::zz;`, and
/// `src/p/m/k.rs`, outside `q`, calls `super::qq::zz::w()`.
pub fn rust_path_below_a_glob_through_a_use_bound_modules_private_module_use_links_nothing_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::p::q as qq;\n")
        .file("src/lib.rs", "pub mod e;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::qq::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse crate::e::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_glob_through_a_use_bound_modules_private_module_use_links_nothing_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/e.rs", "pub use crate::p::q as qq;\n")
        .file("src/lib.rs", "pub mod e;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::e::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::qq::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// A 2018 crate: `src/p/m.rs` gains `use crate::p::*;`, which brings `q` in;
/// `q` holds `use crate::zz;`, and `src/p/m/k.rs`, outside `q`, calls
/// `super::q::zz::w()`; `src/f.rs` holds a namesake `w`.
pub fn rust_path_below_a_crate_path_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/e2.rs", "pub fn x() {}\npub fn y() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e2;\npub mod e;\npub mod o;\npub mod p;\npub mod zz;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\npub mod k;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub mod k;\nuse crate::p::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_crate_path_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .file(
            "src/e.rs",
            "pub mod q {\n    pub fn x() {}\n    pub fn y() {}\n}\npub fn x() {}\n",
        )
        .file("src/e2.rs", "pub fn x() {}\npub fn y() {}\n")
        .file("src/f.rs", "pub fn x() {}\npub fn y() {}\npub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod e2;\npub mod e;\npub mod o;\npub mod p;\npub mod zz;\npub mod f;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\npub mod k;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub fn cf() {}\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\npub fn keep() {}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\npub mod k;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// A 2015 crate whose modules are read by their files alone (`src/lib.rs`
/// and `src/p.rs` empty): `src/p/m.rs` gains `use super::*;`; `src/p/q.rs`
/// holds `use crate::zz;`, and `src/p/m/k.rs` calls `super::q::zz::w()`.
pub fn rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_super_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_super_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// The same as `src/p/m.rs` gains `use crate::p::*;`.
pub fn rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_crate_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use crate::p::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_crate_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use crate::p::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::q::zz::w();\n}\n",
        )
        .file("src/p/q.rs", "use crate::zz;\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

// A `use` or a glob that turns `pub(self)` or back: a path from outside
// the module reads it only while it is written `pub(self)`, as it reads
// any `pub`.

/// `src/m.rs`'s `use crate::a::x;` turns `pub(self) use crate::a::x;`;
/// `src/o.rs` calls `crate::m::x()`.
pub fn rust_path_from_outside_a_module_converges_as_its_use_turns_pub_self() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "use crate::a::x;\npub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::x();\n}\n")
        .write("src/m.rs", "pub(self) use crate::a::x;\npub fn keep() {}\n")
        .no_edge_before("function go", "calls", "function x @src/a.rs")
        .edge_after("function go", "calls", "function x @src/a.rs")
}

/// And as it turns private again.
pub fn rust_path_from_outside_a_module_converges_as_its_pub_self_use_turns_private() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn x() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "pub(self) use crate::a::x;\npub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::x();\n}\n")
        .write("src/m.rs", "use crate::a::x;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function x @src/a.rs")
        .no_edge_after("function go", "calls", "function x @src/a.rs")
}

/// `src/m.rs`'s `use crate::a::*;` turns `pub(self) use crate::a::*;`;
/// `src/o.rs` calls `crate::m::zz::w()`, a step through the module `zz`
/// the glob brings in.
pub fn rust_step_from_outside_a_module_converges_as_its_glob_turns_pub_self() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod zz {\n    pub fn w() {}\n}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "use crate::a::*;\npub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::zz::w();\n}\n")
        .write("src/m.rs", "pub(self) use crate::a::*;\npub fn keep() {}\n")
        .no_edge_before("function go", "calls", "function w @src/a.rs")
        .edge_after("function go", "calls", "function w @src/a.rs")
}

/// And as it turns private again.
pub fn rust_step_from_outside_a_module_converges_as_its_pub_self_glob_turns_private() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod zz {\n    pub fn w() {}\n}\n")
        .file("src/lib.rs", "pub mod a;\npub mod m;\npub mod o;\n")
        .file("src/m.rs", "pub(self) use crate::a::*;\npub fn keep() {}\n")
        .file("src/o.rs", "pub fn go() {\n    crate::m::zz::w();\n}\n")
        .write("src/m.rs", "use crate::a::*;\npub fn keep() {}\n")
        .edge_before("function go", "calls", "function w @src/a.rs")
        .no_edge_after("function go", "calls", "function w @src/a.rs")
}

// A path written inside a module that walks on through the module's own
// `use` with no `pub` of a module (`use crate::zz;` in `src/p/q.rs` read by
// `src/p/q/r.rs`): only such a reader sees the `use`, and the sync follows
// it for that reader where a glob or a `use` that reaches the module comes
// or goes.

/// `src/p/m.rs` gains `pub use super::*;`, which brings `q` in; `q` holds
/// `use crate::zz;`, and `src/p/q/r.rs`, inside `q`, calls
/// `crate::p::m::q::zz::w()`.
pub fn rust_path_inside_a_brought_module_through_its_private_module_use_converges_as_a_pub_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn keep() {}\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\n")
        .file(
            "src/p/q/r.rs",
            "pub fn go_r() {\n    crate::p::m::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub fn keep() {}\npub use super::*;\n")
        .no_edge_before("function go_r", "calls", "function w @src/zz.rs")
        .edge_after("function go_r", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_inside_a_brought_module_through_its_private_module_use_converges_as_a_pub_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn keep() {}\npub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\n")
        .file(
            "src/p/q/r.rs",
            "pub fn go_r() {\n    crate::p::m::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub fn keep() {}\n")
        .edge_before("function go_r", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_r", "calls", "function w @src/zz.rs")
}

// A path written inside a module that a `use` or a glob reaches walks on
// through a `use` with no `pub` of that module or of one around it: the
// sync follows it for the readers inside.

/// `src/p/m.rs` gains `use crate::*;`, which brings `p` in; `p` holds `use
/// crate::zz as z2;`, and `src/p/m/k.rs`, inside `p` and `m`, calls
/// `super::p::z2::w()`.
pub fn rust_path_inside_a_brought_ancestor_through_its_private_module_use_converges_as_a_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\nuse crate::zz as z2;\n")
        .file("src/p/m.rs", "pub mod k;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::p::z2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\nuse crate::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_inside_a_brought_ancestor_through_its_private_module_use_converges_as_a_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\nuse crate::zz as z2;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::*;\n")
        .file(
            "src/p/m/k.rs",
            "pub fn go_k() {\n    super::p::z2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// `src/p/q/r.rs` gains `use crate::p::q as qq;`, which binds the module
/// `q` it is inside; `q` holds `use crate::zz;`, and `src/p/q/r/t.rs`,
/// inside `r` and `q`, calls `super::qq::zz::w()`.
pub fn rust_path_through_a_use_binding_an_ancestor_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\n")
        .file("src/p/q/r.rs", "pub mod t;\n")
        .file(
            "src/p/q/r/t.rs",
            "pub fn go_t() {\n    super::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/q/r.rs", "pub mod t;\nuse crate::p::q as qq;\n")
        .no_edge_before("function go_t", "calls", "function w @src/zz.rs")
        .edge_after("function go_t", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_use_binding_an_ancestor_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\n")
        .file("src/p/q/r.rs", "pub mod t;\nuse crate::p::q as qq;\n")
        .file(
            "src/p/q/r/t.rs",
            "pub fn go_t() {\n    super::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/q/r.rs", "pub mod t;\n")
        .edge_before("function go_t", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_t", "calls", "function w @src/zz.rs")
}

/// `src/p/q/r.rs` gains `pub use crate::p::q as qq;`; `q` holds `use
/// crate::zz;`, and `src/p/q/s.rs`, inside `q` though not `r`, calls
/// `crate::p::q::r::qq::zz::w()`.
pub fn rust_path_inside_a_module_a_pub_use_binds_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\npub mod s;\n")
        .file("src/p/q/r.rs", "pub fn keep() {}\n")
        .file(
            "src/p/q/s.rs",
            "pub fn go_s() {\n    crate::p::q::r::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write(
            "src/p/q/r.rs",
            "pub fn keep() {}\npub use crate::p::q as qq;\n",
        )
        .no_edge_before("function go_s", "calls", "function w @src/zz.rs")
        .edge_after("function go_s", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_inside_a_module_a_pub_use_binds_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod q;\n")
        .file("src/p/q.rs", "use crate::zz;\npub mod r;\npub mod s;\n")
        .file(
            "src/p/q/r.rs",
            "pub fn keep() {}\npub use crate::p::q as qq;\n",
        )
        .file(
            "src/p/q/s.rs",
            "pub fn go_s() {\n    crate::p::q::r::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/q/r.rs", "pub fn keep() {}\n")
        .edge_before("function go_s", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_s", "calls", "function w @src/zz.rs")
}

// A path written inside a module that walks on through the module's own
// glob with no `pub`, or through the `use` with no `pub` of a module
// around it: only such readers see it, and the sync follows it for them.

/// `src/p/m.rs` gains `pub use super::*;`, which brings `q` in; `q` holds
/// `use crate::zz::*;`, which brings `zz`'s `pub mod sub;` in, and
/// `src/p/q/r.rs`, inside `q`, calls `crate::p::m::q::sub::w()`.
pub fn rust_step_inside_a_brought_module_through_its_private_glob_converges_as_a_pub_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn keep() {}\n")
        .file("src/p/q.rs", "use crate::zz::*;\npub mod r;\n")
        .file(
            "src/p/q/r.rs",
            "pub fn go_r() {\n    crate::p::m::q::sub::w();\n}\n",
        )
        .file("src/zz.rs", "pub mod sub;\n")
        .file("src/zz/sub.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub fn keep() {}\npub use super::*;\n")
        .no_edge_before("function go_r", "calls", "function w @src/zz/sub.rs")
        .edge_after("function go_r", "calls", "function w @src/zz/sub.rs")
}

/// And as it loses it.
pub fn rust_step_inside_a_brought_module_through_its_private_glob_converges_as_a_pub_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub fn keep() {}\npub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz::*;\npub mod r;\n")
        .file(
            "src/p/q/r.rs",
            "pub fn go_r() {\n    crate::p::m::q::sub::w();\n}\n",
        )
        .file("src/zz.rs", "pub mod sub;\n")
        .file("src/zz/sub.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub fn keep() {}\n")
        .edge_before("function go_r", "calls", "function w @src/zz/sub.rs")
        .no_edge_after("function go_r", "calls", "function w @src/zz/sub.rs")
}

/// `src/p/m/k.rs` gains `use crate::p::*;`, which brings `m` in; `m` holds
/// `use crate::zz as z2;`, and `src/p/m/k/t.rs`, inside `k` and `m`, calls
/// `super::m::z2::w()`.
pub fn rust_path_through_a_brought_ancestors_private_module_use_converges_as_a_glob_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::zz as z2;\n")
        .file("src/p/m/k.rs", "pub mod t;\n")
        .file(
            "src/p/m/k/t.rs",
            "pub fn go_t() {\n    super::m::z2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m/k.rs", "pub mod t;\nuse crate::p::*;\n")
        .no_edge_before("function go_t", "calls", "function w @src/zz.rs")
        .edge_after("function go_t", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_brought_ancestors_private_module_use_converges_as_a_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\n")
        .file("src/p/m.rs", "pub mod k;\nuse crate::zz as z2;\n")
        .file("src/p/m/k.rs", "pub mod t;\nuse crate::p::*;\n")
        .file(
            "src/p/m/k/t.rs",
            "pub fn go_t() {\n    super::m::z2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m/k.rs", "pub mod t;\n")
        .edge_before("function go_t", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_t", "calls", "function w @src/zz.rs")
}

// A `use` with no `pub` that a `use` with a `pub`, written in a module
// inside its own, reads and passes on: a path from anywhere reads it
// through that one.

/// `src/p/m.rs` gains `use super::q;`, which `src/p/m/c.rs`'s `pub use
/// super::q;` passes on; `q` holds `use crate::zz;`, and `src/p/q/inq.rs`,
/// inside `q` though not `m`, calls `crate::p::m::c::q::zz::w()`.
pub fn rust_path_through_a_pub_use_of_a_private_module_use_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::q;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_use_of_a_private_module_use_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::q;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

// The same through a `use` with a `pub` that reads the module a glob
// brings in, as a module that shadows it comes or goes, or through a `use`
// with none that a `use` with a `pub` passes on.

/// `src/p/m.rs`, which globs `super`, gains `mod q {}`, which shadows the
/// `q` the glob brings in and `src/p/m/c.rs`'s `pub use super::q;` passes
/// on; `src/p/q.rs` holds `use crate::zz;`, and `src/p/q/inq.rs`, inside
/// it though not `m`, calls `crate::p::m::c::q::zz::w()`.
pub fn rust_path_through_a_pub_use_of_a_glob_brought_module_converges_as_a_module_shadows_it_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::*;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::*;\nmod q {}\n")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_use_of_a_glob_brought_module_converges_as_a_module_shadows_it_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::*;\nmod q {}\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in; `src/p/m/c.rs`
/// binds it by `use super::q;`, which `src/p/m/c/d.rs`'s `pub use
/// super::q;` passes on; `q` holds `use crate::zz;`, and `src/p/q/inq.rs`,
/// inside `q` though not `m`, calls `crate::p::m::c::d::q::zz::w()`.
pub fn rust_path_through_a_pub_use_of_a_private_use_of_a_glob_converges_as_the_glob_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "use super::q;\n")
        .file("src/p/m/c/d.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::d::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_use_of_a_private_use_of_a_glob_converges_as_the_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::*;\n")
        .file("src/p/m/c.rs", "use super::q;\n")
        .file("src/p/m/c/d.rs", "pub use super::q;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::d::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

// A glob with a `pub` that passes on what a private glob of the module
// around it brings in.

/// `src/p/m.rs` gains `use super::*;`, which brings `q` in, and
/// `src/p/m/c.rs`'s `pub use super::*;` passes on what `m` sees; `q`
/// holds `use crate::zz;`, and `src/p/q/inq.rs`, inside `q` though not
/// `m`, calls `crate::p::m::c::q::zz::w()`.
pub fn rust_path_through_a_pub_glob_of_a_private_glob_converges_as_the_glob_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "pub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_glob_of_a_private_glob_converges_as_the_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::*;\n")
        .file("src/p/m/c.rs", "pub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

// A `use` with no `pub` that a module inside its own reads and passes on
// by a chain an import with a `pub` ends, or by a `pub` glob of its
// module: the sync reads it for a path from anywhere.

/// `src/p/m.rs` gains `use super::q;`; `src/p/m/c.rs` renames it by `use
/// super::q as qq;`, which `src/p/m/c/d.rs`'s `pub use super::qq;` passes
/// on; `q` holds `use crate::zz;`, and `src/p/q/inq.rs`, inside `q` though
/// not `m`, calls `crate::p::m::c::d::qq::zz::w()`.
pub fn rust_path_through_a_pub_use_of_a_private_rename_of_a_private_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "use super::q as qq;\n")
        .file("src/p/m/c/d.rs", "pub use super::qq;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::d::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::q;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_use_of_a_private_rename_of_a_private_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::q;\n")
        .file("src/p/m/c.rs", "use super::q as qq;\n")
        .file("src/p/m/c/d.rs", "pub use super::qq;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::d::qq::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// A 2021 crate: `src/p/m.rs` gains `use super::q;`; `src/p/m/c.rs` globs it
/// by `use super::q::*;` and passes `q`'s `sub` on by `pub use sub as s2;`;
/// `src/p/q/sub.rs` holds `use crate::zz as zz2;`, and `src/p/q/sub/r.rs`,
/// inside `sub` though not `m`, calls `crate::p::m::c::s2::zz2::w()`.
pub fn rust_path_through_a_pub_rename_beside_a_private_glob_of_a_private_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "use super::q::*;\npub use sub as s2;\n")
        .file("src/p/q.rs", "pub mod sub;\n")
        .file("src/p/q/sub.rs", "use crate::zz as zz2;\npub mod r;\n")
        .file(
            "src/p/q/sub/r.rs",
            "pub fn go_r() {\n    crate::p::m::c::s2::zz2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::q;\n")
        .no_edge_before("function go_r", "calls", "function w @src/zz.rs")
        .edge_after("function go_r", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_rename_beside_a_private_glob_of_a_private_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::q;\n")
        .file("src/p/m/c.rs", "use super::q::*;\npub use sub as s2;\n")
        .file("src/p/q.rs", "pub mod sub;\n")
        .file("src/p/q/sub.rs", "use crate::zz as zz2;\npub mod r;\n")
        .file(
            "src/p/q/sub/r.rs",
            "pub fn go_r() {\n    crate::p::m::c::s2::zz2::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_r", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_r", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use super::q;`, which `src/p/m/c.rs`'s `pub use
/// super::*;` passes on; `q` holds `use crate::zz;`, and
/// `src/p/q/inq.rs`, inside `q` though not `m`, calls
/// `crate::p::m::c::q::zz::w()`.
pub fn rust_path_through_a_pub_glob_of_a_private_module_use_converges_as_the_use_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "")
        .file("src/p/m/c.rs", "pub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "use super::q;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_through_a_pub_glob_of_a_private_module_use_converges_as_the_use_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_MANIFEST)
        .file("src/lib.rs", "")
        .file("src/p.rs", "")
        .file("src/p/m.rs", "use super::q;\n")
        .file("src/p/m/c.rs", "pub use super::*;\n")
        .file("src/p/q.rs", "use crate::zz;\n")
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`, which brings `q` in for its child
/// `c`'s `pub use super::q;`; `q` holds the private `use crate::zz;` beside
/// `pub use crate::zz::*;`, and `q`'s own file module `inq` calls
/// `crate::p::m::c::q::zz::deep::w()` in `zz`'s file module `deep`: the walk
/// reads `zz`'s file for the glob, not the file below it.
pub fn rust_path_inside_a_brought_module_past_its_private_module_use_into_a_file_below_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/q.rs",
            "use crate::zz;\npub use crate::zz::*;\npub mod inq;\n",
        )
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::deep::w();\n}\n",
        )
        .file("src/zz.rs", "pub mod deep;\n")
        .file("src/zz/deep.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz/deep.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz/deep.rs")
}

/// And as it loses it.
pub fn rust_path_inside_a_brought_module_past_its_private_module_use_into_a_file_below_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod p;\npub mod zz;\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/q.rs",
            "use crate::zz;\npub use crate::zz::*;\npub mod inq;\n",
        )
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::deep::w();\n}\n",
        )
        .file("src/zz.rs", "pub mod deep;\n")
        .file("src/zz/deep.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_inq", "calls", "function w @src/zz/deep.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz/deep.rs")
}

/// `src/p/m.rs` gains `use crate::p::*;`, which brings `q` in for its child
/// `c`'s `pub use super::q;`; `q` holds the private `use crate::zz;` beside
/// `pub use crate::other as ot;`, and `q`'s own file module `inq` calls
/// `crate::p::m::c::q::zz::w()`: the walk reads the namesake
/// `src/other/zz.rs` for that `use`, not `src/zz.rs`.
pub fn rust_path_inside_a_brought_module_past_its_private_module_use_beside_a_namesake_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod other;\npub mod p;\npub mod zz;\n")
        .file("src/other.rs", "pub mod zz;\n")
        .file("src/other/zz.rs", "pub fn keep() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/q.rs",
            "use crate::zz;\npub use crate::other as ot;\npub mod inq;\n",
        )
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .no_edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_inside_a_brought_module_past_its_private_module_use_beside_a_namesake_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod other;\npub mod p;\npub mod zz;\n")
        .file("src/other.rs", "pub mod zz;\n")
        .file("src/other/zz.rs", "pub fn keep() {}\n")
        .file("src/p.rs", "pub mod m;\npub mod q;\n")
        .file("src/p/m.rs", "pub mod c;\nuse crate::p::*;\n")
        .file("src/p/m/c.rs", "pub use super::q;\n")
        .file(
            "src/p/q.rs",
            "use crate::zz;\npub use crate::other as ot;\npub mod inq;\n",
        )
        .file(
            "src/p/q/inq.rs",
            "pub fn go_inq() {\n    crate::p::m::c::q::zz::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/p/m.rs", "pub mod c;\n")
        .edge_before("function go_inq", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_inq", "calls", "function w @src/zz.rs")
}

/// A library root its manifest places at `lib/root.rs` gains the private
/// `use crate::t as bound;`; `lib/t.rs` holds the private `use crate::zz as
/// q;`, and its file module `lib/t/k.rs` calls `crate::bound::q::w()`. Such
/// a root holds the modules of its own directory, as `src/lib.rs` holds
/// those of `src/`: `t` and `k` are inside it.
pub fn rust_path_below_a_custom_lib_root_through_its_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "lib/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_custom_lib_root_through_its_private_module_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .file("lib/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "lib/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// A library root its manifest places at `lib/root.rs` gains the private
/// glob `use crate::t::*;`; `lib/t.rs` holds `pub use crate::zz as q;`, and
/// its file module `lib/t/k.rs` calls `crate::q::w()`. Such a root holds
/// the modules of its own directory, as `src/lib.rs` holds those of `src/`:
/// `t` and `k` are inside it.
pub fn rust_path_below_a_custom_lib_root_through_its_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_custom_lib_root_through_its_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .file("lib/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// A binary root its manifest places at `tools/x.rs` gains the private `use
/// crate::t as bound;`; `tools/t.rs` holds the private `use crate::zz as
/// q;`, and its file module `tools/t/k.rs` calls `crate::bound::q::w()`.
/// Such a root holds the modules of its own directory that its `mod` lines
/// declare: `t` and `k` are inside it.
pub fn rust_path_below_a_custom_bin_root_through_its_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "tools/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\nuse crate::t as bound;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_custom_bin_root_through_its_private_module_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "tools/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\nuse crate::t as bound;\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// A binary root its manifest places at `tools/x.rs` gains the private glob
/// `use crate::t::*;`; `tools/t.rs` holds `pub use crate::zz as q;`, and
/// its file module `tools/t/k.rs` calls `crate::q::w()`. Such a root holds
/// the modules of its own directory that its `mod` lines declare: `t` and
/// `k` are inside it.
pub fn rust_path_below_a_custom_bin_root_through_its_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("tools/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\nuse crate::t::*;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_custom_bin_root_through_its_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("tools/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\nuse crate::t::*;\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// The library root `src/lib.rs` gains the private `use crate::t as
/// bound;`; `src/t.rs` holds the private `use crate::zz as q;`, and its
/// file module `src/t/k.rs` calls `crate::bound::q::w()`.
pub fn rust_path_below_the_src_lib_root_through_its_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("src/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "src/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write(
            "src/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_the_src_lib_root_through_its_private_module_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .file("src/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "src/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// The library root `src/lib.rs` gains the private glob `use crate::t::*;`;
/// `src/t.rs` holds `pub use crate::zz as q;`, and its file module
/// `src/t/k.rs` calls `crate::q::w()`.
pub fn rust_path_below_the_src_lib_root_through_its_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("src/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("src/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write(
            "src/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @src/zz.rs")
        .edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_the_src_lib_root_through_its_private_glob_converges_as_the_glob_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .file("src/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("src/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("src/zz.rs", "pub fn w() {}\n")
        .write("src/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @src/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @src/zz.rs")
}

/// A library root its manifest places at `lib/lib.rs` gains the private
/// `use crate::t as bound;`; `lib/t.rs` holds the private `use crate::zz as
/// q;`, and its file module `lib/t/k.rs` calls `crate::bound::q::w()`.
pub fn rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_LIB_RS_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "lib/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write(
            "lib/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_module_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_LIB_RS_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file(
            "lib/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t as bound;\n",
        )
        .file("lib/t.rs", "pub mod k;\nuse crate::zz as q;\n")
        .file(
            "lib/t/k.rs",
            "pub fn go_k() {\n    crate::bound::q::w();\n}\n",
        )
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// A library root its manifest places at `lib/lib.rs` gains the private
/// glob `use crate::t::*;`; `lib/t.rs` holds `pub use crate::zz as q;`, and
/// its file module `lib/t/k.rs` calls `crate::q::w()`.
pub fn rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_LIB_RS_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write(
            "lib/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_LIB_RS_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file(
            "lib/lib.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nuse crate::t::*;\n",
        )
        .file("lib/t.rs", "pub mod k;\npub use crate::zz as q;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::q::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/lib.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// A library root its manifest places at `lib/root.rs` trades `pub mod zz;`
/// for an inline `pub mod zz { … }`, which shadows `lib/zz.rs`, the module
/// of its own directory that `crate::zz::w()` in `lib/t/k.rs` reached.
pub fn rust_path_below_a_custom_lib_root_converges_as_an_inline_module_shadowing_a_file_module_comes()
-> Case {
    Case::new(Change::AddCompetitor, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz {\n    pub fn v() {}\n}\n",
        )
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it goes.
pub fn rust_path_below_a_custom_lib_root_converges_as_an_inline_module_shadowing_a_file_module_goes()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file(
            "lib/root.rs",
            "pub mod f;\npub mod t;\npub mod zz {\n    pub fn v() {}\n}\n",
        )
        .file("lib/t.rs", "pub mod k;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// The library root its manifest places at `lib/root.rs` comes, declaring
/// no module: a library holds the modules of its own directory by their
/// files, so `crate::zz::w()` in `lib/t/k.rs` reaches `lib/zz.rs`.
pub fn rust_path_below_a_custom_lib_root_converges_as_the_root_file_comes() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/t.rs", "pub mod k;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/root.rs", "pub fn helper() {}\n")
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it goes.
pub fn rust_path_below_a_custom_lib_root_converges_as_the_root_file_goes() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub fn helper() {}\n")
        .file("lib/t.rs", "pub mod k;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    crate::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .remove("lib/root.rs")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// `lib/t.rs`, below a library root its manifest places at `lib/root.rs`,
/// gains the private `use crate as c;`, and its file module `lib/t/k.rs`
/// calls `super::c::zz::w()`: through the root to `lib/zz.rs`.
pub fn rust_path_below_a_custom_lib_root_through_a_use_binding_the_crate_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    super::c::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/t.rs", "pub mod k;\nuse crate as c;\n")
        .no_edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// And as it goes.
pub fn rust_path_below_a_custom_lib_root_through_a_use_binding_the_crate_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\n")
        .file("lib/t.rs", "pub mod k;\nuse crate as c;\n")
        .file("lib/t/k.rs", "pub fn go_k() {\n    super::c::zz::w();\n}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/t.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @lib/zz.rs")
}

/// `tools/t.rs`, below a binary root its manifest places at `tools/x.rs`,
/// gains the private `use crate as c;`, and its file module `tools/t/k.rs`
/// calls `super::c::zz::w()`: through the root to `tools/zz.rs`.
pub fn rust_path_below_a_custom_bin_root_through_a_use_binding_the_crate_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\n")
        .file(
            "tools/t/k.rs",
            "pub fn go_k() {\n    super::c::zz::w();\n}\n",
        )
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write("tools/t.rs", "pub mod k;\nuse crate as c;\n")
        .no_edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// And as it goes.
pub fn rust_path_below_a_custom_bin_root_through_a_use_binding_the_crate_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_BIN_MANIFEST)
        .file("tools/f.rs", "pub fn w() {}\n")
        .file("tools/t.rs", "pub mod k;\nuse crate as c;\n")
        .file(
            "tools/t/k.rs",
            "pub fn go_k() {\n    super::c::zz::w();\n}\n",
        )
        .file(
            "tools/x.rs",
            "pub mod f;\npub mod t;\npub mod zz;\nfn main() {}\n",
        )
        .file("tools/zz.rs", "pub fn w() {}\n")
        .write("tools/t.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @tools/zz.rs")
        .no_edge_after("function go_k", "calls", "function w @tools/zz.rs")
}

/// `lib/t.rs` gains `pub use crate::m as mm;`, where `m` is an inline
/// module of a library root its manifest places at `lib/root.rs` that holds
/// the private `use crate::zz as q;`; `m`'s file module `lib/m/c.rs`,
/// inside `m`, calls `crate::t::mm::q::w()`.
pub fn rust_path_inside_an_inline_module_of_a_custom_lib_root_through_its_private_use_converges_as_a_pub_use_binding_it_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/m/c.rs", "pub fn go_c() {\n    crate::t::mm::q::w();\n}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\npub mod m {\n    use crate::zz as q;\n    pub mod c;\n}\n")
        .file("lib/t.rs", "pub fn tf() {}\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/t.rs", "pub fn tf() {}\npub use crate::m as mm;\n")
        .no_edge_before("function go_c", "calls", "function w @lib/zz.rs")
        .edge_after("function go_c", "calls", "function w @lib/zz.rs")
}

/// And as it goes.
pub fn rust_path_inside_an_inline_module_of_a_custom_lib_root_through_its_private_use_converges_as_a_pub_use_binding_it_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn w() {}\n")
        .file("lib/m/c.rs", "pub fn go_c() {\n    crate::t::mm::q::w();\n}\n")
        .file("lib/root.rs", "pub mod f;\npub mod t;\npub mod zz;\npub mod m {\n    use crate::zz as q;\n    pub mod c;\n}\n")
        .file("lib/t.rs", "pub fn tf() {}\npub use crate::m as mm;\n")
        .file("lib/zz.rs", "pub fn w() {}\n")
        .write("lib/t.rs", "pub fn tf() {}\n")
        .edge_before("function go_c", "calls", "function w @lib/zz.rs")
        .no_edge_after("function go_c", "calls", "function w @lib/zz.rs")
}

/// `src/a.rs` declares `pub mod lib;`: `src/a/lib.rs`, no target's root,
/// is the module `a::lib`, whose parent is `a`. It gains `use super::*;`,
/// and its file module `src/a/lib/k.rs` calls `super::q::w()` through it,
/// to `a`'s module `src/a/q.rs`.
pub fn rust_path_below_a_lib_rs_module_that_is_no_root_converges_as_its_parent_glob_comes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod lib;\npub mod q;\n")
        .file("src/a/lib.rs", "pub mod k;\n")
        .file("src/a/lib/k.rs", "pub fn go_k() {\n    super::q::w();\n}\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod f;\n")
        .write("src/a/lib.rs", "pub mod k;\nuse super::*;\n")
        .no_edge_before("function go_k", "calls", "function w @src/a/q.rs")
        .edge_after("function go_k", "calls", "function w @src/a/q.rs")
}

/// And as it loses it.
pub fn rust_path_below_a_lib_rs_module_that_is_no_root_converges_as_its_parent_glob_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod lib;\npub mod q;\n")
        .file("src/a/lib.rs", "pub mod k;\nuse super::*;\n")
        .file("src/a/lib/k.rs", "pub fn go_k() {\n    super::q::w();\n}\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod f;\n")
        .write("src/a/lib.rs", "pub mod k;\n")
        .edge_before("function go_k", "calls", "function w @src/a/q.rs")
        .no_edge_after("function go_k", "calls", "function w @src/a/q.rs")
}

/// `src/bin/tool.rs` declares `mod cli;`, so `src/bin/cli.rs`, a binary's
/// root of its own, is also its module `cli`, whose modules live in
/// `src/bin/cli/`; `cli.rs` gains `pub mod args;`, and `tool.rs` calls
/// `cli::args::parse()` in `src/bin/cli/args.rs`.
pub fn rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_its_pub_mod_line_comes()
-> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/cli.rs", "pub fn run() {}\n")
        .file("src/bin/cli/args.rs", "pub fn parse() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod cli;\n\nfn main() {\n    cli::args::parse();\n}\n",
        )
        .file("src/lib.rs", "pub fn parse() {}\n")
        .write("src/bin/cli.rs", "pub mod args;\npub fn run() {}\n")
        .no_edge_before(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
        .edge_after(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
}

/// And as it goes.
pub fn rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_its_pub_mod_line_goes()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/cli.rs", "pub mod args;\npub fn run() {}\n")
        .file("src/bin/cli/args.rs", "pub fn parse() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod cli;\n\nfn main() {\n    cli::args::parse();\n}\n",
        )
        .file("src/lib.rs", "pub fn parse() {}\n")
        .write("src/bin/cli.rs", "pub fn run() {}\n")
        .edge_before(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
        .no_edge_after(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
}

/// `tests/it.rs` declares `mod common;`, so `tests/common.rs`, a test's
/// root of its own, is also its module `common`, whose modules live in
/// `tests/common/`; `common.rs` gains `pub mod args;`, and `it.rs` calls
/// `common::args::parse()` in `tests/common/args.rs`.
pub fn rust_path_into_a_test_root_a_sibling_test_declares_converges_as_its_pub_mod_line_comes()
-> Case {
    Case::new(Change::AddImportTarget, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn parse() {}\n")
        .file("tests/common.rs", "pub fn setup() {}\n")
        .file("tests/common/args.rs", "pub fn parse() {}\n")
        .file(
            "tests/it.rs",
            "mod common;\n\n#[test]\nfn go() {\n    common::args::parse();\n}\n",
        )
        .write("tests/common.rs", "pub mod args;\npub fn setup() {}\n")
        .no_edge_before(
            "function go",
            "calls",
            "function parse @tests/common/args.rs",
        )
        .edge_after(
            "function go",
            "calls",
            "function parse @tests/common/args.rs",
        )
}

/// And as it goes.
pub fn rust_path_into_a_test_root_a_sibling_test_declares_converges_as_its_pub_mod_line_goes()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn parse() {}\n")
        .file("tests/common.rs", "pub mod args;\npub fn setup() {}\n")
        .file("tests/common/args.rs", "pub fn parse() {}\n")
        .file(
            "tests/it.rs",
            "mod common;\n\n#[test]\nfn go() {\n    common::args::parse();\n}\n",
        )
        .write("tests/common.rs", "pub fn setup() {}\n")
        .edge_before(
            "function go",
            "calls",
            "function parse @tests/common/args.rs",
        )
        .no_edge_after(
            "function go",
            "calls",
            "function parse @tests/common/args.rs",
        )
}

/// `src/bin/cli.rs`, a binary's root and the module `cli` of
/// `src/bin/tool.rs`, trades `pub mod args;` for an inline `pub mod args {
/// … }`, which shadows `src/bin/cli/args.rs`, the file `cli::args::parse()`
/// in `tool.rs` reached.
pub fn rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_an_inline_module_shadowing_a_file_module_comes()
-> Case {
    Case::new(Change::AddCompetitor, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/cli.rs", "pub mod args;\npub fn run() {}\n")
        .file("src/bin/cli/args.rs", "pub fn parse() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod cli;\n\nfn main() {\n    cli::args::parse();\n}\n",
        )
        .file("src/lib.rs", "pub fn parse() {}\n")
        .write(
            "src/bin/cli.rs",
            "pub mod args {\n    pub fn other() {}\n}\npub fn run() {}\n",
        )
        .edge_before(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
        .no_edge_after(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
}

/// And as it goes.
pub fn rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_an_inline_module_shadowing_a_file_module_goes()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/bin/cli.rs",
            "pub mod args {\n    pub fn other() {}\n}\npub fn run() {}\n",
        )
        .file("src/bin/cli/args.rs", "pub fn parse() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod cli;\n\nfn main() {\n    cli::args::parse();\n}\n",
        )
        .file("src/lib.rs", "pub fn parse() {}\n")
        .write("src/bin/cli.rs", "pub mod args;\npub fn run() {}\n")
        .no_edge_before(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
        .edge_after(
            "function main",
            "calls",
            "function parse @src/bin/cli/args.rs",
        )
}

/// A library holds its modules by their files, so `crate::root`, written
/// below a library root its manifest places at `lib/root.rs`, names
/// `lib/root.rs` itself as the module `root`, whose modules live in
/// `lib/root/`: `crate::root::n::f()` in `lib/t.rs` reaches
/// `lib/root/n.rs`. The root gains an inline `pub mod n { … }`, which
/// shadows that file.
pub fn rust_path_through_a_custom_lib_root_named_as_its_own_module_converges_as_an_inline_module_shadowing_a_file_comes()
-> Case {
    Case::new(Change::AddCompetitor, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn f() {}\n")
        .file("lib/root.rs", "pub mod t;\npub fn rf() {}\n")
        .file("lib/root/n.rs", "pub fn f() {}\n")
        .file("lib/t.rs", "pub fn go_t() {\n    crate::root::n::f();\n}\n")
        .write(
            "lib/root.rs",
            "pub mod t;\npub fn rf() {}\npub mod n {\n    pub fn g() {}\n}\n",
        )
        .edge_before("function go_t", "calls", "function f @lib/root/n.rs")
        .no_edge_after("function go_t", "calls", "function f @lib/root/n.rs")
}

/// And as it goes.
pub fn rust_path_through_a_custom_lib_root_named_as_its_own_module_converges_as_an_inline_module_shadowing_a_file_goes()
-> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_CUSTOM_LIB_MANIFEST)
        .file("lib/f.rs", "pub fn f() {}\n")
        .file(
            "lib/root.rs",
            "pub mod t;\npub fn rf() {}\npub mod n {\n    pub fn g() {}\n}\n",
        )
        .file("lib/root/n.rs", "pub fn f() {}\n")
        .file("lib/t.rs", "pub fn go_t() {\n    crate::root::n::f();\n}\n")
        .write("lib/root.rs", "pub mod t;\npub fn rf() {}\n")
        .no_edge_before("function go_t", "calls", "function f @lib/root/n.rs")
        .edge_after("function go_t", "calls", "function f @lib/root/n.rs")
}

/// A test root its manifest places at `tests/mod.rs` gains the private
/// `use self::t as bound;`; `tests/t/mod.rs` holds the private `use
/// super::zz as q;`, and its file module `tests/t/k.rs` calls
/// `super::super::bound::q::w()`. `super` from `tests/t/` names the module
/// of `tests/mod.rs`, so `t` and `k` are inside that root, as they are
/// inside `src/lib.rs`'s.
pub fn rust_path_below_a_mod_rs_test_root_through_its_private_module_use_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file("tests/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::bound::q::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\nuse super::zz as q;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write(
            "tests/mod.rs",
            "mod f;\nmod t;\nmod zz;\nuse self::t as bound;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// And as it goes.
pub fn rust_path_below_a_mod_rs_test_root_through_its_private_module_use_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file(
            "tests/mod.rs",
            "mod f;\nmod t;\nmod zz;\nuse self::t as bound;\n",
        )
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::bound::q::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\nuse super::zz as q;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write("tests/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .no_edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// A bench root its manifest places at `benches/mod.rs` gains the private
/// glob `use self::t::*;`; `benches/t/mod.rs` holds `pub use super::zz as
/// q;`, and its file module `benches/t/k.rs` calls `super::super::q::w()`.
/// `t` and `k` are inside that root, which `super` from `benches/t/` names.
pub fn rust_path_below_a_mod_rs_bench_root_through_its_private_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_BENCH_MANIFEST)
        .file("benches/f/mod.rs", "pub fn w() {}\n")
        .file("benches/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .file(
            "benches/t/k.rs",
            "pub fn go_k() {\n    super::super::q::w();\n}\n",
        )
        .file("benches/t/mod.rs", "pub mod k;\npub use super::zz as q;\n")
        .file("benches/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write(
            "benches/mod.rs",
            "mod f;\nmod t;\nmod zz;\nuse self::t::*;\n",
        )
        .no_edge_before("function go_k", "calls", "function w @benches/zz/mod.rs")
        .edge_after("function go_k", "calls", "function w @benches/zz/mod.rs")
}

/// And as it goes.
pub fn rust_path_below_a_mod_rs_bench_root_through_its_private_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_BENCH_MANIFEST)
        .file("benches/f/mod.rs", "pub fn w() {}\n")
        .file(
            "benches/mod.rs",
            "mod f;\nmod t;\nmod zz;\nuse self::t::*;\n",
        )
        .file(
            "benches/t/k.rs",
            "pub fn go_k() {\n    super::super::q::w();\n}\n",
        )
        .file("benches/t/mod.rs", "pub mod k;\npub use super::zz as q;\n")
        .file("benches/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write("benches/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .edge_before("function go_k", "calls", "function w @benches/zz/mod.rs")
        .no_edge_after("function go_k", "calls", "function w @benches/zz/mod.rs")
}

/// An example root its manifest places at `examples/ex/mod.rs` gains the
/// private glob `use self::inner::*;` of its inline module `inner`, which
/// holds `pub use super::zz as q;`; `examples/ex/t/k.rs` calls
/// `super::super::q::w()`. `k` is inside that root, which `super` from
/// `examples/ex/t/` names.
pub fn rust_path_below_a_mod_rs_example_root_through_its_private_glob_of_an_inline_module_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_EXAMPLE_MANIFEST)
        .file("examples/ex/f/mod.rs", "pub fn w() {}\n")
        .file("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\nmod inner {\n    pub use super::zz as q;\n}\n")
        .file("examples/ex/t/k.rs", "pub fn go_k() {\n    super::super::q::w();\n}\n")
        .file("examples/ex/t/mod.rs", "pub mod k;\n")
        .file("examples/ex/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\nmod inner {\n    pub use super::zz as q;\n}\nuse self::inner::*;\n")
        .no_edge_before("function go_k", "calls", "function w @examples/ex/zz/mod.rs")
        .edge_after("function go_k", "calls", "function w @examples/ex/zz/mod.rs")
}

/// And as it goes.
pub fn rust_path_below_a_mod_rs_example_root_through_its_private_glob_of_an_inline_module_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_EXAMPLE_MANIFEST)
        .file("examples/ex/f/mod.rs", "pub fn w() {}\n")
        .file("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\nmod inner {\n    pub use super::zz as q;\n}\nuse self::inner::*;\n")
        .file("examples/ex/t/k.rs", "pub fn go_k() {\n    super::super::q::w();\n}\n")
        .file("examples/ex/t/mod.rs", "pub mod k;\n")
        .file("examples/ex/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\nmod inner {\n    pub use super::zz as q;\n}\n")
        .edge_before("function go_k", "calls", "function w @examples/ex/zz/mod.rs")
        .no_edge_after("function go_k", "calls", "function w @examples/ex/zz/mod.rs")
}

/// A test root its manifest places at `tests/integration/mod.rs` gains the
/// private glob `use self::outer::*;`, which brings in `outer`'s `pub mod
/// zq;`; `tests/integration/t/k.rs` calls `super::super::zq::deep::w()`.
/// `k` is inside that root, which `super` from `tests/integration/t/`
/// names.
pub fn rust_path_below_a_nested_mod_rs_test_root_through_its_private_glob_of_a_module_tree_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_NESTED_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/integration/f/mod.rs", "pub fn w() {}\n")
        .file(
            "tests/integration/mod.rs",
            "mod f;\nmod outer;\nmod t;\nmod zz;\n",
        )
        .file("tests/integration/outer/mod.rs", "pub mod zq;\n")
        .file("tests/integration/outer/zq/deep.rs", "pub fn w() {}\n")
        .file("tests/integration/outer/zq/mod.rs", "pub mod deep;\n")
        .file(
            "tests/integration/t/k.rs",
            "pub fn go_k() {\n    super::super::zq::deep::w();\n}\n",
        )
        .file("tests/integration/t/mod.rs", "pub mod k;\n")
        .file("tests/integration/zz/mod.rs", "pub fn w() {}\n")
        .write(
            "tests/integration/mod.rs",
            "mod f;\nmod outer;\nmod t;\nmod zz;\nuse self::outer::*;\n",
        )
        .no_edge_before(
            "function go_k",
            "calls",
            "function w @tests/integration/outer/zq/deep.rs",
        )
        .edge_after(
            "function go_k",
            "calls",
            "function w @tests/integration/outer/zq/deep.rs",
        )
}

/// And as it goes.
pub fn rust_path_below_a_nested_mod_rs_test_root_through_its_private_glob_of_a_module_tree_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_NESTED_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/integration/f/mod.rs", "pub fn w() {}\n")
        .file(
            "tests/integration/mod.rs",
            "mod f;\nmod outer;\nmod t;\nmod zz;\nuse self::outer::*;\n",
        )
        .file("tests/integration/outer/mod.rs", "pub mod zq;\n")
        .file("tests/integration/outer/zq/deep.rs", "pub fn w() {}\n")
        .file("tests/integration/outer/zq/mod.rs", "pub mod deep;\n")
        .file(
            "tests/integration/t/k.rs",
            "pub fn go_k() {\n    super::super::zq::deep::w();\n}\n",
        )
        .file("tests/integration/t/mod.rs", "pub mod k;\n")
        .file("tests/integration/zz/mod.rs", "pub fn w() {}\n")
        .write(
            "tests/integration/mod.rs",
            "mod f;\nmod outer;\nmod t;\nmod zz;\n",
        )
        .edge_before(
            "function go_k",
            "calls",
            "function w @tests/integration/outer/zq/deep.rs",
        )
        .no_edge_after(
            "function go_k",
            "calls",
            "function w @tests/integration/outer/zq/deep.rs",
        )
}

/// A test root its manifest places at `tests/mod.rs` gains the private
/// glob `use app::prelude::*;` of its library's prelude, which holds `pub
/// use crate::f;`; its helper module `tests/common/mod.rs` reads the root
/// through `use super::*;` and calls `f::w()`, which `src/g.rs`'s `w`
/// keeps from resolving by name alone. `common` is inside that root.
pub fn rust_path_in_a_mod_rs_test_roots_helper_through_the_roots_private_glob_of_the_library_prelude_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/g.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod g;\npub mod prelude;\n")
        .file("src/prelude.rs", "pub use crate::f;\n")
        .file(
            "tests/common/mod.rs",
            "use super::*;\n\npub fn go() {\n    f::w();\n}\n",
        )
        .file("tests/mod.rs", "mod common;\n")
        .write("tests/mod.rs", "mod common;\nuse app::prelude::*;\n")
        .no_edge_before("function go", "calls", "function w @src/f.rs")
        .edge_after("function go", "calls", "function w @src/f.rs")
}

/// And as it goes.
pub fn rust_path_in_a_mod_rs_test_roots_helper_through_the_roots_private_glob_of_the_library_prelude_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/g.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\npub mod g;\npub mod prelude;\n")
        .file("src/prelude.rs", "pub use crate::f;\n")
        .file(
            "tests/common/mod.rs",
            "use super::*;\n\npub fn go() {\n    f::w();\n}\n",
        )
        .file("tests/mod.rs", "mod common;\nuse app::prelude::*;\n")
        .write("tests/mod.rs", "mod common;\n")
        .edge_before("function go", "calls", "function w @src/f.rs")
        .no_edge_after("function go", "calls", "function w @src/f.rs")
}

/// A test root its manifest places at `tests/mod.rs` gains `mod zz;`;
/// `tests/t/k.rs` calls `super::super::zz::w()`. As the root of a target
/// other than the library, its modules are those its `mod` lines declare,
/// though it is named `mod.rs`.
pub fn rust_path_into_a_mod_rs_test_root_converges_as_its_mod_line_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file("tests/mod.rs", "mod f;\nmod t;\n")
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write("tests/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .no_edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// And as it goes.
pub fn rust_path_into_a_mod_rs_test_root_converges_as_its_mod_line_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_TEST_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file("tests/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write("tests/mod.rs", "mod f;\nmod t;\n")
        .edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .no_edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// An example root its manifest places at `examples/ex/mod.rs` gains `mod
/// zz;`; `examples/ex/t/k.rs` calls `super::super::zz::w()`. As the root of
/// a target other than the library, its modules are those its `mod` lines
/// declare, though it is named `mod.rs`.
pub fn rust_path_into_a_mod_rs_example_root_converges_as_its_mod_line_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_EXAMPLE_MANIFEST)
        .file("examples/ex/f/mod.rs", "pub fn w() {}\n")
        .file("examples/ex/mod.rs", "mod f;\nmod t;\n")
        .file(
            "examples/ex/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("examples/ex/t/mod.rs", "pub mod k;\n")
        .file("examples/ex/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .no_edge_before(
            "function go_k",
            "calls",
            "function w @examples/ex/zz/mod.rs",
        )
        .edge_after(
            "function go_k",
            "calls",
            "function w @examples/ex/zz/mod.rs",
        )
}

/// And as it goes.
pub fn rust_path_into_a_mod_rs_example_root_converges_as_its_mod_line_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MOD_RS_EXAMPLE_MANIFEST)
        .file("examples/ex/f/mod.rs", "pub fn w() {}\n")
        .file("examples/ex/mod.rs", "mod f;\nmod t;\nmod zz;\n")
        .file(
            "examples/ex/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("examples/ex/t/mod.rs", "pub mod k;\n")
        .file("examples/ex/zz/mod.rs", "pub fn w() {}\n")
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .write("examples/ex/mod.rs", "mod f;\nmod t;\n")
        .edge_before(
            "function go_k",
            "calls",
            "function w @examples/ex/zz/mod.rs",
        )
        .no_edge_after(
            "function go_k",
            "calls",
            "function w @examples/ex/zz/mod.rs",
        )
}

/// The test root Cargo finds at `tests/lib.rs` gains `mod zz;`;
/// `tests/t/k.rs` calls `super::super::zz::w()`. As the root of a target
/// other than the library, its modules are those its `mod` lines declare,
/// though it is named `lib.rs`.
pub fn rust_path_into_a_lib_rs_test_root_converges_as_its_mod_line_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file("tests/lib.rs", "mod f;\nmod t;\n")
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "mod f;\nmod t;\nmod zz;\n")
        .no_edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// And as it goes.
pub fn rust_path_into_a_lib_rs_test_root_converges_as_its_mod_line_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/f.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod f;\n")
        .file("tests/f/mod.rs", "pub fn w() {}\n")
        .file("tests/lib.rs", "mod f;\nmod t;\nmod zz;\n")
        .file(
            "tests/t/k.rs",
            "pub fn go_k() {\n    super::super::zz::w();\n}\n",
        )
        .file("tests/t/mod.rs", "pub mod k;\n")
        .file("tests/zz/mod.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "mod f;\nmod t;\n")
        .edge_before("function go_k", "calls", "function w @tests/zz/mod.rs")
        .no_edge_after("function go_k", "calls", "function w @tests/zz/mod.rs")
}

/// `tests/it.rs` declares `mod lib;`, so the test root Cargo finds at
/// `tests/lib.rs` is also its module `lib`, whose modules live in
/// `tests/lib/`; `lib.rs` gains `pub mod x;`, and `it.rs` calls
/// `lib::x::w()` in `tests/lib/x.rs`. As the root of a target other than
/// the library, its modules are those its `mod` lines declare.
pub fn rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\n\npub fn go_it() {\n    lib::x::w();\n}\n",
        )
        .file("tests/lib.rs", "pub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .no_edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// And as it goes.
pub fn rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\n\npub fn go_it() {\n    lib::x::w();\n}\n",
        )
        .file("tests/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "pub fn hf() {}\n")
        .edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .no_edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// `src/bin/tool.rs` declares `mod main;`, so the binary root Cargo finds
/// at `src/bin/main.rs` is also its module `main`, whose modules live in
/// `src/bin/main/`; `main.rs` gains `pub mod x;`, and `tool.rs` calls
/// `main::x::w()` in `src/bin/main/x.rs`.
pub fn rust_path_into_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "fn main() {}\n")
        .file("src/bin/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod main;\n\nfn main() {}\n\npub fn go_tool() {\n    main::x::w();\n}\n",
        )
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "pub mod x;\n\nfn main() {}\n")
        .no_edge_before("function go_tool", "calls", "function w @src/bin/main/x.rs")
        .edge_after("function go_tool", "calls", "function w @src/bin/main/x.rs")
}

/// And as it goes.
pub fn rust_path_into_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "pub mod x;\n\nfn main() {}\n")
        .file("src/bin/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod main;\n\nfn main() {}\n\npub fn go_tool() {\n    main::x::w();\n}\n",
        )
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "fn main() {}\n")
        .edge_before("function go_tool", "calls", "function w @src/bin/main/x.rs")
        .no_edge_after("function go_tool", "calls", "function w @src/bin/main/x.rs")
}

/// The library reads the binary root `src/main.rs` by its file as its
/// module `main`, whose modules live in `src/main/`; `main.rs` gains `pub
/// mod x;`, and `src/o.rs` calls `crate::main::x::w()` in `src/main/x.rs`.
pub fn rust_path_into_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file("src/main.rs", "fn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn go_o() {\n    crate::main::x::w();\n}\n")
        .write("src/main.rs", "pub mod x;\n\nfn main() {}\n")
        .no_edge_before("function go_o", "calls", "function w @src/main/x.rs")
        .edge_after("function go_o", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_path_into_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file("src/main.rs", "pub mod x;\n\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn go_o() {\n    crate::main::x::w();\n}\n")
        .write("src/main.rs", "fn main() {}\n")
        .edge_before("function go_o", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_o", "calls", "function w @src/main/x.rs")
}

/// `tests/it.rs` declares `mod lib;` for the test root Cargo finds at
/// `tests/lib.rs` and globs it, `use lib::*;`; the root's `mod x;` turns
/// `pub`, so the glob brings in `x`, whose file is `tests/lib/x.rs` in the
/// directory of the module's name, and `it.rs` calls `x::w()`.
pub fn rust_glob_of_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\nuse lib::*;\n\npub fn go_it() {\n    x::w();\n}\n",
        )
        .file("tests/lib.rs", "mod x;\npub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .no_edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\nuse lib::*;\n\npub fn go_it() {\n    x::w();\n}\n",
        )
        .file("tests/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "mod x;\npub fn hf() {}\n")
        .edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .no_edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// `tests/it.rs` declares `mod main;` for the test root Cargo finds at
/// `tests/main.rs` and globs it, `use main::*;`; the root's `mod x;` turns
/// `pub`, so the glob brings in `x` from `tests/main/x.rs`, and `it.rs`
/// calls `x::w()`.
pub fn rust_glob_of_a_main_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod main;\nuse main::*;\n\npub fn go_it() {\n    x::w();\n}\n",
        )
        .file("tests/main.rs", "mod x;\npub fn hf() {}\n")
        .file("tests/main/x.rs", "pub fn w() {}\n")
        .write("tests/main.rs", "pub mod x;\npub fn hf() {}\n")
        .no_edge_before("function go_it", "calls", "function w @tests/main/x.rs")
        .edge_after("function go_it", "calls", "function w @tests/main/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_main_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod main;\nuse main::*;\n\npub fn go_it() {\n    x::w();\n}\n",
        )
        .file("tests/main.rs", "pub mod x;\npub fn hf() {}\n")
        .file("tests/main/x.rs", "pub fn w() {}\n")
        .write("tests/main.rs", "mod x;\npub fn hf() {}\n")
        .edge_before("function go_it", "calls", "function w @tests/main/x.rs")
        .no_edge_after("function go_it", "calls", "function w @tests/main/x.rs")
}

/// `src/bin/tool.rs` declares `mod main;` for the binary root Cargo finds
/// at `src/bin/main.rs` and globs it, `use main::*;`; the root's `mod x;`
/// turns `pub`, so the glob brings in `x` from `src/bin/main/x.rs`, and
/// `tool.rs` calls `x::w()`.
pub fn rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "mod x;\n\nfn main() {}\n")
        .file("src/bin/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_tool() {\n    x::w();\n}\n",
        )
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "pub mod x;\n\nfn main() {}\n")
        .no_edge_before("function go_tool", "calls", "function w @src/bin/main/x.rs")
        .edge_after("function go_tool", "calls", "function w @src/bin/main/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "pub mod x;\n\nfn main() {}\n")
        .file("src/bin/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/bin/tool.rs",
            "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_tool() {\n    x::w();\n}\n",
        )
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "mod x;\n\nfn main() {}\n")
        .edge_before("function go_tool", "calls", "function w @src/bin/main/x.rs")
        .no_edge_after("function go_tool", "calls", "function w @src/bin/main/x.rs")
}

/// The library reads the binary root `src/main.rs` by its file as its
/// module `main`, and `src/o.rs` globs it, `use crate::main::*;`; the root's
/// `mod x;` turns `pub`, so the glob brings in `x` from `src/main/x.rs`, and
/// `o.rs` calls `x::w()`.
pub fn rust_glob_of_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file("src/main.rs", "mod x;\n\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/o.rs",
            "use crate::main::*;\n\npub fn go_o() {\n    x::w();\n}\n",
        )
        .write("src/main.rs", "pub mod x;\n\nfn main() {}\n")
        .no_edge_before("function go_o", "calls", "function w @src/main/x.rs")
        .edge_after("function go_o", "calls", "function w @src/main/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file("src/main.rs", "pub mod x;\n\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file(
            "src/o.rs",
            "use crate::main::*;\n\npub fn go_o() {\n    x::w();\n}\n",
        )
        .write("src/main.rs", "mod x;\n\nfn main() {}\n")
        .edge_before("function go_o", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_o", "calls", "function w @src/main/x.rs")
}

/// The example the manifest places at `examples/x/alt.rs` declares `mod
/// main;` for the example root Cargo finds at `examples/x/main.rs` and globs
/// it, `use main::*;`; the root's `mod x;` turns `pub`, so the glob brings
/// in `x` from `examples/x/main/x.rs`, and `alt.rs` calls `x::w()`.
pub fn rust_glob_of_a_main_rs_example_root_a_sibling_example_declares_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[example]]\nname = \"alt\"\npath = \"examples/x/alt.rs\"\n")
        .file("examples/x/alt.rs", "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_alt() {\n    x::w();\n}\n")
        .file("examples/x/main.rs", "mod x;\n\nfn main() {}\n")
        .file("examples/x/main/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("examples/x/main.rs", "pub mod x;\n\nfn main() {}\n")
        .no_edge_before("function go_alt", "calls", "function w @examples/x/main/x.rs")
        .edge_after("function go_alt", "calls", "function w @examples/x/main/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_main_rs_example_root_a_sibling_example_declares_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[example]]\nname = \"alt\"\npath = \"examples/x/alt.rs\"\n")
        .file("examples/x/alt.rs", "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_alt() {\n    x::w();\n}\n")
        .file("examples/x/main.rs", "pub mod x;\n\nfn main() {}\n")
        .file("examples/x/main/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("examples/x/main.rs", "mod x;\n\nfn main() {}\n")
        .edge_before("function go_alt", "calls", "function w @examples/x/main/x.rs")
        .no_edge_after("function go_alt", "calls", "function w @examples/x/main/x.rs")
}

/// The library reads the binary root `src/main.rs` by its file as its
/// module `main`, and `src/o.rs` globs its inline module, `use
/// crate::main::inner::*;`; the `mod x;` inside `inner` turns `pub`, so the
/// glob brings in `x` from `src/main/inner/x.rs`, and `o.rs` calls
/// `x::w()`.
pub fn rust_glob_of_an_inline_module_of_a_main_rs_binary_root_the_library_reads_converges_as_its_mod_line_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file(
            "src/main.rs",
            "pub mod inner {\n    mod x;\n}\n\nfn main() {}\n",
        )
        .file("src/main/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/o.rs",
            "use crate::main::inner::*;\n\npub fn go_o() {\n    x::w();\n}\n",
        )
        .write(
            "src/main.rs",
            "pub mod inner {\n    pub mod x;\n}\n\nfn main() {}\n",
        )
        .no_edge_before("function go_o", "calls", "function w @src/main/inner/x.rs")
        .edge_after("function go_o", "calls", "function w @src/main/inner/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_an_inline_module_of_a_main_rs_binary_root_the_library_reads_converges_as_its_mod_line_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub fn w() {}\n")
        .file(
            "src/main.rs",
            "pub mod inner {\n    pub mod x;\n}\n\nfn main() {}\n",
        )
        .file("src/main/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/o.rs",
            "use crate::main::inner::*;\n\npub fn go_o() {\n    x::w();\n}\n",
        )
        .write(
            "src/main.rs",
            "pub mod inner {\n    mod x;\n}\n\nfn main() {}\n",
        )
        .edge_before("function go_o", "calls", "function w @src/main/inner/x.rs")
        .no_edge_after("function go_o", "calls", "function w @src/main/inner/x.rs")
}

/// `src/bin/tool.rs` declares `mod main;` for the binary root Cargo finds
/// at `src/bin/main.rs` and globs it, `use main::*;`; the root's inline
/// module `inner`, which declares `pub mod x;`, turns `pub`, so the glob
/// brings it in, and `tool.rs` calls `inner::x::w()` in
/// `src/bin/main/inner/x.rs`.
pub fn rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_inline_module_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "mod inner {\n    pub mod x;\n}\n\nfn main() {}\n")
        .file("src/bin/main/inner/x.rs", "pub fn w() {}\n")
        .file("src/bin/tool.rs", "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_tool() {\n    inner::x::w();\n}\n")
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "pub mod inner {\n    pub mod x;\n}\n\nfn main() {}\n")
        .no_edge_before("function go_tool", "calls", "function w @src/bin/main/inner/x.rs")
        .edge_after("function go_tool", "calls", "function w @src/bin/main/inner/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_inline_module_turns_private()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/bin/main.rs", "pub mod inner {\n    pub mod x;\n}\n\nfn main() {}\n")
        .file("src/bin/main/inner/x.rs", "pub fn w() {}\n")
        .file("src/bin/tool.rs", "mod main;\nuse main::*;\n\nfn main() {}\n\npub fn go_tool() {\n    inner::x::w();\n}\n")
        .file("src/lib.rs", "pub fn w() {}\n")
        .write("src/bin/main.rs", "mod inner {\n    pub mod x;\n}\n\nfn main() {}\n")
        .edge_before("function go_tool", "calls", "function w @src/bin/main/inner/x.rs")
        .no_edge_after("function go_tool", "calls", "function w @src/bin/main/inner/x.rs")
}

/// `src/main.rs` declares `mod lib;` for the library root `src/lib.rs` and
/// globs it, `use lib::*;`; the library gains `pub mod x;`, so the glob
/// brings in `x`, whose file is `src/lib/x.rs` in the directory of the
/// module's name, and `main.rs` calls `x::w()`.
pub fn rust_glob_of_the_library_root_a_binary_declares_converges_as_its_mod_line_comes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nuse lib::*;\n\nfn main() {}\n\npub fn go_m() {\n    x::w();\n}\n",
        )
        .write("src/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .no_edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// And as it goes.
pub fn rust_glob_of_the_library_root_a_binary_declares_converges_as_its_mod_line_goes() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nuse lib::*;\n\nfn main() {}\n\npub fn go_m() {\n    x::w();\n}\n",
        )
        .write("src/lib.rs", "pub fn hf() {}\n")
        .edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .no_edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// `src/main.rs` declares `mod lib;` for the library root `src/lib.rs` and
/// calls `lib::x::w()`, which the file `src/lib/x.rs` in the directory of
/// the module's name holds; the library gains an inline module `x`, which
/// the walk finds ahead of that file and which holds no `w`.
pub fn rust_path_into_the_library_root_a_binary_declares_converges_as_an_inline_module_comes_to_shadow_its_file()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\n\nfn main() {}\n\npub fn go_m() {\n    lib::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod x {\n    pub fn u() {}\n}\npub fn hf() {}\n",
        )
        .edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .no_edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// And as it goes.
pub fn rust_path_into_the_library_root_a_binary_declares_converges_as_a_shadowing_inline_module_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod x {\n    pub fn u() {}\n}\npub fn hf() {}\n",
        )
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\n\nfn main() {}\n\npub fn go_m() {\n    lib::x::w();\n}\n",
        )
        .write("src/lib.rs", "pub fn hf() {}\n")
        .no_edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// `src/main.rs` declares `mod lib;` for the library root `src/lib.rs` and
/// calls `lib::x::w()`, which the file `src/lib/x.rs` in the directory of
/// the module's name holds; the library gains a private inline module `x`,
/// which the walk finds ahead of that file and which holds no `w`. No `pub`
/// module comes, so only the rule for an inline module over a file of its
/// name reads `src/lib/x.rs`.
pub fn rust_path_into_the_library_root_a_binary_declares_converges_as_a_private_inline_module_comes_to_shadow_its_file()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\n\nfn main() {}\n\npub fn go_m() {\n    lib::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "mod x {\n    pub fn u() {}\n}\npub fn hf() {}\n",
        )
        .edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .no_edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// And as it goes.
pub fn rust_path_into_the_library_root_a_binary_declares_converges_as_a_private_shadowing_inline_module_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "mod x {\n    pub fn u() {}\n}\npub fn hf() {}\n",
        )
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\n\nfn main() {}\n\npub fn go_m() {\n    lib::x::w();\n}\n",
        )
        .write("src/lib.rs", "pub fn hf() {}\n")
        .no_edge_before("function go_m", "calls", "function w @src/lib/x.rs")
        .edge_after("function go_m", "calls", "function w @src/lib/x.rs")
}

/// `tests/it.rs` declares `mod lib;` for the test root Cargo finds at
/// `tests/lib.rs` and calls `lib::x::w()`; the root gains a private `mod
/// x;`, whose file is `tests/lib/x.rs` in the directory of the module's
/// name. A path walks through a `mod` line whatever its visibility, and no
/// `pub` module comes, so only the `mod` line rule reads there.
pub fn rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_private_mod_line_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\n\npub fn go_it() {\n    lib::x::w();\n}\n",
        )
        .file("tests/lib.rs", "pub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "mod x;\npub fn hf() {}\n")
        .no_edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// And as it goes.
pub fn rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_private_mod_line_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub fn w() {}\n")
        .file(
            "tests/it.rs",
            "mod lib;\n\npub fn go_it() {\n    lib::x::w();\n}\n",
        )
        .file("tests/lib.rs", "mod x;\npub fn hf() {}\n")
        .file("tests/lib/x.rs", "pub fn w() {}\n")
        .write("tests/lib.rs", "pub fn hf() {}\n")
        .edge_before("function go_it", "calls", "function w @tests/lib/x.rs")
        .no_edge_after("function go_it", "calls", "function w @tests/lib/x.rs")
}

/// The library root's inline module `inner` declares `pub mod x;`, whose
/// file is `src/inner/x.rs`, and `src/o.rs` calls `crate::inner::x::w()`;
/// the `mod` line turns into an inline module `x` that holds no `w`, which
/// the walk finds ahead of that file.
pub fn rust_path_through_an_inline_module_of_the_library_root_converges_as_a_mod_line_in_it_turns_inline()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod o;\npub mod inner {\n    pub mod x;\n}\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::inner::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod o;\npub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\n",
        )
        .edge_before("function go_o", "calls", "function w @src/inner/x.rs")
        .no_edge_after("function go_o", "calls", "function w @src/inner/x.rs")
}

/// And as it turns back.
pub fn rust_path_through_an_inline_module_of_the_library_root_converges_as_an_inline_module_in_it_turns_into_a_mod_line()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod o;\npub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\n",
        )
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::inner::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod o;\npub mod inner {\n    pub mod x;\n}\n",
        )
        .no_edge_before("function go_o", "calls", "function w @src/inner/x.rs")
        .edge_after("function go_o", "calls", "function w @src/inner/x.rs")
}

/// `src/a.rs`'s inline module `inner` declares `pub mod x;`, whose file is
/// `src/a/inner/x.rs`, and `src/o.rs` calls `crate::a::inner::x::w()`; the
/// `mod` line turns into an inline module `x` that holds no `w`, which the
/// walk finds ahead of that file.
pub fn rust_path_through_an_inline_module_of_a_file_module_converges_as_a_mod_line_in_it_turns_inline()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod inner {\n    pub mod x;\n}\n")
        .file("src/a/inner/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::a::inner::x::w();\n}\n",
        )
        .write(
            "src/a.rs",
            "pub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\n",
        )
        .edge_before("function go_o", "calls", "function w @src/a/inner/x.rs")
        .no_edge_after("function go_o", "calls", "function w @src/a/inner/x.rs")
}

/// And as it turns back.
pub fn rust_path_through_an_inline_module_of_a_file_module_converges_as_an_inline_module_in_it_turns_into_a_mod_line()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/a.rs",
            "pub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\n",
        )
        .file("src/a/inner/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\n")
        .file(
            "src/o.rs",
            "pub fn go_o() {\n    crate::a::inner::x::w();\n}\n",
        )
        .write("src/a.rs", "pub mod inner {\n    pub mod x;\n}\n")
        .no_edge_before("function go_o", "calls", "function w @src/a/inner/x.rs")
        .edge_after("function go_o", "calls", "function w @src/a/inner/x.rs")
}

/// `src/main.rs` declares `mod lib;` for the library root `src/lib.rs` and
/// globs it, `use lib::*;`, and calls `inner::x::w()`; the root's inline
/// module `inner` declares `pub mod x;`, whose file is `src/lib/inner/x.rs`
/// in the directory of the module's name, and the `mod` line turns into an
/// inline module `x` that holds no `w`, which the walk finds ahead of that
/// file.
pub fn rust_glob_of_the_library_root_a_binary_declares_converges_as_a_mod_line_in_its_inline_module_turns_inline()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod inner {\n    pub mod x;\n}\npub fn hf() {}\n",
        )
        .file("src/lib/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nuse lib::*;\n\nfn main() {}\n\npub fn go_m() {\n    inner::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\npub fn hf() {}\n",
        )
        .edge_before("function go_m", "calls", "function w @src/lib/inner/x.rs")
        .no_edge_after("function go_m", "calls", "function w @src/lib/inner/x.rs")
}

/// And as it turns back.
pub fn rust_glob_of_the_library_root_a_binary_declares_converges_as_an_inline_module_in_its_inline_module_turns_into_a_mod_line()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/lib.rs",
            "pub mod inner {\n    pub mod x {\n        pub fn u() {}\n    }\n}\npub fn hf() {}\n",
        )
        .file("src/lib/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nuse lib::*;\n\nfn main() {}\n\npub fn go_m() {\n    inner::x::w();\n}\n",
        )
        .write(
            "src/lib.rs",
            "pub mod inner {\n    pub mod x;\n}\npub fn hf() {}\n",
        )
        .no_edge_before("function go_m", "calls", "function w @src/lib/inner/x.rs")
        .edge_after("function go_m", "calls", "function w @src/lib/inner/x.rs")
}

/// `src/util.rs` declares `pub mod lib;`, whose file `src/util/lib.rs` is no
/// target's root and declares `pub mod x;` (`src/util/lib/x.rs`), and
/// `src/p.rs` globs `src/o.rs` and calls `x::w()`; `src/o.rs` gains `pub use
/// crate::util::lib::*;`, which brings `x` in.
pub fn rust_glob_through_a_pub_glob_of_a_module_file_named_lib_rs_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod util;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/util/lib/x.rs", "pub fn w() {}\n")
        .write("src/o.rs", "pub use crate::util::lib::*;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/util/lib/x.rs")
        .edge_after("function go_p", "calls", "function w @src/util/lib/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_glob_of_a_module_file_named_lib_rs_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod util;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub use crate::util::lib::*;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/util/lib/x.rs", "pub fn w() {}\n")
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/util/lib/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/util/lib/x.rs")
}

/// `src/util.rs` declares `pub mod main;`, whose file `src/util/main.rs` is
/// no target's root and declares `pub mod x;` (`src/util/main/x.rs`), and
/// `src/p.rs` calls `crate::o::main::x::w()`; `src/o.rs` gains `pub use
/// crate::util::main;`, which binds `main` there.
pub fn rust_path_through_a_pub_use_of_a_module_file_named_main_rs_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod util;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::main::x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod main;\n")
        .file("src/util/main.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/util/main/x.rs", "pub fn w() {}\n")
        .write("src/o.rs", "pub use crate::util::main;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/util/main/x.rs")
        .edge_after("function go_p", "calls", "function w @src/util/main/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_pub_use_of_a_module_file_named_main_rs_converges_as_the_use_goes() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod util;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub use crate::util::main;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::main::x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod main;\n")
        .file("src/util/main.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/util/main/x.rs", "pub fn w() {}\n")
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/util/main/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/util/main/x.rs")
}

/// The library declares `pub mod main;` for the binary root `src/main.rs`,
/// which declares `pub mod x;` (`src/main/x.rs`, in the directory of its
/// name), and `src/p.rs` globs `src/o.rs` and calls `x::w()`; `src/o.rs`
/// gains `pub use crate::main::*;`, which brings `x` in.
pub fn rust_glob_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .write("src/o.rs", "pub use crate::main::*;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub use crate::main::*;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// The library declares `pub mod main;` for the binary root `src/main.rs`,
/// which declares `pub mod x;` (`src/main/x.rs`), and `src/p.rs` calls
/// `crate::o::x::w()`; `src/o.rs` gains `pub use crate::main::*;`, which
/// passes `x` on.
pub fn rust_path_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "pub use crate::main::*;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub use crate::main::*;\npub fn of() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// The library declares `pub mod main;` for the binary root `src/main.rs`,
/// which declares `pub mod x;` (`src/main/x.rs`), and `src/p.rs` calls
/// `crate::o::m2::x::w()`; `src/o.rs` gains `pub use crate::main as m2;`.
pub fn rust_path_through_a_pub_rename_of_the_binary_root_the_library_reads_converges_as_the_rename_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::m2::x::w();\n}\n",
        )
        .write("src/o.rs", "pub use crate::main as m2;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_pub_rename_of_the_binary_root_the_library_reads_converges_as_the_rename_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub use crate::main as m2;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::m2::x::w();\n}\n",
        )
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// The library declares `pub mod main;` for the binary root `src/main.rs`,
/// which declares `pub mod x;` (`src/main/x.rs`), and `src/p.rs` calls
/// `crate::o::main::x::w()`; `src/o.rs` gains `pub use crate::main;`.
pub fn rust_path_through_a_pub_use_of_the_binary_root_the_library_reads_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::main::x::w();\n}\n",
        )
        .write("src/o.rs", "pub use crate::main;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_pub_use_of_the_binary_root_the_library_reads_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub use crate::main;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::o::main::x::w();\n}\n",
        )
        .write("src/o.rs", "pub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/main/x.rs")
}

/// The library declares `pub mod main;` for the binary root `src/main.rs`,
/// which declares `pub mod x;` (`src/main/x.rs`), and `src/o/c.rs` calls
/// `super::main::x::w()`; `src/o.rs` gains a private `use crate::main;`,
/// which its child sees.
pub fn rust_path_through_a_private_use_of_the_binary_root_the_library_reads_converges_as_the_use_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub mod c;\n")
        .file(
            "src/o/c.rs",
            "pub fn go_c() {\n    super::main::x::w();\n}\n",
        )
        .file("src/p.rs", "pub fn pf() {}\n")
        .write("src/o.rs", "pub mod c;\nuse crate::main;\n")
        .no_edge_before("function go_c", "calls", "function w @src/main/x.rs")
        .edge_after("function go_c", "calls", "function w @src/main/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_private_use_of_the_binary_root_the_library_reads_converges_as_the_use_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod main;\npub mod o;\npub mod p;\n")
        .file("src/main.rs", "pub mod x;\npub fn hf() {}\nfn main() {}\n")
        .file("src/main/x.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub mod c;\nuse crate::main;\n")
        .file(
            "src/o/c.rs",
            "pub fn go_c() {\n    super::main::x::w();\n}\n",
        )
        .file("src/p.rs", "pub fn pf() {}\n")
        .write("src/o.rs", "pub mod c;\n")
        .edge_before("function go_c", "calls", "function w @src/main/x.rs")
        .no_edge_after("function go_c", "calls", "function w @src/main/x.rs")
}

/// `src/main.rs` declares `mod lib;` for the library root `src/lib.rs`, which
/// declares `pub mod x;` (`src/lib/x.rs`, in the directory of its name),
/// beside `mod common;` and `mod other;`, and `src/other/mod.rs` globs
/// `common` and calls `x::w()`; `src/common/mod.rs` gains `pub use
/// super::lib::*;`, which brings `x` in.
pub fn rust_glob_through_a_pub_glob_of_the_library_root_a_binary_declares_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/common/mod.rs", "pub fn cf() {}\n")
        .file("src/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nmod common;\nmod other;\nfn main() {}\n",
        )
        .file(
            "src/other/mod.rs",
            "use super::common::*;\npub fn go_other() {\n    x::w();\n}\n",
        )
        .file("src/x.rs", "pub fn v() {}\n")
        .write(
            "src/common/mod.rs",
            "pub use super::lib::*;\npub fn cf() {}\n",
        )
        .no_edge_before("function go_other", "calls", "function w @src/lib/x.rs")
        .edge_after("function go_other", "calls", "function w @src/lib/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_glob_of_the_library_root_a_binary_declares_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/common/mod.rs",
            "pub use super::lib::*;\npub fn cf() {}\n",
        )
        .file("src/lib.rs", "pub mod x;\npub fn hf() {}\n")
        .file("src/lib/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod lib;\nmod common;\nmod other;\nfn main() {}\n",
        )
        .file(
            "src/other/mod.rs",
            "use super::common::*;\npub fn go_other() {\n    x::w();\n}\n",
        )
        .file("src/x.rs", "pub fn v() {}\n")
        .write("src/common/mod.rs", "pub fn cf() {}\n")
        .edge_before("function go_other", "calls", "function w @src/lib/x.rs")
        .no_edge_after("function go_other", "calls", "function w @src/lib/x.rs")
}

/// `src/c.rs` globs `src/a.rs` and `src/d.rs` and calls `lib::v()`;
/// `src/d.rs` declares `pub mod lib;`, whose file `src/d/lib.rs` is no
/// target's root and holds `v`. An inline module `lib` comes in `src/a.rs`,
/// so the two globs bring in two modules of the name and the path is left
/// unresolved.
pub fn rust_glob_of_a_module_file_named_lib_rs_beside_another_glob_converges_as_an_inline_module_of_its_name_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn af() {}\n")
        .file(
            "src/c.rs",
            "use crate::a::*;\nuse crate::d::*;\npub fn go_c() {\n    lib::v();\n}\n",
        )
        .file("src/d.rs", "pub mod lib;\n")
        .file("src/d/lib.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod c;\npub mod d;\n")
        .write(
            "src/a.rs",
            "pub mod lib {\n    pub fn u() {}\n}\npub fn af() {}\n",
        )
        .edge_before("function go_c", "calls", "function v @src/d/lib.rs")
        .no_edge_after("function go_c", "calls", "function v @src/d/lib.rs")
}

/// And as it goes.
pub fn rust_glob_of_a_module_file_named_lib_rs_beside_another_glob_converges_as_an_inline_module_of_its_name_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/a.rs",
            "pub mod lib {\n    pub fn u() {}\n}\npub fn af() {}\n",
        )
        .file(
            "src/c.rs",
            "use crate::a::*;\nuse crate::d::*;\npub fn go_c() {\n    lib::v();\n}\n",
        )
        .file("src/d.rs", "pub mod lib;\n")
        .file("src/d/lib.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod c;\npub mod d;\n")
        .write("src/a.rs", "pub fn af() {}\n")
        .no_edge_before("function go_c", "calls", "function v @src/d/lib.rs")
        .edge_after("function go_c", "calls", "function v @src/d/lib.rs")
}

/// `src/c.rs` globs `src/a.rs` and `src/d.rs` and calls `main::v()`;
/// `src/d.rs` declares `pub mod main;`, whose file `src/d/main.rs` is no
/// target's root and holds `v`. `src/a.rs`, which holds the file
/// `src/a/main.rs` but declares no module, gains `pub mod main;`, so the two
/// globs bring in two modules of the name and the path is left
/// unresolved.
pub fn rust_glob_of_a_module_file_named_main_rs_beside_another_glob_converges_as_a_pub_mod_line_of_its_name_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn af() {}\n")
        .file("src/a/main.rs", "pub fn u() {}\n")
        .file(
            "src/c.rs",
            "use crate::a::*;\nuse crate::d::*;\npub fn go_c() {\n    main::v();\n}\n",
        )
        .file("src/d.rs", "pub mod main;\n")
        .file("src/d/main.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod c;\npub mod d;\n")
        .write("src/a.rs", "pub mod main;\npub fn af() {}\n")
        .edge_before("function go_c", "calls", "function v @src/d/main.rs")
        .no_edge_after("function go_c", "calls", "function v @src/d/main.rs")
}

/// And as it goes.
pub fn rust_glob_of_a_module_file_named_main_rs_beside_another_glob_converges_as_a_pub_mod_line_of_its_name_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod main;\npub fn af() {}\n")
        .file("src/a/main.rs", "pub fn u() {}\n")
        .file(
            "src/c.rs",
            "use crate::a::*;\nuse crate::d::*;\npub fn go_c() {\n    main::v();\n}\n",
        )
        .file("src/d.rs", "pub mod main;\n")
        .file("src/d/main.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod c;\npub mod d;\n")
        .write("src/a.rs", "pub fn af() {}\n")
        .no_edge_before("function go_c", "calls", "function v @src/d/main.rs")
        .edge_after("function go_c", "calls", "function v @src/d/main.rs")
}

/// `src/o.rs` gains `pub use crate::util::lib::x::*;`, through the module
/// file `src/util/lib.rs` (no target's root), which brings in x's `pub mod
/// y;`; `src/p.rs` globs `src/o.rs` and `src/k.rs`, whose inline `y` holds
/// the `v` it calls by `y::v()`, so the two globs bring in two modules `y`
/// and the path is left unresolved.
pub fn rust_glob_through_a_module_file_named_lib_rs_beside_a_namesake_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod y {\n    pub fn v() {}\n}\n")
        .file(
            "src/lib.rs",
            "pub mod util;\npub mod k;\npub mod o;\npub mod p;\n",
        )
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse crate::k::*;\n\npub fn go() {\n    y::v();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub mod x;\n")
        .file("src/util/lib/x.rs", "pub mod y;\n")
        .file("src/util/lib/x/y.rs", "pub fn w() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::util::lib::x::*;\npub fn of() {}\n",
        )
        .edge_before("function go", "calls", "function v @src/k.rs")
        .no_edge_after("function go", "calls", "function v @src/k.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_module_file_named_lib_rs_beside_a_namesake_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod y {\n    pub fn v() {}\n}\n")
        .file(
            "src/lib.rs",
            "pub mod util;\npub mod k;\npub mod o;\npub mod p;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::util::lib::x::*;\npub fn of() {}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse crate::k::*;\n\npub fn go() {\n    y::v();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub mod x;\n")
        .file("src/util/lib/x.rs", "pub mod y;\n")
        .file("src/util/lib/x/y.rs", "pub fn w() {}\n")
        .write("src/o.rs", "pub fn of() {}\n")
        .no_edge_before("function go", "calls", "function v @src/k.rs")
        .edge_after("function go", "calls", "function v @src/k.rs")
}

/// `src/o.rs` gains `pub use crate::main::x::*;`, through the binary root
/// `src/main.rs` that the library declares as `pub mod main;`, which brings
/// in x's `pub mod y;` (`src/main/x/y.rs`); `src/p.rs` globs `src/o.rs` and
/// `src/k.rs`, whose inline `y` holds the `v` it calls by `y::v()`, so the
/// two globs bring in two modules `y` and the path is left unresolved.
pub fn rust_glob_through_the_binary_root_the_library_reads_beside_a_namesake_glob_converges_as_the_glob_comes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod y {\n    pub fn v() {}\n}\n")
        .file(
            "src/lib.rs",
            "pub mod main;\npub mod k;\npub mod o;\npub mod p;\n",
        )
        .file("src/main.rs", "pub mod x;\nfn main() {}\n")
        .file("src/main/x.rs", "pub mod y;\n")
        .file("src/main/x/y.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse crate::k::*;\n\npub fn go() {\n    y::v();\n}\n",
        )
        .write("src/o.rs", "pub use crate::main::x::*;\npub fn of() {}\n")
        .edge_before("function go", "calls", "function v @src/k.rs")
        .no_edge_after("function go", "calls", "function v @src/k.rs")
}

/// And as it goes.
pub fn rust_glob_through_the_binary_root_the_library_reads_beside_a_namesake_glob_converges_as_the_glob_goes()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod y {\n    pub fn v() {}\n}\n")
        .file(
            "src/lib.rs",
            "pub mod main;\npub mod k;\npub mod o;\npub mod p;\n",
        )
        .file("src/main.rs", "pub mod x;\nfn main() {}\n")
        .file("src/main/x.rs", "pub mod y;\n")
        .file("src/main/x/y.rs", "pub fn w() {}\n")
        .file("src/o.rs", "pub use crate::main::x::*;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse crate::k::*;\n\npub fn go() {\n    y::v();\n}\n",
        )
        .write("src/o.rs", "pub fn of() {}\n")
        .no_edge_before("function go", "calls", "function v @src/k.rs")
        .edge_after("function go", "calls", "function v @src/k.rs")
}

/// `src/c/sub.rs` globs `crate::e`, whose inline `lib` holds `x`, beside
/// `use super::*;`, and `src/c/sub/w.rs` calls `lib::x()` under its own
/// `use super::*;`; the file `src/c/lib.rs` comes, which `src/c.rs` declares
/// no `mod` line for: the glob of `c` brings it in beside `e`'s `lib`.
pub fn rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_lib_rs_comes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/c.rs", "pub mod sub;\n")
        .file(
            "src/c/sub.rs",
            "pub mod w;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file(
            "src/c/sub/w.rs",
            "use super::*;\n\npub fn go() {\n    lib::x();\n}\n",
        )
        .file("src/e.rs", "pub mod lib {\n    pub fn x() {}\n}\n")
        .file("src/lib.rs", "pub mod c;\npub mod e;\n")
        .write("src/c/lib.rs", "pub fn y() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// And as it goes.
pub fn rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_lib_rs_goes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/lib.rs", "pub fn y() {}\n")
        .file(
            "src/c/sub.rs",
            "pub mod w;\nuse crate::e::*;\nuse super::*;\n",
        )
        .file(
            "src/c/sub/w.rs",
            "use super::*;\n\npub fn go() {\n    lib::x();\n}\n",
        )
        .file("src/e.rs", "pub mod lib {\n    pub fn x() {}\n}\n")
        .file("src/lib.rs", "pub mod c;\npub mod e;\n")
        .remove("src/c/lib.rs")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// As the `lib.rs` case, two levels below: `src/c/sub/w.rs` globs
/// `crate::e`, whose inline `main` holds `x`, beside `use super::super::*;`,
/// and `src/c/sub/w/v.rs` calls `main::x()` under its `use super::*;`; the
/// file `src/c/main.rs` comes, which `src/c.rs` declares no `mod` line for.
pub fn rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_main_rs_comes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/sub.rs", "pub mod w;\n")
        .file(
            "src/c/sub/w.rs",
            "pub mod v;\nuse crate::e::*;\nuse super::super::*;\n",
        )
        .file(
            "src/c/sub/w/v.rs",
            "use super::*;\n\npub fn go() {\n    main::x();\n}\n",
        )
        .file("src/e.rs", "pub mod main {\n    pub fn x() {}\n}\n")
        .file("src/lib.rs", "pub mod c;\npub mod e;\n")
        .write("src/c/main.rs", "pub fn y() {}\n")
        .edge_before("function go", "calls", "function x @src/e.rs")
        .no_edge_after("function go", "calls", "function x @src/e.rs")
}

/// And as it goes.
pub fn rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_main_rs_goes_beside_a_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/main.rs", "pub fn y() {}\n")
        .file("src/c/sub.rs", "pub mod w;\n")
        .file(
            "src/c/sub/w.rs",
            "pub mod v;\nuse crate::e::*;\nuse super::super::*;\n",
        )
        .file(
            "src/c/sub/w/v.rs",
            "use super::*;\n\npub fn go() {\n    main::x();\n}\n",
        )
        .file("src/e.rs", "pub mod main {\n    pub fn x() {}\n}\n")
        .file("src/lib.rs", "pub mod c;\npub mod e;\n")
        .remove("src/c/main.rs")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/c/sub.rs` binds `main` by `use super::main;` beside its glob of
/// `crate::e`, whose inline `main` holds `x`; the file `src/c/main.rs` goes,
/// so the `use` binds nothing and the glob's `main` counts.
pub fn rust_path_beside_a_use_of_the_parents_module_converges_as_its_file_named_main_rs_goes_beside_a_globbed_namesake()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/c.rs", "pub mod sub;\n")
        .file("src/c/main.rs", "pub fn y() {}\n")
        .file(
            "src/c/sub.rs",
            "use super::main;\nuse crate::e::*;\n\npub fn go() {\n    main::x();\n}\n",
        )
        .file("src/e.rs", "pub mod main {\n    pub fn x() {}\n}\n")
        .file("src/lib.rs", "pub mod c;\npub mod e;\n")
        .remove("src/c/main.rs")
        .no_edge_before("function go", "calls", "function x @src/e.rs")
        .edge_after("function go", "calls", "function x @src/e.rs")
}

/// `src/o.rs` binds the module `x` of `src/a.rs` by `pub use crate::a::x;`,
/// and `src/p.rs` calls `crate::o::x::w()`, which `src/a/x.rs` holds; an
/// inline module `x` comes in `src/o.rs` beside the `use`, which a path
/// finds ahead of the import, so the call is left unresolved.
pub fn rust_path_through_a_pub_use_of_a_module_converges_as_an_inline_module_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write(
            "src/o.rs",
            "pub use crate::a::x;\npub mod x {\n    pub fn u() {}\n}\npub fn of() {}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_pub_use_of_a_module_converges_as_an_inline_module_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "pub use crate::a::x;\npub mod x {\n    pub fn u() {}\n}\npub fn of() {}\n",
        )
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` binds the module `x` of `src/a.rs` by a private `use
/// crate::a::x;`, and its child `src/o/c.rs` calls `super::x::w()`; an
/// inline module `x` comes in `src/o.rs` beside the `use`, which a path
/// finds ahead of the import.
pub fn rust_path_through_a_private_use_of_a_module_converges_as_an_inline_module_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod c;\nuse crate::a::x;\npub fn of() {}\n")
        .file("src/o/c.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .write(
            "src/o.rs",
            "pub mod c;\nuse crate::a::x;\npub mod x {\n    pub fn u() {}\n}\npub fn of() {}\n",
        )
        .edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_private_use_of_a_module_converges_as_an_inline_module_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "pub mod c;\nuse crate::a::x;\npub mod x {\n    pub fn u() {}\n}\npub fn of() {}\n",
        )
        .file("src/o/c.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .write("src/o.rs", "pub mod c;\nuse crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// As the inline module case, with the file `src/o/x.rs` coming beside the
/// private `use crate::a::x;` of `src/o.rs`: the library holds the module
/// `x` by its file, which a path finds ahead of the import.
pub fn rust_path_through_a_private_use_of_a_module_converges_as_a_file_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod c;\nuse crate::a::x;\npub fn of() {}\n")
        .file("src/o/c.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .write("src/o/x.rs", "pub fn u() {}\n")
        .edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_path_through_a_private_use_of_a_module_converges_as_a_file_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod c;\nuse crate::a::x;\npub fn of() {}\n")
        .file("src/o/c.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/o/x.rs", "pub fn u() {}\n")
        .file("src/p.rs", "pub fn pf() {}\n")
        .remove("src/o/x.rs")
        .no_edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs`, a file with no glob, binds the module `x` of `src/a.rs` by
/// `pub use crate::a::x;`, and `src/p.rs` calls `x::w()` through `use
/// crate::o::*;`, which `src/a/x.rs` holds; a private `mod x;` comes in
/// `src/o.rs` beside the `use` and its file `src/o/x.rs`. A path finds the
/// declared module ahead of the import, out of the reader's reach, so the
/// call is left unresolved.
pub fn rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .file("src/o/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub fn qf() {}\n")
        .write("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .file("src/o/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub fn qf() {}\n")
        .write("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above with no file `src/o/x.rs`: the private `mod x;` alone
/// comes in `src/o.rs` beside `pub use crate::a::x;`.
pub fn rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub fn qf() {}\n")
        .write("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub fn qf() {}\n")
        .write("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the first case with `src/p.rs` reaching `src/o.rs` through `use
/// crate::q::*;`, which `src/q.rs` passes on by `pub use crate::o::*;`.
pub fn rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .file("src/o/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .file("src/o/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the chain case above with no file `src/o/x.rs`.
pub fn rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file("src/o.rs", "pub use crate::a::x;\nmod x;\npub fn of() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "pub use crate::a::x;\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/util/lib.rs`, the module `crate::util::lib`, binds the module `x`
/// of `src/a.rs` by `pub use crate::a::x;`, and `src/p.rs` calls `x::w()`
/// through `use crate::util::lib::*;`; a private `mod x;` comes beside the
/// `use` and its file `src/util/lib/x.rs`, which a path finds ahead of the
/// import, out of the reader's reach.
pub fn rust_glob_through_a_pub_use_in_a_module_file_named_lib_rs_converges_as_a_private_mod_line_of_its_name_comes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod util;\npub mod p;\n")
        .file(
            "src/p.rs",
            "use crate::util::lib::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub use crate::a::x;\n")
        .file("src/util/lib/x.rs", "pub fn u() {}\n")
        .write("src/util/lib.rs", "pub use crate::a::x;\nmod x;\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_through_a_pub_use_in_a_module_file_named_lib_rs_converges_as_a_private_mod_line_of_its_name_goes_beside_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod util;\npub mod p;\n")
        .file(
            "src/p.rs",
            "use crate::util::lib::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/util.rs", "pub mod lib;\n")
        .file("src/util/lib.rs", "pub use crate::a::x;\nmod x;\n")
        .file("src/util/lib/x.rs", "pub fn u() {}\n")
        .write("src/util/lib.rs", "pub use crate::a::x;\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The inline module `inner` of `src/o.rs` binds the module `x` of
/// `src/a.rs` by `pub use crate::a::x;`, beside the file's own glob `pub use
/// crate::z::*;`, and `src/p.rs` calls `x::w()` through `use
/// crate::o::inner::*;`; a private `mod x;` comes in `inner` beside the
/// `use` and its file `src/o/inner/x.rs`. A path finds the declared module
/// ahead of the import, out of the reader's reach, so the call is left
/// unresolved.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the inline module case above in a file with no glob of its own.
pub fn rust_glob_of_an_inline_module_in_a_file_with_no_glob_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file("src/o.rs", "pub mod inner {\n    pub use crate::a::x;\n}\n")
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_of_an_inline_module_in_a_file_with_no_glob_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write("src/o.rs", "pub mod inner {\n    pub use crate::a::x;\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the inline module case with no file `src/o/inner/x.rs`.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_in_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_from_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the inline module case with `src/p.rs` reaching `inner` through
/// `use crate::q::*;`, which `src/q.rs` passes on by `pub use
/// crate::o::inner::*;`.
pub fn rust_glob_chain_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it goes.
pub fn rust_glob_chain_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod o;\npub mod p;\npub mod q;\npub mod z;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n",
        )
        .file("src/o/inner/x.rs", "pub fn u() {}\n")
        .file(
            "src/p.rs",
            "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .file("src/z.rs", "pub fn zf() {}\n")
        .write(
            "src/o.rs",
            "pub use crate::z::*;\npub mod inner {\n    pub use crate::a::x;\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The inline module `inner` of `src/o.rs` binds the module `x` of
/// `src/a.rs` by `pub use crate::a::x;`, and `src/p.rs` calls `x::w()`
/// through `use crate::o::inner::*;`; the private `mod x;` at the top of
/// `src/o.rs` moves into `inner`, beside the `use`, which a path finds
/// ahead of the import, so the call is left unresolved. The file declares
/// the same `mod` lines by name before and after.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_into_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "mod x;\npub mod inner {\n    pub use crate::a::x;\n}\npub fn of() {}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .write(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\npub fn of() {}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it moves back.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_out_of_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\npub fn of() {}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        )
        .write(
            "src/o.rs",
            "mod x;\npub mod inner {\n    pub use crate::a::x;\n}\npub fn of() {}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above with the `mod x;` moving into the inline module
/// `one`, beside its `pub use crate::a::x;`, from the inline module `two`
/// of the same file.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_in_from_another_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod one {\n    pub use crate::a::x;\n}\npub mod two {\n    mod x;\n}\npub fn of() {}\n")
        .file("src/p.rs", "use crate::o::one::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "pub mod one {\n    pub use crate::a::x;\n    mod x;\n}\npub mod two {\n}\npub fn of() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it moves back.
pub fn rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_out_to_another_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod one {\n    pub use crate::a::x;\n    mod x;\n}\npub mod two {\n}\npub fn of() {}\n")
        .file("src/p.rs", "use crate::o::one::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "pub mod one {\n    pub use crate::a::x;\n}\npub mod two {\n    mod x;\n}\npub fn of() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` brings in the inline module `x` of `src/k.rs` by `pub use
/// crate::k::*;`, beside its own private `mod x;`, which shadows it, so
/// `x::w()` in `src/p.rs` through `use crate::o::*;` is left unresolved;
/// the `mod x;` moves into the inline module `inner` of `src/o.rs`, and
/// the call reaches `w` in `src/k.rs`.
pub fn rust_glob_through_a_pub_glob_of_a_namesake_converges_as_a_private_mod_line_of_its_name_moves_into_an_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod x {\n    pub fn w() {}\n}\n")
        .file("src/lib.rs", "pub mod k;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub use crate::k::*;\npub mod c;\nmod x;\npub mod inner {\n    pub fn i() {}\n}\npub fn of() {}\n")
        .file("src/o/c.rs", "pub fn cf() {}\n")
        .file("src/p.rs", "use crate::o::*;\npub fn go_r() {\n    x::w();\n}\n")
        .write("src/o.rs", "pub use crate::k::*;\npub mod c;\npub mod inner {\n    pub fn i() {}\n    mod x;\n}\npub fn of() {}\n")
        .no_edge_before("function go_r", "calls", "function w @src/k.rs")
        .edge_after("function go_r", "calls", "function w @src/k.rs")
}

/// And as it moves back.
pub fn rust_glob_through_a_pub_glob_of_a_namesake_converges_as_a_private_mod_line_of_its_name_moves_out_of_an_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/k.rs", "pub mod x {\n    pub fn w() {}\n}\n")
        .file("src/lib.rs", "pub mod k;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub use crate::k::*;\npub mod c;\npub mod inner {\n    pub fn i() {}\n    mod x;\n}\npub fn of() {}\n")
        .file("src/o/c.rs", "pub fn cf() {}\n")
        .file("src/p.rs", "use crate::o::*;\npub fn go_r() {\n    x::w();\n}\n")
        .write("src/o.rs", "pub use crate::k::*;\npub mod c;\nmod x;\npub mod inner {\n    pub fn i() {}\n}\npub fn of() {}\n")
        .edge_before("function go_r", "calls", "function w @src/k.rs")
        .no_edge_after("function go_r", "calls", "function w @src/k.rs")
}

/// The binary root `src/main.rs` declares `mod x;`, which `src/x.rs`
/// holds, and `src/p.rs` calls `crate::x::w()`; the `mod x;` moves into
/// the root's inline module `inner`, so the binary holds no module
/// `crate::x` and the call is left unresolved.
pub fn rust_path_through_a_module_of_a_binary_root_converges_as_its_mod_line_moves_into_an_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/main.rs",
            "mod p;\nmod x;\nmod inner {\n    pub fn i() {}\n}\nfn main() {}\n",
        )
        .file("src/p.rs", "pub fn go_p() {\n    crate::x::w();\n}\n")
        .file("src/x.rs", "pub fn w() {}\n")
        .write(
            "src/main.rs",
            "mod p;\nmod inner {\n    pub fn i() {}\n    mod x;\n}\nfn main() {}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/x.rs")
}

/// And as it moves back.
pub fn rust_path_through_a_module_of_a_binary_root_converges_as_its_mod_line_moves_out_of_an_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file(
            "src/main.rs",
            "mod p;\nmod inner {\n    pub fn i() {}\n    mod x;\n}\nfn main() {}\n",
        )
        .file("src/p.rs", "pub fn go_p() {\n    crate::x::w();\n}\n")
        .file("src/x.rs", "pub fn w() {}\n")
        .write(
            "src/main.rs",
            "mod p;\nmod x;\nmod inner {\n    pub fn i() {}\n}\nfn main() {}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/x.rs")
        .edge_after("function go_p", "calls", "function w @src/x.rs")
}

/// The binary root `src/main.rs` declares `mod x;` at its top level, and
/// `src/p.rs` calls `crate::inner::x::w()`, which `src/inner/x.rs` holds;
/// the `mod x;` moves into the root's inline module `inner`, which then
/// holds that file, so the call reaches it.
pub fn rust_path_through_an_inline_module_of_a_binary_root_converges_as_a_mod_line_moves_into_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod p;\nmod x;\nmod inner {\n    pub fn i() {}\n}\nfn main() {}\n",
        )
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::inner::x::w();\n}\n",
        )
        .file("src/x.rs", "pub fn w() {}\n")
        .write(
            "src/main.rs",
            "mod p;\nmod inner {\n    pub fn i() {}\n    mod x;\n}\nfn main() {}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/inner/x.rs")
        .edge_after("function go_p", "calls", "function w @src/inner/x.rs")
}

/// And as it moves back.
pub fn rust_path_through_an_inline_module_of_a_binary_root_converges_as_a_mod_line_moves_out_of_it()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/inner/x.rs", "pub fn w() {}\n")
        .file(
            "src/main.rs",
            "mod p;\nmod inner {\n    pub fn i() {}\n    mod x;\n}\nfn main() {}\n",
        )
        .file(
            "src/p.rs",
            "pub fn go_p() {\n    crate::inner::x::w();\n}\n",
        )
        .file("src/x.rs", "pub fn w() {}\n")
        .write(
            "src/main.rs",
            "mod p;\nmod x;\nmod inner {\n    pub fn i() {}\n}\nfn main() {}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/inner/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/inner/x.rs")
}

/// `src/o.rs` holds two inline modules `inner` (`#[cfg(unix)]` and
/// `#[cfg(not(unix))]`), the second with `pub use crate::a::x;`, and
/// `src/p.rs` calls `x::w()` through `use crate::o::inner::*;`, which
/// reads the first; the first gains the same `use`, and the call reaches
/// `w` in `src/a/x.rs`. The file holds the same `use` lines in its inline
/// modules of that name before and after.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above with `pub use crate::a::*;`, which brings in the
/// module `x` of `src/a.rs`.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_glob_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_glob_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::*;\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// Both inline modules `inner` hold `pub use crate::a::x;`, the second
/// beside a private `mod x;` too; the first gains that `mod x;`, which a
/// glob from outside finds ahead of the import and sees as no module, so
/// the call `x::w()` in `src/p.rs` is left unresolved.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_private_mod_line_of_its_use_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_private_mod_line_of_its_use_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::inner::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The second inline module `inner` declares `pub mod x;`, which
/// `src/o/inner/x.rs` holds; the first declares it too, and the call
/// `x::w()` in `src/p.rs` through `use crate::o::inner::*;` reaches it.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_mod_line_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod x;\n    pub fn f2() {}\n}\n")
        .file("src/o/inner/x.rs", "pub fn w() {}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod x;\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/o/inner/x.rs")
        .edge_after("function go_p", "calls", "function w @src/o/inner/x.rs")
}

/// And as it loses it again.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_mod_line_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod x;\n    pub fn f2() {}\n}\n")
        .file("src/o/inner/x.rs", "pub fn w() {}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod x;\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/o/inner/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/o/inner/x.rs")
}

/// `crate::o::inner::x::w()` in `src/p.rs` reaches `w` in `src/a/x.rs`
/// through the `pub use crate::a::x;` of the first of two inline modules
/// `inner` of `src/o.rs`; the `use` moves to the second, which a path does
/// not read, and the call is left unresolved.
pub fn rust_path_into_the_first_of_two_inline_modules_of_one_name_converges_as_its_pub_use_of_a_module_moves_to_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\npub mod q;\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::inner::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it moves back.
pub fn rust_path_into_the_first_of_two_inline_modules_of_one_name_converges_as_its_pub_use_of_a_module_moves_back_from_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\npub mod q;\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::inner::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The first of two inline modules `inner` holds `pub use crate::a::x;`
/// beside a private `mod x;`, which a glob from outside sees as no module;
/// the `mod x;` moves to the second, and `x::w()` in `src/p.rs` through
/// `use crate::o::inner::*;` reaches `w` in `src/a/x.rs`.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_a_private_mod_line_beside_its_pub_use_moves_to_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\npub mod q;\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    mod x;\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it moves back.
pub fn rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_a_private_mod_line_beside_its_pub_use_moves_back_from_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\npub mod q;\n")
        .file("src/a/q.rs", "pub fn w() {}\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    mod x;\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub use crate::a::x;\n    mod x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The inline module `deep`, which holds only `pub use crate::a::x;`,
/// moves from the first of two inline modules `inner` of `src/o.rs` to the
/// second, so `x::w()` through `use crate::o::inner::deep::*;` in
/// `src/p.rs` finds no module `deep`.
pub fn rust_glob_of_a_use_only_inline_module_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_moves_to_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub mod deep {\n        pub use crate::a::x;\n    }\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::deep::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod deep {\n        pub use crate::a::x;\n    }\n    pub fn f2() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it moves back.
pub fn rust_glob_of_a_use_only_inline_module_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_moves_back_from_the_second()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub mod deep {\n        pub use crate::a::x;\n    }\n    pub fn f2() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::deep::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    pub mod deep {\n        pub use crate::a::x;\n    }\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub fn f2() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` holds two private inline modules `imp` (cfg alternatives)
/// and `pub use imp::*;`, as tokio's scheduler counters do; the second
/// holds `pub use crate::a::x;` and the first gains it, so `x::w()` in
/// `src/p.rs` through `use crate::o::*;` reaches `w` in `src/a/x.rs`.
pub fn rust_glob_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_glob_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "use crate::o::*;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above, read as `crate::o::x::w()`.
pub fn rust_path_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_path_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above, read through `use crate::o::x;`.
pub fn rust_use_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "use crate::o::x;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as it loses it again.
pub fn rust_use_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .file("src/p.rs", "use crate::o::x;\npub fn go_p() {\n    x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\nmod imp {\n    pub fn f1() {}\n}\n#[cfg(not(unix))]\nmod imp {\n    pub use crate::a::x;\n    pub fn f1() {}\n}\npub use imp::*;\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` holds `#[cfg(unix)] pub use crate::a::x;` and `#[cfg(not(unix))]
/// pub use crate::b::x;`, and `crate::o::x::w()` in `src/p.rs` walks
/// through the first `use` that names a module, `src/a/x.rs`, which holds
/// `w`; the two swap, so the path walks into `src/b/x.rs`, which holds no
/// `w`. The file holds the same `use`s in another order.
pub fn rust_path_through_the_first_of_two_pub_uses_of_one_name_converges_as_they_swap() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_path_through_the_first_of_two_pub_uses_of_one_name_converges_as_they_swap_back() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above in the inline module `inner`, read by `x::w()`
/// through `use crate::o::inner::*;`.
pub fn rust_glob_of_an_inline_module_with_two_pub_uses_of_one_name_converges_as_they_swap() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "pub mod inner {\n    #[cfg(unix)]\n    pub use crate::a::x;\n    #[cfg(not(unix))]\n    pub use crate::b::x;\n    pub fn pad() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "pub mod inner {\n    #[cfg(unix)]\n    pub use crate::b::x;\n    #[cfg(not(unix))]\n    pub use crate::a::x;\n    pub fn pad() {}\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_glob_of_an_inline_module_with_two_pub_uses_of_one_name_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "pub mod inner {\n    #[cfg(unix)]\n    pub use crate::b::x;\n    #[cfg(not(unix))]\n    pub use crate::a::x;\n    pub fn pad() {}\n}\n")
        .file("src/p.rs", "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "pub mod inner {\n    #[cfg(unix)]\n    pub use crate::a::x;\n    #[cfg(not(unix))]\n    pub use crate::b::x;\n    pub fn pad() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above in the first of two inline modules `inner` (cfg
/// alternatives; the second holds `pub use crate::a::x;` alone), read by
/// `x::w()` through `use crate::o::inner::x;`.
pub fn rust_use_through_the_first_of_two_inline_modules_of_one_name_with_two_pub_uses_of_one_name_converges_as_they_swap()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    #[cfg(unix)]\n    pub use crate::a::x;\n    #[cfg(not(unix))]\n    pub use crate::b::x;\n    pub fn pad() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n}\n")
        .file("src/p.rs", "use crate::o::inner::x;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    #[cfg(unix)]\n    pub use crate::b::x;\n    #[cfg(not(unix))]\n    pub use crate::a::x;\n    pub fn pad() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_use_through_the_first_of_two_inline_modules_of_one_name_with_two_pub_uses_of_one_name_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    #[cfg(unix)]\n    pub use crate::b::x;\n    #[cfg(not(unix))]\n    pub use crate::a::x;\n    pub fn pad() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n}\n")
        .file("src/p.rs", "use crate::o::inner::x;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "")
        .write("src/o.rs", "#[cfg(unix)]\npub mod inner {\n    #[cfg(unix)]\n    pub use crate::a::x;\n    #[cfg(not(unix))]\n    pub use crate::b::x;\n    pub fn pad() {}\n}\n#[cfg(not(unix))]\npub mod inner {\n    pub use crate::a::x;\n}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the first case, read by `x::w()` through `use crate::q::*;`, whose
/// module passes on `crate::o` by `pub use crate::o::*;`.
pub fn rust_glob_chain_to_two_pub_uses_of_one_name_converges_as_they_swap() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .file("src/p.rs", "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_glob_chain_to_two_pub_uses_of_one_name_converges_as_they_swap_back() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .file("src/p.rs", "use crate::q::*;\npub fn go_p() {\n    x::w();\n}\n")
        .file("src/q.rs", "pub use crate::o::*;\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` holds `use crate::a::x;` and `use crate::b::x;` (cfg
/// alternatives, private), which its child `src/o/child.rs` reads by
/// `super::x::w()`; the two swap.
pub fn rust_super_path_through_two_private_uses_of_one_name_converges_as_they_swap() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::a::x;\n#[cfg(not(unix))]\nuse crate::b::x;\npub fn pad() {}\n")
        .file("src/o/child.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/p.rs", "")
        .file("src/q.rs", "")
        .write("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::b::x;\n#[cfg(not(unix))]\nuse crate::a::x;\npub fn pad() {}\n")
        .edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_super_path_through_two_private_uses_of_one_name_converges_as_they_swap_back() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n")
        .file("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::b::x;\n#[cfg(not(unix))]\nuse crate::a::x;\npub fn pad() {}\n")
        .file("src/o/child.rs", "pub fn go_c() {\n    super::x::w();\n}\n")
        .file("src/p.rs", "")
        .file("src/q.rs", "")
        .write("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::a::x;\n#[cfg(not(unix))]\nuse crate::b::x;\npub fn pad() {}\n")
        .no_edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` holds `pub use crate::a as m;` and `pub use crate::b as m;`
/// (cfg alternatives), read by `crate::o::m::x::w()`; the two swap.
pub fn rust_path_through_two_pub_uses_renaming_modules_to_one_name_converges_as_they_swap() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::a as m;\n#[cfg(not(unix))]\npub use crate::b as m;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::m::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::b as m;\n#[cfg(not(unix))]\npub use crate::a as m;\npub fn pad() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_path_through_two_pub_uses_renaming_modules_to_one_name_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::b as m;\n#[cfg(not(unix))]\npub use crate::a as m;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::m::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::a as m;\n#[cfg(not(unix))]\npub use crate::b as m;\npub fn pad() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// As the case above with private `use`s, read by `super::m::x::w()` in
/// the child `src/o/child.rs`.
pub fn rust_super_path_through_two_private_uses_renaming_modules_to_one_name_converges_as_they_swap()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::a as m;\n#[cfg(not(unix))]\nuse crate::b as m;\npub fn pad() {}\n")
        .file("src/o/child.rs", "pub fn go_c() {\n    super::m::x::w();\n}\n")
        .file("src/p.rs", "")
        .write("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::b as m;\n#[cfg(not(unix))]\nuse crate::a as m;\npub fn pad() {}\n")
        .edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_super_path_through_two_private_uses_renaming_modules_to_one_name_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::b as m;\n#[cfg(not(unix))]\nuse crate::a as m;\npub fn pad() {}\n")
        .file("src/o/child.rs", "pub fn go_c() {\n    super::m::x::w();\n}\n")
        .file("src/p.rs", "")
        .write("src/o.rs", "pub mod child;\n#[cfg(unix)]\nuse crate::a as m;\n#[cfg(not(unix))]\nuse crate::b as m;\npub fn pad() {}\n")
        .no_edge_before("function go_c", "calls", "function w @src/a/x.rs")
        .edge_after("function go_c", "calls", "function w @src/a/x.rs")
}

/// The first case with `pub(crate) use crate::a::x;` beside `pub use
/// crate::b::x;`; the two swap, each keeping its reach.
pub fn rust_path_through_two_uses_of_one_name_of_two_reaches_converges_as_they_swap() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub(crate) use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub(crate) use crate::a::x;\npub fn pad() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_path_through_two_uses_of_one_name_of_two_reaches_converges_as_they_swap_back() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub(crate) use crate::a::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub(crate) use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// The first case with a function between the two `use`s.
pub fn rust_path_through_two_pub_uses_of_one_name_with_an_item_between_converges_as_they_swap()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\npub fn between() {}\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\npub fn between() {}\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .no_edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// And as they swap back.
pub fn rust_path_through_two_pub_uses_of_one_name_with_an_item_between_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub mod x;\n")
        .file("src/a/x.rs", "pub fn w() {}\n")
        .file("src/b.rs", "pub mod x;\n")
        .file("src/b/x.rs", "pub fn v() {}\n")
        .file("src/lib.rs", "pub mod a;\npub mod b;\npub mod o;\npub mod p;\n")
        .file("src/o.rs", "#[cfg(unix)]\npub use crate::b::x;\npub fn between() {}\n#[cfg(not(unix))]\npub use crate::a::x;\npub fn pad() {}\n")
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::x::w();\n}\n")
        .write("src/o.rs", "#[cfg(unix)]\npub use crate::a::x;\npub fn between() {}\n#[cfg(not(unix))]\npub use crate::b::x;\npub fn pad() {}\n")
        .no_edge_before("function go_p", "calls", "function w @src/a/x.rs")
        .edge_after("function go_p", "calls", "function w @src/a/x.rs")
}

/// `src/o.rs` holds `pub use crate::a::*;` and `pub use crate::b::*;`,
/// both of which bring in a function `f`, and `crate::o::f()` in
/// `src/p.rs` links the one the first glob brings in; the globs swap.
pub fn rust_path_through_two_pub_globs_bringing_in_one_name_converges_as_they_swap() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn f() {}\n")
        .file("src/b.rs", "pub fn f() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::a::*;\npub use crate::b::*;\npub fn pad() {}\n",
        )
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::f();\n}\n")
        .file("src/q.rs", "")
        .write(
            "src/o.rs",
            "pub use crate::b::*;\npub use crate::a::*;\npub fn pad() {}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/a.rs")
        .no_edge_before("function go_p", "calls", "function f @src/b.rs")
        .edge_after("function go_p", "calls", "function f @src/b.rs")
        .no_edge_after("function go_p", "calls", "function f @src/a.rs")
}

/// And as they swap back.
pub fn rust_path_through_two_pub_globs_bringing_in_one_name_converges_as_they_swap_back() -> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn f() {}\n")
        .file("src/b.rs", "pub fn f() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file(
            "src/o.rs",
            "pub use crate::b::*;\npub use crate::a::*;\npub fn pad() {}\n",
        )
        .file("src/p.rs", "pub fn go_p() {\n    crate::o::f();\n}\n")
        .file("src/q.rs", "")
        .write(
            "src/o.rs",
            "pub use crate::a::*;\npub use crate::b::*;\npub fn pad() {}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/b.rs")
        .no_edge_before("function go_p", "calls", "function f @src/a.rs")
        .edge_after("function go_p", "calls", "function f @src/a.rs")
        .no_edge_after("function go_p", "calls", "function f @src/b.rs")
}

/// As the case above in the inline module `inner`, read through `use
/// crate::o::inner::f;`.
pub fn rust_use_through_two_pub_globs_of_an_inline_module_bringing_in_one_name_converges_as_they_swap()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn f() {}\n")
        .file("src/b.rs", "pub fn f() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::*;\n    pub use crate::b::*;\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::f;\npub fn go_p() {\n    f();\n}\n",
        )
        .file("src/q.rs", "")
        .write(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::b::*;\n    pub use crate::a::*;\n}\n",
        )
        .edge_before("file:src/p.rs", "imports", "function f @src/a.rs")
        .no_edge_before("file:src/p.rs", "imports", "function f @src/b.rs")
        .edge_after("file:src/p.rs", "imports", "function f @src/b.rs")
        .no_edge_after("file:src/p.rs", "imports", "function f @src/a.rs")
}

/// And as they swap back.
pub fn rust_use_through_two_pub_globs_of_an_inline_module_bringing_in_one_name_converges_as_they_swap_back()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/a.rs", "pub fn f() {}\n")
        .file("src/b.rs", "pub fn f() {}\n")
        .file(
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n",
        )
        .file(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::b::*;\n    pub use crate::a::*;\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::inner::f;\npub fn go_p() {\n    f();\n}\n",
        )
        .file("src/q.rs", "")
        .write(
            "src/o.rs",
            "pub mod inner {\n    pub use crate::a::*;\n    pub use crate::b::*;\n}\n",
        )
        .edge_before("file:src/p.rs", "imports", "function f @src/b.rs")
        .no_edge_before("file:src/p.rs", "imports", "function f @src/a.rs")
        .edge_after("file:src/p.rs", "imports", "function f @src/a.rs")
        .no_edge_after("file:src/p.rs", "imports", "function f @src/b.rs")
}

/// `src/o.rs` declares `#[path = "zz.rs"] mod x;`, which a glob from
/// outside sees as no module, so `use x::w;` beside `use crate::o::*;` in
/// `src/p.rs` names nothing; the `mod x;` moves into the inline module
/// `inner`, the top level declares no `x`, the walk can't follow the
/// `#[path]` module of that name, and the call `w()` is left to name
/// matching. The file declares the same `#[path]` module by name.
pub fn rust_use_through_a_glob_beside_a_private_path_module_converges_as_it_moves_into_an_inline_module()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "#[path = \"zz.rs\"]\nmod x;\npub mod inner {}\n",
        )
        .file("src/o/inner/zz.rs", "pub fn w() {}\n")
        .file("src/o/zz.rs", "pub fn w() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse x::w;\npub fn go_p() {\n    w();\n}\n",
        )
        .write(
            "src/o.rs",
            "pub mod inner {\n    #[path = \"zz.rs\"]\n    mod x;\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function w @src/o/inner/zz.rs")
        .edge_after("function go_p", "calls", "function w @src/o/inner/zz.rs")
}

/// And as it moves back.
pub fn rust_use_through_a_glob_beside_a_private_path_module_converges_as_it_moves_back_out() -> Case
{
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file(
            "src/o.rs",
            "pub mod inner {\n    #[path = \"zz.rs\"]\n    mod x;\n}\n",
        )
        .file("src/o/inner/zz.rs", "pub fn w() {}\n")
        .file("src/o/zz.rs", "pub fn w() {}\n")
        .file(
            "src/p.rs",
            "use crate::o::*;\nuse x::w;\npub fn go_p() {\n    w();\n}\n",
        )
        .write(
            "src/o.rs",
            "#[path = \"zz.rs\"]\nmod x;\npub mod inner {}\n",
        )
        .edge_before("function go_p", "calls", "function w @src/o/inner/zz.rs")
        .no_edge_after("function go_p", "calls", "function w @src/o/inner/zz.rs")
}

/// `src/o/q.rs` declares `pub(super) fn f() {}` at its top level and in
/// its inline module `inner`, and `src/p.rs` calls `f()` through `use
/// crate::o::q::*;`, which sees neither; the top level's turns `pub`, which
/// the glob brings in. The file holds a `pub(super)` item `f` either way.
pub fn rust_glob_from_outside_of_a_restricted_item_beside_an_inline_namesake_converges_as_it_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// As the case above with `pub(in crate::o)`.
pub fn rust_glob_from_outside_of_a_pub_in_item_beside_an_inline_namesake_converges_as_it_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub(in crate::o) fn f() {}\npub mod inner {\n    pub(in crate::o) fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub fn f() {}\npub mod inner {\n    pub(in crate::o) fn f() {}\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// `src/o/q.rs` declares `pub(super) fn f() {}` at its top level,
/// `pub(crate) fn f() {}` in its inline module `inner` and `pub(super) fn
/// f() {}` in its inline module `other`; the top level's turns
/// `pub(crate)`, which the glob of `src/p.rs` sees. The file holds the same
/// reaches of items `f`.
pub fn rust_glob_from_outside_of_a_restricted_item_beside_two_inline_namesakes_converges_as_its_reach_widens()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file("src/o/q.rs", "pub(super) fn f() {}\npub mod inner {\n    pub(crate) fn f() {}\n}\npub mod other {\n    pub(super) fn f() {}\n}\n")
        .file("src/p.rs", "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n")
        .write("src/o/q.rs", "pub(crate) fn f() {}\npub mod inner {\n    pub(crate) fn f() {}\n}\npub mod other {\n    pub(super) fn f() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// `src/o/q.rs` declares `pub(super) fn f() {}` at its top level and in
/// its inline module `inner`; `inner`'s turns `pub`, which `use
/// crate::o::q::inner::*;` in `src/p.rs` brings in.
pub fn rust_glob_from_outside_of_an_inline_restricted_item_beside_a_namesake_converges_as_it_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::inner::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub fn f() {}\n}\n",
        )
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:3")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:3")
}

/// `src/o/q.rs` holds two inline modules `imp` (cfg alternatives), each
/// with `pub(super) fn f() {}`; the first's turns `pub`, which `use
/// crate::o::q::imp::*;` in `src/p.rs` brings in.
pub fn rust_glob_from_outside_of_the_first_of_two_inline_modules_of_one_name_with_a_restricted_item_converges_as_it_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file("src/o/q.rs", "#[cfg(unix)]\npub mod imp {\n    pub(super) fn f() {}\n}\n#[cfg(not(unix))]\npub mod imp {\n    pub(super) fn f() {}\n}\n")
        .file("src/p.rs", "use crate::o::q::imp::*;\npub fn go_p() {\n    f();\n}\n")
        .write("src/o/q.rs", "#[cfg(unix)]\npub mod imp {\n    pub fn f() {}\n}\n#[cfg(not(unix))]\npub mod imp {\n    pub(super) fn f() {}\n}\n")
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:3")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:3")
}

/// `src/o/q.rs` declares `pub(super) fn f() {}` twice at its top level
/// (cfg alternatives), and `src/p.rs` calls `f()` through `use
/// crate::o::q::*;`, which sees neither; the first turns `pub`. The file
/// holds a `pub(super)` item `f` at its top level either way.
pub fn rust_glob_from_outside_of_the_first_of_two_restricted_items_of_one_name_converges_as_it_turns_pub()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "#[cfg(unix)]\npub(super) fn f() {}\n#[cfg(not(unix))]\npub(super) fn f() {}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "#[cfg(unix)]\npub fn f() {}\n#[cfg(not(unix))]\npub(super) fn f() {}\n",
        )
        .no_edge_before("function go_p", "calls", "function f @src/o/q.rs:2")
        .edge_after("function go_p", "calls", "function f @src/o/q.rs:2")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_a_restricted_item_beside_an_inline_namesake_converges_as_it_turns_restricted_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_a_pub_in_item_beside_an_inline_namesake_converges_as_it_turns_restricted_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub fn f() {}\npub mod inner {\n    pub(in crate::o) fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub(in crate::o) fn f() {}\npub mod inner {\n    pub(in crate::o) fn f() {}\n}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_a_restricted_item_beside_two_inline_namesakes_converges_as_its_reach_narrows_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file("src/o/q.rs", "pub(crate) fn f() {}\npub mod inner {\n    pub(crate) fn f() {}\n}\npub mod other {\n    pub(super) fn f() {}\n}\n")
        .file("src/p.rs", "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n")
        .write("src/o/q.rs", "pub(super) fn f() {}\npub mod inner {\n    pub(crate) fn f() {}\n}\npub mod other {\n    pub(super) fn f() {}\n}\n")
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:1")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:1")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_an_inline_restricted_item_beside_a_namesake_converges_as_it_turns_restricted_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub fn f() {}\n}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::inner::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "pub(super) fn f() {}\npub mod inner {\n    pub(super) fn f() {}\n}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:3")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:3")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_the_first_of_two_inline_modules_of_one_name_with_a_restricted_item_converges_as_it_turns_restricted_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file("src/o/q.rs", "#[cfg(unix)]\npub mod imp {\n    pub fn f() {}\n}\n#[cfg(not(unix))]\npub mod imp {\n    pub(super) fn f() {}\n}\n")
        .file("src/p.rs", "use crate::o::q::imp::*;\npub fn go_p() {\n    f();\n}\n")
        .write("src/o/q.rs", "#[cfg(unix)]\npub mod imp {\n    pub(super) fn f() {}\n}\n#[cfg(not(unix))]\npub mod imp {\n    pub(super) fn f() {}\n}\n")
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:3")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:3")
}

/// And back again: the edge from `src/p.rs` into the changed file
/// re-resolves with that file, so this way converges whatever the row
/// records.
pub fn rust_glob_from_outside_of_the_first_of_two_restricted_items_of_one_name_converges_as_it_turns_restricted_again()
-> Case {
    Case::new(Change::ReexportEdit, &[Language::Rust])
        .file("Cargo.toml", RUST_APP_2021_MANIFEST)
        .file("src/lib.rs", "pub mod o;\npub mod p;\n")
        .file("src/o.rs", "pub mod q;\n")
        .file(
            "src/o/q.rs",
            "#[cfg(unix)]\npub fn f() {}\n#[cfg(not(unix))]\npub(super) fn f() {}\n",
        )
        .file(
            "src/p.rs",
            "use crate::o::q::*;\npub fn go_p() {\n    f();\n}\n",
        )
        .write(
            "src/o/q.rs",
            "#[cfg(unix)]\npub(super) fn f() {}\n#[cfg(not(unix))]\npub(super) fn f() {}\n",
        )
        .edge_before("function go_p", "calls", "function f @src/o/q.rs:2")
        .no_edge_after("function go_p", "calls", "function f @src/o/q.rs:2")
}
