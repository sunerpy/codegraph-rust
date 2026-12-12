//! Whether a symbol is test code: one answer for the surfaces that tell test
//! callers, implementors or uses apart from production ones. A port of
//! upstream `src/graph/test-code.ts` (#3265, #3343).
//!
//! Three readings, cheapest first:
//!
//! - the file path, by [`is_test_file`], the engine's wide predicate: tests,
//!   and the examples, samples, fixtures and benchmarks of a project's layout;
//! - the qualified name, by [`is_test_scope`]: a nested `Tests` class, a
//!   `tests` scope the extractor names;
//! - for Rust, the source. A `#[cfg(test)] mod tests { … }` lives inside
//!   `src/`, and the extractor mints no node for a module and prefixes no name
//!   declared in one, so only the source shows that a symbol is inside it. The
//!   same holds for the module's out-of-line form, `src/store/tests.rs` behind
//!   a `#[cfg(test)] mod tests;` in `src/store.rs`, which only the parent
//!   shows.
//!
//! The Rust readings parse a file with tree-sitter-rust. A module is a
//! `mod_item`, and its `cfg` an `attribute_item` before it (other attributes
//! and comments may sit between them). A test `cfg` is `#[cfg(test)]`, or
//! `#[cfg(all(…))]` with `test` as one of its conditions; `not(test)` is
//! neither. A symbol is inside a test module when its first line is below the
//! module's `mod` line and not below its closing brace, at any depth of items.
//! A module file is test code when a parent declares it at its top level under
//! a test `cfg` (`name.rs` or `name/mod.rs` by `mod name;` in `dir.rs`,
//! `dir/mod.rs`, `dir/lib.rs` or `dir/main.rs`), or plainly from a file that
//! is itself test code, at most [`MAX_MODULE_DEPTH`] parents up. Only a file
//! name Rust can declare is a module (`odd(name.rs` never is), and
//! `mod r#type;` loads `type.rs`. A `#[path]` declaration and one inside an
//! inline block are not followed.
//!
//! A file is parsed only when the parse could change an answer. The text
//! first shows where an attribute that may be a test `cfg` can start, and
//! nothing the parse finds can be above it: a line up to it is in no test
//! module, and a name not spelled after it is declared under no test `cfg`.
//! A plain declaration counts only when its file is itself test code, which
//! the readings ask before they parse for it.
//!
//! The caller supplies the reader. It hands back a project file's source only
//! when the file may be read: inside the project, and the same as the index
//! holds. A file it does not hand back, or one above [`MAX_PARSE_BYTES`], is
//! judged by its path and qualified name alone, never from other bytes.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use codegraph_core::types::{Language, Node};
use codegraph_extract::lang::spec_for_language;
use regex::Regex;
use tree_sitter::{Node as SyntaxNode, Parser, Tree};

use crate::branch_guards::MAX_PARSE_BYTES;
use crate::dead_code::is_test_scope;
use crate::query::scoring::is_test_file;

/// How many parents up a plain `mod name;` chain is followed (upstream's
/// depth limit).
pub const MAX_MODULE_DEPTH: usize = 4;

/// A test `cfg` attribute, its whitespace removed: `#[cfg(test)]`, or `test`
/// as one condition of `#[cfg(all(…))]`.
static CFG_TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^#\[cfg\((?:test\)|all\((?:.*,)?test[,)])").expect("cfg(test) pattern is valid")
});

/// `node` is test code. `read` hands back a project file's source when it may
/// be read; see the module docs. To judge several nodes, keep one
/// [`TestCode`], which reads and parses each file once.
pub fn is_test_code<S: AsRef<str>>(node: &Node, read: impl FnMut(&str) -> Option<S>) -> bool {
    TestCode::new(read).is_test_code(node)
}

/// `line` (1-based) of a Rust `source` is inside a module declared under a
/// test `cfg`.
pub fn in_cfg_test_module(source: &str, line: i64) -> bool {
    RustFile::new(source).is_some_and(|mut file| file.encloses(line))
}

/// `file_path` (project-relative, `/`-separated) is a Rust module file a
/// parent declares under a test `cfg`, read through `read`.
pub fn in_cfg_test_file<S: AsRef<str>>(
    file_path: &str,
    read: impl FnMut(&str) -> Option<S>,
) -> bool {
    TestCode::new(read).in_cfg_test_file(file_path)
}

/// The test-code reading over one reader: each file is read at most once,
/// and parsed at most once and only when the parse could change an answer
/// (the module docs); each node is judged once, for as long as it is kept.
pub struct TestCode<R, S> {
    read: R,
    files: HashMap<String, Option<RustFile<S>>>,
    verdicts: HashMap<String, bool>,
}

