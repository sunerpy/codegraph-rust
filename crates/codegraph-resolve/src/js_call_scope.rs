//! Where a JS/TS name is bound around a call, read from the calling file's
//! text (B-TS7).
//!
//! - [`JsScopeFile`] is the calling file with its comments and the contents
//!   of its string, template and regex literals blanked byte for byte, and
//!   its `{…}` blocks: read once per file, in time and memory linear in the
//!   file's length, and only for a file of at most [`MAX_SCOPE_FILE`] bytes
//!   that is no minified bundle (upstream `jsScopeFile`). A Vue, Svelte or
//!   Astro component keeps only its script code.
//! - [`JsScopeFile::sites`] lists where one name is bound, each binding with
//!   the stretch of code it holds through (upstream `jsBindingSites`): read
//!   once per file and name, in time linear in the file's length plus the
//!   length of each binding's body; [`JsScopeFile::rebinding_at`] finds the
//!   innermost parameter or `for` head binding of it that holds at a call
//!   (a parameter list right after a type argument list's `<` or after
//!   `extends` is none, one right after a `:` holds up to its first
//!   assigning `=`), in steps logarithmic in their number.
//! - [`parameter_list_binds`] reads a parenthesized parameter list as a
//!   balanced group, so a parameter after one typed as a function, defaulted
//!   to one or destructured is still one (upstream #2732), in time linear in
//!   the list, which it reads no further than [`MAX_LIST`] bytes.
//! - [`namespace_members`] lists what each `namespace` block at a file's
//!   top level declares directly in it (upstream #3345's `typeMemberIn`).
//! - [`module_declarations`] reads each declaration of a name and whether
//!   it binds the name for the module: at its top level, or where a
//!   CommonJS `module.exports =` statement is written (a default an export
//!   clause hands on binds only such a declaration), in a file whose braces
//!   balance as it reads them.
//!
//! The block, binding and statement-head readers answer from the calling
//! file alone: an edit of it re-extracts and re-resolves it. The namespace
//! reader answers from an imported function's file for a member call
//! written in another: sync's lane B digests each file's top-level
//! namespaces and their members (`codegraph-watch` `binding_facts.rs`), so
//! an edit that moves them re-resolves the calls through the imports of
//! the file. The declaration reader answers for an imported module's
//! default: sync's module surface digests its answers for the names the
//! default is bound to (`module_surface.rs`).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use codegraph_core::types::{Node, NodeKind};

use crate::source_facts::{LineIndex, SourceFacts};
use crate::types::{RefView, ResolutionContext};

/// The largest file read (upstream `jsScopeFile`'s 1,000,000 characters): a
/// bigger one keeps the readings the rules had before.
pub(crate) const MAX_SCOPE_FILE: usize = 1_000_000;

/// How far back a reader looks for the bracket a `)` closes, or for the
/// list a name sits in (upstream's 2,000 characters).
const MAX_BACK: usize = 2000;

/// How far a parameter list, with its return type, is read.
pub(crate) const MAX_LIST: usize = 4096;

