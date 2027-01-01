//! Macro-written C++ definitions at their invocation sites (upstream #2605).

use codegraph_core::node_id::generate_node_id;
use codegraph_core::types::{EdgeKind, ExtractionResult, Language, NodeKind};
use codegraph_extract::extract_source;

fn extract(source: &str) -> ExtractionResult {
    extract_source("m.cc", source, Some(Language::Cpp))
}

fn methods(source: &str) -> Vec<String> {
    extract(source)
        .nodes
        .into_iter()
        .filter(|n| n.kind == NodeKind::Method)
        .map(|n| n.qualified_name)
        .collect()
}

#[test]
fn method_ids_use_the_invocations_utf16_column_and_ranges_use_bytes() {
    let prefix = "DEFINE_READ(A) /*雪🐈*/ ";
    let call = "DEFINE_READ(B)";
    let src = format!("#define DEFINE_READ(C) int C::read() {{ return 0; }}\r\n{prefix}{call}\r\n");
    let out = extract(&src);
    let read: Vec<_> = out
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Method && n.name == "read")
        .collect();
    assert_eq!(read.len(), 2, "{:?}", out.nodes);
    let base = generate_node_id("m.cc", NodeKind::Method, "read", 2);
    assert_eq!(read[0].id, base);
    assert_eq!(
        read[1].id,
        format!("{base}:{}", prefix.encode_utf16().count())
    );
    assert_eq!(
        (&read[0].qualified_name[..], &read[1].qualified_name[..]),
        ("A::read", "B::read")
    );
    assert_eq!(
        (
            read[1].start_line,
            read[1].start_column,
            read[1].end_line,
            read[1].end_column
        ),
        (
            2,
            prefix.len() as i64,
            2,
            (prefix.len() + call.len()) as i64
        )
    );
}

#[test]
fn the_same_invocation_can_define_two_overloads_or_more() {
    let out = extract(
        "#define READERS(C) void C::f() {} void C::f(int) {} void C::f(char*) {}\n  READERS(Box)\n",
    );
    let base = generate_node_id("m.cc", NodeKind::Method, "f", 2);
    let ids: Vec<_> = out
        .nodes
        .iter()
        .filter(|n| n.qualified_name == "Box::f")
        .map(|n| n.id.clone())
        .collect();
    assert_eq!(
        ids,
        [base.clone(), format!("{base}:2"), format!("{base}:2:1")]
    );
    for id in &ids {
        assert!(
            out.edges.iter().any(|e| e.kind == EdgeKind::Contains
                && e.source == "file:m.cc"
                && e.target == *id)
        );
    }
}

#[test]
fn arguments_skip_quoted_and_nested_commas_including_raw_strings() {
    let src = r###"#define SET(C, NAME, VALUE) \
  inline void C::set_ ## NAME() noexcept { log(VALUE); }
SET(A, first, "hello, world")
SET(/* owner */A, second, pair(f(1,2), ','))
SET(A, third, R"tag(", ),"text)tag")
SET(A, fourth, []() { return 42; }())
SET(A, missing)
SET(A, extra, 0, 1)
"###;
    assert_eq!(
        methods(src),
        [
            "A::set_first",
            "A::set_second",
            "A::set_third",
            "A::set_fourth"
        ]
    );
}

#[test]
fn only_top_level_method_bodies_from_non_variadic_function_macros_count() {
    let source = r###"class Box { };
#define MAKE(C) inline int C::valid() const { return 0; }
#define VARARG(C, ...) void C::variadic() {}
#define NAMED(C, args...) void C::named() {}
#define CTOR(C) inline C::C() {}
#define DTOR(C) inline C::~C() {}
#define OBJECT (C) void C::object() {}
#define DECLARE(C) void C::declare();
#define INVOKE(C) do { C::f(); } while (0)
#define WRAP(C) namespace ns { void C::nested() {} }
#define STRING(C) const char* x = "void C::string() {}";
#define OTHER(C) MAKE(C)
VARARG(Box, 1)
NAMED(Box, 1)
CTOR(Box)
DTOR(Box)
OBJECT(Box)
DECLARE(Box)
INVOKE(Box)
WRAP(Box)
STRING(Box)
OTHER(Box)
extern "C" { MAKE(Box) }
void fn() { MAKE(Box) }
struct B { MAKE(Box) };
/* MAKE(Box) */
// leading comment \
MAKE(Box)
const char* a = "MAKE(Box)";
const char* b = R"xx(
#define HIDE(C) void C::hide() {}
MAKE(Box)
)xx";
HIDE(Box)
MAKE(Box)
#undef MAKE
MAKE(Box)
#define MAKE(C) inline void C::second() {}
MAKE(Box)
#define MAKE(C) C::old();
MAKE(Box)
"###;
    assert_eq!(methods(source), ["Box::valid", "Box::second"]);
}