impl<R, S> TestCode<R, S>
where
    R: FnMut(&str) -> Option<S>,
    S: AsRef<str>,
{
    pub fn new(read: R) -> Self {
        Self {
            read,
            files: HashMap::new(),
            verdicts: HashMap::new(),
        }
    }

    /// `node` is test code (the module docs).
    pub fn is_test_code(&mut self, node: &Node) -> bool {
        if let Some(&verdict) = self.verdicts.get(&node.id) {
            return verdict;
        }
        let verdict = self.judge(node);
        self.verdicts.insert(node.id.clone(), verdict);
        verdict
    }

    /// `file_path` is a Rust module file a parent declares under a test
    /// `cfg` (the module docs).
    pub fn in_cfg_test_file(&mut self, file_path: &str) -> bool {
        self.declared_under_cfg_test(&file_path.replace('\\', "/"), 0)
    }

    /// Readies the reading for `nodes`: reads their files, and parses side
    /// by side, on up to [`MAX_PARSE_THREADS`] threads, each file that
    /// [`Self::is_test_code`] would parse for one of them, the parents it
    /// reads for a node outside every test module of its own file included.
    /// The answers stay the same; judging the nodes afterwards parses only
    /// what is left, the parents further up.
    pub fn prepare<'a>(&mut self, nodes: impl IntoIterator<Item = &'a Node>)
    where
        S: Sync,
    {
        let mut wanted: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut want = |path: &str, wanted: &mut Vec<String>| {
            if seen.insert(path.to_string()) {
                wanted.push(path.to_string());
            }
        };
        for node in nodes {
            if self.verdicts.contains_key(&node.id) || !needs_source(node) {
                continue;
            }
            let path = node.file_path.replace('\\', "/");
            let Some(file) = self.file(&path) else {
                continue;
            };
            match file.encloses_unparsed(node.start_line) {
                None => want(&path, &mut wanted),
                Some(true) => {}
                Some(false) => {
                    let Some((name, owners)) = module_owners(&path) else {
                        continue;
                    };
                    for owner in owners {
                        if self.file(&owner).is_some_and(|file| {
                            matches!(file.declaration_unparsed(name), Declaration::NeedsParse)
                        }) {
                            want(&owner, &mut wanted);
                        }
                    }
                }
            }
        }
        let sources: Vec<&str> = wanted
            .iter()
            .filter_map(|path| self.files.get(path)?.as_ref())
            .map(|file| file.source.as_ref())
            .collect();
        debug_assert_eq!(sources.len(), wanted.len());
        let parsed = parse_side_by_side(&sources);
        for (path, modules) in wanted.iter().zip(parsed) {
            if let Some(Some(file)) = self.files.get_mut(path) {
                file.modules = Some(modules);
            }
        }
    }

    fn judge(&mut self, node: &Node) -> bool {
        if is_test_file(&node.file_path) {
            return true;
        }
        if !node.qualified_name.is_empty() && is_test_scope(&node.qualified_name) {
            return true;
        }
        if node.language != Language::Rust {
            return false;
        }
        let path = node.file_path.replace('\\', "/");
        if self
            .file(&path)
            .is_some_and(|file| file.encloses(node.start_line))
        {
            return true;
        }
        self.declared_under_cfg_test(&path, 0)
    }

    fn declared_under_cfg_test(&mut self, file_path: &str, depth: usize) -> bool {
        if depth > MAX_MODULE_DEPTH {
            return false;
        }
        let Some((name, owners)) = module_owners(file_path) else {
            return false;
        };
        for owner in owners {
            let declared = match self.file(&owner) {
                Some(file) => file.declaration(name),
                None => Declaration::Known(None),
            };
            match declared {
                Declaration::Known(Some(Declared::UnderCfgTest)) => return true,
                Declaration::Known(Some(Declared::Plainly)) => {
                    if self.declared_under_cfg_test(&owner, depth + 1) {
                        return true;
                    }
                }
                Declaration::Known(None) | Declaration::NeedsParse => {}
                // Plainly or not at all: either way it counts only when the
                // owner is test code itself, so that is asked first, and the
                // owner parsed only then.
                Declaration::PlainlyAtMost => {
                    if self.declared_under_cfg_test(&owner, depth + 1)
                        && self
                            .file(&owner)
                            .is_some_and(|file| file.parsed_declaration(name).is_some())
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// `path`, read on first use; `None` when the reader does not hand the
    /// file back or it is above [`MAX_PARSE_BYTES`].
    fn file(&mut self, path: &str) -> Option<&mut RustFile<S>> {
        if !self.files.contains_key(path) {
            let found = (self.read)(path).and_then(RustFile::new);
            self.files.insert(path.to_string(), found);
        }
        self.files.get_mut(path).and_then(Option::as_mut)
    }
}

/// `node` is judged by its Rust source: neither its path nor its qualified
/// name settles it.
fn needs_source(node: &Node) -> bool {
    node.language == Language::Rust
        && !is_test_file(&node.file_path)
        && (node.qualified_name.is_empty() || !is_test_scope(&node.qualified_name))
}

/// The module name a Rust file `file_path` (`/`-separated) is declared by,
/// and the files that may declare it: `name.rs` or `name/mod.rs` in `dir`,
/// by `dir.rs`, `dir/mod.rs`, `dir/lib.rs` or `dir/main.rs`. `None` for a
/// crate root, a name Rust cannot declare, or a file at the top.
fn module_owners(file_path: &str) -> Option<(&str, [String; 4])> {
    let mut parts: Vec<&str> = file_path.split('/').collect();
    let base = parts.pop().unwrap_or_default();
    if !base.ends_with(".rs") || base == "lib.rs" || base == "main.rs" {
        return None;
    }
    let name = if base == "mod.rs" {
        parts.pop().unwrap_or_default()
    } else {
        &base[..base.len() - ".rs".len()]
    };
    if !is_identifier(name) || parts.is_empty() {
        return None;
    }
    let dir = parts.join("/");
    Some((
        name,
        [
            format!("{dir}.rs"),
            format!("{dir}/mod.rs"),
            format!("{dir}/lib.rs"),
            format!("{dir}/main.rs"),
        ],
    ))
}

/// How many threads [`TestCode::prepare`] parses on, the calling one
/// included.
const MAX_PARSE_THREADS: usize = 4;

/// The modules of each source, parsed on up to [`MAX_PARSE_THREADS`]
/// threads, the largest first; in order. A thread that cannot be started
/// leaves its share to the others and the calling thread.
fn parse_side_by_side(sources: &[&str]) -> Vec<Option<RustModules>> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_PARSE_THREADS)
        .min(sources.len());
    if threads <= 1 {
        return sources
            .iter()
            .map(|source| RustModules::of(source))
            .collect();
    }
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(sources[i].len()));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            done.push((i, RustModules::of(sources[i])));
        }
        done
    };
    let mut parsed: Vec<Option<RustModules>> = sources.iter().map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut done = work();
        for worker in workers {
            match worker.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        for (i, modules) in done {
            parsed[i] = modules;
        }
    });
    parsed
}