#[cfg(test)]
thread_local! {
    /// The steps the readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only: each byte a reader looks at.
/// The tests bound the steps by the input, so work that grows faster than
/// its input fails them however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// An ASCII word character or `$` (JS `[\w$]`).
pub(crate) fn is_js_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Whether `text[at..]` starts with `name` as a whole JS identifier: no
/// `[\w$]` on either side.
pub(crate) fn is_whole_name_at(text: &str, at: usize, name: &str) -> bool {
    let bytes = text.as_bytes();
    text[at..].starts_with(name)
        && !(at > 0 && is_js_word_byte(bytes[at - 1]))
        && !bytes
            .get(at + name.len())
            .copied()
            .is_some_and(is_js_word_byte)
}

/// Whether `before` ends, past trailing whitespace, with one of `words` as a
/// whole word.
fn ends_with_word(before: &str, words: &[&str]) -> bool {
    let before = before.trim_end();
    words.iter().any(|word| {
        before
            .strip_suffix(word)
            .is_some_and(|head| !head.bytes().next_back().is_some_and(is_js_word_byte))
    })
}

/// Whether the `(` at `open` follows `if`, `while`, `for` (or `for await`),
/// `switch` or `with`: a statement's head, after which a statement starts.
pub(crate) fn is_control_head(text: &str, open: usize) -> bool {
    let before = text[..open].trim_end();
    if ends_with_word(before, &["if", "while", "for", "switch", "with"]) {
        return true;
    }
    before
        .strip_suffix("await")
        .is_some_and(|head| ends_with_word(head, &["for"]))
}

/// Skips the string literal whose quote is at `at`: the offset past its
/// closing quote, or where a one-line literal stops at a line's end.
fn skip_string(bytes: &[u8], at: usize, limit: usize) -> usize {
    let quote = bytes[at];
    let mut i = at + 1;
    while i < limit && bytes[i] != quote {
        step!(1);
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if quote != b'`' && bytes[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    (i + 1).min(limit)
}

/// The `(` of the parenthesized list `text[at]` sits in, read back over the
/// balanced groups before it (an earlier parameter's `cb: () => void` or `{
/// a, b }`): `None` when the name sits in a block, an object or an array,
/// after a statement's end, or more than [`MAX_BACK`] bytes into it
/// (upstream #2732 `enclosingOpenParen`).
pub(crate) fn enclosing_open_paren(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let floor = at.saturating_sub(MAX_BACK);
    let mut i = at;
    while i > floor {
        i -= 1;
        step!(1);
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    return (bytes[i] == b'(').then_some(i);
                }
                depth -= 1;
            }
            b';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// How a parameter list's return type may be written between its `)` and
/// the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReturnType {
    /// On the list's line, with no parenthesis, and braces only in balanced
    /// groups, so an object type is no body (upstream
    /// `jsParameterListPattern`): `withShape(…): { sorted: number[] } {`.
    OneLine,
    /// Anything but `=`, `;` and `{`, over lines (the file-wide `param` of
    /// upstream `localBindingPatterns`).
    Loose,
}

/// The TypeScript modifiers of a constructor's parameter property
/// (upstream `PARAM_MODIFIERS`).
const PARAM_MODIFIERS: [&str; 5] = ["public", "private", "protected", "readonly", "override"];

/// `segment` without its leading whitespace and parameter-property
/// modifiers.
fn strip_param_modifiers(segment: &str) -> &str {
    let mut rest = segment.trim_start();
    while let Some(after) = PARAM_MODIFIERS.iter().find_map(|modifier| {
        rest.strip_prefix(modifier)
            .filter(|after| after.starts_with(char::is_whitespace))
    }) {
        rest = after.trim_start();
    }
    rest
}

/// The offset past the group `bytes[open]` opens (`(`, `[` or `{`), its
/// string literals skipped, or `None` when it does not close within
/// [`MAX_LIST`] bytes.
fn balanced_end(bytes: &[u8], open: usize) -> Option<usize> {
    let limit = bytes.len().min(open.saturating_add(MAX_LIST));
    let mut depth = 0usize;
    let mut i = open;
    while i < limit {
        step!(1);
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'"' | b'\'' | b'`' => {
                i = skip_string(bytes, i, limit);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// What one parameter of a list names, read from its segment: its own
/// identifier (a rest parameter's included), `Some("")` for a destructured
/// one, `None` for a segment that is no parameter (an argument, `f(x)`).
fn parameter_name(segment: &str) -> Option<&str> {
    let rest = strip_param_modifiers(segment);
    let rest = rest.strip_prefix("...").unwrap_or(rest);
    let (name, after) = if rest.starts_with(['{', '[']) {
        let end = balanced_end(rest.as_bytes(), 0)?;
        ("", &rest[end..])
    } else {
        let len = rest
            .bytes()
            .take_while(|&byte| is_js_word_byte(byte))
            .count();
        if len == 0 || rest.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        (&rest[..len], &rest[len..])
    };
    let after = after.trim_start();
    let after = after.strip_prefix('?').map_or(after, str::trim_start);
    (after.is_empty()
        || after.starts_with(':')
        || (after.starts_with('=') && !after.starts_with("=>")))
    .then_some(name)
}

/// Whether the occurrence of `name` at `at` could be a parameter's own name,
/// which [`parameter_list_binds`] reads only as a whole segment of its list:
/// after the list's `(` or a `,`, a rest parameter's `...` or a modifier,
/// and before a `,`, the `)`, a type's `:`, a default's `=` or an optional
/// parameter's `?`. A necessary condition, read in place of the list for
/// the many occurrences that are a call or a use (`name(…)`, `name.x`).
pub(crate) fn may_name_a_parameter(text: &str, at: usize, name: &str) -> bool {
    let after = text[at + name.len()..].trim_start();
    if !after.starts_with([',', ')', ':', '=', '?']) {
        return false;
    }
    let before = text[..at].trim_end();
    before.ends_with(['(', ','])
        || before.ends_with("...")
        || ends_with_word(before, &PARAM_MODIFIERS)
}

/// Whether the parenthesized list `text[open]` opens is a parameter list
/// that names `name` as one of its own parameters, and if so the offset just
/// past the `=>` or `{` that follows it (upstream #2732's `param` and
/// `jsParameterListPattern`). Each parameter before the name is one (an
/// identifier or a destructuring, with an optional type or default); a type
/// or default may hold balanced groups, which may hold commas (`Map<K, V>`,
/// `{ a: A, b: B }`, `(a: number) => number`), and a `<` spaced like an
/// operator, `f.length > 0`, opens none. A parameter property's modifiers
/// and a rest parameter's `...` are read past, and string literals skipped.
/// Nothing past [`MAX_LIST`] bytes from `open` is read.
pub(crate) fn parameter_list_binds(
    text: &str,
    open: usize,
    name: &str,
    return_type: ReturnType,
) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let limit = bytes.len().min(open.saturating_add(MAX_LIST));
    // An earlier parameter, the name's own, or anything after it; `false`
    // for a segment that is no parameter before the name.
    let take = |segment: &str, found: &mut bool| -> bool {
        if *found || segment.trim().is_empty() {
            return true;
        }
        match parameter_name(segment) {
            Some(own) => {
                *found = own == name;
                true
            }
            None => false,
        }
    };
    let mut depth = 0usize;
    let mut angles = 0usize;
    let mut segment_start = open + 1;
    let mut found = false;
    let mut close = None;
    let mut i = open + 1;
    while i < limit {
        step!(1);
        let byte = bytes[i];
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    if byte != b')' || !take(&text[segment_start..i], &mut found) {
                        return None;
                    }
                    close = Some(i);
                    break;
                }
                depth -= 1;
            }
            b'<' if bytes
                .get(i + 1)
                .is_some_and(|next| !next.is_ascii_whitespace()) =>
            {
                angles += 1;
            }
            b'>' if angles > 0 && bytes[i - 1] != b'=' => angles -= 1,
            b',' if depth == 0 && angles == 0 => {
                if !take(&text[segment_start..i], &mut found) {
                    return None;
                }
                segment_start = i + 1;
            }
            b'"' | b'\'' | b'`' => {
                i = skip_string(bytes, i, limit);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if !found {
        return None;
    }
    body_after_list(bytes, close? + 1, limit, return_type)
}

/// The offset past the `=>` or `{` that follows a parameter list whose `)`
/// ends before `at`, past an optional return type ([`ReturnType`]).
fn body_after_list(
    bytes: &[u8],
    at: usize,
    limit: usize,
    return_type: ReturnType,
) -> Option<usize> {
    let terminator = |i: usize| -> Option<usize> {
        match (bytes.get(i), bytes.get(i + 1)) {
            (Some(b'{'), _) => Some(i + 1),
            (Some(b'='), Some(b'>')) => Some(i + 2),
            _ => None,
        }
    };
    let mut i = at;
    while i < limit && bytes[i].is_ascii_whitespace() {
        step!(1);
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return terminator(i);
    }
    i += 1;
    match return_type {
        ReturnType::Loose => {
            while i < limit && !matches!(bytes[i], b'=' | b';' | b'{') {
                step!(1);
                i += 1;
            }
            if i < limit { terminator(i) } else { None }
        }
        ReturnType::OneLine => {
            // The longest type a body can follow: a `{` is a body, or an
            // object type when a `{` or `=>` follows the group it opens.
            let mut last = None;
            while i < limit {
                step!(1);
                match bytes[i] {
                    b'{' => {
                        last = Some(i + 1);
                        match balanced_end(bytes, i) {
                            Some(end) if end <= limit => {
                                i = end;
                                continue;
                            }
                            _ => break,
                        }
                    }
                    b'=' => {
                        if bytes.get(i + 1) == Some(&b'>') {
                            last = Some(i + 2);
                        }
                        break;
                    }
                    b'\n' | b';' | b'(' | b')' | b'}' => break,
                    _ => {}
                }
                i += 1;
            }
            last
        }
    }
}

/// A `{…}` block of a [`JsScopeFile`], from its `{` through its `}` (the
/// file's end when it never closes), inside its parent.
#[derive(Debug, Clone, Copy)]
struct Block {
    start: usize,
    end: usize,
    parent: usize,
}

/// What a binding of a name is ([`JsScopeFile::sites`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SiteKind {
    /// `const`, `let` or `var` of the name alone; `var` is `true` for a
    /// `var`.
    Declaration { var: bool },
    /// A `const x = require('./x')` or `= await import('./x')`: the import
    /// itself, which shadows nothing.
    ImportValue,
    /// A `function` or `class` declaration; `expression` when it starts an
    /// expression, whose name binds only inside it.
    Function { expression: bool },
    /// A name in a parameter list (a `catch` clause's too).
    Parameter,
    /// A lone arrow parameter, `name =>`.
    LoneArrow,
    /// A declaration in a `for` head.
    ForHead,
}

/// One binding of a name: written at `at` (a declaration's keyword, a
/// parameter's name), holding from `from` through `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    pub(crate) at: usize,
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) kind: SiteKind,
}

impl Site {
    /// Whether the binding holds at `offset`.
    pub(crate) fn holds(&self, offset: usize) -> bool {
        self.from <= offset && offset <= self.to
    }

    /// Whether it shadows another binding of its name where it holds: any
    /// binding but the import a `require` binds and a function expression's
    /// own name.
    pub(crate) fn shadows(&self) -> bool {
        !matches!(
            self.kind,
            SiteKind::ImportValue | SiteKind::Function { expression: true }
        )
    }

    /// Whether it rebinds the name for the code it holds through as no
    /// node's declaration does: a parameter of any function (a
    /// declaration's, an expression's, an arrow's or a method's) or of a
    /// `catch` clause, a lone arrow parameter or a `for` head's declaration
    /// (upstream `jsBindingEnclosesReference`'s parameter lists, lone
    /// parameters and `for` heads). A parameter list right after a type
    /// argument list's `<` or after `extends` is none, and one right after
    /// a `:` holds less ([`JsScopeFile::as_rebinding`]).
    fn rebinds(&self) -> bool {
        matches!(
            self.kind,
            SiteKind::Parameter | SiteKind::LoneArrow | SiteKind::ForHead
        )
    }

    /// Whether `offset` is in the binding as it is written or in the code
    /// it holds through: a declaration there is inside its scope.
    fn encloses(&self, offset: usize) -> bool {
        self.at.min(self.from) <= offset && offset <= self.to
    }
}

/// No [`Rebinding`] around another.
const NO_REBINDING: usize = usize::MAX;

/// A [`Site::rebinds`] binding of a name with the index, among the name's
/// rebindings ordered by where they start holding, of the nearest one that
/// holds where it starts ([`NO_REBINDING`] for none).
#[derive(Debug, Clone, Copy)]
struct Rebinding {
    site: Site,
    around: usize,
}

/// A JS/TS file's code and blocks for the scope readers (module docs).
#[derive(Debug)]
pub(crate) struct JsScopeFile {
    code: String,
    /// Every block, in start order, the whole file first.
    blocks: Vec<Block>,
    sites: Mutex<HashMap<String, Arc<[Site]>>>,
    /// [`Self::rebinding_at`]'s rebindings of each name, read once.
    rebindings: Mutex<HashMap<String, Arc<[Rebinding]>>>,
    /// [`Self::top_level_namespaces`], read once.
    namespaces: OnceLock<Vec<(String, usize)>>,
    /// Whether the file is TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), whose
    /// type argument lists can end a line ([`ends_line_with_type_arguments`]).
    typescript: bool,
    /// Whether the blocks' braces balance: every `}` closes a block, and
    /// every block closes. Where they don't, a brace was hidden from the readers
    /// (an apostrophe in JSX text, a division read as a regular expression)
    /// and [`module_declarations`] trusts no reading of the file.
    balanced: bool,
    /// Whether the literal blanker hid a brace where JSX text reads as a
    /// literal ([`crate::strip_comments::blank_js_literals_keeping_offsets`]).
    hides_jsx_braces: bool,
}

impl JsScopeFile {
    /// The scope file of `source` (of `file_path`), or `None` past
    /// [`MAX_SCOPE_FILE`] bytes.
    pub(crate) fn read(file_path: &str, source: &str) -> Option<Self> {
        if source.len() > MAX_SCOPE_FILE {
            return None;
        }
        step!(source.len());
        let script = script_only(file_path, source);
        let stripped = crate::strip_comments::strip_js_comments_keeping_offsets(
            script.as_deref().unwrap_or(source),
        );
        let (code, hides_jsx_braces) =
            crate::strip_comments::blank_js_literals_keeping_offsets(&stripped);
        drop(stripped);
        let mut blocks = vec![Block {
            start: 0,
            end: code.len(),
            parent: 0,
        }];
        let mut open = vec![0usize];
        let mut balanced = true;
        for (at, byte) in code.bytes().enumerate() {
            match byte {
                b'{' => {
                    blocks.push(Block {
                        start: at,
                        end: code.len(),
                        parent: open.last().copied().unwrap_or(0),
                    });
                    open.push(blocks.len() - 1);
                }
                b'}' if open.len() > 1 => {
                    if let Some(index) = open.pop() {
                        blocks[index].end = at;
                    }
                }
                b'}' => balanced = false,
                _ => {}
            }
        }
        Some(Self {
            code,
            blocks,
            sites: Mutex::new(HashMap::new()),
            rebindings: Mutex::new(HashMap::new()),
            namespaces: OnceLock::new(),
            typescript: [".ts", ".tsx", ".mts", ".cts"]
                .iter()
                .any(|extension| file_path.to_ascii_lowercase().ends_with(extension)),
            balanced: balanced && open.len() == 1,
            hides_jsx_braces,
        })
    }

    /// The blanked code: every byte offset of the source is one of it.
    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    /// Whether `offset` is outside every `{…}` block of the file.
    pub(crate) fn is_outside_every_block(&self, offset: usize) -> bool {
        self.block_index_at(offset) == 0
    }

    /// Whether the readers' blocks of the file are its own: its braces
    /// balance as they read them, and none was hidden where JSX text reads
    /// as a literal, since one such line can hide a `}` and a later one a
    /// `{`, and the file balances with every block between them shifted.
    pub(crate) fn blocks_are_sound(&self) -> bool {
        self.balanced && !self.hides_jsx_braces
    }

    /// The bytes the declaration of `name` that `site` writes spans, where
    /// a node of it starts: from its first start (a [`NameDeclaration`]'s:
    /// a class's first decorator, the `async` or `abstract` before its
    /// keyword, its keyword) through its name, or through the end of the
    /// value a `const`, `let` or `var` assigns (a function the value wraps,
    /// `forwardRef(function Card(…) {…})`, included), never past the block
    /// the site holds through. Empty (its start past its end) for a
    /// parameter's, whose site is its name.
    pub(crate) fn declaration_span(&self, site: &Site, name: &str) -> (usize, usize) {
        let code = self.code.as_str();
        let Some(keyword) = ["const", "let", "var", "function", "class"]
            .into_iter()
            .find(|keyword| code[site.at..].starts_with(keyword))
        else {
            return (site.at + 1, site.at);
        };
        let at = code.len() - code[site.at + keyword.len()..].trim_start().len();
        let starts = self.declaration(keyword, site.at, at, name, false).starts;
        // A value's line continues across its break as a statement's does,
        // but for a last `>` or `!`, which ends a type argument list
        // (`as unknown as FC<{}>`) or a non-null assertion as often as it is
        // an operator: without a semicolon, the value ends with its line
        // when a new declaration or call starts the next.
        let end = match starts.last() {
            Some(&value) if value > at => crate::frameworks::js_scan::statement_end_continuing(
                code,
                value,
                false,
                b"=(,[{?:&|+-*/%<.",
            ),
            _ => at + name.len(),
        };
        (starts.first().copied().unwrap_or(site.at), end.min(site.to))
    }

    /// The innermost block holding `offset` (upstream `jsScopeAt`).
    fn block_at(&self, offset: usize) -> Block {
        self.blocks[self.block_index_at(offset)]
    }

    /// [`Self::block_at`]'s index in the blocks, 0 for the whole file.
    fn block_index_at(&self, offset: usize) -> usize {
        let mut index = self
            .blocks
            .partition_point(|block| block.start < offset)
            .saturating_sub(1);
        while index > 0 && self.blocks[index].end < offset {
            step!(1);
            index = self.blocks[index].parent;
        }
        index
    }

    /// The `namespace <name> { … }` blocks written at the file's top level
    /// (an `export` or a `declare` before one or not), each name with the
    /// offset of its block's `{`, in order: read once per file. A dotted
    /// name (`namespace a.b`) is none.
    pub(crate) fn top_level_namespaces(&self) -> &[(String, usize)] {
        self.namespaces.get_or_init(|| {
            let code = self.code.as_str();
            let mut found = Vec::new();
            for (at, keyword) in code.match_indices("namespace") {
                step!(1);
                if !is_whole_name_at(code, at, keyword) || self.block_index_at(at) != 0 {
                    continue;
                }
                let rest = &code[at + keyword.len()..];
                let spaced = rest.trim_start();
                let name_len = spaced
                    .bytes()
                    .take_while(|&byte| is_js_word_byte(byte))
                    .count();
                if spaced.len() == rest.len() || name_len == 0 {
                    continue;
                }
                let after = spaced[name_len..].trim_start();
                if after.starts_with('{') {
                    found.push((spaced[..name_len].to_string(), code.len() - after.len()));
                }
            }
            found
        })
    }

    /// Every declaration of `name` in the file, in order: a `function` (a
    /// generator's too) with a body or a `class` of the name, a `const`,
    /// `let` or `var` of it, or its binding in an object pattern a `const`,
    /// `let` or `var` destructures (`const { useGetTokenQuery } = api`). A
    /// signature with no body, which extraction makes no node for, is none
    /// ([`Self::is_signature`]). A `var` binds the
    /// name in the function around it, through the statement blocks in
    /// between, and so does a function declared in a block when `annex_b`
    /// (sloppy code); any other declaration binds it in its own block, a
    /// function or class expression only inside itself, and a `let` or
    /// `const` of a `for` head only in the loop. In time linear in the
    /// file, plus the blocks a `var` is read out through.
    pub(crate) fn declarations_of(&self, name: &str, annex_b: bool) -> Vec<NameDeclaration> {
        let code = self.code.as_str();
        let mut found = Vec::new();
        for (at, _) in code.match_indices(name) {
            step!(1);
            if !is_whole_name_at(code, at, name) {
                continue;
            }
            let before = code[..at].trim_end();
            let head = before.strip_suffix('*').map_or(before, str::trim_end);
            let declaration = match ["function", "class", "const", "let", "var"]
                .into_iter()
                .find(|keyword| ends_with_word(head, &[*keyword]))
            {
                Some("function")
                    if self.is_signature(head.len() - "function".len(), at + name.len()) =>
                {
                    continue;
                }
                Some(keyword) => {
                    self.declaration(keyword, head.len() - keyword.len(), at, name, annex_b)
                }
                None => match self.pattern_declaration(before, at, name) {
                    Some(declaration) => declaration,
                    None => continue,
                },
            };
            found.push(declaration);
        }
        found
    }

    /// The declaration of `name` at `at` that `keyword` at `keyword_at`
    /// writes ([`Self::declarations_of`]).
    fn declaration(
        &self,
        keyword: &str,
        keyword_at: usize,
        at: usize,
        name: &str,
        annex_b: bool,
    ) -> NameDeclaration {
        let code = self.code.as_str();
        let block = self.block_index_at(keyword_at);
        let lead = code[..keyword_at].trim_end();
        let prefix = ["async", "abstract"]
            .into_iter()
            .find(|word| ends_with_word(lead, &[*word]))
            .map(|word| lead.len() - word.len());
        let decorated = (keyword == "class")
            .then(|| decorators_start(code, prefix.unwrap_or(keyword_at)))
            .flatten();
        let mut starts: Vec<usize> = decorated
            .into_iter()
            .chain(prefix)
            .chain([keyword_at, at])
            .collect();
        let scope = if matches!(keyword, "function" | "class") {
            (!is_js_expression_at(code, starts[0])
                || self.typescript && ends_line_with_type_arguments(code, starts[0]))
            .then(|| {
                if keyword == "function" && annex_b {
                    self.function_scope(block)
                } else {
                    block
                }
            })
        } else {
            if let Some(value) = self.initializer_at(at + name.len()) {
                starts.push(value);
            }
            match (keyword, is_for_head(code, keyword_at)) {
                ("var", _) => Some(self.function_scope(block)),
                (_, true) => None,
                _ => Some(block),
            }
        };
        NameDeclaration { starts, scope }
    }

    /// Whether the `function` at `keyword_at`, whose name ends at `name_end`,
    /// is a signature with no body: `declare`d, or with a `;` past its
    /// parameter list and return type before any body (an overload's, or one
    /// in a `declare module` block).
    fn is_signature(&self, keyword_at: usize, name_end: usize) -> bool {
        let code = self.code.as_str();
        if ends_with_word(&code[..keyword_at], &["declare"]) {
            return true;
        }
        let bytes = code.as_bytes();
        let limit = bytes.len().min(name_end.saturating_add(MAX_LIST));
        code[name_end..limit]
            .find('(')
            .and_then(|open| balanced_end(bytes, name_end + open))
            .is_some_and(|close| body_after_list(bytes, close, limit, ReturnType::Loose).is_none())
    }

    /// Where the value a `const`, `let` or `var` whose name ends at
    /// `name_end` assigns starts: past a type annotation (a type argument
    /// list's `<…>` read as brackets, a function type's `=>` not), the first
    /// `=` that assigns, before the declarator ends at a `,` or `;` outside
    /// brackets. Nothing past [`MAX_LIST`] bytes is read.
    fn initializer_at(&self, name_end: usize) -> Option<usize> {
        let bytes = self.code.as_bytes();
        let limit = bytes.len().min(name_end.saturating_add(MAX_LIST));
        let (mut depth, mut angles) = (0usize, 0usize);
        for i in name_end..limit {
            step!(1);
            match bytes[i] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
                b'<' => angles += 1,
                b'>' if bytes[i - 1] != b'=' => angles = angles.saturating_sub(1),
                b',' | b';' if depth == 0 && angles == 0 => return None,
                b'=' if depth == 0
                    && angles == 0
                    && !matches!(bytes.get(i + 1), Some(b'=' | b'>'))
                    && !b"=!<>+-*/%&|^?".contains(&bytes[i - 1]) =>
                {
                    let value = &self.code[i + 1..];
                    return Some(self.code.len() - value.trim_start().len());
                }
                _ => {}
            }
        }
        None
    }

    /// The binding of `name` at `at` (after the code `before`) in an object
    /// pattern a `const`, `let` or `var` destructures, one pattern deep: a
    /// shorthand or renamed property's (`{ a, name }`, `{ a: name }`, `{
    /// name = 1 }`), never a key (`{ name: a }`). `None` for anything else.
    fn pattern_declaration(&self, before: &str, at: usize, name: &str) -> Option<NameDeclaration> {
        let code = self.code.as_str();
        let after = code[at + name.len()..].trim_start();
        if !(before.ends_with(['{', ',', ':']) || before.ends_with("..."))
            || !after.starts_with([',', '}', '='])
            || after.starts_with("=>")
        {
            return None;
        }
        let pattern = self.block_index_at(at);
        let lead = code[..self.blocks[pattern].start].trim_end();
        let keyword = ["const", "let", "var"]
            .into_iter()
            .find(|keyword| pattern != 0 && ends_with_word(lead, &[*keyword]))?;
        let keyword_at = lead.len() - keyword.len();
        let block = self.block_index_at(keyword_at);
        let scope = match (keyword, is_for_head(code, keyword_at)) {
            ("var", _) => Some(self.function_scope(block)),
            (_, true) => None,
            _ => Some(block),
        };
        Some(NameDeclaration {
            starts: vec![at],
            scope,
        })
    }

    /// The function's block (0 for the file) a `var` in block `index`
    /// binds its name in: the nearest of it and the blocks around it that
    /// is no statement's block ([`Self::is_statement_block`]).
    fn function_scope(&self, mut index: usize) -> usize {
        while index != 0 && self.is_statement_block(index) {
            step!(1);
            index = self.blocks[index].parent;
        }
        index
    }

    /// Whether block `index` is a statement's: a bare or a labelled block, a
    /// `case`'s, or the block of an `if`, `else`, `for`, `while`, `do`,
    /// `switch`, `with`, `try`, `catch` or `finally` (a `for` head with a
    /// `;` reads as none: [`enclosing_open_paren`]). A function's body (one
    /// after an object return type too: [`Self::closes_a_return_type`]), a
    /// class's, a namespace's or an object is none.
    fn is_statement_block(&self, index: usize) -> bool {
        let code = self.code.as_str();
        let before = code[..self.blocks[index].start].trim_end();
        if before.is_empty()
            || before.ends_with([';', '{', ':'])
            || (before.ends_with('}') && !self.closes_a_return_type(before.len() - 1))
            || ends_with_word(before, &["else", "try", "finally", "do", "catch"])
        {
            return true;
        }
        before.ends_with(')')
            && enclosing_open_paren(code, before.len() - 1).is_some_and(|open| {
                is_control_head(code, open) || ends_with_word(&code[..open], &["catch"])
            })
    }

    /// Whether the `}` at `close` ends an object type a return type
    /// annotation writes (`): { a: number } {`, a union's or an
    /// intersection's member, `| { b: string } {`, or the result of a
    /// function type it writes, `(): () => { a: number } {`, curried too):
    /// the block after it is a function's body. A function type's
    /// parameter lists are read back over within [`MAX_BACK`] bytes. A
    /// parenthesized type (`(a: number): (() => void) => {`) is an arrow's
    /// return type, and a call or a group after a conditional's `?` or `:`
    /// (`flag ? f() : () => {`, `flag ? (a) : (b) => {`) is no function's
    /// parameter list: the `}` after either ends an arrow's body.
    fn closes_a_return_type(&self, close: usize) -> bool {
        let block = self.blocks[self.block_index_at(close)];
        let head = self.code[..block.start].trim_end();
        let mut result = head;
        while let Some(list) = result.strip_suffix("=>").map(str::trim_end) {
            match list
                .strip_suffix(')')
                .and_then(|_| enclosing_open_paren(&self.code, list.len() - 1))
                .filter(|&open| !self.code[open + 1..].trim_start().starts_with('('))
            {
                Some(open) if block.start - open <= MAX_BACK => {
                    result = self.code[..open].trim_end();
                }
                _ => return false,
            }
        }
        let walked = result.len() < head.len();
        block.end == close
            && (head.ends_with(['|', '&'])
                || result.strip_suffix(':').is_some_and(|list| {
                    let list = list.trim_end();
                    list.ends_with(')') && !(walked && self.follows_a_condition(list.len() - 1))
                }))
    }

    /// Whether the `(` that the `)` at `close` closes follows a
    /// conditional's `?` or `:`, or the dotted name it calls does (never
    /// `function`): `flag ? f() :`, `a ? b : this.make() :`, `flag ? (a) :`.
    fn follows_a_condition(&self, close: usize) -> bool {
        enclosing_open_paren(&self.code, close).is_some_and(|open| {
            let lead = self.code[..open].trim_end();
            let callee =
                lead.trim_end_matches(|c| c == '.' || u8::try_from(c).is_ok_and(is_js_word_byte));
            !ends_with_word(lead, &["function"]) && callee.trim_end().ends_with(['?', ':'])
        })
    }

    /// Whether `declaration` binds its name for the code at `at`: its block
    /// is `at`'s or one around it. In steps linear in how deep `at` is.
    pub(crate) fn binds_at(&self, declaration: &NameDeclaration, at: usize) -> bool {
        let Some(scope) = declaration.scope else {
            return false;
        };
        let mut index = self.block_index_at(at);
        while index != scope {
            if index == 0 {
                return false;
            }
            step!(1);
            index = self.blocks[index].parent;
        }
        true
    }

    /// Where the body that starts at `at` ends (upstream `jsBodyEnd`): a
    /// `{…}` block's `}`, or for an expression or a statement the comma or
    /// semicolon that ends it, the bracket closing around it, or a line
    /// break between an operand and the start of another statement where no
    /// semicolon ends the first.
    fn body_end(&self, at: usize) -> usize {
        let bytes = self.code.as_bytes();
        let n = bytes.len();
        let mut i = at;
        while i < n && bytes[i].is_ascii_whitespace() {
            step!(1);
            i += 1;
        }
        if bytes.get(i) == Some(&b'{') {
            return self.block_at(i + 1).end;
        }
        let ends_operand = |byte: u8| {
            is_js_word_byte(byte) || matches!(byte, b')' | b']' | b'}' | b'\'' | b'"' | b'`')
        };
        let starts_operand =
            |byte: u8| is_js_word_byte(byte) || matches!(byte, b'\'' | b'"' | b'`');
        let mut depth = 0usize;
        let mut last = None;
        while i < n {
            step!(1);
            let byte = bytes[i];
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => match depth.checked_sub(1) {
                    Some(less) => depth = less,
                    None => return i,
                },
                b',' | b';' if depth == 0 => return i,
                b'\n' if depth == 0 => {
                    let mut next = i + 1;
                    while next < n && bytes[next].is_ascii_whitespace() {
                        step!(1);
                        next += 1;
                    }
                    if last.is_some_and(ends_operand)
                        && bytes.get(next).is_none_or(|&byte| starts_operand(byte))
                    {
                        return i;
                    }
                    i = next;
                    continue;
                }
                _ => {}
            }
            if !byte.is_ascii_whitespace() {
                last = Some(byte);
            }
            i += 1;
        }
        n
    }

    /// Where a `for` statement whose head holds `at` ends: past its head's
    /// `)`, the statement after it (upstream `jsForStatementEnd`).
    fn for_statement_end(&self, at: usize) -> usize {
        let bytes = self.code.as_bytes();
        let mut depth = 0usize;
        for (i, &byte) in bytes.iter().enumerate().skip(at) {
            step!(1);
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => match depth.checked_sub(1) {
                    Some(less) => depth = less,
                    None if byte == b')' => return self.body_end(i + 1),
                    None => return i,
                },
                _ => {}
            }
        }
        bytes.len()
    }

    /// Every binding of `name` in the file, read once per file and name.
    pub(crate) fn sites(&self, name: &str) -> Arc<[Site]> {
        if let Some(known) = self
            .sites
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
        {
            return Arc::clone(known);
        }
        let sites: Arc<[Site]> = self.read_sites(name).into();
        Arc::clone(
            self.sites
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(name.to_string())
                .or_insert(sites),
        )
    }

    /// The innermost [`Site::rebinds`] binding of `name` that holds at
    /// `offset`. The rebindings of a name are read once per file and name,
    /// ordered by where they start holding (the longer first), each linked
    /// to the nearest one holding where it starts; a lookup halves them for
    /// the last one starting at or before `offset` and walks out from it
    /// until one holds: in steps logarithmic in their number plus the
    /// rebindings it is nested in.
    pub(crate) fn rebinding_at(&self, name: &str, offset: usize) -> Option<Site> {
        let rebindings = self.rebindings(name);
        let mut index = rebindings
            .partition_point(|rebinding| {
                step!(1);
                rebinding.site.from <= offset
            })
            .checked_sub(1)?;
        loop {
            step!(1);
            let Rebinding { site, around } = rebindings[index];
            if site.holds(offset) {
                return Some(site);
            }
            if around == NO_REBINDING {
                return None;
            }
            index = around;
        }
    }

    /// [`Self::rebinding_at`]'s rebindings of `name`, read once.
    fn rebindings(&self, name: &str) -> Arc<[Rebinding]> {
        if let Some(known) = self
            .rebindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
        {
            return Arc::clone(known);
        }
        let mut sites: Vec<Site> = self
            .sites(name)
            .iter()
            .filter(|site| site.rebinds())
            .filter_map(|&site| self.as_rebinding(site))
            .collect();
        sites.sort_by_key(|site| (site.from, std::cmp::Reverse(site.to)));
        // The rebindings still open where each starts, innermost last.
        let mut open: Vec<usize> = Vec::new();
        let mut rebindings = Vec::with_capacity(sites.len());
        for (index, site) in sites.iter().enumerate() {
            while open.last().is_some_and(|&last| sites[last].to < site.from) {
                step!(1);
                open.pop();
            }
            rebindings.push(Rebinding {
                site: *site,
                around: open.last().copied().unwrap_or(NO_REBINDING),
            });
            open.push(index);
        }
        let rebindings: Arc<[Rebinding]> = rebindings.into();
        Arc::clone(
            self.rebindings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(name.to_string())
                .or_insert(rebindings),
        )
    }

    /// `site` as [`Self::rebinding_at`] reads it. A parameter list written
    /// where a type is, right after a type argument list's `<` or after
    /// `extends`, is a function type's and binds nothing (`None`). After a
    /// `:` a list is an annotation's function type, or an object
    /// property's or a conditional's arrow: what it holds through ends at
    /// its first `=` that assigns outside its brackets, where an
    /// annotation's initializer starts (`const run: (setup: number) =>
    /// void = wrap(…)`) and an arrow's body only assigns. A function
    /// type's list anywhere else (a later type argument, a curried
    /// annotation's inner list, a type parameter's default) is read as an
    /// arrow's.
    fn as_rebinding(&self, site: Site) -> Option<Site> {
        if site.kind != SiteKind::Parameter {
            return Some(site);
        }
        let code = self.code.as_str();
        let Some(open) = enclosing_open_paren(code, site.at) else {
            return Some(site);
        };
        let before = code[..open].trim_end();
        if before.ends_with('<') || ends_with_word(before, &["extends"]) {
            return None;
        }
        if before.ends_with(':')
            && let Some(assign) = first_top_level_assignment(code.as_bytes(), site.from, site.to)
        {
            return Some(Site { to: assign, ..site });
        }
        Some(site)
    }

    /// [`Self::sites`], read: each whole occurrence of the name that is no
    /// member's is a declaration's, a lone arrow parameter's or a parameter
    /// list's, else no binding. The sites are in the order they are written
    /// (by [`Site::at`]), which [`declaration_on_line`] halves.
    fn read_sites(&self, name: &str) -> Vec<Site> {
        let code = self.code.as_str();
        let bytes = code.as_bytes();
        let mut sites = Vec::new();
        let mut tried_lists = Vec::new();
        for (at, _) in code.match_indices(name) {
            step!(1);
            if !is_whole_name_at(code, at, name) {
                continue;
            }
            let before = code[..at].trim_end();
            // A member's name (`el.root`) binds nothing; a rest parameter's
            // (`...root`) does.
            if before.ends_with('.') && !before.ends_with("...") {
                continue;
            }
            if let Some(site) = self.declaration_site(before, at, name) {
                sites.push(site);
                continue;
            }
            let after = code[at + name.len()..].trim_start();
            if after.starts_with("=>") && is_lone_parameter_start(before) {
                let arrow = code.len() - after.len() + 2;
                sites.push(Site {
                    at,
                    from: arrow,
                    to: self.body_end(arrow),
                    kind: SiteKind::LoneArrow,
                });
                continue;
            }
            if !may_name_a_parameter(code, at, name) {
                continue;
            }
            let Some(open) = enclosing_open_paren(code, at) else {
                continue;
            };
            if tried_lists.contains(&open) || is_control_head(code, open) {
                continue;
            }
            tried_lists.push(open);
            if let Some(end) = parameter_list_binds(code, open, name, ReturnType::OneLine) {
                let (from, to) = if bytes[end - 1] == b'{' {
                    (end - 1, self.block_at(end).end)
                } else {
                    (end, self.body_end(end))
                };
                sites.push(Site {
                    at,
                    from,
                    to,
                    kind: SiteKind::Parameter,
                });
            }
        }
        // A declaration's site is its keyword, written right before the
        // occurrence it was read at: the order holds already, and the sort
        // keeps it whatever a site is written at.
        sites.sort_by_key(|site| site.at);
        sites
    }

    /// The declaration of `name` written at `at` after the code `before`:
    /// `const`, `let` or `var` of the name alone (no destructuring, no
    /// `name, …`), in a block or a `for` head, or `function name` / `class
    /// name`.
    fn declaration_site(&self, before: &str, at: usize, name: &str) -> Option<Site> {
        let code = self.code.as_str();
        let keyword = ["const", "let", "var", "function", "class"]
            .into_iter()
            .find(|keyword| ends_with_word(before, &[keyword]))?;
        // Whitespace separates the keyword from the name.
        if before.len() == at {
            return None;
        }
        let keyword_at = before.len() - keyword.len();
        let block = self.block_at(keyword_at);
        if matches!(keyword, "function" | "class") {
            return Some(Site {
                at: keyword_at,
                from: block.start,
                to: block.end,
                kind: SiteKind::Function {
                    expression: is_js_expression_at(code, keyword_at),
                },
            });
        }
        let after = code[at + name.len()..].trim_start();
        if after.starts_with([',', ']', '}']) {
            return None;
        }
        let head = code[..keyword_at].trim_end();
        if is_for_head(code, keyword_at) {
            return Some(Site {
                at: keyword_at,
                from: head.len() - 1,
                to: self.for_statement_end(keyword_at),
                kind: SiteKind::ForHead,
            });
        }
        let import = after
            .strip_prefix('=')
            .is_some_and(|value| is_import_value(value.trim_start()));
        Some(Site {
            at: keyword_at,
            from: block.start,
            to: block.end,
            kind: if import {
                SiteKind::ImportValue
            } else {
                SiteKind::Declaration {
                    var: keyword == "var",
                }
            },
        })
    }
}

