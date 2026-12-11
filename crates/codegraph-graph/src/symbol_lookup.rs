//! How a typed symbol name resolves to nodes — a port of upstream
//! `src/graph/symbol-lookup.ts` (`matchesSymbol`, `lastQualifierPart`,
//! `qualifiedSymbolMatches`), `src/graph/go-package.ts` and the node half of
//! `findAllSymbols` (`src/graph/named-symbol-flow.ts`), `v1.6.4`.
//!
//! Bare names are exact-name lookups (#1473: a mistyped name must not silently
//! resolve to the top fuzzy hit). Qualified names go through full-text search,
//! then the exact-name index of their last part, and are kept only when
//! [`matches_symbol`] accepts them: the written scope must end the qualified
//! name on a scope boundary; for languages whose hierarchy lives in the path
//! (Rust, Lua and Luau modules, Python and Go packages) the path may name the
//! module; and last, a package may lead the scope inside it
//! (`gin.Context.Next`). As written, a node whose qualified name is the
//! whole query is named too, though its name is not the query's last part
//! (a route `examples/auth/index.js::GET:/login`). A name holding a lone
//! colon is matched as written first (an Objective-C selector
//! `initWithFrame:style:`); when that names nothing, each lone colon reads
//! as `::` in every language (`my_server:start/0`, `Account:deposit`,
//! `pkg.mod:main`). A Go package
//! qualifier also matches the package the file's `package` clause declares
//! ([`GoPackages`]), which the caller reads only from a file it has proven
//! inside the project and unchanged since it was indexed.
//!
//! The MCP tools, the CLI's `callers`, `callees` and `impact`, explore and the
//! viewer's flow search all resolve a written name through this module.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use codegraph_core::file_class::is_generated_file;
use codegraph_core::types::{Language, Node, NodeKind};
use codegraph_store::Store;
use regex::Regex;

use crate::query::{SearchOptions, search_nodes};

/// Rust path prefixes that name no directory (`crate::x`, `super::y`).
pub const RUST_PATH_PREFIXES: &[&str] = &["crate", "super", "self"];

/// How much of a Go file its `package` clause is looked for in: enough to get
/// past a licence header and build constraints (upstream `HEAD_BYTES`).
pub const GO_PACKAGE_HEAD_BYTES: usize = 8192;

/// Does this query carry any scope qualifier at all?
pub fn is_qualified_symbol(symbol: &str) -> bool {
    symbol.contains(['.', '/']) || symbol.contains("::")
}

/// `fn/3` → `("fn", "3")`: Erlang's written arity, one to three digits.
fn split_arity(symbol: &str) -> Option<(&str, &str)> {
    let (base, arity) = symbol.rsplit_once('/')?;
    if base.is_empty()
        || !(1..=3).contains(&arity.len())
        || !arity.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((base, arity))
}

fn scope_parts(symbol: &str) -> Vec<&str> {
    symbol
        .split("::")
        .flat_map(|part| part.split(['.', '/']))
        .filter(|p| !p.is_empty())
        .collect()
}

/// Does `symbol` hold a colon that is not half of a `::`? Such a name is
/// looked up as written and then with its lone colons read as `::`
/// ([`spellings`]): an Erlang `module:function`, a Lua `Class:method`, a
/// Python entry point `pkg.mod:attr`.
pub fn has_lone_colon(symbol: &str) -> bool {
    colon_scope(symbol).is_some()
}

/// `symbol` with every colon that is not half of a `::` rewritten to `::`,
/// the extractor's separator. `None` when there is none.
fn colon_scope(symbol: &str) -> Option<String> {
    let chars: Vec<char> = symbol.chars().collect();
    let mut out = String::with_capacity(symbol.len() + 2);
    let mut changed = false;
    for (i, &c) in chars.iter().enumerate() {
        let lone = c == ':'
            && (i == 0 || chars[i - 1] != ':')
            && chars.get(i + 1).is_none_or(|next| *next != ':');
        if lone {
            out.push_str("::");
            changed = true;
        } else {
            out.push(c);
        }
    }
    changed.then_some(out)
}

/// The spellings a written name is looked up under, in order: as written,
/// so a name that holds a colon of its own (an Objective-C selector, Kong's
/// admin route `api_routes./upstreams/:upstreams/targets/:targets::PATCH`)
/// names itself; then, when it holds a lone colon, with each lone colon read
/// as `::`, the extractor's separator, in every language: an Erlang
/// `my_server:start/0`, a Lua `Account:deposit`, a Python `pkg.mod:main`.
fn spellings(symbol: &str) -> impl Iterator<Item = Cow<'_, str>> {
    std::iter::once(Cow::Borrowed(symbol)).chain(colon_scope(symbol).map(Cow::Owned))
}

/// The bare identifier at the end of a qualified query (arity spelling
/// stripped). Behind a written arity the name is Erlang's, whose
/// `module:function` colon separates too.
pub fn last_qualifier_part(symbol: &str) -> &str {
    match split_arity(symbol) {
        Some((base, _)) => {
            let last = scope_parts(base).last().copied().unwrap_or(symbol);
            last.rsplit(':').find(|p| !p.is_empty()).unwrap_or(last)
        }
        None => scope_parts(symbol).last().copied().unwrap_or(symbol),
    }
}

/// Every scope separator rewritten to `.`, so a query and a stored qualified
/// name written in different conventions compare directly. A PHP namespace
/// keeps its own `\` (`App\Models\Billing::Format::price`).
fn canonical_scope(text: &str) -> String {
    text.replace("::", ".").replace(['/', '\\'], ".")
}

/// `name.replace(/\.[^.]+$/, '')`: the last extension, when one follows the dot.
fn strip_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot + 1 < name.len() => &name[..dot],
        _ => name,
    }
}

/// Kinds that are members of a type: the scope right above them is that type.
fn is_type_member(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Method | NodeKind::Property | NodeKind::Field | NodeKind::EnumMember
    )
}

/// Languages whose modules are files or folders and never appear in a
/// qualified name, so a path qualifier can stand for the module a method's
/// type sits in: `stage_apply::run`, `views.get`, a Go `format.price`. Lua
/// and Luau join colby's three (KEEP-RUST): a module is a file returning a
/// table (`local _REQUEST = {}`) whose local name the file never shares, so
/// Kong's `function _REQUEST.get_raw_path()` in `kong/pdk/request.lua`, the
/// method `_REQUEST::get_raw_path`, is `kong.request.get_raw_path` only
/// through its path.
fn keeps_modules_in_paths(language: Language) -> bool {
    matches!(
        language,
        Language::Rust | Language::Python | Language::Go | Language::Lua | Language::Luau
    )
}

