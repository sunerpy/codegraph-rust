//! Kotlin `LanguageSpec`.
//!
//! Ports `upstream extraction/languages/kotlin.ts:71-308` onto the
//! `tree-sitter-kotlin-ng` node names used by this Rust workspace.

use codegraph_core::types::{Language, NodeKind};
use tree_sitter::{Language as TsLanguage, Node};

use crate::spec::{ImportInfo, LanguageSpec};
use crate::walker::{child_by_field, node_text};

pub struct KotlinSpec;

pub static KOTLIN_SPEC: KotlinSpec = KotlinSpec;

impl LanguageSpec for KotlinSpec {
    fn language(&self) -> Language {
        Language::Kotlin
    }

    fn tree_sitter_language(&self) -> TsLanguage {
        tree_sitter_kotlin_ng::LANGUAGE.into()
    }

    fn function_types(&self) -> &'static [&'static str] {
        &["function_declaration"]
    }

    fn class_types(&self) -> &'static [&'static str] {
        &["class_declaration"]
    }

    fn method_types(&self) -> &'static [&'static str] {
        &["function_declaration"]
    }

    fn interface_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn struct_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn enum_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn enum_member_types(&self) -> &'static [&'static str] {
        &["enum_entry"]
    }

    fn type_alias_types(&self) -> &'static [&'static str] {
        &["type_alias"]
    }

    fn import_types(&self) -> &'static [&'static str] {
        &["import"]
    }

    fn call_types(&self) -> &'static [&'static str] {
        &["call_expression"]
    }

    fn variable_types(&self) -> &'static [&'static str] {
        &["property_declaration"]
    }

    fn field_types(&self) -> &'static [&'static str] {
        &["property_declaration"]
    }

    fn extra_class_node_types(&self) -> &'static [&'static str] {
        &["object_declaration"]
    }

    fn name_field(&self) -> &'static str {
        "name"
    }

    fn body_field(&self) -> &'static str {
        "function_body"
    }

    fn params_field(&self) -> &'static str {
        "function_value_parameters"
    }

    fn return_field(&self) -> &'static str {
        "type"
    }

    fn pre_parse(&self, source: &str, _file_path: &str) -> String {
        rewrite_newer_kotlin_syntax(source)
    }

    fn resolve_body<'tree>(&self, node: Node<'tree>, _body_field: &str) -> Option<Node<'tree>> {
        // Upstream kotlin.ts:174-196 resolves Kotlin bodies by child type rather
        // than field name because the upstream grammar historically had no fields.
        node.named_children(&mut node.walk()).find(|child| {
            matches!(
                child.kind(),
                "function_body" | "class_body" | "enum_class_body"
            )
        })
    }

    fn resolve_name(&self, node: Node<'_>, source: &str) -> Option<String> {
        if node.kind() == "type_alias" {
            return child_by_field(node, "type").map(|name| node_text(name, source));
        }
        None
    }

    fn classify_class_node(&self, node: Node<'_>) -> NodeKind {
        // Upstream kotlin.ts:197-210 scans DIRECT keyword children only
        // ('interface' / 'enum'); a whole-subtree scan would misclassify a
        // class containing a nested enum. tree-sitter-kotlin-ng nests the
        // 'enum' keyword under modifiers > class_modifier, so the modifiers
        // child is also scanned; the scan stops at the class body.
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            match child.kind() {
                "interface" => return NodeKind::Interface,
                "enum" => return NodeKind::Enum,
                "modifiers" => {
                    if has_descendant_kind(child, "enum") {
                        return NodeKind::Enum;
                    }
                }
                "class_body" | "enum_class_body" => break,
                _ => {}
            }
        }
        NodeKind::Class
    }

    fn get_receiver_type(&self, node: Node<'_>, source: &str) -> Option<String> {
        // Upstream kotlin.ts:211-231: extension receiver is the user_type before '.'.
        let mut found_user_type = None;
        for idx in 0..node.child_count() {
            let Some(child) = node.child(idx) else {
                continue;
            };
            if child.kind() == "user_type" {
                found_user_type = Some(child);
            } else if child.kind() == "." {
                let receiver = found_user_type?;
                return Some(bare_type_name(receiver, source));
            } else if child.kind() == "identifier" || child.kind() == "function_value_parameters" {
                break;
            }
        }
        None
    }

    fn get_signature(&self, node: Node<'_>, source: &str) -> Option<String> {
        // Upstream kotlin.ts:232-242 intends to emit parameters plus an optional
        // return type, but looks up function_value_parameters through a missing
        // grammar field. Diverge by locating that direct child by KIND, matching
        // the traversal already used for Kotlin declared return types below.
        let mut signature = None;
        for child in node.named_children(&mut node.walk()) {
            if signature.is_none() {
                if child.kind() == "function_value_parameters" {
                    signature = Some(node_text(child, source));
                }
                continue;
            }

            if matches!(child.kind(), "function_body" | "type_constraints") {
                break;
            }
            if matches!(
                child.kind(),
                "dynamic"
                    | "function_type"
                    | "non_nullable_type"
                    | "nullable_type"
                    | "parenthesized_type"
                    | "user_type"
            ) {
                let mut signature = signature.expect("parameters found above");
                signature.push_str(": ");
                signature.push_str(&node_text(child, source));
                return Some(signature);
            }
        }
        signature
    }

    fn get_return_type(&self, node: Node<'_>, source: &str) -> Option<String> {
        // Upstream kotlin.ts:5-43 normalizes declared return types to bare class names.
        let return_type = declared_return_type_node(node)?;
        let name = bare_type_name(return_type, source);
        if name.is_empty() || matches!(name.as_str(), "Unit" | "Nothing") || !is_ident(&name) {
            return None;
        }
        Some(name)
    }

    fn get_visibility(&self, node: Node<'_>) -> Option<String> {
        // Upstream kotlin.ts:243-256 defaults Kotlin visibility to public.
        for child in node.children(&mut node.walk()) {
            if child.kind() != "modifiers" {
                continue;
            }
            if has_descendant_kind(child, "public") {
                return Some("public".to_string());
            }
            if has_descendant_kind(child, "private") {
                return Some("private".to_string());
            }
            if has_descendant_kind(child, "protected") {
                return Some("protected".to_string());
            }
            if has_descendant_kind(child, "internal") {
                return Some("internal".to_string());
            }
        }
        Some("public".to_string())
    }

    fn is_async(&self, node: Node<'_>) -> bool {
        node.children(&mut node.walk())
            .any(|child| child.kind() == "modifiers" && has_descendant_kind(child, "suspend"))
    }

    fn extract_modifiers(&self, node: Node<'_>, _source: &str) -> Vec<String> {
        // Upstream kotlin.ts:271-293: Kotlin Multiplatform expect/actual markers
        // under modifiers > platform_modifier, matched by AST node not text.
        let mut mods = Vec::new();
        for child in node.children(&mut node.walk()) {
            if child.kind() != "modifiers" {
                continue;
            }
            for pm in child.children(&mut child.walk()) {
                if pm.kind() != "platform_modifier" {
                    continue;
                }
                for kw in pm.children(&mut pm.walk()) {
                    if matches!(kw.kind(), "expect" | "actual") {
                        mods.push(kw.kind().to_string());
                    }
                }
            }
        }
        mods
    }

    fn extract_import(&self, node: Node<'_>, source: &str) -> Option<ImportInfo> {
        // Upstream kotlin.ts:294-301 emits import_header text and module name.
        let identifier = first_descendant_named(node, "qualified_identifier")
            .or_else(|| first_descendant_named(node, "identifier"))?;
        Some(ImportInfo {
            module_name: node_text(identifier, source),
            signature: node_text(node, source).trim().to_string(),
            handled_refs: false,
        })
    }

    fn package_types(&self) -> &'static [&'static str] {
        &["package_header"]
    }

    fn extract_package(&self, node: Node<'_>, source: &str) -> Option<String> {
        // Upstream kotlin.ts:302-307 package_header -> dotted identifier.
        first_descendant_named(node, "qualified_identifier").map(|id| node_text(id, source))
    }
}

