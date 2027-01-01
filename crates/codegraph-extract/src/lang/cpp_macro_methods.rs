//! A C++ method a file's own function-like macro defines (upstream #2605).
//!
//! The pre-parse hides standalone invocations. Read them and the active
//! definitions from the original text, using the parsed file's brace scopes.
//! Only expand top-level declaration heads. The C++ grammar reads each head
//! with an empty body: neither the replacement's calls nor a recursive macro
//! expansion enter the graph.

use std::collections::HashMap;
use std::iter::Peekable;

use codegraph_core::config::MAX_FILE_SIZE_CEILING;
use codegraph_core::node_id::{file_node_id, generate_node_id};
use codegraph_core::types::{Edge, EdgeKind, ExtractionResult, Language, Node, NodeKind};
use tree_sitter::Parser;

use super::c_mask::raw_string_end;
use super::cpp::CPP_SPEC;
use super::cpp_brace_scopes::{
    block_comment_end, line_comment_end, quoted_end, scan_cpp_brace_scopes, word_end,
};
use crate::spec::LanguageSpec;
use crate::walker::{child_by_field, strip_cpp_template_args};

/// A token's raw offset survives whitespace normalization and line splicing.
#[derive(Clone, Copy)]
struct Token<'s> {
    text: &'s str,
    start: usize,
    first: bool,
}

impl Token<'_> {
    fn end(self) -> usize {
        self.start + self.text.len()
    }

    fn identifier(self) -> bool {
        self.text.as_bytes()[0].is_ascii_alphabetic() || self.text.starts_with('_')
    }
}

/// Minimal preprocessing tokens. A literal is atomic, even when it spans
/// lines or contains commas, braces, a comment opener or a macro's name.
struct Tokens<'s> {
    source: &'s str,
    at: usize,
}

impl<'s> Iterator for Tokens<'s> {
    type Item = Token<'s>;

    fn next(&mut self) -> Option<Token<'s>> {
        let bytes = self.source.as_bytes();
        let mut first = self.at == 0;
        if first && self.source.starts_with('\u{feff}') {
            self.at += '\u{feff}'.len_utf8();
        }
        loop {
            let i = self.at;
            let c = *bytes.get(i)?;
            self.at = match c {
                b'\n' => {
                    first = true;
                    i + 1
                }
                b if b.is_ascii_whitespace() => i + 1,
                b'\\' if bytes[i..].starts_with(b"\\\n") => i + 2,
                b'\\' if bytes[i..].starts_with(b"\\\r\n") => i + 3,
                b'/' if bytes.get(i + 1) == Some(&b'/') => line_comment_end(bytes, i + 2),
                b'/' if bytes.get(i + 1) == Some(&b'*') => block_comment_end(bytes, i),
                _ => break,
            };
        }
        let start = self.at;
        let rest = &bytes[start..];
        self.at = match rest[0] {
            b'R' | b'u' | b'U' | b'L' if let Some(end) = raw_string_end(bytes, start) => end,
            b'\'' | b'"' => quoted_end(bytes, start),
            b'0'..=b'9' => {
                let mut i = start + 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'\'' | b'_'))
                {
                    i += 1;
                }
                i
            }
            b'#' | b':' if rest.get(1) == Some(&rest[0]) => start + 2,
            _ => word_end(bytes, start).unwrap_or(start + 1),
        };
        Some(Token {
            text: &self.source[start..self.at],
            start,
            first,
        })
    }
}

/// Only the replacement's heads need to survive the directive. Parameters
/// are referenced by position so a call never has to rescan a definition.
struct Macro<'s> {
    parameters: HashMap<&'s str, usize>,
    heads: Vec<Vec<Token<'s>>>,
}