/// A block comment, across lines.
static BLOCK_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").expect("block-comment regex is valid"));
/// A line comment, to the end of its line.
static LINE_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"//[^\n]*").expect("line-comment regex is valid"));
/// The clause, first in what is left. JavaScript's `\s` also takes the byte
/// order mark, and its `\w` is ASCII.
static PACKAGE_CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\s\x{FEFF}]*package[\s\x{FEFF}]+([A-Za-z_][A-Za-z0-9_]*)")
        .expect("package-clause regex is valid")
});

/// The name in a Go source's `package` clause: the first token after its
/// comments and build constraints (upstream `goPackageClause`). `None` when
/// there is none.
pub fn go_package_clause(source: &str) -> Option<String> {
    let code = BLOCK_COMMENT.replace_all(source, " ");
    let code = LINE_COMMENT.replace_all(&code, "");
    PACKAGE_CLAUSE
        .captures(&code)
        .map(|captures| captures[1].to_string())
}

/// `text` cut to at most [`GO_PACKAGE_HEAD_BYTES`] bytes, on a character
/// boundary: the part of a Go source its `package` clause is looked for in.
pub fn go_source_head(text: &str) -> &str {
    if text.len() <= GO_PACKAGE_HEAD_BYTES {
        return text;
    }
    let mut end = GO_PACKAGE_HEAD_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What [`GoPackages`] reads a file's head with: the stored path, then the
/// head, or `None` for a file it may not read.
type ReadHead<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// The package each Go file declares — the name a `pkg.Type.method` query
/// writes (upstream `go-package.ts`). It is usually the name of the file's
/// directory, but a module's root package has none (gin's `context.go` is
/// `package gin`), and a versioned `v2/` directory keeps its parent's name.
/// The clause is not in the index, so the caller's reader gives a file's head,
/// and gives it only for a file it has proven inside the project and unchanged
/// since it was indexed. A file it gives nothing for declares no package, and
/// the qualifier is judged by the path alone. Each file is read once.
pub struct GoPackages<'a> {
    read_head: Box<ReadHead<'a>>,
    declared: RefCell<HashMap<String, Option<String>>>,
}

impl<'a> GoPackages<'a> {
    /// `read_head` gives the start of the file a stored path names (at least
    /// [`GO_PACKAGE_HEAD_BYTES`] of it, when it is that long), or `None`.
    pub fn new(read_head: impl Fn(&str) -> Option<String> + 'a) -> Self {
        Self {
            read_head: Box::new(read_head),
            declared: RefCell::new(HashMap::new()),
        }
    }

    /// The package `file_path` declares.
    pub fn declared(&self, file_path: &str) -> Option<String> {
        if let Some(known) = self.declared.borrow().get(file_path) {
            return known.clone();
        }
        let found = (self.read_head)(file_path)
            .and_then(|source| go_package_clause(go_source_head(&source)));
        self.declared
            .borrow_mut()
            .insert(file_path.to_string(), found.clone());
        found
    }
}

/// Does `node` satisfy the user's symbol query?
pub fn matches_symbol(node: &Node, symbol: &str) -> bool {
    matches_symbol_in(node, symbol, None)
}

/// [`matches_symbol`], reading a Go package qualifier also against the
/// package the node's file declares, when `go_packages` is given: `node`
/// matches one of the [`spellings`] of `symbol`. A lookup over many
/// definitions takes the colon reading only when the name as written selects
/// none of them ([`qualified_symbol_matches`]).
pub fn matches_symbol_in(node: &Node, symbol: &str, go_packages: Option<&GoPackages<'_>>) -> bool {
    spellings(symbol).any(|spelling| matches_as_written(node, &spelling, go_packages))
}

/// Does `node` satisfy `symbol` read as written?
///
/// Bare queries match the name. Qualified queries are checked against the
/// qualified name under one canonical separator, then — for languages whose
/// hierarchy lives in the file path rather than the name — against the path,
/// and last as a package followed by the scope inside it.
fn matches_as_written(node: &Node, symbol: &str, go_packages: Option<&GoPackages<'_>>) -> bool {
    let mut symbol = symbol;
    // Erlang arity spelling: when the node's qualified name carries an arity
    // (#1610) the written arity must match, and the rest runs arity-less.
    if let Some((base, arity)) = split_arity(symbol)
        && let Some((_, node_arity)) = split_arity(&node.qualified_name)
    {
        if node_arity != arity {
            return false;
        }
        symbol = base;
    }

    if node.name == symbol {
        return true;
    }
    // File basename match ("product-card" matches "product-card.liquid").
    if node.kind == NodeKind::File && strip_extension(&node.name) == symbol {
        return true;
    }
    if !is_qualified_symbol(symbol) {
        return false;
    }
    let parts = scope_parts(symbol);
    if parts.len() < 2 {
        return false;
    }
    let last = parts[parts.len() - 1];
    if node.name != last {
        return false;
    }

    // Stage 1: the qualified name ends with the query, on a scope boundary,
    // under one canonical separator. Both conventions meet there: a module
    // whose name is itself dotted (Elixir `AppWeb.Format::group`) and the
    // extractor's `::`. A plain substring test also found `Format::Price`
    // inside `LegacyFormat::Price` (#2908).
    let canonical_query = canonical_scope(symbol);
    let node_scope = split_arity(&node.qualified_name)
        .map(|(base, _)| base)
        .unwrap_or(&node.qualified_name);
    let canonical_node = canonical_scope(node_scope);
    if canonical_node == canonical_query || canonical_node.ends_with(&format!(".{canonical_query}"))
    {
        return true;
    }

    // Stage 2: file-path containment. Rust, Lua and Luau modules and Python
    // and Go packages are encoded in the path, not the qualified name.
    // Elsewhere a file or folder names no type: a member of a type matches
    // here only when the path qualifier is its type's own name, so a
    // `Format.cs` holding `LegacyFormat` does not make it `Format`.
    let hints: Vec<&str> = parts[..parts.len() - 1]
        .iter()
        .copied()
        .filter(|p| !RUST_PATH_PREFIXES.contains(p))
        .collect();
    if hints.is_empty() {
        return false;
    }
    let segments: Vec<&str> = node
        .file_path
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let in_path = |hint: &str| {
        segments
            .iter()
            .any(|seg| *seg == hint || strip_extension(seg) == hint)
    };
    let mut scope: Vec<&str> = canonical_node.split('.').collect();
    scope.pop();
    let path_can_name = !is_type_member(node.kind)
        || keeps_modules_in_paths(node.language)
        || scope.is_empty()
        || scope.last() == hints.last();
    if path_can_name && hints.iter().all(|hint| in_path(hint)) {
        return true;
    }

    // Stage 3: a package, then the scope inside it. `refresh.Discovery.refresh`
    // is method `refresh` of type `Discovery` in Go package `refresh` (a
    // Python `pkg.mod.Class.method` reads the same way): the leading
    // qualifiers name the package as stage 2 does, the rest end the scope.
    let mut splits = Vec::new();
    for k in 1..hints.len() {
        let inner = &hints[k..];
        let Some(offset) = scope.len().checked_sub(inner.len()) else {
            continue;
        };
        if !inner
            .iter()
            .zip(&scope[offset..])
            .all(|(hint, s)| hint == s)
        {
            continue;
        }
        if hints[..k].iter().all(|hint| in_path(hint)) {
            return true;
        }
        splits.push(k);
    }

    // Last, a Go qualifier names the package the file DECLARES. The clause is
    // read only where it can decide — a top-level function (`gin.New`), or a
    // node whose scope already ends with the written type — so a common
    // name's hundreds of definitions cost no file reads.
    let Some(go_packages) = go_packages else {
        return false;
    };
    if node.language != Language::Go || (!scope.is_empty() && splits.is_empty()) {
        return false;
    }
    let Some(declared) = go_packages.declared(&node.file_path) else {
        return false;
    };
    let names_package = |hint: &str| hint == declared || in_path(hint);
    if scope.is_empty() && hints.iter().all(|hint| names_package(hint)) {
        return true;
    }
    splits
        .iter()
        .any(|&k| hints[..k].iter().all(|hint| names_package(hint)))
}

