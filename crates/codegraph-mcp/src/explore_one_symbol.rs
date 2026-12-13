//! `codegraph_explore`'s answer to a query that names ONE symbol (upstream
//! `src/mcp/explore-one-symbol.ts` and `src/graph/symbol-references.ts`,
//! `337a41f5`, #3407).
//!
//! "What is X?", "who calls X?" and "what breaks if X changes?" reach explore
//! as a one-name query (`MODELS_MODULE_NAME`, `toValidURL callers`). The
//! ranked answer splits the name into words and fills its budget with files
//! that match the words, often without the one line that uses the symbol, so
//! the agent greps the name and reads every hit anyway. This answer is the
//! definition's source and every line that depends on it, each with the
//! symbol it sits in and the line's text: as long as the symbol's use is,
//! not as long as the budget.
//!
//! The lines come from the index's edges. An edge that carries no line is
//! placed by finding the name in the referring symbol's code; a file whose
//! only edge is an import is read for the uses no edge records; a reference
//! the resolver parked that is written with the definition's own class or Go
//! package in front (`binding.Query`) is this definition too. References
//! with the name that can't be pinned to this definition are listed apart,
//! found by their name's tail in `unresolved_refs`, which holds only the
//! references the resolver gave up on. Comments, docstrings and strings that
//! name the symbol don't count.
//!
//! A line's text is quoted only from a file inside the project that is
//! proven the same as the index holds; a file changed since indexing is
//! listed by its locations only, never sliced by stale line numbers (hard
//! invariant 6). Upstream reads the current disk. Read-only and query-time:
//! nothing here writes the index.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::rc::Rc;
use std::sync::OnceLock;

use codegraph_core::display::escape_name;
use codegraph_core::file_class::is_test_path;
use codegraph_core::types::{Edge, EdgeKind, Language, Node, NodeKind, UnresolvedRef};
use codegraph_graph::graph::{CallSiteDirection, CallSiteRow, GraphTraverser};
use codegraph_graph::query::scoring::is_query_name_token;
use codegraph_store::Store;

// === Turning it off =========================================================

/// The environment variable that turns the one-symbol answer off: the value
/// `0` does, as upstream reads it; any other value, or none, leaves it on.
pub const EXPLORE_ONE_SYMBOL_ENV: &str = "CODEGRAPH_EXPLORE_ONE_SYMBOL";

/// How `codegraph_explore` answers, fixed for a process: the process entry
/// reads it once ([`ExploreSettings::from_env`]) and hands it to
/// [`set_process_explore_settings`], and every engine the process opens
/// takes it by value. A test hands an engine or a server its own settings
/// instead, never the environment, which the tests of one process share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExploreSettings {
    /// A query that names one symbol gets that symbol's own answer.
    pub one_symbol: bool,
}

impl Default for ExploreSettings {
    fn default() -> Self {
        Self { one_symbol: true }
    }
}

impl ExploreSettings {
    /// The settings [`EXPLORE_ONE_SYMBOL_ENV`] gives.
    pub fn from_env() -> Self {
        Self::from_value(std::env::var_os(EXPLORE_ONE_SYMBOL_ENV).as_deref())
    }

    /// The settings `value`, the variable's value or its absence, gives.
    pub fn from_value(value: Option<&OsStr>) -> Self {
        Self {
            one_symbol: value != Some(OsStr::new("0")),
        }
    }
}

static PROCESS_SETTINGS: OnceLock<ExploreSettings> = OnceLock::new();

/// Fix this process's [`ExploreSettings`]: the first call wins, and says so
/// with `true`. A process that never calls it explores with the default.
pub fn set_process_explore_settings(settings: ExploreSettings) -> bool {
    PROCESS_SETTINGS.set(settings).is_ok()
}

/// This process's [`ExploreSettings`].
pub(crate) fn process_explore_settings() -> ExploreSettings {
    PROCESS_SETTINGS.get().copied().unwrap_or_default()
}

// === Which queries name one symbol ==========================================

/// Words a one-symbol question carries besides the name: what is asked about
/// it, and the question's own scaffolding (upstream `QUESTION_WORDS`).
/// Lowercase only: `User` or `Value` written by the agent is a name.
const QUESTION_WORDS: &[&str] = &[
    // the relation asked for
    "caller",
    "callers",
    "callee",
    "callees",
    "call",
    "calls",
    "called",
    "calling",
    "use",
    "uses",
    "used",
    "usage",
    "usages",
    "using",
    "user",
    "users",
    "reference",
    "references",
    "referenced",
    "referencing",
    "ref",
    "refs",
    "dependent",
    "dependents",
    "depend",
    "depends",
    "dependency",
    "dependencies",
    "impact",
    "blast",
    "radius",
    "affect",
    "affects",
    "affected",
    "break",
    "breaks",
    "definition",
    "defined",
    "define",
    "defines",
    "declaration",
    "declared",
    "declare",
    "declares",
    "implementation",
    "implementations",
    "implemented",
    "implementer",
    "implementers",
    "subclass",
    "subclasses",
    "override",
    "overrides",
    "overridden",
    "instantiated",
    "instantiation",
    "instantiations",
    "instances",
    "instance",
    "import",
    "imports",
    "imported",
    "importer",
    "importers",
    "value",
    "type",
    "signature",
    "source",
    "body",
    "code",
    "site",
    "sites",
    "location",
    "locations",
    "place",
    "places",
    "occurrences",
    // the question around them
    "what",
    "where",
    "who",
    "which",
    "how",
    "is",
    "are",
    "was",
    "the",
    "a",
    "an",
    "of",
    "to",
    "in",
    "on",
    "by",
    "for",
    "from",
    "and",
    "or",
    "it",
    "its",
    "this",
    "that",
    "does",
    "do",
    "all",
    "every",
    "any",
    "find",
    "show",
    "list",
    "if",
    "would",
    "when",
    "change",
    "changes",
    "changed",
    "changing",
    "work",
    "works",
];

/// The characters a query token may open with that are not part of its name.
const OPENERS: [char; 7] = ['`', '\'', '"', '(', '[', '{', '<'];

/// The characters a query token may close with that are not part of its name.
const CLOSERS: [char; 8] = ['`', '\'', '"', ')', ']', '}', '>', '.'];

/// The one symbol name an explore query asks about, or `None` when it names
/// none or several (upstream `oneSymbolQueryName`). `toValidURL callers`,
/// `` `Engine.ServeHTTP` ``, "where is noWritten defined?" each name one; a
/// bag of names (a flow) or a question with other content words does not,
/// and keeps explore's ranked answer.
pub(crate) fn one_symbol_query_name(query: &str) -> Option<&str> {
    let mut name = None;
    for raw in query.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '?' | '!')) {
        let token = query_token(raw);
        if token.is_empty() {
            continue;
        }
        if token == token.to_lowercase() && QUESTION_WORDS.contains(&token) {
            continue;
        }
        if name.replace(token).is_some() {
            return None;
        }
    }
    name.filter(|name| is_query_name_token(name))
}

/// `raw` without the quotes, brackets and punctuation around it, and
/// without a call's `()` (upstream's three replacements: the openers, then
/// `(?:\(\))?` and the closers at the end, then a last `()`).
fn query_token(raw: &str) -> &str {
    let token = raw.trim_start_matches(OPENERS);
    let kept = token.trim_end_matches(|c| CLOSERS.contains(&c) || c == ':');
    // The closers' run starts with `)` after a `(`: that `()` goes with it.
    let end = if kept.ends_with('(') && token[kept.len()..].starts_with(')') {
        kept.len() - 1
    } else {
        kept.len()
    };
    let token = &token[..end];
    token.strip_suffix("()").unwrap_or(token)
}

// === Which definitions it is about ==========================================

/// Node kinds that are a definition a one-symbol answer can be about.
const DEFINITION_KINDS: [NodeKind; 16] = [
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Component,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Interface,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Enum,
    NodeKind::Union,
    NodeKind::TypeAlias,
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Property,
    NodeKind::Field,
    NodeKind::EnumMember,
];

/// Definitions per answer: more is an overloaded name, which explore's ranked
/// answer handles (upstream `MAX_ONE_SYMBOL_DEFINITIONS`).
const MAX_ONE_SYMBOL_DEFINITIONS: usize = 3;

/// The parked references named by one name's tail, at most
/// [`MAX_UNLINKED_READ`] of them, and how many there are in all.
pub(crate) type UnlinkedRefs = Rc<(Vec<UnresolvedRef>, usize)>;