/// One Rust file a reading has read: its source, where a test `cfg` may
/// first start in it, and its modules once an answer needed the parse.
struct RustFile<S> {
    source: S,
    /// [`first_test_cfg`]; `None` when no attribute can be a test `cfg`.
    test_cfg: Option<TestCfgStart>,
    /// Parsed on first need; the inner `None` when the source does not
    /// parse.
    modules: Option<Option<RustModules>>,
}

/// Where the first attribute that may be a test `cfg` starts: the byte
/// offset of its `#`, and its 1-based line as tree-sitter counts lines (one
/// per `\n`).
#[derive(Debug, Clone, Copy)]
struct TestCfgStart {
    offset: usize,
    line: i64,
}

/// What a file says of a top-level `mod name;`.
#[derive(Debug, Clone, Copy)]
enum Declaration {
    Known(Option<Declared>),
    /// A test `cfg` may come before the name; only the parse tells.
    NeedsParse,
    /// No test `cfg` can come before the name, so no declaration of it is
    /// under one; the parse tells whether there is a plain one.
    PlainlyAtMost,
}

impl<S: AsRef<str>> RustFile<S> {
    /// `None` above [`MAX_PARSE_BYTES`], a file judged by its path alone.
    fn new(source: S) -> Option<Self> {
        if source.as_ref().len() > MAX_PARSE_BYTES {
            return None;
        }
        let test_cfg = first_test_cfg(source.as_ref());
        Some(Self {
            source,
            test_cfg,
            modules: None,
        })
    }

    /// `line` (1-based) is inside a module declared under a test `cfg`.
    fn encloses(&mut self, line: i64) -> bool {
        match self.encloses_unparsed(line) {
            Some(inside) => inside,
            None => self.modules().is_some_and(|modules| modules.encloses(line)),
        }
    }

    /// [`Self::encloses`] when it needs no parse. A line inside a test
    /// module is below the module's `mod` line, which is not above its
    /// `cfg`, so a line up to the first test `cfg` is in none.
    fn encloses_unparsed(&self, line: i64) -> Option<bool> {
        if !self.test_cfg.is_some_and(|cfg| line > cfg.line) {
            return Some(false);
        }
        let modules = self.modules.as_ref()?;
        Some(
            modules
                .as_ref()
                .is_some_and(|modules| modules.encloses(line)),
        )
    }

    /// How the file declares `name` at its top level.
    fn declaration(&mut self, name: &str) -> Declaration {
        match self.declaration_unparsed(name) {
            Declaration::NeedsParse => Declaration::Known(self.parsed_declaration(name)),
            known => known,
        }
    }

    /// [`Self::declaration`] as far as the text settles it. A declaration
    /// spells the name (`mod name;`, `mod r#name;`) after `mod`, and after
    /// its `cfg` when it has one.
    fn declaration_unparsed(&self, name: &str) -> Declaration {
        if let Some(modules) = &self.modules {
            return Declaration::Known(
                modules
                    .as_ref()
                    .and_then(|modules| modules.declared.get(name).copied()),
            );
        }
        let text = self.source.as_ref();
        if !text.contains("mod") || !text.contains(name) {
            return Declaration::Known(None);
        }
        match self.test_cfg {
            Some(cfg) if text[cfg.offset..].contains(name) => Declaration::NeedsParse,
            _ => Declaration::PlainlyAtMost,
        }
    }

    /// How the parse says the file declares `name` at its top level.
    fn parsed_declaration(&mut self, name: &str) -> Option<Declared> {
        self.modules()
            .and_then(|modules| modules.declared.get(name).copied())
    }

    /// The modules, parsed on first use.
    fn modules(&mut self) -> Option<&RustModules> {
        let source = &self.source;
        self.modules
            .get_or_insert_with(|| RustModules::of(source.as_ref()))
            .as_ref()
    }
}

/// Where the first attribute of `source` that may be a test `cfg` starts.
/// [`CFG_TEST`] reads an attribute's text with its whitespace removed, so it
/// matches only text that then begins `#[cfg(test)` or `#[cfg(all(`; a `#`
/// whose following text, its whitespace removed the same way, begins
/// `[cfg(test)` or `[cfg(all(` is where one may start. `None` when no `#`
/// is.
fn first_test_cfg(source: &str) -> Option<TestCfgStart> {
    let offset = source.match_indices('#').map(|(at, _)| at).find(|&at| {
        ["[cfg(test)", "[cfg(all("].iter().any(|prefix| {
            let mut rest = source[at + 1..].chars().filter(|c| !c.is_whitespace());
            prefix.chars().all(|want| rest.next() == Some(want))
        })
    })?;
    let newlines = source.as_bytes()[..offset]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    Some(TestCfgStart {
        offset,
        line: newlines as i64 + 1,
    })
}

/// `^[A-Za-z_][A-Za-z0-9_]*$`: a name a `mod` declaration can carry.
fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// How a file declares an out-of-line module at its top level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Declared {
    UnderCfgTest,
    Plainly,
}