impl<'s> Macro<'s> {
    fn parse(tokens: &mut impl Iterator<Item = Token<'s>>, name: Token<'s>) -> Option<Self> {
        let open = tokens.next()?;
        if open.text != "(" || open.start != name.end() {
            return None;
        }
        let mut parameters = HashMap::new();
        let mut param = tokens.next()?;
        if param.text != ")" {
            loop {
                if !param.identifier() || parameters.insert(param.text, parameters.len()).is_some()
                {
                    return None;
                }
                match tokens.next()?.text {
                    ")" => break,
                    "," => param = tokens.next()?,
                    _ => return None, // variadic, including GNU named packs
                }
            }
        }
        let mut heads = Vec::new();
        let mut head = Vec::new();
        let mut braces = 0usize;
        let mut qualified = false;
        for token in tokens {
            match token.text {
                "{" => {
                    if braces == 0 {
                        if qualified {
                            heads.push(std::mem::take(&mut head));
                        }
                        head.clear();
                        qualified = false;
                    }
                    braces += 1;
                }
                "}" => braces = braces.checked_sub(1)?,
                _ if braces > 0 => (),
                ";" => {
                    head.clear();
                    qualified = false;
                }
                _ => {
                    qualified |= token.text == "::";
                    head.push(token);
                }
            }
        }
        (braces == 0 && !heads.is_empty()).then_some(Self { parameters, heads })
    }

    fn expand(&self, head: &[Token<'s>], args: &[String], remaining: &mut usize) -> Option<String> {
        let mut expanded = String::new();
        let mut prev = None;
        for token in head {
            if token.text == "##" {
                prev = None;
                continue;
            }
            let text = self
                .parameters
                .get(token.text)
                .map_or(token.text, |&i| args[i].as_str());
            let space = prev.is_some_and(|end| end != token.start);
            let Some(left) = remaining.checked_sub(text.len() + usize::from(space)) else {
                *remaining = 0;
                return None;
            };
            *remaining = left;
            if space && !expanded.is_empty() && !expanded.ends_with(' ') {
                expanded.push(' ');
            }
            expanded.push_str(text);
            prev = Some(token.end());
        }
        expanded.truncate(expanded.trim_end().len());
        Some(expanded)
    }
}

type Input<'s> = Peekable<Tokens<'s>>;

fn directive<'s>(input: &mut Input<'s>, active: &mut HashMap<&'s str, Macro<'s>>) {
    let mut tokens = std::iter::from_fn(|| input.next_if(|t| !t.first));
    if let (Some(op), Some(name)) = (tokens.next(), tokens.next())
        && matches!(op.text, "define" | "undef")
    {
        active.remove(name.text);
        if op.text == "define"
            && let Some(def) = Macro::parse(&mut tokens, name)
        {
            active.insert(name.text, def);
        }
    }
    // Ignore the rest of a directive even for unsupported macros.
    tokens.for_each(drop);
}

/// The C preprocessor counts nested parentheses when splitting arguments.
fn arguments(input: &mut Input<'_>, arity: usize) -> Option<(Vec<String>, usize)> {
    input.next_if(|token| token.text == "(")?;
    let mut args = Vec::new();
    let mut value = String::new();
    let mut depth = 0usize;
    let mut prev = None;
    while let Some(token) = input.next_if(|t| !t.first || t.text != "#") {
        match token.text {
            ")" if depth == 0 => {
                if arity != 0 || !value.is_empty() || !args.is_empty() {
                    args.push(value);
                }
                return Some((args, token.end()));
            }
            "," if depth == 0 => {
                args.push(std::mem::take(&mut value));
                prev = None;
                continue;
            }
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => (),
        }
        if prev.is_some_and(|i| i != token.start) {
            value.push(' ');
        }
        value.push_str(token.text);
        prev = Some(token.end());
    }
    None
}

struct Method {
    receiver: String,
    name: String,
    return_type: Option<String>,
}

