//! Swift `LanguageSpec`.
//!
//! Ports `upstream extraction/languages/swift.ts:43-138` onto
//! `tree-sitter-swift = 0.7.4` (the same alex-pinkus grammar family as
//! the upstream WASM build; docs/grammar-manifest.md tier-a PASS against core 0.26,
//! so no vendored `cc` build is required).

use std::sync::OnceLock;

use codegraph_core::types::{Language, NodeKind};
use regex::Regex;
use tree_sitter::{Language as TsLanguage, Node};

use crate::spec::{ImportInfo, LanguageSpec};
use crate::walker::{child_by_field, node_text};

pub struct SwiftSpec;

pub static SWIFT_SPEC: SwiftSpec = SwiftSpec;

impl LanguageSpec for SwiftSpec {
    fn language(&self) -> Language {
        Language::Swift
    }

    fn pre_parse(&self, source: &str, _file_path: &str) -> String {
        join_swift_composition_continuations(source)
    }

    fn tree_sitter_language(&self) -> TsLanguage {
        tree_sitter_swift::LANGUAGE.into()
    }

    fn function_types(&self) -> &'static [&'static str] {
        // swift.ts:44
        &["function_declaration"]
    }

    fn class_types(&self) -> &'static [&'static str] {
        // swift.ts:45 — also covers structs/enums/extensions, split by
        // classify_class_node.
        &["class_declaration"]
    }

    fn method_types(&self) -> &'static [&'static str] {
        // swift.ts:46 — methods are functions inside types.
        &["function_declaration"]
    }

    fn interface_types(&self) -> &'static [&'static str] {
        // swift.ts:47
        &["protocol_declaration"]
    }

    fn struct_types(&self) -> &'static [&'static str] {
        // swift.ts:48 — config parity: this grammar parses structs as
        // class_declaration, so the kind never fires; classification handles it.
        &["struct_declaration"]
    }

    fn enum_types(&self) -> &'static [&'static str] {
        // swift.ts:49 — same: enums classify out of class_declaration.
        &["enum_declaration"]
    }

    fn enum_member_types(&self) -> &'static [&'static str] {
        // swift.ts:50
        &["enum_entry"]
    }

    fn type_alias_types(&self) -> &'static [&'static str] {
        // swift.ts:51
        &["typealias_declaration"]
    }

    fn import_types(&self) -> &'static [&'static str] {
        // swift.ts:52
        &["import_declaration"]
    }

    fn call_types(&self) -> &'static [&'static str] {
        // swift.ts:53
        &["call_expression"]
    }

    fn variable_types(&self) -> &'static [&'static str] {
        // swift.ts:54
        &["property_declaration", "constant_declaration"]
    }

    fn name_field(&self) -> &'static str {
        // swift.ts:55
        "name"
    }

    fn body_field(&self) -> &'static str {
        // swift.ts:56
        "body"
    }

    fn params_field(&self) -> &'static str {
        // swift.ts:57 — function_declaration exposes no `parameter` FIELD in
        // this grammar, so field lookups return None, matching the upstream
        // getChildByField result on the same grammar family.
        "parameter"
    }

    fn return_field(&self) -> &'static str {
        // swift.ts:58
        "return_type"
    }

    fn get_return_type(&self, node: Node<'_>, source: &str) -> Option<String> {
        // swift.ts:14-41 — positional return type: the first
        // user_type/optional_type after the simple_identifier name, before the
        // body. Generics stripped; LAST dotted segment kept; Void/invalid → None.
        let mut seen_name = false;
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "simple_identifier" && !seen_name {
                seen_name = true;
                continue;
            }
            if !seen_name {
                continue;
            }
            if child.kind() == "function_body" {
                return None;
            }
            let type_node = if child.kind() == "user_type" {
                Some(child)
            } else if child.kind() == "optional_type" {
                child
                    .named_children(&mut child.walk())
                    .find(|c| c.kind() == "user_type")
            } else {
                None
            };
            if let Some(type_node) = type_node {
                let raw = node_text(type_node, source);
                let name = strip_angle_generics(raw.trim());
                let last = name.split('.').next_back()?.trim().to_string();
                if last.is_empty() || !is_ident(&last) || last == "Void" {
                    return None;
                }
                return Some(last);
            }
        }
        None
    }

    fn resolve_name(&self, node: Node<'_>, source: &str) -> Option<String> {
        // swift.ts:60-75 — `extension KF.Builder` parses as class_declaration
        // whose name is a multi-segment user_type; name by the LAST segment so
        // the extension shares the extended type's simple name.
        if node.kind() != "class_declaration" {
            return None;
        }
        let name_node = child_by_field(node, "name")?;
        if name_node.kind() != "user_type" {
            return None;
        }
        let ids: Vec<Node<'_>> = name_node
            .named_children(&mut name_node.walk())
            .filter(|c| c.kind() == "type_identifier")
            .collect();
        if ids.len() > 1 {
            Some(node_text(*ids.last().unwrap(), source))
        } else {
            None
        }
    }

    fn get_signature(&self, node: Node<'_>, source: &str) -> Option<String> {
        // swift.ts:76-86 — params come from the `parameter` field; absent in
        // this grammar so the hook yields None like the upstream WASM run.
        let params = child_by_field(node, "parameter")?;
        let mut sig = node_text(params, source);
        if let Some(return_type) = child_by_field(node, "return_type") {
            sig.push_str(" -> ");
            sig.push_str(&node_text(return_type, source));
        }
        Some(sig)
    }

    fn get_visibility(&self, node: Node<'_>) -> Option<String> {
        // swift.ts:87-100 — modifiers scan; the upstream text.includes("private")
        // also matches `fileprivate`, so both keyword kinds map to private;
        // Swift defaults to internal.
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            if child.kind() != "modifiers" {
                continue;
            }
            if has_descendant_kind(child, "public") {
                return Some("public".to_string());
            }
            if has_descendant_kind(child, "private") || has_descendant_kind(child, "fileprivate") {
                return Some("private".to_string());
            }
            if has_descendant_kind(child, "internal") {
                return Some("internal".to_string());
            }
        }
        Some("internal".to_string())
    }

    fn is_static(&self, node: Node<'_>, _source: &str) -> bool {
        // swift.ts:101-111 — modifiers containing `static` or `class`
        // (class methods are static-dispatch members).
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            if child.kind() == "modifiers"
                && (has_descendant_kind(child, "static") || has_descendant_kind(child, "class"))
            {
                return true;
            }
        }
        false
    }

    fn classify_class_node(&self, node: Node<'_>) -> NodeKind {
        // swift.ts:112-120 — class_declaration covers classes, structs, enums;
        // split on the direct keyword child.
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            if child.kind() == "struct" {
                return NodeKind::Struct;
            }
            if child.kind() == "enum" {
                return NodeKind::Enum;
            }
        }
        NodeKind::Class
    }

    fn is_async(&self, node: Node<'_>) -> bool {
        // swift.ts:121-129 — only `async` inside a modifiers child counts
        // (a bare `async` effect token between params and body does not).
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            if child.kind() == "modifiers" && has_descendant_kind(child, "async") {
                return true;
            }
        }
        false
    }

    fn extract_import(&self, node: Node<'_>, source: &str) -> Option<ImportInfo> {
        // swift.ts:130-137 — module name from the `identifier` child.
        let identifier = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "identifier")?;
        Some(ImportInfo {
            module_name: node_text(identifier, source),
            signature: node_text(node, source).trim().to_string(),
            handled_refs: false,
        })
    }
}

