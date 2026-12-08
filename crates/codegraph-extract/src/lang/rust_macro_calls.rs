//! Calls and variant paths written in the arguments of Rust's expression
//! macros (upstream #3384, `rust-macro-calls.ts`): `format!("{}", label())`,
//! `assert_eq!(count(), 3)`, `vec![false; size()]`,
//! `write!(f, "{}", self.code.as_str())`, `json!({"k": v()})`,
//! `matches!(self, Code::Bad | Code::Good)`. Tree-sitter leaves a macro's
//! arguments as a flat `token_tree`, so the body walker never sees them. For
//! the macros whose arguments are plain Rust expressions this reads the
//! tokens back into the shapes the call extractor names — a bare call, a path
//! call, a method call and its receiver — and a variant path's receiver, each
//! at the place the call extractor puts it: where its expression starts.
//!
//! A method call is named as this port's call extractor names the same call
//! outside a macro (`walker.rs` `extract_call`): `name.m` on a plain name,
//! `self.m` on `self`, `self.field.m` on one field of `self`, `Path().m` on
//! an associated function's call, the bare `m` on any other receiver, and
//! nothing on a literal. Upstream keeps longer receiver chains, which its
//! call extractor keeps too; this port's keeps one field of `self`.
//!
//! Macros with a syntax of their own (a DSL: `select!`, `quote!`, `html!`,
//! logging fields, a project's own macros) are left alone, and so is a nested
//! macro that is not one of these.

use codegraph_core::types::EdgeKind;
use tree_sitter::Node;

use crate::walker::node_text;

/// Macros whose arguments are Rust expressions: std's formatting, assertion
/// and collection macros, and serde_json's `json!` (upstream
/// `RUST_EXPRESSION_MACROS`).
const RUST_EXPRESSION_MACROS: [&str; 22] = [
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "vec",
    "matches",
    "dbg",
    "todo",
    "unimplemented",
    "unreachable",
    "json",
];

fn is_expression_macro(name: &str) -> bool {
    RUST_EXPRESSION_MACROS.contains(&name)
}

/// Words a token tree writes as an `identifier` that are Rust keywords:
/// never a name to call or a path's head.
const KEYWORDS: [&str; 36] = [
    "as", "async", "await", "box", "break", "const", "continue", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "static", "struct", "trait", "true", "type", "unsafe", "use", "where",
    "while", "yield",
];

/// Contextual keywords a token tree writes as tokens of their own, which name
/// items as an identifier does: `Default::default()`, `a.union(b)`, `gen()`.
const CONTEXTUAL_NAMES: [&str; 3] = ["default", "union", "gen"];

/// Literal tokens: a method called on one names nothing.
const LITERALS: [&str; 6] = [
    "string_literal",
    "raw_string_literal",
    "char_literal",
    "integer_literal",
    "float_literal",
    "boolean_literal",
];

/// One reference a macro's arguments make: its name, kind, and the token it
/// is placed at.
pub(crate) struct RustMacroRef<'tree> {
    pub(crate) name: String,
    pub(crate) kind: EdgeKind,
    pub(crate) at: Node<'tree>,
}

/// A read expression, as far as the names it gives matter.
enum Expr {
    Lit,
    Name(String),
    SelfValue,
    Path(String),
    /// A call of a path (`Foo::new()`), or of anything else.
    Call(Option<String>),
    /// A field of `self` (`self.code`), or of anything else.
    Field {
        self_field: Option<String>,
    },
    Method,
    Other,
}

struct Reader<'a, 'tree> {
    source: &'a str,
    out: Vec<RustMacroRef<'tree>>,
}