/// The offset of the first `=` in `bytes[from..to]` that assigns (no
/// `==`, `=>`, `<=` or compound assignment's) outside every bracket opened
/// in it.
fn first_top_level_assignment(bytes: &[u8], from: usize, to: usize) -> Option<usize> {
    let mut depth = 0usize;
    for i in from..to.min(bytes.len()) {
        step!(1);
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'=' if depth == 0
                && !matches!(bytes.get(i + 1), Some(b'=' | b'>'))
                && !i
                    .checked_sub(1)
                    .and_then(|before| bytes.get(before))
                    .is_some_and(|byte| b"=!<>+-*/%&|^?".contains(byte)) =>
            {
                return Some(i);
            }
            _ => {}
        }
    }
    None
}

/// Whether a declaration's value is `require(…)` or `import(…)`, awaited or
/// not (upstream `IMPORT_BINDING_VALUE`).
fn is_import_value(value: &str) -> bool {
    let value = value
        .strip_prefix("await")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(value, str::trim_start);
    ["require", "import"].into_iter().any(|callee| {
        value
            .strip_prefix(callee)
            .is_some_and(|rest| rest.trim_start().starts_with('('))
    })
}

/// Whether a lone arrow parameter can start after `before`: where an
/// expression starts (an opener, a comma, an operator, `=>` or a keyword
/// that takes a value), never after a return type's `)` and `:` (upstream
/// #2732 `loneParameter`).
fn is_lone_parameter_start(before: &str) -> bool {
    let Some(last) = before.bytes().next_back() else {
        return true;
    };
    if last == b':' {
        return !before[..before.len() - 1].trim_end().ends_with(')');
    }
    matches!(last, b'(' | b',' | b'=' | b'[' | b'{' | b'?')
        || ends_with_word(before, &["return", "async", "default", "yield", "await"])
}

