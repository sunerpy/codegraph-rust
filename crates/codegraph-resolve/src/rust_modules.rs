//! Rust `use` bindings by scope and module paths along the crate's module
//! tree (upstream #3014 at `4955eac9`, with the module-tree reads of #2702,
//! #2711, #2713, #2714 and #2692 it builds on).
//!
//! A file is read as text, with comments and strings blanked
//! ([`RustLayout`]): its `use`s, each with the block it is written in (a
//! function's body, a block in one; an inline `mod` and a macro's braces are
//! the module's), the modules it declares inline, and the `mod name;` lines
//! it writes. A path walks the crate's modules from the one it is written
//! in ([`walk`]): `crate::`, `self::` and `super::` as Rust reads them, a
//! module the current one declares (inline, as `name.rs` or `name/mod.rs`,
//! or one it passes on under that name), a project crate by the name its
//! manifest gives it, and the standard library or an outside crate as
//! [`Walked::Outside`]. A module's item of a name is what it declares at its
//! own level, else what its `use`s of that name bring in, else what its
//! globs do ([`module_items`]).
//!
//! The crates are the project's manifests at or above an indexed `.rs` file
//! ([`crate::rust_scope::rust_manifest_inputs`]), each with the project
//! crates it depends on ([`RustCrateGraph`]): a path dependency inside the
//! root, a workspace dependency and a renamed key all count; a path that
//! leaves the root is an outside crate, and its manifest is not read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;

use crate::pathutil;
use crate::source_facts::LineIndex;
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// Roots that name a crate of the standard library.
pub const STD_ROOTS: [&str; 4] = ["std", "core", "alloc", "proc_macro"];

/// How deep a walk through re-exports and globs goes.
const MAX_DEPTH: usize = 8;

/// The most module lookups one question keeps open, so modules that glob
/// each other end the walk.
const MAX_OPEN_LOOKUPS: usize = 32;

/// Rust items declared in a module, whose own `pub` (or its absence) says
/// who can name them.
pub(crate) fn is_module_item_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Union
            | NodeKind::TypeAlias
            | NodeKind::Trait
            | NodeKind::Constant
            | NodeKind::Variable
    )
}

fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent_dir(path: &str) -> String {
    path.rfind('/')
        .map_or_else(String::new, |at| path[..at].to_string())
}

/// `source` with its comments, and the contents of its strings, raw strings
/// and character literals, blanked to spaces: offsets and newlines stay, so
/// an offset still maps to its line and column.
pub(crate) fn blank_rust_code(source: &str) -> String {
    let mask = crate::rust_lexical::rust_code_mask(source);
    let mut out = source.as_bytes().to_vec();
    // A char's first byte decides for all of its bytes: kept whole, or a
    // space for each.
    let mut keep = true;
    for (at, byte) in out.iter_mut().enumerate() {
        if *byte & 0xC0 != 0x80 {
            keep = mask[at] || *byte == b'\n';
        }
        if !keep {
            *byte = b' ';
        }
    }
    String::from_utf8(out).expect("blanking keeps whole chars and writes spaces")
}

/// An inline `mod name { … }`, by the offsets of its braces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModBlock {
    pub(crate) name: String,
    pub(crate) open: usize,
    pub(crate) close: usize,
    /// The open brace of the inline module it is declared in; `None` for
    /// the file's own top level.
    pub(crate) parent: Option<usize>,
    /// Whether it can be told: it and every inline module around it nest
    /// no deeper than [`INLINE_MOD_MAX_DEPTH`], with a path of names no
    /// longer than [`INLINE_MOD_MAX_PATH`] bytes, and its file's module row
    /// stays within its budget ([`ROW_MAX_PER_BYTE`]). One that can't be is a
    /// module whose lookups are [`Lookup::Untold`] (its file's braces read
    /// as untrusted), a walk steps on from it to nothing, and a module row
    /// keys no entry by it: neither the module itself nor the `use`s, `mod`
    /// lines, `pub` modules and items written in it. The row's file-wide
    /// sets (`mods`, `path_mods`, `items`, `renames`, `held`) still hold
    /// what is written in it, and its declaration in a module that can be
    /// told stays.
    pub(crate) told: bool,
}

/// One binding a `use` item makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsePath {
    /// The path as written, less any `as` alias:
    /// `["crate", "sync", "watch", "Receiver"]`.
    pub(crate) segs: Vec<String>,
    /// The name it binds; `None` for a glob, which brings in its module's.
    pub(crate) local: Option<String>,
    /// The offset of its `use` item, which decides the module the path
    /// starts from.
    pub(crate) at: usize,
    /// How far its `pub` reaches: a glob over its module passes it on to
    /// the modules it reaches.
    pub(crate) reach: Reach,
    /// Whether a `pub` of any form is written before it, `pub(self)` too:
    /// a path or a glob from outside its module reads it, as one from
    /// inside reads every `use` ([`UsePath::seen`]).
    pub(crate) marked: bool,
    /// The braces of the block it is written in, where alone it binds its
    /// name; `None` for a `use` of the module itself.
    pub(crate) scope: Option<(usize, usize)>,
}

impl UsePath {
    /// Whether it is `pub` of any reach but `pub(self)`.
    pub(crate) fn is_pub(&self) -> bool {
        self.reach.is_pub()
    }

    /// How a module row writes its reach ([`Reach::tag`]), `self` for a
    /// `pub(self)`, which no glob from outside sees but a path does.
    fn tag(&self) -> String {
        if self.marked && !self.is_pub() {
            "self".to_string()
        } else {
            self.reach.tag()
        }
    }

    /// The bytes of its [`UsePath::tag`].
    fn tag_len(&self) -> usize {
        if self.marked && !self.is_pub() {
            4
        } else {
            self.reach.tag_len()
        }
    }

    fn is_std(&self) -> bool {
        self.segs
            .first()
            .is_some_and(|root| STD_ROOTS.contains(&root.as_str()))
    }

    /// Whether a lookup through its module sees it, from inside the module
    /// (`inside`: the module itself or one declared in it) or not, as Rust
    /// reads an import's privacy: a `use` or a glob with no `pub` only from
    /// inside, one with a `pub` of any form (`pub(crate)`, `pub(super)`,
    /// `pub(self)`, `pub(in path)` too) from anywhere.
    pub(crate) fn seen(&self, inside: bool) -> bool {
        inside || self.marked
    }
}

/// How far a declaration's `pub` reaches, as Rust reads visibility.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Reach {
    /// No `pub`, or `pub(self)`: the module it is declared in and the
    /// modules inside it.
    Private,
    /// `pub(super)`: the module around that one, and the modules inside it.
    Super,
    /// `pub(in path)`: the module the path names, and the modules inside it.
    In(Vec<String>),
    /// `pub(crate)`: its crate.
    Crate,
    /// `pub`: everywhere.
    Pub,
}

impl Reach {
    /// The reach `pub(inner)` gives; a form it can't read is `pub`.
    fn of_restriction(inner: &str) -> Self {
        let inner = inner.trim();
        match inner {
            "crate" => return Self::Crate,
            "self" => return Self::Private,
            "super" => return Self::Super,
            _ => {}
        }
        if let Some(path) = inner.strip_prefix("in")
            && path.starts_with(|c: char| c.is_whitespace())
        {
            let segs: Vec<String> = path
                .split("::")
                .map(|seg| seg.trim().trim_start_matches("r#").to_string())
                .collect();
            if !segs.is_empty() && segs.iter().all(|seg| is_identifier(seg)) {
                return Self::In(segs);
            }
        }
        Self::Pub
    }

    /// The reach of the `pub` that ends just before `at` in blanked `code`,
    /// `Private` for none.
    fn before(code: &str, at: usize) -> Self {
        match trailing_pub(tail_before(code, at, 160)) {
            None => Self::Private,
            Some(inside) => inside.map_or(Self::Pub, Self::of_restriction),
        }
    }

    /// Whether it is `pub` of any reach but `pub(self)`.
    pub(crate) fn is_pub(&self) -> bool {
        *self != Self::Private
    }

    /// The wider of two declarations' reaches (cfg alternatives): `pub` over
    /// all, then `pub(crate)`; two other restrictions read as `pub(crate)`.
    fn widest(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Pub, _) | (_, Self::Pub) => Self::Pub,
            (Self::Private, other) | (other, Self::Private) => other,
            _ => Self::Crate,
        }
    }

    /// The bytes of its [`Reach::tag`].
    fn tag_len(&self) -> usize {
        match self {
            Self::Pub | Self::Private => 1,
            Self::Crate | Self::Super => 5,
            Self::In(segs) => 3 + written_len(segs),
        }
    }

    /// How a module row writes it: `1` for `pub`, `0` for none, else
    /// `crate`, `super` or `in:<path>`.
    pub(crate) fn tag(&self) -> String {
        match self {
            Self::Pub => "1".to_string(),
            Self::Private => "0".to_string(),
            Self::Crate => "crate".to_string(),
            Self::Super => "super".to_string(),
            Self::In(segs) => format!("in:{}", segs.join("::")),
        }
    }
}

/// What resolution reads of a Rust file's text: its `use`s, the modules it
/// declares inline, and the out-of-line modules it declares.
#[derive(Debug, Default)]
pub(crate) struct RustLayout {
    pub(crate) uses: Vec<UsePath>,
    /// The inline modules, in source order.
    pub(crate) blocks: Vec<ModBlock>,
    /// The spans the blocks' braces cut the text into, each with its
    /// innermost block ([`inner_spans`]): what [`RustLayout::block_at`]
    /// searches.
    spans: Vec<(usize, Option<usize>)>,
    /// The first block of each name declared in each block (by its open
    /// brace; `None` for the top level), by index: the module a path's step
    /// walks into.
    pub(crate) children: HashMap<(Option<usize>, String), usize>,
    /// Whether every brace closes and every inline module can be told
    /// ([`ModBlock::told`]), so `blocks` and the scopes can be trusted.
    pub(crate) balanced: bool,
    /// Whether every `use` reads to its `;` with its braces paired, its
    /// groups nested no deeper than [`USE_TREE_MAX_DEPTH`] and its paths
    /// within [`USE_TREE_MAX_EXPANSION`], and the file's module row stays
    /// within its budget ([`ROW_MAX_PER_BYTE`]), so `uses` holds all the
    /// file binds.
    pub(crate) uses_read: bool,
    /// `mod name;` with no `#[path]` of its own.
    pub(crate) mods: BTreeSet<String>,
    /// Each of those by the open brace of the inline module it is declared
    /// in (`None` for the top level) and its name, in source order.
    pub(crate) mod_lines: Vec<(Option<usize>, String)>,
    /// Modules declared with a `#[path = "…"]` of their own, whose file
    /// cannot be told from their name.
    pub(crate) path_mods: BTreeSet<String>,
    /// Each of those by the open brace of the inline module it is declared
    /// in (`None` for the top level) and its name, in source order.
    pub(crate) path_mod_lines: Vec<(Option<usize>, String)>,
    /// Every module the file declares, inline or not, by the open brace of
    /// the inline module it is declared in (`None` for the top level) and
    /// its name → how far its `pub` reaches (the widest of its
    /// declarations): what a glob of that module brings in from outside it.
    pub(crate) mod_decls: BTreeMap<(Option<usize>, String), Reach>,
    /// Each restricted `pub(…)` by the offset of its `pub`, in source
    /// order: an item that starts there reaches no further.
    restricted: Vec<(usize, Reach)>,
    /// The bodies of the file's `impl` and `trait` blocks, as `(open,
    /// close)` brace offsets: what they declare belongs to a type, never to
    /// the module.
    impl_bodies: Vec<(usize, usize)>,
    /// The project's (and outside crates') bindings, as indexes into
    /// `uses` ordered by the name they bind, then by index.
    named: Vec<usize>,
    /// The standard library's bindings, ordered the same way.
    std_named: Vec<usize>,
    /// The project's globs.
    globs: Vec<usize>,
    /// Whether two of the project's globs walk one path: only then does a
    /// lookup through the globs note the paths it meets.
    pub(crate) globs_repeat: bool,
    /// The names a `use` written in a block (a function's body, a block in
    /// one) binds: what is visible of any other name follows from the
    /// module a reference is in.
    pub(crate) scoped_names: HashSet<String>,
    /// The bounds [`RustLayout::row_weight`] gives its module row: by each
    /// module's bytes, and by its distinct words (which the layout reads
    /// only where the first passes the budget).
    #[cfg(test)]
    pub(crate) weights: (usize, usize),
}

/// A `use` item: where its match starts (the `;`, brace or whitespace before
/// its `use`, or the `use` at the text's start), where its `use` starts, and
/// its tree, which runs to its `;` however long it is.
struct UseItem<'c> {
    at: usize,
    keyword: usize,
    tree: &'c str,
}

/// Every `use` item of `code` in order, as `(?:^|[;{}\s])use\s+([^;]+);` finds
/// them: a match takes the char before its `use`, so a `use` right after the
/// last one's `;` is none; whitespace after `use` and a tree up to the first
/// `;`, one char of the whitespace left to the tree when nothing else comes
/// before the `;`.
fn use_items(code: &str) -> Vec<UseItem<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    for (keyword, _) in code.match_indices("use") {
        let at = match code[..keyword].chars().next_back() {
            None => 0,
            Some(before) if matches!(before, ';' | '{' | '}') || before.is_whitespace() => {
                keyword - before.len_utf8()
            }
            Some(_) => continue,
        };
        if at < from {
            continue;
        }
        let after = &code[keyword + 3..];
        let Some(semi) = after.find(';') else {
            break;
        };
        let rest = after.trim_start();
        let spaces = after.len() - rest.len();
        if spaces == 0 {
            continue;
        }
        let start = if spaces < semi {
            spaces
        } else {
            // Only whitespace before the `;`: the tree takes its last char,
            // if one is left to the whitespace before it.
            let last = after[..semi].chars().next_back().map_or(0, char::len_utf8);
            if semi == last {
                continue;
            }
            semi - last
        };
        out.push(UseItem {
            at,
            keyword,
            tree: &after[start..semi],
        });
        from = keyword + 3 + semi + 1;
    }
    out
}

/// Whether `byte` is a word byte of ASCII, as `(?-u:\b)` reads one.
fn is_ascii_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether `text` holds the start of a `use` item, whether or not its `;`
/// comes: `use` at its start or after a `;`, a brace or whitespace, with
/// whitespace after it, as `(?:^|[;{}\s])use\s` finds one (whitespace is the
/// White_Space property, which `\s` and `char::is_whitespace` read).
fn holds_use_keyword(text: &str) -> bool {
    text.match_indices("use").any(|(at, _)| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|before| matches!(before, ';' | '{' | '}') || before.is_whitespace())
            && text[at + 3..].starts_with(char::is_whitespace)
    })
}

/// Whether the braces of a `use` tree pair: none closes before it opens,
/// and all close.
fn use_tree_braces_pair(tree: &str) -> bool {
    let mut depth = 0usize;
    for byte in tree.bytes() {
        match byte {
            b'{' => depth += 1,
            b'}' => match depth.checked_sub(1) {
                Some(rest) => depth = rest,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

/// The inside of the restriction that `text` starts with past whitespace,
/// `(…)` with no parenthesis inside, and the rest of `text` after it.
fn restriction_at(text: &str) -> Option<(&str, &str)> {
    let inside = text.trim_start().strip_prefix('(')?;
    let close = inside.find(['(', ')'])?;
    (inside.as_bytes()[close] == b')').then(|| (&inside[..close], &inside[close + 1..]))
}

/// The occurrences of `word` in `text` at an ASCII word boundary before it.
fn words<'t>(text: &'t str, word: &'t str) -> impl Iterator<Item = usize> + 't {
    text.match_indices(word)
        .map(|(at, _)| at)
        .filter(move |at| *at == 0 || !is_ascii_word(text.as_bytes()[at - 1]))
}

/// The `pub` that ends `text`, bare or restricted, with whitespace alone
/// after it, as `(?-u:\b)pub(?:\s*\(([^()]*)\))?\s*$` finds the first:
/// `Some(None)` for a bare `pub`, `Some(Some(inside))` for `pub(inside)`.
fn trailing_pub(text: &str) -> Option<Option<&str>> {
    words(text, "pub").find_map(|at| {
        let rest = &text[at + 3..];
        if rest.trim_start().is_empty() {
            return Some(None);
        }
        let (inside, after) = restriction_at(rest)?;
        after.trim_start().is_empty().then_some(Some(inside))
    })
}

/// Each restricted `pub(…)` of `code` (`pub(crate)`, `pub(super)`,
/// `pub(self)`, `pub(in path)`) in order, as `(?-u:\b)pub\s*\(([^()]*)\)`
/// finds them: where its `pub` starts and its restriction's inside.
fn restricted_pubs(code: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut from = 0;
    for at in words(code, "pub") {
        if at < from {
            continue;
        }
        if let Some((inside, after)) = restriction_at(&code[at + 3..]) {
            out.push((at, inside));
            from = code.len() - after.len();
        }
    }
    out
}

fn path_mod_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"#\[\s*(?:cfg_attr\s*\([^\]]*(?-u:\b)path|path)\s*=[^\]]*\]\s*(?:#!?\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)",
        )
        .expect("Rust path mod pattern")
    })
}

/// A module's head: `mod name;` or `mod name {`.
struct ModHead<'c> {
    /// Where its `mod` starts.
    at: usize,
    name: &'c str,
    /// Just past its `;` or `{`.
    end: usize,
    /// Whether a `{` ends it.
    block: bool,
}

/// Every module head of `code` in order: `mod` at an ASCII word boundary,
/// whitespace, a name with or without `r#`, whitespace or none, then `;` or
/// `{`, as `(?-u:\b)mod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*;` and its `\{`
/// twin find them. No `mod` inside a head starts another (one in its name
/// has a word byte or no whitespace after it), so one pass finds both.
fn mod_heads(code: &str) -> Vec<ModHead<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    for at in words(code, "mod") {
        if at < from {
            continue;
        }
        let after = &code[at + 3..];
        let rest = after.trim_start();
        if rest.len() == after.len() {
            continue;
        }
        let rest = rest.strip_prefix("r#").unwrap_or(rest);
        let len = rest.bytes().take_while(|byte| is_ascii_word(*byte)).count();
        if len == 0 || rest.as_bytes()[0].is_ascii_digit() {
            continue;
        }
        let tail = rest[len..].trim_start();
        let block = match tail.as_bytes().first() {
            Some(b';') => false,
            Some(b'{') => true,
            _ => continue,
        };
        let end = code.len() - tail.len() + 1;
        out.push(ModHead {
            at,
            name: &rest[..len],
            end,
            block,
        });
        from = end;
    }
    out
}

/// The tokens of a `use` tree in order: a name, with its `r#` or a macro's
/// `$`, `::`, a brace, a comma or `*`, whatever else skipped, as
/// `(?:r#)?\$?[A-Za-z_][A-Za-z0-9_]*|::|[{},*]` finds them.
fn use_tokens(tree: &str) -> Vec<&str> {
    let bytes = tree.as_bytes();
    // The end of a name, with a macro's `$`, that starts at `at`.
    let name_end = |at: usize| -> Option<usize> {
        let start = if bytes.get(at) == Some(&b'$') {
            at + 1
        } else {
            at
        };
        let first = *bytes.get(start)?;
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return None;
        }
        Some(
            start
                + 1
                + bytes[start + 1..]
                    .iter()
                    .take_while(|byte| is_ascii_word(**byte))
                    .count(),
        )
    };
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let raw = if bytes[at..].starts_with(b"r#") {
            name_end(at + 2)
        } else {
            None
        };
        let end = raw
            .or_else(|| name_end(at))
            .or_else(|| bytes[at..].starts_with(b"::").then_some(at + 2))
            .or_else(|| matches!(bytes[at], b'{' | b'}' | b',' | b'*').then_some(at + 1));
        match end {
            Some(end) => {
                out.push(&tree[at..end]);
                at = end;
            }
            None => at += 1,
        }
    }
    out
}

/// The slice of `text` that ends at `end` and starts at most `back` bytes
/// before it, on a char boundary.
fn tail_before(text: &str, end: usize, back: usize) -> &str {
    let mut start = end.saturating_sub(back);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..end]
}

/// How many groups deep a `use` tree's readers go: `a::{b::{c}}` nests
/// two. Each group a reader enters is one call deeper on its stack, and a
/// stack overflow aborts the whole process, so a tree nested deeper is not
/// read at all, as one whose braces don't pair. Real trees nest a few
/// groups: a scan of crates.io sources found none deeper than 8.
pub(crate) const USE_TREE_MAX_DEPTH: usize = 64;

/// How long a `use` tree's paths may grow, written out, against the tree:
/// each binding holds its whole path (`a::{b, c}` binds `a::b` and
/// `a::c`), so a long prefix before a wide group is held once per member.
/// A tree whose bindings' paths, written as `a::b::c`, come to more than
/// this many bytes per byte of the tree is not read, as one nested too
/// deep. Real trees come to a few: a scan of 77,482 crates.io sources found
/// none past 5.
pub(crate) const USE_TREE_MAX_EXPANSION: usize = 16;

/// How deep inline modules nest for their file to be told: `mod a { mod b
/// { } }` nests two. A module row writes each inline module's path of names
/// in every entry of the module, which grows with the square of the depth:
/// a module nested deeper can't be told, nor what is written in it, and its
/// file's braces read as untrusted, as braces that don't close. Real files
/// nest a few: the same scan found none deeper than 6.
pub(crate) const INLINE_MOD_MAX_DEPTH: usize = 64;

/// How long an inline module's path of names (`a/b`, its names and the
/// `/`s between them) may be for its file to be told, as for
/// [`INLINE_MOD_MAX_DEPTH`]: long names write as many bytes as deep
/// nesting. The same scan found none longer than 125.
pub(crate) const INLINE_MOD_MAX_PATH: usize = 1024;

/// How many bytes a module row ([`ModuleRow`]) may take per byte of its
/// file, past [`ROW_MAX_BASE`]. A row writes each inline module's path of
/// names in every entry of the module and a `use` item's reach in every
/// binding it makes, so a long path or reach before many short entries
/// writes far more than the file holds: a file whose row could take more
/// than this can't be told ([`RustLayout::row_weight`]), as if none of its
/// inline modules could be and none of its `use`s read. Real files' rows
/// take a few bytes per byte: a scan of 77,482 crates.io sources found
/// none past 3, and no bound past 29% of its budget.
pub(crate) const ROW_MAX_PER_BYTE: usize = 16;

/// The bytes a module row may take beside [`ROW_MAX_PER_BYTE`] per byte of
/// its file: room for what inline modules nested to the readers' limits
/// write of their paths in a short file. Each of 64 nested modules writes
/// its path, of up to 1,024 bytes, in the row's inline modules and its
/// `pub` modules, a few times 64 KiB in all, which a file of a kilobyte
/// holds.
pub(crate) const ROW_MAX_BASE: usize = 256 * 1024;

/// The bytes of a module row's frame, with every field written and empty,
/// or more.
const ROW_FRAME: usize = 256;

/// The bytes `segs` take written out as `a::b::c`.
fn written_len(segs: &[String]) -> usize {
    segs.iter()
        .map(|seg| seg.len() + 2)
        .sum::<usize>()
        .saturating_sub(2)
}

/// The bytes of the `#n` that keeps the `n`th of one name in one module
/// apart in a row: none for the first.
fn nth_len(nth: usize) -> usize {
    if nth < 2 {
        0
    } else {
        1 + nth.to_string().len()
    }
}

/// The words of `text` in order, each with its offset: runs of
/// alphanumeric chars and `_`, a raw identifier's `r#` kept with its name.
/// Every name an item declares is one of them.
fn words_of(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (start, first) = chars.next()?;
            if !is_word(first) {
                continue;
            }
            let mut end = start + first.len_utf8();
            while let Some(&(at, c)) = chars.peek() {
                if is_word(c) {
                    end = at + c.len_utf8();
                } else if c == '#'
                    && &text[start..end] == "r"
                    && text[at + 1..].starts_with(is_word)
                {
                    end = at + 1;
                } else {
                    break;
                }
                chars.next();
            }
            return Some((start, &text[start..end]));
        }
    })
}

/// What one `use` tree binds, by the path each binding names:
/// `crate::sync::{watch::{self, Receiver as Rx}, *}` binds `watch` to
/// `crate::sync::watch` and `Rx` to `crate::sync::watch::Receiver`, and
/// globs `crate::sync` (local `None`). `None` when the reader would go more
/// than [`USE_TREE_MAX_DEPTH`] groups deep, or the paths would come to more
/// than [`USE_TREE_MAX_EXPANSION`] bytes per byte of `tree`: such a tree is
/// not read.
pub(crate) fn use_tree_bindings(tree: &str) -> Option<Vec<(Vec<String>, Option<String>)>> {
    let tokens = use_tokens(tree);
    let mut out = Vec::new();
    let mut segs = Vec::new();
    let mut budget = tree.len().saturating_mul(USE_TREE_MAX_EXPANSION);
    let mut at = 0;
    while at < tokens.len() {
        let before = at;
        read_use_tree(&tokens, &mut at, &mut segs, 0, &mut budget, &mut out).ok()?;
        if at == before {
            at += 1;
        }
    }
    Some(out)
}

/// A `use` tree its reader stops on: a group nested past
/// [`USE_TREE_MAX_DEPTH`], or paths past the tree's budget
/// ([`USE_TREE_MAX_EXPANSION`]).
struct Unread;

/// Takes the bytes of `segs` written out as `a::b::c` from `budget`, which
/// is what a binding's path may still hold; [`Unread`] when it holds less.
fn spend(segs: &[String], budget: &mut usize) -> Result<(), Unread> {
    *budget = budget.checked_sub(written_len(segs)).ok_or(Unread)?;
    Ok(())
}

/// Reads one tree from `tokens[*at]` on, `depth` groups in, under the path
/// `segs` holds, which it leaves as it found it; each binding's path is
/// taken from `budget`.
fn read_use_tree(
    tokens: &[&str],
    at: &mut usize,
    segs: &mut Vec<String>,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<(Vec<String>, Option<String>)>,
) -> Result<(), Unread> {
    let prefix = segs.len();
    while *at < tokens.len() {
        let token = tokens[*at];
        if token == "::" {
            *at += 1;
            continue;
        }
        if token == "*" {
            *at += 1;
            spend(segs, budget)?;
            out.push((segs.clone(), None));
            segs.truncate(prefix);
            return Ok(());
        }
        if token == "{" {
            if depth == USE_TREE_MAX_DEPTH {
                return Err(Unread);
            }
            *at += 1;
            while *at < tokens.len() && tokens[*at] != "}" {
                let before = *at;
                read_use_tree(tokens, at, segs, depth + 1, budget, out)?;
                if tokens.get(*at) == Some(&",") || *at == before {
                    *at += 1;
                }
            }
            *at += 1;
            segs.truncate(prefix);
            return Ok(());
        }
        if token == "," || token == "}" || (token == "as" && segs.len() > prefix) {
            break;
        }
        segs.push(token.strip_prefix("r#").unwrap_or(token).to_string());
        *at += 1;
        if tokens.get(*at) != Some(&"::") {
            break;
        }
    }
    if segs.len() == prefix {
        return Ok(());
    }
    spend(segs, budget)?;
    let mut path = segs.clone();
    segs.truncate(prefix);
    let mut local: Option<String> = None;
    if tokens.get(*at) == Some(&"as") {
        local = tokens.get(*at + 1).map(|alias| (*alias).to_string());
        *at += 2;
    }
    // `watch::{self, …}` binds the module itself.
    if path.last().is_some_and(|last| last == "self") {
        path.pop();
    }
    let local = local.or_else(|| path.last().cloned());
    if let Some(local) = local
        && !path.is_empty()
        && local != "_"
        && is_identifier(&local)
    {
        out.push((path, Some(local)));
    }
    Ok(())
}

