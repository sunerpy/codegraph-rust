//! The Rust cases of the plan's PR-RS1: calls in an expression macro's
//! arguments, `use` bindings by scope and module paths through the crate's
//! module tree. `cases.rs` re-exports them, so `main.rs` registers them in its
//! `matrix!` list like the rest.

use codegraph_core::types::Language;

use crate::{Case, Change};

const RUST_APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";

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