/// What a one-symbol answer reads besides the store: the engine's lookups,
/// its source reads and its test reading, each request-scoped.
pub(crate) trait OneSymbolHost {
    /// The index the answer reads.
    fn store(&self) -> &Store;
    /// The definitions a qualified name (`Engine.ServeHTTP`, `pkg::run`)
    /// names, by the matcher explore and the CLI share.
    fn qualified_symbols(&self, name: &str) -> anyhow::Result<Vec<Node>>;
    /// Which of `paths` hold machine-generated code.
    fn generated_paths(&self, paths: &[String]) -> anyhow::Result<HashSet<String>>;
    /// A file's lines, or `None` when it is outside the project, unreadable,
    /// or changed since it was indexed.
    fn lines(&self, file_path: &str) -> Option<Rc<Vec<String>>>;
    /// The package a Go file declares, read only from a source [`Self::lines`]
    /// would give.
    fn go_package(&self, file_path: &str) -> Option<String>;
    /// Whether a symbol is test code, by its file or a test block inside one.
    fn is_test(&self, node: &Node) -> bool;
    /// For dependents no test calls directly: whether tests reach them
    /// through their callers (`tested via callers: …`), or what was searched.
    fn tests_through_callers(&self, dependents: &[Node]) -> String;
    /// The parked references named `name` by their tail, imports left out:
    /// the first [`MAX_UNLINKED_READ`] in file and line order and how many
    /// there are, looked up once per name and request.
    fn unlinked_named(&self, name: &str) -> anyhow::Result<UnlinkedRefs>;
    /// The tag a synthesized (dynamic-dispatch) edge carries, or `None`.
    fn synth_note(&self, edge: &Edge) -> Option<String>;
    /// The note a body cut after line `from - 1` ends with, naming the
    /// explore query that returns lines `from..=to`, or `None` when explore
    /// would not read that query back as this file and those lines: the cut
    /// then ends with the bare gap marker, as the ranked answer's windows do.
    fn elided_note(&self, file_path: &str, name: &str, from: usize, to: usize) -> Option<String>;
}

/// What `name` defines: its hand-written, non-test definitions when it has
/// any, else all of them, in file and line order. `None` for none, or for
/// more than [`MAX_ONE_SYMBOL_DEFINITIONS`] (upstream `oneSymbolDefinitions`).
pub(crate) fn one_symbol_definitions(
    host: &impl OneSymbolHost,
    name: &str,
) -> anyhow::Result<Option<Vec<Node>>> {
    let qualified = name.contains(['.', '/']) || name.contains("::");
    let mut nodes = if qualified {
        host.qualified_symbols(name)?
    } else {
        host.store().nodes_by_name(name)?
    };
    nodes.retain(|n| DEFINITION_KINDS.contains(&n.kind));
    let mut seen = HashSet::new();
    nodes.retain(|n| seen.insert(n.id.clone()));
    if nodes.is_empty() {
        return Ok(None);
    }
    let mut paths: Vec<String> = nodes.iter().map(|n| n.file_path.clone()).collect();
    paths.sort_unstable();
    paths.dedup();
    let generated = host.generated_paths(&paths)?;
    if nodes.iter().any(|n| !generated.contains(&n.file_path)) {
        nodes.retain(|n| !generated.contains(&n.file_path));
    }
    if nodes.iter().any(|n| !is_test_path(&n.file_path)) {
        nodes.retain(|n| !is_test_path(&n.file_path));
    }
    if nodes.len() > MAX_ONE_SYMBOL_DEFINITIONS {
        return Ok(None);
    }
    nodes.sort_by(|a, b| {
        (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
    });
    Ok(Some(nodes))
}

// === Every place that refers to a definition ================================

/// How a site depends on the definition, in the order an answer lists them
/// (upstream `REFERENCE_RELATION_ORDER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Relation {
    Extends,
    Implements,
    Overrides,
    Instantiates,
    Calls,
    Uses,
    Exports,
    Imports,
}

impl Relation {
    /// The relation an edge of `kind` gives its source, `None` for an edge
    /// that is no dependency (`contains`).
    fn of_edge(kind: EdgeKind) -> Option<Self> {
        Some(match kind {
            EdgeKind::Extends => Self::Extends,
            EdgeKind::Implements => Self::Implements,
            EdgeKind::Overrides => Self::Overrides,
            EdgeKind::Instantiates => Self::Instantiates,
            EdgeKind::Calls => Self::Calls,
            EdgeKind::References
            | EdgeKind::TypeOf
            | EdgeKind::Returns
            | EdgeKind::Decorates
            | EdgeKind::Navigates => Self::Uses,
            EdgeKind::Exports => Self::Exports,
            EdgeKind::Imports => Self::Imports,
            EdgeKind::Contains => return None,
        })
    }

    /// The relation a parked reference of `kind` would have had as an edge.
    fn of_reference(kind: EdgeKind) -> Self {
        Self::of_edge(kind).unwrap_or(Self::Uses)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Extends => "Extended by",
            Self::Implements => "Implemented by",
            Self::Overrides => "Overridden by",
            Self::Instantiates => "Instantiated by",
            Self::Calls => "Called by",
            Self::Uses => "Used by",
            Self::Exports => "Re-exported by",
            Self::Imports => "Imported by",
        }
    }

    fn is_entry(self) -> bool {
        matches!(self, Self::Imports | Self::Exports)
    }
}

/// One line of code that depends on the definition.
#[derive(Debug, Clone)]
struct ReferenceSite {
    relation: Relation,
    file_path: String,
    /// 1-based line of the site; 0 when neither the edge nor the source
    /// places it.
    line: i64,
    /// The innermost symbol holding the site; `None` at file level.
    owner: Option<Node>,
    /// The edge that links the site; `None` for a use found in the source or
    /// by its written name.
    edge: Option<Edge>,
}

/// Every site that refers to a definition, and the same-named references
/// that can't be pinned to it.
#[derive(Debug, Clone, Default)]
struct SymbolReferences {
    /// One site per line, in relation order, then by file and line.
    sites: Vec<ReferenceSite>,
    /// References with the definition's name that the resolver could not tie
    /// to any definition and that aren't written as this one's, at most the
    /// read's `unlinked_limit` of them.
    unlinked: Vec<UnresolvedRef>,
    /// How many such references the index holds in all.
    unlinked_total: usize,
}

/// How far [`collect_reference_sites`] reads.
#[derive(Debug, Clone, Copy)]
struct ReadLimits {
    /// Most unlinked same-name references to return; 0 skips that list.
    unlinked_limit: usize,
    /// Most importing files read for uses no edge records. Past it, an
    /// importing file contributes its import line and its linked sites only.
    max_scanned_files: usize,
}

/// Kinds that can hold a site: what a reader names as "the caller".
const OWNER_KINDS: [NodeKind; 18] = [
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Component,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Interface,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Enum,
    NodeKind::Union,
    NodeKind::Module,
    NodeKind::Namespace,
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Property,
    NodeKind::Field,
    NodeKind::TypeAlias,
    NodeKind::Route,
];

/// Containers whose children are members: a member's name is not unique to
/// it.
const MEMBER_CONTAINER_KINDS: [NodeKind; 7] = [
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Interface,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Enum,
    NodeKind::Union,
];

/// Most parked references read when matching them to the definition.
pub(crate) const MAX_UNLINKED_READ: usize = 400;

/// Sources whose whole body is read for more lines naming the definition:
/// small, single-purpose spans.
const BODY_SCANNED_KINDS: [NodeKind; 7] = [
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Component,
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Property,
    NodeKind::Field,
];

/// Most linked bodies read for those other lines. A symbol with more
/// dependents than this lists each one at its linked line anyway.
const MAX_BODIES_SCANNED: usize = 100;

/// How a language writes comments and strings, for telling a use of a name
/// from prose about it.
struct Syntax {
    /// Line-comment openers.
    line: &'static [&'static str],
    /// Block openers and their closers, checked before line comments (`--[[`
    /// before `--`).
    block: &'static [(&'static str, &'static str)],
    /// Single-line string delimiters.
    quotes: &'static [u8],
}

const C_STYLE: Syntax = Syntax {
    line: &["//"],
    block: &[("/*", "*/")],
    quotes: b"\"'",
};

const C_STYLE_TRIPLE: Syntax = Syntax {
    line: &["//"],
    block: &[("/*", "*/"), ("\"\"\"", "\"\"\"")],
    quotes: b"\"'",
};

const GO: Syntax = Syntax {
    line: &["//"],
    block: &[("/*", "*/")],
    quotes: b"\"'`",
};

const RUST: Syntax = Syntax {
    line: &["//"],
    block: &[("/*", "*/")],
    quotes: b"\"",
};

const PHP: Syntax = Syntax {
    line: &["//", "#"],
    block: &[("/*", "*/")],
    quotes: b"\"'",
};

const PYTHON: Syntax = Syntax {
    line: &["#"],
    block: &[("\"\"\"", "\"\"\""), ("'''", "'''")],
    quotes: b"\"'",
};

const RUBY: Syntax = Syntax {
    line: &["#"],
    block: &[("=begin", "=end")],
    quotes: b"\"'",
};