/// Whether the `{` at `at` opens a macro's input: `name! {`,
/// `path::name! {`, `macro_rules! name {`.
fn is_macro_brace(code: &[u8], at: usize) -> bool {
    let mut p = at;
    while p > 0 && code[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    if p == 0 {
        return false;
    }
    let p = p - 1;
    if code[p] == b'!' {
        return true;
    }
    // `macro_rules! name {`: the name, then the `!` before it.
    let mut q = p + 1;
    while q > 0 && (code[q - 1].is_ascii_alphanumeric() || code[q - 1] == b'_') {
        q -= 1;
    }
    if q == p + 1 {
        return false;
    }
    while q > 0 && code[q - 1].is_ascii_whitespace() {
        q -= 1;
    }
    if q == 0 || code[q - 1] != b'!' {
        return false;
    }
    let bang = q - 1;
    let before = &code[bang.saturating_sub(24)..bang];
    let trimmed = before
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(&before[..0], |end| &before[..=end]);
    trimmed.ends_with(b"macro_rules")
}

/// The spans the inline modules' braces cut a text into, in order: where
/// each starts and the open brace of the innermost module whose braces hold
/// it (`None` for the file's top level). A module holds its `{` and what
/// follows up to its `}`, which belongs to the module around it. The blocks
/// are in source order and nest as their braces do, also where braces don't
/// pair (an unclosed module runs to the text's end), so a stack of the
/// modules still open finds each span's module as it goes.
fn inner_spans(blocks: &[ModBlock]) -> Vec<(usize, Option<usize>)> {
    let mut spans = Vec::with_capacity(2 * blocks.len());
    let mut open: Vec<&ModBlock> = Vec::new();
    for block in blocks {
        while let Some(&done) = open.last().filter(|top| top.close <= block.open) {
            open.pop();
            spans.push((done.close, open.last().map(|outer| outer.open)));
        }
        open.push(block);
        spans.push((block.open, Some(block.open)));
    }
    while let Some(done) = open.pop() {
        spans.push((done.close, open.last().map(|outer| outer.open)));
    }
    spans
}

/// One entry of the scope stack [`RustLayout::read`] keeps.
enum Brace {
    Module,
    Macro,
    Block(usize),
}

impl RustLayout {
    /// Read `source`'s layout.
    pub(crate) fn read(source: &str) -> Self {
        Self::of_code(source, &blank_rust_code(source))
    }

    /// The layout of a Rust file, `text`, by its blanked text, `code`
    /// ([`blank_rust_code`]).
    fn of_code(text: &str, code: &str) -> Self {
        let bytes = code.as_bytes();
        let mut layout = Self {
            balanced: true,
            uses_read: true,
            ..Self::default()
        };
        let braces: Vec<usize> = bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b, b'{' | b'}'))
            .map(|(at, _)| at)
            .collect();
        // The inline modules.
        let mod_heads = mod_heads(code);
        let heads: HashMap<usize, String> = mod_heads
            .iter()
            .filter(|head| head.block)
            .map(|head| (head.end - 1, head.name.to_string()))
            .collect();
        let mut open: Vec<Option<usize>> = Vec::new();
        let mut inner: Option<usize> = None;
        let mut block_index: HashMap<usize, usize> = HashMap::new();
        // Each block's depth, the length of its path of names and, for one
        // that can be told, the bytes a module row writes for that path,
        // with the `#n` of the second and later of one name in one module.
        let mut measures: Vec<(usize, usize, usize)> = Vec::new();
        let mut nth: HashMap<(Option<usize>, &str), usize> = HashMap::new();
        for &at in &braces {
            if bytes[at] == b'{' {
                let block = heads.get(&at).map(|name| {
                    let (depth, path, written, told) =
                        match inner.map(|parent| block_index[&parent]) {
                            Some(index) => {
                                let (depth, path, written) = measures[index];
                                (
                                    depth + 1,
                                    path + 1 + name.len(),
                                    written + 1,
                                    layout.blocks[index].told,
                                )
                            }
                            None => (1, name.len(), 0, true),
                        };
                    let told = told && depth <= INLINE_MOD_MAX_DEPTH && path <= INLINE_MOD_MAX_PATH;
                    let written = if told {
                        let count = nth.entry((inner, name.as_str())).or_insert(0);
                        *count += 1;
                        written + name.len() + nth_len(*count)
                    } else {
                        layout.balanced = false;
                        0
                    };
                    measures.push((depth, path, written));
                    layout.blocks.push(ModBlock {
                        name: name.clone(),
                        open: at,
                        close: bytes.len(),
                        parent: inner,
                        told,
                    });
                    block_index.insert(at, layout.blocks.len() - 1);
                    inner = Some(at);
                    at
                });
                open.push(block);
                continue;
            }
            let Some(closed) = open.pop() else {
                layout.balanced = false;
                continue;
            };
            if let Some(block_open) = closed {
                let index = block_index[&block_open];
                layout.blocks[index].close = at;
                inner = layout.blocks[index].parent;
            }
        }
        if !open.is_empty() {
            layout.balanced = false;
        }
        layout.spans = inner_spans(&layout.blocks);
        for (index, block) in layout.blocks.iter().enumerate() {
            layout
                .children
                .entry((block.parent, block.name.clone()))
                .or_insert(index);
        }
        layout.impl_bodies = impl_bodies(bytes, &braces);
        // The `use` items, each with the block it binds its names in.
        let mut items: Vec<(usize, usize, String, Reach)> = Vec::new();
        let mut marks: Vec<bool> = Vec::new();
        for UseItem { at, keyword, tree } in use_items(code) {
            let reach = Reach::before(code, keyword);
            marks.push(trailing_pub(tail_before(code, keyword, 160)).is_some());
            // A tree whose braces don't pair before its `;` can't be read.
            if !use_tree_braces_pair(tree) {
                layout.uses_read = false;
            }
            items.push((at, keyword, tree.to_string(), reach));
        }
        // A `use` after the file's last `;` never ends.
        let last = code.rfind(';').map_or(0, |at| at + 1);
        if holds_use_keyword(&code[last..]) {
            layout.uses_read = false;
        }
        let module_opens: HashSet<usize> = layout.blocks.iter().map(|b| b.open).collect();
        let scopes = use_scopes(bytes, &items, &braces, &module_opens);
        for (index, (at, _, tree, reach)) in items.into_iter().enumerate() {
            let scope = scopes.as_ref().and_then(|scopes| scopes[index]);
            let marked = marks[index];
            // A tree nested too deep, or too wide for its length, binds
            // nothing, and can't be read.
            let Some(bindings) = use_tree_bindings(&tree) else {
                layout.uses_read = false;
                continue;
            };
            for (segs, local) in bindings {
                // A macro's own `use $crate::…` names no module of this file's.
                if segs.first().is_none_or(|first| first.starts_with('$')) {
                    continue;
                }
                let mut segs = segs;
                segs.shrink_to_fit();
                layout.uses.push(UsePath {
                    segs,
                    local,
                    at,
                    reach: reach.clone(),
                    marked,
                    scope,
                });
            }
        }
        layout.uses.shrink_to_fit();
        for (index, path) in layout.uses.iter().enumerate() {
            match (&path.local, path.is_std()) {
                (Some(_), true) => layout.std_named.push(index),
                (Some(_), false) => layout.named.push(index),
                (None, true) => {}
                (None, false) => layout.globs.push(index),
            }
        }
        layout.scoped_names = layout
            .uses
            .iter()
            .filter(|path| path.scope.is_some())
            .filter_map(|path| path.local.clone())
            .collect();
        let mut paths = HashSet::new();
        layout.globs_repeat = !layout
            .globs
            .iter()
            .all(|index| paths.insert(layout.uses[*index].segs.as_slice()));
        let uses = &layout.uses;
        for list in [&mut layout.named, &mut layout.std_named] {
            list.sort_by(|a, b| uses[*a].local.cmp(&uses[*b].local).then(a.cmp(b)));
        }
        // `#[path = "…"] mod imp;`, `#[cfg_attr(docsrs, path = "…")] pub mod de;`
        let mut path_mod_at = HashSet::new();
        for captures in path_mod_pattern().captures_iter(code) {
            let (Some(whole), Some(name)) = (captures.get(0), captures.get(1)) else {
                continue;
            };
            layout.path_mods.insert(name.as_str().to_string());
            if let Some(keyword) = whole.as_str().rfind("mod") {
                let at = whole.start() + keyword;
                path_mod_at.insert(at);
                layout
                    .path_mod_lines
                    .push((layout.block_at(at), name.as_str().to_string()));
            }
        }
        for head in mod_heads.iter().filter(|head| !head.block) {
            if !path_mod_at.contains(&head.at) {
                layout.mods.insert(head.name.to_string());
                layout
                    .mod_lines
                    .push((layout.block_at(head.at), head.name.to_string()));
            }
        }
        // Every declaration, `mod name;` or `mod name {`, by the inline
        // module it is in, and how far its `pub` reaches: the declarations
        // under either cfg give the wider reach.
        for block in [false, true] {
            for head in mod_heads.iter().filter(|head| head.block == block) {
                let reach = Reach::before(code, head.at);
                let key = (layout.block_at(head.at), head.name.to_string());
                let entry = layout.mod_decls.entry(key).or_insert(Reach::Private);
                *entry = std::mem::replace(entry, Reach::Private).widest(reach);
            }
        }
        // Every restricted `pub(…)`, where an item's text starts.
        for (at, inside) in restricted_pubs(code) {
            layout.restricted.push((at, Reach::of_restriction(inside)));
        }
        // A file whose module row could pass its budget can't be told: the
        // bound by each module's bytes first, then, past it, the closer one
        // by each module's distinct words.
        let written: Vec<usize> = measures.iter().map(|(_, _, written)| *written).collect();
        let budget = text
            .len()
            .saturating_mul(ROW_MAX_PER_BYTE)
            .saturating_add(ROW_MAX_BASE);
        let cheap = layout.row_weight(text, &written, &block_index, false);
        let precise =
            (cheap > budget).then(|| layout.row_weight(text, &written, &block_index, true));
        #[cfg(test)]
        {
            let precise =
                precise.unwrap_or_else(|| layout.row_weight(text, &written, &block_index, true));
            layout.weights = (cheap, precise);
        }
        if precise.is_some_and(|precise| precise > budget) {
            layout.untell();
        }
        // Kept for the whole pass, once per file: no room past what it holds.
        layout.named.shrink_to_fit();
        layout.std_named.shrink_to_fit();
        layout.globs.shrink_to_fit();
        layout.blocks.shrink_to_fit();
        layout.spans.shrink_to_fit();
        layout.path_mod_lines.shrink_to_fit();
        layout.impl_bodies.shrink_to_fit();
        layout.restricted.shrink_to_fit();
        layout
    }

    /// At most how many bytes the module row of the file `text` takes
    /// ([`ModuleRow::of`], encoded), `written` holding the bytes the row
    /// writes for each block's path (by index; `index` maps a block's open
    /// brace to it). What the layout reads, the row writes as it is: each
    /// `use` binding with its reach and its block's path, each rename, each
    /// inline module, `mod` line, `pub` module and restricted `pub` with
    /// its block's path. What the row reads from the file's nodes is
    /// bounded: an inline module's items by the bytes of its own text (its
    /// text less its inner modules'), or with `precise` by its distinct
    /// words ([`words_of`]), each item's name being one; the names of those
    /// items and of the restricted ones, the file's items and its held
    /// `let`s each by the file's bytes, since each is a name the text
    /// writes with at least as many bytes around it as the row does.
    pub(crate) fn row_weight(
        &self,
        text: &str,
        written: &[usize],
        index: &HashMap<usize, usize>,
        precise: bool,
    ) -> usize {
        let told = |open: Option<usize>| open.is_none_or(|open| self.blocks[index[&open]].told);
        let path = |open: Option<usize>| open.map_or(0, |open| written[index[&open]]);
        let mut weight = ROW_FRAME + 4 * text.len();
        weight += self
            .mods
            .iter()
            .chain(&self.path_mods)
            .map(|name| name.len() + 3)
            .sum::<usize>();
        let mut nth: HashMap<(Option<usize>, &str), usize> = HashMap::new();
        for used in &self.uses {
            if let (Some(local), Some(leaf)) = (&used.local, used.segs.last())
                && leaf != local
            {
                weight += leaf.len() + local.len() + 8;
            }
            if used.scope.is_some() {
                continue;
            }
            let open = self.block_at(used.at);
            if !told(open) {
                continue;
            }
            let local = used.local.as_deref().unwrap_or("*");
            let count = nth.entry((open, local)).or_insert(0);
            *count += 1;
            weight += used.tag_len()
                + path(open)
                + written_len(&used.segs)
                + local.len()
                + nth_len(*count)
                + 6;
        }
        for (open, name) in self.mod_lines.iter().chain(&self.path_mod_lines) {
            if told(*open) {
                weight += path(*open) + name.len() + 4;
            }
        }
        for ((open, name), reach) in &self.mod_decls {
            if told(*open) && *reach != Reach::Private {
                weight += path(*open) + name.len() + reach.tag_len() + 5;
            }
        }
        for (at, reach) in &self.restricted {
            let open = self.block_at(*at);
            if told(open) {
                weight += path(open) + reach.tag_len() + 13;
            }
        }
        let items = if precise {
            self.own_words(text, index)
        } else {
            self.own_lens(text.len(), index)
        };
        for (at, block) in self.blocks.iter().enumerate() {
            if block.told {
                weight += written[at] + 3 + (written[at] + 4) * items[at];
            }
        }
        weight
    }

    /// The bytes of each block's own text (its text less its inner
    /// modules'), by index.
    fn own_lens(&self, len: usize, index: &HashMap<usize, usize>) -> Vec<usize> {
        let mut lens = vec![0; self.blocks.len()];
        for (at, (start, open)) in self.spans.iter().enumerate() {
            let end = self.spans.get(at + 1).map_or(len, |(next, _)| *next);
            if let Some(open) = open {
                lens[index[open]] += end.saturating_sub(*start);
            }
        }
        lens
    }

    /// The distinct words of each block's own text that can be told, by
    /// index.
    fn own_words(&self, text: &str, index: &HashMap<usize, usize>) -> Vec<usize> {
        let mut counts = vec![0; self.blocks.len()];
        let mut seen: HashSet<(usize, &str)> = HashSet::new();
        let mut span = 0;
        for (at, word) in words_of(text) {
            while span < self.spans.len() && self.spans[span].0 <= at {
                span += 1;
            }
            let Some(open) = span.checked_sub(1).and_then(|span| self.spans[span].1) else {
                continue;
            };
            let block = index[&open];
            if self.blocks[block].told && seen.insert((block, word)) {
                counts[block] += 1;
            }
        }
        counts
    }

    /// Leaves the file untold, as one whose module row could pass its
    /// budget ([`ROW_MAX_PER_BYTE`]): none of its inline modules can be told
    /// and none of its `use`s is read.
    fn untell(&mut self) {
        for block in &mut self.blocks {
            block.told = false;
        }
        self.balanced = false;
        self.uses_read = false;
        self.uses = Vec::new();
        self.named = Vec::new();
        self.std_named = Vec::new();
        self.globs = Vec::new();
        self.globs_repeat = false;
        self.scoped_names = HashSet::new();
    }

    /// How far an item whose text starts at `at` reaches, by its `pub`:
    /// `None` for no `pub(…)` there.
    fn restriction_at(&self, at: usize) -> Option<&Reach> {
        let index = self.restricted.partition_point(|(start, _)| *start < at);
        self.restricted
            .get(index)
            .filter(|(start, _)| *start == at)
            .map(|(_, reach)| reach)
    }

    /// The bindings of `name` the project's (or an outside crate's) `use`s
    /// make.
    pub(crate) fn named(&self, name: &str) -> impl Iterator<Item = &UsePath> {
        self.bound(&self.named, name)
    }

    fn std_named(&self, name: &str) -> impl Iterator<Item = &UsePath> {
        self.bound(&self.std_named, name)
    }

    /// The bindings of `name` among `sorted`, in source order.
    fn bound<'l>(&'l self, sorted: &'l [usize], name: &str) -> impl Iterator<Item = &'l UsePath> {
        let local = |index: &usize| self.uses[*index].local.as_deref().unwrap_or_default();
        let start = sorted.partition_point(|index| local(index) < name);
        sorted[start..]
            .iter()
            .take_while(move |index| local(index) == name)
            .map(|index| &self.uses[*index])
    }

    /// The project's globs.
    pub(crate) fn globs(&self) -> impl Iterator<Item = &UsePath> {
        self.globs.iter().map(|index| &self.uses[*index])
    }

    /// Whether a walk can follow this file: its braces close and every
    /// `use` reads.
    pub(crate) fn followable(&self) -> bool {
        self.balanced && self.uses_read
    }

    /// The innermost inline module whose braces hold `offset`: its open
    /// brace, or `None` for the file's top level. One search of the spans
    /// the blocks' braces cut the text into, however deep they nest.
    pub(crate) fn block_at(&self, offset: usize) -> Option<usize> {
        #[cfg(test)]
        tests::BLOCK_SEARCHES.with(|searches| searches.set(searches.get() + 1));
        let index = self.spans.partition_point(|(start, _)| *start <= offset);
        index.checked_sub(1).and_then(|index| self.spans[index].1)
    }

    /// The inline module whose open brace is at `open` (the blocks are in
    /// source order).
    fn block(&self, open: usize) -> Option<&ModBlock> {
        let index = self.blocks.partition_point(|block| block.open < open);
        self.blocks.get(index).filter(|block| block.open == open)
    }

    /// Whether `offset` lies in the body of an `impl` or `trait` block.
    pub(crate) fn in_impl_body(&self, offset: usize) -> bool {
        self.impl_bodies
            .iter()
            .any(|(open, close)| *open < offset && offset < *close)
    }
}

/// The offset of 1-based `line`, `column` (bytes) in the text `lines`
/// indexes; a text that can't be read is an empty one. Blanking keeps every
/// newline where it is, so the offset is the same in the blanked text.
pub(crate) fn line_offset(lines: Option<&LineIndex>, line: i64, column: i64) -> usize {
    let line = usize::try_from(line.max(1) - 1).unwrap_or(0);
    lines
        .and_then(|lines| lines.raw_line_start(line))
        .unwrap_or(0)
        + usize::try_from(column.max(0)).unwrap_or(0)
}

/// The bodies of the `impl` and `trait` items of blanked `code`: `impl<T>
/// … {` and `trait Name … {`, never the `impl Trait` of a type, which
/// follows a `:`, `(`, `,`, `<`, `&` or `->` (upstream `readRustScopes`).
fn impl_bodies(code: &[u8], braces: &[usize]) -> Vec<(usize, usize)> {
    let mut close: HashMap<usize, usize> = HashMap::new();
    let mut stack = Vec::new();
    for &at in braces {
        if code[at] == b'{' {
            stack.push(at);
        } else if let Some(open) = stack.pop() {
            close.insert(open, at);
        }
    }
    let word = |at: usize, word: &[u8]| {
        code.get(at..at + word.len()) == Some(word)
            && (at == 0 || !(code[at - 1].is_ascii_alphanumeric() || code[at - 1] == b'_'))
            && !code
                .get(at + word.len())
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    };
    let mut out = Vec::new();
    for at in 0..code.len() {
        // Either keyword starts with its own byte: no other is one.
        if !matches!(code[at], b'i' | b't') {
            continue;
        }
        let keyword: &[u8] = if word(at, b"impl") {
            b"impl"
        } else if word(at, b"trait") {
            b"trait"
        } else {
            continue;
        };
        if keyword == b"impl" {
            let mut k = at;
            while k > 0 && code[k - 1].is_ascii_whitespace() {
                k -= 1;
            }
            if k > 0 {
                let before = &code[k.saturating_sub(7)..k];
                if !b"{};]".contains(&code[k - 1])
                    && !before.ends_with(b"unsafe")
                    && !before.ends_with(b"default")
                {
                    continue;
                }
            }
        }
        let mut p = at + keyword.len();
        let mut depth = 0usize;
        while p < code.len() {
            match code[p] {
                b'{' if depth == 0 => break,
                b';' | b'}' if depth == 0 => {
                    p = code.len();
                    break;
                }
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            p += 1;
        }
        if let Some(&end) = close.get(&p) {
            out.push((p, end));
        }
    }
    out
}

/// The block each `use` item (ascending offsets) is written in, read from
/// the file's code braces: the innermost one around it that is no module's
/// own. An inline `mod … {` is the module's, and a macro's braces
/// (`cfg_rt! {`, `macro_rules! m {`), with every brace in them, are the
/// scope around them. `None` when the braces don't pair.
fn use_scopes(
    code: &[u8],
    items: &[(usize, usize, String, Reach)],
    braces: &[usize],
    module_opens: &HashSet<usize>,
) -> Option<Vec<Option<(usize, usize)>>> {
    let mut out: Vec<Option<usize>> = Vec::with_capacity(items.len());
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<Brace> = Vec::new();
    let innermost = |open: &[Brace]| -> Option<usize> {
        for entry in open.iter().rev() {
            match entry {
                Brace::Macro => {}
                Brace::Module => return None,
                Brace::Block(index) => return Some(*index),
            }
        }
        None
    };
    let mut next = 0;
    for &at in braces {
        while next < items.len() && items[next].1 < at {
            out.push(innermost(&open));
            next += 1;
        }
        if code[at] == b'{' {
            let entry = if module_opens.contains(&at) {
                Brace::Module
            } else if matches!(open.last(), Some(Brace::Macro)) || is_macro_brace(code, at) {
                Brace::Macro
            } else {
                blocks.push((at, code.len()));
                Brace::Block(blocks.len() - 1)
            };
            open.push(entry);
            continue;
        }
        match open.pop()? {
            Brace::Block(index) => blocks[index].1 = at,
            Brace::Module | Brace::Macro => {}
        }
    }
    if !open.is_empty() {
        return None;
    }
    while next < items.len() {
        out.push(innermost(&open));
        next += 1;
    }
    Some(
        out.into_iter()
            .map(|index| index.map(|index| blocks[index]))
            .collect(),
    )
}

// ----- the crate graph --------------------------------------------------------

/// A dependency a manifest declares.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestDependency {
    /// The name code writes for it (`futures_util`).
    key: String,
    /// The package it is: its key, unless `package = "…"` renames it.
    package: String,
    /// Its `path = "…"`, from the manifest's directory.
    path: Option<String>,
    /// `workspace = true`.
    workspace: bool,
    kind: DependencyKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DependencyKind {
    Normal,
    Dev,
    Build,
    Workspace,
}

/// A dependency table's header, past its brackets, as
/// `^(?:(workspace)\.|target\..+\.)?(dev-|build-)?dependencies(?:\.([A-Za-z0-9_-]+))?$`
/// reads it: whether it is the workspace's, its `dev-` or `build-` and the
/// dependency it names; a target's (`target.….`) is the one whose last `.`
/// before a table of dependencies leaves one, as the pattern's greedy `.+`.
fn dependency_header(header: &str) -> Option<(bool, Option<&str>, Option<&str>)> {
    // `(dev-|build-)?dependencies(?:\.([A-Za-z0-9_-]+))?$`
    fn table(text: &str) -> Option<(Option<&str>, Option<&str>)> {
        let (kind, rest) = if let Some(rest) = text.strip_prefix("dev-") {
            (Some("dev-"), rest)
        } else if let Some(rest) = text.strip_prefix("build-") {
            (Some("build-"), rest)
        } else {
            (None, text)
        };
        let rest = rest.strip_prefix("dependencies")?;
        if rest.is_empty() {
            return Some((kind, None));
        }
        let name = rest.strip_prefix('.')?;
        (!name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
        .then_some((kind, Some(name)))
    }
    if let Some(rest) = header.strip_prefix("workspace.")
        && let Some((kind, name)) = table(rest)
    {
        return Some((true, kind, name));
    }
    if let Some(rest) = header.strip_prefix("target.") {
        // `.+\.`: a non-empty part with no newline, then the last `.` that
        // leaves a table of dependencies.
        let mut ends: Vec<usize> = rest.match_indices('.').map(|(at, _)| at).collect();
        ends.reverse();
        for at in ends {
            if at > 0
                && !rest[..at].contains('\n')
                && let Some((kind, name)) = table(&rest[at + 1..])
            {
                return Some((false, kind, name));
            }
        }
    }
    table(header).map(|(kind, name)| (false, kind, name))
}

/// A dependency line of a manifest, as
/// `^"?([A-Za-z0-9_-]+)"?\s*(?:\.\s*([A-Za-z_-]+)\s*)?=\s*(.*)$` reads it: its
/// key (quoted or not, a lone quote too), the second part of a dotted key,
/// and its value past the whitespace after `=`.
fn dependency_line(line: &str) -> Option<(&str, Option<&str>, &str)> {
    let rest = line.strip_prefix('"').unwrap_or(line);
    let len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
        .count();
    if len == 0 {
        return None;
    }
    let key = &rest[..len];
    let rest = rest[len..]
        .strip_prefix('"')
        .unwrap_or(&rest[len..])
        .trim_start();
    let (dotted, rest) = match rest.strip_prefix('.') {
        Some(after) => {
            let after = after.trim_start();
            let len = after
                .bytes()
                .take_while(|byte| byte.is_ascii_alphabetic() || *byte == b'_' || *byte == b'-')
                .count();
            if len == 0 {
                return None;
            }
            (Some(&after[..len]), after[len..].trim_start())
        }
        None => (None, rest),
    };
    // `\s*(.*)$`: the value holds no newline past its leading whitespace.
    let value = rest.strip_prefix('=')?.trim_start();
    (!value.contains('\n')).then_some((key, dotted, value))
}

/// The first `field = "…"` of `fields` with a non-empty value, `field` at
/// an ASCII word boundary, as `(?-u:\b)field\s*=\s*"([^"]+)"` finds it: the
/// value.
fn quoted_field<'f>(fields: &'f str, field: &str) -> Option<&'f str> {
    words(fields, field).find_map(|at| {
        let rest = fields[at + field.len()..].trim_start().strip_prefix('=')?;
        let inside = rest.trim_start().strip_prefix('"')?;
        let close = inside.find('"')?;
        (close > 0).then(|| &inside[..close])
    })
}