/// A complete out-of-line definition, possibly under a template header.
/// Enforce the declaration shape even when a macro argument contains tokens
/// that could start another definition.
fn method(parser: &mut Parser, signature: &str, file: &str) -> Option<Method> {
    let mut source = format!("{signature} {{}}");
    let mut tree = parser.parse(&source, None)?;
    // Attribute macros before a return type or after a parameter list can
    // make an ordinary declaration fail to parse. Apply the same C++ pre-
    // parse on that path only. Keep the expanded signature as written.
    if tree.root_node().has_error() {
        let prepared = CPP_SPEC.pre_parse(&source, file);
        if prepared == source {
            return None;
        }
        source = prepared;
        tree = parser.parse(&source, None)?;
    }
    let root = tree.root_node();
    if root.has_error() || root.named_child_count() != 1 {
        return None;
    }
    let mut def = root.named_child(0)?;
    while def.kind() == "template_declaration" {
        def = def.named_child(def.named_child_count().checked_sub(1)?.try_into().ok()?)?;
    }
    if def.kind() != "function_definition" {
        return None;
    }
    let mut decl = child_by_field(def, "declarator")?;
    while matches!(decl.kind(), "pointer_declarator" | "reference_declarator") {
        decl = child_by_field(decl, "declarator").or_else(|| decl.named_child(0))?;
    }
    if decl.kind() != "function_declarator" {
        return None;
    }
    let qualified = child_by_field(decl, "declarator")?;
    if qualified.kind() != "qualified_identifier" {
        return None;
    }
    let mut name = child_by_field(qualified, "name")?;
    while name.kind() == "qualified_identifier" {
        name = child_by_field(name, "name")?;
    }
    if name.kind() == "template_function" {
        name = child_by_field(name, "name")?;
    }
    let receiver = strip_cpp_template_args(&source[qualified.start_byte()..name.start_byte()]);
    let receiver = receiver
        .trim_matches(|c: char| c == ':' || c.is_whitespace())
        .split_whitespace()
        .collect::<String>();
    let name = name
        .utf8_text(source.as_bytes())
        .ok()?
        .split_whitespace()
        .collect::<String>();
    if receiver.is_empty() || name.starts_with('~') || receiver.rsplit("::").next() == Some(&name) {
        return None;
    }
    Some(Method {
        receiver,
        name,
        return_type: CPP_SPEC.get_return_type(def, &source),
    })
}

fn contains(owner: &str, id: &str) -> Edge {
    Edge {
        id: None,
        source: owner.to_owned(),
        target: id.to_owned(),
        kind: EdgeKind::Contains,
        metadata: None,
        line: None,
        col: None,
        provenance: None,
    }
}

/// Per-extraction identities. The first node takes the normal id and a
/// collision takes the invocation's UTF-16 column (#1349). One invocation
/// can define several same-name overloads at that same column. Number
/// those in definition order without searching all previous collisions.
struct Ids {
    taken: HashMap<String, usize>,
    line: i64,
    offset: usize,
    column: usize,
}

impl Ids {
    fn new(nodes: &[Node]) -> Self {
        Self {
            taken: nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Method)
                .map(|n| (n.id.clone(), 1))
                .collect(),
            line: 0,
            offset: 0,
            column: 0,
        }
    }

    fn method(
        &mut self,
        file: &str,
        name: &str,
        source: &str,
        at: usize,
        line: i64,
        byte_column: i64,
    ) -> String {
        let id = generate_node_id(file, NodeKind::Method, name, line as u32);
        if self.taken.insert(id.clone(), 1).is_none() {
            return id;
        }
        // Invocations arrive in source order, so on a long line we only
        // need the text since the last collision.
        if line != self.line {
            self.offset = at - byte_column as usize;
            self.column = 0;
            self.line = line;
        }
        self.column += source[self.offset..at].encode_utf16().count();
        self.offset = at;
        let stem = format!("{id}:{}", self.column);
        let next = self.taken.entry(stem.clone()).or_default();
        let id = if *next == 0 {
            stem
        } else {
            format!("{stem}:{next}")
        };
        *next += 1;
        id
    }
}