/// A Nix option path: `xdg.configFile`, `launchd.user.agents`.
fn is_nix_option_path(symbol: &str) -> bool {
    // JavaScript's `\w` without the `u` flag: ASCII word characters only.
    let word_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '\'' || c == '-';
    let word = |s: &str| !s.is_empty() && s.chars().all(word_char);
    let mut parts = symbol.split('.');
    let Some(head) = parts.next() else {
        return false;
    };
    let mut head_chars = head.chars();
    let head_ok =
        head_chars.next().is_some_and(|c| c.is_ascii_lowercase()) && head_chars.all(word_char);
    let rest: Vec<&str> = parts.collect();
    head_ok && !rest.is_empty() && rest.iter().all(|p| word(p))
}

fn by_position(nodes: &mut [Node]) {
    nodes.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// The Nix nodes an option path names (the Nix branch of upstream
/// `findAllSymbols`): the declaration is `options.<path>` and config writes
/// carry longer tails, so the convention is resolved directly — the
/// declaration, then the exact write, then at most 12 write sites whose names
/// extend the path, kept to ten distinct Nix nodes. Empty when `symbol` is no
/// option path or no Nix node answers it, and the caller's ordinary lookup
/// runs.
pub fn nix_option_nodes(store: &Store, symbol: &str) -> rusqlite::Result<Vec<Node>> {
    if !is_nix_option_path(symbol) {
        return Ok(Vec::new());
    }
    let mut hits = store.nodes_by_name(&format!("options.{symbol}"))?;
    by_position(&mut hits);
    let mut exact = store.nodes_by_name(symbol)?;
    by_position(&mut exact);
    hits.extend(exact);
    hits.extend(store.nodes_by_name_prefix(&format!("{symbol}."), 12)?);
    let mut seen = HashSet::new();
    Ok(hits
        .into_iter()
        .filter(|n| n.language == Language::Nix && seen.insert(n.id.clone()))
        .take(10)
        .collect())
}

/// The nodes a qualified query names, in search-rank order (upstream
/// `qualifiedSymbolMatches`): the full-text search's top hits that satisfy
/// the matcher, else every exact-name definition of the last part that does.
/// The search ranks and truncates, so a definition can sit below its cut: for
/// gin's `binding.Default` it returned the `binding/default_validator*.go`
/// files and not the function. The exact-name index is complete. A name
/// holding a lone colon is looked up as written, and when that selects
/// nothing, with its lone colons read as `::` ([`spellings`]), whose last
/// part is the one after the last colon: Kong's `Schema:validate` is found by
/// the name `validate` where the search ranks it below its cut. As written,
/// a node whose qualified name is the whole query joins the matcher's
/// selection, though its name is not the query's last part: an Express route
/// `GET /login` stored as `examples/auth/index.js::GET:/login`, a Go route
/// `ANY /flags` as `http/triv.go::route:/flags`.
pub fn qualified_symbol_matches(
    store: &Store,
    symbol: &str,
    project_name_tokens: &HashSet<String>,
    go_packages: Option<&GoPackages<'_>>,
) -> rusqlite::Result<Vec<Node>> {
    for (index, spelling) in spellings(symbol).enumerate() {
        let tail = last_qualifier_part(&spelling);
        let mut found =
            spelling_matches(store, &spelling, tail, project_name_tokens, go_packages)?;
        if index == 0 {
            let mut named = store.nodes_by_qualified_name(symbol)?;
            by_position(&mut named);
            for node in named {
                if !found.iter().any(|f| f.id == node.id) {
                    found.push(node);
                }
            }
        }
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// [`qualified_symbol_matches`] for one spelling, read as written, whose
/// exact-name fallback keys on `tail`.
fn spelling_matches(
    store: &Store,
    symbol: &str,
    tail: &str,
    project_name_tokens: &HashSet<String>,
    go_packages: Option<&GoPackages<'_>>,
) -> rusqlite::Result<Vec<Node>> {
    let options = SearchOptions {
        limit: Some(50),
        ..SearchOptions::default()
    };
    let mut hits = search_nodes(store, symbol, &options, project_name_tokens)?;
    // FTS strips colons, so `stage_apply::run` may find nothing: search the
    // bare last part instead.
    if hits.is_empty() && !tail.is_empty() && tail != symbol {
        hits = search_nodes(store, tail, &options, project_name_tokens)?;
    }
    let ranked: Vec<Node> = hits
        .into_iter()
        .map(|r| r.node)
        .filter(|n| matches_as_written(n, symbol, go_packages))
        .collect();
    if !ranked.is_empty() || tail.is_empty() {
        return Ok(ranked);
    }
    let mut named = store.nodes_by_name(tail)?;
    by_position(&mut named);
    Ok(named
        .into_iter()
        .filter(|n| matches_as_written(n, symbol, go_packages))
        .collect())
}

/// Every node a symbol name names (`findAllSymbols`' node list).
pub fn find_all_symbol_nodes(store: &Store, symbol: &str) -> rusqlite::Result<Vec<Node>> {
    find_all_symbol_nodes_in(store, symbol, None)
}

/// [`find_all_symbol_nodes`] reading Go `package` clauses through
/// `go_packages`: the Nix nodes of an option path, exact names for a bare
/// name, [`qualified_symbol_matches`] for a qualified one, and with several
/// matches the hand-written ones before generated scaffolds. A name holding
/// a lone colon and no other separator is a bare name as written (an
/// Objective-C selector); when no definition has it, its colons read as
/// scopes.
pub fn find_all_symbol_nodes_in(
    store: &Store,
    symbol: &str,
    go_packages: Option<&GoPackages<'_>>,
) -> rusqlite::Result<Vec<Node>> {
    let nix = nix_option_nodes(store, symbol)?;
    if !nix.is_empty() {
        return Ok(nix);
    }
    let exact: Vec<Node> = if !is_qualified_symbol(symbol) {
        let mut nodes = store.nodes_by_name(symbol)?;
        by_position(&mut nodes);
        if nodes.is_empty() && has_lone_colon(symbol) {
            qualified_symbol_matches(store, symbol, &HashSet::new(), go_packages)?
        } else {
            nodes
        }
    } else {
        qualified_symbol_matches(store, symbol, &HashSet::new(), go_packages)?
    };
    if exact.len() <= 1 {
        return Ok(exact);
    }
    // Same generated-file down-rank as the single-symbol lookup: the
    // hand-written implementations before the protobuf scaffold.
    let paths: Vec<String> = exact.iter().map(|n| n.file_path.clone()).collect();
    let flagged = store.generated_paths_among(&paths)?;
    let mut ranked = exact;
    ranked.sort_by_key(|n| flagged.contains(&n.file_path) || is_generated_file(&n.file_path));
    Ok(ranked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, qualified: &str, file: &str, kind: NodeKind) -> Node {
        Node {
            id: format!("{}:{name}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: qualified.to_string(),
            file_path: file.to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 2,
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

    #[test]
    fn qualified_names_match_through_name_scope_or_path() {
        let run = node(
            "run",
            "stage_apply::run",
            "crates/x/src/stage_apply.rs",
            NodeKind::Function,
        );
        assert!(matches_symbol(&run, "run"));
        assert!(matches_symbol(&run, "stage_apply::run"));
        assert!(matches_symbol(&run, "crate::stage_apply::run"));
        assert!(!matches_symbol(&run, "other::run"));
        let elixir = node(
            "group",
            "AppWeb.Format::group",
            "lib/format.ex",
            NodeKind::Function,
        );
        assert!(matches_symbol(&elixir, "AppWeb.Format.group"));
        assert!(matches_symbol(&elixir, "Format.group"));
        assert!(!matches_symbol(&elixir, "Web.Format.group"));
        let file = node(
            "product-card.liquid",
            "",
            "snippets/product-card.liquid",
            NodeKind::File,
        );
        assert!(matches_symbol(&file, "product-card"));
    }

    #[test]
    fn erlang_arity_must_match_when_the_node_has_one() {
        let f = node("f", "mod::f/2", "src/mod.erl", NodeKind::Function);
        assert!(matches_symbol(&f, "f/2"));
        assert!(!matches_symbol(&f, "f/1"));
        assert_eq!(last_qualifier_part("mod::fn/2"), "fn");
        assert_eq!(last_qualifier_part("a.b"), "b");
        assert_eq!(last_qualifier_part("plain"), "plain");
    }

    #[test]
    fn nix_option_paths_are_recognised() {
        assert!(is_nix_option_path("xdg.configFile"));
        assert!(is_nix_option_path("launchd.user.agents"));
        assert!(!is_nix_option_path("Foo.bar"));
        assert!(!is_nix_option_path("plain"));
        assert!(!is_nix_option_path("a..b"));
    }

    /// A node of `kind` in `language`, for the boundary and package cases
    /// below (upstream `qualified-lookup-boundary.test.ts` and
    /// `symbol-lookup-go-packages.test.ts`).
    fn in_language(
        kind: NodeKind,
        name: &str,
        qualified: &str,
        file: &str,
        language: Language,
    ) -> Node {
        let mut n = node(name, qualified, file, kind);
        n.id = format!("{}:{file}:{qualified}", kind.as_str());
        n.language = language;
        n
    }

    fn csharp_price(qualified: &str, file: &str) -> Node {
        in_language(NodeKind::Method, "Price", qualified, file, Language::CSharp)
    }

    #[test]
    fn a_qualifier_names_a_whole_scope_not_the_end_of_a_longer_name() {
        let format = csharp_price("Format::Price", "Pricing.cs");
        let legacy = csharp_price("LegacyFormat::Price", "Pricing.cs");
        for query in ["Format.Price", "Format::Price"] {
            assert!(matches_symbol(&format, query), "{query}");
            assert!(!matches_symbol(&legacy, query), "{query}");
        }
        assert!(matches_symbol(&legacy, "LegacyFormat.Price"));
        // Nor one that holds it in the middle of an outer scope's name.
        assert!(!matches_symbol(
            &csharp_price("OldFormat::Inner::Price", "Pricing.cs"),
            "Format::Inner::Price"
        ));
        assert!(matches_symbol(
            &csharp_price("Outer::Format::Price", "Pricing.cs"),
            "Format.Price"
        ));
    }

    #[test]
    fn a_file_named_for_one_type_does_not_stand_for_another_type_it_holds() {
        assert!(!matches_symbol(
            &csharp_price("LegacyFormat::Price", "src/Format.cs"),
            "Format.Price"
        ));
        assert!(!matches_symbol(
            &csharp_price("Helpers::Price", "src/Format.cs"),
            "Format.Price"
        ));
        // The file named for the type itself still reads as that type.
        assert!(matches_symbol(
            &csharp_price("Format::Price", "src/Format.cs"),
            "Format.Price"
        ));
    }

    #[test]
    fn a_path_names_the_module_where_the_language_keeps_it_there() {
        // Rust, Python and Go put a type's module in its path, never its name.
        let reformat = |file: &str, language: Language| {
            in_language(NodeKind::Method, "price", "Reformat::price", file, language)
        };
        assert!(matches_symbol(
            &reformat("format/pricing.go", Language::Go),
            "format.price"
        ));
        assert!(matches_symbol(
            &reformat("src/format.py", Language::Python),
            "format.price"
        ));
        assert!(matches_symbol(
            &reformat("src/format.rs", Language::Rust),
            "format::price"
        ));
        // A function outside any type is the module's in every language.
        let format_date = in_language(
            NodeKind::Function,
            "formatDate",
            "formatDate",
            "src/utils.ts",
            Language::TypeScript,
        );
        assert!(matches_symbol(&format_date, "utils.formatDate"));
    }

    /// A Lua module is its file: a module table's `function _M.get_raw_path()`
    /// in `kong/pdk/request.lua` is the method `_M::get_raw_path` of a table
    /// whose local name is never the file's (Kong's own names it `_REQUEST`),
    /// and Kong's docs write it `kong.request.get_raw_path`. Lua joins Rust,
    /// Python and Go here (KEEP-RUST: colby's path gate holds only those
    /// three).
    #[test]
    fn a_lua_module_table_function_is_named_by_its_file_and_folders() {
        let get_raw_path = in_language(
            NodeKind::Method,
            "get_raw_path",
            "_M::get_raw_path",
            "kong/pdk/request.lua",
            Language::Lua,
        );
        for query in [
            "kong.request.get_raw_path",
            "request.get_raw_path",
            "kong.pdk.request.get_raw_path",
            "request::get_raw_path",
            "_M.get_raw_path",
        ] {
            assert!(matches_symbol(&get_raw_path, query), "{query}");
        }
        assert!(!matches_symbol(&get_raw_path, "response.get_raw_path"));
        // Elsewhere a file still names no object it holds.
        let javascript = in_language(
            NodeKind::Method,
            "get_raw_path",
            "_M::get_raw_path",
            "kong/pdk/request.js",
            Language::JavaScript,
        );
        assert!(!matches_symbol(&javascript, "request.get_raw_path"));

        // Explore's named symbols find it so too.
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).unwrap();
        let mut file = in_language(
            NodeKind::File,
            "request.lua",
            "kong/pdk/request.lua",
            "kong/pdk/request.lua",
            Language::Lua,
        );
        file.id = "file:kong/pdk/request.lua".to_string();
        store.upsert_nodes(&[file, get_raw_path]).unwrap();
        assert_eq!(
            located(&find_all_symbol_nodes(&store, "kong.request.get_raw_path").unwrap()),
            ["_M::get_raw_path@kong/pdk/request.lua"]
        );
    }

    /// A Luau module is a file returning a table too: `function M.fetch()`
    /// in `src/net/http.luau` is the method `M::fetch`, named by that file
    /// and its folders as a Lua module's function is.
    #[test]
    fn a_luau_module_table_function_is_named_by_its_file_and_folders() {
        let luau = |name: &str| {
            in_language(
                NodeKind::Method,
                name,
                &format!("M::{name}"),
                "src/net/http.luau",
                Language::Luau,
            )
        };
        let fetch = luau("fetch");
        for query in [
            "net.http.fetch",
            "http.fetch",
            "net.fetch",
            "http::fetch",
            "M.fetch",
        ] {
            assert!(matches_symbol(&fetch, query), "{query}");
        }
        assert!(!matches_symbol(&fetch, "tcp.fetch"));
        assert!(matches_symbol(&luau("close"), "http.close"));
    }

    #[test]
    fn a_php_namespace_written_with_backslashes_reads_as_scopes() {
        let price = in_language(
            NodeKind::Method,
            "price",
            r"App\Models\Billing::Format::price",
            "q.php",
            Language::Php,
        );
        for query in [
            "Format::price",
            "Format.price",
            r"Billing\Format::price",
            r"App\Models\Billing\Format::price",
        ] {
            assert!(matches_symbol(&price, query), "{query}");
        }
        assert!(!matches_symbol(&price, r"illing\Format::price"));
        let legacy_price = in_language(
            NodeKind::Method,
            "price",
            r"App\Models\Billing::LegacyFormat::price",
            "q.php",
            Language::Php,
        );
        assert!(!matches_symbol(&legacy_price, "Format::price"));
    }

    #[test]
    fn an_erlang_name_reads_past_its_arity() {
        let start = in_language(
            NodeKind::Function,
            "start",
            "my_server::start/0",
            "src/my_server.erl",
            Language::Erlang,
        );
        assert!(matches_symbol(&start, "my_server::start"));
        assert!(matches_symbol(&start, "my_server::start/0"));
        assert!(!matches_symbol(&start, "my_server::start/1"));
        let old = in_language(
            NodeKind::Function,
            "start",
            "old_my_server::start/0",
            "src/old_my_server.erl",
            Language::Erlang,
        );
        assert!(!matches_symbol(&old, "my_server::start"));
    }

    fn go_refresh(file: &str) -> Node {
        in_language(
            NodeKind::Method,
            "refresh",
            "Discovery::refresh",
            file,
            Language::Go,
        )
    }

    #[test]
    fn a_package_then_the_scope_inside_it() {
        let refresh = go_refresh("discovery/refresh/refresh.go");
        let uyuni = go_refresh("discovery/uyuni/uyuni.go");
        assert!(matches_symbol(&refresh, "refresh.Discovery.refresh"));
        assert!(matches_symbol(&uyuni, "uyuni.Discovery.refresh"));
        // Every leading qualifier names the package: `discovery/refresh`.
        assert!(matches_symbol(
            &refresh,
            "discovery.refresh.Discovery.refresh"
        ));
        // A Python `pkg.mod.Class.method` reads the same way.
        let save = in_language(
            NodeKind::Method,
            "save",
            "Model::save",
            "app/models.py",
            Language::Python,
        );
        assert!(matches_symbol(&save, "app.models.Model.save"));
        assert!(!matches_symbol(&save, "other.models.Model.save"));
    }

    #[test]
    fn the_package_and_the_type_both_stay_part_of_the_name() {
        let refresh = go_refresh("discovery/refresh/refresh.go");
        let uyuni = go_refresh("discovery/uyuni/uyuni.go");
        // The same type in another package is not it.
        assert!(!matches_symbol(&uyuni, "refresh.Discovery.refresh"));
        assert!(!matches_symbol(&refresh, "uyuni.Discovery.refresh"));
        assert!(!matches_symbol(&refresh, "nope.Discovery.refresh"));
        // The scope must end with what the query writes, and a package
        // cannot stand in for the type.
        assert!(!matches_symbol(&refresh, "refresh.Other.refresh"));
        assert!(!matches_symbol(&refresh, "Discovery.refresh.refresh"));
    }

    /// A reader that answers `package gin` for `files`, counting its reads.
    fn gin_reader<'a>(files: &'a [&'a str], reads: &'a std::cell::Cell<usize>) -> GoPackages<'a> {
        GoPackages::new(move |path| {
            reads.set(reads.get() + 1);
            files
                .contains(&path)
                .then(|| "// Package gin is the root.\npackage gin\n".to_string())
        })
    }

    #[test]
    fn a_go_root_package_is_named_by_its_package_clause() {
        let next = in_language(
            NodeKind::Method,
            "Next",
            "Context::Next",
            "context.go",
            Language::Go,
        );
        let default = in_language(
            NodeKind::Function,
            "Default",
            "Default",
            "utils.go",
            Language::Go,
        );
        let reads = std::cell::Cell::new(0);
        let gin = gin_reader(&["context.go", "utils.go"], &reads);
        assert!(matches_symbol_in(&next, "gin.Context.Next", Some(&gin)));
        assert!(matches_symbol_in(&default, "gin.Default", Some(&gin)));
        // Without the clause the path has no `gin`; another package name is
        // not it.
        assert!(!matches_symbol(&next, "gin.Context.Next"));
        assert!(!matches_symbol_in(&next, "echo.Context.Next", Some(&gin)));
        // Each file is read once.
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn the_package_clause_is_read_only_where_it_can_decide() {
        let reads = std::cell::Cell::new(0);
        let gin = gin_reader(&["context.go", "context.ts"], &reads);
        // Go files only.
        let ts = in_language(
            NodeKind::Method,
            "Next",
            "Context::Next",
            "context.ts",
            Language::TypeScript,
        );
        assert!(!matches_symbol_in(&ts, "gin.Context.Next", Some(&gin)));
        // A scope that does not end with the written type is decided without
        // the clause.
        let other = in_language(
            NodeKind::Method,
            "Next",
            "Other::Next",
            "context.go",
            Language::Go,
        );
        assert!(!matches_symbol_in(&other, "gin.Context.Next", Some(&gin)));
        assert_eq!(reads.get(), 0);
    }

    #[test]
    fn a_go_package_clause_is_read_past_comments_and_build_constraints() {
        assert_eq!(
            go_package_clause(
                "// Copyright\n\n//go:build !nomsgpack\n\npackage binding\n\nimport \"x\"\n"
            )
            .as_deref(),
            Some("binding")
        );
        assert_eq!(
            go_package_clause("/* license\n package notthis */\npackage gin // the root\n")
                .as_deref(),
            Some("gin")
        );
        assert_eq!(
            go_package_clause("\u{feff}package main\n").as_deref(),
            Some("main")
        );
        assert_eq!(go_package_clause("// no clause\nfunc x() {}\n"), None);
        // Only the file's head is read.
        let long_header = format!("/*{}*/\npackage late\n", "x".repeat(GO_PACKAGE_HEAD_BYTES));
        assert_eq!(go_package_clause(&long_header).as_deref(), Some("late"));
        assert_eq!(go_package_clause(go_source_head(&long_header)), None);
        let reads = std::cell::Cell::new(0);
        let packages = GoPackages::new(|_| {
            reads.set(reads.get() + 1);
            Some(long_header.clone())
        });
        assert_eq!(packages.declared("late.go"), None);
        assert_eq!(packages.declared("late.go"), None);
        assert_eq!(reads.get(), 1);
    }

    /// Erlang's `module:function` colon reads as a scope, and an
    /// Objective-C selector, which matches as written, keeps its colons.
    #[test]
    fn an_erlang_remote_call_spelling_reads_its_colon_as_a_scope() {
        let start = in_language(
            NodeKind::Function,
            "start",
            "my_server::start/0",
            "src/my_server.erl",
            Language::Erlang,
        );
        assert!(matches_symbol(&start, "my_server:start/0"));
        assert!(matches_symbol(&start, "my_server:start"));
        assert!(!matches_symbol(&start, "my_server:start/1"));
        assert!(!matches_symbol(&start, "other_server:start/0"));
        assert_eq!(last_qualifier_part("my_server:start/0"), "start");
        let selector = in_language(
            NodeKind::Method,
            "initWithFrame:style:",
            "View::initWithFrame:style:",
            "View.m",
            Language::ObjC,
        );
        assert!(matches_symbol(&selector, "View.initWithFrame:style:"));
        assert_eq!(
            last_qualifier_part("View.initWithFrame:style:"),
            "initWithFrame:style:"
        );
    }

    /// Lua and Luau define and call a method `Class:method`
    /// (`function Account:deposit(v)`, the method `Account::deposit`): the
    /// colon reads as a scope, and the name still ends on a scope boundary.
    #[test]
    fn a_lua_method_written_with_its_colon_reads_it_as_a_scope() {
        let deposit = |qualified: &str, file: &str| {
            in_language(NodeKind::Method, "deposit", qualified, file, Language::Lua)
        };
        let account = deposit("Account::deposit", "lib/account.lua");
        let old_account = deposit("OldAccount::deposit", "lib/old_account.lua");
        assert!(matches_symbol(&account, "Account:deposit"));
        assert!(!matches_symbol(&old_account, "Account:deposit"));
        assert!(matches_symbol(&old_account, "OldAccount:deposit"));
        assert!(!matches_symbol(&account, "OldAccount:deposit"));
        // The module's file names it as it does in a dotted name.
        assert!(matches_symbol(&account, "account:deposit"));
        assert!(!matches_symbol(&old_account, "account:deposit"));
        let close = in_language(
            NodeKind::Method,
            "close",
            "M::close",
            "src/net/http.luau",
            Language::Luau,
        );
        assert!(matches_symbol(&close, "M:close"));
        assert!(!matches_symbol(&close, "N:close"));
        // A lone colon reads so in every language.
        let javascript = in_language(
            NodeKind::Method,
            "deposit",
            "Account::deposit",
            "lib/account.js",
            Language::JavaScript,
        );
        assert!(matches_symbol(&javascript, "Account:deposit"));
    }

    /// A lone colon written where the name holds none reads as `::` in every
    /// language: a Python entry point `pkg.mod:attr`, a `Type:method` in C#,
    /// Java, C++ or Objective-C, a TypeScript `utils:formatDate`. The name
    /// still ends on a scope boundary.
    #[test]
    fn a_lone_colon_reads_as_a_scope_in_every_language() {
        let python = |kind: NodeKind, name: &str, qualified: &str, file: &str| {
            in_language(kind, name, qualified, file, Language::Python)
        };
        let response = python(
            NodeKind::Class,
            "HTTPResponse",
            "HTTPResponse",
            "http/client.py",
        );
        assert!(matches_symbol(&response, "http.client:HTTPResponse"));
        assert!(!matches_symbol(&response, "http.server:HTTPResponse"));
        let main = python(NodeKind::Function, "main", "main", "pkg/mod.py");
        assert!(matches_symbol(&main, "pkg.mod:main"));
        let run = python(NodeKind::Method, "run", "App::run", "pkg/mod.py");
        assert!(matches_symbol(&run, "pkg.mod:App.run"));

        let format = csharp_price("Format::Price", "Pricing.cs");
        let legacy = csharp_price("LegacyFormat::Price", "Pricing.cs");
        assert!(matches_symbol(&format, "Format:Price"));
        assert!(!matches_symbol(&legacy, "Format:Price"));
        let to_json = in_language(
            NodeKind::Method,
            "toJson",
            "Gson::toJson",
            "gson/src/main/java/com/google/gson/Gson.java",
            Language::Java,
        );
        assert!(matches_symbol(&to_json, "Gson:toJson"));

        let deposit = |qualified: &str| {
            in_language(
                NodeKind::Method,
                "deposit",
                qualified,
                "src/account.cpp",
                Language::Cpp,
            )
        };
        let account = deposit("bank::Account::deposit");
        let old_account = deposit("bank::OldAccount::deposit");
        for query in [
            "Account:deposit",
            "bank::Account:deposit",
            "bank:Account:deposit",
        ] {
            assert!(matches_symbol(&account, query), "{query}");
            assert!(!matches_symbol(&old_account, query), "{query}");
        }
        assert!(matches_symbol(&old_account, "OldAccount:deposit"));
        assert!(!matches_symbol(&account, "OldAccount:deposit"));
        assert!(!matches_symbol(&account, "ccount:deposit"));

        let layout = in_language(
            NodeKind::Method,
            "layout",
            "View::layout",
            "View.m",
            Language::ObjC,
        );
        assert!(matches_symbol(&layout, "View:layout"));
        let format_date = in_language(
            NodeKind::Function,
            "formatDate",
            "formatDate",
            "src/utils.ts",
            Language::TypeScript,
        );
        assert!(matches_symbol(&format_date, "utils:formatDate"));
        assert!(!matches_symbol(&format_date, "dates:formatDate"));
    }

    /// A name or qualified name that holds a lone colon of its own is matched
    /// as written before its colons read as `::`: Kong's admin route
    /// `api_routes["/upstreams/:upstreams/targets/:targets/healthy"].PUT`, an
    /// Objective-C selector, a TypeScript event key `'user:created'`. Over a
    /// list of definitions the colon reading is tried only when the written
    /// name selects none, so `user:created` names the key alone and not also
    /// the function `created` of `src/user.ts`.
    #[test]
    fn a_name_holding_a_colon_is_matched_as_written_first() {
        let route_name = "api_routes./upstreams/:upstreams/targets/:targets/healthy::PUT";
        let route = in_language(
            NodeKind::Method,
            "PUT",
            route_name,
            "kong/api/routes/upstreams.lua",
            Language::Lua,
        );
        assert!(matches_symbol(&route, route_name));
        let selector = in_language(
            NodeKind::Method,
            "initWithFrame:style:",
            "View::initWithFrame:style:",
            "View.m",
            Language::ObjC,
        );
        for query in [
            "initWithFrame:style:",
            "View.initWithFrame:style:",
            "View::initWithFrame:style:",
        ] {
            assert!(matches_symbol(&selector, query), "{query}");
        }
        let key = in_language(
            NodeKind::Function,
            "user:created",
            "handlers::user:created",
            "src/events.ts",
            Language::TypeScript,
        );
        let created = in_language(
            NodeKind::Function,
            "created",
            "created",
            "src/user.ts",
            Language::TypeScript,
        );
        // Each alone: the key as written, the function through its colon.
        assert!(matches_symbol(&key, "user:created"));
        assert!(matches_symbol(&created, "user:created"));

        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).unwrap();
        let file = |path: &str, language: Language| {
            let name = path.rsplit('/').next().unwrap();
            let mut n = in_language(NodeKind::File, name, path, path, language);
            n.id = format!("file:{path}");
            n
        };
        store
            .upsert_nodes(&[
                file("kong/api/routes/upstreams.lua", Language::Lua),
                route,
                file("View.m", Language::ObjC),
                selector,
                file("src/events.ts", Language::TypeScript),
                key,
                file("src/user.ts", Language::TypeScript),
                created,
            ])
            .unwrap();
        let find = |symbol: &str| {
            located(&qualified_symbol_matches(&store, symbol, &HashSet::new(), None).unwrap())
        };
        assert_eq!(
            find(route_name),
            [format!("{route_name}@kong/api/routes/upstreams.lua")]
        );
        assert_eq!(
            find("initWithFrame:style:"),
            ["View::initWithFrame:style:@View.m"]
        );
        assert_eq!(
            find("user:created"),
            ["handlers::user:created@src/events.ts"]
        );
        assert_eq!(find("user::created"), ["created@src/user.ts"]);
        assert_eq!(
            located(&find_all_symbol_nodes(&store, "user:created").unwrap()),
            ["handlers::user:created@src/events.ts"]
        );
    }

    /// The exact-name fallback of a name whose last part holds a lone colon
    /// and no arity keys on the part after its last colon: Kong's
    /// `Schema:validate`, which the search ranks below its cut behind the
    /// plugins' own `validate`s, is found by the name `validate`.
    #[test]
    fn a_colon_spelling_the_search_leaves_out_is_found_by_the_name_after_its_colon() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).unwrap();
        let lua = |kind: NodeKind, name: &str, qualified: &str, file: &str| {
            let mut n = in_language(kind, name, qualified, file, Language::Lua);
            if kind == NodeKind::File {
                n.id = format!("file:{file}");
            }
            n
        };
        let mut nodes = vec![
            lua(
                NodeKind::File,
                "init.lua",
                "kong/db/schema/init.lua",
                "kong/db/schema/init.lua",
            ),
            lua(
                NodeKind::Method,
                "validate",
                "Schema::validate",
                "kong/db/schema/init.lua",
            ),
        ];
        for i in 0..64 {
            let path = format!("kong/plugins/p{i:02}/schema.lua");
            nodes.push(lua(NodeKind::File, "schema.lua", &path, &path));
            nodes.push(lua(NodeKind::Method, "validate", "schema::validate", &path));
        }
        store.upsert_nodes(&nodes).unwrap();
        let options = SearchOptions {
            limit: Some(50),
            ..SearchOptions::default()
        };
        for query in ["Schema:validate", "Schema::validate"] {
            let hits = search_nodes(&store, query, &options, &HashSet::new()).unwrap();
            assert!(
                hits.iter()
                    .all(|hit| hit.node.qualified_name != "Schema::validate"),
                "the search's top 50 for {query} hold the method"
            );
        }
        for query in [
            "Schema:validate",
            "schema.Schema:validate",
            "db.schema.Schema:validate",
            "Schema::validate",
        ] {
            assert_eq!(
                located(&find_all_symbol_nodes(&store, query).unwrap()),
                ["Schema::validate@kong/db/schema/init.lua"],
                "{query}"
            );
            assert_eq!(
                located(&qualified_symbol_matches(&store, query, &HashSet::new(), None).unwrap()),
                ["Schema::validate@kong/db/schema/init.lua"],
                "{query}"
            );
        }
    }

    /// A store holding upstream's Go fixture as the extractor stores it.
    fn go_package_store(dir: &std::path::Path) -> Store {
        let mut store = Store::open(&dir.join("codegraph.db")).expect("open a store");
        let file = |path: &str| {
            let name = path.rsplit('/').next().unwrap();
            let mut n = in_language(NodeKind::File, name, path, path, Language::Go);
            n.id = format!("file:{path}");
            n
        };
        let mut binding_default = in_language(
            NodeKind::Function,
            "Default",
            "Default",
            "binding/binding.go",
            Language::Go,
        );
        binding_default.signature = Some("func Default(method string) Binding".to_string());
        store
            .upsert_nodes(&[
                file("context.go"),
                in_language(
                    NodeKind::Method,
                    "Next",
                    "Context::Next",
                    "context.go",
                    Language::Go,
                ),
                file("binding/binding.go"),
                in_language(
                    NodeKind::Interface,
                    "Binding",
                    "Binding",
                    "binding/binding.go",
                    Language::Go,
                ),
                binding_default,
                // Gives the full-text search `binding` + `default` hits that
                // are not the function.
                file("binding/default_validator.go"),
                in_language(
                    NodeKind::Struct,
                    "defaultValidator",
                    "defaultValidator",
                    "binding/default_validator.go",
                    Language::Go,
                ),
                in_language(
                    NodeKind::Method,
                    "ValidateStruct",
                    "defaultValidator::ValidateStruct",
                    "binding/default_validator.go",
                    Language::Go,
                ),
                file("discovery/refresh/refresh.go"),
                go_refresh("discovery/refresh/refresh.go"),
                file("discovery/uyuni/uyuni.go"),
                go_refresh("discovery/uyuni/uyuni.go"),
            ])
            .expect("insert the fixture");
        store
    }

    fn located(nodes: &[Node]) -> Vec<String> {
        let mut out: Vec<String> = nodes
            .iter()
            .map(|n| format!("{}@{}", n.qualified_name, n.file_path))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_package_qualified_name_finds_each_package_own_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let store = go_package_store(dir.path());
        let find = |symbol: &str| located(&find_all_symbol_nodes(&store, symbol).unwrap());
        assert_eq!(
            find("refresh.Discovery.refresh"),
            ["Discovery::refresh@discovery/refresh/refresh.go"]
        );
        assert_eq!(
            find("uyuni.Discovery.refresh"),
            ["Discovery::refresh@discovery/uyuni/uyuni.go"]
        );
        assert!(find("nope.Discovery.refresh").is_empty());
    }

    /// Only a lower-case dotted path reads as a Nix option, and only when
    /// Nix nodes answer it: `Foo.bar` is a member of `Foo`.
    #[test]
    fn only_a_lower_case_dotted_path_reads_as_a_nix_option() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).unwrap();
        store
            .upsert_nodes(&[
                in_language(
                    NodeKind::Variable,
                    "options.foo.bar",
                    "options.foo.bar",
                    "modules/foo.nix",
                    Language::Nix,
                ),
                in_language(
                    NodeKind::Method,
                    "bar",
                    "Foo::bar",
                    "src/foo.ts",
                    Language::TypeScript,
                ),
            ])
            .unwrap();
        let find = |symbol: &str| located(&find_all_symbol_nodes(&store, symbol).unwrap());
        assert_eq!(find("Foo.bar"), ["Foo::bar@src/foo.ts"]);
        assert_eq!(find("foo.bar"), ["options.foo.bar@modules/foo.nix"]);
    }

    /// A node whose qualified name is the whole query is named as written,
    /// though its name is not the query's last part: an Express route
    /// `GET /login` stored as `examples/auth/index.js::GET:/login`, a Go route
    /// `ANY /flags` as `http/triv.go::route:/flags`. It joins what the matcher
    /// selects as written (a definition whose qualified name the query ends on
    /// a scope boundary) instead of replacing it.
    #[test]
    fn a_node_whose_qualified_name_is_the_query_is_named_as_written() {
        let express = "examples/auth/index.js::GET:/login";
        let go = "http/triv.go::route:/flags";
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).unwrap();
        let file = |path: &str, language: Language| {
            let name = path.rsplit('/').next().unwrap();
            let mut n = in_language(NodeKind::File, name, path, path, language);
            n.id = format!("file:{path}");
            n
        };
        let route = |name: &str, qualified: &str, path: &str, language: Language| {
            in_language(NodeKind::Route, name, qualified, path, language)
        };
        store
            .upsert_nodes(&[
                file("examples/auth/index.js", Language::JavaScript),
                route(
                    "GET /login",
                    express,
                    "examples/auth/index.js",
                    Language::JavaScript,
                ),
                route(
                    "POST /login",
                    "examples/auth/index.js::POST:/login",
                    "examples/auth/index.js",
                    Language::JavaScript,
                ),
                file("http/triv.go", Language::Go),
                route("ANY /flags", go, "http/triv.go", Language::Go),
                in_language(
                    NodeKind::Function,
                    "flags",
                    "flags",
                    "http/triv.go",
                    Language::Go,
                ),
                file("src/app.js", Language::JavaScript),
                in_language(
                    NodeKind::Function,
                    "login",
                    &format!("app::{express}"),
                    "src/app.js",
                    Language::JavaScript,
                ),
            ])
            .unwrap();
        let find = |symbol: &str| {
            located(&qualified_symbol_matches(&store, symbol, &HashSet::new(), None).unwrap())
        };
        assert_eq!(
            find(express),
            [
                format!("app::{express}@src/app.js"),
                format!("{express}@examples/auth/index.js"),
            ]
        );
        assert_eq!(find(go), [format!("{go}@http/triv.go")]);
        assert_eq!(
            located(&find_all_symbol_nodes(&store, go).unwrap()),
            [format!("{go}@http/triv.go")]
        );
        // The rule reads the name as written only: a query that is no node's
        // whole qualified name still names nothing.
        assert!(find("examples/auth/index.js::GET:/logout").is_empty());
    }

    /// The full-text search ranks and truncates: for `binding.Default` its
    /// hits are the validator's file and not the function, and the
    /// exact-name index is complete.
    #[test]
    fn a_definition_the_search_leaves_out_is_found_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = go_package_store(dir.path());
        assert_eq!(
            located(&find_all_symbol_nodes(&store, "binding.Default").unwrap()),
            ["Default@binding/binding.go"]
        );
    }
}