/// Whether `fields` holds `workspace = true`, `workspace` and `true` each at
/// ASCII word boundaries, as `(?-u:\b)workspace\s*=\s*true(?-u:\b)` finds it.
fn holds_workspace_true(fields: &str) -> bool {
    words(fields, "workspace").any(|at| {
        fields[at + "workspace".len()..]
            .trim_start()
            .strip_prefix('=')
            .and_then(|rest| rest.trim_start().strip_prefix("true"))
            .is_some_and(|after| !after.bytes().next().is_some_and(is_ascii_word))
    })
}

fn manifest_line(raw: &str) -> &str {
    raw.split('#').next().unwrap_or_default().trim()
}

/// A manifest's dependencies, however each is written: `foo = "1"`, an
/// inline table, dotted keys (`foo.workspace = true`) or a
/// `[dependencies.foo]` table of its own (upstream
/// `rustManifestDependencies`).
fn manifest_dependencies(text: &str) -> Vec<ManifestDependency> {
    let mut deps: BTreeMap<(DependencyKind, String), ManifestDependency> = BTreeMap::new();
    fn entry<'d>(
        deps: &'d mut BTreeMap<(DependencyKind, String), ManifestDependency>,
        kind: DependencyKind,
        name: &str,
    ) -> &'d mut ManifestDependency {
        let key = name.replace('-', "_");
        deps.entry((kind, key.clone()))
            .or_insert_with(|| ManifestDependency {
                key: key.clone(),
                package: key,
                path: None,
                workspace: false,
                kind,
            })
    }
    fn read(dep: &mut ManifestDependency, fields: &str) {
        if let Some(package) = quoted_field(fields, "package") {
            dep.package = package.replace('-', "_");
        }
        if let Some(path) = quoted_field(fields, "path") {
            dep.path = Some(path.replace('\\', "/"));
        }
        if holds_workspace_true(fields) {
            dep.workspace = true;
        }
    }
    let mut kind: Option<DependencyKind> = None;
    let mut table: Option<(DependencyKind, String)> = None;
    for raw in text.lines() {
        let line = manifest_line(raw);
        if line.starts_with('[') {
            kind = None;
            table = None;
            let header = line.trim_start_matches('[').trim_end_matches(']').trim();
            if line.starts_with("[[") {
                continue;
            }
            if let Some((workspace, prefix, named)) = dependency_header(header) {
                let of = if workspace {
                    DependencyKind::Workspace
                } else {
                    match prefix {
                        Some("dev-") => DependencyKind::Dev,
                        Some("build-") => DependencyKind::Build,
                        _ => DependencyKind::Normal,
                    }
                };
                match named {
                    Some(name) => {
                        let key = entry(&mut deps, of, name).key.clone();
                        table = Some((of, key));
                    }
                    None => kind = Some(of),
                }
            }
            continue;
        }
        if let Some(table) = &table {
            if let Some(dep) = deps.get_mut(table) {
                read(dep, line);
            }
            continue;
        }
        let Some(of) = kind else {
            continue;
        };
        let Some((name, dotted, value)) = dependency_line(line) else {
            continue;
        };
        let fields = match dotted {
            Some(dotted) => format!("{dotted} = {value}"),
            None => value.to_string(),
        };
        read(entry(&mut deps, of, name), &fields);
    }
    deps.into_values().collect()
}

/// A manifest's `[package] name`, read in its section.
fn package_name(text: &str) -> Option<String> {
    let mut in_package = false;
    for raw in text.lines() {
        let line = manifest_line(raw);
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some(rest) = line.strip_prefix("name") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']).trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// What a manifest's `edition` field says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EditionField {
    /// `edition = "2021"`: the value as written.
    Written(String),
    /// `edition.workspace = true` (or `edition = { workspace = true }`): the
    /// workspace root's `[workspace.package] edition`.
    Inherited,
}

/// The `edition` field of a manifest's `[table]` (`package`, or
/// `workspace.package`), `None` when the table writes none.
fn edition_field(text: &str, table: &str) -> Option<EditionField> {
    let header = format!("[{table}]");
    let mut inside = false;
    for raw in text.lines() {
        let line = manifest_line(raw);
        if line.starts_with('[') {
            inside = line == header;
            continue;
        }
        if !inside {
            continue;
        }
        let Some(rest) = line.strip_prefix("edition") else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(dotted) = rest.strip_prefix('.') {
            if holds_workspace_true(dotted) && dotted.trim_start().starts_with("workspace") {
                return Some(EditionField::Inherited);
            }
            continue;
        }
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        let value = value.trim();
        if value.starts_with('{') {
            return Some(if holds_workspace_true(value) {
                EditionField::Inherited
            } else {
                EditionField::Written(value.to_string())
            });
        }
        return Some(EditionField::Written(
            value.trim_matches(['"', '\'']).trim().to_string(),
        ));
    }
    None
}

/// Whether a manifest makes its directory a workspace's root: it writes a
/// `[workspace]` table (or a `[workspace.…]` one, which implies it).
fn is_workspace_manifest(text: &str) -> bool {
    text.lines()
        .map(manifest_line)
        .any(|line| line == "[workspace]" || line.starts_with("[workspace."))
}

/// Whether the package of the manifest in `dir` is a Rust 2015 crate: its
/// `[package]` writes no `edition`, or `"2015"`, or inherits `"2015"` from
/// the `[workspace.package]` of its workspace's root (the nearest manifest
/// at or above `dir` that is one). Any other value, one not recognized, and
/// an inherited one the root does not write (or no root) read as 2018 or
/// later.
fn is_edition_2015(manifests: &BTreeMap<String, String>, dir: &str) -> bool {
    let Some(text) = manifests.get(dir) else {
        return false;
    };
    match edition_field(text, "package") {
        None => true,
        Some(EditionField::Written(value)) => value == "2015",
        Some(EditionField::Inherited) => {
            let mut at = dir.to_string();
            loop {
                if let Some(root) = manifests
                    .get(&at)
                    .filter(|text| is_workspace_manifest(text))
                {
                    return edition_field(root, "workspace.package")
                        == Some(EditionField::Written("2015".to_string()));
                }
                if at.is_empty() {
                    return false;
                }
                at = parent_dir(&at);
            }
        }
    }
}

/// The target roots a manifest names with a `path` of their own: `[lib]`,
/// each `[[bin]]`, and each `[[example]]`, `[[test]]` and `[[bench]]`, as
/// written.
fn target_paths(text: &str) -> (Option<String>, Vec<String>, Vec<String>) {
    #[derive(PartialEq)]
    enum Table {
        Lib,
        Bin,
        Other,
        None,
    }
    let mut table = Table::None;
    let (mut lib, mut bins, mut others) = (None, Vec::new(), Vec::new());
    for raw in text.lines() {
        let line = manifest_line(raw);
        if line.starts_with('[') {
            table = match line {
                "[lib]" => Table::Lib,
                "[[bin]]" => Table::Bin,
                "[[example]]" | "[[test]]" | "[[bench]]" => Table::Other,
                _ => Table::None,
            };
            continue;
        }
        if table == Table::None {
            continue;
        }
        let Some(rest) = line.strip_prefix("path") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim();
        let Some(value) = value
            .strip_prefix('"')
            .and_then(|v| v.split('"').next())
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.split('\'').next()))
        else {
            continue;
        };
        let value = value.replace('\\', "/");
        match table {
            Table::Lib => lib = Some(value),
            Table::Bin => bins.push(value),
            Table::Other => others.push(value),
            Table::None => {}
        }
    }
    (lib, bins, others)
}

/// A path a manifest in `dir` writes, as a project path; `None` when it
/// leaves the project, which nothing here reads or names.
fn manifest_join(dir: &str, relative: &str) -> Option<String> {
    let joined = pathutil::lexical_relative(&join(dir, relative))?;
    let joined = joined.trim_end_matches('/').to_string();
    Some(if joined == "." { String::new() } else { joined })
}

/// One of the project's crates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RustCrate {
    /// Its package name as code writes it (`tokio_test`).
    pub(crate) name: String,
    /// Each dependency of any kind that is a project crate: the name code
    /// writes → that crate's directory.
    pub(crate) keys: BTreeMap<String, String>,
    /// The project crates its `[dependencies]` name, by directory.
    pub(crate) deps: BTreeSet<String>,
    /// The library root its manifest gives a `path` of its own.
    pub(crate) lib: Option<String>,
    /// The binaries' roots its manifest gives a `path`.
    pub(crate) bins: Vec<String>,
    /// The examples', tests' and benches' roots its manifest gives a `path`.
    pub(crate) others: Vec<String>,
    /// Whether it is a Rust 2015 crate ([`is_edition_2015`]), whose `use`
    /// paths start from its root.
    pub(crate) edition_2015: bool,
}

/// The project's crates and which of them each depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RustCrateGraph {
    /// The project's crates by directory: the root package's is `""`.
    pub(crate) crates: BTreeMap<String, RustCrate>,
    /// A crate's directory → itself and every project crate it depends on,
    /// transitively.
    pub(crate) reach: BTreeMap<String, BTreeSet<String>>,
}

impl RustCrateGraph {
    /// The crates of every manifest at or above an indexed `.rs` file, the
    /// root's included, read as source files are (a regular file within the
    /// size limit, under the root).
    pub fn load(project_root: &str, files: &[String]) -> Self {
        let read = |relative: &str| -> Option<String> {
            let path = pathutil::lexical_path_within_root(project_root, relative)?;
            crate::context::read_source_file(
                &path,
                relative,
                codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
            )
        };
        let mut manifests: BTreeMap<String, String> = BTreeMap::new();
        for relative in crate::rust_scope::rust_manifest_inputs(files) {
            if let Some(text) = read(&relative) {
                manifests.insert(parent_dir(&relative), text);
            }
        }
        Self::of(&manifests)
    }

    /// The graph of `manifests`, by directory.
    pub(crate) fn of(manifests: &BTreeMap<String, String>) -> Self {
        let mut graph = Self::default();
        let mut by_name: BTreeMap<String, String> = BTreeMap::new();
        for (dir, text) in manifests {
            let Some(name) = package_name(text).map(|name| name.replace('-', "_")) else {
                continue;
            };
            let (lib, bins, others) = target_paths(text);
            let files = |paths: Vec<String>| -> Vec<String> {
                paths
                    .into_iter()
                    .filter_map(|path| manifest_join(dir, &path))
                    .collect()
            };
            by_name.entry(name.clone()).or_insert_with(|| dir.clone());
            graph.crates.insert(
                dir.clone(),
                RustCrate {
                    name,
                    lib: lib.and_then(|lib| manifest_join(dir, &lib)),
                    bins: files(bins),
                    others: files(others),
                    edition_2015: is_edition_2015(manifests, dir),
                    ..RustCrate::default()
                },
            );
        }
        let inherited: BTreeMap<String, ManifestDependency> = manifests
            .get("")
            .map(|text| manifest_dependencies(text))
            .unwrap_or_default()
            .into_iter()
            .filter(|dep| dep.kind == DependencyKind::Workspace)
            .map(|dep| (dep.key.clone(), dep))
            .collect();
        let dirs: Vec<String> = graph.crates.keys().cloned().collect();
        for dir in &dirs {
            for dep in manifest_dependencies(&manifests[dir]) {
                if dep.kind == DependencyKind::Workspace {
                    continue;
                }
                let shared = dep.workspace.then(|| inherited.get(&dep.key)).flatten();
                let at = match shared {
                    Some(shared) => shared.path.as_deref().and_then(|p| manifest_join("", p)),
                    None => dep.path.as_deref().and_then(|p| manifest_join(dir, p)),
                };
                let to = match at {
                    Some(at) if graph.crates.contains_key(&at) => Some(at),
                    // A path written, but no crate the project holds there,
                    // or one that leaves the root: an outside crate.
                    Some(_) => None,
                    None if dep.path.is_some() || shared.is_some_and(|s| s.path.is_some()) => None,
                    None => by_name
                        .get(shared.map_or(&dep.package, |shared| &shared.package))
                        .cloned(),
                };
                let Some(to) = to.filter(|to| to != dir) else {
                    continue;
                };
                let entry = graph.crates.get_mut(dir).expect("a crate of the graph");
                entry.keys.insert(dep.key.clone(), to.clone());
                if dep.kind == DependencyKind::Normal {
                    entry.deps.insert(to);
                }
            }
        }
        for dir in &dirs {
            let mut seen = BTreeSet::from([dir.clone()]);
            let mut pending = vec![dir.clone()];
            while let Some(next) = pending.pop() {
                for to in &graph.crates[&next].deps {
                    if seen.insert(to.clone()) {
                        pending.push(to.clone());
                    }
                }
            }
            graph.reach.insert(dir.clone(), seen);
        }
        graph
    }

    /// The directory of the crate `file` is in: the deepest one that holds
    /// it, the root package's (`""`), or `None`.
    pub(crate) fn crate_dir_of(&self, file: &str) -> Option<&str> {
        let mut best: Option<&str> = self.crates.contains_key("").then_some("");
        for dir in self.crates.keys() {
            if !dir.is_empty()
                && file.starts_with(dir.as_str())
                && file.as_bytes().get(dir.len()) == Some(&b'/')
                && best.is_none_or(|best| dir.len() > best.len())
            {
                best = Some(dir.as_str());
            }
        }
        best
    }

    /// Whether a Rust file is a Cargo target's root: `src/lib.rs`,
    /// `src/main.rs`, `src/bin/x.rs`, `tests/x.rs`, `build.rs`, or one its
    /// manifest names; in no crate the manifests name, a `lib.rs` or a
    /// `main.rs`.
    pub fn is_target_root(&self, file: &str) -> bool {
        let Some(dir) = self.crate_dir_of(file) else {
            let base = pathutil::basename(file);
            return base == "lib.rs" || base == "main.rs";
        };
        let krate = &self.crates[dir];
        if krate.lib.as_deref() == Some(file)
            || krate.bins.iter().any(|bin| bin == file)
            || krate.others.iter().any(|other| other == file)
        {
            return true;
        }
        let rel = if dir.is_empty() {
            file
        } else {
            &file[dir.len() + 1..]
        };
        if matches!(rel, "src/lib.rs" | "src/main.rs" | "build.rs") {
            return true;
        }
        let target = |prefix: &str| {
            rel.strip_prefix(prefix).is_some_and(|rest| {
                let mut parts = rest.split('/');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(name), None, None) => name.ends_with(".rs") && name.len() > 3,
                    (Some(name), Some("main.rs"), None) => !name.is_empty(),
                    _ => false,
                }
            })
        };
        target("src/bin/") || target("tests/") || target("examples/") || target("benches/")
    }

    /// Whether a Rust file is the root of a target other than its package's
    /// library: a binary's (`src/main.rs` too), a test's, an example's, a
    /// bench's or a build script's. The files beside such a root are often
    /// other targets' roots (`src/bin/app.rs` beside `src/bin/other.rs`,
    /// the library's `src/app.rs` beside `src/main.rs`), so only a file the
    /// root declares by a `mod` line is a module of it.
    pub fn is_other_root(&self, file: &str) -> bool {
        if !self.is_target_root(file) {
            return false;
        }
        match self.crate_dir_of(file) {
            Some(dir) => match &self.crates[dir].lib {
                Some(lib) => lib != file,
                None => file != join(dir, "src/lib.rs"),
            },
            None => pathutil::basename(file) != "lib.rs",
        }
    }
}

// ----- the module tree --------------------------------------------------------

/// A Rust module, by where its items are written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RustModule {
    /// The file its items are written in.
    pub(crate) file: String,
    /// Where the files of the modules it declares live: `src/sync` for
    /// `src/sync/mod.rs` and `src/sync.rs` alike.
    pub(crate) dir: String,
    /// Its block's open brace, for a module declared inline; `None` for the
    /// file's own.
    pub(crate) block: Option<usize>,
    /// A crate's root, which nothing is above.
    pub(crate) root: bool,
    /// The package's other root, which holds crate-root items too: the
    /// `main.rs` beside its `lib.rs`.
    pub(crate) alt: Option<String>,
}

/// Where a walk ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Walked {
    Module(RustModule),
    /// The standard library, or a crate from outside the project.
    Outside,
}

/// Why a walk stops short of a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// A step names a module the project does not hold: the module it is
    /// looked up in declares none by that name, binds none by a `use`, and
    /// brings none in by a glob, and the name is no crate's. Nothing is
    /// behind it.
    Nowhere,
    /// A step can't be followed: a module a `#[path]` puts elsewhere, a
    /// name a `use` binds through a module that can't be followed, a glob
    /// that may bring it in through a step that can't be followed, two
    /// globs that bring in two modules of the name, a head that names a
    /// project crate the file's manifest does not depend on, no single crate
    /// root, nothing above a root, or too deep a walk.
    Unfollowed,
    /// A step names a module only the standard library or an outside crate
    /// may hold: the module it is looked up in binds the name by a `use`
    /// from outside the project (the standard library's too), or by none,
    /// and nothing of the project brings it in, but a glob that reaches an
    /// outside crate, or walks through such a step, may. Only at a path's
    /// head, in the module the path is written in, can it not be followed,
    /// as [`Stopped::Unfollowed`] can't. A step past the head that names it,
    /// and a glob of another module that would bring it in, find no module
    /// of the project, as [`Stopped::Nowhere`] does, and a lookup through a
    /// module from outside it ([`Modules::module_items`]) finds no item of
    /// the project behind it.
    Outside,
}

/// The steps of a walk under way, as module and name, against `use`s and
/// globs that lead back to one.
type StepsOpen = Vec<(String, Option<usize>, String)>;

/// How a step sees the module it looks a name up in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct View {
    /// From outside it, through a glob of the module given: only what
    /// reaches that one — the modules it declares `pub` so far, its `use`s
    /// and globs of such a `pub` ([`Modules::reaches`]).
    outside: Option<RustModule>,
    /// Whether its private `use`s and globs count ([`UsePath::seen`]): they
    /// do for a path's head, which is looked up in the module the path is
    /// written in, past the head only for a path written inside the module,
    /// and for a glob from inside it.
    inside: bool,
}

impl View {
    /// A path's head, in the module the path is written in (or a 2015
    /// crate's root).
    const HEAD: Self = Self {
        outside: None,
        inside: true,
    };

    /// A step past a path's head, written inside the module or not.
    fn past_head(writer_inside: bool) -> Self {
        Self {
            outside: None,
            inside: writer_inside,
        }
    }

    /// A glob's module, from `glober`, a module inside it or not.
    fn of_glob(inside: bool, glober: &RustModule) -> Self {
        Self {
            outside: (!inside).then(|| glober.clone()),
            inside,
        }
    }
}

/// What a lookup of a name in the project's modules comes to.
#[derive(Debug, Clone)]
enum Lookup<T> {
    /// What it found: nothing when the modules hold no such name.
    Found(T),
    /// It can't be followed: a step of a path can't be followed
    /// ([`Stopped::Unfollowed`]), a `use` has one segment, or too many
    /// lookups are open at once. A step that names a module the project does
    /// not hold ([`Stopped::Nowhere`]) finds nothing instead.
    Unfollowed,
    /// It reached a module whose contents can't be told — its braces don't
    /// close, or one of its `use`s can't be read — and nothing else stopped
    /// it: the answer is that module's, which no other module gives.
    Untold,
}

impl<T> Lookup<T> {
    /// What it found; `None` when it can't be followed or told.
    fn found(self) -> Option<T> {
        match self {
            Self::Found(found) => Some(found),
            Self::Unfollowed | Self::Untold => None,
        }
    }
}

/// The ids a lookup found, in the order found.
type Ids = Arc<Vec<String>>;

/// The module lookups under way, as module, name, and whether from a glob
/// outside the module and from inside it ([`Modules::module_items`]).
type OpenLookups = HashSet<(String, Option<usize>, String, (bool, bool))>;

type ScopedKey = (String, i64, i64, String, String);

/// A file's nodes, ordered by name (stably: file order within a name).
type NamesInFile = Arc<Vec<Arc<Node>>>;

/// A `use`'s items where a reference is: file, name, block, `use` offset.
type VisibleKey = (String, String, i64, usize);

/// A step [`Modules::submodule`] takes to what a module passes on, with no
/// step open: the module, the name, how deep the walk is and how it sees
/// the module.
type StepKey = (RustModule, String, usize, View);

/// A file, a name and a module of the file (`None` for its top level):
/// what [`Modules::visible_use`] keeps an answer by.
type VisibleUseKey = (String, String, Option<usize>);

/// What a glob brings in under a name ([`Modules::glob_brings`]): `None`
/// for nothing.
type GlobBrought = Option<Lookup<Vec<Arc<Node>>>>;

/// A lookup [`Modules::module_items`] takes into a module's globs, with no
/// other lookup open: the module, the name, whether the reader is inside the
/// module, the glob's module from outside it and whether the lookup goes
/// through it.
type LookupKey = (RustModule, String, bool, Option<RustModule>, bool);

/// The memos of one resolution pass.
#[derive(Debug, Default)]
pub struct RustTables {
    graph: OnceLock<Arc<RustCrateGraph>>,
    names_in_file: Mutex<HashMap<String, NamesInFile>>,
    use_items: Mutex<HashMap<(String, String), Option<Ids>>>,
    visible_items: Mutex<HashMap<VisibleKey, Option<Ids>>>,
    glob_items: Mutex<HashMap<(String, String), Lookup<Ids>>>,
    path_targets: Mutex<HashMap<String, Option<Arc<Node>>>>,
    scoped: Mutex<HashSet<ScopedKey>>,
    /// What a module passes on under a name, for the steps taken with no
    /// step open, which follows from the question alone: in a module whose
    /// globs all walk through it, each glob's walk asks it.
    steps: Mutex<HashMap<StepKey, Result<RustModule, Stopped>>>,
    /// What a module's globs bring in under a name, for the lookups taken
    /// with no other lookup open, as for `steps`.
    lookups: Mutex<HashMap<LookupKey, Lookup<Vec<Arc<Node>>>>>,
    /// The `use`s visible in a file's module under a name no `use` written
    /// in a block binds, by the file, the name and the module.
    visible_uses: Mutex<HashMap<VisibleUseKey, Option<Arc<VisibleUse>>>>,
    /// The first segments of the project's `use` paths that bind a name in
    /// a file ([`bound_from`]), by the file and the name.
    bound_roots: Mutex<HashMap<(String, String), BTreeSet<String>>>,
}

impl RustTables {
    pub fn new() -> Self {
        Self::default()
    }
}

/// One resolution question's view of the project's Rust modules.
struct Modules<'c> {
    context: &'c dyn ResolutionContext,
    tables: Arc<RustTables>,
    graph: Arc<RustCrateGraph>,
    outside: Arc<crate::rust_scope::RustCrates>,
}