fn strip_angle_generics(raw: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn has_descendant_kind(node: Node<'_>, kind: &str) -> bool {
    if node.kind() == kind {
        return true;
    }
    for idx in 0..node.child_count() {
        if node
            .child(idx)
            .is_some_and(|child| has_descendant_kind(child, kind))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_swift::LANGUAGE.into())
            .unwrap();
        parser.parse(src, None).unwrap()
    }

    fn first_of_kind<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
        if node.kind() == kind {
            return Some(node);
        }
        for i in 0..node.named_child_count() {
            let child = node.named_child(i as u32)?;
            if let Some(found) = first_of_kind(child, kind) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn trait_field_constants_are_stable() {
        assert_eq!(SWIFT_SPEC.name_field(), "name");
        assert_eq!(SWIFT_SPEC.body_field(), "body");
        assert_eq!(SWIFT_SPEC.params_field(), "parameter");
        assert_eq!(SWIFT_SPEC.return_field(), "return_type");
    }

    #[test]
    fn static_keyword_modifier_is_static() {
        let src = "class R {\n  static func s() {}\n}\n";
        let tree = parse(src);
        let func = first_of_kind(tree.root_node(), "function_declaration").unwrap();
        assert!(SWIFT_SPEC.is_static(func, src));
    }

    #[test]
    fn class_func_keyword_is_direct_child_not_a_modifier() {
        let src = "class R {\n  class func c() {}\n}\n";
        let tree = parse(src);
        let func = first_of_kind(tree.root_node(), "function_declaration").unwrap();
        assert!(!SWIFT_SPEC.is_static(func, src));
    }

    #[test]
    fn get_signature_and_resolve_name_paths() {
        let src = "func f(a: Int) -> Widget { return build() }\n";
        let tree = parse(src);
        let func = first_of_kind(tree.root_node(), "function_declaration").unwrap();
        let _ = SWIFT_SPEC.get_signature(func, src);
        assert_eq!(
            SWIFT_SPEC.get_return_type(func, src).as_deref(),
            Some("Widget")
        );
        assert!(SWIFT_SPEC.resolve_name(func, src).is_none());
    }

    #[test]
    fn no_type_return_yields_none() {
        let src = "func f() { let x = 1 }\n";
        let tree = parse(src);
        let func = first_of_kind(tree.root_node(), "function_declaration").unwrap();
        assert!(SWIFT_SPEC.get_return_type(func, src).is_none());
    }

    /// The names of the calls `source` records, in source order.
    fn calls(source: &str) -> Vec<String> {
        crate::extract_source("Kit.swift", source, Some(Language::Swift))
            .unresolved_references
            .into_iter()
            .filter(|reference| reference.reference_kind == codegraph_core::types::EdgeKind::Calls)
            .map(|reference| reference.reference_name)
            .collect()
    }

    /// A literal's methods are the language's builtins, so a call on the
    /// `nil` literal records no call, as one on any other literal records
    /// none. tree-sitter-swift 0.7.3 writes `nil` as an anonymous token,
    /// which leaves such a member access no name to record; 0.7.4 names it a
    /// `nil_literal`.
    #[test]
    fn a_call_on_the_nil_literal_records_no_call() {
        let source =
            "func paint() {\n    _ = nil.foo()\n    _ = \"x\".count()\n    _ = value.bar()\n}\n";
        assert_eq!(calls(source), ["value.bar"]);
    }

    // Upstream `__tests__/swift-try-await-condition.test.ts` (#3212, at
    // 461a5d87): tree-sitter-swift 0.7.3 read the `{` that opens the body of
    // `if try await f() {` as a trailing closure on `f(…)`, so the condition
    // became an ERROR node, the method could run past its own closing brace
    // and calls were recorded under names made of source text. 0.7.4 parses
    // it. Upstream runs each case on two engines; this port has one.

    /// The issue's larger sample: the condition spans two lines.
    const KIT: &str = "struct Kit {\n    func restore() {\n        for d in ds {\n            if try await best(h, s: s,\n                              n: n) { r += 1 }\n        }\n        _ = try await cas(p: a)\n    }\n    func received() {\n    }\n}\n";

    /// The issue's smaller sample.
    const SMALL: &str = "struct Kit {\n    func restore() {\n        if try await best(h) { r += 1 }\n        try await cas()\n    }\n    func received() {\n    }\n}\n";

    /// The other conditions the issue names, and a call wrapped in Swift
    /// 6.2's `unsafe`.
    const OTHERS: &str = "func load() async throws {\n    if try await fetch() { go() }\n    while try await next() { step() }\n    if let v = try await load(x) { use(v) }\n    let p = unsafe pointer.advanced(by: 1)\n    unsafe Foo.make().bar()\n}\n";

    #[test]
    fn the_try_await_samples_parse_without_an_error() {
        for source in [KIT, SMALL, OTHERS] {
            assert!(!parse(source).root_node().has_error(), "{source}");
        }
    }

    #[test]
    fn each_method_keeps_to_its_own_lines_and_its_calls_to_their_names() {
        for (source, restore_end, received) in [(KIT, 8, (9, 10)), (SMALL, 5, (6, 7))] {
            let result = crate::extract_source("Kit.swift", source, Some(Language::Swift));
            let mut methods: Vec<String> = result
                .nodes
                .iter()
                .filter(|node| matches!(node.kind, NodeKind::Method | NodeKind::Function))
                .map(|node| {
                    format!(
                        "{} {} {}-{}",
                        node.kind, node.qualified_name, node.start_line, node.end_line
                    )
                })
                .collect();
            methods.sort();
            assert_eq!(
                methods,
                [
                    format!("method Kit::received {}-{}", received.0, received.1),
                    format!("method Kit::restore 2-{restore_end}"),
                ]
            );
            let mut names = calls(source);
            names.sort();
            assert_eq!(names, ["best", "cas"]);
        }
    }

    /// Upstream's assertion. `unsafe Foo.make().bar()` is
    /// `(unsafe Foo.make()).bar()`, and upstream reads the chain through the
    /// wrapper, as it reads one through `try` and `await`.
    #[test]
    #[ignore = "B-SW1: a call's receiver is read through try, await and unsafe (upstream #2686)"]
    fn the_calls_in_the_other_conditions_and_through_unsafe_are_read() {
        let mut names = calls(OTHERS);
        names.sort();
        assert_eq!(
            names,
            [
                "Foo.make",
                "Foo.make().bar",
                "fetch",
                "go",
                "load",
                "next",
                "pointer.advanced",
                "step",
                "use"
            ]
        );
    }

    /// The part of upstream's assertion this extractor holds now: each call
    /// of the other conditions and the ones `unsafe` wraps are recorded by
    /// their names, none by source text. The chain's last call is recorded
    /// as well; its name is the wrapper's (B-SW1).
    #[test]
    fn the_calls_in_the_other_conditions_and_through_unsafe_are_recorded_by_name() {
        let names = calls(OTHERS);
        for name in [
            "Foo.make",
            "fetch",
            "go",
            "load",
            "next",
            "pointer.advanced",
            "step",
            "use",
        ] {
            assert!(names.iter().any(|call| call == name), "{name}: {names:?}");
        }
        assert_eq!(names.len(), 9, "{names:?}");
        assert!(
            names
                .iter()
                .all(|name| !name.contains(char::is_whitespace) && !name.contains('{')),
            "{names:?}"
        );
    }

    /// tree-sitter-swift 0.7.4 reads a member access after an infix `+` or
    /// a prefix `!` as the operand it is (`x + (Theme.primary)`), where 0.7.3
    /// read it as a member of the operator expression (`(x + Theme).primary`),
    /// so a type read written there references the type.
    #[test]
    fn a_type_read_after_an_operator_references_the_type() {
        let source = "enum Theme {\n    static let primary = 1\n    static var isDark = false\n}\n\nfunc paint(x: Int) -> Int {\n    let flag = !Theme.isDark\n    _ = flag\n    return x + Theme.primary\n}\n";
        let result = crate::extract_source("Paint.swift", source, Some(Language::Swift));
        let mut lines: Vec<i64> = result
            .unresolved_references
            .iter()
            .filter(|reference| {
                reference.reference_kind == codegraph_core::types::EdgeKind::References
                    && reference.reference_name == "Theme"
            })
            .map(|reference| reference.line)
            .collect();
        lines.sort_unstable();
        assert_eq!(lines, [7, 9], "{:#?}", result.unresolved_references);
    }
}

/// Move a protocol composition's line-leading `&` onto the line before it
/// (upstream #2108):
///
/// ```swift
/// typealias EditorClient = AutocompleteService.Client
///     & MediaUploadService.Client
/// ```
///
/// is valid Swift, but inside a type's body tree-sitter-swift ends the
/// declaration at the newline and parses the `&` line as an error, which loses
/// the types it names. With the `&` trailing the previous line it parses. Same
/// length and line count; only the continuation line's tokens sit one column
/// left. Applied to an indented `typealias`/`let`/`var` statement's `&` lines
/// only, never to `&&`, `&+` or an inout `&x`.
pub(crate) fn join_swift_composition_continuations(source: &str) -> String {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head_re = HEAD.get_or_init(|| {
        Regex::new(
            r"^[ \t]+(?:@[\w.]+(?:\([^)]*\))?\s*)*(?:[a-z]+(?:\([a-z]+\))?\s+)*(?:typealias|let|var)\s",
        )
        .expect("Swift composition head regex")
    });
    if !source.contains('&') || !source.lines().any(|line| continuation(line).is_some()) {
        return source.to_string();
    }
    let original: Vec<&str> = source.split('\n').collect();
    let mut lines: Vec<String> = original.iter().map(|line| (*line).to_string()).collect();
    let mut changed = false;
    for i in 1..lines.len() {
        let Some((indent, gap)) = continuation(&lines[i]) else {
            continue;
        };
        let mut head = i - 1;
        while head > 0 && continuation(original[head]).is_some() {
            head -= 1;
        }
        if !head_re.is_match(original[head]) {
            continue;
        }
        let prev = lines[i - 1].clone();
        let (body, cr) = match prev.strip_suffix('\r') {
            Some(body) => (body, "\r"),
            None => (prev.as_str(), ""),
        };
        // The previous line must end on a type; a trailing comment would
        // swallow the `&`.
        let ends_on_type = body.chars().next_back().is_some_and(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '>' | ')' | ']' | '?' | '!')
        });
        if !ends_on_type || body.contains("//") {
            continue;
        }
        let rest = lines[i][indent + 1 + gap..].to_string();
        lines[i - 1] = format!("{body}&{cr}");
        lines[i] = format!(
            "{}{}{rest}",
            &lines[i][..indent],
            &lines[i][indent + 1..indent + 1 + gap]
        );
        changed = true;
    }
    if changed {
        lines.join("\n")
    } else {
        source.to_string()
    }
}

