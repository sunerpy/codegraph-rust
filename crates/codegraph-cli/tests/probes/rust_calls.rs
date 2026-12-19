//! What a Rust call is named, through the real pipeline: a turbofish call
//! names the function it wraps (upstream `rust-turbofish-calls`, #2720), and
//! a call written in the arguments of an expression macro links as it does
//! outside one (`rust-macro-calls`, #3384), both at `461a5d87`.

use crate::support::{Graph, Project};

/// `qualifiedName` of every call target of the function or method `name`,
/// sorted (upstream's `callees`).
fn callees(graph: &Graph, name: &str) -> Vec<String> {
    let from: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.name == name && matches!(node.kind.as_str(), "function" | "method"))
        .map(|node| node.id.as_str())
        .collect();
    assert!(!from.is_empty(), "no function {name}\n{}", graph.report());
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && from.contains(&edge.source.as_str()))
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| node.qualified_name.clone())
        .collect();
    out.sort();
    out
}

/// `kind qualifiedName` of every `calls` and `references` edge out of the
/// function or method `name`, sorted (upstream's `outOf`).
fn out_of(graph: &Graph, name: &str) -> Vec<String> {
    let from: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.name == name && matches!(node.kind.as_str(), "function" | "method"))
        .map(|node| node.id.as_str())
        .collect();
    assert!(!from.is_empty(), "no function {name}\n{}", graph.report());
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| matches!(edge.kind.as_str(), "calls" | "references"))
        .filter(|edge| from.contains(&edge.source.as_str()))
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!("{} {}", edge.kind, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

const TURBOFISH_MAIN: &str = "pub struct Store {
    cache: Cache,
}

impl Store {
    pub fn get<T>(&self) -> Option<T> { None }

    pub fn own(&self) {
        let _ = self.get::<u16>();
        let _ = self.cache.load::<u8>();
    }
}

pub struct Cache;

impl Cache {
    pub fn load<T>(&self) -> Option<T> { None }
}

/// A distractor: another `get` the typed receiver must win over.
pub struct Other;

impl Other {
    pub fn get<T>(&self) -> Option<T> { None }
}

pub struct Pool<T> {
    items: Vec<T>,
}

impl<T> Pool<T> {
    pub fn new() -> Pool<T> { Pool { items: Vec::new() } }
    pub fn create<U>() -> Pool<T> { Pool { items: Vec::new() } }
    pub fn len(&self) -> usize { self.items.len() }
}

pub fn helper<T>() -> u8 { 0 }

pub fn run<F>(f: F) -> u8 { 0 }

pub fn calls(s: &Store) {
    let _ = s.get::<u32>();
    let _ = helper::<Vec<u8>>();
    let _ = Pool::<u8>::new();
    let _ = Pool::<u8>::create::<u16>();
    let _ = run::<fn() -> u8>(helper::<u8>);
}

pub fn chains() -> usize {
    Pool::<u8>::new().len() + Pool::<u8>::create::<u16>().len()
}

fn main() {}
";

/// Upstream #2720 (`rust-turbofish-calls.test.ts`, all five cases): a call
/// written with a turbofish calls the function the turbofish wraps, on a
/// typed receiver, on `self` or a field of it, through a path and through an
/// associated-function chain, and no call reference keeps the type
/// arguments.
#[test]
fn pr2720_a_turbofish_call_reaches_the_function_it_wraps() {
    let project = Project::new()
        .file(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .file("src/main.rs", TURBOFISH_MAIN)
        .index();
    let graph = project.graph();
    let report = graph.report();
    let calls = callees(graph, "calls");
    // A method call on a typed local reaches its type's method.
    assert!(
        calls.contains(&"Store::get".to_string()),
        "{calls:?}\n{report}"
    );
    assert!(
        !calls.contains(&"Other::get".to_string()),
        "{calls:?}\n{report}"
    );
    // A free function and a path call reach what they name.
    for name in ["helper", "run", "Pool::new", "Pool::create"] {
        assert!(
            calls.contains(&name.to_string()),
            "{name}: {calls:?}\n{report}"
        );
    }
    // A call on self or on a field of self reaches the method.
    assert_eq!(
        callees(graph, "own"),
        ["Cache::load", "Store::get"],
        "{report}"
    );
    // A chain through a turbofish path reaches the method of what it returns.
    assert_eq!(
        callees(graph, "chains"),
        ["Pool::create", "Pool::len", "Pool::len", "Pool::new"],
        "{report}"
    );
    // No call reference keeps type arguments: none left unresolved, and the
    // linked ones are named above by what they wrap.
    let kept: Vec<&str> = graph
        .unresolved
        .iter()
        .filter(|reference| reference.reference_kind == "calls")
        .map(|reference| reference.reference_name.as_str())
        .filter(|name| name.contains("::<"))
        .collect();
    assert!(kept.is_empty(), "{kept:?}\n{report}");
}

const MACRO_ISSUE: &str = "use serde_json::json;
use std::fmt;

pub enum Code {
    Bad,
    Good,
}

impl Code {
    pub fn is_known(self) -> bool {
        matches!(self, Code::Bad | Code::Good)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Code::Bad => \"bad\",
            Code::Good => \"good\",
        }
    }
}

pub struct Error {
    code: Code,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, \"error {}\", self.code.as_str())
    }
}

fn label() -> String {
    \"x\".to_string()
}

fn count() -> usize {
    3
}

fn size() -> usize {
    2
}