fn modules(context: &dyn ResolutionContext) -> Modules<'_> {
    let tables = context.rust_tables();
    let graph = Arc::clone(tables.graph.get_or_init(|| {
        Arc::new(RustCrateGraph::load(
            context.get_project_root(),
            &context.get_all_files_shared(),
        ))
    }));
    Modules {
        context,
        tables,
        graph,
        outside: context.get_rust_crates(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Modules<'_> {
    /// `file`'s layout; an unreadable file's is an empty one, as an empty
    /// file's is.
    fn layout(&self, file: &str) -> Option<Arc<RustLayout>> {
        static EMPTY: OnceLock<Arc<RustLayout>> = OnceLock::new();
        Some(
            self.context
                .source_facts(file)
                .map(|facts| facts.rust_layout())
                .unwrap_or_else(|| {
                    Arc::clone(EMPTY.get_or_init(|| Arc::new(RustLayout::read(""))))
                }),
        )
    }

    /// The offset of 1-based `line`, `column` of `file`.
    fn offset(&self, file: &str, line: i64, column: i64) -> usize {
        let facts = self.context.source_facts(file);
        line_offset(facts.as_deref().map(|facts| facts.lines()), line, column)
    }

    fn exists(&self, file: &str) -> bool {
        self.context.is_indexed_file(file)
    }

    fn nodes_named(&self, file: &str, name: &str) -> Vec<Arc<Node>> {
        let index = {
            let hit = lock(&self.tables.names_in_file).get(file).cloned();
            match hit {
                Some(index) => index,
                None => {
                    let mut index = self.context.get_nodes_in_file_shared(file);
                    index.sort_by(|a, b| a.name.cmp(&b.name));
                    index.shrink_to_fit();
                    let index = Arc::new(index);
                    lock(&self.tables.names_in_file).insert(file.to_string(), Arc::clone(&index));
                    index
                }
            }
        };
        let start = index.partition_point(|node| node.name.as_str() < name);
        index[start..]
            .iter()
            .take_while(|node| node.name == name)
            .cloned()
            .collect()
    }

    fn crate_of(&self, file: &str) -> Option<(&str, &RustCrate)> {
        let dir = self.graph.crate_dir_of(file)?;
        Some((dir, &self.graph.crates[dir]))
    }

    /// Whether a Rust file is a Cargo target's root
    /// ([`RustCrateGraph::is_target_root`]).
    fn is_target_root(&self, file: &str) -> bool {
        self.graph.is_target_root(file)
    }

    /// The module a Rust file is, at its own top level.
    fn file_module(&self, file: &str) -> RustModule {
        let root = self.is_target_root(file);
        let dir = if root || pathutil::basename(file) == "mod.rs" {
            parent_dir(file)
        } else {
            file.strip_suffix(".rs").unwrap_or(file).to_string()
        };
        RustModule {
            file: file.to_string(),
            dir,
            block: None,
            root,
            alt: None,
        }
    }

    /// The module `offset` in `file` is written in: the file's, or the
    /// inline one around it.
    fn module_at(&self, file: &str, offset: usize) -> RustModule {
        let own = self.file_module(file);
        let Some(layout) = self.layout(file) else {
            return own;
        };
        let Some(open) = layout.block_at(offset) else {
            return own;
        };
        let mut names = Vec::new();
        let mut at = Some(open);
        while let Some(block) = at.and_then(|open| layout.block(open)) {
            names.push(block.name.clone());
            at = block.parent;
        }
        let mut dir = own.dir;
        for name in names.iter().rev() {
            dir = join(&dir, name);
        }
        RustModule {
            file: file.to_string(),
            dir,
            block: Some(open),
            root: false,
            alt: None,
        }
    }

    fn root_module(file: String) -> RustModule {
        RustModule {
            dir: parent_dir(&file),
            file,
            block: None,
            root: true,
            alt: None,
        }
    }

    /// The root of the crate `file` is in — what its `crate::` names: a
    /// test, example, bench or bin target's own file, else the package's
    /// `src/lib.rs` (or `src/main.rs`); in no crate the manifests name, the
    /// nearest `lib.rs` or `main.rs` above it. `None` when no single root is
    /// the file's: a `tests/support/` module serves every test that declares
    /// it.
    fn crate_root_module(&self, file: &str) -> Option<RustModule> {
        let Some((dir, krate)) = self.crate_of(file) else {
            return self.nearest_root_module(file);
        };
        if krate.others.iter().any(|other| other == file) {
            return Some(Self::root_module(file.to_string()));
        }
        let base = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let rel = &file[base.len()..];
        for prefix in ["src/bin/", "tests/", "examples/", "benches/"] {
            let Some(rest) = rel.strip_prefix(prefix) else {
                continue;
            };
            let (name, nested) = match rest.split_once('/') {
                Some((name, _)) => (name, true),
                None => (rest, false),
            };
            if !nested && name.ends_with(".rs") && name.len() > 3 {
                return self
                    .exists(file)
                    .then(|| Self::root_module(file.to_string()));
            }
            if nested && !name.is_empty() {
                let main = format!("{base}{prefix}{name}/main.rs");
                return self.exists(&main).then(|| Self::root_module(main));
            }
        }
        if !rel.starts_with("src/") {
            // A root its manifest places elsewhere: the nearest one whose
            // directory holds the file.
            let holds = |root: &&String| {
                let root_dir = parent_dir(root);
                (root_dir.is_empty()
                    || (file.starts_with(root_dir.as_str())
                        && file.as_bytes().get(root_dir.len()) == Some(&b'/')))
                    && self.exists(root)
            };
            let own = krate
                .lib
                .iter()
                .chain(&krate.bins)
                .filter(holds)
                .max_by(|a, b| a.len().cmp(&b.len()).then_with(|| b.cmp(a)));
            return own.map(|root| Self::root_module(root.clone()));
        }
        let lib = format!("{base}src/lib.rs");
        let main = format!("{base}src/main.rs");
        let (has_lib, has_main) = (self.exists(&lib), self.exists(&main));
        if !has_lib && !has_main {
            return None;
        }
        let (root, alt) = if has_main && (file == main || !has_lib) {
            (main, has_lib.then_some(lib))
        } else {
            (lib, has_main.then_some(main))
        };
        Some(RustModule {
            file: root,
            dir: format!("{base}src"),
            block: None,
            root: true,
            alt,
        })
    }

    /// For a file no manifest covers, the crate root nearest above it.
    fn nearest_root_module(&self, file: &str) -> Option<RustModule> {
        let mut dir = parent_dir(file);
        for _ in 0..64 {
            for name in ["lib.rs", "main.rs"] {
                let root = join(&dir, name);
                if self.exists(&root) {
                    return Some(RustModule {
                        file: root,
                        dir,
                        block: None,
                        root: true,
                        alt: None,
                    });
                }
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(&dir);
        }
        None
    }

    /// The root of a project crate's library: what a path that starts with
    /// the crate's name walks from.
    fn lib_module(&self, crate_dir: &str) -> Option<RustModule> {
        let file = self
            .graph
            .crates
            .get(crate_dir)
            .and_then(|krate| krate.lib.clone())
            .unwrap_or_else(|| join(crate_dir, "src/lib.rs"));
        self.exists(&file).then(|| Self::root_module(file))
    }

    /// The module a `use` path `segs` written in `written_in` walks from:
    /// in a Rust 2015 crate, its root for a path whose head is no `crate`,
    /// `self` or `super` (Rust 2015 reads every `use` path from there, a
    /// function's too); elsewhere, and in a file of no crate the manifests
    /// name, the module it is written in. [`Stopped::Unfollowed`] for a 2015
    /// crate with no single root.
    fn use_origin(&self, segs: &[String], written_in: &RustModule) -> Result<RustModule, Stopped> {
        let from_root = segs
            .first()
            .is_some_and(|head| !matches!(head.as_str(), "crate" | "self" | "super"))
            && self
                .crate_of(&written_in.file)
                .is_some_and(|(_, krate)| krate.edition_2015);
        if !from_root {
            return Ok(written_in.clone());
        }
        self.crate_root_module(&written_in.file)
            .ok_or(Stopped::Unfollowed)
    }

    /// The items a `use` path written in `written_in` names
    /// ([`Self::use_path_items`] from its [`Self::use_origin`]); `through`
    /// as there.
    fn use_items_from(
        &self,
        segs: &[String],
        written_in: &RustModule,
        seen: &mut OpenLookups,
        through: bool,
    ) -> Lookup<Vec<Arc<Node>>> {
        match self.use_origin(segs, written_in) {
            Ok(from) => self.use_path_items(segs, &from, written_in, seen, through),
            Err(_) => Lookup::Unfollowed,
        }
    }

    /// The module `name` that `m` declares: inline (`mod name { … }`), else
    /// `<name>.rs` or `<name>/mod.rs` in its directory, else one it passes on
    /// under that name ([`Self::passed_on`]); seen as `view` gives.
    /// [`Stopped::Unfollowed`] for one a `#[path]` puts elsewhere, whose file
    /// cannot be told from its name; [`Stopped::Nowhere`] for any in an
    /// inline `m` that can't be told ([`ModBlock::told`]), whose lookups are
    /// [`Lookup::Untold`]. From outside `m`, a module it declares
    /// without `pub` is none, and a file is its module only when it declares
    /// that module `pub`. In the root of a target other than the library
    /// ([`RustCrateGraph::is_other_root`]) a file is a module only when the
    /// root declares it, as Rust's `mod` lines do; a library's modules are
    /// read by their files, upstream's reading.
    fn submodule(
        &self,
        m: &RustModule,
        name: &str,
        depth: usize,
        open: &mut StepsOpen,
        view: &View,
    ) -> Result<RustModule, Stopped> {
        let dir = join(&m.dir, name);
        let Some(layout) = self.layout(&m.file) else {
            return Err(Stopped::Unfollowed);
        };
        // What an inline module that can't be told declares and binds is
        // not read: a step from it finds nothing, as one through a module
        // that can't be told links nothing.
        if m.block
            .and_then(|open| layout.block(open))
            .is_some_and(|block| !block.told)
        {
            return Err(Stopped::Nowhere);
        }
        let declared = layout.mod_decls.get(&(m.block, name.to_string()));
        // Seen from outside, the declaration reaches the glob's module or
        // the module is none.
        let reached = |reach: &Reach| match &view.outside {
            None => true,
            Some(glober) => self.reaches(reach, m, glober),
        };
        if declared.is_some_and(|reach| !reached(reach)) {
            return Err(Stopped::Nowhere);
        }
        if layout.path_mods.contains(name) {
            return Err(Stopped::Unfollowed);
        }
        if let Some(block) = layout
            .children
            .get(&(m.block, name.to_string()))
            .map(|index| &layout.blocks[*index])
        {
            return Ok(RustModule {
                file: m.file.clone(),
                dir,
                block: Some(block.open),
                root: false,
                alt: None,
            });
        }
        if (view.outside.is_none() || declared.is_some())
            && (declared.is_some() || !self.graph.is_other_root(&m.file))
        {
            for file in [format!("{dir}.rs"), format!("{dir}/mod.rs")] {
                if self.exists(&file) {
                    return Ok(RustModule {
                        file,
                        dir,
                        block: None,
                        root: false,
                        alt: None,
                    });
                }
            }
        }
        if depth >= MAX_DEPTH {
            return Err(Stopped::Unfollowed);
        }
        let key = (m.file.clone(), m.block, name.to_string());
        if open.contains(&key) {
            // A `use` or a glob that leads back to this step binds nothing
            // the step doesn't.
            return Err(Stopped::Nowhere);
        }
        // With no step open, what the module passes on follows from the
        // question alone: read once, not once per glob that walks it.
        let memo = open
            .is_empty()
            .then(|| (m.clone(), name.to_string(), depth, view.clone()));
        if let Some(memo) = &memo {
            let known = lock(&self.tables.steps).get(memo).cloned();
            if let Some(known) = known {
                return known;
            }
        }
        open.push(key);
        let found = self.passed_on(m, name, &layout, depth, open, view);
        open.pop();
        if let Some(memo) = memo {
            lock(&self.tables.steps).insert(memo, found.clone());
        }
        found
    }

    /// Whether a declaration of module `m` whose `pub` reaches as `reach`
    /// reaches the module `observer`: `pub` anywhere, none in `m` and the
    /// modules inside it, `pub(super)` in the module around `m`, `pub(in
    /// path)` in the module the path names, `pub(crate)` in the files of
    /// `m`'s crate. A restriction whose module can't be told reaches
    /// anywhere, as `pub` does.
    fn reaches(&self, reach: &Reach, m: &RustModule, observer: &RustModule) -> bool {
        match reach {
            Reach::Pub => true,
            Reach::Private => self.module_within(observer, m),
            Reach::Super => self
                .super_module(m)
                .is_none_or(|parent| self.module_within(observer, &parent)),
            Reach::Crate => {
                self.graph.crate_dir_of(&observer.file) == self.graph.crate_dir_of(&m.file)
            }
            Reach::In(segs) => {
                // The module the path names, by its steps' names: from
                // `crate`, `self` or `super`, a 2015 path from the root.
                let (head, rest) = match segs.first().map(String::as_str) {
                    Some(head @ ("crate" | "self" | "super")) => (head, &segs[1..]),
                    _ => ("crate", &segs[..]),
                };
                let mut scope = match head {
                    "self" => Some(m.clone()),
                    "super" => self.super_module(m),
                    _ => self.crate_root_module(&m.file),
                };
                let mut names = rest;
                while let Some((seg, tail)) = names.split_first()
                    && matches!(seg.as_str(), "self" | "super")
                {
                    if seg == "super" {
                        scope = scope.and_then(|module| self.super_module(&module));
                    }
                    names = tail;
                }
                let Some(scope) = scope else {
                    return true;
                };
                if names.is_empty() {
                    return self.module_within(observer, &scope);
                }
                let dir = names
                    .iter()
                    .fold(scope.dir.clone(), |dir, name| join(&dir, name));
                observer.dir == dir || observer.dir.starts_with(&format!("{dir}/"))
            }
        }
    }

    /// The module `name` that `m` passes on by a `use` of its own level,
    /// else that a glob of its level brings in, as Rust looks a name up
    /// past a module's own items: a glob of a module `m` is inside (`use
    /// super::*;`) sees every module that one declares or passes on, a glob
    /// of any other only those it makes public, through its `pub` `use`s
    /// and globs in turn. `view` tells which of `m`'s `use`s and globs count
    /// ([`View`]). [`Stopped::Nowhere`] when no such `use` reaches a module
    /// and no glob brings one in. [`Stopped::Outside`] when a `use` takes
    /// the name from outside the project (the standard library's too), or
    /// none binds it and only globs that reach an outside crate may bring
    /// it in: which modules such a glob brings in is not read. A module a
    /// glob of the project brings in is the answer beside such a glob:
    /// Rust compiles a path through the name only where the outside crate's
    /// glob brings in nothing of that name, and upstream skips that glob.
    /// A glob of a module that holds the name only from outside the project
    /// ([`Stopped::Outside`] there) brings in no module of the project.
    /// [`Stopped::Unfollowed`] when a `use` takes it through a step that
    /// can't be followed, when two globs bring in two modules of the name,
    /// and when a glob can't be followed. A `use` or a glob with no `pub`
    /// counts only where `view` is from inside `m` ([`UsePath::seen`]): a
    /// path written outside `m` doesn't step through `m`'s private imports.
    fn passed_on(
        &self,
        m: &RustModule,
        name: &str,
        layout: &RustLayout,
        depth: usize,
        open: &mut StepsOpen,
        view: &View,
    ) -> Result<RustModule, Stopped> {
        let here = |path: &UsePath| path.scope.is_none() && layout.block_at(path.at) == m.block;
        let seen = |path: &UsePath| {
            here(path)
                && path.seen(view.inside)
                && view
                    .outside
                    .as_ref()
                    .is_none_or(|glober| self.reaches(&path.reach, m, glober))
        };
        let mut stopped = Stopped::Nowhere;
        for path in layout.named(name).filter(|path| seen(path)) {
            let walked = self
                .use_origin(&path.segs, m)
                .and_then(|from| self.walk_open(&path.segs, &from, m, depth + 1, open));
            match walked {
                Ok(Walked::Module(passed)) => return Ok(passed),
                Err(Stopped::Unfollowed) => stopped = Stopped::Unfollowed,
                Ok(Walked::Outside) | Err(Stopped::Outside) => {
                    if stopped == Stopped::Nowhere {
                        stopped = Stopped::Outside;
                    }
                }
                Err(Stopped::Nowhere) => {}
            }
        }
        // A name the standard library's `use` binds leaves the project too.
        if stopped == Stopped::Nowhere && layout.std_named(name).any(seen) {
            stopped = Stopped::Outside;
        }
        if stopped != Stopped::Nowhere {
            return Err(stopped);
        }
        // `use sync::*;` walks through this very step, which is open, and
        // brings in nothing.
        let mut brought: Option<RustModule> = None;
        let mut outside = false;
        // A second glob of one path walks as the first did.
        let mut walked: HashSet<&[String]> = HashSet::new();
        for glob in layout.globs().filter(|path| seen(path)) {
            if layout.globs_repeat && !walked.insert(glob.segs.as_slice()) {
                continue;
            }
            #[cfg(test)]
            tests::GLOB_WALKS.with(|walks| walks.set(walks.get() + 1));
            let walked = self
                .use_origin(&glob.segs, m)
                .and_then(|from| self.walk_open(&glob.segs, &from, m, depth + 1, open));
            match walked {
                Err(Stopped::Nowhere) => {}
                Ok(Walked::Module(globbed)) => {
                    let view = View::of_glob(self.module_within(m, &globbed), m);
                    match self.submodule(&globbed, name, depth + 1, open, &view) {
                        Ok(module) if brought.as_ref().is_none_or(|first| *first == module) => {
                            brought = Some(module);
                        }
                        Err(Stopped::Nowhere | Stopped::Outside) => {}
                        Ok(_) | Err(Stopped::Unfollowed) => return Err(Stopped::Unfollowed),
                    }
                }
                Ok(Walked::Outside) | Err(Stopped::Outside) => outside = true,
                Err(Stopped::Unfollowed) => return Err(Stopped::Unfollowed),
            }
        }
        match brought {
            Some(module) => Ok(module),
            None if outside => Err(Stopped::Outside),
            None => Err(Stopped::Nowhere),
        }
    }

    /// The module `m` is declared in — what `super::` names — or `None`
    /// above a crate's root.
    fn super_module(&self, m: &RustModule) -> Option<RustModule> {
        if let Some(open) = m.block {
            let layout = self.layout(&m.file)?;
            let parent = layout.block(open)?.parent;
            return Some(match parent {
                Some(parent) => RustModule {
                    file: m.file.clone(),
                    dir: parent_dir(&m.dir),
                    block: Some(parent),
                    root: false,
                    alt: None,
                },
                None => self.file_module(&m.file),
            });
        }
        if m.root {
            return None;
        }
        let dir = parent_dir(&m.dir);
        let mut files = vec![join(&dir, "mod.rs")];
        if !dir.is_empty() {
            files.push(format!("{dir}.rs"));
        }
        files.push(join(&dir, "lib.rs"));
        files.push(join(&dir, "main.rs"));
        files
            .into_iter()
            .find(|file| self.exists(file))
            .map(|file| self.file_module(&file))
    }

    /// The module the segments of a path walk to from `from`, the module
    /// the path is written in: `crate::`, `self::` and `super::` as Rust
    /// reads them; a module `from` declares (2018 paths start from the
    /// current module); a project crate by the name its manifest gives the
    /// file's crate, or by its own. [`Walked::Outside`] for the standard
    /// library and every other crate; [`Stopped::Nowhere`] when a step
    /// names a module the project does not hold, a step past the head that
    /// only they may fill there ([`Stopped::Outside`]) included, wherever
    /// the path is written; [`Stopped::Unfollowed`] when one can't be
    /// followed, and [`Stopped::Outside`] when the head is a name only they
    /// may fill in the module `from`. `writer` is the
    /// module the path is written in (`from` but for a 2015 crate's bare
    /// `use` path, which starts from the root): a step past the head reads a
    /// private glob of a module only when `writer` is inside it.
    fn walk(
        &self,
        segs: &[String],
        from: &RustModule,
        writer: &RustModule,
        depth: usize,
    ) -> Result<Walked, Stopped> {
        self.walk_open(segs, from, writer, depth, &mut Vec::new())
    }

    fn walk_open(
        &self,
        segs: &[String],
        from: &RustModule,
        writer: &RustModule,
        depth: usize,
        open: &mut StepsOpen,
    ) -> Result<Walked, Stopped> {
        let Some((first, rest)) = segs.split_first() else {
            return Ok(Walked::Module(from.clone()));
        };
        let mut at = match first.as_str() {
            "crate" => self
                .crate_root_module(&from.file)
                .ok_or(Stopped::Unfollowed),
            "self" => Ok(from.clone()),
            "super" => self.super_module(from).ok_or(Stopped::Unfollowed),
            root if STD_ROOTS.contains(&root) => return Ok(Walked::Outside),
            head => match self.submodule(from, head, depth, open, &View::HEAD) {
                Ok(module) => Ok(module),
                Err(stopped) => {
                    let own = self.crate_of(&from.file);
                    let dep = own.and_then(|(dir, krate)| {
                        if krate.name == head {
                            Some(dir.to_string())
                        } else {
                            krate.keys.get(head).cloned()
                        }
                    });
                    match dep {
                        Some(dep) => self.lib_module(&dep).ok_or(Stopped::Unfollowed),
                        None if self.outside.dependencies.contains(head) => {
                            return Ok(Walked::Outside);
                        }
                        // A project crate the file's manifest does not
                        // depend on: the path leaves its crate.
                        None if self.graph.crates.values().any(|krate| krate.name == head) => {
                            Err(Stopped::Unfollowed)
                        }
                        None => Err(stopped),
                    }
                }
            },
        };
        for seg in rest {
            let module = at?;
            at = match seg.as_str() {
                "self" => Ok(module),
                "super" => self.super_module(&module).ok_or(Stopped::Unfollowed),
                name => {
                    let inside = self.module_within(writer, &module);
                    match self.submodule(&module, name, depth, open, &View::past_head(inside)) {
                        // Past the head, a name only the standard library
                        // or an outside crate may hold in the module is no
                        // module of the project, inside the module or out:
                        // the step finds nothing, as one to a module the
                        // project does not hold does.
                        Err(Stopped::Outside) => return Err(Stopped::Nowhere),
                        step => step,
                    }
                }
            };
        }
        at.map(Walked::Module)
    }

    /// The items `m` declares as `name` at its own level: not in a module it
    /// declares inline, nor inside a function. From `outside`, only those
    /// whose `pub` reaches it.
    fn declared_items(
        &self,
        m: &RustModule,
        name: &str,
        outside: Option<&RustModule>,
    ) -> Vec<Arc<Node>> {
        let mut out = Vec::new();
        for file in std::iter::once(&m.file).chain(&m.alt) {
            let Some(layout) = self.layout(file) else {
                continue;
            };
            let facts = self.context.source_facts(file);
            let lines = facts.as_deref().map(|facts| facts.lines());
            let block = if *file == m.file { m.block } else { None };
            for node in self.nodes_named(file, name) {
                if node.language != Language::Rust
                    || node.qualified_name != name
                    || !is_module_item_kind(node.kind)
                {
                    continue;
                }
                let at = line_offset(lines, node.start_line, node.start_column);
                if let Some(glober) = outside {
                    let reach = if node.visibility.as_deref() == Some("private") {
                        &Reach::Private
                    } else {
                        layout.restriction_at(at).unwrap_or(&Reach::Pub)
                    };
                    if !self.reaches(reach, m, glober) {
                        continue;
                    }
                }
                // An `impl`'s or a trait's associated item is the type's.
                if layout.block_at(at) == block && !layout.in_impl_body(at) {
                    out.push(node);
                }
            }
        }
        out
    }

    /// The items named `name` in module `m`, as Rust looks a name up in a
    /// module: the ones it declares, else the ones its `use`s of that name
    /// bring in, else the ones its globs do. An outside crate's add
    /// nothing, as does a `use` that reaches a module that can't be told.
    /// [`Lookup::Untold`] when `m` can't be told, or a module one of them
    /// reaches can't be and none finds an item or can't be followed;
    /// [`Lookup::Unfollowed`] when one of them can't be followed.
    /// `outside` is the module of a glob from outside `m`, which sees only
    /// what reaches it. `reader` is the module the path or the glob that
    /// looks the name up is written in: from outside `m`, a `use` or a glob
    /// of `m` with no `pub` brings in nothing ([`UsePath::seen`]), as Rust
    /// keeps a private import to its module and the modules inside it.
    /// `through` is a lookup through `m` from outside it (a
    /// path or a glob written outside `m`, or one that a lookup under way
    /// from outside another module goes through): there a `use` or a glob of
    /// `m` whose path leaves
    /// the project by a step only the standard library or an outside crate
    /// may bind ([`Stopped::Outside`]) brings in no item of the project, as
    /// one that names an outside crate brings in none, so a name nothing
    /// else of `m` brings in is none, not one left to name matching.
    fn module_items(
        &self,
        m: &RustModule,
        name: &str,
        seen: &mut OpenLookups,
        reader: &RustModule,
        outside: Option<&RustModule>,
        through: bool,
    ) -> Lookup<Vec<Arc<Node>>> {
        let inside = self.module_within(reader, m);
        let key = (
            m.file.clone(),
            m.block,
            name.to_string(),
            (outside.is_some(), inside),
        );
        if seen.contains(&key) {
            return Lookup::Found(Vec::new());
        }
        if seen.len() >= MAX_OPEN_LOOKUPS {
            return Lookup::Unfollowed;
        }
        let Some(layout) = self.layout(&m.file) else {
            return Lookup::Unfollowed;
        };
        if !layout.followable() {
            return Lookup::Untold;
        }
        // With no other lookup open, what the globs bring in follows from
        // the question alone: read once, not once per glob that walks it.
        let memo = seen.is_empty().then(|| {
            (
                m.clone(),
                name.to_string(),
                inside,
                outside.cloned(),
                through,
            )
        });
        seen.insert(key.clone());
        let result = (|| {
            let declared = self.declared_items(m, name, outside);
            if !declared.is_empty() {
                return Lookup::Found(declared);
            }
            let here = |path: &UsePath| {
                path.seen(inside)
                    && outside.is_none_or(|glober| self.reaches(&path.reach, m, glober))
                    && path.scope.is_none()
                    && layout.block_at(path.at) == m.block
            };
            let mut found = Vec::new();
            let mut untold = false;
            for path in layout.named(name).filter(|path| here(path)) {
                match self.use_items_from(&path.segs, m, seen, through) {
                    Lookup::Found(items) => found.extend(items),
                    Lookup::Unfollowed => return Lookup::Unfollowed,
                    Lookup::Untold => untold = true,
                }
            }
            // A `use` of the name shadows the globs.
            if !found.is_empty() {
                return Lookup::Found(found);
            }
            if untold {
                return Lookup::Untold;
            }
            if let Some(memo) = &memo {
                let known = lock(&self.tables.lookups).get(memo).cloned();
                if let Some(known) = known {
                    return known;
                }
            }
            let globs: Vec<&UsePath> = layout.globs().filter(|path| here(path)).collect();
            let found = self.globbed_items(
                &globs,
                layout.globs_repeat,
                &|_| m.clone(),
                name,
                seen,
                through,
            );
            if let Some(memo) = memo {
                lock(&self.tables.lookups).insert(memo, found.clone());
            }
            found
        })();
        seen.remove(&key);
        result
    }

    /// The items named `name` that `globs` bring in, each walked from the
    /// module `from_of` gives for it: all of it from inside, its public
    /// part from anywhere else. When none brings the name in,
    /// [`Lookup::Unfollowed`] if one can't be followed, else
    /// [`Lookup::Untold`] if one reaches a module that can't be told.
    /// `through` as [`Self::module_items`] gives: a glob whose path leaves
    /// the project ([`Stopped::Outside`]) brings in nothing.
    fn globbed_items(
        &self,
        globs: &[&UsePath],
        repeat: bool,
        from_of: &dyn Fn(&UsePath) -> RustModule,
        name: &str,
        seen: &mut OpenLookups,
        through: bool,
    ) -> Lookup<Vec<Arc<Node>>> {
        let mut found = Vec::new();
        let mut unfollowed = false;
        let mut untold = false;
        // Globs of one path written in one module walk alike: where the
        // file's globs repeat a path (`repeat`), the walk of a path met a
        // second time is kept, and every later glob of that path from that
        // module brings in what it brought.
        let mut met: HashMap<&[String], usize> = HashMap::new();
        let mut kept: Vec<(RustModule, GlobBrought)> = Vec::new();
        for glob in globs {
            let from = from_of(glob);
            if !repeat {
                match self.glob_brings(glob, &from, name, seen, through) {
                    None => {}
                    Some(Lookup::Found(items)) => found.extend(items),
                    Some(Lookup::Unfollowed) => unfollowed = true,
                    Some(Lookup::Untold) => untold = true,
                }
                continue;
            }
            let segs = glob.segs.as_slice();
            let brought = match met.get(segs).copied() {
                None => {
                    met.insert(segs, usize::MAX);
                    self.glob_brings(glob, &from, name, seen, through)
                }
                Some(usize::MAX) => {
                    let brought = self.glob_brings(glob, &from, name, seen, through);
                    met.insert(segs, kept.len());
                    kept.push((from, brought.clone()));
                    brought
                }
                Some(at) if kept[at].0 == from => kept[at].1.clone(),
                Some(_) => self.glob_brings(glob, &from, name, seen, through),
            };
            match brought {
                None => {}
                Some(Lookup::Found(items)) => found.extend(items),
                Some(Lookup::Unfollowed) => unfollowed = true,
                Some(Lookup::Untold) => untold = true,
            }
        }
        if !found.is_empty() || !(unfollowed || untold) {
            Lookup::Found(found)
        } else if unfollowed {
            Lookup::Unfollowed
        } else {
            Lookup::Untold
        }
    }

    /// What `glob`, written in `from`, brings in under `name` for
    /// [`Self::globbed_items`]: `None` for nothing, as for a glob of a
    /// module the project does not hold; else what a lookup of the name in
    /// the module it walks to finds.
    fn glob_brings(
        &self,
        glob: &UsePath,
        from: &RustModule,
        name: &str,
        seen: &mut OpenLookups,
        through: bool,
    ) -> GlobBrought {
        #[cfg(test)]
        tests::GLOB_WALKS.with(|walks| walks.set(walks.get() + 1));
        let walked = self
            .use_origin(&glob.segs, from)
            .and_then(|origin| self.walk(&glob.segs, &origin, from, 0));
        match walked {
            // A glob of a module the project does not hold brings in
            // nothing.
            Ok(Walked::Outside) | Err(Stopped::Nowhere) => None,
            Err(Stopped::Outside) if through => None,
            Err(Stopped::Unfollowed | Stopped::Outside) => Some(Lookup::Unfollowed),
            Ok(Walked::Module(module)) => {
                let outside = (!self.module_within(from, &module)).then_some(from);
                Some(self.module_items(
                    &module,
                    name,
                    seen,
                    from,
                    outside,
                    through || outside.is_some(),
                ))
            }
        }
    }

    /// Whether module `inner` is `outer` or one declared inside it, inline
    /// or in a file below its directory.
    fn module_within(&self, inner: &RustModule, outer: &RustModule) -> bool {
        if inner.file == outer.file {
            let Some(layout) = self.layout(&inner.file) else {
                return inner.block == outer.block;
            };
            let mut at = inner.block;
            loop {
                if at == outer.block {
                    return true;
                }
                match at {
                    None => return false,
                    Some(open) => at = layout.block(open).and_then(|block| block.parent),
                }
            }
        }
        let prefix = if outer.dir.is_empty() {
            String::new()
        } else {
            format!("{}/", outer.dir)
        };
        inner.file.starts_with(&prefix) && !(outer.dir.is_empty() && outer.block.is_some())
    }

    /// The items a `use` path written in `writer` names from `from`: its
    /// last segment's, in the module the rest walks to — or, when that
    /// segment's parent is an enum the module holds, the enum's variant.
    /// The module's lookup is through it ([`Self::module_items`]) when
    /// `writer` is outside it or `through` is set: the path is a `use` of a
    /// module looked up through from outside, where a path that leaves the
    /// project by a step only the standard library or an outside crate may
    /// bind names nothing, as one that names an outside crate does.
    /// Elsewhere such a path can't be followed.
    fn use_path_items(
        &self,
        segs: &[String],
        from: &RustModule,
        writer: &RustModule,
        seen: &mut OpenLookups,
        through: bool,
    ) -> Lookup<Vec<Arc<Node>>> {
        if segs.len() < 2 {
            return Lookup::Unfollowed;
        }
        let Some((last, prefix)) = segs.split_last() else {
            return Lookup::Unfollowed;
        };
        let through_of = |module: &RustModule| through || !self.module_within(writer, module);
        // Through a module the project does not hold, nothing.
        let nothing = match self.walk(prefix, from, writer, 0) {
            Ok(Walked::Outside) => return Lookup::Found(Vec::new()),
            Ok(Walked::Module(module)) => {
                let through = through_of(&module);
                return self.module_items(&module, last, seen, writer, None, through);
            }
            Err(Stopped::Nowhere) => Lookup::Found(Vec::new()),
            Err(Stopped::Outside) if through => Lookup::Found(Vec::new()),
            Err(Stopped::Unfollowed | Stopped::Outside) => Lookup::Unfollowed,
        };
        let owner = if segs.len() > 2 {
            match self.walk(&segs[..segs.len() - 2], from, writer, 0) {
                Ok(Walked::Module(module)) => module,
                Ok(Walked::Outside) => return Lookup::Found(Vec::new()),
                // The step that stopped the whole prefix.
                Err(_) => return nothing,
            }
        } else {
            from.clone()
        };
        // An owner that can't be told holds no enum here, as one that holds
        // none: the path names no module either way.
        let enums: Vec<Arc<Node>> = self
            .module_items(
                &owner,
                &segs[segs.len() - 2],
                seen,
                writer,
                None,
                through_of(&owner),
            )
            .found()
            .unwrap_or_default()
            .into_iter()
            .filter(|node| node.kind == NodeKind::Enum)
            .collect();
        if enums.is_empty() {
            return nothing;
        }
        Lookup::Found(
            enums
                .iter()
                .flat_map(|item| self.enum_variants(item, last))
                .collect(),
        )
    }

    /// The variant `name` of a Rust enum: the member written inside its
    /// braces, not a namesake's in the same file.
    fn enum_variants(&self, item: &Node, name: &str) -> Vec<Arc<Node>> {
        let qualified = format!("{}::{name}", item.qualified_name);
        self.nodes_named(&item.file_path, name)
            .into_iter()
            .filter(|node| {
                node.kind == NodeKind::EnumMember
                    && node.qualified_name == qualified
                    && node.start_line >= item.start_line
                    && node.start_line <= item.end_line.max(item.start_line)
            })
            .collect()
    }

    /// The ids of what `paths` of `file` name, each walked from the module
    /// it is written in: none for one that reaches a module that can't be
    /// told, as for a module that holds no such item; `None` if one can't
    /// be followed.
    fn paths_items(&self, paths: &[UsePath], file: &str) -> Option<Ids> {
        let mut ids: Vec<String> = Vec::new();
        for path in paths {
            let from = self.module_at(file, path.at);
            let items = match self.use_items_from(&path.segs, &from, &mut HashSet::new(), false) {
                Lookup::Found(items) => items,
                Lookup::Untold => Vec::new(),
                Lookup::Unfollowed => return None,
            };
            for node in items {
                if !ids.contains(&node.id) {
                    ids.push(node.id.clone());
                }
            }
        }
        Some(Arc::new(ids))
    }

    /// The ids of what `name` can be where no `use` binds it: what the
    /// `use`s of `file`'s modules (any of them) that bind it name, else,
    /// where only a block's `use` binds it (a function's, which binds
    /// nothing outside its block), what the file's globs bring in, none
    /// without a glob, and none through a module that can't be told.
    /// `None` when the file binds no such name, or a path or a glob can't
    /// be followed.
    fn use_items(&self, name: &str, file: &str) -> Option<Ids> {
        let key = (file.to_string(), name.to_string());
        if let Some(hit) = lock(&self.tables.use_items).get(&key) {
            return hit.clone();
        }
        let layout = self.layout(file);
        let ids = layout
            .filter(|layout| layout.followable())
            .and_then(|layout| {
                let paths: Vec<UsePath> = layout
                    .named(name)
                    .filter(|path| path.scope.is_none())
                    .cloned()
                    .collect();
                if !paths.is_empty() {
                    return self.paths_items(&paths, file);
                }
                layout.named(name).next()?;
                if layout.globs().next().is_none() {
                    return Some(Arc::new(Vec::new()));
                }
                match self.glob_items(name, file) {
                    Lookup::Found(ids) => Some(ids),
                    Lookup::Untold => Some(Arc::new(Vec::new())),
                    Lookup::Unfollowed => None,
                }
            });
        lock(&self.tables.use_items).insert(key, ids.clone());
        ids
    }

    /// The `use`s that bind `name` at `offset` of `file`, as Rust scopes
    /// them: those of the innermost block around it, else those of the
    /// module it is written in. `None` when none binds it there, or the
    /// file's braces don't close.
    fn visible_use(&self, name: &str, file: &str, offset: usize) -> Option<Arc<VisibleUse>> {
        let layout = self.layout(file)?;
        if !layout.followable() {
            return None;
        }
        let module = layout.block_at(offset);
        // Where no `use` written in a block binds the name, what is visible
        // follows from the module alone: read once for it.
        let key: Option<VisibleUseKey> = (!layout.scoped_names.contains(name))
            .then(|| (file.to_string(), name.to_string(), module));
        if let Some(key) = &key {
            let known = lock(&self.tables.visible_uses).get(key).cloned();
            if let Some(known) = known {
                return known;
            }
        }
        let best = Self::visible_in(&layout, name, offset, module).map(Arc::new);
        if let Some(key) = key {
            lock(&self.tables.visible_uses).insert(key, best.clone());
        }
        best
    }

    /// [`Self::visible_use`], read through the bindings of `name`.
    fn visible_in(
        layout: &RustLayout,
        name: &str,
        offset: usize,
        module: Option<usize>,
    ) -> Option<VisibleUse> {
        let mut best: Option<VisibleUse> = None;
        let candidates = layout
            .named(name)
            .map(|path| (path, false))
            .chain(layout.std_named(name).map(|path| (path, true)));
        for (path, std) in candidates {
            #[cfg(test)]
            tests::VISIBLE_SCANS.with(|scans| scans.set(scans.get() + 1));
            if let Some((open, close)) = path.scope
                && (offset <= open || offset >= close)
            {
                continue;
            }
            if layout.block_at(path.at) != module {
                continue;
            }
            let block = path.scope.map_or(-1, |(open, _)| open as i64);
            match &best {
                Some(current) if block < current.block => continue,
                Some(current) if block == current.block => {}
                _ => {
                    best = Some(VisibleUse {
                        paths: Vec::new(),
                        std: Vec::new(),
                        block,
                    });
                }
            }
            let current = best.as_mut().expect("a visible use");
            if std {
                current.std.push(path.clone());
            } else {
                current.paths.push(path.clone());
            }
        }
        best
    }

    /// The ids of what the `use`s binding `name` where `reference` is name:
    /// empty for a name only the standard library's `use` binds there;
    /// where no `use` binds it there, what [`Self::use_items`] finds in
    /// the whole file.
    fn use_items_at(&self, name: &str, reference: &RefView) -> Option<Ids> {
        let offset = self.ref_offset(reference)?;
        let Some(visible) = self.visible_use(name, &reference.file_path, offset) else {
            return self.use_items(name, &reference.file_path);
        };
        if visible.paths.is_empty() {
            return Some(Arc::new(Vec::new()));
        }
        let key = (
            reference.file_path.clone(),
            name.to_string(),
            visible.block,
            visible.paths[0].at,
        );
        if let Some(hit) = lock(&self.tables.visible_items).get(&key) {
            return hit.clone();
        }
        let ids = self.paths_items(&visible.paths, &reference.file_path);
        lock(&self.tables.visible_items).insert(key, ids.clone());
        ids
    }

    fn ref_offset(&self, reference: &RefView) -> Option<usize> {
        Some(self.offset(&reference.file_path, reference.line, reference.column))
    }

    /// The ids of the items named `name` that the globs of `file` bring in.
    /// [`Lookup::Unfollowed`] when the file has no globs, its own braces
    /// don't close or one of its `use`s can't be read, or a glob can't be
    /// followed; [`Lookup::Untold`] when a glob reaches a module that can't
    /// be told.
    fn glob_items(&self, name: &str, file: &str) -> Lookup<Ids> {
        let key = (file.to_string(), name.to_string());
        if let Some(hit) = lock(&self.tables.glob_items).get(&key) {
            return hit.clone();
        }
        let ids = self.layout(file).map_or(Lookup::Unfollowed, |layout| {
            let globs: Vec<&UsePath> = layout.globs().collect();
            if !layout.followable() || globs.is_empty() {
                return Lookup::Unfollowed;
            }
            let items = match self.globbed_items(
                &globs,
                layout.globs_repeat,
                &|glob: &UsePath| self.module_at(file, glob.at),
                name,
                &mut HashSet::new(),
                false,
            ) {
                Lookup::Found(items) => items,
                Lookup::Unfollowed => return Lookup::Unfollowed,
                Lookup::Untold => return Lookup::Untold,
            };
            let mut ids: Vec<String> = Vec::new();
            for node in items {
                if !ids.contains(&node.id) {
                    ids.push(node.id.clone());
                }
            }
            Lookup::Found(Arc::new(ids))
        });
        lock(&self.tables.glob_items).insert(key, ids.clone());
        ids
    }
}

/// The `use`s that bind a name where a reference is.
#[derive(Debug, Clone)]
struct VisibleUse {
    /// The project's paths among them (and an outside crate's).
    paths: Vec<UsePath>,
    /// The standard library's.
    std: Vec<UsePath>,
    /// The open brace of the block they are written in, or -1 for a `use`
    /// of the module itself.
    block: i64,
}

// ----- the questions resolution asks ----------------------------------------

/// The ids of the items the `use`s binding `name` where `reference` is
/// name (upstream `rustUseItemsAt`).
pub(crate) fn use_items_at(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Vec<String>>> {
    modules(context).use_items_at(name, reference)
}

/// Whether one of `file`'s globs brings `candidate` in: by the modules they
/// walk to, when those can be followed (`Some`), and whether the name they
/// bring in is one item only; not when one walks to a module that can't be
/// told and none can't be followed, whose items are not another module's;
/// `None` when they can't be followed.
pub(crate) fn glob_brings_in(
    name: &str,
    candidate: &Node,
    file: &str,
    context: &dyn ResolutionContext,
) -> Option<bool> {
    let ids = match modules(context).glob_items(name, file) {
        Lookup::Found(ids) => ids,
        Lookup::Untold => return Some(false),
        Lookup::Unfollowed => return None,
    };
    if !ids.contains(&candidate.id) {
        return Some(false);
    }
    // Two globs bringing in two items of one name don't compile: an item of
    // another file beside it leaves the name to neither.
    let files: BTreeSet<String> = ids
        .iter()
        .filter_map(|id| context.get_node_by_id_shared(id))
        .map(|node| node.file_path.clone())
        .collect();
    Some(files.len() <= 1)
}

/// Whether the `use` of `name` in scope where `reference` is sits in a
/// block (a function's body or a block in one), not the module.
pub(crate) fn block_use_binds(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let modules = modules(context);
    modules
        .ref_offset(reference)
        .and_then(|offset| modules.visible_use(name, &reference.file_path, offset))
        .is_some_and(|visible| visible.block >= 0)
}

/// Each name a non-std project `use` of `file` binds → the first segments
/// of the paths that bind it (`crate`, `super`, `tokio_test`); a `use` from
/// an outside crate binds none here.
pub(crate) fn bound_from(
    name: &str,
    file: &str,
    context: &dyn ResolutionContext,
) -> BTreeSet<String> {
    let modules = modules(context);
    let key = (file.to_string(), name.to_string());
    let known = lock(&modules.tables.bound_roots).get(&key).cloned();
    if let Some(known) = known {
        return known;
    }
    let Some(layout) = modules.layout(file) else {
        return BTreeSet::new();
    };
    let roots: BTreeSet<String> = layout
        .named(name)
        .inspect(|_| {
            #[cfg(test)]
            tests::BOUND_SCANS.with(|scans| scans.set(scans.get() + 1));
        })
        .filter_map(|path| path.segs.first())
        .filter(|root| !modules.outside.dependencies.contains(root.as_str()))
        .cloned()
        .collect();
    lock(&modules.tables.bound_roots).insert(key, roots.clone());
    roots
}

/// Whether a `use` path from one of `roots` can name `candidate`, by its
/// crate (upstream `rustUseCanReach`): a path from a crate the file's own
/// manifest depends on, or from its own crate's name, names that crate's
/// item or one it re-exports from a crate its `[dependencies]` name, in
/// turn; `crate::`, `self::` and `super::` start from the file's own crate.
/// Any other path, and a file in no crate the manifests name, say nothing.
pub(crate) fn use_can_reach(
    roots: &BTreeSet<String>,
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let modules = modules(context);
    let graph = &modules.graph;
    let (Some(at), Some(own)) = (
        graph.crate_dir_of(&candidate.file_path),
        graph.crate_dir_of(&reference.file_path),
    ) else {
        return true;
    };
    let krate = &graph.crates[own];
    roots.iter().any(|root| {
        let from = if matches!(root.as_str(), "crate" | "self" | "super") || *root == krate.name {
            Some(own.to_string())
        } else {
            krate.keys.get(root).cloned()
        };
        from.is_none_or(|from| {
            graph
                .reach
                .get(&from)
                .is_some_and(|reach| reach.contains(at))
        })
    })
}

/// The directory a Rust file's private items are visible from: its own
/// module subtree (`src/net.rs` and `src/net/mod.rs` own `src/net/`; a
/// crate root owns its directory).
fn private_scope_dir(file: &str) -> String {
    let base = pathutil::basename(file);
    let dir = parent_dir(file);
    if matches!(base, "mod.rs" | "lib.rs" | "main.rs") {
        dir
    } else {
        join(&dir, base.strip_suffix(".rs").unwrap_or(base))
    }
}

/// Whether `reference`'s file can name this Rust item (upstream
/// `isRustItemVisibleFrom`, #2692): a private one — no `pub` of any form —
/// is named only in its own module and the modules inside it.
pub(crate) fn is_item_visible_from(candidate: &Node, reference: &RefView) -> bool {
    if candidate.language != Language::Rust
        || candidate.visibility.as_deref() != Some("private")
        || !is_module_item_kind(candidate.kind)
    {
        return true;
    }
    if candidate.file_path == reference.file_path {
        return true;
    }
    let owner = private_scope_dir(&candidate.file_path);
    !owner.is_empty()
        && reference.file_path.starts_with(owner.as_str())
        && reference.file_path.as_bytes().get(owner.len()) == Some(&b'/')
}

/// Whether `candidate` is declared in the inline module `name` of its own
/// file, at that module's own level (upstream `isInRustInlineModule`,
/// #2713): an item in a module inside it is not.
pub(crate) fn is_in_inline_module(
    candidate: &Node,
    name: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let modules = modules(context);
    let Some(layout) = modules
        .layout(&candidate.file_path)
        .filter(|layout| layout.balanced)
    else {
        return false;
    };
    let at = modules.offset(
        &candidate.file_path,
        candidate.start_line,
        candidate.start_column,
    );
    layout
        .block_at(at)
        .and_then(|open| layout.block(open))
        .is_some_and(|block| block.name == name)
}

/// Kinds a Rust path to a module's item names: never a method.
fn is_path_item_kind(kind: NodeKind) -> bool {
    is_module_item_kind(kind)
}

/// Whether `reference` was answered from the scope around it
/// ([`match_use_bound_name`]): nothing else judges its name.
pub(crate) fn is_scoped_reference(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    lock(&context.rust_tables().scoped).contains(&scoped_key(reference))
}

fn scoped_key(reference: &RefView) -> ScopedKey {
    (
        reference.file_path.clone(),
        reference.line,
        reference.column,
        reference.reference_name.clone(),
        reference.from_node_id.clone(),
    )
}

/// The item a Rust path written in `reference`'s file names (upstream
/// `rustPathTarget`, #3014): `crate::util::take`, `super::Item` (from an
/// inline `mod tests { }` too), `util::take` through a module a `use` binds
/// (one in the function first), a project crate's by its name — walking the
/// modules from the one the path is written in (a `use` path of a Rust 2015
/// crate from its root, [`Modules::use_origin`]) to what the last module
/// declares, passes on or globs in; in a `use`, an enum's variant too. Never
/// a method, an associated item or a function's local item. `None` when the
/// path names no module the project holds, or one that holds nothing by that
/// name or can't be told (its braces don't close, a `use` of it can't be
/// read), and for one whose head a `use` takes from the standard library. A
/// path through a type (`Widget::new`) is left to the rest of resolution.
pub(crate) fn path_target(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let name = reference.reference_name.trim_start_matches("::");
    let segs: Vec<String> = name.split("::").map(str::to_string).collect();
    if segs.len() < 2 || !segs.iter().all(|seg| is_identifier(seg)) {
        return None;
    }
    let variants = reference.reference_kind == EdgeKind::Imports;
    let owner = &segs[segs.len() - 2];
    if !variants && owner.starts_with(|c: char| c.is_ascii_uppercase()) {
        return None;
    }
    let modules = modules(context);
    let offset = modules.ref_offset(reference)?;
    let from = modules.module_at(&reference.file_path, offset);
    let head = &segs[0];
    let bare = !matches!(head.as_str(), "crate" | "self" | "super");
    // A `use` in the function, or in a block of it, binds the head there
    // alone, ahead of the module's own.
    let mut head_use = None;
    if bare && let Some(bound) = modules.visible_use(head, &reference.file_path, offset) {
        if !bound.std.is_empty() && bound.paths.is_empty() {
            return None;
        }
        if bound.block >= 0 && !bound.paths.is_empty() {
            head_use = Some(bound);
        }
    }
    let key = format!(
        "{}\0{}\0{}\0{}\0{}",
        reference.file_path,
        from.block.map_or(-1, |open| open as i64),
        u8::from(variants),
        head_use.as_ref().map_or(String::new(), |used| format!(
            "{}:{}",
            used.block, used.paths[0].at
        )),
        segs.join("::")
    );
    if let Some(hit) = lock(&modules.tables.path_targets).get(&key) {
        return hit.clone();
    }
    let items = match &head_use {
        Some(used) => {
            let mut found = Vec::new();
            let mut failed = false;
            for path in &used.paths {
                let mut walked = path.segs.clone();
                walked.extend(segs[1..].iter().cloned());
                let from = modules.module_at(&reference.file_path, path.at);
                match modules
                    .use_items_from(&walked, &from, &mut HashSet::new(), false)
                    .found()
                {
                    Some(items) => found.extend(items),
                    None => failed = true,
                }
            }
            (!failed).then_some(found)
        }
        // A `use` path from where Rust reads it (a 2015 crate's root);
        // any other path from the module it is written in.
        None if variants => modules
            .use_items_from(&segs, &from, &mut HashSet::new(), false)
            .found(),
        None => modules
            .use_path_items(&segs, &from, &from, &mut HashSet::new(), false)
            .found(),
    };
    let target = items.and_then(|items| {
        items.into_iter().find(|node| {
            is_path_item_kind(node.kind) || (variants && node.kind == NodeKind::EnumMember)
        })
    });
    lock(&modules.tables.path_targets).insert(key, target.clone());
    target
}

/// What a bare Rust name a `use` renames may be, by the reference's kind.
fn renamed_kind_fits(reference: &RefView, kind: NodeKind) -> Option<bool> {
    if reference.is_function_ref {
        return Some(kind == NodeKind::Function);
    }
    Some(match reference.reference_kind {
        EdgeKind::Calls => matches!(
            kind,
            NodeKind::Function
                | NodeKind::Struct
                | NodeKind::Union
                | NodeKind::EnumMember
                | NodeKind::Variable
                | NodeKind::Constant
        ),
        EdgeKind::References => is_module_item_kind(kind) || kind == NodeKind::EnumMember,
        _ => return None,
    })
}

/// A bare Rust name as the scope around it binds it, which a match by its
/// name can't read (upstream `matchRustUseBoundName`, #3014):
///
/// - a call to a name a local binds there — a parameter, a `let`, a
///   closure's parameter, nearer than any `use` of the name — calls that
///   local: `Some(None)`, unless the local is a `let` holding a function by
///   its path, which is that function;
/// - a name a `use` renames (`use crate::util::take as consume; consume()`)
///   is the item its path names, which no declaration carries by that name,
///   or nothing: a rename of a std item, or of one in a module that holds
///   no such item or can't be told.
///
/// `None` otherwise.
pub(crate) fn match_use_bound_name(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Rust {
        return None;
    }
    renamed_kind_fits(reference, NodeKind::Function)?;
    let name = reference.reference_name.as_str();
    if !is_identifier(name) {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let line_index = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let line = facts.raw_line(line_index)?;
    let column = usize::try_from(reference.column).ok()?;
    if !line.is_char_boundary(column.min(line.len()))
        || !line
            .get(column..)
            .is_some_and(|rest| rest.starts_with(name))
    {
        return None;
    }
    let before = line[..column].trim_end();
    if before.ends_with('.') || before.ends_with("::") {
        return None;
    }
    let after = line[column + name.len()..].trim_start();
    if after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let shaped = if reference.reference_kind == EdgeKind::Calls {
        after.starts_with('(')
            || after
                .strip_prefix("::")
                .is_some_and(|rest| rest.trim_start().starts_with('<'))
    } else {
        !(after.starts_with('.') || after.starts_with("::"))
    };
    if !shaped {
        return None;
    }
    let modules = modules(context);
    let offset = modules.ref_offset(reference)?;
    let visible = modules.visible_use(name, &reference.file_path, offset);
    let local = if reference.reference_kind == EdgeKind::References {
        None
    } else {
        shadowing_local(name, reference, offset, visible.as_deref(), context)
    };
    let target: Option<Arc<Node>> = if let Some(local) = local {
        // A `let` that holds a function by its path is that function.
        let held = (local.kind == crate::rust_bindings::BindingKind::Let)
            .then(|| local.init.clone())
            .flatten()
            .map(|init| strip_held_turbofish(&init));
        let Some(held) = held.filter(|held| is_path_text(held)) else {
            return Some(None);
        };
        if held == name {
            return None;
        }
        if !held.contains("::") {
            return Some(None);
        }
        let mut path = reference.clone();
        path.reference_name = held;
        path_target(&path, context)
    } else {
        let visible = visible?;
        let renames = |path: &UsePath| path.segs.last().is_some_and(|last| last != name);
        if !(visible.paths.iter().any(renames) || visible.std.iter().any(renames)) {
            return None;
        }
        if visible.paths.is_empty() {
            return Some(None);
        }
        let ids = modules.use_items_at(name, reference)?;
        ids.iter()
            .filter_map(|id| context.get_node_by_id_shared(id))
            .find(|node| renamed_kind_fits(reference, node.kind) == Some(true))
    };
    let Some(target) = target.filter(|node| renamed_kind_fits(reference, node.kind) == Some(true))
    else {
        return Some(None);
    };
    lock(&modules.tables.scoped).insert(scoped_key(reference));
    Some(Some(ResolvedRef::new(
        reference.clone(),
        target.id.clone(),
        0.9,
        ResolvedBy::Import,
    )))
}

/// A `let` that holds a value: its name and what follows its `=`.
/// Each `let` of blanked `code` that holds a value, in order: its name and
/// what follows its `=` up to a `;` or a brace, as
/// `(?:^|[^A-Za-z0-9_$])let[ \t\r\n]+(?:mut[ \t\r\n]+)?([A-Za-z_][A-Za-z0-9_]*)[ \t\r\n]*=([^;{}=][^;{}]*)`
/// finds them: a match takes the char before its `let`, and `let mut = …`
/// names `mut` when no name follows `mut`.
fn held_lets(code: &str) -> Vec<(&str, &str)> {
    let is_space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let spaces = |text: &str| text.bytes().take_while(is_space).count();
    let name_len = |text: &str| -> usize {
        match text.bytes().next() {
            Some(first) if first.is_ascii_alphabetic() || first == b'_' => {
                text.bytes().take_while(|byte| is_ascii_word(*byte)).count()
            }
            _ => 0,
        }
    };
    // The name and the value of a `let` whose name starts `text`, if one
    // does: its name, spaces, `=`, a value.
    let named = |text: &str| -> Option<(usize, usize, usize)> {
        let len = name_len(text);
        if len == 0 {
            return None;
        }
        let eq = len + spaces(&text[len..]);
        if text.as_bytes().get(eq) != Some(&b'=') {
            return None;
        }
        let value = eq + 1;
        let first = text[value..].chars().next()?;
        if matches!(first, ';' | '{' | '}' | '=') {
            return None;
        }
        let end = value
            + text[value..]
                .find([';', '{', '}'])
                .unwrap_or(text.len() - value);
        Some((len, value, end))
    };
    let mut out = Vec::new();
    let mut from = 0;
    for (keyword, _) in code.match_indices("let") {
        let at = match code[..keyword].chars().next_back() {
            None => 0,
            Some(before) if !(before.is_ascii_alphanumeric() || before == '_' || before == '$') => {
                keyword - before.len_utf8()
            }
            Some(_) => continue,
        };
        if at < from {
            continue;
        }
        let after = &code[keyword + 3..];
        let lead = spaces(after);
        if lead == 0 {
            continue;
        }
        let rest = &after[lead..];
        let with_mut = rest
            .strip_prefix("mut")
            .filter(|tail| spaces(tail) > 0)
            .map(|tail| 3 + spaces(tail));
        let found = with_mut
            .and_then(|skip| named(&rest[skip..]).map(|(len, value, end)| (skip, len, value, end)))
            .or_else(|| named(rest).map(|(len, value, end)| (0, len, value, end)));
        let Some((skip, len, value, end)) = found else {
            continue;
        };
        let base = keyword + 3 + lead + skip;
        out.push((&code[base..base + len], &code[base + value..base + end]));
        from = base + end;
    }
    out
}

/// [`held_paths_of_code`] of `source`, blanked first, as a row reads it.
#[cfg(test)]
fn let_held_paths(source: &str) -> BTreeSet<(String, String)> {
    if !source.contains("let") || !source.contains("::") {
        return BTreeSet::new();
    }
    held_paths_of_code(&blank_rust_code(source))
}

/// Each `(leaf, local)` a `let` in a Rust file's blanked text
/// ([`blank_rust_code`]) binds to a module path, as [`match_use_bound_name`]
/// reads a local that holds a function by its path (`let f =
/// crate::a::take;` gives `(take, f)`): a path of two segments or more whose
/// next-to-last segment names no type. A superset of the locals the
/// resolver reads, which a sync touches by the leaf's name.
fn held_paths_of_code(code: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (local, init) in held_lets(code) {
        let held = strip_held_turbofish(init.trim());
        let held = held.trim_start_matches("::");
        let segs: Vec<&str> = held.split("::").collect();
        if segs.len() < 2
            || !is_path_text(held)
            || segs[segs.len() - 2].starts_with(|c: char| c.is_ascii_uppercase())
        {
            continue;
        }
        out.insert((segs[segs.len() - 1].to_string(), local.to_string()));
    }
    out
}

/// A `let`'s held path without a trailing turbofish or whitespace:
/// `take::<u8>` holds `take`.
fn strip_held_turbofish(init: &str) -> String {
    let text = match init.find("::<").or_else(|| {
        let at = init.find("::")?;
        init[at + 2..].trim_start().starts_with('<').then_some(at)
    }) {
        Some(at) if init.trim_end().ends_with('>') => &init[..at],
        _ => init,
    };
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn is_path_text(text: &str) -> bool {
    !text.is_empty() && text.split("::").all(is_identifier)
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// The local a bare name at `offset` of `reference`'s function is there: a
/// parameter, a `let`, a closure's, a pattern's — unless an item of the name
/// is nearer, as a block's own `use` or a function the block declares. A
/// nested `fn` sees no local of the function around it.
fn shadowing_local(
    name: &str,
    reference: &RefView,
    offset: usize,
    visible: Option<&VisibleUse>,
    context: &dyn ResolutionContext,
) -> Option<crate::rust_bindings::RustBinding> {
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    if !matches!(caller.kind, NodeKind::Function | NodeKind::Method) {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    // A local is written before the reference, in the function: the name's
    // own text first.
    let written = (caller.start_line..=reference.line).any(|line| {
        let Some(text) = usize::try_from(line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| facts.raw_line(index))
        else {
            return false;
        };
        let text = if line == reference.line {
            let column = usize::try_from(reference.column)
                .unwrap_or(0)
                .min(text.len());
            text.get(..column).unwrap_or_default()
        } else {
            text
        };
        let bytes = text.as_bytes();
        text.match_indices(name).any(|(at, _)| {
            (at == 0 || !is_word_byte(bytes[at - 1]))
                && !bytes.get(at + name.len()).is_some_and(|b| is_word_byte(*b))
        })
    });
    if !written {
        return None;
    }
    let scopes = facts.rust_scopes();
    let local = scopes.binding_at(name, offset)?.clone();
    if let Some(function) = scopes.fn_at(offset)
        && local.from < function.from
    {
        return None;
    }
    if visible.is_some_and(|visible| visible.block >= local.from as i64) {
        return None;
    }
    // `fn f(take: fn()) { fn take() {} take() }`: the block's own item.
    for node in context.get_nodes_in_file_shared(&reference.file_path) {
        if node.name != name || node.kind != NodeKind::Function || node.qualified_name == name {
            continue;
        }
        let at = line_offset(Some(facts.lines()), node.start_line, node.start_column);
        if let Some((open, close)) = scopes.inner_block_at(at)
            && open >= local.from
            && open < offset
            && offset < close
        {
            return None;
        }
    }
    Some(local)
}

// ----- what a sync compares -------------------------------------------------

/// Metadata key prefix of a Rust file's module row ([`ModuleRow`]).
pub const MODULE_ROW_KEY_PREFIX: &str = "rust_module:";

/// The metadata key of `path`'s module row.
pub fn module_row_key(path: &str) -> String {
    format!("{MODULE_ROW_KEY_PREFIX}{path}")
}

/// What other files' resolution reads of one Rust file's text, which a sync
/// compares before and after a change (`codegraph_watch::rust_modules`):
/// its module-level `use`s, the names its `use`s rename, the locals its
/// `let`s bind to module paths, its `mod`
/// declarations (with or without a `#[path]`, and which are `pub`), its inline modules, the items
/// it declares at module level, and whether a walk can follow it (its braces
/// close and every `use` reads).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModuleRow {
    /// Each module-level `use` binding: `reach|block path|segments|local`,
    /// a glob's local `*`; the reach `1` for `pub`, `0` for none, else
    /// `crate`, `super`, `in:<path>` or `self` (`pub(self)`, which a path
    /// from outside the module reads as it reads any `pub`). The second and
    /// later bindings of one name in one module, in source order, are
    /// `name#2`, `name#3`, …, its second and later globs `*#2`, …: a path
    /// from another file reads the first that finds something.
    pub uses: BTreeSet<String>,
    /// Each `(leaf, local)` a `use` anywhere in the file renames.
    pub renames: BTreeSet<(String, String)>,
    /// Each `(leaf, local)` a `let` binds to a module path
    /// (`let f = crate::a::take;`): a call through `local` links the item
    /// the path's last segment names.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub held: BTreeSet<(String, String)>,
    /// `mod name;` with no `#[path]` of its own.
    pub mods: BTreeSet<String>,
    /// Each of those of a name an inline module declares by one, by the
    /// path of names of the inline module it is declared in (empty for the
    /// top level) and its name (`inner|x`, `|x`): a `mod` line that moves
    /// between the top level and an inline module, or between two, moves
    /// what a path through the name finds, though `mods` stays.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub nested_mods: BTreeSet<String>,
    /// Modules declared with a `#[path]` of their own.
    pub path_mods: BTreeSet<String>,
    /// Each of those of a name an inline module declares with a `#[path]`,
    /// by the path of names of the inline module it is declared in (empty
    /// for the top level) and its name (`inner|x`, `|x`): a step from a
    /// glob outside the module reads the block that declares it, where a
    /// private one is no module, before the `#[path]` set by name.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub nested_path_mods: BTreeSet<String>,
    /// Each module it declares `pub` (of any reach but `pub(self)`), inline
    /// or not, by the path of names of the inline module it is declared in
    /// and its name (`block|name`), a restricted one with its reach
    /// (`block|name|crate`, `|super`, `|in:<path>`): what a glob of that
    /// module brings in from outside.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pub_mods: BTreeSet<String>,
    /// Each module-level item whose `pub` is restricted, by the path of
    /// names of the inline module it is declared in (empty for the top
    /// level), its name and its reach (`|take|super`, `inner|take|crate`):
    /// a glob from outside the module sees it only where it reaches, though
    /// its node stays the same as the reach changes. The second and later
    /// items of one name in one module, in source order, are `name#2`, …,
    /// whether their `pub` is restricted or not: the glob sees each by its
    /// own reach.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub reaches: BTreeSet<String>,
    /// The inline modules, by the path of names from the file's top level.
    /// In this and every other entry's block path, the second and later
    /// inline modules of one name in one module (cfg alternatives) are
    /// `name#2`, `name#3`, …: a path from another file reads the first.
    pub blocks: BTreeSet<String>,
    /// The names of the items the file declares at module level (in an
    /// inline module too), never an `impl`'s or a function's.
    pub items: BTreeSet<String>,
    /// Each of those an inline module declares, by the module's path and
    /// its name (`sync/x`): an item that moves into or out of an inline
    /// module moves what a path through it finds, though `items` stays.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub nested: BTreeSet<String>,
    /// Whether its braces close, its inline modules nest no deeper and no
    /// longer than its readers go, and every `use` reads to its `;` with
    /// its braces paired, its groups nested no deeper and its paths no
    /// longer than its readers go, and the row could take no more than its
    /// budget ([`ROW_MAX_PER_BYTE`] per byte of the file and
    /// [`ROW_MAX_BASE`]). An inline module past those limits keys no entry
    /// of the row ([`ModBlock::told`]); the file-wide sets still hold what
    /// is written in it. A file whose row could pass its budget has no
    /// inline module told and no `use` read.
    pub balanced: bool,
}

impl ModuleRow {
    /// The row of `text`, a Rust file whose extraction gave `nodes`.
    pub fn of(text: &str, nodes: &[Node]) -> Self {
        let code = blank_rust_code(text);
        let layout = RustLayout::of_code(text, &code);
        let lines = LineIndex::new(text);
        // Each inline module's path of names from the file's top level. The
        // second and later inline modules of one name in one module (cfg
        // alternatives) are `name#2`, `name#3`, …: a path from another file
        // reads the first, so what the others hold is keyed apart from it.
        // The blocks are in source order, each after the one it is in. A
        // block that can't be told ([`ModBlock::told`]) has no path, and no
        // entry is keyed by it: neither it nor what it holds, though the
        // file-wide sets read the whole text.
        let mut paths: HashMap<usize, String> = HashMap::new();
        let mut seen: HashMap<(Option<usize>, &str), usize> = HashMap::new();
        for block in layout.blocks.iter().filter(|block| block.told) {
            let nth = seen.entry((block.parent, block.name.as_str())).or_insert(0);
            *nth += 1;
            let name = if *nth == 1 {
                block.name.clone()
            } else {
                format!("{}#{nth}", block.name)
            };
            let path = match block.parent.and_then(|parent| paths.get(&parent)) {
                Some(outer) => format!("{outer}/{name}"),
                None => name,
            };
            paths.insert(block.open, path);
        }
        let block_path = |open: Option<usize>| -> String {
            open.and_then(|open| paths.get(&open))
                .cloned()
                .unwrap_or_default()
        };
        let told = |open: Option<usize>| open.is_none_or(|open| paths.contains_key(&open));
        let mut row = Self {
            mods: layout.mods.clone(),
            path_mods: layout.path_mods.clone(),
            balanced: layout.followable(),
            ..Self::default()
        };
        // The second and later `use`s of one name in one module are
        // `name#2`, `name#3`, …, and its second and later globs `*#2`, …,
        // in source order: a path from another file walks the first `use`
        // of a name that names a module and links the first item the
        // module's `use`s or globs bring in, so a swap changes the row.
        let mut nth_use: HashMap<(String, &str), usize> = HashMap::new();
        for path in &layout.uses {
            if let Some(local) = &path.local
                && path.segs.last() != Some(local)
                && let Some(leaf) = path.segs.last()
            {
                row.renames.insert((leaf.clone(), local.clone()));
            }
            let open = path.scope.is_none().then(|| layout.block_at(path.at));
            if let Some(open) = open.filter(|open| told(*open)) {
                let block = block_path(open);
                let local = path.local.as_deref().unwrap_or("*");
                let nth = nth_use.entry((block.clone(), local)).or_insert(0);
                *nth += 1;
                let local = if *nth == 1 {
                    local.to_string()
                } else {
                    format!("{local}#{nth}")
                };
                row.uses.insert(format!(
                    "{}|{block}|{}|{local}",
                    path.tag(),
                    path.segs.join("::"),
                ));
            }
        }
        row.blocks.extend(paths.values().cloned());
        let nested: BTreeSet<&str> = layout
            .mod_lines
            .iter()
            .filter(|(open, _)| open.is_some() && told(*open))
            .map(|(_, name)| name.as_str())
            .collect();
        for (open, name) in &layout.mod_lines {
            if nested.contains(name.as_str()) && told(*open) {
                row.nested_mods
                    .insert(format!("{}|{name}", block_path(*open)));
            }
        }
        let nested_paths: BTreeSet<&str> = layout
            .path_mod_lines
            .iter()
            .filter(|(open, _)| open.is_some() && told(*open))
            .map(|(_, name)| name.as_str())
            .collect();
        for (open, name) in &layout.path_mod_lines {
            if nested_paths.contains(name.as_str()) && told(*open) {
                row.nested_path_mods
                    .insert(format!("{}|{name}", block_path(*open)));
            }
        }
        for ((open, name), reach) in layout.mod_decls.iter().filter(|((open, _), _)| told(*open)) {
            match reach {
                Reach::Private => {}
                Reach::Pub => {
                    row.pub_mods.insert(format!("{}|{name}", block_path(*open)));
                }
                restricted => {
                    row.pub_mods.insert(format!(
                        "{}|{name}|{}",
                        block_path(*open),
                        restricted.tag()
                    ));
                }
            }
        }
        // The held lets of the text the layout read, for a text that can
        // hold one.
        if text.contains("let") && text.contains("::") {
            row.held = held_paths_of_code(&code);
        }
        // The module-level items in source order: a restricted one is kept
        // by its block and its place among its module's items of its name,
        // the second and later as `name#2`, …, since a glob from outside
        // sees each item where its own reach reaches.
        let mut items: Vec<(usize, &Node)> = nodes
            .iter()
            .filter(|node| {
                node.language == Language::Rust
                    && node.qualified_name == node.name
                    && is_module_item_kind(node.kind)
            })
            .map(|node| {
                (
                    line_offset(Some(&lines), node.start_line, node.start_column),
                    node,
                )
            })
            .filter(|(at, _)| !layout.in_impl_body(*at))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
        let mut nth_item: HashMap<(Option<usize>, &str), usize> = HashMap::new();
        for (at, node) in items {
            row.items.insert(node.name.clone());
            let block = layout.block_at(at);
            if !told(block) {
                continue;
            }
            let nth = nth_item.entry((block, node.name.as_str())).or_insert(0);
            *nth += 1;
            if node.visibility.as_deref() != Some("private")
                && let Some(reach) = layout.restriction_at(at)
            {
                let name = if *nth == 1 {
                    node.name.clone()
                } else {
                    format!("{}#{nth}", node.name)
                };
                row.reaches
                    .insert(format!("{}|{name}|{}", block_path(block), reach.tag()));
            }
            if let Some(open) = block {
                row.nested
                    .insert(format!("{}/{}", block_path(Some(open)), node.name));
            }
        }
        row
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("rust module row encodes")
    }

    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }

    /// Each module-level `use` binding: whether it writes a `pub` of any
    /// form (`pub(self)` too), its block path, its segments and the name it
    /// binds (`None` for a glob), read without its place among the module's
    /// `use`s of that name ([`unnumbered`]).
    pub fn use_entries(&self) -> impl Iterator<Item = (bool, &str, Vec<&str>, Option<&str>)> {
        self.uses.iter().filter_map(|entry| {
            let mut parts = entry.splitn(4, '|');
            let is_pub = parts.next()? != "0";
            let block = parts.next()?;
            let segs: Vec<&str> = parts.next()?.split("::").collect();
            let local = unnumbered(parts.next()?);
            Some((is_pub, block, segs, (local != "*").then_some(local)))
        })
    }
}

/// A row entry's name without the `#n` that keeps the second and later of
/// one name in one module apart: `x#2` is `x`, `*#2` is `*`, `inner#2` is
/// `inner`. A name with no such suffix is itself (`r#type` too).
pub fn unnumbered(name: &str) -> &str {
    match name.rsplit_once('#') {
        Some((base, nth))
            if !base.is_empty() && !nth.is_empty() && nth.bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => name,
    }
}

impl RustCrateGraph {
    /// The library roots of the project crates a path's first segment
    /// `name` may name: a crate of that package name, or one a manifest
    /// depends on by that key.
    pub fn lib_roots_named(&self, name: &str) -> BTreeSet<String> {
        let mut dirs: BTreeSet<&str> = BTreeSet::new();
        for (dir, krate) in &self.crates {
            if krate.name == name {
                dirs.insert(dir);
            }
            if let Some(to) = krate.keys.get(name) {
                dirs.insert(to);
            }
        }
        dirs.into_iter()
            .map(|dir| {
                self.crates[dir]
                    .lib
                    .clone()
                    .unwrap_or_else(|| join(dir, "src/lib.rs"))
            })
            .collect()
    }

    /// The roots of the crate `file` is in: its library's, and its
    /// `src/main.rs`.
    pub fn crate_roots_of(&self, file: &str) -> BTreeSet<String> {
        let Some(dir) = self.crate_dir_of(file) else {
            return BTreeSet::new();
        };
        let krate = &self.crates[dir];
        let mut roots: BTreeSet<String> = krate.bins.iter().cloned().collect();
        roots.insert(krate.lib.clone().unwrap_or_else(|| join(dir, "src/lib.rs")));
        roots.insert(join(dir, "src/main.rs"));
        roots
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    std::thread_local! {
        /// The binary searches over the blocks that finding the innermost
        /// inline module at an offset has run on this thread.
        pub(crate) static BLOCK_SEARCHES: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The globs whose paths lookups and steps on this thread have
        /// walked.
        pub(crate) static GLOB_WALKS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The texts the out-of-repo gate has read for their `use`
        /// bindings on this thread.
        pub(crate) static GATE_READS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The bindings finding the `use`s visible at an offset has gone
        /// through on this thread.
        pub(crate) static VISIBLE_SCANS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The bindings reading where a name's `use`s come from has gone
        /// through on this thread.
        pub(crate) static BOUND_SCANS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    #[test]
    fn a_use_tree_binds_each_leaf_by_its_path() {
        let bindings = use_tree_bindings(
            "crate::sync::{watch::{self, Receiver as Rx}, *, r#type::Kind, _hidden as _}",
        )
        .expect("a tree two groups deep is read");
        let shown: Vec<String> = bindings
            .into_iter()
            .map(|(segs, local)| {
                format!(
                    "{}={}",
                    local.unwrap_or_else(|| "*".into()),
                    segs.join("::")
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                "watch=crate::sync::watch",
                "Rx=crate::sync::watch::Receiver",
                "*=crate::sync",
                "Kind=crate::sync::type::Kind",
            ]
        );
    }

    #[test]
    fn a_layout_reads_scopes_inline_modules_and_declarations() {
        let src = "use crate::a::take;\n\
                   items! { use crate::b::take; }\n\
                   cfg_if::cfg_if! { if x { use crate::c::give; } }\n\
                   #[path = \"ios.rs\"]\nmod imp;\nmod other;\n\
                   mod inline { pub use super::take; }\n\
                   const S: &str = \"use crate::wrong::take;\";\n\
                   fn f() { use crate::d::take; }\n";
        let layout = RustLayout::read(src);
        assert!(layout.balanced);
        let scopes: Vec<(String, bool)> = layout
            .uses
            .iter()
            .map(|path| (path.segs.join("::"), path.scope.is_some()))
            .collect();
        assert_eq!(
            scopes,
            [
                ("crate::a::take".to_string(), false),
                ("crate::b::take".to_string(), false),
                ("crate::c::give".to_string(), false),
                ("super::take".to_string(), false),
                ("crate::d::take".to_string(), true),
            ]
        );
        assert_eq!(layout.path_mods, BTreeSet::from(["imp".to_string()]));
        assert_eq!(layout.mods, BTreeSet::from(["other".to_string()]));
        assert_eq!(layout.blocks.len(), 1);
        assert_eq!(layout.blocks[0].name, "inline");
        let inline_use = &layout.uses[3];
        assert_eq!(layout.block_at(inline_use.at), Some(layout.blocks[0].open));
        assert!(!layout.uses[0].is_pub() && inline_use.is_pub());
    }

    #[test]
    fn a_use_tree_reads_to_its_semicolon_however_long() {
        let names: Vec<String> = (0..300).map(|index| format!("Name{index:03}")).collect();
        let source = format!(
            "pub use crate::types::{{{}}};
use crate::b::Last;
",
            names.join(", ")
        );
        assert!(source.len() > 2_000);
        let layout = RustLayout::read(&source);
        assert!(layout.followable());
        assert_eq!(layout.uses.len(), names.len() + 1);
        assert_eq!(layout.uses[299].segs, ["crate", "types", "Name299"]);
        assert_eq!(layout.uses[300].local.as_deref(), Some("Last"));
    }

    #[test]
    fn a_use_that_cant_be_read_leaves_the_file_unfollowed() {
        for source in [
            "pub use crate::types::Widget
",
            "use crate::a::b;
fn f() {}
use crate::c::d",
            "pub use crate::types::{Widget; }
",
            "pub use crate::types::Widget}; fn f() {
",
        ] {
            assert!(!RustLayout::read(source).followable(), "{source:?}");
        }
        for source in [
            "use crate::a::{b, c::{d, e}};
fn reuse() {}
",
            "fn f() { let used = 1; }
// use crate::a
",
            "",
        ] {
            assert!(RustLayout::read(source).followable(), "{source:?}");
        }
    }

    #[test]
    fn unbalanced_braces_leave_every_use_to_its_module() {
        let layout = RustLayout::read("fn f() { use crate::a::take;\n");
        assert!(!layout.balanced);
        assert!(layout.uses.iter().all(|path| path.scope.is_none()));
    }

    #[test]
    fn the_crate_graph_reads_paths_workspace_keys_and_renames() {
        let manifests: BTreeMap<String, String> = [
            (
                "",
                "[workspace]\nmembers = [\"app\", \"helper\"]\n\n[workspace.dependencies]\nhelper = { path = \"helper\" }\n",
            ),
            (
                "app",
                "[package]\nname = \"app\"\n\n[dependencies]\nfacade = { path = \"../facade\" }\nout = { path = \"../../out\" }\n\n[dev-dependencies]\nhelper.workspace = true\n",
            ),
            (
                "facade",
                "[package]\ncategories = [\"a\"]\nname = \"facade\"\n\n[dependencies]\nshared = { package = \"shared-types\", path = \"../types\" }\n",
            ),
            ("helper", "[package]\nname = \"helper\"\n"),
            ("types", "[package]\nname = \"shared-types\"\n"),
            (
                "bin",
                "[package]\nname = \"ripgrep\"\n\n[[bin]]\nbench = false\npath = \"crates/core/main.rs\"\n",
            ),
        ]
        .into_iter()
        .map(|(dir, text)| (dir.to_string(), text.to_string()))
        .collect();
        let graph = RustCrateGraph::of(&manifests);
        let app = &graph.crates["app"];
        assert_eq!(app.keys.get("facade").map(String::as_str), Some("facade"));
        assert_eq!(app.keys.get("helper").map(String::as_str), Some("helper"));
        assert!(!app.keys.contains_key("out"));
        assert_eq!(app.deps, BTreeSet::from(["facade".to_string()]));
        assert_eq!(
            graph.crates["facade"]
                .keys
                .get("shared")
                .map(String::as_str),
            Some("types")
        );
        assert!(graph.reach["app"].contains("types"));
        assert!(!graph.reach["app"].contains("helper"));
        assert_eq!(graph.crates["bin"].bins, ["bin/crates/core/main.rs"]);
        assert_eq!(graph.crate_dir_of("app/tests/x.rs"), Some("app"));
        assert_eq!(graph.crate_dir_of("appx/src/x.rs"), None);
    }

    /// A `pub` of any form written before a `use` marks it, `pub(self)` too,
    /// which reaches no further than no `pub` does; a module row writes
    /// `pub(self)`'s reach `self`, and its entries read it as a `pub`.
    #[test]
    fn a_use_is_marked_by_any_pub_written_before_it() {
        let text = "use a::b;\npub(self) use c::d;\npub(crate) use e::f;\npub use g::*;\n";
        let layout = RustLayout::read(text);
        let marks: Vec<(String, Reach, bool)> = layout
            .uses
            .iter()
            .map(|path| (path.segs.join("::"), path.reach.clone(), path.marked))
            .collect();
        assert_eq!(
            marks,
            [
                ("a::b".to_string(), Reach::Private, false),
                ("c::d".to_string(), Reach::Private, true),
                ("e::f".to_string(), Reach::Crate, true),
                ("g".to_string(), Reach::Pub, true),
            ]
        );
        let row = ModuleRow::of(text, &[]);
        assert_eq!(
            row.uses,
            BTreeSet::from([
                "0||a::b|b".to_string(),
                "self||c::d|d".to_string(),
                "crate||e::f|f".to_string(),
                "1||g|*".to_string(),
            ])
        );
        let entries: Vec<(bool, String)> = row
            .use_entries()
            .map(|(is_pub, _, segs, _)| (is_pub, segs.join("::")))
            .collect();
        assert_eq!(
            entries,
            [
                (false, "a::b".to_string()),
                (true, "g".to_string()),
                (true, "e::f".to_string()),
                (true, "c::d".to_string()),
            ]
        );
    }

    /// A name's bindings come back in source order, a rename's under the
    /// name it binds, the standard library's apart.
    #[test]
    fn a_pub_reads_how_far_it_reaches() {
        let text = "pub(crate) use a::b;\npub(super) mod m;\npub(self) use c::d;\n\
                    pub(in crate::x) fn f() {}\npub use e::g;\nuse h::i;\n\
                    pub ( in super :: y ) mod n;\n#[cfg(unix)] mod m;\n";
        let layout = RustLayout::read(text);
        let reach = |name: &str| {
            layout
                .uses
                .iter()
                .find(|path| path.local.as_deref() == Some(name))
                .map(|path| path.reach.clone())
        };
        assert_eq!(
            [reach("b"), reach("d"), reach("g"), reach("i")],
            [
                Some(Reach::Crate),
                Some(Reach::Private),
                Some(Reach::Pub),
                Some(Reach::Private)
            ]
        );
        assert_eq!(
            layout.mod_decls.get(&(None, "m".to_string())),
            Some(&Reach::Super)
        );
        assert_eq!(
            layout.mod_decls.get(&(None, "n".to_string())),
            Some(&Reach::In(vec!["super".to_string(), "y".to_string()]))
        );
        let at = text.find("pub(in").expect("the item");
        assert_eq!(
            layout.restriction_at(at),
            Some(&Reach::In(vec!["crate".to_string(), "x".to_string()]))
        );
        assert_eq!(layout.restriction_at(at + 1), None);
        assert_eq!(Reach::Super.widest(Reach::Private), Reach::Super);
        assert_eq!(Reach::Super.widest(Reach::Pub), Reach::Pub);
        assert_eq!(
            Reach::Super.widest(Reach::In(vec!["crate".to_string()])),
            Reach::Crate
        );
    }

    #[test]
    fn a_layout_gives_a_names_bindings_in_source_order() {
        let layout = RustLayout::read(
            "use crate::d::{x, w as x};\nuse crate::a::x;\nuse crate::c::x as z;\n\
             use std::io::x as q;\nuse crate::b::y;\nfn f() { use crate::e::x; }\n",
        );
        let paths = |found: Vec<&UsePath>| -> Vec<String> {
            found.iter().map(|path| path.segs.join("::")).collect()
        };
        assert_eq!(
            paths(layout.named("x").collect()),
            ["crate::d::x", "crate::d::w", "crate::a::x", "crate::e::x"]
        );
        assert_eq!(paths(layout.named("z").collect()), ["crate::c::x"]);
        assert_eq!(paths(layout.named("y").collect()), ["crate::b::y"]);
        assert!(layout.named("q").next().is_none());
        assert_eq!(paths(layout.std_named("q").collect()), ["std::io::x"]);
        assert!(layout.named("w").next().is_none());
        assert!(layout.named("").next().is_none());
    }

    /// An offset read from the source's line index is the one the blanked
    /// text has: blanking keeps every newline, in strings and comments too.
    #[test]
    fn a_line_offset_is_the_same_in_the_blanked_text() {
        let source =
            "/* a\r\n b */ fn f() {\r\n    let s = \"x\ny\";\n    let r = r#\"é\n\"#; // ü\n}\n";
        let code = blank_rust_code(source);
        let starts: Vec<usize> = std::iter::once(0)
            .chain(code.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let lines = LineIndex::new(source);
        for (index, start) in starts.iter().enumerate() {
            let line = i64::try_from(index).unwrap() + 1;
            assert_eq!(line_offset(Some(&lines), line, 2), start + 2, "line {line}");
        }
        let past = i64::try_from(starts.len()).unwrap() + 1;
        assert_eq!(line_offset(Some(&lines), past, 3), 3);
        assert_eq!(line_offset(None, 4, 5), 5);
    }

    /// What a layout reads of a file's module heads, `pub`s and `use`s at
    /// their edges: a head's `mod` at an ASCII word boundary with whitespace
    /// after it (a non-ASCII one too), `r#` names, a name that is `mod`, a
    /// head whose name runs into `;` or `{` past whitespace; the `pub` right
    /// before a `use` or a `mod`, bare, restricted or with parentheses inside;
    /// restricted `pub`s; a `use` after the last `;` that never ends; the
    /// tokens of a use tree.
    #[test]
    fn a_layout_reads_heads_pubs_and_uses_at_their_edges() {
        let source = "mod a;\nmodx;\namod b;\nmod\u{a0}c;\nmod r#type {}\nmod mod;\n\
                      mod  d\n;\npub(crate) mod e {}\npub (in crate::a) mod f;\n\
                      pub(self) mod g;\npub((x)) mod h;\nxpub mod i;\npub\u{2028}mod j;\n\
                      mod 1k;\nmod l{}\nmod m mod n;\npub use crate::a::{b::{self, C as D}, *};\n\
                      pub(super) use super::r#mod;\nfn f() { pub(in a::b) struct S; }\n";
        let layout = RustLayout::read(source);
        assert!(layout.balanced && layout.uses_read);
        let mods: Vec<&str> = layout.mods.iter().map(String::as_str).collect();
        assert_eq!(mods, ["a", "c", "d", "f", "g", "h", "i", "j", "mod", "n"]);
        let blocks: Vec<&str> = layout.blocks.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(blocks, ["type", "e", "l"]);
        let decls: Vec<String> = layout
            .mod_decls
            .iter()
            .map(|((open, name), reach)| format!("{open:?}|{name}|{}", reach.tag()))
            .collect();
        assert_eq!(
            decls,
            [
                "None|a|0",
                "None|c|0",
                "None|d|0",
                "None|e|crate",
                "None|f|in:crate::a",
                "None|g|0",
                "None|h|0",
                "None|i|0",
                "None|j|1",
                "None|l|0",
                "None|mod|0",
                "None|n|0",
                "None|type|0",
            ]
        );
        let restricted: Vec<(usize, String)> = layout
            .restricted
            .iter()
            .map(|(at, reach)| (*at, reach.tag()))
            .collect();
        let at = |needle: &str| source.find(needle).unwrap();
        assert_eq!(
            restricted,
            [
                (at("pub(crate) mod e"), "crate".to_string()),
                (at("pub (in crate::a)"), "in:crate::a".to_string()),
                (at("pub(self)"), "0".to_string()),
                (at("pub(super) use"), "super".to_string()),
                (at("pub(in a::b)"), "in:a::b".to_string()),
            ]
        );
        let uses: Vec<String> = layout
            .uses
            .iter()
            .map(|path| {
                format!(
                    "{}|{}|{}|{}",
                    path.segs.join("::"),
                    path.local.as_deref().unwrap_or("*"),
                    path.reach.tag(),
                    path.marked
                )
            })
            .collect();
        assert_eq!(
            uses,
            [
                "crate::a::b|b|1|true",
                "crate::a::b::C|D|1|true",
                "crate::a|*|1|true",
                "super::mod|mod|super|true",
            ]
        );
        assert_eq!(
            use_tree_bindings("super::r#mod::{$x, r#, ::y , *}")
                .expect("a tree one group deep is read"),
            [
                (
                    vec!["super".to_string(), "mod".to_string(), "r".to_string()],
                    Some("r".to_string())
                ),
                (
                    vec!["super".to_string(), "mod".to_string(), "y".to_string()],
                    Some("y".to_string())
                ),
                (vec!["super".to_string(), "mod".to_string()], None),
            ]
        );
        for (tail, open) in [
            ("fn f() {}\nuse crate::a", true),
            ("fn f() {}\nuse", false),
            ("use\u{a0}x", true),
            ("}use x", true),
            ("reuse x", false),
            ("x.use y", false),
            ("\u{3000}use\u{2028}", true),
        ] {
            assert_eq!(RustLayout::read(tail).uses_read, !open, "{tail:?}");
        }
    }

    /// Each scanner a layout reads with finds what its pattern finds, on
    /// text made of the pieces those patterns turn on.
    #[test]
    fn the_layout_scanners_find_what_their_patterns_find() {
        let use_keyword = Regex::new(r"(?:^|[;{}\s])use\s").unwrap();
        let pub_before = Regex::new(r"(?-u:\b)pub(?:\s*\(([^()]*)\))?\s*$").unwrap();
        let restricted = Regex::new(r"(?-u:\b)pub\s*\(([^()]*)\)").unwrap();
        let decl = Regex::new(r"(?-u:\b)mod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*;").unwrap();
        let block = Regex::new(r"(?-u:\b)mod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*\{").unwrap();
        let token = Regex::new(r"(?:r#)?\$?[A-Za-z_][A-Za-z0-9_]*|::|[{},*]").unwrap();
        let pieces = [
            "mod", "pub", "use", "us", "e", " ", "  ", "\n", "\u{a0}", "\u{2028}", "\u{3000}", "(",
            ")", "((", "crate", "in", "self", "r#", "r", "#", "x", "_y", "1", ";", "{", "}", ",",
            "*", "::", ":", "$", "\u{e9}", "a", "modx", "xpub", "amod", "use;",
        ];
        let mut seed: u64 = 0x5eed_2026;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        for _ in 0..40_000 {
            let len = next() % 14;
            let text: String = (0..len).map(|_| pieces[next() % pieces.len()]).collect();
            assert_eq!(
                holds_use_keyword(&text),
                use_keyword.is_match(&text),
                "{text:?}"
            );
            assert_eq!(
                trailing_pub(&text),
                pub_before
                    .captures(&text)
                    .map(|captures| captures.get(1).map(|inside| inside.as_str())),
                "{text:?}"
            );
            let want: Vec<(usize, &str)> = restricted
                .captures_iter(&text)
                .map(|captures| {
                    (
                        captures.get(0).unwrap().start(),
                        captures.get(1).unwrap().as_str(),
                    )
                })
                .collect();
            assert_eq!(restricted_pubs(&text), want, "{text:?}");
            let heads = mod_heads(&text);
            for (pattern, is_block) in [(&decl, false), (&block, true)] {
                let want: Vec<(usize, &str, usize)> = pattern
                    .captures_iter(&text)
                    .map(|captures| {
                        let whole = captures.get(0).unwrap();
                        (
                            whole.start(),
                            captures.get(1).unwrap().as_str(),
                            whole.end(),
                        )
                    })
                    .collect();
                let got: Vec<(usize, &str, usize)> = heads
                    .iter()
                    .filter(|head| head.block == is_block)
                    .map(|head| (head.at, head.name, head.end))
                    .collect();
                assert_eq!(got, want, "{text:?}");
            }
            let want: Vec<&str> = token.find_iter(&text).map(|m| m.as_str()).collect();
            assert_eq!(use_tokens(&text), want, "{text:?}");
        }
    }

    /// The `use` items a layout reads and the locals a row records as
    /// holding a module path, at their edges: a `use` right after another's
    /// `;` (which the first one's match took), one whose tree is whitespace
    /// alone, a `use` after a brace or a non-ASCII space, a tree across
    /// lines; a `let` after a word char or a `$`, `let mut` with no name
    /// after it, a held path with a turbofish, a `==`, a value that opens a
    /// brace, a typed `let`.
    #[test]
    fn a_layout_reads_uses_and_lets_at_their_edges() {
        let source = "use a::b;use c::d; use  ;\nuse ;\n{use e::f;}\n\u{2028}use g::h;\n\
                      use\ni::j\n;\nreuse k::l;\n";
        let layout = RustLayout::read(source);
        let uses: Vec<String> = layout
            .uses
            .iter()
            .map(|path| format!("{}@{}", path.segs.join("::"), path.at))
            .collect();
        let at = |needle: &str| source.find(needle).unwrap();
        assert_eq!(
            uses,
            [
                format!("a::b@{}", at("use a::b")),
                format!("e::f@{}", at("{use e::f")),
                format!("g::h@{}", at("\u{2028}use g::h")),
                format!("i::j@{}", at("\nuse\ni::j")),
            ]
        );
        let held: Vec<String> = let_held_paths(
            "let f = crate::a::take;\nlet mut g = super::b::give ;\nlet mut = x::y::z;\n\
             xlet h = a::b;\n$let i = a::b;\nlet\tj\n=\ta::b::c\n;let k == a::b;\nlet l = {a::b};\n\
             let m = a::b::<u8>;\nlet n = A::b;\nlet o: T = a::b;\nfn x() { let p = q::r; }\n\
             let u = a::b; let v = c::d;let w=e::f;",
        )
        .into_iter()
        .map(|(leaf, local)| format!("{local}={leaf}"))
        .collect();
        assert_eq!(
            held,
            [
                "m=b", "u=b", "j=c", "v=d", "w=f", "g=give", "p=r", "f=take", "mut=z",
            ]
        );
    }

    /// The use item and held let scanners find what their patterns find, on
    /// text made of the pieces those patterns turn on.
    #[test]
    fn the_use_and_let_scanners_find_what_their_patterns_find() {
        let use_item = Regex::new(r"(?:^|[;{}\s])use\s+([^;]+);").unwrap();
        let held = Regex::new(
            r"(?:^|[^A-Za-z0-9_$])let[ \t\r\n]+(?:mut[ \t\r\n]+)?([A-Za-z_][A-Za-z0-9_]*)[ \t\r\n]*=([^;{}=][^;{}]*)",
        )
        .unwrap();
        let pieces = [
            "use", "let", "mut", " ", "  ", "\t", "\n", "\r", "\u{a0}", "\u{2028}", ";", "{", "}",
            "=", "==", "x", "_y", "1", "$", "a::b", "\u{e9}", "re", "us", "e", "le", "t", "m",
            "ut",
        ];
        let mut seed: u64 = 0x5eed_4004;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        for _ in 0..40_000 {
            let len = next() % 14;
            let text: String = (0..len).map(|_| pieces[next() % pieces.len()]).collect();
            let want: Vec<(usize, usize, &str)> = use_item
                .captures_iter(&text)
                .map(|captures| {
                    let whole = captures.get(0).unwrap();
                    let keyword = whole.start() + whole.as_str().find("use").unwrap();
                    (whole.start(), keyword, captures.get(1).unwrap().as_str())
                })
                .collect();
            let got: Vec<(usize, usize, &str)> = use_items(&text)
                .into_iter()
                .map(|item| (item.at, item.keyword, item.tree))
                .collect();
            assert_eq!(got, want, "{text:?}");
            let want: Vec<(&str, &str)> = held
                .captures_iter(&text)
                .map(|captures| {
                    (
                        captures.get(1).unwrap().as_str(),
                        captures.get(2).unwrap().as_str(),
                    )
                })
                .collect();
            assert_eq!(held_lets(&text), want, "{text:?}");
        }
    }

    /// How a manifest's dependencies read at their edges: a quoted key and
    /// one with a lone quote, a dotted key with spaces, an inline table that
    /// renames and places one, a key that is no key, a dependency table of
    /// its own, a target's, one whose target holds dots, the workspace's, a
    /// header that names no table of dependencies, a field whose name only
    /// ends a longer one.
    #[test]
    fn a_manifest_reads_its_dependencies_at_their_edges() {
        let text = "[dependencies]\n\"quoted\" = \"1\"\n\"half = \"1\"\nplain.workspace = true\n\
                    dotted . path = \"../d\"\nspaced   =   { path = \"../s\", package = \"real-name\" }\n\
                    bad name = \"1\"\nnum1 = \"1\"\nmypath = { mypath = \"x\", workspace=truex }\n\
                    ws2 = { workspace\u{a0}=\u{a0}true }\nempty = { path = \"\", package = \"\" }\n\
                    [dev-dependencies]\ndev_dep = { workspace = true }\n\
                    [build-dependencies.tool]\npath = \"../tool\"\npackage=\"tool-real\"\n\
                    [target.'cfg(unix)'.dependencies]\nunix_dep = \"1\"\n\
                    [target.a.dependencies.b.dependencies]\nnested = \"1\"\n\
                    [target.x.dependencies.foo]\npath=\"../foo\"\n\
                    [workspace.dependencies]\nshared = { path = \"crates/shared\" }\n\
                    [target.dependencies]\nnot_dep = \"1\"\n[dependencies.]\nweird = \"1\"\n\
                    [target..dependencies]\ndot = \"1\"\n[[bin]]\nname = \"x\"\n";
        let deps: Vec<String> = manifest_dependencies(text)
            .into_iter()
            .map(|dep| {
                format!(
                    "{:?}|{}|{}|{}|{}",
                    dep.kind,
                    dep.key,
                    dep.package,
                    dep.path.as_deref().unwrap_or("-"),
                    dep.workspace
                )
            })
            .collect();
        assert_eq!(
            deps,
            [
                "Normal|dotted|dotted|../d|false",
                "Normal|empty|empty|-|false",
                "Normal|foo|foo|../foo|false",
                "Normal|half|half|-|false",
                "Normal|mypath|mypath|-|false",
                "Normal|nested|nested|-|false",
                "Normal|num1|num1|-|false",
                "Normal|plain|plain|-|true",
                "Normal|quoted|quoted|-|false",
                "Normal|spaced|real_name|../s|false",
                "Normal|unix_dep|unix_dep|-|false",
                "Normal|ws2|ws2|-|true",
                "Dev|dev_dep|dev_dep|-|true",
                "Build|tool|tool_real|../tool|false",
                "Workspace|shared|shared|crates/shared|false",
            ]
        );
    }

    /// The manifest scanners find what their patterns find, on text made of
    /// the pieces those patterns turn on.
    #[test]
    fn the_manifest_scanners_find_what_their_patterns_find() {
        let header = Regex::new(
            r"^(?:(workspace)\.|target\..+\.)?(dev-|build-)?dependencies(?:\.([A-Za-z0-9_-]+))?$",
        )
        .unwrap();
        let line =
            Regex::new(r#"^"?([A-Za-z0-9_-]+)"?\s*(?:\.\s*([A-Za-z_-]+)\s*)?=\s*(.*)$"#).unwrap();
        let package = Regex::new(r#"(?-u:\b)package\s*=\s*"([^"]+)""#).unwrap();
        let path = Regex::new(r#"(?-u:\b)path\s*=\s*"([^"]+)""#).unwrap();
        let workspace = Regex::new(r"(?-u:\b)workspace\s*=\s*true(?-u:\b)").unwrap();
        let pieces = [
            "workspace",
            "target",
            "dev-",
            "build-",
            "dependencies",
            ".",
            "..",
            "x",
            "-",
            "_",
            "1",
            "'",
            "(",
            ")",
            "\"",
            " ",
            "\u{a0}",
            "\n",
            "=",
            "path",
            "package",
            "true",
            "mypath",
            "a",
            "\u{e9}",
            "{",
            "}",
            ",",
            "truex",
            "\r",
        ];
        let mut seed: u64 = 0x5eed_5005;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        for _ in 0..60_000 {
            let len = next() % 10;
            let text: String = (0..len).map(|_| pieces[next() % pieces.len()]).collect();
            let want = header.captures(&text).map(|captures| {
                (
                    captures.get(1).is_some(),
                    captures.get(2).map(|m| m.as_str()),
                    captures.get(3).map(|m| m.as_str()),
                )
            });
            assert_eq!(dependency_header(&text), want, "{text:?}");
            let want = line.captures(&text).map(|captures| {
                (
                    captures.get(1).unwrap().as_str(),
                    captures.get(2).map(|m| m.as_str()),
                    captures.get(3).unwrap().as_str(),
                )
            });
            assert_eq!(dependency_line(&text), want, "{text:?}");
            for (pattern, field) in [(&package, "package"), (&path, "path")] {
                let want = pattern
                    .captures(&text)
                    .map(|captures| captures.get(1).unwrap().as_str());
                assert_eq!(quoted_field(&text, field), want, "{field} {text:?}");
            }
            assert_eq!(
                holds_workspace_true(&text),
                workspace.is_match(&text),
                "{text:?}"
            );
        }
    }

    /// Blanking keeps each char of code whole and writes one space for each
    /// byte of a char in a comment, a string or a char literal, newlines
    /// kept, so every offset is the source's.
    #[test]
    fn blanking_keeps_code_whole_and_spaces_each_byte_of_the_rest() {
        let source = "fn é() {} // ü\nlet s = \"ö\n\"; /* ä\n */ let c = 'ß'; x\n";
        let code = blank_rust_code(source);
        assert_eq!(code.len(), source.len());
        assert_eq!(
            code,
            "fn é() {}      \nlet s =    \n ;      \n    let c =     ; x\n"
        );
        for (at, ch) in source.char_indices() {
            let kept = &code[at..at + ch.len_utf8()];
            assert!(
                kept == ch.to_string() || kept.bytes().all(|b| b == b' '),
                "{ch:?} at {at}"
            );
        }
    }

    /// The bodies of `impl` and `trait` items are read by the keyword
    /// alone: never an identifier that holds it, nor the `impl Trait` of a
    /// type.
    #[test]
    fn a_layout_reads_impl_and_trait_bodies_by_their_keyword_alone() {
        let source = "fn implement() -> impl Iterator<Item = u8> { simpl(); traits(); }\n\
                      impl Widget { fn new() {} }\n\
                      unsafe impl Send for Widget {}\n\
                      pub trait Shape: Clone { fn area(&self); }\n\
                      struct impl_like; fn subtrait() { impl_like; }\n";
        let layout = RustLayout::read(source);
        let at = |needle: &str| source.find(needle).unwrap();
        let body = |head: &str| {
            let open = at(head) + head.len() - 1;
            let mut depth = 0;
            let close = (open..source.len())
                .find(|&p| {
                    match source.as_bytes()[p] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .unwrap();
            (open, close)
        };
        assert_eq!(
            layout.impl_bodies,
            [
                body("impl Widget {"),
                body("Send for Widget {"),
                body("Shape: Clone {")
            ]
        );
        assert!(!layout.in_impl_body(at("simpl")));
        assert!(layout.in_impl_body(at("fn new")));
        assert!(layout.in_impl_body(at("fn area")));
        assert!(!layout.in_impl_body(at("impl_like;")));
    }

    #[test]
    fn a_row_records_the_locals_that_hold_a_module_path() {
        let row = ModuleRow::of(
            "fn f() {\n    let a = crate::m::take;\n    let mut b = super::n::put::<u8>;\n    \
             let c: fn() = crate::m::take;\n    let d = Widget::new;\n    let e = take;\n    \
             // let g = crate::m::gone;\n    let h = crate::m::call();\n}\n",
            &[],
        );
        let held: Vec<(&str, &str)> = row
            .held
            .iter()
            .map(|(leaf, local)| (leaf.as_str(), local.as_str()))
            .collect();
        assert_eq!(held, [("put", "b"), ("take", "a")]);
        assert!(ModuleRow::of("fn f() {}\n", &[]).held.is_empty());
    }

    /// A row records each `mod` line of a name an inline module declares by
    /// one with its block, the top level's too, and none for a file whose
    /// `mod` lines are all at its top level, whose row encodes as before.
    #[test]
    fn a_row_records_the_block_of_a_mod_line_of_a_name_an_inline_module_declares() {
        let row = ModuleRow::of(
            "mod x;\nmod z;\npub mod inner {\n    mod x;\n    mod y;\n    pub mod deep {\n        mod y;\n    }\n}\n",
            &[],
        );
        assert_eq!(
            row.mods,
            BTreeSet::from(["x".to_string(), "y".to_string(), "z".to_string()])
        );
        assert_eq!(
            row.nested_mods,
            BTreeSet::from([
                "|x".to_string(),
                "inner/deep|y".to_string(),
                "inner|x".to_string(),
                "inner|y".to_string(),
            ])
        );
        let top = ModuleRow::of("mod x;\npub mod inner {\n    pub fn f() {}\n}\n", &[]);
        assert!(top.nested_mods.is_empty());
        assert!(!top.encode().contains("nested_mods"));
    }

    /// Inline modules of one name in one module (cfg alternatives) are
    /// keyed apart, the second and later as `name#n`: a path from another
    /// file reads the first, so an entry the first gains while the second
    /// holds it, or one that moves between them, changes the row. A module
    /// of another parent keeps its name.
    #[test]
    fn a_row_keys_apart_inline_modules_of_one_name() {
        let text = |first: &str, second: &str| {
            format!(
                "#[cfg(unix)]\npub mod inner {{\n{first}    pub fn f() {{}}\n}}\n\
                 #[cfg(not(unix))]\npub mod inner {{\n{second}    pub fn f() {{}}\n}}\n"
            )
        };
        let set = |entries: &[&str]| {
            entries
                .iter()
                .map(|entry| (*entry).to_string())
                .collect::<BTreeSet<_>>()
        };
        let row = ModuleRow::of(
            &text(
                "    pub use crate::a::x;\n",
                "    pub mod deep {\n        mod y;\n    }\n    mod y;\n    pub use crate::a::*;\n",
            ),
            &[],
        );
        assert_eq!(row.blocks, set(&["inner", "inner#2", "inner#2/deep"]));
        assert_eq!(
            row.uses,
            set(&["1|inner#2|crate::a|*", "1|inner|crate::a::x|x"])
        );
        assert_eq!(row.nested_mods, set(&["inner#2/deep|y", "inner#2|y"]));
        assert_eq!(row.pub_mods, set(&["inner#2|deep", "|inner"]));
        let used = "    pub use crate::a::x;\n";
        assert_ne!(
            ModuleRow::of(&text(used, used), &[]),
            ModuleRow::of(&text("", used), &[])
        );
        assert_ne!(
            ModuleRow::of(&text(used, ""), &[]),
            ModuleRow::of(&text("", used), &[])
        );
        let three = ModuleRow::of(
            "mod imp {}\nmod imp {}\nmod imp {\n    pub mod imp {}\n}\n",
            &[],
        );
        assert_eq!(three.blocks, set(&["imp", "imp#2", "imp#3", "imp#3/imp"]));
    }

    /// A row keeps the order of a module's `use`s of one name and of its
    /// globs, the second and later in one module as `name#n` and `*#n`: a
    /// path from another file walks the first `use` of a name that names a
    /// module and links the first item its `use`s or globs bring in, so a
    /// swap changes the row. [`ModuleRow::use_entries`] reads them by name.
    #[test]
    fn a_row_keeps_the_order_of_a_modules_uses_of_one_name_and_of_its_globs() {
        let set = |entries: &[&str]| {
            entries
                .iter()
                .map(|entry| (*entry).to_string())
                .collect::<BTreeSet<_>>()
        };
        let uses = |first: &str, second: &str| {
            format!(
                "#[cfg(unix)]\npub use crate::{first}::x;\n#[cfg(not(unix))]\npub use crate::{second}::x;\n\
                 use std::io::x;\npub use crate::{first}::*;\npub use crate::{second}::*;\n\
                 pub mod inner {{\n    pub use crate::{second}::x;\n    pub(crate) use crate::c::x;\n}}\n"
            )
        };
        let row = ModuleRow::of(&uses("a", "b"), &[]);
        assert_eq!(
            row.uses,
            set(&[
                "0||std::io::x|x#3",
                "1||crate::a::x|x",
                "1||crate::a|*",
                "1||crate::b::x|x#2",
                "1||crate::b|*#2",
                "1|inner|crate::b::x|x",
                "crate|inner|crate::c::x|x#2",
            ])
        );
        assert_ne!(row, ModuleRow::of(&uses("b", "a"), &[]));
        let entries: Vec<(&str, Vec<&str>, Option<&str>)> = row
            .use_entries()
            .map(|(_, block, segs, local)| (block, segs, local))
            .collect();
        assert!(entries.contains(&("", vec!["crate", "b", "x"], Some("x"))));
        assert!(entries.contains(&("", vec!["crate", "b"], None)));
    }

    /// A row records each restricted item by its block and its place among
    /// its module's items of its name (`block|name#n|reach`): a glob from
    /// outside sees each item where its own reach reaches, so one that turns
    /// `pub` beside a restricted namesake changes the row.
    #[test]
    fn a_row_records_each_restricted_item_by_its_block_and_its_place() {
        let set = |entries: &[&str]| {
            entries
                .iter()
                .map(|entry| (*entry).to_string())
                .collect::<BTreeSet<_>>()
        };
        let item = |line: i64, column: i64| Node {
            id: format!("function:f{line}"),
            kind: NodeKind::Function,
            name: "f".to_string(),
            qualified_name: "f".to_string(),
            file_path: "src/o/q.rs".to_string(),
            language: Language::Rust,
            start_line: line,
            end_line: line,
            start_column: column,
            end_column: column + 8,
            docstring: None,
            signature: None,
            visibility: Some("public".to_string()),
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let items = [item(2, 0), item(4, 0), item(6, 4), item(9, 4)];
        let items_text = |first: &str, second: &str, inner: &str| {
            format!(
                "#[cfg(unix)]\n{first} fn f() {{}}\n#[cfg(not(unix))]\n{second} fn f() {{}}\n\
                 pub mod inner {{\n    {inner} fn f() {{}}\n}}\npub mod inner {{\n    pub(crate) fn f() {{}}\n}}\n"
            )
        };
        let reaches = |first: &str, second: &str, inner: &str| {
            ModuleRow::of(&items_text(first, second, inner), &items).reaches
        };
        assert_eq!(
            reaches("pub(super)", "pub", "pub(super)"),
            set(&["inner#2|f|crate", "inner|f|super", "|f|super"])
        );
        assert_eq!(
            reaches("pub", "pub(super)", "pub(super)"),
            set(&["inner#2|f|crate", "inner|f|super", "|f#2|super"])
        );
        assert_ne!(
            reaches("pub", "pub(super)", "pub(super)"),
            reaches("pub(super)", "pub(super)", "pub")
        );
    }

    /// A row records each `#[path]` module of a name an inline module
    /// declares with one by its block, the top level's too: from a glob
    /// outside, the block that declares it privately holds no module of the
    /// name, another one can't be followed. A file whose `#[path]` modules
    /// are all at its top level records none, and its row encodes as before.
    #[test]
    fn a_row_records_the_block_of_a_path_module_of_a_name_an_inline_module_declares() {
        let set = |entries: &[&str]| {
            entries
                .iter()
                .map(|entry| (*entry).to_string())
                .collect::<BTreeSet<_>>()
        };
        let path_mods = ModuleRow::of(
            "#[path = \"a.rs\"]\nmod x;\npub mod inner {\n    #[path = \"b.rs\"]\n    mod x;\n    \
             #[cfg_attr(unix, path = \"c.rs\")]\n    mod y {}\n}\n#[path = \"d.rs\"]\nmod z;\n",
            &[],
        );
        assert_eq!(path_mods.path_mods, set(&["x", "y", "z"]));
        let encoded: serde_json::Value =
            serde_json::from_str(&path_mods.encode()).expect("a row decodes");
        assert_eq!(
            encoded["nested_path_mods"],
            serde_json::json!(["inner|x", "inner|y", "|x"])
        );
        let top = ModuleRow::of("#[path = \"a.rs\"]\nmod x;\npub mod inner {}\n", &[]);
        assert!(!top.encode().contains("nested_path_mods"));
    }

    #[test]
    fn a_held_turbofish_is_no_part_of_the_path() {
        assert_eq!(strip_held_turbofish("take::<u8>"), "take");
        assert_eq!(
            strip_held_turbofish("crate :: other :: take"),
            "crate::other::take"
        );
        assert_eq!(strip_held_turbofish("|| {}"), "||{}");
    }

    /// A `use` line whose tree nests `depth` groups: `use a::{a::{…x}…};`.
    fn nested_use_line(depth: usize) -> String {
        format!("use {}x{};", "a::{".repeat(depth), "}".repeat(depth))
    }

    /// `use` trees 30,000 groups deep, as deep as the extractor's own
    /// deep-nesting contract (codegraph-extract/tests/deep_nesting.rs), are
    /// read on a 1 MiB stack: one in code, one whose aliases each take a
    /// `}`, so its braces pair while the reader nests as deep, and one on a
    /// line of a string. Neither tree in code binds or can be read; the
    /// string is blanked; the file's other `use` binds in all three.
    #[test]
    fn a_use_tree_30000_groups_deep_reads_on_a_small_stack() {
        let deep = nested_use_line(30_000);
        let swallowed = format!("use {};", "{x as }".repeat(30_000));
        let files = [
            (
                format!("use crate::m::b;\n{deep}\npub fn g() {{}}\n"),
                false,
            ),
            (
                format!("use crate::m::b;\n{swallowed}\npub fn g() {{}}\n"),
                false,
            ),
            (
                format!(
                    "use crate::m::b;\npub const T: &str = r#\"\n{deep}\n\"#;\npub fn g() {{}}\n"
                ),
                true,
            ),
        ];
        let read = std::thread::Builder::new()
            .name("deep-use-tree".to_string())
            .stack_size(1024 * 1024)
            .spawn(move || {
                for line in [&deep, &swallowed] {
                    let _ = use_tree_bindings(&line["use ".len()..line.len() - 1]);
                }
                files.map(|(text, readable)| {
                    let layout = RustLayout::read(&text);
                    let row = ModuleRow::of(&text, &[]);
                    let uses: Vec<String> = layout
                        .uses
                        .iter()
                        .map(|path| path.segs.join("::"))
                        .collect();
                    (
                        uses,
                        layout.uses_read,
                        row.uses.len(),
                        row.balanced,
                        readable,
                    )
                })
            })
            .expect("spawn a 1 MiB thread")
            .join()
            .expect("a deep use tree is read without overflowing the stack");
        for (uses, uses_read, row_uses, balanced, readable) in read {
            assert_eq!(uses, ["crate::m::b"]);
            assert_eq!((row_uses, uses_read, balanced), (1, readable, readable));
        }
    }

    /// A tree 64 groups deep is read; one 65 deep binds nothing and can't be
    /// read, as one whose braces don't pair.
    #[test]
    fn a_use_tree_is_read_to_64_groups_deep() {
        let read = |depth: usize| {
            let text = nested_use_line(depth);
            let layout = RustLayout::read(&text);
            let uses: Vec<String> = layout
                .uses
                .iter()
                .map(|path| {
                    format!(
                        "{}={}",
                        path.local.as_deref().unwrap_or("*"),
                        path.segs.join("::")
                    )
                })
                .collect();
            (uses, layout.uses_read, ModuleRow::of(&text, &[]).balanced)
        };
        let path = format!("x={}x", "a::".repeat(64));
        assert_eq!(read(64), (vec![path], true, true));
        assert_eq!(read(65), (Vec::new(), false, false));
    }

    /// `pub mod a {` `depth` times around `inner`, then the closing braces,
    /// on one line: `pub mod a {pub mod a {…pub struct Z;}…}`.
    fn nested_mods(depth: usize, inner: &str) -> String {
        format!(
            "{}{inner}{}\n",
            "pub mod a {".repeat(depth),
            "}".repeat(depth)
        )
    }

    /// `use a::a::…::{x0, …};`: `prefix` segments before a group of
    /// `members`.
    fn wide_use(prefix: usize, members: usize) -> String {
        let members: Vec<String> = (0..members).map(|i| format!("x{i}")).collect();
        format!("use {}{{{}}};\n", "a::".repeat(prefix), members.join(", "))
    }

    /// At most this many bytes of module row, and of path segments the
    /// layout's bindings hold (in number and in bytes), per byte of a text.
    /// Past the 88 bytes of an empty row, a real file's row holds under 3
    /// bytes per byte of the file, and a real tree's bindings under 5 bytes
    /// of path per byte of the tree (a scan of 77,482 crates.io sources);
    /// 16 leaves room for any shape that grows with the text, while one
    /// that grows with the square of its nesting or of a tree's width
    /// passes it long before a file's size limit.
    const KEPT_PER_BYTE: usize = 16;

    /// What reading `text` keeps stays within [`KEPT_PER_BYTE`].
    fn assert_kept_linear(label: &str, text: &str) {
        let layout = RustLayout::read(text);
        let segs: usize = layout.uses.iter().map(|path| path.segs.len()).sum();
        let seg_bytes: usize = layout
            .uses
            .iter()
            .flat_map(|path| &path.segs)
            .map(String::len)
            .sum();
        let row = ModuleRow::of(text, &[]).encode().len();
        let most = KEPT_PER_BYTE * text.len();
        assert!(
            row <= most && segs <= most && seg_bytes <= most,
            "{label}: {} bytes of text keep a {row}-byte row and {segs} segments of {seg_bytes} bytes",
            text.len()
        );
    }

    /// Inline modules 25,000 deep (300 KB, under the default 1 MiB file
    /// limit): each module's path of names grows with its depth, so a row
    /// that wrote every one grew with the square of the depth. The modules
    /// past the readers' limit can't be told: the row records the 64 around
    /// them, and neither it nor the layout is trusted.
    #[test]
    fn inline_modules_25000_deep_keep_what_is_read_linear() {
        let text = nested_mods(25_000, "pub struct Z;");
        assert_kept_linear("nested", &text);
        let row = ModuleRow::of(&text, &[]);
        assert!(!RustLayout::read(&text).balanced && !row.balanced);
        assert_eq!(row.blocks.len(), 64);
    }

    /// `use a::a::…(4,000 segments)::{x0, …, x3999};` (39 KB): each binding
    /// holds its whole path, so its bindings would hold 4,000 paths of 4,001
    /// segments. The tree binds nothing and can't be read.
    #[test]
    fn a_use_tree_4000_segments_by_4000_members_keeps_what_is_read_linear() {
        let text = wide_use(4_000, 4_000);
        assert_kept_linear("wide", &text);
        let layout = RustLayout::read(&text);
        assert!(layout.uses.is_empty() && !layout.uses_read);
        assert!(!ModuleRow::of(&text, &[]).balanced);
    }

    /// The wide tree in the innermost of 25,000 inline modules.
    #[test]
    fn a_wide_use_tree_in_inline_modules_25000_deep_keeps_what_is_read_linear() {
        let inner = format!("{}pub struct Z;", wide_use(4_000, 4_000));
        let text = nested_mods(25_000, &inner);
        assert_kept_linear("nested wide", &text);
        assert!(!ModuleRow::of(&text, &[]).balanced);
    }

    /// Inline modules 64 deep are told. At 65 the 65th can't be: its file's
    /// braces read as untrusted, and the row keys no entry by it (its
    /// `use`, its `mod` line), though it records the 64 around it and the
    /// 65th's declaration in the 64th, and the file's `mod` lines by
    /// name.
    #[test]
    fn inline_modules_are_told_to_64_deep() {
        let inner = "use crate::m::b;\nmod x;\npub struct Z;";
        let row = |depth: usize| ModuleRow::of(&nested_mods(depth, inner), &[]);
        let path = |depth: usize| vec!["a"; depth].join("/");
        let told = row(64);
        assert!(told.balanced);
        assert_eq!(told.blocks.len(), 64);
        assert_eq!(
            told.uses,
            BTreeSet::from([format!("0|{}|crate::m::b|b", path(64))])
        );
        assert_eq!(
            told.nested_mods,
            BTreeSet::from([format!("{}|x", path(64))])
        );
        assert_eq!(told.pub_mods.len(), 64);
        let untold = row(65);
        assert!(!untold.balanced);
        assert_eq!(untold.blocks, told.blocks);
        assert!(untold.uses.is_empty() && untold.nested_mods.is_empty());
        assert_eq!(untold.mods, BTreeSet::from(["x".to_string()]));
        assert_eq!(untold.pub_mods.len(), 65);
        assert!(untold.pub_mods.contains(&format!("{}|a", path(64))));
    }

    /// An inline module's path of names may be 1,024 bytes long: a module
    /// `bb` in one whose name is 1,021 bytes is told, one in a module whose
    /// name is a byte longer is not, though the outer one is.
    #[test]
    fn inline_module_paths_are_told_to_1024_bytes() {
        let text = |outer: usize| {
            format!(
                "pub mod {} {{\n    pub mod bb {{\n        use crate::m::b;\n    }}\n}}\n",
                "a".repeat(outer)
            )
        };
        let told = ModuleRow::of(&text(1021), &[]);
        assert!(told.balanced);
        assert_eq!(told.blocks.len(), 2);
        assert_eq!(told.uses.len(), 1);
        let untold = ModuleRow::of(&text(1022), &[]);
        assert!(!untold.balanced);
        assert_eq!(untold.blocks, BTreeSet::from(["a".repeat(1022)]));
        assert!(untold.uses.is_empty());
    }

    /// A tree's bindings may hold 16 bytes of path, written out as
    /// `a::b::c`, per byte of the tree: `a::a::…(20 segments)::{b, …}` with
    /// 73 members holds 73 × 61 = 4,453 bytes against 16 × 279 = 4,464, and
    /// binds; with 74, 4,514 against 4,512, and binds nothing.
    #[test]
    fn a_use_tree_binds_to_16_bytes_of_path_per_byte_of_the_tree() {
        let tree =
            |members: usize| format!("{}{{{}}}", "a::".repeat(20), vec!["b"; members].join(", "));
        assert_eq!(
            use_tree_bindings(&tree(73)).map(|bindings| bindings.len()),
            Some(73)
        );
        assert_eq!(use_tree_bindings(&tree(74)), None);
        let layout = RustLayout::read(&format!("use {};\n", tree(74)));
        assert!(layout.uses.is_empty() && !layout.uses_read);
    }

    /// `pub mod <name bytes of a> {inner}`.
    fn long_module(name: usize, inner: &str) -> String {
        format!("pub mod {} {{{inner}}}\n", "a".repeat(name))
    }

    /// A row writes an inline module's path of names in every entry of the
    /// module, and a `use` item's reach in every binding it makes, so a path
    /// near the 1,024-byte limit (or a long `pub(in …)`) before many short
    /// entries wrote about a kilobyte per entry: 20,000 globs `*,` in a
    /// module with a 1,024-byte name (41 KB) made a 21 MB row. What a row
    /// keeps of each such text stays within [`KEPT_PER_BYTE`] per byte; a
    /// text whose row would pass it can't be told, so neither its inline
    /// modules nor its `use`s are read.
    #[test]
    fn long_paths_and_reaches_before_many_entries_keep_what_is_read_linear() {
        let globs = format!("use a::{{{}}};", "*,".repeat(20_000));
        let lines = |line: &str| -> String {
            (0..5_000)
                .map(|i| line.replace('#', &i.to_string()))
                .collect()
        };
        let deep = format!(
            "{}{globs}{}\n",
            format!("pub mod {} {{", "m".repeat(15)).repeat(64),
            "}".repeat(64)
        );
        let mut past = Vec::new();
        for (label, text) in [
            ("globs in a long module", long_module(1024, &globs)),
            (
                "modules in a long module",
                long_module(1022, &"mod a{}".repeat(5_000)),
            ),
            (
                "modules in macros in a long module",
                long_module(1000, &"m!{mod a{mod a{}}}".repeat(3_000)),
            ),
            (
                "mod lines in a long module",
                long_module(1000, &lines("mod b#;")),
            ),
            (
                "pub mod lines in a long module",
                long_module(1000, &lines("pub mod b#;")),
            ),
            (
                "uses in a long module",
                long_module(1000, &lines("use a::b#;")),
            ),
            ("globs 64 modules deep", deep),
            (
                "globs under a long reach",
                format!(
                    "pub(in crate::{}) use a::{{{}}};\n",
                    "a".repeat(140),
                    "*,".repeat(20_000)
                ),
            ),
        ] {
            let layout = RustLayout::read(&text);
            let row = ModuleRow::of(&text, &[]);
            let bytes = row.encode().len();
            let segs: usize = layout.uses.iter().map(|path| path.segs.len()).sum();
            if bytes > KEPT_PER_BYTE * text.len() || segs > KEPT_PER_BYTE * text.len() {
                past.push(format!(
                    "{label}: {} bytes of text keep a {bytes}-byte row and {segs} segments",
                    text.len()
                ));
            }
            if layout.followable()
                || row.balanced
                || !layout.uses.is_empty()
                || !row.uses.is_empty()
                || !row.blocks.is_empty()
                || row.pub_mods.len() > 1
            {
                past.push(format!(
                    "{label}: told ({}, {}), {} uses, {} blocks, {} pub modules",
                    layout.followable(),
                    row.balanced,
                    row.uses.len(),
                    row.blocks.len(),
                    row.pub_mods.len()
                ));
            }
        }
        assert!(past.is_empty(), "{}", past.join("\n"));
    }

    /// The item nodes an extractor gives the functions, structs, constants
    /// and statics of `text`, each from where its text starts, a `pub(…)`
    /// with it.
    fn item_nodes(text: &str) -> Vec<Node> {
        let pattern = Regex::new(
            r"(?:pub(?:\([^)]*\))?\s+)?(?:fn|struct|const|static)\s+([A-Za-z_][A-Za-z0-9_]*)",
        )
        .expect("item pattern");
        let (mut line, mut line_start, mut scanned) = (1i64, 0usize, 0usize);
        let mut nodes = Vec::new();
        for captures in pattern.captures_iter(text) {
            let start = captures.get(0).expect("whole match").start();
            for (at, _) in text[scanned..start].match_indices('\n') {
                line += 1;
                line_start = scanned + at + 1;
            }
            scanned = start;
            let name = captures[1].to_string();
            let column = i64::try_from(start - line_start).expect("a column");
            nodes.push(Node {
                id: format!("function:{name}:{start}"),
                kind: NodeKind::Function,
                name: name.clone(),
                qualified_name: name,
                file_path: "src/deep.rs".to_string(),
                language: Language::Rust,
                start_line: line,
                end_line: line,
                start_column: column,
                end_column: column + 1,
                docstring: None,
                signature: None,
                visibility: Some("public".to_string()),
                is_exported: true,
                is_async: false,
                is_static: false,
                is_abstract: false,
                decorators: Vec::new(),
                type_parameters: Vec::new(),
                return_type: None,
                updated_at: 0,
            });
        }
        nodes
    }

    /// A row stays within [`ROW_MAX_PER_BYTE`] per byte of its file and
    /// [`ROW_MAX_BASE`], told or not: a file the layout tells writes no
    /// more than [`RustLayout::row_weight`] bounds, which is within that
    /// budget, and one whose bound passes it is left untold. Shapes of
    /// growing size near the budget and past it, with item nodes for the
    /// items they declare: restricted functions, globs, `pub mod` lines and
    /// modules in macro input in modules with long names, globs under a
    /// long reach, `pub use` lines and restricted statics with `mod` lines
    /// 64 modules deep.
    #[test]
    fn a_row_stays_within_its_bound_and_its_budget() {
        let lines = |count: usize, line: &str| -> String {
            (0..count)
                .map(|i| line.replace('#', &i.to_string()))
                .collect()
        };
        let mut texts = Vec::new();
        for count in [10, 100, 300, 1_000, 3_000] {
            texts.push(long_module(1000, &lines(count, "pub(crate) fn f#() {}\n")));
            texts.push(long_module(
                1024,
                &format!("use a::{{{}}};", "*,".repeat(count)),
            ));
            texts.push(long_module(1000, &lines(count, "pub mod b#;")));
            texts.push(long_module(1000, &"m!{mod a{mod a{}}}".repeat(count)));
            texts.push(format!(
                "pub(in crate::{}) use a::{{{}}};\n",
                "a".repeat(140),
                "*,".repeat(count)
            ));
            texts.push(nested_mods(64, &lines(count, "pub use crate::m::x#;\n")));
            texts.push(format!(
                "{}{}{}\n",
                format!("pub mod {} {{", "m".repeat(15)).repeat(64),
                lines(count, "pub(crate) static S#: u8 = 0;\nmod l#;\n"),
                "}".repeat(64)
            ));
        }
        let (mut told, mut untold) = (0, 0);
        for text in &texts {
            let layout = RustLayout::read(text);
            let row = ModuleRow::of(text, &item_nodes(text)).encode().len();
            let budget = ROW_MAX_PER_BYTE * text.len() + ROW_MAX_BASE;
            let (cheap, precise) = layout.weights;
            let label = &text[..text.len().min(60)];
            assert!(row <= budget, "{label}: a {row}-byte row past {budget}");
            assert!(precise <= cheap, "{label}: bounds {cheap}, {precise}");
            if precise > budget {
                untold += 1;
                assert!(!layout.balanced && layout.uses.is_empty(), "{label}");
            } else {
                told += 1;
                assert!(
                    row <= precise,
                    "{label}: a {row}-byte row past its bound {precise}"
                );
            }
        }
        assert!(told >= 10 && untold >= 10, "{told} told, {untold} untold");
    }

    /// Indexes and resolves the crate `files` (with a 2021 manifest) in a
    /// fresh store on one thread: the globs its lookups and steps walk.
    fn glob_walks_resolving(label: &str, files: &[(&str, &str)]) -> usize {
        resolving_counts(label, files).0
    }

    /// [`glob_walks_resolving`]'s resolution, counted: the globs walked,
    /// the texts the out-of-repo gate read for their `use` bindings, and
    /// the bindings finding the visible `use`s went through.
    fn resolving_counts(label: &str, files: &[(&str, &str)]) -> (usize, usize, usize, usize) {
        use codegraph_core::types::FileRecord;
        let root = std::env::temp_dir().join(format!(
            "codegraph-rust-glob-walks-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("create fixture root");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("write manifest");
        let mut store = codegraph_store::Store::open(&root.join("graph.db")).expect("open store");
        for (file, source) in files {
            std::fs::write(root.join(file), source).expect("write fixture");
            let result = codegraph_extract::extract_file(&root, file).expect("extract fixture");
            store
                .upsert_file(&FileRecord {
                    path: (*file).to_string(),
                    content_hash: "fixture".to_string(),
                    language: Language::Rust,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: Vec::new(),
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
            store.insert_edges(&result.edges).expect("insert edges");
            store
                .insert_unresolved_refs(&result.unresolved_references)
                .expect("insert unresolved refs");
        }
        let root_text = root.to_string_lossy().to_string();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("a one-thread pool");
        let counts = pool.install(|| {
            GLOB_WALKS.with(|walks| walks.set(0));
            GATE_READS.with(|reads| reads.set(0));
            VISIBLE_SCANS.with(|scans| scans.set(0));
            BOUND_SCANS.with(|scans| scans.set(0));
            let mut resolver = crate::ReferenceResolver::new(root_text.clone());
            resolver.initialize(&crate::StoreResolutionContext::new(&store, &root_text));
            resolver
                .resolve_and_persist(&mut store)
                .expect("resolve fixture");
            (
                GLOB_WALKS.with(std::cell::Cell::get),
                GATE_READS.with(std::cell::Cell::get),
                VISIBLE_SCANS.with(std::cell::Cell::get),
                BOUND_SCANS.with(std::cell::Cell::get),
            )
        });
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
        counts
    }

    /// Resolving a module of 200 globs whose paths start with a name only
    /// those globs could bring in (`pub mod m {use a::{b0::*, b1::*, …};}`)
    /// walks a bounded number of globs: no more than 16 per glob. Each of
    /// the module's references looked the name up through every glob, and
    /// each glob's walk asked what the module's globs pass on under it, so
    /// the walks grew with the cube of the globs.
    #[test]
    fn resolving_many_globs_through_one_name_walks_each_glob_a_bounded_number_of_times() {
        let globs: String = (0..200).map(|i| format!("b{i}::*, ")).collect();
        let walks = glob_walks_resolving(
            "names",
            &[
                ("src/lib.rs", "pub mod user;\n"),
                (
                    "src/user.rs",
                    &format!("pub mod m {{use a::{{{globs}}};}}\n"),
                ),
            ],
        );
        assert!(walks <= 16 * 200, "{walks} glob walks for 200 globs");
    }

    /// Resolving calls of 100 names through a module that globs one module
    /// 2,000 times (`pub mod m { pub use crate::types::*; … }`) walks a
    /// bounded number of globs: no more than 16 per glob. Each name's lookup
    /// walked every glob, though all of them walk to the same module.
    #[test]
    fn resolving_through_many_globs_of_one_module_walks_each_glob_a_bounded_number_of_times() {
        let types: String = (0..100).map(|i| format!("pub fn f{i}() {{}}\n")).collect();
        let calls: String = (0..100)
            .map(|i| format!("    crate::user::m::f{i}();\n"))
            .collect();
        let walks = glob_walks_resolving(
            "same",
            &[
                (
                    "src/lib.rs",
                    "pub mod types;\npub mod user;\npub mod run;\n",
                ),
                ("src/types.rs", &types),
                (
                    "src/user.rs",
                    &format!(
                        "pub mod m {{\n{}}}\n",
                        "    pub use crate::types::*;\n".repeat(2_000)
                    ),
                ),
                ("src/run.rs", &format!("pub fn go() {{\n{calls}}}\n")),
            ],
        );
        assert!(walks <= 16 * 2_000, "{walks} glob walks for 2,000 globs");
    }

    /// Resolving 200 calls of a name one `use` binds 200 times (`use
    /// crate::types::{make, make, …};`) reads the file's `use` bindings for
    /// the out-of-repo gate once, not once per call, and goes through no
    /// more than 16 bindings per binding to find the ones visible at each
    /// call: each call read every `use` line of its file again and went
    /// through every binding of its name.
    #[test]
    fn resolving_many_calls_of_a_name_bound_many_times_reads_the_bindings_a_bounded_number_of_times()
     {
        let calls = "    make();\n".repeat(200);
        let (_, reads, scans, _) = resolving_counts(
            "bound",
            &[
                ("src/lib.rs", "pub mod types;\npub mod user;\n"),
                ("src/types.rs", "pub fn make() {}\n"),
                (
                    "src/user.rs",
                    &format!(
                        "use crate::types::{{{}}};\npub fn g() {{\n{calls}}}\n",
                        vec!["make"; 200].join(", ")
                    ),
                ),
            ],
        );
        assert!(
            reads <= 4 && scans <= 16 * 200,
            "{reads} reads of the use bindings and {scans} bindings gone through for 200 calls"
        );
    }

    /// Resolving 200 calls of a name one `use` binds 200 times reads where
    /// the name's `use`s come from going through no more than 16 bindings
    /// per binding: each call went through every binding of its name.
    #[test]
    fn resolving_many_calls_of_a_name_bound_many_times_reads_its_roots_a_bounded_number_of_times() {
        let calls = "    make();\n".repeat(200);
        let (_, _, _, scans) = resolving_counts(
            "roots",
            &[
                ("src/lib.rs", "pub mod types;\npub mod user;\n"),
                ("src/types.rs", "pub fn make() {}\n"),
                (
                    "src/user.rs",
                    &format!(
                        "use crate::types::{{{}}};\npub fn g() {{\n{calls}}}\n",
                        vec!["make"; 200].join(", ")
                    ),
                ),
            ],
        );
        assert!(
            scans <= 16 * 200,
            "{scans} bindings gone through for 200 calls"
        );
    }

    /// [`RustLayout::block_at`] finds the block a scan of every block finds: the last
    /// in source order whose braces hold the offset. Every offset of texts
    /// whose braces close, don't close or close too often, with blocks
    /// beside, inside and after others.
    #[test]
    fn block_at_finds_the_block_a_scan_of_every_block_finds() {
        let scan = |blocks: &[ModBlock], offset: usize| {
            let mut found = None;
            for block in blocks {
                if block.open > offset {
                    break;
                }
                if offset < block.close {
                    found = Some(block.open);
                }
            }
            found
        };
        for text in [
            "mod a { mod b { fn f() { } } mod c { } } fn g() { mod d { } }\n",
            "mod a { fn f() { mod b { } } mod c { mod d { mod e { } } }\n",
            "mod a { } } mod b { mod c { } } } mod d { {\n",
            "fn f() { mod a { { mod b { } } } } mod c { mod d { } mod e { } }\n",
            &nested_mods(70, "mod x { } fn f() { }"),
        ] {
            let layout = RustLayout::read(text);
            assert!(!layout.blocks.is_empty(), "{text}");
            for offset in 0..=text.len() {
                assert_eq!(
                    layout.block_at(offset),
                    scan(&layout.blocks, offset),
                    "{text} at {offset}"
                );
            }
        }
    }

    /// Finding the innermost inline module at an offset past a closed chain
    /// of 2,000 inline modules takes a search or two, not a climb through
    /// the chain: 4,000 `mod b;` lines and a `use` of 4,000 names after it
    /// (56 KB) read with no more searches than the text has bytes, and each
    /// is at the top level.
    #[test]
    fn the_module_at_an_offset_past_a_deep_chain_takes_a_search_or_two() {
        let text = format!(
            "{}{}{}use a::{{{}}};\n",
            "pub mod a {".repeat(2_000),
            "}".repeat(2_000),
            "mod b;".repeat(4_000),
            vec!["b"; 4_000].join(", ")
        );
        BLOCK_SEARCHES.with(|searches| searches.set(0));
        let layout = RustLayout::read(&text);
        let row = ModuleRow::of(&text, &[]);
        let searches = BLOCK_SEARCHES.with(std::cell::Cell::get);
        assert!(
            searches <= text.len(),
            "{searches} searches for {} bytes",
            text.len()
        );
        assert_eq!(layout.mod_lines.len(), 4_000);
        assert!(layout.mod_lines.iter().all(|(open, _)| open.is_none()));
        assert_eq!(row.uses.len(), 4_000);
        assert!(row.uses.iter().all(|entry| entry.starts_with("0||a::b|b")));
    }
}