/// What one Rust file says about its modules.
#[derive(Debug, Default)]
struct RustModules {
    /// `(mod line, closing-brace line)`, 1-based, of each inline module under
    /// a test `cfg`.
    test_blocks: Vec<(i64, i64)>,
    /// The out-of-line modules declared at the top level, by name; under a
    /// test `cfg` when any declaration of the name is.
    declared: HashMap<String, Declared>,
}

impl RustModules {
    /// The modules of `source`; `None` when it is above [`MAX_PARSE_BYTES`]
    /// or does not parse.
    fn of(source: &str) -> Option<Self> {
        if source.len() > MAX_PARSE_BYTES {
            return None;
        }
        let mut modules = Self::default();
        // No `mod` anywhere: no module to read, and no parse.
        if !source.contains("mod") {
            return Some(modules);
        }
        let tree = parse(source)?;
        let root = tree.root_node();
        let mut cursor = root.walk();
        // Items only: the file's own, and those of each inline module.
        let mut lists: Vec<SyntaxNode<'_>> = vec![root];
        while let Some(list) = lists.pop() {
            let items: Vec<SyntaxNode<'_>> = list.named_children(&mut cursor).collect();
            for item in items {
                if item.kind() != "mod_item" {
                    continue;
                }
                if let Some(body) = item.child_by_field_name("body") {
                    if closes_with(body, "}") && attributes_of(item, source).cfg_test {
                        modules.test_blocks.push((
                            item.start_position().row as i64 + 1,
                            item.end_position().row as i64 + 1,
                        ));
                    }
                    lists.push(body);
                } else if list.kind() == "source_file" && closes_with(item, ";") {
                    modules.record_declaration(item, source);
                }
            }
        }
        Some(modules)
    }

    fn record_declaration(&mut self, item: SyntaxNode<'_>, source: &str) {
        let attributes = attributes_of(item, source);
        // `#[path = "…"]` loads another file than `name.rs`.
        if attributes.path {
            return;
        }
        let Some(name) = item.child_by_field_name("name") else {
            return;
        };
        let name = &source[name.byte_range()];
        let name = name.strip_prefix("r#").unwrap_or(name);
        let declared = self
            .declared
            .entry(name.to_string())
            .or_insert(Declared::Plainly);
        if attributes.cfg_test {
            *declared = Declared::UnderCfgTest;
        }
    }

    fn encloses(&self, line: i64) -> bool {
        self.test_blocks
            .iter()
            .any(|&(first, last)| line > first && line <= last)
    }
}

fn parse(source: &str) -> Option<Tree> {
    let spec = spec_for_language(Language::Rust)?;
    let mut parser = Parser::new();
    parser
        .set_language(&spec.tree_sitter_language_for_source(source))
        .ok()?;
    parser.parse(source, None)
}

/// `node`'s last child is a real `token` (not one the parser made up to
/// recover), so its extent is where it truly ends.
fn closes_with(node: SyntaxNode<'_>, token: &str) -> bool {
    node.child(node.child_count().saturating_sub(1))
        .is_some_and(|last| last.kind() == token && !last.is_missing())
}

#[derive(Debug, Default, Clone, Copy)]
struct Attributes {
    cfg_test: bool,
    path: bool,
}