#[test]
fn ownership_follows_the_receiver_in_the_invocations_namespace() {
    let source = r#"#define READ(C) inline const Item* C::get() const { return nullptr; }
namespace left { class A {}; }
namespace right {
class A {};
READ(A)
READ(right::A)
}
namespace { READ(Unnamed) }
"#;
    let out = extract(source);
    let owner = out
        .nodes
        .iter()
        .find(|n| n.qualified_name == "right::A")
        .unwrap();
    let defined: Vec<_> = out
        .nodes
        .iter()
        .filter(|n| n.qualified_name == "right::A::get")
        .collect();
    assert_eq!(defined.len(), 2);
    for n in defined {
        assert_eq!(n.return_type.as_deref(), Some("Item"));
        let mut parents: Vec<_> = out
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Contains && e.target == n.id)
            .map(|e| e.source.as_str())
            .collect();
        parents.sort();
        assert_eq!(parents, [owner.id.as_str(), "file:m.cc"]);
    }
    assert!(out.nodes.iter().any(|n| n.qualified_name == "Unnamed::get"));
}

#[test]
fn bom_and_line_comments_leave_the_next_directive_at_line_start() {
    let src = "\u{feff}#define FIRST() int Service::start() { return 0; }\r\nFIRST()\r\n// #undef FIRST\r\n#define SECOND(C) void C::stop() {}\r\nSECOND(Service)\r\n";
    assert_eq!(methods(src), ["Service::start", "Service::stop"]);
}

#[test]
fn definitions_in_class_or_block_scope_do_not_affect_membership() {
    let source = r#"#define DEFINE_SCOPE(C) int C::read() const { return 1; }
namespace outer::inner {
class X {};
class Container {
DEFINE_SCOPE(X)
};
inline void body() {
DEFINE_SCOPE(X)
}
DEFINE_SCOPE(inner::X)
}
"#;
    assert_eq!(methods(source), ["outer::inner::X::read"]);
}

#[test]
fn attributes_on_a_macro_method_preserve_the_expanded_head_and_its_type() {
    let src = r#"#define FIRST(C) inline int C::get() PROTOBUF_ALWAYS_INLINE { return 5; }
#define SECOND(C) PROTOBUF_EXPORT int C::next() const { return 5; }
#define THIRD(C) PROTOBUF_ATTRIBUTE_ALWAYS_INLINE const Value* C::value() const volatile noexcept { return nullptr; }
#define FREE(C) PROTOBUF_EXPORT void run() { C::other(); }
#define DECLARE(C) PROTOBUF_EXPORT const Value* C::declared() const;
#define BLOCK(C) if (C::test()) { C::other(); }
FIRST(A)
SECOND(A)
THIRD(A)
FREE(A)
DECLARE(A)
BLOCK(A)
"#;
    let out = extract(src);
    let methods: Vec<_> = out
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Method)
        .map(|n| {
            (
                n.qualified_name.as_str(),
                n.signature.as_deref(),
                n.return_type.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        methods,
        [
            (
                "A::get",
                Some("inline int A::get() PROTOBUF_ALWAYS_INLINE"),
                None
            ),
            ("A::next", Some("PROTOBUF_EXPORT int A::next() const"), None),
            (
                "A::value",
                Some(
                    "PROTOBUF_ATTRIBUTE_ALWAYS_INLINE const Value* A::value() const volatile noexcept"
                ),
                Some("Value")
            ),
        ]
    );
}

#[test]
fn one_empty_argument_is_distinct_from_an_empty_parameter_list() {
    let src = r#"#define MAKE(prefix) prefix int Service::run() { return 1; }
#define PING() void Service::ping() {}
#define MANY(C, NAME) void C::NAME() {}
MAKE()
MAKE(/* no attribute */)
PING()
PING(bad)
MANY()
"#;
    let out = extract(src);
    let actual: Vec<_> = out
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Method)
        .map(|n| (n.start_line, n.signature.as_deref()))
        .collect();
    assert_eq!(
        actual,
        [
            (4, Some("int Service::run()")),
            (5, Some("int Service::run()")),
            (6, Some("void Service::ping()")),
        ]
    );
}