fn in_format() -> String {
    format!(\"label {}\", label())
}

fn in_assert() {
    assert_eq!(count(), 3);
}

fn in_vec() -> Vec<bool> {
    vec![false; size()]
}

fn in_json() -> serde_json::Value {
    json!({\"label\": label(), \"count\": count()})
}

fn plain() -> String {
    label()
}

fn main() {
    let e = Error { code: Code::Good };
    println!(\"{e} {} {} {:?}\", in_format(), plain(), in_vec());
    in_assert();
    let _ = in_json();
    let _ = Code::Good.is_known();
}
";

fn macro_project(main: &str) -> crate::support::Indexed {
    Project::new()
        .file(
            "Cargo.toml",
            "[package]\nname = \"repro_macro\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nserde_json = \"1\"\n",
        )
        .file("src/main.rs", main)
        .index()
}

/// Upstream #3384 (`rust-macro-calls.test.ts`, "links the issue's calls"):
/// the calls written in `format!`, `assert_eq!`, `vec!`, `json!`, `write!`
/// and `println!` link as they do outside a macro.
#[test]
fn pr3384_calls_in_an_expression_macros_arguments_link() {
    let project = macro_project(MACRO_ISSUE);
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(out_of(graph, "in_format"), ["calls label"], "{report}");
    assert_eq!(out_of(graph, "in_assert"), ["calls count"], "{report}");
    assert_eq!(out_of(graph, "in_vec"), ["calls size"], "{report}");
    assert_eq!(
        out_of(graph, "in_json"),
        ["calls count", "calls label"],
        "{report}"
    );
    assert!(
        out_of(graph, "fmt").contains(&"calls Code::as_str".to_string()),
        "{report}"
    );
    let main = out_of(graph, "main");
    for call in ["calls in_format", "calls in_vec", "calls plain"] {
        assert!(
            main.contains(&call.to_string()),
            "{call}: {main:?}\n{report}"
        );
    }
}

/// Upstream #3384 ("references an enum through the variants of a matches!
/// pattern"): each variant path of the pattern references its enum.
#[test]
fn pr3384_a_matches_pattern_references_the_enum_of_its_variants() {
    let project = macro_project(MACRO_ISSUE);
    let graph = project.graph();
    let mut known = out_of(graph, "is_known");
    known.dedup();
    assert_eq!(known, ["references Code"], "{}", graph.report());
}

/// Upstream #3384 ("leaves a macro with a syntax of its own, a pattern's
/// tuple variant and a literal's method alone"), with this port's negatives:
/// a string's text and a `macro_rules!` body make no call, and a project's
/// own macro is not read, as an argument of an expression macro either.
#[test]
fn pr3384_a_dsl_macro_a_patterns_tuple_variant_and_a_literals_method_make_no_call() {
    let project = macro_project(
        "macro_rules! dsl { ($($t:tt)*) => { helper(); }; }
fn helper() -> u8 { 1 }
fn other() -> u8 { 2 }
fn guarded(x: Option<u8>) -> bool {
    matches!(x, Some(helper) if other() > 0)
}
fn untouched() {
    dsl!(helper() => other());
    println!(\"{}\", dsl!(helper()));
    let _ = format!(\"{}\", \"s\".len());
}
fn quoted() {
    println!(\"helper() {}\", \"other()\");
    assert!(true, \"{}\", 'x'.is_alphabetic());
}
fn main() { let _ = guarded(None); untouched(); quoted(); }
",
    );
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(out_of(graph, "guarded"), ["calls other"], "{report}");
    assert_eq!(out_of(graph, "untouched"), Vec::<String>::new(), "{report}");
    assert_eq!(out_of(graph, "quoted"), Vec::<String>::new(), "{report}");
}

/// The macro shapes upstream's `torture.rs` adds with #3384, read as this
/// port's call extractor names them outside a macro: a method on a field
/// chain that is not `self`'s keeps its bare name, a path call drops its
/// turbofish, a variant path no call follows references its enum, and a
/// `matches!` guard's method call is read, its pattern's binding not.
#[test]
fn pr3384_torture_shapes_name_what_the_call_extractor_names() {
    let project = Project::new()
        .file(
            "Cargo.toml",
            "[package]\nname = \"torture\"\nversion = \"0.1.0\"\n",
        )
        .file("src/m.rs", "pub fn size<T>(n: u8) -> u8 {\n    n\n}\n")
        .file(
            "src/main.rs",
            "pub struct Inner;
impl Inner { pub fn b(&self) -> u8 { 0 } }
pub struct Vis { pub a: Inner }
pub enum Mode { A }
impl Mode { pub fn flip(&self) -> u8 { 0 } }
mod m;
fn label() -> u8 { 0 }
fn count() -> u8 { 0 }
fn make() -> u8 { 0 }
fn not_read() -> u8 { 0 }
fn at_all() -> u8 { 0 }
fn macro_calls(v: &Vis, x: Option<u8>) {
    println!(\"{} {}\", label(), v.a.b());
    assert_eq!(count(), m::size::<u8>(2), \"{}\", Mode::A.flip());
    let _ = vec![make(); 3];
    let _ = matches!(x, Some(n) if n.is_power_of_two());
    other_macro!(not_read(), at_all());
}
fn main() {}
",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    let out = out_of(graph, "macro_calls");
    for edge in [
        "calls label",
        "calls count",
        "calls size",
        "calls make",
        "references Mode",
    ] {
        assert!(out.contains(&edge.to_string()), "{edge}: {out:?}\n{report}");
    }
    for edge in ["calls not_read", "calls at_all"] {
        assert!(
            !out.contains(&edge.to_string()),
            "{edge}: {out:?}\n{report}"
        );
    }
    // A pattern's binding is no call, and no macro call keeps a turbofish.
    let refs: Vec<&str> = graph
        .unresolved
        .iter()
        .filter(|reference| reference.reference_kind == "calls")
        .map(|reference| reference.reference_name.as_str())
        .collect();
    assert!(
        !refs.iter().any(|name| name.contains("::<") || *name == "n"),
        "{refs:?}\n{report}"
    );
}