fn declared_return_type_node(node: Node<'_>) -> Option<Node<'_>> {
    let mut seen_params = false;
    for child in node.named_children(&mut node.walk()) {
        if child.kind() == "function_value_parameters" {
            seen_params = true;
            continue;
        }
        if !seen_params {
            continue;
        }
        if matches!(child.kind(), "function_body" | "type_constraints") {
            return None;
        }
        if matches!(child.kind(), "user_type" | "nullable_type") {
            return Some(child);
        }
    }
    None
}

fn bare_type_name(node: Node<'_>, source: &str) -> String {
    let leaf = first_descendant_named(node, "identifier").unwrap_or(node);
    node_text(leaf, source)
        .trim_matches('`')
        .trim_end_matches('?')
        .to_string()
}

fn first_descendant_named<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    if node.kind() == kind {
        return Some(node);
    }
    for child in node.named_children(&mut node.walk()) {
        if let Some(found) = first_descendant_named(child, kind) {
            return Some(found);
        }
    }
    None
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

/// Kotlin syntax newer than tree-sitter-kotlin-ng 1.1.0, or terser than it
/// reads, rewritten to an equivalent of the same length so every offset
/// survives; each one otherwise made the file, or the types around it,
/// contribute nothing:
///
/// - a `when` guard (Kotlin 2.1), `is H2Dialect if dialect.mode == X ->`,
///   becomes a second condition, `is H2Dialect,   dialect.mode == X ->`, so
///   the guard's references are kept (upstream #2182
///   `rewriteNewerKotlinSyntax`);
/// - a multi-dollar string (2.1), `$$"?(@.a == $x)"`, loses its prefix
///   (upstream #2182), and a `${` in it with fewer `$` than the prefix, text
///   that would otherwise read as a template once the prefix is gone, loses
///   the `$` before its `{` ([`LayoutReader`]);
/// - a type body opened and closed on one line, `class Ledger { fun post()
///   {} }` or an enum entry's `PLUS { override fun apply(a: Int) = a }`,
///   ends its last member with `;`: the grammar wants a separator after a
///   body's last member, and without one two such bodies in a row lose both
///   types, or the enum and everything after it ([`LayoutReader`]);
/// - an explicit backing field (Kotlin 2.x) under a property, `field =
///   MutableStateFlow(…)` or `field: T = …`, loses `field` and its type, so
///   `= …` is the property's initializer, which kotlin-ng reads
///   ([`LayoutReader::backing_field`]).
///
/// The grammar parses an open-ended range (`1..<n`) and a nullable
/// function-type receiver (`Op<Boolean>?.() -> …`) itself, so upstream's
/// other two rewrites have nothing to do here.
pub(crate) fn rewrite_newer_kotlin_syntax(source: &str) -> String {
    let mut out = source.as_bytes().to_vec();
    // Upstream's guard: a file with no ` if` is left alone, even when a
    // guard is written after a tab.
    if source.contains(" if") {
        rewrite_when_guards(&mut out);
    }
    if source.contains("$$") {
        blank_multi_dollar_prefixes(&mut out);
    }
    // The reader's rewrites touch none of the bytes the two above do.
    if let Some(fills) = LayoutReader::read(source.as_bytes()) {
        for fill in fills {
            out[fill.start..fill.end].fill(fill.byte);
        }
    }
    // Only ASCII bytes were replaced, by ASCII bytes.
    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// Upstream's `WHEN_GUARD`,
/// `^([ \t]*!?(?:is|in)[ \t]+(?:(?!->)[^\n])*?[\w>?)\]'"])([ \t]+)if(?=[ \t(])`
/// (global, multiline), replaced by the condition, a comma and the gap and
/// `if` as spaces. The condition stops short of `->`: `is X -> if (…)` is a
/// branch whose body is an `if`. It also ends at its line's end, at any
/// terminator a line starts after ([`js_line_starts`]), where upstream's
/// `[^\n]` goes on past a `\r`, U+2028 or U+2029: a guard is read on its own
/// line, and a text broken by those alone is read line by line, not from
/// every line start to its end.
fn rewrite_when_guards(bytes: &mut [u8]) {
    let mut resume = 0;
    for start in js_line_starts(bytes) {
        if start < resume {
            continue;
        }
        if let Some((comma, end)) = when_guard_at(bytes, start) {
            bytes[comma] = b',';
            bytes[comma + 1..end].fill(b' ');
            resume = end;
        }
    }
}

/// The positions JavaScript's multiline `^` matches at: the start and after
/// every line terminator (`\n`, `\r`, U+2028, U+2029).
fn js_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    for (at, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' || byte == b'\r' {
            starts.push(at + 1);
        } else if byte == 0xE2
            && bytes.get(at + 1) == Some(&0x80)
            && matches!(bytes.get(at + 2), Some(0xA8 | 0xA9))
        {
            starts.push(at + 3);
        }
    }
    starts
}

/// A `when` guard starting at line start `start`: the position of the gap
/// after the condition and the end of `if`.
fn when_guard_at(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let blank = |at: usize| matches!(bytes.get(at), Some(b' ' | b'\t'));
    let mut at = start;
    while blank(at) {
        at += 1;
    }
    if bytes.get(at) == Some(&b'!') {
        at += 1;
    }
    if !matches!(bytes.get(at..at + 2), Some(b"is" | b"in")) {
        return None;
    }
    at += 2;
    if !blank(at) {
        return None;
    }
    while blank(at) {
        at += 1;
    }
    loop {
        let byte = *bytes.get(at)?;
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'>' | b'?' | b')' | b']' | b'\'' | b'"')
        {
            let mut gap_end = at + 1;
            while blank(gap_end) {
                gap_end += 1;
            }
            if gap_end > at + 1
                && bytes.get(gap_end..gap_end + 2) == Some(b"if")
                && matches!(bytes.get(gap_end + 2), Some(b' ' | b'\t' | b'('))
            {
                return Some((at + 1, gap_end + 2));
            }
        }
        // The condition goes on through any character but a line
        // terminator and the start of `->`.
        if matches!(byte, b'\n' | b'\r')
            || (byte == b'-' && bytes.get(at + 1) == Some(&b'>'))
            || (byte == 0xE2
                && bytes.get(at + 1) == Some(&0x80)
                && matches!(bytes.get(at + 2), Some(0xA8 | 0xA9)))
        {
            return None;
        }
        at += 1;
    }
}

/// Upstream's `MULTI_DOLLAR_STRING`, `(?<![\w$"])\$\$+(?=")` (global),
/// blanked.
fn blank_multi_dollar_prefixes(bytes: &mut [u8]) {
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'$' {
            at += 1;
            continue;
        }
        let mut end = at;
        while bytes.get(end) == Some(&b'$') {
            end += 1;
        }
        let after_word = at > 0
            && (bytes[at - 1].is_ascii_alphanumeric()
                || matches!(bytes[at - 1], b'_' | b'$' | b'"'));
        if !after_word && end - at >= 2 && bytes.get(end) == Some(&b'"') {
            bytes[at..end].fill(b' ');
        }
        at = end;
    }
}

/// A rewrite [`LayoutReader`] asks for: `start..end` becomes `byte`s.
struct Fill {
    start: usize,
    end: usize,
    byte: u8,
}

/// What a `{` opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opens {
    /// A class, interface, object, enum class, enum entry, companion object
    /// or object expression body.
    TypeBody,
    /// A string template, `${…}`.
    Template,
    /// Anything else: a lambda, a function or accessor body, a `when`.
    Block,
}

/// A code token, as far as [`LayoutReader`] tells them apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Word {
        start: usize,
        end: usize,
    },
    Semicolon,
    Punct(u8),
    /// `->`: after a lambda's parameters, a `when` branch's conditions or a
    /// function type's parameters.
    Arrow,
    /// A string or character literal, or a backticked name.
    Literal,
}

/// A `{` [`LayoutReader`] is inside (or the file's top level).
struct Brace {
    opens: Opens,
    /// The line breaks read before its `{`.
    breaks: usize,
    /// The `(` and `[` open in it.
    parens: usize,
    /// Its last code token, and the line breaks read before that token.
    last: Option<(Token, usize)>,
    /// An enum class's body before its first `;` at its own level, where its
    /// entries are: a `{` there after an entry's name or its arguments' `)`
    /// opens the entry's own body.
    entries: bool,
}

impl Brace {
    fn new(opens: Opens, breaks: usize) -> Self {
        Self {
            opens,
            breaks,
            parens: 0,
            last: None,
            entries: false,
        }
    }
}

/// A type declaration waiting for its body.
#[derive(Clone, Copy)]
struct Head {
    /// The frame and the parenthesis depth its keyword was read at.
    depth: (usize, usize),
    /// An `enum class`, whose body starts with its entries.
    enum_class: bool,
}

/// What [`LayoutReader`] is reading at a byte.
enum Frame {
    Code(Brace),
    /// A string, raw (`"""…"""`) or not, and the `$`s that start a template
    /// in it: 1, or a multi-dollar string's prefix.
    Text {
        raw: bool,
        dollars: usize,
    },
}

/// Words after which a type declaration's head goes on over a line break.
const HEAD_GOES_ON_AFTER: &[&[u8]] = &[
    b"abstract",
    b"actual",
    b"annotation",
    b"by",
    b"class",
    b"companion",
    b"constructor",
    b"data",
    b"enum",
    b"expect",
    b"fun",
    b"inner",
    b"interface",
    b"internal",
    b"object",
    b"open",
    b"private",
    b"protected",
    b"public",
    b"sealed",
    b"value",
    b"where",
];

/// Words that go on a type declaration's head at the start of a line.
const HEAD_GOES_ON_WITH: &[&[u8]] = &[
    b"by",
    b"constructor",
    b"internal",
    b"private",
    b"protected",
    b"public",
    b"where",
];

/// Reads a Kotlin text's tokens once, comments, strings, string templates,
/// characters and backticked names apart from code, to find the type bodies
/// written on one line, the explicit backing fields in type bodies and the
/// literal `${` of multi-dollar strings. A `{` read where a `class`,
/// `interface` or `object` keyword (not `::class`) of the same brace and
/// parenthesis depth has no body yet opens a type body; a `;`, an `=`, a
/// declaration keyword (`fun`, `val`, `var`, `typealias`, `init`, `import`,
/// `package`) or a line that starts a new statement ends the wait. In an
/// enum class's body, before its first `;`, a `{` after an entry's name or
/// arguments opens the entry's own body, a type body too; a declaration
/// keyword there (no entry is named by one) ends the entries.
///
/// One pass: every byte is read once (a backing field's type twice), the
/// frames and the heads waiting for a body are at most as many as the text
/// nests, and a one-line body costs one comparison of line-break counts.
/// Its rewrites only put ASCII bytes where ASCII bytes were, never a line
/// break, so every offset, line and UTF-16 column survives. A text the
/// reader cannot follow to its end (a string, character, name or comment
/// left open, a `}` closing nothing, a brace left open) gets none of its
/// rewrites: what it read past such a point is not trusted.
///
/// A head can be misread: a type with no body followed by a statement whose
/// first token could go on with the head, or a head whose delegate is a call
/// with a trailing lambda (`class A : B by r { _ -> }`), which the grammar
/// reads as the call's. A misread head's `{` is a lambda's or a block's, and
/// the one-line rule then ends its last statement with `;`. The grammar
/// reads that to the same tree, except after a lambda's parameters,
/// `{ _ ->;}`, which it cannot read: a body whose last token is `->` gets no
/// `;` (no type body ends in one). A line that starts with a name, `(`, a
/// string, a character, a backticked name or a prefix `!`, `-` or `+` ends a
/// head that could end on the line before, so the statements after a
/// bodyless local or script type keep their bytes.
struct LayoutReader<'a> {
    bytes: &'a [u8],
    at: usize,
    /// The line breaks (`\n` or `\r`) read so far.
    breaks: usize,
    /// The file's top level, then the braces and strings open at `at`,
    /// innermost last.
    frames: Vec<Frame>,
    /// The type declarations waiting for their body, innermost last.
    heads: Vec<Head>,
    fills: Vec<Fill>,
}