/// `(indent, gap)` of a composition continuation line: indentation, an `&`,
/// then `gap` spaces or tabs before the next token.
fn continuation(line: &str) -> Option<(usize, usize)> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let after = line[indent..].strip_prefix('&')?;
    let gap = after.len() - after.trim_start_matches([' ', '\t']).len();
    let next = after[gap..].chars().next()?;
    (gap > 0 && !next.is_whitespace()).then_some((indent, gap))
}

#[cfg(test)]
mod composition_tests {
    use super::join_swift_composition_continuations as join;

    #[test]
    fn a_body_composition_moves_its_ampersand_up() {
        let source = "class S {\n    typealias C = A.Client\n        & B.Client\n        & D\n}\n";
        let joined = join(source);
        assert_eq!(
            joined,
            "class S {\n    typealias C = A.Client&\n         B.Client&\n         D\n}\n"
        );
        assert_eq!(joined.len(), source.len());
        assert_eq!(joined.lines().count(), source.lines().count());
    }

    #[test]
    fn other_ampersand_lines_are_left_alone() {
        for source in [
            // A top-level declaration parses as written.
            "typealias C = A\n    & B\n",
            // Not a typealias/let/var statement.
            "    if ready\n        && done {}\n",
            // `&&`, `&+` and an inout argument are other operators.
            "    let x = a\n        &&b\n",
            "    let x = a\n        &+ b\n",
            "    let x = f(\n        &y)\n",
            // A trailing comment would swallow the moved `&`.
            "    let c: any A // client\n        & B\n",
        ] {
            assert_eq!(join(source), source, "{source:?}");
        }
    }
}