const R: Syntax = Syntax {
    line: &["#"],
    block: &[],
    quotes: b"\"'",
};

const NIX: Syntax = Syntax {
    line: &["#"],
    block: &[("/*", "*/")],
    quotes: b"\"",
};

const TERRAFORM: Syntax = Syntax {
    line: &["#", "//"],
    block: &[("/*", "*/")],
    quotes: b"\"",
};

const LUA: Syntax = Syntax {
    line: &["--"],
    block: &[("--[[", "]]")],
    quotes: b"\"'",
};

const ERLANG: Syntax = Syntax {
    line: &["%"],
    block: &[],
    quotes: b"\"",
};

const TEMPLATE: Syntax = Syntax {
    line: &["//"],
    block: &[("/*", "*/"), ("<!--", "-->")],
    quotes: b"",
};

/// The syntax of `language` (upstream `SYNTAX`), or `None` for one scanned as
/// written: its comments and strings count, as they would for grep. Template
/// languages (Vue, Svelte, Astro) keep their quotes, since a template's
/// attribute string holds code (`:href="toValidURL(link)"`); Rust's `'`
/// opens a lifetime. CFML is scanned as written: its tag files are no
/// script.
fn syntax_of(language: Language) -> Option<&'static Syntax> {
    Some(match language {
        Language::TypeScript
        | Language::JavaScript
        | Language::Tsx
        | Language::Jsx
        | Language::ArkTs
        | Language::C
        | Language::Cpp
        | Language::ObjC
        | Language::CSharp
        | Language::Solidity => &C_STYLE,
        Language::Java | Language::Kotlin | Language::Scala | Language::Swift | Language::Dart => {
            &C_STYLE_TRIPLE
        }
        Language::Go => &GO,
        Language::Rust => &RUST,
        Language::Php => &PHP,
        Language::Python => &PYTHON,
        Language::Ruby => &RUBY,
        Language::R => &R,
        Language::Nix => &NIX,
        Language::Terraform => &TERRAFORM,
        Language::Lua | Language::Luau => &LUA,
        Language::Erlang => &ERLANG,
        Language::Vue | Language::Svelte | Language::Astro => &TEMPLATE,
        _ => return None,
    })
}