impl<'a> LayoutReader<'a> {
    /// The rewrites of `bytes`, `None` when the reader cannot follow it to
    /// its end.
    fn read(bytes: &'a [u8]) -> Option<Vec<Fill>> {
        let mut reader = Self {
            bytes,
            at: 0,
            breaks: 0,
            frames: vec![Frame::Code(Brace::new(Opens::Block, 0))],
            heads: Vec::new(),
            fills: Vec::new(),
        };
        while reader.at < bytes.len() {
            match reader.frames.last()? {
                &Frame::Text { raw, dollars } => reader.text_byte(raw, dollars)?,
                Frame::Code(_) => reader.code_byte()?,
            }
        }
        (reader.frames.len() == 1).then_some(reader.fills)
    }

    /// The innermost frame, a brace while code is read.
    fn code(&mut self) -> Option<&mut Brace> {
        match self.frames.last_mut() {
            Some(Frame::Code(brace)) => Some(brace),
            _ => None,
        }
    }

    /// `token` is the innermost brace's last.
    fn token(&mut self, token: Token) {
        let breaks = self.breaks;
        if let Some(brace) = self.code() {
            brace.last = Some((token, breaks));
        }
    }

    /// The innermost frame and its parenthesis depth.
    fn depth(&mut self) -> Option<(usize, usize)> {
        let frame = self.frames.len() - 1;
        Some((frame, self.code()?.parens))
    }

    /// Whether the innermost head waiting for a body waits at `depth`.
    fn waiting(&self, depth: (usize, usize)) -> bool {
        self.heads.last().is_some_and(|head| head.depth == depth)
    }

    /// A head waiting at the current depth waits no more.
    fn end_head(&mut self) -> Option<()> {
        let depth = self.depth()?;
        if self.waiting(depth) {
            self.heads.pop();
        }
        Some(())
    }

    /// A token that starts a line after a head that could end on the line
    /// before starts a new statement, as `foo { … }` or `(x).let { … }` does
    /// after `class A` in a script: the head waits no more. `word` is the
    /// token's text when it is a name; a head goes on with a few of those
    /// (`by`, `where`, a visibility) at a line's start.
    fn line_start_ends_head(&mut self, word: Option<&[u8]>) -> Option<()> {
        let bytes = self.bytes;
        let depth = self.depth()?;
        let breaks = self.breaks;
        if self.waiting(depth)
            && let Some((token, last_breaks)) = self.code()?.last
            && breaks > last_breaks
            && match token {
                Token::Word { start, end } => !HEAD_GOES_ON_AFTER.contains(&&bytes[start..end]),
                Token::Punct(punct) => matches!(punct, b')' | b']' | b'>' | b'?' | b'*'),
                Token::Arrow | Token::Semicolon | Token::Literal => true,
            }
            && word.is_none_or(|word| !HEAD_GOES_ON_WITH.contains(&word))
        {
            self.heads.pop();
        }
        Some(())
    }

    fn code_byte(&mut self) -> Option<()> {
        let bytes = self.bytes;
        let byte = bytes[self.at];
        match byte {
            b'\n' | b'\r' => {
                self.breaks += 1;
                self.at += 1;
            }
            b' ' | b'\t' | 0x0c => self.at += 1,
            b'/' if bytes.get(self.at + 1) == Some(&b'/') => {
                while self.at < bytes.len() && !matches!(bytes[self.at], b'\n' | b'\r') {
                    self.at += 1;
                }
            }
            b'/' if bytes.get(self.at + 1) == Some(&b'*') => self.block_comment()?,
            b'"' => {
                self.line_start_ends_head(None)?;
                self.token(Token::Literal);
                self.open_text(1);
            }
            b'\'' => {
                self.line_start_ends_head(None)?;
                self.token(Token::Literal);
                self.char_literal()?;
            }
            b'`' => {
                self.line_start_ends_head(None)?;
                self.at += 1;
                loop {
                    match bytes.get(self.at)? {
                        b'`' => break,
                        b'\n' | b'\r' => return None,
                        _ => self.at += 1,
                    }
                }
                self.at += 1;
                self.token(Token::Literal);
            }
            b'$' => {
                let run = bytes[self.at..].iter().take_while(|&&b| b == b'$').count();
                // Upstream's multi-dollar prefix: two or more `$` before a
                // quote, not after a word character, a `$` or a quote.
                let after_word = self.at > 0
                    && (bytes[self.at - 1].is_ascii_alphanumeric()
                        || matches!(bytes[self.at - 1], b'_' | b'$' | b'"'));
                self.at += run;
                if run >= 2 && !after_word && bytes.get(self.at) == Some(&b'"') {
                    self.line_start_ends_head(None)?;
                    self.token(Token::Literal);
                    self.open_text(run);
                } else {
                    self.token(Token::Punct(b'$'));
                }
            }
            b'{' => self.open_brace()?,
            b'}' => self.close_brace()?,
            b'(' | b'[' => {
                if byte == b'(' {
                    self.line_start_ends_head(None)?;
                }
                self.code()?.parens += 1;
                self.token(Token::Punct(byte));
                self.at += 1;
            }
            b')' | b']' => {
                let brace = self.code()?;
                brace.parens = brace.parens.saturating_sub(1);
                let (frame, parens) = self.depth()?;
                while self
                    .heads
                    .last()
                    .is_some_and(|head| head.depth.0 == frame && head.depth.1 > parens)
                {
                    self.heads.pop();
                }
                self.token(Token::Punct(byte));
                self.at += 1;
            }
            b';' => {
                self.end_head()?;
                let brace = self.code()?;
                if brace.parens == 0 {
                    brace.entries = false;
                }
                self.token(Token::Semicolon);
                self.at += 1;
            }
            b'=' => {
                self.end_head()?;
                self.token(Token::Punct(byte));
                self.at += 1;
            }
            b'-' if bytes.get(self.at + 1) == Some(&b'>') => {
                self.token(Token::Arrow);
                self.at += 2;
            }
            _ if is_word_byte(byte) => self.word()?,
            _ => {
                // A prefix operator.
                if matches!(byte, b'!' | b'-' | b'+') {
                    self.line_start_ends_head(None)?;
                }
                self.token(Token::Punct(byte));
                self.at += 1;
            }
        }
        Some(())
    }

    fn word(&mut self) -> Option<()> {
        let bytes = self.bytes;
        let start = self.at;
        while self.at < bytes.len() && is_word_byte(bytes[self.at]) {
            self.at += 1;
        }
        let end = self.at;
        let word = &bytes[start..end];
        let depth = self.depth()?;
        let breaks = self.breaks;
        let last = self.code()?.last;
        self.line_start_ends_head(Some(word))?;
        if depth.1 == 0
            && matches!(
                word,
                b"class" | b"fun" | b"interface" | b"object" | b"typealias" | b"val" | b"var"
            )
        {
            self.code()?.entries = false;
        }
        match word {
            b"class" | b"interface" | b"object" if !bytes[..start].ends_with(b"::") => {
                if !self.waiting(depth) {
                    let enum_class = word == b"class"
                        && matches!(last, Some((Token::Word { start, end }, _)) if &bytes[start..end] == b"enum");
                    self.heads.push(Head { depth, enum_class });
                }
            }
            b"fun" | b"val" | b"var" | b"typealias" | b"init" | b"import" | b"package" => {
                self.end_head()?;
            }
            // The first word of a type body's line after a member.
            b"field"
                if depth.1 == 0
                    && self.code()?.opens == Opens::TypeBody
                    && last.is_some_and(|(_, last_breaks)| breaks > last_breaks) =>
            {
                self.backing_field(start, end);
            }
            _ => {}
        }
        self.token(Token::Word { start, end });
        Some(())
    }

