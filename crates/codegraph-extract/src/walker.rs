//! Generic tree-sitter AST walker.
//!
//! Source map: `upstream extraction/tree-sitter.ts:211-352` becomes
//! [`TreeSitterWalker::extract`], `:355-578` becomes [`TreeSitterWalker::visit_node`],
//! `:580-650` becomes [`TreeSitterWalker::create_node`], `:748-983` maps to
//! symbol extractors, and `:1872-2632` maps to import/call reference extraction.

use codegraph_core::node_id::{NodeIdAllocator, file_node_id, utf16_column};
use codegraph_core::types::{
    Edge, EdgeKind, ExtractionResult, Language, Node, NodeKind, ReferenceSubkind, UnresolvedRef,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::Node as SyntaxNode;

use crate::engine::{
    clamped_end_position, clamped_start_byte, clamped_start_position, clamped_text,
};
use crate::lang::rust_impl_type_name;
use crate::spec::{LanguageSpec, has_type};

/// `node`'s text in `source`, cut at `source`'s end (see
/// [`crate::engine::parser_input`]); empty when the node's range does not
/// fall on character boundaries.
pub fn node_text(node: SyntaxNode<'_>, source: &str) -> String {
    clamped_text(node, source).unwrap_or_default().to_string()
}

pub fn child_by_field<'tree>(node: SyntaxNode<'tree>, field: &str) -> Option<SyntaxNode<'tree>> {
    node.child_by_field_name(field)
}

/// The named sibling right before the run of `node`'s parent's named
/// children that start where `node` does, where the decorator lookups start
/// walking back. `None` for the root, when nothing comes before that run, and
/// when no named sibling starts at the byte of a `node` that is not named.
///
/// Siblings start in non-decreasing byte order, so only a zero-width sibling
/// can start at the byte of the one after it. For a named `node` that is not
/// zero-width, the answer is its previous named sibling, unless that sibling
/// starts at `node`'s byte. A tree-sitter node keeps no link to its parent,
/// so `prev_named_sibling` walks down from the root of the tree to `node`'s
/// parent, then through the parent's children: it costs more the deeper
/// `node` sits, and a long run of siblings adds about the logarithm of its
/// length, as tree-sitter keeps it in a balanced tree. Scanning the parent's
/// named children from the first instead costs the whole list, which made
/// the decorator lookups quadratic in a file or class body that holds
/// thousands of declarations.
///
/// The scan still answers when `node` is not named (it is not among those
/// children), when `node` is zero-width, and when its previous named sibling
/// starts at its byte, which makes that sibling zero-width. Zero-width named
/// nodes are what error recovery leaves behind, a missing name for one, and
/// tree-sitter 0.27.1's `prev_named_sibling` can get them wrong: when such a
/// node ends a hidden node that is not empty, it can skip the named siblings
/// before it. Dart's `void f(@A final) {}` leaves a missing name after `@A`,
/// and `prev_named_sibling` answers `None` for it.
pub(crate) fn named_sibling_before_run(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let start = node.start_byte();
    if node.is_named() && node.end_byte() > start {
        let previous = node.prev_named_sibling();
        if previous.is_none_or(|sibling| sibling.start_byte() != start) {
            return previous;
        }
    }
    let parent = node.parent()?;
    let mut before = None;
    for sibling in parent.named_children(&mut parent.walk()) {
        if sibling.start_byte() == start {
            return before;
        }
        before = Some(sibling);
    }
    None
}

/// tree-sitter node kinds (across grammars) for a LITERAL expression sitting in
/// method-call RECEIVER position. A literal's methods are the language's
/// builtins — `", ".join`, `"x".toUpperCase()`, `5.times`, `[].concat` — never
/// project symbols, so such a call must not emit a `calls` ref that the
/// resolver's bare-name fallback could bind to an unrelated same-named project
/// function (#1230 / upstream `c472cfb`). A silent miss beats a wrong edge.
///
/// `encapsed_string` extends upstream's list: tree-sitter-php reports a
/// double-quoted literal receiver under that kind, which upstream's set omits.
const LITERAL_RECEIVER_KINDS: &[&str] = &[
    // strings
    "string",
    "string_literal",
    "interpreted_string_literal",
    "raw_string_literal",
    "template_string",
    "concatenated_string",
    "formatted_string",
    "f_string",
    "line_string_literal",
    "string_content",
    "heredoc_body",
    "encapsed_string",
    // numbers
    "number",
    "number_literal",
    "integer",
    "integer_literal",
    "float",
    "float_literal",
    "int_literal",
    "decimal_integer_literal",
    "real_literal",
    // chars / runes / regex / booleans / null-likes
    "char_literal",
    "character_literal",
    "rune_literal",
    "regex",
    "regex_literal",
    "true",
    "false",
    "boolean_literal",
    "bool_literal",
    "none",
    "null",
    "nil",
    "nil_literal",
    "null_literal",
    "undefined",
    // collection literals
    "list",
    "list_literal",
    "array",
    "array_literal",
    "array_creation_expression",
    "dictionary",
    "dict_literal",
    "object",
    "tuple",
    "set",
];

fn is_literal_receiver(node: SyntaxNode<'_>) -> bool {
    LITERAL_RECEIVER_KINDS.contains(&node.kind())
}

/// G4 (upstream `STATIC_MEMBER_LANGS`) — the languages whose static-member
/// and enum-value reads (`Enum.value`, `Type.CONST`, `Foo::BAR`) reference the
/// type they read through. Upstream's list also names VB.NET, which this port
/// does not extract.
fn has_static_member_reads(language: Language) -> bool {
    matches!(
        language,
        Language::Java
            | Language::CSharp
            | Language::Kotlin
            | Language::Swift
            | Language::Scala
            | Language::Dart
            | Language::Php
            | Language::Cpp
            | Language::Rust
    )
}

/// The member-access kinds a static-member read is written as (upstream
/// `MEMBER_ACCESS_TYPES`): Java `field_access`, C# `member_access_expression`,
/// Kotlin/Swift `navigation_expression`, Scala `field_expression`, PHP
/// `class_constant_access_expression` / `scoped_property_access_expression`,
/// C++ `qualified_identifier`. Dart and Rust have paths of their own.
const MEMBER_ACCESS_KINDS: [&str; 7] = [
    "field_access",
    "member_access_expression",
    "navigation_expression",
    "field_expression",
    "class_constant_access_expression",
    "scoped_property_access_expression",
    "qualified_identifier",
];

/// Parents of a Rust `scoped_identifier` that is not a member written as a
/// value or a pattern: the prefix of a longer path, or a `use` tree.
const RUST_NON_MEMBER_PATH_PARENTS: [&str; 7] = [
    "scoped_identifier",
    "scoped_type_identifier",
    "use_declaration",
    "use_list",
    "scoped_use_list",
    "use_as_clause",
    "use_wildcard",
];

/// A single capitalized name: what a type is written as.
fn is_capitalized_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Call-node kinds whose `function` child names a member on a receiver — the
/// `obj.method` family across the grammars (`member_expression` for TS/JS/ArkTS,
/// `attribute` for Python, `field_expression` for Go/Rust/C/C++,
/// `navigation_expression` for Swift/Kotlin, plus C++ `qualified_identifier`
/// as a receiver, `ns::obj.m()`; a qualified C++ callee keeps its scope, G13).
const MEMBER_SHAPED_CALLEE_KINDS: [&str; 6] = [
    "member_expression",
    "attribute",
    "selector_expression",
    "navigation_expression",
    "field_expression",
    "qualified_identifier",
];

/// A Swift receiver that is a path of types, two segments or more, each
/// capitalized and not led by `Self.` (upstream #2118
/// `SWIFT_TYPE_PATH_RECEIVER`): `API.PackageController.GetRoute`, its
/// whitespace dropped.
fn swift_type_path_receiver(text: &str) -> Option<String> {
    let path: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if path.starts_with("Self.") {
        return None;
    }
    let segments: Vec<&str> = path.split('.').collect();
    let capitalized = |segment: &str| {
        let mut chars = segment.chars();
        chars.next().is_some_and(|c| c.is_ascii_uppercase())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    (segments.len() >= 2 && segments.iter().all(|segment| capitalized(segment))).then_some(path)
}

fn is_member_shaped_callee(node: SyntaxNode<'_>) -> bool {
    MEMBER_SHAPED_CALLEE_KINDS.contains(&node.kind())
}

/// The name of a Swift member call written after an infix `+`, `-`, `*`,
/// `/` or `%` (`a + b.c()`, `a + -b.c()`), named as tree-sitter-swift 0.7.3
/// named it. 0.7.4 parses such a call as a call of the operator expression
/// whose right operand is the member access (`(a + b.c)()`), and, after
/// `try`, `try?` or `try!`, as a call of the `try` expression around it
/// (`(try a + b.c)()`, the `try` stripped before this reads it,
/// [`peel_swift_call_wrappers`]); 0.7.3 parsed it as a member access on that
/// expression (`(a + b).c()`), so the call kept the method's name, with the
/// last segment of a receiver chain before it (`a + b.c.d()` calls `c.d`)
/// and never the name written right after the operator, which was part of
/// that expression. A prefix operator after the infix one (`a + -b.c()`) is
/// read through. `None` for any other callee: one with no infix operator,
/// and one whose right operand is no member access (`a + f()`).
fn swift_call_after_operator(func: SyntaxNode<'_>, source: &str) -> Option<String> {
    let mut operand = func;
    let mut after_operator = false;
    loop {
        operand = match operand.kind() {
            "additive_expression" | "multiplicative_expression" => {
                after_operator = true;
                child_by_field(operand, "rhs")?
            }
            "prefix_expression"
                if after_operator && child_by_field(operand, "operation").is_some() =>
            {
                child_by_field(operand, "target")?
            }
            _ => break,
        };
    }
    if !after_operator || operand.kind() != "navigation_expression" {
        return None;
    }
    let method = node_text(member_name_of(operand)?, source);
    let receiver = child_by_field(operand, "target").or_else(|| operand.named_child(0))?;
    let segment = (receiver.kind() == "navigation_expression")
        .then(|| member_name_of(receiver))
        .flatten()
        .map(|segment| node_text(segment, source))
        .filter(|segment| is_plain_receiver_segment(segment));
    Some(match segment {
        Some(segment) => format!("{segment}.{method}"),
        None => method,
    })
}

/// Whether `node` is a Swift wrapper that leaves a call's target the same
/// (upstream #2686 `isSwiftCallWrapper`): `try`, `await`, Swift 6.2's
/// `unsafe`, or a prefix operator other than an implicit member's `.`
/// (`.success(x)`, whose dot is part of the name). tree-sitter-swift 0.7.4
/// wraps a prefix operator around the member access or name written after it
/// (`!store.contains(id)` is a call of `!store.contains`), and `try` /
/// `await` / `unsafe` before a chain around the part before its last call
/// (`try! A().b()` is `.b()` on `try! A()`, `unsafe A().b()` `.b()` on
/// `unsafe A()`).
fn is_swift_call_wrapper(node: SyntaxNode<'_>) -> bool {
    match node.kind() {
        "try_expression" | "await_expression" | "unsafe_expression" => true,
        "prefix_expression" => {
            child_by_field(node, "operation").is_some_and(|operation| operation.kind() != ".")
        }
        _ => false,
    }
}

/// The operand an [`is_swift_call_wrapper`] wrapper wraps (upstream
/// `swiftWrappedOperand`): a prefix operator's `target`, else `expr`.
fn swift_wrapped_operand(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let field = if node.kind() == "prefix_expression" {
        "target"
    } else {
        "expr"
    };
    child_by_field(node, field)
}

/// [`is_swift_call_wrapper`] wrappers stripped off a Swift callee or
/// receiver (upstream `peelSwiftCallWrappers`): each step goes one node down,
/// so the work is bounded by the expression's depth.
fn peel_swift_call_wrappers(node: SyntaxNode<'_>) -> SyntaxNode<'_> {
    let mut current = node;
    while is_swift_call_wrapper(current) {
        let Some(inner) = swift_wrapped_operand(current) else {
            break;
        };
        current = inner;
    }
    current
}

/// A Swift receiver's text from its innermost wrapped operand on (upstream
/// `swiftUnwrappedText`): the wrappers sit on the chain's left edge, so the
/// callee `!Config.make` of `!Config.make().isOn()`, which tree-sitter-swift
/// 0.7.4 parses as `.isOn()` on `(!Config.make)()`, reads `Config.make`, and
/// `try! Foo.make().bar` reads `Foo.make().bar`. The walk goes down the first
/// child of each member access and call and through each wrapper, one node a
/// step, so the work is bounded by the expression's depth.
fn swift_unwrapped_text(node: SyntaxNode<'_>, source: &str) -> String {
    let mut start = node.start_byte();
    let mut current = Some(node);
    while let Some(cur) = current {
        if is_swift_call_wrapper(cur) {
            current = swift_wrapped_operand(cur);
            if let Some(inner) = current {
                start = inner.start_byte();
            }
        } else if matches!(cur.kind(), "navigation_expression" | "call_expression") {
            current = cur.named_child(0);
        } else {
            break;
        }
    }
    let start = start.min(source.len());
    source
        .get(start..crate::engine::clamped_end_byte(node, source).max(start))
        .unwrap_or_default()
        .to_string()
}

/// A Dart member access through `?.` (`x?.m`), whose `object` and
/// `property` fields are a `member_expression`'s.
fn is_dart_null_aware_member(node: SyntaxNode<'_>) -> bool {
    node.kind() == "null_aware_member_expression"
}

/// The member segment of a member-shaped node: `property` (TS/JS), `field`
/// (Go/Rust/C/C++), else the second named child (Python `attribute`, Swift
/// `navigation_expression`, C++ `qualified_identifier`).
///
/// Swift wraps the segment in a `navigation_suffix` whose text carries the
/// leading `.`, so its `simple_identifier` is unwrapped here (kotlin-ng exposes
/// identifiers directly, Swift does not — `tree-sitter.ts:2503-2506`).
fn member_name_of(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let segment = child_by_field(node, "property")
        .or_else(|| child_by_field(node, "field"))
        .or_else(|| node.named_child(1))?;
    if segment.kind() == "navigation_suffix" {
        return Some(
            segment
                .named_children(&mut segment.walk())
                .find(|c| c.kind() == "simple_identifier")
                .unwrap_or(segment),
        );
    }
    Some(segment)
}

/// A receiver segment usable as an `obj.method` receiver: a single bare
/// identifier that is not a self-reference. Anything else (an index expression,
/// a call, a whitespace-bearing span) keeps the bare method name, so no new
/// receiver grammar reaches the name matcher.
fn is_plain_receiver_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "self" | "this" | "cls" | "super")
        && segment
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn is_js_identifier(segment: &str) -> bool {
    let mut chars = segment.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || matches!(ch, '_' | '$'))
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$'))
}

/// The compiler-predefined Erlang macros: no `-define` exists to link a use
/// to (upstream `ERLANG_PREDEFINED_MACROS`).
const ERLANG_PREDEFINED_MACROS: [&str; 10] = [
    "MODULE",
    "MODULE_STRING",
    "FILE",
    "LINE",
    "MACHINE",
    "FUNCTION_NAME",
    "FUNCTION_ARITY",
    "OTP_RELEASE",
    "FEATURE_AVAILABLE",
    "FEATURE_ENABLED",
];

/// Whether an ArkUI attribute binds an event handler (`onClick`,
/// `onChange`): `on` and an uppercase letter (upstream's `/^on[A-Z]/`).
fn is_arkui_event_attribute(name: &str) -> bool {
    name.strip_prefix("on")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// Languages whose member calls go through the TS/JS grammars
/// (`TS_JS_CHAIN_LANGUAGES`, upstream v1.6.1).
fn is_ts_js_chain_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
    )
}

/// Receiver kinds (TS/JS grammars) that continue a member chain downward.
fn is_ts_js_chain_receiver(node: SyntaxNode<'_>) -> bool {
    matches!(node.kind(), "member_expression" | "subscript_expression")
}

/// TS/JS wrappers that leave a member call's receiver the same object:
/// `(x).m()`, `x!.m()`, `(x as T).m()`, `(x satisfies T).m()`, `(<T>x).m()`
/// and `(await x).m()` all call `m` on what `x` holds.
const TS_JS_TRANSPARENT_RECEIVER_KINDS: [&str; 6] = [
    "parenthesized_expression",
    "non_null_expression",
    "as_expression",
    "satisfies_expression",
    "type_assertion",
    "await_expression",
];

/// Strip [`TS_JS_TRANSPARENT_RECEIVER_KINDS`] wrappers off a receiver.
/// tree-sitter-typescript parses `a && b!.c()` as `(a && b)!.c()`; the `!`
/// belongs to the right operand, so a non-null over a binary expression peels
/// to that operand.
fn peel_ts_js_receiver(node: SyntaxNode<'_>) -> SyntaxNode<'_> {
    let mut current = node;
    while TS_JS_TRANSPARENT_RECEIVER_KINDS.contains(&current.kind()) {
        let mut inner = if current.kind() == "type_assertion" {
            u32::try_from(current.named_child_count())
                .ok()
                .and_then(|count| count.checked_sub(1))
                .and_then(|last| current.named_child(last))
        } else {
            current.named_child(0)
        };
        if current.kind() == "non_null_expression" {
            while let Some(binary) = inner.filter(|inner| inner.kind() == "binary_expression") {
                inner = child_by_field(binary, "right");
            }
        }
        let Some(inner) = inner else {
            break;
        };
        current = inner;
    }
    current
}

/// tree-sitter-typescript reads `await f<T>(x)` as a call whose callee is
/// `await f` (#2586), and a prefix operator over a generic call the same
/// way: `!settings.get<boolean>('X')`, `void apiRequest<T>()`, `typeof
/// load<T>()` (upstream `peelTsPrefixedCallee`, #2742). The call is to `f`.
/// Peels every `await` and prefix operator, past a comment written after
/// an `await`.
fn peel_ts_prefixed_callee(node: SyntaxNode<'_>) -> SyntaxNode<'_> {
    let mut current = node;
    loop {
        let inner = match current.kind() {
            "await_expression" => current
                .named_children(&mut current.walk())
                .find(|child| !child.is_extra()),
            "unary_expression" => child_by_field(current, "argument"),
            _ => break,
        };
        let Some(inner) = inner else {
            break;
        };
        current = inner;
    }
    current
}

/// The name a TS/JS call's callee writes when it is no member access
/// (upstream `tsJsCalleeName`, #2742), past the wrappers that keep it the
/// same callee — `(fn)()`, `fn!()`, `(fn as F)()`, `(fn satisfies F)()`,
/// `(<F>fn)()`, `await f<T>()`, a tag's type arguments (`css<P>\`…\``) —
/// with the node it starts at, where the reference sits, as a plain
/// `fn()` call's does. `None` when it names nothing: a call (`connect(map)
/// (View)`, `tag(1)\`…\``), a function (an IIFE), a subscript
/// (`handlers[type]()`), `(0, fn)()`. A dotted chain in parentheses keeps
/// its text: `(a.b)()` calls `a.b`.
fn ts_js_callee_name<'tree>(
    func: SyntaxNode<'tree>,
    source: &str,
) -> Option<(String, SyntaxNode<'tree>)> {
    let mut current = peel_ts_js_receiver(func);
    while current.kind() == "instantiation_expression" {
        let inner = child_by_field(current, "function").or_else(|| current.named_child(0))?;
        current = peel_ts_js_receiver(inner);
    }
    match current.kind() {
        "identifier" | "super" | "import" => Some((node_text(current, source), current)),
        "member_expression" => {
            let chain = node_text(current, source)
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>();
            let mut segments = chain.split('.');
            let plain = segments.clone().count() >= 2 && segments.all(is_js_identifier);
            plain.then_some((chain, current))
        }
        _ => None,
    }
}

/// Identifier-rooted TS/JS member chains have no inferred property type
/// (upstream #1566), host API chains included (#1707). The `window.MyNs`
/// project-global escape stays outside; call-result and `this` receivers have
/// their own paths.
fn is_unresolved_ts_js_chain(node: SyntaxNode<'_>, source: &str) -> bool {
    let mut current = Some(node);
    while let Some(link) = current.filter(|link| is_ts_js_chain_receiver(*link)) {
        current = child_by_field(link, "object");
    }
    current.is_some_and(|root| root.kind() == "identifier" && node_text(root, source) != "window")
}

/// The root of a TS/JS receiver chain, looking through
/// [`peel_ts_js_receiver`] wrappers at every hop.
fn ts_js_chain_root(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let mut current = Some(node);
    while let Some(link) = current.filter(|link| is_ts_js_chain_receiver(*link)) {
        current = child_by_field(link, "object").map(peel_ts_js_receiver);
    }
    current
}

/// CFML tags whose own children include an expression (upstream
/// `TAG_EXPRESSION_PARENTS`).
const CFML_TAG_EXPRESSION_PARENTS: [&str; 5] = [
    "cf_set_tag",
    "cf_if_tag",
    "cf_elseif_tag",
    "cf_return_tag",
    "hash_expression",
];

/// The expression node types in CFML tag markup that can contain a call
/// (upstream `TAG_EXPRESSION_TYPES`): a positive list, so a tag's markup, its
/// `var` keyword or an ERROR is never taken for an expression.
const CFML_TAG_EXPRESSION_TYPES: [&str; 19] = [
    "call_expression",
    "member_expression",
    "subscript_expression",
    "new_expression",
    "assignment_expression",
    "augmented_assignment_expression",
    "binary_expression",
    "unary_expression",
    "update_expression",
    "ternary_expression",
    "elvis_expression",
    "parenthesized_expression",
    "sequence_expression",
    "string",
    "array",
    "object",
    "ordered_struct",
    "function_expression",
    "arrow_function",
];

/// The grammar a CFML walk reads with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CfmlDialect {
    /// Tag-based markup (`<cfcomponent>`, `<cffunction>`, HTML).
    Tag,
    /// Bare script (`component { … }`) and `<cfscript>` bodies.
    Script,
    /// A `<cfquery>` SQL body with its `#hash#` expressions.
    Query,
}

/// Whether a `class` node of `language` is a class expression (upstream
/// `CLASS_EXPRESSION_LANGUAGES`, #2499).
fn is_class_expression_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
    )
}

/// A class expression's head, `class Widget extends Base`: its text up to
/// its body, without the whitespace before the body (upstream
/// `classExpressionHead`).
fn class_expression_head(
    source: &str,
    node: SyntaxNode<'_>,
    body: SyntaxNode<'_>,
) -> Option<String> {
    let head = source.get(node.start_byte()..body.start_byte())?;
    Some(head.trim_end_matches([' ', '\t', '\r', '\n']).to_string())
}

/// A Pascal file's routines by the names an implementation's header can
/// write them with, lowercased (upstream `methodIndex`): each method and
/// function by its name, the first of a name kept, and each method by every
/// dotted suffix of its qualified name (`TAuthService.Login`), a later one
/// taking a suffix over.
fn pascal_routine_index(nodes: &[Node]) -> HashMap<String, String> {
    let mut index = HashMap::new();
    for node in nodes {
        if !matches!(node.kind, NodeKind::Method | NodeKind::Function) {
            continue;
        }
        index
            .entry(node.name.to_lowercase())
            .or_insert_with(|| node.id.clone());
        if node.kind == NodeKind::Method {
            let parts: Vec<&str> = node.qualified_name.split("::").collect();
            for from in 0..parts.len().saturating_sub(1) {
                index.insert(parts[from..].join(".").to_lowercase(), node.id.clone());
            }
        }
    }
    index
}

/// Whether a Pascal `declClass` or `declIntf` head reads without an error,
/// a missing token or an error inside one: its children up to the `)` that
/// closes its parent list, or, with no list, up to its first member. The
/// body is not the head: a member the grammar does not read (`procedure
/// Exec; safecall;`) leaves the parents the head names. A comment or a
/// `{$…}` directive is no member: it is checked and passed over, so an
/// error after it in the head still counts.
fn pascal_head_reads_cleanly(node: SyntaxNode<'_>) -> bool {
    let mut cursor = node.walk();
    let mut in_parents = false;
    for child in node.children(&mut cursor) {
        if child.is_error() || child.is_missing() || child.has_error() {
            return false;
        }
        if child.is_extra() {
            continue;
        }
        match child.kind() {
            "(" => in_parents = true,
            ")" if in_parents => return true,
            kind if !in_parents && child.is_named() && !kind.starts_with('k') => return true,
            _ => {}
        }
    }
    true
}

/// The name a Pascal class or interface head's parent `typeref` is written
/// with: a name or a dotted name as written, a generic one's without its
/// type arguments; `None` for any other shape.
fn pascal_parent_name(typeref: SyntaxNode<'_>, source: &str) -> Option<String> {
    let mut cursor = typeref.walk();
    let mut named = typeref.named_children(&mut cursor);
    let written = named.next()?;
    if named.next().is_some() {
        return None;
    }
    let written = if written.kind() == "typerefTpl" {
        child_by_field(written, "entity")?
    } else {
        written
    };
    matches!(written.kind(), "identifier" | "typerefDot")
        .then(|| node_text(written, source))
        .filter(|name| !name.is_empty())
}

/// [`utf16_column`] of the byte at 1-based `line` and byte `column`.
fn utf16_column_at(source: &str, line: i64, column: i64) -> u32 {
    let line_start = source
        .split_inclusive('\n')
        .take(usize::try_from(line - 1).unwrap_or(0))
        .map(str::len)
        .sum::<usize>();
    let byte = (line_start + usize::try_from(column).unwrap_or(0)).min(source.len());
    utf16_column(source, byte)
}

/// `/^(variables|this|local|arguments)\.[A-Za-z_][\w]*$/i`: a CFML member
/// reached through one of its file-local scopes.
fn is_cfml_scope_receiver(text: &str) -> bool {
    let Some((scope, member)) = text.split_once('.') else {
        return false;
    };
    ["variables", "this", "local", "arguments"]
        .iter()
        .any(|known| scope.eq_ignore_ascii_case(known))
        && member
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && member
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What a snippet walk found (see `TreeSitterWalker::walk_cfml_snippet`).
struct CfmlSnippet {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    references: Vec<UnresolvedRef>,
    errors: Vec<String>,
}

/// Node kinds that construct an object, each yielding an `instantiates`
/// reference to the constructed type (upstream `INSTANTIATION_KINDS`).
const INSTANTIATION_KINDS: [&str; 6] = [
    "new_expression",               // TypeScript, JavaScript
    "object_creation_expression",   // Java, C#, PHP
    "instance_creation_expression", // some grammars
    "composite_literal",            // Go `Widget{...}`, `pkga.Widget{...}`
    "struct_expression",            // Rust `Widget { n: 1 }`, `m::Widget { .. }`
    "instance_expression",          // Scala `new Monoid[Int] { ... }`
];

/// Whether a TS/JS receiver still collapses to the bare method name: `this` /
/// `super` (resolution reads the owner off the enclosing class) and a member
/// chain rooted at either or at `window` (the project-global escape of
/// [`is_unresolved_ts_js_chain`]). `new C().m()` has its own encoding
/// ([`ts_constructed_receiver`]). A subscript anywhere in the chain does not:
/// resolution cannot read the receiver back from it, so the bare name would
/// exact-match any project method of that name (upstream `449eefa7`; an
/// element of a this-field is typed instead, [`ts_this_subscript_receiver`]).
fn keeps_bare_ts_js_receiver(node: SyntaxNode<'_>, source: &str) -> bool {
    let mut current = Some(node);
    while let Some(link) = current.filter(|link| is_ts_js_chain_receiver(*link)) {
        if link.kind() == "subscript_expression" {
            return false;
        }
        current = child_by_field(link, "object").map(peel_ts_js_receiver);
    }
    let Some(root) = current else {
        return false;
    };
    match root.kind() {
        "this" | "super" => true,
        "identifier" => node_text(root, source) == "window",
        _ => false,
    }
}

/// What a call on a TS/JS `new` expression is recorded under (upstream
/// `0d46dba0`): `new C().m` for a constructor that is a plain name or member
/// chain (`new ns.Widget<T>(1)` → `new ns.Widget().m`), the bare method name
/// for `new this.constructor()` and a static `new this()`, an instance of the
/// enclosing class no name is written for, as a call on `this` is; `None`
/// (nothing recorded) for any other constructor, `new (pick())()`.
fn ts_constructed_receiver(node: SyntaxNode<'_>, source: &str, method: &str) -> Option<String> {
    let constructor = child_by_field(node, "constructor")?;
    let written = node_text(constructor, source)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>();
    if written.is_empty() || !written.split('.').all(is_js_identifier) {
        return None;
    }
    Some(if written == "this" || written == "this.constructor" {
        method.to_string()
    } else {
        format!("new {written}().{method}")
    })
}

/// A TS/JS receiver that subscripts the enclosing class's object (upstream
/// `tsThisSubscriptReceiver`, `449eefa7`): an element of a field,
/// `this.<field>[k]` → `this.<field>[]`, or a field named by a string key,
/// `this['svc']` → `this.svc`. `None` for any other subscript.
fn ts_this_subscript_receiver(node: SyntaxNode<'_>, source: &str) -> Option<String> {
    if node.kind() != "subscript_expression" {
        return None;
    }
    let object = peel_ts_js_receiver(child_by_field(node, "object")?);
    if object.kind() == "this" {
        let index = child_by_field(node, "index")?;
        if index.kind() != "string" {
            return None;
        }
        let text = node_text(index, source);
        let key = text
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .or_else(|| {
                text.strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
            })?;
        return is_js_identifier(key).then(|| format!("this.{key}"));
    }
    if object.kind() != "member_expression"
        || child_by_field(object, "object").map(|inner| inner.kind()) != Some("this")
    {
        return None;
    }
    let property = child_by_field(object, "property")?;
    matches!(
        property.kind(),
        "property_identifier" | "private_property_identifier"
    )
    .then(|| format!("this.{}[]", node_text(property, source)))
}

/// A retained untyped TS/JS chain (`holder.values.get`): at least three plain
/// identifier segments, whitespace removed and `?.` read as `.`.
fn plain_ts_js_chain(text: &str) -> Option<String> {
    let chain = text
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .replace("?.", ".");
    let segments = chain.split('.').collect::<Vec<_>>();
    (segments.len() >= 3 && segments.iter().all(|segment| is_js_identifier(segment)))
        .then_some(chain)
}

/// Deterministic logical recursion bound for the native AST walker.
///
/// Tree-sitter parses deeply nested input iteratively, but this walker descends
/// recursively. Bounding named-node depth keeps one adversarial file from
/// overflowing the process stack. The value is deliberately well above normal
/// source nesting while remaining safe on a 1 MiB worker stack.
const MAX_WALK_DEPTH: usize = 256;

/// The React calls whose result is a component (upstream
/// `REACT_COMPONENT_HOCS`): a declaration through one is a component node
/// ([`TreeSitterWalker::react_component_hoc`]).
const REACT_COMPONENT_HOCS: [&str; 4] = ["forwardRef", "memo", "React.forwardRef", "React.memo"];

fn is_transparent_walk_wrapper(language: Language, node: SyntaxNode<'_>) -> bool {
    language == Language::Rust
        && node.kind() == "expression_statement"
        && node.named_child_count() == 1
}

fn unwrap_transparent_walk_wrappers(
    language: Language,
    mut node: SyntaxNode<'_>,
) -> SyntaxNode<'_> {
    while is_transparent_walk_wrapper(language, node) {
        let Some(child) = node.named_child(0) else {
            break;
        };
        node = child;
    }
    node
}

fn ast_exceeds_safe_depth(root: SyntaxNode<'_>, language: Language) -> bool {
    let mut pending = vec![(root, 1usize)];

    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_WALK_DEPTH {
            return true;
        }

        for index in 0..node.named_child_count() {
            if let Some(child) = node.named_child(index as u32) {
                // tree-sitter-rust inserts an inert `expression_statement`
                // between every nested block. It carries no extraction
                // semantics, so count the source-level block rather than
                // double-charging this grammar wrapper.
                let child_depth =
                    depth + usize::from(!is_transparent_walk_wrapper(language, child));
                pending.push((child, child_depth));
            }
        }
    }

    false
}

pub struct TreeSitterWalker<'a, 'tree> {
    file_path: &'a str,
    source: &'a str,
    spec: &'static dyn LanguageSpec,
    root: SyntaxNode<'tree>,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    unresolved_references: Vec<UnresolvedRef>,
    errors: Vec<String>,
    node_stack: Vec<String>,
    /// Same-line, same-name declarations keep distinct identities (#1349).
    node_ids: NodeIdAllocator,
    fn_ref_candidates: Vec<(crate::function_ref::FnRefCandidate, String)>,
    /// Same-file value references (#895, #897): targets and readers recorded
    /// as nodes are created, turned into edges once the walk is done.
    value_refs: crate::value_refs::ValueRefs<'tree>,
    /// C++ enclosing `namespace ns { … }` names, prefixed onto contained
    /// symbols' `qualified_name`. Prefix-only (no namespace node) to avoid the
    /// #1093 crowd-out; empty outside C++.
    namespace_prefix: Vec<String>,
    /// Erlang clause-merge state: the previously-emitted function's name,
    /// arity, and node id. A `fun_decl` whose clause repeats the same
    /// `(name, arity)` is a continuation clause and attaches to the existing
    /// node. Empty outside Erlang.
    erlang_last_fn_name: Option<String>,
    erlang_last_fn_arity: Option<usize>,
    erlang_last_fn_id: Option<String>,
    /// The CFML dialect a snippet walk reads (a `<cfscript>` or `<cfquery>`
    /// body, upstream #2296); `None` for a file's own walk, whose dialect the
    /// first token decides.
    cfml_dialect: Option<CfmlDialect>,
    /// Current named-node recursion depth. Root is depth 1.
    walk_depth: usize,
    /// Latched once a child would exceed [`MAX_WALK_DEPTH`]. All remaining
    /// descent stops and `extract` discards the partial graph.
    walk_aborted: bool,
    /// Set while an exported store's initializer is walked for the store's
    /// own calls; see [`StoreWalk`].
    store_walk: Option<StoreWalk>,
    /// An object literal hung on a path (`window.App = {…}`, `ns.mod = {…}`)
    /// is named by the path's last link but qualified by the whole path, and
    /// its members are qualified under that path (upstream #2363): owner node
    /// id → path.
    object_path_owners: HashMap<String, String>,
    /// Whether this file's named object literals own their function members;
    /// see [`Self::owns_object_literals`].
    owns_objects: Option<bool>,
    /// Whether the source reads like a Vue store; see
    /// [`Self::looks_like_vue_store_file`].
    vue_store_file: Option<bool>,
    /// A C++ file whose tree has errors is walked in the scopes its braces
    /// open (see [`Self::visit_in_cpp_brace_scope`], upstream #2426): the
    /// scan of them, `None` for every other file, and the class-like nodes
    /// extracted so far by the braces of their bodies.
    cpp_brace_scopes: Option<crate::lang::cpp_brace_scopes::CppBraceScopes>,
    cpp_class_scopes: crate::lang::cpp_brace_scopes::NestedIntervals<String>,
    cpp_class_scope_ids: HashSet<String>,
    /// The source as written, before the language's pre-parse rewrote it (the
    /// rewrite keeps every byte offset); `source` when there was none.
    raw_source: &'a str,
    /// C/C++: whether a class, struct, union or enum defined in the type of a
    /// declaration outside any body is walked (upstream #2446). Not in a C++
    /// file whose tree has errors and whose braces do not balance: error
    /// recovery can close a scope at the wrong `}`, and with no brace scopes
    /// to correct it the walked class would land in the wrong one.
    walk_declared_types: bool,
    /// C++ local function pointers (upstream `cppLocalFnPtrs`, #1172): per
    /// enclosing symbol, the functions each local was bound to by
    /// `auto kernel = &f<…>;` or a branch's `kernel = &g<…>;`, in the order
    /// first bound, so a call or launch through the local names them.
    cpp_local_fn_ptrs: HashMap<String, HashMap<String, Vec<String>>>,
    /// The project's custom Lua module loaders (#1617): a call of one with
    /// a plain string literal is an import, as `require` is. None by
    /// default.
    lua_loaders: &'a crate::lua_loaders::LuaLoaders,
    /// A Pascal file's routines by the names an implementation's header
    /// writes them with, lowercased (upstream `methodIndex`): built from the
    /// method and function nodes the walk has made when it reaches the
    /// file's first `defProc`, then given each routine an implementation
    /// mints ([`Self::extract_pascal_def_proc`]).
    pascal_routines: Option<HashMap<String, String>>,
}

/// The signature of a function node minted for an RTK Query generated hook
/// (upstream `extractRtkHookBindings`); the synthesis stage's RTK pass reads
/// only nodes that carry it.
pub const RTK_GENERATED_HOOK_SIGNATURE: &str = "= RTK Query generated hook";

/// The parts of a store initializer that its walk must not treat as the
/// store's own code.
struct StoreWalk {
    /// The factory closure whose body returns the action object. It is walked
    /// as the store's body, never bound as a function named after the store.
    factory: Option<usize>,
    /// The values that became function nodes of their own: a store's
    /// actions, its collections' members, RTK Query endpoints.
    actions: Vec<usize>,
}

impl<'a, 'tree> TreeSitterWalker<'a, 'tree> {
    pub fn new(
        file_path: &'a str,
        source: &'a str,
        spec: &'static dyn LanguageSpec,
        root: SyntaxNode<'tree>,
    ) -> Self {
        Self {
            file_path,
            source,
            spec,
            root,
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: Vec::new(),
            node_stack: Vec::new(),
            node_ids: NodeIdAllocator::default(),
            fn_ref_candidates: Vec::new(),
            value_refs: crate::value_refs::ValueRefs::default(),
            namespace_prefix: Vec::new(),
            erlang_last_fn_name: None,
            erlang_last_fn_arity: None,
            erlang_last_fn_id: None,
            cfml_dialect: None,
            walk_depth: 0,
            walk_aborted: false,
            store_walk: None,
            object_path_owners: HashMap::new(),
            owns_objects: None,
            vue_store_file: None,
            cpp_brace_scopes: None,
            cpp_class_scopes: crate::lang::cpp_brace_scopes::NestedIntervals::default(),
            cpp_class_scope_ids: HashSet::new(),
            walk_declared_types: false,
            raw_source: source,
            cpp_local_fn_ptrs: HashMap::new(),
            lua_loaders: crate::lua_loaders::LuaLoaders::unconfigured(),
            pascal_routines: None,
        }
    }

    /// Read calls of the project's custom Lua module loaders as imports
    /// ([`crate::ExtractOptions::lua_loaders`]).
    #[must_use]
    pub fn with_lua_loaders(mut self, lua_loaders: &'a crate::lua_loaders::LuaLoaders) -> Self {
        self.lua_loaders = lua_loaders;
        self
    }

    /// The source as written, when the pre-parse rewrote it in place; a text
    /// of another length is ignored.
    #[must_use]
    pub fn with_raw_source(mut self, raw_source: &'a str) -> Self {
        if raw_source.len() == self.source.len() {
            self.raw_source = raw_source;
        }
        self
    }

    /// The text a callable's signature is sliced from: a Kotlin or Pascal
    /// file's source as written, whose pre-parse rewrites keep every offset,
    /// so none of their blanks or `;` shows in a stored signature (a Delphi
    /// parameter attribute stays in it, upstream #2778); the parsed text for
    /// every other language.
    fn signature_source(&self) -> &'a str {
        if matches!(self.spec.language(), Language::Kotlin | Language::Pascal) {
            self.raw_source
        } else {
            self.source
        }
    }

    /// The text a node id's UTF-16 column is counted in: a Pascal file's
    /// source as written, whose pre-parse blanks a character byte by byte
    /// (a two-byte `é` becomes two spaces), so a column counted after one
    /// on its line is the column of the text as written; the parsed text for
    /// every other language.
    fn column_source(&self) -> &'a str {
        if self.spec.language() == Language::Pascal {
            self.raw_source
        } else {
            self.source
        }
    }

    pub fn extract(mut self, duration_ms: i64) -> ExtractionResult {
        if ast_exceeds_safe_depth(self.root, self.spec.language()) {
            return self.depth_error_result(duration_ms);
        }

        if self.spec.language() == Language::Cpp && self.root.has_error() {
            self.cpp_brace_scopes =
                crate::lang::cpp_brace_scopes::scan_cpp_brace_scopes(self.source);
        }
        self.walk_declared_types = match self.spec.language() {
            Language::C => true,
            Language::Cpp => !self.root.has_error() || self.cpp_brace_scopes.is_some(),
            _ => false,
        };
        let file_node = self.create_file_node();
        let file_id = file_node.id.clone();
        self.nodes.push(file_node);
        self.node_stack.push(file_id);
        let package_id = self.extract_file_package();
        if let Some(package_id) = package_id.as_ref() {
            self.node_stack.push(package_id.clone());
        }
        self.visit_node(self.root);
        if package_id.is_some() {
            self.node_stack.pop();
        }
        self.node_stack.pop();

        if self.walk_aborted {
            return self.depth_error_result(duration_ms);
        }

        self.flush_fn_ref_candidates();
        let value_refs = std::mem::take(&mut self.value_refs);
        self.edges.extend(value_refs.into_edges(
            self.spec.language(),
            self.file_path,
            self.root,
            self.source,
        ));

        ExtractionResult {
            nodes: self.nodes,
            edges: self.edges,
            unresolved_references: self.unresolved_references,
            errors: self.errors,
            duration_ms,
        }
    }

    fn depth_error_result(&self, duration_ms: i64) -> ExtractionResult {
        ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: vec![format!(
                "AST nesting exceeds safe traversal limit ({MAX_WALK_DEPTH}): {}",
                self.file_path
            )],
            duration_ms,
        }
    }

    fn visit_node(&mut self, node: SyntaxNode<'tree>) {
        let node = unwrap_transparent_walk_wrappers(self.spec.language(), node);
        if self.walk_aborted {
            return;
        }
        if self
            .store_walk
            .as_ref()
            .is_some_and(|walk| walk.actions.contains(&node.id()))
        {
            return;
        }
        if self.walk_depth >= MAX_WALK_DEPTH {
            self.walk_aborted = true;
            return;
        }

        self.walk_depth += 1;
        if self.cpp_brace_scopes.is_some() {
            self.visit_in_cpp_brace_scope(node);
        } else {
            self.visit_node_inner(node);
        }
        self.walk_depth -= 1;
    }

    /// Walk a node of a C++ file whose tree has errors in the namespaces and
    /// classes its source braces put it in (upstream #2426
    /// `visitInCppBraceScope`). That is where the tree put it unless error
    /// recovery closed a scope at the wrong `}` or ran one past its own: the
    /// rest of a class then parses as declarations of the namespace around
    /// it (rocksdb's `struct Opts`), and the rest of each namespace one level
    /// out (protobuf's `FieldDescriptor` at the top level).
    ///
    /// The namespaces apply everywhere. The enclosing classes are set only at
    /// declaration level, where the stack above the file node holds nothing
    /// but class scopes; inside a function (a local class's members) the
    /// walk's own stack stands.
    fn visit_in_cpp_brace_scope(&mut self, node: SyntaxNode<'tree>) {
        let at = node.start_byte();
        let Some(scopes) = self.cpp_brace_scopes.as_ref() else {
            self.visit_node_inner(node);
            return;
        };
        let namespaces = std::mem::replace(&mut self.namespace_prefix, scopes.namespaces_at(at));
        let mut base = self.node_stack.len();
        while base > 1
            && self
                .cpp_class_scope_ids
                .contains(&self.node_stack[base - 1])
        {
            base -= 1;
        }
        let mut walked: Option<Vec<String>> = None;
        if base == 1 {
            let classes: Vec<String> = self.cpp_class_scopes.at(at).into_iter().cloned().collect();
            if self.node_stack[base..] != classes[..] {
                walked = Some(self.node_stack.split_off(base));
                self.node_stack.extend(classes);
            }
        }
        self.visit_node_inner(node);
        if let Some(walked) = walked {
            self.node_stack.truncate(base);
            self.node_stack.extend(walked);
        }
        self.namespace_prefix = namespaces;
    }

    /// Where a C++ class-like node ends while the file is walked in brace
    /// scopes: the `}` that closes its body, or `None` to keep the tree's.
    fn cpp_body_end(&self, body: Option<SyntaxNode<'tree>>) -> Option<(i64, i64)> {
        let scopes = self.cpp_brace_scopes.as_ref()?;
        let close = scopes.close_of(body?.start_byte())?;
        Some(scopes.position_of(close + 1))
    }

    /// Open a class-like node's body as a scope for
    /// [`Self::visit_in_cpp_brace_scope`].
    fn open_cpp_class_scope(&mut self, id: &str, body: Option<SyntaxNode<'tree>>) {
        let Some(body) = body else {
            return;
        };
        let Some(close) = self
            .cpp_brace_scopes
            .as_ref()
            .and_then(|scopes| scopes.close_of(body.start_byte()))
        else {
            return;
        };
        if self
            .cpp_class_scopes
            .add(body.start_byte(), close, id.to_string())
        {
            self.cpp_class_scope_ids.insert(id.to_string());
        }
    }

    fn visit_node_inner(&mut self, node: SyntaxNode<'tree>) {
        let node_type = node.kind();
        let mut skip_children = false;

        if self.spec.language() == Language::CSharp
            && node_type == "namespace_declaration"
            && self.visit_csharp_block_namespace(node)
        {
            return;
        }

        // A Dart constant's declaration is walked as its constant's body,
        // which captures its function values once, for the constant
        // (upstream #2367).
        if !(self.spec.language() == Language::Dart && node_type == "static_final_declaration") {
            self.maybe_capture_fn_refs(node, node_type);
        }

        // `window.App = {…}` / `App.utils = {…}`: the object's functions are
        // the path's members (upstream #2363). Its whole subtree is handled
        // there.
        if node_type == "assignment_expression" && self.extract_assigned_object_owner(node, true) {
            return;
        }

        if node_type == "export_statement" && self.extract_store_module(node) {
            return;
        }

        // A re-export (`export { X } from './y'`, `export * from './y'`) is
        // a dependency on its module, as an import is; its children are
        // still visited.
        if crate::js_reexports::is_re_export(node, self.spec.language()) {
            self.extract_re_export(node);
        }

        if self.extract_c_function_macro(node) {
            return;
        }

        if self.visit_language_specific(node) {
            return;
        }

        if is_jsx_element_kind(node_type) {
            self.extract_jsx_component_ref(node);
        } else if has_type(self.spec.function_types(), node_type) {
            if self.is_inside_class_like_node() && has_type(self.spec.method_types(), node_type) {
                if self.spec.class_member_is_method(node, self.source) {
                    self.extract_method(node);
                } else {
                    self.extract_property(node);
                }
            } else {
                self.extract_function(node, None);
            }
            skip_children = true;
        } else if self.is_class_type_node(node, node_type) {
            self.extract_classified_class(node);
            skip_children = true;
        } else if has_type(self.spec.module_types(), node_type) {
            self.extract_class(node, NodeKind::Module);
            skip_children = true;
        } else if has_type(self.spec.extra_class_node_types(), node_type) {
            self.extract_class(node, NodeKind::Class);
            skip_children = true;
        } else if has_type(self.spec.method_types(), node_type)
            && !(matches!(self.spec.language(), Language::TypeScript | Language::Tsx)
                && matches!(node_type, "method_signature" | "abstract_method_signature")
                && !self.is_inside_class_like_node())
        {
            if self.spec.class_member_is_method(node, self.source) {
                self.extract_method(node);
            } else if is_ts_js_chain_language(self.spec.language()) {
                self.extract_ts_js_class_property(node);
            } else {
                self.extract_property(node);
            }
            skip_children = true;
        } else if has_type(self.spec.interface_types(), node_type) {
            self.extract_interface(node);
            skip_children = true;
        } else if has_type(self.spec.struct_types(), node_type) {
            self.extract_struct(node);
            skip_children = true;
        } else if has_type(self.spec.union_types(), node_type) {
            self.extract_union(node);
            skip_children = true;
        } else if has_type(self.spec.enum_types(), node_type) {
            self.extract_enum(node);
            skip_children = true;
        } else if has_type(self.spec.type_alias_types(), node_type) {
            self.extract_type_alias(node);
            skip_children = true;
        } else if self.spec.language() == Language::Cfml
            && self.cfml_dialect == Some(CfmlDialect::Script)
            && has_type(self.spec.variable_types(), node_type)
        {
            // A `var x = …` at the top of a `<cfscript>` body is a local of
            // the scope around the tag (the enclosing function, or the
            // component's pseudo-constructor), so its initializer's calls are
            // that scope's (upstream #2296 redirects them there; KEEP-RUST:
            // upstream also keeps the local as a variable node, here it mints
            // none, as a `var` in a script function's body does not).
            self.visit_function_body(node);
            skip_children = true;
        } else if has_type(self.spec.variable_types(), node_type)
            && (!self.is_inside_class_like_node() || self.is_type_scope_constant(node))
        {
            // C/C++: a class, struct, union or enum defined in the
            // declaration's type (`struct Foo { … } foo;`, `static struct { … }
            // SPT;`) is a definition like one written on its own, and the
            // variables keep their nodes beside it (upstream #2446). So is a
            // class the tree reads as a declaration's type in a file walked in
            // brace scopes (`class X {…}` glued to the tokens after it by error
            // recovery, #2426). In a class or function body the children walk
            // reaches it; here, this branch skips that walk.
            let defined_type = if self.walk_declared_types {
                child_by_field(node, "type")
                    .filter(|declared| crate::lang::is_class_like_definition(*declared))
            } else {
                None
            };
            if let Some(defined) = defined_type {
                self.visit_node(defined);
            }
            self.maybe_cpp_construction(node);
            // A type walked above captured its own function values, and so
            // did a Go initializer walked under the spec it declares, a
            // Python value walked under the name it assigns and a TS/JS
            // constant's or variable's initializer walked under it (#2743).
            let mut walked: Vec<usize> = defined_type
                .map(|defined| defined.id())
                .into_iter()
                .collect();
            if self.spec.language() == Language::Go {
                walked.extend(self.extract_go_variable(node));
            } else if self.spec.language() == Language::Python {
                walked.extend(self.extract_python_assignment(node));
            } else {
                walked.extend(self.extract_variable(node));
            }
            self.scan_fn_ref_subtree(node, 0, &walked);
            skip_children = true;
        } else if self.spec.language() == Language::Swift
            && node_type == "protocol_property_declaration"
        {
            self.extract_swift_protocol_property(node);
            skip_children = true;
        } else if self.spec.language() == Language::Swift
            && node_type == "property_declaration"
            && self.is_inside_class_like_node()
        {
            self.walk_swift_attribute_arguments(node);
            if let Some(computed) = swift_computed_property_body(node) {
                // A computed property is its own node; its getter is consumed by
                // the function-body walk, so skip the generic child descent that
                // would re-visit (and mis-node) the getter's local bindings.
                self.extract_swift_computed_property(node, computed);
                skip_children = true;
            } else if let Some(owner_id) = self.node_stack.last().cloned() {
                // #897 — a stored property inside a type is a node: a `static
                // let`/`static var` a shared constant/variable, an instance one
                // a field. Its property-wrapper attributes and declared type
                // attach to the enclosing type (tree-sitter.ts:453-487), and
                // children stay visited so initializer calls are captured.
                if let Some((name, is_let)) = swift_stored_property(node, self.source) {
                    let is_static = self.spec.is_static(node, self.source);
                    let kind = match (is_static, is_let) {
                        (true, true) => NodeKind::Constant,
                        (true, false) => NodeKind::Variable,
                        (false, _) => NodeKind::Field,
                    };
                    self.create_node(
                        kind,
                        &name,
                        node,
                        NodeExtra {
                            visibility: self.spec.get_visibility(node),
                            is_static,
                            ..NodeExtra::default()
                        },
                    );
                }
                self.extract_decorators_for(node, &owner_id);
                self.extract_variable_type_annotation(node, &owner_id);
            }
        } else if has_type(self.spec.import_types(), node_type) {
            self.extract_import(node);
        } else if has_type(self.spec.property_types(), node_type)
            && self.is_inside_class_like_node()
        {
            let prop_id = self.extract_property(node);
            // The code a property runs is the property's: its calls,
            // instantiations and reads attribute to it, as a method's do
            // (upstream #2345, #2348).
            let bodies = if prop_id.is_some() {
                self.property_bodies(node)
            } else {
                Vec::new()
            };
            if let Some(prop_id) = prop_id.filter(|_| !bodies.is_empty()) {
                self.node_stack.push(prop_id);
                let declared_type = child_by_field(node, "type");
                for body in &bodies {
                    self.extract_target_typed_new(Some(*body), declared_type);
                    self.visit_function_body(*body);
                }
                self.node_stack.pop();
            }
            // Whatever the body walk didn't cover (a C# property's
            // attributes, any other language's whole declaration) is scanned
            // for function-as-value candidates (#756); the bodies captured
            // their own.
            let walked = bodies.iter().map(|body| body.id()).collect::<Vec<_>>();
            self.scan_fn_ref_subtree(node, 0, &walked);
            skip_children = true;
        } else if has_type(self.spec.field_types(), node_type) && self.is_inside_class_like_node() {
            let walked = self.extract_field(node);
            // Scan the declaration for function-as-value candidates (#756):
            // Java `Runnable r = Main::cb`. A C# declarator or a Java
            // initializer `extract_field` walked captured its own (`List<
            // Action<int>> table = new() { TargetCb }` and `List.of(Main::cb)`
            // are the field's), so the scan skips it.
            self.scan_fn_ref_subtree(node, 0, &walked);
            skip_children = true;
        } else if is_rust_impl_item(self.spec.language(), node_type) {
            self.extract_rust_impl_item(node);
        } else if has_type(self.spec.call_types(), node_type) {
            self.extract_call(node);
        } else if self.spec.language() == Language::Kotlin && node_type == "infix_expression" {
            self.extract_kotlin_infix_call(node);
        } else if let Some(callee_name) = self.spec.extract_bare_call(node, self.source) {
            if let Some(caller_id) = self.node_stack.last().cloned() {
                self.push_ref(&caller_id, &callee_name, EdgeKind::Calls, node);
            }
        } else if INSTANTIATION_KINDS.contains(&node_type) {
            skip_children = self.extract_construction(node);
        } else if (node_type == "property_signature" || node_type == "method_signature")
            && self.is_inside_class_like_node()
        {
            if let Some(parent_id) = self.node_stack.last().cloned() {
                self.extract_type_annotations(node, &parent_id);
            }
        }

        if !skip_children {
            self.visit_named_children(node);
        }
    }

    /// A C# block namespace scopes only its own body (upstream #2220):
    /// serilog's Guard.cs opens `namespace JetBrains.Annotations { … }` and
    /// then declares `static class Guard` at the top level, and a file's
    /// second namespace is its own. A namespace written inside another is
    /// `Outer.Inner`, the dotted name a type's qualified name leads with, so
    /// it takes the outer's place on the scope while its body is walked.
    fn visit_csharp_block_namespace(&mut self, node: SyntaxNode<'tree>) -> bool {
        let Some(name) = self.spec.extract_package(node, self.source) else {
            return false;
        };
        let outer = self
            .node_stack
            .last()
            .and_then(|id| self.nodes.iter().find(|n| &n.id == id))
            .filter(|n| n.kind == NodeKind::Namespace)
            .map(|n| (n.id.clone(), n.name.clone()));
        if outer.is_some() {
            self.node_stack.pop();
        }
        let full = outer.as_ref().map_or_else(
            || name.clone(),
            |(_, outer_name)| format!("{outer_name}.{name}"),
        );
        let namespace = self.create_node(NodeKind::Namespace, &full, node, NodeExtra::default());
        if let Some(namespace) = &namespace {
            self.node_stack.push(namespace.id.clone());
        }
        self.visit_named_children(node);
        if namespace.is_some() {
            self.node_stack.pop();
        }
        if let Some((id, _)) = outer {
            self.node_stack.push(id);
        }
        true
    }

    fn visit_named_children(&mut self, node: SyntaxNode<'tree>) {
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                self.visit_node(child);
            }
        }
    }

    fn visit_language_specific(&mut self, node: SyntaxNode<'tree>) -> bool {
        match self.spec.language() {
            Language::Scala => self.visit_scala_node(node),
            Language::Kotlin => self.visit_kotlin_node(node),
            Language::Dart => self.visit_dart_node(node),
            Language::Lua | Language::Luau => self.visit_lua_node(node),
            Language::ObjC => self.visit_objc_node(node),
            Language::Ruby => self.visit_ruby_node(node),
            Language::Php => self.visit_php_node(node),
            Language::R => self.visit_r_node(node),
            Language::Gdscript => self.visit_gdscript_node(node),
            Language::Cpp => self.visit_cpp_node(node),
            Language::Solidity => self.visit_solidity_node(node),
            Language::Nix => self.visit_nix_node(node),
            Language::Terraform => self.visit_terraform_node(node),
            Language::Erlang => self.visit_erlang_node(node),
            Language::Cfml => self.visit_cfml_node(node),
            Language::Pascal => self.visit_pascal_node(node),
            _ => false,
        }
    }

    /// Pascal extraction beyond the spec's type sets: a routine's
    /// implementation (`defProc`), whose `block` body tree-sitter-pascal
    /// puts beside its `declProc` header, not in it (G19, upstream
    /// `extractPascalDefProc`).
    fn visit_pascal_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() == "defProc" {
            self.extract_pascal_def_proc(node);
            return true;
        }
        false
    }

    /// A Pascal routine's implementation: its body is walked for calls under
    /// the routine's node, the one its declaration made. That node is found
    /// by the name the header writes (`TAuthService.Login`, then `Login`), in
    /// any case; an implementation of a routine nothing declared and whose
    /// name has no `.` (`procedure Helper;` only in `implementation`) makes
    /// it, a function on the header's line. Anything else's body is the
    /// enclosing scope's, the file's. An implementation makes no second node
    /// for a declared routine.
    fn extract_pascal_def_proc(&mut self, node: SyntaxNode<'tree>) {
        let Some(header) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "declProc")
        else {
            return;
        };
        let Some(name_node) = child_by_field(header, "name") else {
            return;
        };
        let full_name = node_text(name_node, self.source).trim().to_string();
        let short_name = full_name.rsplit('.').next().unwrap_or(&full_name);
        let full_key = full_name.to_lowercase();
        let short_key = short_name.to_lowercase();
        let index = self
            .pascal_routines
            .get_or_insert_with(|| pascal_routine_index(&self.nodes));
        let mut routine = index
            .get(&full_key)
            .or_else(|| index.get(&short_key))
            .cloned();
        if routine.is_none() && !full_name.contains('.') {
            if let Some(id) = self.extract_pascal_free_function(header) {
                let index = self.pascal_routines.get_or_insert_with(HashMap::new);
                index.insert(full_key, id.clone());
                index.entry(short_key).or_insert_with(|| id.clone());
                routine = Some(id);
            }
        }
        let Some(routine) = routine.or_else(|| self.node_stack.last().cloned()) else {
            return;
        };
        self.walk_pascal_routine(node, routine);
    }

    /// A routine nested in another, before its body. Pascal declares it
    /// nowhere else, so it is a function of its own on its header's line,
    /// whatever else in the file shares its name: it is neither looked up
    /// in the file's routine index nor added to it, so no routine of the
    /// unit or method of a class takes its calls, and no routine written
    /// after it takes it for theirs. Its body, and the routines nested in
    /// it, are read under it. A header whose name has a `.` makes none; its
    /// body is the enclosing scope's.
    fn extract_pascal_nested_routine(&mut self, node: SyntaxNode<'tree>) {
        let Some(header) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "declProc")
        else {
            return;
        };
        let Some(name_node) = child_by_field(header, "name") else {
            return;
        };
        let routine = if node_text(name_node, self.source).contains('.') {
            None
        } else {
            self.extract_pascal_free_function(header)
        };
        let Some(routine) = routine.or_else(|| self.node_stack.last().cloned()) else {
            return;
        };
        self.walk_pascal_routine(node, routine);
    }

    /// The function a routine's `declProc` header makes in the enclosing
    /// scope, a free one on the header's line: its id, or `None` when the
    /// header makes no function.
    fn extract_pascal_free_function(&mut self, header: SyntaxNode<'tree>) -> Option<String> {
        let made = self.nodes.len();
        self.extract_function(header, None);
        self.nodes
            .get(made)
            .filter(|minted| minted.kind == NodeKind::Function)
            .map(|minted| minted.id.clone())
    }

    /// A routine's body, walked for its calls with `routine` as their
    /// caller (upstream `walkPascalRoutine`). Only its first `block` is: a
    /// `{$IFDEF}` around two bodies leaves a second. A routine nested in it,
    /// before its body, is a function of its own
    /// ([`Self::extract_pascal_nested_routine`]). Where the routine's tree
    /// has errors, its parse can swallow the routines after it, which start
    /// their lines where it does or further left: those, and any routine
    /// after its body, are the enclosing scope's, found by name as any
    /// implementation is, and read once its body is.
    fn walk_pascal_routine(&mut self, node: SyntaxNode<'tree>, routine: String) {
        let broken = node.has_error();
        let column = node.start_position().column;
        let mut block = None;
        let mut nested = Vec::new();
        let mut misplaced = Vec::new();
        for child in node.named_children(&mut node.walk()) {
            match child.kind() {
                "defProc" => {
                    if block.is_some() || (broken && child.start_position().column <= column) {
                        misplaced.push(child);
                    } else {
                        nested.push(child);
                    }
                }
                "block" if block.is_none() => block = Some(child),
                _ => {}
            }
        }
        for child in nested {
            self.extract_pascal_nested_routine(child);
        }
        if let Some(block) = block {
            self.node_stack.push(routine);
            self.visit_function_body(block);
            self.node_stack.pop();
        }
        for child in misplaced {
            self.extract_pascal_def_proc(child);
        }
    }

    /// Erlang extraction (upstream `erlangExtractor.visitNode`, `erlang.ts`,
    /// #1165 — the extraction slice only). Erlang is form-based, so `ERLANG_SPEC`
    /// returns `&[]` for the C-family type-sets and this custom visitor owns the
    /// symbol-bearing forms and the call/reference edges. Every unhandled kind
    /// returns `false` → the generic `visit_named_children` descent (so
    /// `source_file`/`function_clause` bodies are walked into automatically, and
    /// `module_attribute`/`import_attribute`/`pp_include`/`pp_include_lib` fall
    /// through to the generic package/import machinery). Strictly
    /// `Language::Erlang`-guarded + shape-guarded.
    ///
    /// Form dispatch: `fun_decl` → merged Function (clause-merge dedup);
    /// `record_decl` → Struct + Field children; `type_alias`/`opaque` →
    /// TypeAlias; `pp_define` → Constant. Call/reference edges: a `call` →
    /// `Calls` (remote qualified `mod::f/arity`); `internal_fun`/`external_fun`
    /// and the four record-expression forms → `References` (function VALUES /
    /// record USAGES, not calls). `spec`/`callback`/`type_alias`/`opaque`/
    /// `record_decl` are consumed WITHOUT descending into their type-position
    /// `call` children, so `-spec f(integer()) -> integer().` mints no bogus
    /// `integer` call ref. Static gen_server and spawn/apply MFA dispatch is
    /// lifted here, and so are a `-behaviour` (`implements`), a macro use
    /// (its `-define`, whose replacement is walked from the macro) and an
    /// application resource file's tuple (W7-24d).
    /// CFML extraction (upstream `CfmlExtractor`, `cfml-extractor.ts`). A
    /// first-token sniff (`is_bare_script_cfml`) selects the dialect.
    /// Bare-script: the cfscript type-set config drives the generic dispatch,
    /// so this visitor owns only the unnamed script `component`/`interface`
    /// (file-name rename + script-style `extends`). Tag: the `program` is
    /// walked tag by tag ([`Self::walk_cfml_program`]), each `<cfscript>` and
    /// `<cfquery>` body read with its own grammar over the file's bytes
    /// (upstream #2296, the deferred second in-tree parse).
    /// `Language::Cfml`-guarded.
    fn visit_cfml_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match self.cfml_dialect() {
            CfmlDialect::Script => match node.kind() {
                "component" | "interface" => {
                    self.emit_cfml_script_component(node);
                    true
                }
                _ => false,
            },
            CfmlDialect::Query => false,
            CfmlDialect::Tag => {
                if node.kind() == "program" {
                    self.walk_cfml_program(node);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// The dialect this walk reads: the one a snippet walk was started in,
    /// else the file's.
    fn cfml_dialect(&self) -> CfmlDialect {
        self.cfml_dialect.unwrap_or_else(|| {
            if crate::lang::is_bare_script_cfml(self.source) {
                CfmlDialect::Script
            } else {
                CfmlDialect::Tag
            }
        })
    }

    /// Ports `extractBareScript`: the unnamed script `component`/`interface` is
    /// named from the FILE, qualified `{file}::{name}`; script-style `extends`
    /// becomes an `Extends` ref; the body is walked for the generic dispatch.
    fn emit_cfml_script_component(&mut self, node: SyntaxNode<'tree>) {
        let source = self.source;
        let name = crate::lang::cfml_component_name_from_path(self.file_path);
        let kind = match self.spec.classify_class_node(node) {
            NodeKind::Interface => NodeKind::Interface,
            _ => NodeKind::Class,
        };
        let qualified_name = format!("{}::{}", self.file_path, name);
        let Some(created) = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                qualified_name: Some(qualified_name),
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        // `component extends="Base" implements="IFoo,IBar"` (also `interface
        // extends="IBase"`): generic name=value attributes, each name a ref
        // at its value (upstream's component_attribute inheritance; the
        // implements list since W4-CF-02, upstream #1152's dotted-implements
        // case).
        if let Some((extends, value)) = crate::lang::cfml_component_attr(node, "extends", source) {
            let extends = extends.trim();
            if !extends.is_empty() {
                self.push_ref(&created.id, extends, EdgeKind::Extends, value);
            }
        }
        if let Some((implements, value)) =
            crate::lang::cfml_component_attr(node, "implements", source)
        {
            for iface in implements
                .split(',')
                .map(str::trim)
                .filter(|i| !i.is_empty())
            {
                self.push_ref(&created.id, iface, EdgeKind::Implements, value);
            }
        }
        self.node_stack.push(created.id);
        self.visit_named_children(node);
        self.node_stack.pop();
    }

    /// Ports `walkProgram`: the `program`'s children with one forward cursor,
    /// since a `<cfcomponent>` consumes the run of FOLLOWING siblings that is
    /// its body (the grammar's implicit end tag). Template code outside a
    /// component is the file's.
    fn walk_cfml_program(&mut self, root: SyntaxNode<'tree>) {
        let mut child = root.named_child(0);
        while let Some(current) = child {
            if current.kind() == "cf_component_open_tag" {
                child = self
                    .extract_cfml_tag_component(current)
                    .next_named_sibling();
                continue;
            }
            self.visit_cfml_tag(current, root.kind(), None, true);
            child = current.next_named_sibling();
        }
    }

    /// Ports `extractComponent`: Class from the `name` tag-attr else file;
    /// `extends`/`implements` tag-attr refs; the open tag's following siblings
    /// up to `cf_component_close_tag` are the component's scope, and the class
    /// spans to that close tag. Returns the last node consumed.
    fn extract_cfml_tag_component(&mut self, open_tag: SyntaxNode<'tree>) -> SyntaxNode<'tree> {
        let source = self.source;
        let name = crate::lang::cfml_tag_attr(open_tag, "name", source)
            .unwrap_or_else(|| crate::lang::cfml_component_name_from_path(self.file_path));
        let qualified_name = format!("{}::{}", self.file_path, name);
        let extends = crate::lang::cfml_tag_attr(open_tag, "extends", source);
        let implements = crate::lang::cfml_tag_attr(open_tag, "implements", source);
        let Some(created) = self.create_node(
            NodeKind::Class,
            &name,
            open_tag,
            NodeExtra {
                is_exported: true,
                qualified_name: Some(qualified_name),
                ..NodeExtra::default()
            },
        ) else {
            return open_tag;
        };
        if let Some(extends) = extends {
            let extends = extends.trim();
            if !extends.is_empty() {
                self.push_ref(&created.id, extends, EdgeKind::Extends, open_tag);
            }
        }
        if let Some(implements) = implements {
            for iface in implements.split(',') {
                let iface = iface.trim();
                if !iface.is_empty() {
                    self.push_ref(&created.id, iface, EdgeKind::Implements, open_tag);
                }
            }
        }
        let parent_kind = open_tag.parent().map_or("", |parent| parent.kind());
        self.node_stack.push(created.id.clone());
        let mut last = open_tag;
        let mut sibling = open_tag.next_named_sibling();
        while let Some(current) = sibling {
            last = current;
            if current.kind() == "cf_component_close_tag" {
                break;
            }
            // Component scope: cffunctions are its methods, pseudo-constructor
            // code's calls (a component-level `<cfset init()>`) are its own.
            self.visit_cfml_tag(current, parent_kind, Some(&name), true);
            sibling = current.next_named_sibling();
        }
        self.node_stack.pop();
        let end_line = last.end_position().row as i64 + 1;
        if let Some(class) = self.nodes.iter_mut().find(|node| node.id == created.id) {
            class.end_line = end_line;
        }
        last
    }

    /// Ports `visitTag`: one node of tag markup in the scope on top of the
    /// node stack (the function whose body it is, else the component, else
    /// the file), which owns the calls it makes. `decl_scope` is true outside
    /// function bodies, where a `<cffunction>` declares a function of the
    /// scope; `class_name` is set at component or interface scope, where
    /// those functions are methods.
    ///
    /// - `<cfscript>` / `<cfquery>` bodies are read with their own grammars.
    /// - A `<cffunction>` reached at declaration scope is extracted at any
    ///   depth (`<cfprocessingdirective>` around Application.cfc's handlers,
    ///   `<cfsilent>` around a template's helpers), never through an ERROR
    ///   node (a `<cfcomponent>` the parser lost would misfile its methods).
    ///   Inside a function body it is skipped (CFML rejects it).
    /// - `<cfinterface>` is an interface; `<cfloop condition="…">` is an
    ///   expression written as an attribute's text.
    /// - An expression in tag position (the value of `<cfset>`, the condition
    ///   of `<cfif>`/`<cfelseif>`, the operand of `<cfreturn>`, a `#hash#`
    ///   anywhere in markup) is walked as its scope's code.
    fn visit_cfml_tag(
        &mut self,
        node: SyntaxNode<'tree>,
        parent_kind: &str,
        class_name: Option<&str>,
        decl_scope: bool,
    ) {
        if self.walk_aborted {
            return;
        }
        if self.walk_depth >= MAX_WALK_DEPTH {
            self.walk_aborted = true;
            return;
        }
        self.walk_depth += 1;
        self.visit_cfml_tag_inner(node, parent_kind, class_name, decl_scope);
        self.walk_depth -= 1;
    }

    fn visit_cfml_tag_inner(
        &mut self,
        node: SyntaxNode<'tree>,
        parent_kind: &str,
        class_name: Option<&str>,
        decl_scope: bool,
    ) {
        let kind = node.kind();
        match kind {
            "cf_script_tag" => {
                self.delegate_cfml_script_tag(node, class_name);
                return;
            }
            // The SQL body is opaque to this grammar; the walk below reaches
            // only the tag's attributes (`datasource="#dsn()#"`).
            "cf_query_tag" => self.delegate_cfml_query_tag(node),
            "cf_function_tag" => {
                if decl_scope {
                    self.emit_cfml_tag_function(node, class_name.is_some());
                }
                return;
            }
            "cf_tag" => {
                let tag_name = crate::lang::cfml_tag_name(node, self.source);
                if tag_name.as_deref() == Some("interface") && decl_scope && class_name.is_none() {
                    self.extract_cfml_interface_tag(node);
                    return;
                }
                // `<cfloop condition="hasNext()">`: the one common tag
                // attribute whose plain text is a CFML expression.
                if tag_name.as_deref() == Some("loop") {
                    let start = crate::lang::cfml_start_tag(node).unwrap_or(node);
                    if let Some(Some(condition)) =
                        crate::lang::cfml_tag_attr_value_node(start, "condition", self.source)
                    {
                        self.read_cfml_snippet_refs(condition, CfmlDialect::Script);
                    }
                }
            }
            _ => {
                if CFML_TAG_EXPRESSION_PARENTS.contains(&parent_kind)
                    && CFML_TAG_EXPRESSION_TYPES.contains(&kind)
                {
                    self.visit_cfml_tag_expression(node);
                    return;
                }
            }
        }
        let decl_scope = decl_scope && kind != "ERROR";
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                self.visit_cfml_tag(child, kind, class_name, decl_scope);
            }
        }
    }

    /// An expression in tag markup, walked as the code of the scope on top of
    /// the node stack. It declares nothing (upstream keeps only an
    /// expression's references): a closure written in it is its scope's code,
    /// so whatever node its walk minted is dropped and that node's references
    /// go to the scope.
    fn visit_cfml_tag_expression(&mut self, node: SyntaxNode<'tree>) {
        let Some(scope) = self.node_stack.last().cloned() else {
            return;
        };
        let nodes_before = self.nodes.len();
        let edges_before = self.edges.len();
        let refs_before = self.unresolved_references.len();
        self.visit_function_body(node);
        if self.nodes.len() == nodes_before {
            return;
        }
        let minted: HashSet<String> = self
            .nodes
            .drain(nodes_before..)
            .map(|minted| minted.id)
            .collect();
        let edges = self.edges.split_off(edges_before);
        self.edges.extend(
            edges
                .into_iter()
                .filter(|edge| !minted.contains(&edge.source) && !minted.contains(&edge.target)),
        );
        for reference in &mut self.unresolved_references[refs_before..] {
            if minted.contains(&reference.from_node_id) {
                reference.from_node_id = scope.clone();
            }
        }
    }

    /// Ports `extractInterfaceTag`: `<cfinterface extends="IBase, IOther">`, a
    /// generic `cf_tag` whose body (the `<cffunction>` signatures) is ordinary
    /// nested children. Named like a component (the file, unless a `name`
    /// attribute says otherwise), with an `extends` per comma-separated
    /// parent, and its functions as methods.
    fn extract_cfml_interface_tag(&mut self, tag: SyntaxNode<'tree>) {
        let source = self.source;
        let start = crate::lang::cfml_start_tag(tag).unwrap_or(tag);
        let name = crate::lang::cfml_tag_attr(start, "name", source)
            .unwrap_or_else(|| crate::lang::cfml_component_name_from_path(self.file_path));
        let qualified_name = format!("{}::{}", self.file_path, name);
        let Some(created) = self.create_node(
            NodeKind::Interface,
            &name,
            tag,
            NodeExtra {
                is_exported: true,
                qualified_name: Some(qualified_name),
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        if let Some(list) = crate::lang::cfml_tag_attr(start, "extends", source) {
            for parent in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                self.push_ref(&created.id, parent, EdgeKind::Extends, start);
            }
        }
        self.node_stack.push(created.id);
        for i in 0..tag.named_child_count() {
            if let Some(child) = tag.named_child(i as u32) {
                self.visit_cfml_tag(child, tag.kind(), Some(&name), true);
            }
        }
        self.node_stack.pop();
    }

    /// Ports `extractFunctionTag`: Method (in a component or interface) or
    /// Function (top-level) from the `name` tag-attr (skip if absent),
    /// visibility from `access`, return type from `returntype`; the body is
    /// walked as tag markup of this function's scope.
    fn emit_cfml_tag_function(&mut self, node: SyntaxNode<'tree>, is_method: bool) {
        let source = self.source;
        let Some(name) = crate::lang::cfml_tag_attr(node, "name", source) else {
            return;
        };
        let visibility = crate::lang::cfml_tag_attr(node, "access", source).and_then(|access| {
            match access.trim().to_ascii_lowercase().as_str() {
                "private" => Some("private".to_string()),
                "package" => Some("internal".to_string()),
                "remote" | "public" => Some("public".to_string()),
                _ => None,
            }
        });
        let return_type = crate::lang::cfml_tag_attr(node, "returntype", source)
            .map(|rt| rt.trim().to_string())
            .filter(|rt| !rt.is_empty());
        let kind = if is_method {
            NodeKind::Method
        } else {
            NodeKind::Function
        };
        let Some(created) = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                visibility,
                return_type,
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        self.node_stack.push(created.id);
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                self.visit_cfml_tag(child, node.kind(), None, false);
            }
        }
        self.node_stack.pop();
    }

    /// Ports `delegateScriptTag`: a `<cfscript>` body read with the cfscript
    /// grammar over this file's bytes, so every position is the file's. At
    /// component scope (`class_name`), the functions declared at the script's
    /// top level are the component's methods (the ColdBox ModuleConfig shape)
    /// and every symbol's qualified name is scoped under the component; a
    /// closure inside another function stays a function. A `var x = …` at the
    /// script's top level is a local of the enclosing scope (see the
    /// variable branch of `visit_node_inner`).
    fn delegate_cfml_script_tag(
        &mut self,
        script_tag: SyntaxNode<'tree>,
        class_name: Option<&str>,
    ) {
        let Some(content) = script_tag
            .named_children(&mut script_tag.walk())
            .find(|child| child.kind() == "cf_script_content")
        else {
            return;
        };
        let Some(scope) = self.node_stack.last().cloned() else {
            return;
        };
        let Some(mut snippet) = self.walk_cfml_snippet(content, CfmlDialect::Script) else {
            return;
        };
        let top_level: HashSet<String> = snippet
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Contains && edge.source == scope)
            .map(|edge| edge.target.clone())
            .collect();
        if let Some(class_name) = class_name {
            // A re-kinded method gets the id of a method (the id formula
            // carries the kind; KEEP-RUST: upstream keeps the function's id).
            let mut renamed: HashMap<String, String> = HashMap::new();
            for node in &mut snippet.nodes {
                if node.kind == NodeKind::Function && top_level.contains(&node.id) {
                    node.kind = NodeKind::Method;
                    let id = self.node_ids.generate(
                        self.file_path,
                        NodeKind::Method,
                        &node.name,
                        node.start_line as u32,
                        utf16_column_at(self.source, node.start_line, node.start_column),
                    );
                    renamed.insert(std::mem::replace(&mut node.id, id.clone()), id);
                }
                node.qualified_name = format!("{class_name}::{}", node.qualified_name);
            }
            if !renamed.is_empty() {
                for edge in &mut snippet.edges {
                    if let Some(id) = renamed.get(&edge.source) {
                        edge.source = id.clone();
                    }
                    if let Some(id) = renamed.get(&edge.target) {
                        edge.target = id.clone();
                    }
                }
                for reference in &mut snippet.references {
                    if let Some(id) = renamed.get(&reference.from_node_id) {
                        reference.from_node_id = id.clone();
                    }
                }
            }
        }
        self.nodes.extend(snippet.nodes);
        self.edges.extend(snippet.edges);
        self.unresolved_references.extend(snippet.references);
        self.errors.extend(snippet.errors);
    }

    /// Ports `delegateQueryTag`: the `#hash#` expressions of a `<cfquery>`
    /// SQL body (`#getCurrentUser().getId()#` in a WHERE clause) read with the
    /// cfquery grammar; only their references are kept.
    fn delegate_cfml_query_tag(&mut self, query_tag: SyntaxNode<'tree>) {
        let Some(content) = query_tag
            .named_children(&mut query_tag.walk())
            .find(|child| child.kind() == "cf_query_content")
        else {
            return;
        };
        self.read_cfml_snippet_refs(content, CfmlDialect::Query);
    }

    /// The references of the CFML read from `range`'s bytes with the grammar
    /// of `dialect`, all of them the scope's on top of the node stack: an
    /// expression or a SQL body declares nothing.
    fn read_cfml_snippet_refs(&mut self, range: SyntaxNode<'tree>, dialect: CfmlDialect) {
        let Some(scope) = self.node_stack.last().cloned() else {
            return;
        };
        let Some(snippet) = self.walk_cfml_snippet(range, dialect) else {
            return;
        };
        for mut reference in snippet.references {
            reference.from_node_id = scope.clone();
            self.unresolved_references.push(reference);
        }
        self.errors.extend(snippet.errors);
    }

    /// Parse the bytes of `range` (and nothing else) of this file with the
    /// cfscript or cfquery grammar, so every position in the tree is the
    /// file's, and walk the tree under the scope on top of the node stack,
    /// sharing this walk's id allocator (upstream re-parses the text on its
    /// own and shifts its lines; KEEP-RUST: the ids and columns are the
    /// file's).
    fn walk_cfml_snippet(
        &mut self,
        range: SyntaxNode<'tree>,
        dialect: CfmlDialect,
    ) -> Option<CfmlSnippet> {
        let scope = self.node_stack.last().cloned()?;
        let language: tree_sitter::Language = match dialect {
            CfmlDialect::Script => tree_sitter_cfml::LANGUAGE_CFSCRIPT.into(),
            CfmlDialect::Query => tree_sitter_cfml::LANGUAGE_CFQUERY.into(),
            CfmlDialect::Tag => return None,
        };
        if range.end_byte() <= range.start_byte() {
            return None;
        }
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).ok()?;
        parser
            .set_included_ranges(&[tree_sitter::Range {
                start_byte: range.start_byte(),
                end_byte: range.end_byte(),
                start_point: range.start_position(),
                end_point: range.end_position(),
            }])
            .ok()?;
        let tree = parser.parse(self.source, None)?;
        let root = tree.root_node();
        // A snippet nested past the limit fails its whole file, as a deep
        // tag tree does: no partial graph without the snippet.
        if ast_exceeds_safe_depth(root, self.spec.language()) {
            self.walk_aborted = true;
            return None;
        }
        let mut walker = TreeSitterWalker::new(self.file_path, self.source, self.spec, root);
        walker.raw_source = self.raw_source;
        walker.cfml_dialect = Some(dialect);
        walker.node_ids = std::mem::take(&mut self.node_ids);
        walker.node_stack = vec![scope];
        walker.walk_depth = self.walk_depth;
        walker.visit_node(root);
        walker.flush_fn_ref_candidates();
        self.node_ids = std::mem::take(&mut walker.node_ids);
        if walker.walk_aborted {
            self.walk_aborted = true;
            return None;
        }
        Some(CfmlSnippet {
            nodes: walker.nodes,
            edges: walker.edges,
            references: walker.unresolved_references,
            errors: walker.errors,
        })
    }

    fn visit_erlang_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "fun_decl" => {
                self.visit_erlang_fun_decl(node);
                true
            }
            "record_decl" => {
                self.visit_erlang_record_decl(node);
                true
            }
            "type_alias" | "opaque" => {
                // Type-position bodies are `call` nodes; consume without descent
                // so no bogus type call refs are minted.
                if let Some(name) = crate::lang::erlang_type_alias_name(node, self.source) {
                    let signature: String =
                        crate::lang::erlang_collapse_ws(&node_text(node, self.source))
                            .chars()
                            .take(200)
                            .collect();
                    self.create_node(
                        NodeKind::TypeAlias,
                        &name,
                        node,
                        NodeExtra {
                            signature: Some(signature),
                            ..NodeExtra::default()
                        },
                    );
                }
                true
            }
            "pp_define" => {
                if let Some(name) = crate::lang::erlang_macro_name(node, self.source) {
                    let signature: String =
                        crate::lang::erlang_collapse_ws(&node_text(node, self.source))
                            .chars()
                            .take(200)
                            .collect();
                    let created = self.create_node(
                        NodeKind::Constant,
                        &name,
                        node,
                        NodeExtra {
                            signature: Some(signature),
                            ..NodeExtra::default()
                        },
                    );
                    // The replacement runs where the macro is used, and its
                    // references are the macro's, once: each `?M(…)` use
                    // calls the macro, so `caller → M → callee` holds
                    // without a copy per use (upstream #1168).
                    if let Some(created) = created
                        && let Some(replacement) = child_by_field(node, "replacement")
                    {
                        self.node_stack.push(created.id);
                        self.visit_node(replacement);
                        self.node_stack.pop();
                    }
                }
                true
            }
            // `-behaviour(m)` implements m's callbacks, from the module
            // (upstream #1169); an OTP behaviour stays unresolved.
            "behaviour_attribute" => {
                if let Some(name) = child_by_field(node, "name")
                    .map(|name| crate::lang::erlang_atom_text(name, self.source))
                    .filter(|name| !name.is_empty())
                    && let Some(from) = self.node_stack.last().cloned()
                {
                    self.push_ref(&from, &name, EdgeKind::Implements, node);
                }
                true
            }
            // A macro use links its `-define` (upstream #1168): a
            // function-like use (`?LOG(X)`) calls it, a bare read
            // (`?TIMEOUT`) references it; a predefined macro has no
            // definition. Its arguments are walked as code.
            "macro_call_expr" => {
                if let Some(name) = child_by_field(node, "name")
                    .map(|name| node_text(name, self.source))
                    .filter(|name| !ERLANG_PREDEFINED_MACROS.contains(&name.as_str()))
                    && let Some(from) = self.node_stack.last().cloned()
                {
                    let kind = if child_by_field(node, "args").is_some() {
                        EdgeKind::Calls
                    } else {
                        EdgeKind::References
                    };
                    self.push_ref(&from, &name, kind, node);
                }
                self.visit_named_children(node);
                true
            }
            // An OTP application resource file's `{application, Name,
            // Props}.` (upstream #1169).
            "tuple"
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == "source_file")
                    && crate::engine::is_erlang_app_file(self.file_path)
                    && node.named_child(0).is_some_and(|first| {
                        first.kind() == "atom"
                            && crate::lang::erlang_atom_text(first, self.source) == "application"
                    }) =>
            {
                self.visit_erlang_app_tuple(node);
                true
            }
            // -spec / -callback: their type expressions parse as `call` nodes;
            // consume the subtree so the walker doesn't mint bogus type call
            // refs to `integer()`/`term()`/etc.
            "spec" | "callback" => true,
            // Call / reference edges.
            "call" => {
                self.visit_erlang_call(node);
                // Descend so nested calls in the argument list are captured.
                self.visit_named_children(node);
                true
            }
            "remote" => {
                // The remote-call `Calls` edge is emitted when the inner `call`
                // is visited (it reads the module qualifier from this parent).
                // Descend so the inner `call` (and its args) are reached.
                false
            }
            "internal_fun" | "external_fun" => {
                if let Some(name) = crate::lang::erlang_fun_value_ref_name(node, self.source) {
                    if let Some(from) = self.node_stack.last().cloned() {
                        self.push_ref(&from, &name, EdgeKind::References, node);
                    }
                }
                true
            }
            "record_expr" | "record_update_expr" | "record_index_expr" | "record_field_expr" => {
                if let Some(name) = crate::lang::erlang_record_ref_name(node, self.source) {
                    if let Some(from) = self.node_stack.last().cloned() {
                        self.push_ref(&from, &name, EdgeKind::References, node);
                    }
                }
                // Descend so nested expressions (field values, base exprs) are
                // walked for further refs.
                self.visit_named_children(node);
                true
            }
            _ => false,
        }
    }

    /// An application tuple's graph: `{mod, {Mod, _}}` references the
    /// application-callback module, and `{applications, […]}` and
    /// `{included_applications, […]}` import the apps it depends on; the
    /// other properties carry none (upstream `handleAppResourceTuple`).
    fn visit_erlang_app_tuple(&mut self, node: SyntaxNode<'tree>) {
        let Some(from) = self.node_stack.last().cloned() else {
            return;
        };
        let Some(props) = node.named_child(2).filter(|props| props.kind() == "list") else {
            return;
        };
        for prop in props.named_children(&mut props.walk()) {
            if prop.kind() != "tuple" || prop.named_child_count() < 2 {
                continue;
            }
            let (Some(key), Some(value)) = (prop.named_child(0), prop.named_child(1)) else {
                continue;
            };
            if key.kind() != "atom" {
                continue;
            }
            let key = crate::lang::erlang_atom_text(key, self.source);
            let push = |walker: &mut Self, atom: SyntaxNode<'tree>, kind: EdgeKind| {
                let name = crate::lang::erlang_atom_text(atom, walker.source);
                if !name.is_empty() {
                    walker.push_ref(&from, &name, kind, atom);
                }
            };
            if key == "mod" && value.kind() == "tuple" {
                if let Some(module) = value.named_child(0).filter(|m| m.kind() == "atom") {
                    push(self, module, EdgeKind::References);
                }
            } else if matches!(key.as_str(), "applications" | "included_applications")
                && value.kind() == "list"
            {
                for app in value.named_children(&mut value.walk()) {
                    if app.kind() == "atom" {
                        push(self, app, EdgeKind::Imports);
                    }
                }
            }
        }
    }

    /// `fun_decl` → merged Function with the clause-merge dedup rule: the grammar
    /// emits one `fun_decl` per clause, so a `fun_decl` whose clause name and
    /// arity equal the previously-emitted function is a CONTINUATION — no new
    /// symbol; its clause bodies' refs attribute to the existing function id.
    /// A same-name different-arity declaration is a distinct function. A clause
    /// with no static name (macro-templated) is skipped.
    fn visit_erlang_fun_decl(&mut self, node: SyntaxNode<'tree>) {
        let clauses = crate::lang::erlang_function_clauses(node);
        let Some(first) = clauses.first().copied() else {
            return; // macro-templated clause — no static name
        };
        let Some(name) = crate::lang::erlang_clause_name(first, self.source) else {
            return;
        };
        let arity = crate::lang::erlang_node_arity(first);

        // Continuation clause: extend the existing node's span and attribute
        // this clause's refs to it.
        if self.erlang_last_fn_name.as_deref() == Some(name.as_str())
            && self.erlang_last_fn_arity == Some(arity)
        {
            if let Some(existing_id) = self.erlang_last_fn_id.clone() {
                let end_line = node.end_position().row as i64 + 1;
                if let Some(existing) = self.nodes.iter_mut().find(|n| n.id == existing_id) {
                    if end_line > existing.end_line {
                        existing.end_line = end_line;
                    }
                }
                self.node_stack.push(existing_id);
                for clause in &clauses {
                    self.visit_named_children(*clause);
                }
                self.node_stack.pop();
                return;
            }
        }

        let spec = crate::lang::erlang_preceding_spec(node, &name, arity, self.source);
        let signature = match spec {
            Some(spec_node) => Some(
                crate::lang::erlang_collapse_ws(&node_text(spec_node, self.source))
                    .chars()
                    .take(300)
                    .collect::<String>(),
            ),
            None => crate::lang::erlang_clause_header(first, self.source),
        };
        let docstring = self.docstring_for(spec.unwrap_or(node));
        let exports = crate::lang::erlang_module_exports(self.root, self.source);
        let is_exported = exports.contains(&name, arity);
        let qualified_name = format!("{}/{}", self.build_qualified_name(&name), arity);

        let Some(func) = self.create_node(
            NodeKind::Function,
            &name,
            node,
            NodeExtra {
                docstring,
                signature,
                is_exported,
                qualified_name: Some(qualified_name),
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        self.node_stack.push(func.id.clone());
        // The whole clause is walked (not just the body) so record patterns in
        // the arguments and guard calls contribute references too.
        for clause in &clauses {
            self.visit_named_children(*clause);
        }
        self.node_stack.pop();
        self.erlang_last_fn_name = Some(name);
        self.erlang_last_fn_arity = Some(arity);
        self.erlang_last_fn_id = Some(func.id);
    }

    /// `record_decl` → Struct + one Field per `record_field` direct child. Ports
    /// `handleRecordDecl` (erlang.ts:145-162). Field types/defaults are
    /// type-position exprs — NOT descended.
    fn visit_erlang_record_decl(&mut self, node: SyntaxNode<'tree>) {
        let Some(name_node) = child_by_field(node, "name") else {
            return;
        };
        let name = crate::lang::erlang_atom_text(name_node, self.source);
        if name.is_empty() {
            return;
        }
        let signature: String = crate::lang::erlang_collapse_ws(&node_text(node, self.source))
            .chars()
            .take(300)
            .collect();
        let docstring = self.docstring_for(node);
        let Some(rec) = self.create_node(
            NodeKind::Struct,
            &name,
            node,
            NodeExtra {
                docstring,
                signature: Some(signature),
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        self.node_stack.push(rec.id);
        for field in node.named_children(&mut node.walk()) {
            if field.kind() != "record_field" {
                continue;
            }
            if let Some(field_name) = crate::lang::erlang_record_field_name(field, self.source) {
                self.create_node(NodeKind::Field, &field_name, field, NodeExtra::default());
            }
        }
        self.node_stack.pop();
    }

    /// A `call` node → a `Calls` edge to the (possibly remote-qualified,
    /// arity-bearing) callee. Static gen_server targets and static
    /// `(Module, Function, Args)` pairs are lifted to their real callback.
    /// Dynamic module/function targets emit nothing.
    fn visit_erlang_call(&mut self, node: SyntaxNode<'tree>) {
        let Some(name) = crate::lang::erlang_call_ref_name(node, self.source) else {
            return;
        };
        let Some(from) = self.node_stack.last().cloned() else {
            return;
        };
        self.push_ref(&from, &name, EdgeKind::Calls, node);

        let base = strip_erlang_arity(&name);
        let args = child_by_field(node, "args");

        if matches!(
            base,
            "gen_server::call" | "gen_server::cast" | "gen_server::send_request"
        ) && let Some(target) = args.and_then(|args| args.named_child(0))
            && let Some(module) = self.resolve_erlang_gen_server_target(target)
        {
            let handler = if base == "gen_server::cast" {
                "handle_cast/2"
            } else {
                "handle_call/3"
            };
            self.push_ref(
                &from,
                &format!("{module}::{handler}"),
                EdgeKind::Calls,
                node,
            );
        }

        if !is_erlang_mfa_call(base) {
            return;
        }
        let Some(args) = args else {
            return;
        };
        let expressions: Vec<SyntaxNode<'tree>> = args.named_children(&mut args.walk()).collect();
        for pair_start in 0..expressions.len().saturating_sub(1) {
            let module = expressions[pair_start];
            let function = expressions[pair_start + 1];
            if function.kind() != "atom" {
                continue;
            }
            let is_local_module = module.kind() == "macro_call_expr"
                && child_by_field(module, "name")
                    .is_some_and(|name| node_text(name, self.source) == "MODULE");
            if module.kind() != "atom" && !is_local_module {
                continue;
            }
            let function_name = crate::lang::erlang_atom_text(function, self.source);
            let mut target = if is_local_module {
                function_name
            } else {
                format!(
                    "{}::{function_name}",
                    crate::lang::erlang_atom_text(module, self.source)
                )
            };
            if expressions
                .get(pair_start + 2)
                .is_some_and(|list| list.kind() == "list")
            {
                let arity = expressions[pair_start + 2].named_child_count();
                target.push('/');
                target.push_str(&arity.to_string());
            }
            self.push_ref(&from, &target, EdgeKind::Calls, function);
            break;
        }
    }

    fn resolve_erlang_gen_server_target(&self, target: SyntaxNode<'tree>) -> Option<String> {
        if target.kind() == "atom" {
            let name = crate::lang::erlang_atom_text(target, self.source);
            return (!name.is_empty()).then_some(name);
        }
        if target.kind() != "macro_call_expr" {
            return None;
        }
        let macro_name = child_by_field(target, "name")
            .map(|name| node_text(name, self.source))
            .filter(|name| !name.is_empty())?;
        let own_module = || {
            self.nodes
                .iter()
                .find(|node| {
                    node.kind == NodeKind::Namespace
                        && node.language == Language::Erlang
                        && node.file_path == self.file_path
                })
                .map(|node| node.name.clone())
        };
        if macro_name == "MODULE" {
            return own_module();
        }

        // Upstream's macro table (OD-W724-3): a define of the name as
        // `?MODULE` anywhere in the file names the module itself, whatever
        // another branch of an `-ifdef` defines; otherwise the last define
        // of it as an atom names the server.
        let mut module_itself = false;
        let mut atom: Option<String> = None;
        for form in self.root.named_children(&mut self.root.walk()) {
            if form.kind() != "pp_define" {
                continue;
            }
            let Some(name) =
                child_by_field(form, "lhs").and_then(|lhs| child_by_field(lhs, "name"))
            else {
                continue;
            };
            let Some(replacement) = child_by_field(form, "replacement") else {
                continue;
            };
            if node_text(name, self.source) != macro_name {
                continue;
            }
            if replacement.kind() == "macro_call_expr"
                && child_by_field(replacement, "name")
                    .is_some_and(|name| node_text(name, self.source) == "MODULE")
            {
                module_itself = true;
            } else if replacement.kind() == "atom" {
                atom = Some(crate::lang::erlang_atom_text(replacement, self.source));
            }
        }
        if module_itself {
            return own_module();
        }
        atom.filter(|name| !name.is_empty())
    }

    /// Terraform/HCL extraction (upstream `terraformExtractor.visitNode`,
    /// `terraform.ts`, #1173, #1174). HCL's AST has no C-family type-set node
    /// kinds — EVERY top-level construct is a `block` distinguished only by
    /// its first `identifier` child — so `TERRAFORM_SPEC` returns `&[]` for
    /// every type-set and this custom visitor (like `visit_nix_node`) is the
    /// SOLE owner of the `block` kind. Every other kind returns `false` →
    /// generic `visit_named_children` descent (so `config_file`/`body` are
    /// walked into automatically, reaching each `block`), but for a `.tfvars`
    /// file's top-level assignment. Strictly `Language::Terraform`-guarded.
    ///
    /// Block-type dispatch: `resource`/`data` → Class, `module` → Module,
    /// `variable`/`output` → Variable, `provider` → Namespace (an aliased one
    /// `provider.P.alias`), `locals` → Constant per attribute; `moved`,
    /// `import`, `removed` and a check's `assert` declare nothing and
    /// reference what they name from the file. Body attribute-expression
    /// traversal refs (`var.X`/`local.X`/`module.M`/`data.T.N`/`<type>.<name>`)
    /// → `EdgeKind::References` with built-ins skipped, where each variable is
    /// written; a module block adds its `:`-scoped wiring, and a provider
    /// selection references the configuration it selects.
    fn visit_terraform_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() != "block" {
            // A `.tfvars` file holds no blocks: each top-level assignment
            // sets the root module variable of its name, a reference from
            // the file (upstream #1174).
            if node.kind() == "attribute"
                && self.file_path.ends_with(".tfvars")
                && node.parent().is_some_and(|body| {
                    body.kind() == "body"
                        && body
                            .parent()
                            .is_some_and(|parent| parent.kind() == "config_file")
                })
            {
                if let Some(name) = crate::lang::terraform_attribute_name(node, self.source) {
                    let file = file_node_id(self.file_path);
                    self.push_ref(&file, &format!("var.{name}"), EdgeKind::References, node);
                }
                return true;
            }
            return false;
        }

        let Some((block_type, labels)) =
            crate::lang::read_terraform_block_header(node, self.source)
        else {
            return false;
        };
        let body = crate::lang::terraform_block_body(node);

        // locals: every body attribute becomes its own Constant.
        if block_type == "locals" && labels.is_empty() {
            self.visit_terraform_locals(body);
            return true;
        }

        // terraform { ... } settings block — no symbols, no refs.
        if block_type == "terraform" && labels.is_empty() {
            return true;
        }

        // moved / import / removed: state-migration blocks name resource
        // addresses, and a check's assert its condition's dependencies; none
        // declares a symbol, so the file references them. A scoped module
        // reference is dropped: `module.a.aws_x.b` names a resource inside a
        // module instance, no output (upstream #1174).
        if matches!(
            block_type.as_str(),
            "moved" | "import" | "removed" | "assert"
        ) && labels.is_empty()
        {
            if let Some(body) = body {
                let file = file_node_id(self.file_path);
                self.emit_terraform_references_in_body(body, &file, true, &[]);
            }
            return true;
        }

        // resource / data / module / variable / output / provider.
        let Some(decl) = crate::lang::describe_terraform_block(&block_type, &labels) else {
            // Unknown top-level block — generic descent.
            return false;
        };
        let crate::lang::TerraformBlockDecl {
            kind,
            mut name,
            mut qualified_name,
            mut signature,
        } = decl;
        // `provider "aws" { alias = "east" }` is addressed as `aws.east`
        // (upstream #1174).
        if block_type == "provider"
            && let Some(body) = body
            && let Some(provider) = labels.first()
            && let Some(alias) = crate::lang::terraform_string_attr(body, "alias", self.source)
        {
            name = format!("{provider}.{alias}");
            qualified_name = format!("provider.{provider}.{alias}");
            signature = format!("provider \"{provider}\" alias=\"{alias}\"");
        }
        let is_exported = kind == NodeKind::Variable;
        if let Some(created) = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                signature: Some(signature),
                is_exported,
                qualified_name: Some(qualified_name),
                ..NodeExtra::default()
            },
        ) {
            self.node_stack.push(created.id.clone());
            if let Some(body) = body {
                // A resource's `provider` and a module's `providers` select
                // a provider configuration, which the expression walk would
                // read as a resource: they reference the configuration.
                let mut skipped: Vec<&str> = Vec::new();
                if matches!(block_type.as_str(), "resource" | "data") {
                    self.emit_terraform_provider_selection(body, &created.id);
                    skipped.push("provider");
                }
                if block_type == "module" {
                    self.emit_terraform_module_providers(body, &created.id);
                    skipped.push("providers");
                }
                self.emit_terraform_references_in_body(body, &created.id, false, &skipped);
                if block_type == "module"
                    && let Some(module) = labels.first()
                {
                    self.emit_terraform_module_wiring(module, node, body, &created.id);
                }
            }
            self.node_stack.pop();
        }
        true
    }

    /// `locals { k = … }` → one `NodeKind::Constant` per body `attribute`
    /// (qualified `local.<k>`), plus traversal refs inside each attr's
    /// `expression`. Ports `emitLocals` (terraform.ts:437-524).
    fn visit_terraform_locals(&mut self, body: Option<SyntaxNode<'tree>>) {
        let Some(body) = body else {
            return;
        };
        for attr in body.named_children(&mut body.walk()) {
            if attr.kind() != "attribute" {
                continue;
            }
            let Some(name) = crate::lang::terraform_attribute_name(attr, self.source) else {
                continue;
            };
            if let Some(created) = self.create_node(
                NodeKind::Constant,
                &name,
                attr,
                NodeExtra {
                    signature: Some(format!("local.{name}")),
                    qualified_name: Some(format!("local.{name}")),
                    ..NodeExtra::default()
                },
            ) {
                if let Some(expr) = crate::lang::terraform_attribute_expression(attr) {
                    let refs = crate::lang::collect_terraform_references(expr, self.source);
                    for (qname, line, col) in refs {
                        self.push_ref_at(&created.id, &qname, EdgeKind::References, line, col);
                    }
                }
            }
        }
    }

    /// BFS the block body; when a node's kind is `expression`, run
    /// `collect_terraform_references` and push each ref from `from_id`, then
    /// DON'T descend into that expression (the collector already walked it).
    /// `suppress_scoped` drops the `:`-scoped module refs, and the body's
    /// own attributes `skipped` names are left out (meta-arguments read
    /// elsewhere). Ports `emitReferencesInBody` (terraform.ts:526-550).
    fn emit_terraform_references_in_body(
        &mut self,
        body: SyntaxNode<'tree>,
        from_id: &str,
        suppress_scoped: bool,
        skipped: &[&str],
    ) {
        let mut queue: std::collections::VecDeque<SyntaxNode<'tree>> =
            std::collections::VecDeque::new();
        for child in body.named_children(&mut body.walk()) {
            if child.kind() == "attribute"
                && crate::lang::terraform_attribute_name(child, self.source)
                    .is_some_and(|name| skipped.contains(&name.as_str()))
            {
                continue;
            }
            queue.push_back(child);
        }
        while let Some(node) = queue.pop_front() {
            if node.kind() == "expression" {
                let refs = crate::lang::collect_terraform_references(node, self.source);
                for (qname, line, col) in refs {
                    if suppress_scoped && qname.contains(':') {
                        continue;
                    }
                    self.push_ref_at(from_id, &qname, EdgeKind::References, line, col);
                }
                continue;
            }
            for child in node.named_children(&mut node.walk()) {
                queue.push_back(child);
            }
        }
    }

    /// A module block's wiring across its boundary, in `:`-scoped
    /// references only the Terraform resolver reads (upstream
    /// `emitModuleWiring`, #1174): `module.M:file` (imports) for a local
    /// `./` or `../` source, the entry of the module's directory, and
    /// `module.M:var.<in>` for each input attribute, the child's variable it
    /// sets. Meta-arguments configure the call and set nothing.
    fn emit_terraform_module_wiring(
        &mut self,
        module: &str,
        block: SyntaxNode<'tree>,
        body: SyntaxNode<'tree>,
        from_id: &str,
    ) {
        const META_ARGUMENTS: [&str; 6] = [
            "source",
            "version",
            "count",
            "for_each",
            "providers",
            "depends_on",
        ];
        for attr in body.named_children(&mut body.walk()) {
            if attr.kind() != "attribute" {
                continue;
            }
            let Some(name) = crate::lang::terraform_attribute_name(attr, self.source) else {
                continue;
            };
            if name == "source" {
                let source = crate::lang::terraform_attribute_expression(attr)
                    .and_then(crate::lang::find_terraform_string_lit)
                    .map(|literal| crate::lang::terraform_string_lit_value(literal, self.source))
                    .unwrap_or_default();
                if source.starts_with("./") || source.starts_with("../") {
                    self.push_ref(
                        from_id,
                        &format!("module.{module}:file"),
                        EdgeKind::Imports,
                        block,
                    );
                }
                continue;
            }
            if META_ARGUMENTS.contains(&name.as_str()) {
                continue;
            }
            self.push_ref(
                from_id,
                &format!("module.{module}:var.{name}"),
                EdgeKind::References,
                attr,
            );
        }
    }

    /// A resource's or data source's `provider = aws.east` (or a bare
    /// `provider = google-beta`) selects a provider configuration: a
    /// reference to `provider.aws.east` (upstream
    /// `emitProviderSelectionRef`).
    fn emit_terraform_provider_selection(&mut self, body: SyntaxNode<'tree>, from_id: &str) {
        for attr in body.named_children(&mut body.walk()) {
            if attr.kind() != "attribute"
                || crate::lang::terraform_attribute_name(attr, self.source).as_deref()
                    != Some("provider")
            {
                continue;
            }
            if let Some(selection) = crate::lang::terraform_attribute_expression(attr)
                .and_then(|expr| crate::lang::terraform_provider_selection(expr, self.source))
            {
                self.push_ref(
                    from_id,
                    &format!("provider.{selection}"),
                    EdgeKind::References,
                    attr,
                );
            }
            return;
        }
    }

    /// A module's `providers = { aws = aws.east }` maps the child's provider
    /// slots (the keys) to this scope's configurations (the values): a
    /// reference to each value (upstream `emitModuleProvidersRefs`).
    fn emit_terraform_module_providers(&mut self, body: SyntaxNode<'tree>, from_id: &str) {
        for attr in body.named_children(&mut body.walk()) {
            if attr.kind() != "attribute"
                || crate::lang::terraform_attribute_name(attr, self.source).as_deref()
                    != Some("providers")
            {
                continue;
            }
            let mut queue: std::collections::VecDeque<SyntaxNode<'tree>> =
                std::collections::VecDeque::from([attr]);
            while let Some(node) = queue.pop_front() {
                if node.kind() == "object_elem" {
                    if let Some(selection) = child_by_field(node, "val").and_then(|value| {
                        crate::lang::terraform_provider_selection(value, self.source)
                    }) {
                        self.push_ref(
                            from_id,
                            &format!("provider.{selection}"),
                            EdgeKind::References,
                            node,
                        );
                    }
                    continue;
                }
                for child in node.named_children(&mut node.walk()) {
                    queue.push_back(child);
                }
            }
            return;
        }
    }

    /// Nix extraction (upstream `nixExtractor.visitNode`, `nix.ts`, #1190 — the
    /// extraction slice only). Nix's expression AST has no C-family type-set
    /// node kinds, so `NIX_SPEC` returns `&[]` for every type-set and this
    /// custom visitor (like `visit_gdscript_node`) owns the four handled kinds:
    /// `binding` → Function|Variable, bare `function_expression` body descent,
    /// `inherit`/`inherit_from` → Variable names, and `apply_expression` →
    /// Calls / import-path Imports. Every other kind returns `false` → the
    /// generic `visit_named_children` descent. Strictly `Language::Nix`-guarded.
    fn visit_nix_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "binding" => {
                self.visit_nix_binding(node);
                true
            }
            "function_expression" => {
                // Bare lambda (not owned by a binding): visit the body (last
                // named child) only. nix.ts:243-247.
                if node.named_child_count() > 0 {
                    if let Some(body) = node.named_child(node.named_child_count() as u32 - 1) {
                        self.visit_node(body);
                    }
                }
                true
            }
            "inherit" | "inherit_from" => {
                self.visit_nix_inherit(node);
                true
            }
            "apply_expression" => {
                self.visit_nix_apply(node);
                // Visit all named children (nix.ts:316-318).
                self.visit_named_children(node);
                true
            }
            _ => false,
        }
    }

    fn visit_nix_binding(&mut self, node: SyntaxNode<'tree>) {
        let Some(attrpath) = child_by_field(node, "attrpath").or_else(|| node.named_child(0))
        else {
            return;
        };
        let name = node_text(attrpath, self.source).trim().to_string();
        if name.is_empty() {
            return;
        }
        let Some(value) = child_by_field(node, "expression")
            .or_else(|| child_by_field(node, "value"))
            .or_else(|| node.named_child(1))
        else {
            return;
        };

        if value.kind() == "function_expression" {
            let (params, body) = crate::lang::nix_curried_params_and_body(value, self.source);
            let signature = crate::lang::format_function_signature(&params);
            if let Some(func) = self.create_node(
                NodeKind::Function,
                &name,
                node,
                NodeExtra {
                    signature: Some(signature),
                    is_exported: crate::lang::is_returned_attrset_member(node),
                    ..NodeExtra::default()
                },
            ) {
                self.node_stack.push(func.id);
                if let Some(body) = body {
                    self.visit_node(body);
                }
                self.node_stack.pop();
            }
        } else {
            let signature = utf16_value_signature(Some(value), self.source);
            self.create_node(
                NodeKind::Variable,
                &name,
                node,
                NodeExtra {
                    signature,
                    is_exported: crate::lang::is_returned_attrset_member(node),
                    ..NodeExtra::default()
                },
            );

            // NixOS/home-manager `imports = [ ./hardware.nix ]` (and flake-era
            // `modules = [ ./configuration.nix ]`) reference files without an
            // `import` call. Only literal `path_expression` entries count.
            // nix.ts:225-235.
            let final_segment = name.rsplit('.').next().unwrap_or(name.as_str());
            if matches!(final_segment, "imports" | "modules") && value.kind() == "list_expression" {
                for child in value.named_children(&mut value.walk()) {
                    if child.kind() == "path_expression" {
                        let entry = node_text(child, self.source).trim().to_string();
                        if crate::lang::is_static_project_path(&entry) {
                            self.emit_nix_file_import(&entry, child);
                        }
                    }
                }
            }

            self.visit_node(value);
        }
    }

    fn visit_nix_inherit(&mut self, node: SyntaxNode<'tree>) {
        if let Some(attrs) = crate::lang::nix_inherited_attrs(node) {
            for child in attrs.named_children(&mut attrs.walk()) {
                let name = node_text(child, self.source).trim().to_string();
                if !name.is_empty() {
                    self.create_node(
                        NodeKind::Variable,
                        &name,
                        child,
                        NodeExtra {
                            is_exported: crate::lang::is_returned_attrset_member(child),
                            ..NodeExtra::default()
                        },
                    );
                }
            }
        }
        for child in node.named_children(&mut node.walk()) {
            if child.kind() != "inherited_attrs" {
                self.visit_node(child);
            }
        }
    }

    fn visit_nix_apply(&mut self, node: SyntaxNode<'tree>) {
        let direct_callee = crate::lang::nix_direct_callee_name(node, self.source);
        let is_direct_import = matches!(
            direct_callee.as_deref(),
            Some("import") | Some("builtins.import")
        );

        // Wrapper objects are re-created per access, so compare node identity
        // (start/end byte span), never a fresh handle — otherwise every level of
        // a curried chain (`f a b`) re-emits the same refs. nix.ts:274-278.
        let is_callee_of_parent = node
            .parent()
            .filter(|p| p.kind() == "apply_expression")
            .and_then(|p| {
                p.child_by_field_name("function")
                    .or_else(|| p.named_child(0))
            })
            .map(|parent_fn| {
                parent_fn.start_byte() == node.start_byte()
                    && parent_fn.end_byte() == node.end_byte()
            })
            .unwrap_or(false);

        if is_callee_of_parent && !is_direct_import {
            return;
        }

        if is_direct_import {
            let arg = child_by_field(node, "argument").or_else(|| node.named_child(1));
            if let Some(arg) = arg {
                if let Some(path) = crate::lang::nix_static_import_path(arg, self.source) {
                    self.emit_nix_file_import(&path, node);
                }
            }
            return;
        }

        let callee = crate::lang::nix_callee_name(node, self.source);
        if let Some(callee) = callee.as_deref() {
            if callee != "import"
                && callee != "builtins.import"
                && let Some(from) = self.node_stack.last().cloned()
            {
                self.push_ref(&from, callee, EdgeKind::Calls, node);
            }

            // `callPackage ./pkg.nix { }` loads the file like `import` does; the
            // first argument of the apply chain is the package file. Only a
            // literal static path counts. nix.ts:303-312.
            if crate::lang::is_callpackage_name(callee) {
                if let Some(first_arg) = crate::lang::nix_first_apply_argument(node) {
                    if let Some(path) = crate::lang::nix_static_import_path(first_arg, self.source)
                    {
                        self.emit_nix_file_import(&path, node);
                    }
                }
            }
        }
    }

    /// Import node + unresolved `imports` ref for a static project path. Ports
    /// `emitFileImport` (nix.ts:155-172).
    fn emit_nix_file_import(&mut self, import_path: &str, anchor: SyntaxNode<'tree>) {
        let anchor_text = node_text(anchor, self.source);
        let signature: String = anchor_text.trim().chars().take(100).collect();
        let created = self.create_node(
            NodeKind::Import,
            import_path,
            anchor,
            NodeExtra {
                signature: Some(signature),
                ..NodeExtra::default()
            },
        );
        if created.is_some() {
            if let Some(from) = self.node_stack.last().cloned() {
                self.push_ref(&from, import_path, EdgeKind::Imports, anchor);
            }
        }
    }

    fn visit_solidity_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        // #1170 — upstream `solidityExtractor.visitNode` emits a `field` node for
        // `event_definition` / `error_declaration` UNCONDITIONALLY, file-level
        // included. The generic field dispatch is class-like-scope-gated, so a
        // FREE (top-level) event/error is dropped. Emit the Field here only when
        // NOT inside a class-like scope; inside a contract, return false so the D5
        // field path owns it (no double-emit).
        if matches!(node.kind(), "event_definition" | "error_declaration")
            && !self.is_inside_class_like_node()
        {
            if let Some(name_node) = child_by_field(node, "name") {
                let name = node_text(name_node, self.source);
                let signature = property_or_field_signature(node, &name, self.source);
                self.create_node(
                    NodeKind::Field,
                    &name,
                    node,
                    NodeExtra {
                        signature,
                        ..NodeExtra::default()
                    },
                );
            }
            return true;
        }
        false
    }

    fn visit_cpp_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if crate::lang::is_cpp_pure_virtual_method_decl(node, self.source)
            || crate::lang::is_cpp_constructor_declaration(node, self.source)
        {
            self.extract_method(node);
            return true;
        }
        if node.kind() != "namespace_definition" {
            return false;
        }
        let ns_name = child_by_field(node, "name")
            .map(|name| node_text(name, self.source))
            .unwrap_or_default();
        if ns_name.is_empty() {
            return false;
        }
        self.namespace_prefix.push(ns_name);
        self.visit_named_children(node);
        self.namespace_prefix.pop();
        true
    }

    fn visit_ruby_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() != "call" {
            return false;
        }
        if child_by_field(node, "receiver").is_some() {
            self.ruby_receiver_call(node);
            if let Some(args) = child_by_field(node, "arguments") {
                self.visit_named_children(args);
            }
            if let Some(receiver) = child_by_field(node, "receiver") {
                self.visit_node(receiver);
            }
            return true;
        }
        let Some(method) = child_by_field(node, "method") else {
            return false;
        };
        let method_name = node_text(method, self.source);
        if !matches!(method_name.as_str(), "include" | "extend" | "prepend") {
            return false;
        }
        let Some(parent_id) = self.node_stack.last().cloned() else {
            return false;
        };
        let Some(args) = child_by_field(node, "arguments").or_else(|| {
            node.named_children(&mut node.walk())
                .find(|c| c.kind() == "argument_list")
        }) else {
            return false;
        };
        for arg in args.named_children(&mut args.walk()) {
            if matches!(arg.kind(), "constant" | "scope_resolution") {
                self.push_ref(
                    &parent_id,
                    &node_text(arg, self.source),
                    EdgeKind::Implements,
                    node,
                );
            }
        }
        true
    }

    /// #1110 — emit the edge for a receiver-bearing Ruby `call` (`logger.log(x)`,
    /// `Foo.bar`, `Foo.new`). The generic `extract_call` mis-reads Ruby's field
    /// layout (`receiver`/`method`, no `function` field) and would emit the
    /// receiver text as the callee, dropping the method name. Emit from the
    /// `method` field here instead: `Const.new` → Instantiates the receiver
    /// class; every other `.method` → Calls the method name. The caller
    /// (`visit_ruby_node` / `visit_body_node`) suppresses that fall-through and
    /// owns descending into the arguments/receiver subtrees.
    fn ruby_receiver_call(&mut self, node: SyntaxNode<'tree>) {
        let (Some(receiver), Some(method), Some(parent_id)) = (
            child_by_field(node, "receiver"),
            child_by_field(node, "method"),
            self.node_stack.last().cloned(),
        ) else {
            return;
        };
        let method_name = node_text(method, self.source);
        if method_name.is_empty() {
            return;
        }
        if method_name == "new" && matches!(receiver.kind(), "constant" | "scope_resolution") {
            let mut class_name = node_text(receiver, self.source);
            if let Some(idx) = class_name.rfind(':') {
                class_name = class_name[idx + 1..].to_string();
            }
            let class_name = class_name.trim();
            if !class_name.is_empty() {
                self.push_ref(&parent_id, class_name, EdgeKind::Instantiates, node);
            }
            return;
        }
        // G11 (upstream #2147's extraction half): the receiver stays with the
        // method, `message.upcase`, so resolution can read what it is; `self`
        // and `super` leave the bare name, which resolves in the class.
        let receiver_name = node_text(receiver, self.source);
        let skip = matches!(receiver_name.as_str(), "self" | "super");
        let callee = if skip {
            method_name
        } else {
            format!("{receiver_name}.{method_name}")
        };
        self.push_ref(&parent_id, &callee, EdgeKind::Calls, node);
        // A constant receiver (`Formatter.shout`, a class or module method) is
        // itself a dependency on that constant.
        if !skip && receiver.kind() == "constant" {
            self.push_ref(&parent_id, &receiver_name, EdgeKind::References, receiver);
        }
    }

    fn visit_ruby_call_arguments(&mut self, node: SyntaxNode<'tree>) {
        if let Some(args) = child_by_field(node, "arguments") {
            self.visit_body_node(args);
        }
        if let Some(receiver) = child_by_field(node, "receiver") {
            self.visit_body_node(receiver);
        }
    }

    fn visit_php_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() == "use_declaration" {
            let Some(parent_id) = self.node_stack.last().cloned() else {
                return true;
            };
            for name in node
                .named_children(&mut node.walk())
                .filter(|child| matches!(child.kind(), "name" | "qualified_name"))
            {
                self.push_ref(
                    &parent_id,
                    &node_text(name, self.source),
                    EdgeKind::Implements,
                    node,
                );
            }
            return true;
        }
        // A `const` at file scope or in a class is a constant (upstream
        // php.ts visitNode).
        if node.kind() == "const_declaration" {
            for elem in node
                .named_children(&mut node.walk())
                .filter(|child| child.kind() == "const_element")
            {
                let Some(name_node) = elem
                    .named_children(&mut elem.walk())
                    .find(|child| child.kind() == "name")
                else {
                    continue;
                };
                self.create_node(
                    NodeKind::Constant,
                    &node_text(name_node, self.source),
                    elem,
                    NodeExtra::default(),
                );
            }
            return true;
        }
        false
    }

    /// R extraction (upstream `languages/r.ts`, #828). Named functions are
    /// `name <- function(...)` assignments; classes are
    /// `setClass`/`setRefClass`/`R6Class`/`ggproto` calls; generics are
    /// `setGeneric`/`setMethod`; imports are `library`/`require`/`source`. The
    /// generic walker has no R node types, so all of this is hook-driven.
    fn visit_r_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "call" => self.visit_r_call(node),
            "binary_operator" => self.visit_r_binary(node),
            _ => false,
        }
    }

    fn visit_gdscript_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "enumerator" => {
                let Some(left) = child_by_field(node, "left") else {
                    return false;
                };
                let name = node_text(left, self.source);
                self.create_node(NodeKind::EnumMember, &name, node, NodeExtra::default());
                true
            }
            "const_statement" => {
                let Some(name_node) = child_by_field(node, "name") else {
                    return false;
                };
                let name = node_text(name_node, self.source);
                self.create_node(NodeKind::Constant, &name, node, NodeExtra::default());
                self.gdscript_visit_initializer(node);
                true
            }
            // `var`, `@export var`, `@onready var` all parse as
            // `variable_statement` (annotation is a child, not a distinct
            // kind); the other two arms guard against a future grammar split.
            "variable_statement" | "export_variable_statement" | "onready_variable_statement" => {
                let Some(name_node) = child_by_field(node, "name") else {
                    return false;
                };
                let name = node_text(name_node, self.source);
                self.create_node(NodeKind::Variable, &name, node, NodeExtra::default());
                self.gdscript_visit_initializer(node);
                true
            }
            // `extends X` is a SIBLING statement, never a child clause of
            // extract_inheritance. Target is a non-field named child of kind
            // `type` or `string`; an `annotations` child is skipped. Strip
            // quotes for a `string` target.
            "extends_statement" => {
                if let Some((target, text)) = self.gdscript_extends_target(node) {
                    if let Some(parent_id) = self.node_stack.last().cloned() {
                        self.push_ref(&parent_id, &text, EdgeKind::Extends, target);
                        // A `string` target is a `res://…` path; a `type` target
                        // is a bare class name (supertype) → tag ONLY the path.
                        if target.kind() == "string" {
                            if let Some(reference) = self.unresolved_references.last_mut() {
                                reference.reference_subkind =
                                    Some(ReferenceSubkind::GdscriptLoadPath);
                            }
                        }
                    }
                }
                true
            }
            // An inner `class X extends Y:` keeps its `extends_statement` as the
            // `extends:` field, which class extraction never re-visits. Emit the
            // edge here (before extract_classified_class runs) and return false
            // so normal class extraction still owns the Class node.
            "class_definition" => {
                if let Some(extends) = child_by_field(node, "extends") {
                    if let Some((target, text)) = self.gdscript_extends_target(extends) {
                        if let Some(parent_id) = self.node_stack.last().cloned() {
                            self.push_ref(&parent_id, &text, EdgeKind::Extends, target);
                            // Same path-vs-classname rule as `extends_statement`.
                            if target.kind() == "string" {
                                if let Some(reference) = self.unresolved_references.last_mut() {
                                    reference.reference_subkind =
                                        Some(ReferenceSubkind::GdscriptLoadPath);
                                }
                            }
                        }
                    }
                }
                false
            }
            // `class_name X` is the script file's own class; members are
            // file-level siblings, so it is NOT pushed onto node_stack (keeps
            // file-level funcs top-level Functions). Sole owner of this kind.
            "class_name_statement" => {
                let Some(name_node) = child_by_field(node, "name") else {
                    return false;
                };
                let name = node_text(name_node, self.source);
                self.create_node(NodeKind::Class, &name, node, NodeExtra::default());
                true
            }
            // `preload(...)` / `load(...)` have NO dedicated grammar node — they
            // are ordinary `call`s whose callee identifier is `preload`/`load`
            // and whose resource path is a `string` argument. Emit an Import
            // node + Imports edge and return true to SUPPRESS the generic
            // extract_call (so they are imports, not Calls refs). Any other
            // call returns false so extract_call still emits the normal Calls
            // ref. Mirrors emit_lua_require.
            "call" => {
                let Some(path) = self.gdscript_preload_path(node) else {
                    return false;
                };
                self.create_node(
                    NodeKind::Import,
                    &path,
                    node,
                    NodeExtra {
                        signature: Some(node_text(node, self.source).chars().take(100).collect()),
                        ..NodeExtra::default()
                    },
                );
                if let Some(parent_id) = self.node_stack.last().cloned() {
                    self.push_ref(&parent_id, &path, EdgeKind::Imports, node);
                    // The preload/load argument is ALWAYS a resource path → tag unconditionally.
                    if let Some(reference) = self.unresolved_references.last_mut() {
                        reference.reference_subkind = Some(ReferenceSubkind::GdscriptLoadPath);
                    }
                }
                true
            }
            // `signal X(args)` has no callable identity; mapping it to
            // Function would collide with a same-named `func X()` in the call
            // graph, so it is recorded as a Property (D1). NodeKind has no
            // Signal variant.
            "signal_statement" => {
                let Some(name_node) = child_by_field(node, "name") else {
                    return false;
                };
                let name = node_text(name_node, self.source);
                self.create_node(NodeKind::Property, &name, node, NodeExtra::default());
                true
            }
            _ => false,
        }
    }

    /// A const/var arm returns `true`, which short-circuits the generic
    /// child walk, so a `preload(...)`/`load(...)` call in the initializer is
    /// never reached. Re-enter only the `value` subtree so the `call` arm can
    /// emit the Import while const/var keep owning the declaration node.
    fn gdscript_visit_initializer(&mut self, node: SyntaxNode<'tree>) {
        if let Some(value) = child_by_field(node, "value") {
            self.visit_node(value);
        }
    }

    /// Return the stripped resource path of a GDScript `preload(...)`/`load(...)`
    /// call, or `None` for any other call. The callee is the first named child
    /// that is NOT the `arguments` field; only a bare `identifier` named
    /// exactly `preload` or `load` qualifies. The path is the first `string`
    /// inside the `arguments` field, with surrounding quotes stripped.
    fn gdscript_preload_path(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let args = child_by_field(node, "arguments");
        let callee = node
            .named_children(&mut node.walk())
            .find(|child| Some(*child) != args)?;
        if callee.kind() != "identifier" {
            return None;
        }
        if !matches!(node_text(callee, self.source).as_str(), "preload" | "load") {
            return None;
        }
        let string_node = first_descendant_kind(args?, "string")?;
        let path = node_text(string_node, self.source)
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_string();
        if path.is_empty() {
            return None;
        }
        Some(path)
    }

    fn gdscript_extends_target(
        &self,
        node: SyntaxNode<'tree>,
    ) -> Option<(SyntaxNode<'tree>, String)> {
        let target = node
            .named_children(&mut node.walk())
            .find(|child| matches!(child.kind(), "type" | "string"))?;
        let raw = node_text(target, self.source);
        let text = if target.kind() == "string" {
            raw.trim_matches(|c| c == '"' || c == '\'').to_string()
        } else {
            raw
        };
        Some((target, text))
    }

    fn visit_r_call(&mut self, node: SyntaxNode<'tree>) -> bool {
        let Some(fname) = r_callee_name(node, self.source) else {
            return false;
        };

        if matches!(
            fname.as_str(),
            "library" | "require" | "requireNamespace" | "loadNamespace" | "source"
        ) {
            let Some(module) = r_literal_or_identifier(r_first_arg_value(node), self.source) else {
                return true;
            };
            let signature: String = node_text(node, self.source)
                .trim()
                .chars()
                .take(100)
                .collect();
            self.create_node(
                NodeKind::Import,
                &module,
                node,
                NodeExtra {
                    signature: Some(signature),
                    ..NodeExtra::default()
                },
            );
            if let Some(parent_id) = self.node_stack.last().cloned() {
                self.push_ref(&parent_id, &module, EdgeKind::Imports, node);
            }
            return true;
        }

        if matches!(
            fname.as_str(),
            "setClass" | "setRefClass" | "R6Class" | "ggproto"
        ) {
            let Some(name) = r_literal_or_identifier(r_first_arg_value(node), self.source) else {
                return false;
            };
            if let Some(cls) = self.create_node(NodeKind::Class, &name, node, NodeExtra::default())
            {
                let cls_id = cls.id.clone();
                self.node_stack.push(cls_id);
                self.extract_r_class_members(node, &cls.id);
                self.node_stack.pop();
            }
            return true;
        }

        if matches!(fname.as_str(), "setGeneric" | "setMethod") {
            let Some(name) = r_literal_or_identifier(r_first_arg_value(node), self.source) else {
                return false;
            };
            let impl_fn = child_by_field(node, "arguments").and_then(|args| {
                args.named_children(&mut args.walk())
                    .filter(|a| a.kind() == "argument")
                    .find_map(|a| {
                        child_by_field(a, "value").filter(|v| v.kind() == "function_definition")
                    })
            });
            let params = impl_fn.and_then(|f| child_by_field(f, "parameters"));
            let fn_node = self.create_node(
                NodeKind::Function,
                &name,
                node,
                NodeExtra {
                    signature: params.map(|p| node_text(p, self.source)),
                    ..NodeExtra::default()
                },
            );
            if let (Some(fn_node), Some(body)) =
                (fn_node, impl_fn.and_then(|f| child_by_field(f, "body")))
            {
                let fn_id = fn_node.id.clone();
                self.node_stack.push(fn_id);
                self.visit_node(body);
                self.node_stack.pop();
            }
            return true;
        }

        false
    }

    fn visit_r_binary(&mut self, node: SyntaxNode<'tree>) -> bool {
        let Some(op) = child_by_field(node, "operator").map(|o| node_text(o, self.source)) else {
            return false;
        };
        let lhs = child_by_field(node, "lhs");
        let rhs = child_by_field(node, "rhs");
        let assign_left = matches!(op.as_str(), "<-" | "<<-" | "=");
        let assign_right = matches!(op.as_str(), "->" | "->>");

        if assign_left {
            if let (Some(lhs), Some(rhs)) = (lhs, rhs) {
                if lhs.kind() == "identifier" && rhs.kind() == "function_definition" {
                    let params = child_by_field(rhs, "parameters");
                    let fn_node = self.create_node(
                        NodeKind::Function,
                        &node_text(lhs, self.source),
                        node,
                        NodeExtra {
                            signature: params.map(|p| node_text(p, self.source)),
                            ..NodeExtra::default()
                        },
                    );
                    if let (Some(fn_node), Some(body)) = (fn_node, child_by_field(rhs, "body")) {
                        let fn_id = fn_node.id.clone();
                        self.node_stack.push(fn_id);
                        self.visit_node(body);
                        self.node_stack.pop();
                    }
                    return true;
                }
            }
        }

        let top_level = node.parent().map(|p| p.kind()) == Some("program");

        if top_level && assign_left {
            if let (Some(lhs), Some(rhs)) = (lhs, rhs) {
                if lhs.kind() == "identifier" {
                    let rhs_callee = if rhs.kind() == "call" {
                        r_callee_name(rhs, self.source)
                    } else {
                        None
                    };
                    let is_class_idiom = rhs_callee.is_some_and(|c| {
                        matches!(
                            c.as_str(),
                            "setClass"
                                | "setRefClass"
                                | "R6Class"
                                | "ggproto"
                                | "setGeneric"
                                | "setMethod"
                        )
                    });
                    if !is_class_idiom {
                        let name = node_text(lhs, self.source);
                        let kind = if is_r_constant_name(&name) {
                            NodeKind::Constant
                        } else {
                            NodeKind::Variable
                        };
                        self.create_node(kind, &name, node, NodeExtra::default());
                    }
                    self.visit_node(rhs);
                    return true;
                }
            }
        }

        if top_level && assign_right {
            if let (Some(lhs), Some(rhs)) = (lhs, rhs) {
                if rhs.kind() == "identifier" {
                    let name = node_text(rhs, self.source);
                    let kind = if is_r_constant_name(&name) {
                        NodeKind::Constant
                    } else {
                        NodeKind::Variable
                    };
                    self.create_node(kind, &name, node, NodeExtra::default());
                    self.visit_node(lhs);
                    return true;
                }
            }
        }

        false
    }

    /// Extract methods + parent of an R class call. Ports `extractClassMembers`
    /// (r.ts:118-164): list(...) of named functions (R5/R6), direct named
    /// function args (ggproto), and the parent class (ggproto 2nd positional,
    /// R6 `inherit=`, S4 `contains=`).
    fn extract_r_class_members(&mut self, class_call: SyntaxNode<'tree>, class_id: &str) {
        let Some(args) = child_by_field(class_call, "arguments") else {
            return;
        };
        let mut positional = 0;
        for arg in args.named_children(&mut args.walk()) {
            if arg.kind() != "argument" {
                continue;
            }
            let arg_name = child_by_field(arg, "name");
            let Some(value) = child_by_field(arg, "value") else {
                continue;
            };
            if arg_name.is_none() {
                positional += 1;
                if positional == 2 && value.kind() == "identifier" {
                    self.push_ref(
                        class_id,
                        &node_text(value, self.source),
                        EdgeKind::Extends,
                        value,
                    );
                }
                continue;
            }
            let arg_name_text = node_text(arg_name.unwrap(), self.source);
            if arg_name_text == "inherit" || arg_name_text == "contains" {
                if let Some(parent) = r_literal_or_identifier(Some(value), self.source) {
                    self.push_ref(class_id, &parent, EdgeKind::Extends, value);
                }
                continue;
            }
            if value.kind() == "function_definition" {
                self.emit_r_method_arg(arg);
                continue;
            }
            if value.kind() == "call"
                && r_callee_name(value, self.source).as_deref() == Some("list")
            {
                if let Some(list_args) = child_by_field(value, "arguments") {
                    for entry in list_args.named_children(&mut list_args.walk()) {
                        if entry.kind() == "argument" {
                            self.emit_r_method_arg(entry);
                        }
                    }
                }
            }
        }
    }

    /// Emit one `name = function(...)` argument as a method (ports `emitMethodArg`).
    fn emit_r_method_arg(&mut self, entry: SyntaxNode<'tree>) {
        let Some(entry_name) = child_by_field(entry, "name") else {
            return;
        };
        let Some(entry_value) = child_by_field(entry, "value") else {
            return;
        };
        if entry_value.kind() != "function_definition" {
            return;
        }
        let params = child_by_field(entry_value, "parameters");
        let method = self.create_node(
            NodeKind::Method,
            &node_text(entry_name, self.source),
            entry,
            NodeExtra {
                signature: params.map(|p| node_text(p, self.source)),
                ..NodeExtra::default()
            },
        );
        if let (Some(method), Some(body)) = (method, child_by_field(entry_value, "body")) {
            let method_id = method.id.clone();
            self.node_stack.push(method_id);
            self.visit_node(body);
            self.node_stack.pop();
        }
    }

    fn visit_scala_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "val_definition" | "var_definition" => {
                let Some(name_node) = child_by_field(node, "pattern")
                    .filter(|n| n.kind() == "identifier")
                    .or_else(|| first_descendant_kind(node, "identifier"))
                else {
                    return false;
                };
                let name = node_text(name_node, self.source);
                // #897 — an `object` is a singleton: its `val`s are shared
                // constants, like a top-level `val`. A `class`, `trait`, `enum`
                // or `given` value is per-instance state, a field. Both an
                // object and a class are class-kind nodes, so the enclosing
                // definition's syntax decides.
                let kind = if scala_instance_scope(node) {
                    NodeKind::Field
                } else if node.kind() == "val_definition" {
                    NodeKind::Constant
                } else {
                    NodeKind::Variable
                };
                let signature = child_by_field(node, "type").map(|type_node| {
                    format!(
                        "{} {}: {}",
                        if node.kind() == "val_definition" {
                            "val"
                        } else {
                            "var"
                        },
                        name,
                        node_text(type_node, self.source)
                    )
                });
                if let Some(created) = self.create_node(
                    kind,
                    &name,
                    node,
                    NodeExtra {
                        signature,
                        visibility: self.spec.get_visibility(node),
                        ..NodeExtra::default()
                    },
                ) {
                    if let Some(type_node) = child_by_field(node, "type") {
                        self.extract_type_refs_from_subtree(type_node, &created.id);
                    }
                    // The value is code the declared symbol runs (upstream
                    // #1802): `val cb = () => target()`, a plain `val x =
                    // compute()` and a `lazy val` call from it.
                    if let Some(value) = child_by_field(node, "value") {
                        self.node_stack.push(created.id);
                        self.visit_function_body(value);
                        self.node_stack.pop();
                    }
                }
                true
            }
            "enum_case_definitions" => {
                for child in node.named_children(&mut node.walk()) {
                    if matches!(child.kind(), "simple_enum_case" | "full_enum_case") {
                        if let Some(name_node) = child_by_field(child, "name") {
                            self.create_node(
                                NodeKind::EnumMember,
                                &node_text(name_node, self.source),
                                child,
                                NodeExtra::default(),
                            );
                        }
                    }
                }
                true
            }
            "extension_definition" => {
                if let Some(body) = child_by_field(node, "body") {
                    self.visit_named_children(body);
                }
                true
            }
            _ => false,
        }
    }

    fn visit_lua_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() == "function_call" {
            if self.emit_lua_require(node) {
                return true;
            }
        }
        if matches!(node.kind(), "variable_declaration" | "assignment_statement") {
            for call in descendants_of_kind(node, "function_call") {
                self.emit_lua_require(call);
            }
        }
        false
    }

    fn emit_lua_require(&mut self, call_node: SyntaxNode<'tree>) -> bool {
        let Some(module_name) = lua_require_module(call_node, self.source, self.lua_loaders) else {
            return false;
        };
        self.create_node(
            NodeKind::Import,
            &module_name,
            call_node,
            NodeExtra {
                signature: Some(
                    node_text(call_node, self.source)
                        .chars()
                        .take(100)
                        .collect(),
                ),
                ..NodeExtra::default()
            },
        );
        if let Some(parent_id) = self.node_stack.last().cloned() {
            self.push_ref(&parent_id, &module_name, EdgeKind::Imports, call_node);
        }
        true
    }

    fn visit_objc_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() != "class_implementation" {
            return false;
        }
        let Some(class_name_node) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "identifier")
        else {
            return true;
        };
        let class_name = node_text(class_name_node, self.source);
        let class_id = self
            .nodes
            .iter()
            .find(|n| {
                n.name == class_name && n.file_path == self.file_path && n.kind == NodeKind::Class
            })
            .map(|n| n.id.clone())
            .or_else(|| {
                self.create_node(NodeKind::Class, &class_name, node, NodeExtra::default())
                    .map(|n| n.id)
            });
        let Some(class_id) = class_id else {
            return true;
        };
        self.node_stack.push(class_id);
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "implementation_definition" {
                self.visit_named_children(child);
            }
        }
        self.node_stack.pop();
        true
    }

    fn create_file_node(&self) -> Node {
        let name = Path::new(self.file_path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        Node {
            id: file_node_id(self.file_path),
            kind: NodeKind::File,
            name,
            qualified_name: self.file_path.to_string(),
            file_path: self.file_path.to_string(),
            language: self.spec.language(),
            start_line: 1,
            end_line: self.source.split('\n').count() as i64,
            start_column: 0,
            end_column: 0,
            docstring: self.spec.body_docstring(self.root, self.source),
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    fn extract_file_package(&mut self) -> Option<String> {
        if self.spec.package_types().is_empty() {
            return None;
        }
        for child in self.root.named_children(&mut self.root.walk()) {
            if !has_type(self.spec.package_types(), child.kind()) {
                continue;
            }
            let Some(package_name) = self.spec.extract_package(child, self.source) else {
                continue;
            };
            let namespace = self.create_node(
                NodeKind::Namespace,
                &package_name,
                child,
                NodeExtra::default(),
            )?;
            return Some(namespace.id);
        }
        None
    }

    fn create_node(
        &mut self,
        kind: NodeKind,
        name: &str,
        node: SyntaxNode<'tree>,
        extra: NodeExtra,
    ) -> Option<Node> {
        if name.is_empty() {
            return None;
        }

        // Positions in the file: a node of a padded parse can end past it
        // (see `crate::engine::parser_input`).
        let start = clamped_start_position(node, self.source);
        let end = clamped_end_position(node, self.source);
        let start_line = start.row as u32 + 1;
        let value_target = !extra.local_value;
        let id = self.node_ids.generate(
            self.file_path,
            kind,
            name,
            start_line,
            utf16_column(self.column_source(), clamped_start_byte(node, self.source)),
        );
        let mut new_node = Node {
            id: id.clone(),
            kind,
            name: name.to_string(),
            qualified_name: self.build_qualified_name(name),
            file_path: self.file_path.to_string(),
            language: self.spec.language(),
            start_line: start_line as i64,
            end_line: end.row as i64 + 1,
            start_column: start.column as i64,
            end_column: end.column as i64,
            docstring: extra.docstring,
            signature: extra.signature,
            visibility: extra.visibility,
            is_exported: extra.is_exported,
            is_async: extra.is_async,
            is_static: extra.is_static,
            is_abstract: extra.is_abstract,
            decorators: extra.decorators,
            type_parameters: extra.type_parameters,
            return_type: extra.return_type,
            updated_at: 0,
        };
        if let Some(qualified_name) = extra.qualified_name {
            new_node.qualified_name = qualified_name;
        }
        if let Some((end_line, end_column)) = extra.end {
            new_node.end_line = end_line;
            new_node.end_column = end_column;
        }
        // Upstream tree-sitter.ts:626-634: extractModifiers output (Kotlin
        // expect/actual, ArkTS decorators) merges into decorators.
        let mods = self.spec.extract_modifiers(node, self.source);
        if !mods.is_empty() {
            new_node.decorators.extend(mods);
        }

        self.nodes.push(new_node.clone());
        if crate::value_refs::has_value_refs(self.spec.language()) {
            // A value no other scope names by this name (a local, or an
            // object hung on a dotted path, upstream #2363) reads values but
            // has no scope a read could name it from.
            self.value_refs.capture(
                self.spec.language(),
                kind,
                name,
                &new_node.qualified_name,
                &id,
                node,
                self.node_stack
                    .last()
                    .map(String::as_str)
                    .filter(|_| value_target),
            );
        }

        if let Some(parent_id) = self.node_stack.last() {
            self.edges.push(Edge {
                id: None,
                source: parent_id.clone(),
                target: id,
                kind: EdgeKind::Contains,
                metadata: None,
                line: None,
                col: None,
                provenance: None,
            });
        }

        Some(new_node)
    }

    // #1061 — recover an export/visibility-macro class that tree-sitter
    // misparses as a function (`class X_API C : Base { ... }`). Rebuild the real
    // class node, its single plain base link, and its members. Returns true when
    // it fired so the caller skips the bogus function extraction. C/C++ only.
    fn try_recover_export_macro_class(&mut self, node: SyntaxNode<'tree>) -> bool {
        let Some(recovered) = crate::lang::detect_export_macro_class(node, self.source) else {
            return false;
        };
        let crate::lang::ExportMacroClass {
            name,
            base,
            body,
            is_struct,
        } = recovered;
        let class_name = node_text(name, self.source);
        let kind = if is_struct {
            NodeKind::Struct
        } else {
            NodeKind::Class
        };
        let Some(class_node) = self.create_node(
            kind,
            &class_name,
            name,
            NodeExtra {
                is_exported: true,
                ..NodeExtra::default()
            },
        ) else {
            return false;
        };
        if let Some(base) = base {
            self.push_ref(
                &class_node.id,
                &node_text(base, self.source),
                EdgeKind::Extends,
                base,
            );
        }
        self.node_stack.push(class_node.id);
        self.visit_named_children(body);
        self.node_stack.pop();
        true
    }

    fn extract_function(&mut self, node: SyntaxNode<'tree>, name_override: Option<String>) {
        if matches!(self.spec.language(), Language::C | Language::Cpp)
            && self.try_recover_export_macro_class(node)
        {
            return;
        }
        if self.spec.get_receiver_type(node, self.source).is_some() {
            self.extract_method(node);
            return;
        }
        let mut name = name_override.unwrap_or_else(|| self.extract_name(node));
        let mut common_js_export = false;
        if name == "<anonymous>"
            && matches!(
                node.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        {
            if let Some(parent) = node.parent() {
                if parent.kind() == "variable_declarator" {
                    if let Some(var_name) = child_by_field(parent, "name") {
                        name = node_text(var_name, self.source);
                    }
                } else if parent.kind() == "assignment_expression" {
                    if let Some(export_name) = self.common_js_export_name(parent, node) {
                        name = export_name;
                        common_js_export = true;
                    }
                }
            }
        }
        if name == "<anonymous>" {
            let body = self.resolve_body(node);
            self.visit_parameter_defaults(node, body);
            if let Some(body) = body {
                self.visit_function_body(body);
            }
            return;
        }
        if self.spec.is_misparsed_function(&name, node, self.source) {
            if let Some(body) = self.resolve_body(node) {
                self.visit_function_body(body);
            }
            return;
        }

        let func_node = self.create_node(
            NodeKind::Function,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                signature: self.spec.get_signature(node, self.signature_source()),
                visibility: self.spec.get_visibility(node),
                is_exported: common_js_export || self.spec.is_exported(node, self.source),
                is_async: self.spec.is_async(node),
                is_static: self.spec.is_static(node, self.source),
                return_type: self.spec.get_return_type(node, self.source),
                ..NodeExtra::default()
            },
        );
        let Some(func_node) = func_node else { return };
        self.extract_type_annotations(node, &func_node.id);
        self.extract_decorators_for(node, &func_node.id);
        self.node_stack.push(func_node.id);
        let body = self.resolve_body(node);
        self.visit_parameter_defaults(node, body);
        if let Some(body) = body {
            self.visit_function_body(body);
        }
        self.node_stack.pop();
    }

    /// The property a CommonJS export assignment binds a function to —
    /// `exports.NAME = <node>` / `module.exports.NAME = <node>` — or `None`.
    /// The callable must be the assignment's complete right-hand side.
    fn common_js_export_name(
        &self,
        assignment: SyntaxNode<'tree>,
        value: SyntaxNode<'tree>,
    ) -> Option<String> {
        if !matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) {
            return None;
        }
        let right = child_by_field(assignment, "right")?;
        if right.start_byte() != value.start_byte() || right.end_byte() != value.end_byte() {
            return None;
        }
        let left = child_by_field(assignment, "left")?;
        if left.kind() != "member_expression" {
            return None;
        }
        let object = child_by_field(left, "object")?;
        let property = child_by_field(left, "property")?;
        if property.kind() != "property_identifier" {
            return None;
        }
        if !matches!(
            node_text(object, self.source).as_str(),
            "exports" | "module.exports"
        ) {
            return None;
        }
        Some(node_text(property, self.source))
    }

    /// Whether an anonymous JS-family callable is the complete value of a
    /// plain-identifier variable declarator (`const NAME = () => { ... }`).
    fn declarator_bound_function(&self, node: SyntaxNode<'tree>) -> bool {
        if !matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) || !matches!(node.kind(), "arrow_function" | "function_expression")
        {
            return false;
        }
        let Some(declarator) = node.parent() else {
            return false;
        };
        if declarator.kind() != "variable_declarator" {
            return false;
        }
        let Some(value) = child_by_field(declarator, "value") else {
            return false;
        };
        if value.start_byte() != node.start_byte() || value.end_byte() != node.end_byte() {
            return false;
        }
        child_by_field(declarator, "name").is_some_and(|name| name.kind() == "identifier")
    }

    /// The declarator name a supported React handler hook binds an anonymous
    /// callable to. The callable must be the hook's first argument and the call
    /// must be the declarator's direct value.
    fn react_hook_bound_name(&self, node: SyntaxNode<'tree>) -> Option<String> {
        if !matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) || !matches!(node.kind(), "arrow_function" | "function_expression")
        {
            return None;
        }
        let args = node.parent()?;
        if args.kind() != "arguments" {
            return None;
        }
        let first = args.named_child(0)?;
        if first.start_byte() != node.start_byte() || first.end_byte() != node.end_byte() {
            return None;
        }
        let call = args.parent()?;
        if call.kind() != "call_expression" {
            return None;
        }
        let callee = child_by_field(call, "function")?;
        let callee_text = node_text(callee, self.source);
        let hook = callee_text
            .strip_prefix("React.")
            .unwrap_or(callee_text.as_str());
        if !matches!(hook, "useCallback" | "useEffectEvent" | "useEvent") {
            return None;
        }
        let declarator = call.parent()?;
        if declarator.kind() != "variable_declarator" {
            return None;
        }
        let name = child_by_field(declarator, "name")?;
        (name.kind() == "identifier").then(|| node_text(name, self.source))
    }

    /// The declarator name for a function passed to the second application of
    /// a curried wrapper (`const NAME = factory(...)(function () { ... })`), or
    /// the property key when the call is an object member (`{ NAME:
    /// factory(...)(fn) }`, #1747). Requiring the callee itself to be a call
    /// keeps single-call computations such as `useMemo` and `array.map`
    /// anonymous.
    fn curried_wrapper_bound_name(&self, node: SyntaxNode<'tree>) -> Option<String> {
        if !matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) || !matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return None;
        }
        let args = node.parent()?;
        if args.kind() != "arguments" {
            return None;
        }
        let first = args.named_child(0)?;
        if first.start_byte() != node.start_byte() || first.end_byte() != node.end_byte() {
            return None;
        }
        let call = args.parent()?;
        if call.kind() != "call_expression"
            || child_by_field(call, "function")?.kind() != "call_expression"
        {
            return None;
        }
        let binder = call.parent()?;
        if binder.kind() == "pair" {
            // A service is often an object a factory returns, so the wrapper's
            // result lands in a `pair`; its key names the member, as it does
            // for `key: () => {}`.
            let value = child_by_field(binder, "value")?;
            if value.start_byte() != call.start_byte() || value.end_byte() != call.end_byte() {
                return None;
            }
            let key = child_by_field(binder, "key")?;
            return js_object_member_name(key, self.source);
        }
        if binder.kind() != "variable_declarator" {
            return None;
        }
        let name = child_by_field(binder, "name")?;
        (name.kind() == "identifier").then(|| node_text(name, self.source))
    }

    // Upstream tree-sitter.ts:389-404: classifyClassNode routes a classTypes node
    // to the struct/enum/interface/trait/class extractor.
    /// Whether `node` is a class to extract: one of the language's class
    /// types, except a TS/JS class expression without a name
    /// (`register(class extends Base {…})`), which is passed over as before
    /// (upstream `isClassTypeNode`, #2499).
    fn is_class_type_node(&self, node: SyntaxNode<'tree>, node_type: &str) -> bool {
        has_type(self.spec.class_types(), node_type)
            && (node_type != "class"
                || !is_class_expression_language(self.spec.language())
                || child_by_field(node, "name").is_some())
    }

    fn extract_classified_class(&mut self, node: SyntaxNode<'tree>) {
        match self.spec.classify_class_node(node) {
            NodeKind::Struct => self.extract_struct(node),
            NodeKind::Enum => self.extract_enum(node),
            NodeKind::Interface => self.extract_interface(node),
            NodeKind::Trait => self.extract_class(node, NodeKind::Trait),
            NodeKind::Module => self.extract_class(node, NodeKind::Module),
            _ => self.extract_class(node, NodeKind::Class),
        }
    }

    fn extract_class(&mut self, node: SyntaxNode<'tree>, kind: NodeKind) {
        // #1093 — a bodiless C/C++ `class Foo;` is a forward declaration, not a
        // definition; indexing it buries the real definition. Skip it for C/C++
        // only — in Kotlin/Scala a bodiless `class Empty` is a complete class.
        if matches!(self.spec.language(), Language::C | Language::Cpp)
            && self.resolve_body(node).is_none()
        {
            return;
        }
        let name = self.extract_name(node);
        let resolved_body = self.resolve_body(node);
        // A class expression's name is bound inside the expression alone, so
        // the class is never what a module exports by it, and it carries its
        // head (`class Widget extends Base`) as its signature: a class
        // declaration has none, which is how resolution tells the two apart
        // (upstream #2499).
        let expression =
            node.kind() == "class" && is_class_expression_language(self.spec.language());
        let class_node = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                visibility: self.spec.get_visibility(node),
                is_exported: !expression && self.spec.is_exported(node, self.source),
                signature: resolved_body
                    .filter(|_| expression)
                    .and_then(|body| class_expression_head(self.source, node, body)),
                end: self.cpp_body_end(resolved_body),
                ..NodeExtra::default()
            },
        );
        let Some(class_node) = class_node else { return };
        self.open_cpp_class_scope(&class_node.id, resolved_body);
        self.extract_inheritance(node, &class_node.id);
        self.extract_dart_primary_ctor_refs(node, &class_node.id);
        self.extract_decorators_for(node, &class_node.id);
        self.node_stack.push(class_node.id.clone());
        self.extract_dart_named_primary_ctor(node, &class_node.name);
        let body = self.resolve_body(node).unwrap_or(node);
        self.visit_named_children(body);
        // After the body, so a hand-written member wins, and while the class
        // is on the stack, so containment and qualified names attach. A
        // record's components come first, as upstream synthesizes them.
        if self.spec.language() == Language::Java {
            if node.kind() == "record_declaration" {
                self.synthesize_record_components(node, &class_node);
            }
            self.synthesize_lombok_members(node, &class_node);
        }
        self.node_stack.pop();
    }

    /// A record header's components (upstream `synthesizeRecordComponents`,
    /// `3a93f57a`): per component a private field `<Type> <name>` and a
    /// public accessor `name()` returning the component's type, each
    /// anchored on the component's name token, unless the record's body
    /// declares a member of that kind and name. The accessor is marked as
    /// the record's, with a `record` decorator and upstream's docstring;
    /// resolution reaches it only through what types its receiver. The
    /// canonical constructor is not synthesized (`new Point(…)` instantiates
    /// the record), and a varargs component is skipped.
    fn synthesize_record_components(&mut self, record: SyntaxNode<'tree>, record_node: &Node) {
        let Some(parameters) = child_by_field(record, "parameters") else {
            return;
        };
        let mut taken_methods: HashSet<String> = HashSet::new();
        let mut taken_fields: HashSet<String> = HashSet::new();
        for node in &self.nodes {
            if node.file_path != self.file_path
                || node.qualified_name != format!("{}::{}", record_node.qualified_name, node.name)
            {
                continue;
            }
            match node.kind {
                NodeKind::Method | NodeKind::Function => {
                    taken_methods.insert(node.name.clone());
                }
                NodeKind::Field | NodeKind::Variable | NodeKind::Constant | NodeKind::Property => {
                    taken_fields.insert(node.name.clone());
                }
                _ => {}
            }
        }
        for parameter in parameters.named_children(&mut parameters.walk()) {
            if parameter.kind() != "formal_parameter" {
                continue;
            }
            let (Some(name_node), Some(type_node)) = (
                child_by_field(parameter, "name"),
                child_by_field(parameter, "type"),
            ) else {
                continue;
            };
            let name = node_text(name_node, self.source).trim().to_string();
            let type_text = node_text(type_node, self.source).trim().to_string();
            if name.is_empty() {
                continue;
            }
            if taken_fields.insert(name.clone()) {
                self.create_node(
                    NodeKind::Field,
                    &name,
                    name_node,
                    NodeExtra {
                        visibility: Some("private".to_string()),
                        signature: Some(format!("{type_text} {name}")),
                        ..NodeExtra::default()
                    },
                );
            }
            if taken_methods.insert(name.clone()) {
                self.create_node(
                    NodeKind::Method,
                    &name,
                    name_node,
                    NodeExtra {
                        visibility: Some("public".to_string()),
                        signature: Some(format!("{type_text} {name}()")),
                        docstring: Some(crate::lang::IMPLICIT_RECORD_ACCESSOR_DOC.to_string()),
                        decorators: vec![crate::lang::RECORD_ACCESSOR_DECORATOR.to_string()],
                        return_type: crate::lang::normalize_java_type(type_node, self.source),
                        ..NodeExtra::default()
                    },
                );
            }
        }
    }

    /// The members Lombok generates at compile time, which no source declares
    /// (upstream #912 `synthesizeLombokMembers`): getters and setters for
    /// `@Getter` / `@Setter` (class or field), `@Data` (setters for non-final
    /// fields) and `@Value` (getters), `builder()` for `@Builder` /
    /// `@SuperBuilder`, `toString` / `equals` / `hashCode` for `@Data`,
    /// `@Value`, `@ToString` and `@EqualsAndHashCode`, and the `log` field of
    /// the `@Log*` family. Each is anchored on the field's or the class's name
    /// token, marked with a `lombok` decorator and a docstring naming its
    /// annotation, and never replaces a member the class declares (methods
    /// and fields apart). Constructors, fluent builder setters and
    /// `@Accessors(fluent = true)` names are not generated.
    fn synthesize_lombok_members(&mut self, class: SyntaxNode<'tree>, class_node: &Node) {
        use crate::lang::{
            LOMBOK_LOG_ANNOTATIONS, has_word, lombok_annotation_names, lombok_getter_name,
            lombok_setter_name, modifier_text, normalize_java_type,
        };
        let class_annotations = lombok_annotation_names(class, self.source);
        let has = |name: &str| class_annotations.iter().any(|a| a == name);
        let class_getter = has("Getter");
        let class_setter = has("Setter");
        let data = has("Data");
        let value = has("Value");
        let builder = has("Builder") || has("SuperBuilder");
        let to_string = data || value || has("ToString");
        let equals = data || value || has("EqualsAndHashCode");
        let log = class_annotations
            .iter()
            .find(|a| LOMBOK_LOG_ANNOTATIONS.contains(&a.as_str()))
            .cloned();
        let Some(body) = child_by_field(class, "body") else {
            return;
        };
        let fields: Vec<SyntaxNode<'tree>> = body
            .named_children(&mut body.walk())
            .filter(|child| child.kind() == "field_declaration")
            .collect();
        let lombok_class = class_getter
            || class_setter
            || data
            || value
            || builder
            || to_string
            || equals
            || log.is_some();
        if !lombok_class
            && !fields
                .iter()
                .any(|field| !lombok_annotation_names(*field, self.source).is_empty())
        {
            return;
        }
        // What the class declares itself: Lombok never replaces it.
        let mut taken_methods: HashSet<String> = HashSet::new();
        let mut taken_fields: HashSet<String> = HashSet::new();
        for node in &self.nodes {
            if node.file_path != self.file_path
                || node.qualified_name != format!("{}::{}", class_node.qualified_name, node.name)
            {
                continue;
            }
            match node.kind {
                NodeKind::Method | NodeKind::Function => {
                    taken_methods.insert(node.name.clone());
                }
                NodeKind::Field | NodeKind::Variable | NodeKind::Constant | NodeKind::Property => {
                    taken_fields.insert(node.name.clone());
                }
                _ => {}
            }
        }
        let class_name_node = child_by_field(class, "name").unwrap_or(class);
        let class_name = class_node.name.clone();
        let mut emit = |walker: &mut Self,
                        name: String,
                        anchor: SyntaxNode<'tree>,
                        signature: String,
                        annotation: &str,
                        is_static: bool,
                        return_type: Option<String>| {
            if name.is_empty() || !taken_methods.insert(name.clone()) {
                return;
            }
            walker.create_node(
                NodeKind::Method,
                &name,
                anchor,
                NodeExtra {
                    visibility: Some("public".to_string()),
                    signature: Some(signature),
                    docstring: Some(format!("Lombok-generated ({annotation})")),
                    decorators: vec!["lombok".to_string()],
                    is_static,
                    return_type,
                    ..NodeExtra::default()
                },
            );
        };
        for field in fields {
            let modifiers = modifier_text(field, self.source);
            // Lombok skips static fields.
            if has_word(&modifiers, "static") {
                continue;
            }
            let is_final = has_word(&modifiers, "final");
            let field_annotations = lombok_annotation_names(field, self.source);
            let field_getter = field_annotations.iter().any(|a| a == "Getter");
            let field_setter = field_annotations.iter().any(|a| a == "Setter");
            let want_getter = class_getter || data || value || field_getter;
            let want_setter = (class_setter || data || field_setter) && !is_final;
            if !want_getter && !want_setter {
                continue;
            }
            let type_node = child_by_field(field, "type");
            let type_text = type_node.map_or_else(
                || "Object".to_string(),
                |node| node_text(node, self.source).trim().to_string(),
            );
            let boolean_primitive = type_node.is_some_and(|node| node.kind() == "boolean_type");
            let return_type = type_node.and_then(|node| normalize_java_type(node, self.source));
            let declarators: Vec<SyntaxNode<'tree>> = field
                .named_children(&mut field.walk())
                .filter(|child| child.kind() == "variable_declarator")
                .collect();
            for declarator in declarators {
                let Some(name_node) = child_by_field(declarator, "name") else {
                    continue;
                };
                let field_name = node_text(name_node, self.source).trim().to_string();
                if field_name.is_empty() {
                    continue;
                }
                if want_getter {
                    let getter = lombok_getter_name(&field_name, boolean_primitive);
                    let annotation = if field_getter {
                        "@Getter"
                    } else if data {
                        "@Data"
                    } else if value {
                        "@Value"
                    } else {
                        "@Getter"
                    };
                    let signature = format!("{type_text} {getter}()");
                    emit(
                        self,
                        getter,
                        name_node,
                        signature,
                        annotation,
                        false,
                        return_type.clone(),
                    );
                }
                if want_setter {
                    let setter = lombok_setter_name(&field_name, boolean_primitive);
                    let annotation = if field_setter {
                        "@Setter"
                    } else if data {
                        "@Data"
                    } else {
                        "@Setter"
                    };
                    let signature = format!("void {setter}({type_text} {field_name})");
                    emit(self, setter, name_node, signature, annotation, false, None);
                }
            }
        }
        if builder {
            let annotation = if has("SuperBuilder") {
                "@SuperBuilder"
            } else {
                "@Builder"
            };
            emit(
                self,
                "builder".to_string(),
                class_name_node,
                format!("static {class_name}.{class_name}Builder builder()"),
                annotation,
                true,
                Some(format!("{class_name}Builder")),
            );
        }
        if to_string {
            let annotation = if data {
                "@Data"
            } else if value {
                "@Value"
            } else {
                "@ToString"
            };
            emit(
                self,
                "toString".to_string(),
                class_name_node,
                "String toString()".to_string(),
                annotation,
                false,
                None,
            );
        }
        if equals {
            let annotation = if data {
                "@Data"
            } else if value {
                "@Value"
            } else {
                "@EqualsAndHashCode"
            };
            emit(
                self,
                "equals".to_string(),
                class_name_node,
                "boolean equals(Object o)".to_string(),
                annotation,
                false,
                None,
            );
            emit(
                self,
                "hashCode".to_string(),
                class_name_node,
                "int hashCode()".to_string(),
                annotation,
                false,
                None,
            );
        }
        if let Some(log) = log
            && taken_fields.insert("log".to_string())
        {
            self.create_node(
                NodeKind::Field,
                "log",
                class_name_node,
                NodeExtra {
                    visibility: Some("private".to_string()),
                    is_static: true,
                    signature: Some("Logger log".to_string()),
                    docstring: Some(format!("Lombok-generated (@{log})")),
                    decorators: vec!["lombok".to_string()],
                    ..NodeExtra::default()
                },
            );
        }
    }

    fn extract_struct(&mut self, node: SyntaxNode<'tree>) {
        self.extract_aggregate(node, NodeKind::Struct);
    }

    fn extract_union(&mut self, node: SyntaxNode<'tree>) {
        self.extract_aggregate(node, NodeKind::Union);
    }

    /// Shared struct/union extractor (upstream `6978acc`'s `extractAggregate`).
    /// One body, so a union's members, methods, containment and inheritance
    /// behave like a struct's BY CONSTRUCTION rather than by parallel
    /// maintenance — which is what every downstream `Union`-in-a-kind-set port
    /// assumes.
    fn extract_aggregate(&mut self, node: SyntaxNode<'tree>, kind: NodeKind) {
        // #1093 / #1513 — a bodiless aggregate is a C/C++/ObjC forward
        // declaration and stays unindexed, but a Rust `struct Unit;` is a
        // complete definition, so the spec decides. The node is minted BEFORE
        // the body walk (PR #1514) and the walk is conditional, which is the
        // shape `extract_interface` already has.
        let body = self.resolve_body(node);
        if body.is_none() && !self.spec.allow_bodiless_struct() {
            return;
        }
        let name = self.extract_name(node);
        let aggregate_node = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                visibility: self.spec.get_visibility(node),
                is_exported: self.spec.is_exported(node, self.source),
                end: self.cpp_body_end(body),
                ..NodeExtra::default()
            },
        );
        let Some(aggregate_node) = aggregate_node else {
            return;
        };
        self.open_cpp_class_scope(&aggregate_node.id, body);
        self.extract_inheritance(node, &aggregate_node.id);
        if let Some(body) = body {
            self.node_stack.push(aggregate_node.id);
            self.visit_named_children(body);
            self.node_stack.pop();
        }
    }

    fn extract_method(&mut self, node: SyntaxNode<'tree>) {
        let receiver_type = self.spec.get_receiver_type(node, self.source);
        if !self.is_inside_class_like_node()
            && receiver_type.is_none()
            && !self.spec.methods_are_top_level()
        {
            if node
                .parent()
                .is_some_and(|p| p.kind() == "object" || p.kind() == "object_expression")
            {
                let body = self.resolve_body(node);
                self.visit_parameter_defaults(node, body);
                if let Some(body) = body {
                    self.visit_function_body(body);
                }
                return;
            }
            self.extract_function(node, None);
            return;
        }

        let name = self.extract_name(node);
        if self.spec.is_misparsed_function(&name, node, self.source) {
            if let Some(body) = self.resolve_body(node) {
                self.visit_function_body(body);
            }
            return;
        }
        // A method that is a top-level declaration (Go's `func (r *T)
        // Name()`) is exported by the rule a function is, its name's case:
        // another package can name it. Class members keep the flag unset:
        // their reachability is the class's (upstream `90c5dc6f`).
        let is_exported =
            self.spec.methods_are_top_level() && self.spec.is_exported(node, self.source);
        let method_node = self.create_node(
            NodeKind::Method,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                is_exported,
                signature: self.spec.get_signature(node, self.signature_source()),
                visibility: self.spec.get_visibility(node),
                is_async: self.spec.is_async(node),
                is_static: self.spec.is_static(node, self.source),
                is_abstract: self.spec.is_abstract(node, self.source),
                return_type: self.spec.get_return_type(node, self.source),
                qualified_name: receiver_type
                    .map(|receiver| self.compose_receiver_qualified_name(&receiver, &name)),
                ..NodeExtra::default()
            },
        );
        let Some(method_node) = method_node else {
            return;
        };
        if let Some(receiver) = self.spec.get_receiver_type(node, self.source) {
            if !self.is_inside_class_like_node() {
                if let Some(owner_id) = self
                    .nodes
                    .iter()
                    .find(|n| {
                        n.name == receiver
                            && n.file_path == self.file_path
                            && matches!(
                                n.kind,
                                NodeKind::Struct
                                    | NodeKind::Union
                                    | NodeKind::Class
                                    | NodeKind::Enum
                                    | NodeKind::Trait
                            )
                    })
                    .map(|n| n.id.clone())
                {
                    self.edges.push(Edge {
                        id: None,
                        source: owner_id,
                        target: method_node.id.clone(),
                        kind: EdgeKind::Contains,
                        metadata: None,
                        line: None,
                        col: None,
                        provenance: None,
                    });
                }
            }
        }
        self.extract_type_annotations(node, &method_node.id);
        self.extract_decorators_for(node, &method_node.id);
        self.node_stack.push(method_node.id);
        let body = self.resolve_body(node);
        self.visit_parameter_defaults(node, body);
        if let Some(body) = body {
            self.visit_function_body(body);
        }
        self.node_stack.pop();
    }

    /// A parameter's default value is code the function runs, each time a
    /// call leaves that argument out (upstream `visitParameterDefaults`,
    /// #2588): `function render(note = buildNote())` calls `buildNote` as
    /// surely as `const note = buildNote()` in its body would. Each default,
    /// and a computed key in a destructured parameter, is walked as the body
    /// is, with the same scope on the stack, before the body. The names a
    /// parameter binds and its type are not walked. TS/JS only: a Python
    /// default runs once, when the `def` does. A function with no body
    /// never runs. A class field's function is the field's value
    /// (`onPick = (item = first()) => {…}`), whose parameters the body's
    /// parent holds.
    fn visit_parameter_defaults(
        &mut self,
        function: SyntaxNode<'tree>,
        body: Option<SyntaxNode<'tree>>,
    ) {
        let Some(body) = body else {
            return;
        };
        if !is_ts_js_chain_language(self.spec.language()) {
            return;
        }
        let owner = if matches!(
            function.kind(),
            "public_field_definition" | "field_definition"
        ) {
            body.parent()
        } else {
            Some(function)
        };
        if let Some(parameters) = owner.and_then(|owner| child_by_field(owner, "parameters")) {
            self.visit_pattern_defaults(parameters);
        }
    }

    /// The defaults in a parameter list or a destructuring pattern, in
    /// source order (upstream `visitPatternDefaults`). Bounded by the tree's
    /// depth, which the walk has already checked.
    fn visit_pattern_defaults(&mut self, node: SyntaxNode<'tree>) {
        match node.kind() {
            "formal_parameters" | "object_pattern" | "array_pattern" | "rest_pattern" => {
                for child in node.named_children(&mut node.walk()) {
                    self.visit_pattern_defaults(child);
                }
            }
            "required_parameter" | "optional_parameter" => {
                if let Some(pattern) = child_by_field(node, "pattern") {
                    self.visit_pattern_defaults(pattern);
                }
                if let Some(value) = child_by_field(node, "value") {
                    self.visit_function_body(value);
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = child_by_field(node, "left") {
                    self.visit_pattern_defaults(left);
                }
                if let Some(right) = child_by_field(node, "right") {
                    self.visit_function_body(right);
                }
            }
            "pair_pattern" => {
                if let Some(key) =
                    child_by_field(node, "key").filter(|key| key.kind() == "computed_property_name")
                {
                    self.visit_function_body(key);
                }
                if let Some(value) = child_by_field(node, "value") {
                    self.visit_pattern_defaults(value);
                }
            }
            _ => {}
        }
    }

    fn extract_interface(&mut self, node: SyntaxNode<'tree>) {
        let name = self.extract_name(node);
        let interface_node = self.create_node(
            self.spec.interface_kind(),
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                is_exported: self.spec.is_exported(node, self.source),
                ..NodeExtra::default()
            },
        );
        let Some(interface_node) = interface_node else {
            return;
        };
        self.extract_inheritance(node, &interface_node.id);
        self.node_stack.push(interface_node.id);
        let body = self.resolve_body(node).unwrap_or(node);
        self.visit_named_children(body);
        self.node_stack.pop();
    }

    fn extract_enum(&mut self, node: SyntaxNode<'tree>) {
        let Some(body) = self.resolve_body(node) else {
            return;
        };
        let name = self.extract_name(node);
        let enum_node = self.create_node(
            NodeKind::Enum,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                visibility: self.spec.get_visibility(node),
                is_exported: self.spec.is_exported(node, self.source),
                ..NodeExtra::default()
            },
        );
        let Some(enum_node) = enum_node else { return };
        self.extract_inheritance(node, &enum_node.id);
        self.extract_dart_primary_ctor_refs(node, &enum_node.id);
        self.node_stack.push(enum_node.id);
        self.extract_dart_named_primary_ctor(node, &enum_node.name);
        for i in 0..body.named_child_count() {
            if let Some(child) = body.named_child(i as u32) {
                if has_type(self.spec.enum_member_types(), child.kind()) {
                    let member = self.extract_enum_member(child);
                    // Java's `PLUS { int apply(…) { … } }`, Kotlin's `NewBuffer
                    // { override fun pipe() … }`: the constant's own body
                    // declares members of its own (upstream #2194). Only a
                    // `class_body` child is a body: a Rust struct-like variant's
                    // fields are not.
                    let mut cursor = child.walk();
                    let entry_body = child
                        .named_children(&mut cursor)
                        .find(|inner| inner.kind() == "class_body");
                    if let (Some(member), Some(entry_body)) = (member, entry_body) {
                        self.node_stack.push(member.id);
                        for j in 0..entry_body.named_child_count() {
                            if let Some(inner) = entry_body.named_child(j as u32) {
                                self.visit_node(inner);
                            }
                        }
                        self.node_stack.pop();
                    }
                } else {
                    self.visit_node(child);
                }
            }
        }
        self.node_stack.pop();
    }

    /// The enum members `node` declares; returns the first, which owns the
    /// body a Java or Kotlin constant may have.
    fn extract_enum_member(&mut self, node: SyntaxNode<'tree>) -> Option<Node> {
        // tree-sitter.ts:1105-1131. The upstream WASM swift grammar exposes no
        // `name` field on enum_entry, so its identifier loop emits one member
        // per simple_identifier (`case put, delete` → put AND delete).
        // tree-sitter-swift 0.7.3 marks EVERY case identifier with the `name`
        // field, so a single child_by_field lookup would drop all but the
        // first; collect all name fields to preserve the upstream output.
        let mut cursor = node.walk();
        let name_nodes: Vec<SyntaxNode<'tree>> =
            node.children_by_field_name("name", &mut cursor).collect();
        drop(cursor);
        if name_nodes.len() == 1 {
            return self.create_node(
                NodeKind::EnumMember,
                &node_text(name_nodes[0], self.source),
                node,
                NodeExtra::default(),
            );
        }
        if name_nodes.len() > 1 {
            let mut first = None;
            for name_node in name_nodes {
                let created = self.create_node(
                    NodeKind::EnumMember,
                    &node_text(name_node, self.source),
                    name_node,
                    NodeExtra::default(),
                );
                first = first.or(created);
            }
            return first;
        }
        let mut first = None;
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                if matches!(
                    child.kind(),
                    "simple_identifier" | "identifier" | "property_identifier"
                ) {
                    let created = self.create_node(
                        NodeKind::EnumMember,
                        &node_text(child, self.source),
                        child,
                        NodeExtra::default(),
                    );
                    first = first.or(created);
                }
            }
        }
        // #1170 — Solidity `enum_value` is a LEAF named node (no name field, no id
        // child); its own text is the member name. Emit from the node text when
        // the name-field / id-child paths above found nothing.
        if node.kind() == "enum_value" {
            return self.create_node(
                NodeKind::EnumMember,
                &node_text(node, self.source),
                node,
                NodeExtra::default(),
            );
        }
        first
    }

    /// A C/C++ alias's declaration as written, its signature (KEEP-RUST, owner
    /// 2026-10-12: upstream records no aliased type): the original source of
    /// `node`, or of the `template_declaration` it is the body of, whitespace
    /// collapsed and the trailing `;` dropped. Resolution reads an alias's
    /// type from this same text (upstream #2399), so a sync sees every change
    /// to it as a changed node.
    fn c_family_alias_declaration(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let span = node
            .parent()
            .filter(|parent| parent.kind() == "template_declaration")
            .unwrap_or(node);
        let text = self.raw_source.get(span.start_byte()..span.end_byte())?;
        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let declaration = collapsed.strip_suffix(';').unwrap_or(&collapsed).trim_end();
        (!declaration.is_empty()).then(|| declaration.to_string())
    }

    fn extract_type_alias(&mut self, node: SyntaxNode<'tree>) {
        let name = self.extract_name(node);
        if name == "<anonymous>" {
            return;
        }
        let alias_kind = self
            .spec
            .resolve_type_alias_kind(node, self.source)
            .unwrap_or(NodeKind::TypeAlias);
        let signature = (alias_kind == NodeKind::TypeAlias
            && matches!(self.spec.language(), Language::C | Language::Cpp))
        .then(|| self.c_family_alias_declaration(node))
        .flatten();
        let type_alias_node = self.create_node(
            alias_kind,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                is_exported: self.spec.is_exported(node, self.source),
                signature,
                // #2692 — a Rust type alias records its visibility, as a
                // function or struct does: a private one stays in its module.
                visibility: (self.spec.language() == Language::Rust)
                    .then(|| self.spec.get_visibility(node))
                    .flatten(),
                ..NodeExtra::default()
            },
        );
        if let Some(type_alias_node) = type_alias_node {
            if matches!(
                alias_kind,
                NodeKind::Class
                    | NodeKind::Struct
                    | NodeKind::Union
                    | NodeKind::Interface
                    | NodeKind::Trait
                    | NodeKind::Enum
            ) {
                if let Some(type_child) = child_by_field(node, "type") {
                    self.extract_inheritance(type_child, &type_alias_node.id);
                }
                // #2655 — a Go struct references the types its fields are
                // declared with, as the struct: Go fields mint no nodes, and
                // impact never climbs from a member to its container (Dart's
                // fields are the same, #2327).
                if self.spec.language() == Language::Go && alias_kind == NodeKind::Struct {
                    for name_node in go_struct_field_type_names(node, self.source) {
                        let name = node_text(name_node, self.source);
                        self.push_ref(&type_alias_node.id, &name, EdgeKind::References, name_node);
                    }
                }
                self.node_stack.push(type_alias_node.id.clone());
                if self.spec.language() == Language::Go && alias_kind == NodeKind::Interface {
                    if let Some(type_child) = child_by_field(node, "type") {
                        self.extract_go_interface_methods(type_child, node);
                    }
                } else if let Some(type_child) = child_by_field(node, "type") {
                    let body =
                        child_by_field(type_child, self.spec.body_field()).unwrap_or(type_child);
                    self.visit_named_children(body);
                } else {
                    self.visit_named_children(node);
                }
                self.node_stack.pop();
                return;
            }
            if let Some(value) = child_by_field(node, "value") {
                self.extract_type_refs_from_subtree(value, &type_alias_node.id);
            } else if self.spec.language() == Language::Dart {
                // #2763 — a Dart typedef has no fields: the type it aliases
                // is the rest of the declaration, `void Function(Report r)`
                // in `typedef ReportCallback = void Function(Report r);`, or
                // a legacy one's return and parameter types.
                self.push_dart_type_alias_refs(node, &type_alias_node.id);
            } else if self.spec.language() == Language::Go {
                // Go's `type Event = mvccpb.Event` names its type in the
                // `type` field, and so does a defined type, `type WatchChan
                // <-chan WatchResponse` (upstream #2417, #2441).
                for name_node in go_alias_type_names(node, self.source) {
                    let name = node_text(name_node, self.source);
                    self.push_ref(&type_alias_node.id, &name, EdgeKind::References, name_node);
                }
            }
        }
    }

    /// A Go interface's methods, each a node of the interface. Each method
    /// references the types its parameters and results name (upstream
    /// #2659), as a function does: a call through the interface reaches the
    /// method, so impact on a type reaches its callers. `decl` declares the
    /// interface: its own type parameters, written bare, are no types (`T` in
    /// `type Store[T any] interface`), but its own name is (`Children()
    /// []Node`).
    fn extract_go_interface_methods(
        &mut self,
        interface_type: SyntaxNode<'tree>,
        decl: SyntaxNode<'tree>,
    ) {
        let params = go_type_parameter_names(decl, self.source);
        for method in interface_type.named_children(&mut interface_type.walk()) {
            if !matches!(method.kind(), "method_elem" | "method_spec") {
                continue;
            }
            let Some(name_node) = child_by_field(method, "name").or_else(|| method.named_child(0))
            else {
                continue;
            };
            let name = node_text(name_node, self.source);
            if name.is_empty() {
                continue;
            }
            let Some(method_node) = self.create_node(
                NodeKind::Method,
                &name,
                method,
                NodeExtra {
                    signature: self.spec.get_signature(method, self.signature_source()),
                    ..NodeExtra::default()
                },
            ) else {
                continue;
            };
            let mut types = Vec::new();
            for field in ["parameters", "result"] {
                if let Some(part) = child_by_field(method, field) {
                    collect_go_type_names(part, &params, self.source, &mut types);
                }
            }
            for type_node in types {
                let type_name = node_text(type_node, self.source);
                self.push_ref(&method_node.id, &type_name, EdgeKind::References, type_node);
            }
        }
    }

    /// A file-scope declaration's symbols. Returns the initializers walked
    /// under the symbol they declare: they captured their own function
    /// values, so the declaration's scan skips them, as the file would
    /// otherwise keep a second reference to each function from the same
    /// spot (upstream #2743).
    fn extract_variable(&mut self, node: SyntaxNode<'tree>) -> Vec<usize> {
        let mut walked = Vec::new();
        if matches!(self.spec.language(), Language::Lua | Language::Luau) {
            self.extract_lua_variable(node);
            return walked;
        }
        if self.spec.language() == Language::Solidity {
            // #1170 — file-scope `constant_variable_declaration` (`uint256 constant
            // MAX = 100;`) carries a direct `name` field. Emit a Constant (const)
            // else Variable. `state_variable_declaration` is always a contract
            // member (handled as a Field), so it never reaches this top-level arm.
            if let Some(name_node) = child_by_field(node, "name") {
                let kind = if self.spec.is_const(node) {
                    NodeKind::Constant
                } else {
                    NodeKind::Variable
                };
                self.create_node(
                    kind,
                    &node_text(name_node, self.source),
                    node,
                    NodeExtra {
                        docstring: self.docstring_for(node),
                        ..NodeExtra::default()
                    },
                );
            }
            return walked;
        }
        match self.spec.language() {
            Language::Rust => {
                return self.extract_rust_value_item(node);
            }
            Language::Ruby => {
                self.extract_ruby_constant(node);
                return walked;
            }
            Language::C => {
                self.extract_c_globals(node);
                return walked;
            }
            Language::Pascal => {
                self.extract_pascal_constant(node);
                return walked;
            }
            Language::Swift => {
                self.extract_swift_global(node);
                return walked;
            }
            _ => {}
        }
        // ArkTS declares variables as TypeScript does (upstream `b635dd46`
        // tree-sitter.ts:3309-3312, #1186).
        if !matches!(
            self.spec.language(),
            Language::TypeScript
                | Language::Tsx
                | Language::JavaScript
                | Language::Jsx
                | Language::ArkTs
        ) {
            return walked;
        }
        let kind = if self.spec.is_const(node) {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        let docstring = self.docstring_for(node);
        let is_exported = self.spec.is_exported(node, self.source);

        for i in 0..node.named_child_count() {
            let Some(child) = node.named_child(i as u32) else {
                continue;
            };
            if child.kind() != "variable_declarator" {
                continue;
            }
            let Some(name_node) = child_by_field(child, "name") else {
                continue;
            };
            if name_node.kind() == "object_pattern" || name_node.kind() == "array_pattern" {
                // `export const { useGetPostsQuery } = api` destructures the
                // hooks RTK Query generates off a `createApi` result: each
                // binding that reads as one is a function of its own.
                if name_node.kind() == "object_pattern"
                    && child_by_field(child, "value")
                        .is_some_and(|value| value.kind() == "identifier")
                {
                    self.extract_rtk_hook_bindings(name_node, is_exported);
                }
                // A pattern declares no symbol of its own, but its initializer
                // (and any default value in the pattern) still runs: walk the
                // declarator the way a function body walks it, with the
                // enclosing scope on the stack, the file for module code, which
                // a `<script setup>` block hands to its component (upstream
                // #2357: `const { data } = useFetch()` recorded no call).
                self.visit_function_body(child);
                continue;
            }
            let value_node = child_by_field(child, "value");
            if let Some(value) = value_node {
                if matches!(
                    value.kind(),
                    "arrow_function" | "function_expression" | "generator_function"
                ) {
                    self.extract_function(value, None);
                    continue;
                }
            }
            let name = node_text(name_node, self.source);
            let signature = value_signature(value_node, self.source);
            // A React component declared through a wrapper whose result is a
            // component (`forwardRef`/`memo`/`styled`, upstream #841 and
            // #2429). The initializer is a call or a tagged template, not a
            // bare arrow, so the const would otherwise be a constant, which
            // component resolution skips: `<Button/>` would bind another
            // file's namesake or nothing. PascalCase-gated, so a memoized
            // helper (`const cache = memo(fn)`) stays a constant.
            if let Some(value) = value_node
                && name.starts_with(|c: char| c.is_ascii_uppercase())
                && let Some(render) = self.react_component_hoc(value)
            {
                self.extract_react_component(
                    &name,
                    child,
                    render,
                    NodeExtra {
                        docstring: docstring.clone(),
                        signature,
                        is_exported,
                        ..NodeExtra::default()
                    },
                );
                // A wrapper with no render function had its initializer
                // walked under the component, which took its function
                // values; the declaration's scan skips it, so the component
                // it wraps is no function value of the file's (#2738).
                if render.is_none() {
                    walked.push(value.id());
                }
                continue;
            }
            let declared_id = self
                .create_node(
                    kind,
                    &name,
                    child,
                    NodeExtra {
                        docstring: docstring.clone(),
                        signature,
                        is_exported,
                        ..NodeExtra::default()
                    },
                )
                .map(|var_node| {
                    self.extract_variable_type_annotation(child, &var_node.id);
                    var_node.id
                });
            if let Some(value) = value_node {
                let owned = if declared_id.is_some() {
                    self.owned_object_value(Some(value))
                } else {
                    None
                };
                if let (Some(owner_id), Some(object)) = (declared_id.as_deref(), owned) {
                    // A named object literal owns its function members,
                    // exported or not (upstream #2363): `const api = { load()
                    // {…} }` gives `api::load`, and the calls written in a
                    // member are the member's. The rest of the literal runs
                    // here, so its calls are the constant's (#693).
                    self.extract_owned_object_members(object, owner_id, true, false);
                    walked.push(object.id());
                } else if let Some(owner_id) = declared_id.as_deref().filter(|_| {
                    matches!(value.kind(), "object" | "object_expression")
                        && (is_exported || self.is_exported_later(&name))
                        && object_has_inline_functions(value)
                }) {
                    // An exported object of functions none of which a static
                    // key names (a computed `[key]() {}`) keeps its earlier
                    // shape: no walk of the whole literal, whose functions
                    // would count their calls for the constant as well.
                    self.extract_js_object_literal_members(value, owner_id);
                } else if let Some(owner_id) = declared_id.as_deref() {
                    self.walk_declared_initializer(value, owner_id, &name, is_exported);
                    walked.push(value.id());
                } else {
                    self.visit_function_body(value);
                }
            }
        }
        walked
    }

    /// Whether `value` declares a React component through a wrapper whose
    /// result is one (upstream `reactComponentHoc`, #841): `forwardRef(…)`,
    /// `memo(…)`, `React.forwardRef(…)`, `React.memo(…)`, and styled-components
    /// or emotion's `styled.tag\`…\`` and `styled(Base)\`…\``, typed
    /// (`styled.tag<Props>\`…\``, #2429) or not. `Some` holds the inline render
    /// function, the first arrow or function expression among the wrapper's
    /// arguments, when there is one (`memo(Imported)` and a styled template
    /// have none); `None` for any other initializer.
    fn react_component_hoc(&self, value: SyntaxNode<'tree>) -> Option<Option<SyntaxNode<'tree>>> {
        if self.is_typed_styled_template(value) {
            return Some(None);
        }
        if value.kind() != "call_expression" {
            return None;
        }
        let callee = node_text(child_by_field(value, "function")?, self.source);
        // tree-sitter reads a tagged template as a call whose callee is its
        // tag: `styled.button` or `styled(Base)`, never `styledFoo`.
        if starts_with_word(&callee, "styled") {
            return Some(None);
        }
        if !REACT_COMPONENT_HOCS.contains(&callee.as_str()) {
            return None;
        }
        let render = child_by_field(value, "arguments").and_then(|arguments| {
            (0..arguments.named_child_count())
                .filter_map(|i| arguments.named_child(i as u32))
                .find(|argument| {
                    matches!(argument.kind(), "arrow_function" | "function_expression")
                })
        });
        Some(render)
    }

    /// A styled tag with type arguments, `styled.div<Props>\`…\`` or
    /// `styled(Base)<Props>\`…\`` (upstream `isTypedStyledTemplate`, #2429).
    /// tree-sitter's tagged-template call takes no type arguments, so one that
    /// also reads as an expression turns the initializer into comparisons,
    /// `(styled.div < Props) > \`…\``: the tag is the leftmost operand, against
    /// a `<`, and the template the rightmost, against a `>` (`>>` when the type
    /// argument ends in its own `<…>`). The operators in between are the type
    /// argument's: `<A & B>` is `(styled.div < A) & (B > \`…\`)`.
    fn is_typed_styled_template(&self, value: SyntaxNode<'tree>) -> bool {
        if value.kind() != "binary_expression" {
            return false;
        }
        let mut tag_parent = value;
        let mut tag = child_by_field(value, "left");
        while let Some(inner) = tag.filter(|node| node.kind() == "binary_expression") {
            tag_parent = inner;
            tag = child_by_field(inner, "left");
        }
        let mut template_parent = value;
        let mut template = child_by_field(value, "right");
        while let Some(inner) = template.filter(|node| node.kind() == "binary_expression") {
            template_parent = inner;
            template = child_by_field(inner, "right");
        }
        let (Some(tag), Some(template)) = (tag, template) else {
            return false;
        };
        template.kind() == "template_string"
            && child_by_field(tag_parent, "operator").is_some_and(|op| op.kind() == "<")
            && child_by_field(template_parent, "operator")
                .is_some_and(|op| !op.kind().is_empty() && op.kind().bytes().all(|b| b == b'>'))
            && starts_with_word(&node_text(tag, self.source), "styled")
    }

    /// The `component` node of a wrapper-declared React component (see
    /// [`Self::react_component_hoc`]), named by the declarator and spanning
    /// it. An inline render function's body is walked with the component on
    /// the stack, so its calls (hooks, helpers) are the component's, as a
    /// plain `const Foo = () => …` component's are. Without one, the
    /// initializer is walked instead ([`Self::walk_component_wrapper`]).
    fn extract_react_component(
        &mut self,
        name: &str,
        declarator: SyntaxNode<'tree>,
        render: Option<SyntaxNode<'tree>>,
        extra: NodeExtra,
    ) {
        let Some(component) = self.create_node(NodeKind::Component, name, declarator, extra) else {
            return;
        };
        self.node_stack.push(component.id);
        if let Some(render) = render {
            let body = self.resolve_body(render);
            self.visit_parameter_defaults(render, body);
            if let Some(body) = body {
                self.visit_function_body(body);
            }
        } else if let Some(value) = child_by_field(declarator, "value") {
            self.walk_component_wrapper(value, 0);
        }
        self.node_stack.pop();
    }

    /// Walks a wrapper with no render function of its own (upstream
    /// `walkComponentWrapper`, #2738): `styled.div\`…\``,
    /// `styled(Base).attrs(…)<P>\`…\``, emotion's and MUI's
    /// `styled(Base)(styles)`, `memo(Base)`, with its component on the
    /// stack, the way a constant's initializer is walked under the constant
    /// (#693). The template's interpolations, the `.attrs()` /
    /// `.withConfig()` / options arguments, a style function (its parameter
    /// defaults too) and a `memo` comparator are the component's own code.
    ///
    /// The wrapper's own chain (`styled`, `styled.div`, `.attrs`, `memo`)
    /// names the library and is not recorded, nor is the component it wraps
    /// (`styled(ActionButton)`, `memo(Button)`) a function passed as a
    /// value: React renders it whenever it renders this one, and the
    /// jsx-render pass links it as a render. A type argument read as
    /// comparisons (`styled.div<Props>`, [`Self::is_typed_styled_template`])
    /// is a type and is not walked. Bounded by the tree's depth, which the
    /// walk checks.
    fn walk_component_wrapper(&mut self, link: SyntaxNode<'tree>, depth: usize) {
        if depth >= MAX_WALK_DEPTH {
            return;
        }
        match link.kind() {
            "binary_expression" => {
                // `(styled(Base) < Props) > \`…\``: the tag is the leftmost
                // operand and the template the rightmost; the operands
                // between are the type.
                let mut tag = Some(link);
                while let Some(inner) = tag.filter(|node| node.kind() == "binary_expression") {
                    tag = child_by_field(inner, "left");
                }
                let mut template = Some(link);
                while let Some(inner) = template.filter(|node| node.kind() == "binary_expression") {
                    template = child_by_field(inner, "right");
                }
                if let Some(tag) = tag {
                    self.walk_component_wrapper(tag, depth + 1);
                }
                if let Some(template) = template {
                    self.visit_function_body(template);
                }
            }
            "call_expression" => {
                let callee = child_by_field(link, "function");
                if let Some(callee) = callee {
                    self.walk_component_wrapper(callee, depth + 1);
                }
                let Some(arguments) = child_by_field(link, "arguments") else {
                    return;
                };
                // A tagged template's argument is its template: the styles.
                if arguments.kind() != "arguments" {
                    self.visit_function_body(arguments);
                    return;
                }
                // `styled(Base)`, `memo(Base)`: the first argument is the
                // component wrapped, or a wrapper around it
                // (`memo(forwardRef(Inner))`).
                let callee_text = callee.map(|callee| node_text(callee, self.source));
                let root = callee_text
                    .as_deref()
                    .is_some_and(|text| text == "styled" || REACT_COMPONENT_HOCS.contains(&text));
                let first = arguments.named_child(0);
                let base = first.filter(|first| {
                    root && matches!(first.kind(), "identifier" | "member_expression")
                });
                for (index, argument) in arguments.named_children(&mut arguments.walk()).enumerate()
                {
                    if base.is_some_and(|base| base.id() == argument.id()) {
                        continue;
                    }
                    if root
                        && index == 0
                        && argument.kind() == "call_expression"
                        && self.is_component_wrapper_call(argument)
                    {
                        self.walk_component_wrapper(argument, depth + 1);
                    } else if matches!(argument.kind(), "arrow_function" | "function_expression") {
                        // A style or `.attrs()` function runs as the
                        // component's code: its body is walked as a render
                        // function's is, never named for the declarator.
                        let body = self.resolve_body(argument);
                        self.visit_parameter_defaults(argument, body);
                        if let Some(body) = body {
                            self.visit_function_body(body);
                        }
                    } else {
                        self.visit_function_body(argument);
                    }
                }
                self.capture_wrapper_argument_refs(arguments, base);
            }
            "member_expression" | "subscript_expression" => {
                if let Some(object) = child_by_field(link, "object") {
                    self.walk_component_wrapper(object, depth + 1);
                }
            }
            "non_null_expression" | "parenthesized_expression" | "instantiation_expression" => {
                // `styled.div<{ open: boolean }>` error-recovers into a call
                // on `non_null_expression(instantiation_expression(styled.div,
                // …))`.
                if let Some(inner) =
                    child_by_field(link, "function").or_else(|| link.named_child(0))
                {
                    self.walk_component_wrapper(inner, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// Whether `call` is a call [`Self::react_component_hoc`] reads as a
    /// component wrapper: `styled…(…)`, `memo(…)`, `forwardRef(…)`.
    fn is_component_wrapper_call(&self, call: SyntaxNode<'tree>) -> bool {
        child_by_field(call, "function").is_some_and(|callee| {
            let text = node_text(callee, self.source);
            starts_with_word(&text, "styled") || REACT_COMPONENT_HOCS.contains(&text.as_str())
        })
    }

    /// The function-value candidates among a wrapper call's arguments (a
    /// `memo` comparator, a style function passed by name), from the
    /// component; the component the call wraps is none of them: it is what
    /// the component renders.
    fn capture_wrapper_argument_refs(
        &mut self,
        arguments: SyntaxNode<'tree>,
        base: Option<SyntaxNode<'tree>>,
    ) {
        let Some(spec) = crate::function_ref::fn_ref_spec(self.spec.language()) else {
            return;
        };
        let Some((mode, field)) = crate::function_ref::dispatch_rule(spec, arguments.kind()) else {
            return;
        };
        let Some(from_node_id) = self.node_stack.last().cloned() else {
            return;
        };
        let base_at = base.map(|base| {
            let start = crate::engine::clamped_start_position(base, self.source);
            (start.row as i64 + 1, start.column as i64)
        });
        for cand in crate::function_ref::capture_fn_ref_candidates(
            arguments,
            mode,
            field,
            spec,
            self.source,
        ) {
            if base_at == Some((cand.line, cand.column)) {
                continue;
            }
            self.fn_ref_candidates.push((cand, from_node_id.clone()));
        }
    }

    /// A top-level binding exported by a LATER statement rather than at its
    /// declaration: `export default NAME` or `export { NAME }` (upstream
    /// `isExportedLater`).
    fn is_exported_later(&self, name: &str) -> bool {
        if !is_js_identifier(name) {
            return false;
        }
        let name = regex::escape(name);
        // Inside `{ … }` the name is bounded by a character that cannot
        // continue an identifier, not by `\b`, which takes a `$` for a
        // separator: it cannot bound `items$` and finds `items` inside it
        // (upstream #2384). The bounds consume, as the regex crate has no
        // look-around, and are spelled in ASCII.
        Regex::new(&format!(
            r"(?m)^[ \t]*export\s+(?:default\s+{name}\s*;?[ \t\r]*$|\{{(?:[^}}]*[^0-9A-Za-z_$}}])?{name}(?:[^0-9A-Za-z_$}}][^}}]*)?\}})"
        ))
        .is_ok_and(|pattern| pattern.is_match(self.source))
    }

    /// Emit callable members directly declared in one JS-family object literal.
    ///
    /// The holder constant/variable remains the namespace anchor; each direct
    /// method or function-valued property becomes a Function node whose source
    /// range is inside that holder. Nested objects are deliberately not recursed
    /// into, which lets resolution distinguish `api.run()` from
    /// `api.nested.run()` by direct range containment.
    ///
    /// Returns the tree node ids of the extracted member values.
    fn extract_js_object_literal_members(
        &mut self,
        object: SyntaxNode<'tree>,
        owner_id: &str,
    ) -> Vec<usize> {
        let mut extracted = Vec::new();
        self.node_stack.push(owner_id.to_string());
        for member in object.named_children(&mut object.walk()) {
            if member.kind() == "method_definition" {
                let Some(name_node) = child_by_field(member, "name") else {
                    continue;
                };
                let Some(name) = js_object_member_name(name_node, self.source) else {
                    continue;
                };
                self.extract_function(member, Some(name));
                extracted.push(member.id());
                continue;
            }
            if member.kind() != "pair" {
                continue;
            }
            let Some(value) = child_by_field(member, "value") else {
                continue;
            };
            if value.kind() == "call_expression" {
                // `key: Effect.fn("…")(function* () {…})` — see
                // `curried_wrapper_bound_name` (#1747).
                if let Some(function) = child_by_field(value, "arguments")
                    .and_then(|arguments| arguments.named_child(0))
                    && let Some(bound) = self.curried_wrapper_bound_name(function)
                {
                    self.extract_function(function, Some(bound));
                    extracted.push(function.id());
                }
                continue;
            }
            if !matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            ) {
                continue;
            }
            let Some(key) =
                child_by_field(member, "key").or_else(|| child_by_field(member, "name"))
            else {
                continue;
            };
            let Some(name) = js_object_member_name(key, self.source) else {
                continue;
            };
            self.extract_function(value, Some(name));
            extracted.push(value.id());
        }
        self.node_stack.pop();
        extracted
    }

    /// A declared constant's or variable's initializer: the store shapes whose
    /// members become function nodes of their own, then one walk of the rest
    /// under the declaration.
    ///
    /// The shapes, each extracted wherever it applies (upstream
    /// `extractVariable`): an exported store's inline actions, the object its
    /// initializer returns (`create((set, get) => ({ reset: () => set({}) }))`,
    /// middleware wrappers included, #647/#1862); RTK Query's endpoints
    /// (`createApi({ endpoints: (build) => ({ getPosts: build.query(…) }) })`);
    /// a Vue store's `actions`, `mutations` and `getters` written in its call
    /// (`defineStore({ actions: {…} })`, `createStore`, `new Vuex.Store`); and
    /// in a store file a declaration named `actions`, `mutations` or `getters`
    /// whose object none of the shapes before took. The members are qualified
    /// under the declaration (`useAuthStore::login`).
    ///
    /// The rest of the initializer runs when the store is built: the `create`
    /// or `defineStore` call, its wrappers, a store's `state` and options.
    /// Those calls stay the declaration's (#693), as they were before the
    /// members became nodes; upstream walks none of the initializer for these
    /// shapes and drops them. What became a node is skipped, so no member's
    /// calls are counted for the declaration as well.
    fn walk_declared_initializer(
        &mut self,
        value: SyntaxNode<'tree>,
        owner_id: &str,
        name: &str,
        is_exported: bool,
    ) {
        let mut extracted = Vec::new();
        let mut factory = None;
        let mut store_actions = false;
        if value.kind() == "call_expression" {
            if let Some(actions) = initializer_returned_object(value, 0)
                .filter(|actions| object_has_inline_functions(*actions))
                .filter(|_| is_exported || self.is_exported_later(name))
            {
                factory = nearest_function_ancestor(actions).map(|factory| factory.id());
                extracted.extend(self.extract_js_object_literal_members(actions, owner_id));
                store_actions = true;
            }
            if let Some(endpoints) = rtk_endpoints_object(value, self.source) {
                extracted.extend(self.extract_rtk_endpoints(endpoints, owner_id));
            }
        }
        if matches!(value.kind(), "call_expression" | "new_expression") {
            for collection in vue_store_collection_objects(value, self.source) {
                extracted.extend(self.extract_js_object_literal_members(collection, owner_id));
            }
        }
        if !store_actions && is_vue_store_collection_name(name) && self.looks_like_vue_store_file()
        {
            let object = match value.kind() {
                "object" | "object_expression" => Some(value),
                "call_expression" => initializer_returned_object(value, 0),
                _ => None,
            };
            if let Some(object) = object {
                extracted.extend(self.extract_js_object_literal_members(object, owner_id));
            }
        }
        let previous = (factory.is_some() || !extracted.is_empty()).then(|| {
            self.store_walk.replace(StoreWalk {
                factory,
                actions: extracted,
            })
        });
        self.node_stack.push(owner_id.to_string());
        self.visit_function_body(value);
        self.node_stack.pop();
        if let Some(previous) = previous {
            self.store_walk = previous;
        }
    }

    /// RTK Query's endpoints (upstream `extractRtkEndpoints`): each
    /// `getPosts: build.query({…})`, `build.mutation` or `build.infiniteQuery`
    /// of the object `endpoints` returns is a function node named by its key,
    /// under the api's declaration. One with a handler (`queryFn`, else
    /// `query`, else its first function member) spans the handler; one with
    /// none (`queryFn: makeQueryFn(url)`) spans the builder call, which is
    /// walked under it, with the call's first 80 UTF-16 code units for its
    /// signature. A key that names no static member (a computed `[key]`) makes
    /// none. Returns the tree node ids that became the endpoints.
    fn extract_rtk_endpoints(
        &mut self,
        endpoints: SyntaxNode<'tree>,
        owner_id: &str,
    ) -> Vec<usize> {
        let mut extracted = Vec::new();
        self.node_stack.push(owner_id.to_string());
        for member in endpoints.named_children(&mut endpoints.walk()) {
            if member.kind() != "pair" {
                continue;
            }
            let (Some(key), Some(call)) = (
                child_by_field(member, "key"),
                child_by_field(member, "value"),
            ) else {
                continue;
            };
            if call.kind() != "call_expression" {
                continue;
            }
            let Some(callee) = child_by_field(call, "function")
                .filter(|callee| callee.kind() == "member_expression")
            else {
                continue;
            };
            let method = child_by_field(callee, "property").unwrap_or(callee);
            if !matches!(
                node_text(method, self.source).as_str(),
                "query" | "mutation" | "infiniteQuery"
            ) {
                continue;
            }
            let Some(name) = js_object_member_name(key, self.source) else {
                continue;
            };
            if let Some(handler) = rtk_endpoint_handler(call, self.source) {
                self.extract_function(handler, Some(name));
                extracted.push(handler.id());
            } else if let Some(endpoint) = self.create_node(
                NodeKind::Function,
                &name,
                call,
                NodeExtra {
                    signature: Some(utf16_prefix(&node_text(call, self.source), 80)),
                    ..NodeExtra::default()
                },
            ) {
                self.node_stack.push(endpoint.id);
                self.visit_function_body(call);
                self.node_stack.pop();
                extracted.push(call.id());
            }
        }
        self.node_stack.pop();
        extracted
    }

    /// RTK Query's generated hooks (upstream `extractRtkHookBindings`): each
    /// shorthand binding of `export const { useGetPostsQuery, … } = api` whose
    /// name reads as one (`use`, a capital, and `Query` or `Mutation` at the
    /// end) is a function node over the binding, exported with its
    /// declaration, carrying [`RTK_GENERATED_HOOK_SIGNATURE`]. A renamed
    /// (`usePrefetch: prefetch`) or defaulted binding is none.
    fn extract_rtk_hook_bindings(&mut self, pattern: SyntaxNode<'tree>, is_exported: bool) {
        for binding in pattern.named_children(&mut pattern.walk()) {
            if binding.kind() != "shorthand_property_identifier_pattern" {
                continue;
            }
            let name = node_text(binding, self.source);
            if !is_rtk_hook_name(&name) {
                continue;
            }
            self.create_node(
                NodeKind::Function,
                &name,
                binding,
                NodeExtra {
                    signature: Some(RTK_GENERATED_HOOK_SIGNATURE.to_string()),
                    is_exported,
                    ..NodeExtra::default()
                },
            );
        }
    }

    /// A Vuex module's default export in a store file (upstream
    /// `extractStoreCollectionMethods`): `export default { namespaced: true,
    /// mutations: {…}, actions: {…} }`. The members of its `actions`,
    /// `mutations` and `getters` objects are function nodes of the file; the
    /// rest of the statement is walked as before, skipping them (upstream
    /// walks none of it). `false`, leaving the statement to the walk, when it
    /// exports no object, the file does not read like a store, or the object
    /// holds no such member.
    fn extract_store_module(&mut self, statement: SyntaxNode<'tree>) -> bool {
        if !matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) {
            return false;
        }
        let Some(object) = child_by_field(statement, "value")
            .filter(|value| matches!(value.kind(), "object" | "object_expression"))
        else {
            return false;
        };
        if !self.looks_like_vue_store_file() {
            return false;
        }
        let Some(owner_id) = self.node_stack.last().cloned() else {
            return false;
        };
        let mut collections = Vec::new();
        push_vue_store_collections(object, self.source, &mut collections);
        let mut extracted = Vec::new();
        for collection in collections {
            extracted.extend(self.extract_js_object_literal_members(collection, &owner_id));
        }
        if extracted.is_empty() {
            return false;
        }
        let previous = self.store_walk.replace(StoreWalk {
            factory: None,
            actions: extracted,
        });
        self.visit_named_children(statement);
        self.store_walk = previous;
        true
    }

    /// Whether the source reads like a Vue store (upstream
    /// `looksLikeVueStoreFile`): at least two different words of
    /// `defineStore`, `createStore`, `Vuex`, `mutations`, `actions`, `getters`
    /// and `namespaced` occur in it as whole ASCII words, comments and strings
    /// included. Computed once per walk; a component's script block is a walk
    /// of its own.
    fn looks_like_vue_store_file(&mut self) -> bool {
        if let Some(store) = self.vue_store_file {
            return store;
        }
        let store = reads_like_vue_store(self.source);
        self.vue_store_file = Some(store);
        store
    }

    /// Whether a named object literal in this file owns its function members
    /// (upstream #2363 `ownsObjectLiterals`): JavaScript and TypeScript, a
    /// component's script blocks included, but not a generated or minified
    /// script, named so (`*.min.js`) or not (a bundle, by its content), whose
    /// one-letter objects would become hundreds of nodes.
    fn owns_object_literals(&mut self) -> bool {
        if let Some(owns) = self.owns_objects {
            return owns;
        }
        let owns = matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        ) && !codegraph_core::file_class::is_generated_file(self.file_path)
            && !codegraph_core::generated_header::is_minified_content(self.file_path, self.source);
        self.owns_objects = Some(owns);
        owns
    }

    /// The function an owned literal's member becomes, named by its static
    /// key (upstream `ownedMemberFunction`): `load() {…}`, `load: () => {…}`,
    /// `load: function () {…}`, `load: function* () {…}`. `None` for every
    /// other member: a computed key, a value, a shorthand, a spread.
    fn owned_member_function(
        &self,
        member: SyntaxNode<'tree>,
    ) -> Option<(SyntaxNode<'tree>, String)> {
        let static_key =
            |key: SyntaxNode<'_>| matches!(key.kind(), "property_identifier" | "string" | "number");
        match member.kind() {
            "method_definition" => {
                let key = child_by_field(member, "name")?;
                static_key(key).then(|| (member, object_key_name(key, self.source)))
            }
            "pair" => {
                let key = child_by_field(member, "key")?;
                let value = child_by_field(member, "value")?;
                (static_key(key)
                    && matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    ))
                .then(|| (value, object_key_name(key, self.source)))
            }
            _ => None,
        }
    }

    /// `value` when it is an object literal that owns at least one function
    /// member (upstream `ownedObjectValue`).
    fn owned_object_value(
        &mut self,
        value: Option<SyntaxNode<'tree>>,
    ) -> Option<SyntaxNode<'tree>> {
        let value = value?;
        if !matches!(value.kind(), "object" | "object_expression") || !self.owns_object_literals() {
            return None;
        }
        value
            .named_children(&mut value.walk())
            .any(|member| self.owned_member_function(member).is_some())
            .then_some(value)
    }

    /// Extract an owned literal's members (upstream
    /// `extractOwnedObjectMembers`): each function member is a node of its
    /// own, qualified under the owner, which a literal on the global object
    /// holds at file scope (`global`). Every other member, a value, a computed
    /// key or a spread, runs where the literal is written and is walked there:
    /// under the owner for a module-scope declaration (`values_under_owner`:
    /// its initializer's calls are the constant's, #693), under the enclosing
    /// function for a local or an assignment. The literal's shorthand members
    /// (`{ load }`) go to the function-value capture the same way.
    fn extract_owned_object_members(
        &mut self,
        object: SyntaxNode<'tree>,
        owner_id: &str,
        values_under_owner: bool,
        global: bool,
    ) {
        let enclosing = self.node_stack.clone();
        let mut owner_stack: Vec<String> = if global {
            enclosing.iter().take(1).cloned().collect()
        } else {
            enclosing.clone()
        };
        owner_stack.push(owner_id.to_string());
        let value_stack = if values_under_owner {
            owner_stack.clone()
        } else {
            enclosing.clone()
        };
        self.node_stack = value_stack.clone();
        self.maybe_capture_fn_refs(object, object.kind());
        for member in object.named_children(&mut object.walk()) {
            if let Some((function, name)) = self.owned_member_function(member) {
                self.node_stack = owner_stack.clone();
                self.extract_function(function, Some(name));
            } else {
                self.node_stack = value_stack.clone();
                self.visit_function_body(member);
            }
        }
        self.node_stack = enclosing;
    }

    /// `const api = { load() {…} }` written in a function body or an IIFE
    /// (upstream `extractLocalObjectOwner`): the owner gets the node a
    /// module-scope declaration would, as a local no other scope reads by
    /// name, and its members are extracted under it. `false` when the
    /// declarator holds no owned literal, leaving it to the walk.
    fn extract_local_object_owner(&mut self, declarator: SyntaxNode<'tree>) -> bool {
        let Some(name_node) =
            child_by_field(declarator, "name").filter(|name| name.kind() == "identifier")
        else {
            return false;
        };
        let Some(object) = self.owned_object_value(child_by_field(declarator, "value")) else {
            return false;
        };
        let kind = if declarator
            .parent()
            .is_some_and(|declaration| self.spec.is_const(declaration))
        {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        let Some(owner) = self.create_node(
            kind,
            &node_text(name_node, self.source),
            declarator,
            NodeExtra {
                docstring: self.docstring_for(declarator),
                signature: value_signature(Some(object), self.source),
                local_value: true,
                ..NodeExtra::default()
            },
        ) else {
            return false;
        };
        self.extract_variable_type_annotation(declarator, &owner.id);
        self.extract_owned_object_members(object, &owner.id, false, false);
        true
    }

    /// `window.App = {…}`, `App.utils = {…}`, `dw_page = {…}`: an object
    /// literal assigned to a name owns its function members like a declared
    /// one (upstream `extractAssignedObjectOwner`). Assigned to a plain name,
    /// an implicit global or a binding declared elsewhere, it is qualified
    /// like a declaration; only at module level, as in a function it is a
    /// local being reassigned (a bundle's `e = {…}`). Hung on a path, the
    /// owner is named by the path's last link and qualified by the path as
    /// written, so its members read `window.App::init`: a property is reached
    /// through its object, not through the function that happened to assign
    /// it. A path on the global object is global wherever it is written, so
    /// the file holds it. CommonJS export objects and prototypes are no
    /// namespaces and are left alone; `false` for any assignment not handled.
    fn extract_assigned_object_owner(
        &mut self,
        assignment: SyntaxNode<'tree>,
        module_level: bool,
    ) -> bool {
        let Some(object) = self.owned_object_value(child_by_field(assignment, "right")) else {
            return false;
        };
        let Some(path) = self.object_owner_path(child_by_field(assignment, "left")) else {
            return false;
        };
        if path.len() == 1 && !module_level {
            return false;
        }
        let qualified_name = (path.len() > 1).then(|| path.join("."));
        let global = path.len() > 1 && matches!(path[0].as_str(), "window" | "globalThis");
        let saved = self.node_stack.clone();
        if global {
            self.node_stack.truncate(1);
        }
        let statement = assignment
            .parent()
            .filter(|parent| parent.kind() == "expression_statement")
            .unwrap_or(assignment);
        // `App.utils` is read as `App.utils`, never as a bare `utils`: only a
        // name the code reads by that name is a value-read target.
        let owner = self.create_node(
            NodeKind::Variable,
            path.last().map_or("", String::as_str),
            assignment,
            NodeExtra {
                docstring: self.docstring_for(statement),
                signature: value_signature(Some(object), self.source),
                qualified_name: qualified_name.clone(),
                local_value: !(path.len() == 1 || global),
                ..NodeExtra::default()
            },
        );
        self.node_stack = saved;
        let Some(owner) = owner else {
            return false;
        };
        if let Some(qualified_name) = qualified_name {
            self.object_path_owners
                .insert(owner.id.clone(), qualified_name);
        }
        self.extract_owned_object_members(object, &owner.id, false, global);
        true
    }

    /// The links of an assignment target written as plain names (upstream
    /// `objectOwnerPath`): `dw_page` → `[dw_page]`, `window.App` → `[window,
    /// App]`, `App.utils.dom` → `[App, utils, dom]`; `None` for anything else:
    /// `this.x`, a computed `a[k]`, a call, CommonJS's `module.exports` /
    /// `exports.x`, or a prototype.
    fn object_owner_path(&self, left: Option<SyntaxNode<'tree>>) -> Option<Vec<String>> {
        let mut path = Vec::new();
        let mut current = left?;
        while current.kind() == "member_expression" {
            let property = child_by_field(current, "property")?;
            if property.kind() != "property_identifier" {
                return None;
            }
            path.push(node_text(property, self.source));
            current = child_by_field(current, "object")?;
        }
        if current.kind() != "identifier" {
            return None;
        }
        let root = node_text(current, self.source);
        if matches!(root.as_str(), "module" | "exports")
            || path.iter().any(|link| link == "prototype")
        {
            return None;
        }
        path.push(root);
        path.reverse();
        Some(path)
    }

    /// A constant written in a type's scope that is a value of its own
    /// (#897): a Ruby `CONST = …` in a class or module body, and a Pascal
    /// class `const`.
    fn is_type_scope_constant(&self, node: SyntaxNode<'tree>) -> bool {
        match self.spec.language() {
            Language::Ruby => is_ruby_constant_assignment(node),
            Language::Pascal => node.kind() == "declConst",
            _ => false,
        }
    }

    /// Rust `const X: T = …` and `static X: T = …` (upstream's generic
    /// variable path, which names them `variable`). The initializer is code
    /// the item runs, walked with it on the stack (upstream #1802): `const
    /// N: usize = compute()` calls `compute` from `N`, and `static REGISTRY:
    /// Lazy<T> = Lazy::new(|| build())` calls `build` from `REGISTRY`.
    /// Returns the initializer walked, which captured its own function
    /// values, for the declaration's scan to skip (#2743); a `static`'s own
    /// value (`static CB: fn() = handler`) is still the scan's, read from
    /// the item.
    fn extract_rust_value_item(&mut self, node: SyntaxNode<'tree>) -> Vec<usize> {
        let mut walked = Vec::new();
        if !matches!(node.kind(), "const_item" | "static_item") {
            return walked;
        }
        let Some(name_node) = child_by_field(node, "name") else {
            return walked;
        };
        let value = child_by_field(node, "value");
        let declared = self.create_node(
            NodeKind::Variable,
            &node_text(name_node, self.source),
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                signature: value_signature(value, self.source),
                is_exported: self.spec.is_exported(node, self.source),
                ..NodeExtra::default()
            },
        );
        if let (Some(declared), Some(value)) = (declared, value) {
            self.node_stack.push(declared.id);
            self.visit_function_body(value);
            self.node_stack.pop();
            walked.push(value.id());
        }
        walked
    }

    /// #897 — a Ruby constant assignment (`MAX = 3`), at the top level or in a
    /// class or module; its left side is a `constant`.
    fn extract_ruby_constant(&mut self, node: SyntaxNode<'tree>) {
        if !is_ruby_constant_assignment(node) {
            return;
        }
        let Some(left) = child_by_field(node, "left").or_else(|| node.named_child(0)) else {
            return;
        };
        self.create_node(
            NodeKind::Variable,
            &node_text(left, self.source),
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                signature: value_signature(
                    child_by_field(node, "right").or_else(|| node.named_child(1)),
                    self.source,
                ),
                ..NodeExtra::default()
            },
        );
    }

    /// #897 — C file-scope values: each declarator of a `declaration` that is
    /// initialized, a pointer or an array; `const` makes it a constant. A bare
    /// identifier declarator is skipped: a prototype led by an unknown macro
    /// (`CURL_EXTERN CURLcode f(int);`) misparses as one named by its return
    /// type. A function declarator is a prototype.
    fn extract_c_globals(&mut self, node: SyntaxNode<'tree>) {
        if node.kind() != "declaration" || has_c_function_ancestor(node) {
            return;
        }
        let is_const = node.named_children(&mut node.walk()).any(|child| {
            child.kind() == "type_qualifier" && node_text(child, self.source) == "const"
        });
        let kind = if is_const {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        let docstring = self.docstring_for(node);
        let is_exported = self.spec.is_exported(node, self.source);
        for child in node.named_children(&mut node.walk()) {
            if !matches!(
                child.kind(),
                "init_declarator" | "pointer_declarator" | "array_declarator"
            ) {
                continue;
            }
            let Some(name_node) = crate::lang::c_declarator_identifier(Some(child)) else {
                continue;
            };
            let value = (child.kind() == "init_declarator")
                .then(|| child_by_field(child, "value"))
                .flatten();
            self.create_node(
                kind,
                &node_text(name_node, self.source),
                child,
                NodeExtra {
                    docstring: docstring.clone(),
                    signature: value_signature(value, self.source),
                    is_exported,
                    ..NodeExtra::default()
                },
            );
        }
    }

    /// #897 — a Swift top-level stored property: `let` a constant, `var` a
    /// variable. A computed one is none.
    fn extract_swift_global(&mut self, node: SyntaxNode<'tree>) {
        if node.kind() != "property_declaration" {
            return;
        }
        let Some((name, is_let)) = swift_stored_property(node, self.source) else {
            return;
        };
        let kind = if is_let {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                is_exported: self.spec.is_exported(node, self.source),
                ..NodeExtra::default()
            },
        );
    }

    /// #897 — a Kotlin property is a node by where it is declared: at the top
    /// level or in an `object` / companion object a shared value (`val` a
    /// constant, `var` a variable), in a class a field. Its declared type is
    /// a reference from it (W2-03d, KEEP-RUST: upstream reads no property
    /// type), and its initializer, `by` delegate and accessors are code it
    /// runs, walked with it on the stack (upstream #1802). A local (one in
    /// an `init` block) and a destructuring declaration mint no node, but
    /// their initializers are still code: the enclosing scope's.
    fn visit_kotlin_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        // `object : Api.Listener { … }`: an anonymous class, as Java's `new
        // Api.Listener() { … }` is (upstream #3051).
        if node.kind() == "object_literal" {
            return self.extract_kotlin_object_literal(node, false);
        }
        if node.kind() != "property_declaration" {
            return false;
        }
        let declared = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "variable_declaration")
            .and_then(|declaration| {
                declaration
                    .named_children(&mut declaration.walk())
                    .find(|child| child.kind() == "identifier")
                    .map(|name_node| (declaration, name_node))
            });
        let (Some((declaration, name_node)), Some(scope)) = (declared, kotlin_property_scope(node))
        else {
            for initializer in kotlin_property_initializers(node) {
                self.visit_function_body(initializer);
            }
            return true;
        };
        let is_val = node
            .children(&mut node.walk())
            .any(|child| child.kind() == "val");
        let kind = match (scope, is_val) {
            (KotlinPropertyScope::Instance, _) => NodeKind::Field,
            (KotlinPropertyScope::Shared, true) => NodeKind::Constant,
            (KotlinPropertyScope::Shared, false) => NodeKind::Variable,
        };
        if let Some(property) = self.create_node(
            kind,
            &node_text(name_node, self.source),
            node,
            NodeExtra {
                docstring: self.docstring_for(node),
                visibility: self.spec.get_visibility(node),
                ..NodeExtra::default()
            },
        ) {
            // The type is written inside the declaration; an extension
            // property's receiver comes before it and is not its type.
            self.kotlin_types_among_children(declaration, &property.id);
            self.node_stack.push(property.id);
            for initializer in kotlin_property_initializers(node) {
                self.visit_function_body(initializer);
            }
            self.node_stack.pop();
        }
        true
    }

    /// #897 — a Dart `static_final_declaration` is exactly a top-level or class
    /// `static` `const`/`final`, the shared constant; an instance field or a
    /// local is another node kind. Its children stay visited, as before.
    fn visit_dart_node(&mut self, node: SyntaxNode<'tree>) -> bool {
        match node.kind() {
            "static_final_declaration" => self.extract_dart_constant(node),
            // A field's declared type is its class's, and a top-level
            // variable's the file's: neither declaration mints a node of its
            // own (upstream #2360). Each initializer is walked as its entry
            // is reached, below.
            "declaration" | "top_level_variable_declaration"
                if node.kind() == "top_level_variable_declaration"
                    || crate::lang::is_dart_field_declaration(node) =>
            {
                if let Some(owner_id) = self.node_stack.last().cloned() {
                    for child in node.named_children(&mut node.walk()) {
                        if !matches!(
                            child.kind(),
                            "initialized_identifier_list" | "static_final_declaration_list"
                        ) {
                            self.push_dart_type_refs(child, &owner_id);
                        }
                    }
                }
                false
            }
            // A field's initializer, or a top-level variable's, is code its
            // class or the file runs, walked as a body is (upstream #2367).
            "initialized_identifier" if crate::lang::is_dart_field_or_top_level_entry(node) => {
                self.visit_function_body(node);
                true
            }
            _ => false,
        }
    }

    /// A Dart `final` / `const` declaration: a constant, whose initializer is
    /// code it runs (upstream #2367) — riverpod's `final repoProvider =
    /// Provider((ref) => Repository(ref.watch(dioProvider)));` calls
    /// `Provider`, `Repository` and `ref.watch` — walked as a body for it:
    /// calls, instantiations, static and member reads, the types it names
    /// (`Family<Report?, String>()`, #2360), closures and function values.
    fn extract_dart_constant(&mut self, node: SyntaxNode<'tree>) -> bool {
        let Some(name_node) = child_by_field(node, "name") else {
            return false;
        };
        let Some(constant) = self.create_node(
            NodeKind::Constant,
            &node_text(name_node, self.source),
            node,
            NodeExtra {
                signature: value_signature(child_by_field(node, "value"), self.source),
                ..NodeExtra::default()
            },
        ) else {
            return false;
        };
        self.node_stack.push(constant.id);
        self.visit_function_body(node);
        self.node_stack.pop();
        true
    }

    /// A Dart 3.13 primary constructor in a class or enum header, `class
    /// Point(final Offset origin, {Size? size})` (upstream #3406): the types
    /// its parameters name are the type's, as a field's declared type is,
    /// since a `final` or `var` parameter declares one.
    fn extract_dart_primary_ctor_refs(&mut self, node: SyntaxNode<'tree>, owner_id: &str) {
        if self.spec.language() != Language::Dart {
            return;
        }
        if let Some(parameters) = crate::lang::dart_primary_constructor(node)
            .and_then(|ctor| child_by_field(ctor, "parameters"))
        {
            self.push_dart_type_refs(parameters, owner_id);
        }
    }

    /// A named Dart 3.13 primary constructor, `class Point.origin(final int
    /// x)` (upstream #3406), is the type's named constructor, as
    /// `Point.origin(…)` in its body would be: a method named `origin` that
    /// returns the type, which a call `Point.origin(…)` links. An unnamed
    /// one, like `Point()`, mints no node. An extension type's named
    /// representation, `extension type const Meters.of(final double value)`,
    /// is one too: its node spans `.of(final double value)`, as a class's
    /// spans `.origin(final int x)`, where the resolver reads it as a
    /// constructor.
    fn extract_dart_named_primary_ctor(&mut self, node: SyntaxNode<'tree>, type_name: &str) {
        if self.spec.language() != Language::Dart {
            return;
        }
        let mut end = None;
        let (name, ctor, parameters) =
            if let Some(name) = crate::lang::dart_extension_type_constructor_name(node) {
                let Some(representation) = child_by_field(node, "representation") else {
                    return;
                };
                let end_at = crate::engine::clamped_end_position(representation, self.source);
                end = Some((end_at.row as i64 + 1, end_at.column as i64));
                let dot = name.prev_sibling().filter(|dot| dot.kind() == ".");
                (name, dot.unwrap_or(name), Some(representation))
            } else {
                let Some(ctor) = crate::lang::dart_primary_constructor(node) else {
                    return;
                };
                let Some(name) =
                    child_by_field(ctor, "name").filter(|name| name.kind() == "identifier")
                else {
                    return;
                };
                (name, ctor, child_by_field(ctor, "parameters"))
            };
        let signature = parameters
            .map(|parameters| node_text(parameters, self.source).trim().to_string())
            .filter(|signature| !signature.is_empty());
        self.create_node(
            NodeKind::Method,
            &node_text(name, self.source),
            ctor,
            NodeExtra {
                signature,
                visibility: Some("public".to_string()),
                return_type: Some(type_name.to_string()),
                end,
                ..NodeExtra::default()
            },
        );
    }

    /// A `references` ref from the typedef `node` for every type its aliased
    /// type names (upstream #2763 `pushDartTypeAliasRefs`): a function
    /// type's return and parameter types, generic arguments, record fields,
    /// a type parameter's bound, and the legacy form's return and parameter
    /// types, each on the type's name. A type parameter, the typedef's own or
    /// a generic function type's (`T Function<T>(T a)`), means that parameter
    /// and no type of the project's, unless written through an import prefix
    /// (`p.T`); the typedef's name and annotations are not its type. One walk
    /// of the declaration, with the type parameters in scope counted as it
    /// enters and leaves the nodes declaring them.
    fn push_dart_type_alias_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        enum Step<'t> {
            Enter(SyntaxNode<'t>),
            Leave(Vec<String>),
        }
        let name = crate::lang::dart_type_alias_name(node).map(|name| name.id());
        let mut scope: HashMap<String, usize> = HashMap::new();
        let declared = |node: SyntaxNode<'tree>, source: &str| -> Vec<String> {
            node.named_children(&mut node.walk())
                .filter(|child| child.kind() == "type_parameters")
                .flat_map(|parameters| {
                    parameters
                        .named_children(&mut parameters.walk())
                        .filter(|parameter| parameter.kind() == "type_parameter")
                        .filter_map(|parameter| {
                            parameter
                                .named_children(&mut parameter.walk())
                                .find(|child| child.kind() == "type_identifier")
                                .map(|id| node_text(id, source))
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let own = declared(node, self.source);
        for parameter in &own {
            *scope.entry(parameter.clone()).or_default() += 1;
        }
        let mut stack: Vec<Step<'tree>> = node
            .named_children(&mut node.walk())
            .filter(|child| child.kind() != "annotation" && Some(child.id()) != name)
            .map(Step::Enter)
            .collect();
        stack.reverse();
        while let Some(step) = stack.pop() {
            let current = match step {
                Step::Enter(current) => current,
                Step::Leave(parameters) => {
                    for parameter in parameters {
                        if let Some(count) = scope.get_mut(&parameter) {
                            *count -= 1;
                            if *count == 0 {
                                scope.remove(&parameter);
                            }
                        }
                    }
                    continue;
                }
            };
            if current.kind() == "type_identifier" {
                let text = node_text(current, self.source);
                let parameter = scope.contains_key(&text)
                    && current
                        .prev_sibling()
                        .is_none_or(|before| before.kind() != ".");
                if !parameter && self.is_dart_type_name(current) {
                    self.push_ref(from_node_id, &text, EdgeKind::References, current);
                }
                continue;
            }
            let parameters = declared(current, self.source);
            for parameter in &parameters {
                *scope.entry(parameter.clone()).or_default() += 1;
            }
            stack.push(Step::Leave(parameters));
            let start = stack.len();
            stack.extend(current.named_children(&mut current.walk()).map(Step::Enter));
            stack[start..].reverse();
        }
    }

    /// A `references` ref from `from_node_id` for every type named inside
    /// `node` that names one (upstream #2327 `pushDartTypeRefs`).
    fn push_dart_type_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        if node.kind() == "type_identifier" {
            if self.is_dart_type_name(node) {
                let name = node_text(node, self.source);
                self.push_ref(from_node_id, &name, EdgeKind::References, node);
            }
            return;
        }
        for child in node.named_children(&mut node.walk()) {
            self.push_dart_type_refs(child, from_node_id);
        }
    }

    /// Whether a Dart `type_identifier` names a type a reference should point
    /// at (upstream `isDartTypeName`): Dart writes types UpperCamel (`_Private`
    /// and `$Generated` too), so a lowercase one is a built-in (`num`,
    /// `dynamic`). Two more are no type of their own: the import prefix of
    /// `p.Foo`, and the class a constructor call names, which the call links
    /// (in this grammar, the first `type` of a `new` / `const` call, and the
    /// `type`s of a named constructor's `constructor_invocation`).
    fn is_dart_type_name(&self, node: SyntaxNode<'tree>) -> bool {
        let text = node_text(node, self.source);
        if !crate::lang::dart_writes_a_type(&text) || is_builtin_type(&text) {
            return false;
        }
        if node.next_sibling().is_some_and(|next| next.kind() == ".") {
            return false;
        }
        if crate::lang::is_dart_invoked_named_constructor_type(node) {
            return false;
        }
        let Some(ty) = node.parent().filter(|parent| parent.kind() == "type") else {
            return true;
        };
        !ty.parent().is_some_and(|call| {
            matches!(call.kind(), "new_expression" | "const_object_expression")
                && child_by_field(call, "type").is_some_and(|first| first.id() == ty.id())
        })
    }

    /// What a Dart body names beside its calls (upstream #2360): a member read
    /// `x.area`, and a type — a local's declared type, a generic argument
    /// (`Future<Report?>.value(null)`), a cast, a type test, a catch clause.
    fn extract_dart_body_refs(&mut self, node: SyntaxNode<'tree>) {
        let Some(owner_id) = self.node_stack.last().cloned() else {
            return;
        };
        match node.kind() {
            "member_expression" | "null_aware_member_expression" => {
                self.extract_dart_member_read(node, &owner_id);
            }
            "type_identifier" if self.is_dart_type_name(node) => {
                let name = node_text(node, self.source);
                self.push_ref(&owner_id, &name, EdgeKind::References, node);
            }
            _ => {}
        }
    }

    /// A Dart member read — `x.area`, `s?.label`, `Config.instance` — as the
    /// ref `<receiver>.<member>`, positioned on the member's name (upstream
    /// #2338 `dartMemberRead`). Reading a getter runs it, so the resolver links
    /// the read to a getter, as a call, and to nothing else. The receiver must
    /// be a plain name, the one shape whose type the resolver can look up
    /// (past an arrow the grammar ended in front of it, [`crate::lang::dart_arrow_tail`]);
    /// a member that is called (`x.grow()`) is the call's, and an assignment's
    /// target is no `member_expression` here.
    fn extract_dart_member_read(&mut self, node: SyntaxNode<'tree>, owner_id: &str) {
        let callee = match node.parent() {
            Some(parent) if parent.kind() == "instantiation_expression" => parent,
            _ => node,
        };
        if self.is_callee_of_call(callee) {
            return;
        }
        let Some(member) = child_by_field(node, "property").filter(|m| m.kind() == "identifier")
        else {
            return;
        };
        let Some(receiver) = child_by_field(node, "object").map(crate::lang::dart_arrow_tail)
        else {
            return;
        };
        if receiver.kind() != "identifier" {
            return;
        }
        let name = format!(
            "{}.{}",
            node_text(receiver, self.source),
            node_text(member, self.source)
        );
        self.push_ref(owner_id, &name, EdgeKind::References, member);
    }

    /// A Pascal unit or class `const` (upstream `extractPascalConst`). A
    /// routine's own `const` section is local to it.
    fn extract_pascal_constant(&mut self, node: SyntaxNode<'tree>) {
        if node.kind() != "declConst" {
            return;
        }
        let mut ancestor = node.parent();
        while let Some(current) = ancestor {
            if current.kind() == "defProc" {
                return;
            }
            ancestor = current.parent();
        }
        let Some(name_node) = child_by_field(node, "name") else {
            return;
        };
        let signature = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "defaultValue")
            .map(|value| node_text(value, self.source));
        self.create_node(
            NodeKind::Constant,
            &node_text(name_node, self.source),
            node,
            NodeExtra {
                signature,
                ..NodeExtra::default()
            },
        );
    }

    /// A Python assignment the walk reaches outside a class or function
    /// body: one to a single name (`app = FastAPI()`, `registry: Registry =
    /// Registry()`) is a variable of that name, signed with its value's text.
    /// The value is walked under it, so what a module builds at import time
    /// (`ENGINE = create_engine(url)`, `handler = lambda: run()`) is that
    /// name's (upstream #693). Any other target (a tuple, an attribute, a
    /// subscript) mints nothing, and its value is walked under the scope
    /// around it, the file. Returns the value walked under a node: it
    /// captured its own function values, so the declaration's scan skips it,
    /// as the file would otherwise keep a second reference to each function
    /// from the same spot (upstream #2743 for Python).
    fn extract_python_assignment(&mut self, node: SyntaxNode<'tree>) -> Vec<usize> {
        let right = child_by_field(node, "right");
        let created = child_by_field(node, "left")
            .or_else(|| node.named_child(0))
            .filter(|left| left.kind() == "identifier")
            .and_then(|left| {
                let name = node_text(left, self.source);
                self.create_node(
                    NodeKind::Variable,
                    &name,
                    node,
                    NodeExtra {
                        signature: value_signature(right, self.source),
                        ..NodeExtra::default()
                    },
                )
            });
        let Some(right) = right else {
            return Vec::new();
        };
        let Some(created) = created else {
            self.visit_function_body(right);
            return Vec::new();
        };
        self.node_stack.push(created.id.clone());
        self.visit_function_body(right);
        self.node_stack.pop();
        vec![right.id()]
    }

    /// A Go `var` or `const` declaration (upstream `extractVariable`'s Go
    /// branch). Each spec, a `var ( … )` group's inside its `var_spec_list`
    /// (#2682), is a node named by its first identifier and spanning the
    /// spec, with its own doc comment or else the declaration's (#2680), and
    /// the text of its last child, cut in UTF-16 units as upstream cuts it
    /// ([`utf16_value_signature`]), as the signature. Its initializer is walked
    /// under it, so what a package-level `var c = pkg.New()` or `var Cmd =
    /// &Command{RunE: func(…) {…}}` calls, builds and passes is that
    /// variable's (#693). A `:=` reaches here only through error recovery
    /// and declares a variable per name, unwalked. Returns the initializers
    /// walked under a node: they captured their own function values, so the
    /// declaration's scan skips them, as the file would otherwise keep a
    /// second reference to each function from the same spot (#2743).
    fn extract_go_variable(&mut self, node: SyntaxNode<'tree>) -> Vec<usize> {
        let kind = if node.kind() == "const_declaration" {
            NodeKind::Constant
        } else {
            NodeKind::Variable
        };
        let docstring = self.docstring_for(node);
        let mut specs = Vec::new();
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "var_spec_list" {
                specs.extend(child.named_children(&mut child.walk()));
            } else {
                specs.push(child);
            }
        }
        let mut walked = Vec::new();
        for spec in specs {
            if !matches!(spec.kind(), "var_spec" | "const_spec") {
                continue;
            }
            let mut created = None;
            if let Some(name) = spec
                .named_child(0)
                .filter(|name| name.kind() == "identifier")
            {
                let count = spec.named_child_count();
                let last = (count > 1)
                    .then(|| spec.named_child(count as u32 - 1))
                    .flatten();
                created = self.create_node(
                    kind,
                    &node_text(name, self.source),
                    spec,
                    NodeExtra {
                        docstring: self.docstring_for(spec).or_else(|| docstring.clone()),
                        // Exported by its own name's case, read from the
                        // spec: the declaration around it has no name
                        // (upstream #3043).
                        is_exported: self.spec.is_exported(spec, self.source),
                        signature: utf16_value_signature(last, self.source),
                        ..NodeExtra::default()
                    },
                );
            }
            if let Some(value) = child_by_field(spec, "value") {
                if let Some(created) = &created {
                    self.node_stack.push(created.id.clone());
                }
                self.visit_function_body(value);
                if created.is_some() {
                    self.node_stack.pop();
                    walked.push(value.id());
                }
            }
        }
        if node.kind() == "short_var_declaration"
            && let Some(left) = child_by_field(node, "left")
        {
            let names: Vec<SyntaxNode<'tree>> = if left.kind() == "expression_list" {
                left.named_children(&mut left.walk())
                    .filter(|name| name.kind() == "identifier")
                    .collect()
            } else {
                vec![left]
            };
            let signature = utf16_value_signature(child_by_field(node, "right"), self.source);
            for name in names {
                self.create_node(
                    NodeKind::Variable,
                    &node_text(name, self.source),
                    node,
                    NodeExtra {
                        docstring: docstring.clone(),
                        signature: signature.clone(),
                        ..NodeExtra::default()
                    },
                );
            }
        }
        walked
    }

    fn extract_lua_variable(&mut self, node: SyntaxNode<'tree>) {
        let assignment = if node.kind() == "variable_declaration" {
            node.named_children(&mut node.walk())
                .find(|child| child.kind() == "assignment_statement")
                .unwrap_or(node)
        } else {
            node
        };
        let variable_list = assignment
            .named_children(&mut assignment.walk())
            .find(|child| child.kind() == "variable_list");
        let expression_list = assignment
            .named_children(&mut assignment.walk())
            .find(|child| child.kind() == "expression_list");
        let targets: Vec<_> = variable_list
            .map(|list| list.named_children(&mut list.walk()).collect())
            .unwrap_or_default();
        let values: Vec<_> = expression_list
            .map(|list| list.named_children(&mut list.walk()).collect())
            .unwrap_or_default();
        let docstring = self.docstring_for(node);

        for (index, target_node) in targets.into_iter().enumerate() {
            let Some((name, receiver, full_name)) = self.lua_assignment_target(target_node) else {
                continue;
            };
            let value = values.get(index).copied();
            if let Some(value) = value {
                if value.kind() == "function_definition" {
                    self.extract_lua_function_value(value, name, receiver, docstring.clone());
                    continue;
                }
                if value.kind() == "table_constructor" {
                    self.extract_lua_table_functions(value, full_name);
                }
            }

            // Member assignments update a table rather than declaring a
            // standalone variable. Function-valued members were handled above.
            if receiver.is_some() || node.kind() == "assignment_statement" || name == "require" {
                continue;
            }

            let signature = value_signature(value, self.source);
            self.create_node(
                NodeKind::Variable,
                &name,
                target_node,
                NodeExtra {
                    docstring: docstring.clone(),
                    signature,
                    is_exported: false,
                    ..NodeExtra::default()
                },
            );
        }
    }

    fn lua_assignment_target(
        &self,
        node: SyntaxNode<'tree>,
    ) -> Option<(String, Option<String>, String)> {
        if node.kind() == "identifier" {
            let name = node_text(node, self.source).trim().to_string();
            return (!name.is_empty()).then(|| (name.clone(), None, name));
        }
        if !matches!(
            node.kind(),
            "dot_index_expression" | "method_index_expression" | "bracket_index_expression"
        ) {
            return None;
        }
        let table = child_by_field(node, "table")?;
        let field = child_by_field(node, "field").or_else(|| child_by_field(node, "method"))?;
        let receiver = node_text(table, self.source).trim().to_string();
        let name = self.lua_static_field_name(field, node.kind() == "bracket_index_expression");
        if receiver.is_empty() || name.is_empty() {
            return None;
        }
        let full_name = format!("{receiver}.{name}");
        Some((name, Some(receiver), full_name))
    }

    fn lua_static_field_name(&self, node: SyntaxNode<'tree>, bracketed: bool) -> String {
        if node.kind() == "identifier" {
            return if bracketed {
                String::new()
            } else {
                node_text(node, self.source).trim().to_string()
            };
        }
        if node.kind() == "string" {
            if let Some(content) = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "string_content")
            {
                return node_text(content, self.source).trim().to_string();
            }
        }
        String::new()
    }

    fn extract_lua_function_value(
        &mut self,
        node: SyntaxNode<'tree>,
        name: String,
        receiver: Option<String>,
        docstring: Option<String>,
    ) {
        let (kind, qualified_name) = match receiver {
            Some(receiver) => (
                NodeKind::Method,
                Some(self.compose_receiver_qualified_name(&receiver, &name)),
            ),
            None => (NodeKind::Function, None),
        };
        let callable = self.create_node(
            kind,
            &name,
            node,
            NodeExtra {
                docstring,
                signature: self.spec.get_signature(node, self.signature_source()),
                qualified_name,
                is_exported: false,
                ..NodeExtra::default()
            },
        );
        let Some(callable) = callable else { return };
        self.node_stack.push(callable.id);
        if let Some(body) = child_by_field(node, self.spec.body_field()) {
            self.visit_function_body(body);
        }
        self.node_stack.pop();
    }

    fn extract_lua_table_functions(&mut self, table: SyntaxNode<'tree>, receiver: String) {
        let fields: Vec<_> = table.named_children(&mut table.walk()).collect();
        for field in fields {
            if field.kind() != "field" {
                continue;
            }
            let Some(name_node) = child_by_field(field, "name") else {
                continue;
            };
            let Some(value) = child_by_field(field, "value") else {
                continue;
            };
            let bracketed = node_text(field, self.source).trim_start().starts_with('[');
            let name = self.lua_static_field_name(name_node, bracketed);
            if name.is_empty() {
                continue;
            }
            if value.kind() == "function_definition" {
                self.extract_lua_function_value(value, name, Some(receiver.clone()), None);
            } else if value.kind() == "table_constructor" {
                self.extract_lua_table_functions(value, format!("{receiver}.{name}"));
            }
        }
    }

    /// A `property` node for `node`, with its type annotations; returns its
    /// id.
    fn extract_property(&mut self, node: SyntaxNode<'tree>) -> Option<String> {
        let name = self
            .spec
            .extract_property_name(node, self.source)
            .unwrap_or_else(|| self.extract_name(node));
        let signature = property_or_field_signature(node, &name, self.source);
        let prop_node = self.create_node(
            NodeKind::Property,
            &name,
            node,
            NodeExtra {
                signature,
                visibility: self.spec.get_visibility(node),
                is_static: self.spec.is_static(node, self.source),
                ..NodeExtra::default()
            },
        )?;
        self.extract_type_annotations(node, &prop_node.id);
        Some(prop_node.id)
    }

    /// A TS/JS class field that holds no function: a property whose
    /// initializer is code it runs (upstream's class property branch,
    /// #1802): `history = createHistory()` calls `createHistory` from the
    /// property, and `static handlers = { click: onClick }` references
    /// `onClick` from it. The rest of the field (its decorators, a computed
    /// name) is scanned for function values from the class; the scan skips
    /// the initializer, which captured its own (#2743).
    fn extract_ts_js_class_property(&mut self, node: SyntaxNode<'tree>) {
        let property = self.extract_property(node);
        let mut walked = Vec::new();
        if let (Some(property), Some(value)) = (property, child_by_field(node, "value")) {
            self.node_stack.push(property);
            self.visit_function_body(value);
            self.node_stack.pop();
            walked.push(value.id());
        }
        self.scan_fn_ref_subtree(node, 0, &walked);
    }

    /// The parts of a property declaration that run code, for the body
    /// walker (upstream `propertyBodies`, #2345 and #2348): each C#
    /// accessor's body (`get { … }`, `set => …`) and the property's `value`,
    /// an expression body's `=> …` or an `= initializer`. Its attributes are
    /// not walked. Other languages have none here (upstream also walks a
    /// VB.NET property's whole declaration; this port does not extract
    /// VB.NET).
    fn property_bodies(&self, node: SyntaxNode<'tree>) -> Vec<SyntaxNode<'tree>> {
        if self.spec.language() != Language::CSharp {
            return Vec::new();
        }
        let mut bodies = Vec::new();
        if let Some(accessors) = child_by_field(node, "accessors") {
            for accessor in accessors.named_children(&mut accessors.walk()) {
                if accessor.kind() == "accessor_declaration"
                    && let Some(body) = child_by_field(accessor, "body")
                {
                    bodies.push(body);
                }
            }
        }
        if let Some(value) = child_by_field(node, "value") {
            bodies.push(value);
        }
        bodies
    }

    /// A C# target-typed `new()` names no type, which is why
    /// [`INSTANTIATION_KINDS`] leaves `implicit_object_creation_expression`
    /// out. As a field's or property's initializer, though, it constructs the
    /// declared type: `private readonly List<Foo> _items = new();`
    /// instantiates `List`, as `new List<Foo>()` does (upstream
    /// `extractTargetTypedNew`, #2348). Emitted from the node-stack top, the
    /// member.
    fn extract_target_typed_new(
        &mut self,
        value: Option<SyntaxNode<'tree>>,
        declared_type: Option<SyntaxNode<'tree>>,
    ) {
        if self.spec.language() != Language::CSharp {
            return;
        }
        let Some(value) =
            value.filter(|value| value.kind() == "implicit_object_creation_expression")
        else {
            return;
        };
        let Some(class_name) =
            declared_type.and_then(|declared| csharp_class_type_name(declared, self.source))
        else {
            return;
        };
        let Some(from_node_id) = self.node_stack.last().cloned() else {
            return;
        };
        self.push_ref(&from_node_id, &class_name, EdgeKind::Instantiates, value);
    }

    /// Swift computed property (`b3f59c7`): a `property_declaration` whose body
    /// is a `computed_property` (SwiftUI `var body: some View { ... }`, or an
    /// explicit `{ get { } set { } }`) becomes its own `property` node, with the
    /// getter routed through the function-body walk so its calls attribute to
    /// the property and getter-local `let`/`var` are NOT mis-noded as fields.
    /// Stored properties never reach here (they have no `computed_property`).
    fn extract_swift_computed_property(
        &mut self,
        node: SyntaxNode<'tree>,
        computed: SyntaxNode<'tree>,
    ) {
        let name = self
            .spec
            .extract_property_name(node, self.source)
            .unwrap_or_else(|| self.extract_name(node));
        let signature = property_or_field_signature(node, &name, self.source);
        let Some(prop_node) = self.create_node(
            NodeKind::Property,
            &name,
            node,
            NodeExtra {
                signature,
                visibility: self.spec.get_visibility(node),
                is_static: self.spec.is_static(node, self.source),
                ..NodeExtra::default()
            },
        ) else {
            return;
        };
        self.extract_type_annotations(node, &prop_node.id);
        self.extract_decorators_for(node, &prop_node.id);
        self.node_stack.push(prop_node.id);
        self.visit_function_body(computed);
        self.node_stack.pop();
    }

    /// Swift protocol property requirement (`b3f59c7`): `var x: T { get }` in a
    /// protocol body is a `protocol_property_declaration` (a distinct grammar
    /// node), surfaced as a `property` node. There is no getter body to walk.
    fn extract_swift_protocol_property(&mut self, node: SyntaxNode<'tree>) {
        let name =
            swift_property_identifier(node, self.source).unwrap_or_else(|| self.extract_name(node));
        let signature = property_or_field_signature(node, &name, self.source);
        if let Some(prop_node) = self.create_node(
            NodeKind::Property,
            &name,
            node,
            NodeExtra {
                signature,
                visibility: self.spec.get_visibility(node),
                is_static: self.spec.is_static(node, self.source),
                ..NodeExtra::default()
            },
        ) {
            self.extract_type_annotations(node, &prop_node.id);
        }
    }

    /// A node per declarator of a class field declaration. Returns the C#
    /// declarators and the Java initializers it walked, for the
    /// function-as-value scan to skip.
    fn extract_field(&mut self, node: SyntaxNode<'tree>) -> Vec<usize> {
        let mut walked = Vec::new();
        let declarators = field_declarators(node).collect::<Vec<_>>();
        if declarators.is_empty() && self.spec.language() == Language::Solidity {
            // #1170 — Solidity `state_variable_declaration` / `struct_member` /
            // `event_definition` / `error_declaration` carry the name in a DIRECT
            // `name` field, not a `variable_declarator`, so `field_declarators`
            // finds nothing. Emit one Field from the `name` field.
            if let Some(name_node) = child_by_field(node, "name") {
                let name = node_text(name_node, self.source);
                let signature = property_or_field_signature(node, &name, self.source);
                if let Some(field_node) = self.create_node(
                    NodeKind::Field,
                    &name,
                    node,
                    NodeExtra {
                        signature,
                        visibility: self.spec.get_visibility(node),
                        ..NodeExtra::default()
                    },
                ) {
                    self.extract_type_annotations(node, &field_node.id);
                }
            }
            return walked;
        }
        if declarators.is_empty() && self.spec.language() == Language::Php {
            // A property's name nests as `property_element → variable_name →
            // name` (upstream `extractField`). Its declared type is a
            // reference from the field (W2-03d, KEEP-RUST: upstream's branch
            // returns before it reads a type).
            for elem in node
                .named_children(&mut node.walk())
                .filter(|child| child.kind() == "property_element")
            {
                let Some(name_node) = elem
                    .named_children(&mut elem.walk())
                    .find(|child| child.kind() == "variable_name")
                    .and_then(|variable| {
                        variable
                            .named_children(&mut variable.walk())
                            .find(|child| child.kind() == "name")
                    })
                else {
                    continue;
                };
                let name = node_text(name_node, self.source);
                let variable = format!("${name}");
                let signature =
                    property_or_field_signature(node, &variable, self.source).or(Some(variable));
                if let Some(field_node) = self.create_node(
                    NodeKind::Field,
                    &name,
                    elem,
                    NodeExtra {
                        signature,
                        visibility: self.spec.get_visibility(node),
                        is_static: self.spec.is_static(node, self.source),
                        ..NodeExtra::default()
                    },
                ) {
                    self.extract_type_annotations(node, &field_node.id);
                }
            }
            return walked;
        }

        // #897 — a Java `static final` or C# `const` / `static readonly` field
        // is a constant (OD-5: it was a field).
        let kind = if matches!(self.spec.language(), Language::Java | Language::CSharp)
            && self.spec.is_const(node)
        {
            NodeKind::Constant
        } else {
            NodeKind::Field
        };
        // C# carries the declared type on the `variable_declaration` wrapper.
        let declared_type = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "variable_declaration")
            .and_then(|declaration| child_by_field(declaration, "type"));
        for declarator in declarators {
            let Some(name_node) = child_by_field(declarator, "name").or_else(|| {
                declarator
                    .named_children(&mut declarator.walk())
                    .find(|c| c.kind() == "identifier")
            }) else {
                continue;
            };
            let name = node_text(name_node, self.source);
            let signature = property_or_field_signature(node, &name, self.source);
            if let Some(field_node) = self.create_node(
                kind,
                &name,
                declarator,
                NodeExtra {
                    signature,
                    visibility: self.spec.get_visibility(node),
                    is_static: self.spec.is_static(node, self.source),
                    ..NodeExtra::default()
                },
            ) {
                self.extract_type_annotations(node, &field_node.id);
                // C# writes `= expr` as the declarator's last, unnamed child,
                // so the whole declarator is walked with its field on the
                // stack: the initializer's calls, instantiations, reads and
                // function values are the field's (upstream #2348).
                // Attributes sit on the declaration and stay unwalked.
                if self.spec.language() == Language::CSharp {
                    self.node_stack.push(field_node.id);
                    let initializer = declarator
                        .named_child_count()
                        .checked_sub(1)
                        .and_then(|last| declarator.named_child(last as u32));
                    self.extract_target_typed_new(initializer, declared_type);
                    walked.push(declarator.id());
                    self.visit_function_body(declarator);
                    self.node_stack.pop();
                } else if self.spec.language() == Language::Java
                    && let Some(value) = child_by_field(declarator, "value")
                {
                    // A Java declarator's `value` is walked the same way
                    // (upstream #1802): a lambda, an anonymous class (named
                    // under the field) or an eager call in the initializer is
                    // code the field runs. The declarator itself stays to the
                    // function-value scan, as upstream's dispatcher reads it.
                    self.node_stack.push(field_node.id);
                    walked.push(value.id());
                    self.visit_function_body(value);
                    self.node_stack.pop();
                }
            }
        }
        walked
    }

    fn extract_import(&mut self, node: SyntaxNode<'tree>) {
        if self.spec.language() == Language::Python && node.kind() == "import_statement" {
            self.extract_python_import_statement(node);
            return;
        }
        if self.spec.language() == Language::Go {
            self.extract_go_import_declaration(node);
            return;
        }
        let Some(info) = self.spec.extract_import(node, self.source) else {
            return;
        };
        self.create_node(
            NodeKind::Import,
            &info.module_name,
            node,
            NodeExtra {
                signature: Some(info.signature),
                ..NodeExtra::default()
            },
        );
        let Some(parent_id) = self.node_stack.last().cloned() else {
            return;
        };
        if !info.handled_refs {
            self.push_ref(&parent_id, &info.module_name, EdgeKind::Imports, node);
        }
        // ArkTS binds imports as TypeScript does (upstream `b635dd46`
        // tree-sitter.ts:4115-4118, #1186).
        if matches!(
            self.spec.language(),
            Language::TypeScript
                | Language::Tsx
                | Language::JavaScript
                | Language::Jsx
                | Language::ArkTs
        ) {
            self.emit_import_binding_refs(node, &parent_id);
        }
        if self.spec.language() == Language::Python && node.kind() == "import_from_statement" {
            self.emit_python_from_import_refs(node, &parent_id);
        }
        if self.spec.language() == Language::Rust && node.kind() == "use_declaration" {
            self.emit_rust_use_binding_refs(node, &parent_id);
        }
    }

    /// A re-export statement: it imports its module as `import … from`
    /// does, an import node named by the specifier and a reference to the
    /// module that links the file to the module's file, so a barrel of
    /// barrels can be followed (upstream #2526); then an `imports`
    /// reference for each name it passes on, the name its module declares
    /// (G22), from the scope it is written in.
    fn extract_re_export(&mut self, node: SyntaxNode<'tree>) {
        if let Some(info) = self.spec.extract_import(node, self.source) {
            // The statement as written, `type` included: the pre-parse
            // blanks the `type` of `export type *` (upstream #2844).
            let signature = self
                .raw_source
                .get(node.byte_range())
                .map_or(info.signature, |text| text.trim().to_string());
            self.create_node(
                NodeKind::Import,
                &info.module_name,
                node,
                NodeExtra {
                    signature: Some(signature),
                    ..NodeExtra::default()
                },
            );
            if let Some(parent_id) = self.node_stack.last().cloned()
                && !info.handled_refs
            {
                self.push_ref(&parent_id, &info.module_name, EdgeKind::Imports, node);
            }
        }
        let Some(parent_id) = self.node_stack.last().cloned() else {
            return;
        };
        for (name, name_node) in crate::js_reexports::re_exported_names(node, self.source) {
            self.push_ref(&parent_id, &name, EdgeKind::Imports, name_node);
        }
    }

    fn extract_python_import_statement(&mut self, node: SyntaxNode<'tree>) {
        let parent_id = self.node_stack.last().cloned();
        let signature = node_text(node, self.source).trim().to_string();
        for child in node.named_children(&mut node.walk()) {
            let module_node = if child.kind() == "dotted_name" {
                Some(child)
            } else if child.kind() == "aliased_import" {
                child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "dotted_name")
            } else {
                None
            };
            let Some(module_node) = module_node else {
                continue;
            };
            let module_name = node_text(module_node, self.source);
            self.create_node(
                NodeKind::Import,
                &module_name,
                node,
                NodeExtra {
                    signature: Some(signature.clone()),
                    ..NodeExtra::default()
                },
            );
            if let Some(parent_id) = parent_id.as_ref() {
                self.push_ref(parent_id, &module_name, EdgeKind::Imports, module_node);
            }
        }
    }

    fn extract_go_import_declaration(&mut self, node: SyntaxNode<'tree>) {
        let parent_id = self.node_stack.last().cloned();
        for spec in descendants_of_kind(node, "import_spec") {
            let Some(string_node) = spec.named_children(&mut spec.walk()).find(|child| {
                child.kind() == "interpreted_string_literal" || child.kind() == "raw_string_literal"
            }) else {
                continue;
            };
            let import_path = node_text(string_node, self.source).replace(['\'', '"', '`'], "");
            if import_path.is_empty() {
                continue;
            }
            self.create_node(
                NodeKind::Import,
                &import_path,
                spec,
                NodeExtra {
                    signature: Some(node_text(spec, self.source).trim().to_string()),
                    ..NodeExtra::default()
                },
            );
            if let Some(parent_id) = parent_id.as_ref() {
                self.push_ref(parent_id, &import_path, EdgeKind::Imports, spec);
            }
        }
    }

    fn emit_import_binding_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        let Some(clause) = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "import_clause")
        else {
            return;
        };
        for child in clause.named_children(&mut clause.walk()) {
            match child.kind() {
                "identifier" => self.push_ref(
                    from_node_id,
                    &node_text(child, self.source),
                    EdgeKind::Imports,
                    child,
                ),
                "named_imports" => {
                    for spec in child.named_children(&mut child.walk()) {
                        if spec.kind() != "import_specifier" {
                            continue;
                        }
                        let name_node = child_by_field(spec, "alias")
                            .or_else(|| child_by_field(spec, "name"))
                            .or_else(|| spec.named_child(0));
                        if let Some(name_node) = name_node {
                            self.push_ref(
                                from_node_id,
                                &node_text(name_node, self.source),
                                EdgeKind::Imports,
                                name_node,
                            );
                        }
                    }
                }
                "namespace_import" => {
                    let name_node = child
                        .named_children(&mut child.walk())
                        .find(|c| c.kind() == "identifier")
                        .or_else(|| child.named_child(0));
                    if let Some(name_node) = name_node {
                        self.push_ref(
                            from_node_id,
                            &node_text(name_node, self.source),
                            EdgeKind::Imports,
                            name_node,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn emit_python_from_import_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        let module = child_by_field(node, "module_name");
        for child in node.named_children(&mut node.walk()) {
            if module.is_some_and(|m| {
                m.start_byte() == child.start_byte() && m.end_byte() == child.end_byte()
            }) {
                continue;
            }
            if child.kind() == "wildcard_import" {
                continue;
            }
            let name_node = if child.kind() == "aliased_import" {
                child_by_field(child, "alias")
                    .or_else(|| child_by_field(child, "name"))
                    .or_else(|| child.named_child(0))
            } else if child.kind() == "dotted_name" {
                Some(child)
            } else {
                None
            };
            let Some(name_node) = name_node else { continue };
            let raw = node_text(name_node, self.source);
            let local = raw.rsplit('.').next().unwrap_or(raw.as_str());
            if !local.is_empty() {
                self.push_ref(from_node_id, local, EdgeKind::Imports, name_node);
            }
        }
    }

    fn emit_rust_use_binding_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        let mut paths = Vec::new();
        collect_rust_use_paths(node, "", self.source, &mut paths);
        for (path, path_node) in paths {
            let leaf = path.rsplit("::").next().unwrap_or(path.as_str());
            if matches!(leaf, "self" | "super" | "crate" | "*") || leaf.is_empty() {
                continue;
            }
            self.push_ref(from_node_id, &path, EdgeKind::Imports, path_node);
        }
    }

    /// A Kotlin infix call, `Users.id eq id1`, `a to b`, `x shouldBe y`, is
    /// a call of the infix function in the middle (upstream #2174
    /// `extractKotlinInfixCall`): `receiver.fn` when the left operand is a
    /// plain name, as `receiver.fn(arg)` would be, else the bare name.
    /// Nothing recorded it otherwise, so a project's infix DSL had no
    /// callers. A literal's infix functions are the language's.
    fn extract_kotlin_infix_call(&mut self, node: SyntaxNode<'tree>) {
        let Some(caller_id) = self.node_stack.last().cloned() else {
            return;
        };
        if node.named_child_count() != 3 {
            return;
        }
        let (Some(lhs), Some(function)) = (node.named_child(0), node.named_child(1)) else {
            return;
        };
        if function.kind() != "identifier" || is_literal_receiver(lhs) {
            return;
        }
        let name = node_text(function, self.source);
        let receiver = if lhs.kind() == "identifier" {
            node_text(lhs, self.source)
        } else {
            String::new()
        };
        let reference = if receiver.is_empty() || receiver == "this" || receiver == "super" {
            name
        } else {
            format!("{receiver}.{name}")
        };
        self.push_ref(&caller_id, &reference, EdgeKind::Calls, node);
    }

    /// ArkUI's build() DSL (upstream `tree-sitter.ts` extractCall's arkts
    /// branch, #1186), the three shapes a chained attribute takes, each
    /// named with a leading dot (`.width`) so that only an attribute helper
    /// a decorator marks can resolve it; a framework attribute on nearly
    /// every UI line otherwise binds any same-named symbol. Returns whether
    /// `node` was one of them; children are walked by the caller either way.
    ///
    /// 1. An `arkui_component_expression` (`Column() { … }.height(…)`): the
    ///    component is a call by its plain name, and each chained attribute
    ///    a repeated `property`/`arguments` pair on the node itself.
    /// 2. A `call_expression` chained on a call's result (`Text(t)
    ///    .fontSize(16)`), never on a named receiver; or the innermost call
    ///    of a chain a `leading_dot_expression` heads, whose callee is a bare
    ///    identifier (an `@Extend` body's `.fontSize(16).fontColor(…)`).
    /// 3. A `leading_dot_expression` holding a bare identifier, its
    ///    arguments in the next statement (upstream's 0.2.0 tree; 0.3.0 keeps
    ///    the shape, which it does not produce).
    ///
    /// An `.onXxx(this.handler)` binding also calls the handler.
    fn extract_arkui_call(&mut self, node: SyntaxNode<'tree>, caller_id: &str) -> bool {
        match node.kind() {
            "arkui_component_expression" => {
                if let Some(component) =
                    child_by_field(node, "function").filter(|f| f.kind() == "identifier")
                {
                    let name = node_text(component, self.source);
                    self.push_ref(caller_id, &name, EdgeKind::Calls, node);
                }
                let children: Vec<SyntaxNode<'tree>> = (0..node.child_count())
                    .filter_map(|i| node.child(i))
                    .collect();
                for (index, child) in children.iter().enumerate() {
                    if child.kind() != "property_identifier" {
                        continue;
                    }
                    self.push_arkui_attribute(caller_id, *child);
                    if is_arkui_event_attribute(&node_text(*child, self.source)) {
                        // The attribute's arguments: the next `arguments`
                        // before the following attribute's name.
                        let arguments = children[index + 1..]
                            .iter()
                            .take_while(|next| next.kind() != "property_identifier")
                            .find(|next| next.kind() == "arguments");
                        self.push_arkui_this_handlers(caller_id, arguments.copied());
                    }
                }
                true
            }
            "call_expression" => {
                let function = child_by_field(node, "function");
                if let Some(function) = function.filter(|f| f.kind() == "member_expression")
                    && let Some(property) = child_by_field(function, "property")
                    && child_by_field(function, "object").is_some_and(|object| {
                        matches!(
                            object.kind(),
                            "call_expression" | "arkui_component_expression"
                        )
                    })
                {
                    self.push_arkui_attribute(caller_id, property);
                    if is_arkui_event_attribute(&node_text(property, self.source)) {
                        self.push_arkui_this_handlers(caller_id, child_by_field(node, "arguments"));
                    }
                    return true;
                }
                if let Some(function) = function.filter(|f| f.kind() == "identifier") {
                    let mut parent = node.parent();
                    while let Some(up) = parent
                        .filter(|up| matches!(up.kind(), "member_expression" | "call_expression"))
                    {
                        parent = up.parent();
                    }
                    if parent.is_some_and(|up| up.kind() == "leading_dot_expression") {
                        self.push_arkui_attribute(caller_id, function);
                        if is_arkui_event_attribute(&node_text(function, self.source)) {
                            self.push_arkui_this_handlers(
                                caller_id,
                                child_by_field(node, "arguments"),
                            );
                        }
                        return true;
                    }
                }
                false
            }
            "leading_dot_expression" => {
                let only = (node.named_child_count() == 1)
                    .then(|| node.named_child(0))
                    .flatten();
                if let Some(only) = only.filter(|only| only.kind() == "identifier") {
                    self.push_arkui_attribute(caller_id, only);
                    if is_arkui_event_attribute(&node_text(only, self.source)) {
                        let arguments = node
                            .parent()
                            .and_then(|statement| statement.next_named_sibling())
                            .and_then(|next| next.named_child(0))
                            .filter(|paren| paren.kind() == "parenthesized_expression");
                        self.push_arkui_this_handlers(caller_id, arguments);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// A chained ArkUI attribute: a call named `.` and the attribute's name,
    /// where the name is written.
    fn push_arkui_attribute(&mut self, caller_id: &str, name: SyntaxNode<'tree>) {
        let attribute = node_text(name, self.source);
        if attribute.is_empty() {
            return;
        }
        self.push_ref(caller_id, &format!(".{attribute}"), EdgeKind::Calls, name);
    }

    /// A call of each bare `this.handler` among an event attribute's
    /// arguments, where it is written (upstream `emitThisHandlers`).
    fn push_arkui_this_handlers(&mut self, caller_id: &str, arguments: Option<SyntaxNode<'tree>>) {
        let Some(arguments) = arguments else {
            return;
        };
        for i in 0..arguments.named_child_count() {
            let Some(argument) = arguments.named_child(i as u32) else {
                continue;
            };
            if argument.kind() != "member_expression" {
                continue;
            }
            if child_by_field(argument, "object").is_some_and(|object| object.kind() == "this")
                && let Some(property) = child_by_field(argument, "property")
            {
                let handler = node_text(property, self.source);
                self.push_ref(caller_id, &handler, EdgeKind::Calls, argument);
            }
        }
    }

    fn extract_call(&mut self, node: SyntaxNode<'tree>) {
        let Some(caller_id) = self.node_stack.last().cloned() else {
            return;
        };
        if self.spec.language() == Language::ArkTs && self.extract_arkui_call(node, &caller_id) {
            return;
        }
        // Java/Kotlin `method_invocation` and PHP `member_call_expression` /
        // `scoped_call_expression` carry `object`/`scope` + `name` fields instead
        // of a `function` member-expression (tree-sitter.ts:2573-2663).
        if matches!(
            node.kind(),
            "method_invocation" | "member_call_expression" | "scoped_call_expression"
        ) {
            if let Some(name_field) = child_by_field(node, "name") {
                if let Some(object_field) =
                    child_by_field(node, "object").or_else(|| child_by_field(node, "scope"))
                {
                    self.extract_object_name_call(node, &caller_id, name_field, object_field);
                    return;
                }
            }
        }
        if node.kind() == "message_expression" {
            self.extract_objc_message(node, &caller_id);
            return;
        }
        if self.spec.language() == Language::Cpp {
            match crate::lang::recover_explicit_operator_call(node, self.source) {
                Some(crate::lang::ExplicitOperatorCall::Callee(callee)) => {
                    self.push_ref(&caller_id, &callee, EdgeKind::Calls, node);
                    return;
                }
                Some(crate::lang::ExplicitOperatorCall::Drop) => return,
                None => {}
            }
        }
        let mut callee_name = String::new();
        let func = child_by_field(node, "function").or_else(|| node.named_child(0));
        // #2375 — a Dart generic call `ref.read<Repo>(p)` wraps its callee in
        // an `instantiation_expression`; the type arguments are no part of
        // the name it calls.
        // KEEP-RUST: an arrow the grammar ended in front of the call
        // (tree-sitter-dart 0.2.0 read `(ref) => createDio()` as a call of
        // `(ref) => createDio`) calls what its body ends with
        // ([`crate::lang::dart_arrow_tail`]).
        let func = func.map(|func| {
            let mut func = func;
            while self.spec.language() == Language::Dart {
                let next = match func.kind() {
                    "instantiation_expression" => child_by_field(func, "function").unwrap_or(func),
                    "function_expression" => crate::lang::dart_arrow_tail(func),
                    _ => func,
                };
                if next.id() == func.id() {
                    break;
                }
                func = next;
            }
            func
        });
        // #2720 — a Rust turbofish call (`s.get::<u32>()`, `helper::<u8>()`)
        // calls the function the turbofish wraps.
        let func = if self.spec.language() == Language::Rust {
            func.map(crate::lang::rust_turbofish_callee)
        } else {
            func
        };
        // #2586 — tree-sitter-typescript reads `await f<T>(x)` as a call
        // whose callee is `await f`, and `!f<T>()` as one whose callee is
        // `!f` (#2742): the call is to `f`, and is written where `f`
        // starts, as `await f(x)` is.
        let peeled = func
            .filter(|_| {
                matches!(
                    self.spec.language(),
                    Language::TypeScript | Language::Tsx | Language::ArkTs
                )
            })
            .map(peel_ts_prefixed_callee)
            .filter(|peeled| func.is_some_and(|func| func.id() != peeled.id()));
        let func = peeled.or(func);
        // Such a call is written where that tail starts.
        let mut position = if self.spec.language() == Language::Dart {
            crate::lang::dart_misparsed_call_start(node).unwrap_or(node)
        } else {
            peeled.unwrap_or(node)
        };
        // #2686 — a Swift call through a prefix operator, `try`, `await` or
        // `unsafe` calls what it would without them: `!isReady()` calls
        // `isReady`, `!store.contains(id)` calls `store.contains`. An
        // operator applied to a parenthesized value (`-(a + b)`) leaves the
        // call no callee node, only its arguments, which name nothing it
        // calls; `!(x)` keeps its `!` callee (a project may declare a
        // `prefix func !`).
        let func = if self.spec.language() == Language::Swift {
            if func.is_some_and(|func| func.kind() == "call_suffix") {
                return;
            }
            func.map(peel_swift_call_wrappers)
        } else {
            func
        };
        // A Swift member call after an infix operator, which
        // tree-sitter-swift 0.7.4 parses as a call of the operator
        // expression, after `try` too (the wrappers above stripped).
        if self.spec.language() == Language::Swift
            && let Some(name) = func.and_then(|func| swift_call_after_operator(func, self.source))
        {
            self.push_ref(&caller_id, &name, EdgeKind::Calls, position);
            return;
        }
        if let Some(func) = func {
            // G13 — a C++ call keeps the scope it is written with: `ns::f()`
            // calls `ns::f`, `Base::m()` calls `Base::m`, and `::f()`, from
            // the global scope, `::f`. The qualified-name matcher binds it;
            // template arguments are stripped below.
            let cpp_scoped =
                self.spec.language() == Language::Cpp && func.kind() == "qualified_identifier";
            // KEEP-RUST: a Dart call through `?.` (`x?.m()`) is a member call
            // as `x.m()` is (upstream's grammar reads both as one selector
            // kind); this grammar gives it a node of its own.
            let dart = self.spec.language() == Language::Dart;
            if (is_member_shaped_callee(func) || (dart && is_dart_null_aware_member(func)))
                && !cpp_scoped
            {
                if let Some(property) = member_name_of(func) {
                    let method_name = node_text(property, self.source);
                    let ts_js = is_ts_js_chain_language(self.spec.language());
                    // TS/JS: look through wrappers that keep the receiver the
                    // same object (`(x).m()`, `x!.m()`, `(x as T).m()`,
                    // `(await f()).m()`), so the branches below see the
                    // identifier / call / chain the call is really made on.
                    let receiver = child_by_field(func, "object")
                        .or_else(|| child_by_field(func, "operand"))
                        .or_else(|| child_by_field(func, "argument"))
                        .or_else(|| func.named_child(0))
                        .map(|receiver| {
                            if ts_js {
                                peel_ts_js_receiver(receiver)
                            } else if self.spec.language() == Language::Swift {
                                // #2686 — `try! A().b()` is `.b()` on
                                // `try! A()`: the receiver is `A()`, as
                                // through `await` or `unsafe`.
                                peel_swift_call_wrappers(receiver)
                            } else if self.spec.language() == Language::Dart {
                                // `(ref) => ref.read(p)`, read as `.read(p)` on
                                // `(ref) => ref` (upstream #2375 `dartReceiverOf`).
                                crate::lang::dart_arrow_tail(receiver)
                            } else {
                                receiver
                            }
                        });
                    if let Some(receiver) = receiver {
                        if is_literal_receiver(receiver) {
                            return;
                        }
                        if matches!(
                            receiver.kind(),
                            "identifier" | "simple_identifier" | "field_identifier"
                        ) {
                            let receiver_name = node_text(receiver, self.source);
                            // KEEP-RUST: a Dart `self` or `cls` is a variable
                            // like any other (upstream records `self.m()` as
                            // `self.m`); only `this` and `super` are the object.
                            let own = if dart {
                                matches!(receiver_name.as_str(), "this" | "super")
                            } else {
                                matches!(receiver_name.as_str(), "self" | "this" | "cls" | "super")
                            };
                            if own {
                                callee_name = method_name;
                            } else {
                                callee_name = format!("{receiver_name}.{method_name}");
                            }
                        } else if receiver.kind() == "call_expression"
                            && matches!(self.spec.language(), Language::Kotlin | Language::Swift)
                        {
                            // tree-sitter.ts:2548-2563 — Kotlin/Swift chained
                            // factory calls `Foo.getInstance().bar()` re-encode
                            // as `<inner>().<method>` ONLY when the inner
                            // callee starts with a capitalized type; lowercase
                            // instance chains keep the bare method name. A
                            // Swift inner callee is read without the wrappers
                            // on its left edge (#2686): `!Config.make().isOn()`
                            // is `Config.make().isOn`.
                            let swift = self.spec.language() == Language::Swift;
                            let inner = receiver
                                .named_child(0)
                                .map(|inner| {
                                    let text = if swift {
                                        swift_unwrapped_text(inner, self.source)
                                    } else {
                                        node_text(inner, self.source)
                                    };
                                    text.replace(char::is_whitespace, "")
                                })
                                .unwrap_or_default();
                            let reencode =
                                inner.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                            callee_name = if reencode && !inner.is_empty() {
                                format!("{inner}().{method_name}")
                            } else {
                                method_name
                            };
                        } else if receiver.kind() == "call_expression"
                            && matches!(self.spec.language(), Language::Rust | Language::Go)
                        {
                            let rust = self.spec.language() == Language::Rust;
                            // #2720 — the inner call's turbofish is no part of
                            // its name either (`Pool::<u8>::create::<u16>()`).
                            let inner_fn = child_by_field(receiver, "function").map(|inner| {
                                if rust {
                                    crate::lang::rust_turbofish_callee(inner)
                                } else {
                                    inner
                                }
                            });
                            let inner = inner_fn
                                .map(|inner| {
                                    let text = node_text(inner, self.source)
                                        .replace(char::is_whitespace, "");
                                    if rust {
                                        crate::lang::strip_rust_turbofish(&text)
                                    } else {
                                        text
                                    }
                                })
                                .unwrap_or_default();
                            let reencode = if rust {
                                inner_fn.is_some_and(|inner| inner.kind() == "scoped_identifier")
                            } else {
                                child_by_field(receiver, "function")
                                    .is_some_and(|inner| inner.kind() == "identifier")
                            };
                            callee_name = if reencode && !inner.is_empty() {
                                format!("{inner}().{method_name}")
                            } else {
                                method_name
                            };
                        } else if (ts_js && receiver.kind() == "call_expression")
                            || (self.spec.language() == Language::Python
                                && receiver.kind() == "call")
                        {
                            // Keep a simple inner callee so resolution can
                            // reject an untyped call-result receiver instead of
                            // degrading it to a bare same-named callable —
                            // `make().run()`, `d.setdefault(k, []).append(v)`
                            // (#1683). An inner callee that is not a plain name
                            // or member chain has no static receiver at all.
                            let Some(inner) = self.plain_js_inner_callee(receiver) else {
                                return;
                            };
                            callee_name = format!("{inner}().{method_name}");
                        } else if self.spec.language() == Language::Rust
                            && receiver.kind() == "self"
                        {
                            // `self.method()` has an exact, statically known
                            // receiver: the type owning the enclosing method.
                            // Preserve it so resolution cannot substitute a
                            // nearer same-named method from another impl.
                            callee_name = format!("self.{method_name}");
                        } else if self.spec.language() == Language::Rust
                            && receiver.kind() == "field_expression"
                        {
                            // Preserve exactly one Rust owner-field hop so the
                            // resolver can recover the field's declared type:
                            // `self.inner.run()` -> `self.inner.run`. Deeper
                            // chains and non-self field receivers stay bare.
                            let value = child_by_field(receiver, "value");
                            let field = child_by_field(receiver, "field");
                            callee_name = match (value, field) {
                                (Some(value), Some(field))
                                    if value.kind() == "self"
                                        && field.kind() == "field_identifier" =>
                                {
                                    format!(
                                        "self.{}.{}",
                                        node_text(field, self.source),
                                        method_name
                                    )
                                }
                                _ => method_name,
                            };
                        } else if ts_js && let Some(field) = self.js_this_field_of(receiver) {
                            // `this.field.method()` is an exclusive typed-field
                            // path; keeping `this` prevents name heuristics from
                            // guessing an unrelated method. An ES private field
                            // (`this.#items.add()`) is the same shape and keeps
                            // its `#` (#1987).
                            callee_name = format!("this.{field}.{method_name}");
                        } else if ts_js
                            && let Some(subscript) =
                                ts_this_subscript_receiver(receiver, self.source)
                        {
                            // An element of a field of the enclosing class —
                            // `this.listeners[type].push()`, `this.items[0]
                            // .save()` — kept as `this.<field>[].<method>`:
                            // resolution reads the element type off the
                            // field's declaration (`Item[]`, `Record<K, V>`)
                            // or leaves it unresolved. `this['svc'].start()`
                            // is the field itself (upstream `449eefa7`).
                            callee_name = format!("{subscript}.{method_name}");
                        } else if ts_js
                            && is_ts_js_chain_receiver(receiver)
                            && is_unresolved_ts_js_chain(receiver, self.source)
                        {
                            // Keep the source call for effect reporting, but never
                            // collapse it to a guessed method: resolution lets
                            // only frameworks with receiver evidence handle these
                            // qualified chains (upstream #1862).
                            let Some(chain) = plain_ts_js_chain(&node_text(func, self.source))
                            else {
                                return;
                            };
                            callee_name = chain;
                        } else if ts_js && receiver.kind() == "new_expression" {
                            // A constructed receiver — `new Runner().run()`,
                            // `new RegExp(p).exec(s)`: the class is written at
                            // the call, so the method resolves on it (or a
                            // supertype) or nowhere; the bare name exact-matched
                            // any project method of the name (upstream
                            // `0d46dba0`).
                            let Some(name) =
                                ts_constructed_receiver(receiver, self.source, &method_name)
                            else {
                                return;
                            };
                            callee_name = name;
                        } else if ts_js && !keeps_bare_ts_js_receiver(receiver, self.source) {
                            // Any other TS/JS receiver is an expression with no
                            // static type here — `(a ?? b).map()`,
                            // `f().list.map()`, `arr[0].run()`,
                            // `(() => {}).call()`. The bare method name would
                            // exact-match whichever project method shares it.
                            // Emit nothing: a silent miss, never a wrong edge
                            // (upstream #1986).
                            return;
                        } else if ts_js {
                            // `super.m()`, `window.Ns.m()` and `new C().m()`:
                            // the owner is read off the enclosing class, the
                            // project global, or the call itself. KEEP-RUST: a
                            // member chain rooted at `this`/`super` through more
                            // than one field (`this.a.b.m()`) keeps its last
                            // segment (#1496) instead of upstream v1.6.1's bare
                            // name, which would let the name matcher bind the
                            // enclosing class's same-named method — the very
                            // self-edge #1496 removed.
                            let owner_segment = (receiver.kind() == "member_expression"
                                && ts_js_chain_root(receiver)
                                    .is_some_and(|root| matches!(root.kind(), "this" | "super")))
                            .then(|| member_name_of(receiver))
                            .flatten()
                            .map(|segment| node_text(segment, self.source))
                            .filter(|segment| is_plain_receiver_segment(segment));
                            callee_name = match owner_segment {
                                Some(segment) => format!("{segment}.{method_name}"),
                                None => method_name,
                            };
                        } else if self.spec.language() == Language::Cfml
                            && self.cfml_dialect() != CfmlDialect::Query
                            && receiver.kind() == "member_expression"
                            && is_cfml_scope_receiver(&node_text(receiver, self.source))
                        {
                            // A CFML scope-prefixed member call (upstream
                            // #1155): `variables.svc.save()` /
                            // `arguments.svc.save()` reaches a component
                            // field, injected property or typed argument
                            // through one of CFML's file-local scopes. The
                            // whole receiver is kept, so resolution can strip
                            // the scope and read the member's declaration.
                            callee_name =
                                format!("{}.{method_name}", node_text(receiver, self.source));
                        } else if self.spec.language() == Language::Swift
                            && receiver.kind() == "navigation_expression"
                            && let Some(path) =
                                swift_type_path_receiver(&node_text(receiver, self.source))
                        {
                            // A Swift call through a type path (upstream
                            // #2118), `API.PackageController.GetRoute.query(on:)`
                            // on one line or split before the `.query`, keeps
                            // the path: its last segment alone matched
                            // whichever type's `query` came first. The resolver
                            // finds the member on the type the path names, or
                            // leaves the call unresolved. An instance chain
                            // (`self.store.load()`) or a mixed path
                            // (`URLSession.shared.data`) is no type path.
                            callee_name = format!("{path}.{method_name}");
                        } else if is_member_shaped_callee(receiver)
                            || (dart && is_dart_null_aware_member(receiver))
                        {
                            // #1496 — outside TS/JS (handled above), a receiver
                            // that is itself member-shaped (`self.mailer`,
                            // `holder.values`, `a.b.c`) keeps its LAST segment,
                            // so the ref arrives as `obj.method`.
                            // Dropping it would leave resolution unable to
                            // separate `self.run()` (self-target correct) from
                            // `self.mailer.send()` (self-target wrong), and a bare
                            // `send` then binds to whichever same-named method is
                            // nearest the call line. One segment, not the full
                            // chain: that is the receiver grammar the name matcher
                            // already understands, and the same unwrap
                            // `extract_object_name_call` performs for
                            // Java/Kotlin/PHP (`tree-sitter.ts:2641-2651`).
                            let segment = member_name_of(receiver)
                                .map(|seg| node_text(seg, self.source))
                                .filter(|seg| is_plain_receiver_segment(seg));
                            callee_name = match segment {
                                Some(segment) => format!("{segment}.{method_name}"),
                                None => method_name,
                            };
                        } else {
                            callee_name = method_name;
                        }
                    } else {
                        callee_name = method_name;
                    }
                }
            } else if matches!(func.kind(), "scoped_identifier" | "scoped_call_expression") {
                callee_name = node_text(func, self.source);
                // #2720 — a path's turbofish is no part of the name either
                // (`Pool::<u8>::new` calls `Pool::new`).
                if self.spec.language() == Language::Rust {
                    callee_name = crate::lang::strip_rust_turbofish(&callee_name);
                }
            } else if is_ts_js_chain_language(self.spec.language()) {
                // #2742 — a callee that names nothing (a call, a function, a
                // subscript) is no reference: a silent miss, never a name no
                // symbol has. The calls inside it, and a curried call's
                // inner call, are visited on their own. A wrapped callee is
                // the plain call, written where its name starts.
                let Some((name, at)) = ts_js_callee_name(func, self.source) else {
                    return;
                };
                callee_name = name;
                position = at;
            } else {
                callee_name = node_text(func, self.source);
            }
        }
        // #3387 — a C# call through a null-conditional or null-forgiving
        // receiver (`_maybe?.Send()`, `_maybe!.Send()`) calls the member a
        // plain `.` does: the chain is spelled with plain dots.
        if self.spec.language() == Language::CSharp
            && (callee_name.contains("?.") || callee_name.contains("!."))
        {
            callee_name = crate::lang::csharp_plain_dots(&callee_name);
        }
        if let Some(converted) = normalize_parenthesized_go_conversion(&callee_name) {
            callee_name = converted;
        }
        callee_name = self.maybe_strip_cpp_template_call(callee_name);
        // #1172: a C++ call or launch through a local the enclosing symbol
        // bound from `&fn` calls every function it was bound to, not the
        // local.
        if self.spec.language() == Language::Cpp
            && is_plain_identifier(&callee_name)
            && let Some(targets) = self
                .cpp_local_fn_ptrs
                .get(&caller_id)
                .and_then(|locals| locals.get(&callee_name))
                .filter(|targets| !targets.is_empty())
                .cloned()
        {
            for target in targets {
                self.push_ref(&caller_id, &target, EdgeKind::Calls, position);
            }
            return;
        }
        if !callee_name.is_empty() {
            self.push_ref(&caller_id, &callee_name, EdgeKind::Calls, position);
        }
    }

    /// The calls and variant paths in the arguments of a Rust expression
    /// macro (upstream #3384 `extractRustMacroCalls`), read from its token
    /// tree as the call extractor names them
    /// ([`crate::lang::rust_macro_arg_refs`]), each where its expression
    /// starts.
    fn extract_rust_macro_arg_refs(&mut self, node: SyntaxNode<'tree>) {
        let Some(caller_id) = self.node_stack.last().cloned() else {
            return;
        };
        for reference in crate::lang::rust_macro_arg_refs(node, self.source) {
            self.push_ref(&caller_id, &reference.name, reference.kind, reference.at);
        }
    }

    /// The C++ local function-pointer bindings `node` makes (#1172): each
    /// `init_declarator` of a `declaration` that declares an identifier,
    /// and an `assignment_expression` to an identifier. A body is walked in
    /// source order and C++ declares a local before its use, so a binding
    /// is recorded before the call through it.
    fn record_cpp_fn_ptr_bindings(&mut self, node: SyntaxNode<'tree>) {
        match node.kind() {
            "declaration" => {
                for i in 0..node.named_child_count() {
                    let Some(child) = node.named_child(i as u32) else {
                        continue;
                    };
                    if child.kind() != "init_declarator" {
                        continue;
                    }
                    let Some(declarator) = child_by_field(child, "declarator") else {
                        continue;
                    };
                    if declarator.kind() == "identifier" {
                        let local = node_text(declarator, self.source);
                        self.record_cpp_fn_ptr_binding(&local, child_by_field(child, "value"));
                    }
                }
            }
            "assignment_expression" => {
                if let Some(left) = child_by_field(node, "left")
                    && left.kind() == "identifier"
                {
                    let local = node_text(left, self.source);
                    self.record_cpp_fn_ptr_binding(&local, child_by_field(node, "right"));
                }
            }
            _ => {}
        }
    }

    /// `local = &fn`, `&fn<…>` or `&ns::fn<…>` for the enclosing symbol
    /// (upstream `recordCppFnPtrBinding`): only the address-of shape, since
    /// `auto x = y;` copies any value; the template arguments are stripped.
    fn record_cpp_fn_ptr_binding(&mut self, local: &str, value: Option<SyntaxNode<'tree>>) {
        let Some(value) = value else {
            return;
        };
        if value.kind() != "pointer_expression" || value.child(0).map(|op| op.kind()) != Some("&") {
            return;
        }
        let Some(argument) = child_by_field(value, "argument").or_else(|| value.named_child(0))
        else {
            return;
        };
        if !matches!(
            argument.kind(),
            "identifier" | "template_function" | "qualified_identifier"
        ) {
            return;
        }
        let Some(caller_id) = self.node_stack.last().cloned() else {
            return;
        };
        let target = strip_cpp_template_args(&node_text(argument, self.source));
        if target.is_empty() || target == local {
            return;
        }
        let targets = self
            .cpp_local_fn_ptrs
            .entry(caller_id)
            .or_default()
            .entry(local.to_string())
            .or_default();
        if !targets.contains(&target) {
            targets.push(target);
        }
    }

    fn maybe_strip_cpp_template_call(&self, callee_name: String) -> String {
        if matches!(self.spec.language(), Language::C | Language::Cpp)
            && callee_name.contains('<')
            && !callee_name.contains("operator")
        {
            strip_cpp_template_args(&callee_name)
        } else {
            callee_name
        }
    }

    fn js_this_field_of(&self, receiver: SyntaxNode<'tree>) -> Option<String> {
        if receiver.kind() != "member_expression" {
            return None;
        }
        let object = child_by_field(receiver, "object")?;
        let property = child_by_field(receiver, "property")?;
        if object.kind() != "this"
            || !matches!(
                property.kind(),
                "property_identifier" | "private_property_identifier"
            )
        {
            return None;
        }
        Some(node_text(property, self.source))
    }

    fn plain_js_inner_callee(&self, call: SyntaxNode<'tree>) -> Option<String> {
        let mut inner = child_by_field(call, "function")?;
        // `(await f<T>()).m()`: the inner call is to `f` (#2586), and
        // `void f<T>().m()` is `f().m` (#2742).
        if matches!(self.spec.language(), Language::TypeScript | Language::Tsx) {
            inner = peel_ts_prefixed_callee(inner);
        }
        let text = node_text(inner, self.source)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>();
        if text.is_empty() || !text.split('.').all(is_js_identifier) {
            return None;
        }
        Some(text)
    }

    /// Encode a Java/Kotlin/PHP `object`/`scope` + `name` call into a resolver
    /// reference (tree-sitter.ts:2578-2663). Handles the PHP `Cls::for()->m()`
    /// and Java `Foo.factory().m()` chain re-encodings (`<inner>().<method>`),
    /// `this.field` field-access unwrap, and `self/this/...` receiver skipping.
    fn extract_object_name_call(
        &mut self,
        node: SyntaxNode<'tree>,
        caller_id: &str,
        name_field: SyntaxNode<'tree>,
        object_field: SyntaxNode<'tree>,
    ) {
        let method_name = node_text(name_field, self.source);
        if method_name.is_empty() {
            return;
        }
        if is_literal_receiver(object_field) {
            return;
        }

        // PHP `Cls::for($x)->method()`: receiver is a static call, re-encode as
        // `<Cls::factory>().<method>` (#608).
        if self.spec.language() == Language::Php && object_field.kind() == "scoped_call_expression"
        {
            let callee = match (
                child_by_field(object_field, "scope"),
                child_by_field(object_field, "name"),
            ) {
                (Some(inner_scope), Some(inner_name)) => format!(
                    "{}::{}().{method_name}",
                    node_text(inner_scope, self.source),
                    node_text(inner_name, self.source)
                ),
                _ => method_name.clone(),
            };
            self.push_ref(caller_id, &callee, EdgeKind::Calls, node);
            return;
        }

        // Java `Foo.getInstance().bar()`: receiver is itself a method call,
        // re-encode as `<inner-obj>.<inner-name>().<method>` (#645/#608).
        if self.spec.language() == Language::Java && object_field.kind() == "method_invocation" {
            if let (Some(inner_obj), Some(inner_name)) = (
                child_by_field(object_field, "object"),
                child_by_field(object_field, "name"),
            ) {
                let callee = format!(
                    "{}.{}().{method_name}",
                    node_text(inner_obj, self.source),
                    node_text(inner_name, self.source)
                );
                self.push_ref(caller_id, &callee, EdgeKind::Calls, node);
                return;
            }
        }

        // `this.userbo.toLogin2()` parses as object=field_access(this, userbo);
        // the receiver is the field name (`userbo`) (tree-sitter.ts:2641-2651).
        let mut receiver_name = if object_field.kind() == "field_access" {
            match (
                child_by_field(object_field, "object"),
                child_by_field(object_field, "field"),
            ) {
                (Some(inner), Some(field))
                    if matches!(inner.kind(), "this" | "this_expression") =>
                {
                    node_text(field, self.source)
                }
                _ => node_text(object_field, self.source),
            }
        } else {
            node_text(object_field, self.source)
        };
        receiver_name = receiver_name
            .strip_prefix('$')
            .map_or(receiver_name.clone(), str::to_string);

        let callee = if matches!(
            receiver_name.as_str(),
            "self" | "this" | "cls" | "super" | "parent" | "static"
        ) {
            method_name
        } else {
            format!("{receiver_name}.{method_name}")
        };
        self.push_ref(caller_id, &callee, EdgeKind::Calls, node);
    }

    /// An Objective-C message send (upstream's `message_expression` arm): a
    /// call named by its full selector, each keyword taking a `:` when the
    /// message has arguments (`[c storeImage:k forKey:key]` is
    /// `storeImage:forKey:`). A `self`/`super` receiver leaves the bare
    /// selector; any other receiver is written before it (`cache.reset`), and
    /// a class receiver is also a reference to the class. A unary message to a
    /// class factory's result keeps the chain, `Factory.create().doIt`, so
    /// resolution can read the factory's return type.
    fn extract_objc_message(&mut self, node: SyntaxNode<'tree>, caller_id: &str) {
        let Some(selector) = self.objc_selector(node) else {
            return;
        };
        let receiver = child_by_field(node, "receiver");
        let callee = match receiver {
            Some(receiver) if receiver.kind() != "message_expression" => {
                let receiver_name = node_text(receiver, self.source);
                if receiver_name.is_empty() || matches!(receiver_name.as_str(), "self" | "super") {
                    selector
                } else {
                    if is_objc_class_name(&receiver_name) {
                        self.push_ref(caller_id, &receiver_name, EdgeKind::References, receiver);
                    }
                    format!("{receiver_name}.{selector}")
                }
            }
            Some(receiver) if is_word(&selector) => {
                let inner_receiver = child_by_field(receiver, "receiver");
                let inner_name = inner_receiver.map(|r| node_text(r, self.source));
                match (inner_receiver, inner_name, self.objc_selector(receiver)) {
                    (Some(inner), Some(name), Some(inner_selector))
                        if inner.kind() == "identifier"
                            && name.starts_with(|c: char| c.is_ascii_uppercase()) =>
                    {
                        format!("{name}.{inner_selector}().{selector}")
                    }
                    _ => selector,
                }
            }
            _ => selector,
        };
        self.push_ref(caller_id, &callee, EdgeKind::Calls, node);
    }

    /// The selector a message sends: its `method` keywords, each followed by
    /// `:` when the message carries arguments.
    fn objc_selector(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let keywords: Vec<String> = node
            .children_by_field_name("method", &mut node.walk())
            .map(|keyword| node_text(keyword, self.source))
            .collect();
        let first = keywords.first()?.clone();
        let has_colon = node
            .children(&mut node.walk())
            .any(|child| child.kind() == ":");
        Some(if has_colon {
            keywords.iter().map(|k| format!("{k}:")).collect()
        } else {
            first
        })
    }

    /// An object construction: its `instantiates` reference and, for a Java
    /// `new T(...) { ... }`, the anonymous class. Returns whether the node's
    /// children were walked here, which an anonymous class requires.
    fn extract_construction(&mut self, node: SyntaxNode<'tree>) -> bool {
        self.extract_instantiation(node);
        let Some(body) = self.anonymous_class_body(node) else {
            return false;
        };
        // The arguments belong to the enclosing scope, the body to the class.
        for child in node.named_children(&mut node.walk()) {
            if child.id() != body.id() {
                self.visit_node(child);
            }
        }
        self.extract_anonymous_class(node, body);
        true
    }

    /// The node naming the type an object construction builds, in the field
    /// or position each grammar puts it.
    fn constructed_type(node: SyntaxNode<'tree>) -> Option<SyntaxNode<'tree>> {
        child_by_field(node, "constructor")
            .or_else(|| child_by_field(node, "type"))
            .or_else(|| child_by_field(node, "name"))
            .or_else(|| node.named_child(0))
    }

    /// The name an object construction's type is bound by, or `None` when it
    /// names no type: generic arguments go, and of a qualified name only the
    /// last segment stays, except that Go keeps its package qualifier for the
    /// cross-package resolver and constructs a named type only (never a slice,
    /// map or array literal).
    fn constructed_type_name(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let ctor = Self::constructed_type(node)?;
        let name = match node.kind() {
            "composite_literal" => {
                let ctor = if ctor.kind() == "generic_type" {
                    child_by_field(ctor, "type")?
                } else {
                    ctor
                };
                if !matches!(ctor.kind(), "type_identifier" | "qualified_type") {
                    return None;
                }
                node_text(ctor, self.source)
            }
            "instance_expression" => crate::lang::scala_base_type_name(ctor, self.source)?,
            _ => {
                let mut name = node_text(ctor, self.source);
                if let Some(idx) = name.find('<') {
                    name.truncate(idx);
                }
                // PHP writes a qualified class name with `\`.
                let separators: &[char] = if self.spec.language() == Language::Php {
                    &['.', ':', '\\']
                } else {
                    &['.', ':']
                };
                if let Some(idx) = name.rfind(separators) {
                    name = name[idx + 1..].trim_start_matches(separators).to_string();
                }
                name
            }
        };
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_string())
    }

    fn extract_instantiation(&mut self, node: SyntaxNode<'tree>) {
        let Some(from_id) = self.node_stack.last().cloned() else {
            return;
        };
        if let Some(class_name) = self.constructed_type_name(node) {
            self.push_ref(&from_id, &class_name, EdgeKind::Instantiates, node);
        }
    }

    /// The body of a Java anonymous class, `new T(...) { ... }`.
    fn anonymous_class_body(&self, node: SyntaxNode<'tree>) -> Option<SyntaxNode<'tree>> {
        if self.spec.language() != Language::Java || node.kind() != "object_creation_expression" {
            return None;
        }
        node.named_children(&mut node.walk())
            .find(|child| child.kind() == "class_body")
    }

    /// A Java anonymous class (upstream `34240eb2`) is a class named for its
    /// type and line, `<T$anon@12>`, that extends T, so the interface-impl
    /// pass can bridge T's methods to the overrides it declares, and that owns
    /// the members of its body. Its supertype keeps the path it is written
    /// with, `Api.Listener` of `new Api.Listener() { … }` (upstream #3051):
    /// the last segment alone is a nested type nothing finds.
    fn extract_anonymous_class(&mut self, node: SyntaxNode<'tree>, body: SyntaxNode<'tree>) {
        let type_name = self
            .constructed_type_name(node)
            .unwrap_or_else(|| "Object".to_string());
        let name = format!("<{type_name}$anon@{}>", node.start_position().row + 1);
        let Some(class_node) = self.create_node(NodeKind::Class, &name, node, NodeExtra::default())
        else {
            return;
        };
        let type_node = Self::constructed_type(node).unwrap_or(node);
        let written = Self::constructed_type(node)
            .map(|ctor| {
                let text = node_text(ctor, self.source);
                text.split('<')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            })
            .filter(|written| !written.is_empty())
            .unwrap_or_else(|| "Object".to_string());
        self.push_ref(&class_node.id, &written, EdgeKind::Extends, type_node);
        self.node_stack.push(class_node.id.clone());
        for child in body.named_children(&mut body.walk()) {
            self.visit_node(child);
        }
        self.node_stack.pop();
    }

    /// A C/C++ function-like macro (`#define TRACE(x) ...`) becomes a `constant`
    /// carrying the directive as its signature (upstream #1838). A macro is a
    /// value, never an executable callee: the resolver reads these to recognize
    /// a call whose name is a macro visible in the translation unit and refuses
    /// to bind it to a same-named function elsewhere. An object-like `#define`
    /// mints nothing. Returns whether `node` was such a directive.
    fn extract_c_function_macro(&mut self, node: SyntaxNode<'tree>) -> bool {
        if node.kind() != "preproc_function_def"
            || !matches!(self.spec.language(), Language::C | Language::Cpp)
        {
            return false;
        }
        if let Some(name) = child_by_field(node, "name") {
            let signature = node_text(node, self.source).trim().to_string();
            self.create_node(
                NodeKind::Constant,
                &node_text(name, self.source),
                node,
                NodeExtra {
                    signature: Some(signature),
                    ..NodeExtra::default()
                },
            );
        }
        true
    }

    /// C++ stack construction (`Calc c(0)`, `W w{1, 2}`, `W w;`) carries no call
    /// node, so each constructed object gets a constructor reference named for
    /// its argument count (#1839), and an initialized declaration keeps the
    /// #1035 `instantiates` reference to the type.
    ///
    /// Gated to a named class-like type (not a `primitive_type`, so `int y(5)`
    /// never fires). `extern T x;` declares and constructs nothing. Per
    /// declarator (upstream `cppStackConstructions`):
    /// - a bare identifier is default construction, arity 0, and so is a bare
    ///   array of objects;
    /// - an `init_declarator` whose value is `(args)` or `{args}` constructs
    ///   with that many arguments, comments aside — except that an array's
    ///   braces hold ELEMENTS, each constructed by its own arity, with one more
    ///   default construction when the literal size leaves elements over;
    /// - pointer, reference and function declarators construct nothing:
    ///   `T* p{}` is a null pointer, `T& r{x}` binds, `T c();` is a prototype.
    fn maybe_cpp_construction(&mut self, node: SyntaxNode<'tree>) {
        if !matches!(self.spec.language(), Language::C | Language::Cpp) {
            return;
        }
        let Some(type_node) = child_by_field(node, "type") else {
            return;
        };
        if !matches!(
            type_node.kind(),
            "type_identifier" | "qualified_identifier" | "template_type"
        ) {
            return;
        }
        let Some(from_id) = self.node_stack.last().cloned() else {
            return;
        };
        let class_name = strip_cpp_template_args(node_text(type_node, self.source).trim());
        if class_name.is_empty() {
            return;
        }
        if node.named_children(&mut node.walk()).any(|child| {
            child.kind() == "storage_class_specifier" && node_text(child, self.source) == "extern"
        }) {
            return;
        }

        let caller_is_callable = self.nodes.iter().any(|candidate| {
            candidate.id == from_id
                && matches!(candidate.kind, NodeKind::Function | NodeKind::Method)
        });
        let mut has_explicit_construction = false;
        let mut constructions: Vec<(usize, SyntaxNode<'tree>)> = Vec::new();
        for declarator in node.named_children(&mut node.walk()) {
            match declarator.kind() {
                "identifier" | "field_identifier" => constructions.push((0, declarator)),
                "array_declarator" if cpp_object_array(declarator) => {
                    constructions.push((0, declarator));
                }
                "init_declarator" => {
                    let (Some(inner), Some(value)) = (
                        child_by_field(declarator, "declarator"),
                        child_by_field(declarator, "value"),
                    ) else {
                        continue;
                    };
                    if !matches!(inner.kind(), "identifier" | "array_declarator")
                        || !matches!(value.kind(), "argument_list" | "initializer_list")
                    {
                        // Copy-initialization and nested temporaries keep their
                        // own call/new expression in the ordinary walk.
                        continue;
                    }
                    has_explicit_construction = true;
                    if inner.kind() == "identifier" {
                        constructions.push((non_comment_children(value).len(), value));
                    } else if cpp_object_array(inner) {
                        let mut dimensions = Vec::new();
                        let mut array = Some(inner);
                        while let Some(current) = array.filter(|a| a.kind() == "array_declarator") {
                            let size = child_by_field(current, "size")
                                .map(|size| node_text(size, self.source))
                                .unwrap_or_default();
                            dimensions.insert(0, size.parse::<usize>().ok());
                            array = child_by_field(current, "declarator");
                        }
                        cpp_array_element_constructions(value, 0, &dimensions, &mut constructions);
                    }
                }
                _ => {}
            }
        }

        if self.spec.language() == Language::Cpp && caller_is_callable {
            for (arity, anchor) in constructions {
                let reference_name =
                    crate::lang::cpp_constructor_reference_name(&class_name, arity);
                self.push_ref(&from_id, &reference_name, EdgeKind::Calls, anchor);
            }
        }

        // Preserve the existing type-level construction relationship exactly:
        // only direct/brace initialization emitted `instantiates` before this
        // constructor-call fix. Calls are resolved independently to a uniquely
        // proven constructor method.
        if has_explicit_construction {
            self.push_ref(&from_id, &class_name, EdgeKind::Instantiates, type_node);
        }
    }

    fn visit_function_body(&mut self, body: SyntaxNode<'tree>) {
        self.visit_body_node(body);
    }

    fn visit_body_node(&mut self, node: SyntaxNode<'tree>) {
        let node = unwrap_transparent_walk_wrappers(self.spec.language(), node);
        if self.walk_aborted {
            return;
        }
        if self
            .store_walk
            .as_ref()
            .is_some_and(|walk| walk.actions.contains(&node.id()))
        {
            return;
        }
        if self.walk_depth >= MAX_WALK_DEPTH {
            self.walk_aborted = true;
            return;
        }

        self.walk_depth += 1;
        self.visit_body_node_inner(node);
        self.walk_depth -= 1;
    }

    fn visit_body_node_inner(&mut self, node: SyntaxNode<'tree>) {
        let node_type = node.kind();
        self.maybe_capture_fn_refs(node, node_type);
        // A Kotlin object expression in a body or an initializer, `object :
        // Listener { … }`: an anonymous class with its own members, as
        // Java's `new Listener() { … }` (upstream #3051). Its header
        // (constructor arguments, a delegate) is still this body's code.
        if node_type == "object_literal"
            && self.spec.language() == Language::Kotlin
            && self.extract_kotlin_object_literal(node, true)
        {
            return;
        }
        // A named object literal in a body, an IIFE's `const App = {…}` or a
        // handler map in a function, owns its function members as one at
        // module scope does, and so does `window.App = {…}` written in here
        // (upstream #2363). Each handles its whole subtree.
        if node_type == "variable_declarator" && self.extract_local_object_owner(node) {
            return;
        }
        if node_type == "assignment_expression" && self.extract_assigned_object_owner(node, false) {
            return;
        }
        // A function-like macro defined inside a body is still a macro (#1838).
        if self.extract_c_function_macro(node) {
            return;
        }
        // Inside a function body, GDScript `preload(...)`/`load(...)` calls must
        // become Imports, not Calls. The body walker never dispatches the
        // language hook, so route GDScript nodes through it first; a `true`
        // return (preload/load handled) short-circuits the generic call path.
        if self.spec.language() == Language::Gdscript && self.visit_gdscript_node(node) {
            return;
        }
        // A Ruby method body reaches calls through this body walker, which never
        // dispatches the language hook. Route receiver-bearing `call`s through
        // the #1110 handler first so the method-name edge wins over the generic
        // extract_call fall-through (which would emit the receiver text).
        if self.spec.language() == Language::Ruby
            && node_type == "call"
            && child_by_field(node, "receiver").is_some()
        {
            self.ruby_receiver_call(node);
            self.visit_ruby_call_arguments(node);
            return;
        }
        // #3384 — the calls and variant paths written in the arguments of a
        // Rust expression macro (`format!`, `assert_eq!`, `vec!`, `matches!`),
        // whose token tree holds no call node.
        if self.spec.language() == Language::Rust && node_type == "macro_invocation" {
            self.extract_rust_macro_arg_refs(node);
        }
        if is_jsx_element_kind(node_type) {
            self.extract_jsx_component_ref(node);
        } else if has_type(self.spec.call_types(), node_type) {
            self.extract_call(node);
        } else if INSTANTIATION_KINDS.contains(&node_type) && self.spec.language() != Language::Dart
        {
            // Dart's `new Foo.named()` names its class and constructor as a
            // `const` one does (`DartSpec::extract_bare_call`, below).
            if self.extract_construction(node) {
                return;
            }
        } else if self.spec.language() == Language::Kotlin && node_type == "infix_expression" {
            self.extract_kotlin_infix_call(node);
        } else if let Some(callee_name) = self.spec.extract_bare_call(node, self.source) {
            if let Some(caller_id) = self.node_stack.last().cloned() {
                self.push_ref(&caller_id, &callee_name, EdgeKind::Calls, node);
            }
        }

        // #1172: a C++ body's `auto kernel = &fn<…>;` and `kernel = &g;`.
        if self.spec.language() == Language::Cpp && !self.node_stack.is_empty() {
            self.record_cpp_fn_ptr_bindings(node);
        }

        // G4 — a static-member or enum-value read: `Enum.value`,
        // `Type.CONST`, `Foo::BAR`.
        self.extract_static_member_ref(node);

        if self.spec.language() == Language::Dart {
            self.extract_dart_body_refs(node);
        }

        if node_type == "variable_declarator" {
            if let Some(owner_id) = self.node_stack.last().cloned() {
                self.extract_variable_type_annotation(node, &owner_id);
            }
        }

        if node_type == "declaration" {
            self.maybe_cpp_construction(node);
        }

        if has_type(self.spec.function_types(), node_type)
            && self
                .store_walk
                .as_ref()
                .is_none_or(|walk| walk.factory != Some(node.id()))
        {
            let nested_name = self.extract_name(node);
            if !nested_name.is_empty() && nested_name != "<anonymous>" {
                self.extract_function(node, None);
                return;
            }
            if let Some(bound) = self.react_hook_bound_name(node) {
                self.extract_function(node, Some(bound));
                return;
            }
            if let Some(bound) = self.curried_wrapper_bound_name(node) {
                self.extract_function(node, Some(bound));
                return;
            }
            if self.declarator_bound_function(node) {
                self.extract_function(node, None);
                return;
            }
        }

        if self.is_class_type_node(node, node_type) {
            self.extract_classified_class(node);
            return;
        }
        if has_type(self.spec.enum_types(), node_type) {
            self.extract_enum(node);
            return;
        }
        if has_type(self.spec.interface_types(), node_type) {
            self.extract_interface(node);
            return;
        }

        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                self.visit_body_node(child);
            }
        }
    }

    /// G4 (upstream `extractStaticMemberRef`) — a read through a type, which
    /// is a dependency on it even when nothing constructs or calls it: a
    /// `references` ref named by the receiver, at the receiver. The receiver
    /// is a single capitalized name; an access that is a call's callee
    /// (`Type.method()`) is the call's. The node kind is checked before its
    /// parent is looked up.
    fn extract_static_member_ref(&mut self, node: SyntaxNode<'tree>) {
        let language = self.spec.language();
        if !has_static_member_reads(language) {
            return;
        }
        let Some(owner_id) = self.node_stack.last().cloned() else {
            return;
        };
        match language {
            Language::Dart => self.extract_dart_static_member_ref(node, &owner_id),
            Language::Rust => self.extract_rust_variant_ref(node, &owner_id),
            Language::Cpp if node.kind() == "qualified_identifier" => {
                self.extract_cpp_scoped_read(node, &owner_id);
            }
            _ => {
                if !MEMBER_ACCESS_KINDS.contains(&node.kind()) || self.is_callee_of_call(node) {
                    return;
                }
                let receiver = child_by_field(node, "object")
                    .or_else(|| child_by_field(node, "expression"))
                    .or_else(|| child_by_field(node, "scope"))
                    .or_else(|| node.named_child(0));
                let Some(receiver) = receiver else { return };
                if !matches!(
                    receiver.kind(),
                    "identifier"
                        | "type_identifier"
                        | "simple_identifier"
                        | "name"
                        | "scoped_type_identifier"
                ) {
                    return;
                }
                let text = node_text(receiver, self.source);
                if is_capitalized_name(&text) {
                    self.push_ref(&owner_id, &text, EdgeKind::References, receiver);
                }
            }
        }
    }

    /// G4 — Fluent / SwiftUI property-wrapper attributes name a type by
    /// metatype in their arguments (`@Siblings(through: Pivot.self, …)`); a read
    /// through it is the enclosing type's dependency, as the wrapper is. A
    /// model reached only through a relationship is not left orphaned.
    fn walk_swift_attribute_arguments(&mut self, node: SyntaxNode<'tree>) {
        let modifiers = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "modifiers");
        if let Some(modifiers) = modifiers {
            self.static_member_refs_in(modifiers);
        }
    }

    fn static_member_refs_in(&mut self, node: SyntaxNode<'tree>) {
        self.extract_static_member_ref(node);
        for child in node.named_children(&mut node.walk()) {
            self.static_member_refs_in(child);
        }
    }

    /// C++ `Color::RED`, `Limits::kMax`: the scope a qualified read is written
    /// through. tree-sitter-cpp writes every scope as a `namespace_identifier`,
    /// which upstream's receiver kinds never accept, so its C++ reads link
    /// nothing; here a capitalized scope is read as the type it names (a
    /// namespace of that name parks unresolved). A global-scope read (`::g`)
    /// has no scope, and a call through the path is the call's.
    fn extract_cpp_scoped_read(&mut self, node: SyntaxNode<'tree>, owner_id: &str) {
        if self.is_callee_of_call(node) {
            return;
        }
        let Some(scope) = child_by_field(node, "scope") else {
            return;
        };
        if !matches!(scope.kind(), "namespace_identifier" | "type_identifier") {
            return;
        }
        let text = node_text(scope, self.source);
        if is_capitalized_name(&text) {
            self.push_ref(owner_id, &text, EdgeKind::References, scope);
        }
    }

    /// Whether `node` is the callee of the call it sits in (upstream: the
    /// call's `function`, else its `method`, else its first named child).
    fn is_callee_of_call(&self, node: SyntaxNode<'tree>) -> bool {
        let Some(parent) = node.parent() else {
            return false;
        };
        if !has_type(self.spec.call_types(), parent.kind()) {
            return false;
        }
        child_by_field(parent, "function")
            .or_else(|| child_by_field(parent, "method"))
            .or_else(|| parent.named_child(0))
            .is_some_and(|callee| callee.start_byte() == node.start_byte())
    }

    /// Dart writes a member access as a `member_expression`: a read through a
    /// capitalized name that is not a call's callee, generic (`Foo.of<T>()`)
    /// or not.
    fn extract_dart_static_member_ref(&mut self, node: SyntaxNode<'tree>, owner_id: &str) {
        if node.kind() != "member_expression" {
            return;
        }
        let callee = match node.parent() {
            Some(parent) if parent.kind() == "instantiation_expression" => parent,
            _ => node,
        };
        if self.is_callee_of_call(callee) {
            return;
        }
        // Past an arrow the grammar ended in front of the access (upstream
        // #2375 `dartReceiverOf`).
        let Some(receiver) = child_by_field(node, "object").map(crate::lang::dart_arrow_tail)
        else {
            return;
        };
        if receiver.kind() != "identifier" {
            return;
        }
        let text = node_text(receiver, self.source);
        if is_capitalized_name(&text) {
            self.push_ref(owner_id, &text, EdgeKind::References, receiver);
        }
    }

    /// Rust writes an enum variant as a path: read (`Mode::A`,
    /// `mode::Mode::B`, `xs.map(Mode::C)`), matched (`Mode::C(x) =>`,
    /// `Mode::D { .. } =>`), or `Self::A` in an impl (upstream #2328). The
    /// receiver, the segment before the member, is referenced where it is
    /// written. A lowercase receiver is a module and a lowercase member a
    /// function (`util::take`, `Foo::new`); a call's callee (`Mode::C(1)`) and
    /// a struct literal's name are linked to their member already; the prefix
    /// of a longer path and a `use` tree name no member.
    fn extract_rust_variant_ref(&mut self, node: SyntaxNode<'tree>, owner_id: &str) {
        let kind = node.kind();
        if kind != "scoped_identifier" && kind != "scoped_type_identifier" {
            return;
        }
        let Some(parent) = node.parent() else { return };
        let excluded = if kind == "scoped_type_identifier" {
            parent.kind() != "struct_pattern"
        } else {
            RUST_NON_MEMBER_PATH_PARENTS.contains(&parent.kind())
        };
        if excluded {
            return;
        }
        if parent.kind() == "call_expression"
            && child_by_field(parent, "function")
                .is_some_and(|callee| callee.start_byte() == node.start_byte())
        {
            return;
        }
        let Some(member) = child_by_field(node, "name") else {
            return;
        };
        let mut receiver = child_by_field(node, "path");
        if let Some(path) = receiver
            && path.kind() == "scoped_identifier"
        {
            receiver = child_by_field(path, "name");
        }
        let Some(receiver) = receiver.filter(|receiver| receiver.kind() == "identifier") else {
            return;
        };
        if !node_text(member, self.source)
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
        {
            return;
        }
        let mut text = node_text(receiver, self.source);
        if text == "Self" {
            text = self
                .spec
                .get_receiver_type(node, self.source)
                .unwrap_or_default();
        }
        if is_capitalized_name(&text) {
            self.push_ref(owner_id, &text, EdgeKind::References, receiver);
        }
    }

    /// The name a supertype clause's `target` is referenced by (upstream
    /// `supertypeName`, `8f8f04b7`): in TypeScript and Java a `generic_type`
    /// (`Store<string>`, `ns.Other<number>`, `Base<Integer>`) by its first
    /// named child that is not its `type_arguments`, since the index holds
    /// `Store`, never `Store<string>`; any other type by its own text.
    fn supertype_name(&self, target: SyntaxNode<'tree>) -> String {
        if matches!(
            self.spec.language(),
            Language::TypeScript | Language::Tsx | Language::Java
        ) && target.kind() == "generic_type"
            && let Some(name) = target
                .named_children(&mut target.walk())
                .find(|child| child.kind() != "type_arguments")
        {
            return node_text(name, self.source);
        }
        node_text(target, self.source)
    }

    /// A Kotlin `user_type`'s path, every segment joined by `.` and its type
    /// arguments left out (`Outer.Inner` of `Outer.Inner<T>`), with the node
    /// its first segment is written at; the type's own text when it has no
    /// segment.
    fn kotlin_user_type_path(&self, user_type: SyntaxNode<'tree>) -> (String, SyntaxNode<'tree>) {
        self.kotlin_user_type_segments(user_type)
            .unwrap_or_else(|| (node_text(user_type, self.source), user_type))
    }

    /// [`Self::kotlin_user_type_path`], `None` for a type with no segment.
    fn kotlin_user_type_segments(
        &self,
        user_type: SyntaxNode<'tree>,
    ) -> Option<(String, SyntaxNode<'tree>)> {
        let segments: Vec<SyntaxNode<'tree>> = user_type
            .named_children(&mut user_type.walk())
            .filter(|c| matches!(c.kind(), "type_identifier" | "identifier"))
            .collect();
        let first = *segments.first()?;
        let path = segments
            .iter()
            .map(|segment| node_text(*segment, self.source))
            .collect::<Vec<_>>()
            .join(".");
        Some((path, first))
    }

    /// A Kotlin object expression, `object : Api.Listener { … }` or `object :
    /// Base(x), Runnable { … }` (upstream #3051
    /// `extractKotlinObjectLiteral`): an anonymous class, as Java's `new T()
    /// { … }` is. The class, `<Listener$anon@line>`, extends each supertype
    /// as written (the dotted path, type arguments left out), the code
    /// around it instantiates the class it builds, else its first supertype,
    /// also as written, and its body's declarations are its members. The
    /// header (a constructor's arguments, a `by` delegate) runs in the
    /// enclosing scope: walked as a body when `in_body`, else by the
    /// declaration walk. False, with nothing done, for one without a body.
    fn extract_kotlin_object_literal(&mut self, node: SyntaxNode<'tree>, in_body: bool) -> bool {
        let Some(body) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "class_body")
        else {
            return false;
        };
        // kotlin-ng groups the specifiers under `delegation_specifiers`.
        let mut specs: Vec<SyntaxNode<'tree>> = Vec::new();
        for child in node.named_children(&mut node.walk()) {
            match child.kind() {
                "delegation_specifier" => specs.push(child),
                "delegation_specifiers" => specs.extend(
                    child
                        .named_children(&mut child.walk())
                        .filter(|spec| spec.kind() == "delegation_specifier"),
                ),
                _ => {}
            }
        }
        // (path as written, where its first segment is, whether built)
        let mut supertypes: Vec<(String, SyntaxNode<'tree>, bool)> = Vec::new();
        for spec in &specs {
            let holder = spec.named_children(&mut spec.walk()).find(|child| {
                matches!(
                    child.kind(),
                    "constructor_invocation" | "explicit_delegation"
                )
            });
            let owner = holder.unwrap_or(*spec);
            let user_type = owner
                .named_children(&mut owner.walk())
                .find(|child| child.kind() == "user_type");
            if let Some((path, at)) = user_type.and_then(|ut| self.kotlin_user_type_segments(ut)) {
                let built = holder.is_some_and(|h| h.kind() == "constructor_invocation");
                supertypes.push((path, at, built));
            }
        }
        for spec in &specs {
            self.walk_kotlin_object_header(*spec, in_body);
        }
        let primary = supertypes
            .iter()
            .find(|(_, _, built)| *built)
            .or_else(|| supertypes.first());
        let short_name = primary.map_or("Object", |(path, _, _)| {
            path.rsplit('.').next().unwrap_or(path)
        });
        let name = format!("<{short_name}$anon@{}>", node.start_position().row + 1);
        if let (Some((path, at, _)), Some(owner_id)) = (primary, self.node_stack.last().cloned()) {
            self.push_ref(&owner_id, path, EdgeKind::Instantiates, *at);
        }
        let Some(class_node) = self.create_node(NodeKind::Class, &name, node, NodeExtra::default())
        else {
            for child in body.named_children(&mut body.walk()) {
                self.walk_kotlin_object_header(child, in_body);
            }
            return true;
        };
        for (path, at, _) in &supertypes {
            self.push_ref(&class_node.id, path, EdgeKind::Extends, *at);
        }
        self.node_stack.push(class_node.id.clone());
        for child in body.named_children(&mut body.walk()) {
            self.visit_node(child);
        }
        self.node_stack.pop();
        true
    }

    /// Part of a Kotlin object expression the enclosing scope runs, walked
    /// as a body when `in_body`, else by the declaration walk.
    fn walk_kotlin_object_header(&mut self, header: SyntaxNode<'tree>, in_body: bool) {
        if in_body {
            self.visit_body_node(header);
        } else {
            self.visit_node(header);
        }
    }

    fn extract_inheritance(&mut self, node: SyntaxNode<'tree>, class_id: &str) {
        // G5 (upstream `61153f96`) — Objective-C `@interface Sub : Base <P, Q>`
        // extends its superclass and implements each adopted protocol.
        if node.kind() == "class_interface" && self.spec.language() == Language::ObjC {
            if let Some(superclass) = child_by_field(node, "superclass") {
                let name = node_text(superclass, self.source);
                self.push_ref(class_id, &name, EdgeKind::Extends, superclass);
            }
            for arguments in node.named_children(&mut node.walk()) {
                if arguments.kind() != "parameterized_arguments" {
                    continue;
                }
                for type_name in arguments.named_children(&mut arguments.walk()) {
                    let protocol = type_name
                        .named_children(&mut type_name.walk())
                        .find(|c| matches!(c.kind(), "type_identifier" | "identifier"));
                    if let Some(protocol) = protocol {
                        let name = node_text(protocol, self.source);
                        self.push_ref(class_id, &name, EdgeKind::Implements, protocol);
                    }
                }
            }
            return;
        }
        if self.spec.language() == Language::Dart {
            self.extract_dart_supertypes(node, class_id);
            return;
        }
        if self.spec.language() == Language::Pascal {
            self.extract_pascal_parents(node, class_id);
            return;
        }
        for child in node.named_children(&mut node.walk()) {
            // G25 (upstream `e97012eb`, #2726) — a TypeScript interface's
            // `extends A, ns.B, Repo<T>` is an `extends_type_clause`: each of
            // its `type`s is a supertype, a parameterized one named by its
            // `name` (`Repo`, never `Repo<T>`), a qualified one as written.
            if child.kind() == "extends_type_clause"
                && matches!(self.spec.language(), Language::TypeScript | Language::Tsx)
            {
                for target in child.children_by_field_name("type", &mut child.walk()) {
                    let named = if target.kind() == "generic_type" {
                        child_by_field(target, "name").unwrap_or(target)
                    } else {
                        target
                    };
                    self.push_ref(
                        class_id,
                        &node_text(named, self.source),
                        EdgeKind::Extends,
                        target,
                    );
                }
            }
            if matches!(
                child.kind(),
                "extends_clause" | "superclass" | "extends_interfaces"
            ) {
                // Scala keeps `extends A[X] with B with C` in one clause. Walk
                // every parent and normalize generic/qualified type shapes;
                // the generic first-child fallback loses all `with` mixins.
                if self.spec.language() == Language::Scala && child.kind() == "extends_clause" {
                    for target in child.named_children(&mut child.walk()) {
                        if let Some(name) = crate::lang::scala_base_type_name(target, self.source) {
                            self.push_ref(class_id, &name, EdgeKind::Extends, target);
                        }
                    }
                } else if let Some(types) = type_list(child) {
                    // Java's `interface I extends A, B` wraps them in a
                    // `type_list` (upstream `tree-sitter.ts`): one each, a
                    // parameterized one (`Store<T>`) by its type.
                    for target in types.named_children(&mut types.walk()) {
                        let name = self.supertype_name(target);
                        self.push_ref(class_id, &name, EdgeKind::Extends, target);
                    }
                } else if let Some(target) = child.named_child(0) {
                    // Java's `extends Base<Integer>` names `Base`.
                    let name = self.supertype_name(target);
                    self.push_ref(class_id, &name, EdgeKind::Extends, target);
                }
            }
            if matches!(child.kind(), "implements_clause" | "super_interfaces") {
                // Java's `implements A, B` is a `type_list`, read type by type.
                let list = type_list(child).unwrap_or(child);
                for iface in list.named_children(&mut list.walk()) {
                    let name = self.supertype_name(iface);
                    self.push_ref(class_id, &name, EdgeKind::Implements, iface);
                }
            }
            // tree-sitter.ts:3445-3465 — Kotlin `class Foo : Bar(), Baz`:
            // each delegation_specifier wraps a user_type (interface) or
            // constructor_invocation > user_type (superclass call); the upstream
            // emits `extends` for both, named by every segment of the type
            // (`Outer.Inner` of `: Outer.Inner()`, upstream #3051), its type
            // arguments left out. kotlin-ng groups them under a
            // delegation_specifiers container.
            if child.kind() == "delegation_specifiers" {
                self.extract_inheritance(child, class_id);
            }
            if child.kind() == "delegation_specifier" {
                let user_type = child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "user_type")
                    .or_else(|| {
                        child
                            .named_children(&mut child.walk())
                            .find(|c| c.kind() == "constructor_invocation")
                            .and_then(|inv| {
                                inv.named_children(&mut inv.walk())
                                    .find(|c| c.kind() == "user_type")
                            })
                    });
                if let Some(user_type) = user_type {
                    let (name, at) = self.kotlin_user_type_path(user_type);
                    self.push_ref(class_id, &name, EdgeKind::Extends, at);
                }
            }
            // tree-sitter.ts:3467-3483 — Swift `class Sub: Base, Proto`:
            // inheritance_specifier > user_type > type_identifier, all
            // emitted as `extends`.
            if child.kind() == "inheritance_specifier" {
                let type_id = child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "user_type")
                    .and_then(|ut| {
                        ut.named_children(&mut ut.walk())
                            .find(|c| c.kind() == "type_identifier")
                    });
                if let Some(type_id) = type_id {
                    self.push_ref(
                        class_id,
                        &node_text(type_id, self.source),
                        EdgeKind::Extends,
                        type_id,
                    );
                }
                // #1170 — Solidity `contract Token is IERC20, Ownable`: the
                // inheritance_specifier's `ancestor` field is a `user_defined_type`
                // (not the Swift `user_type`), whose LAST `identifier` descendant is
                // the base name. Shape-guarded on `user_defined_type` so the Swift
                // path above is untouched. The resolver promotes Extends→Implements
                // for interface targets.
                if let Some(base) = child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "user_defined_type")
                {
                    if let Some(name_node) = base
                        .named_children(&mut base.walk())
                        .filter(|c| c.kind() == "identifier")
                        .last()
                    {
                        self.push_ref(
                            class_id,
                            &node_text(name_node, self.source),
                            EdgeKind::Extends,
                            name_node,
                        );
                    }
                }
            }
            if child.kind() == "class_heritage" {
                // G26 — tree-sitter-javascript's heritage is `extends` and one
                // expression, no clause: a name or a member expression
                // (`React.Component`) is the supertype as written; a call
                // (`extends mixin(Base)`) builds a class and names none.
                if matches!(self.spec.language(), Language::JavaScript | Language::Jsx) {
                    for target in child.named_children(&mut child.walk()) {
                        if matches!(target.kind(), "identifier" | "member_expression") {
                            self.push_ref(
                                class_id,
                                &node_text(target, self.source),
                                EdgeKind::Extends,
                                target,
                            );
                        }
                    }
                }
                self.extract_inheritance(child, class_id);
            }
            // G10 (upstream `1244c621`, #2397) — Go embedding: a struct's
            // field without a name (`*Head`, `pkg.Base`, `Box[T]`) and an
            // interface's lone named type are supertypes.
            if self.spec.language() == Language::Go {
                match child.kind() {
                    "field_declaration_list" => self.extract_inheritance(child, class_id),
                    "field_declaration" => {
                        let named = child
                            .named_children(&mut child.walk())
                            .any(|c| c.kind() == "field_identifier");
                        let embedded = (!named)
                            .then(|| {
                                go_embedded_type_name(child_by_field(child, "type"), self.source)
                            })
                            .flatten();
                        if let Some(type_id) = embedded {
                            let name = node_text(type_id, self.source);
                            self.push_ref(class_id, &name, EdgeKind::Extends, type_id);
                        }
                    }
                    "type_elem" => {
                        let terms: Vec<_> = child
                            .named_children(&mut child.walk())
                            .filter(|c| c.kind() != "comment")
                            .collect();
                        let embedded = match terms.as_slice() {
                            [term] => go_embedded_type_name(Some(*term), self.source),
                            _ => None,
                        };
                        if let Some(type_id) = embedded {
                            let name = node_text(type_id, self.source);
                            self.push_ref(class_id, &name, EdgeKind::Extends, type_id);
                        }
                    }
                    _ => {}
                }
            }
            // G7 — PHP `class S extends Base implements A, B` and
            // `interface I extends J, K`: every listed name, by its last `\`
            // segment (the name a class is stored under and a `use` brings
            // into scope).
            if self.spec.language() == Language::Php
                && matches!(child.kind(), "base_clause" | "class_interface_clause")
            {
                let kind = if child.kind() == "base_clause" {
                    EdgeKind::Extends
                } else {
                    EdgeKind::Implements
                };
                for parent in child.named_children(&mut child.walk()) {
                    if !matches!(parent.kind(), "name" | "qualified_name") {
                        continue;
                    }
                    let text = node_text(parent, self.source);
                    let name = text.rsplit('\\').next().unwrap_or(&text).trim();
                    if !name.is_empty() {
                        let name = name.to_string();
                        self.push_ref(class_id, &name, kind, parent);
                    }
                }
            }
            // G6 (upstream v1.0.1) — Python `class Flask(Scaffold, mixins.Mixin)`:
            // each identifier or dotted base in the argument list is a
            // supertype; `metaclass=M` (a keyword argument) is not. A
            // parameterized base, `class Leaf(Base[str])`, is a `subscript`
            // whose value names the class (upstream `3fca009e`); a
            // subscript of a subscript (`Base[int][str]`) and any other
            // computed base name none.
            if child.kind() == "argument_list" && node.kind() == "class_definition" {
                for base in child.named_children(&mut child.walk()) {
                    let base = if base.kind() == "subscript" {
                        match child_by_field(base, "value") {
                            Some(value) => value,
                            None => continue,
                        }
                    } else {
                        base
                    };
                    if matches!(base.kind(), "identifier" | "attribute") {
                        let name = node_text(base, self.source);
                        self.push_ref(class_id, &name, EdgeKind::Extends, base);
                    }
                }
            }
            // G1 (upstream `b712e4de`) — C# `class Store : BaseStore, IStore`:
            // one `base_list` holds the base class and the interfaces alike, so
            // every entry is an `extends` ref and the resolver promotes the
            // ones that bind an interface. An enum's `: byte` is a
            // `predefined_type`, never a supertype.
            if child.kind() == "base_list" && self.spec.language() == Language::CSharp {
                for base in child.named_children(&mut child.walk()) {
                    let base = if base.kind() == "primary_constructor_base_type" {
                        match child_by_field(base, "type") {
                            Some(ty) => ty,
                            None => continue,
                        }
                    } else {
                        base
                    };
                    if let Some(name) = crate::lang::csharp_base_type_name(base, self.source) {
                        self.push_ref(class_id, &name, EdgeKind::Extends, base);
                    }
                }
            }
            // #1043 — C++ `class D : public Base<int>, ns::Tpl<T>`: base_class_clause
            // (a C++-grammar-only node kind) holds base refs as type_identifier /
            // qualified_identifier / template_type. access_specifier (public/…),
            // `virtual`, and attribute_declaration are naturally skipped by keying
            // on the accepted kinds. Template args are stripped to the base name.
            if child.kind() == "base_class_clause" {
                for base in child.named_children(&mut child.walk()) {
                    if matches!(
                        base.kind(),
                        "type_identifier" | "qualified_identifier" | "template_type"
                    ) {
                        let name = strip_cpp_template_args(&node_text(base, self.source));
                        self.push_ref(class_id, &name, EdgeKind::Extends, base);
                    }
                }
            }
        }
    }

    /// G12 (upstream #2145, `0ff11b36`) — Dart `class C extends B with M1, M2
    /// implements I`. tree-sitter-dart keeps the base and the `with` mixins in
    /// `superclass`, the interfaces in `interfaces`, an enum's mixins in a
    /// `mixins` of its own, and `class A = B with M implements I;` in a
    /// `mixin_application`. The base is `extends`; every mixin and interface
    /// is `implements`. A mixin's `on` constraint is no supertype.
    /// G20 (upstream `extractPascalInheritance`): the parents a Pascal
    /// `class(TBase, IFoo)` or `interface(IBase)` names. A class extends the
    /// first and implements the rest; an interface extends its parent. A
    /// parent is named as written, its type arguments left out
    /// (`TList<Integer>` is `TList`, `Vcl.Forms.TForm` stays dotted). A head
    /// the tree reads with errors (`class sealed(TBase)`), and a parent of
    /// another shape (`specialize TList<T>`), name none; an error in the
    /// body, after the head, leaves the head's parents named.
    fn extract_pascal_parents(&mut self, node: SyntaxNode<'tree>, class_id: &str) {
        if !matches!(node.kind(), "declClass" | "declIntf") || !pascal_head_reads_cleanly(node) {
            return;
        }
        let interface = node.kind() == "declIntf";
        let parents: Vec<SyntaxNode<'tree>> = node
            .children_by_field_name("parent", &mut node.walk())
            .filter(|parent| parent.kind() == "typeref")
            .collect();
        for (at, parent) in parents.into_iter().enumerate() {
            let Some(name) = pascal_parent_name(parent, self.source) else {
                continue;
            };
            let kind = if at == 0 || interface {
                EdgeKind::Extends
            } else {
                EdgeKind::Implements
            };
            self.push_ref(class_id, &name, kind, parent);
        }
    }

    fn extract_dart_supertypes(&mut self, node: SyntaxNode<'tree>, class_id: &str) {
        for child in node.named_children(&mut node.walk()) {
            match child.kind() {
                "superclass" | "mixin_application" => {
                    // The base is the first `type`; its type arguments are a
                    // `type_arguments` inside it.
                    let base = child
                        .named_children(&mut child.walk())
                        .find(|c| c.kind() == "type")
                        .and_then(crate::lang::dart_supertype_name);
                    if let Some(base) = base {
                        let name = node_text(base, self.source);
                        self.push_ref(class_id, &name, EdgeKind::Extends, base);
                    }
                    self.extract_dart_supertypes(child, class_id);
                }
                "mixin_application_class" => self.extract_dart_supertypes(child, class_id),
                "mixins" | "interfaces" => {
                    for entry in child.named_children(&mut child.walk()) {
                        if let Some(name_node) = crate::lang::dart_supertype_name(entry) {
                            let name = node_text(name_node, self.source);
                            self.push_ref(class_id, &name, EdgeKind::Implements, name_node);
                        }
                    }
                }
                _ => {}
            }
        }
        // The type an extension is `on` is one it depends on (`extension
        // ReportX on Report`, `on List<Report>`): no supertype, a
        // `references` ref, as a C# extension method's `this Report r` gets
        // (upstream #2327).
        if node.kind() == "extension_declaration" {
            let on_types: Vec<_> = node
                .children_by_field_name("class", &mut node.walk())
                .collect();
            for on_type in on_types {
                self.push_dart_type_refs(on_type, class_id);
            }
        }
    }

    fn extract_type_annotations(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        let language = self.spec.language();
        if !has_type_annotation_refs(language) {
            return;
        }
        match language {
            Language::Kotlin => {
                self.extract_kotlin_type_annotations(node, node_id);
                return;
            }
            Language::CSharp => {
                self.extract_csharp_type_annotations(node, node_id);
                return;
            }
            Language::Php => {
                self.extract_php_type_annotations(node, node_id);
                return;
            }
            Language::Dart => {
                self.extract_dart_type_annotations(node, node_id);
                return;
            }
            Language::Swift => {
                // A Swift parameter is not under a field of its function; its
                // type is the parameter's own `type` field.
                for child in node.named_children(&mut node.walk()) {
                    if child.kind() == "parameter"
                        && let Some(ty) = child_by_field(child, "type")
                    {
                        self.extract_type_refs_from_subtree(ty, node_id);
                    }
                }
            }
            _ => {}
        }
        // Scala curries (`def f(a)(implicit m: M)`), and the typeclass usually
        // sits in a later list, so every parameter list is read; the bounds of
        // its type parameters (`[A: Monoid]`, `[F <: Base]`) are the other way
        // Scala requires a type.
        if language == Language::Scala {
            for child in node.named_children(&mut node.walk()) {
                if matches!(child.kind(), "parameters" | "type_parameters") {
                    self.extract_type_refs_from_subtree(child, node_id);
                }
            }
            if let Some(return_type) = child_by_field(node, "return_type") {
                self.extract_type_refs_from_subtree(return_type, node_id);
            }
            return;
        }
        if let Some(params) = child_by_field(node, self.spec.params_field()) {
            self.extract_type_refs_from_subtree(params, node_id);
        }
        if let Some(return_type) = child_by_field(node, self.spec.return_field()) {
            self.extract_type_refs_from_subtree(return_type, node_id);
        }
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "type_annotation" {
                self.extract_type_refs_from_subtree(child, node_id);
            }
        }
    }

    fn extract_variable_type_annotation(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "type_annotation" {
                self.extract_type_refs_from_subtree(child, node_id);
            }
        }
    }

    /// C# writes no `type_identifier` leaves, so only its type positions are
    /// walked (upstream `extractCsharpTypeRefs`): a property's `type`, a
    /// method's `returns`, a field's `variable_declaration` type, and each
    /// parameter's `type`. A parameter's name is never one of them.
    fn extract_csharp_type_annotations(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        if let Some(ty) = child_by_field(node, "type").or_else(|| child_by_field(node, "returns")) {
            self.csharp_type_refs(ty, node_id);
        }
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "variable_declaration"
                && let Some(ty) = child_by_field(child, "type")
            {
                self.csharp_type_refs(ty, node_id);
            }
        }
        if let Some(params) = child_by_field(node, "parameters") {
            for param in params.named_children(&mut params.walk()) {
                if param.kind() == "parameter"
                    && let Some(ty) = child_by_field(param, "type")
                {
                    self.csharp_type_refs(ty, node_id);
                }
            }
        }
    }

    /// A C# subtree known to be in a type position (upstream
    /// `walkCsharpTypePosition`): an identifier names a type, a qualified name
    /// by its last segment, a tuple element by its type alone; a built-in is
    /// skipped. A `global::` alias contributes only its name.
    fn csharp_type_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        match node.kind() {
            "predefined_type" => {}
            "identifier" => {
                let name = node_text(node, self.source);
                if !name.is_empty() && !is_builtin_type(&name) {
                    self.push_ref(from_node_id, &name, EdgeKind::References, node);
                }
            }
            "qualified_name" => {
                let text = node_text(node, self.source);
                let last = text.rsplit('.').next().unwrap_or(&text).trim();
                if !last.is_empty() && !is_builtin_type(last) {
                    let last = last.to_string();
                    self.push_ref(from_node_id, &last, EdgeKind::References, node);
                }
            }
            "tuple_element" | "alias_qualified_name" => {
                let field = if node.kind() == "tuple_element" {
                    "type"
                } else {
                    "name"
                };
                if let Some(inner) = child_by_field(node, field) {
                    self.csharp_type_refs(inner, from_node_id);
                }
            }
            _ => {
                for child in node.named_children(&mut node.walk()) {
                    self.csharp_type_refs(child, from_node_id);
                }
            }
        }
    }

    /// PHP type hints (upstream `extractPhpTypeRefs`): each parameter's type,
    /// and the return or property type written directly under the
    /// declaration. A `$name` is never a type node.
    fn extract_php_type_annotations(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "formal_parameters" {
                for param in child.named_children(&mut child.walk()) {
                    for part in param.named_children(&mut param.walk()) {
                        if is_php_type_kind(part.kind()) {
                            self.php_type_refs(part, node_id);
                        }
                    }
                }
            } else if is_php_type_kind(child.kind()) {
                self.php_type_refs(child, node_id);
            }
        }
    }

    /// A PHP subtree known to be a type: a `name` names a class unless it is a
    /// pseudo-type, a qualified name by its last `\` segment, a primitive is
    /// skipped.
    fn php_type_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        match node.kind() {
            "primitive_type" => {}
            "name" | "qualified_name" => {
                let text = node_text(node, self.source);
                let last = text.rsplit('\\').next().unwrap_or(&text).trim();
                if !last.is_empty() && !is_php_pseudo_type(last) {
                    let last = last.to_string();
                    self.push_ref(from_node_id, &last, EdgeKind::References, node);
                }
            }
            _ => {
                for child in node.named_children(&mut node.walk()) {
                    self.php_type_refs(child, from_node_id);
                }
            }
        }
    }

    /// Dart (upstream's Dart path): a method's inner signature, or a field's
    /// declaration, is walked whole, since names are `identifier` and only
    /// types are `type_identifier`. A redirecting factory's target is a
    /// constructed class and perhaps its constructor (`= _Impl.create`); only
    /// an UpperCamel name there is a type.
    fn extract_dart_type_annotations(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        // A function's body names types of its own, which the body walk
        // takes (upstream #2360's body branch); the signature is walked here.
        let node = match node.kind() {
            "method_declaration" | "function_declaration" => {
                child_by_field(node, "signature").unwrap_or(node)
            }
            _ => node,
        };
        let signature = if node.kind() == "method_signature" {
            node.named_children(&mut node.walk())
                .find(|child| {
                    matches!(
                        child.kind(),
                        "function_signature"
                            | "getter_signature"
                            | "setter_signature"
                            | "constructor_signature"
                            | "factory_constructor_signature"
                            | "redirecting_factory_constructor_signature"
                    )
                })
                .unwrap_or(node)
        } else {
            node
        };
        if signature.kind() == "redirecting_factory_constructor_signature" {
            // KEEP-RUST: this grammar writes the target as a `type` of the
            // signature (`= p.Impl.named` one holding `p` and `Impl`, with
            // `named` an identifier beside it; the `<T>` of `= Impl<T>` a
            // `type_arguments` inside it), upstream's as `type_identifier`s
            // of the signature itself (#2380).
            for child in signature.named_children(&mut signature.walk()) {
                let parts: Vec<SyntaxNode<'tree>> = if child.kind() == "type" {
                    child.named_children(&mut child.walk()).collect()
                } else {
                    vec![child]
                };
                for part in parts {
                    if part.kind() != "type_identifier"
                        || crate::lang::dart_writes_a_type(&node_text(part, self.source))
                    {
                        self.extract_type_refs_from_subtree(part, node_id);
                    }
                }
            }
            return;
        }
        self.extract_type_refs_from_subtree(signature, node_id);
    }

    /// kotlin-ng writes a function's types as unnamed children: each
    /// parameter's after its name, the return type after the parameter list.
    /// An extension receiver, before the name, is not a parameter type.
    fn extract_kotlin_type_annotations(&mut self, node: SyntaxNode<'tree>, node_id: &str) {
        if node.kind() != "function_declaration" {
            return;
        }
        let mut after_parameters = false;
        for child in node.named_children(&mut node.walk()) {
            match child.kind() {
                "function_value_parameters" => {
                    for param in child.named_children(&mut child.walk()) {
                        if param.kind() == "parameter" {
                            self.kotlin_types_among_children(param, node_id);
                        }
                    }
                    after_parameters = true;
                }
                "function_body" => break,
                kind if after_parameters && is_kotlin_type_kind(kind) => {
                    self.kotlin_type_refs(child, node_id);
                }
                _ => {}
            }
        }
    }

    fn kotlin_types_among_children(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        for child in node.named_children(&mut node.walk()) {
            if is_kotlin_type_kind(child.kind()) {
                self.kotlin_type_refs(child, from_node_id);
            }
        }
    }

    /// A kotlin-ng `user_type` is named by its last identifier (`a.b.C` is
    /// `C`); its type arguments are types of their own.
    fn kotlin_type_refs(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        if node.kind() == "user_type" {
            let last = node
                .named_children(&mut node.walk())
                .filter(|child| child.kind() == "identifier")
                .last();
            if let Some(name) = last {
                let type_name = node_text(name, self.source);
                if !is_builtin_type(&type_name) {
                    self.push_ref(from_node_id, &type_name, EdgeKind::References, name);
                }
            }
            for child in node.named_children(&mut node.walk()) {
                if child.kind() == "type_arguments" {
                    self.kotlin_type_refs(child, from_node_id);
                }
            }
            return;
        }
        for child in node.named_children(&mut node.walk()) {
            self.kotlin_type_refs(child, from_node_id);
        }
    }

    fn extract_type_refs_from_subtree(&mut self, node: SyntaxNode<'tree>, from_node_id: &str) {
        // Java writes `java.util.List` as nested `scoped_type_identifier`s over
        // `type_identifier`s; only the last segment names the type.
        if node.kind() == "scoped_type_identifier" && self.spec.language() == Language::Java {
            let last = node
                .named_children(&mut node.walk())
                .filter(|child| child.kind() == "type_identifier")
                .last();
            if let Some(name) = last {
                self.extract_type_refs_from_subtree(name, from_node_id);
            }
            return;
        }
        if node.kind() == "type_identifier" {
            let type_name = node_text(node, self.source);
            if !is_builtin_type(&type_name) {
                self.push_ref(from_node_id, &type_name, EdgeKind::References, node);
            }
            return;
        }
        for child in node.named_children(&mut node.walk()) {
            self.extract_type_refs_from_subtree(child, from_node_id);
        }
    }

    fn extract_decorators_for(&mut self, decl_node: SyntaxNode<'tree>, decorated_id: &str) {
        for child in decl_node.named_children(&mut decl_node.walk()) {
            self.consider_decorator(child, decorated_id);
            // #1170 — a Solidity header `modifier_invocation` (`function f() onlyOwner`,
            // `constructor() ERC20(...)`) is a named child of the decl outside the
            // `body` field, so the body walker never reaches it. Emit a Calls ref
            // (NOT Decorates) named by its first identifier so flow traversal rides
            // the modifier guard / base-constructor chain. Shape-guarded so other
            // languages are untouched.
            if child.kind() == "modifier_invocation" {
                if let Some(ident) = child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "identifier")
                {
                    let name = node_text(ident, self.source);
                    if !name.is_empty() {
                        self.push_ref(decorated_id, &name, EdgeKind::Calls, child);
                    }
                }
            }
            // tree-sitter.ts:2940-2948 — Java/Kotlin/C#/Swift annotations and
            // attributes nest INSIDE a `modifiers` child; descend one level so
            // they are not silently dropped.
            if child.kind() == "modifiers" {
                for inner in child.named_children(&mut child.walk()) {
                    self.consider_decorator(inner, decorated_id);
                }
            }
        }
        // #2382 — a Dart member's annotations are written inside the wrappers
        // around it (its `member_declaration`, a bodiless member's
        // `declaration`), before it.
        if self.spec.language() == Language::Dart {
            let wrappers = crate::lang::dart_member_wrappers(decl_node);
            if !wrappers.is_empty() {
                let mut inner = decl_node;
                for wrapper in wrappers {
                    for prefix in crate::lang::dart_prefix(wrapper, inner) {
                        self.consider_decorator(prefix, decorated_id);
                    }
                    inner = wrapper;
                }
                return;
            }
        }
        let mut sibling = named_sibling_before_run(decl_node);
        while let Some(current) = sibling {
            if current.kind() != "decorator"
                && current.kind() != "annotation"
                && current.kind() != "marker_annotation"
            {
                break;
            }
            self.consider_decorator(current, decorated_id);
            sibling = current.prev_named_sibling();
        }
    }

    fn consider_decorator(&mut self, node: SyntaxNode<'tree>, decorated_id: &str) {
        if !matches!(
            node.kind(),
            "decorator" | "annotation" | "marker_annotation" | "attribute"
        ) {
            return;
        }
        let mut target = None;
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "call_expression" {
                target = child_by_field(child, "function").or_else(|| child.named_child(0));
                break;
            }
            if matches!(
                child.kind(),
                "identifier"
                    | "member_expression"
                    | "scoped_identifier"
                    | "navigation_expression"
                    | "user_type"
                    | "type_identifier"
            ) {
                target = Some(child);
                break;
            }
            // KEEP-RUST: this grammar writes a dotted Dart annotation's name
            // as a `qualified_name` node (`@meta.immutable`, `@Riverpod.scoped`,
            // `@p.Foo.named(…)`), which is recorded by its last name, as
            // upstream records it (#2390).
            if child.kind() == "qualified_name" && self.spec.language() == Language::Dart {
                target = Some(child);
                break;
            }
        }
        let Some(target) = target else { return };
        let mut name = node_text(target, self.source);
        if let Some(idx) = name.find('<') {
            name.truncate(idx);
        }
        if let Some(idx) = name.rfind(['.', ':']) {
            name = name[idx + 1..].trim_start_matches([':', '.']).to_string();
        }
        let name = name.trim();
        if !name.is_empty() {
            self.push_ref(decorated_id, name, EdgeKind::Decorates, node);
        }
    }

    fn extract_name(&self, node: SyntaxNode<'tree>) -> String {
        if let Some(name) = self.spec.resolve_name(node, self.source) {
            return name;
        }
        if let Some(name_node) = child_by_field(node, self.spec.name_field()) {
            let resolved = unwrap_declarator_name(name_node);
            if resolved.kind() == "operator_cast" {
                if let Some(type_id) = resolved
                    .named_children(&mut resolved.walk())
                    .find(|c| c.kind() == "type_identifier")
                {
                    return format!("operator {}", node_text(type_id, self.source));
                }
            }
            if resolved.kind() == "dot_index_expression" {
                if let Some(field) = child_by_field(resolved, "field") {
                    return node_text(field, self.source);
                }
            }
            if resolved.kind() == "method_index_expression" {
                if let Some(method) = child_by_field(resolved, "method") {
                    return node_text(method, self.source);
                }
            }
            return node_text(resolved, self.source);
        }
        if node.kind() == "method_signature" {
            for child in node.named_children(&mut node.walk()) {
                if matches!(
                    child.kind(),
                    "function_signature"
                        | "getter_signature"
                        | "setter_signature"
                        | "constructor_signature"
                        | "factory_constructor_signature"
                ) {
                    for inner in child.named_children(&mut child.walk()) {
                        if inner.kind() == "identifier" {
                            return node_text(inner, self.source);
                        }
                    }
                }
            }
        }
        if matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return "<anonymous>".to_string();
        }
        for child in node.named_children(&mut node.walk()) {
            if matches!(
                child.kind(),
                "identifier" | "type_identifier" | "simple_identifier" | "constant"
            ) {
                return node_text(child, self.source);
            }
        }
        "<anonymous>".to_string()
    }

    fn resolve_body(&self, node: SyntaxNode<'tree>) -> Option<SyntaxNode<'tree>> {
        self.spec
            .resolve_body(node, self.spec.body_field())
            .or_else(|| child_by_field(node, self.spec.body_field()))
    }

    /// Qualified name for a method defined out-of-line via a receiver qualifier
    /// (`Type::method() {}`). The declarator spells the receiver RELATIVE to the
    /// enclosing namespace, so the active C++ namespace prefix must compose in —
    /// `namespace sim { Output ManifestStartup::Apply() {} }` otherwise indexes as
    /// `ManifestStartup::Apply` while its own class node carries
    /// `sim::ManifestStartup`, and qualified call sites never resolve (#1310).
    ///
    /// The source may legally re-spell part or all of the namespace path
    /// (`namespace sim { void sim::M::f() {} }`), so the receiver is anchored at
    /// the first prefix segment it names: everything before that anchor comes
    /// from the prefix, the receiver supplies the rest. `namespace_prefix` is only
    /// ever non-empty for C++, so every other receiver language (Go, Rust,
    /// Kotlin, Lua) passes through unchanged.
    fn compose_receiver_qualified_name(&self, receiver: &str, name: &str) -> String {
        let base = format!("{receiver}::{name}");
        if self.namespace_prefix.is_empty() {
            return base;
        }
        let receiver_head = receiver.split("::").next().unwrap_or(receiver);
        let anchor = self
            .namespace_prefix
            .iter()
            .position(|segment| segment == receiver_head);
        let prefix = &self.namespace_prefix[..anchor.unwrap_or(self.namespace_prefix.len())];
        if prefix.is_empty() {
            base
        } else {
            format!("{}::{base}", prefix.join("::"))
        }
    }

    fn build_qualified_name(&self, name: &str) -> String {
        let mut parts: Vec<&str> = self.namespace_prefix.iter().map(String::as_str).collect();
        for node_id in &self.node_stack {
            // An object literal hung on a path qualifies what it holds by that
            // path (`window.App::init`), which already carries its own scope.
            if let Some(path) = self.object_path_owners.get(node_id) {
                parts.clear();
                parts.push(path);
                continue;
            }
            if let Some(node) = self.nodes.iter().find(|node| &node.id == node_id) {
                if node.kind != NodeKind::File {
                    parts.push(node.name.as_str());
                }
            }
        }
        parts.push(name);
        parts.join("::")
    }

    fn is_inside_class_like_node(&self) -> bool {
        let Some(parent_id) = self.node_stack.last() else {
            return false;
        };
        self.nodes.iter().any(|node| {
            &node.id == parent_id
                && matches!(
                    node.kind,
                    NodeKind::Class
                        | NodeKind::Struct
                        | NodeKind::Union
                        | NodeKind::Interface
                        | NodeKind::Trait
                        | NodeKind::Enum
                        | NodeKind::Module
                        // A Java or Kotlin enum constant with a body of its
                        // own (upstream #2194, see `extract_enum`).
                        | NodeKind::EnumMember
                )
        })
    }

    fn maybe_capture_fn_refs(&mut self, node: SyntaxNode<'tree>, node_type: &str) {
        let Some(spec) = crate::function_ref::fn_ref_spec(self.spec.language()) else {
            return;
        };
        let Some((mode, field)) = crate::function_ref::dispatch_rule(spec, node_type) else {
            return;
        };
        let Some(from_node_id) = self.node_stack.last().cloned() else {
            return;
        };
        for cand in
            crate::function_ref::capture_fn_ref_candidates(node, mode, field, spec, self.source)
        {
            self.fn_ref_candidates.push((cand, from_node_id.clone()));
        }
    }

    /// Candidates-only scan of a top-level var-initializer subtree, halting at
    /// nested functions and past the subtrees `walked`, which the body walker
    /// has already been through (upstream's `walked` set). Ports
    /// `scanFnRefSubtree` (tree-sitter.ts:392-409).
    fn scan_fn_ref_subtree(&mut self, node: SyntaxNode<'tree>, depth: u32, walked: &[usize]) {
        if crate::function_ref::fn_ref_spec(self.spec.language()).is_none() || depth > 12 {
            return;
        }
        if walked.contains(&node.id()) {
            return;
        }
        let node_type = node.kind();
        if depth > 0
            && (has_type(self.spec.function_types(), node_type)
                || matches!(
                    node_type,
                    "arrow_function"
                        | "function_definition"
                        | "function_expression"
                        | "lambda_literal"
                        | "lambda_expression"
                ))
        {
            return;
        }
        self.maybe_capture_fn_refs(node, node_type);
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                self.scan_fn_ref_subtree(child, depth + 1, walked);
            }
        }
    }

    /// Gate captured function-value candidates and push survivors as
    /// `function_ref` references. Receiver-qualified (`obj.method`),
    /// `this.<member>`, and `::` candidates always flush: their target is gated
    /// later through the ordinary precise method resolver. C-family file-scope
    /// candidates in an ungated mode bypass the name gate, as do `skip_gate`
    /// candidates (PHP HOF strings). Every other bare name must be a
    /// function/method defined in this file, a Python class defined in this
    /// file, or an imported name.
    /// Ports `flushFnRefCandidates` (tree-sitter.ts:429-521) from the upstream
    /// TS/JS gate, adapted here across languages.
    fn flush_fn_ref_candidates(&mut self) {
        if self.fn_ref_candidates.is_empty() {
            return;
        }
        let candidates = std::mem::take(&mut self.fn_ref_candidates);
        let Some(spec) = crate::function_ref::fn_ref_spec(self.spec.language()) else {
            return;
        };
        let address_of_only = crate::function_ref::is_address_of_only(spec);

        let mut defined_here: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for n in &self.nodes {
            if matches!(n.kind, NodeKind::Function | NodeKind::Method)
                || (self.spec.language() == Language::Python && n.kind == NodeKind::Class)
            {
                defined_here.insert(n.name.as_str());
            }
        }
        // Import-binding names + last segment of dotted/backslashed (JVM/PHP)
        // imports (tree-sitter.ts:498-507).
        let mut imported_names: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for r in &self.unresolved_references {
            if r.reference_kind != EdgeKind::Imports || r.reference_name.is_empty() {
                continue;
            }
            if r.reference_name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            {
                imported_names.insert(r.reference_name.clone());
            } else if let Some(last) = r.reference_name.rsplit(['.', '\\']).next().filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            }) {
                imported_names.insert(last.to_string());
            }
        }

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut pending: Vec<(String, String, i64, i64)> = Vec::new();
        for (cand, from_node_id) in &candidates {
            let at_file_scope = from_node_id.starts_with("file:");
            // C++ (addressOfOnly): a BARE id qualifies only inside a file-scope
            // initializer table; elsewhere only explicit `&`/`Cls::m` forms
            // count (tree-sitter.ts:478-492).
            if address_of_only
                && !cand.explicit_ref
                && !(at_file_scope
                    && matches!(
                        cand.mode,
                        crate::function_ref::CaptureMode::Value
                            | crate::function_ref::CaptureMode::List
                    ))
            {
                continue;
            }
            // Gate by candidate shape: receiver-qualified / `this.` / `::`
            // always flush; C-family file-scope initializers (ungated_modes)
            // skip; PHP HOF strings (skip_gate) skip; everything else must be a
            // same-file fn/method, a same-file Python class, or an import.
            if !cand.name.contains('.') && !cand.name.contains("::") {
                let skip_gate = (at_file_scope
                    && crate::function_ref::mode_is_ungated(spec, cand.mode))
                    || cand.skip_gate;
                if !skip_gate
                    && !defined_here.contains(cand.name.as_str())
                    && !imported_names.contains(cand.name.as_str())
                {
                    continue;
                }
            }
            let key = format!("{from_node_id}|{}", cand.name);
            if !seen.insert(key) {
                continue;
            }
            pending.push((
                from_node_id.clone(),
                cand.name.clone(),
                cand.line,
                cand.column,
            ));
        }
        for (from_node_id, name, line, col) in pending {
            self.unresolved_references.push(UnresolvedRef {
                id: None,
                from_node_id,
                reference_name: name,
                reference_kind: EdgeKind::References,
                line,
                col,
                candidates: None,
                file_path: self.file_path.to_string(),
                language: self.spec.language(),
                is_function_ref: true,
                reference_subkind: None,
            });
        }
    }

    fn push_ref(
        &mut self,
        from_node_id: &str,
        reference_name: &str,
        kind: EdgeKind,
        node: SyntaxNode<'tree>,
    ) {
        let start = clamped_start_position(node, self.source);
        self.unresolved_references.push(UnresolvedRef {
            id: None,
            from_node_id: from_node_id.to_string(),
            reference_name: reference_name.to_string(),
            reference_kind: kind,
            line: start.row as i64 + 1,
            col: start.column as i64,
            candidates: None,
            file_path: self.file_path.to_string(),
            language: self.spec.language(),
            is_function_ref: false,
            reference_subkind: None,
        });
    }

    /// [`Self::push_ref`] at a position read elsewhere: `line` 1-based,
    /// `col` the tree's byte column.
    fn push_ref_at(
        &mut self,
        from_node_id: &str,
        reference_name: &str,
        kind: EdgeKind,
        line: u32,
        col: u32,
    ) {
        self.unresolved_references.push(UnresolvedRef {
            id: None,
            from_node_id: from_node_id.to_string(),
            reference_name: reference_name.to_string(),
            reference_kind: kind,
            line: i64::from(line),
            col: i64::from(col),
            candidates: None,
            file_path: self.file_path.to_string(),
            language: self.spec.language(),
            is_function_ref: false,
            reference_subkind: None,
        });
    }

    /// The node's prose from both places it can live — a preceding comment and
    /// a docstring inside the body — joined when both are present: they are
    /// two things the author wrote about the same symbol (upstream
    /// `docstringFor`, #1905).
    fn docstring_for(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let preceding = if self.spec.language() == Language::Dart {
            self.dart_preceding_docstring(node)
        } else {
            self.preceding_docstring(self.spec.declaration_wrapper(node).unwrap_or(node))
        }
        .filter(|text| !text.is_empty());
        let body = self.spec.body_docstring(node, self.source);
        match (preceding, body) {
            (Some(preceding), Some(body)) => Some(format!("{preceding}\n\n{body}")),
            (preceding, body) => body.or(preceding),
        }
    }

    /// #2382 / #2387 — a Dart member's dartdoc is written before the outermost
    /// wrapper tree-sitter-dart puts around it (`dart_member_wrappers`), above
    /// the annotations inside it. A comment written among those annotations,
    /// or between the annotations that open a function or method and its
    /// signature, joins it, as adjacent comments do. A class-like
    /// declaration's annotations open its own node, and the dartdoc above them
    /// is its previous sibling already.
    fn dart_preceding_docstring(&self, node: SyntaxNode<'tree>) -> Option<String> {
        let wrappers = crate::lang::dart_member_wrappers(node);
        let outer = wrappers.last().copied().unwrap_or(node);
        let mut parts: Vec<String> = self.preceding_docstring(outer).into_iter().collect();
        let mut prefixes = Vec::new();
        let mut inner = node;
        for wrapper in &wrappers {
            prefixes.push(crate::lang::dart_prefix(*wrapper, inner));
            inner = *wrapper;
        }
        for prefix in prefixes.iter().rev() {
            for child in prefix {
                if is_comment_kind(child.kind()) {
                    parts.push(clean_comment(&node_text(*child, self.source)));
                }
            }
        }
        if matches!(node.kind(), "method_declaration" | "function_declaration") {
            for child in node.named_children(&mut node.walk()) {
                if is_comment_kind(child.kind()) {
                    parts.push(clean_comment(&node_text(child, self.source)));
                } else if child.kind() != "annotation" {
                    break;
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join("\n").trim().to_string())
    }

    fn preceding_docstring(&self, node: SyntaxNode<'tree>) -> Option<String> {
        // Climb out of any wrapper(s) so a comment preceding the WHOLE construct
        // (export-, decorator-, or const-arrow-wrapped) is reachable as a
        // sibling; the inner node's own prev_named_sibling is empty in those
        // cases. Ports getPrecedingDocstring (tree-sitter-helpers.ts:101-103,
        // upstream #780 / 0df92467).
        let mut anchor = node;
        while let Some(parent) = anchor.parent() {
            if is_docstring_wrapper_type(parent.kind()) {
                anchor = parent;
            } else {
                break;
            }
        }
        let mut sibling = anchor.prev_named_sibling();
        let mut comments = Vec::new();
        while let Some(current) = sibling {
            if is_comment_kind(current.kind()) {
                comments.push(current);
                sibling = current.prev_named_sibling();
            } else {
                break;
            }
        }
        comments.reverse();
        // The comments the run opens with that belong to the line above: one
        // written after code on its line, and any that begins on the line such
        // a comment ends (upstream #2438, Go).
        let mut first = 0;
        if self.spec.docstring_skips_trailing_comments() {
            let mut end_row = None;
            for comment in &comments {
                let trails = match end_row {
                    None => follows_code_on_its_line(*comment, self.source),
                    Some(row) => comment.start_position().row == row,
                };
                if !trails {
                    break;
                }
                end_row = Some(comment.end_position().row);
                first += 1;
            }
        }
        // Walk back from the declaration: the last comment must end on the
        // line above it, and each one before joins while it ends on the line
        // the next one starts, or the line before that (upstream #2678, Go).
        if self.spec.docstring_skips_detached_comments() {
            let mut start = comments.len();
            if start > first
                && comments[start - 1].end_position().row + 1 == anchor.start_position().row
            {
                start -= 1;
                while start > first
                    && comments[start - 1].end_position().row + 1
                        >= comments[start].start_position().row
                {
                    start -= 1;
                }
            }
            first = start;
        }
        let skip_directives = self.spec.docstring_skips_directives();
        let doc_comments: Vec<_> = comments[first..]
            .iter()
            .filter(|comment| {
                !skip_directives || !is_go_comment_directive(&node_text(**comment, self.source))
            })
            .collect();
        if doc_comments.is_empty() {
            return None;
        }
        Some(
            doc_comments
                .iter()
                .map(|comment| clean_comment(&node_text(**comment, self.source)))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string(),
        )
    }

    fn extract_rust_impl_item(&mut self, node: SyntaxNode<'tree>) {
        let Some(trait_node) = child_by_field(node, "trait") else {
            return;
        };
        let Some(target_name) = rust_impl_type_name(child_by_field(node, "type"), self.source)
        else {
            return;
        };
        let trait_name = node_text(trait_node, self.source);
        if let Some(owner_id) = self
            .nodes
            .iter()
            .find(|n| {
                n.file_path == self.file_path
                    && n.name == target_name
                    && matches!(
                        n.kind,
                        NodeKind::Struct | NodeKind::Union | NodeKind::Enum | NodeKind::Class
                    )
            })
            .map(|n| n.id.clone())
        {
            self.push_ref(&owner_id, &trait_name, EdgeKind::Implements, trait_node);
        }
    }

    /// Whether this file's capitalized JSX tags are component references:
    /// a tsx, jsx or JavaScript file's own (W7-28, OD-B46; colby's
    /// jsx-render pass reads the tags of every language that can write
    /// JSX). A Vue or Svelte `<script>` block is extracted as JavaScript, or
    /// a Vue `lang="tsx"` block as TSX, under its component's path, and
    /// colby folds the block into the component's language, whose tags it
    /// does not read: a file an embedded extractor reads records none.
    fn reads_jsx_tags(&self) -> bool {
        matches!(
            self.spec.language(),
            Language::Tsx | Language::Jsx | Language::JavaScript
        ) && crate::embedded::detect_embedded_language(self.file_path).is_none()
    }

    fn extract_jsx_component_ref(&mut self, node: SyntaxNode<'tree>) {
        if !self.reads_jsx_tags() {
            return;
        }
        let Some(from_id) = self.node_stack.last().cloned() else {
            return;
        };
        let tag = first_descendant_matching(node, |kind| {
            matches!(
                kind,
                "identifier" | "nested_identifier" | "member_expression"
            )
        });
        let Some(tag) = tag else { return };
        let name = node_text(tag, self.source);
        let component = name.rsplit('.').next().unwrap_or(name.as_str()).trim();
        if component
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_uppercase())
        {
            self.push_ref(&from_id, component, EdgeKind::References, tag);
        }
    }
}

/// The `type_list` a heritage clause wraps its types in (tree-sitter-java's
/// `super_interfaces` and `extends_interfaces`), when it has one.
fn type_list(clause: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    clause
        .named_children(&mut clause.walk())
        .find(|child| child.kind() == "type_list")
}

fn strip_erlang_arity(name: &str) -> &str {
    let Some((base, tail)) = name.rsplit_once('/') else {
        return name;
    };
    if !base.is_empty()
        && (1..=3).contains(&tail.len())
        && tail.bytes().all(|byte| byte.is_ascii_digit())
    {
        base
    } else {
        name
    }
}

fn is_erlang_mfa_call(name: &str) -> bool {
    matches!(
        name,
        "spawn"
            | "spawn_link"
            | "spawn_monitor"
            | "spawn_opt"
            | "apply"
            | "erlang::spawn"
            | "erlang::spawn_link"
            | "erlang::spawn_monitor"
            | "erlang::spawn_opt"
            | "erlang::apply"
            | "proc_lib::spawn"
            | "proc_lib::spawn_link"
            | "proc_lib::spawn_opt"
            | "proc_lib::start"
            | "proc_lib::start_link"
            | "timer::apply_after"
            | "timer::apply_interval"
            | "rpc::call"
            | "rpc::cast"
            | "rpc::async_call"
            | "erpc::call"
            | "erpc::cast"
    )
}

/// Whether an array declarator declares objects rather than pointers or
/// references: its innermost declarator is a plain identifier.
fn cpp_object_array(node: SyntaxNode<'_>) -> bool {
    let mut element = child_by_field(node, "declarator");
    while let Some(current) = element.filter(|e| e.kind() == "array_declarator") {
        element = child_by_field(current, "declarator");
    }
    element.is_some_and(|e| e.kind() == "identifier")
}

fn non_comment_children(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
    node.named_children(&mut node.walk())
        .filter(|child| child.kind() != "comment")
        .collect()
}

/// The constructions an array initializer list implies: each innermost
/// element by its own arity (a braced element by its entry count, a scalar by
/// one), nested lists level by level, and one default construction where the
/// literal size leaves elements over. Unbraced multidimensional layouts need
/// type information and claim no remainder.
fn cpp_array_element_constructions<'tree>(
    list: SyntaxNode<'tree>,
    depth: usize,
    dimensions: &[Option<usize>],
    out: &mut Vec<(usize, SyntaxNode<'tree>)>,
) {
    let entries = non_comment_children(list);
    let mut elided = false;
    for entry in &entries {
        if depth + 1 < dimensions.len() {
            if entry.kind() == "initializer_list" {
                cpp_array_element_constructions(*entry, depth + 1, dimensions, out);
            } else {
                elided = true;
            }
        } else if entry.kind() == "initializer_list" {
            out.push((non_comment_children(*entry).len(), *entry));
        } else {
            out.push((1, *entry));
        }
    }
    let left_over = dimensions
        .get(depth)
        .copied()
        .flatten()
        .is_some_and(|size| size > entries.len());
    if !elided && (entries.is_empty() || left_over) {
        out.push((0, list));
    }
}

#[derive(Default)]
struct NodeExtra {
    docstring: Option<String>,
    signature: Option<String>,
    visibility: Option<String>,
    is_exported: bool,
    is_async: bool,
    is_static: bool,
    is_abstract: bool,
    decorators: Vec<String>,
    type_parameters: Vec<String>,
    return_type: Option<String>,
    qualified_name: Option<String>,
    /// A value no other scope names by this name, a local or an object hung
    /// on a dotted path: it reads values, but no value read reaches it
    /// (upstream #2363 `valueTarget = false`).
    local_value: bool,
    /// Where the node ends instead of where its tree node ends: a C++
    /// class-like node of a file walked in brace scopes ends at its body's
    /// `}` (upstream #2426 `cppBodyEnd`).
    end: Option<(i64, i64)>,
}

/// An object key's name as written, a string key's quotes dropped (upstream
/// `objectKeyName`).
fn object_key_name(key: SyntaxNode<'_>, source: &str) -> String {
    let text = node_text(key, source);
    let text = text.strip_prefix(['\'', '"', '`']).unwrap_or(&text);
    text.strip_suffix(['\'', '"', '`'])
        .unwrap_or(text)
        .to_string()
}

fn js_object_member_name(node: SyntaxNode<'_>, source: &str) -> Option<String> {
    let raw = match node.kind() {
        "identifier" | "property_identifier" | "shorthand_property_identifier" => {
            node_text(node, source)
        }
        "string" => node_text(node, source)
            .trim_matches(['\'', '"'])
            .to_string(),
        _ => return None,
    };
    let name = raw.trim();
    (!name.is_empty()
        && name
            .chars()
            .all(|ch| ch == '_' || ch == '$' || ch.is_ascii_alphanumeric()))
    .then(|| name.to_string())
}

/// The object literal a store-initializer call returns through one of its
/// function arguments — `create((set, get) => ({ … }))` — descending through
/// nested call arguments so middleware wrappers are unwrapped
/// (`create(persist((set, get) => ({ … }), { … }))`). Keyed purely on AST
/// shape, never on library names (upstream `findInitializerReturnedObject`).
fn initializer_returned_object(call: SyntaxNode<'_>, depth: usize) -> Option<SyntaxNode<'_>> {
    if depth > 4 {
        return None;
    }
    let arguments = child_by_field(call, "arguments")?;
    let arguments = arguments
        .named_children(&mut arguments.walk())
        .collect::<Vec<_>>();
    arguments
        .into_iter()
        .find_map(|argument| match argument.kind() {
            "arrow_function" | "function_expression" => function_returned_object(argument),
            "call_expression" => initializer_returned_object(argument, depth + 1),
            _ => None,
        })
}

/// The callees on the path from the store initializer `source` declares as
/// `name` to the function whose returned object holds its inline actions —
/// the path [`initializer_returned_object`] takes — or `None` when `source`
/// declares no such store. The parser decides what is a call, so a comment, a
/// string or a type argument naming a factory is never a callee:
/// `createSelectors(create<S>()(persist((set) => ({ … }))))` yields
/// `["createSelectors", "create", "persist"]`.
pub fn js_store_initializer_callees(
    source: &str,
    language: Language,
    name: &str,
) -> Option<Vec<String>> {
    let grammar: tree_sitter::Language = match language {
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::JavaScript | Language::Jsx => tree_sitter_javascript::LANGUAGE.into(),
        _ => return None,
    };
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&grammar).ok()?;
    let tree = parser.parse(source, None)?;
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if node.kind() == "variable_declarator"
            && child_by_field(node, "name").is_some_and(|n| node_text(n, source) == name)
        {
            let value = child_by_field(node, "value").filter(|v| v.kind() == "call_expression")?;
            let mut path = Vec::new();
            return initializer_callee_path(value, 0, source, &mut path).then_some(path);
        }
        pending.extend(node.named_children(&mut node.walk()));
    }
    None
}

/// [`initializer_returned_object`]'s search, recording each call's callee
/// while it descends; `true` once a function argument returns an object.
fn initializer_callee_path(
    call: SyntaxNode<'_>,
    depth: usize,
    source: &str,
    path: &mut Vec<String>,
) -> bool {
    if depth > 4 {
        return false;
    }
    let mark = path.len();
    path.push(callee_text(call, source));
    if let Some(arguments) = child_by_field(call, "arguments") {
        for argument in arguments.named_children(&mut arguments.walk()) {
            let found = match argument.kind() {
                "arrow_function" | "function_expression" => {
                    function_returned_object(argument).is_some()
                }
                "call_expression" => initializer_callee_path(argument, depth + 1, source, path),
                _ => false,
            };
            if found {
                return true;
            }
        }
    }
    path.truncate(mark);
    false
}

/// A call's callee as written, `create` or `zs.create`; a curried
/// `create<S>()(…)` is named by its innermost callee. Type arguments are a
/// separate field and never part of it.
fn callee_text(call: SyntaxNode<'_>, source: &str) -> String {
    let mut callee = child_by_field(call, "function");
    while let Some(inner) = callee.filter(|c| c.kind() == "call_expression") {
        callee = child_by_field(inner, "function");
    }
    callee.map(|c| node_text(c, source)).unwrap_or_default()
}

/// The closest function enclosing `node`: a store's factory closure.
fn nearest_function_ancestor(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let mut current = node.parent();
    while let Some(candidate) = current {
        if matches!(
            candidate.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return Some(candidate);
        }
        current = candidate.parent();
    }
    None
}

/// The object literal a function returns: the `=> ({ … })` arrow form or a
/// top-level `return { … }` of a block body.
fn function_returned_object(function: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    fn as_object(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
        match node.kind() {
            "object" | "object_expression" => Some(node),
            "parenthesized_expression" => node
                .named_children(&mut node.walk())
                .collect::<Vec<_>>()
                .into_iter()
                .find_map(as_object),
            _ => None,
        }
    }
    let body = child_by_field(function, "body")?;
    if let Some(object) = as_object(body) {
        return Some(object);
    }
    if body.kind() != "statement_block" {
        return None;
    }
    let statements = body.named_children(&mut body.walk()).collect::<Vec<_>>();
    statements
        .into_iter()
        .filter(|statement| statement.kind() == "return_statement")
        .find_map(|statement| {
            statement
                .named_children(&mut statement.walk())
                .collect::<Vec<_>>()
                .into_iter()
                .find_map(as_object)
        })
}

/// Whether `text` starts with the word `word`: what follows is no ASCII word
/// character (a JavaScript `^word\b`).
fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word).is_some_and(|rest| {
        !rest
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Whether an object literal declares an inline function member — an action
/// map, unlike a setup store's all-shorthand `return { foo, bar }`.
fn object_has_inline_functions(object: SyntaxNode<'_>) -> bool {
    object
        .named_children(&mut object.walk())
        .any(|member| match member.kind() {
            "method_definition" => true,
            "pair" => child_by_field(member, "value").is_some_and(|value| {
                matches!(value.kind(), "arrow_function" | "function_expression")
            }),
            _ => false,
        })
}

/// A call's or construction's callee name: an identifier's text, else a
/// member expression's property (`Vuex.Store` gives `Store`); empty for
/// any other callee.
fn callee_property_name(callee: SyntaxNode<'_>, source: &str) -> String {
    match callee.kind() {
        "identifier" => node_text(callee, source),
        "member_expression" => {
            node_text(child_by_field(callee, "property").unwrap_or(callee), source)
        }
        _ => String::new(),
    }
}

/// The object of endpoint definitions of a `createApi({ endpoints: (build)
/// => ({…}) })` or `api.injectEndpoints({ endpoints(build) { return {…} } })`
/// call (upstream `findRtkEndpointsObject`): the first `endpoints` member of
/// an object argument, a function or method whose returned object it is.
/// `None` for any other call, and when that first `endpoints` returns none.
fn rtk_endpoints_object<'t>(call: SyntaxNode<'t>, source: &str) -> Option<SyntaxNode<'t>> {
    let callee = child_by_field(call, "function")?;
    if !matches!(
        callee_property_name(callee, source).as_str(),
        "createApi" | "injectEndpoints"
    ) {
        return None;
    }
    let arguments = child_by_field(call, "arguments")?;
    for argument in arguments.named_children(&mut arguments.walk()) {
        if !matches!(argument.kind(), "object" | "object_expression") {
            continue;
        }
        for member in argument.named_children(&mut argument.walk()) {
            match member.kind() {
                "pair" => {
                    if !child_by_field(member, "key")
                        .is_some_and(|key| node_text(key, source) == "endpoints")
                    {
                        continue;
                    }
                    if let Some(function) = child_by_field(member, "value").filter(|value| {
                        matches!(value.kind(), "arrow_function" | "function_expression")
                    }) {
                        return function_returned_object(function);
                    }
                }
                "method_definition"
                    if child_by_field(member, "name")
                        .is_some_and(|name| node_text(name, source) == "endpoints") =>
                {
                    return function_returned_object(member);
                }
                _ => {}
            }
        }
    }
    None
}

/// The handler of an RTK Query endpoint's builder call (upstream
/// `rtkEndpointHandler`): in the first object argument that has a function
/// member (`key: () => …`, `key: function () {…}` or `key() {…}`), the
/// `queryFn`, else the `query`, else the first; the later of two members of
/// one key. `None` when no object argument has a function member.
fn rtk_endpoint_handler<'t>(call: SyntaxNode<'t>, source: &str) -> Option<SyntaxNode<'t>> {
    let arguments = child_by_field(call, "arguments")?;
    for argument in arguments.named_children(&mut arguments.walk()) {
        if !matches!(argument.kind(), "object" | "object_expression") {
            continue;
        }
        let (mut query_fn, mut query, mut first) = (None, None, None);
        for member in argument.named_children(&mut argument.walk()) {
            let (function, key) = match member.kind() {
                "pair" => {
                    let Some(value) = child_by_field(member, "value").filter(|value| {
                        matches!(value.kind(), "arrow_function" | "function_expression")
                    }) else {
                        continue;
                    };
                    (value, child_by_field(member, "key"))
                }
                "method_definition" => (member, child_by_field(member, "name")),
                _ => continue,
            };
            match key.map(|key| node_text(key, source)).as_deref() {
                Some("queryFn") => query_fn = Some(function),
                Some("query") => query = Some(function),
                _ => {}
            }
            first.get_or_insert(function);
        }
        if let Some(handler) = query_fn.or(query).or(first) {
            return Some(handler);
        }
    }
    None
}

/// Whether `name` reads as an RTK Query generated hook (upstream
/// `RTK_HOOK_NAME_RE`, `^use[A-Z][A-Za-z0-9]*(?:Query|Mutation)$`):
/// `useGetPostsQuery`, `useLazyGetPostsQuery`, `useAddPostMutation`.
pub fn is_rtk_hook_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("use") else {
        return false;
    };
    rest.starts_with(|c: char| c.is_ascii_uppercase())
        && rest.bytes().all(|b| b.is_ascii_alphanumeric())
        && ((rest.len() > "Query".len() && rest.ends_with("Query"))
            || (rest.len() > "Mutation".len() && rest.ends_with("Mutation")))
}

/// The names of a Vue store's collections (upstream
/// `VUE_STORE_COLLECTION_NAMES`).
fn is_vue_store_collection_name(name: &str) -> bool {
    matches!(name, "actions" | "mutations" | "getters")
}

/// The `actions`, `mutations` and `getters` objects written in a Vue store's
/// call (upstream `findVueStoreCollectionObjects`): `defineStore({…})`,
/// `defineStore('id', {…})`, `createStore({…})`, `new Vuex.Store({…})`,
/// `new Store({…})`, from every object argument.
fn vue_store_collection_objects<'t>(call: SyntaxNode<'t>, source: &str) -> Vec<SyntaxNode<'t>> {
    let mut collections = Vec::new();
    let Some(callee) =
        child_by_field(call, "function").or_else(|| child_by_field(call, "constructor"))
    else {
        return collections;
    };
    if !matches!(
        callee_property_name(callee, source).as_str(),
        "defineStore" | "createStore" | "Store"
    ) {
        return collections;
    }
    let Some(arguments) = child_by_field(call, "arguments") else {
        return collections;
    };
    for argument in arguments.named_children(&mut arguments.walk()) {
        if matches!(argument.kind(), "object" | "object_expression") {
            push_vue_store_collections(argument, source, &mut collections);
        }
    }
    collections
}

/// The object values of a store config's `actions`, `mutations` and
/// `getters` keys, written as such (a quoted `'actions'` is no key of them,
/// as upstream compares the key's text).
fn push_vue_store_collections<'t>(
    config: SyntaxNode<'t>,
    source: &str,
    collections: &mut Vec<SyntaxNode<'t>>,
) {
    for member in config.named_children(&mut config.walk()) {
        if member.kind() != "pair" {
            continue;
        }
        if !child_by_field(member, "key")
            .is_some_and(|key| is_vue_store_collection_name(&node_text(key, source)))
        {
            continue;
        }
        if let Some(value) = child_by_field(member, "value")
            .filter(|value| matches!(value.kind(), "object" | "object_expression"))
        {
            collections.push(value);
        }
    }
}

/// Whether `source` holds at least two different words of upstream's
/// `VUE_STORE_FILE_SIGNAL` (`defineStore`, `createStore`, `Vuex`,
/// `mutations`, `actions`, `getters`, `namespaced`), each a whole word as
/// JavaScript's `\b` bounds it: a run of ASCII letters, digits and `_`.
/// The Vuex pass reads a store file by the same words (`isStoreFile`).
pub fn reads_like_vue_store(source: &str) -> bool {
    const SIGNALS: [&str; 7] = [
        "defineStore",
        "createStore",
        "Vuex",
        "mutations",
        "actions",
        "getters",
        "namespaced",
    ];
    let mut seen = [false; SIGNALS.len()];
    let mut seen_count = 0;
    for word in source
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
    {
        if let Some(index) = SIGNALS.iter().position(|signal| *signal == word)
            && !seen[index]
        {
            seen[index] = true;
            seen_count += 1;
            if seen_count >= 2 {
                return true;
            }
        }
    }
    false
}

/// The first `limit` UTF-16 code units of `text`, as JavaScript's
/// `slice(0, limit)` keeps them; a surrogate pair the cut splits leaves a
/// lone high surrogate, which upstream's SQLite binding stores as U+FFFD.
fn utf16_prefix(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut prefix = String::new();
    for c in text.chars() {
        if units + c.len_utf16() > limit {
            if units < limit {
                prefix.push(char::REPLACEMENT_CHARACTER);
            }
            break;
        }
        units += c.len_utf16();
        prefix.push(c);
    }
    prefix
}

/// The call's callee name when it is a bare identifier or `pkg::fn` (yields
/// `fn`). Ports `calleeName` (r.ts:44-54).
fn r_callee_name(call: SyntaxNode<'_>, source: &str) -> Option<String> {
    let f = child_by_field(call, "function")?;
    match f.kind() {
        "identifier" => Some(node_text(f, source)),
        "namespace_operator" => child_by_field(f, "rhs").map(|rhs| node_text(rhs, source)),
        _ => None,
    }
}

/// First positional argument's value node of a call. Ports `firstArgValue`.
fn r_first_arg_value(call: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let args = child_by_field(call, "arguments")?;
    args.named_children(&mut args.walk())
        .find(|a| a.kind() == "argument")
        .and_then(|a| child_by_field(a, "value"))
}

/// Text of a string node's content, or an identifier's text. Ports
/// `literalOrIdentifier` (r.ts:70-82).
fn r_literal_or_identifier(node: Option<SyntaxNode<'_>>, source: &str) -> Option<String> {
    let node = node?;
    match node.kind() {
        "identifier" => Some(node_text(node, source)),
        "string" => Some(
            node.named_children(&mut node.walk())
                .find(|c| c.kind() == "string_content")
                .map(|c| node_text(c, source))
                .unwrap_or_default(),
        ),
        _ => None,
    }
}

/// ALL_CAPS or DOTTED.CAPS top-level assignment names a constant (r.ts:42).
fn is_r_constant_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.' || c == '_')
}

/// The UTF-16 code units of an initializer a value's signature keeps,
/// upstream's `slice(0, 100)`.
const VALUE_SIGNATURE_UNITS: usize = 100;

/// A value's signature as upstream writes it, `= ${text.slice(0, 100)}`
/// with `...` when the text's `length` is 100 or more, both in UTF-16 code
/// units as JavaScript counts a string: 50 CJK characters keep no `...`,
/// and a pair the cut splits is written U+FFFD ([`utf16_prefix`]).
fn utf16_signature(text: &str) -> String {
    let init = utf16_prefix(text, VALUE_SIGNATURE_UNITS);
    let ellipsis = if text.encode_utf16().nth(VALUE_SIGNATURE_UNITS - 1).is_some() {
        "..."
    } else {
        ""
    };
    format!("= {init}{ellipsis}")
}

/// A value's signature, [`utf16_signature`] of its initializer: `= ` for an
/// empty one.
fn value_signature(value: Option<SyntaxNode<'_>>, source: &str) -> Option<String> {
    value.map(|value| utf16_signature(&node_text(value, source)))
}

/// A Go spec's or a Nix binding's signature, [`utf16_signature`] of its
/// initializer: none for an empty one, as upstream writes none for an empty
/// `initValue`.
fn utf16_value_signature(value: Option<SyntaxNode<'_>>, source: &str) -> Option<String> {
    let text = node_text(value?, source);
    (!text.is_empty()).then(|| utf16_signature(&text))
}

/// A Ruby assignment whose left side is a `constant` (`MAX = 3`).
fn is_ruby_constant_assignment(node: SyntaxNode<'_>) -> bool {
    node.kind() == "assignment"
        && child_by_field(node, "left")
            .or_else(|| node.named_child(0))
            .is_some_and(|left| left.kind() == "constant")
}

/// Whether a C node sits inside a function definition.
fn has_c_function_ancestor(node: SyntaxNode<'_>) -> bool {
    let mut parent = node.parent();
    while let Some(current) = parent {
        if current.kind() == "function_definition" {
            return true;
        }
        parent = current.parent();
    }
    false
}

/// A Swift stored property's name and whether it is a `let` (upstream
/// `swiftPropertyInfo`); none for a computed property.
fn swift_stored_property(node: SyntaxNode<'_>, source: &str) -> Option<(String, bool)> {
    if node.named_children(&mut node.walk()).any(|child| {
        matches!(
            child.kind(),
            "computed_property" | "protocol_property_requirements"
        )
    }) {
        return None;
    }
    let pattern = child_by_field(node, "name").or_else(|| {
        node.named_children(&mut node.walk())
            .find(|child| matches!(child.kind(), "value_binding_pattern" | "pattern"))
    })?;
    let name = first_descendant_kind(pattern, "simple_identifier")
        .or_else(|| (pattern.kind() == "simple_identifier").then_some(pattern))?;
    let is_let = node
        .named_children(&mut node.walk())
        .find(|child| child.kind() == "value_binding_pattern")
        .is_some_and(|binding| node_text(binding, source).trim_start().starts_with("let"));
    Some((node_text(name, source), is_let))
}

/// A Kotlin property's code (upstream `kotlinPropertyInitializers`): the
/// expression after its `=`, its `by` delegate and its accessors, which
/// kotlin-ng nests under the declaration on either line. The declaration
/// itself (modifiers, `val` / `var`, the name and type, an extension
/// receiver) is not code. A comment after the `=` is skipped.
fn kotlin_property_initializers(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
    let mut initializers = Vec::new();
    let mut after_eq = false;
    for child in node.children(&mut node.walk()) {
        if child.is_extra() {
            continue;
        }
        if !child.is_named() {
            after_eq |= child.kind() == "=";
            continue;
        }
        if after_eq || matches!(child.kind(), "property_delegate" | "getter" | "setter") {
            initializers.push(child);
        }
        after_eq = false;
    }
    initializers
}

#[derive(Clone, Copy)]
enum KotlinPropertyScope {
    Shared,
    Instance,
}

/// Where a Kotlin property is declared (upstream `kotlinPropertyKind`): none
/// for a local (a function, lambda, initializer block, control body or
/// accessor), shared at the top level or in an `object` / companion object,
/// instance in a class.
fn kotlin_property_scope(node: SyntaxNode<'_>) -> Option<KotlinPropertyScope> {
    let mut parent = node.parent();
    while let Some(current) = parent {
        match current.kind() {
            "function_body"
            | "function_declaration"
            | "lambda_literal"
            | "anonymous_initializer"
            | "control_structure_body"
            | "getter"
            | "setter" => return None,
            "companion_object" | "object_declaration" => return Some(KotlinPropertyScope::Shared),
            "class_declaration" => return Some(KotlinPropertyScope::Instance),
            _ => {}
        }
        parent = current.parent();
    }
    Some(KotlinPropertyScope::Shared)
}

/// Whether a Scala value is declared in a `class`, `trait`, `enum` or
/// `given`, the nearest enclosing definition; an `object`'s or a top-level
/// value is shared.
fn scala_instance_scope(node: SyntaxNode<'_>) -> bool {
    let mut parent = node.parent();
    while let Some(current) = parent {
        match current.kind() {
            "class_definition" | "trait_definition" | "enum_definition" | "given_definition" => {
                return true;
            }
            "object_definition" => return false,
            _ => {}
        }
        parent = current.parent();
    }
    false
}

fn is_comment_kind(kind: &str) -> bool {
    matches!(
        kind,
        "comment" | "line_comment" | "block_comment" | "documentation_comment"
    )
}

fn is_docstring_wrapper_type(kind: &str) -> bool {
    matches!(
        kind,
        "export_statement"
            | "decorated_definition"
            | "lexical_declaration"
            | "variable_declaration"
            | "variable_declarator"
            | "ambient_declaration"
    )
}

fn clean_comment(comment: &str) -> String {
    use std::sync::OnceLock;

    static BLOCK_C_OPEN: OnceLock<Regex> = OnceLock::new();
    static BLOCK_C_CLOSE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_LUA_OPEN: OnceLock<Regex> = OnceLock::new();
    static BLOCK_LUA_CLOSE: OnceLock<Regex> = OnceLock::new();
    static LINE_SLASH: OnceLock<Regex> = OnceLock::new();
    static LINE_DASH: OnceLock<Regex> = OnceLock::new();
    static LINE_HASH: OnceLock<Regex> = OnceLock::new();
    static LINE_STAR: OnceLock<Regex> = OnceLock::new();

    let mut c = comment.trim().to_string();
    if c.starts_with("/*") {
        c = BLOCK_C_OPEN
            .get_or_init(|| Regex::new(r"^/\*+!?").expect("block-c-open regex"))
            .replace(&c, "")
            .into_owned();
        c = BLOCK_C_CLOSE
            .get_or_init(|| Regex::new(r"\*+/$").expect("block-c-close regex"))
            .replace(&c, "")
            .into_owned();
    } else if c.starts_with("--[") {
        c = BLOCK_LUA_OPEN
            .get_or_init(|| Regex::new(r"^--\[=*\[").expect("block-lua-open regex"))
            .replace(&c, "")
            .into_owned();
        c = BLOCK_LUA_CLOSE
            .get_or_init(|| Regex::new(r"\]=*\]$").expect("block-lua-close regex"))
            .replace(&c, "")
            .into_owned();
    } else if c.starts_with("(*") {
        c = c
            .strip_prefix("(*")
            .unwrap_or(&c)
            .strip_suffix("*)")
            .map_or_else(|| c.trim_start_matches("(*").to_string(), str::to_string);
    } else if c.starts_with('{') {
        c = c
            .strip_prefix('{')
            .unwrap_or(&c)
            .strip_suffix('}')
            .map_or_else(|| c.trim_start_matches('{').to_string(), str::to_string);
    }

    let c = LINE_SLASH
        .get_or_init(|| Regex::new(r"(?m)^//[/!]?\s?").expect("line-slash regex"))
        .replace_all(&c, "");
    let c = LINE_DASH
        .get_or_init(|| Regex::new(r"(?m)^--\s?").expect("line-dash regex"))
        .replace_all(&c, "");
    let c = LINE_HASH
        .get_or_init(|| Regex::new(r"(?m)^#\s?").expect("line-hash regex"))
        .replace_all(&c, "");
    let c = LINE_STAR
        .get_or_init(|| Regex::new(r"(?m)^\s*\*\s?").expect("line-star regex"))
        .replace_all(&c, "");
    c.trim().to_string()
}

fn unwrap_declarator_name<'tree>(node: SyntaxNode<'tree>) -> SyntaxNode<'tree> {
    let mut resolved = node;
    while matches!(
        resolved.kind(),
        "pointer_declarator" | "reference_declarator"
    ) {
        let Some(inner) =
            child_by_field(resolved, "declarator").or_else(|| resolved.named_child(0))
        else {
            break;
        };
        resolved = inner;
    }
    if matches!(resolved.kind(), "function_declarator" | "declarator") {
        if let Some(inner) =
            child_by_field(resolved, "declarator").or_else(|| resolved.named_child(0))
        {
            return unwrap_declarator_name(inner);
        }
    }
    resolved
}

/// The `computed_property` child of a Swift `property_declaration`, present
/// only for computed properties (SwiftUI `var body { ... }`, `{ get } / { set }`
/// accessors). Absent for stored properties, which is how the walker tells the
/// two apart (`b3f59c7`).
fn swift_computed_property_body(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    node.named_children(&mut node.walk())
        .find(|child| child.kind() == "computed_property")
}

/// The bare identifier of a Swift `(protocol_)property_declaration`. The grammar
/// nests the name under a `pattern` (which for a protocol requirement also wraps
/// a `value_binding_pattern`), so `node_text` on the pattern yields `var x`, not
/// `x`. Descend to the first `simple_identifier` to recover the bare name.
fn swift_property_identifier(node: SyntaxNode<'_>, source: &str) -> Option<String> {
    let pattern = child_by_field(node, "name")?;
    let ident = first_descendant_of_kind(pattern, "simple_identifier")?;
    Some(node_text(ident, source))
}

fn first_descendant_of_kind<'tree>(
    node: SyntaxNode<'tree>,
    kind: &str,
) -> Option<SyntaxNode<'tree>> {
    if node.kind() == kind {
        return Some(node);
    }
    node.named_children(&mut node.walk())
        .find_map(|child| first_descendant_of_kind(child, kind))
}

fn field_declarators(node: SyntaxNode<'_>) -> impl Iterator<Item = SyntaxNode<'_>> {
    let direct = node
        .named_children(&mut node.walk())
        .filter(|child| child.kind() == "variable_declarator")
        .collect::<Vec<_>>();
    let wrapped = node
        .named_children(&mut node.walk())
        .filter(|child| child.kind() == "variable_declaration")
        .flat_map(|decl| {
            decl.named_children(&mut decl.walk())
                .filter(|child| child.kind() == "variable_declarator")
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    direct.into_iter().chain(wrapped)
}

/// The class a C# declared type names, as `new T()` would name it (upstream
/// `csharpClassTypeName`, #2348): `Foo`, `List<Foo>` → `List`, `Ns.Foo` and
/// `global::Foo` → `Foo`, `Foo?` → `Foo`. Predefined, array, tuple and
/// pointer types name no class.
fn csharp_class_type_name(node: SyntaxNode<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node_text(node, source)).filter(|name| !name.is_empty()),
        "generic_name" => node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "identifier")
            .and_then(|name| csharp_class_type_name(name, source)),
        "qualified_name" | "alias_qualified_name" => {
            child_by_field(node, "name").and_then(|name| csharp_class_type_name(name, source))
        }
        "nullable_type" => {
            child_by_field(node, "type").and_then(|inner| csharp_class_type_name(inner, source))
        }
        _ => None,
    }
}

fn property_or_field_signature(node: SyntaxNode<'_>, name: &str, source: &str) -> Option<String> {
    if matches!(node.kind(), "public_field_definition" | "field_definition") {
        return match child_by_field(node, "type") {
            Some(type_node) => {
                let type_text = node_text(type_node, source);
                let type_text = type_text.trim_start_matches(':').trim_start();
                Some(format!("{type_text} {name}"))
            }
            None => Some(name.to_string()),
        };
    }
    let type_search = node
        .named_children(&mut node.walk())
        .find(|child| child.kind() == "variable_declaration")
        .unwrap_or(node);
    let type_node = type_search
        .named_children(&mut type_search.walk())
        .find(|child| {
            !matches!(
                child.kind(),
                "modifiers"
                    | "modifier"
                    | "visibility_modifier"
                    | "static_modifier"
                    | "readonly_modifier"
                    | "var_modifier"
                    | "identifier"
                    | "name"
                    | "variable_declarator"
                    | "variable_declaration"
                    | "property_element"
                    | "accessor_list"
                    | "accessors"
                    | "equals_value_clause"
                    | "marker_annotation"
                    | "annotation"
            )
        });
    type_node.map(|node| format!("{} {name}", node_text(node, source)))
}

/// Languages whose declarations' annotated types are `references` from them
/// (upstream `TYPE_ANNOTATION_LANGUAGES`, G3; ArkTS since #1186).
fn has_type_annotation_refs(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::ArkTs
            | Language::Rust
            | Language::Go
            | Language::Java
            | Language::Kotlin
            | Language::Scala
            | Language::CSharp
            | Language::Swift
            | Language::Dart
            | Language::Php
    )
}

/// The name node of the type a Go embedding names (upstream
/// `goEmbeddedTypeName`): `Base`, `pkg.Base` by `Base`, `Base[T]` by `Base`;
/// a predeclared type is none but `error`, an interface with a method that
/// an embedding brings in like any type's from outside the index (#2759).
fn go_embedded_type_name<'tree>(
    ty: Option<SyntaxNode<'tree>>,
    source: &str,
) -> Option<SyntaxNode<'tree>> {
    let ty = ty?;
    let ty = if ty.kind() == "generic_type" {
        child_by_field(ty, "type")?
    } else {
        ty
    };
    if ty.kind() == "qualified_type" {
        return child_by_field(ty, "name");
    }
    if ty.kind() != "type_identifier" {
        return None;
    }
    let name = node_text(ty, source);
    (name == "error" || !is_go_predeclared_type(&name)).then_some(ty)
}

/// Whether a comment is a directive Go tools read, which go doc leaves out
/// of a doc comment's text (go/ast's `isDirective`, upstream #2679): a `//`
/// comment with no space after the slashes that is `//line `, `//extern ` or
/// `//export ` followed by text, or that opens with a lowercase word, a colon
/// and a lowercase letter or digit, like `//go:embed static` or
/// `//nolint:errcheck`. Reads ASCII bytes only, at most the comment's length.
fn is_go_comment_directive(comment: &str) -> bool {
    let Some(text) = comment.strip_prefix("//") else {
        return false;
    };
    if ["line ", "extern ", "export "]
        .iter()
        .any(|keyword| text.starts_with(keyword))
    {
        return true;
    }
    let bytes = text.as_bytes();
    let word = bytes
        .iter()
        .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        .count();
    word > 0
        && bytes.get(word) == Some(&b':')
        && bytes
            .get(word + 1)
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Whether code comes before `node` on the line it starts on.
fn follows_code_on_its_line(node: SyntaxNode<'_>, source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut at = node.start_byte();
    while at > 0 && matches!(bytes[at - 1], b' ' | b'\t') {
        at -= 1;
    }
    at > 0 && !matches!(bytes[at - 1], b'\n' | b'\r')
}

/// The names a type name written bare inside a Go type declaration can mean
/// without naming another type (upstream `goDeclaredNames`): the
/// declaration's own type parameters, and its own name, which in a recursive
/// type is the declaration itself.
fn go_declared_names(decl: SyntaxNode<'_>, source: &str) -> HashSet<String> {
    let mut names = go_type_parameter_names(decl, source);
    if let Some(name) = child_by_field(decl, "name") {
        names.insert(node_text(name, source));
    }
    names
}

/// The type parameters a Go type declaration declares: `T` and `K` in `type
/// Store[T any, K comparable] …` (upstream `goTypeParameterNames`).
fn go_type_parameter_names(decl: SyntaxNode<'_>, source: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Some(list) = child_by_field(decl, "type_parameters") {
        for declaration in list.named_children(&mut list.walk()) {
            for child in declaration.named_children(&mut declaration.walk()) {
                if child.kind() == "identifier" {
                    names.insert(node_text(child, source));
                }
            }
        }
    }
    names
}

/// Push onto `out`, in source order, the name nodes of the types `ty` names
/// (upstream `collectGoTypeNames`): every `type_identifier` in it but Go's
/// predeclared types and, written bare, the `declared` names of the
/// declaration it is written in. The name of a `pkg.Name` is that package's,
/// whatever this one declares. One visit per node of `ty`, on an explicit
/// stack: a type nested however deep costs its size and no call depth.
fn collect_go_type_names<'tree>(
    ty: SyntaxNode<'tree>,
    declared: &HashSet<String>,
    source: &str,
    out: &mut Vec<SyntaxNode<'tree>>,
) {
    let mut stack = vec![(ty, false)];
    while let Some((node, qualified)) = stack.pop() {
        if node.kind() == "type_identifier" {
            let text = node_text(node, source);
            if !is_go_predeclared_type(&text) && (qualified || !declared.contains(&text)) {
                out.push(node);
            }
            continue;
        }
        let qualified = node.kind() == "qualified_type";
        let children: Vec<_> = node.named_children(&mut node.walk()).collect();
        stack.extend(children.into_iter().rev().map(|child| (child, qualified)));
    }
}

/// The name nodes of the types a Go `type_spec` or `type_alias` names on its
/// right-hand side, in source order (upstream `goAliasTypeNames`, #2417 and
/// #2441): an alias's (`Event` in `type Event = mvccpb.Event`) and a defined
/// type's (`WatchResponse` in `type WatchChan <-chan WatchResponse`), each
/// where it is written, so resolution reads a package qualifier back. Not
/// the declaration's own type parameters, Go's predeclared types, or its own
/// name written bare (the declaration itself, in a recursive `type stateFn
/// func(*Lexer) stateFn`); a name written through a package is that
/// package's whatever this one declares.
fn go_alias_type_names<'tree>(node: SyntaxNode<'tree>, source: &str) -> Vec<SyntaxNode<'tree>> {
    let Some(ty) = child_by_field(node, "type") else {
        return Vec::new();
    };
    let mut names = Vec::new();
    collect_go_type_names(ty, &go_declared_names(node, source), source, &mut names);
    names
}

/// The name nodes of the types a Go struct's fields are declared with, in
/// source order (upstream `goStructFieldTypeNames`, #2655): `ResponseHeader`
/// in etcd's `Header *ResponseHeader`, `HandlersChain` in gin's `handlers
/// HandlersChain`, and every type a field's function, map, channel or
/// anonymous struct type names. `node` declares the struct (a `type_spec`,
/// or a `type_alias` of a struct literal). An embedded field's type is a
/// supertype ([`go_embedded_type_name`]), but the types it is instantiated
/// with are not: `Pod` in client-go's `listers.ResourceIndexer[*v1.Pod]`.
/// Skipped as in [`go_alias_type_names`]: the struct's own type parameters,
/// the predeclared types, and its own name written bare, which a linked
/// list's `next *node` names.
fn go_struct_field_type_names<'tree>(
    node: SyntaxNode<'tree>,
    source: &str,
) -> Vec<SyntaxNode<'tree>> {
    let mut names = Vec::new();
    let Some(fields) = child_by_field(node, "type").and_then(|ty| {
        ty.named_children(&mut ty.walk())
            .find(|child| child.kind() == "field_declaration_list")
    }) else {
        return names;
    };
    let declared = go_declared_names(node, source);
    for field in fields.named_children(&mut fields.walk()) {
        if field.kind() != "field_declaration" {
            continue;
        }
        let mut ty = child_by_field(field, "type");
        // Embedded: no field name (extract_inheritance's test).
        if !field
            .named_children(&mut field.walk())
            .any(|child| child.kind() == "field_identifier")
        {
            ty = ty
                .filter(|ty| ty.kind() == "generic_type")
                .and_then(|ty| child_by_field(ty, "type_arguments"));
        }
        if let Some(ty) = ty {
            collect_go_type_names(ty, &declared, source, &mut names);
        }
    }
    names
}

/// Go's predeclared types (upstream `GO_PREDECLARED_TYPES`).
fn is_go_predeclared_type(name: &str) -> bool {
    matches!(
        name,
        "any"
            | "bool"
            | "byte"
            | "comparable"
            | "complex64"
            | "complex128"
            | "error"
            | "float32"
            | "float64"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "rune"
            | "string"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uintptr"
    )
}

/// A capitalized Objective-C identifier names a class.
fn is_objc_class_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A selector of one bare keyword (no `:`), the only kind a chain resolver
/// reads.
fn is_word(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The PHP node kinds a type hint is written as (upstream `PHP_TYPE_NODES`).
fn is_php_type_kind(kind: &str) -> bool {
    matches!(
        kind,
        "named_type"
            | "optional_type"
            | "nullable_type"
            | "union_type"
            | "intersection_type"
            | "disjunctive_normal_form_type"
            | "primitive_type"
    )
}

/// PHP pseudo-types and relative class names that name no project class
/// (upstream `PHP_PSEUDO_TYPES`).
fn is_php_pseudo_type(name: &str) -> bool {
    matches!(
        name,
        "self"
            | "static"
            | "parent"
            | "mixed"
            | "object"
            | "iterable"
            | "callable"
            | "void"
            | "null"
            | "false"
            | "true"
            | "never"
            | "array"
            | "int"
            | "float"
            | "string"
            | "bool"
    )
}

/// The kotlin-ng node kinds a type is written as.
fn is_kotlin_type_kind(kind: &str) -> bool {
    matches!(
        kind,
        "user_type"
            | "nullable_type"
            | "function_type"
            | "parenthesized_type"
            | "non_nullable_type"
    )
}

/// Built-in and primitive type names, which name no project symbol (upstream
/// `BUILTIN_TYPE_NAMES`, one set for every language).
fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "string"
            | "number"
            | "boolean"
            | "void"
            | "null"
            | "undefined"
            | "never"
            | "any"
            | "unknown"
            | "object"
            | "symbol"
            | "bigint"
            // Rust
            | "str"
            | "bool"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "char"
            // Java, C#
            | "int"
            | "long"
            | "short"
            | "byte"
            | "float"
            | "double"
            // Go
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "float32"
            | "float64"
            | "complex64"
            | "complex128"
            | "rune"
            | "error"
            // Scala primitives and ubiquitous standard aliases
            | "Int"
            | "Long"
            | "Short"
            | "Byte"
            | "Float"
            | "Double"
            | "Boolean"
            | "Char"
            | "Unit"
            | "String"
            | "Any"
            | "AnyRef"
            | "AnyVal"
            | "Nothing"
            | "Null"
            | "true"
            | "false"
    )
}

/// Whether `name` is one identifier, `[A-Za-z_][A-Za-z0-9_]*` (upstream's
/// `/^[A-Za-z_]\w*$/`).
fn is_plain_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn strip_cpp_template_args(name: &str) -> String {
    let mut depth: i32 = 0;
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn first_descendant_kind<'tree>(node: SyntaxNode<'tree>, kind: &str) -> Option<SyntaxNode<'tree>> {
    for child in node.named_children(&mut node.walk()) {
        if child.kind() == kind {
            return Some(child);
        }
        if let Some(found) = first_descendant_kind(child, kind) {
            return Some(found);
        }
    }
    None
}

fn first_descendant_matching<'tree>(
    node: SyntaxNode<'tree>,
    predicate: impl Fn(&str) -> bool + Copy,
) -> Option<SyntaxNode<'tree>> {
    for child in node.named_children(&mut node.walk()) {
        if predicate(child.kind()) {
            return Some(child);
        }
        if let Some(found) = first_descendant_matching(child, predicate) {
            return Some(found);
        }
    }
    None
}

fn is_jsx_element_kind(kind: &str) -> bool {
    matches!(kind, "jsx_element" | "jsx_self_closing_element")
}

fn is_rust_impl_item(language: Language, kind: &str) -> bool {
    language == Language::Rust && kind == "impl_item"
}

fn normalize_parenthesized_go_conversion(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let inner = trimmed.strip_prefix('(')?.strip_suffix(')')?.trim();
    let clean = inner.trim_start_matches('*').trim();
    if clean
        .chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && clean
            .chars()
            .all(|c| c == '_' || c == '.' || c.is_ascii_alphanumeric())
    {
        Some(clean.to_string())
    } else {
        None
    }
}

fn collect_rust_use_paths<'tree>(
    node: SyntaxNode<'tree>,
    prefix: &str,
    source: &str,
    out: &mut Vec<(String, SyntaxNode<'tree>)>,
) {
    let join = |prefix: &str, segment: &str| {
        if prefix.is_empty() {
            segment.to_string()
        } else {
            format!("{prefix}::{segment}")
        }
    };
    match node.kind() {
        "identifier" => out.push((join(prefix, &node_text(node, source)), node)),
        "scoped_identifier" => {
            let full = node_text(node, source).trim().to_string();
            out.push((join(prefix, &full), node));
        }
        "scoped_use_list" => {
            let segment = child_by_field(node, "path")
                .map(|path| node_text(path, source).trim().to_string())
                .unwrap_or_default();
            let next_prefix = if segment.is_empty() {
                prefix.to_string()
            } else {
                join(prefix, &segment)
            };
            if let Some(list) = child_by_field(node, "list").or_else(|| {
                node.named_children(&mut node.walk())
                    .find(|c| c.kind() == "use_list")
            }) {
                collect_rust_use_paths(list, &next_prefix, source, out);
            }
        }
        "use_list" => {
            for child in node.named_children(&mut node.walk()) {
                collect_rust_use_paths(child, prefix, source, out);
            }
        }
        "use_as_clause" => {
            if let Some(path) = child_by_field(node, "path").or_else(|| node.named_child(0)) {
                collect_rust_use_paths(path, prefix, source, out);
            }
        }
        _ => {
            for child in node.named_children(&mut node.walk()) {
                collect_rust_use_paths(child, prefix, source, out);
            }
        }
    }
}

fn descendants_of_kind<'tree>(node: SyntaxNode<'tree>, kind: &str) -> Vec<SyntaxNode<'tree>> {
    let mut out = Vec::new();
    collect_descendants_of_kind(node, kind, &mut out);
    out
}

fn collect_descendants_of_kind<'tree>(
    node: SyntaxNode<'tree>,
    kind: &str,
    out: &mut Vec<SyntaxNode<'tree>>,
) {
    for child in node.named_children(&mut node.walk()) {
        if child.kind() == kind {
            out.push(child);
        }
        collect_descendants_of_kind(child, kind, out);
    }
}

/// The module a Lua call loads: `require`'s by upstream's rule, a project
/// loader's ([`crate::lua_loaders`], #1617) only through one plain string
/// literal ([`lua_loader_literal`]); `None` for any other call.
fn lua_require_module(
    call_node: SyntaxNode<'_>,
    source: &str,
    loaders: &crate::lua_loaders::LuaLoaders,
) -> Option<String> {
    let name =
        child_by_field(call_node, "name").or_else(|| child_by_field(call_node, "function"))?;
    if name.kind() != "identifier" || node_text(name, source) != "require" {
        if loaders.loader_functions().is_empty() {
            return None;
        }
        let callee = lua_dotted_callee(name, source)?;
        if !loaders.is_loader(&callee) {
            return None;
        }
        return lua_loader_literal(call_node, source);
    }
    let args = child_by_field(call_node, "arguments").or_else(|| call_node.named_child(1))?;
    if let Some(content) = first_descendant_kind(args, "string_content") {
        let module_name = node_text(content, source).trim().to_string();
        if !module_name.is_empty() {
            return Some(module_name);
        }
    }
    if let Some(string_node) = first_descendant_kind(args, "string") {
        let module_name = node_text(string_node, source)
            .trim()
            .trim_start_matches("[[")
            .trim_end_matches("]]")
            .trim_matches(['\'', '"'])
            .to_string();
        if !module_name.is_empty() {
            return Some(module_name);
        }
    }
    let index = first_descendant_kind(args, "dot_index_expression")
        .or_else(|| first_descendant_kind(args, "method_index_expression"));
    if let Some(index) = index {
        let field = child_by_field(index, "field").or_else(|| child_by_field(index, "method"));
        if let Some(field) = field {
            let module_name = node_text(field, source).trim().to_string();
            if !module_name.is_empty() {
                return Some(module_name);
            }
        }
    }
    None
}

/// A call's function as the dotted path of names it is written as (`Require`,
/// `Script.Load`), whatever space or comments stand between the names;
/// `None` for any other shape: a method (`A:B`), a bracket index, a call's
/// result, a parenthesized expression.
fn lua_dotted_callee(name: SyntaxNode<'_>, source: &str) -> Option<String> {
    match name.kind() {
        "identifier" => Some(node_text(name, source).to_string()),
        "dot_index_expression" => {
            let table = lua_dotted_callee(child_by_field(name, "table")?, source)?;
            let field = child_by_field(name, "field")?;
            (field.kind() == "identifier").then(|| format!("{table}.{}", node_text(field, source)))
        }
        _ => None,
    }
}

/// The module a loader call names: its first argument when that is one plain
/// string literal (`Require("m")`, `Require "m"`, `Require [[m]]`), the text
/// between the quotes trimmed, escapes as written, the other arguments
/// unread. A concatenation, a variable, a parenthesized string, a table
/// (`Require{…}`), an empty string and a Luau backtick string, interpolated
/// or not, name none.
fn lua_loader_literal(call_node: SyntaxNode<'_>, source: &str) -> Option<String> {
    let args = child_by_field(call_node, "arguments")?;
    let first = args
        .named_children(&mut args.walk())
        .find(|child| child.kind() != "comment")?;
    if first.kind() != "string"
        || node_text(first, source).starts_with('`')
        || first
            .named_children(&mut first.walk())
            .any(|child| child.kind() == "interpolation")
    {
        return None;
    }
    let content = first
        .named_children(&mut first.walk())
        .find(|child| child.kind() == "string_content")?;
    let module_name = node_text(content, source);
    let module_name = module_name.trim();
    (!module_name.is_empty()).then(|| module_name.to_string())
}

#[cfg(test)]
mod tests {
    //! Behavior tests for the generic + per-language tree-sitter walker, driven
    //! end-to-end through the public `extract_source` API (mirrors the
    //! `tests/batch_*_languages.rs` construction pattern). Each test targets a
    //! branch-heavy dispatch arm in `visit_node` / `visit_*_node` / the call and
    //! import extractors.
    use super::strip_cpp_template_args;
    use crate::extract_source;
    use codegraph_core::types::{EdgeKind, Language, Node, NodeKind, UnresolvedRef};

    fn run(file: &str, source: &str, lang: Language) -> (Vec<Node>, Vec<UnresolvedRef>) {
        let result = extract_source(file, source, Some(lang));
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        (result.nodes, result.unresolved_references)
    }

    fn has_node(nodes: &[Node], kind: NodeKind, name: &str) -> bool {
        nodes.iter().any(|n| n.kind == kind && n.name == name)
    }

    fn has_ref(refs: &[UnresolvedRef], kind: EdgeKind, name: &str) -> bool {
        refs.iter()
            .any(|r| r.reference_kind == kind && r.reference_name == name)
    }

    fn node<'a>(nodes: &'a [Node], kind: NodeKind, name: &str) -> &'a Node {
        nodes
            .iter()
            .find(|n| n.kind == kind && n.name == name)
            .unwrap_or_else(|| panic!("missing {kind:?} {name}"))
    }

    // ---- Value signatures: cut in UTF-16 code units, as upstream counts ----

    /// The three initializers a value signature is checked on, each written
    /// `open`, a body, then `close` (both ASCII), with the signature upstream
    /// writes for it, `= ${text.slice(0, 100)}` and `...` when the text's
    /// `length` is 100 or more, in UTF-16 code units:
    /// - 50 CJK characters, 150 bytes but fewer than 100 units: no `...`;
    /// - an emoji whose pair the 100th unit splits: the cut writes U+FFFD
    ///   (upstream keeps the high half, which its SQLite binding stores as
    ///   U+FFFD), then `...`;
    /// - exactly 100 ASCII units: `...`.
    fn signature_cut_values(open: &str, close: &str) -> [(String, String); 3] {
        let cjk = format!("{open}{}{close}", "中".repeat(50));
        let pad = "a".repeat(99 - open.len());
        let split = format!("{open}{pad}\u{1F600}{close}");
        let ascii = format!(
            "{open}{}{close}",
            "x".repeat(100 - open.len() - close.len())
        );
        [
            (cjk.clone(), format!("= {cjk}")),
            (split, format!("= {open}{pad}\u{FFFD}...")),
            (ascii.clone(), format!("= {ascii}...")),
        ]
    }

    /// Extracts the source `declare` writes for the three [`signature_cut_values`]
    /// bound to `CJK`, `SPLIT` and `ASCII`, and checks that each name has one
    /// signed node, with the signature upstream writes.
    #[track_caller]
    fn assert_signature_cuts(
        file: &str,
        lang: Language,
        (open, close): (&str, &str),
        declare: impl Fn(&[(&str, &str)]) -> String,
    ) {
        let values = signature_cut_values(open, close);
        let names = ["CJK", "SPLIT", "ASCII"];
        let bindings = names
            .iter()
            .zip(&values)
            .map(|(name, (text, _))| (*name, text.as_str()))
            .collect::<Vec<_>>();
        let source = declare(&bindings);
        let (nodes, _) = run(file, &source, lang);
        let signatures = names
            .iter()
            .map(|name| {
                let signatures = nodes
                    .iter()
                    .filter(|node| node.name == *name)
                    .filter_map(|node| node.signature.as_deref())
                    .collect::<Vec<_>>();
                (*name, signatures)
            })
            .collect::<Vec<_>>();
        let expected = names
            .iter()
            .zip(&values)
            .map(|(name, (_, expected))| (*name, vec![expected.as_str()]))
            .collect::<Vec<_>>();
        assert_eq!(signatures, expected, "{lang:?}\n{source}");
    }

    #[test]
    fn typescript_variable_signature_counts_utf16_units() {
        assert_signature_cuts(
            "src/values.ts",
            Language::TypeScript,
            ("\"", "\""),
            |bindings| {
                bindings
                    .iter()
                    .map(|(name, value)| format!("export const {name} = {value};\n"))
                    .collect()
            },
        );
    }

    #[test]
    fn javascript_local_object_owner_signature_counts_utf16_units() {
        assert_signature_cuts(
            "src/owners.js",
            Language::JavaScript,
            ("{f() {}, k: \"", "\"}"),
            |bindings| {
                let locals = bindings
                    .iter()
                    .map(|(name, value)| format!("  const {name} = {value};\n"))
                    .collect::<String>();
                format!("function outer() {{\n{locals}}}\n")
            },
        );
    }

    #[test]
    fn javascript_assigned_object_owner_signature_counts_utf16_units() {
        assert_signature_cuts(
            "src/globals.js",
            Language::JavaScript,
            ("{f() {}, k: \"", "\"}"),
            |bindings| {
                bindings
                    .iter()
                    .map(|(name, value)| format!("window.{name} = {value};\n"))
                    .collect()
            },
        );
    }

    #[test]
    fn rust_value_item_signature_counts_utf16_units() {
        assert_signature_cuts("src/values.rs", Language::Rust, ("\"", "\""), |bindings| {
            bindings
                .iter()
                .map(|(name, value)| format!("pub const {name}: &str = {value};\n"))
                .collect()
        });
    }

    #[test]
    fn ruby_constant_signature_counts_utf16_units() {
        assert_signature_cuts("lib/values.rb", Language::Ruby, ("\"", "\""), |bindings| {
            bindings
                .iter()
                .map(|(name, value)| format!("{name} = {value}\n"))
                .collect()
        });
    }

    #[test]
    fn c_global_signature_counts_utf16_units() {
        assert_signature_cuts("src/values.c", Language::C, ("\"", "\""), |bindings| {
            bindings
                .iter()
                .map(|(name, value)| format!("const char *{name} = {value};\n"))
                .collect()
        });
    }

    #[test]
    fn dart_constant_signature_counts_utf16_units() {
        assert_signature_cuts("lib/values.dart", Language::Dart, ("'", "'"), |bindings| {
            bindings
                .iter()
                .map(|(name, value)| format!("const {name} = {value};\n"))
                .collect()
        });
    }

    #[test]
    fn go_variable_signature_counts_utf16_units() {
        assert_signature_cuts("values.go", Language::Go, ("\"", "\""), |bindings| {
            let vars = bindings
                .iter()
                .map(|(name, value)| format!("var {name} = {value}\n"))
                .collect::<String>();
            format!("package values\n\n{vars}")
        });
    }

    #[test]
    fn python_assignment_signature_counts_utf16_units() {
        assert_signature_cuts(
            "pkg/values.py",
            Language::Python,
            ("\"", "\""),
            |bindings| {
                bindings
                    .iter()
                    .map(|(name, value)| format!("{name} = {value}\n"))
                    .collect()
            },
        );
    }

    #[test]
    fn lua_variable_signature_counts_utf16_units() {
        assert_signature_cuts("values.lua", Language::Lua, ("\"", "\""), |bindings| {
            bindings
                .iter()
                .map(|(name, value)| format!("local {name} = {value}\n"))
                .collect()
        });
    }

    #[test]
    fn nix_binding_signature_counts_utf16_units() {
        assert_signature_cuts("values.nix", Language::Nix, ("\"", "\""), |bindings| {
            let attrs = bindings
                .iter()
                .map(|(name, value)| format!("  {name} = {value};\n"))
                .collect::<String>();
            format!("{{\n{attrs}}}\n")
        });
    }

    /// A zero-width initializer, as error recovery reads `var broken = ;`.
    fn with_empty_initializer(
        source: &str,
        lang: Language,
        test: impl FnOnce(super::SyntaxNode<'_>, &str),
    ) {
        let spec = crate::lang::spec_for_language(lang).expect("grammar");
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&spec.tree_sitter_language_for_source(source))
            .expect("grammar");
        let tree = parser.parse(source, None).expect("tree");
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.is_named() && node.start_byte() == node.end_byte() {
                return test(node, source);
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        panic!("no zero-width node in {source:?}");
    }

    /// An empty initializer keeps the form `value_signature` gives it, `= `.
    #[test]
    fn value_signature_of_an_empty_initializer_is_bare() {
        with_empty_initializer(
            "package p\n\nvar broken = ;\n",
            Language::Go,
            |value, source| {
                assert_eq!(super::node_text(value, source), "");
                assert_eq!(
                    super::value_signature(Some(value), source).as_deref(),
                    Some("= ")
                );
            },
        );
        // A C global, one of its callers, reads `int broken = ;` the same way.
        let (nodes, _) = run("src/broken.c", "int broken = ;\n", Language::C);
        assert_eq!(
            node(&nodes, NodeKind::Variable, "broken")
                .signature
                .as_deref(),
            Some("= ")
        );
    }

    /// An empty initializer keeps the form `utf16_value_signature` gives
    /// it, none, as do Go's and Nix's declarations.
    #[test]
    fn utf16_value_signature_of_an_empty_initializer_is_none() {
        with_empty_initializer(
            "package p\n\nvar broken = ;\n",
            Language::Go,
            |value, source| {
                assert_eq!(super::node_text(value, source), "");
                assert_eq!(super::utf16_value_signature(Some(value), source), None);
            },
        );
        for (file, source, lang) in [
            ("broken.go", "package p\n\nvar broken = ;\n", Language::Go),
            ("broken.nix", "{\n  broken = ;\n}\n", Language::Nix),
        ] {
            let (nodes, _) = run(file, source, lang);
            assert_eq!(
                node(&nodes, NodeKind::Variable, "broken").signature,
                None,
                "{lang:?}"
            );
        }
    }

    // ---- R language (hook-driven; no R node types in the generic walker) ----

    #[test]
    fn r_extracts_named_function_class_generic_and_imports() {
        let src = r#"
library(dplyr)
source("helpers.R")
greet <- function(name) {
  paste("hi", name)
}
Animal <- setRefClass("Animal", methods = list(
  speak = function() { cat("...") }
))
setGeneric("area", function(shape) standardGeneric("area"))
setMethod("area", "Circle", function(shape) { 3.14 })
MAX_SIZE <- 100
result -> output
"#;
        let (nodes, refs) = run("src/model.R", src, Language::R);
        assert!(has_node(&nodes, NodeKind::Function, "greet"));
        assert!(has_node(&nodes, NodeKind::Class, "Animal"));
        assert!(has_node(&nodes, NodeKind::Method, "speak"));
        assert!(has_node(&nodes, NodeKind::Function, "area"));
        assert!(has_ref(&refs, EdgeKind::Imports, "dplyr"));
        assert!(has_ref(&refs, EdgeKind::Imports, "helpers.R"));
        assert!(has_node(&nodes, NodeKind::Constant, "MAX_SIZE"));
    }

    #[test]
    fn r_r6class_with_inherit_records_extends() {
        let src = r#"
Dog <- R6Class("Dog",
  inherit = Animal,
  public = list(
    bark = function() { cat("woof") }
  )
)
"#;
        let (nodes, refs) = run("src/dog.R", src, Language::R);
        assert!(has_node(&nodes, NodeKind::Class, "Dog"));
        assert!(has_node(&nodes, NodeKind::Method, "bark"));
        assert!(has_ref(&refs, EdgeKind::Extends, "Animal"));
    }

    #[test]
    fn r_ggproto_second_positional_is_parent() {
        let src = r#"
GeomFoo <- ggproto("GeomFoo", Geom,
  draw = function(self) { NULL }
)
"#;
        let (nodes, refs) = run("src/geom.R", src, Language::R);
        assert!(has_node(&nodes, NodeKind::Class, "GeomFoo"));
        assert!(has_ref(&refs, EdgeKind::Extends, "Geom"));
    }

    // ---- Scala ----

    #[test]
    fn scala_val_var_enum_and_extension() {
        let src = r#"
package demo
object Top {
  val topConst: Int = 1
  var topVar: String = "x"
}
class Holder {
  val field: Helper = Helper()
  def shout(s: String): String = s
}
enum Color { case Red, Green, Blue }
"#;
        let (nodes, _) = run("src/S.scala", src, Language::Scala);
        // #897: an object's `val`/`var` is a shared value, a class's a field.
        assert!(has_node(&nodes, NodeKind::Constant, "topConst"));
        assert!(has_node(&nodes, NodeKind::Variable, "topVar"));
        assert!(has_node(&nodes, NodeKind::Field, "field"));
        assert!(has_node(&nodes, NodeKind::EnumMember, "Red"));
        assert!(has_node(&nodes, NodeKind::EnumMember, "Blue"));
        assert!(has_node(&nodes, NodeKind::Method, "shout"));
    }

    #[test]
    fn scala_top_level_val_var_are_constant_and_variable() {
        let src = r#"
package demo
val topConst: Int = 1
var topVar: String = "x"
"#;
        let (nodes, _) = run("src/Top.scala", src, Language::Scala);
        assert!(has_node(&nodes, NodeKind::Constant, "topConst"));
        assert!(has_node(&nodes, NodeKind::Variable, "topVar"));
    }

    // ---- ArkTS (.ets) extraction tier ----

    #[test]
    fn arkts_extracts_struct_function_class_import_call() {
        let src = r#"
import { Foo } from '../foo';

function helper(): void {}

function driver(): void {
  helper()
}

@Component
struct MyView {
  build() {
    helper()
  }
}

class Model {}
"#;
        let (nodes, refs) = run("src/component.ets", src, Language::ArkTs);
        assert!(has_node(&nodes, NodeKind::Struct, "MyView"));
        assert!(has_node(&nodes, NodeKind::Function, "helper"));
        assert!(has_node(&nodes, NodeKind::Class, "Model"));
        assert!(has_node(&nodes, NodeKind::Import, "../foo"));
        assert!(has_ref(&refs, EdgeKind::Imports, "../foo"));
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    /// W7-24a1: each binding an ArkTS import statement makes is an `imports`
    /// reference, as in TypeScript (upstream `tree-sitter.ts`, `b635dd46`
    /// 4113-4121, lists arkts).
    #[test]
    fn w724a1_arkts_import_bindings_are_references() {
        let src = "import { Foo, Bar as Baz } from '../foo';\nimport Def from './def';\nimport * as ns from './ns';\n";
        let (_nodes, refs) = run("src/component.ets", src, Language::ArkTs);
        for binding in ["Foo", "Baz", "Def", "ns"] {
            assert!(
                has_ref(&refs, EdgeKind::Imports, binding),
                "{binding}: {refs:?}"
            );
        }
        assert!(!has_ref(&refs, EdgeKind::Imports, "Bar"));
    }

    /// W7-24a1: ArkTS module-level `const`/`let` declarations are constants
    /// and variables (upstream `tree-sitter.ts`, `b635dd46` 3309-3312).
    #[test]
    fn w724a1_arkts_module_declarations_are_constants_and_variables() {
        let src = "export const ROUTE: string = 'pages/Detail';\nlet counter: number = 0;\n";
        let (nodes, _refs) = run("src/routes.ets", src, Language::ArkTs);
        assert!(has_node(&nodes, NodeKind::Constant, "ROUTE"), "{nodes:?}");
        assert!(has_node(&nodes, NodeKind::Variable, "counter"), "{nodes:?}");
    }

    /// W7-24a1: an ArkTS declaration's annotated types are references from
    /// it (upstream `TYPE_ANNOTATION_LANGUAGES`, `b635dd46` 7367-7369).
    #[test]
    fn w724a1_arkts_annotated_types_are_references() {
        let src =
            "export function report(cart: CartRepository): Summary {\n  return new Summary();\n}\n";
        let (_nodes, refs) = run("src/report.ets", src, Language::ArkTs);
        assert!(
            has_ref(&refs, EdgeKind::References, "CartRepository"),
            "{refs:?}"
        );
        assert!(has_ref(&refs, EdgeKind::References, "Summary"), "{refs:?}");
    }

    /// The `calls` reference names `from` (a method or function named so)
    /// makes, in order.
    fn arkts_calls_from(nodes: &[Node], refs: &[UnresolvedRef], from: &str) -> Vec<String> {
        let id = &nodes
            .iter()
            .find(|n| matches!(n.kind, NodeKind::Method | NodeKind::Function) && n.name == from)
            .unwrap_or_else(|| panic!("missing {from}"))
            .id;
        refs.iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls && &r.from_node_id == id)
            .map(|r| r.reference_name.clone())
            .collect()
    }

    /// W7-24a2: ArkUI decorators land on the struct, field, method and
    /// function they mark, by name (upstream `arkts.ts` `collectDecoratorNames`,
    /// `extraction.test.ts` 13123-13190, 13314-13330): a decorator's call
    /// gives its callee (`@StorageLink('theme')`), and an exported struct's
    /// sit on its `export` statement.
    #[test]
    fn w724a2_arkts_decorators_on_struct_field_method_function() {
        let src = r#"
@Entry
@Component
struct Index {
  @State message: string = 'Hello';
  @Prop count: number = 0;
  @StorageLink('theme') theme: string = 'light';
  private service: TodoService = new TodoService();

  @Builder
  headerBar(title: string) {
    Row() {}
  }

  build() {
    Column() {}
  }
}

@Component
export struct Card {
  build() {
    Row() {}
  }
}

@Builder
function EmptyHint(message: string) {
  Column() {}
}

@Extend(Text) function titleStyle(size: number) {
  .fontSize(size)
}
"#;
        let (nodes, _refs) = run("pages/Index.ets", src, Language::ArkTs);
        let decorators = |kind: NodeKind, name: &str| node(&nodes, kind, name).decorators.clone();
        assert_eq!(
            decorators(NodeKind::Struct, "Index"),
            ["Entry", "Component"]
        );
        assert_eq!(decorators(NodeKind::Property, "message"), ["State"]);
        assert_eq!(decorators(NodeKind::Property, "count"), ["Prop"]);
        assert_eq!(decorators(NodeKind::Property, "theme"), ["StorageLink"]);
        assert!(decorators(NodeKind::Property, "service").is_empty());
        assert_eq!(decorators(NodeKind::Method, "headerBar"), ["Builder"]);
        assert!(decorators(NodeKind::Method, "build").is_empty());
        assert_eq!(decorators(NodeKind::Struct, "Card"), ["Component"]);
        assert!(node(&nodes, NodeKind::Struct, "Card").is_exported);
        assert_eq!(decorators(NodeKind::Function, "EmptyHint"), ["Builder"]);
        assert_eq!(decorators(NodeKind::Function, "titleStyle"), ["Extend"]);
    }

    /// W7-24a2: the build() DSL's call surface (upstream `extraction.test.ts`
    /// 13200-13253, 13300-13312): a component is a call by its plain name, a
    /// chained attribute a call named with a leading dot, and
    /// `.onClick(this.handler)` a call of the handler.
    #[test]
    fn w724a2_arkts_build_dsl_call_surface() {
        let src = r#"
@Extend(Text) function titleStyle(size: number) {
  .fontSize(size)
}

@Component
struct Page {
  count: number = 0;

  handleTap(): void {
    this.count += 1;
  }

  @Builder
  headerBar(title: string) {
    Row() {
      Text(title).titleStyle(24)
      Button('Go').onClick(this.handleTap)
    }
  }

  build() {
    Column({ space: 8 }) {
      this.headerBar('Home')
      ChildCard({ label: 'hi' })
    }
    .height('100%')
  }

  refresh(svc: Service): void {
    svc.save(1);
    this.vm.load();
  }
}
"#;
        let (nodes, refs) = run("pages/Page.ets", src, Language::ArkTs);
        // A call on a named receiver is no attribute (upstream's shape 2
        // takes only a chain on a call's result).
        let refresh = arkts_calls_from(&nodes, &refs, "refresh");
        assert!(!refresh.is_empty(), "{refresh:?}");
        assert!(
            refresh.iter().all(|name| !name.starts_with('.')),
            "{refresh:?}"
        );
        let build = arkts_calls_from(&nodes, &refs, "build");
        for name in ["Column", "headerBar", "ChildCard", ".height"] {
            assert!(build.contains(&name.to_string()), "{name}: {build:?}");
        }
        assert!(!build.contains(&"height".to_string()), "{build:?}");
        let header = arkts_calls_from(&nodes, &refs, "headerBar");
        for name in [
            "Row",
            "Text",
            ".titleStyle",
            "Button",
            ".onClick",
            "handleTap",
        ] {
            assert!(header.contains(&name.to_string()), "{name}: {header:?}");
        }
        for bare in ["titleStyle", "onClick"] {
            assert!(!header.contains(&bare.to_string()), "{bare}: {header:?}");
        }
    }

    /// W7-24a2: a chain written on the lines after a nested component's `}`
    /// is one `arkui_component_expression` in tree-sitter-arkts 0.3.0, its
    /// attributes the node's own property and argument pairs (upstream's
    /// 0.2.0 tree detached them, `extraction.test.ts` 13256-13310): every
    /// attribute is a dotted call where its name is written, never a bare
    /// one.
    #[test]
    fn w724a2_arkts_chain_after_closing_brace_is_one_component() {
        let panel = r#"@Component
struct Panel {
  close(): void {}

  build() {
    Column() {
      Row() {
        Text('x')
      }
      .width(10)
      .onClick(this.close)
      .id('close_button')
    }
  }
}
"#;
        let (nodes, refs) = run("components/Panel.ets", panel, Language::ArkTs);
        let build = arkts_calls_from(&nodes, &refs, "build");
        for name in ["close", ".width", ".onClick", ".id"] {
            assert!(build.contains(&name.to_string()), "{name}: {build:?}");
        }
        for bare in ["width", "onClick", "id"] {
            assert!(!build.contains(&bare.to_string()), "{bare}: {build:?}");
        }
        let width = refs
            .iter()
            .find(|r| r.reference_name == ".width")
            .expect("the .width reference");
        assert_eq!((width.line, width.col), (10, 7));
        let card = r#"@Component
struct Card {
  build() {
    Column() {
      List() {
        Text('x')
      }
      .alignItems(HorizontalAlign.Start)
      .layoutWeight(1)
      .height('100%')
    }
  }
}
"#;
        let (nodes, refs) = run("components/Card.ets", card, Language::ArkTs);
        let build = arkts_calls_from(&nodes, &refs, "build");
        for name in [".alignItems", ".layoutWeight", ".height"] {
            assert!(build.contains(&name.to_string()), "{name}: {build:?}");
        }
        for bare in ["alignItems", "layoutWeight", "height"] {
            assert!(!build.contains(&bare.to_string()), "{bare}: {build:?}");
        }
    }

    /// W7-24a2: in an `@Extend`/`@Styles` body the leading dot heads a
    /// chain whose innermost call has a bare callee: each link is a dotted
    /// attribute call (upstream extractCall's identifier walk up to the
    /// `leading_dot_expression`).
    #[test]
    fn w724a2_arkts_extend_body_dot_prefixes_the_inner_call() {
        let src = "@Extend(Text) function f() {\n  .fontSize(16).fontColor(Color.Red)\n}\n@Styles function pressed() {\n  .backgroundColor(Color.Red)\n}\n";
        let (nodes, refs) = run("common/styles.ets", src, Language::ArkTs);
        let f = arkts_calls_from(&nodes, &refs, "f");
        assert_eq!(f.len(), 2, "{f:?}");
        assert!(f.contains(&".fontSize".to_string()), "{f:?}");
        assert!(f.contains(&".fontColor".to_string()), "{f:?}");
        assert_eq!(
            arkts_calls_from(&nodes, &refs, "pressed"),
            [".backgroundColor"]
        );
    }

    // ---- Solidity (.sol) extraction tier (#1170) ----

    #[test]
    fn solidity_contract_is_records_extends() {
        let src = "contract MyToken is Token, IERC20 { }";
        let (_, refs) = run("A.sol", src, Language::Solidity);
        assert!(has_ref(&refs, EdgeKind::Extends, "Token"));
        assert!(has_ref(&refs, EdgeKind::Extends, "IERC20"));
    }

    #[test]
    fn solidity_state_var_and_struct_member_are_fields() {
        let src = r#"
contract C {
    uint256 public total;
    struct S { uint256 a; }
}
"#;
        let (nodes, _) = run("C.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::Field, "total"));
        assert!(has_node(&nodes, NodeKind::Field, "a"));
    }

    #[test]
    fn solidity_event_error_are_field_nodes() {
        let src = r#"
contract C {
    event Transfer(address to, uint256 v);
    error Bad(uint256 code);
}
"#;
        let (nodes, _) = run("C.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::Field, "Transfer"));
        assert!(has_node(&nodes, NodeKind::Field, "Bad"));
    }

    #[test]
    fn solidity_enum_values_are_members() {
        let src = "contract C { enum Status { Active, Closed } }";
        let (nodes, _) = run("C.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::EnumMember, "Active"));
        assert!(has_node(&nodes, NodeKind::EnumMember, "Closed"));
    }

    #[test]
    fn solidity_modifier_guard_is_call() {
        let src = r#"
contract C {
    modifier onlyOwner() { _; }
    function withdraw() public onlyOwner { }
}
"#;
        let (_, refs) = run("C.sol", src, Language::Solidity);
        assert!(has_ref(&refs, EdgeKind::Calls, "onlyOwner"));
        assert!(
            !refs
                .iter()
                .any(|r| r.reference_name == "onlyOwner"
                    && r.reference_kind == EdgeKind::Decorates),
            "modifier guard must be a Calls ref, not Decorates"
        );
    }

    #[test]
    fn solidity_top_level_constant_is_constant() {
        let src = "uint256 constant MAX = 100;";
        let (nodes, _) = run("C.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::Constant, "MAX"));
    }

    #[test]
    fn solidity_file_level_event_error_are_fields() {
        let src = r#"
event Bar(uint256 x);
error Foo(address a);
"#;
        let (nodes, _) = run("free.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::Field, "Bar"));
        assert!(has_node(&nodes, NodeKind::Field, "Foo"));
    }

    #[test]
    fn solidity_top_level_event_error_do_not_double_emit_inside_contract() {
        let src = "contract C { event E(uint256 x); }";
        let (nodes, _) = run("C.sol", src, Language::Solidity);
        let count = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Field && n.name == "E")
            .count();
        assert_eq!(count, 1, "in-contract event must emit exactly one Field");
    }

    #[test]
    fn solidity_extracts_contract_interface_struct_fn_field_event_import_call() {
        let src = r#"
import "./IERC20.sol";

interface IERC20 {
    function transfer(address to, uint256 v) external returns (bool);
}

contract Token is IERC20 {
    event Transfer(address to, uint256 v);
    modifier onlyOwner() { _; }
    constructor() { }
    function transfer(address to, uint256 v) public onlyOwner returns (bool) {
        emit Transfer(to, v);
        return true;
    }
}

library Math {
    function add(uint256 a, uint256 b) internal pure returns (uint256) { return a + b; }
}
"#;
        let (nodes, refs) = run("Token.sol", src, Language::Solidity);
        assert!(has_node(&nodes, NodeKind::Class, "Token"));
        assert!(has_node(&nodes, NodeKind::Interface, "IERC20"));
        assert!(has_node(&nodes, NodeKind::Class, "Math"));
        assert!(has_node(&nodes, NodeKind::Method, "transfer"));
        assert!(has_node(&nodes, NodeKind::Method, "constructor"));
        assert!(has_node(&nodes, NodeKind::Field, "Transfer"));
        assert!(has_node(&nodes, NodeKind::Import, "./IERC20.sol"));
        assert!(has_ref(&refs, EdgeKind::Extends, "IERC20"));
        assert!(has_ref(&refs, EdgeKind::Calls, "onlyOwner"));
        assert!(has_ref(&refs, EdgeKind::Calls, "Transfer"));
    }

    // ---- Lua / Luau require variants ----

    #[test]
    fn lua_require_in_variable_declaration_and_call() {
        let src = r#"
local http = require("net.http")
require("bare.module")
local M = {}
return M
"#;
        let (nodes, refs) = run("src/plugin.lua", src, Language::Lua);
        assert!(has_node(&nodes, NodeKind::Import, "net.http"));
        assert!(has_node(&nodes, NodeKind::Import, "bare.module"));
        assert!(has_ref(&refs, EdgeKind::Imports, "net.http"));
    }

    #[test]
    fn luau_require_extracts_import() {
        let src = r#"
local mod = require("shared.util")
return mod
"#;
        let (nodes, _) = run("src/u.luau", src, Language::Luau);
        assert!(has_node(&nodes, NodeKind::Import, "shared.util"));
    }

    #[test]
    fn lua_function_expression_bindings_are_callable_nodes() {
        let src = r#"
local function helper() return 1 end
local localFn = function() return helper() end
local M = {
  callbacks = {
    onStart = function() return helper() end,
    ["onStop"] = function() return helper() end,
    [DYNAMIC] = function() return helper() end,
  },
}
M.assignedFn = function() return helper() end
M["bracketFn"] = function() return helper() end
localFn()
M.assignedFn()
M:assignedFn()
"#;
        let (nodes, refs) = run("handlers.lua", src, Language::Lua);

        let local_fn = node(&nodes, NodeKind::Function, "localFn");
        let assigned = nodes
            .iter()
            .find(|node| node.kind == NodeKind::Method && node.qualified_name == "M::assignedFn")
            .expect("M::assignedFn");
        let on_start = nodes
            .iter()
            .find(|node| {
                node.kind == NodeKind::Method && node.qualified_name == "M.callbacks::onStart"
            })
            .expect("M.callbacks::onStart");
        let on_stop = nodes
            .iter()
            .find(|node| {
                node.kind == NodeKind::Method && node.qualified_name == "M.callbacks::onStop"
            })
            .expect("M.callbacks::onStop");
        let bracket = nodes
            .iter()
            .find(|node| node.kind == NodeKind::Method && node.qualified_name == "M::bracketFn")
            .expect("M::bracketFn");

        assert!(!has_node(&nodes, NodeKind::Variable, "localFn"));
        assert!(!nodes.iter().any(|node| node.name == "DYNAMIC"));
        for callable in [local_fn, assigned, on_start, on_stop, bracket] {
            assert!(
                refs.iter().any(|reference| {
                    reference.from_node_id == callable.id
                        && reference.reference_kind == EdgeKind::Calls
                        && reference.reference_name == "helper"
                }),
                "helper() should belong to {}",
                callable.qualified_name
            );
        }
        assert!(has_ref(&refs, EdgeKind::Calls, "localFn"));
        assert!(has_ref(&refs, EdgeKind::Calls, "M.assignedFn"));
    }

    #[test]
    fn luau_local_function_expression_is_not_a_variable() {
        let src = "local helper = function(): number return 1 end\nhelper()\n";
        let (nodes, refs) = run("handlers.luau", src, Language::Luau);
        assert!(has_node(&nodes, NodeKind::Function, "helper"));
        assert!(!has_node(&nodes, NodeKind::Variable, "helper"));
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    // ---- Lua / Luau custom module loaders (#1617, W9-02) ----

    /// `source` of `file` extracted under the project loaders `loaders`, as
    /// a project pipeline extracts it ([`crate::engine::extraction_of`]).
    fn run_with_loaders(
        file: &str,
        source: &str,
        loaders: &[&str],
    ) -> (Vec<Node>, Vec<UnresolvedRef>) {
        let options = crate::ExtractOptions {
            lua_loaders: std::sync::Arc::new(crate::LuaLoaders::merge(
                Some(&serde_json::json!({ "loader_functions": loaders })),
                None,
            )),
            ..crate::ExtractOptions::default()
        };
        let result = crate::engine::extraction_of(
            file,
            &codegraph_core::source_file::SourceText::Text(source.to_string()),
            &options,
            |_| {},
        );
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        (result.nodes, result.unresolved_references)
    }

    fn refs_named<'a>(refs: &'a [UnresolvedRef], name: &str) -> Vec<&'a UnresolvedRef> {
        refs.iter().filter(|r| r.reference_name == name).collect()
    }

    /// A configured loader called with a string literal is what `require`
    /// is: an `Import` node named the literal, its signature the call's
    /// text, an `Imports` reference of that name from the file at the
    /// call's position, and no `Calls` reference.
    #[test]
    fn lua_configured_loader_call_is_an_import_not_a_call() {
        let src = "Require(\"Script/Activity/ActivityMgrC.lua\")\nlocal ui = Include \"ui.button\"\nreturn ui\n";
        let (nodes, refs) = run_with_loaders("client.lua", src, &["Require", "Include"]);
        let import = node(&nodes, NodeKind::Import, "Script/Activity/ActivityMgrC.lua");
        assert_eq!(
            import.signature.as_deref(),
            Some("Require(\"Script/Activity/ActivityMgrC.lua\")")
        );
        assert_eq!((import.start_line, import.start_column), (1, 0));
        let imports = refs_named(&refs, "Script/Activity/ActivityMgrC.lua");
        assert_eq!(imports.len(), 1, "{refs:#?}");
        assert_eq!(imports[0].reference_kind, EdgeKind::Imports);
        assert_eq!(imports[0].from_node_id, "file:client.lua");
        assert_eq!((imports[0].line, imports[0].col), (1, 0));
        assert!(has_node(&nodes, NodeKind::Import, "ui.button"));
        assert!(has_ref(&refs, EdgeKind::Imports, "ui.button"));
        assert!(
            !refs.iter().any(|r| r.reference_kind == EdgeKind::Calls
                && matches!(r.reference_name.as_str(), "Require" | "Include")),
            "{refs:#?}"
        );
    }

    /// A dotted loader matches the call's whole path of names, however it is
    /// spaced or commented; a method call, a bracket index, a call's result
    /// or a shorter or longer path is no loader call.
    #[test]
    fn lua_dotted_loader_matches_its_whole_path() {
        let src = "Script.Load(\"a\")\nScript . Load(\"b\")\nScript--[[x]].Load(\"c\")\nScript:Load(\"d\")\nScript[\"Load\"](\"e\")\nLoad(\"f\")\nGame.Script.Load(\"g\")\nScript.Load.Now(\"h\")\n";
        let (nodes, refs) = run_with_loaders("boot.lua", src, &["Script.Load"]);
        for module in ["a", "b", "c"] {
            assert!(has_node(&nodes, NodeKind::Import, module), "{module}");
            assert!(has_ref(&refs, EdgeKind::Imports, module), "{module}");
        }
        for module in ["d", "e", "f", "g", "h"] {
            assert!(!has_node(&nodes, NodeKind::Import, module), "{module}");
            assert!(!has_ref(&refs, EdgeKind::Imports, module), "{module}");
        }
        assert!(!has_ref(&refs, EdgeKind::Calls, "Script.Load"), "{refs:#?}");
        assert!(has_ref(&refs, EdgeKind::Calls, "Load"), "{refs:#?}");
    }

    /// Only one plain string literal names a loader's module: the first
    /// argument, the others unread. Anything else is the call it was.
    #[test]
    fn lua_loader_needs_one_plain_string_literal() {
        let src = "Require(\"a\" .. \"b\")\nRequire(name)\nRequire((\"paren\"))\nRequire{\"table\"}\nRequire(\"\")\nRequire()\nRequire(\"   \")\nRequire(\"first\", \"second\")\nRequire [[long.form]]\nRequire '\\x41'\nRequire(--[[note]] \"commented\")\n";
        let (nodes, refs) = run_with_loaders("main.lua", src, &["Require"]);
        let imported: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(
            imported,
            ["first", "long.form", "\\x41", "commented"],
            "{nodes:#?}"
        );
        assert_eq!(
            refs.iter()
                .filter(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == "Require")
                .map(|r| r.line)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7],
            "{refs:#?}"
        );
    }

    /// A Luau backtick string is no literal, interpolated or not.
    #[test]
    fn luau_interpolated_or_backtick_string_is_no_loader_literal() {
        let src = "Require(`m{x}`)\nRequire(`plain`)\nRequire(\"quoted\")\n";
        let (nodes, refs) = run_with_loaders("main.luau", src, &["Require"]);
        let imported: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(imported, ["quoted"], "{nodes:#?}");
        assert_eq!(
            refs.iter()
                .filter(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == "Require")
                .count(),
            2,
            "{refs:#?}"
        );
    }

    /// A loader name is matched as written, case included.
    #[test]
    fn lua_loader_names_are_case_sensitive() {
        let src = "Require(\"a\")\nrequire(\"b\")\nREQUIRE(\"c\")\nrequIre(\"d\")\n";
        let (nodes, refs) = run_with_loaders("main.lua", src, &["Require"]);
        assert!(has_node(&nodes, NodeKind::Import, "a"));
        assert!(
            has_node(&nodes, NodeKind::Import, "b"),
            "require stays itself"
        );
        assert!(!has_node(&nodes, NodeKind::Import, "c"));
        assert!(!has_node(&nodes, NodeKind::Import, "d"));
        assert!(has_ref(&refs, EdgeKind::Calls, "REQUIRE"));
        assert!(has_ref(&refs, EdgeKind::Calls, "requIre"));
    }

    /// With no loader configured, and under one the source never calls, a
    /// file's extraction is what it was.
    #[test]
    fn lua_extraction_without_loaders_is_unchanged() {
        let src = "local http = require(\"net.http\")\nRequire(\"x\")\nlocal function f()\n  Require(\"y\")\n  return require(\"z\")\nend\nreturn f\n";
        let plain = extract_source("main.lua", src, Some(Language::Lua));
        for loaders in [&[][..], &["Include"][..], &["require"][..]] {
            let (nodes, refs) = run_with_loaders("main.lua", src, loaders);
            assert_eq!(nodes, plain.nodes, "{loaders:?}");
            assert_eq!(refs, plain.unresolved_references, "{loaders:?}");
        }
    }

    /// A loader call is an import exactly where a `require` is (#1617
    /// asked for imports; upstream's `require` is one only where the main
    /// walk reaches it): a top-level statement, a declaration's value, a
    /// call nested in it, a function value's body inside a declaration, a
    /// top-level block, an anonymous callback. In a named function's body
    /// it stays a call, as `require` does. `require` rewritten as a loader
    /// gives the same nodes and references, names aside.
    #[test]
    fn lua_loader_matches_require_in_every_position() {
        let with_require = "require(\"top\")\nlocal a = require(\"value\")\nlocal b = wrap(require(\"nested\"))\nlocal f = function() return require(\"fvalue\") end\nlocal function g()\n  return require(\"body\")\nend\nif ready then\n  require(\"block\")\nend\nlocal M = {}\nfunction M.h()\n  require(\"method\")\nend\ndescribe(\"d\", function()\n  require(\"callback\")\nend)\nreturn M\n";
        let with_loader = with_require.replace("require", "Require");
        for (file, language) in [("pos.lua", Language::Lua), ("pos.luau", Language::Luau)] {
            let plain = extract_source(file, with_require, Some(language));
            let (nodes, refs) = run_with_loaders(file, &with_loader, &["Require"]);
            let renamed = |text: String| text.replace("require", "Require");
            assert_eq!(
                renamed(format!("{:#?}", plain.nodes)),
                format!("{nodes:#?}"),
                "{file}"
            );
            assert_eq!(
                renamed(format!("{:#?}", plain.unresolved_references)),
                format!("{refs:#?}"),
                "{file}"
            );
            let imported: Vec<&str> = nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Import)
                .map(|n| n.name.as_str())
                .collect();
            assert_eq!(
                imported,
                ["top", "value", "nested", "fvalue", "block", "callback"],
                "{file}"
            );
            let calls: Vec<i64> = refs
                .iter()
                .filter(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == "Require")
                .map(|r| r.line)
                .collect();
            assert_eq!(calls, [4, 6, 13], "{file}: {refs:#?}");
        }
    }

    // ---- Objective-C class_implementation ----

    #[test]
    fn objc_class_implementation_attaches_methods() {
        let src = r#"
@implementation Foo
- (void)doThing {
    [self helper];
}
@end
"#;
        let (nodes, _) = run("src/Foo.m", src, Language::ObjC);
        assert!(has_node(&nodes, NodeKind::Class, "Foo"));
        assert!(has_node(&nodes, NodeKind::Method, "doThing"));
    }

    // ---- PHP use_declaration + const_declaration inside class ----

    #[test]
    fn php_class_use_trait_and_const() {
        let src = r#"<?php
class Service {
    use LoggerTrait;
    const VERSION = "1.0";
    public function run() { return 1; }
}
"#;
        let (nodes, refs) = run("src/Service.php", src, Language::Php);
        assert!(has_node(&nodes, NodeKind::Class, "Service"));
        assert!(has_ref(&refs, EdgeKind::Implements, "LoggerTrait"));
        assert!(has_node(&nodes, NodeKind::Constant, "VERSION"));
        assert!(has_node(&nodes, NodeKind::Method, "run"));
    }

    #[test]
    fn php_class_static_method_call() {
        let src = r#"<?php
class Model {
    public function run() { Helper::log("x"); }
}
"#;
        let (nodes, refs) = run("src/Model.php", src, Language::Php);
        assert!(has_node(&nodes, NodeKind::Method, "run"));
        assert!(has_ref(&refs, EdgeKind::Calls, "Helper.log"));
    }

    // ---- GDScript arms ----

    #[test]
    fn gdscript_enum_const_var_and_signal() {
        let src = r#"
class_name Player
extends Node

signal health_changed(amount)
enum State { IDLE, RUN }
const MAX_HP = 100
var hp = 100
@export var speed = 5
"#;
        let (nodes, refs) = run("player.gd", src, Language::Gdscript);
        assert!(has_node(&nodes, NodeKind::Class, "Player"));
        assert!(has_ref(&refs, EdgeKind::Extends, "Node"));
        assert!(has_node(&nodes, NodeKind::EnumMember, "IDLE"));
        assert!(has_node(&nodes, NodeKind::Constant, "MAX_HP"));
        assert!(has_node(&nodes, NodeKind::Variable, "hp"));
        assert!(has_node(&nodes, NodeKind::Property, "health_changed"));
    }

    #[test]
    fn gdscript_preload_is_import_with_load_path_subkind() {
        let src = r#"
extends Node
const Bullet = preload("res://bullet.tscn")
func fire():
    var b = load("res://boom.tscn")
"#;
        let (nodes, refs) = run("gun.gd", src, Language::Gdscript);
        assert!(has_node(&nodes, NodeKind::Import, "res://bullet.tscn"));
        assert!(has_ref(&refs, EdgeKind::Imports, "res://bullet.tscn"));
        assert!(
            refs.iter().any(|r| r.reference_name == "res://bullet.tscn"
                && r.reference_subkind
                    == Some(codegraph_core::types::ReferenceSubkind::GdscriptLoadPath)),
            "preload path must be tagged GdscriptLoadPath: {refs:#?}"
        );
    }

    #[test]
    fn gdscript_inner_class_extends_edge() {
        let src = r#"
extends Node
class Inner extends RefCounted:
    func work():
        pass
"#;
        let (nodes, refs) = run("outer.gd", src, Language::Gdscript);
        assert!(has_node(&nodes, NodeKind::Class, "Inner"));
        assert!(has_ref(&refs, EdgeKind::Extends, "RefCounted"));
    }

    // ---- Call re-encodings (chains) ----

    #[test]
    fn go_chained_factory_call_reencodes() {
        let src = r#"
package main
func NewGreeter() *ConsoleGreeter { return &ConsoleGreeter{} }
type ConsoleGreeter struct{}
func (g *ConsoleGreeter) Greet(n string) string { return n }
func main() { NewGreeter().Greet("Ada") }
"#;
        let (_, refs) = run("cmd/m.go", src, Language::Go);
        assert!(has_ref(&refs, EdgeKind::Calls, "NewGreeter().Greet"));
    }

    #[test]
    fn python_self_method_call_uses_bare_name() {
        let src = r#"
class W:
    def helper(self):
        return 1
    def run(self):
        return self.helper()
"#;
        let (_, refs) = run("w.py", src, Language::Python);
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    #[test]
    fn python_receiver_qualified_call() {
        let src = r#"
import os
def run():
    os.getcwd()
"#;
        let (_, refs) = run("r.py", src, Language::Python);
        assert!(has_ref(&refs, EdgeKind::Calls, "os.getcwd"));
    }

    #[test]
    fn java_object_name_call_and_field_access() {
        let src = r#"
class App {
    Helper helper;
    void run() {
        this.helper.doWork();
        Util.log("x");
    }
}
"#;
        let (_, refs) = run("App.java", src, Language::Java);
        assert!(has_ref(&refs, EdgeKind::Calls, "helper.doWork"));
        assert!(has_ref(&refs, EdgeKind::Calls, "Util.log"));
    }

    // ---- Instantiation (new_expression) ----

    #[test]
    fn typescript_new_expression_is_instantiation() {
        let src = r#"
class Widget {}
function make() { return new Widget(); }
"#;
        let (_, refs) = run("w.ts", src, Language::TypeScript);
        assert!(has_ref(&refs, EdgeKind::Instantiates, "Widget"));
    }

    // ---- Decorators ----

    #[test]
    fn python_decorated_function_records_decorates_edge() {
        let src = r#"
def cache(fn):
    return fn

@cache
def compute():
    return 42
"#;
        let (nodes, refs) = run("d.py", src, Language::Python);
        assert!(has_node(&nodes, NodeKind::Function, "compute"));
        assert!(has_ref(&refs, EdgeKind::Decorates, "cache"));
    }

    /// The decorator lookups walk back from `named_sibling_before_run`,
    /// where they used to number the parent's named children from the
    /// first. Over trees with decorators and syntax errors, at every node:
    /// `named_child(i)` and each child's `parent` agree with the cursor's
    /// list of named children; each named child that is not zero-width has
    /// the one before it in that list as its previous named sibling; the
    /// sibling before a named child's run is the one before the first of
    /// the list that starts at its byte; an anonymous child gets the one
    /// before what a scan of the list finds. `D.java` and `f.cs` leave a
    /// zero-width name right before the parameters or the body, the case
    /// where the run holds an earlier sibling. `g.dart` leaves one at the end
    /// of hidden nodes that are not empty, after `@A`, where tree-sitter's
    /// `prev_named_sibling` answers `None` instead of the annotation.
    #[test]
    fn named_sibling_before_run_agrees_with_a_scan_of_the_parents_named_children() {
        let typescript = r#"
/** Doc. */
@decA(1)
@decB
class C {
  @prop() x = 1;
  // m comment
  @log
  m(): void {}
  @get() get g() { return 1; }
}
@decA
// between
@decB()
export class E { @dec m(): void {} }
@dec
function broken( { }
@dec
export class B {
  @a @b m(): void {
}
const = ;
@d class D {}
"#;
        let python = r#"
@decorator_0
@functools.wraps(x)
def f():
    pass

# comment
@dataclass
class K:
    @staticmethod
    def m():
        pass

    @property
    def p(self):
        return 1
@decorator
def g(:
    pass
@d2
class L:
    @staticmethod
    def m(self):
        return (
@x
def h(): pass
"#;
        let java = r#"
class Outer {
  @Override
  @SuppressWarnings("x")
  public void m() {}
  /** doc */
  @Deprecated
  int f = 1;
  @Inject private String s;
}
class K {
  @Override
  public void a() { int x = ; }
  @Deprecated @SuppressWarnings("x")
  void b() {
  @Ann
  void c() {}
}
"#;
        let arkts = r#"
@Component
struct S {
  @State message: string = 'x'
  @Prop p: number = 1
  @Builder
  item() {}
  build() {}
}
@Builder
function gb() {}
@Entry
@Component
struct Index {
  @State message: string = 'Hello'
  @Builder
  item() { Text(this.message) }
  build() { Column() { this.item() }
}
@Component
struct Other { build() {} }
"#;
        let csharp = r#"
class Outer {
  [Obsolete("0")]
  [Serializable] public void M() {}
  [JsonProperty] public int P { get; set; }
}
[Serializable]
class K {
  [Obsolete] void A() {}
  [X(1)][Y] void B() { var = ; }
}
"#;
        // A class body long enough that tree-sitter balances its run of
        // siblings, the tree `prev_named_sibling` descends.
        let long_body = format!(
            "class K {{\n{}}}\nconst = ;\n",
            (0..1000)
                .map(|i| format!("  @d{i}\n  m{i}(): void {{}}\n"))
                .collect::<String>()
        );
        let sources = [
            (Language::TypeScript, "src/a.ts", typescript),
            (Language::TypeScript, "src/long.ts", long_body.as_str()),
            (Language::Python, "src/b.py", python),
            (Language::Java, "src/C.java", java),
            (Language::Java, "src/D.java", "class K { @A void(){} }\n"),
            (Language::ArkTs, "src/d.ets", arkts),
            (Language::CSharp, "src/e.cs", csharp),
            (Language::CSharp, "src/f.cs", "[A] class{}\n"),
            (Language::Dart, "src/g.dart", "void f(@A final) {}\n"),
        ];
        let mut zero_width_runs = 0;
        let mut zero_width_after_a_sibling = 0;
        for (language, file, source) in sources {
            let spec = crate::lang::spec_for_language(language).expect("spec");
            let parsed = spec.pre_parse(source, file);
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&spec.tree_sitter_language_for_source(&parsed))
                .expect("grammar");
            let tree = parser.parse(&parsed, None).expect("parse");
            let root = tree.root_node();
            assert!(root.has_error(), "{file} parses without a syntax error");
            assert_eq!(super::named_sibling_before_run(root), None, "{file}");
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                let named: Vec<_> = node.named_children(&mut node.walk()).collect();
                assert_eq!(node.named_child_count(), named.len(), "{file}");
                for (j, &child) in named.iter().enumerate() {
                    let at = || format!("{file}: {} at byte {}", child.kind(), child.start_byte());
                    assert_eq!(node.named_child(j as u32), Some(child), "{}", at());
                    assert_eq!(child.parent(), Some(node), "{}", at());
                    let zero_width = child.start_byte() == child.end_byte();
                    // tree-sitter can get a zero-width node's previous named
                    // sibling wrong (g.dart), so the helper scans for those.
                    if !zero_width {
                        let previous = j.checked_sub(1).map(|i| named[i]);
                        assert_eq!(child.prev_named_sibling(), previous, "{}", at());
                    }
                    let first = named
                        .iter()
                        .position(|sibling| sibling.start_byte() == child.start_byte())
                        .expect("a named child is among the named children");
                    if first != j {
                        zero_width_runs += 1;
                    }
                    let before_run = first.checked_sub(1).map(|i| named[i]);
                    if zero_width && before_run.is_some() {
                        zero_width_after_a_sibling += 1;
                    }
                    assert_eq!(
                        super::named_sibling_before_run(child),
                        before_run,
                        "{}",
                        at()
                    );
                }
                for child in node.children(&mut node.walk()) {
                    if !child.is_named() {
                        let at =
                            || format!("{file}: {:?} at byte {}", child.kind(), child.start_byte());
                        assert_eq!(child.parent(), Some(node), "{}", at());
                        let before_run = named
                            .iter()
                            .position(|sibling| sibling.start_byte() == child.start_byte())
                            .and_then(|first| first.checked_sub(1))
                            .map(|i| named[i]);
                        assert_eq!(
                            super::named_sibling_before_run(child),
                            before_run,
                            "{}",
                            at()
                        );
                    }
                    stack.push(child);
                }
            }
        }
        assert!(
            zero_width_runs > 0,
            "no zero-width named sibling sat right before a node at its byte"
        );
        assert!(
            zero_width_after_a_sibling > 0,
            "no zero-width named node had a named sibling before its run"
        );
    }

    // ---- Docstring cleaning ----

    #[test]
    fn typescript_block_comment_docstring_is_cleaned() {
        let src = r#"
/**
 * Adds two numbers.
 */
export function add(a: number, b: number): number { return a + b; }
"#;
        let (nodes, _) = run("m.ts", src, Language::TypeScript);
        let add = node(&nodes, NodeKind::Function, "add");
        assert_eq!(add.docstring.as_deref(), Some("Adds two numbers."));
    }

    /// Upstream #3384: an expression macro's arguments give the references
    /// the same expressions give outside a macro, by name and kind.
    #[test]
    fn rust_macro_arguments_name_what_the_call_extractor_names() {
        const EXPRS: &str = "label(), v.get(), self.m(), self.code.as_str(), Foo::new().a(), \
            x.y.z(), g().h(), \"s\".len(), v.iter().collect::<Vec<_>>(), a::b::<u8>(1), \
            Mode::A.flip(), helper::<u8>(), ::std::mem::take(x)";
        let src = format!(
            "impl S {{\n    fn inside(&self) {{\n        println!(\"{{:?}}\", ({EXPRS}));\n    }}\n    \
             fn outside(&self) {{\n        let _ = ({EXPRS});\n    }}\n}}\n"
        );
        let (nodes, refs) = run("m.rs", &src, Language::Rust);
        let of = |name: &str| {
            let id = &nodes
                .iter()
                .find(|n| n.name == name && n.kind == NodeKind::Method)
                .unwrap()
                .id;
            let mut out: Vec<(String, EdgeKind)> = refs
                .iter()
                .filter(|r| &r.from_node_id == id)
                .filter(|r| matches!(r.reference_kind, EdgeKind::Calls | EdgeKind::References))
                .map(|r| (r.reference_name.clone(), r.reference_kind))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.as_str().cmp(b.1.as_str())));
            out
        };
        let inside = of("inside");
        assert!(!inside.is_empty());
        assert_eq!(inside, of("outside"));
    }

    #[test]
    fn rust_line_doc_comment_is_cleaned() {
        let src = r#"
/// Greets the world.
pub fn greet() {}
"#;
        let (nodes, _) = run("g.rs", src, Language::Rust);
        let greet = node(&nodes, NodeKind::Function, "greet");
        assert_eq!(greet.docstring.as_deref(), Some("Greets the world."));
    }

    // ---- TS type-alias variants ----

    #[test]
    fn typescript_type_alias_extracted() {
        let src = r#"
export type UserId = string;
"#;
        let (nodes, _) = run("t.ts", src, Language::TypeScript);
        assert!(has_node(&nodes, NodeKind::TypeAlias, "UserId"));
    }

    // ---- Go interface via type_spec ----

    #[test]
    fn go_interface_methods_extracted() {
        let src = r#"
package main
type Greeter interface {
    Greet(name string) string
    Close() error
}
"#;
        let (nodes, _) = run("g.go", src, Language::Go);
        assert!(has_node(&nodes, NodeKind::Interface, "Greeter"));
        assert!(has_node(&nodes, NodeKind::Method, "Greet"));
        assert!(has_node(&nodes, NodeKind::Method, "Close"));
    }

    // ---- Rust impl-for records Implements ----

    #[test]
    fn rust_impl_trait_for_type_records_implements() {
        let src = r#"
pub trait Draw { fn draw(&self); }
pub struct Button { x: i32 }
impl Draw for Button {
    fn draw(&self) {}
}
"#;
        let (_, refs) = run("b.rs", src, Language::Rust);
        assert!(has_ref(&refs, EdgeKind::Implements, "Draw"));
    }

    #[test]
    fn rust_impl_methods_are_owned_by_the_implementing_type() {
        let src = r#"
pub trait Source { fn read(&mut self) -> usize; }
pub struct FileSource { pub n: usize }
impl Source for FileSource { fn read(&mut self) -> usize { self.n } }
pub struct BufSource<T> { pub inner: T }
impl<T> Source for BufSource<T> { fn read(&mut self) -> usize { 0 } }
pub struct Parents<'a> { cur: &'a u32 }
impl<'a> Iterator for Parents<'a> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> { None }
}
pub struct Wrapper { pub n: usize }
impl Source for &Wrapper { fn read(&mut self) -> usize { 1 } }
pub mod m { pub struct Scoped { pub n: usize } }
impl Source for m::Scoped { fn read(&mut self) -> usize { 2 } }
pub struct Own { pub n: usize }
impl From<u32> for Own { fn from(n: u32) -> Self { Own { n: n as usize } } }
"#;
        let result = extract_source("src.rs", src, Some(Language::Rust));
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);

        let mut method_qns = result
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Method)
            .map(|node| node.qualified_name.as_str())
            .collect::<Vec<_>>();
        method_qns.sort_unstable();
        assert_eq!(
            method_qns,
            [
                "BufSource::read",
                "FileSource::read",
                "Own::from",
                "Parents::next",
                "Scoped::read",
                "Source::read",
                "Wrapper::read",
            ]
        );
        assert_eq!(
            result
                .nodes
                .iter()
                .filter(|node| node.qualified_name == "Source::read")
                .count(),
            1,
            "only the trait declaration may keep Source::read"
        );

        for (owner, trait_name) in [
            ("FileSource", "Source"),
            ("BufSource", "Source"),
            ("Parents", "Iterator"),
            ("Wrapper", "Source"),
            ("Scoped", "Source"),
            ("Own", "From<u32>"),
        ] {
            let owner_id = result
                .nodes
                .iter()
                .find(|node| {
                    node.name == owner
                        && matches!(
                            node.kind,
                            NodeKind::Struct | NodeKind::Union | NodeKind::Enum | NodeKind::Class
                        )
                })
                .unwrap_or_else(|| panic!("missing owner {owner}"))
                .id
                .as_str();
            assert!(
                result.unresolved_references.iter().any(|reference| {
                    reference.from_node_id == owner_id
                        && reference.reference_kind == EdgeKind::Implements
                        && reference.reference_name == trait_name
                }),
                "missing {owner} implements {trait_name}: {:#?}",
                result.unresolved_references
            );
        }

        let buf = result
            .nodes
            .iter()
            .find(|node| node.name == "BufSource" && node.kind == NodeKind::Struct)
            .expect("BufSource");
        let read = result
            .nodes
            .iter()
            .find(|node| node.qualified_name == "BufSource::read")
            .expect("BufSource::read");
        assert!(result.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Contains && edge.source == buf.id && edge.target == read.id
        }));
    }

    #[test]
    fn rust_impl_without_a_single_concrete_type_stays_unowned() {
        let src = r#"
pub trait Base { fn id(&self) -> u32; }
impl Base for (u32, u32) { fn id(&self) -> u32 { 0 } }
impl Base for dyn Base { fn id(&self) -> u32 { 1 } }
impl Base for *const u8 { fn id(&self) -> u32 { 2 } }
impl Base for u32 { fn id(&self) -> u32 { 3 } }
"#;
        let result = extract_source("src.rs", src, Some(Language::Rust));
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);

        let ids = result
            .nodes
            .iter()
            .filter(|node| node.name == "id")
            .collect::<Vec<_>>();
        assert_eq!(
            ids.iter()
                .filter(|node| node.kind == NodeKind::Function)
                .count(),
            4
        );
        assert_eq!(
            ids.iter()
                .filter(|node| node.qualified_name == "Base::id")
                .count(),
            1
        );
        assert!(
            result
                .unresolved_references
                .iter()
                .all(|reference| reference.reference_kind != EdgeKind::Implements)
        );
    }

    // ---- helper unit checks ----

    #[test]
    fn is_r_constant_name_matches_all_caps_dotted() {
        assert!(super::is_r_constant_name("MAX"));
        assert!(super::is_r_constant_name("MAX.SIZE_2"));
        assert!(!super::is_r_constant_name("maxSize"));
        assert!(!super::is_r_constant_name("mixedCASE"));
    }

    #[test]
    fn is_builtin_type_covers_ts_and_jvm_primitives() {
        assert!(super::is_builtin_type("string"));
        assert!(super::is_builtin_type("Int"));
        assert!(super::is_builtin_type("Boolean"));
        assert!(!super::is_builtin_type("MyType"));
    }

    #[test]
    fn normalize_parenthesized_go_conversion_strips_wrapper() {
        assert_eq!(
            super::normalize_parenthesized_go_conversion("(*Foo)"),
            Some("Foo".to_string())
        );
        assert_eq!(
            super::normalize_parenthesized_go_conversion("(pkg.Type)"),
            Some("pkg.Type".to_string())
        );
        assert_eq!(super::normalize_parenthesized_go_conversion("plain"), None);
        assert_eq!(super::normalize_parenthesized_go_conversion("(123)"), None);
    }

    /// W7-28 (OD-B46): a JavaScript file records its capitalized JSX tags
    /// as `References` at the tag's name, as a `.jsx` file does, whatever
    /// its extension. A Vue or Svelte script block, extracted as JavaScript
    /// under its component's path, records none: colby folds a block into
    /// its component's language, whose tags it does not read.
    #[test]
    fn a_javascript_file_records_its_jsx_tags_and_a_script_block_does_not() {
        let source = "import { Card } from './Card';\nexport function App() {\n  return <div><Card title=\"x\" /></div>;\n}\n";
        for file in ["src/App.js", "src/App.mjs", "src/App.cjs"] {
            let result = extract_source(file, source, None);
            assert!(result.errors.is_empty(), "{file}: {:?}", result.errors);
            let tags: Vec<&UnresolvedRef> = result
                .unresolved_references
                .iter()
                .filter(|r| r.reference_kind == EdgeKind::References && r.reference_name == "Card")
                .collect();
            assert_eq!(tags.len(), 1, "{file}: {:?}", result.unresolved_references);
            assert_eq!(tags[0].language, Language::JavaScript, "{file}");
            assert_eq!((tags[0].line, tags[0].col), (3, 15), "{file}");
        }
        for (file, source) in [
            (
                "src/Comp.vue",
                "<template><div /></template>\n<script lang=\"jsx\">\nimport Card from './Card';\nexport default {\n  render() {\n    return <Card />;\n  },\n};\n</script>\n",
            ),
            (
                "src/Comp.svelte",
                "<script>\n  import Card from './Card';\n  const view = () => <Card />;\n</script>\n<div />\n",
            ),
        ] {
            let result = extract_source(file, source, None);
            assert!(
                !result
                    .unresolved_references
                    .iter()
                    .any(|r| r.reference_kind == EdgeKind::References && r.reference_name == "Card"),
                "{file}: {:?}",
                result.unresolved_references
            );
        }
    }

    #[test]
    fn is_jsx_and_rust_impl_kind_predicates() {
        assert!(super::is_jsx_element_kind("jsx_element"));
        assert!(super::is_jsx_element_kind("jsx_self_closing_element"));
        assert!(!super::is_jsx_element_kind("call_expression"));
        assert!(super::is_rust_impl_item(Language::Rust, "impl_item"));
        assert!(!super::is_rust_impl_item(Language::Go, "impl_item"));
    }

    #[test]
    fn is_docstring_wrapper_type_matches_wrappers() {
        assert!(super::is_docstring_wrapper_type("export_statement"));
        assert!(super::is_docstring_wrapper_type("lexical_declaration"));
        assert!(!super::is_docstring_wrapper_type("function_declaration"));
    }

    #[test]
    fn clean_comment_strips_all_marker_styles() {
        assert_eq!(super::clean_comment("// hello"), "hello");
        assert_eq!(super::clean_comment("/// doc"), "doc");
        assert_eq!(super::clean_comment("# python"), "python");
        assert_eq!(super::clean_comment("-- lua"), "lua");
        assert_eq!(super::clean_comment("/* block */"), "block");
        assert_eq!(super::clean_comment("(* pascal *)"), "pascal");
    }

    // ---- Unknown / empty source paths ----

    #[test]
    fn empty_source_yields_only_file_node() {
        let (nodes, refs) = run("empty.py", "", Language::Python);
        assert!(nodes.iter().any(|n| n.kind == NodeKind::File));
        assert!(refs.is_empty());
    }

    #[test]
    fn python_top_level_assignment_is_variable() {
        let src = r#"
config = load()
NAME = "x"
"#;
        let (nodes, _) = run("v.py", src, Language::Python);
        assert!(has_node(&nodes, NodeKind::Variable, "config"));
    }

    /// The `name<-kind:owner` of every `calls` reference of `refs`, sorted
    /// (upstream's `owners` in the #693 Python test).
    fn call_owners(nodes: &[Node], refs: &[UnresolvedRef]) -> Vec<String> {
        let mut owners: Vec<String> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| {
                let owner = nodes.iter().find(|n| n.id == r.from_node_id).map_or_else(
                    || "?".to_string(),
                    |n| format!("{}:{}", n.kind.as_str(), n.name),
                );
                format!("{}<-{owner}", r.reference_name)
            })
            .collect();
        owners.sort();
        owners
    }

    /// Upstream `extraction.test.ts` "walks a module-level assignment
    /// initializer scoped to the name (#693 for Python)" (`9181dd1e`): what
    /// a module builds at import time, `APP = compute()`, a lambda's body, a
    /// dict's values, is the assigned name's; a tuple target mints no node,
    /// so its right-hand side is the file's; a class attribute's call stays
    /// the class's.
    #[test]
    fn python_module_assignment_initializer_is_the_assigned_names() {
        let src = r#"
def target(): pass
def compute(): return 1

APP = compute()
handler = lambda: target()
MAPPING = {"a": compute()}
first, second = compute(), target()

class K:
    ATTR = compute()
"#;
        let (nodes, refs) = run("app.py", src, Language::Python);
        assert_eq!(
            call_owners(&nodes, &refs),
            [
                "compute<-class:K",
                "compute<-file:app.py",
                "compute<-variable:APP",
                "compute<-variable:MAPPING",
                "target<-file:app.py",
                "target<-variable:handler",
            ]
        );
        assert!(!has_node(&nodes, NodeKind::Variable, "first"));
        assert!(!has_node(&nodes, NodeKind::Variable, "second"));
    }

    /// An assignment in a function body stays that function's code, its
    /// right-hand side included, and mints no node; at module level an
    /// attribute or subscript target mints none either, so its right-hand
    /// side is the file's, as a tuple target's is; an annotation with no
    /// value walks nothing.
    #[test]
    fn python_assignment_targets_that_mint_no_node_leave_the_call_to_the_scope() {
        let src = r#"
def compute(): return 1

def setup():
    local = compute()
    return local

registry = {}
registry["a"] = compute()
setup.attr = compute()
declared: int
"#;
        let (nodes, refs) = run("app.py", src, Language::Python);
        assert_eq!(
            call_owners(&nodes, &refs),
            [
                "compute<-file:app.py",
                "compute<-file:app.py",
                "compute<-function:setup"
            ]
        );
        assert!(!has_node(&nodes, NodeKind::Variable, "local"));
        assert!(has_node(&nodes, NodeKind::Variable, "registry"));
    }

    /// A function a module-level assignment's right-hand side passes as a
    /// value is referenced once, by the assigned name (upstream #2743 for
    /// Python, which walks the right-hand side under the name and leaves it
    /// out of the declaration's scan): `urlpatterns = [path("", view)]`.
    /// The declaration's own value, `alias = view`, is still read by the
    /// declaration's scan, from the file, as before.
    #[test]
    fn python_module_assignment_function_value_is_referenced_once_by_the_name() {
        let src = r#"
def view(): pass
def path(route, fn): pass

urlpatterns = [path("", view)]
alias = view
"#;
        let (nodes, refs) = run("urls.py", src, Language::Python);
        let mut values: Vec<String> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::References && r.reference_name == "view")
            .map(|r| {
                let owner = nodes.iter().find(|n| n.id == r.from_node_id).map_or_else(
                    || "?".to_string(),
                    |n| format!("{}:{}", n.kind.as_str(), n.name),
                );
                format!("{}:{}<-{owner}", r.line, r.col)
            })
            .collect();
        values.sort();
        assert_eq!(values, ["5:24<-variable:urlpatterns", "6:8<-file:urls.py"]);
    }

    #[test]
    fn go_var_and_const_declarations() {
        let src = r#"
package main
const MaxSize = 100
var counter int
func main() { _ = counter }
"#;
        let (nodes, _) = run("v.go", src, Language::Go);
        assert!(has_node(&nodes, NodeKind::Constant, "MaxSize"));
        assert!(has_node(&nodes, NodeKind::Variable, "counter"));
    }

    /// #1510 / PR #1511 — a file-scope declaration's initializer call must
    /// attribute to the DECLARED symbol. It landed on the file node before, so
    /// `callers target` answered with a filename.
    #[test]
    fn declaration_initializer_call_attributes_to_the_declaration() {
        let src = r#"
export function target(): number { return 1; }
export const value = target();
"#;
        let (nodes, refs) = run("d.ts", src, Language::TypeScript);
        let value_id = node(&nodes, NodeKind::Constant, "value").id.clone();
        let sources: Vec<&str> = refs
            .iter()
            .filter(|r| r.reference_name == "target" && r.reference_kind == EdgeKind::Calls)
            .map(|r| r.from_node_id.as_str())
            .collect();
        assert_eq!(
            sources,
            vec![value_id.as_str()],
            "the initializer call must come from `value`, not the file node"
        );
    }

    /// The control for the test above: a declaration initializer INSIDE a
    /// function still attributes to that function, so the fix cannot leak past
    /// file scope and re-point every local call at its local binding.
    #[test]
    fn function_local_declaration_initializer_still_attributes_to_the_function() {
        let src = r#"
export function target(): number { return 1; }
export function wrapper(): number {
  const inner = target();
  return inner;
}
"#;
        let (nodes, refs) = run("d.ts", src, Language::TypeScript);
        let wrapper_id = node(&nodes, NodeKind::Function, "wrapper").id.clone();
        let sources: Vec<&str> = refs
            .iter()
            .filter(|r| r.reference_name == "target" && r.reference_kind == EdgeKind::Calls)
            .map(|r| r.from_node_id.as_str())
            .collect();
        assert_eq!(
            sources,
            vec![wrapper_id.as_str()],
            "a function-local initializer call must stay attributed to the function"
        );
    }

    /// Multi-declarator statements attribute each initializer to ITS OWN
    /// declarator, so `const a = f(), b = g()` does not collapse both calls onto
    /// whichever node happened to be created last.
    #[test]
    fn multi_declarator_initializers_attribute_per_declarator() {
        let src = r#"
export function f(): number { return 1; }
export function g(): number { return 2; }
const a = f(), b = g();
"#;
        let (nodes, refs) = run("m.ts", src, Language::TypeScript);
        let a_id = node(&nodes, NodeKind::Constant, "a").id.clone();
        let b_id = node(&nodes, NodeKind::Constant, "b").id.clone();
        let pairs: Vec<(&str, &str)> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| (r.from_node_id.as_str(), r.reference_name.as_str()))
            .collect();
        assert!(
            pairs.contains(&(a_id.as_str(), "f")),
            "`a = f()` must attribute to `a`: {pairs:?}"
        );
        assert!(
            pairs.contains(&(b_id.as_str(), "g")),
            "`b = g()` must attribute to `b`: {pairs:?}"
        );
    }

    #[test]
    fn php_class_method_and_const_extracted() {
        let src = r#"<?php
class Model {
    const KIND = "model";
    public function run() { return 1; }
}
"#;
        let (nodes, _) = run("Model.php", src, Language::Php);
        assert!(has_node(&nodes, NodeKind::Constant, "KIND"));
        assert!(has_node(&nodes, NodeKind::Method, "run"));
    }

    #[test]
    fn typescript_const_variable_and_arrow_function() {
        let src = r#"
export const PI = 3.14;
export const greet = (name: string) => name;
"#;
        let (nodes, _) = run("c.ts", src, Language::TypeScript);
        assert!(has_node(&nodes, NodeKind::Constant, "PI"));
        assert!(has_node(&nodes, NodeKind::Function, "greet"));
    }

    #[test]
    fn typescript_object_literal_emits_only_direct_callable_members() {
        let src = r#"
function helper() {}
export const api = {
    run() { helper(); },
    stop: () => helper(),
    nested: {
        hidden() { helper(); },
    },
};
"#;
        let (nodes, refs) = run("api.ts", src, Language::TypeScript);
        let api = node(&nodes, NodeKind::Constant, "api");
        let run = node(&nodes, NodeKind::Function, "run");
        let stop = node(&nodes, NodeKind::Function, "stop");
        assert!(!has_node(&nodes, NodeKind::Function, "hidden"));
        for member in [run, stop] {
            assert!(
                refs.iter().any(|reference| {
                    reference.from_node_id == member.id
                        && reference.reference_kind == EdgeKind::Calls
                        && reference.reference_name == "helper"
                }),
                "helper call must belong to {}",
                member.name
            );
        }
        assert!(
            nodes
                .iter()
                .filter(|candidate| candidate.name == "run" || candidate.name == "stop")
                .all(|candidate| {
                    candidate.start_line >= api.start_line && candidate.end_line <= api.end_line
                })
        );
    }

    #[test]
    fn typescript_class_fields_and_methods() {
        let src = r#"
class Widget {
    private name: string;
    static count: number;
    render(): string { return this.name; }
}
"#;
        let (nodes, _) = run("w.ts", src, Language::TypeScript);
        assert!(has_node(&nodes, NodeKind::Property, "name"));
        assert!(has_node(&nodes, NodeKind::Method, "render"));
    }

    #[test]
    fn python_class_with_method_and_field() {
        let src = r#"
class Account:
    balance = 0
    def deposit(self, amount):
        self.balance += amount
"#;
        let (nodes, _) = run("acc.py", src, Language::Python);
        assert!(has_node(&nodes, NodeKind::Class, "Account"));
        assert!(has_node(&nodes, NodeKind::Method, "deposit"));
    }

    #[test]
    fn rust_enum_struct_and_type_alias() {
        let src = r#"
pub enum Color { Red, Green, Blue }
pub struct Point { x: i32, y: i32 }
pub type Id = u64;
"#;
        let (nodes, _) = run("t.rs", src, Language::Rust);
        assert!(has_node(&nodes, NodeKind::Enum, "Color"));
        assert!(has_node(&nodes, NodeKind::Struct, "Point"));
        assert!(has_node(&nodes, NodeKind::EnumMember, "Red"));
    }

    #[test]
    fn kotlin_class_inheritance_records_extends() {
        let src = r#"
open class Base
class Derived : Base()
interface Named
class Widget : Base(), Named
"#;
        let (_, refs) = run("k.kt", src, Language::Kotlin);
        assert!(has_ref(&refs, EdgeKind::Extends, "Base"));
    }

    #[test]
    fn swift_class_inheritance_records_extends() {
        let src = r#"
class Base {}
protocol Named {}
class Widget: Base, Named {}
"#;
        let (_, refs) = run("s.swift", src, Language::Swift);
        assert!(has_ref(&refs, EdgeKind::Extends, "Base"));
    }

    /// Upstream #912: Lombok's members are nodes of their class, in
    /// upstream's order (a local class's first: it is done during the body
    /// walk), anchored on the field's or the class's name token;
    /// a static field gets none, `@Value` makes no setter, a member the class
    /// declares (or a nested class's) is not generated again only when it is
    /// the class's own, and a local class gets its members too.
    #[test]
    fn lombok_members_are_synthesized_in_upstreams_order() {
        let src = "package app;\n\nimport lombok.*;\n\n@lombok.Value\n@SuperBuilder\n@CommonsLog\n@Slf4j\npublic class Point {\n    int x, y;\n    boolean isOn;\n    Boolean ready;\n    java.util.List<String> tags;\n    static int count;\n    private Object log;\n\n    class Inner {\n        int getX() { return 0; }\n    }\n\n    void build() {\n        @Getter class Local {\n            String label;\n        }\n    }\n}\n";
        let (nodes, _) = run("src/app/Point.java", src, Language::Java);
        // Qualified name, kind, line, column, signature, docstring, static.
        type Synthesized<'a> = (
            String,
            NodeKind,
            i64,
            i64,
            Option<&'a str>,
            Option<&'a str>,
            bool,
        );
        let lombok: Vec<Synthesized> = nodes
            .iter()
            .filter(|node| node.decorators.iter().any(|d| d == "lombok"))
            .map(|node| {
                (
                    node.qualified_name.clone(),
                    node.kind,
                    node.start_line,
                    node.start_column,
                    node.signature.as_deref(),
                    node.docstring.as_deref(),
                    node.is_static,
                )
            })
            .collect();
        let value = Some("Lombok-generated (@Value)");
        let method = |qualified: &str, line, column, signature, docstring, is_static| {
            (
                qualified.to_string(),
                NodeKind::Method,
                line,
                column,
                Some(signature),
                docstring,
                is_static,
            )
        };
        assert_eq!(
            lombok,
            [
                method(
                    "app::Point::build::Local::getLabel",
                    23,
                    19,
                    "String getLabel()",
                    Some("Lombok-generated (@Getter)"),
                    false
                ),
                method("app::Point::getX", 10, 8, "int getX()", value, false),
                method("app::Point::getY", 10, 11, "int getY()", value, false),
                method("app::Point::isOn", 11, 12, "boolean isOn()", value, false),
                method(
                    "app::Point::getReady",
                    12,
                    12,
                    "Boolean getReady()",
                    value,
                    false
                ),
                method(
                    "app::Point::getTags",
                    13,
                    27,
                    "java.util.List<String> getTags()",
                    value,
                    false
                ),
                method(
                    "app::Point::getLog",
                    15,
                    19,
                    "Object getLog()",
                    value,
                    false
                ),
                method(
                    "app::Point::builder",
                    9,
                    13,
                    "static Point.PointBuilder builder()",
                    Some("Lombok-generated (@SuperBuilder)"),
                    true
                ),
                method(
                    "app::Point::toString",
                    9,
                    13,
                    "String toString()",
                    value,
                    false
                ),
                method(
                    "app::Point::equals",
                    9,
                    13,
                    "boolean equals(Object o)",
                    value,
                    false
                ),
                method(
                    "app::Point::hashCode",
                    9,
                    13,
                    "int hashCode()",
                    value,
                    false
                ),
            ]
        );
        let get_tags = node(&nodes, NodeKind::Method, "getTags");
        assert_eq!(get_tags.return_type.as_deref(), Some("List"));
        assert_eq!(get_tags.visibility.as_deref(), Some("public"));
        assert_eq!(node(&nodes, NodeKind::Method, "isOn").return_type, None);
        assert_eq!(
            node(&nodes, NodeKind::Method, "builder")
                .return_type
                .as_deref(),
            Some("PointBuilder")
        );
        // The class declares its own `log`, so no logger is generated, and a
        // nested class's `getX` does not hide the outer one's.
        assert!(!nodes.iter().any(|n| n.kind == NodeKind::Field
            && n.name == "log"
            && n.decorators.iter().any(|d| d == "lombok")));
        assert!(
            nodes
                .iter()
                .any(|n| n.qualified_name == "app::Point::Inner::getX" && n.decorators.is_empty())
        );
        assert!(!nodes.iter().any(|n| n.name.starts_with("set")));
        assert!(!nodes.iter().any(|n| n.name == "getCount"));
    }

    /// Upstream #912: a setter for every non-final field of a `@Data` class,
    /// a class-level `@Getter` with a field-level `@Setter`, and the logger of
    /// the first `@Log*` annotation.
    #[test]
    fn lombok_setters_and_the_logger_follow_their_annotations() {
        let src = "package app;\n\n@Getter\n@Log4j2\n@Slf4j\nclass Bean {\n    @Setter private int a;\n    private final int b = 1;\n    @lombok.Setter boolean isOk;\n}\n\n@Data\nclass Row {\n    private final long id;\n    private String name;\n}\n";
        let (nodes, _) = run("src/app/Bean.java", src, Language::Java);
        let names = |class: &str| {
            let mut out: Vec<String> = nodes
                .iter()
                .filter(|n| n.decorators.iter().any(|d| d == "lombok"))
                .filter(|n| n.qualified_name.starts_with(&format!("app::{class}::")))
                .map(|n| {
                    format!(
                        "{:?} {} {}",
                        n.kind,
                        n.name,
                        n.docstring.as_deref().unwrap_or("")
                    )
                })
                .collect();
            out.sort();
            out
        };
        assert_eq!(
            names("Bean"),
            [
                "Field log Lombok-generated (@Log4j2)",
                "Method getA Lombok-generated (@Getter)",
                "Method getB Lombok-generated (@Getter)",
                "Method isOk Lombok-generated (@Getter)",
                "Method setA Lombok-generated (@Setter)",
                "Method setOk Lombok-generated (@Setter)",
            ]
        );
        assert_eq!(
            names("Row"),
            [
                "Method equals Lombok-generated (@Data)",
                "Method getId Lombok-generated (@Data)",
                "Method getName Lombok-generated (@Data)",
                "Method hashCode Lombok-generated (@Data)",
                "Method setName Lombok-generated (@Data)",
                "Method toString Lombok-generated (@Data)",
            ]
        );
        let log = node(&nodes, NodeKind::Field, "log");
        assert!(log.is_static);
        assert_eq!(log.visibility.as_deref(), Some("private"));
        assert_eq!(log.signature.as_deref(), Some("Logger log"));
        assert_eq!(
            node(&nodes, NodeKind::Method, "setOk").signature.as_deref(),
            Some("void setOk(boolean isOk)")
        );
    }

    /// Upstream #2174: a Kotlin infix call is a call of the infix function
    /// in the middle, `receiver.fn` when the left operand is a plain name
    /// (`this` and `super` are none), else the bare name, at the start of the
    /// expression; a literal left operand records nothing.
    #[test]
    fn kotlin_infix_calls_record_the_infix_function() {
        let src = "package app\n\nclass Ops(private val id: Column) {\n    fun same(id1: Int) = id eq id1\n\n    fun wire() {\n        single { Ops(Column()) } bind Ops::class\n        val pair = this to id\n        val skip = \"a\" to 1\n        val bits = (id1 shl 2) or 1\n    }\n}\n";
        let (_, refs) = run("src/app/Ops.kt", src, Language::Kotlin);
        let column = |line: usize, needle: &str| {
            src.lines()
                .nth(line - 1)
                .and_then(|text| text.find(needle))
                .expect("needle") as i64
        };
        let mut calls: Vec<(&str, i64, i64)> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .filter(|r| {
                matches!(
                    r.reference_name.as_str(),
                    "id.eq" | "eq" | "bind" | "to" | "this.to" | "id1.shl" | "or"
                )
            })
            .map(|r| (r.reference_name.as_str(), r.line, r.col))
            .collect();
        calls.sort_unstable();
        assert_eq!(
            calls,
            [
                ("bind", 7, column(7, "single")),
                ("id.eq", 4, column(4, "id eq")),
                ("id1.shl", 10, column(10, "id1 shl")),
                ("or", 10, column(10, "(id1")),
                ("to", 8, column(8, "this")),
            ]
        );
    }

    /// Upstream #2194: a Java enum constant or Kotlin enum entry with a body
    /// of its own declares members under the constant; a Rust struct-like
    /// variant's fields are no body.
    #[test]
    fn enum_constant_bodies_declare_members_under_the_constant() {
        let qualified = |nodes: &[Node], kind: NodeKind| {
            let mut out: Vec<String> = nodes
                .iter()
                .filter(|node| node.kind == kind)
                .map(|node| node.qualified_name.clone())
                .collect();
            out.sort();
            out
        };
        let java = "package app;\n\npublic enum Op {\n  PLUS {\n    int apply(int a) { return a; }\n  },\n  MINUS;\n\n  int apply(int a) { return 0; }\n}\n";
        let (nodes, _) = run("src/app/Op.java", java, Language::Java);
        assert_eq!(
            qualified(&nodes, NodeKind::Method),
            ["app::Op::PLUS::apply", "app::Op::apply"]
        );
        assert_eq!(
            qualified(&nodes, NodeKind::EnumMember),
            ["app::Op::MINUS", "app::Op::PLUS"]
        );
        let kotlin = "package app\n\nenum class Factory {\n  NewBuffer {\n    override val single: Boolean = false\n    override fun pipe(): Int = 1\n  };\n\n  abstract val single: Boolean\n  abstract fun pipe(): Int\n}\n";
        let (nodes, _) = run("src/app/Factory.kt", kotlin, Language::Kotlin);
        assert_eq!(
            qualified(&nodes, NodeKind::Method),
            ["app::Factory::NewBuffer::pipe", "app::Factory::pipe"]
        );
        assert_eq!(
            qualified(&nodes, NodeKind::Field),
            ["app::Factory::NewBuffer::single", "app::Factory::single"]
        );
        let rust = "enum Shape {\n    Rect { width: u32 },\n    Dot,\n}\n";
        let (nodes, _) = run("src/shape.rs", rust, Language::Rust);
        assert!(
            !nodes
                .iter()
                .any(|node| node.qualified_name.starts_with("Shape::Rect::")),
            "{nodes:#?}"
        );
    }

    #[test]
    fn java_class_extends_and_implements() {
        let src = r#"
class Base {}
interface Named {}
class Widget extends Base implements Named {
    public void run() {}
}
"#;
        let (_, refs) = run("W.java", src, Language::Java);
        assert!(has_ref(&refs, EdgeKind::Extends, "Base"));
        assert!(has_ref(&refs, EdgeKind::Implements, "Named"));
    }

    /// tree-sitter-java wraps a class's interfaces and an interface's
    /// parents in a `type_list`: each type is its own reference, at its own
    /// place (upstream `tree-sitter.ts`), never the list as one name.
    #[test]
    fn java_heritage_lists_read_each_type() {
        let src = "interface Repo {}\ninterface Store {}\nclass JpaRepo extends Base implements Repo, Store {}\ninterface Combined extends Repo, Store {}\nclass One implements Repo {}\n";
        let (_, refs) = run("J.java", src, Language::Java);
        let heritage: Vec<(EdgeKind, &str, i64, i64)> = refs
            .iter()
            .filter(|r| matches!(r.reference_kind, EdgeKind::Extends | EdgeKind::Implements))
            .map(|r| (r.reference_kind, r.reference_name.as_str(), r.line, r.col))
            .collect();
        assert_eq!(
            heritage,
            [
                (EdgeKind::Extends, "Base", 3, 22),
                (EdgeKind::Implements, "Repo", 3, 38),
                (EdgeKind::Implements, "Store", 3, 44),
                (EdgeKind::Extends, "Repo", 4, 27),
                (EdgeKind::Extends, "Store", 4, 33),
                (EdgeKind::Implements, "Repo", 5, 21),
            ]
        );
    }

    #[test]
    fn ruby_extend_and_prepend_record_implements() {
        let src = r#"
module M1; end
module M2; end
class C
  extend M1
  prepend M2
end
"#;
        let (_, refs) = run("c.rb", src, Language::Ruby);
        assert!(has_ref(&refs, EdgeKind::Implements, "M1"));
        assert!(has_ref(&refs, EdgeKind::Implements, "M2"));
    }

    // ---- Ruby receiver.method extraction (#1110) ----

    #[test]
    fn ruby_instance_method_call_records_calls_to_method() {
        // `logger.log(msg)` → a Calls edge to the method with its receiver
        // (`logger.log`, G11), never to the receiver alone. Regression: the
        // pre-#1110 fall-through emitted the receiver text as the callee.
        let src = r#"
def run(logger, msg)
  logger.log(msg)
end
"#;
        let (_, refs) = run("i.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "logger.log"),
            "expected Calls edge to method `logger.log`, got: {refs:?}"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "logger"),
            "receiver `logger` must not be recorded as the callee: {refs:?}"
        );
    }

    #[test]
    fn ruby_class_method_call_records_calls_to_method() {
        // `Foo.bar` (constant receiver = class-method call) → Calls `Foo.bar`,
        // and a reference to the constant `Foo` (G11).
        let src = r#"
def run
  Foo.bar(1)
end
"#;
        let (_, refs) = run("cm.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "Foo.bar"),
            "expected Calls edge to class method `Foo.bar`, got: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::References, "Foo"),
            "a constant receiver is a reference: {refs:?}"
        );
    }

    #[test]
    fn ruby_new_construction_records_instantiates() {
        // `Foo.new` / `Foo.new(1)` (Ruby construction) → Instantiates edge to the
        // receiver class (`Foo`), NOT a Calls edge to `new`.
        let src = r#"
def build
  a = Foo.new
  b = Bar.new(1, 2)
  [a, b]
end
"#;
        let (_, refs) = run("n.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Foo"),
            "expected Instantiates edge to `Foo`, got: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Bar"),
            "expected Instantiates edge to `Bar`, got: {refs:?}"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "new"),
            "`.new` construction must not emit a Calls edge to `new`: {refs:?}"
        );
    }

    #[test]
    fn ruby_namespaced_new_construction_uses_last_segment() {
        // `Foo::Bar.new` → Instantiates the qualified receiver's LAST segment
        // (`Bar`), mirroring extract_instantiation's `.`/`:` truncation.
        let src = r#"
def build
  Foo::Bar.new
end
"#;
        let (_, refs) = run("ns.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Bar"),
            "expected Instantiates edge to `Bar`, got: {refs:?}"
        );
    }

    #[test]
    fn ruby_instance_new_is_calls_not_instantiates() {
        // A NON-constant receiver `.new` (`factory.new`) is an ordinary method
        // call, not a construction — Calls `factory.new`, never Instantiates.
        let src = r#"
def build(factory)
  factory.new
end
"#;
        let (_, refs) = run("in.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "factory.new"),
            "expected Calls edge to `factory.new`, got: {refs:?}"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Instantiates, "factory"),
            "instance `.new` must not Instantiate the receiver: {refs:?}"
        );
    }

    #[test]
    fn ruby_chained_call_records_last_method() {
        // `a.b.c(x)`: receiver is itself a `call` (`a.b`); the OUTER method is
        // recorded with that receiver, `a.b.c`.
        let src = r#"
def run(a, x)
  a.b.c(x)
end
"#;
        let (_, refs) = run("ch.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "a.b.c"),
            "expected Calls edge to `a.b.c`, got: {refs:?}"
        );
    }

    #[test]
    fn ruby_bare_include_extend_prepend_unchanged() {
        // Regression: receiver-less `include`/`extend`/`prepend` still record
        // Implements edges and must NOT be turned into Calls edges by the new
        // receiver.method path.
        let src = r#"
module M1; end
module M2; end
module M3; end
class C
  include M1
  extend M2
  prepend M3
end
"#;
        let (_, refs) = run("b.rb", src, Language::Ruby);
        assert!(has_ref(&refs, EdgeKind::Implements, "M1"));
        assert!(has_ref(&refs, EdgeKind::Implements, "M2"));
        assert!(has_ref(&refs, EdgeKind::Implements, "M3"));
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "M1"),
            "bare include must not emit a Calls edge: {refs:?}"
        );
    }

    #[test]
    fn ruby_bare_receiverless_call_unchanged() {
        // A bare receiver-less method call (`puts x`) still flows through the
        // generic call path and records a Calls edge to the bare name.
        let src = r#"
def run(x)
  helper(x)
end
"#;
        let (_, refs) = run("br.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "helper"),
            "expected Calls edge to bare `helper`, got: {refs:?}"
        );
    }

    #[test]
    fn ruby_top_level_receiver_call_records_edge() {
        // A receiver-bearing call at FILE scope (not inside a method body) flows
        // through visit_node → visit_ruby_node, exercising the top-level descent
        // path: `Foo.new` Instantiates, and its nested argument call is walked.
        let src = r#"
Registry.register(Widget.new)
"#;
        let (_, refs) = run("top.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "Registry.register"),
            "expected Calls edge to `Registry.register`, got: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Widget"),
            "nested `Widget.new` argument must be walked → Instantiates: {refs:?}"
        );
    }

    #[test]
    fn ruby_nested_call_in_arguments_is_walked() {
        // `logger.log(other.format(x))` inside a method body: the outer call
        // records `logger.log`, and the nested argument call `other.format` is
        // still walked via visit_ruby_call_arguments.
        let src = r#"
def run(logger, other, x)
  logger.log(other.format(x))
end
"#;
        let (_, refs) = run("na.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "logger.log"),
            "outer: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::Calls, "other.format"),
            "nested argument call `other.format` must be walked: {refs:?}"
        );
    }

    #[test]
    fn ruby_nested_call_in_receiver_is_walked() {
        // `factory.build.run`: the receiver of the outer `.run` is itself the
        // call `factory.build`; walking the receiver records it too.
        let src = r#"
def go(factory)
  factory.build.run
end
"#;
        let (_, refs) = run("nr.rb", src, Language::Ruby);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "factory.build.run"),
            "outer: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::Calls, "factory.build"),
            "nested receiver call `factory.build` must be walked: {refs:?}"
        );
    }

    #[test]
    fn typescript_interface_extracted() {
        let src = r#"
export interface Shape {
    area(): number;
}
"#;
        let (nodes, _) = run("i.ts", src, Language::TypeScript);
        assert!(has_node(&nodes, NodeKind::Interface, "Shape"));
    }

    #[test]
    fn python_import_statement_extracts_import_node() {
        let src = r#"
import os
import sys as system
"#;
        let (nodes, refs) = run("imp.py", src, Language::Python);
        assert!(has_node(&nodes, NodeKind::Import, "os"));
        assert!(has_node(&nodes, NodeKind::Import, "sys"));
        assert!(has_ref(&refs, EdgeKind::Imports, "os"));
    }

    #[test]
    fn rust_use_binding_refs_emitted() {
        let src = r#"
use std::collections::HashMap;
use crate::helpers::{make, Helper};
pub fn run() {}
"#;
        let (_, refs) = run("u.rs", src, Language::Rust);
        assert!(has_ref(
            &refs,
            EdgeKind::Imports,
            "std::collections::HashMap"
        ));
    }

    #[test]
    fn php_class_static_method_call_records_call() {
        let src = r#"<?php
class W {
    public function run() {
        Logger::log("x");
    }
}
"#;
        let (_, refs) = run("w2.php", src, Language::Php);
        assert!(
            refs.iter()
                .any(|r| r.reference_kind == EdgeKind::Calls && r.reference_name.contains("log")),
            "expected a Calls ref: {refs:#?}"
        );
    }

    #[test]
    fn c_struct_and_function_extracted() {
        let src = r#"
struct Point { int x; int y; };
int add(int a, int b) { return a + b; }
"#;
        let (nodes, _) = run("p.c", src, Language::C);
        assert!(has_node(&nodes, NodeKind::Function, "add"));
    }

    #[test]
    fn dart_class_and_method_extracted() {
        let src = r#"
class Widget {
  int count = 0;
  void render() {}
}
"#;
        let (nodes, _) = run("w.dart", src, Language::Dart);
        assert!(has_node(&nodes, NodeKind::Class, "Widget"));
        assert!(has_node(&nodes, NodeKind::Method, "render"));
    }

    #[test]
    fn python_from_import_emits_binding_refs() {
        let src = r#"
from os.path import join, dirname as dn
from mod import *
"#;
        let (_, refs) = run("fi.py", src, Language::Python);
        assert!(has_ref(&refs, EdgeKind::Imports, "join"));
        assert!(has_ref(&refs, EdgeKind::Imports, "dn"));
    }

    #[test]
    fn typescript_named_namespace_and_default_imports() {
        let src = r#"
import { foo, bar as baz } from './mod';
import * as ns from './ns';
import Def from './def';
"#;
        let (_, refs) = run("ti.ts", src, Language::TypeScript);
        assert!(has_ref(&refs, EdgeKind::Imports, "foo"));
        assert!(has_ref(&refs, EdgeKind::Imports, "baz"));
        assert!(has_ref(&refs, EdgeKind::Imports, "ns"));
        assert!(has_ref(&refs, EdgeKind::Imports, "Def"));
    }

    #[test]
    fn lua_require_bracket_string_module() {
        let src = r#"
local m = require([[shared.bracket]])
return m
"#;
        let (nodes, _) = run("b.lua", src, Language::Lua);
        assert!(has_node(&nodes, NodeKind::Import, "shared.bracket"));
    }

    #[test]
    fn go_grouped_imports_extracted() {
        let src = r#"
package main
import (
    "fmt"
    "os"
)
func main() { fmt.Println(os.Args) }
"#;
        let (nodes, refs) = run("gi.go", src, Language::Go);
        assert!(has_node(&nodes, NodeKind::Import, "fmt"));
        assert!(has_node(&nodes, NodeKind::Import, "os"));
        assert!(has_ref(&refs, EdgeKind::Imports, "fmt"));
    }

    #[test]
    fn rust_use_grouped_binding_refs() {
        let src = r#"
use std::collections::HashMap;
use crate::helpers::{make, Helper};
pub fn run() {}
"#;
        let (_, refs) = run("ur.rs", src, Language::Rust);
        assert!(has_ref(
            &refs,
            EdgeKind::Imports,
            "std::collections::HashMap"
        ));
    }

    #[test]
    fn misparsed_anonymous_arrow_visits_body_calls() {
        let src = r#"
function helper() {}
const run = () => { helper(); };
"#;
        let (_, refs) = run("anon.ts", src, Language::TypeScript);
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    #[test]
    fn objc_selector_expression_in_call() {
        let src = r#"
@implementation W
- (void)setup {
    [self performSelector:@selector(fire)];
}
- (void)fire {}
@end
"#;
        let (nodes, _) = run("w.m", src, Language::ObjC);
        assert!(has_node(&nodes, NodeKind::Method, "setup"));
    }

    #[test]
    fn r_top_level_right_assign_variable() {
        let src = r#"
compute() -> result
"#;
        let (nodes, _) = run("ra.R", src, Language::R);
        assert!(has_node(&nodes, NodeKind::Variable, "result"));
    }

    #[test]
    fn clean_comment_strips_lua_block_marker() {
        assert_eq!(super::clean_comment("--[[ lua block ]]"), "lua block");
        assert_eq!(super::clean_comment("--[==[ level ]==]"), "level");
    }

    #[test]
    fn lua_block_comment_docstring_is_cleaned() {
        let src = r#"
--[[ Adds numbers. ]]
function add(a, b) return a + b end
"#;
        let (nodes, _) = run("m.lua", src, Language::Lua);
        let add = node(&nodes, NodeKind::Function, "add");
        assert_eq!(add.docstring.as_deref(), Some("Adds numbers."));
    }

    #[test]
    fn dart_abstract_method_signature_name() {
        let src = r#"
abstract class Shape {
  double area();
  String describe();
}
"#;
        let (nodes, _) = run("shape.dart", src, Language::Dart);
        assert!(has_node(&nodes, NodeKind::Class, "Shape"));
    }

    #[test]
    fn kotlin_object_and_function_extracted() {
        let src = r#"
object Registry {
    fun register() {}
}
fun topLevel() {}
"#;
        let (nodes, _) = run("k2.kt", src, Language::Kotlin);
        assert!(has_node(&nodes, NodeKind::Function, "topLevel"));
    }

    #[test]
    fn csharp_class_method_and_field() {
        let src = r#"
class Widget {
    private int count;
    public void Render() {}
}
"#;
        let (nodes, _) = run("W.cs", src, Language::CSharp);
        assert!(has_node(&nodes, NodeKind::Class, "Widget"));
        assert!(has_node(&nodes, NodeKind::Method, "Render"));
    }

    /// Upstream #2348: a target-typed `new()` initializing a field or
    /// property instantiates the class its declared type names, by the
    /// type's last segment and without type arguments or `?`; a predefined,
    /// array or tuple type names none, and in a method body it stays
    /// invisible.
    #[test]
    fn csharp_target_typed_new_names_the_declared_class() {
        let src = r#"
class Box {
    private Foo _a = new();
    private List<Foo> _b = new();
    private Ns.Bar _c = new();
    private global::Baz _d = new();
    private Qux? _e = new();
    private int _f = new();
    private Foo[] _g = new();
    private (int, int) _h = new();
    public Item P { get; } = new();
    public void Run() { Widget w = new(); }
}
"#;
        let (nodes, refs) = run("Box.cs", src, Language::CSharp);
        let created = |member: &str| -> Vec<String> {
            let from = nodes
                .iter()
                .find(|n| n.name == member)
                .unwrap_or_else(|| panic!("missing {member}"));
            refs.iter()
                .filter(|r| r.from_node_id == from.id && r.reference_kind == EdgeKind::Instantiates)
                .map(|r| r.reference_name.clone())
                .collect()
        };
        assert_eq!(created("_a"), ["Foo"]);
        assert_eq!(created("_b"), ["List"]);
        assert_eq!(created("_c"), ["Bar"]);
        assert_eq!(created("_d"), ["Baz"]);
        assert_eq!(created("_e"), ["Qux"]);
        assert!(created("_f").is_empty());
        assert!(created("_g").is_empty());
        assert!(created("_h").is_empty());
        assert_eq!(created("P"), ["Item"]);
        assert!(created("Run").is_empty());
        assert!(!has_ref(&refs, EdgeKind::Instantiates, "Widget"));
    }

    /// Upstream #2345 and #2348: a C# property's accessor bodies and value,
    /// and a field declarator, are walked as that member, while the
    /// attributes on the declaration are not.
    #[test]
    fn csharp_member_bodies_are_walked_without_their_attributes() {
        let src = r#"
class Box {
    [Obsolete(Reason())] public int P { get { return Get(); } set { Put(value); } }
    [Obsolete(Reason())] private int _f = Seed();
}
"#;
        let (nodes, refs) = run("Box.cs", src, Language::CSharp);
        let calls = |member: &str| -> Vec<String> {
            let from = nodes
                .iter()
                .find(|n| n.name == member)
                .unwrap_or_else(|| panic!("missing {member}"));
            refs.iter()
                .filter(|r| r.from_node_id == from.id && r.reference_kind == EdgeKind::Calls)
                .map(|r| r.reference_name.clone())
                .collect()
        };
        assert_eq!(calls("P"), ["Get", "Put"]);
        assert_eq!(calls("_f"), ["Seed"]);
        assert!(!has_ref(&refs, EdgeKind::Calls, "Reason"));
    }

    #[test]
    fn cpp_class_and_method_extracted() {
        let src = r#"
class Widget {
public:
    void render();
    int count;
};
void Widget::render() {}
"#;
        let (nodes, _) = run("w.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Class, "Widget"));
    }

    // ---- Round 3: C++ extraction-quality batch (#1093/#1096/#1061/#1035/#1100-1103) ----

    // #1093 — skip bodiless C++ forward declarations.
    #[test]
    fn cpp_bodiless_forward_class_is_skipped() {
        let src = r#"
class Foo;
class Bar { public: void x(); };
"#;
        let (nodes, _) = run("f.cpp", src, Language::Cpp);
        // The bodiless forward declaration must NOT be indexed as a class node.
        assert!(
            !has_node(&nodes, NodeKind::Class, "Foo"),
            "bodiless `class Foo;` should be skipped"
        );
        // The real definition with a body is still indexed.
        assert!(has_node(&nodes, NodeKind::Class, "Bar"));
    }

    #[test]
    fn c_bodiless_forward_struct_is_skipped() {
        // C forward struct decl already skipped via extract_struct's body gate;
        // guard that a bodiless C++ struct fwd-decl is skipped too and the real
        // one kept (struct gate is language-agnostic, this locks it).
        let src = r#"
struct Foo;
struct Bar { int x; };
"#;
        let (nodes, _) = run("f.cpp", src, Language::Cpp);
        assert!(!has_node(&nodes, NodeKind::Struct, "Foo"));
        assert!(has_node(&nodes, NodeKind::Struct, "Bar"));
    }

    // ---- Batch B4: C leading attribute macros (upstream b6a05d1) ----

    const C_ATTR_DEFINE: &str = "#define SEC_ATTR __attribute__((section(\".init\")))\n";

    fn c_names(src: &str) -> Vec<String> {
        let (nodes, _) = run("attrs.c", src, Language::C);
        nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Function)
            .map(|n| n.name.clone())
            .collect()
    }

    fn c_function_return_types(src: &str) -> Vec<(String, i64, String)> {
        let (nodes, _) = run("attrs.c", src, Language::C);
        let mut rows: Vec<(String, i64, String)> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Function)
            .map(|n| {
                (
                    n.name.clone(),
                    n.start_line,
                    n.return_type
                        .clone()
                        .unwrap_or_else(|| "<NULL>".to_string()),
                )
            })
            .collect();
        rows.sort_by_key(|(_, line, _)| *line);
        rows
    }

    #[test]
    fn c_leading_attr_macro_function_indexes_under_its_real_name() {
        let names = c_names(&format!(
            "{C_ATTR_DEFINE}SEC_ATTR UINT32 Foo (VOID) {{ return 0; }}\n"
        ));
        assert_eq!(
            names,
            vec!["Foo".to_string()],
            "a function behind a same-file-proved attribute macro must index as `Foo`"
        );
    }

    #[test]
    fn c_leading_attr_macro_with_macro_return_type_indexes_under_its_real_name() {
        let names = c_names(&format!("{C_ATTR_DEFINE}SEC_ATTR VOID Foo (VOID) {{ }}\n"));
        assert_eq!(
            names,
            vec!["Foo".to_string()],
            "a macro return type behind a leading attribute macro must not become the name"
        );
    }

    // NEGATIVE CONTROL for the tightened rule (#1311 follow-up). Firmware-flavoured
    // C where the leading ALL-CAPS token is a typedef'd RETURN TYPE or a
    // keyword-alias macro, NOT an attribute macro. The earlier purely structural
    // rule blanked the return type here (`EFI_STATUS`→`EFIAPI`, `STATIC`→dropped);
    // the return types below are the ones extraction produced BEFORE any blanking
    // existed, so this test fails under the permissive rule and passes under the
    // `#define`-proved one. `SEC_ATTR`'s define is present so the pass is ACTIVE.
    #[test]
    fn c_leading_typedef_return_and_keyword_alias_macros_keep_their_return_types() {
        let src = format!(
            "{C_ATTR_DEFINE}{}",
            concat!(
                "EFI_STATUS EFIAPI DriverEntry (VOID) {\n",
                "  return 0;\n",
                "}\n",
                "CONST CHAR8 *GetName (VOID) {\n",
                "  return 0;\n",
                "}\n",
                "STATIC void helper (void) {\n",
                "}\n",
                "UINT32 Untouched (void) {\n",
                "  return 0;\n",
                "}\n"
            )
        );
        assert_eq!(
            c_function_return_types(&src),
            vec![
                ("DriverEntry".to_string(), 2, "EFI_STATUS".to_string()),
                ("GetName".to_string(), 5, "CONST".to_string()),
                ("helper".to_string(), 8, "STATIC".to_string()),
                ("Untouched".to_string(), 10, "UINT32".to_string()),
            ]
        );
    }

    #[test]
    fn c_leading_attr_macro_without_a_visible_define_is_left_untouched() {
        assert_eq!(
            c_function_return_types("SEC_ATTR UINT32 Foo (VOID) { return 0; }\n"),
            vec![("UINT32".to_string(), 1, "SEC_ATTR".to_string())],
            "with no same-file `#define` the source must parse exactly as it did \
             before this pass existed — #1311 stays unfixed for header-defined macros"
        );
    }

    #[test]
    fn c_isolation_table_functions_all_index_under_real_names() {
        let src = concat!(
            "#define SEC_ATTR __attribute__((section(\".init\")))\n",
            "typedef unsigned int UINT32;\n",
            "#define VOID void\n",
            "\n",
            "SEC_ATTR VOID   GoodName (VOID)  { }\n",
            "SEC_ATTR UINT32 LostName (VOID)  { return 0; }\n",
            "UINT32 NoAttr (void) { return 0; }\n",
            "SEC_ATTR int BuiltinRet (void) { return 0; }\n",
            "__attribute__((section(\".init\"))) UINT32 RawAttr (void) { return 0; }\n",
            "SEC_ATTR UINT32 OneNamedArg (UINT32 x) { return x; }\n",
            "SEC_ATTR UINT32 *PtrRet (VOID) { return 0; }\n"
        );
        let names = c_names(src);
        for want in [
            "GoodName",
            "LostName",
            "NoAttr",
            "BuiltinRet",
            "RawAttr",
            "OneNamedArg",
            "PtrRet",
        ] {
            assert!(
                names.iter().any(|n| n == want),
                "missing `{want}` among C function names: {names:?}"
            );
        }
        assert!(
            !names.iter().any(|n| n.contains('(')),
            "no parameter list may be stored as a function name: {names:?}"
        );
    }

    #[test]
    fn c_plain_typedef_return_and_macro_call_shapes_unaffected() {
        assert_eq!(c_names("UINT32 helper (void) { return 0; }\n"), ["helper"]);
        assert_eq!(
            c_names(&format!(
                "{C_ATTR_DEFINE}SEC_ATTR unsigned int f(void) {{ return 0; }}\n"
            )),
            ["f"]
        );
        let (nodes, _) = run("call.c", "void g(void) { MY_ASSERT(x); }\n", Language::C);
        let names: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Function)
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(names, ["g"]);
    }

    // #1093 NEGATIVE — a bodiless class in a language where that is a COMPLETE
    // definition (Kotlin `class Empty`) must still be indexed.
    #[test]
    fn kotlin_bodiless_class_is_still_indexed() {
        let src = r#"
class Empty
class WithBody { fun x() {} }
"#;
        let (nodes, _) = run("E.kt", src, Language::Kotlin);
        assert!(
            has_node(&nodes, NodeKind::Class, "Empty"),
            "Kotlin `class Empty` is a complete definition, must be kept"
        );
        assert!(has_node(&nodes, NodeKind::Class, "WithBody"));
    }

    #[test]
    fn scala_bodiless_class_is_still_indexed() {
        let src = r#"
class Empty
class WithBody { def x(): Int = 1 }
"#;
        let (nodes, _) = run("E.scala", src, Language::Scala);
        assert!(
            has_node(&nodes, NodeKind::Class, "Empty"),
            "Scala `class Empty` is a complete definition, must be kept"
        );
        assert!(has_node(&nodes, NodeKind::Class, "WithBody"));
    }

    // #1096 — conversion-operator name (`operator EState() const` -> `operator EState`).
    #[test]
    fn cpp_conversion_operator_name_recovered() {
        let src = r#"
class S {
public:
    operator EALSMovementState() const { return state; }
};
"#;
        let (nodes, _) = run("s.cpp", src, Language::Cpp);
        assert!(
            has_node(&nodes, NodeKind::Method, "operator EALSMovementState"),
            "conversion operator name should be `operator EALSMovementState`, got: {:?}",
            nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Method)
                .map(|n| n.name.as_str())
                .collect::<Vec<_>>()
        );
    }

    // #1061 — export/visibility-macro class recovery (name, base, members).
    #[test]
    fn cpp_export_macro_class_recovered() {
        let src = r#"
class MYMODULE_API UMyComponent : public UActorComponent {
public:
    void tick();
};
"#;
        let (nodes, refs) = run("c.cpp", src, Language::Cpp);
        assert!(
            has_node(&nodes, NodeKind::Class, "UMyComponent"),
            "export-macro class should be recovered as `UMyComponent`, got: {:?}",
            nodes
                .iter()
                .map(|n| (n.kind, n.name.as_str()))
                .collect::<Vec<_>>()
        );
        // The bogus function (`UActorComponent` misread as a fn) must not appear.
        assert!(!has_node(&nodes, NodeKind::Function, "UActorComponent"));
        // Direct inheritance link recovered.
        assert!(
            has_ref(&refs, EdgeKind::Extends, "UActorComponent"),
            "recovered class should Extends its base UActorComponent"
        );
    }

    #[test]
    fn cpp_export_macro_class_members_recovered() {
        // Members inside the recovered class are extracted (a struct is
        // default-public, so its members parse cleanly after recovery).
        let src = r#"
struct MYLIB_EXPORT Config {
    void reset() {}
};
"#;
        let (nodes, _) = run("m.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Struct, "Config"));
        assert!(
            has_node(&nodes, NodeKind::Method, "reset"),
            "recovered class member method should be extracted, got: {:?}",
            nodes
                .iter()
                .map(|n| (n.kind, n.name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cpp_export_macro_class_no_base() {
        let src = r#"
struct MYLIB_EXPORT Config {
    int value;
    void reset() {}
};
"#;
        let (nodes, _) = run("cfg.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Struct, "Config"));
        assert!(!has_node(&nodes, NodeKind::Function, "Config"));
        assert!(has_node(&nodes, NodeKind::Method, "reset"));
    }

    // #1035 — stack/brace construction records an Instantiates edge.
    #[test]
    fn cpp_stack_construction_records_instantiates() {
        let src = r#"
class Calculator {};
class Widget {};
void f() {
    Calculator calc(0);
    Widget w{1, 2};
}
"#;
        let (_, refs) = run("f.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Calculator"),
            "stack construction `Calculator calc(0)` should Instantiate Calculator"
        );
        assert!(
            has_ref(&refs, EdgeKind::Instantiates, "Widget"),
            "brace construction `Widget w{{1, 2}}` should Instantiate Widget"
        );
    }

    #[test]
    fn cpp_local_initialization_records_arity_scoped_constructor_calls() {
        let src = r#"
class Widget {
public:
    Widget() {}
    Widget(int value) {}
};
void build() {
    Widget plain;
    Widget braced{};
    Widget value(1);
    Widget vexing();
    Widget *pointer;
}
"#;
        let (nodes, refs) = run("constructors.cpp", src, Language::Cpp);
        let constructors = nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Method && node.name == "Widget")
            .collect::<Vec<_>>();
        assert_eq!(constructors.len(), 2);
        assert_eq!(constructors[0].signature.as_deref(), Some("()"));
        assert_eq!(constructors[1].signature.as_deref(), Some("(int value)"));

        let calls = refs
            .iter()
            .filter(|reference| reference.reference_kind == EdgeKind::Calls)
            .map(|reference| reference.reference_name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            vec![
                "codegraph:cpp-constructor:Widget#0",
                "codegraph:cpp-constructor:Widget#0",
                "codegraph:cpp-constructor:Widget#1",
            ],
            "most-vexing declarations and pointer declarations are not object construction"
        );
    }

    #[test]
    fn cpp_constructor_shape_handles_defaults_nested_types_and_names() {
        use crate::lang::cpp_constructor_shape;
        let shape = |signature: &str| {
            cpp_constructor_shape(signature).map(|shape| (shape.key, shape.min, shape.max))
        };

        assert_eq!(shape("()"), Some((String::new(), 0, 0)));
        assert_eq!(shape("(void)"), Some((String::new(), 0, 0)));
        assert_eq!(
            shape("(std::pair<int, int> value, int flags = 0)"),
            Some(("std::pair<int,int>,int".to_string(), 1, 2))
        );
        assert_eq!(
            shape("(void (*callback)(int, int), const char *text = \"a,b\")"),
            Some(("void(*callback)(int,int),constchar*".to_string(), 1, 2))
        );
        // A prototype and its definition share the key, whatever the names.
        assert_eq!(
            shape("(int value = 7);").map(|(key, ..)| key),
            shape("(int renamed)").map(|(key, ..)| key)
        );
        assert_eq!(
            shape("(unsigned int)"),
            Some(("unsignedint".to_string(), 1, 1))
        );
        assert_eq!(
            shape("(const Widget)"),
            Some(("constWidget".to_string(), 1, 1))
        );
        // A parameter pack and a comparison in a default are unreadable.
        assert_eq!(shape("(Args&&... args)"), None);
        assert_eq!(shape("(int x = a >= b)"), None);
    }

    #[test]
    fn cpp_heap_new_still_instantiates() {
        // Guard: the existing new_expression path is unchanged.
        let src = r#"
class Calculator {};
void f() { Calculator* c = new Calculator(0); }
"#;
        let (_, refs) = run("h.cpp", src, Language::Cpp);
        assert!(has_ref(&refs, EdgeKind::Instantiates, "Calculator"));
    }

    // #1172 — CUDA kernel-launch call edge survives the `<<<…>>>` blank.
    #[test]
    fn cuda_kernel_launch_call_edge() {
        let src = r#"
__global__ void add_kernel(int* p) {}
void host() {
    int* p;
    add_kernel<<<grid, block>>>(p);
}
"#;
        let (nodes, refs) = run("k.cu", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Function, "add_kernel"));
        assert!(
            has_ref(&refs, EdgeKind::Calls, "add_kernel"),
            "host launch should Call add_kernel, got: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cuda_templated_launch_call_edge() {
        let src = r#"
template <typename T, int N>
__global__ void scale_kernel(T* x) {}
void host() {
    float* x;
    scale_kernel<float, 256><<<g, b>>>(x);
}
"#;
        let (_, refs) = run("k.cu", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "scale_kernel"),
            "templated launch should Call scale_kernel (template args stripped), got: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cuda_macro_defined_kernel_recovered() {
        let src = r#"
DEFINE_FLASH_FORWARD_KERNEL(my_kernel, int n) { }
"#;
        let (nodes, _) = run("k.cu", src, Language::Cpp);
        assert!(
            has_node(&nodes, NodeKind::Function, "my_kernel"),
            "macro-defined kernel should be named my_kernel, got: {:?}",
            nodes
                .iter()
                .map(|n| (n.kind, n.name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cpp_primitive_declaration_no_instantiates() {
        // NEGATIVE: a plain primitive/local declaration must not create an edge.
        let src = r#"
void f() {
    int x = 0;
    int y(5);
}
"#;
        let (_, refs) = run("p.cpp", src, Language::Cpp);
        assert!(!has_ref(&refs, EdgeKind::Instantiates, "int"));
        assert!(!has_ref(&refs, EdgeKind::Instantiates, "x"));
        assert!(!has_ref(&refs, EdgeKind::Instantiates, "y"));
    }

    // #1100-1103 — inline-specifier-macro return-type recovery + generic name.
    #[test]
    fn cpp_forceinline_macro_return_type_recovered() {
        let src = r#"
FORCEINLINE FString GetEnumerationToString(int x) { return x; }
"#;
        let (nodes, _) = run("m.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "GetEnumerationToString");
        assert_eq!(
            f.return_type.as_deref(),
            Some("FString"),
            "FORCEINLINE macro should be stripped and real return type FString recovered"
        );
    }

    #[test]
    fn cpp_godot_force_inline_macro_return_type_recovered() {
        let src = r#"
_FORCE_INLINE_ Vector2 get_pos() { return {}; }
"#;
        let (nodes, _) = run("g.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "get_pos");
        assert_eq!(f.return_type.as_deref(), Some("Vector2"));
    }

    #[test]
    fn cpp_forceinline_method_return_type_recovered() {
        let src = r#"
class C {
public:
    FORCEINLINE FString GetName(int x) { return x; }
};
"#;
        let (nodes, _) = run("cm.cpp", src, Language::Cpp);
        let m = node(&nodes, NodeKind::Method, "GetName");
        assert_eq!(m.return_type.as_deref(), Some("FString"));
    }

    #[test]
    fn cpp_generic_unknown_macro_name_recovered_no_bogus_return() {
        // #1102: an UNKNOWN macro must not pollute the return type with the macro
        // token; the real name is preserved. Name-only recovery — the return type
        // must NOT be the macro `SOME_LIBRARY_MACRO`.
        let src = r#"
SOME_LIBRARY_MACRO ReturnType doWork(int a) { return a; }
"#;
        let (nodes, _) = run("u.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "doWork");
        assert_ne!(
            f.return_type.as_deref(),
            Some("SOME_LIBRARY_MACRO"),
            "unknown macro must not be recorded as the return type"
        );
    }

    // #1100-1103 NEGATIVE — a normal C++ function without any macro is unchanged.
    #[test]
    fn cpp_normal_function_return_type_unchanged() {
        let src = r#"
FString GetName(int x) { return x; }
"#;
        let (nodes, _) = run("n.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "GetName");
        assert_eq!(f.return_type.as_deref(), Some("FString"));
    }

    #[test]
    fn cpp_abi_suffix_export_macro_class_recovered() {
        // Exercises the `_ABI` suffix branch of the export-visibility gate.
        let src = r#"
struct MYRT_ABI Handle {
    void close() {}
};
"#;
        let (nodes, _) = run("a.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Struct, "Handle"));
        assert!(has_node(&nodes, NodeKind::Method, "close"));
    }

    #[test]
    fn cpp_windows_calling_convention_macro_return_type_recovered() {
        // WINAPI is a listed macro; the real return type must be recovered.
        let src = r#"
WINAPI HRESULT DoThing(int x) { return x; }
"#;
        let (nodes, _) = run("win.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "DoThing");
        assert_ne!(f.return_type.as_deref(), Some("WINAPI"));
    }

    // ---- Release D: C++ namespace qualified names + template-arg calls (e1a8d88) ----

    #[test]
    fn cpp_namespace_prefixes_qualified_name() {
        let src = "namespace ns { void fn() {} }";
        let (nodes, _) = run("ns.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "fn");
        assert_eq!(f.qualified_name, "ns::fn");
    }

    #[test]
    fn cpp_nested_namespace_and_class_qualified_name() {
        let src = "namespace a { class C { public: void m() {} }; }";
        let (nodes, _) = run("nc.cpp", src, Language::Cpp);
        let m = node(&nodes, NodeKind::Method, "m");
        assert_eq!(m.qualified_name, "a::C::m");
    }

    #[test]
    fn cpp17_nested_namespace_qualified_name() {
        let src = "namespace a::b { void f() {} }";
        let (nodes, _) = run("ab.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "f");
        assert_eq!(f.qualified_name, "a::b::f");
    }

    #[test]
    fn cpp_anonymous_namespace_leaves_bare_qualified_name() {
        let src = "namespace { void f() {} }";
        let (nodes, _) = run("anon.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "f");
        assert_eq!(f.qualified_name, "f");
    }

    // ---- Batch B3: namespaced out-of-line methods (upstream e437918) ----

    #[test]
    fn cpp_out_of_line_method_in_namespace_carries_namespace_prefix() {
        let src = concat!(
            "namespace simulator {\n",
            "class ManifestStartup {\n",
            "public:\n",
            "    struct Input { int x; };\n",
            "    struct Output { int y; };\n",
            "    static Output Apply(const Input& input);\n",
            "};\n",
            "ManifestStartup::Output ManifestStartup::Apply(const Input& input) { return {}; }\n",
            "}\n"
        );
        let (nodes, _) = run("manifest_startup.cpp", src, Language::Cpp);
        let class = node(&nodes, NodeKind::Class, "ManifestStartup");
        assert_eq!(class.qualified_name, "simulator::ManifestStartup");
        let apply_qns: Vec<&str> = nodes
            .iter()
            .filter(|n| n.name == "Apply")
            .map(|n| n.qualified_name.as_str())
            .collect();
        assert!(
            apply_qns.contains(&"simulator::ManifestStartup::Apply"),
            "the out-of-line definition must carry the namespace prefix, got: {apply_qns:?}"
        );
    }

    #[test]
    fn cpp_receiver_that_respells_the_namespace_is_not_double_prefixed() {
        let src = concat!(
            "namespace sim {\n",
            "class M { public: static void f(); static void g(); };\n",
            "void sim::M::f() {}\n",
            "void M::g() {}\n",
            "}\n",
            "void sim::M::f2() {}\n"
        );
        let (nodes, _) = run("m.cpp", src, Language::Cpp);
        let qns: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .map(|n| n.qualified_name.as_str())
            .collect();
        for want in ["sim::M::f", "sim::M::g", "sim::M::f2"] {
            assert!(
                qns.contains(&want),
                "missing `{want}` among method qualified names: {qns:?}"
            );
        }
        assert!(
            !qns.iter().any(|q| q.contains("sim::sim")),
            "a re-spelled namespace must not be double-prefixed, got: {qns:?}"
        );
    }

    #[test]
    fn go_receiver_method_qualified_name_unaffected_by_namespace_composition() {
        let src = concat!(
            "package main\n",
            "\n",
            "type Server struct{}\n",
            "\n",
            "func (s *Server) Start() {}\n"
        );
        let (nodes, _) = run("srv.go", src, Language::Go);
        let start = nodes
            .iter()
            .find(|n| n.kind == NodeKind::Method && n.name == "Start")
            .expect("Start method");
        assert_eq!(start.qualified_name, "Server::Start");
    }

    // ---- Batch B2: out-of-line template method receivers (upstream 4dd29ea) ----

    #[test]
    fn cpp_out_of_line_template_method_receiver_strips_template_args() {
        let src = concat!(
            "template <typename T>\n",
            "class Box {\n",
            "public:\n",
            "    T get() const;\n",
            "    void set(T v);\n",
            "};\n",
            "\n",
            "template <typename T> T Box<T>::get() const { return T(); }\n",
            "template <typename T> void Box<T>::set(T v) {}\n"
        );
        let (nodes, _) = run("box.cpp", src, Language::Cpp);
        let qns: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .map(|n| n.qualified_name.as_str())
            .collect();
        assert!(
            qns.contains(&"Box::get"),
            "out-of-line `Box<T>::get` should qualify as `Box::get`, got: {qns:?}"
        );
        assert!(
            qns.contains(&"Box::set"),
            "out-of-line `Box<T>::set` should qualify as `Box::set`, got: {qns:?}"
        );
        assert!(
            !qns.iter().any(|q| q.contains('<')),
            "no method qualified name may keep template args, got: {qns:?}"
        );
    }

    #[test]
    fn cpp_multiline_template_parameter_list_cannot_leak_into_qualified_name() {
        let src = concat!(
            "template <typename CType,\n",
            "          typename CPPType,\n",
            "          int kSentinelConstantForTheHelperTemplateClassInstanceGuardLong>\n",
            "class ApiHelper {\n",
            "public:\n",
            "    CPPType* validate();\n",
            "};\n",
            "\n",
            "template <typename CType,\n",
            "          typename CPPType,\n",
            "          int kSentinelConstantForTheHelperTemplateClassInstanceGuardLong>\n",
            "CPPType* ApiHelper<CType,\n",
            "                   CPPType,\n",
            "                   kSentinelConstantForTheHelperTemplateClassInstanceGuardLong>::validate() {\n",
            "    return nullptr;\n",
            "}\n"
        );
        let (nodes, _) = run("capi_helper.cpp", src, Language::Cpp);
        let validate = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method && n.name == "validate")
            .find(|n| n.qualified_name.contains("::"))
            .expect("out-of-line validate method");
        assert_eq!(
            validate.qualified_name, "ApiHelper::validate",
            "multi-line template parameter list must not leak into the qualified name"
        );
        assert!(
            !validate.qualified_name.contains(['<', '>', '\n']),
            "qualified name must carry no template/newline bytes: {:?}",
            validate.qualified_name
        );
        assert!(
            validate.qualified_name.len() < 255,
            "qualified name must stay under NAME_MAX, got {} bytes",
            validate.qualified_name.len()
        );
    }

    #[test]
    fn cpp_out_of_line_template_method_links_to_its_class() {
        let src = concat!(
            "template <typename T>\n",
            "class Box {\n",
            "public:\n",
            "    T get() const;\n",
            "};\n",
            "\n",
            "template <typename T> T Box<T>::get() const { return T(); }\n"
        );
        let (nodes, _) = run("box_link.cpp", src, Language::Cpp);
        let class = node(&nodes, NodeKind::Class, "Box");
        let method = nodes
            .iter()
            .find(|n| n.kind == NodeKind::Method && n.name == "get")
            .expect("get method");
        assert_eq!(
            method.qualified_name,
            format!("{}::get", class.qualified_name),
            "the out-of-line definition must share the class node's qualifier"
        );
    }

    #[test]
    fn cpp_template_arg_call_strips_to_base() {
        let src = r#"
void fn() {}
void caller() { fn<int, 256>(x); }
"#;
        let (_, refs) = run("tc.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "fn"),
            "templated call `fn<int, 256>(x)` should emit a Calls ref to `fn`, got: {:?}",
            refs.iter()
                .filter(|r| r.reference_kind == EdgeKind::Calls)
                .map(|r| r.reference_name.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn cpp_operator_lt_call_not_stripped() {
        let src = r#"
void caller() { operator<<(a, b); }
"#;
        let (_, refs) = run("op.cpp", src, Language::Cpp);
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "operator"),
            "operator<< callee must not be template-stripped to `operator`"
        );
    }

    // ---- Batch B1: C++ explicit operator calls (upstream 6103f5e / #1268) ----

    const CPP_OP_HEADER: &str = concat!(
        "struct V {\n",
        "  V operator+(const V& o) const;\n",
        "  V operator[](int i) const;\n",
        "  V operator()(int i) const;\n",
        "  bool operator==(const V& o) const;\n",
        "  int get() const;\n",
        "};\n"
    );

    fn cpp_call_refs(body: &str) -> Vec<String> {
        let src = format!("{CPP_OP_HEADER}{body}");
        let (_, refs) = run("op.cpp", &src, Language::Cpp);
        refs.iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| r.reference_name.clone())
            .collect()
    }

    #[test]
    fn cpp_explicit_operator_call_recovers_receiver_operator() {
        let refs = cpp_call_refs("V f(const V& a, const V& b) { return a.operator+(b); }\n");
        assert!(
            refs.iter().any(|r| r == "a.operator+"),
            "explicit `a.operator+(b)` should emit a `a.operator+` Calls ref, got: {refs:?}"
        );
    }

    #[test]
    fn cpp_explicit_operator_call_normalizes_arrow_receiver() {
        let refs = cpp_call_refs("V f(const V* p, const V& b) { return p->operator+(b); }\n");
        assert!(
            refs.iter().any(|r| r == "p.operator+"),
            "`p->operator+(b)` should normalize to `p.operator+`, got: {refs:?}"
        );
    }

    #[test]
    fn cpp_explicit_operator_call_covers_symbolic_forms() {
        let refs = cpp_call_refs(concat!(
            "V f1(const V& a) { return a.operator[](3); }\n",
            "V f2(V& a) { return a.operator()(1); }\n",
            "bool f3(const V& a, const V& b) { return a.operator==(b); }\n"
        ));
        for want in ["a.operator[]", "a.operator()", "a.operator=="] {
            assert!(
                refs.iter().any(|r| r == want),
                "missing `{want}` among explicit operator refs: {refs:?}"
            );
        }
    }

    #[test]
    fn cpp_explicit_operator_call_compacts_spaced_names() {
        let refs = cpp_call_refs(concat!(
            "bool f(const V& a, const V& b) { return a.operator == (b); }\n",
            "V g(const V& a) { return a.operator [] (3); }\n"
        ));
        for want in ["a.operator==", "a.operator[]"] {
            assert!(
                refs.iter().any(|r| r == want),
                "spaced call-site operator should compact to `{want}`, got: {refs:?}"
            );
        }
    }

    #[test]
    fn cpp_explicit_operator_call_drops_complex_receiver() {
        let refs = cpp_call_refs(concat!(
            "struct W { V* obj(); };\n",
            "V f(W& w, const V& b) { return w.obj()->operator+(b); }\n"
        ));
        assert!(
            !refs.iter().any(|r| r.contains("operator+")),
            "a call-result receiver must not emit a guessable operator ref, got: {refs:?}"
        );
        assert!(
            refs.iter().any(|r| r == "w.obj"),
            "the inner `w.obj()` call must still ref normally, got: {refs:?}"
        );
    }

    #[test]
    fn cpp_explicit_operator_call_this_receiver_is_bare() {
        let src = concat!(
            "struct V {\n",
            "  V operator+(const V& o) const;\n",
            "  V twice() const { return this->operator+(*this); }\n",
            "};\n"
        );
        let (_, refs) = run("op.cpp", src, Language::Cpp);
        let calls: Vec<&str> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| r.reference_name.as_str())
            .collect();
        assert!(
            calls.contains(&"operator+"),
            "`this->operator+(...)` should emit the bare `operator+`, got: {calls:?}"
        );
        assert!(
            !calls.iter().any(|r| r.contains("this")),
            "no `this` receiver should leak into the ref name, got: {calls:?}"
        );
    }

    #[test]
    fn cpp_plain_member_call_unaffected_by_operator_recovery() {
        let refs = cpp_call_refs("int f(const V& a) { return a.get(); }\n");
        assert!(
            refs.iter().any(|r| r == "a.get"),
            "plain member call must stay `a.get`, got: {refs:?}"
        );
    }

    #[test]
    fn cpp_ue_reflected_class_recovered() {
        let src = r#"
class ENGINE_API UFoo : public UObject
{
    GENERATED_BODY()
    UPROPERTY(EditAnywhere)
    int X;
    UFUNCTION()
    void Bar();
};
"#;
        let (nodes, refs) = run("ue.cpp", src, Language::Cpp);
        assert!(
            has_node(&nodes, NodeKind::Class, "UFoo"),
            "heavily-reflected UE class UFoo should be recovered, got: {:?}",
            nodes
                .iter()
                .map(|n| (n.kind, n.name.as_str()))
                .collect::<Vec<_>>()
        );
        assert!(
            has_ref(&refs, EdgeKind::Extends, "UObject"),
            "recovered UFoo should Extends UObject"
        );
    }

    #[test]
    fn cpp_listed_macro_without_error_yields_no_return_type() {
        // Listed macro that tree-sitter parses cleanly as the sole `type` (no
        // ERROR sibling): the macro must not be recorded as the return type.
        let src = r#"
FORCEINLINE f() {}
"#;
        let (nodes, _) = run("le.cpp", src, Language::Cpp);
        let f = node(&nodes, NodeKind::Function, "f");
        assert_eq!(f.return_type.as_deref(), None);
    }

    #[test]
    fn cpp_non_export_macro_class_misparse_not_recovered() {
        // A non-export leading token before the class name is NOT an export
        // macro, so the export-macro recovery must decline (no false Class).
        let src = r#"
class Plain C { void x() {} };
"#;
        let (nodes, _) = run("pl.cpp", src, Language::Cpp);
        assert!(!has_node(&nodes, NodeKind::Class, "C"));
    }

    #[test]
    fn swift_computed_property_extracted() {
        let src = r#"
struct V {
    var body: Int { 42 }
}
"#;
        let (nodes, _) = run("v.swift", src, Language::Swift);
        assert!(has_node(&nodes, NodeKind::Property, "body"));
    }

    #[test]
    fn pascal_procedure_and_function_extracted() {
        let src = r#"
program P;
procedure Greet; begin end;
function Sum(a, b: Integer): Integer; begin Sum := a + b; end;
begin
end.
"#;
        let (nodes, _) = run("p.pas", src, Language::Pascal);
        assert!(nodes.iter().any(|n| n.kind == NodeKind::File));
    }

    #[test]
    fn nested_function_inside_body_extracted() {
        let src = r#"
function helper() {}
function outer() {
    function inner() { helper(); }
    inner();
}
"#;
        let (nodes, refs) = run("nf.ts", src, Language::TypeScript);
        assert!(has_node(&nodes, NodeKind::Function, "inner"));
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    #[test]
    fn rust_scoped_chained_call_reencodes() {
        let src = r#"
struct Foo;
impl Foo {
    fn new() -> Foo { Foo }
    fn bar(&self) {}
}
fn main() { Foo::new().bar(); }
"#;
        let (_, refs) = run("rc.rs", src, Language::Rust);
        assert!(has_ref(&refs, EdgeKind::Calls, "Foo::new().bar"));
    }

    #[test]
    fn swift_capitalized_factory_chain_reencodes() {
        let src = r#"
class Foo {
    static func make() -> Foo { Foo() }
    func bar() {}
}
func m() { Foo.make().bar() }
"#;
        let (_, refs) = run("sf.swift", src, Language::Swift);
        assert!(has_ref(&refs, EdgeKind::Calls, "Foo.make().bar"));
    }

    #[test]
    fn go_parenthesized_conversion_call_normalized() {
        let src = r#"
package main
type Handler func()
func run(h Handler) {}
func main() {
    var f Handler
    (*f)()
}
"#;
        let (nodes, _) = run("gc.go", src, Language::Go);
        assert!(nodes.iter().any(|n| n.kind == NodeKind::File));
    }

    #[test]
    fn scala_extension_body_walks_calls() {
        let src = r#"
object M { def helper(): Unit = {} }
extension (s: String)
  def shout: String = { M.helper(); s }
"#;
        let (_, refs) = run("ext.scala", src, Language::Scala);
        assert!(has_ref(&refs, EdgeKind::Calls, "M.helper"));
    }

    // ---- Round A: #1043 — C++ general inheritance from base_class_clause ----

    // `class D : public Base {}` → Extends Base (the base_class_clause arm; the
    // `public` access_specifier is naturally skipped, not in the accepted set).
    #[test]
    fn cpp_class_public_base_extends() {
        let src = r#"
class Base { public: void a(); };
class D : public Base {
public:
    void b();
};
"#;
        let (nodes, refs) = run("d.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Class, "D"));
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Base"),
            "`class D : public Base` should Extends Base, refs: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    // `class T : public Base<int> {}` → Extends Base (template args stripped).
    #[test]
    fn cpp_class_templated_base_extends_stripped() {
        let src = r#"
class Base { public: void a(); };
class T : public Base<int> {
public:
    void b();
};
"#;
        let (_, refs) = run("t.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Base"),
            "`class T : public Base<int>` should Extends Base (stripped), refs: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
        // The un-stripped `Base<int>` must NOT be recorded as a ref.
        assert!(
            !has_ref(&refs, EdgeKind::Extends, "Base<int>"),
            "templated base must be stripped to `Base`, not `Base<int>`"
        );
    }

    // `class Both : public Base<char>, public Plain {}` → Extends Base + Plain
    // (multiple inheritance = multiple edges; each accepted child emits one).
    #[test]
    fn cpp_class_multiple_inheritance_extends_all() {
        let src = r#"
class Base { public: void a(); };
class Plain { public: void c(); };
class Both : public Base<char>, public Plain {
public:
    void b();
};
"#;
        let (_, refs) = run("both.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Base"),
            "multiple inheritance should Extends Base"
        );
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Plain"),
            "multiple inheritance should Extends Plain"
        );
    }

    // `struct S : Base<double> {}` → Extends Base (struct is covered because
    // extract_struct also calls extract_inheritance).
    #[test]
    fn cpp_struct_templated_base_extends_stripped() {
        let src = r#"
struct Base { void a(); };
struct S : Base<double> {
    void b();
};
"#;
        let (nodes, refs) = run("s.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Struct, "S"));
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Base"),
            "`struct S : Base<double>` should Extends Base (stripped)"
        );
    }

    // `class C : public ns::Tpl<int> {}` → Extends ns::Tpl (qualified head kept,
    // template args stripped; the `::`-qualified name is preserved).
    #[test]
    fn cpp_class_qualified_templated_base_extends() {
        let src = r#"
class D : public ns::Tpl<int> {
public:
    void b();
};
"#;
        let (_, refs) = run("q.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Extends, "ns::Tpl"),
            "`: public ns::Tpl<int>` should Extends ns::Tpl (qualified head kept), refs: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
        assert!(
            !has_ref(&refs, EdgeKind::Extends, "ns::Tpl<int>"),
            "qualified templated base must be stripped to `ns::Tpl`"
        );
    }

    // NEGATIVE: a plain `class Base : public Other` — the access specifier
    // (`public`) and `virtual` keyword must NOT produce a ref of their own.
    #[test]
    fn cpp_access_specifier_and_virtual_not_a_ref() {
        let src = r#"
class Base { public: void a(); };
class D : virtual public Base {
public:
    void b();
};
"#;
        let (_, refs) = run("v.cpp", src, Language::Cpp);
        assert!(
            has_ref(&refs, EdgeKind::Extends, "Base"),
            "virtual public base still Extends Base"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Extends, "public"),
            "access specifier `public` must not be a base ref"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Extends, "private"),
            "access specifier must not be a base ref"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Extends, "virtual"),
            "`virtual` keyword must not be a base ref"
        );
    }

    // NEGATIVE: a C++ class with NO base clause produces no Extends edge.
    #[test]
    fn cpp_class_no_base_no_extends() {
        let src = r#"
class Solo {
public:
    void a();
};
"#;
        let (nodes, refs) = run("solo.cpp", src, Language::Cpp);
        assert!(has_node(&nodes, NodeKind::Class, "Solo"));
        assert!(
            !refs.iter().any(|r| r.reference_kind == EdgeKind::Extends),
            "a class with no base clause must produce no Extends edge, refs: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    // Go struct embedding is no C++ base_class_clause, but it is a supertype
    // (G10, upstream `1244c621`): the embedded `Base` is one `Extends` ref,
    // emitted once, by the Go arm.
    #[test]
    fn go_struct_embedding_is_one_extends_ref() {
        let src = r#"
package main
type Base struct{}
type D struct {
    Base
}
"#;
        let (_, refs) = run("d.go", src, Language::Go);
        let extends = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Extends && r.reference_name == "Base")
            .count();
        assert_eq!(extends, 1, "Go struct embedding is one Extends ref");
    }

    // The #1061 export-macro path and the general base arm must NOT double-emit:
    // an export-macro class with a base is misparsed as a function and recovered
    // by try_recover_export_macro_class (which returns early), so extract_class /
    // extract_inheritance never runs for it — exactly one Extends edge.
    #[test]
    fn cpp_export_macro_class_with_base_single_extends() {
        let src = r#"
class MYMODULE_API UMyComponent : public UActorComponent {
public:
    void tick();
};
"#;
        let (_, refs) = run("em.cpp", src, Language::Cpp);
        let extends_base = refs
            .iter()
            .filter(|r| {
                r.reference_kind == EdgeKind::Extends && r.reference_name == "UActorComponent"
            })
            .count();
        assert_eq!(
            extends_base,
            1,
            "export-macro class base must be emitted exactly once (no double-emit), refs: {:?}",
            refs.iter()
                .map(|r| (r.reference_kind, r.reference_name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn strip_cpp_template_args_cases() {
        assert_eq!(strip_cpp_template_args("Base"), "Base");
        assert_eq!(strip_cpp_template_args("Base<int>"), "Base");
        assert_eq!(strip_cpp_template_args("ns::Tpl<Foo<int>>"), "ns::Tpl");
        assert_eq!(strip_cpp_template_args("Outer<int>::Inner"), "Outer::Inner");
        assert_eq!(strip_cpp_template_args("ns::Plain"), "ns::Plain");
        assert_eq!(strip_cpp_template_args(""), "");
        // Trailing/interior whitespace around stripped args is trimmed.
        assert_eq!(strip_cpp_template_args("Base <int> "), "Base");
    }

    // ---- Nix (custom visit_nix_node; NIX_SPEC has empty type-sets) ----

    #[test]
    fn nix_binding_lambda_is_function() {
        let (nodes, _refs) = run("m.nix", "{ f = { pkgs }: pkgs.hello; }", Language::Nix);
        let func = node(&nodes, NodeKind::Function, "f");
        assert_eq!(func.signature.as_deref(), Some("{ pkgs }"));
    }

    #[test]
    fn nix_binding_value_is_variable_or_field() {
        let (nodes, _refs) = run("m.nix", "{ x = 42; }", Language::Nix);
        assert!(has_node(&nodes, NodeKind::Variable, "x"));
    }

    #[test]
    fn nix_apply_expression_is_call() {
        let (_nodes, refs) = run("m.nix", "{ y = mkDerivation { }; }", Language::Nix);
        assert!(has_ref(&refs, EdgeKind::Calls, "mkDerivation"));
        let curried = run("m.nix", "{ z = foo a b; }", Language::Nix).1;
        let count = curried
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == "foo")
            .count();
        assert_eq!(count, 1, "curried chain dedup: {curried:?}");
    }

    #[test]
    fn nix_import_and_callpackage_are_imports() {
        let (nodes, refs) = run(
            "m.nix",
            "{ a = import ./foo.nix; b = callPackage ./bar.nix {}; }",
            Language::Nix,
        );
        assert!(has_node(&nodes, NodeKind::Import, "./foo.nix"));
        assert!(has_node(&nodes, NodeKind::Import, "./bar.nix"));
        assert!(has_ref(&refs, EdgeKind::Imports, "./foo.nix"));
        assert!(has_ref(&refs, EdgeKind::Imports, "./bar.nix"));
    }

    #[test]
    fn nix_imports_list_emits_file_imports() {
        let (_nodes, refs) = run(
            "m.nix",
            "{ imports = [ ./hardware.nix ../common.nix pkgsVar ]; }",
            Language::Nix,
        );
        assert!(has_ref(&refs, EdgeKind::Imports, "./hardware.nix"));
        assert!(has_ref(&refs, EdgeKind::Imports, "../common.nix"));
        let bare = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Imports)
            .count();
        assert_eq!(bare, 2, "bare-variable entry emits no import: {refs:?}");
    }

    #[test]
    fn nix_inherit_names_extracted() {
        let (nodes, _refs) = run("m.nix", "{ inherit lib pkgs; }", Language::Nix);
        assert!(has_node(&nodes, NodeKind::Variable, "lib"));
        assert!(has_node(&nodes, NodeKind::Variable, "pkgs"));
    }

    // ---- Terraform / HCL (hook-driven; block-type dispatch) ----

    #[test]
    fn terraform_resource_is_class_qualified() {
        let (nodes, _refs) = run(
            "main.tf",
            "resource \"aws_s3_bucket\" \"b\" {}",
            Language::Terraform,
        );
        let n = node(&nodes, NodeKind::Class, "aws_s3_bucket.b");
        assert_eq!(n.qualified_name, "aws_s3_bucket.b");
    }

    #[test]
    fn terraform_variable_is_variable() {
        let (nodes, _refs) = run("main.tf", "variable \"region\" {}", Language::Terraform);
        let n = node(&nodes, NodeKind::Variable, "region");
        assert_eq!(n.qualified_name, "var.region");
        assert!(n.is_exported);
    }

    #[test]
    fn terraform_output_is_variable_with_ref() {
        let (nodes, refs) = run(
            "main.tf",
            "output \"arn\" { value = aws_s3_bucket.b.arn }",
            Language::Terraform,
        );
        let n = node(&nodes, NodeKind::Variable, "arn");
        assert_eq!(n.qualified_name, "output.arn");
        assert!(has_ref(&refs, EdgeKind::References, "aws_s3_bucket.b"));
    }

    /// W7-24c: a module block with a local source imports the module's
    /// entry through the `module.M:file` reference (upstream #1174
    /// `emitModuleWiring`), and no other scoped reference.
    #[test]
    fn terraform_module_is_module_with_its_file_ref() {
        let (nodes, refs) = run(
            "main.tf",
            "module \"vpc\" { source = \"./vpc\" }",
            Language::Terraform,
        );
        let n = node(&nodes, NodeKind::Module, "vpc");
        assert_eq!(n.qualified_name, "module.vpc");
        let scoped: Vec<(&str, EdgeKind)> = refs
            .iter()
            .filter(|r| r.reference_name.contains(':'))
            .map(|r| (r.reference_name.as_str(), r.reference_kind))
            .collect();
        assert_eq!(scoped, [("module.vpc:file", EdgeKind::Imports)], "{refs:?}");
    }

    #[test]
    fn terraform_provider_is_namespace() {
        let (nodes, _refs) = run("main.tf", "provider \"aws\" {}", Language::Terraform);
        let n = node(&nodes, NodeKind::Namespace, "aws");
        assert_eq!(n.qualified_name, "provider.aws");
    }

    #[test]
    fn terraform_locals_emit_constants() {
        let (nodes, refs) = run(
            "main.tf",
            "locals {\n  name   = \"x\"\n  region = var.r\n}",
            Language::Terraform,
        );
        assert_eq!(
            node(&nodes, NodeKind::Constant, "name").qualified_name,
            "local.name"
        );
        assert_eq!(
            node(&nodes, NodeKind::Constant, "region").qualified_name,
            "local.region"
        );
        assert!(has_ref(&refs, EdgeKind::References, "var.r"));
    }

    #[test]
    fn terraform_body_ref_var() {
        let (_nodes, refs) = run(
            "main.tf",
            "resource \"aws_s3_bucket\" \"b\" { bucket = var.name }",
            Language::Terraform,
        );
        assert!(has_ref(&refs, EdgeKind::References, "var.name"));
    }

    /// W7-24c: a module output chain also references the output inside
    /// the module (upstream #1174's `module.M:output.O`).
    #[test]
    fn terraform_module_output_ref_has_its_scoped_half() {
        let (_nodes, refs) = run(
            "main.tf",
            "output \"vpc_id\" { value = module.vpc.id }",
            Language::Terraform,
        );
        assert!(has_ref(&refs, EdgeKind::References, "module.vpc"));
        assert!(has_ref(&refs, EdgeKind::References, "module.vpc:output.id"));
    }

    #[test]
    fn terraform_builtins_skipped() {
        let (_nodes, refs) = run(
            "main.tf",
            "resource \"x\" \"y\" {\n  a = each.key\n  b = count.index\n  c = path.module\n}",
            Language::Terraform,
        );
        assert!(
            !refs
                .iter()
                .any(|r| r.reference_kind == EdgeKind::References),
            "built-in heads (each/count/path) emit no ref: {refs:?}"
        );
    }

    /// The reference names of `refs`.
    fn terraform_ref_names(refs: &[UnresolvedRef]) -> Vec<&str> {
        refs.iter().map(|r| r.reference_name.as_str()).collect()
    }

    /// W7-24c: a `.tfvars` file's top-level assignment sets the root
    /// module's variable of its name (upstream `extraction.test.ts`
    /// 12833-12851): a reference from the file, and no symbol.
    #[test]
    fn w724c_terraform_tfvars_assignments_reference_variables() {
        let (nodes, refs) = run(
            "terraform.tfvars",
            "\nregion      = \"us-east-1\"\nenvironment = \"prod\"\n",
            Language::Terraform,
        );
        assert!(nodes.iter().all(|n| n.kind == NodeKind::File), "{nodes:?}");
        let file = &nodes[0].id;
        for name in ["var.region", "var.environment"] {
            let reference = refs
                .iter()
                .find(|r| r.reference_name == name)
                .unwrap_or_else(|| panic!("{name}: {refs:?}"));
            assert_eq!(&reference.from_node_id, file);
            assert_eq!(reference.reference_kind, EdgeKind::References);
        }
        // The same assignment in a `.tf` file is no variable setting.
        let (_nodes, refs) = run("main.tf", "region = \"us-east-1\"\n", Language::Terraform);
        assert!(
            !has_ref(&refs, EdgeKind::References, "var.region"),
            "{refs:?}"
        );
    }

    /// W7-24c: module wiring (upstream `extraction.test.ts` 12876-12957): an
    /// input attribute references the child's variable, a meta-argument does
    /// not, a local source imports the entry, a registry or git source does
    /// not, and `module.M.outputs.X` is a remote-state output candidate.
    #[test]
    fn w724c_terraform_module_wiring() {
        let (_nodes, refs) = run(
            "main.tf",
            "module \"vpc\" {\n  source     = \"./modules/vpc\"\n  version    = \"1.0.0\"\n  count      = 2\n  depends_on = [aws_iam_role.net]\n  cidr       = var.vpc_cidr\n  name       = \"prod\"\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        for wanted in [
            "module.vpc:var.cidr",
            "module.vpc:var.name",
            "var.vpc_cidr",
            "aws_iam_role.net",
        ] {
            assert!(names.contains(&wanted), "{wanted}: {names:?}");
        }
        for meta in ["source", "version", "count", "depends_on", "providers"] {
            assert!(
                !names.contains(&format!("module.vpc:var.{meta}").as_str()),
                "{meta}"
            );
        }
        let file = refs
            .iter()
            .find(|r| r.reference_name == "module.vpc:file")
            .expect("the module.vpc:file ref");
        assert_eq!(file.reference_kind, EdgeKind::Imports);
        assert_eq!((file.line, file.col), (1, 0));
        let cidr = refs
            .iter()
            .find(|r| r.reference_name == "module.vpc:var.cidr")
            .expect("the input ref");
        assert_eq!((cidr.line, cidr.col), (6, 2));

        let (_nodes, refs) = run(
            "main.tf",
            "module \"s3\" {\n  source  = \"terraform-aws-modules/s3-bucket/aws\"\n  version = \"4.0.0\"\n  bucket  = \"x\"\n}\nmodule \"net\" {\n  source = \"git::https://example.com/net.git\"\n  cidr   = \"10.0.0.0/16\"\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        assert!(!names.iter().any(|n| n.ends_with(":file")), "{names:?}");
        assert!(names.contains(&"module.s3:var.bucket"), "{names:?}");

        let (_nodes, refs) = run(
            "main.tf",
            "resource \"aws_eks_cluster\" \"this\" {\n  vpc_id = module.vpc.outputs.vpc_id\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        assert!(names.contains(&"module.vpc"), "{names:?}");
        assert!(
            names.contains(&"module.vpc:remote-output.vpc_id"),
            "{names:?}"
        );
        let (_nodes, refs) = run(
            "o.tf",
            "output \"x\" {\n  value = module.vpc.vpc_id\n}\n",
            Language::Terraform,
        );
        assert!(
            !terraform_ref_names(&refs)
                .iter()
                .any(|n| n.contains(":remote-output.")),
            "{refs:?}"
        );
        let (_nodes, refs) = run(
            "o.tf",
            "output \"m\" {\n  value = module.vpc\n}\n",
            Language::Terraform,
        );
        assert_eq!(terraform_ref_names(&refs), ["module.vpc"]);
    }

    /// W7-24c: state-migration blocks and a check's assert reference what
    /// they name from the file, with no scoped half and no symbol; a check's
    /// own data block is still one (upstream `extraction.test.ts`
    /// 12958-13010).
    #[test]
    fn w724c_terraform_state_and_check_blocks() {
        let (nodes, refs) = run(
            "main.tf",
            "resource \"aws_instance\" \"new\" {}\nmoved {\n  from = aws_instance.old\n  to   = aws_instance.new\n}\nimport {\n  to = aws_s3_bucket.b\n  id = \"bucket-name\"\n}\nremoved {\n  from = module.legacy.aws_iam_role.r\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        for wanted in [
            "aws_instance.old",
            "aws_instance.new",
            "aws_s3_bucket.b",
            "module.legacy",
        ] {
            assert!(names.contains(&wanted), "{wanted}: {names:?}");
        }
        assert!(!names.iter().any(|n| n.contains(':')), "{names:?}");
        let file = &nodes
            .iter()
            .find(|n| n.kind == NodeKind::File)
            .expect("file")
            .id;
        assert!(
            refs.iter()
                .filter(|r| r.reference_name == "aws_instance.old")
                .all(|r| &r.from_node_id == file)
        );
        assert_eq!(nodes.iter().filter(|n| n.kind != NodeKind::File).count(), 1);

        let (nodes, refs) = run(
            "checks.tf",
            "check \"health\" {\n  data \"http\" \"ping\" {\n    url = var.endpoint\n  }\n  assert {\n    condition     = data.http.ping.status_code == 200 && var.strict\n    error_message = \"unhealthy\"\n  }\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        for wanted in ["data.http.ping", "var.strict", "var.endpoint"] {
            assert!(names.contains(&wanted), "{wanted}: {names:?}");
        }
        assert!(nodes.iter().any(|n| n.qualified_name == "data.http.ping"));
    }

    /// W7-24c: an aliased provider block is `provider.aws.east`, and a
    /// provider selection (a resource's `provider`, a module's `providers`
    /// values) references the configuration, never a resource (upstream
    /// `extraction.test.ts` 13012-13056).
    #[test]
    fn w724c_terraform_provider_alias_and_selection() {
        let (nodes, refs) = run(
            "main.tf",
            "provider \"aws\" {\n  region = \"us-east-1\"\n}\nprovider \"aws\" {\n  alias  = \"east\"\n  region = \"us-east-2\"\n}\nresource \"aws_s3_bucket\" \"b\" {\n  provider = aws.east\n  bucket   = \"x\"\n}\nresource \"google_service_account\" \"sa\" {\n  provider = google-beta\n}\n",
            Language::Terraform,
        );
        let mut providers: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Namespace)
            .map(|n| n.qualified_name.as_str())
            .collect();
        providers.sort_unstable();
        assert_eq!(providers, ["provider.aws", "provider.aws.east"]);
        let names = terraform_ref_names(&refs);
        assert!(names.contains(&"provider.aws.east"), "{names:?}");
        assert!(names.contains(&"provider.google-beta"), "{names:?}");
        assert!(!names.contains(&"aws.east"), "{names:?}");

        let (_nodes, refs) = run(
            "main.tf",
            "module \"vpc\" {\n  source    = \"./modules/vpc\"\n  providers = {\n    aws = aws.east\n  }\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        assert!(names.contains(&"provider.aws.east"), "{names:?}");
        assert!(!names.contains(&"provider.aws"), "{names:?}");
        assert!(!names.contains(&"aws.east"), "{names:?}");
        assert!(!names.contains(&"module.vpc:var.providers"), "{names:?}");
    }

    /// W7-24c (OD-B49): an operation's last operand keeps its traversal,
    /// which tree-sitter-hcl 1.1.0 hangs on the whole operation
    /// (`var.left + var.right` reads `operation(var.left + var) .right`), as
    /// upstream's grammar reads it; a chain on a parenthesised operation is
    /// the parentheses' and names no operand.
    #[test]
    fn w724c_terraform_operation_operands_keep_their_traversals() {
        let (_nodes, refs) = run(
            "main.tf",
            "resource \"x\" \"y\" {\n  a = var.left + var.right\n  b = !var.flag\n  c = -var.num + 1\n  d = var.m + var.n.o[0].p\n  e = (var.p + var.q).x\n  f = var.c ? var.d : local.e\n}\n",
            Language::Terraform,
        );
        let names = terraform_ref_names(&refs);
        for wanted in [
            "var.left",
            "var.right",
            "var.flag",
            "var.num",
            "var.m",
            "var.n",
            "var.p",
            "var.q",
            "var.c",
            "var.d",
            "local.e",
        ] {
            assert!(names.contains(&wanted), "{wanted}: {names:?}");
        }
        assert!(!names.contains(&"var.x"), "{names:?}");
        let right = refs
            .iter()
            .find(|r| r.reference_name == "var.right")
            .expect("var.right");
        assert_eq!((right.line, right.col), (2, 17));
    }

    /// W7-24c: a reference is where its variable is written, not where the
    /// expression holding it starts (OD-W724-4, upstream's `variable_expr`
    /// position).
    #[test]
    fn w724c_terraform_reference_position_is_the_variable() {
        let (_nodes, refs) = run(
            "main.tf",
            "resource \"x\" \"y\" {\n  tags = merge(\n    var.a,\n    local.b\n  )\n}\n",
            Language::Terraform,
        );
        let at = |name: &str| {
            refs.iter()
                .find(|r| r.reference_name == name)
                .map(|r| (r.line, r.col))
                .unwrap_or_else(|| panic!("{name}: {refs:?}"))
        };
        assert_eq!(at("var.a"), (3, 4));
        assert_eq!(at("local.b"), (4, 4));
    }

    // ---- Erlang (form-based; visit_erlang_node-driven) ----

    const ERLANG_SAMPLE: &str = "-module(m).\n\
-export([f/1, g/0]).\n\
-record(state, {a, b}).\n\
-define(X, 1).\n\
-include(\"foo.hrl\").\n\
-spec f(integer()) -> integer().\n\
f(0) -> 0;\n\
f(N) -> f(N-1).\n\
g() ->\n\
    _F = fun f/1,\n\
    _S = #state{a=1},\n\
    other:h(),\n\
    g().\n\
-callback c(term()) -> ok.\n";

    #[test]
    fn erlang_multiclause_merges_to_one_symbol() {
        let (nodes, _refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        let fs: Vec<_> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Function && n.name == "f")
            .collect();
        assert_eq!(
            fs.len(),
            1,
            "two clauses of f/1 merge to one Function: {fs:?}"
        );
        assert_eq!(fs[0].qualified_name, "m::f/1");
    }

    #[test]
    fn erlang_same_name_different_arity_is_distinct_and_exported_per_arity() {
        let src = "-module(m).\n\
-export([f/1]).\n\
f(X) -> X.\n\
f(X, Y) -> {X, Y}.\n";
        let (nodes, _refs) = run("m.erl", src, Language::Erlang);
        let fs: Vec<_> = nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Function && node.name == "f")
            .collect();
        assert_eq!(fs.len(), 2, "f/1 and f/2 must be distinct: {fs:?}");
        let f1 = fs
            .iter()
            .find(|node| node.qualified_name == "m::f/1")
            .expect("f/1");
        let f2 = fs
            .iter()
            .find(|node| node.qualified_name == "m::f/2")
            .expect("f/2");
        assert!(f1.is_exported);
        assert!(!f2.is_exported);
    }

    #[test]
    fn erlang_spec_and_local_delegation_are_arity_specific() {
        let src = "-module(deleg).\n\
-export([header/2, header/3]).\n\
header(Name, Req) -> header(Name, Req, undefined).\n\
-spec header(binary(), map(), any()) -> any().\n\
header(Name, Headers, Default) -> maps:get(Name, Headers, Default).\n";
        let (nodes, refs) = run("deleg.erl", src, Language::Erlang);
        let h2 = nodes
            .iter()
            .find(|node| node.qualified_name == "deleg::header/2")
            .expect("header/2");
        let h3 = nodes
            .iter()
            .find(|node| node.qualified_name == "deleg::header/3")
            .expect("header/3");
        assert_eq!(h2.signature.as_deref(), Some("header(Name, Req)"));
        assert!(
            h3.signature
                .as_deref()
                .is_some_and(|signature| signature.starts_with("-spec header("))
        );
        assert!(has_ref(&refs, EdgeKind::Calls, "header/3"));
    }

    #[test]
    fn erlang_spec_does_not_mint_type_call_ref() {
        let (_nodes, refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "integer"),
            "-spec integer() must not mint a Calls ref: {refs:?}"
        );
    }

    #[test]
    fn erlang_callback_does_not_mint_type_call_ref() {
        let src = "-module(m).\n-callback c(term()) -> ok.\n";
        let (_nodes, refs) = run("m.erl", src, Language::Erlang);
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "term"),
            "-callback term() must not mint a Calls ref: {refs:?}"
        );
    }

    #[test]
    fn erlang_remote_call_is_qualified_mod_fn() {
        let (_nodes, refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "other::h/0"),
            "remote other:h() → Calls other::h/0: {refs:?}"
        );
    }

    #[test]
    fn erlang_local_call_extracted() {
        let (_nodes, refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "g/0"),
            "local g() → Calls g/0: {refs:?}"
        );
    }

    #[test]
    fn erlang_fun_value_and_record_usage_are_references() {
        let (_nodes, refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(
            has_ref(&refs, EdgeKind::References, "f/1"),
            "fun f/1 → References f/1: {refs:?}"
        );
        assert!(
            has_ref(&refs, EdgeKind::References, "state"),
            "#state{{}} → References state: {refs:?}"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "state"),
            "record usage is a reference, not a call: {refs:?}"
        );
    }

    #[test]
    fn erlang_record_and_fields_extracted() {
        let (nodes, _refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(has_node(&nodes, NodeKind::Struct, "state"));
        assert!(has_node(&nodes, NodeKind::Field, "a"));
        assert!(has_node(&nodes, NodeKind::Field, "b"));
    }

    #[test]
    fn erlang_include_is_file_import() {
        let (nodes, refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(has_node(&nodes, NodeKind::Import, "foo.hrl"));
        assert!(has_ref(&refs, EdgeKind::Imports, "foo.hrl"));
    }

    #[test]
    fn erlang_macro_and_module_extracted() {
        let (nodes, _refs) = run("m.erl", ERLANG_SAMPLE, Language::Erlang);
        assert!(has_node(&nodes, NodeKind::Constant, "X"));
        assert!(has_node(&nodes, NodeKind::Namespace, "m"));
    }

    #[test]
    fn erlang_static_gen_server_and_mfa_dispatch_carry_target_arity() {
        let src = "-module(worker).\n\
-define(SERVER, ?MODULE).\n\
-export([go/0, work/2, handle_call/3]).\n\
go() ->\n\
    gen_server:call(?SERVER, ping),\n\
    proc_lib:spawn_link(?MODULE, work, [a, b]).\n\
work(A, B) -> {A, B}.\n\
handle_call(Msg, From, State) -> {reply, {Msg, From}, State}.\n";
        let (_nodes, refs) = run("worker.erl", src, Language::Erlang);
        assert!(has_ref(&refs, EdgeKind::Calls, "worker::handle_call/3"));
        assert!(has_ref(&refs, EdgeKind::Calls, "work/2"));
    }

    #[test]
    fn erlang_call_arity_ignores_binary_literal_commas() {
        let src = "-module(probe).\n\
-export([go/0]).\n\
go() -> codec:decode(<<1,2,3>>, []).\n";
        let (_nodes, refs) = run("probe.erl", src, Language::Erlang);
        assert!(has_ref(&refs, EdgeKind::Calls, "codec::decode/2"));
        assert!(!has_ref(&refs, EdgeKind::Calls, "codec::decode/4"));
    }

    /// `kind:name` of the references `from` (a node named so) makes.
    fn erlang_refs_from(nodes: &[Node], refs: &[UnresolvedRef], from: &str) -> Vec<String> {
        let id = &nodes
            .iter()
            .find(|n| n.name == from && n.kind != NodeKind::File)
            .unwrap_or_else(|| panic!("missing {from}"))
            .id;
        refs.iter()
            .filter(|r| &r.from_node_id == id)
            .map(|r| format!("{}:{}", r.reference_kind.as_str(), r.reference_name))
            .collect()
    }

    /// W7-24d: an escript's functions and calls (behind its shebang), and an
    /// app resource file's callback module and dependency apps (upstream
    /// `extraction.test.ts` 12568-12613).
    #[test]
    fn w724d_erlang_escript_and_app_files() {
        let src = "#!/usr/bin/env escript\n%%! -smp enable\n\nmain([Path]) ->\n    Result = analyze(Path),\n    io:format(\"~p~n\", [Result]).\n\nanalyze(Path) ->\n    {ok, Bin} = file:read_file(Path),\n    byte_size(Bin).\n";
        let (nodes, refs) = run("bin/tool.escript", src, Language::Erlang);
        assert!(has_node(&nodes, NodeKind::Function, "main"), "{nodes:?}");
        assert!(has_node(&nodes, NodeKind::Function, "analyze"), "{nodes:?}");
        assert!(has_ref(&refs, EdgeKind::Calls, "analyze/1"), "{refs:?}");
        assert!(has_ref(&refs, EdgeKind::Calls, "io::format/2"), "{refs:?}");

        let app = "{application, sample, [\n    {description, \"Sample application\"},\n    {vsn, \"1.0.0\"},\n    {registered, [sample_server]},\n    {mod, {sample_app, []}},\n    {applications, [kernel, stdlib, sample_core]},\n    {included_applications, [sample_extra]},\n    {env, [{limit, 100}]},\n    {modules, []}\n]}.\n";
        let (nodes, refs) = run("src/sample.app.src", app, Language::Erlang);
        let file = &nodes
            .iter()
            .find(|n| n.kind == NodeKind::File)
            .expect("file")
            .id;
        let names: Vec<String> = refs
            .iter()
            .filter(|r| &r.from_node_id == file)
            .map(|r| format!("{}:{}", r.reference_kind.as_str(), r.reference_name))
            .collect();
        for wanted in [
            "references:sample_app",
            "imports:kernel",
            "imports:stdlib",
            "imports:sample_core",
            "imports:sample_extra",
        ] {
            assert!(names.iter().any(|n| n == wanted), "{wanted}: {names:?}");
        }
        assert!(
            !refs
                .iter()
                .any(|r| r.reference_name == "sample_server" || r.reference_name == "limit"),
            "{refs:?}"
        );
        // The same tuple in a module is no resource term.
        let (_nodes, refs) = run("src/m.erl", app, Language::Erlang);
        assert!(!has_ref(&refs, EdgeKind::Imports, "kernel"), "{refs:?}");
    }

    /// W7-24d: macro linkage (upstream `extraction.test.ts` 12616-12688): a
    /// define's body calls from the macro, a function-like use calls the
    /// macro, a bare read references it, a predefined macro links nothing,
    /// and a use's arguments are walked.
    #[test]
    fn w724d_erlang_macro_linkage() {
        let src = "-module(m).\n-export([do_thing/1]).\n\n-define(LOG_AUDIT(Event), audit_logger:log(Event, ?MODULE)).\n\ndo_thing(X) ->\n    ?LOG_AUDIT({thing, X}),\n    ok.\n";
        let (nodes, refs) = run("src/m.erl", src, Language::Erlang);
        assert!(
            erlang_refs_from(&nodes, &refs, "LOG_AUDIT")
                .contains(&"calls:audit_logger::log/2".to_string()),
            "{refs:?}"
        );
        assert!(
            erlang_refs_from(&nodes, &refs, "do_thing").contains(&"calls:LOG_AUDIT".to_string()),
            "{refs:?}"
        );

        let src = "-module(m).\n-export([wait/0]).\n\n-define(TIMEOUT, 5000).\n\nwait() ->\n    receive after ?TIMEOUT -> ok end.\n";
        let (_nodes, refs) = run("src/m.erl", src, Language::Erlang);
        assert!(has_ref(&refs, EdgeKind::References, "TIMEOUT"), "{refs:?}");
        assert!(!has_ref(&refs, EdgeKind::Calls, "TIMEOUT"), "{refs:?}");

        let src = "-module(m).\n-export([check/0]).\n\ncheck() ->\n    ?assertEqual(ok, prepare()),\n    {?MODULE, ?LINE, ?FUNCTION_NAME}.\n\nprepare() -> ok.\n";
        let (_nodes, refs) = run("src/m.erl", src, Language::Erlang);
        assert!(has_ref(&refs, EdgeKind::Calls, "prepare/0"), "{refs:?}");
        assert!(has_ref(&refs, EdgeKind::Calls, "assertEqual"), "{refs:?}");
        for predefined in ["MODULE", "LINE", "FUNCTION_NAME"] {
            assert!(
                !refs.iter().any(|r| r.reference_name == predefined),
                "{predefined}: {refs:?}"
            );
        }

        let src = "-module(m).\n\n-define(TARGET, target_fn()).\n-define(ALIAS, ?TARGET).\n";
        let (nodes, refs) = run("src/m.erl", src, Language::Erlang);
        assert!(
            erlang_refs_from(&nodes, &refs, "TARGET").contains(&"calls:target_fn/0".to_string()),
            "{refs:?}"
        );
        assert!(
            erlang_refs_from(&nodes, &refs, "ALIAS").contains(&"references:TARGET".to_string()),
            "{refs:?}"
        );
    }

    /// W7-24d: `-behaviour(x)` implements x, from the module; a `-callback`
    /// declares no function (upstream `extraction.test.ts` 12691-12712).
    #[test]
    fn w724d_erlang_behaviour_attribute() {
        let (nodes, refs) = run(
            "src/m.erl",
            "-module(m).\n-behaviour(gen_server).\n\ninit(_) -> {ok, #{}}.\n",
            Language::Erlang,
        );
        let implements: Vec<&UnresolvedRef> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Implements)
            .collect();
        assert_eq!(implements.len(), 1, "{refs:?}");
        assert_eq!(implements[0].reference_name, "gen_server");
        assert_eq!(
            implements[0].from_node_id,
            node(&nodes, NodeKind::Namespace, "m").id
        );
        let (nodes, _refs) = run(
            "src/b.erl",
            "-module(b).\n\n-callback handle_thing(term()) -> ok.\n-callback init(list()) -> {ok, term()}.\n",
            Language::Erlang,
        );
        assert!(
            !nodes.iter().any(|n| n.kind == NodeKind::Function),
            "{nodes:?}"
        );
    }

    /// W7-24d (OD-W724-3): a gen_server target macro defined as `?MODULE`
    /// in one branch is the module itself, whatever the other branch
    /// defines (upstream's macro table).
    #[test]
    fn w724d_erlang_gen_server_macro_table_prefers_the_module() {
        let src = "-module(kv).\n-behaviour(gen_server).\n-export([get/1, handle_call/3]).\n\n-ifdef(TEST).\n-define(SERVER, other_srv).\n-else.\n-define(SERVER, ?MODULE).\n-endif.\n\nget(K) -> gen_server:call(?SERVER, {get, K}).\n\nhandle_call(_R, _F, S) -> {reply, ok, S}.\n";
        let (_nodes, refs) = run("src/kv.erl", src, Language::Erlang);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "kv::handle_call/3"),
            "{refs:?}"
        );
        assert!(
            !has_ref(&refs, EdgeKind::Calls, "other_srv::handle_call/3"),
            "{refs:?}"
        );
        // Two atom definitions: the last one names the server.
        let src = "-module(kv).\n-export([get/1]).\n-ifdef(TEST).\n-define(SERVER, test_srv).\n-else.\n-define(SERVER, prod_srv).\n-endif.\nget(K) -> gen_server:call(?SERVER, {get, K}).\n";
        let (_nodes, refs) = run("src/kv.erl", src, Language::Erlang);
        assert!(
            has_ref(&refs, EdgeKind::Calls, "prod_srv::handle_call/3"),
            "{refs:?}"
        );
    }

    // ---- CFML (dual-grammar: cfscript for bare-script, cfml for tag) ----

    #[test]
    fn cfml_script_component_from_file_name() {
        let (nodes, _refs) = run(
            "Gadget.cfs",
            "component { public function doThing(){} }",
            Language::Cfml,
        );
        assert!(has_node(&nodes, NodeKind::Class, "Gadget"));
        assert!(!has_node(&nodes, NodeKind::Class, "<anonymous>"));
        assert!(
            has_node(&nodes, NodeKind::Method, "doThing")
                || has_node(&nodes, NodeKind::Function, "doThing")
        );
    }

    #[test]
    fn cfml_tag_component_is_class() {
        let (nodes, refs) = run(
            "Widget.cfm",
            "<cfcomponent name=\"Widget\" extends=\"Base\"><cffunction name=\"doThing\" access=\"public\"></cffunction></cfcomponent>",
            Language::Cfml,
        );
        assert!(has_node(&nodes, NodeKind::Class, "Widget"));
        assert!(has_ref(&refs, EdgeKind::Extends, "Base"));
    }

    #[test]
    fn cfml_tag_function_is_method() {
        let (nodes, _refs) = run(
            "Widget.cfm",
            "<cfcomponent name=\"Widget\"><cffunction name=\"doThing\" access=\"public\"></cffunction></cfcomponent>",
            Language::Cfml,
        );
        assert!(has_node(&nodes, NodeKind::Method, "doThing"));
    }

    #[test]
    fn cfml_script_extends_is_extends() {
        let (_nodes, refs) = run(
            "Gadget.cfs",
            "component extends=\"Base\" { }",
            Language::Cfml,
        );
        assert!(has_ref(&refs, EdgeKind::Extends, "Base"));
    }

    #[test]
    fn cfml_script_property_is_property() {
        let (nodes, _refs) = run(
            "Gadget.cfs",
            "component { property name=\"x\"; }",
            Language::Cfml,
        );
        assert!(
            has_node(&nodes, NodeKind::Property, "x") || has_node(&nodes, NodeKind::Field, "x")
        );
    }

    #[test]
    fn cfml_call_is_calls() {
        let (_nodes, refs) = run(
            "Gadget.cfs",
            "component { public function doThing(){ helper(); } }",
            Language::Cfml,
        );
        assert!(has_ref(&refs, EdgeKind::Calls, "helper"));
    }

    #[test]
    fn cfml_implements_splits() {
        let (_nodes, refs) = run(
            "Widget.cfm",
            "<cfcomponent name=\"W\" implements=\"IFoo,IBar\"></cfcomponent>",
            Language::Cfml,
        );
        assert!(has_ref(&refs, EdgeKind::Implements, "IFoo"));
        assert!(has_ref(&refs, EdgeKind::Implements, "IBar"));
    }

    #[test]
    fn cfml_import_is_import() {
        let (nodes, refs) = run(
            "Gadget.cfs",
            "component { import com.foo.Bar; include \"sub.cfm\"; }",
            Language::Cfml,
        );
        assert!(
            has_node(&nodes, NodeKind::Import, "com.foo.Bar")
                || has_ref(&refs, EdgeKind::Imports, "com.foo.Bar")
        );
        assert!(
            has_node(&nodes, NodeKind::Import, "sub.cfm")
                || has_ref(&refs, EdgeKind::Imports, "sub.cfm")
        );
    }

    /// `name@line` (`new name@line` for an instantiation) of the calls and
    /// instantiations `from` makes, sorted (upstream's `callsFrom`).
    fn cfml_calls_from(nodes: &[Node], refs: &[UnresolvedRef], from: &str) -> Vec<String> {
        let ids: Vec<&str> = nodes
            .iter()
            .filter(|n| n.qualified_name == from || n.name == from && n.kind == NodeKind::File)
            .map(|n| n.id.as_str())
            .collect();
        let mut out: Vec<String> = refs
            .iter()
            .filter(|r| ids.contains(&r.from_node_id.as_str()))
            .filter(|r| matches!(r.reference_kind, EdgeKind::Calls | EdgeKind::Instantiates))
            .map(|r| {
                let new = if r.reference_kind == EdgeKind::Instantiates {
                    "new "
                } else {
                    ""
                };
                format!("{new}{}@{}", r.reference_name, r.line)
            })
            .collect();
        out.sort();
        out
    }

    /// Upstream #2296 (issue #2091): calls in `<cfset>`, `<cfif>`,
    /// `<cfelseif>` and `<cfreturn>` are the enclosing method's.
    #[test]
    fn cfml_tag_expression_calls_are_the_methods() {
        let src = "<cfcomponent>\n\t<cffunction name=\"a\">\n\t\t<cfset x = b(1)>\n\t\t<cfif c(2)>\n\t\t<cfelseif e(3)>\n\t\t</cfif>\n\t\t<cfreturn d()>\n\t</cffunction>\n\t<cffunction name=\"b\"></cffunction>\n</cfcomponent>\n";
        let (nodes, refs) = run("Svc.cfc", src, Language::Cfml);
        assert_eq!(
            cfml_calls_from(&nodes, &refs, "Svc::a"),
            ["b@3", "c@4", "d@7", "e@5"]
        );
    }

    /// Upstream #2296: `#hash#` expressions in output, strings and attributes,
    /// once each, beside a `<cfquery>` body's; a scope-prefixed receiver keeps
    /// its chain (upstream #1155); `<cfset var y = …>` declares nothing.
    #[test]
    fn cfml_hash_expressions_and_query_bodies_are_read_once() {
        let src = "<cfcomponent>\n<cffunction name=\"render\">\n  <cfset var y = svc.load(1)>\n  <cfset local.msg = \"Hi #userName()#\">\n  <cfoutput>#fmt(y)# and #variables.mailer.send()#</cfoutput>\n  <cfloop array=\"#getItems()#\" index=\"i\"></cfloop>\n  <cfquery name=\"q\" datasource=\"#dsn()#\">SELECT #col()# FROM t</cfquery>\n  <cfset obj = new Widget()>\n</cffunction>\n</cfcomponent>\n";
        let (nodes, refs) = run("View.cfc", src, Language::Cfml);
        assert_eq!(
            cfml_calls_from(&nodes, &refs, "View::render"),
            [
                "col@7",
                "dsn@7",
                "fmt@5",
                "getItems@6",
                "new Widget@8",
                "svc.load@3",
                "userName@4",
                "variables.mailer.send@5",
            ]
        );
        assert!(!nodes.iter().any(|n| n.name == "y"));
    }

    /// Upstream #2296: component-scope and template-scope calls are the
    /// component's and the file's.
    #[test]
    fn cfml_component_and_template_scope_calls_have_their_scopes() {
        let (nodes, refs) = run(
            "Pseudo.cfc",
            "<cfcomponent>\n<cfset setup()>\n<cffunction name=\"m\"></cffunction>\n</cfcomponent>\n",
            Language::Cfml,
        );
        assert_eq!(
            cfml_calls_from(&nodes, &refs, "Pseudo.cfc::Pseudo"),
            ["setup@2"]
        );
        let class = node(&nodes, NodeKind::Class, "Pseudo");
        assert_eq!((class.start_line, class.end_line), (1, 4));
        let (nodes, refs) = run(
            "index.cfm",
            "<cfset items = loadItems()>\n<cfoutput>#renderList(items)#</cfoutput>\n",
            Language::Cfml,
        );
        assert_eq!(
            cfml_calls_from(&nodes, &refs, "index.cfm"),
            ["loadItems@1", "renderList@2"]
        );
    }

    /// Upstream #2296: each call keeps its own line and column, several on a
    /// line and across lines; a `<cfloop condition>` is an expression; an
    /// HTML `<script>` body or plain text is no CFML call.
    #[test]
    fn cfml_tag_calls_keep_their_positions_and_text_is_not_code() {
        let src = "<cfcomponent>\n<cffunction name=\"m\"><cfset a()><cfif   b.c()><cfset d(e())></cfif>\n  <cfset total = sum(\n      count(), other.fetch())><cfoutput>#last()#</cfoutput>\n</cffunction>\n</cfcomponent>\n";
        let lines: Vec<&str> = src.split('\n').collect();
        let (_nodes, refs) = run("Pos.cfc", src, Language::Cfml);
        let calls: Vec<&UnresolvedRef> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .collect();
        let mut names: Vec<&str> = calls.iter().map(|r| r.reference_name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["a", "b.c", "count", "d", "e", "last", "other.fetch", "sum"]
        );
        for call in calls {
            let line = lines[(call.line - 1) as usize];
            assert!(
                line[call.col as usize..].starts_with(&call.reference_name),
                "{call:?}"
            );
        }
        let (nodes, refs) = run(
            "Queue.cfc",
            "<cfcomponent>\n<cffunction name=\"drain\">\n<cfloop condition=\"hasNext()\">\n</cfloop>\n</cffunction>\n</cfcomponent>\n",
            Language::Cfml,
        );
        assert_eq!(
            cfml_calls_from(&nodes, &refs, "Queue::drain"),
            ["hasNext@3"]
        );
        let (_nodes, refs) = run(
            "Page.cfc",
            "<cfcomponent>\n<cffunction name=\"page\">\n<script>notACall();</script>\n<p>also(not)</p>\n</cffunction>\n</cfcomponent>\n",
            Language::Cfml,
        );
        assert!(!refs.iter().any(|r| r.reference_kind == EdgeKind::Calls));
    }

    /// Upstream #2296: a `<cffunction>` inside a generic container tag at
    /// declaration scope is extracted (a method of the component, a function
    /// of the template), never through an ERROR node.
    #[test]
    fn cfml_functions_in_container_tags_are_extracted() {
        let src = "<cfcomponent>\n\t<cfprocessingdirective suppresswhitespace=\"true\">\n\t\t<cffunction name=\"onRequestStart\">\n\t\t\t<cfset loadConfig()>\n\t\t</cffunction>\n\t</cfprocessingdirective>\n</cfcomponent>\n";
        let (nodes, refs) = run("Application.cfc", src, Language::Cfml);
        let method = node(&nodes, NodeKind::Method, "onRequestStart");
        assert_eq!(method.qualified_name, "Application::onRequestStart");
        let call = refs
            .iter()
            .find(|r| r.reference_name == "loadConfig")
            .expect("the call is extracted");
        assert_eq!(call.from_node_id, method.id);
        let (nodes, _refs) = run(
            "lib.cfm",
            "<cfsilent>\n<cffunction name=\"helper\"><cfreturn 1></cffunction>\n</cfsilent>\n",
            Language::Cfml,
        );
        assert!(has_node(&nodes, NodeKind::Function, "helper"));
    }

    /// Upstream #2296: `<cfinterface>` is an interface named from the file,
    /// with its functions as methods and an `extends` per parent.
    #[test]
    fn cfml_interface_tag_is_an_interface() {
        let src = "<cfinterface extends=\"IBase, IOther\">\n\t<cffunction name=\"search\" access=\"public\" returntype=\"any\">\n\t\t<cfargument name=\"q\" type=\"string\">\n\t</cffunction>\n\t<cffunction name=\"count\"></cffunction>\n</cfinterface>\n";
        let (nodes, refs) = run("ISearchable.cfc", src, Language::Cfml);
        let iface = node(&nodes, NodeKind::Interface, "ISearchable");
        assert_eq!((iface.start_line, iface.end_line), (1, 6));
        assert!(!nodes.iter().any(|n| n.kind == NodeKind::Class));
        let mut methods: Vec<&str> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .map(|n| n.qualified_name.as_str())
            .collect();
        methods.sort_unstable();
        assert_eq!(methods, ["ISearchable::count", "ISearchable::search"]);
        assert_eq!(
            node(&nodes, NodeKind::Method, "search")
                .return_type
                .as_deref(),
            Some("any")
        );
        assert!(has_ref(&refs, EdgeKind::Extends, "IBase"));
        assert!(has_ref(&refs, EdgeKind::Extends, "IOther"));
    }

    /// Upstream #2296 / #1155: a `<cfscript>` body read with the cfscript
    /// grammar: at component scope its top-level functions are the
    /// component's methods, with a method's id; in a function its calls are
    /// the function's, positions the file's.
    #[test]
    fn cfml_script_tag_bodies_are_read_in_place() {
        let (nodes, refs) = run(
            "ModuleConfig.cfc",
            "<cfcomponent>\n<cfscript>\nfunction configure() { return helper(); }\n</cfscript>\n</cfcomponent>\n",
            Language::Cfml,
        );
        let method = node(&nodes, NodeKind::Method, "configure");
        assert_eq!(method.qualified_name, "ModuleConfig::configure");
        assert!(method.id.starts_with("method:"), "{}", method.id);
        assert_eq!(method.start_line, 3);
        let call = refs
            .iter()
            .find(|r| r.reference_name == "helper")
            .expect("the call is extracted");
        assert_eq!(
            (call.from_node_id.as_str(), call.line, call.col),
            (method.id.as_str(), 3, 30)
        );
        let (nodes, refs) = run(
            "Tagged.cfc",
            "<cfcomponent>\n<cffunction name=\"run\"><cfscript>var x = make(); x.go();</cfscript></cffunction>\n</cfcomponent>\n",
            Language::Cfml,
        );
        let run_method = node(&nodes, NodeKind::Method, "run");
        let calls = cfml_calls_from(&nodes, &refs, "Tagged::run");
        assert_eq!(calls, ["make@2", "x.go@2"], "{refs:?}");
        assert!(
            refs.iter()
                .filter(|r| r.reference_kind == EdgeKind::Calls)
                .all(|r| r.from_node_id == run_method.id)
        );
    }

    // ---- Literal-receiver builtin calls (#1230 / upstream c472cfb) ----------

    fn call_refs(file: &str, source: &str, lang: Language) -> Vec<String> {
        let (_, refs) = run(file, source, lang);
        refs.iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| r.reference_name.clone())
            .collect()
    }

    #[test]
    fn python_literal_receiver_calls_emit_no_ref() {
        let calls = call_refs(
            "src/repro.py",
            "def report_missing(unresolved):\n    return \", \".join(sorted(unresolved))\n",
            Language::Python,
        );
        assert!(
            !calls.iter().any(|c| c == "join"),
            "`\", \".join(...)` is a str builtin and must emit NO call ref, got: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c == "sorted"),
            "the nested `sorted(...)` call must still be extracted, got: {calls:?}"
        );
    }

    #[test]
    fn python_collection_and_number_literal_receivers_emit_no_ref() {
        let calls = call_refs(
            "src/lits.py",
            concat!(
                "def f(x):\n",
                "    [1, 2].append(3)\n",
                "    {'k': 1}.keys()\n",
                "    {1, 2}.union(x)\n",
                "    (1, 2).count(1)\n",
                "    1.5.hex()\n",
                "    None.__str__()\n",
                "    True.__str__()\n",
            ),
            Language::Python,
        );
        assert!(
            calls.is_empty(),
            "every literal-receiver builtin must emit NO call ref, got: {calls:?}"
        );
    }

    #[test]
    fn typescript_literal_receiver_calls_emit_no_ref() {
        let calls = call_refs(
            "src/lits.ts",
            concat!(
                "export function f(): void {\n",
                "  \"x\".toUpperCase();\n",
                "  [1, 2].map((n) => n);\n",
                "  `t`.trim();\n",
                "  /re/.test(\"s\");\n",
                "  0xff.toString();\n",
                "  true.toString();\n",
                "}\n",
            ),
            Language::TypeScript,
        );
        assert!(
            calls.is_empty(),
            "every literal-receiver builtin must emit NO call ref, got: {calls:?}"
        );
    }

    #[test]
    fn java_string_literal_receiver_call_emits_no_ref() {
        let calls = call_refs(
            "src/C.java",
            "class C { void f() { \"x\".trim(); } }\n",
            Language::Java,
        );
        assert!(
            calls.is_empty(),
            "`\"x\".trim()` is a String builtin and must emit NO call ref, got: {calls:?}"
        );
    }

    #[test]
    fn php_string_literal_receiver_call_emits_no_ref() {
        let calls = call_refs(
            "src/a.php",
            "<?php\nfunction f() { \"x\"->foo(); }\n",
            Language::Php,
        );
        assert!(
            calls.is_empty(),
            "a literal PHP receiver must emit NO call ref, got: {calls:?}"
        );
    }

    // ---- Member-expression receiver preservation (#1496) --------------------

    #[test]
    fn member_receiver_chain_keeps_last_segment() {
        // `this.mailer.send(m)` keeps the explicit owner-field shape so
        // resolution uses the field's declared type instead of proximity-
        // picking the enclosing `Outbox::send`.
        let ts = call_refs(
            "src/mail.ts",
            "export class Outbox { send(m: string): void { this.mailer.send(m); } }\n",
            Language::TypeScript,
        );
        assert!(
            ts.iter().any(|c| c == "this.mailer.send"),
            "TS `this.mailer.send(m)` must record `this.mailer.send`, got: {ts:?}"
        );

        // A deeper chain keeps only the last receiver segment (`obj.method` is the
        // shape the name matcher implements; no new receiver grammar is added).
        let deep = call_refs(
            "src/deep.ts",
            "export class C { go(): void { this.a.b.zzDeepMethod(); } }\n",
            Language::TypeScript,
        );
        assert!(
            deep.iter().any(|c| c == "b.zzDeepMethod"),
            "a deeper chain must record `b.zzDeepMethod`, got: {deep:?}"
        );

        // Python `attribute` receiver.
        let py = call_refs(
            "src/cache.py",
            "class C:\n    def get(self, k):\n        return self.store.get(k)\n",
            Language::Python,
        );
        assert!(
            py.iter().any(|c| c == "store.get"),
            "Python `self.store.get(k)` must record `store.get`, got: {py:?}"
        );

        // Go `selector_expression` receiver.
        let go = call_refs(
            "src/a.go",
            "package a\n\nfunc (c *C) Get() { c.inner.Fetch() }\n",
            Language::Go,
        );
        assert!(
            go.iter().any(|c| c == "inner.Fetch"),
            "Go `c.inner.Fetch()` must record `inner.Fetch`, got: {go:?}"
        );

        // Rust `field_expression` receiver.
        let rs = call_refs(
            "src/a.rs",
            "impl C {\n    fn get(&self) { self.inner.fetch(); }\n}\n",
            Language::Rust,
        );
        assert!(
            rs.iter().any(|c| c == "self.inner.fetch"),
            "Rust `self.inner.fetch()` must record `self.inner.fetch`, got: {rs:?}"
        );

        // Swift `navigation_expression` receiver.
        let swift = call_refs(
            "src/a.swift",
            "class C {\n    func get() { self.inner.fetch() }\n}\n",
            Language::Swift,
        );
        assert!(
            swift.iter().any(|c| c == "inner.fetch"),
            "Swift `self.inner.fetch()` must record `inner.fetch`, got: {swift:?}"
        );
    }

    #[test]
    fn rust_self_and_single_hop_field_receivers_keep_their_owner_shape() {
        let calls = call_refs(
            "src/outer.rs",
            r#"
pub struct Outer { inner: Inner, deep: Deep }
impl Outer {
    pub fn run(&mut self) {
        self.inner.run();
        self.deep.inner.run();
        self.make().run();
        (self.inner).run();
        self.run();
        let local = Inner { n: 0 };
        local.run();
    }
}
"#,
            Language::Rust,
        );

        assert_eq!(
            calls
                .iter()
                .filter(|name| name.starts_with("self."))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                "self.inner.run".to_string(),
                "self.make".to_string(),
                "self.run".to_string(),
            ]
        );
        assert!(calls.iter().any(|name| name == "local.run"));
        assert_eq!(calls.iter().filter(|name| *name == "run").count(), 3);
    }

    #[test]
    fn bare_this_receiver_still_skips() {
        // JS-family `this` keeps the existing bare-name semantics; Rust `self`
        // is intentionally owner-qualified by the dedicated branch above.
        let ts = call_refs(
            "src/rec.ts",
            "export class Walker { run(n: number): void { if (n > 0) { this.run(n - 1); } } }\n",
            Language::TypeScript,
        );
        assert!(
            ts.iter().any(|c| c == "run"),
            "TS `this.run(n)` must stay the bare `run`, got: {ts:?}"
        );
        assert!(
            !ts.iter().any(|c| c == "this.run"),
            "TS `this.run(n)` must not keep the `this` receiver, got: {ts:?}"
        );

        let py = call_refs(
            "src/rec.py",
            "class C:\n    def run(self):\n        self.helper()\n",
            Language::Python,
        );
        assert!(
            py.iter().any(|c| c == "helper"),
            "Python `self.helper()` must stay the bare `helper`, got: {py:?}"
        );
        assert!(
            !py.iter().any(|c| c == "self.helper"),
            "Python `self.helper()` must not keep the `self` receiver, got: {py:?}"
        );
    }

    #[test]
    fn identifier_receiver_calls_are_unaffected_by_the_literal_guard() {
        let py = call_refs(
            "src/ok.py",
            "def f(sep, x):\n    return sep.join(sorted(x))\n",
            Language::Python,
        );
        assert!(
            py.iter().any(|c| c == "sep.join"),
            "an identifier receiver must still emit `sep.join`, got: {py:?}"
        );
        let java = call_refs(
            "src/D.java",
            "class D { void f(String s) { s.trim(); } }\n",
            Language::Java,
        );
        assert!(
            java.iter().any(|c| c == "s.trim"),
            "an identifier receiver must still emit `s.trim`, got: {java:?}"
        );
    }

    // ---- Tier 3 / item 7 — Rust unit structs (upstream #1513, PR #1514) ----

    #[test]
    fn rust_unit_struct_is_indexed_with_its_impl_edge() {
        // A bodiless `struct NAME;` is a COMPLETE definition in Rust, not a
        // forward declaration, so it must mint a node and its `impl Trait for`
        // must produce an Implements ref exactly as the bodied controls do.
        let src = r#"
pub trait Greet { fn greet(&self) -> String; }

pub struct UnitStruct;
pub struct BraceStruct { pub x: u32 }
pub struct TupleStruct(pub u8);

impl Greet for UnitStruct  { fn greet(&self) -> String { "unit".to_string()  } }
impl Greet for BraceStruct { fn greet(&self) -> String { "brace".to_string() } }
impl Greet for TupleStruct { fn greet(&self) -> String { "tuple".to_string() } }
"#;
        let (nodes, refs) = run("lib.rs", src, Language::Rust);
        assert!(
            has_node(&nodes, NodeKind::Struct, "UnitStruct"),
            "the unit struct must be indexed"
        );
        // Controls: both bodied forms are indexed today and must stay indexed.
        assert!(has_node(&nodes, NodeKind::Struct, "BraceStruct"));
        assert!(has_node(&nodes, NodeKind::Struct, "TupleStruct"));
        let implements = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Implements)
            .count();
        assert_eq!(
            implements, 3,
            "each of the three structs must carry an Implements ref, got {implements}"
        );
    }

    // ---- Tier 3 / item 8 — MSVC COM `interface` (upstream #1519) ----

    /// The §7.2 `com_interface.hpp` fixture text, shared by the extraction test
    /// and the byte-offset test so both speak about the same bytes.
    const COM_INTERFACE_SRC: &str = "\
struct SControl : IBase {
    virtual void Ping() = 0;
    void Run() { }
};

interface IWidget : IBase {
    virtual void Ping() = 0;
    void Run() { }
};

interface IPlain {
    virtual void Ping() = 0;
};

interface INewlineBrace
{
    virtual void Ping() = 0;
};

int interface_count = 0;
";

    /// The §7.2 `neg_interface.hpp` fixture text: the five shapes the guard must
    /// decline. Written as an escaped literal because a raw string cannot nest
    /// the `R"( … )"` it needs to contain.
    const NEG_INTERFACE_SRC: &str = concat!(
        "/*\n interface INegComment;\n*/\n",
        "interface class INegCli { public: virtual void B()=0; };\n",
        "interface struct INegStructKw { int x; };\n",
        "const char* idl = R\"(\ninterface INegGhost { virtual void B() = 0; };\n)\";\n",
        "#define NEG_DECL \\\n  interface INegMacro\n",
        "struct NegReal { int x; };\n",
    );

    #[test]
    fn cpp_msvc_com_interface_extracts_as_struct() {
        let (nodes, refs) = run("com_interface.hpp", COM_INTERFACE_SRC, Language::Cpp);
        // Loss 1 — the COM interface must be a container, not a function.
        for name in ["IWidget", "IPlain", "INewlineBrace"] {
            assert!(
                has_node(&nodes, NodeKind::Struct, name),
                "`interface {name}` must extract as a struct"
            );
        }
        assert!(has_node(&nodes, NodeKind::Struct, "SControl"));
        assert!(
            !nodes
                .iter()
                .any(|n| n.kind == NodeKind::Function && n.file_path == "com_interface.hpp"),
            "no node in this file may stay a function: {:?}",
            nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Function)
                .map(|n| (n.name.as_str(), n.start_line))
                .collect::<Vec<_>>()
        );
        // Loss 2 — the member is a method of the interface, not a free function.
        let mut runs = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method && n.name == "Run")
            .map(|n| n.qualified_name.as_str())
            .collect::<Vec<_>>();
        runs.sort_unstable();
        assert_eq!(
            runs,
            ["IWidget::Run", "SControl::Run"],
            "both members must be methods of their own container"
        );
        // Loss 3 — the base type is visible. The control emits one today; the
        // rewritten interface must emit the second.
        let extends_ibase = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Extends && r.reference_name == "IBase")
            .count();
        assert_eq!(
            extends_ibase, 2,
            "SControl and IWidget must each emit `extends IBase`, got {extends_ibase}"
        );
    }

    // ---- Tier 3 / item 9 — first-class `union` nodes (upstream PR #1516) ----

    #[test]
    fn rust_union_is_indexed_with_its_impl_edge() {
        let src = r#"
pub trait Greet { fn greet(&self) -> String; }
pub union Bits { pub i: u32, pub f: f32 }
impl Bits { pub fn raw(&self) -> u32 { unsafe { self.i } } }
impl Greet for Bits { fn greet(&self) -> String { "bits".to_string() } }
"#;
        let (nodes, refs) = run("lib.rs", src, Language::Rust);
        assert!(
            has_node(&nodes, NodeKind::Union, "Bits"),
            "a Rust union must be a first-class union node"
        );
        assert!(
            !has_node(&nodes, NodeKind::Struct, "Bits"),
            "a union must not be re-kinded to a struct"
        );
        assert!(
            has_ref(&refs, EdgeKind::Implements, "Greet"),
            "the union's `impl Greet for` must produce an Implements ref"
        );
    }

    #[test]
    fn c_cpp_objc_union_is_indexed_not_a_struct() {
        for (file, src, lang) in [
            (
                "m.c",
                "union Named { int i; float f; };\nstruct Ctl { int x; };\n",
                Language::C,
            ),
            (
                "m.cpp",
                "union Named { int i; float f; };\nstruct Ctl { int x; };\n",
                Language::Cpp,
            ),
            (
                "m.mm",
                "union Named { int i; float f; };\nstruct Ctl { int x; };\n",
                Language::ObjC,
            ),
        ] {
            let (nodes, _) = run(file, src, lang);
            assert!(
                has_node(&nodes, NodeKind::Union, "Named"),
                "{file}: `union Named` must be a union node"
            );
            assert!(
                !has_node(&nodes, NodeKind::Struct, "Named"),
                "{file}: the union must not be kinded as a struct"
            );
            // Control: the struct beside it is unchanged.
            assert!(
                has_node(&nodes, NodeKind::Struct, "Ctl"),
                "{file}: the struct control must stay a struct"
            );
        }
    }

    #[test]
    fn cpp_union_member_method_belongs_to_the_union() {
        // Pre-fix this member leaked to FILE scope as `function:read_field` with
        // no container, which is what let a call on the union bind the SAME-NAMED
        // struct method instead (the false edge in upstream #1515).
        let src = concat!(
            "union WithMethod {\n",
            "    int i; float f;\n",
            "    int read_field() { return i; }\n",
            "};\n",
            "struct SWithMethod {\n",
            "    int i;\n",
            "    int read_field() { return i; }\n",
            "};\n",
        );
        let (nodes, _) = run("union_agg.cpp", src, Language::Cpp);
        let union_node = node(&nodes, NodeKind::Union, "WithMethod");
        let mut members = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method && n.name == "read_field")
            .map(|n| n.qualified_name.as_str())
            .collect::<Vec<_>>();
        members.sort_unstable();
        assert_eq!(
            members,
            ["SWithMethod::read_field", "WithMethod::read_field"],
            "the union's member must be a method qualified by the union"
        );
        assert!(
            !nodes
                .iter()
                .any(|n| n.kind == NodeKind::Function && n.name == "read_field"),
            "no `read_field` may remain a free function at file scope"
        );
        assert!(
            union_node.start_line == 1 && union_node.end_line >= 4,
            "the union must span its whole body: {union_node:?}"
        );
    }

    #[test]
    fn cpp_out_of_line_union_method_gets_its_contains_edge() {
        // The receiver-owner lookup is the widening that fails SILENTLY: an
        // out-of-line `Union::method` still becomes a method with the right
        // qualified name, so only the missing `contains union -> method` edge
        // reveals the omission.
        let src = concat!(
            "union WithMethod {\n",
            "    int i;\n",
            "    int read_field();\n",
            "};\n",
            "int WithMethod::read_field() { return i; }\n",
        );
        let result = extract_source("u.cpp", src, Some(Language::Cpp));
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        let union_id = &node(&result.nodes, NodeKind::Union, "WithMethod").id;
        let method_id = &node(&result.nodes, NodeKind::Method, "read_field").id;
        assert!(
            result.edges.iter().any(|e| e.kind == EdgeKind::Contains
                && &e.source == union_id
                && &e.target == method_id),
            "the out-of-line method must be contained by its union"
        );
    }

    #[test]
    fn c_typedef_union_is_one_union_node_named_by_the_typedef() {
        let src = concat!(
            "typedef union { int a; float b; } AnonU;\n",
            "typedef struct { int a; int b; } AnonS;\n",
            "typedef union NamedTag { int c; } NamedU;\n",
        );
        let (nodes, _) = run("m.c", src, Language::C);
        let named = nodes
            .iter()
            .filter(|n| n.name == "NamedU")
            .collect::<Vec<_>>();
        assert_eq!(
            named.len(),
            1,
            "`typedef union NamedTag {{…}} NamedU;` must mint exactly ONE node, got {named:?}"
        );
        assert_eq!(named[0].kind, NodeKind::Union);
        // The inner tag is not a separate node: extract_type_alias consumes the
        // union_specifier, so it is never re-dispatched.
        assert!(
            !nodes.iter().any(|n| n.name == "NamedTag"),
            "the union's tag must not become its own node"
        );
        assert!(has_node(&nodes, NodeKind::Union, "AnonU"));
        // Control: the struct typedef beside it keeps its kind.
        assert!(has_node(&nodes, NodeKind::Struct, "AnonS"));
    }

    #[test]
    fn bodiless_unions_are_not_indexed_and_unnamed_ones_take_their_variables_name() {
        let src = concat!(
            "union Fwd;\n",
            "struct FwdS;\n",
            "union { int q; } anon_var;\n",
            "struct { int r; } anon_struct_var;\n",
            "union Named { int i; };\n",
        );
        let (nodes, _) = run("m.c", src, Language::C);
        // A bodiless C union is a forward declaration: the shared aggregate guard
        // drops it, the same rule that keeps `struct Foo;` out.
        assert!(!nodes.iter().any(|n| n.name == "Fwd"));
        assert!(!nodes.iter().any(|n| n.name == "FwdS"));
        // An unnamed union defined in a declaration is named after the variable
        // the declaration declares, as the unnamed struct beside it is (upstream
        // #2446): neither mints an `<anonymous>` node.
        assert!(
            !nodes.iter().any(|n| n.name == "<anonymous>"),
            "an unnamed aggregate with a variable must mint no anonymous node: {:?}",
            nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
        );
        assert!(has_node(&nodes, NodeKind::Union, "anon_var"));
        assert!(has_node(&nodes, NodeKind::Struct, "anon_struct_var"));
        // Positive control, so the negatives cannot pass by the file failing to parse.
        assert!(has_node(&nodes, NodeKind::Union, "Named"));
    }

    #[test]
    fn cpp_interface_guard_negatives_are_extraction_invariant() {
        // GREEN BEFORE THE FIX: this encodes today's measured output, so it is an
        // invariance guard rather than a regression test written afterwards. Each
        // row is a value a leaking mask would change — `INegCli`'s docstring is
        // the sharpest, because a comment-blind substitution rewrites the comment
        // text itself.
        let (nodes, _) = run("neg_interface.hpp", NEG_INTERFACE_SRC, Language::Cpp);
        let mut got = nodes
            .iter()
            .filter(|n| n.kind != NodeKind::File)
            .map(|n| {
                (
                    n.kind,
                    n.name.as_str(),
                    n.start_line,
                    n.docstring.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        got.sort_by_key(|row| row.2);
        assert_eq!(
            got,
            vec![
                (
                    NodeKind::Function,
                    "INegCli",
                    4,
                    Some("interface INegComment;")
                ),
                (NodeKind::Function, "INegStructKw", 5, None),
                (NodeKind::Struct, "NegReal", 11, None),
            ],
            "the guard leaked: extraction output moved"
        );
        // A count catches a PHANTOM node that a name list would miss.
        assert_eq!(got.len(), 3, "expected exactly 3 nodes, got {got:?}");
        // Survives tree-sitter error-recovery differences in the garbage names.
        assert!(
            !nodes
                .iter()
                .any(|n| n.kind == NodeKind::Struct && n.name.starts_with("INeg")),
            "an INeg* name became a struct: the interface class/struct exclusion failed"
        );
        for phantom in ["INegGhost", "INegMacro"] {
            assert!(
                !nodes.iter().any(|n| n.name == phantom),
                "{phantom} must mint no node of any kind"
            );
        }
    }

    /// `node_text` cuts a node of a padded parse at the end of the text it
    /// is given. `val s = "abc` reaches the parser with a newline appended
    /// (`crate::engine::parser_input`); the root, the ERROR around the
    /// declaration and the string's content end on that newline, one byte
    /// past the text.
    #[test]
    fn node_text_cuts_a_node_ending_on_the_appended_newline_at_the_text() {
        let source = "val s = \"abc";
        let spec = crate::lang::spec_for_language(Language::Kotlin).expect("kotlin");
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&spec.tree_sitter_language_for_source(source))
            .expect("grammar");
        let padded = crate::engine::parser_input(source, Language::Kotlin);
        let tree = parser.parse(padded.as_ref(), None).expect("tree");
        let mut past = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.end_byte() > source.len() {
                past.push((node.kind(), super::node_text(node, source)));
            }
            let mut cursor = node.walk();
            let children: Vec<_> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
        }
        assert_eq!(
            past,
            [
                ("source_file", source.to_string()),
                ("ERROR", source.to_string()),
                ("string_content", "abc".to_string()),
            ]
        );
    }

    // ---- Callee shapes, parameter defaults and initializer walks ----

    /// The `calls` references of `file`, each `(caller name, callee name)`,
    /// for the one function, method or variable named `caller`.
    fn calls_named<'a>(nodes: &'a [Node], refs: &'a [UnresolvedRef], caller: &str) -> Vec<&'a str> {
        let owner = nodes
            .iter()
            .find(|n| n.name == caller)
            .unwrap_or_else(|| panic!("no node named {caller}"));
        let mut names: Vec<&str> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls && r.from_node_id == owner.id)
            .map(|r| r.reference_name.as_str())
            .collect();
        names.sort_unstable();
        names
    }

    /// The column of the first call `caller` makes.
    fn first_call_column(nodes: &[Node], refs: &[UnresolvedRef], caller: &str) -> i64 {
        let owner = nodes.iter().find(|n| n.name == caller).expect("caller");
        refs.iter()
            .find(|r| r.reference_kind == EdgeKind::Calls && r.from_node_id == owner.id)
            .map(|r| r.col)
            .unwrap_or_else(|| panic!("{caller} makes no call"))
    }

    fn sorted_call_names(refs: &[UnresolvedRef]) -> Vec<&str> {
        let mut names: Vec<&str> = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls)
            .map(|r| r.reference_name.as_str())
            .collect();
        names.sort_unstable();
        names
    }

    /// Upstream `extraction.test.ts` (`8afb970a`, #2586):
    /// tree-sitter-typescript reads `await f<T>(x)` as a call whose callee
    /// is `await f`. The call names `f`, and sits where `f` starts.
    #[test]
    fn an_awaited_call_with_type_arguments_names_its_callee() {
        let source = [
            "export async function awaited() { return await fetchApi<User>(\"/me\"); }",
            "export async function assigned() { const u = await fetchApi<User>(\"/me\"); return u; }",
            "export async function viaNamespace() { return await api.fetchApi<User>(\"/me\"); }",
            "export async function viaThis() { return await this.load<User>(\"/me\"); }",
            "",
        ]
        .join("\n");
        let lines: Vec<&str> = source.lines().collect();
        for (file, language) in [
            ("user.ts", Language::TypeScript),
            ("user.tsx", Language::Tsx),
        ] {
            let (nodes, refs) = run(file, &source, language);
            assert_eq!(
                calls_named(&nodes, &refs, "awaited"),
                ["fetchApi"],
                "{file}"
            );
            assert_eq!(
                calls_named(&nodes, &refs, "assigned"),
                ["fetchApi"],
                "{file}"
            );
            assert_eq!(
                calls_named(&nodes, &refs, "viaNamespace"),
                ["api.fetchApi"],
                "{file}"
            );
            assert_eq!(calls_named(&nodes, &refs, "viaThis"), ["load"], "{file}");
            assert!(
                !sorted_call_names(&refs)
                    .iter()
                    .any(|name| name.starts_with("await")),
                "{file}: {:?}",
                sorted_call_names(&refs)
            );
            assert_eq!(
                first_call_column(&nodes, &refs, "awaited"),
                lines[0].find("fetchApi").unwrap() as i64,
                "{file}"
            );
            assert_eq!(
                first_call_column(&nodes, &refs, "viaNamespace"),
                lines[2].find("api.fetchApi").unwrap() as i64,
                "{file}"
            );
        }
    }

    /// Upstream `extraction.test.ts` (`8afb970a`, #2586): every `await` is
    /// peeled, and a comment after one is skipped; a chain on the awaited
    /// call names the inner callee.
    #[test]
    fn an_awaited_generic_call_peels_every_await_and_skips_comments() {
        let source = [
            "export async function chainedParen() { return (await fetchApi<User>(\"/me\")).json(); }",
            "export async function chainedThen() { return await api.get<User>(\"/me\").then(r => r); }",
            "export async function commented() { return await /* typed */ fetchApi<User>(\"/me\"); }",
            "export async function lineCommented() { return await // typed\n fetchApi<User>(\"/me\"); }",
            "export async function doubled() { return await await fetchApi<User>(\"/me\"); }",
            "",
        ]
        .join("\n");
        for (file, language) in [
            ("user.ts", Language::TypeScript),
            ("user.tsx", Language::Tsx),
            ("user.ets", Language::ArkTs),
        ] {
            let (nodes, refs) = run(file, &source, language);
            assert_eq!(
                calls_named(&nodes, &refs, "commented"),
                ["fetchApi"],
                "{file}"
            );
            assert_eq!(
                calls_named(&nodes, &refs, "lineCommented"),
                ["fetchApi"],
                "{file}"
            );
            assert_eq!(
                calls_named(&nodes, &refs, "doubled"),
                ["fetchApi"],
                "{file}"
            );
            assert!(
                !sorted_call_names(&refs)
                    .iter()
                    .any(|name| name.starts_with("await")
                        || name.starts_with("/*")
                        || name.starts_with("//")),
                "{file}: {:?}",
                sorted_call_names(&refs)
            );
            // ArkTS keeps its own chain encoding; TS/TSX name the inner callee.
            if language != Language::ArkTs {
                assert_eq!(
                    calls_named(&nodes, &refs, "chainedParen"),
                    ["fetchApi", "fetchApi().json"],
                    "{file}"
                );
                assert_eq!(
                    calls_named(&nodes, &refs, "chainedThen"),
                    ["api.get", "api.get().then"],
                    "{file}"
                );
            }
        }
    }

    /// Upstream `call-receiver-no-fabrication.test.ts` (`ae0fc631`, #2742):
    /// `(0, make)()` and `arr[0]()` call a value with no name, so neither
    /// they nor the chains on them record a name.
    #[test]
    fn a_receiver_with_no_static_callee_records_no_name() {
        let (_, refs) = run(
            "src/x.js",
            "function f(d) { d.setdefault(\"k\", []).append(1); make().run(); (0, make)().run(); arr[0]().go(); }",
            Language::JavaScript,
        );
        assert_eq!(
            sorted_call_names(&refs),
            [
                "d.setdefault",
                "d.setdefault().append",
                "make",
                "make().run"
            ]
        );
        let (_, refs) = run(
            "x.py",
            "def f(d):\n    d.setdefault(\"k\", []).append(1)\n    d.items().get(2)\n",
            Language::Python,
        );
        assert_eq!(
            sorted_call_names(&refs),
            [
                "d.items",
                "d.items().get",
                "d.setdefault",
                "d.setdefault().append"
            ]
        );
    }

    /// Upstream `call-receiver-no-fabrication.test.ts` (`ae0fc631`, #2742):
    /// a callee that names nothing (an IIFE, a curried call, a subscript,
    /// `(0, fn)`, a tagged template on a call) records no reference; one
    /// wrapped in parentheses, `!`, `as` or a tag's type arguments is the
    /// plain call.
    #[test]
    fn a_callee_that_names_nothing_records_no_reference() {
        let js = [
            "class A extends B { constructor() { super(1); } }",
            "function f(handlers, type, fn, ns) {",
            "  (() => { inner(); })();",
            "  (function () { inner2(); })();",
            "  connect(mapState)(View);",
            "  create()(setup);",
            "  breakpoint('tablet')`padding: 0;`;",
            "  handlers[type](1);",
            "  (0, fn)();",
            "  (fn)();",
            "  (ns.fn)();",
            "}",
        ]
        .join("\n");
        let (_, refs) = run("src/x.js", &js, Language::JavaScript);
        assert_eq!(
            sorted_call_names(&refs),
            [
                "breakpoint",
                "connect",
                "create",
                "fn",
                "inner",
                "inner2",
                "ns.fn",
                "super"
            ]
        );
        let (_, refs) = run(
            "src/x.ts",
            "function g(fn: () => void) { fn!(); (fn as F)(); css<{ open: boolean }>`color: red;`; }",
            Language::TypeScript,
        );
        assert_eq!(sorted_call_names(&refs), ["css", "fn", "fn"]);
    }

    /// The wrappers and shapes of [`a_callee_that_names_nothing_records_no_reference`]
    /// one by one, each with where its reference sits: at the name a
    /// wrapped callee writes, past the wrapper.
    #[test]
    fn each_callee_wrapper_and_nameless_shape() {
        for (code, want) in [
            ("(fn)();", Some(("fn", 1))),
            ("fn!();", Some(("fn", 0))),
            ("(fn as F)();", Some(("fn", 1))),
            ("(fn satisfies F)();", Some(("fn", 1))),
            ("(<F>fn)();", Some(("fn", 4))),
            ("(ns.fn)();", Some(("ns.fn", 1))),
            ("load<T>();", Some(("load", 0))),
            ("(() => 1)();", None),
            ("(function () { return 1; })();", None),
            ("connect(a)(b);", None),
            ("handlers[k]();", None),
            ("(0, fn)();", None),
            ("tag(1)`x`;", None),
        ] {
            let source = format!(
                "function host(fn: any, ns: any, handlers: any, k: any) {{\n  {code}\n}}\n"
            );
            let (nodes, refs) = run("src/w.ts", &source, Language::TypeScript);
            let host = nodes.iter().find(|n| n.name == "host").expect("host");
            let line_two: Vec<(&str, i64)> = refs
                .iter()
                .filter(|r| {
                    r.reference_kind == EdgeKind::Calls && r.from_node_id == host.id && r.line == 2
                })
                .map(|r| (r.reference_name.as_str(), r.col - 2))
                .filter(|(name, _)| !matches!(*name, "connect" | "tag"))
                .collect();
            assert_eq!(line_two, want.into_iter().collect::<Vec<_>>(), "{code}");
        }
    }

    /// Upstream `call-receiver-no-fabrication.test.ts` (`ae0fc631`, #2742):
    /// tree-sitter-typescript reads a prefix operator over a generic call
    /// as the call's callee, as it reads `await f<T>()`.
    #[test]
    fn a_prefix_operator_over_a_generic_call_is_peeled() {
        let source = [
            "function h() {",
            "  if (!settings.get<boolean>('X')) return;",
            "  void apiRequest<Status>(1);",
            "  return typeof load<T>() === \"x\" || -count<number>() > 0 || !!useFlag<boolean>();",
            "}",
        ]
        .join("\n");
        let (_, refs) = run("src/x.ts", &source, Language::TypeScript);
        assert_eq!(
            sorted_call_names(&refs),
            ["apiRequest", "count", "load", "settings.get", "useFlag"]
        );
        let at = |name: &str| {
            refs.iter()
                .find(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == name)
                .map(|r| (r.line, r.col))
        };
        assert_eq!(at("settings.get"), Some((2, 7)));
        assert_eq!(at("apiRequest"), Some((3, 7)));
        // A chain on such a call names the inner callee past the operator
        // (upstream `ae0fc631`'s message: `apiRequest().then`, not
        // `voidapiRequest().then`).
        let (_, refs) = run(
            "src/y.ts",
            "function k() { void apiRequest<Status>(1).then(done); }",
            Language::TypeScript,
        );
        assert_eq!(
            sorted_call_names(&refs),
            ["apiRequest", "apiRequest().then"]
        );
    }

    /// A call chained on a call keeps the encoding the goldens hold:
    /// `require().title`, `String().toUpperCase`, `import().then`.
    #[test]
    fn a_chain_on_a_named_call_keeps_its_encoding() {
        let (_, refs) = run(
            "lib/chain.js",
            "function f(x) { require('./t').title(); String(x).toUpperCase(); import('./m').then(g); }",
            Language::JavaScript,
        );
        assert_eq!(
            sorted_call_names(&refs),
            [
                "String",
                "String().toUpperCase",
                "import",
                "import().then",
                "require",
                "require().title"
            ]
        );
    }

    const PARAM_DEFAULT_TS: &str = "import { buildNote, fallback, make, pickKey, logError, Options, Service, throttle } from './lib';
export function plain(note = buildNote()) { return note; }
export const arrow = (note = buildNote()) => note;
export function destr({ n } = buildNote() as any) { return n; }
export function nested({ a = fallback(), b: { c = make() } = {} as any }: any) { return a + c; }
export function computed({ [pickKey()]: v }: any) { return v; }
export function rest(...[first = fallback()]: number[]) { return first; }
export function optional(x?: number, y: number = fallback()) { return (x ?? 0) + y; }
export function typed(x: ReturnType<typeof shape> = buildNote()) { return x; }
export function withNew(opts = new Options()) { return opts; }
export function handler(onError = (e: unknown) => logError(e)) { onError(1); }
export async function* stream(note = buildNote()) { yield note; }
export class K {
  constructor(private readonly svc = new Service()) {}
  m(note = buildNote()) { return note; }
  static s(note = buildNote()) { return note; }
  field = (note = buildNote()) => note;
  wrapped = throttle((note = fallback()) => note);
}
export const api = { load(note = buildNote()) { return note; }, save: (note = make()) => note };
export function outer() {
  function inner(note = buildNote()) { return note; }
  return inner();
}
export function over(x: number): number;
export function over(x: number = fallback()): number { return x; }
export function inBody() { return buildNote(); }
";

    const PARAM_DEFAULT_TS_EXPECTED: &[&str] = &[
        "api::load calls buildNote",
        "api::save calls make",
        "arrow calls buildNote",
        "computed calls pickKey",
        "K::constructor instantiates Service",
        "destr calls buildNote",
        "K::field calls buildNote",
        "handler calls logError",
        "handler calls onError",
        "inBody calls buildNote",
        "outer::inner calls buildNote",
        "K::m calls buildNote",
        "K::s calls buildNote",
        "nested calls fallback",
        "nested calls make",
        "optional calls fallback",
        "outer calls inner",
        "over calls fallback",
        "plain calls buildNote",
        "rest calls fallback",
        "stream calls buildNote",
        // The type annotation's `typeof shape` is a type, not a call.
        "typed calls buildNote",
        "withNew instantiates Options",
        "K::wrapped calls fallback",
    ];

    const PARAM_DEFAULT_JS: &str = "import { buildNote, fallback, pickKey, Options } from './lib';
export function plain(note = buildNote()) { return note; }
export function nested({ a = fallback(), b: { c = buildNote() } = {} }) { return a + c; }
export function arr([x = fallback(), , y = buildNote()] = []) { return x + y; }
export function computed({ [pickKey()]: v }) { return v; }
export const arrow = (note = buildNote()) => note;
export class J {
  constructor(o = new Options()) { this.o = o; }
  m(note = buildNote()) { return note; }
  field = (note = fallback()) => note;
}
export default function (note = buildNote()) { return note; }
export function inBody() { return buildNote(); }
";

    const PARAM_DEFAULT_JS_EXPECTED: &[&str] = &[
        "J::m calls buildNote",
        "arr calls buildNote",
        "arr calls fallback",
        "arrow calls buildNote",
        "computed calls pickKey",
        "J::constructor instantiates Options",
        "J::field calls fallback",
        "inBody calls buildNote",
        "nested calls buildNote",
        "nested calls fallback",
        "plain calls buildNote",
        // An anonymous function's code is its enclosing scope's: here, the file's.
        "src/plain.js calls buildNote",
    ];

    const PARAM_DEFAULT_TSX: &str = "import { forwardRef, memo } from 'react';
import styled from 'styled-components';
import { buildNote, fallback } from './lib';
export const Button = forwardRef(function Button({ size = fallback() }: any, ref: any) { return <b ref={ref}>{size}</b>; });
export const Card = memo(({ note = buildNote() }: any) => <i>{note}</i>);
export const Box = styled.div.attrs((p = buildNote()) => ({ p }))`
  color: red;
`;
export const Nested = memo(forwardRef(({ title = buildNote() }: any, ref: any) => <p ref={ref}>{title}</p>));
export function Page({ title = fallback() }: { title?: string }) { return <h1>{title}</h1>; }
setTimeout((n = fallback()) => n, 0);
";

    const PARAM_DEFAULT_TSX_EXPECTED: &[&str] = &[
        "Box calls buildNote",
        "Button calls fallback",
        "Card calls buildNote",
        "Nested calls buildNote",
        "Page calls fallback",
        // An anonymous function's code is its enclosing scope's: here, the file's.
        "src/ui.tsx calls fallback",
        "src/ui.tsx calls setTimeout",
    ];

    /// `<caller> <kind> <callee>` for every call and `new` the file records,
    /// by its caller's qualified name, a file by its path (upstream
    /// `param-default-calls.test.ts`'s `callsOf`).
    fn calls_and_news(nodes: &[Node], refs: &[UnresolvedRef]) -> Vec<String> {
        let mut out: Vec<String> = refs
            .iter()
            .filter_map(|r| {
                let kind = match r.reference_kind {
                    EdgeKind::Calls => "calls",
                    EdgeKind::Instantiates => "instantiates",
                    _ => return None,
                };
                let caller = match r.from_node_id.strip_prefix("file:") {
                    Some(path) => path.to_string(),
                    None => nodes
                        .iter()
                        .find(|n| n.id == r.from_node_id)
                        .map(|n| n.qualified_name.clone())
                        .unwrap_or_else(|| r.from_node_id.clone()),
                };
                Some(format!("{caller} {kind} {}", r.reference_name))
            })
            .collect();
        out.sort();
        out
    }

    fn sorted_owned(expected: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        out.sort();
        out
    }

    /// Upstream `param-default-calls.test.ts` (`d82a4adc`, #2588), its
    /// TypeScript and JavaScript `it.each` groups, LF and CRLF: a call or
    /// `new` in a parameter's default, or in a destructured parameter's
    /// computed key, is the function's; an anonymous function's is its
    /// enclosing scope's.
    #[test]
    fn a_call_in_a_parameter_default_is_the_functions_call() {
        for crlf in [false, true] {
            let eol = |s: &str| {
                if crlf {
                    s.replace('\n', "\r\n")
                } else {
                    s.to_string()
                }
            };
            let (nodes, refs) = run("src/use.ts", &eol(PARAM_DEFAULT_TS), Language::TypeScript);
            assert_eq!(
                calls_and_news(&nodes, &refs),
                sorted_owned(PARAM_DEFAULT_TS_EXPECTED),
                "TypeScript, crlf {crlf}"
            );
            let (nodes, refs) = run("src/plain.js", &eol(PARAM_DEFAULT_JS), Language::JavaScript);
            assert_eq!(
                calls_and_news(&nodes, &refs),
                sorted_owned(PARAM_DEFAULT_JS_EXPECTED),
                "JavaScript, crlf {crlf}"
            );
            let (nodes, refs) = run("src/plain.jsx", &eol(PARAM_DEFAULT_JS), Language::Jsx);
            let jsx: Vec<String> = PARAM_DEFAULT_JS_EXPECTED
                .iter()
                .map(|s| s.replace("src/plain.js ", "src/plain.jsx "))
                .collect();
            let jsx: Vec<&str> = jsx.iter().map(String::as_str).collect();
            assert_eq!(
                calls_and_news(&nodes, &refs),
                sorted_owned(&jsx),
                "JSX, crlf {crlf}"
            );
        }
    }

    /// The TSX group of [`a_call_in_a_parameter_default_is_the_functions_call`]
    /// that render functions hold: a wrapper's inline render function, a
    /// function component, an anonymous arrow at the top level each keep
    /// their call (the whole group, wrappers with no render function
    /// included, is the next test's).
    #[test]
    fn a_call_in_a_render_functions_parameter_default_is_the_components_call() {
        let reached: Vec<&str> = PARAM_DEFAULT_TSX_EXPECTED
            .iter()
            .copied()
            .filter(|line| !line.starts_with("Box ") && !line.starts_with("Nested "))
            .collect();
        for crlf in [false, true] {
            let source = if crlf {
                PARAM_DEFAULT_TSX.replace('\n', "\r\n")
            } else {
                PARAM_DEFAULT_TSX.to_string()
            };
            let (nodes, refs) = run("src/ui.tsx", &source, Language::Tsx);
            let found = calls_and_news(&nodes, &refs);
            for line in &reached {
                assert!(
                    found.iter().any(|call| call == line),
                    "TSX, crlf {crlf}: {line} in {found:?}"
                );
            }
        }
    }

    /// The whole TSX group of upstream `param-default-calls.test.ts`: a
    /// wrapper with no render function of its own (`memo(forwardRef(…))`, a
    /// styled tag's `.attrs(…)`) runs its initializer as the component's
    /// code, a style function's parameter defaults included (B 80).
    #[test]
    fn a_call_in_a_wrapper_initializers_parameter_default_is_the_components_call() {
        for crlf in [false, true] {
            let source = if crlf {
                PARAM_DEFAULT_TSX.replace('\n', "\r\n")
            } else {
                PARAM_DEFAULT_TSX.to_string()
            };
            let (nodes, refs) = run("src/ui.tsx", &source, Language::Tsx);
            assert_eq!(
                calls_and_news(&nodes, &refs),
                sorted_owned(PARAM_DEFAULT_TSX_EXPECTED),
                "TSX, crlf {crlf}"
            );
        }
    }

    /// A method of an object literal no declaration owns runs as its
    /// enclosing scope's code (upstream's `extractMethod` object branch), its
    /// parameter defaults too: here, the file's.
    #[test]
    fn an_unowned_object_methods_parameter_default_is_the_enclosing_scopes() {
        let (nodes, refs) = run(
            "src/x.ts",
            "import { register, buildNote } from './lib';\nregister({ handle(note = buildNote()) { return note; } });\n",
            Language::TypeScript,
        );
        assert_eq!(
            calls_and_news(&nodes, &refs),
            ["src/x.ts calls buildNote", "src/x.ts calls register"]
        );
    }

    /// Each parameter default and each function value an initializer holds
    /// is walked once: 2,000 functions with a defaulted parameter record
    /// 2,000 calls, and a constant holding 2,000 function values records
    /// 2,000 references, all from the constant, none from the file. The
    /// walk is one visit per node, so the work grows with the text.
    #[test]
    fn each_default_and_initializer_value_is_walked_once_at_scale() {
        const N: usize = 2_000;
        let mut source = String::from("import { buildNote } from './lib';\n");
        for i in 0..N {
            source.push_str(&format!(
                "export function f{i}(note = buildNote()) {{ return note; }}\n"
            ));
        }
        source.push_str("export const table = {");
        for i in 0..N {
            source.push_str(&format!(" k{i}: f{i},"));
        }
        source.push_str(" };\n");
        let (nodes, refs) = run("src/big.ts", &source, Language::TypeScript);
        let calls = refs
            .iter()
            .filter(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == "buildNote")
            .count();
        assert_eq!(calls, N);
        let table = node(&nodes, NodeKind::Constant, "table");
        let values: Vec<&UnresolvedRef> = refs.iter().filter(|r| r.is_function_ref).collect();
        assert_eq!(values.len(), N);
        assert!(values.iter().all(|r| r.from_node_id == table.id));
    }

    /// A Python default runs once, when the `def` does: it is not the
    /// function's call (upstream `param-default-calls.test.ts`).
    #[test]
    fn a_python_parameter_default_stays_unwalked() {
        let (nodes, refs) = run(
            "tool/ctl.py",
            "def build():\n    return 1\n\n\ndef uses_default(x=build()):\n    return x\n",
            Language::Python,
        );
        assert!(calls_named(&nodes, &refs, "uses_default").is_empty());
    }

    /// Upstream `extraction.test.ts` (`9181dd1e`, #1802): a Rust `const` or
    /// `static` initializer is walked under the item it declares.
    #[test]
    fn a_rust_const_or_static_initializer_is_walked_under_the_item() {
        let (nodes, refs) = run(
            "lib.rs",
            "\nconst LEN: usize = compute_len();\nstatic REGISTRY: Lazy<Cfg> = Lazy::new(|| build_cfg());\n",
            Language::Rust,
        );
        let owner = |name: &str| {
            refs.iter()
                .find(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == name)
                .and_then(|r| nodes.iter().find(|n| n.id == r.from_node_id))
                .map(|n| format!("{:?}:{}", n.kind, n.name))
        };
        assert_eq!(owner("compute_len").as_deref(), Some("Variable:LEN"));
        assert_eq!(owner("build_cfg").as_deref(), Some("Variable:REGISTRY"));
    }

    /// The rest of a TS class field, its decorators, is scanned for
    /// function values from the class, and its initializer's are the
    /// property's alone (upstream's class property branch, #2743).
    #[test]
    fn a_class_fields_decorator_function_value_is_the_classs() {
        let (nodes, refs) = run(
            "app.ts",
            "function guard() {}\nfunction pick() {}\nexport class W {\n  @Use(guard) value = { click: pick };\n}\n",
            Language::TypeScript,
        );
        let mut values: Vec<String> = refs
            .iter()
            .filter(|r| r.is_function_ref)
            .map(|r| {
                let from = nodes
                    .iter()
                    .find(|n| n.id == r.from_node_id)
                    .map_or(r.from_node_id.as_str(), |n| n.qualified_name.as_str());
                format!("{from} -> {}", r.reference_name)
            })
            .collect();
        values.sort();
        assert_eq!(values, ["W -> guard", "W::value -> pick"]);
    }

    /// A TS or JS class property's initializer is code the property runs
    /// (upstream `461a5d87` tree-sitter.ts, the class property branch):
    /// `value = load()` is the property's call.
    #[test]
    fn a_class_property_initializer_is_the_propertys_code() {
        for (file, language) in [
            ("app.ts", Language::TypeScript),
            ("app.js", Language::JavaScript),
        ] {
            let (nodes, refs) = run(
                file,
                "export function load() { return 1; }\nexport class Box {\n  value = load();\n  static table = { make: () => build() };\n}\n",
                language,
            );
            assert_eq!(
                calls_and_news(&nodes, &refs),
                ["Box::table calls build", "Box::value calls load"],
                "{file}"
            );
        }
    }
}