/// Whether `c` continues an identifier: a name inside a longer one is not
/// that name.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Whether `text` names `name` as a whole word: not inside a longer
/// identifier, in any script (upstream `wholeNamePattern`).
fn names_whole(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_name_char(c));
        let after = text[end..].chars().next().is_none_or(|c| !is_name_char(c));
        if before && after {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// The lines in `from..=to` whose CODE names `name`, not a comment, a
/// docstring or a string literal about it (upstream `codeMentionLines`). An
/// open block comment or docstring carries from one line to the next; a
/// scan starts outside one.
fn code_mention_lines(
    lines: &[String],
    from: i64,
    to: i64,
    name: &str,
    language: Option<Language>,
) -> Vec<i64> {
    let syntax = language.and_then(syntax_of);
    let mut found = Vec::new();
    let mut open: Option<&'static str> = None;
    let last = to.min(i64::try_from(lines.len()).unwrap_or(i64::MAX));
    for line in from.max(1)..=last {
        let text = &lines[usize::try_from(line - 1).unwrap_or_default()];
        let Some(syntax) = syntax else {
            if names_whole(text, name) {
                found.push(line);
            }
            continue;
        };
        // Cheap reject first: most lines don't name it at all, but a block
        // that opens on one must still be tracked.
        if !names_whole(text, name)
            && open.is_none()
            && !syntax.block.iter().any(|(opener, _)| text.contains(opener))
        {
            continue;
        }
        if names_whole(&code_of(text, syntax, &mut open), name) {
            found.push(line);
        }
    }
    found
}

/// `line` with its comments and strings blanked, given the block `open` it
/// starts in (upstream `codeOf`). Every delimiter is ASCII, so each cut
/// falls on a character boundary.
fn code_of(line: &str, syntax: &Syntax, open: &mut Option<&'static str>) -> String {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    'scan: while i < bytes.len() {
        if let Some(close) = *open {
            let Some(at) = line[i..].find(close) else {
                return out;
            };
            i += at + close.len();
            *open = None;
            out.push(' ');
            continue;
        }
        for (opener, close) in syntax.block {
            if line[i..].starts_with(opener) {
                *open = Some(close);
                i += opener.len();
                continue 'scan;
            }
        }
        if syntax
            .line
            .iter()
            .any(|opener| line[i..].starts_with(opener))
        {
            return out;
        }
        let byte = bytes[i];
        if syntax.quotes.contains(&byte) {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != byte {
                j += if bytes[j] == b'\\' { 2 } else { 1 };
            }
            if j >= bytes.len() {
                // An unclosed string runs to the end of the line.
                return out;
            }
            i = j + 1;
            out.push(' ');
            continue;
        }
        let c = line[i..].chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// The end line of `node`'s span: its start when the index records none.
fn end_line(node: &Node) -> i64 {
    node.end_line.max(node.start_line)
}

/// The innermost symbol of `nodes` (one file's) whose span holds `line`, or
/// `None` at file level (upstream `innermostOwner`). The narrowest span
/// wins; on a tie, the later start (the nested one).
fn innermost_owner(nodes: &[Node], line: i64) -> Option<&Node> {
    let mut best: Option<&Node> = None;
    for node in nodes {
        if !OWNER_KINDS.contains(&node.kind) || node.start_line > line || end_line(node) < line {
            continue;
        }
        let Some(held) = best else {
            best = Some(node);
            continue;
        };
        let span = end_line(node) - node.start_line;
        let held_span = end_line(held) - held.start_line;
        if span < held_span || (span == held_span && node.start_line > held.start_line) {
            best = Some(node);
        }
    }
    best
}

/// The class-like symbol `def` is a member of, or `None` for a top-level
/// definition (upstream `memberContainer`), read from `def`'s incoming
/// `contains` edges.
fn member_container(store: &Store, incoming: &[Edge]) -> anyhow::Result<Option<Node>> {
    for edge in incoming.iter().filter(|e| e.kind == EdgeKind::Contains) {
        if let Some(parent) = store.node_by_id(&edge.source)?
            && MEMBER_CONTAINER_KINDS.contains(&parent.kind)
        {
            return Ok(Some(parent));
        }
    }
    Ok(None)
}

/// The nodes `id` contains, in source order.
fn children(store: &Store, id: &str) -> anyhow::Result<Vec<Node>> {
    let ids: Vec<String> = store
        .edges_by_source_kind(id, Some(EdgeKind::Contains))?
        .into_iter()
        .map(|edge| edge.target)
        .collect();
    let mut nodes: Vec<Node> = store.nodes_by_ids(&ids)?.into_values().collect();
    nodes.sort_by(|a, b| {
        (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
    });
    Ok(nodes)
}

/// What code writes in front of `def`'s name to mean it, and nothing else,
/// from elsewhere (upstream `homeQualifiers`): a member's class
/// (`BaseModelAdmin.to_field_allowed`), or a Go top-level name's package
/// (`binding.Query`, by the file's `package` clause). A module name is left
/// out: `config.get(…)` is as often a dict that happens to be called
/// `config`.
fn home_qualifiers(host: &impl OneSymbolHost, def: &Node, container: Option<&Node>) -> Vec<String> {
    if let Some(container) = container {
        return vec![container.name.clone()];
    }
    if def.language != Language::Go {
        return Vec::new();
    }
    host.go_package(&def.file_path).into_iter().collect()
}

/// [`collect_reference_sites`]'s working state for one definition.
struct SiteCollector<'h, H> {
    host: &'h H,
    /// The definition's own members: one naming it (a Go receiver, a
    /// `self: Foo` annotation) is part of it, not something that depends on
    /// it.
    own_members: HashSet<String>,
    /// Each file's nodes, in source order, read once.
    file_nodes: HashMap<String, Rc<Vec<Node>>>,
    /// One site per file and line.
    by_line: HashMap<(String, i64), ReferenceSite>,
}

impl<H: OneSymbolHost> SiteCollector<'_, H> {
    fn nodes_in(&mut self, file_path: &str) -> Rc<Vec<Node>> {
        if let Some(nodes) = self.file_nodes.get(file_path) {
            return Rc::clone(nodes);
        }
        let mut nodes = self
            .host
            .store()
            .nodes_by_file_path(file_path)
            .unwrap_or_default();
        nodes.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let nodes = Rc::new(nodes);
        self.file_nodes
            .insert(file_path.to_string(), Rc::clone(&nodes));
        nodes
    }

    /// The narrowest symbol holding `line` in `source`'s file: a call edge's
    /// source IS the caller, but a reference from a class may sit in one of
    /// its methods.
    fn owner_at(&mut self, source: &Node, line: i64) -> Node {
        if matches!(
            source.kind,
            NodeKind::Function | NodeKind::Method | NodeKind::Component
        ) {
            return source.clone();
        }
        let nodes = self.nodes_in(&source.file_path);
        innermost_owner(&nodes, line).unwrap_or(source).clone()
    }

    /// Keeps `site` unless its line holds one already: when two relations
    /// land on one line, the one listed first keeps it.
    fn add(&mut self, site: ReferenceSite) {
        if site.relation == Relation::Uses
            && site
                .owner
                .as_ref()
                .is_some_and(|owner| self.own_members.contains(&owner.id))
        {
            return;
        }
        let key = (site.file_path.clone(), site.line);
        match self.by_line.get(&key) {
            Some(held) if held.relation <= site.relation => {}
            _ => {
                self.by_line.insert(key, site);
            }
        }
    }

    fn has_line(&self, file_path: &str, line: i64) -> bool {
        self.by_line.contains_key(&(file_path.to_string(), line))
    }
}

/// Every site that refers to `def` (upstream `collectReferenceSites`; the
/// module docs say where the lines come from).
fn collect_reference_sites(
    host: &impl OneSymbolHost,
    def: &Node,
    limits: ReadLimits,
) -> anyhow::Result<SymbolReferences> {
    let store = host.store();
    let mut incoming = store.edges_by_target_kind(&def.id, None)?;
    // Edge rows come in storage order; the answer must not depend on it.
    incoming.sort_by(|a, b| {
        (&a.source, a.kind.as_str(), a.line, a.col).cmp(&(
            &b.source,
            b.kind.as_str(),
            b.line,
            b.col,
        ))
    });
    let container = member_container(store, &incoming)?;
    let linked: Vec<(&Edge, Relation)> = incoming
        .iter()
        .filter_map(|edge| Relation::of_edge(edge.kind).map(|relation| (edge, relation)))
        .collect();
    let mut source_ids: Vec<String> = linked.iter().map(|(edge, _)| edge.source.clone()).collect();
    source_ids.sort_unstable();
    source_ids.dedup();
    let sources = store.nodes_by_ids(&source_ids)?;
    let mut collector = SiteCollector {
        host,
        own_members: children(store, &def.id)?
            .into_iter()
            .map(|child| child.id)
            .collect(),
        file_nodes: HashMap::new(),
        by_line: HashMap::new(),
    };

    let mut importing_files: Vec<String> = Vec::new();
    // Files some symbol (not just the file's imports) is linked from.
    let mut files_with_symbol_sites: HashSet<String> = HashSet::new();
    // Linked functions and values whose other lines naming the definition
    // are uses too.
    let mut bodies_to_scan: Vec<&Node> = Vec::new();
    let mut body_ids: HashSet<&str> = HashSet::new();
    for (edge, relation) in &linked {
        let Some(source) = sources.get(&edge.source) else {
            continue;
        };
        let file_path = &source.file_path;
        let at_file_level = source.kind == NodeKind::File;
        if *relation == Relation::Imports && !importing_files.contains(file_path) {
            importing_files.push(file_path.clone());
        }
        if !at_file_level {
            files_with_symbol_sites.insert(file_path.clone());
        }
        if let Some(line) = edge.line.filter(|line| *line > 0) {
            let owner = (!at_file_level).then(|| collector.owner_at(source, line));
            collector.add(ReferenceSite {
                relation: *relation,
                file_path: file_path.clone(),
                line,
                owner,
                edge: Some((*edge).clone()),
            });
            if BODY_SCANNED_KINDS.contains(&source.kind)
                && matches!(
                    relation,
                    Relation::Calls | Relation::Uses | Relation::Instantiates
                )
                && bodies_to_scan.len() < MAX_BODIES_SCANNED
                && body_ids.insert(&source.id)
            {
                bodies_to_scan.push(source);
            }
            continue;
        }
        if at_file_level {
            collector.add(ReferenceSite {
                relation: *relation,
                file_path: file_path.clone(),
                line: 0,
                owner: None,
                edge: Some((*edge).clone()),
            });
            continue;
        }
        // No line on the edge: find the name in the referring symbol's code
        // (not a comment or a string about it).
        let hits = host.lines(file_path).map_or_else(Vec::new, |lines| {
            code_mention_lines(
                &lines,
                source.start_line,
                end_line(source),
                &def.name,
                Some(source.language),
            )
        });
        for &line in &hits {
            let owner = collector.owner_at(source, line);
            collector.add(ReferenceSite {
                relation: *relation,
                file_path: file_path.clone(),
                line,
                owner: Some(owner),
                edge: Some((*edge).clone()),
            });
        }
        if hits.is_empty() {
            collector.add(ReferenceSite {
                relation: *relation,
                file_path: file_path.clone(),
                line: 0,
                owner: Some(source.clone()),
                edge: Some((*edge).clone()),
            });
        }
    }

    if container.is_none() {
        // The rest of a linked function's lines that name the definition: a
        // type annotation beside the call the edge records, a second read of
        // a constant. The function is already a dependent; these are its
        // other lines to edit.
        for source in &bodies_to_scan {
            let Some(lines) = host.lines(&source.file_path) else {
                continue;
            };
            for line in code_mention_lines(
                &lines,
                source.start_line,
                end_line(source),
                &def.name,
                Some(source.language),
            ) {
                if collector.has_line(&source.file_path, line) {
                    continue;
                }
                let owner = collector.owner_at(source, line);
                collector.add(ReferenceSite {
                    relation: Relation::Uses,
                    file_path: source.file_path.clone(),
                    line,
                    owner: Some(owner),
                    edge: None,
                });
            }
        }

        // Uses a file that imports the name makes of it when the import is
        // the only edge it has (a constant read inside a function the
        // extractor tied to the file alone). Only for a definition whose
        // name is its own: a member's name (`update`) is in every file that
        // calls some other type's `update`.
        let scanned: Vec<&String> = importing_files
            .iter()
            .filter(|file| **file != def.file_path && !files_with_symbol_sites.contains(*file))
            .take(limits.max_scanned_files)
            .collect();
        for file_path in scanned {
            let Some(lines) = host.lines(file_path) else {
                continue;
            };
            let nodes = collector.nodes_in(file_path);
            let language = nodes.first().map(|n| n.language);
            for line in code_mention_lines(&lines, 1, i64::MAX, &def.name, language) {
                if collector.has_line(file_path, line) {
                    continue;
                }
                collector.add(ReferenceSite {
                    relation: Relation::Uses,
                    file_path: file_path.clone(),
                    line,
                    owner: innermost_owner(&nodes, line).cloned(),
                    edge: None,
                });
            }
        }
    }

    // Parked references written as this definition's (`binding.Query`):
    // sites.
    let written: Vec<String> = home_qualifiers(host, def, container.as_ref())
        .iter()
        .flat_map(|home| {
            [
                format!("{home}.{}", def.name),
                format!("{home}::{}", def.name),
            ]
        })
        .collect();
    if !written.is_empty() {
        let mut written_as_this = store.unresolved_refs_by_names(&written)?;
        written_as_this.sort_by(|a, b| {
            (&a.file_path, a.line, a.col, a.id).cmp(&(&b.file_path, b.line, b.col, b.id))
        });
        written_as_this.truncate(MAX_UNLINKED_READ);
        let mut from_ids: Vec<String> = written_as_this
            .iter()
            .map(|r| r.from_node_id.clone())
            .collect();
        from_ids.sort_unstable();
        from_ids.dedup();
        let owners = store.nodes_by_ids(&from_ids)?;
        for reference in &written_as_this {
            if reference.reference_kind == EdgeKind::Imports {
                continue;
            }
            let from = owners.get(&reference.from_node_id);
            let file_path = if reference.file_path.is_empty() {
                match from {
                    Some(from) => from.file_path.clone(),
                    None => continue,
                }
            } else {
                reference.file_path.clone()
            };
            let owner = match from {
                Some(from) if from.kind != NodeKind::File => {
                    Some(collector.owner_at(from, reference.line))
                }
                _ => {
                    let nodes = collector.nodes_in(&file_path);
                    innermost_owner(&nodes, reference.line).cloned()
                }
            };
            collector.add(ReferenceSite {
                relation: Relation::of_reference(reference.reference_kind),
                file_path,
                line: reference.line,
                owner,
                edge: None,
            });
        }
    }

    let mut unlinked = Vec::new();
    let mut unlinked_total = 0;
    if limits.unlinked_limit > 0 {
        // Never fail an answer over the unlinked list.
        if let Ok(found) = host.unlinked_named(&def.name) {
            let (refs, total) = &*found;
            // A reference that is already a site (linked one way, parked
            // another, or written as this definition's) is not unlinked.
            let window = &refs[..refs
                .len()
                .min(MAX_UNLINKED_READ.min(limits.unlinked_limit + collector.by_line.len()))];
            let is_site = |r: &UnresolvedRef| collector.has_line(&r.file_path, r.line);
            unlinked = window
                .iter()
                .filter(|r| !is_site(r))
                .take(limits.unlinked_limit)
                .cloned()
                .collect();
            let sites = window.iter().filter(|r| is_site(r)).count();
            unlinked_total = unlinked.len().max(total.saturating_sub(sites));
        }
    }

    let mut sites: Vec<ReferenceSite> = collector.by_line.into_values().collect();
    sites.sort_by(|a, b| {
        (a.relation, &a.file_path, a.line).cmp(&(b.relation, &b.file_path, b.line))
    });
    Ok(SymbolReferences {
        sites,
        unlinked,
        unlinked_total,
    })
}

// === The answer =============================================================

/// List caps, halved until the answer fits.
#[derive(Debug, Clone, Copy)]
struct Caps {
    sites: usize,
    test_files: usize,
    /// Tests named across all test files.
    test_owners: usize,
    unlinked: usize,
    holders: usize,
    holder_sites: usize,
    callees: usize,
    members: usize,
}

const FULL_CAPS: Caps = Caps {
    sites: 40,
    test_files: 12,
    test_owners: 60,
    unlinked: 10,
    holders: 3,
    holder_sites: 8,
    callees: 12,
    members: 80,
};

impl Caps {
    fn halved(self) -> Self {
        let h = |n: usize, min: usize| min.max(n / 2);
        Self {
            sites: h(self.sites, 5),
            test_files: h(self.test_files, 3),
            test_owners: h(self.test_owners, 10),
            unlinked: h(self.unlinked, 3),
            holders: h(self.holders, 1),
            holder_sites: h(self.holder_sites, 3),
            callees: h(self.callees, 4),
            members: h(self.members, 15),
        }
    }
}

/// Lines listed for one test before `+N more`.
const MAX_LINES_PER_TEST: usize = 5;

/// The longest line text a site quotes before it is cut.
const MAX_SITE_TEXT: usize = 160;

/// Kinds whose uses are worth one more hop: a value that hands the
/// definition on.
const HOLDER_KINDS: [NodeKind; 4] = [
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Property,
    NodeKind::Field,
];

/// Callable kinds: these get their callees listed.
const CALLABLE_KINDS: [NodeKind; 3] = [NodeKind::Function, NodeKind::Method, NodeKind::Component];

/// Languages that write a member path with `::` (everyone else reads `.`).
const DOUBLE_COLON_LANGUAGES: [Language; 4] =
    [Language::Rust, Language::Cpp, Language::C, Language::Php];

/// `BaseModelAdmin.to_field_allowed`: a symbol the way its language spells
/// a member path (upstream `displayName`), escaped for text output.
fn display_name(node: &Node) -> String {
    let qualified = if node.qualified_name.is_empty() {
        &node.name
    } else {
        &node.qualified_name
    };
    let shown = if DOUBLE_COLON_LANGUAGES.contains(&node.language) {
        qualified.clone()
    } else {
        qualified.replace("::", ".")
    };
    escape_name(&shown).into_owned()
}

/// `text` as inline code, whatever backticks it holds.
fn inline_code(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// One source line as an answer shows it: trimmed, and cut when long.
fn site_text(lines: Option<&[String]>, line: i64) -> Option<String> {
    let lines = lines?;
    let index = usize::try_from(line).ok()?.checked_sub(1)?;
    let text = lines.get(index)?.trim();
    if text.is_empty() {
        return None;
    }
    if text.chars().count() > MAX_SITE_TEXT {
        let cut: String = text.chars().take(MAX_SITE_TEXT - 1).collect();
        return Some(format!("{cut}…"));
    }
    Some(text.to_string())
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// `src/a.ts:4`: a stored path as text output writes it, with a line when
/// it has one.
fn location(file_path: &str, line: i64) -> String {
    if line > 0 {
        format!("{}:{line}", escape_name(file_path))
    } else {
        escape_name(file_path).into_owned()
    }
}

/// The sizes a one-symbol answer works within: the project tier's explore
/// ceiling and the share of it the definitions' bodies may take.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnswerSize {
    /// Hard cap on the answer, in bytes.
    pub(crate) max_chars: usize,
    /// Source the definitions' bodies may take, together.
    pub(crate) body_chars: usize,
}

/// One rendered answer (upstream `OneSymbolAnswer`).
#[derive(Debug, Clone)]
pub(crate) struct OneSymbolAnswer {
    pub(crate) text: String,
    /// Every file the answer reads from: each definition's file, the files
    /// of the sites it lists, of the uses it lists for a value holding the
    /// definition, and of the same-named references it lists. While
    /// auto-sync is off, one of them changed since its last sync refuses
    /// the answer, as it does any graph answer (upstream #1959).
    pub(crate) files: BTreeSet<String>,
}

/// The answer for `defs` ([`one_symbol_definitions`]), or `None` when a
/// definition's own file can't be read or changed since it was indexed:
/// explore's ranked answer then answers, with its handling for such files
/// (upstream `renderOneSymbolAnswer`).
pub(crate) fn render_one_symbol_answer(
    host: &impl OneSymbolHost,
    size: AnswerSize,
    name: &str,
    defs: &[Node],
) -> anyhow::Result<Option<OneSymbolAnswer>> {
    if defs.iter().any(|def| host.lines(&def.file_path).is_none()) {
        return Ok(None);
    }
    let collected = defs
        .iter()
        .map(|def| {
            collect_reference_sites(
                host,
                def,
                ReadLimits {
                    unlinked_limit: FULL_CAPS.unlinked,
                    max_scanned_files: 200,
                },
            )
            .map(|refs| (def, refs))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let mut caps = FULL_CAPS;
    let mut body_chars = size.body_chars;
    let mut memo = Memo::default();
    let mut attempt = 0;
    loop {
        let mut answer = compose(host, &mut memo, name, &collected, caps, body_chars);
        if answer.text.len() <= size.max_chars {
            return Ok(Some(answer));
        }
        if attempt >= 4 {
            answer.text = cut_at_line(&answer.text, size.max_chars);
            return Ok(Some(answer));
        }
        attempt += 1;
        caps = caps.halved();
        body_chars = body_chars * 7 / 10;
    }
}

/// `text` cut at the last line end that fits `max`, with a note saying so.
fn cut_at_line(text: &str, max: usize) -> String {
    let mut end = max.saturating_sub(40).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    let kept = match cut.rfind('\n') {
        Some(at) if at > 0 => &cut[..at],
        _ => cut,
    };
    format!("{kept}\n… (cut to fit the answer's size limit)")
}

/// Lookups that don't depend on the caps, kept across the shrink-to-fit
/// attempts.
#[derive(Default)]
struct Memo {
    holders: HashMap<String, Option<SymbolReferences>>,
    test_notes: HashMap<String, String>,
    callees: HashMap<String, Vec<CallSiteRow>>,
}

fn compose(
    host: &impl OneSymbolHost,
    memo: &mut Memo,
    name: &str,
    collected: &[(&Node, SymbolReferences)],
    caps: Caps,
    body_chars: usize,
) -> OneSymbolAnswer {
    let mut out: Vec<String> = Vec::new();
    let mut files = BTreeSet::new();
    let per_def_body = body_chars / collected.len().max(1);
    let per_def_caps = if collected.len() == 1 {
        caps
    } else {
        caps.halved()
    };
    if collected.len() > 1 {
        out.push(format!(
            "**{} definitions named `{}`** — each with every place that depends on it.",
            collected.len(),
            escape_name(name)
        ));
        out.push(String::new());
    }
    for (index, (def, refs)) in collected.iter().enumerate() {
        if index > 0 {
            out.push("---".to_string());
            out.push(String::new());
        }
        render_definition(
            host,
            memo,
            def,
            refs,
            per_def_caps,
            per_def_body,
            &mut out,
            &mut files,
        );
    }
    OneSymbolAnswer {
        text: collapse_blank_runs(&out.join("\n")).trim_end().to_string(),
        files,
    }
}

/// `text` with every run of three or more line ends cut to two.
fn collapse_blank_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run > 2 {
                continue;
            }
        } else {
            run = 0;
        }
        out.push(c);
    }
    out
}

/// Whether `site` sits in test code: by its symbol, or by its file at file
/// level.
fn is_test_site(host: &impl OneSymbolHost, site: &ReferenceSite) -> bool {
    match &site.owner {
        Some(owner) => host.is_test(owner),
        None => is_test_path(&site.file_path),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_definition(
    host: &impl OneSymbolHost,
    memo: &mut Memo,
    def: &Node,
    refs: &SymbolReferences,
    caps: Caps,
    body_chars: usize,
    out: &mut Vec<String>,
    files: &mut BTreeSet<String>,
) {
    let store = host.store();
    files.insert(def.file_path.clone());
    let end = end_line(def);
    let span = if end > def.start_line {
        format!("{}-{end}", def.start_line)
    } else {
        def.start_line.to_string()
    };

    let (tests, production): (Vec<&ReferenceSite>, Vec<&ReferenceSite>) =
        refs.sites.iter().partition(|site| is_test_site(host, site));
    // A test file's import of the name says nothing its uses don't.
    let tests: Vec<&ReferenceSite> = tests
        .into_iter()
        .filter(|s| !s.relation.is_entry())
        .collect();
    let usage_sites: Vec<&ReferenceSite> = production
        .iter()
        .copied()
        .filter(|s| !s.relation.is_entry())
        .collect();
    let usage_files: HashSet<&str> = usage_sites.iter().map(|s| s.file_path.as_str()).collect();
    let kind_label = def.kind.as_str().replace('_', " ");
    let summary = if !usage_sites.is_empty() {
        let verb = if usage_sites.len() == 1 {
            "depends"
        } else {
            "depend"
        };
        let in_tests = if tests.is_empty() {
            String::new()
        } else {
            format!(", plus {} in tests", plural(tests.len(), "site"))
        };
        format!(
            "{} in {} {verb} on it{in_tests}",
            plural(usage_sites.len(), "site"),
            plural(usage_files.len(), "file")
        )
    } else if !tests.is_empty() {
        format!(
            "no references outside tests; {} in tests",
            plural(tests.len(), "site")
        )
    } else if refs.unlinked_total > 0 {
        "no reference the index could tie to it; same-named ones it could not tie to any definition are listed below".to_string()
    } else {
        "nothing in the index refers to it".to_string()
    };
    let member_names: HashSet<String> = if MEMBER_CONTAINER_KINDS.contains(&def.kind) {
        children(store, &def.id)
            .unwrap_or_default()
            .into_iter()
            .map(|child| child.name)
            .collect()
    } else {
        HashSet::new()
    };
    out.push(format!(
        "**`{}`** ({kind_label}) — defined at `{}`; {summary}.",
        display_name(def),
        location(&def.file_path, def.start_line)
    ));
    out.push(String::new());

    // The definition's source.
    let lines = host.lines(&def.file_path).unwrap_or_default();
    out.push(format!(
        "**`{}`** — `{}`, line{} {span}",
        escape_name(&def.file_path),
        def.name,
        if end > def.start_line { "s" } else { "" }
    ));
    out.push(String::new());
    let body = definition_source(host, def, &lines, body_chars, caps.members);
    let language = match def.language {
        Language::Unknown => "",
        language => language.as_str(),
    };
    out.push(format!("```{language}"));
    out.push(body.text);
    out.push("```".to_string());
    if let Some(note) = body.note {
        out.push(note);
    }
    out.push(String::new());
    match body.cut {
        Some(true) => {
            out.push(format!(
                "> Some file sections were trimmed for size: the rest of `{}` is one `codegraph_explore` (or `codegraph_node`) away, with the line range named where the body stops.",
                def.name
            ));
            out.push(String::new());
        }
        Some(false) => {
            out.push(format!(
                "> Some file sections were trimmed for size: `codegraph_node` returns the whole of `{}`.",
                def.name
            ));
            out.push(String::new());
        }
        None => {}
    }

    // Production sites, by relation.
    let listed = &usage_sites[..usage_sites.len().min(caps.sites)];
    let mut holders = 0;
    for relation in [
        Relation::Extends,
        Relation::Implements,
        Relation::Overrides,
        Relation::Instantiates,
        Relation::Calls,
        Relation::Uses,
    ] {
        let group: Vec<&&ReferenceSite> =
            listed.iter().filter(|s| s.relation == relation).collect();
        if group.is_empty() {
            continue;
        }
        let all: Vec<&&ReferenceSite> = usage_sites
            .iter()
            .filter(|s| s.relation == relation)
            .collect();
        let group_files: HashSet<&str> = all.iter().map(|s| s.file_path.as_str()).collect();
        out.push(format!(
            "**{}** ({}, {})",
            relation.title(),
            plural(all.len(), "site"),
            plural(group_files.len(), "file")
        ));
        for site in group {
            files.insert(site.file_path.clone());
            out.push(format!(
                "- {}{}",
                site_line(host, site),
                redefined_note(store, site, &member_names)
            ));
            if holders < caps.holders
                && let Some(owner) = &site.owner
                && HOLDER_KINDS.contains(&owner.kind)
                && owner.id != def.id
                && let Some(next) = holder_line(host, memo, owner, caps.holder_sites, files)
            {
                out.push(format!("  - {next}"));
                holders += 1;
            }
        }
        out.push(String::new());
    }
    if usage_sites.len() > listed.len() {
        let rest = &usage_sites[listed.len()..];
        let by_file = count_by_file(rest);
        let shown = by_file
            .iter()
            .take(12)
            .map(|(file, n)| format!("`{}` ({n})", escape_name(file)))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!(
            "+{} in {}: {shown}{}",
            plural(rest.len(), "more site"),
            plural(by_file.len(), "file"),
            if by_file.len() > 12 { ", …" } else { "" }
        ));
        out.push(String::new());
    }

    // Imports and re-exports: where the name enters a file. The uses are
    // above.
    let entries: Vec<&&ReferenceSite> = production
        .iter()
        .filter(|s| s.relation.is_entry())
        .collect();
    if !entries.is_empty() {
        let shown = entries
            .iter()
            .take(caps.sites)
            .map(|s| format!("`{}`", location(&s.file_path, s.line)))
            .collect::<Vec<_>>()
            .join(", ");
        let more = if entries.len() > caps.sites {
            format!(", +{} more", entries.len() - caps.sites)
        } else {
            String::new()
        };
        out.push(format!("**Imported or re-exported in** {shown}{more}"));
        out.push(String::new());
    }

    // Test sites: where, compactly.
    if !tests.is_empty() {
        render_tests(&tests, caps, out);
    } else if !usage_sites.is_empty() {
        // No test names it: say whether tests reach it through its
        // dependents.
        let note = memo
            .test_notes
            .entry(def.id.clone())
            .or_insert_with(|| {
                let mut seen = HashSet::new();
                let dependents: Vec<Node> = usage_sites
                    .iter()
                    .filter_map(|s| s.owner.as_ref())
                    .filter(|owner| seen.insert(owner.id.clone()))
                    .cloned()
                    .collect();
                if dependents.is_empty() {
                    String::new()
                } else {
                    host.tests_through_callers(&dependents)
                }
            })
            .clone();
        if !note.is_empty() {
            out.push(format!("**Tests** — none refer to it directly; {note}."));
            out.push(String::new());
        }
    }

    // Same-named references the resolver could not tie to a definition.
    if !refs.unlinked.is_empty() {
        render_unlinked(
            host,
            def,
            &refs.unlinked,
            refs.unlinked_total,
            caps.unlinked,
            out,
            files,
        );
    }

    // What it calls.
    if CALLABLE_KINDS.contains(&def.kind) {
        let callees = memo.callees.entry(def.id.clone()).or_insert_with(|| {
            GraphTraverser::new(store)
                .get_call_sites(&def.id, CallSiteDirection::Callees)
                .map(|rows| rows.into_iter().filter(|row| !row.recursive).collect())
                .unwrap_or_default()
        });
        if !callees.is_empty() {
            let shown = callees
                .iter()
                .take(caps.callees)
                .map(|row| {
                    let synth = row
                        .edges
                        .first()
                        .and_then(|edge| host.synth_note(edge))
                        .map(|tag| format!(" [{tag}]"))
                        .unwrap_or_default();
                    format!(
                        "`{}` (`{}`){synth}",
                        display_name(&row.node),
                        location(&row.node.file_path, row.node.start_line)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let more = if callees.len() > caps.callees {
                format!(", +{} more", callees.len() - caps.callees)
            } else {
                String::new()
            };
            out.push(format!("**Calls** {shown}{more}"));
            out.push(String::new());
        }
    }

    let total = usage_sites.len() + tests.len();
    let unlinked_part = if refs.unlinked_total > 0 {
        ", plus the same-named references it could not tie to a definition"
    } else {
        ""
    };
    out.push(if total == 0 && refs.unlinked_total == 0 {
        format!("> The index holds no reference to `{}` anywhere in the code.", def.name)
    } else if total == 1 {
        format!(
            "> This is the one place the index holds that refers to `{}`, with its line{unlinked_part}. Treat this as the grep for the name and a Read of the site.",
            def.name
        )
    } else {
        format!(
            "> These are all {total} places the index holds that refer to `{}`, each with its line{unlinked_part}. Treat this as the grep for the name and a Read of every site.",
            def.name
        )
    });
    out.push(String::new());
}

/// The **In tests** list: each test file, and in it each test by name with
/// its lines, while the answer has room. "Who calls X?" about a function
/// only tests call is a list of them.
fn render_tests(tests: &[&ReferenceSite], caps: Caps, out: &mut Vec<String>) {
    let mut by_file: Vec<(&str, Vec<&ReferenceSite>)> = Vec::new();
    for &site in tests {
        match by_file.iter_mut().find(|(file, _)| *file == site.file_path) {
            Some((_, sites)) => sites.push(site),
            None => by_file.push((site.file_path.as_str(), vec![site])),
        }
    }
    by_file.sort_by(|a, b| a.0.cmp(b.0));
    out.push(format!(
        "**In tests** ({}, {})",
        plural(tests.len(), "site"),
        plural(by_file.len(), "file")
    ));
    let line_list = |lines: &[i64]| {
        let shown = lines
            .iter()
            .take(MAX_LINES_PER_TEST)
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if lines.len() > MAX_LINES_PER_TEST {
            format!("{shown}, +{} more", lines.len() - MAX_LINES_PER_TEST)
        } else {
            shown
        }
    };
    let mut named = 0;
    for (file_path, sites) in by_file.iter().take(caps.test_files) {
        let mut sites = sites.clone();
        sites.sort_by_key(|site| site.line);
        // Each symbol holding a test site, in line order; the file level is
        // one entry of its own.
        let mut owners: Vec<(Option<&Node>, Vec<i64>)> = Vec::new();
        for site in sites {
            let owner = site
                .owner
                .as_ref()
                .filter(|owner| owner.kind != NodeKind::File);
            let entry = match owners
                .iter()
                .position(|(held, _)| held.map(|n| &n.id) == owner.map(|n| &n.id))
            {
                Some(at) => &mut owners[at],
                None => {
                    owners.push((owner, Vec::new()));
                    owners.last_mut().expect("just pushed")
                }
            };
            if site.line > 0 && !entry.1.contains(&site.line) {
                entry.1.push(site.line);
            }
        }
        let room = caps.test_owners.saturating_sub(named);
        let shown_owners = &owners[..owners.len().min(room)];
        named += shown_owners.len();
        let shown = shown_owners
            .iter()
            .map(|(owner, lines)| match owner {
                Some(owner) if lines.is_empty() => format!("`{}`", display_name(owner)),
                Some(owner) => format!("`{}` ({})", display_name(owner), line_list(lines)),
                None => line_list(lines),
            })
            .filter(|entry| !entry.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let rest = owners.len() - shown_owners.len();
        let more = if rest > 0 {
            format!("{}+{rest} more", if shown.is_empty() { "" } else { ", " })
        } else {
            String::new()
        };
        if shown.is_empty() && more.is_empty() {
            out.push(format!("- `{}`", escape_name(file_path)));
        } else {
            out.push(format!("- `{}`: {shown}{more}", escape_name(file_path)));
        }
    }
    if by_file.len() > caps.test_files {
        out.push(format!(
            "- +{}",
            plural(by_file.len() - caps.test_files, "more file")
        ));
    }
    out.push(String::new());
}

/// For a subclass or implementer: the members it defines that the
/// definition also has, which a change to those members reaches (upstream
/// `redefinedNote`). Empty for other sites.
fn redefined_note(store: &Store, site: &ReferenceSite, member_names: &HashSet<String>) -> String {
    if member_names.is_empty() || !matches!(site.relation, Relation::Extends | Relation::Implements)
    {
        return String::new();
    }
    let Some(owner) = &site.owner else {
        return String::new();
    };
    let mut seen = HashSet::new();
    let shared: Vec<String> = children(store, &owner.id)
        .unwrap_or_default()
        .into_iter()
        .map(|child| child.name)
        .filter(|name| seen.insert(name.clone()) && member_names.contains(name))
        .collect();
    if shared.is_empty() {
        return String::new();
    }
    let shown = shared
        .iter()
        .take(10)
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if shared.len() > 10 {
        format!(", +{} more", shared.len() - 10)
    } else {
        String::new()
    };
    format!(" — also defines {shown}{more}")
}

/// `` `ModelAdmin._changeform_view` — `options.py:2070`: `if to_field and not …` ``
fn site_line(host: &impl OneSymbolHost, site: &ReferenceSite) -> String {
    let line = if site.line > 0 {
        site.line
    } else {
        site.owner.as_ref().map_or(0, |owner| owner.start_line)
    };
    let who = site
        .owner
        .as_ref()
        .map(|owner| format!("`{}` — ", display_name(owner)))
        .unwrap_or_default();
    let text = if site.line > 0 {
        let lines = host.lines(&site.file_path);
        site_text(lines.as_deref().map(Vec::as_slice), site.line)
    } else {
        None
    };
    let text = text
        .map(|text| format!(": {}", inline_code(&text)))
        .unwrap_or_default();
    let synth = site
        .edge
        .as_ref()
        .and_then(|edge| host.synth_note(edge))
        .map(|tag| format!(" [{tag}]"))
        .unwrap_or_default();
    format!("{who}`{}`{text}{synth}", location(&site.file_path, line))
}

/// One more hop for a value that holds the definition (`var Query =
/// queryBinding{}`): who uses that value. `None` when nothing does (upstream
/// `holderLine`).
fn holder_line(
    host: &impl OneSymbolHost,
    memo: &mut Memo,
    holder: &Node,
    cap: usize,
    files: &mut BTreeSet<String>,
) -> Option<String> {
    let refs = memo
        .holders
        .entry(holder.id.clone())
        .or_insert_with(|| {
            collect_reference_sites(
                host,
                holder,
                ReadLimits {
                    unlinked_limit: 0,
                    max_scanned_files: 20,
                },
            )
            .ok()
        })
        .as_ref()?;
    let uses: Vec<&ReferenceSite> = refs
        .sites
        .iter()
        .filter(|s| !s.relation.is_entry() && s.owner.as_ref().is_none_or(|o| o.id != holder.id))
        .collect();
    if uses.is_empty() {
        return None;
    }
    let (tests, production): (Vec<&ReferenceSite>, Vec<&ReferenceSite>) =
        uses.into_iter().partition(|site| is_test_site(host, site));
    let shown = production
        .iter()
        .take(cap)
        .map(|site| {
            files.insert(site.file_path.clone());
            let who = site
                .owner
                .as_ref()
                .map(|owner| format!("`{}` ", display_name(owner)))
                .unwrap_or_default();
            format!("{who}(`{}`)", location(&site.file_path, site.line))
        })
        .collect::<Vec<_>>();
    let more = if production.len() > cap {
        format!(", +{} more", production.len() - cap)
    } else {
        String::new()
    };
    let test_part = if tests.is_empty() {
        String::new()
    } else {
        format!(
            "{}{} in tests",
            if shown.is_empty() { "" } else { "; " },
            plural(tests.len(), "site")
        )
    };
    Some(format!(
        "`{}` is used by {}{more}{test_part}",
        holder.name,
        shown.join(", ")
    ))
}

fn render_unlinked(
    host: &impl OneSymbolHost,
    def: &Node,
    unlinked: &[UnresolvedRef],
    total: usize,
    cap: usize,
    out: &mut Vec<String>,
    files: &mut BTreeSet<String>,
) {
    let store = host.store();
    let mut from_ids: Vec<String> = unlinked.iter().map(|r| r.from_node_id.clone()).collect();
    from_ids.sort_unstable();
    from_ids.dedup();
    let owners = store.nodes_by_ids(&from_ids).unwrap_or_default();
    let member = store
        .edges_by_target_kind(&def.id, Some(EdgeKind::Contains))
        .ok()
        .and_then(|incoming| member_container(store, &incoming).ok().flatten())
        .is_some();
    out.push(format!(
        "**Other `{}` references the index could not tie to a definition** ({total}){}",
        def.name,
        if member {
            " — called on a value whose type it could not work out (an interface, a parameter, another type), so each may or may not reach this one:"
        } else {
            ":"
        }
    ));
    let shown = cap.min(unlinked.len());
    for reference in &unlinked[..shown] {
        let owner = owners.get(&reference.from_node_id);
        let file_path = if reference.file_path.is_empty() {
            owner.map(|o| o.file_path.as_str()).unwrap_or_default()
        } else {
            reference.file_path.as_str()
        };
        if !file_path.is_empty() {
            files.insert(file_path.to_string());
        }
        let lines = host.lines(file_path);
        let text = site_text(lines.as_deref().map(Vec::as_slice), reference.line)
            .map(|text| format!(": {}", inline_code(&text)))
            .unwrap_or_default();
        let who = owner
            .filter(|o| o.kind != NodeKind::File)
            .map(|o| format!("`{}` — ", display_name(o)))
            .unwrap_or_default();
        out.push(format!(
            "- {who}`{}`{text}",
            location(file_path, reference.line)
        ));
    }
    if total > shown {
        out.push(format!("- +{} more", total - shown));
    }
    out.push(String::new());
}

/// The files of `sites`, each once in the order first met, with how many
/// sites each holds.
fn count_by_file<'a>(sites: &[&'a ReferenceSite]) -> Vec<(&'a str, usize)> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for site in sites {
        match counts.iter_mut().find(|(file, _)| *file == site.file_path) {
            Some((_, n)) => *n += 1,
            None => counts.push((&site.file_path, 1)),
        }
    }
    counts
}

/// The definition's source as [`definition_source`] shows it.
struct DefinitionSource {
    text: String,
    note: Option<String>,
    /// The body was cut: `Some(true)` with a note naming the query for the
    /// rest, `Some(false)` with the bare gap marker.
    cut: Option<bool>,
}

/// What a cut body ends with when no query it could name reads back.
const GAP_MARKER: &str = "\n\n... (gap) ...";

/// The definition's source, line-numbered: all of it when it fits `budget`
/// (upstream `definitionSource`). A short definition (a constant, one line)
/// brings two lines either side; a long function is cut with a note naming
/// the explore query for the rest; a class too big for the budget shows its
/// head and a member list.
fn definition_source(
    host: &impl OneSymbolHost,
    def: &Node,
    lines: &[String],
    budget: usize,
    max_members: usize,
) -> DefinitionSource {
    let count = i64::try_from(lines.len()).unwrap_or(i64::MAX);
    let end = end_line(def).min(count);
    let start = def.start_line.min(end).max(1);
    let row = |line: i64| {
        let text = usize::try_from(line - 1)
            .ok()
            .and_then(|index| lines.get(index))
            .map_or("", String::as_str);
        format!("{line}\t{text}")
    };
    let numbered = |from: i64, to: i64| (from..=to).map(row).collect::<Vec<_>>().join("\n");
    if end - start <= 2 {
        let from = (start - 2).max(1);
        let to = count.min(end + 2);
        return DefinitionSource {
            text: numbered(from, to),
            note: None,
            cut: None,
        };
    }
    let whole = numbered(start, end);
    if whole.len() <= budget {
        return DefinitionSource {
            text: whole,
            note: None,
            cut: None,
        };
    }

    if MEMBER_CONTAINER_KINDS.contains(&def.kind)
        || matches!(def.kind, NodeKind::Module | NodeKind::Namespace)
    {
        let members: Vec<Node> = children(host.store(), &def.id)
            .unwrap_or_default()
            .into_iter()
            .filter(|child| !matches!(child.kind, NodeKind::Import | NodeKind::Export))
            .collect();
        if let Some(first) = members.first() {
            let head_end = (first.start_line - 1).min(start + 15).min(end).max(start);
            let member_lines = members
                .iter()
                .take(max_members)
                .map(|member| {
                    let signature = member
                        .signature
                        .as_deref()
                        .map(|signature| {
                            let shown = if signature.chars().count() > 140 {
                                format!("{}…", signature.chars().take(139).collect::<String>())
                            } else {
                                signature.to_string()
                            };
                            format!(" — {}", inline_code(&shown))
                        })
                        .unwrap_or_default();
                    format!(
                        "- `{}` ({}) :{}{signature}",
                        member.name,
                        member.kind.as_str().replace('_', " "),
                        member.start_line
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let more = if members.len() > max_members {
                format!("\n- +{} more members", members.len() - max_members)
            } else {
                String::new()
            };
            let note = format!(
                "\n**Members** ({}) — the body is {} lines; codegraph_explore `{}.<member>` returns a member's source, or `{}:<from>-<to>` a span:\n{member_lines}{more}",
                members.len(),
                end - start + 1,
                def.name,
                escape_name(&def.file_path)
            );
            return DefinitionSource {
                text: numbered(start, head_end),
                note: Some(note),
                cut: None,
            };
        }
    }
    // A long body: as many lines as fit, then, inside the block where the
    // body stops, the explore query that returns the rest.
    let mut to = start;
    let mut size = 0;
    for line in start..=end {
        let cost = row(line).len() + 1;
        if size + cost > budget && line > start {
            break;
        }
        size += cost;
        to = line;
    }
    let cut = (to < end).then(|| {
        host.elided_note(
            &def.file_path,
            &def.name,
            usize::try_from(to + 1).unwrap_or_default(),
            usize::try_from(end).unwrap_or_default(),
        )
    });
    let rest = match &cut {
        Some(Some(note)) => note.as_str(),
        Some(None) => GAP_MARKER,
        None => "",
    };
    DefinitionSource {
        text: format!("{}{rest}", numbered(start, to)),
        note: None,
        cut: cut.map(|note| note.is_some()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_naming_one_symbol_gives_that_name() {
        for (query, name) in [
            ("MODELS_MODULE_NAME", "MODELS_MODULE_NAME"),
            ("toValidURL callers", "toValidURL"),
            ("Engine.ServeHTTP callers", "Engine.ServeHTTP"),
            ("`noWritten`", "noWritten"),
            ("where is noWritten defined?", "noWritten"),
            ("who calls toValidURL()", "toValidURL"),
            ("what would break if BaseStorage changed", "BaseStorage"),
            ("(toValidURL).", "toValidURL"),
            ("`toValidURL()`:", "toValidURL"),
            ("pkg::run", "pkg::run"),
            ("寻路服务", "寻路服务"),
            // Only a lowercase word is a question word: `User` is a name.
            ("User callers", "User"),
        ] {
            assert_eq!(one_symbol_query_name(query), Some(name), "{query}");
        }
    }

    #[test]
    fn a_query_naming_none_or_several_gives_none() {
        for query in [
            "mutateElement renderScene",
            "how does the router dispatch requests",
            "callers",
            "ab",
            "src/url.ts",
            "",
            "toValidURL, normalize",
        ] {
            assert_eq!(one_symbol_query_name(query), None, "{query}");
        }
    }

    #[test]
    fn the_variable_turns_it_off_only_with_zero() {
        assert!(!ExploreSettings::from_value(Some(OsStr::new("0"))).one_symbol);
        for value in [None, Some(""), Some("1"), Some("false"), Some(" 0")] {
            assert!(
                ExploreSettings::from_value(value.map(OsStr::new)).one_symbol,
                "{value:?}"
            );
        }
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| (*line).to_string()).collect()
    }

    #[test]
    fn code_mentions_leave_out_comments_docstrings_and_strings() {
        let python = lines(&[
            "def make(request):",
            "    \"\"\"Build a Base for the request.",
            "",
            "    Any Base subclass works here.",
            "    \"\"\"",
            "    # Base is abstract, so a subclass is picked.",
            "    if not issubclass(CHOSEN, Base):",
            "        raise TypeError(\"CHOSEN must be a Base\")",
            "    return Basement(Base_x, xBase)",
        ]);
        assert_eq!(
            code_mention_lines(&python, 1, 9, "Base", Some(Language::Python)),
            [7]
        );
        let ts = lines(&[
            "/* Base",
            "   still Base */ const a = Base;",
            "const b = 'Base' + `Base`; // Base",
            "const c = $Base + Base$;",
        ]);
        assert_eq!(
            code_mention_lines(&ts, 1, 4, "Base", Some(Language::TypeScript)),
            [2, 3]
        );
        // A language with no known syntax counts every whole-word mention.
        assert_eq!(code_mention_lines(&ts, 1, 4, "Base", None), [1, 2, 3]);
        // Rust's `'` opens a lifetime, not a string.
        let rust = lines(&["fn f<'a>(x: &'a Base) {}", "let s = \"Base\";"]);
        assert_eq!(
            code_mention_lines(&rust, 1, 2, "Base", Some(Language::Rust)),
            [1]
        );
        // A name in a script without word gaps is still whole.
        let cjk = lines(&["调用(寻路);", "寻路服务();"]);
        assert_eq!(
            code_mention_lines(&cjk, 1, 2, "寻路", Some(Language::TypeScript)),
            [1]
        );
    }

    #[test]
    fn inline_code_fences_backticks_inside() {
        assert_eq!(inline_code("a"), "`a`");
        assert_eq!(inline_code("x `y` z"), "``x `y` z``");
        assert_eq!(inline_code("`tpl`"), "`` `tpl` ``");
    }

    #[test]
    fn a_long_answer_is_cut_at_a_line_end() {
        let text = "line one\nline two\nline three\n".repeat(10);
        let cut = cut_at_line(&text, 60);
        assert!(
            cut.ends_with("\n… (cut to fit the answer's size limit)"),
            "{cut}"
        );
        assert!(cut.len() <= 60, "{cut}");
        assert_eq!(collapse_blank_runs("a\n\n\n\nb\n\nc"), "a\n\nb\n\nc");
    }
}