/// Called after a successful C++ walk. No parsing or expansion for the
/// common file without a qualified function-like macro definition.
pub(crate) fn append(
    file: &str,
    source: &str,
    parsed: &str,
    parser: &mut Parser,
    result: &mut ExtractionResult,
) {
    if !source.contains("::")
        || !source.contains('{')
        || !source
            .lines()
            .any(|line| line.contains("define") && (line.contains('(') || line.ends_with('\\')))
    {
        return;
    }
    let mut input = Tokens { source, at: 0 }.peekable();
    let mut active = HashMap::new();
    let mut scopes = None;
    let file_id = file_node_id(file);
    // Replacement text can copy an argument many times and be invoked many
    // times. Bound the total expanded heads by the source file ceiling.
    let mut remaining = MAX_FILE_SIZE_CEILING as usize;
    let mut nesting = 0usize;
    while let Some(token) = input.next() {
        match token.text {
            "#" if token.first => {
                directive(&mut input, &mut active);
                continue;
            }
            "(" | "[" => nesting += 1,
            ")" | "]" => nesting = nesting.saturating_sub(1),
            _ => (),
        }
        if nesting > 0 || !token.identifier() {
            continue;
        }
        let Some(def) = active.get(token.text) else {
            continue;
        };
        let Some((args, end)) = arguments(&mut input, def.parameters.len()) else {
            continue;
        };
        if args.len() != def.parameters.len() {
            continue;
        }
        if scopes.is_none() {
            let Some(scope) = scan_cpp_brace_scopes(parsed) else {
                return;
            };
            // Match the qualified owner, so another namespace's namesake
            // class cannot claim these methods.
            let mut owners = HashMap::new();
            for n in &result.nodes {
                if matches!(
                    n.kind,
                    NodeKind::Class
                        | NodeKind::Struct
                        | NodeKind::Union
                        | NodeKind::Enum
                        | NodeKind::Trait
                ) {
                    owners
                        .entry(n.qualified_name.clone())
                        .and_modify(|owner| *owner = None)
                        .or_insert_with(|| Some(n.id.clone()));
                }
            }
            scopes = Some((
                scope.non_namespace_scopes(),
                scope,
                Ids::new(&result.nodes),
                owners,
            ));
        }
        let (blocked, scope, ids, owners) = scopes.as_mut().expect("initialized above");
        if blocked.innermost(token.start).is_some() {
            continue;
        }
        let (start_line, start_column) = scope.position_of(token.start);
        let (end_line, end_column) = scope.position_of(end);
        let prefix = scope.namespaces_at(token.start);
        for head in &def.heads {
            let Some(signature) = def.expand(head, &args, &mut remaining) else {
                return;
            };
            let Some(method) = method(parser, &signature, file) else {
                continue;
            };
            let receiver_head = method.receiver.split("::").next();
            let mut parts: Vec<_> = prefix
                .iter()
                .flat_map(|p| p.split("::"))
                .take_while(|&p| Some(p) != receiver_head)
                .collect();
            parts.push(method.receiver.as_str());
            let owner_name = parts.join("::");
            let qualified_name = format!("{owner_name}::{}", method.name);
            let id = ids.method(
                file,
                &method.name,
                source,
                token.start,
                start_line,
                start_column,
            );
            result.edges.push(contains(&file_id, &id));
            if let Some(Some(owner)) = owners.get(&owner_name) {
                result.edges.push(contains(owner, &id));
            }
            result.nodes.push(Node {
                id,
                kind: NodeKind::Method,
                name: method.name,
                qualified_name,
                file_path: file.into(),
                language: Language::Cpp,
                start_line,
                end_line,
                start_column,
                end_column,
                signature: Some(signature),
                return_type: method.return_type,
                docstring: None,
                visibility: None,
                is_exported: false,
                is_async: false,
                is_static: false,
                is_abstract: false,
                decorators: Vec::new(),
                type_parameters: Vec::new(),
                updated_at: 0,
            });
        }
    }
}