/// Whether the `function` or `class` keyword at `at` starts an expression,
/// whose name binds only inside it (upstream #3352 `isJsExpressionAt`):
/// after an operator, an opening bracket, a comma, a colon or a keyword that
/// takes a value.
fn is_js_expression_at(code: &str, at: usize) -> bool {
    let window = (at.saturating_sub(64)..at)
        .find(|&start| code.is_char_boundary(start))
        .unwrap_or(at);
    let mut before = code[window..at].trim_end();
    if let Some(head) = before.strip_suffix("async")
        && !head.bytes().next_back().is_some_and(is_js_word_byte)
    {
        before = head.trim_end();
    }
    let Some(last) = before.bytes().next_back() else {
        return false;
    };
    b"=(,:?[!&|+-*/%<>~^".contains(&last)
        || [
            "return", "yield", "await", "new", "typeof", "void", "delete", "in", "of", "case",
        ]
        .into_iter()
        .any(|keyword| {
            before.strip_suffix(keyword).is_some_and(|head| {
                !head
                    .bytes()
                    .next_back()
                    .is_some_and(|byte| is_js_word_byte(byte) || byte == b'.')
            })
        })
}

/// The file's code for the readers when it is a component: only its script
/// code, every other byte a space (newlines kept), so a template's text
/// opens no string. `None` for a script file, read whole.
fn script_only(file_path: &str, source: &str) -> Option<String> {
    let lower = file_path.to_ascii_lowercase();
    let astro = lower.ends_with(".astro");
    if !(astro || lower.ends_with(".vue") || lower.ends_with(".svelte")) {
        return None;
    }
    let mut keep: Vec<(usize, usize)> =
        codegraph_extract::embedded::sfc_script_elements_any_case(source)
            .filter_map(|element| element.body)
            .map(|(start, body)| (start, start + body.len()))
            .collect();
    if astro && let Some(frontmatter) = astro_frontmatter(source) {
        keep.push(frontmatter);
    }
    keep.sort_unstable();
    let blank = |out: &mut String, text: &str| {
        out.extend(
            text.bytes()
                .map(|byte| if byte == b'\n' { '\n' } else { ' ' }),
        );
    };
    let mut out = String::with_capacity(source.len());
    let mut copied = 0;
    for (start, end) in keep {
        if start < copied {
            continue;
        }
        blank(&mut out, &source[copied..start]);
        out.push_str(&source[start..end]);
        copied = end;
    }
    blank(&mut out, &source[copied..]);
    Some(out)
}

/// The byte range of an Astro file's `---`-fenced frontmatter, between its
/// fences: the first non-blank line is `---`, and so is a later one.
fn astro_frontmatter(source: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    let mut open = None;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        let next = offset + line.len();
        match open {
            None if trimmed.is_empty() => {}
            None if trimmed == "---" => open = Some(next),
            None => return None,
            Some(start) if trimmed == "---" => return Some((start, offset)),
            Some(_) => {}
        }
        offset = next;
    }
    None
}

/// The scope file of `file_path` through its source facts, read once; `None`
/// for a file too large, minified or unreadable.
pub(crate) fn scope_file(
    file_path: &str,
    context: &dyn ResolutionContext,
) -> Option<Arc<JsScopeFile>> {
    if crate::resolver::is_minified_script(file_path, context) {
        return None;
    }
    let facts = context.source_facts(file_path)?;
    facts.js_scope_file(|source| JsScopeFile::read(file_path, source))
}

/// Whether the `)` at byte `close` closes the head of an `if`, `while`, `for`
/// (`for await`) or `with`, so the name right after it starts the
/// statement's braceless body (B-TS7, upstream #2592): the `(` it closes,
/// read back over the blanked code, follows the keyword. A `)` whose `(` is
/// not found within [`MAX_BACK`] bytes closes none.
pub(crate) fn closes_statement_head(file: &JsScopeFile, close: usize) -> bool {
    let code = file.code();
    let bytes = code.as_bytes();
    if bytes.get(close) != Some(&b')') {
        return false;
    }
    let mut depth = 0usize;
    let floor = close.saturating_sub(MAX_BACK);
    let mut i = close;
    while i > floor {
        i -= 1;
        step!(1);
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    return bytes[i] == b'(' && is_control_head(code, i);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    false
}

/// A declaration of a name in a [`JsScopeFile`] ([`JsScopeFile::declarations_of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameDeclaration {
    /// The offsets a node of it starts at: a class's first decorator, the
    /// `async` or `abstract` before its keyword, its keyword, its name and
    /// the value a `const`, `let` or `var` assigns (a destructured binding's
    /// name alone).
    starts: Vec<usize>,
    /// The block whose code it binds the name for (0 for the file); `None`
    /// for one that binds it outside no block.
    scope: Option<usize>,
}