    /// An explicit backing field: `field` at `start..end`, the first word of
    /// a type body's line after a member, followed by `=` (not `==`), or by
    /// `:`, a type in ASCII on the same line and `=`. `field` and the type
    /// become blanks, so the `=` gives the property above its initializer.
    /// Anything else, a type outside ASCII included, keeps its bytes. The
    /// type is read once here and once more as code.
    fn backing_field(&mut self, start: usize, end: usize) {
        let bytes = self.bytes;
        let mut at = end;
        while matches!(bytes.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        let blank_to = match bytes.get(at) {
            Some(b'=') if bytes.get(at + 1) != Some(&b'=') => end,
            Some(b':') if bytes.get(at + 1) != Some(&b':') => {
                let mut equals = at + 1;
                loop {
                    match bytes.get(equals) {
                        Some(b'=') => break,
                        Some(&byte)
                            if byte.is_ascii()
                                && !matches!(
                                    byte,
                                    b'\n' | b'\r' | b'"' | b'\'' | b'`' | b'/' | b'{' | b'}' | b';'
                                ) =>
                        {
                            equals += 1;
                        }
                        _ => return,
                    }
                }
                if bytes.get(equals + 1) == Some(&b'=')
                    || bytes[at + 1..equals].iter().all(u8::is_ascii_whitespace)
                {
                    return;
                }
                equals
            }
            _ => return,
        };
        self.fills.push(Fill {
            start,
            end: blank_to,
            byte: b' ',
        });
    }

    /// A string at `at`, its prefix of `dollars` `$` read.
    fn open_text(&mut self, dollars: usize) {
        let raw = self.bytes[self.at..].starts_with(b"\"\"\"");
        self.at += if raw { 3 } else { 1 };
        self.frames.push(Frame::Text { raw, dollars });
    }

    fn text_byte(&mut self, raw: bool, dollars: usize) -> Option<()> {
        let bytes = self.bytes;
        match bytes[self.at] {
            b'\\' if !raw => {
                if matches!(bytes.get(self.at + 1), None | Some(b'\n' | b'\r')) {
                    return None;
                }
                self.at += 2;
            }
            b'"' if !raw => {
                self.frames.pop();
                self.at += 1;
            }
            b'"' => {
                let quotes = bytes[self.at..].iter().take_while(|&&b| b == b'"').count();
                if quotes >= 3 {
                    self.frames.pop();
                }
                self.at += quotes;
            }
            b'\n' | b'\r' if !raw => return None,
            b'\n' | b'\r' => {
                self.breaks += 1;
                self.at += 1;
            }
            b'$' => {
                let run = bytes[self.at..].iter().take_while(|&&b| b == b'$').count();
                self.at += run;
                if bytes.get(self.at) == Some(&b'{') {
                    self.at += 1;
                    if run >= dollars {
                        self.frames
                            .push(Frame::Code(Brace::new(Opens::Template, self.breaks)));
                    } else {
                        // Text in a multi-dollar string: without the prefix,
                        // which upstream's rewrite blanks, the `$` before
                        // `{` would start a template.
                        self.fills.push(Fill {
                            start: self.at - 2,
                            end: self.at - 1,
                            byte: b' ',
                        });
                    }
                }
            }
            _ => self.at += 1,
        }
        Some(())
    }

    fn open_brace(&mut self) -> Option<()> {
        let depth = self.depth()?;
        let brace = self.code()?;
        let entry_body = brace.entries
            && brace.parens == 0
            && matches!(
                brace.last,
                Some((Token::Word { .. } | Token::Punct(b')'), _))
            );
        let (opens, entries) = if self.waiting(depth) {
            let head = self.heads.pop()?;
            (Opens::TypeBody, head.enum_class)
        } else if entry_body {
            (Opens::TypeBody, false)
        } else {
            (Opens::Block, false)
        };
        self.token(Token::Punct(b'{'));
        self.at += 1;
        let mut brace = Brace::new(opens, self.breaks);
        brace.entries = entries;
        self.frames.push(Frame::Code(brace));
        Some(())
    }

    fn close_brace(&mut self) -> Option<()> {
        if self.frames.len() == 1 {
            // A brace closing nothing.
            return None;
        }
        let Some(Frame::Code(brace)) = self.frames.pop() else {
            return None;
        };
        let frame = self.frames.len();
        while self.heads.last().is_some_and(|head| head.depth.0 >= frame) {
            self.heads.pop();
        }
        // A type body opened on this line with a member and a blank before
        // its `}` ends that member with `;`, unless it ends in one already
        // (`;;` is an error) or in a lambda's `->`, which no member ends in:
        // the body is a lambda's after a misread head, and `{ _ ->;}` is an
        // error.
        if brace.opens == Opens::TypeBody
            && brace.breaks == self.breaks
            && matches!(
                brace.last,
                Some((token, _)) if !matches!(token, Token::Semicolon | Token::Arrow)
            )
            && matches!(self.bytes[self.at - 1], b' ' | b'\t')
        {
            self.fills.push(Fill {
                start: self.at - 1,
                end: self.at,
                byte: b';',
            });
        }
        self.at += 1;
        if brace.opens != Opens::Template {
            self.token(Token::Punct(b'}'));
        }
        Some(())
    }

    /// A character literal at `at`: its quote, one character or escape, and
    /// the closing quote, on one line.
    fn char_literal(&mut self) -> Option<()> {
        let bytes = self.bytes;
        let mut at = self.at + 1;
        match bytes.get(at)? {
            b'\\' if !matches!(bytes.get(at + 1)?, b'\n' | b'\r') => at += 2,
            b'\n' | b'\r' | b'\\' => return None,
            _ => at += 1,
        }
        loop {
            match bytes.get(at)? {
                b'\'' => break,
                b'\n' | b'\r' => return None,
                _ => at += 1,
            }
        }
        self.at = at + 1;
        Some(())
    }

    /// A block comment at `at`, nested ones inside it.
    fn block_comment(&mut self) -> Option<()> {
        let bytes = self.bytes;
        let mut depth = 0usize;
        loop {
            let rest = &bytes[self.at..];
            if rest.starts_with(b"/*") {
                depth += 1;
                self.at += 2;
            } else if rest.starts_with(b"*/") {
                depth -= 1;
                self.at += 2;
                if depth == 0 {
                    return Some(());
                }
            } else {
                if matches!(rest.first()?, b'\n' | b'\r') {
                    self.breaks += 1;
                }
                self.at += 1;
            }
        }
    }
}

/// A byte of a Kotlin name or number: ASCII alphanumeric, `_`, or part of a
/// character outside ASCII.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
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
        assert_eq!(KOTLIN_SPEC.name_field(), "name");
        assert_eq!(KOTLIN_SPEC.body_field(), "function_body");
        assert_eq!(KOTLIN_SPEC.params_field(), "function_value_parameters");
        assert_eq!(KOTLIN_SPEC.return_field(), "type");
    }

    #[test]
    fn nullable_return_and_missing_return() {
        let src = "class C {\n  fun a(): Widget? = null\n  fun b() {}\n}\n";
        let tree = parse(src);
        let mut fns = Vec::new();
        fn walk<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
            if n.kind() == "function_declaration" {
                out.push(n);
            }
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i as u32) {
                    walk(c, out);
                }
            }
        }
        walk(tree.root_node(), &mut fns);
        assert_eq!(
            KOTLIN_SPEC.get_return_type(fns[0], src).as_deref(),
            Some("Widget")
        );
        assert!(KOTLIN_SPEC.get_return_type(fns[1], src).is_none());
    }

    #[test]
    fn direct_kotlin_signatures_are_exact() {
        let cases = [
            (
                "fun greet(name: String, times: Int = 1): String = name",
                "(name: String, times: Int = 1): String",
            ),
            ("fun inferred(flag: Boolean) = flag", "(flag: Boolean)"),
            ("fun <T> identity(value: T): T = value", "(value: T): T"),
            (
                "fun factory(): (Int) -> String = TODO()",
                "(): (Int) -> String",
            ),
            (
                "fun String.decorate(prefix: String): String = prefix + this",
                "(prefix: String): String",
            ),
        ];

        for (src, expected) in cases {
            let tree = parse(src);
            let function = first_of_kind(tree.root_node(), "function_declaration").unwrap();
            assert_eq!(
                KOTLIN_SPEC.get_signature(function, src).as_deref(),
                Some(expected),
                "source: {src}"
            );
        }
    }

    #[test]
    fn extracted_kotlin_signatures_preserve_scope_and_shape() {
        let src = r#"fun greet(name: String, times: Int = 1): String = name
fun inferred(flag: Boolean) = flag
fun <T> identity(value: T): T = value

class Processor(val id: Int) {
    fun factory(): (Int) -> String = TODO()
    val mapper = { value: Int -> value.toString() }
}

val topLevelMapper = { value: Int -> value + 1 }
fun String.decorate(prefix: String): String = prefix + this
"#;

        let result = crate::extract_source("signatures.kt", src, Some(Language::Kotlin));
        assert!(result.errors.is_empty(), "{:?}", result.errors);

        let processor = result
            .nodes
            .iter()
            .find(|node| node.kind == NodeKind::Class && node.name == "Processor")
            .expect("Processor class");
        assert_eq!(processor.signature, None);

        let callables = result
            .nodes
            .iter()
            .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
            .collect::<Vec<_>>();
        assert_eq!(callables.len(), 5);
        assert!(callables.iter().all(|node| node.name != "mapper"));
        assert!(callables.iter().all(|node| node.name != "topLevelMapper"));

        let expected = [
            (
                "greet",
                NodeKind::Function,
                "(name: String, times: Int = 1): String",
            ),
            ("inferred", NodeKind::Function, "(flag: Boolean)"),
            ("identity", NodeKind::Function, "(value: T): T"),
            ("factory", NodeKind::Method, "(): (Int) -> String"),
            ("decorate", NodeKind::Method, "(prefix: String): String"),
        ];
        for (name, kind, signature) in expected {
            let node = callables
                .iter()
                .find(|node| node.name == name)
                .unwrap_or_else(|| panic!("missing callable {name}"));
            assert_eq!(node.kind, kind, "callable {name}");
            assert_eq!(
                node.signature.as_deref(),
                Some(signature),
                "callable {name}"
            );
        }
    }

    /// A signature is the text as written: a multi-dollar string's prefix and
    /// literal `$`, and the `;` that ends a one-line object expression's
    /// body, which the pre-parse rewrites, keep their bytes in it.
    #[test]
    fn kotlin_signatures_keep_the_text_as_written() {
        let src = "package p\nfun render(t: String = $$\"Hi ${name}\"): String = t\nfun make(r: Runnable = object : Runnable { override fun run() {} }) = r\nclass C { fun m(x: String = $$\"${a}\") = x }\n";
        let result = crate::extract_source("src/p/S.kt", src, Some(Language::Kotlin));
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        for (qualified_name, signature) in [
            ("p::render", "(t: String = $$\"Hi ${name}\"): String"),
            (
                "p::make",
                "(r: Runnable = object : Runnable { override fun run() {} })",
            ),
            ("p::C::m", "(x: String = $$\"${a}\")"),
        ] {
            let node = result
                .nodes
                .iter()
                .find(|node| node.qualified_name == qualified_name)
                .unwrap_or_else(|| panic!("no {qualified_name}"));
            assert_eq!(
                node.signature.as_deref(),
                Some(signature),
                "{qualified_name}"
            );
        }
    }

    #[test]
    fn visibility_public_default_and_modifiers() {
        let src = "class C {\n  private fun a() {}\n  protected fun b() {}\n  internal fun c() {}\n  fun d() {}\n}\n";
        let tree = parse(src);
        let mut fns = Vec::new();
        fn walk<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
            if n.kind() == "function_declaration" {
                out.push(n);
            }
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i as u32) {
                    walk(c, out);
                }
            }
        }
        walk(tree.root_node(), &mut fns);
        assert_eq!(
            KOTLIN_SPEC.get_visibility(fns[0]).as_deref(),
            Some("private")
        );
        assert_eq!(
            KOTLIN_SPEC.get_visibility(fns[1]).as_deref(),
            Some("protected")
        );
        assert_eq!(
            KOTLIN_SPEC.get_visibility(fns[2]).as_deref(),
            Some("internal")
        );
        assert_eq!(
            KOTLIN_SPEC.get_visibility(fns[3]).as_deref(),
            Some("public")
        );
    }

    #[test]
    fn qualified_import_produces_module() {
        let src = "import com.example.util.Helper\n";
        let tree = parse(src);
        let import = first_of_kind(tree.root_node(), "import").unwrap();
        let info = KOTLIN_SPEC.extract_import(import, src).unwrap();
        assert!(info.module_name.contains("Helper") || !info.module_name.is_empty());
    }

    /// Upstream #2182's fixture: a `when` guard and a multi-dollar string
    /// are rewritten with every offset intact, and the result parses; the
    /// grammar's own `..<` and nullable function-type receiver stay.
    #[test]
    fn newer_syntax_is_rewritten_with_every_offset_intact() {
        let src = "package app\n\nclass Dialect(private val mode: Int) {\n    fun sql(value: Any?): String = when (value) {\n        is String if mode == 2 -> \"text\"\n        is Int if (\n            mode > 0\n        ) -> \"int\"\n        is Long -> if (mode == 1) \"long\" else \"big\"\n        else -> \"other\"\n    }\n\n    fun ranges(n: Int) {\n        for (i in 0..<n) println(i)\n    }\n\n    fun path(team: String) = $$\"?(@.user.team == $team)\"\n\n    fun adjust(body: Op<Boolean>?.() -> Op<Boolean>): Dialect = this\n\n    fun after(): Int = 1\n}\n\nclass Op<T>\n";
        assert!(parse(src).root_node().has_error());
        let out = rewrite_newer_kotlin_syntax(src);
        assert_eq!(out.len(), src.len());
        assert!(out.contains("is String,   mode == 2 ->"));
        assert!(out.contains("is Int,   (\n"));
        assert!(out.contains("is Long -> if (mode == 1)"));
        assert!(out.contains("0..<n"));
        assert!(out.contains("=   \"?(@.user.team == $team)\""));
        assert!(out.contains("Op<Boolean>?.() -> Op<Boolean>"));
        assert!(!parse(&out).root_node().has_error());
    }

    #[test]
    fn when_guards_follow_upstreams_pattern() {
        let rewrite = |src: &str| rewrite_newer_kotlin_syntax(src);
        // `!is`, `in`, a type argument and a closing bracket end a condition.
        assert_eq!(
            rewrite("  !in 1..3 if ok -> 1\n  is Map<*, *> if (x) -> 2\n  is A? if y -> 3\n"),
            "  !in 1..3,   ok -> 1\n  is Map<*, *>,   (x) -> 2\n  is A?,   y -> 3\n"
        );
        // Not a guard: `if` after `->`, not at a line's condition, not
        // followed by a blank or `(`, not after a blank.
        for src in [
            "  is Long -> if (a) 1 else 2\n",
            "  x is Long if (a) -> 1\n",
            "  is Long ifx -> 1\n",
            "  is Long iff (a) -> 1\n",
            "  isLong if (a) -> 1\n",
            "  is Long,if (a) -> 1\n",
        ] {
            assert_eq!(rewrite(src), src);
        }
        // The first ` if` on the line is the guard's.
        assert_eq!(
            rewrite("  is A if b if c -> 1\n"),
            "  is A,   b if c -> 1\n"
        );
        // A tab gap counts, but only in a file with a ` if` somewhere.
        assert_eq!(rewrite("  is A\tif b -> 1\n"), "  is A\tif b -> 1\n");
        assert_eq!(
            rewrite("  is A\tif b -> 1\n  // if\n"),
            "  is A,   b -> 1\n  // if\n"
        );
        // CRLF lines and a guard on the line after a lone carriage return.
        assert_eq!(
            rewrite("  is A if b -> 1\r\n  is B if c -> 2\r  is C if d -> 3"),
            "  is A,   b -> 1\r\n  is B,   c -> 2\r  is C,   d -> 3"
        );
        // Non-ASCII text survives.
        assert_eq!(rewrite("  is Ä if é -> \"ü\"\n"), "  is Ä if é -> \"ü\"\n");
        assert_eq!(
            rewrite("  is Aä if é -> \"ü\"\n"),
            "  is Aä if é -> \"ü\"\n"
        );
        assert_eq!(rewrite("  is A if é -> \"ü\"\n"), "  is A,   é -> \"ü\"\n");
    }

    /// A `when` guard's condition ends at its line's end, at any terminator a
    /// line starts after (`\n`, `\r`, U+2028, U+2029), so the guard search
    /// reads each line of a text broken only by `\r` once, not on to the
    /// text's end: many such lines, half of them no guard, come back at
    /// once with each guard rewritten.
    #[test]
    fn a_when_guards_condition_ends_at_its_lines_end() {
        for src in [
            "  is A x\r y if b -> 1\n",
            "  is A x\u{2028} y if b -> 1\n",
            "  is A x\u{2029} y if b -> 1\n",
        ] {
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
        }
        let lines = 100_000;
        let src = format!(
            "{}{}",
            "  is A if b -> 1\r".repeat(lines),
            "  is B x\r".repeat(lines)
        );
        let out = rewrite_newer_kotlin_syntax(&src);
        assert_eq!(replaced_offsets(&src, &out).len(), 3 * lines);
        assert!(out.starts_with("  is A,   b -> 1\r  is A,   b -> 1\r"));
    }

    #[test]
    fn multi_dollar_prefixes_follow_upstreams_pattern() {
        let rewrite = |src: &str| rewrite_newer_kotlin_syntax(src);
        assert_eq!(rewrite("val a = $$\"x $y\""), "val a =   \"x $y\"");
        assert_eq!(rewrite("val a = $$$\"x\""), "val a =    \"x\"");
        assert_eq!(rewrite("f($$\"x\")"), "f(  \"x\")");
        // After a word character, a `$` or a quote, or not before a quote.
        for src in ["x$$\"y\"", "\"$$\"", "a $$ b", "a $\"b\""] {
            assert_eq!(rewrite(src), src);
        }
        // Upstream blanks a run closing a plain string, too.
        assert_eq!(rewrite("\"cost $$\""), "\"cost   \"");
    }

    /// `out` is `src` with ASCII bytes replaced by other ASCII bytes, never
    /// a line break, so every byte offset, line and UTF-16 column of `src`
    /// is `out`'s; the replaced offsets, in order.
    fn replaced_offsets(src: &str, out: &str) -> Vec<usize> {
        assert_eq!(out.len(), src.len(), "{src:?}\n{out:?}");
        assert_eq!(
            out.encode_utf16().count(),
            src.encode_utf16().count(),
            "{src:?}\n{out:?}"
        );
        let mut offsets = Vec::new();
        for (at, (was, now)) in src.bytes().zip(out.bytes()).enumerate() {
            if was != now {
                assert!(
                    was.is_ascii()
                        && now.is_ascii()
                        && !matches!(was, b'\n' | b'\r')
                        && !matches!(now, b'\n' | b'\r'),
                    "byte {at} of {src:?}: {was:#04x} became {now:#04x}"
                );
                offsets.push(at);
            }
        }
        offsets
    }

    fn has_parse_error(src: &str) -> bool {
        parse(src).root_node().has_error()
    }

    /// One-line type bodies: kotlin-ng 1.1.0 wants a separator after a type
    /// body's last member, and a body written on one line has none; two
    /// such bodies in a row lose both types. The blank before the body's
    /// `}` becomes `;`, every offset intact: a class, interface, object,
    /// enum class, companion object and object expression body, nested
    /// ones, a tab and a body after non-ASCII text.
    #[test]
    fn one_line_type_bodies_are_rewritten_with_every_offset_intact() {
        let src = "package p\n\nclass Ledger { fun post() {} }\ninterface Feed { fun refresh() }\nobject Registry { val all = 1 }\nenum class Mode { ON, OFF; fun next(): Mode = this }\nclass Host {\n    companion object { const val X = 1 }\n    val job = object : Runnable { override fun run() {} }\n    fun wire() = listen(object : Listener { override fun on() {} })\n}\nclass Outer { class Inner { fun f() {} } }\nclass Tabbed {\tfun t() {}\t}\nclass Text { val s = \"\u{fc}\" }\n";
        assert!(has_parse_error(src));
        let out = rewrite_newer_kotlin_syntax(src);
        assert_eq!(
            out,
            "package p\n\nclass Ledger { fun post() {};}\ninterface Feed { fun refresh();}\nobject Registry { val all = 1;}\nenum class Mode { ON, OFF; fun next(): Mode = this;}\nclass Host {\n    companion object { const val X = 1;}\n    val job = object : Runnable { override fun run() {};}\n    fun wire() = listen(object : Listener { override fun on() {};})\n}\nclass Outer { class Inner { fun f() {};};}\nclass Tabbed {\tfun t() {};}\nclass Text { val s = \"\u{fc}\";}\n"
        );
        let offsets = replaced_offsets(src, &out);
        assert_eq!(offsets.len(), 11, "{offsets:?}");
        for at in offsets {
            assert!(matches!(src.as_bytes()[at], b' ' | b'\t'), "{at}");
            assert_eq!(out.as_bytes()[at], b';');
            assert_eq!(src.as_bytes()[at + 1], b'}');
        }
        assert!(
            !has_parse_error(&out),
            "{}",
            parse(&out).root_node().to_sexp()
        );
    }

    /// The one-line rewrite reads a type body's own braces only: a lambda,
    /// a block and a function body stay, as do a script's call after a
    /// class with no body, a class literal's lambda, a body with no blank
    /// before its `}`, an empty or comment-only body, one that already ends
    /// in `;`, one over several lines, and text in strings and comments. A
    /// `}` in a string, character, raw string, backticked name or nested
    /// comment of the body does not close it.
    #[test]
    fn one_line_rewrite_reads_only_a_type_bodys_own_braces() {
        for src in [
            "fun f() { g() }\nval x = run { g() }\nfun h() = items.map { it.size }\nval w = when (x) { 1 -> a else -> b }\n",
            "class A\nfoo { g() }\nclass B : C()\nbar { h() }\ninterface I : J<K>\nbaz { i() }\n",
            // A declaration after a modifier that could go on a head.
            "class A\nprivate fun f() { g() }\nclass B\ninternal val v = run { h() }\n",
            "val k = foo(Bar::class) { g() }\nval j = Bar::class.java.let { it }\n",
            "class A {fun a() {}}\nclass B {}\nclass C { }\nclass D { /* note */ }\nclass E { fun e() {}; }\nclass F { fun f() {} /* c */; }\n",
            "class A {\n    fun a() {} }\nclass B { fun b() {}\n}\nclass C { fun c() {}\r\n}\n",
            "val s = \"class A { fun a() {} }\"\nval r = \"\"\"class B { fun b() {} }\"\"\"\n// class C { fun c() {} }\n/* class D { fun d() {} } */\nval t = \"${\"class E { fun e() {} }\"}\"\nval u = '{'\n",
        ] {
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
        }
        let src = "class A { val s = \"} \"; val c = '}'; val e = '\\''; val r = \"\"\" } \"\"\"; fun `x }`() {} /* /* } */ } */ }\n";
        let out = rewrite_newer_kotlin_syntax(src);
        assert_eq!(
            out,
            "class A { val s = \"} \"; val c = '}'; val e = '\\''; val r = \"\"\" } \"\"\"; fun `x }`() {} /* /* } */ } */;}\n"
        );
        assert_eq!(replaced_offsets(src, &out).len(), 1);
        // A class header over several lines still opens its body.
        let src = "class A(\n    val a: Int,\n) : B(),\n    C { fun a() {} }\nclass D<T>\n    where T : E { fun d() {} }\nclass F : G by g { fun f() {} }\n";
        assert_eq!(
            rewrite_newer_kotlin_syntax(src),
            "class A(\n    val a: Int,\n) : B(),\n    C { fun a() {};}\nclass D<T>\n    where T : E { fun d() {};}\nclass F : G by g { fun f() {};}\n"
        );
    }

    /// A type with no body, then a statement the reader could take for the
    /// rest of its head: a line that starts with `(`, a string, a character,
    /// a backticked name or a prefix `!`, `-` or `+` starts a new statement,
    /// as a line that starts with a name does, and a body whose last token is
    /// a lambda's `->` is no type body (`{ _ ->;}` does not parse). Each text
    /// parses as written and keeps its bytes and its declarations; a line
    /// that goes on with a head that could not end there still opens the
    /// type's body.
    #[test]
    fn a_statement_after_a_bodyless_type_keeps_its_bytes() {
        for (path, src) in [
            (
                "src/p/Rows.kt",
                "package p\n\nfun main() {\n    data class Row(val a: Int)\n    (1..3).forEach { _ -> }\n    helper()\n}\n\nfun helper() {}\n",
            ),
            (
                "src/p/Local.kt",
                "package p\n\nfun main() {\n    class Local\n    \"x\".let { _ -> }\n    helper()\n}\n\nfun helper() {}\n",
            ),
        ] {
            assert!(!has_parse_error(src), "{src:?}");
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
            let result = crate::extract_source(path, src, Some(Language::Kotlin));
            assert!(result.errors.is_empty(), "{path}: {:?}", result.errors);
            for name in ["p::main", "p::helper"] {
                assert!(
                    result
                        .nodes
                        .iter()
                        .any(|node| node.kind == NodeKind::Function && node.qualified_name == name),
                    "{path}: no {name}"
                );
            }
            let calls = refs_from(&result, "main");
            assert!(
                calls.iter().any(|call| call == "calls helper"),
                "{path}: {calls:?}"
            );
        }
        for src in [
            "class A\n(f).let { _ -> }\n",
            "class A\n(1..3).forEach { x -> g(x) }\nclass B\n\"x\".let { g(it) }\nclass C\n'c'.let { g(it) }\nclass D\n`f`(1) { g(it) }\nclass E\n!x.let { g(it) }\nclass F\n-x.let { g(it) }\nclass G\n+x.let { g(it) }\nclass H\n$$\"x\".let { g(it) }\n",
            "fun main() {\n    class Local : Runnable by\n        r { _ -> }\n}\n",
        ] {
            assert!(!has_parse_error(src), "{src:?}");
            // Only upstream's multi-dollar prefix is blanked.
            assert_eq!(
                rewrite_newer_kotlin_syntax(src),
                src.replace("$$\"x\"", "  \"x\""),
                "{src:?}"
            );
        }
        let src = "class A :\n    (Int) -> Unit { override fun invoke(x: Int) {} }\nclass B\n    @Inject constructor(x: Int) { fun b() {} }\n";
        assert_eq!(
            rewrite_newer_kotlin_syntax(src),
            "class A :\n    (Int) -> Unit { override fun invoke(x: Int) {};}\nclass B\n    @Inject constructor(x: Int) { fun b() {};}\n"
        );
    }

    /// An enum entry's own body, `PLUS { override fun apply(a: Int) = a }`, is
    /// a class body too: before the enum's first `;`, a `{` after an entry's
    /// name or arguments opens one, and one opened and closed on one line
    /// ends its last member with `;`. Without it two such entries in a row
    /// lose the enum and every declaration after it. Every offset intact; a
    /// lambda in an entry's arguments and a function body after the enum's
    /// `;` keep their bytes, and the text extracts what it does with every
    /// `;` written.
    #[test]
    fn one_line_enum_entry_bodies_are_rewritten_with_every_offset_intact() {
        let src = "package p\nenum class Op {\n    PLUS { override fun apply(a: Int) = a },\n    MINUS { override fun apply(a: Int) = -a };\n    abstract fun apply(a: Int): Int\n}\nenum class E { A { fun f() = 1 }, B { fun f() = 2 } }\nenum class F { C, D }\nenum class Sign(val s: String) {\n    @Deprecated(\"x\") PLUS(\"+\") { override fun show() = s }, MINUS(run { \"-\" }) { override fun show() = s };\n    open fun show() = s\n    fun twice() { show() }\n}\nclass After { fun keep() {} }\n";
        let terminated = "package p\nenum class Op {\n    PLUS { override fun apply(a: Int) = a;},\n    MINUS { override fun apply(a: Int) = -a;};\n    abstract fun apply(a: Int): Int\n}\nenum class E { A { fun f() = 1;}, B { fun f() = 2;};}\nenum class F { C, D;}\nenum class Sign(val s: String) {\n    @Deprecated(\"x\") PLUS(\"+\") { override fun show() = s;}, MINUS(run { \"-\" }) { override fun show() = s;};\n    open fun show() = s\n    fun twice() { show() }\n}\nclass After { fun keep() {};}\n";
        assert!(has_parse_error(src));
        assert!(!has_parse_error(terminated));
        let out = rewrite_newer_kotlin_syntax(src);
        assert_eq!(out, terminated);
        let offsets = replaced_offsets(src, &out);
        assert_eq!(offsets.len(), 9, "{offsets:?}");
        for at in offsets {
            assert_eq!(src.as_bytes()[at], b' ', "{at}");
            assert_eq!(src.as_bytes()[at + 1], b'}', "{at}");
        }
        let rows = |src: &str| {
            let result = crate::extract_source("src/p/Op.kt", src, Some(Language::Kotlin));
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let mut rows: Vec<String> = result
                .nodes
                .iter()
                .map(|node| {
                    format!(
                        "{} {} {}:{}-{} {}",
                        node.kind.as_str(),
                        node.qualified_name,
                        node.start_line,
                        node.start_column,
                        node.end_line,
                        node.id
                    )
                })
                .collect();
            rows.sort();
            rows
        };
        let got = rows(src);
        assert_eq!(got, rows(terminated));
        for qualified_name in [
            "p::Op",
            "p::Op::PLUS::apply",
            "p::Op::MINUS::apply",
            "p::Op::apply",
            "p::E::A::f",
            "p::E::B::f",
            "p::F::D",
            "p::Sign::PLUS::show",
            "p::Sign::MINUS::show",
            "p::Sign::twice",
            "p::After::keep",
        ] {
            assert!(
                got.iter()
                    .any(|row| row.split(' ').nth(1) == Some(qualified_name)),
                "no {qualified_name} in {got:#?}"
            );
        }
        // Text that is not an enum's entries keeps its bytes: an `init` block
        // after the enum's `;`, a member before it, a brace where an entry's
        // name should be.
        for src in [
            "enum class E {\n    A, B;\n    init { g() }\n}\n",
            "enum class E { A, B\n    fun f() { g() }\n}\n",
            "enum class E {\n    A, { g() }\n}\n",
        ] {
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
        }
    }

    /// Upstream `kotlin-backing-field.test.ts`'s source: an explicit backing
    /// field (Kotlin 2.x) under a property with no initializer.
    const KOTLIN_BACKING_FIELDS: &str = "package app\n\nclass StatsViewModel : ViewModel() {\n    val state: StateFlow<State>\n        field = MutableStateFlow(State())\n\n    val refreshing: StateFlow<Boolean>\n        field: MutableStateFlow<Boolean> = MutableStateFlow(loading())\n\n    fun loading(): Boolean = false\n}\n\nclass State\n";

    /// kotlin-ng 1.1.0 reads no explicit backing field and loses the class
    /// around one. `field`, and a type written after it, become blanks, so
    /// `= …` is the property's initializer; every offset intact.
    #[test]
    fn backing_fields_are_rewritten_with_every_offset_intact() {
        let src = KOTLIN_BACKING_FIELDS;
        assert!(has_parse_error(src));
        let out = rewrite_newer_kotlin_syntax(src);
        let expected = src
            .replace(
                "        field = MutableStateFlow(State())",
                "              = MutableStateFlow(State())",
            )
            .replace(
                "field: MutableStateFlow<Boolean> = ",
                &format!("{}= ", " ".repeat(33)),
            );
        assert_eq!(out, expected);
        assert_eq!(replaced_offsets(src, &out).len(), 5 + 31);
        assert!(
            !has_parse_error(&out),
            "{}",
            parse(&out).root_node().to_sexp()
        );
        // Only a line of a type body that starts with `field` and goes on
        // with `=` or an ASCII type: not a setter's or function's
        // assignment, a property named `field`, a getter reading it, a
        // script's statement, a type that is not ASCII, a comparison or an
        // enum entry.
        for src in [
            "class A {\n    var x: Int = 0\n        set(value) {\n            field = value\n        }\n    val field = 1\n    val y: Int\n        get() = field\n}\n",
            "fun f() {\n    field = 2\n}\nfield = 3\n",
            "class B {\n    val z: Any\n        field: Gr\u{f6}\u{df}e = Gr\u{f6}\u{df}e()\n}\nclass C {\n    val w: Int\n        field == 1\n}\nenum class E {\n    field,\n    other\n}\n",
        ] {
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
        }
    }

    /// In a multi-dollar string (Kotlin 2.1) a template starts with as many
    /// `$` as its prefix; fewer are text. Upstream's prefix blanking alone
    /// made a literal `${…}` a template again, which kotlin-ng 1.1.0 cannot
    /// read, and the class around it was lost (upstream
    /// `kotlin-newer-syntax.test.ts`'s Config). The `$` before a literal
    /// `{` becomes a blank, every offset intact; real templates, plain
    /// strings and comments stay.
    #[test]
    fn multi_dollar_literal_template_starts_are_neutralized_with_every_offset_intact() {
        let src = "package app\n\nclass Config {\n    @Value($$\"${spring.exposed.show-sql:false}\")\n    var showSql: Boolean = false\n\n    fun after(): Int = 1\n}\n";
        assert!(has_parse_error(src));
        let out = rewrite_newer_kotlin_syntax(src);
        assert_eq!(
            out,
            "package app\n\nclass Config {\n    @Value(  \" {spring.exposed.show-sql:false}\")\n    var showSql: Boolean = false\n\n    fun after(): Int = 1\n}\n"
        );
        assert_eq!(replaced_offsets(src, &out).len(), 3);
        assert!(!has_parse_error(&out));
        let rewrite = |src: &str| rewrite_newer_kotlin_syntax(src);
        for (src, want) in [
            (
                "val a = $$\"a $${g(x)} ${lit} $x\"\n",
                "val a =   \"a $${g(x)}  {lit} $x\"\n",
            ),
            (
                "val b = $$$\"${a} $${b} $$${c()}\"\n",
                "val b =    \" {a} $ {b} $$${c()}\"\n",
            ),
            (
                "val r = $$\"\"\"${a}\n$${b()}\"\"\"\n",
                "val r =   \"\"\" {a}\n$${b()}\"\"\"\n",
            ),
            ("val e = $$\"\\$${a}\"\n", "val e =   \"\\$ {a}\"\n"),
            (
                "val n = $$\"$${f(\"${x}\")}\"\n",
                "val n =   \"$${f(\"${x}\")}\"\n",
            ),
            ("val p = \"${a} $b\"\n", "val p = \"${a} $b\"\n"),
            ("// $$\"${x}\"\n", "//   \"${x}\"\n"),
        ] {
            let out = rewrite(src);
            assert_eq!(out, want, "{src:?}");
            replaced_offsets(src, &out);
        }
    }

    /// A text the rewrite cannot read to its end, a string or comment left
    /// open or a brace closing nothing, gets none of the three rewrites
    /// (only upstream's): positions read past such a point are not trusted.
    #[test]
    fn a_text_that_does_not_read_to_its_end_keeps_its_bytes() {
        for src in [
            "class A { fun a() {} }\nval s = \"open\n",
            "class A { fun a() {} }\n/* open\n",
            "}\nclass A { fun a() {} }\n",
            "class A { fun a() {} }\nclass B {\n",
            "class A {\n    val s: S\n        field = s()\n}\nval t = \"${x\n",
        ] {
            assert_eq!(rewrite_newer_kotlin_syntax(src), src, "{src:?}");
        }
    }

    /// The rewrites read each byte once and nest without recursion: deep
    /// nesting, many one-line bodies, a long run of dollars and many
    /// backing fields come back at once, every offset intact.
    #[test]
    fn the_rewrites_read_constructed_inputs_in_one_pass() {
        let deep = format!(
            "class A {{ {}{}}}\n",
            "run { ".repeat(100_000),
            "} ".repeat(100_000)
        );
        let wide = "class A { fun a() {} }\n".repeat(50_000);
        let dollars = format!(
            "val a = {}\"{}\"\n",
            "$".repeat(100_000),
            "${x} ".repeat(50_000)
        );
        let fields = format!(
            "class A {{\n{}}}\n",
            "    val s: S\n        field = s()\n".repeat(50_000)
        );
        for (src, edits) in [
            (deep, 1),
            (wide, 50_000),
            (dollars, 100_000 + 50_000),
            (fields, 5 * 50_000),
        ] {
            let out = rewrite_newer_kotlin_syntax(&src);
            assert_eq!(replaced_offsets(&src, &out).len(), edits);
        }
    }

    /// One-line shapes seen to lose their types (labels x1–x8, y1–y8, w1–w8):
    /// each extracts the nodes its text with `;` before every one-line
    /// body's `}` extracts, which kotlin-ng reads whole, and keeps its types.
    #[test]
    fn one_line_type_bodies_keep_their_types_in_ds_shapes() {
        let shapes: &[(&str, &str, &str, &[&str])] = &[
            (
                "x1",
                "package p\nclass Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\nabstract class BaseScreen(protected val source: Feed) : java.io.Serializable {\n    protected lateinit var model: Ledger\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                "package p\nclass Ledger { fun post() {};}\nclass Feed { fun refresh() {};}\nabstract class BaseScreen(protected val source: Feed) : java.io.Serializable {\n    protected lateinit var model: Ledger\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                    "p::BaseScreen",
                    "p::MidScreen",
                ],
            ),
            (
                "x2",
                "package p\nclass Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\nabstract class BaseScreen(protected val source: Feed) : Serializable {\n    protected lateinit var model: Ledger\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                "package p\nclass Ledger { fun post() {};}\nclass Feed { fun refresh() {};}\nabstract class BaseScreen(protected val source: Feed) : Serializable {\n    protected lateinit var model: Ledger\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                &["p::Ledger", "p::Feed", "p::BaseScreen", "p::MidScreen"],
            ),
            (
                "x3",
                "package p\nclass Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\nabstract class BaseScreen(protected val source: Feed) : java.io.Serializable {\n    protected var model: Ledger? = null\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                "package p\nclass Ledger { fun post() {};}\nclass Feed { fun refresh() {};}\nabstract class BaseScreen(protected val source: Feed) : java.io.Serializable {\n    protected var model: Ledger? = null\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n",
                &["p::Ledger", "p::Feed", "p::BaseScreen", "p::MidScreen"],
            ),
            (
                "x4",
                "package p\nclass Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\n",
                "package p\nclass Ledger { fun post() {};}\nclass Feed { fun refresh() {};}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "x5",
                "package p\nenum class Mode { ON, OFF; fun next(): Mode = this }\nclass Wheel { fun next(): Int = 0 }\n",
                "package p\nenum class Mode { ON, OFF; fun next(): Mode = this;}\nclass Wheel { fun next(): Int = 0;}\n",
                &["p::Mode", "p::Mode::next", "p::Wheel", "p::Wheel::next"],
            ),
            (
                "x6",
                "package p\nclass Other { fun flush() {}; fun seal() {}; fun shift() {} }\nclass Owner { fun go() {} }\n",
                "package p\nclass Other { fun flush() {}; fun seal() {}; fun shift() {};}\nclass Owner { fun go() {};}\n",
                &[
                    "p::Other",
                    "p::Other::flush",
                    "p::Other::seal",
                    "p::Other::shift",
                    "p::Owner",
                    "p::Owner::go",
                ],
            ),
            (
                "x7",
                "package p\nclass Ledger { fun post() {} }\n",
                "package p\nclass Ledger { fun post() {};}\n",
                &["p::Ledger", "p::Ledger::post"],
            ),
            (
                "x8",
                "package p\nclass Ledger {\n    fun post() {}\n}\nclass Feed {\n    fun refresh() {}\n}\n",
                "package p\nclass Ledger {\n    fun post() {}\n}\nclass Feed {\n    fun refresh() {}\n}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y1",
                "package p\nclass Ledger { fun post() {} }\n\nclass Feed { fun refresh() {} }\n",
                "package p\nclass Ledger { fun post() {};}\n\nclass Feed { fun refresh() {};}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y2",
                "package p\nclass Ledger { fun post() = 1 }\nclass Feed { fun refresh() = 2 }\n",
                "package p\nclass Ledger { fun post() = 1;}\nclass Feed { fun refresh() = 2;}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y3",
                "class Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\n",
                "class Ledger { fun post() {};}\nclass Feed { fun refresh() {};}\n",
                &["Ledger", "Ledger::post", "Feed", "Feed::refresh"],
            ),
            (
                "y4",
                "package p\nclass Ledger { fun post() {} }\nclass Feed {\n    fun refresh() {}\n}\n",
                "package p\nclass Ledger { fun post() {};}\nclass Feed {\n    fun refresh() {}\n}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y5",
                "package p\nclass Ledger {\n    fun post() {}\n}\nclass Feed { fun refresh() {} }\n",
                "package p\nclass Ledger {\n    fun post() {}\n}\nclass Feed { fun refresh() {};}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y6",
                "package p\nclass Cache { fun post() {}; fun refresh() {}; fun twist() {}; fun open() {} }\nclass Knob { fun twist() {} }\nclass Sink { fun drainAll() {} }\n",
                "package p\nclass Cache { fun post() {}; fun refresh() {}; fun twist() {}; fun open() {};}\nclass Knob { fun twist() {};}\nclass Sink { fun drainAll() {};}\n",
                &[
                    "p::Cache",
                    "p::Cache::open",
                    "p::Knob",
                    "p::Knob::twist",
                    "p::Sink",
                    "p::Sink::drainAll",
                ],
            ),
            (
                "y7",
                "package p\nclass Ledger { fun post() { } }\nclass Feed { fun refresh() { } }\n",
                "package p\nclass Ledger { fun post() { };}\nclass Feed { fun refresh() { };}\n",
                &[
                    "p::Ledger",
                    "p::Ledger::post",
                    "p::Feed",
                    "p::Feed::refresh",
                ],
            ),
            (
                "y8",
                "package p\nclass A { fun a() {} }\nclass B { fun b() {} }\nclass C { fun c() {} }\n",
                "package p\nclass A { fun a() {};}\nclass B { fun b() {};}\nclass C { fun c() {};}\n",
                &["p::A", "p::A::a", "p::B", "p::B::b", "p::C", "p::C::c"],
            ),
            (
                "w1",
                "package p\nclass A {}\nclass B {}\n",
                "package p\nclass A {}\nclass B {}\n",
                &["p::A", "p::B"],
            ),
            (
                "w2",
                "package p\nclass A { val x = 1 }\nclass B { val y = 2 }\n",
                "package p\nclass A { val x = 1;}\nclass B { val y = 2;}\n",
                &["p::A", "p::A::x", "p::B", "p::B::y"],
            ),
            (
                "w3",
                "package p\nclass A { fun a() = 1 }\nclass B { val y = 2 }\n",
                "package p\nclass A { fun a() = 1;}\nclass B { val y = 2;}\n",
                &["p::A", "p::A::a", "p::B", "p::B::y"],
            ),
            (
                "w4",
                "package p\nclass A { val x = 1 }\nclass B { fun b() = 2 }\n",
                "package p\nclass A { val x = 1;}\nclass B { fun b() = 2;}\n",
                &["p::A", "p::A::x", "p::B", "p::B::b"],
            ),
            (
                "w5",
                "package p\ninterface A { fun a() }\ninterface B { fun b() }\n",
                "package p\ninterface A { fun a();}\ninterface B { fun b();}\n",
                &["p::A", "p::A::a", "p::B", "p::B::b"],
            ),
            (
                "w6",
                "package p\nobject A { fun a() = 1 }\nobject B { fun b() = 2 }\n",
                "package p\nobject A { fun a() = 1;}\nobject B { fun b() = 2;}\n",
                &["p::A", "p::A::a", "p::B", "p::B::b"],
            ),
            (
                "w7",
                "package p\nclass A { fun a() = 1 }\nfun top() = 2\n",
                "package p\nclass A { fun a() = 1;}\nfun top() = 2\n",
                &["p::A", "p::A::a", "p::top"],
            ),
            (
                "w8",
                "package p\nclass A { fun a() = 1 }; class B { fun b() = 2 }\n",
                "package p\nclass A { fun a() = 1;}; class B { fun b() = 2;}\n",
                &["p::A", "p::A::a", "p::B", "p::B::b"],
            ),
        ];
        let rows = |src: &str| {
            let result = crate::extract_source("src/F.kt", src, Some(Language::Kotlin));
            assert!(result.errors.is_empty(), "{src:?}: {:?}", result.errors);
            let mut rows: Vec<String> = result
                .nodes
                .iter()
                .map(|node| {
                    format!(
                        "{} {} {}:{}-{} {}",
                        node.kind.as_str(),
                        node.qualified_name,
                        node.start_line,
                        node.start_column,
                        node.end_line,
                        node.id
                    )
                })
                .collect();
            rows.sort();
            rows
        };
        for (label, src, terminated, types) in shapes {
            assert!(!has_parse_error(terminated), "{label}: {terminated:?}");
            let got = rows(src);
            assert_eq!(got, rows(terminated), "{label}");
            for qualified_name in *types {
                assert!(
                    got.iter()
                        .any(|row| row.split(' ').nth(1) == Some(*qualified_name)),
                    "{label}: no {qualified_name} in {got:#?}"
                );
            }
        }
    }

    /// The calls of `name`'s code: `kind name` of each unresolved reference
    /// from the node named `name` (upstream `refsFrom`).
    fn refs_from(result: &codegraph_core::types::ExtractionResult, name: &str) -> Vec<String> {
        let Some(node) = result.nodes.iter().find(|node| node.name == name) else {
            return Vec::new();
        };
        result
            .unresolved_references
            .iter()
            .filter(|reference| reference.from_node_id == node.id)
            .map(|reference| {
                format!(
                    "{} {}",
                    reference.reference_kind.as_str(),
                    reference.reference_name
                )
            })
            .collect()
    }

    /// Upstream `kotlin-backing-field.test.ts` (its kernel case is N/A): an
    /// explicit backing field's initializer is the property's code, and no
    /// node is named `field`.
    #[test]
    fn upstream_kotlin_backing_field_initializer_calls_come_from_the_property() {
        let result = crate::extract_source(
            "src/StatsViewModel.kt",
            KOTLIN_BACKING_FIELDS,
            Some(Language::Kotlin),
        );
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(!has_parse_error(&rewrite_newer_kotlin_syntax(
            KOTLIN_BACKING_FIELDS
        )));
        assert!(result.nodes.iter().all(|node| node.name != "field"));
        let state = refs_from(&result, "state");
        for call in ["calls MutableStateFlow", "calls State"] {
            assert!(state.iter().any(|got| got == call), "{call}: {state:?}");
        }
        let refreshing = refs_from(&result, "refreshing");
        for call in ["calls MutableStateFlow", "calls loading"] {
            assert!(
                refreshing.iter().any(|got| got == call),
                "{call}: {refreshing:?}"
            );
        }
    }

    /// Upstream `kotlin-modifier-named-calls.test.ts`'s Gradle script: calls
    /// named after a modifier keyword in `allOpen { … }` and `noArg { … }`.
    #[test]
    fn upstream_kotlin_gradle_script_keeps_its_modifier_named_calls() {
        let src = "plugins {\n    kotlin(\"plugin.jpa\") version \"2.1.0\"\n}\n\nallOpen {\n    annotation(\"jakarta.persistence.Entity\")\n    annotation(\"jakarta.persistence.MappedSuperclass\")\n}\n\nnoArg {\n    annotation(\"jakarta.persistence.Entity\")\n}\n";
        assert!(!has_parse_error(&rewrite_newer_kotlin_syntax(src)));
        let result = crate::extract_source("build.gradle.kts", src, Some(Language::Kotlin));
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let calls: Vec<&str> = result
            .unresolved_references
            .iter()
            .filter(|reference| reference.reference_kind.as_str() == "calls")
            .map(|reference| reference.reference_name.as_str())
            .collect();
        assert_eq!(
            calls.iter().filter(|name| **name == "annotation").count(),
            3,
            "{calls:?}"
        );
        for name in ["allOpen", "noArg", "plugins"] {
            assert!(calls.contains(&name), "{name}: {calls:?}");
        }
    }

    /// Upstream `kotlin-modifier-named-calls.test.ts`'s Door: a class's own
    /// `open()` and `inline(…)` called at a statement's start. kotlin-ng
    /// 1.1.0 lexes the name as a modifier, and no rewrite of the same length
    /// makes it a call (KNOWN_DIFFS).
    #[test]
    #[ignore = "deferred: kotlin-ng 1.1.0 reads a statement-start open() or inline(…) as a modifier"]
    fn upstream_kotlin_statement_start_open_and_inline_are_calls() {
        let result = crate::extract_source("src/Door.kt", KOTLIN_DOOR, Some(Language::Kotlin));
        assert!(!has_parse_error(&rewrite_newer_kotlin_syntax(KOTLIN_DOOR)));
        let calls: Vec<&str> = result
            .unresolved_references
            .iter()
            .filter(|reference| reference.reference_kind.as_str() == "calls")
            .map(|reference| reference.reference_name.as_str())
            .collect();
        assert_eq!(
            calls.iter().filter(|name| **name == "open").count(),
            2,
            "{calls:?}"
        );
        assert!(calls.contains(&"inline"), "{calls:?}");
    }

    /// Upstream `kotlin-modifier-named-calls.test.ts`'s Door source.
    const KOTLIN_DOOR: &str = "package com.example\n\nimport com.example.support.Lock\n\nclass Door {\n    fun open() {}\n    fun close() {}\n    fun inline(x: Int): Int = x\n\n    fun reopen() {\n        open()\n    }\n\n    fun toggle(isOpen: Boolean) {\n        if (isOpen) close() else open()\n    }\n\n    fun widen(): Int {\n        inline(1)\n        return 0\n    }\n}\n";

    /// Upstream `kotlin-modifier-named-calls.test.ts`: a run of modifiers
    /// before a declaration stays modifiers.
    #[test]
    fn upstream_kotlin_modifier_runs_stay_modifiers() {
        let src = "package com.example\n\nimport com.example.support.Lock\n\nactual open class Lockable {\n    internal val lock = Lock()\n}\n\ninternal sealed interface Argument {\n    fun render(): String\n}\n\nclass Holder(\n    @JvmField @Transient internal val coroutine: Any?,\n    private vararg val tables: String\n)\n";
        assert!(!has_parse_error(&rewrite_newer_kotlin_syntax(src)));
        let result = crate::extract_source("src/Lockable.kt", src, Some(Language::Kotlin));
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let kind_of = |name: &str| {
            result
                .nodes
                .iter()
                .find(|node| node.name == name)
                .map(|node| node.kind)
        };
        assert_eq!(kind_of("Lockable"), Some(NodeKind::Class));
        assert_eq!(kind_of("lock"), Some(NodeKind::Field));
        assert_eq!(kind_of("Argument"), Some(NodeKind::Interface));
        assert_eq!(kind_of("render"), Some(NodeKind::Method));
        assert_eq!(kind_of("Holder"), Some(NodeKind::Class));
    }

    /// Upstream `kotlin-newer-syntax.test.ts`'s Config: a multi-dollar
    /// string whose `${…}` is text leaves the class around it whole. Here
    /// the text is rewritten (kotlin-ng 1.1.0 reads no multi-dollar string),
    /// not left as written.
    #[test]
    fn upstream_kotlin_multi_dollar_literal_template_keeps_the_class() {
        let src = "package app\n\nclass Config {\n    @Value($$\"${spring.exposed.show-sql:false}\")\n    var showSql: Boolean = false\n\n    fun after(): Int = 1\n}\n";
        assert!(!has_parse_error(&rewrite_newer_kotlin_syntax(src)));
        let result = crate::extract_source("src/Config.kt", src, Some(Language::Kotlin));
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            result
                .nodes
                .iter()
                .find(|node| node.name == "after")
                .map(|node| node.kind),
            Some(NodeKind::Method)
        );
    }
}