/// The references the arguments of `node`, a `macro_invocation`, make: none
/// unless it is one of the expression macros.
pub(crate) fn rust_macro_arg_refs<'tree>(
    node: Node<'tree>,
    source: &str,
) -> Vec<RustMacroRef<'tree>> {
    let mut reader = Reader {
        source,
        out: Vec::new(),
    };
    let Some(name_node) = node.named_child(0) else {
        return reader.out;
    };
    let Some(tree) = (0..node.named_child_count())
        .filter_map(|index| node.named_child(index as u32))
        .find(|child| child.kind() == "token_tree")
    else {
        return reader.out;
    };
    let text = node_text(name_node, source);
    let name = text.rsplit("::").next().unwrap_or(&text).trim();
    if is_expression_macro(name) {
        reader.scan_group(tree, name == "matches", false);
    }
    reader.out
}

/// A group's tokens, its delimiters left out.
fn group_tokens(group: Node<'_>) -> Vec<Node<'_>> {
    let count = group.child_count();
    (1..count.saturating_sub(1))
        .filter_map(|index| group.child(index as u32))
        .collect()
}

/// The delimiter a group opens with: `(`, `[` or `{`.
fn delimiter(group: Node<'_>) -> &'static str {
    match group.child(0).map(|open| open.kind()) {
        Some("(") => "(",
        Some("[") => "[",
        Some("{") => "{",
        _ => "",
    }
}

fn is_group(token: Option<&Node<'_>>, open: &str) -> bool {
    token.is_some_and(|token| token.kind() == "token_tree" && delimiter(*token) == open)
}

fn kind_of<'n>(tokens: &'n [Node<'_>], at: usize) -> Option<&'n str> {
    tokens.get(at).map(|token| token.kind())
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn is_type_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_uppercase())
        && text.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
}

impl<'tree> Reader<'_, 'tree> {
    fn text(&self, node: Node<'tree>) -> String {
        node_text(node, self.source)
    }

    /// Whether `token` is a name: an identifier that is no keyword, or a
    /// contextual keyword's token.
    fn is_name(&self, token: Option<&Node<'tree>>) -> bool {
        let Some(token) = token else {
            return false;
        };
        if token.kind() == "identifier" {
            !KEYWORDS.contains(&self.text(*token).as_str())
        } else {
            CONTEXTUAL_NAMES.contains(&token.kind())
        }
    }

    /// A path segment token: a name, `self`, `super`, `crate`, a primitive
    /// type.
    fn is_segment(&self, token: Option<&Node<'tree>>) -> bool {
        self.is_name(token)
            || token.is_some_and(|token| {
                matches!(token.kind(), "self" | "super" | "crate" | "primitive_type")
            })
    }

    /// Whether the token at `at` can start an expression the scan reads.
    fn starts_expr(&self, tokens: &[Node<'tree>], at: usize) -> bool {
        let token = tokens[at];
        match token.kind() {
            "self" | "crate" | "super" | "::" | "token_tree" => true,
            "primitive_type" => kind_of(tokens, at + 1) == Some("::"),
            kind => self.is_name(Some(&token)) || LITERALS.contains(&kind),
        }
    }

    /// Whether the token at `at` is the word `word`: a keyword token of that
    /// kind, or an identifier spelling it.
    fn is_word(&self, token: Node<'tree>, word: &str) -> bool {
        token.kind() == word || (token.kind() == "identifier" && self.text(token) == word)
    }

    /// Scan one group. `matches_args`: the group is `matches!`'s, whose
    /// arguments after the first are a pattern (and its `if` guard an
    /// expression again). `pattern`: the group is read as a pattern from its
    /// start.
    fn scan_group(&mut self, group: Node<'tree>, matches_args: bool, pattern: bool) {
        let tokens = group_tokens(group);
        let mut in_pattern = pattern;
        let mut comma_seen = false;
        let mut at = 0;
        while at < tokens.len() {
            let token = tokens[at];
            if matches_args && token.kind() == "," && !comma_seen {
                comma_seen = true;
                in_pattern = true;
                at += 1;
                continue;
            }
            if in_pattern && self.is_word(token, "if") {
                in_pattern = false;
                at += 1;
                continue;
            }
            let next = self.read_chain(&tokens, at, in_pattern);
            at = if next > at { next } else { at + 1 };
        }
    }

    /// Past a turbofish's `<…>` that starts at `at` (a `<`), or `None` when
    /// it doesn't close.
    fn skip_angles(tokens: &[Node<'tree>], at: usize) -> Option<usize> {
        let mut depth: i64 = 0;
        for (index, token) in tokens.iter().enumerate().skip(at) {
            match token.kind() {
                "<" => depth += 1,
                "<<" => depth += 2,
                ">" => depth -= 1,
                ">>" => depth -= 2,
                ";" => return None,
                "token_tree" if delimiter(*token) == "{" => return None,
                _ => {}
            }
            if depth <= 0 {
                return (depth == 0).then_some(index + 1);
            }
        }
        None
    }

    fn push(&mut self, name: String, kind: EdgeKind, at: Node<'tree>) {
        self.out.push(RustMacroRef { name, kind, at });
    }

    /// The name the call extractor gives `<base>.<method>(…)`; `None` for
    /// none (a literal's).
    fn method_call_name(base: &Expr, method: &str) -> Option<String> {
        Some(match base {
            Expr::Lit => return None,
            Expr::Name(name) if matches!(name.as_str(), "this" | "cls" | "super") => {
                method.to_string()
            }
            Expr::Name(name) => format!("{name}.{method}"),
            Expr::SelfValue => format!("self.{method}"),
            Expr::Field {
                self_field: Some(field),
            } => format!("self.{field}.{method}"),
            Expr::Call(Some(path)) => format!("{path}().{method}"),
            _ => method.to_string(),
        })
    }

    /// Read the expression that starts at `at` — a primary, then its calls,
    /// fields, method calls, `?`, `.await` and indexes — recording what it
    /// calls (or, in a pattern, the variants it names). Returns the index
    /// past it.
    fn read_chain(&mut self, tokens: &[Node<'tree>], mut at: usize, in_pattern: bool) -> usize {
        if !self.starts_expr(tokens, at) {
            return at;
        }
        let start = tokens[at];
        let mut segments: Vec<(String, Node<'tree>)> = Vec::new();
        let mut expr;
        if LITERALS.contains(&start.kind()) {
            expr = Expr::Lit;
            at += 1;
        } else if start.kind() == "token_tree" {
            self.scan_group(start, false, in_pattern);
            expr = Expr::Other;
            at += 1;
        } else {
            // A path: `a`, `a::b`, `::std::f`, `Vec::<u8>::new`, `u8::max`.
            let leading = start.kind() == "::";
            if leading {
                at += 1;
            }
            if !self.is_segment(tokens.get(at)) {
                return at;
            }
            loop {
                segments.push((self.text(tokens[at]), tokens[at]));
                at += 1;
                if kind_of(tokens, at) != Some("::") {
                    break;
                }
                if kind_of(tokens, at + 1) == Some("<") {
                    let Some(past) = Self::skip_angles(tokens, at + 1) else {
                        break;
                    };
                    at = past;
                    if kind_of(tokens, at) == Some("::") && self.is_segment(tokens.get(at + 1)) {
                        at += 1;
                        continue;
                    }
                    break;
                }
                if !self.is_segment(tokens.get(at + 1)) {
                    break;
                }
                at += 1;
            }
            let last = segments
                .last()
                .map(|(text, _)| text.clone())
                .unwrap_or_default();
            if kind_of(tokens, at) == Some("!") && kind_of(tokens, at + 1) == Some("token_tree") {
                // A macro of its own: read only when it is one of the
                // expression macros.
                if is_expression_macro(&last) {
                    self.scan_group(tokens[at + 1], last == "matches", false);
                }
                expr = Expr::Other;
                at += 2;
            } else if segments.len() == 1 && !leading {
                expr = if last == "self" {
                    Expr::SelfValue
                } else if self.is_name(Some(&start)) {
                    Expr::Name(last)
                } else {
                    Expr::Other
                };
            } else {
                let joined = segments
                    .iter()
                    .map(|(text, _)| text.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                expr = Expr::Path(if leading {
                    format!("::{joined}")
                } else {
                    joined
                });
            }
        }
        if let Expr::Path(_) = expr {
            // In a pattern every variant path names its enum (`Mode::C(x)`,
            // `Mode::D { .. }`); in an expression a call's callee and a
            // struct literal's name are their own. A path to a capitalized
            // member names a variant: its receiver, the segment before the
            // member, is referenced where it is written.
            let following = tokens.get(at);
            let called = is_group(following, "(");
            let literal = is_group(following, "{");
            if (in_pattern || (!called && !literal)) && segments.len() >= 2 {
                let member = &segments[segments.len() - 1].0;
                let (receiver, receiver_node) = &segments[segments.len() - 2];
                if member.starts_with(|c: char| c.is_ascii_uppercase())
                    && receiver != "Self"
                    && is_type_name(receiver)
                    && receiver_node.kind() == "identifier"
                {
                    self.push(receiver.clone(), EdgeKind::References, *receiver_node);
                }
            }
        }
        while let Some(&token) = tokens.get(at) {
            if is_group(Some(&token), "(") {
                // A call: of a name or a path; in a pattern, a tuple
                // variant's fields.
                if !in_pattern {
                    match &expr {
                        Expr::Name(name) => self.push(name.clone(), EdgeKind::Calls, start),
                        Expr::Path(path) => self.push(path.clone(), EdgeKind::Calls, start),
                        _ => {}
                    }
                }
                self.scan_group(token, false, in_pattern);
                expr = Expr::Call(match expr {
                    Expr::Path(path) => Some(path),
                    _ => None,
                });
                at += 1;
                continue;
            }
            if is_group(Some(&token), "[") {
                self.scan_group(token, false, false);
                expr = Expr::Other;
                at += 1;
                continue;
            }
            if is_group(Some(&token), "{") {
                // A struct literal's (or pattern's) fields.
                self.scan_group(token, false, in_pattern);
                expr = Expr::Other;
                at += 1;
                continue;
            }
            if token.kind() == "?" {
                expr = Expr::Other;
                at += 1;
                continue;
            }
            if token.kind() != "." {
                break;
            }
            let Some(&next) = tokens.get(at + 1) else {
                break;
            };
            if self.is_word(next, "await") {
                expr = Expr::Other;
                at += 2;
                continue;
            }
            if next.kind() == "integer_literal" {
                expr = Expr::Field { self_field: None };
                at += 2;
                continue;
            }
            if next.kind() != "identifier" && !CONTEXTUAL_NAMES.contains(&next.kind()) {
                break;
            }
            let member = self.text(next);
            let mut after = at + 2;
            if kind_of(tokens, after) == Some("::") && kind_of(tokens, after + 1) == Some("<") {
                let Some(past) = Self::skip_angles(tokens, after + 1) else {
                    break;
                };
                after = past;
            }
            if is_group(tokens.get(after), "(") {
                if !in_pattern
                    && is_ident(&member)
                    && let Some(name) = Self::method_call_name(&expr, &member)
                {
                    self.push(name, EdgeKind::Calls, start);
                }
                self.scan_group(tokens[after], false, false);
                expr = Expr::Method;
                at = after + 1;
                continue;
            }
            expr = Expr::Field {
                self_field: matches!(expr, Expr::SelfValue)
                    .then(|| member.clone())
                    .filter(|field| is_ident(field)),
            };
            at = after;
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        parser.parse(src, None).unwrap()
    }

    fn macros<'t>(node: Node<'t>, out: &mut Vec<Node<'t>>) {
        if node.kind() == "macro_invocation" {
            out.push(node);
        }
        for index in 0..node.named_child_count() {
            if let Some(child) = node.named_child(index as u32) {
                macros(child, out);
            }
        }
    }

    /// `kind name@line:column` of every reference the macros of `src` make.
    fn refs(src: &str) -> Vec<String> {
        let tree = parse(src);
        let mut found = Vec::new();
        macros(tree.root_node(), &mut found);
        found
            .into_iter()
            .flat_map(|node| rust_macro_arg_refs(node, src))
            .map(|reference| {
                let at = reference.at.start_position();
                format!(
                    "{} {}@{}:{}",
                    reference.kind.as_str(),
                    reference.name,
                    at.row + 1,
                    at.column
                )
            })
            .collect()
    }

    #[test]
    fn expression_macros_name_their_calls_where_each_expression_starts() {
        let src = "fn f(v: &V) {\n    println!(\"{} {}\", label(), v.get());\n    let _ = vec![make(); size()];\n    assert_eq!(a::b::<u8>(1), 3);\n}\n";
        assert_eq!(
            refs(src),
            [
                "calls label@2:22",
                "calls v.get@2:31",
                "calls make@3:17",
                "calls size@3:25",
                "calls a::b@4:15",
            ]
        );
    }

    #[test]
    fn method_calls_are_named_as_the_call_extractor_names_them() {
        let src = "fn f(&self) {\n    format!(\"{}{}{}{}{}{}{}\", self.m(), self.code.as_str(), Foo::new().a(), x.y.z(), g().h(), \"s\".len(), v.iter().collect::<Vec<_>>());\n}\n";
        let names: Vec<String> = refs(src)
            .into_iter()
            .map(|r| r.split('@').next().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "calls self.m",
                "calls self.code.as_str",
                "calls Foo::new",
                "calls Foo::new().a",
                "calls z",
                "calls g",
                "calls h",
                "calls v.iter",
                "calls collect",
            ]
        );
    }

    #[test]
    fn a_matches_pattern_names_variants_and_its_guard_calls() {
        let src = "fn f(c: Code, x: Option<u8>) {\n    matches!(c, Code::Bad | Code::Good(_));\n    matches!(x, Some(helper) if other() > 0);\n}\n";
        let names: Vec<String> = refs(src)
            .into_iter()
            .map(|r| r.split('@').next().unwrap().to_string())
            .collect();
        assert_eq!(names, ["references Code", "references Code", "calls other"]);
    }

    #[test]
    fn a_dsl_a_nested_project_macro_strings_and_literals_make_nothing() {
        let src = "fn f() {\n    dsl!(helper() => other());\n    println!(\"helper() {}\", dsl!(helper()));\n    let _ = format!(\"{}\", \"s\".len());\n    select! { a = f() => g() }\n}\n";
        assert!(refs(src).is_empty(), "{:?}", refs(src));
    }

    #[test]
    fn a_nested_expression_macro_is_read() {
        let src = "fn f() {\n    println!(\"{}\", format!(\"{}\", label()));\n}\n";
        assert_eq!(refs(src), ["calls label@2:33"]);
    }

    #[test]
    fn json_and_a_path_qualified_macro_are_read() {
        let src = "fn f() {\n    serde_json::json!({\"k\": v(), \"n\": [w()]});\n}\n";
        let names: Vec<String> = refs(src)
            .into_iter()
            .map(|r| r.split('@').next().unwrap().to_string())
            .collect();
        assert_eq!(names, ["calls v", "calls w"]);
    }

    #[test]
    fn a_struct_literal_and_a_called_path_reference_no_variant() {
        let src = "fn f() {\n    dbg!(Point { x: Mode::A }, Mode::new(), Self::B, m::Mode::C.flip());\n}\n";
        let names: Vec<String> = refs(src)
            .into_iter()
            .map(|r| r.split('@').next().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "references Mode",
                "calls Mode::new",
                "references Mode",
                "calls flip"
            ]
        );
    }
}