/// A declaration of a name as [`module_declarations`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleDeclaration {
    /// Whether it binds the name where the module's default reads it.
    pub(crate) binds: bool,
    /// Where a node of it can start, placed as a node's start is: its
    /// 1-based line and its byte column.
    pub(crate) starts: Vec<(i64, i64)>,
}

/// Every declaration of `name` in `file_path`'s source, in order
/// ([`JsScopeFile::declarations_of`]), with whether it binds the name for
/// the module: at its top level, or, given `commonjs_at` (the offset of a
/// CommonJS `module.exports =` statement), where that statement is written,
/// read as sloppy code. A declaration in a function, in a statement block,
/// in a `namespace` or `module` block (any name) or a function expression's
/// own name binds none at the top level. `None` for a file the readers
/// don't read (past [`MAX_SCOPE_FILE`] bytes) or whose braces, as they read
/// them, do not balance (a brace hidden from them misplaces every block
/// after it): none can be told to bind.
pub(crate) fn module_declarations(
    file_path: &str,
    facts: &SourceFacts,
    name: &str,
    commonjs_at: Option<usize>,
) -> Option<Vec<ModuleDeclaration>> {
    let file = facts
        .js_scope_file(|source| JsScopeFile::read(file_path, source))
        .filter(|file| file.balanced)?;
    let lines = facts.lines();
    let place = |offset: usize| {
        let index = lines.line_of(offset);
        let start = lines.raw_line_start(index).unwrap_or(0);
        (
            i64::try_from(index + 1).unwrap_or(i64::MAX),
            i64::try_from(offset - start).unwrap_or(i64::MAX),
        )
    };
    Some(
        file.declarations_of(name, commonjs_at.is_some())
            .iter()
            .map(|declaration| ModuleDeclaration {
                binds: file.binds_at(declaration, commonjs_at.unwrap_or(0)),
                starts: declaration.starts.iter().map(|&at| place(at)).collect(),
            })
            .collect(),
    )
}

/// Whether the code before `at` ends a line with the `>` of a type argument
/// list (`type P = Array<string>`, `satisfies Record<string, number>`), whose
/// `<` follows a name: written without a semicolon, a statement ends there
/// (TypeScript reads `a<b>` before a line break as an instantiation), so a
/// `function` or `class` keyword on the next line starts a declaration. A
/// `/` in the list (a JSX tag's) and a `<` after no name are none, and so is
/// a line that ends in an arrow's `=>`, whatever type arguments come before
/// it (`(): Handler<Req> =>`): the arrow's body follows, an expression. An
/// arrow inside the list (`Fn<() => void>`) is read over. Nothing more than
/// [`MAX_BACK`] bytes back is read.
fn ends_line_with_type_arguments(code: &str, at: usize) -> bool {
    let before = code[..at].trim_end();
    if !before.ends_with('>') || before.ends_with("=>") || !code[before.len()..at].contains('\n') {
        return false;
    }
    let bytes = before.as_bytes();
    let mut depth = 0usize;
    for i in (before.len().saturating_sub(MAX_BACK)..before.len()).rev() {
        step!(1);
        match bytes[i] {
            b'>' if i > 0 && bytes[i - 1] == b'=' => {}
            b'>' => depth += 1,
            b'<' => {
                depth -= 1;
                if depth == 0 {
                    return i > 0 && is_js_word_byte(bytes[i - 1]);
                }
            }
            b'/' => return false,
            _ => {}
        }
    }
    false
}

/// Where the decorators written directly before `at` start: `@dec`,
/// `@dec()`, `@a.b({…})` or `@(…)`, one after another, over lines.
/// Extraction starts a decorated class's node at the first; one written
/// before `export` leaves it at the keyword. `None` for no decorator.
fn decorators_start(code: &str, at: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut first = None;
    let mut end = code[..at].trim_end().len();
    while end > 0 {
        let mut i = end;
        if bytes[i - 1] == b')' {
            match enclosing_open_paren(code, i - 1) {
                Some(open) => i = open,
                None => break,
            }
        }
        while i > 0 && (is_js_word_byte(bytes[i - 1]) || bytes[i - 1] == b'.') {
            step!(1);
            i -= 1;
        }
        if i == end || i == 0 || bytes[i - 1] != b'@' {
            break;
        }
        first = Some(i - 1);
        end = code[..i - 1].trim_end().len();
    }
    first
}

/// Whether the `const`, `let` or `var` at `keyword_at` starts a `for` (or
/// `for await`) head.
fn is_for_head(code: &str, keyword_at: usize) -> bool {
    code[..keyword_at]
        .trim_end()
        .strip_suffix('(')
        .is_some_and(|open| {
            ends_with_word(open, &["for"])
                || open
                    .trim_end()
                    .strip_suffix("await")
                    .is_some_and(|rest| ends_with_word(rest, &["for"]))
        })
}

/// The declarations among `nodes` written directly in each `namespace`
/// block at `file`'s top level ([`JsScopeFile::top_level_namespaces`]),
/// with the namespace's name, in the blocks' order and the nodes': what a
/// TypeScript namespace merged with the function or class of its name
/// declares (upstream #3345's `typeMemberIn`, which reads a namespace's
/// own members, at the file's top level). A declaration in a block inside
/// one (a nested namespace's, a class's member) is none, and neither are
/// a file, an import or an export node. `lines` are the file's source's
/// lines, which a node's line and column are read against.
pub(crate) fn namespace_members<'f, 'n, N: Borrow<Node>>(
    file: &'f JsScopeFile,
    lines: &LineIndex,
    nodes: &'n [N],
) -> Vec<(&'f str, Vec<&'n N>)> {
    let namespaces = file.top_level_namespaces();
    let mut members: Vec<(&str, Vec<&N>)> = namespaces
        .iter()
        .map(|(name, _)| (name.as_str(), Vec::new()))
        .collect();
    if namespaces.is_empty() {
        return members;
    }
    for held in nodes {
        let node: &Node = held.borrow();
        if matches!(
            node.kind,
            NodeKind::File | NodeKind::Import | NodeKind::Export
        ) {
            continue;
        }
        let Some(offset) = usize::try_from(node.start_line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| lines.raw_line_start(index))
            .map(|start| start + usize::try_from(node.start_column).unwrap_or(0))
        else {
            continue;
        };
        let open = file.block_at(offset).start;
        if let Ok(index) = namespaces.binary_search_by_key(&open, |(_, brace)| *brace) {
            members[index].1.push(held);
        }
    }
    members
}

/// A bare JS/TS call's candidates without the calling file's declarations
/// of the name that are out of scope where the call is written, when the
/// file declares the name more than once (upstream #3352
/// `jsDeclarationsInScope`): two `setup` helpers, each in its own
/// `describe(…)` callback, which is no node, so neither has a container
/// that lexical reachability could read, and the nearer one took both
/// blocks' calls. A declaration is the `function`, `class` or `const` /
/// `let` of the name alone written on the node's first line, in scope
/// through the block it is written in. A `var` (scoped to its function,
/// not its block), a named function or class expression (whose name binds
/// only inside it) and a declaration the reader doesn't find stay
/// candidates.
///
/// For a bare call of a name the file imports from a package
/// (`package_import`), the candidates are the calling file's declarations
/// of the name nested in its functions (upstream `428b3c48`), and one
/// shadows the import only where it is in scope: a single candidate is
/// read too, a named function or class expression holds inside itself
/// only, and in a file the readers don't read none is left (KEEP-RUST:
/// upstream keeps a lone nested declaration by its span).
///
/// Either way a parameter of any function (a declaration's, an
/// expression's, an arrow's or a method's) or of a `catch` clause, a lone
/// arrow parameter or a `for` head's declaration of the name that holds at
/// the call rebinds it there for every declaration written outside it
/// ([`JsScopeFile::rebinding_at`]; a parameter list right after a type
/// argument list's `<` or after `extends` binds nothing, and one right after
/// a `:` holds only up to its first assigning `=`): the
/// call is that binding's, so none of those is left, and a declaration
/// written inside it is judged as before
/// (KEEP-RUST: upstream's `jsDeclarationsInScope` and `innerScopeShadows`
/// read no such binding, which no node holds).
pub(crate) fn declarations_in_scope(
    mut candidates: Vec<Arc<Node>>,
    reference: &RefView,
    context: &dyn ResolutionContext,
    package_import: bool,
) -> Vec<Arc<Node>> {
    let mut local = candidates
        .iter()
        .filter(|node| node.file_path == reference.file_path);
    let read = if package_import {
        local.next().is_some()
    } else {
        local.nth(1).is_some()
    };
    if !read {
        return candidates;
    }
    let scope = scope_file(&reference.file_path, context)
        .zip(context.source_facts(&reference.file_path))
        .and_then(|(file, facts)| Some((reference_offset(reference, &facts)?, file, facts)));
    let Some((at, file, facts)) = scope else {
        if package_import {
            candidates.retain(|node| node.file_path != reference.file_path);
        }
        return candidates;
    };
    let sites = file.sites(&reference.reference_name);
    let rebinding = file.rebinding_at(&reference.reference_name, at);
    let line_of = |offset: usize| {
        i64::try_from(facts.lines().line_of(offset)).map_or(i64::MAX, |line| line + 1)
    };
    candidates.retain(|node| {
        if node.file_path != reference.file_path {
            return true;
        }
        if let Some(rebinding) = rebinding
            && node_offset(node, &facts).is_none_or(|offset| !rebinding.encloses(offset))
        {
            return false;
        }
        let Some(site) = declaration_on_line(&sites, node.start_line, line_of) else {
            return true;
        };
        match site.kind {
            SiteKind::Declaration { var: true } => true,
            SiteKind::Function { expression: true } => {
                !package_import || spans_reference(node, reference)
            }
            _ => site.holds(at),
        }
    });
    candidates
}

/// The byte offset in its file where `node` starts.
fn node_offset(node: &Node, facts: &SourceFacts) -> Option<usize> {
    let index = usize::try_from(node.start_line).ok()?.checked_sub(1)?;
    let start = facts.lines().raw_line_start(index)?;
    Some(start + usize::try_from(node.start_column).unwrap_or(0))
}

/// Whether `node`'s span, from its start through its end, holds the
/// reference's line and column.
fn spans_reference(node: &Node, reference: &RefView) -> bool {
    let at = (reference.line, reference.column);
    (node.start_line, node.start_column) <= at && at <= (node.end_line, node.end_column)
}

/// The first declaration (a `function`, `class`, `const`, `let` or `var`
/// of the name) among `sites` written on the 1-based `line` that `line_of`
/// gives an offset, found by halving `sites`, which are in source order
/// ([`JsScopeFile::sites`]): in steps logarithmic in their number, plus
/// the sites on that line.
fn declaration_on_line(sites: &[Site], line: i64, line_of: impl Fn(usize) -> i64) -> Option<&Site> {
    let first = sites.partition_point(|site| {
        step!(1);
        line_of(site.at) < line
    });
    sites[first..]
        .iter()
        .take_while(|site| {
            step!(1);
            line_of(site.at) == line
        })
        .find(|site| {
            matches!(
                site.kind,
                SiteKind::Function { .. } | SiteKind::Declaration { .. }
            )
        })
}

/// The byte offset of a reference's column in its file.
pub(crate) fn reference_offset(reference: &RefView, facts: &SourceFacts) -> Option<usize> {
    let index = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let start = facts.lines().raw_line_start(index)?;
    let offset = start + usize::try_from(reference.column).unwrap_or(0);
    (offset <= facts.source().len()).then_some(offset)
}