/// The attributes written right before `item`, comments between them
/// skipped.
fn attributes_of(item: SyntaxNode<'_>, source: &str) -> Attributes {
    let mut found = Attributes::default();
    let mut sibling = item.prev_sibling();
    while let Some(node) = sibling {
        match node.kind() {
            "attribute_item" => {
                let text: String = source[node.byte_range()]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                found.cfg_test |= CFG_TEST.is_match(&text);
                found.path |= text.starts_with("#[path=");
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        sibling = node.prev_sibling();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn reader<'a>(files: &'a [(&'a str, &'a str)]) -> impl FnMut(&str) -> Option<&'a str> + 'a {
        move |path| {
            files
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, source)| *source)
        }
    }

    fn rust_node(file_path: &str, start_line: i64) -> Node {
        Node {
            id: format!("function:{file_path}:{start_line}"),
            kind: codegraph_core::types::NodeKind::Function,
            name: "f".to_string(),
            qualified_name: "f".to_string(),
            file_path: file_path.to_string(),
            language: Language::Rust,
            start_line,
            end_line: start_line,
            start_column: 0,
            end_column: 0,
            docstring: None,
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

    // Upstream `rust-cfg-test-file.test.ts`.

    #[test]
    fn reads_the_parent_of_name_rs_and_name_mod_rs_alike() {
        let files = [(
            "src/store.rs",
            "pub fn a() {}\n\n#[cfg(test)]\nmod tests;\n",
        )];
        assert!(in_cfg_test_file("src/store/tests.rs", reader(&files)));
        assert!(in_cfg_test_file("src/store/tests/mod.rs", reader(&files)));
    }

    #[test]
    fn reads_a_mod_rs_or_crate_root_parent() {
        let mod_rs = [(
            "src/store/mod.rs",
            "#[cfg(test)]\n#[allow(unused)]\npub(crate) mod tests;\n",
        )];
        assert!(in_cfg_test_file("src/store/tests.rs", reader(&mod_rs)));
        let lib_rs = [(
            "src/lib.rs",
            "#[cfg(all(test, feature = \"x\"))]\nmod tests;\n",
        )];
        assert!(in_cfg_test_file("src/tests.rs", reader(&lib_rs)));
    }

    #[test]
    fn follows_a_plain_module_down_from_a_test_module_file() {
        let files = [
            ("src/store.rs", "#[cfg(test)]\nmod tests;\n"),
            ("src/store/tests/mod.rs", "mod fixtures;\n"),
        ];
        assert!(in_cfg_test_file(
            "src/store/tests/fixtures.rs",
            reader(&files)
        ));
    }

    #[test]
    fn is_not_fooled_by_a_plain_a_not_test_or_a_nested_declaration() {
        let plain = [("src/store.rs", "mod tests;\n")];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&plain)));
        let not_test = [("src/store.rs", "#[cfg(not(test))]\nmod real;\n")];
        assert!(!in_cfg_test_file("src/store/real.rs", reader(&not_test)));
        let nested = [(
            "src/store.rs",
            "mod inner {\n    #[cfg(test)]\n    mod tests;\n}\n",
        )];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&nested)));
        let other = [("src/store.rs", "#[cfg(test)]\nmod tests;\nmod other;\n")];
        assert!(!in_cfg_test_file("src/store/other.rs", reader(&other)));
        assert!(!in_cfg_test_file("src/lib.rs", reader(&[])));
    }

    // Upstream `rust-test-file-names.test.ts`.

    #[test]
    fn a_file_named_like_no_identifier_is_no_module() {
        for odd in [
            "src/store/odd(name.rs",
            "src/store/x).rs",
            "src/store/[x.rs",
            "src/store/+x.rs",
            "src/store/a.b.rs",
            "src/store/my-mod/mod.rs",
        ] {
            // No parent is even read for it.
            let reads = RefCell::new(0);
            let read = |_: &str| {
                *reads.borrow_mut() += 1;
                Some("#[cfg(test)]\nmod tests;\n")
            };
            assert!(!in_cfg_test_file(odd, read), "{odd}");
            assert_eq!(reads.into_inner(), 0, "{odd}");
        }
    }

    #[test]
    fn reads_a_raw_identifier_declaration() {
        let files = [("src/store.rs", "#[cfg(test)]\nmod r#type;\n")];
        assert!(in_cfg_test_file("src/store/type.rs", reader(&files)));
    }

    // The rest of the rules.

    #[test]
    fn follows_four_plain_parents_and_no_fifth() {
        let four = [
            ("src/m.rs", "#[cfg(test)]\nmod t;\n"),
            ("src/m/t.rs", "mod a;\n"),
            ("src/m/t/a.rs", "mod b;\n"),
            ("src/m/t/a/b.rs", "mod c;\n"),
            ("src/m/t/a/b/c.rs", "mod x;\n"),
        ];
        assert!(in_cfg_test_file("src/m/t/a/b/c/x.rs", reader(&four)));
        let five = [
            ("src/m.rs", "#[cfg(test)]\nmod t;\n"),
            ("src/m/t.rs", "mod a;\n"),
            ("src/m/t/a.rs", "mod b;\n"),
            ("src/m/t/a/b.rs", "mod c;\n"),
            ("src/m/t/a/b/c.rs", "mod d;\n"),
            ("src/m/t/a/b/c/d.rs", "mod x;\n"),
        ];
        assert!(in_cfg_test_file("src/m/t/a/b/c/d.rs", reader(&five)));
        assert!(!in_cfg_test_file("src/m/t/a/b/c/d/x.rs", reader(&five)));
    }

    #[test]
    fn a_path_declaration_is_not_followed() {
        let files = [(
            "src/store.rs",
            "#[cfg(test)]\n#[path = \"other.rs\"]\nmod tests;\n",
        )];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&files)));
    }

    #[test]
    fn a_line_inside_an_inline_test_module_is_test_code() {
        let source = concat!(
            "pub fn a() {}\n",                                 // 1
            "#[cfg(test)]\n",                                  // 2
            "#[allow(unused)]\n",                              // 3
            "// helpers below\n",                              // 4
            "mod tests {\n",                                   // 5
            "    fn b() {}\n",                                 // 6
            "    mod deeper {\n",                              // 7
            "        fn c() {}\n",                             // 8
            "    }\n",                                         // 9
            "}\n",                                             // 10
            "pub fn d() {}\n",                                 // 11
            "#[cfg(all(feature = \"x\", test))] mod more {\n", // 12
            "    fn e() {}\n",                                 // 13
            "}\n",                                             // 14
            "mod outer {\n",                                   // 15
            "    #[cfg(test)]\n",                              // 16
            "    mod inner {\n",                               // 17
            "        fn f() {}\n",                             // 18
            "    }\n",                                         // 19
            "}\n",                                             // 20
        );
        for (line, inside) in [
            (1, false),
            (5, false),
            (6, true),
            (8, true),
            (10, true),
            (11, false),
            (13, true),
            (15, false),
            (18, true),
            (20, false),
        ] {
            assert_eq!(in_cfg_test_module(source, line), inside, "line {line}");
        }
    }

    /// colby's `inCfgTestModule()` cases in `cli-implementations.test.ts`
    /// (#2839): a module's end past a brace in a character, a raw string or
    /// a block comment, and `test` inside `cfg(all(…))` but not negated.
    #[test]
    fn reads_the_test_modules_of_colbys_implementations_cases() {
        let source = concat!(
            "pub struct A;\n",                      // 1
            "#[cfg(test)]\n",                       // 2
            "#[allow(dead_code)]\n",                // 3
            "mod tests {\n",                        // 4
            "    struct Mock { x: u8 }\n",          // 5
            "    fn braces() { let _ = \"{\"; }\n", // 6
            "}\n",                                  // 7
            "pub struct B;\n",                      // 8
            "#[cfg(not(test))]\n",                  // 9
            "mod real { pub struct C; }\n",         // 10
        );
        for (line, inside) in [(1, false), (5, true), (6, true), (8, false), (10, false)] {
            assert_eq!(in_cfg_test_module(source, line), inside, "line {line}");
        }

        let tricky = concat!(
            "#[cfg(test)]\n",                    // 1
            "mod tests {\n",                     // 2
            "    const OPEN: char = '{';\n",     // 3
            "    const RAW: &str = r#\"{\"#;\n", // 4
            "    /* { */\n",                     // 5
            "    struct Mock;\n",                // 6
            "}\n",                               // 7
            "pub struct After;\n",               // 8
        );
        assert!(in_cfg_test_module(tricky, 6));
        assert!(!in_cfg_test_module(tricky, 8));

        let gated = concat!(
            "#[cfg(all(test, not(loom)))]\n",          // 1
            "mod tests {\n",                           // 2
            "    struct Mock;\n",                      // 3
            "}\n",                                     // 4
            "#[cfg(all(feature = \"sync\", test))]\n", // 5
            "mod sync_tests {\n",                      // 6
            "    struct SyncMock;\n",                  // 7
            "}\n",                                     // 8
            "#[cfg(all(unix, not(test)))]\n",          // 9
            "mod real {\n",                            // 10
            "    struct Real;\n",                      // 11
            "}\n",                                     // 12
        );
        for (line, inside) in [(3, true), (7, true), (11, false)] {
            assert_eq!(in_cfg_test_module(gated, line), inside, "line {line}");
        }
    }

    #[test]
    fn a_not_test_module_or_a_test_function_is_no_test_module() {
        let source = concat!(
            "#[cfg(not(test))]\n",
            "mod real {\n",
            "    fn a() {}\n",
            "}\n",
            "#[cfg(test)]\n",
            "fn helper() {\n",
            "    let x = 1;\n",
            "}\n",
            "#[cfg(any(test, feature = \"x\"))]\n",
            "mod either {\n",
            "    fn b() {}\n",
            "}\n",
        );
        for line in 1..=12 {
            assert!(!in_cfg_test_module(source, line), "line {line}");
        }
    }

    #[test]
    fn a_module_whose_braces_do_not_close_is_no_test_module() {
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {}\n";
        assert!(!in_cfg_test_module(source, 3));
    }

    #[test]
    fn a_source_above_the_parse_limit_is_judged_by_path() {
        let mut source = String::from("#[cfg(test)]\nmod tests {\n    fn a() {}\n}\n");
        assert!(in_cfg_test_module(&source, 3));
        source.push_str(&"// pad\n".repeat(MAX_PARSE_BYTES / 7 + 1));
        assert!(source.len() > MAX_PARSE_BYTES);
        assert!(!in_cfg_test_module(&source, 3));
        let mut parent = String::from("#[cfg(test)]\nmod tests;\n");
        parent.push_str(&"// pad\n".repeat(MAX_PARSE_BYTES / 7 + 1));
        let files = [("src/store.rs", parent.as_str())];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&files)));
    }

    #[test]
    fn is_test_code_reads_the_path_the_qualified_name_and_the_rust_source() {
        let mut example = rust_node("examples/demo/src/main.rs", 1);
        assert!(is_test_code(&example, reader(&[])));
        example.file_path = "src/main.rs".to_string();
        example.qualified_name = "Widget::tests::helper".to_string();
        assert!(is_test_code(&example, reader(&[])));

        let files = [
            (
                "src/store.rs",
                "pub fn a() {}\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod inline {\n    fn b() {}\n}\n",
            ),
            ("src/store/tests.rs", "fn c() {}\n"),
        ];
        assert!(!is_test_code(&rust_node("src/store.rs", 1), reader(&files)));
        assert!(is_test_code(&rust_node("src/store.rs", 6), reader(&files)));
        assert!(is_test_code(
            &rust_node("src/store/tests.rs", 1),
            reader(&files)
        ));
        // Unread files are judged by path alone.
        assert!(!is_test_code(&rust_node("src/store.rs", 6), reader(&[])));
        assert!(!is_test_code(
            &rust_node("src/store/tests.rs", 1),
            reader(&[])
        ));
        // Only Rust reads its source.
        let mut python = rust_node("src/store.rs", 6);
        python.language = Language::Python;
        assert!(!is_test_code(&python, reader(&files)));
    }

    #[test]
    fn one_reading_reads_and_parses_each_file_once() {
        let files = [
            (
                "src/store.rs",
                "pub fn a() {}\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod inline {\n    fn b() {}\n    fn c() {}\n}\n",
            ),
            ("src/store/tests.rs", "fn d() {}\nfn e() {}\n"),
        ];
        let reads = RefCell::new(Vec::<String>::new());
        let mut tests = TestCode::new(|path: &str| {
            reads.borrow_mut().push(path.to_string());
            reader(&files)(path)
        });
        for (path, line, test) in [
            ("src/store.rs", 1, false),
            ("src/store.rs", 6, true),
            ("src/store.rs", 7, true),
            ("src/store/tests.rs", 1, true),
            ("src/store/tests.rs", 2, true),
        ] {
            assert_eq!(
                tests.is_test_code(&rust_node(path, line)),
                test,
                "{path}:{line}"
            );
        }
        let mut reads = reads.into_inner();
        let all = reads.len();
        reads.sort();
        reads.dedup();
        assert_eq!(all, reads.len(), "a file read twice: {reads:?}");
    }

    // Readings that a cheaper look at the text, before any parse, must keep.
    // Each source holds one test `cfg` only, so an earlier one cannot let
    // the parse happen anyway.

    /// `line` of `source` judged inside a test module, both alone and as a
    /// node of the file through the shared reading.
    fn inside(source: &str, line: i64) -> bool {
        let alone = in_cfg_test_module(source, line);
        let files = [("src/a.rs", source)];
        let read = is_test_code(&rust_node("src/a.rs", line), reader(&files));
        assert_eq!(alone, read, "line {line} of {source:?}");
        alone
    }

    #[test]
    fn a_test_cfg_on_its_module_line_over_several_lines_or_spaced_out_is_read() {
        for (source, line) in [
            // On the module's line.
            ("pub fn a() {}\n#[cfg(test)] mod t {\n    fn b() {}\n}\n", 3),
            // Over several lines, inside `all(…)` or alone.
            (
                "pub fn a() {}\n#[cfg(all(\n    feature = \"x\",\n    test,\n))]\nmod t {\n    fn b() {}\n}\n",
                7,
            ),
            ("#[cfg(\n    test\n)]\nmod t {\n    fn b() {}\n}\n", 5),
            // Whitespace inside the attribute.
            ("#[cfg( test )]\nmod t {\n    fn b() {}\n}\n", 3),
            (
                "# [ cfg ( all ( unix , test ) ) ]\nmod t {\n    fn b() {}\n}\n",
                3,
            ),
            ("#[cfg(\u{a0}test)]\nmod t {\n    fn b() {}\n}\n", 3),
            ("#[cfg(test)]\r\nmod t {\r\n    fn b() {}\r\n}\r\n", 3),
        ] {
            assert!(inside(source, line), "line {line} of {source:?}");
        }
    }

    #[test]
    fn a_line_up_to_a_test_modules_line_is_outside_and_the_next_inside() {
        let source = concat!(
            "fn a() {\n",      // 1
            "}\n",             // 2: right before the attribute
            "#[cfg(test)]\n",  // 3
            "mod t {\n",       // 4
            "    fn b() {}\n", // 5
            "}\n",             // 6
            "#[cfg(test)]\n",  // 7
            "mod u {\n",       // 8
            "    fn c() {}\n", // 9
            "}\n",             // 10
            "fn d() {}\n",     // 11
        );
        for (line, test) in [
            (1, false),
            (2, false),
            (3, false),
            (4, false),
            (5, true),
            (6, true),
            (7, false),
            (8, false),
            (9, true),
            (11, false),
        ] {
            assert_eq!(inside(source, line), test, "line {line}");
        }
    }

    #[test]
    fn a_parent_declares_a_test_module_however_its_cfg_is_written() {
        for parent in [
            "#[cfg(test)] mod tests;\n",
            "#[cfg(test)]\n#[allow(dead_code)]\n// helpers\n#[rustfmt::skip]\npub(crate) mod tests;\n",
            "pub fn a() {}\n#[cfg(all(\n    unix,\n    test\n))]\nmod tests;\n",
            "#[cfg( test )]\nmod tests;\n",
            "#[cfg(test)]\nmod r#tests;\n",
        ] {
            let files = [("src/store.rs", parent)];
            assert!(
                in_cfg_test_file("src/store/tests.rs", reader(&files)),
                "{parent:?}"
            );
            assert!(
                is_test_code(&rust_node("src/store/tests.rs", 1), reader(&files)),
                "{parent:?}"
            );
        }
        // Only a declaration after the test `cfg` is under it.
        let files = [("src/store.rs", "mod early;\n#[cfg(test)]\nmod late;\n")];
        assert!(!in_cfg_test_file("src/store/early.rs", reader(&files)));
        assert!(in_cfg_test_file("src/store/late.rs", reader(&files)));
    }

    #[test]
    fn a_plain_declaration_in_a_file_with_no_cfg_leads_down_from_a_test_module() {
        for (middle, child) in [
            ("src/store/tests.rs", "src/store/tests/type.rs"),
            ("src/store/tests/mod.rs", "src/store/tests/type/mod.rs"),
        ] {
            let files = [
                ("src/store.rs", "#[cfg(test)]\nmod tests;\n"),
                (middle, "use super::*;\n\npub mod r#type;\n"),
            ];
            assert!(in_cfg_test_file(child, reader(&files)), "{child}");
            assert!(
                is_test_code(&rust_node(child, 1), reader(&files)),
                "{child}"
            );
        }
        // The name in a comment or an inline block declares nothing.
        let files = [
            ("src/store.rs", "#[cfg(test)]\nmod tests;\n"),
            (
                "src/store/tests.rs",
                "// mod helper;\nmod inner {\n    mod helper;\n}\n",
            ),
        ];
        assert!(!in_cfg_test_file(
            "src/store/tests/helper.rs",
            reader(&files)
        ));
    }

    #[test]
    fn a_caller_judged_by_its_path_or_qualified_name_reads_no_source() {
        let reads = RefCell::new(0);
        let read = |_: &str| {
            *reads.borrow_mut() += 1;
            Some("#[cfg(test)]\nmod tests {\n    fn f() {}\n}\n")
        };
        let mut tests = TestCode::new(read);
        let example = rust_node("examples/demo/src/main.rs", 3);
        assert!(tests.is_test_code(&example));
        let mut scoped = rust_node("src/store.rs", 3);
        scoped.qualified_name = "store::tests::f".to_string();
        assert!(tests.is_test_code(&scoped));
        drop(tests);
        assert_eq!(reads.into_inner(), 0);
    }

    // Which judgments parse (whether a file's modules were parsed).

    fn parsed<R, S>(tests: &TestCode<R, S>, path: &str) -> bool {
        tests.files[path]
            .as_ref()
            .is_some_and(|file| file.modules.is_some())
    }

    #[test]
    fn a_line_up_to_the_first_test_cfg_is_judged_without_a_parse() {
        let source = "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\n";
        let mut file = RustFile::new(source).expect("small source");
        assert!(!file.encloses(1));
        assert!(!file.encloses(2));
        assert!(
            file.modules.is_none(),
            "parsed for a line above its test cfg"
        );
        assert!(file.encloses(4));
        assert!(file.modules.is_some());
        let mut plain =
            RustFile::new("#[cfg(unix)]\nmod m {\n    fn b() {}\n}\n").expect("small source");
        assert!(!plain.encloses(3));
        assert!(plain.modules.is_none(), "parsed a file with no test cfg");
    }

    #[test]
    fn a_parent_is_parsed_only_when_a_test_cfg_could_cover_the_declaration() {
        // The name only before the test cfg, under a crate root: no parse.
        let files = [
            ("src/lib.rs", "pub mod store;\n#[cfg(test)]\nmod tests;\n"),
            ("src/store.rs", "pub fn a() {}\n"),
        ];
        let mut tests = TestCode::new(reader(&files));
        assert!(!tests.is_test_code(&rust_node("src/store.rs", 1)));
        assert!(!parsed(&tests, "src/lib.rs"));
        // The name after a test cfg: parsed.
        let files = [
            ("src/lib.rs", "#[cfg(test)]\nmod tests;\npub mod store;\n"),
            ("src/store.rs", "pub fn a() {}\n"),
        ];
        let mut tests = TestCode::new(reader(&files));
        assert!(!tests.is_test_code(&rust_node("src/store.rs", 1)));
        assert!(parsed(&tests, "src/lib.rs"));
        // A plain declaration in a file with no cfg is parsed only when that
        // file is test code itself.
        for (store, test) in [
            ("#[cfg(test)]\nmod checks;\n", true),
            ("mod checks;\n", false),
        ] {
            let files = [
                ("src/store.rs", store),
                ("src/store/checks.rs", "mod helper;\n"),
                ("src/store/checks/helper.rs", "fn h() {}\n"),
            ];
            let mut tests = TestCode::new(reader(&files));
            assert_eq!(
                tests.is_test_code(&rust_node("src/store/checks/helper.rs", 1)),
                test,
                "{store:?}"
            );
            assert_eq!(parsed(&tests, "src/store/checks.rs"), test, "{store:?}");
        }
    }

    #[test]
    fn prepare_parses_what_the_judgments_need_and_changes_no_answer() {
        let files = [
            (
                "src/a.rs",
                "pub fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\n",
            ),
            (
                "src/b.rs",
                "pub fn c() {}\n#[cfg(test)]\nmod tests {\n    fn d() {}\n}\n",
            ),
            ("src/c.rs", "fn e() {}\n"),
            (
                "src/lib.rs",
                "mod a;\nmod b;\n#[cfg(all(test, unix))]\nmod c;\n",
            ),
        ];
        let nodes = [
            rust_node("src/a.rs", 4),
            rust_node("src/b.rs", 1),
            rust_node("src/c.rs", 1),
            rust_node("examples/x.rs", 1),
        ];
        let mut plain = TestCode::new(reader(&files));
        let answers: Vec<bool> = nodes.iter().map(|n| plain.is_test_code(n)).collect();
        assert_eq!(answers, [true, false, true, true]);
        let reads = RefCell::new(0);
        let mut prepared = TestCode::new(|path: &str| {
            *reads.borrow_mut() += 1;
            reader(&files)(path)
        });
        prepared.prepare(&nodes);
        // `a.rs` for its line in a test module, and `lib.rs` for `c.rs`,
        // whose name follows a test cfg there; `b.rs` and `c.rs` need no
        // parse, and `lib.rs` none for `b.rs`.
        assert!(parsed(&prepared, "src/a.rs"));
        assert!(!parsed(&prepared, "src/b.rs"));
        assert!(!parsed(&prepared, "src/c.rs"));
        assert!(parsed(&prepared, "src/lib.rs"));
        let read_by_prepare = *reads.borrow();
        let again: Vec<bool> = nodes.iter().map(|n| prepared.is_test_code(n)).collect();
        assert_eq!(answers, again);
        assert_eq!(*reads.borrow(), read_by_prepare, "a file read twice");
    }

    #[test]
    fn sources_parsed_side_by_side_come_back_in_their_order() {
        let sources: Vec<String> = (0..9)
            .map(|i| {
                format!(
                    "{}#[cfg(test)]\nmod t{i} {{\n    fn f() {{}}\n}}\n",
                    "\n".repeat(i)
                )
            })
            .collect();
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        for (i, modules) in parse_side_by_side(&sources).iter().enumerate() {
            let first = i as i64 + 2;
            assert_eq!(
                modules.as_ref().map(|m| m.test_blocks.clone()),
                Some(vec![(first, first + 2)]),
                "source {i}"
            );
        }
        assert!(parse_side_by_side(&[]).is_empty());
    }

    /// This module is production code, so the engine's test predicates must
    /// not read its file as a test. A file they match is ranked down and left
    /// out of explore, and the resolver's test-suite rule, which needs
    /// `is_test_path`, drops a production file's references into it, so
    /// `callers TestCode` would find none.
    #[test]
    fn this_module_file_is_no_test_to_the_engine() {
        let own = file!().replace('\\', "/");
        assert!(own.ends_with(".rs"), "{own}");
        assert!(!is_test_file(&own), "scoring::is_test_file({own})");
        assert!(
            !codegraph_core::file_class::is_test_path(&own),
            "file_class::is_test_path({own})"
        );
    }
}