/// The functions and methods of the reference's file that hold it,
/// innermost first (upstream #3345 `jsBindingAroundReference`'s scopes): by
/// line, and on the reference's own line by column.
fn functions_around(reference: &RefView, context: &dyn ResolutionContext) -> Vec<Arc<Node>> {
    let mut scopes: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(&reference.file_path)
        .into_iter()
        .filter(|node| {
            matches!(node.kind, NodeKind::Function | NodeKind::Method)
                && (node.start_line < reference.line
                    || (node.start_line == reference.line && node.start_column <= reference.column))
                && (node.end_line > reference.line
                    || (node.end_line == reference.line && node.end_column >= reference.column))
        })
        .collect();
    scopes.sort_by(|a, b| {
        (a.end_line - a.start_line)
            .cmp(&(b.end_line - b.start_line))
            .then(b.start_line.cmp(&a.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });
    scopes
}

/// Whether a binding of `name` that shadows ([`Site::shadows`]) holds at the
/// reference, written before it in the function the reference sits in or in
/// one around that one, read innermost first (upstream #2732
/// `jsBindingEnclosesReference`, #3345 `jsBindingAroundReference`): a
/// parameter or a lone arrow parameter whose body is still open there, or a
/// declaration whose block or `for` statement is. A function holding
/// `target`, the declaration an import resolved to, ends the walk: what it
/// binds is that. A function more than 100,000 bytes long before the
/// reference is not read again, and keeps the import.
pub(crate) fn binding_around_reference(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    target: Option<&Node>,
) -> bool {
    let Some(file) = scope_file(&reference.file_path, context) else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(at) = reference_offset(reference, &facts) else {
        return false;
    };
    let sites = file.sites(name);
    if !sites
        .iter()
        .any(|site| site.shadows() && site.at < at && site.holds(at))
    {
        return false;
    }
    for function in functions_around(reference, context) {
        if target.is_some_and(|target| {
            target.file_path == reference.file_path
                && function.start_line <= target.start_line
                && target.start_line <= function.end_line
        }) {
            return false;
        }
        let Some(start) = usize::try_from(function.start_line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| facts.lines().raw_line_start(index))
        else {
            continue;
        };
        if at.saturating_sub(start) > 100_000 {
            continue;
        }
        if sites
            .iter()
            .any(|site| site.shadows() && start <= site.at && site.at < at && site.holds(at))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps() -> usize {
        STEPS.with(std::cell::Cell::get)
    }

    fn reset() {
        STEPS.with(|steps| steps.set(0));
    }

    /// Every `)` followed by a space in `source`, and whether it closes a
    /// statement's head.
    fn heads(file_path: &str, source: &str) -> Vec<bool> {
        let file = JsScopeFile::read(file_path, source).unwrap();
        source
            .match_indices(") ")
            .map(|(at, _)| closes_statement_head(&file, at))
            .collect()
    }

    #[test]
    fn a_statement_head_closes_at_its_keywords_paren() {
        let source = "if (xs.length > 0 &&\n    open) setOpen(false);\nif (s === \")\") setOpen(true);\nif (/\\)/.test(s)) setOpen(false);\nif (`${s})` === s) a();\nfor await (const x of src) setOpen(x);\nwhile (f(x)) g();\nwith (o) h();\n";
        assert_eq!(heads("a.ts", source), [true; 7]);
    }

    #[test]
    fn a_call_or_a_parenthesized_receiver_is_no_head() {
        let source =
            "(make()) .run();\nfoo(a) b();\niff (a) c();\n// if (a) d();\nx = '(' ) e();\n";
        assert_eq!(heads("a.ts", source), [false; 5]);
    }

    #[test]
    fn a_component_is_read_for_its_script_only() {
        let source = "<template><p>Don't `wait` (</p></template>\n<script setup lang=\"ts\">\nif (open) close();\n</script>\n";
        assert_eq!(heads("a.vue", source), [true]);
        let file = JsScopeFile::read("a.vue", source).unwrap();
        assert!(!file.code().contains("Don"));
        assert_eq!(file.code().len(), source.len());
        let astro = "\n---\nif (a) b();\n---\n<p>it's (</p>\n";
        assert_eq!(heads("a.astro", astro), [true]);
    }

    fn binds(text: &str, name: &str) -> Option<usize> {
        parameter_list_binds(text, text.find('(').unwrap(), name, ReturnType::OneLine)
    }

    #[test]
    fn a_parameter_list_reads_balanced_types_and_defaults() {
        for (list, name) in [
            (
                "(formats: string[], isAvailable: (f: string) => boolean): string[] {",
                "isAvailable",
            ),
            (
                "(formats: string[], isAvailable = (f: string) => f.length > 0): string[] {",
                "isAvailable",
            ),
            (
                "(cb: () => void, options: Map<string, number>, compare: unknown): void {",
                "compare",
            ),
            (
                "(private readonly compare: (a: number, b: number) => number) {",
                "compare",
            ),
            (
                "(opts: { a: number }, compare: (a: number, b: number) => number) {",
                "compare",
            ),
            ("({ a, b }, compare) => compare(a, b)", "compare"),
            ("(a = \")\", compare) {", "compare"),
            ("(...parts: string[]) {", "parts"),
            ("(e) {", "e"),
        ] {
            assert!(binds(list, name).is_some(), "{list}");
        }
    }

    #[test]
    fn an_argument_list_or_another_name_is_no_parameter_list() {
        for (list, name) in [
            ("(syncState$) => 1", "syncState"),
            ("(compare(1, 2), x) {", "compare"),
            ("(x => compare) {", "compare"),
            ("(a, compare)", "compare"),
            ("(a, compare);\n{", "compare"),
            ("(f.x, compare) {", "compare"),
            ("('compare') {", "compare"),
        ] {
            assert!(binds(list, name).is_none(), "{list}");
        }
    }

    #[test]
    fn an_object_return_type_is_no_body() {
        let text = "(compare: (a: number, b: number) => number): { sorted: number[]; size: number } {\n  return 1;\n}";
        let end = binds(text, "compare").unwrap();
        assert_eq!(&text[end - 1..end + 1], "{\n");
        let loose = "(compare): Promise<\n  T\n> {";
        assert!(parameter_list_binds(loose, 0, "compare", ReturnType::Loose).is_some());
        assert!(binds(loose, "compare").is_none());
    }

    #[test]
    fn a_name_sits_in_the_list_its_open_paren_starts() {
        let text = "f(cb: () => void, { a, b }: P, compare)";
        assert_eq!(
            enclosing_open_paren(text, text.rfind("compare").unwrap()),
            Some(1)
        );
        let text = "f(a); compare";
        assert_eq!(enclosing_open_paren(text, text.len() - 7), None);
        assert_eq!(enclosing_open_paren("{ compare }", 2), None);
    }

    /// A brace the literal blanker hides where JSX text reads as a literal
    /// (a closing tag's `/` read as a regular expression's start, an
    /// apostrophe read as a string to the line's end) leaves the blocks
    /// unsound even where the braces balance; a regular expression, a
    /// string or a template holding braces does not.
    #[test]
    fn a_brace_jsx_text_hides_leaves_the_blocks_unsound() {
        let sound = |source: &str| {
            JsScopeFile::read("a.tsx", source)
                .unwrap()
                .blocks_are_sound()
        };
        assert!(sound(
            "const r = /a{2}/;\nconst s = '{ x }';\nconst t = `{`;\nf({ a: <p>x</p> });\n"
        ));
        assert!(!sound(
            "it('a', () => {\n  render(<div>{on && <p>x</p>}<A /></div>);\n});\nit('b', () => {\n  render(<p><i>a</i>{on && <b>*</b>}</p>);\n});\n"
        ));
        assert!(!sound(
            "function A() {\n  return <p>{on && <b>Don't</b>}</p>;\n}\nfunction B() {\n  return (\n    <p>\n      It's {on && (\n        <b>x</b>\n      )}\n    </p>\n  );\n}\n"
        ));
    }

    #[test]
    fn a_self_closing_tag_read_as_a_literal_leaves_the_blocks_unsound() {
        let sound = |source: &str| {
            JsScopeFile::read("a.tsx", source)
                .unwrap()
                .blocks_are_sound()
        };
        // A self-closing tag's `/` after an expression attribute reads as a
        // regular expression whose text starts with `>`; on one line it can
        // hide one test's `}` and the next test's `{`.
        assert!(!sound(
            "it('a', () => { function Card() { return null; } render(<Icon size={2} />) }); it('b', () => { render(<b>x</b>); render(<Card />) });\n"
        ));
        // Pinned as they read now: a division in JSX text reads as a
        // regular expression, and apostrophes in JSX text that pair on their
        // line as strings, each hiding one brace, so these files balance
        // with the blocks between the two lines shifted, yet nothing tells
        // those literals from code's own. Counting the braces a literal
        // hides would flag them, and with them every file whose code writes
        // a literal of one brace (`'{'`, partial JSON in a test). The fix is
        // a JSX-aware view of the code (NR-RX23-1).
        assert!(sound(
            "it('a', () => {\n  render(<p>{(n) / 2}</p>);\n});\nit('b', () => {\n  render(<p>{n} / {m && <b>x</b>}</p>);\n});\n"
        ));
        assert!(sound(
            "it('a', () => {\n  render(\n    <div>\n      {on && <b>Don't</b>}<i>won't</i>\n    </div>\n  );\n});\nit('b', () => {\n  render(\n    <p>\n      It's {on && <b>won't</b>}\n    </p>\n  );\n});\n"
        ));
        assert!(sound("if (c === '{') depth += 1;\n"));
    }

    #[test]
    fn sites_hold_through_their_block_body_or_statement() {
        let source = "describe('a', () => {\n  function setup() {}\n  it('x', () => { setup(); });\n});\nfor (const setup of xs) setup();\nsetup();\nconst setup = require('./setup');\nnew Promise((setup) => setup(1));\nlater(setup => setup(), 0)\nsetup()\n";
        let file = JsScopeFile::read("a.test.ts", source).unwrap();
        let sites = file.sites("setup");
        let calls: Vec<usize> = source
            .match_indices("setup(")
            .map(|(at, _)| at)
            .filter(|&at| !source[..at].ends_with("function "))
            .collect();
        let holding = |kind: SiteKind| -> Vec<bool> {
            let site = sites.iter().find(|site| site.kind == kind).unwrap();
            calls.iter().map(|&call| site.holds(call)).collect()
        };
        assert_eq!(
            holding(SiteKind::Function { expression: false }),
            [true, false, false, false, false, false]
        );
        assert_eq!(
            holding(SiteKind::ForHead),
            [false, true, false, false, false, false]
        );
        assert_eq!(
            holding(SiteKind::Parameter),
            [false, false, false, true, false, false]
        );
        assert_eq!(
            holding(SiteKind::LoneArrow),
            [false, false, false, false, true, false]
        );
        let import = sites
            .iter()
            .find(|site| site.kind == SiteKind::ImportValue)
            .unwrap();
        assert!(!import.shadows());
    }

    #[test]
    fn the_innermost_rebinding_that_holds_is_found() {
        let source = "function f(xs: (() => void)[]) {\n  const resolve = 1;\n  return new Promise((resolve) => {\n    [1].forEach((resolve) => {});\n    resolve(1);\n    for (const resolve of xs) resolve();\n    try {} catch (resolve) { resolve(); }\n    xs.map(resolve => resolve());\n  });\n}\nresolve(0);\n";
        let file = JsScopeFile::read("a.ts", source).unwrap();
        let calls: Vec<usize> = source.match_indices("resolve(").map(|(at, _)| at).collect();
        let kinds: Vec<Option<SiteKind>> = calls
            .iter()
            .map(|&call| file.rebinding_at("resolve", call).map(|site| site.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                Some(SiteKind::Parameter),
                Some(SiteKind::ForHead),
                Some(SiteKind::Parameter),
                Some(SiteKind::LoneArrow),
                None
            ]
        );
        // The arrow around the call, not the closed sibling callback's.
        let outer = file.rebinding_at("resolve", calls[0]).unwrap();
        assert_eq!(outer.at, source.find("(resolve) =>").unwrap() + 1);
        // A declaration written outside the binding is out of it, one
        // written in its list or its body inside it.
        let declared = source.find("const resolve").unwrap();
        assert!(!outer.encloses(declared));
        assert!(outer.encloses(outer.at));
        assert!(outer.encloses(calls[0]));
    }

    /// A function type's parameter list, written in an annotation (a
    /// `const`'s, a class field's, a parameter's, without semicolons), as a
    /// type argument list's first or as a constraint, rebinds nothing at the
    /// calls past it;
    /// an arrow's after a `:` that is no annotation's still rebinds the name
    /// through its body, an assignment, a block, a comparison, a curried
    /// arrow and a compound assignment in it too, and so does an arrow's
    /// whose body assigns.
    #[test]
    fn a_function_types_parameter_list_rebinds_nothing() {
        let kinds_at_calls = |source: &str| -> Vec<Option<SiteKind>> {
            let file = JsScopeFile::read("a.ts", source).unwrap();
            source
                .match_indices("setup(")
                .map(|(at, _)| file.rebinding_at("setup", at).map(|site| site.kind))
                .collect()
        };
        let typed = "const run: (setup: number) => void = wrap(() => { setup(); });\nclass K { handler?: (setup: number) => void = wrap(() => { setup(); }) }\nwrap<(setup: number) => void>(() => { setup(); });\nconst asi: (setup: number) => void = wrap(() => {\n  setup()\n})\nwrap(<T extends (setup: number) => void>(f: T) => { setup(); return f; });\nfunction f(cb: (setup: number) => void = () => { setup(); }) {}\n";
        assert_eq!(kinds_at_calls(typed), [None; 6]);
        let bound = "wrap({ f: (setup: () => void) => setup() });\nwrap(c ? 0 : (setup: () => void) => setup());\n[1].forEach((setup) => last = setup());\nwrap({ g: (setup: () => void) => { last = setup(); } });\nwrap({ h: (setup: () => number) => last === setup() });\nwrap({ k: (setup: () => void) => () => setup() });\nwrap({ m: (setup: () => number) => last += setup() });\n";
        assert_eq!(kinds_at_calls(bound), [Some(SiteKind::Parameter); 7]);
    }

    /// Finding the innermost rebinding at each of `n` calls, among `n`
    /// sibling callbacks' parameters of the name and `n` arrows' around
    /// them, takes steps that grow as `n log n`, not as `n` squared.
    #[test]
    fn a_rebinding_is_found_by_halving() {
        let measure = |n: usize| {
            let source =
                "new Promise((resolve) => { [1].forEach((resolve) => {}); resolve(1); });\n"
                    .repeat(n);
            let file = JsScopeFile::read("a.ts", &source).unwrap();
            let calls: Vec<usize> = source
                .match_indices("resolve(1)")
                .map(|(at, _)| at)
                .collect();
            assert_eq!(calls.len(), n);
            let _ = file.rebinding_at("resolve", 0);
            reset();
            for &call in &calls {
                let site = file.rebinding_at("resolve", call).expect("a rebinding");
                assert!(site.holds(call) && site.from < call);
                assert!(source[site.at..].starts_with("resolve) => {"));
                assert!(source[..site.at].ends_with("new Promise(("));
            }
            steps()
        };
        let small = measure(250);
        let large = measure(4000);
        // 16 times the calls; n log n grows about 24 times, n squared 256.
        assert!(
            large <= small * 32,
            "steps grew faster than n log n: {small} for 250 calls, {large} for 4000"
        );
    }

    /// The readers' steps are bounded by their input: a file of `n` lines,
    /// each a function with a function-typed parameter, a declaration and a
    /// braceless call, takes steps linear in `n`.
    #[test]
    fn the_readers_take_steps_linear_in_the_file() {
        let line = "function f(cb: (a: number) => void, x = (b) => b) { const helper = 1; if (x && (y || z)) helper(); }\n";
        let measure = |n: usize| {
            let source = line.repeat(n);
            reset();
            let file = JsScopeFile::read("a.ts", &source).unwrap();
            for (at, _) in source.match_indices(") helper") {
                assert!(closes_statement_head(&file, at));
            }
            assert_eq!(file.sites("helper").len(), n);
            assert_eq!(file.sites("x").len(), n);
            assert_eq!(file.sites("cb").len(), n);
            steps()
        };
        let small = measure(200);
        let large = measure(2000);
        assert!(
            large <= small * 11,
            "steps grew faster than the file: {small} for 200 lines, {large} for 2000"
        );
    }

    /// Finding the declaration on each of `n` lines, among `n` sites of the
    /// name and `n` parameters of it, takes steps that grow as `n log n`,
    /// not as `n` squared.
    #[test]
    fn a_declaration_is_found_among_the_sites_by_halving() {
        let measure = |n: usize| {
            let source = "function setup(setup: number) { return setup; }\n".repeat(n);
            let file = JsScopeFile::read("a.test.ts", &source).unwrap();
            let lines = crate::source_facts::LineIndex::new(&source);
            let sites = file.sites("setup");
            assert_eq!(sites.len(), 2 * n);
            let line_of = |offset: usize| i64::try_from(lines.line_of(offset)).unwrap() + 1;
            reset();
            for line in 1..=n {
                let site = declaration_on_line(&sites, i64::try_from(line).unwrap(), line_of)
                    .expect("a declaration on the line");
                assert_eq!(line_of(site.at), i64::try_from(line).unwrap());
                assert!(matches!(
                    site.kind,
                    SiteKind::Function { expression: false }
                ));
            }
            assert!(declaration_on_line(&sites, i64::try_from(n + 1).unwrap(), line_of).is_none());
            steps()
        };
        let small = measure(250);
        let large = measure(4000);
        // 16 times the lines; n log n grows about 24 times, n squared 256.
        assert!(
            large <= small * 32,
            "steps grew faster than n log n: {small} for 250 lines, {large} for 4000"
        );
    }

    /// The binding answer of the declaration of `useToken` that starts on
    /// each line of `lines` joined (`src/m.ts`), read for the module's top
    /// level (`None` for a line that declares none).
    fn top_level_answers(lines: &[&str]) -> Vec<Option<bool>> {
        let source: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let facts = SourceFacts::new(Arc::from(source.as_str()));
        let read = module_declarations("src/m.ts", &facts, "useToken", None).unwrap();
        (1..=lines.len())
            .map(|line| {
                let on: Vec<bool> = read
                    .iter()
                    .filter(|declaration| declaration.starts[0].0 == line as i64)
                    .map(|declaration| declaration.binds)
                    .collect();
                assert!(on.len() <= 1, "line {line}: {on:?}");
                on.first().copied()
            })
            .collect()
    }

    /// A declaration binds its name for the module at the module's top
    /// level: a function (async, a generator), a class (abstract), a
    /// `const`, `let` or `var`, a destructured binding, and a `var` in a
    /// `for` head or in any statement block (`if`, `else`, `try`, `catch`,
    /// `finally`, `do`, `while`, `switch`, `case`, labelled, bare, one after
    /// another block or after an arrow's body: one with a return type, a
    /// parenthesized one, or a conditional's branch after a call or a group),
    /// which it is hoisted out of, but not out of a function's body (one
    /// whose return type is an object type, a named function's, a method's,
    /// an anonymous one's, a union's, or a function type's object result,
    /// curried too or in a conditional's branch). One in
    /// a statement block, a function's body (a callback's, an immediately
    /// invoked one's), a namespace or module block of any name (`工具`,
    /// `café`, dotted, an escape, `declare module`, `declare global`), a
    /// function or class expression's own name (a decorated one's too) and a
    /// `for` head's `let` binds none; a function signature with no body (an
    /// overload's, a `declare`d one, one in a `declare module` or `declare
    /// global` block), which extraction makes no node for, a catch clause's
    /// parameter, a key of a pattern, and the words in a comment or a string
    /// declare none. Written without a semicolon, a function or class on the
    /// line after a type argument list's `>` (`type P = Array<string>`) is a
    /// declaration, and one after a line that ends in another operator (a
    /// regular expression's `/`, a comparison's `>`) an expression.
    #[test]
    fn a_declaration_binds_its_name_for_the_module_only_at_module_scope() {
        let lines = [
            ("function useToken() {}", Some(true)),
            ("export async function useToken() {}", Some(true)),
            ("export function* useToken() {}", Some(true)),
            ("export abstract class useToken {}", Some(true)),
            ("export const useToken = () => 0;", Some(true)),
            ("let useToken;", Some(true)),
            ("if (ready) { var useToken = 1; }", Some(true)),
            ("for (var useToken of xs) {}", Some(true)),
            ("try { var useToken = 1; } finally {}", Some(true)),
            ("try {} catch (e) { var useToken = 1; }", Some(true)),
            ("if (a) {} else { var useToken = 1; }", Some(true)),
            ("do { var useToken = 1; } while (a);", Some(true)),
            ("lbl: { var useToken = 1; }", Some(true)),
            ("switch (1) { case 1: { var useToken = 1; } }", Some(true)),
            ("while (a) { { var useToken = 1; } }", Some(true)),
            ("function f(): void { var useToken = 1; }", Some(false)),
            (
                "function g(): { a: number } { var useToken = 1; }",
                Some(false),
            ),
            (
                "class B { m(): { a: number } { var useToken = 1; } }",
                Some(false),
            ),
            (
                "wrap(function (): { a: number } { var useToken = 1; });",
                Some(false),
            ),
            (
                "(function (): { a: number } | { b: 1 } { var useToken = 1; })();",
                Some(false),
            ),
            (
                "wrap(function (): () => { a: number } { var useToken = 1; });",
                Some(false),
            ),
            (
                "function h(): (n: number) => () => { a: 1 } { var useToken = 1; }",
                Some(false),
            ),
            ("if (a) {} { var useToken = 1; }", Some(true)),
            ("lbl: {} { var useToken = 1; }", Some(true)),
            ("const f = () => { return 1 }", None),
            ("{ var useToken = 1; }", Some(true)),
            ("const g = (): void => {}", None),
            ("{ var useToken = 1; }", Some(true)),
            ("const p = flag ? f() : () => { return 1 }", None),
            ("{ var useToken = 1; }", Some(true)),
            ("const q = flag ? (a) : (b) => { return b }", None),
            ("{ var useToken = 1; }", Some(true)),
            (
                "const r = a ? b ? c : this.make() : () => { return 1 }",
                None,
            ),
            ("{ var useToken = 1; }", Some(true)),
            (
                "const s = (a: number): (() => void) => { return () => {} }",
                None,
            ),
            ("{ var useToken = 1; }", Some(true)),
            (
                "const t = flag ? function (): () => { a: number } { var useToken = 1; } : null;",
                Some(false),
            ),
            (
                "const u = flag ? function v(): () => { a: number } { var useToken = 1; } : null;",
                Some(false),
            ),
            ("const f = () => { var useToken = 1; };", Some(false)),
            (
                "class A { m() { if (a) { var useToken = 1; } } }",
                Some(false),
            ),
            ("export const { useToken } = api;", Some(true)),
            ("const { a: useToken } = api;", Some(true)),
            ("if (ready) { function useToken() {} }", Some(false)),
            ("{ const useToken = 1; }", Some(false)),
            (
                "try { function useToken() {} } catch (useToken) {}",
                Some(false),
            ),
            ("lbl: { function useToken() {} }", Some(false)),
            (
                "switch (1) { case 1: { function useToken() {} } }",
                Some(false),
            ),
            ("(function () { function useToken() {} })();", Some(false)),
            ("describe('x', () => { var useToken = 1; });", Some(false)),
            ("export const x = function useToken() {};", Some(false)),
            ("(class useToken {});", Some(false)),
            ("export const A = @dec class useToken {};", Some(false)),
            ("@dec class useToken {}", Some(true)),
            ("for (let useToken of xs) {}", Some(false)),
            (
                "namespace 工具 { export function useToken() {} }",
                Some(false),
            ),
            ("namespace café { export const useToken = 1; }", Some(false)),
            ("namespace a.工具 { var useToken = 1; }", Some(false)),
            (
                "namespace \\u0061pi { function useToken() {} }",
                Some(false),
            ),
            (
                "declare module 'x' { export function useToken(): void; }",
                None,
            ),
            ("declare global { function useToken(): void; }", None),
            ("export function useToken(a: string): string;", None),
            ("declare function useToken(): number;", None),
            ("export declare function* useToken(): Generator", None),
            ("const { useToken: other } = api;", None),
            ("// function useToken() {}", None),
            ("const s = 'function useToken() {}';", None),
            ("type P = Array<string>", None),
            ("function useToken() {}", Some(true)),
            ("type M = Map<string, Array<{ a: 1; b: () => void }>>", None),
            ("class useToken {}", Some(true)),
            ("type Q = Record<string, () => Promise<number>>", None),
            ("async function useToken() {}", Some(true)),
            ("const re = /a+/", None),
            ("function useToken() {}", Some(false)),
            ("const c = a < b >", None),
            ("function useToken() {}", Some(false)),
        ];
        let answers = top_level_answers(&lines.map(|(line, _)| line));
        let wrong: Vec<String> = lines
            .iter()
            .zip(&answers)
            .filter(|((_, want), got)| want != *got)
            .map(|((line, want), got)| format!("{line}: {got:?}, want {want:?}"))
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Read where a CommonJS `module.exports =` statement is written, as
    /// sloppy code: a function beside it in an immediately invoked
    /// function (UMD), a top-level function for a statement in an `if`, and
    /// a function in an `if` block (Annex B hoists it) bind; a function in
    /// another function, a block's `const` and a function expression's own
    /// name don't. Read for the module's top level, the `if` block's
    /// function binds nothing either.
    #[test]
    fn a_commonjs_statement_binds_what_its_scope_sees() {
        for (source, binds) in [
            (
                "(function () {\n  function useToken() {}\n  module.exports = useToken;\n})();\n",
                true,
            ),
            (
                "function useToken() {}\nif (x) {\n  module.exports = useToken;\n}\n",
                true,
            ),
            (
                "if (true) {\n  function useToken() {}\n}\nmodule.exports = useToken;\n",
                true,
            ),
            (
                "(function () {\n  function useToken() {}\n})();\nmodule.exports = useToken;\n",
                false,
            ),
            (
                "if (true) {\n  const useToken = 1;\n}\nmodule.exports = useToken;\n",
                false,
            ),
            (
                "var x = function useToken() {};\nmodule.exports = useToken;\n",
                false,
            ),
        ] {
            let facts = SourceFacts::new(Arc::from(source));
            let at = source.find("module.exports").unwrap();
            let read = module_declarations("src/m.js", &facts, "useToken", Some(at)).unwrap();
            assert_eq!(read.len(), 1, "{source}");
            assert_eq!(read[0].binds, binds, "{source}");
        }
        let annex_b = "if (true) {\n  function useToken() {}\n}\nexport default useToken;\n";
        let facts = SourceFacts::new(Arc::from(annex_b));
        let read = module_declarations("src/m.js", &facts, "useToken", None).unwrap();
        assert_eq!(read.iter().map(|d| d.binds).collect::<Vec<_>>(), [false]);
    }

    /// A line ends a statement with a type argument list's `>` only in a
    /// TypeScript file (`.ts`, `.mts`, `.tsx`) and only at the line's end: in
    /// JavaScript `a<b>` compares, a JSX closing tag (`</b>`) or a
    /// self-closing one (`<br/>`) is no type argument list, nor is a line's
    /// `=>` or `>=` (with a `<` before it in the file), and with no line
    /// break no statement ends. A `function` after such a line binds its
    /// name for the module only in the first case.
    #[test]
    fn a_line_of_type_arguments_ends_a_statement_only_in_typescript() {
        for (file, source, binds) in [
            ("src/m.ts", "a<b>\nfunction useToken() { return 0 }\n", true),
            (
                "src/m.mts",
                "a<b>\nfunction useToken() { return 0 }\n",
                true,
            ),
            (
                "src/m.tsx",
                "a<b>\nfunction useToken() { return 0 }\n",
                true,
            ),
            (
                "src/m.js",
                "a<b>\nfunction useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.jsx",
                "a<b>\nfunction useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.tsx",
                "export const A = () => <b>x</b>\nfunction useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.tsx",
                "export const A = () => <br/>\nfunction useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.ts",
                "x = a<b> function useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.ts",
                "if (a < b) {}\nexport const f = () =>\n  function useToken() { return 0 }\n",
                false,
            ),
            (
                "src/m.ts",
                "if (a < b) {}\nexport const ok = a >=\n  function useToken() { return 0 }\n",
                false,
            ),
        ] {
            let facts = SourceFacts::new(Arc::from(source));
            let read = module_declarations(file, &facts, "useToken", None).unwrap();
            assert_eq!(
                read.iter().map(|d| d.binds).collect::<Vec<_>>(),
                [binds],
                "{file}: {source}"
            );
        }
    }

    /// A line that ends in an arrow's `=>` ends no statement, whatever type
    /// argument list is written before the arrow (its return type's
    /// `Handler<Req>`, a parameter's `Box<number>`, an async arrow's
    /// `Promise<Fn>`, in TSX too): the function or class on the next line is
    /// the arrow's body, an expression, which binds nothing for the module;
    /// a top-level declaration of the name after it does.
    #[test]
    fn a_line_ending_in_an_arrow_is_followed_by_its_body() {
        for (file, source, binds) in [
            (
                "src/m.ts",
                "register((): Handler<Req> =>\n  function useToken() { return 0 }\n);\n",
                &[false][..],
            ),
            (
                "src/m.ts",
                "register((x: Box<number>) =>\n  function useToken() { return 0 }\n);\n",
                &[false],
            ),
            (
                "src/m.tsx",
                "register((x: Box<number>) =>\n  function useToken() { return 0 }\n);\n",
                &[false],
            ),
            (
                "src/m.ts",
                "app.use(async (): Promise<Fn> =>\n  function useToken() { return 0 }\n);\n",
                &[false],
            ),
            (
                "src/m.ts",
                "register((Base: Ctor): Ctor<Base> =>\n  class useToken extends Base {}\n);\n",
                &[false],
            ),
            (
                "src/m.ts",
                "register((): Handler<Req> =>\n  function useToken() { return 0 }\n);\nfunction useToken() { return 1 }\n",
                &[false, true],
            ),
        ] {
            let facts = SourceFacts::new(Arc::from(source));
            let read = module_declarations(file, &facts, "useToken", None).unwrap();
            assert_eq!(
                read.iter().map(|d| d.binds).collect::<Vec<_>>(),
                binds,
                "{file}: {source}"
            );
        }
    }

    /// A file whose braces, as the readers read them, do not balance tells no
    /// declaration of a name that binds it for the module: its reading is
    /// `None`, as a file the readers don't read is. A `}` closes no block
    /// after an apostrophe in JSX text or a division read as a regular
    /// expression hid the `{` before it, and a block never closes after one
    /// hid its `}`. Braces in a string, a template, a regular expression or
    /// a comment count none.
    #[test]
    fn a_file_whose_braces_do_not_balance_is_not_read() {
        for (file, source, read) in [
            (
                "src/m.tsx",
                "export function App() {\n  const el = <p>Don't go <a onClick={() => {\n  }}>x</a></p>;\n  return el;\n}\nfunction useToken() {}\n",
                false,
            ),
            (
                "src/m.ts",
                "run(function (lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n});\nfunction useToken() {}\n",
                false,
            ),
            (
                "src/m.js",
                "(function () {\n  return (a + b) / 2 })(); const y = (c + d) / 4\nfunction useToken() {}\n",
                false,
            ),
            (
                "src/m.ts",
                "const s = '}' + `${'{'}` + \"{\";\nconst re = /[{]/;\n// }\nfunction useToken() {}\n",
                true,
            ),
        ] {
            let facts = SourceFacts::new(Arc::from(source));
            assert_eq!(
                module_declarations(file, &facts, "useToken", None).is_some(),
                read,
                "{file}: {source}"
            );
        }
    }

    /// Every node extraction makes for a module-scope declaration of the
    /// name starts where the reader places one of the declaration's starts,
    /// by line and byte column: the keyword, an `async` or `abstract`
    /// before it, the name, an assigned value (an arrow function's node
    /// starts there), a class's first decorator directly before it (`@dec`,
    /// `@dec()`, `@a.b({…})`, `@(…)`, over lines and after `export`; one
    /// before `export` leaves the node at the keyword), across a non-ASCII
    /// comment and CRLF line ends, and on the line after a type argument
    /// list's `>` with no semicolon. A file past the readers' size is not
    /// read.
    #[test]
    fn a_module_declaration_starts_where_its_node_starts() {
        for source in [
            "export function useToken() { return 0; }\n",
            "/* 日本 */ export async function useToken() { return 0; }\n",
            "export function* useToken() { yield 0; }\n",
            "export abstract class useToken { run() {} }\n",
            "@dec\nexport class useToken {}\n",
            "@dec class useToken { run() {} }\n",
            "@Injectable()\nclass useToken { run() {} }\n",
            "@a.b({ x: '{', y: [1] })\n@c\nclass useToken { run() {} }\n",
            "export @dec class useToken { run() {} }\n",
            "@dec abstract class useToken { run() {} }\n",
            "export @dec abstract class useToken { run() {} }\n",
            "@dec()\n// note\nclass useToken { run() {} }\n",
            "@(foo.bar) class useToken { run() {} }\n",
            "@dec\nexport abstract class useToken { run() {} }\n",
            "@dec export class useToken { run() {} }\n",
            "export const useToken = () => 0;\n",
            "export const useToken: () => number =\n  () => 0;\n",
            "export const useToken: Wrap<Map<string, number>, string> = (token) => String(token);\n",
            "export const useToken: Record<\n  string,\n  number\n> =\n  () => 0;\n",
            "const useToken = memo(() => null);\n",
            "var useToken = function () { return 0; };\n",
            "let useToken;\n",
            "declare const useToken: () => number;\n",
            "const a = 1;\r\nexport function useToken() { return 0; }\r\n",
            "export default function useToken() { return 0; }\n",
            "type P = Array<string>\nfunction useToken() { return 0 }\n",
            "type F = () => Promise<number>\nclass useToken { run() {} }\n",
            "type R = Record<\n  string,\n  number\n>\nasync function useToken() { return 0 }\n",
            "import { createApi } from '@reduxjs/toolkit/query/react';\nexport const api = createApi({ endpoints: () => ({}) });\nexport const { useGetTokenQuery } = api;\n",
        ] {
            let name = if source.contains("useGetTokenQuery") {
                "useGetTokenQuery"
            } else {
                "useToken"
            };
            let nodes = codegraph_extract::extract_source(
                "src/m.tsx",
                source,
                Some(codegraph_core::types::Language::Tsx),
            )
            .nodes;
            let named: Vec<&Node> = nodes.iter().filter(|n| n.name == name).collect();
            assert!(!named.is_empty(), "{source}: {nodes:#?}");
            let facts = SourceFacts::new(Arc::from(source));
            let read = module_declarations("src/m.tsx", &facts, name, None).unwrap();
            for node in named {
                assert!(
                    read.iter().any(|declaration| declaration.binds
                        && declaration
                            .starts
                            .contains(&(node.start_line, node.start_column))),
                    "{source}: {node:#?} {read:#?}"
                );
            }
        }
        let big = format!("function useToken() {{}}\n{}", " ".repeat(MAX_SCOPE_FILE));
        let facts = SourceFacts::new(Arc::from(big.as_str()));
        assert_eq!(
            module_declarations("src/m.ts", &facts, "useToken", None),
            None
        );
    }

    /// The reader looks at each occurrence of the name once, reads a
    /// declaration's value once and a `var`'s blocks out to its function:
    /// linear in the file however many declarations it writes.
    #[test]
    fn the_declaration_reader_is_linear_in_the_file() {
        let mut taken_per_byte = Vec::new();
        for count in [100usize, 1000] {
            let source = "if (a) {\n  var useToken = function () { return 0; };\n}\nconst { useToken: b, c } = d;\n(function () { function useToken() {} })();\n"
                .repeat(count);
            let file = JsScopeFile::read("src/m.ts", &source).unwrap();
            reset();
            let read = file.declarations_of("useToken", false);
            let binds = read.iter().filter(|d| file.binds_at(d, 0)).count();
            assert_eq!((read.len(), binds), (2 * count, count));
            let taken = steps();
            assert!(taken <= 2 * source.len(), "{count}: {taken} steps");
            taken_per_byte.push(taken * 1000 / source.len());
        }
        assert!(
            taken_per_byte[1] <= taken_per_byte[0] + 50,
            "steps grew faster than the file: {taken_per_byte:?}"
        );
    }
}
