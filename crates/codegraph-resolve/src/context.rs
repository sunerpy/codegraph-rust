//! Store-backed [`ResolutionContext`].
//!
//! Ports the SQLite-backed context created in
//! `upstream resolution/index.ts:329-505` (the `createContext`
//! closure). Node lookups go through the indexed [`Store`] queries (ported in
//! Task 10, `db/queries.ts`); per-call results are memoised through the same
//! per-resolver LRU caches the upstream uses (`index.ts:217-250`). Resolution is sync.

use crate::js_class_expressions::ClassExpressions;
use crate::lru_cache::LruCache;
use crate::package_manifests::{ManifestScope, read_manifest_scope};
use crate::path_aliases::{AliasMap, load_directory_aliases, load_project_aliases};
use crate::source_facts::SourceFacts;
use crate::types::{GoModule, ImportMapping, ReExport, RefView, ResolutionContext};
use crate::workspace_packages::{WorkspacePackages, load_workspace_packages};
use crate::{import_resolver, pathutil};
use codegraph_core::file_class::{is_manual_mock_path, is_test_path};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use codegraph_store::Store;
use rayon::prelude::*;
use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

/// `DEFAULT_CACHE_LIMIT` (`index.ts:54`). Override via env in the upstream; the
/// Rust port keeps the fixed default for one resolution run.
pub(crate) const DEFAULT_CACHE_LIMIT: usize = 5_000;

/// How many files [`StoreResolutionContext`]'s `files_containing` reads at
/// once, in parallel: its bound on the text it holds.
const FILES_CONTAINING_BATCH: usize = 512;

/// A [`ResolutionContext`] over a [`Store`] plus the project root.
///
/// Borrows the store immutably (reads only) — the resolver persists edges through
/// a separate `&mut Store` handle after a pass, mirroring the upstream read-context /
/// write-`queries` split.
pub struct StoreResolutionContext<'a> {
    store: &'a Store,
    project_root: String,
    max_file_size: u64,
    caches: RefCell<Caches>,
    /// The files whose class-head rows are not to be read, when the rows are
    /// trusted at all ([`Self::with_recorded_class_heads`]).
    recorded_heads_stale: Option<Arc<std::collections::HashSet<String>>>,
    /// The files whose bridge-facts rows are not to be read, when the rows
    /// are trusted at all ([`Self::with_recorded_bridge_rows`]).
    recorded_bridge_stale: Option<Arc<std::collections::HashSet<String>>>,
    /// The C/C++ namespace tables a sync built from the namespace rows
    /// ([`Self::with_recorded_namespace_tables`]), else read from the files.
    recorded_namespace_tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    /// The store's bridge-facts rows by path, read the first time a bridge
    /// asks.
    bridge_rows: std::cell::OnceCell<Arc<BridgeRows>>,
    /// The project's custom Lua module loaders and roots
    /// ([`Self::with_lua_loaders`]); none by default.
    lua_loaders: Arc<codegraph_extract::LuaLoaders>,
    /// Whether this context is a mockless twin
    /// ([`ResolutionContext::mockless_view`]): its lookups by name, lower
    /// name, qualified name and kind leave out the nodes of manual mocks.
    hides_mocks: bool,
    /// This context's mockless twin, decided the first time a reference
    /// asks: `None` when the project indexes no manual mock.
    twin: std::cell::OnceCell<Option<Box<StoreResolutionContext<'a>>>>,
    /// Whether this context is a class-expression-free twin
    /// ([`ResolutionContext::class_expression_free_view`]): its lookups by
    /// name, lower name, qualified name, kind and file leave out the classes
    /// named class expressions declare and their members.
    hides_class_expressions: bool,
    /// This context's class-expression-free twin, built the first time a
    /// reference outside the class expressions asks.
    class_expression_twin: std::cell::OnceCell<Box<StoreResolutionContext<'a>>>,
    /// Whether [`ResolutionContext::is_indexed_file`] answers from the
    /// files table's paths read once ([`Self::with_indexed_files_read_once`])
    /// instead of one query per candidate.
    indexed_files_read_once: bool,
}

/// Each file's bridge facts as its `rn_bridge_surface:` row records them.
type BridgeRows = HashMap<String, Arc<crate::frameworks::react_native::BridgeFacts>>;

struct Caches {
    node_cache: LruCache<String, Vec<Arc<Node>>>,
    file_cache: LruCache<String, Option<Arc<str>>>,
    source_facts_cache: LruCache<String, Option<Arc<SourceFacts>>>,
    import_mapping_cache: LruCache<String, Arc<Vec<ImportMapping>>>,
    re_export_cache: LruCache<String, Vec<ReExport>>,
    name_cache: LruCache<String, Vec<Arc<Node>>>,
    lower_name_cache: LruCache<String, Vec<Arc<Node>>>,
    qualified_name_cache: LruCache<String, Vec<Arc<Node>>>,
    /// Each file's functions and methods by qualified name (W5-08).
    function_scopes_cache: LruCache<String, Arc<crate::name_matcher::FileCallables>>,
    /// Each file's methods by owner and name (W5-08).
    file_methods_cache: LruCache<String, Arc<crate::name_matcher::FileMethods>>,
    /// Each file's class-head row, as read (W5-08).
    head_rows: HashMap<String, Option<Arc<crate::class_heads::HeadsRow>>>,
    /// The name matcher's memos for the pass (W5-08).
    name_matcher_tables: Option<Arc<crate::name_matcher::NameMatcherTables>>,
    project_aliases: Option<Option<AliasMap>>,
    /// Each directory's nearest aliases below the root (upstream #2165).
    dir_aliases: HashMap<String, Option<AliasMap>>,
    go_module: Option<Option<GoModule>>,
    go_modules: Option<Vec<GoModule>>,
    rust_crates: Option<Arc<crate::rust_scope::RustCrates>>,
    /// The Cargo workspace's crates for the pass (W7-19h).
    cargo_workspace_crates: Option<Arc<crate::frameworks::cargo_workspace::CrateMap>>,
    workspace_packages: Option<Option<WorkspacePackages>>,
    /// Each directory's package.json / Deno import-map scope for the pass.
    manifest_scopes: HashMap<String, Arc<ManifestScope>>,
    all_files: Option<Arc<Vec<String>>>,
    /// The dependency names the project's manifests declare, for the pass.
    declared_dependencies: Option<Arc<std::collections::BTreeSet<String>>>,
    files_by_basename: Option<HashMap<String, Arc<Vec<String>>>>,
    /// Existence answers for the pass: the same paths are probed again and
    /// again, and neither the borrowed store nor the tree changes within a
    /// pass (upstream `fileExistsMemo`, which import resolution reads there;
    /// here import resolution asks `is_indexed_file`, W7-27).
    file_exists: HashMap<String, bool>,
    /// The files table's paths, read once for a context that asks
    /// [`StoreResolutionContext::with_indexed_files_read_once`].
    indexed_files: Option<Arc<std::collections::HashSet<String>>>,
    /// The Python write index for the pass (upstream #2332).
    python_write_index: Option<Arc<crate::python_globals::PythonWriteIndex>>,
    /// The C/C++ namespace tables for the pass (upstream #2176).
    cpp_namespace_tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    /// The Kotlin tables for the pass (upstream #2172).
    kotlin_tables: Option<Arc<crate::kotlin_scope::KotlinTables>>,
    /// The Spring config keys for the pass (W7-19c).
    spring_tables: Option<Arc<crate::frameworks::spring::SpringTables>>,
    /// The Drupal hook implementations for the pass (W7-19d).
    drupal_tables: Option<Arc<crate::frameworks::drupal::DrupalTables>>,
    scala_tables: Option<Arc<crate::scala_scope::ScalaTables>>,
    csharp_tables: Option<Arc<crate::csharp_types::CsharpTables>>,
    member_tables: Option<Arc<crate::member_types::MemberTables>>,
    ruby_tables: Option<Arc<crate::ruby_scope::RubyTables>>,
    php_tables: Option<Arc<crate::php_scope::PhpTables>>,
    lua_tables: Option<Arc<crate::lua_scope::LuaTables>>,
    dart_tables: Option<Arc<crate::dart_scope::DartTables>>,
    dart_libraries: Option<Arc<crate::dart_libraries::DartLibraries>>,
    /// The last few compiled pattern sets, most recent last
    /// ([`ResolutionContext::compiled_patterns`]).
    patterns: std::collections::VecDeque<CompiledPatterns>,
    /// The nodes read by id for the pass.
    nodes_by_id: LruCache<String, Option<Arc<Node>>>,
    /// The per-name patterns compiled for the pass, by pattern
    /// ([`ResolutionContext::compiled_regex`]).
    regexes: LruCache<String, Option<regex::Regex>>,
    cfml_tables: Option<Arc<crate::cfml_scope::CfmlTables>>,
    swift_tables: Option<Arc<crate::swift_type_visibility::SwiftTables>>,
    objc_tables: Option<Arc<crate::objc_scope::ObjcTables>>,
    go_tables: Option<Arc<crate::go_packages::GoTables>>,
    rust_tables: Option<Arc<crate::rust_modules::RustTables>>,
    solidity_tables: Option<Arc<crate::solidity_scope::SolidityTables>>,
    /// The routers' route tables for the pass (W7-07).
    route_tables: Option<Arc<crate::frameworks::route_href::RouteTables>>,
    /// The graph's named class expressions for the pass (upstream #2499),
    /// read from the store's whole graph whichever twin asks.
    class_expressions: Option<Option<Arc<ClassExpressions>>>,
}

/// A compiled pattern set by its key.
type CompiledPatterns = (
    String,
    Arc<Vec<(regex::Regex, crate::name_matcher::PatternCheck)>>,
);

/// The most compiled pattern sets a store context keeps: a set takes a
/// megabyte or more (CFML's eight about 3.3 MB), so a few, enough for the
/// receivers one file's references write in turn.
const PATTERN_MEMO_LIMIT: usize = 8;

/// The most per-name regexes a store context keeps
/// ([`ResolutionContext::compiled_regex`]): each a few kilobytes, far fewer
/// than a receiver's pattern set.
const REGEX_MEMO_LIMIT: usize = 512;

/// The most nodes a store context keeps by id: the gates one reference passes
/// read its target's node in turn, and a file's references share their
/// targets, each a query of its own otherwise.
const NODE_BY_ID_MEMO_LIMIT: usize = DEFAULT_CACHE_LIMIT;

/// Bound on memoized existence answers; the memo restarts past it, as upstream.
pub(crate) const FILE_EXISTS_MEMO_LIMIT: usize = 200_000;

impl Caches {
    fn new() -> Self {
        let limit = DEFAULT_CACHE_LIMIT;
        // Content cache gets a smaller budget (index.ts:243).
        let content_limit = std::cmp::max(64, limit / 5);
        Self {
            node_cache: LruCache::new(limit),
            file_cache: LruCache::new(content_limit),
            source_facts_cache: LruCache::new(content_limit),
            import_mapping_cache: LruCache::new(limit),
            re_export_cache: LruCache::new(limit),
            name_cache: LruCache::new(limit),
            lower_name_cache: LruCache::new(limit),
            qualified_name_cache: LruCache::new(limit),
            function_scopes_cache: LruCache::new(limit),
            file_methods_cache: LruCache::new(limit),
            head_rows: HashMap::new(),
            name_matcher_tables: None,
            project_aliases: None,
            dir_aliases: HashMap::new(),
            go_module: None,
            go_modules: None,
            rust_crates: None,
            cargo_workspace_crates: None,
            workspace_packages: None,
            manifest_scopes: HashMap::new(),
            all_files: None,
            declared_dependencies: None,
            files_by_basename: None,
            file_exists: HashMap::new(),
            indexed_files: None,
            python_write_index: None,
            cpp_namespace_tables: None,
            kotlin_tables: None,
            spring_tables: None,
            drupal_tables: None,
            scala_tables: None,
            csharp_tables: None,
            member_tables: None,
            ruby_tables: None,
            php_tables: None,
            lua_tables: None,
            dart_tables: None,
            dart_libraries: None,
            patterns: std::collections::VecDeque::new(),
            nodes_by_id: LruCache::new(NODE_BY_ID_MEMO_LIMIT),
            regexes: LruCache::new(REGEX_MEMO_LIMIT),
            cfml_tables: None,
            swift_tables: None,
            objc_tables: None,
            go_tables: None,
            rust_tables: None,
            solidity_tables: None,
            route_tables: None,
            class_expressions: None,
        }
    }
}

impl<'a> StoreResolutionContext<'a> {
    /// Build a context over `store` rooted at `project_root`.
    pub fn new(store: &'a Store, project_root: impl Into<String>) -> Self {
        Self {
            store,
            project_root: project_root.into(),
            max_file_size: codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
            caches: RefCell::new(Caches::new()),
            recorded_heads_stale: None,
            recorded_bridge_stale: None,
            recorded_namespace_tables: None,
            bridge_rows: std::cell::OnceCell::new(),
            lua_loaders: codegraph_extract::LuaLoaders::empty(),
            hides_mocks: false,
            twin: std::cell::OnceCell::new(),
            hides_class_expressions: false,
            class_expression_twin: std::cell::OnceCell::new(),
            indexed_files_read_once: false,
        }
    }

    /// The twin [`ResolutionContext::mockless_view`] answers with: this
    /// context's settings over caches of its own, so every table it derives
    /// reads the lookups without the mocks. Written out field by field: a
    /// new setting must say whether the twin keeps it.
    fn mockless_twin(&self) -> Self {
        Self {
            store: self.store,
            project_root: self.project_root.clone(),
            max_file_size: self.max_file_size,
            caches: RefCell::new(Caches::new()),
            recorded_heads_stale: self.recorded_heads_stale.clone(),
            recorded_bridge_stale: self.recorded_bridge_stale.clone(),
            recorded_namespace_tables: self.recorded_namespace_tables.clone(),
            bridge_rows: std::cell::OnceCell::new(),
            lua_loaders: Arc::clone(&self.lua_loaders),
            hides_mocks: true,
            twin: std::cell::OnceCell::new(),
            hides_class_expressions: false,
            class_expression_twin: std::cell::OnceCell::new(),
            indexed_files_read_once: self.indexed_files_read_once,
        }
    }

    /// The twin [`ResolutionContext::class_expression_free_view`] answers
    /// with: this context's settings, the mocks it hides included, over
    /// caches of its own, so every table it derives reads the lookups
    /// without the class expressions. Written out field by field: a new
    /// setting must say whether the twin keeps it.
    fn class_expression_free_twin(&self) -> Self {
        Self {
            store: self.store,
            project_root: self.project_root.clone(),
            max_file_size: self.max_file_size,
            caches: RefCell::new(Caches::new()),
            recorded_heads_stale: self.recorded_heads_stale.clone(),
            recorded_bridge_stale: self.recorded_bridge_stale.clone(),
            recorded_namespace_tables: self.recorded_namespace_tables.clone(),
            bridge_rows: std::cell::OnceCell::new(),
            lua_loaders: Arc::clone(&self.lua_loaders),
            hides_mocks: self.hides_mocks,
            twin: std::cell::OnceCell::new(),
            hides_class_expressions: true,
            class_expression_twin: std::cell::OnceCell::new(),
            indexed_files_read_once: self.indexed_files_read_once,
        }
    }

    /// The graph's named class expressions, `None` when it has none: read
    /// from the store, so every twin finds the same.
    fn class_expressions(&self) -> Option<Arc<ClassExpressions>> {
        if let Some(cached) = self.caches.borrow().class_expressions.clone() {
            return cached;
        }
        let shared =
            |nodes: Vec<Node>| -> Vec<Arc<Node>> { nodes.into_iter().map(Arc::new).collect() };
        let classes = shared(
            self.store
                .nodes_of_kinds_in_languages(
                    &[NodeKind::Class],
                    &crate::js_class_expressions::CLASS_EXPRESSION_REF_LANGUAGES,
                )
                .unwrap_or_default(),
        );
        let built = ClassExpressions::of(
            &classes,
            |file| shared(self.store.nodes_by_file_path(file).unwrap_or_default()),
            |name| shared(self.store.nodes_by_name(name).unwrap_or_default()),
            |file| self.source_facts(file),
        )
        .map(Arc::new);
        self.caches.borrow_mut().class_expressions = Some(built.clone());
        built
    }

    /// The class expressions this context hides, when it is a
    /// class-expression-free twin.
    fn hidden_class_expressions_here(&self) -> Option<Arc<ClassExpressions>> {
        if self.hides_class_expressions {
            self.class_expressions()
        } else {
            None
        }
    }

    /// `nodes` without the nodes of manual mocks, when this context hides
    /// them, and without `hidden`'s class expressions and their members.
    fn without_mocks<N: Borrow<Node>>(
        &self,
        mut nodes: Vec<N>,
        hidden: Option<&ClassExpressions>,
    ) -> Vec<N> {
        if self.hides_mocks {
            nodes.retain(|node| !is_manual_mock_path(&node.borrow().file_path));
        }
        if let Some(hidden) = hidden {
            nodes.retain(|node| !hidden.hides(node.borrow()));
        }
        nodes
    }

    /// `nodes` of `file_path` without `hidden`'s class expressions and their
    /// members, when the file holds one.
    fn without_class_expressions_in(
        nodes: Vec<Arc<Node>>,
        file_path: &str,
        hidden: Option<&ClassExpressions>,
    ) -> Vec<Arc<Node>> {
        match hidden {
            Some(hidden) if hidden.holds_file(file_path) => nodes
                .into_iter()
                .filter(|node| !hidden.hides(node))
                .collect(),
            _ => nodes,
        }
    }

    /// Resolve Lua `require`s and loader calls under the addressed
    /// project's custom Lua module settings (#1617): its module roots are
    /// looked in first, and a literal is read as a file path as written too.
    #[must_use]
    pub fn with_lua_loaders(mut self, lua_loaders: Arc<codegraph_extract::LuaLoaders>) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.lua_loaders = lua_loaders;
        self
    }

    /// Read files up to the addressed project's extraction limit
    /// (`indexing.max_file_size`) instead of the default one.
    #[must_use]
    pub fn with_max_file_size(mut self, max_file_size: u64) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.max_file_size = max_file_size;
        self
    }

    /// Answer [`ResolutionContext::is_indexed_file`] from the files table's
    /// paths, read once the first time it is asked, instead of one query
    /// per candidate path. Only for a context whose store writes no file row
    /// while it is alive (a pass that only resolves): the answers are the
    /// queries' as long as the table holds the same paths.
    #[must_use]
    pub fn with_indexed_files_read_once(mut self) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.indexed_files_read_once = true;
        self
    }

    /// Trust the store's class-head rows (`class_heads:<path>`) for every
    /// file but `stale`, the files a sync changed since they were written
    /// (W5-08): a declaration's own head is then read from its file's row,
    /// when the row holds one answer for it, instead of the file.
    #[must_use]
    pub fn with_recorded_class_heads(
        mut self,
        stale: Option<Arc<std::collections::HashSet<String>>>,
    ) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.recorded_heads_stale = stale;
        self
    }

    /// Trust the store's bridge-facts rows (`rn_bridge_surface:<path>`) for
    /// every indexed file but `stale`, the files a sync changed since they
    /// were written (W7-21): the React Native and Expo bridges then read a
    /// file's facts from its row, and an indexed file without one holds
    /// none, instead of reading every file's text.
    #[must_use]
    pub fn with_recorded_bridge_rows(
        mut self,
        stale: Option<Arc<std::collections::HashSet<String>>>,
    ) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.recorded_bridge_stale = stale;
        self
    }

    /// Answer the C/C++ namespace tables with `tables`, which a sync built
    /// from its namespace rows (the unchanged files' as stored, the changed
    /// files' new ones), instead of reading every file's text the first time
    /// a pass asks: the rows record what the tables read of each file.
    #[must_use]
    pub fn with_recorded_namespace_tables(
        mut self,
        tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    ) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.recorded_namespace_tables = tables;
        self
    }

    fn recorded_bridge_rows(&self) -> Arc<BridgeRows> {
        use crate::frameworks::react_native::{BridgeFacts, ROW_KEY_PREFIX};
        Arc::clone(self.bridge_rows.get_or_init(|| {
            Arc::new(
                self.store
                    .project_metadata_with_prefix(ROW_KEY_PREFIX)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(key, value)| {
                        let path = key.strip_prefix(ROW_KEY_PREFIX)?.to_string();
                        Some((path, Arc::new(BridgeFacts::decode(&value)?)))
                    })
                    .collect(),
            )
        }))
    }

    /// Drop all caches (`clearCaches`, `index.ts:313-324`). Called between
    /// resolution passes so the conformance pass sees freshly persisted edges.
    pub fn clear_caches(&self) {
        let mut c = self.caches.borrow_mut();
        c.node_cache.clear();
        c.file_cache.clear();
        c.source_facts_cache.clear();
        c.import_mapping_cache.clear();
        c.re_export_cache.clear();
        c.name_cache.clear();
        c.lower_name_cache.clear();
        c.qualified_name_cache.clear();
        c.all_files = None;
        c.files_by_basename = None;
        c.file_exists.clear();
        c.indexed_files = None;
        c.python_write_index = None;
        c.cpp_namespace_tables = None;
        c.kotlin_tables = None;
        c.spring_tables = None;
        c.drupal_tables = None;
        c.scala_tables = None;
        c.csharp_tables = None;
        c.member_tables = None;
        c.ruby_tables = None;
        c.php_tables = None;
        c.lua_tables = None;
        c.dart_tables = None;
        c.dart_libraries = None;
        c.patterns.clear();
        c.nodes_by_id.clear();
        c.regexes.clear();
        c.cfml_tables = None;
        c.swift_tables = None;
        c.objc_tables = None;
        c.go_tables = None;
        c.rust_tables = None;
        c.solidity_tables = None;
        c.class_expressions = None;
        drop(c);
        if let Some(Some(twin)) = self.twin.get() {
            twin.clear_caches();
        }
        if let Some(twin) = self.class_expression_twin.get() {
            twin.clear_caches();
        }
    }

    fn cached_all_files(&self) -> Arc<Vec<String>> {
        if let Some(files) = self.caches.borrow().all_files.clone() {
            return files;
        }
        let files = Arc::new(
            self.store
                .all_files()
                .map(|files| files.into_iter().map(|file| file.path).collect())
                .unwrap_or_default(),
        );
        self.caches.borrow_mut().all_files = Some(Arc::clone(&files));
        files
    }

    fn cached_files_by_basename(&self, basename: &str) -> Arc<Vec<String>> {
        if let Some(index) = self.caches.borrow().files_by_basename.as_ref() {
            return index
                .get(basename)
                .cloned()
                .unwrap_or_else(|| Arc::new(Vec::new()));
        }

        let mut index: HashMap<String, Vec<String>> = HashMap::new();
        for file in self.cached_all_files().iter() {
            let name = file
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(file.as_str())
                .to_string();
            index.entry(name).or_default().push(file.clone());
        }
        let index: HashMap<String, Arc<Vec<String>>> = index
            .into_iter()
            .map(|(name, files)| (name, Arc::new(files)))
            .collect();
        let result = index
            .get(basename)
            .cloned()
            .unwrap_or_else(|| Arc::new(Vec::new()));
        self.caches.borrow_mut().files_by_basename = Some(index);
        result
    }
}

impl ResolutionContext for StoreResolutionContext<'_> {
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
        self.get_nodes_in_file_shared(file_path)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_in_file_shared(&self, file_path: &str) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.node_cache.get(file_path) {
            return cached;
        }
        let result: Vec<Arc<Node>> = Self::without_class_expressions_in(
            self.store
                .nodes_by_file_path(file_path)
                .unwrap_or_default()
                .into_iter()
                .map(Arc::new)
                .collect(),
            file_path,
            hidden.as_deref(),
        );
        c.node_cache.set(file_path.to_string(), result.clone());
        result
    }

    fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
        self.get_nodes_by_name_shared(name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_name_shared(&self, name: &str) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.name_cache.get(name) {
            return cached;
        }
        let mut result = self.without_mocks(
            self.store.nodes_by_name(name).unwrap_or_default(),
            hidden.as_deref(),
        );
        order_candidates(&mut result);
        let result: Vec<Arc<Node>> = result.into_iter().map(Arc::new).collect();
        c.name_cache.set(name.to_string(), result.clone());
        result
    }

    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
        self.get_nodes_by_qualified_name_shared(qualified_name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_qualified_name_shared(&self, qualified_name: &str) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.qualified_name_cache.get(qualified_name) {
            return cached;
        }
        let mut result = self.without_mocks(
            self.store
                .nodes_by_qualified_name(qualified_name)
                .unwrap_or_default(),
            hidden.as_deref(),
        );
        order_candidates(&mut result);
        let result: Vec<Arc<Node>> = result.into_iter().map(Arc::new).collect();
        c.qualified_name_cache
            .set(qualified_name.to_string(), result.clone());
        result
    }

    fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
        let hidden = self.hidden_class_expressions_here();
        self.without_mocks(
            self.store.nodes_by_kind(kind).unwrap_or_default(),
            hidden.as_deref(),
        )
    }

    fn get_nodes_by_kind_shared(&self, kind: NodeKind) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        self.without_mocks(
            self.store.nodes_by_kind(kind).unwrap_or_default(),
            hidden.as_deref(),
        )
        .into_iter()
        .map(Arc::new)
        .collect()
    }

    fn get_nodes_by_kind_in_languages_shared(
        &self,
        kind: NodeKind,
        languages: &[Language],
    ) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        self.without_mocks(
            self.store
                .nodes_of_kinds_in_languages(&[kind], languages)
                .unwrap_or_default(),
            hidden.as_deref(),
        )
        .into_iter()
        .map(Arc::new)
        .collect()
    }

    fn get_methods_named_shared(
        &self,
        language: Language,
        key: crate::types::MethodKey,
        names: &[String],
    ) -> Vec<Arc<Node>> {
        let found = match key {
            crate::types::MethodKey::Name => self.store.methods_named(language, names),
            crate::types::MethodKey::FirstKeyword => {
                self.store.methods_by_first_keyword(language, names)
            }
        };
        let hidden = self.hidden_class_expressions_here();
        self.without_mocks(found.unwrap_or_default(), hidden.as_deref())
            .into_iter()
            .map(Arc::new)
            .collect()
    }

    fn bridge_facts_of_files(
        &self,
        files: &[String],
    ) -> Vec<(String, Arc<crate::frameworks::react_native::BridgeFacts>)> {
        let Some(stale) = self.recorded_bridge_stale.as_ref() else {
            return crate::frameworks::react_native::bridge_facts_from_text(self, files);
        };
        let rows = self.recorded_bridge_rows();
        let indexed = self.get_all_files_shared();
        // A row stands for an indexed file the sync did not change; the
        // others are read.
        let trusted = |file: &String| !stale.contains(file) && indexed.binary_search(file).is_ok();
        let unread: Vec<String> = files
            .iter()
            .filter(|file| !trusted(file))
            .cloned()
            .collect();
        let mut read: HashMap<String, Arc<crate::frameworks::react_native::BridgeFacts>> =
            crate::frameworks::react_native::bridge_facts_from_text(self, &unread)
                .into_iter()
                .collect();
        files
            .iter()
            .filter_map(|file| {
                let facts = if trusted(file) {
                    rows.get(file).map(Arc::clone)
                } else {
                    read.remove(file)
                };
                facts.map(|facts| (file.clone(), facts))
            })
            .collect()
    }

    fn known_node_names(&self) -> Vec<String> {
        self.store.all_node_names().unwrap_or_default()
    }

    fn file_exists(&self, file_path: &str) -> bool {
        if let Some(&exists) = self.caches.borrow().file_exists.get(file_path) {
            return exists;
        }
        // Known-file fast path then filesystem fallback (index.ts:358-374).
        // The store is the index of known files. Import resolution asks
        // `is_indexed_file` of its candidates instead (W7-27), so only the
        // callers that are not import resolution read the fallback.
        let normalized = file_path.replace('\\', "/");
        let exists = self.store.file_by_path(file_path).ok().flatten().is_some()
            || (normalized != file_path
                && self
                    .store
                    .file_by_path(&normalized)
                    .ok()
                    .flatten()
                    .is_some())
            || pathutil::lexical_path_within_root(&self.project_root, file_path)
                .is_some_and(|full_path| full_path.exists());
        let mut c = self.caches.borrow_mut();
        if c.file_exists.len() >= FILE_EXISTS_MEMO_LIMIT {
            c.file_exists.clear();
        }
        c.file_exists.insert(file_path.to_string(), exists);
        exists
    }

    fn is_indexed_file(&self, file_path: &str) -> bool {
        let normalized = file_path.replace('\\', "/");
        if self.indexed_files_read_once {
            let cached = self.caches.borrow().indexed_files.clone();
            let paths = cached.unwrap_or_else(|| {
                let paths: Arc<std::collections::HashSet<String>> = Arc::new(
                    self.store
                        .file_paths()
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                );
                self.caches.borrow_mut().indexed_files = Some(Arc::clone(&paths));
                paths
            });
            return paths.contains(&normalized);
        }
        self.store
            .file_by_path(&normalized)
            .ok()
            .flatten()
            .is_some()
    }

    fn read_file(&self, file_path: &str) -> Option<String> {
        self.read_file_shared(file_path)
            .map(|content| content.to_string())
    }

    fn read_file_shared(&self, file_path: &str) -> Option<Arc<str>> {
        let mut c = self.caches.borrow_mut();
        if c.file_cache.has(&file_path.to_string()) {
            return c.file_cache.get(file_path).flatten();
        }
        // A stored row or a candidate that leaves the root lexically is not
        // read (S1f): a swapped-in index names any path it likes.
        let content: Option<Arc<str>> =
            pathutil::lexical_path_within_root(&self.project_root, file_path)
                .and_then(|full_path| read_source_file(&full_path, file_path, self.max_file_size))
                .map(Arc::from);
        c.file_cache.set(file_path.to_string(), content.clone());
        content
    }

    /// The files the content cache lacks are read in parallel, a batch at a
    /// time (W7-19a): a pass that searches every indexed file, as Express's
    /// mount pass does on each sync, then waits for the slowest worker's
    /// share of the reads rather than for all of them. A cached file answers
    /// from the cache, as [`Self::read_file_shared`] does; a match is cached
    /// as it caches it, in `files`' order, and a file that does not match is
    /// not kept, so a batch is all the text held at once.
    fn files_containing(&self, files: &[String], needles: &[&str]) -> Vec<String> {
        let root = self.project_root.as_str();
        let max_file_size = self.max_file_size;
        let mut matches = Vec::new();
        for batch in files.chunks(FILES_CONTAINING_BATCH) {
            let cached: Vec<Option<Option<Arc<str>>>> = {
                let mut c = self.caches.borrow_mut();
                batch
                    .iter()
                    .map(|file| {
                        c.file_cache
                            .has(file.as_str())
                            .then(|| c.file_cache.get(file.as_str()).flatten())
                    })
                    .collect()
            };
            let contents: Vec<(Option<Arc<str>>, bool)> = batch
                .par_iter()
                .zip(cached.into_par_iter())
                .map(|(file, cached)| match cached {
                    Some(content) => (content, true),
                    None => (
                        pathutil::lexical_path_within_root(root, file)
                            .and_then(|full| read_source_file(&full, file, max_file_size))
                            .map(Arc::from),
                        false,
                    ),
                })
                .collect();
            let mut c = self.caches.borrow_mut();
            for (file, (content, was_cached)) in batch.iter().zip(contents) {
                if !content
                    .as_deref()
                    .is_some_and(|content| needles.iter().any(|needle| content.contains(needle)))
                {
                    continue;
                }
                if !was_cached {
                    c.file_cache.set(file.clone(), content);
                }
                matches.push(file.clone());
            }
        }
        matches
    }

    fn source_facts(&self, file_path: &str) -> Option<Arc<SourceFacts>> {
        {
            let mut c = self.caches.borrow_mut();
            if c.source_facts_cache.has(&file_path.to_string()) {
                return c.source_facts_cache.get(file_path).flatten();
            }
        }
        let facts = self
            .read_file_shared(file_path)
            .map(|source| Arc::new(SourceFacts::new(source)));
        self.caches
            .borrow_mut()
            .source_facts_cache
            .set(file_path.to_string(), facts.clone());
        facts
    }

    fn get_project_root(&self) -> &str {
        &self.project_root
    }

    fn max_file_size(&self) -> u64 {
        self.max_file_size
    }

    fn get_all_files(&self) -> Vec<String> {
        self.cached_all_files().as_ref().clone()
    }

    fn get_all_files_shared(&self) -> Arc<Vec<String>> {
        self.cached_all_files()
    }

    fn declared_dependencies(&self) -> Arc<std::collections::BTreeSet<String>> {
        if let Some(names) = self.caches.borrow().declared_dependencies.clone() {
            return names;
        }
        let names = Arc::new(crate::frameworks::package_deps::declared_dependencies(self));
        self.caches.borrow_mut().declared_dependencies = Some(names.clone());
        names
    }

    fn get_files_by_basename_shared(&self, basename: &str) -> Arc<Vec<String>> {
        self.cached_files_by_basename(basename)
    }

    fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
        self.get_nodes_by_lower_name_shared(lower_name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_lower_name_shared(&self, lower_name: &str) -> Vec<Arc<Node>> {
        let hidden = self.hidden_class_expressions_here();
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.lower_name_cache.get(lower_name) {
            return cached;
        }
        let mut result = self.without_mocks(
            self.store
                .nodes_by_lower_name(lower_name)
                .unwrap_or_default(),
            hidden.as_deref(),
        );
        order_candidates(&mut result);
        let result: Vec<Arc<Node>> = result.into_iter().map(Arc::new).collect();
        c.lower_name_cache
            .set(lower_name.to_string(), result.clone());
        result
    }

    fn get_node_by_id(&self, id: &str) -> Option<Node> {
        self.get_node_by_id_shared(id)
            .map(|node| node.as_ref().clone())
    }

    fn get_node_by_id_shared(&self, id: &str) -> Option<Arc<Node>> {
        if let Some(node) = self.caches.borrow_mut().nodes_by_id.get(id) {
            return node;
        }
        let node = self.store.node_by_id(id).ok().flatten().map(Arc::new);
        self.caches
            .borrow_mut()
            .nodes_by_id
            .set(id.to_string(), node.clone());
        node
    }

    fn get_supertypes(&self, type_name: &str, language: Language) -> Vec<String> {
        // Union implements/extends targets of every same-named type node
        // (index.ts:425-442).
        const SUPERTYPE_BEARING: [NodeKind; 7] = [
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Union,
            NodeKind::Interface,
            NodeKind::Trait,
            NodeKind::Protocol,
            NodeKind::Enum,
        ];
        let type_nodes = self
            .get_nodes_by_name_shared(type_name)
            .into_iter()
            .filter(|n| {
                n.language == language
                    // A Scala singleton inherits members though it can never be a parent.
                    && (SUPERTYPE_BEARING.contains(&n.kind) || crate::types::is_scala_singleton(n))
            })
            .collect::<Vec<_>>();
        if type_nodes.is_empty() {
            return Vec::new();
        }
        let mut supertypes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for tn in &type_nodes {
            // A Swift conformance to a type the project only extends
            // (SwiftUI's `View`) resolves to nothing, an extension being no
            // type, yet the members its extensions add are still the
            // conformer's (upstream #2107).
            if language == Language::Swift {
                for name in crate::swift_type_visibility::extended_conformances(tn, self).iter() {
                    if name != type_name {
                        supertypes.insert(name.clone());
                    }
                }
            }
            for edge_kind in [EdgeKind::Implements, EdgeKind::Extends] {
                let edges = self
                    .store
                    .edges_by_source_kind(&tn.id, Some(edge_kind))
                    .unwrap_or_default();
                for edge in edges {
                    if let Ok(Some(target)) = self.store.node_by_id(&edge.target) {
                        if !target.name.is_empty() && target.name != type_name {
                            supertypes.insert(target.name);
                        }
                    }
                }
            }
        }
        supertypes.into_iter().collect()
    }

    fn reads_supertype_nodes(&self) -> bool {
        true
    }

    fn get_supertype_nodes(&self, id: &str) -> Vec<Arc<Node>> {
        let mut edges = Vec::new();
        for edge_kind in [EdgeKind::Implements, EdgeKind::Extends] {
            edges.extend(
                self.store
                    .edges_by_source_kind(id, Some(edge_kind))
                    .unwrap_or_default(),
            );
        }
        // In the order the clauses write them, whatever order the rows were
        // inserted in: a sync re-creates only some of a node's edges.
        edges.sort_by(|a, b| {
            (a.line, a.col, &a.target, a.kind.as_str()).cmp(&(
                b.line,
                b.col,
                &b.target,
                b.kind.as_str(),
            ))
        });
        edges
            .iter()
            .filter_map(|edge| self.get_node_by_id_shared(&edge.target))
            .collect()
    }

    fn reads_superclass_nodes(&self) -> bool {
        true
    }

    fn get_superclass_nodes(&self, id: &str) -> Vec<Arc<Node>> {
        let mut edges = self
            .store
            .edges_by_source_kind(id, Some(EdgeKind::Extends))
            .unwrap_or_default();
        edges.sort_by(|a, b| (a.line, a.col, &a.target).cmp(&(b.line, b.col, &b.target)));
        edges
            .iter()
            .filter_map(|edge| self.get_node_by_id_shared(&edge.target))
            .collect()
    }

    fn get_import_mappings(&self, file_path: &str, language: Language) -> Vec<ImportMapping> {
        self.get_import_mappings_shared(file_path, language)
            .as_ref()
            .clone()
    }

    fn get_import_mappings_shared(
        &self,
        file_path: &str,
        language: Language,
    ) -> Arc<Vec<ImportMapping>> {
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.import_mapping_cache.get(file_path) {
            return cached;
        }
        drop(c);
        let mappings = if language == Language::Python {
            // Both readers use the Python comment stripper. Share the
            // masked text only for the same source. Independent LRU
            // eviction may otherwise have left an older view in memory.
            self.read_file_shared(file_path).map(|text| {
                if let Some(facts) = self.source_facts(file_path)
                    && facts.source() == text.as_ref()
                {
                    import_resolver::python_imports_in_code(facts.python_comment_free().0)
                } else {
                    import_resolver::extract_import_mappings(&text, language)
                }
            })
        } else {
            self.read_file(file_path)
                .map(|text| import_resolver::extract_import_mappings(&text, language))
        }
        .unwrap_or_default();
        let mappings = Arc::new(mappings);
        self.caches
            .borrow_mut()
            .import_mapping_cache
            .set(file_path.to_string(), Arc::clone(&mappings));
        mappings
    }

    fn get_project_aliases(&self) -> Option<AliasMap> {
        let mut c = self.caches.borrow_mut();
        if c.project_aliases.is_none() {
            let loaded = load_project_aliases(&self.project_root);
            c.project_aliases = Some(loaded);
        }
        c.project_aliases.clone().flatten()
    }

    fn get_nearest_aliases(&self, from_file: &str) -> Option<AliasMap> {
        let walk = crate::path_aliases::nearest_alias_walk(from_file);
        let mut walked = Vec::new();
        let mut found = None;
        for dir in walk {
            if let Some(hit) = self.caches.borrow().dir_aliases.get(dir) {
                found = hit.clone();
                break;
            }
            walked.push(dir);
            if let Some(aliases) =
                load_directory_aliases(&std::path::Path::new(&self.project_root).join(dir))
            {
                found = Some(aliases);
                break;
            }
        }
        let mut c = self.caches.borrow_mut();
        for dir in walked {
            c.dir_aliases.insert(dir.to_string(), found.clone());
        }
        found
    }

    fn get_workspace_packages(&self) -> Option<WorkspacePackages> {
        let mut c = self.caches.borrow_mut();
        if c.workspace_packages.is_none() {
            let loaded = load_workspace_packages(&self.project_root);
            c.workspace_packages = Some(loaded);
        }
        c.workspace_packages.clone().flatten()
    }

    fn python_write_index(&self) -> Arc<crate::python_globals::PythonWriteIndex> {
        if let Some(index) = self.caches.borrow().python_write_index.clone() {
            return index;
        }
        let index = Arc::new(crate::python_globals::PythonWriteIndex::build(self));
        self.caches.borrow_mut().python_write_index = Some(Arc::clone(&index));
        index
    }

    fn cpp_namespace_tables(&self) -> Arc<crate::cpp_namespaces::CppNamespaceTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .cpp_namespace_tables
                .get_or_insert_with(|| {
                    self.recorded_namespace_tables.clone().unwrap_or_else(|| {
                        Arc::new(crate::cpp_namespaces::CppNamespaceTables::new())
                    })
                }),
        )
    }

    fn kotlin_tables(&self) -> Arc<crate::kotlin_scope::KotlinTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .kotlin_tables
                .get_or_insert_with(|| Arc::new(crate::kotlin_scope::KotlinTables::new())),
        )
    }

    fn spring_tables(&self) -> Arc<crate::frameworks::spring::SpringTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .spring_tables
                .get_or_insert_with(|| Arc::new(crate::frameworks::spring::SpringTables::new())),
        )
    }

    fn drupal_tables(&self) -> Arc<crate::frameworks::drupal::DrupalTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .drupal_tables
                .get_or_insert_with(|| Arc::new(crate::frameworks::drupal::DrupalTables::new())),
        )
    }

    fn scala_tables(&self) -> Arc<crate::scala_scope::ScalaTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .scala_tables
                .get_or_insert_with(|| Arc::new(crate::scala_scope::ScalaTables::new())),
        )
    }

    fn csharp_tables(&self) -> Arc<crate::csharp_types::CsharpTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .csharp_tables
                .get_or_insert_with(|| Arc::new(crate::csharp_types::CsharpTables::new())),
        )
    }

    fn member_tables(&self) -> Arc<crate::member_types::MemberTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .member_tables
                .get_or_insert_with(|| Arc::new(crate::member_types::MemberTables::new())),
        )
    }

    fn ruby_tables(&self) -> Arc<crate::ruby_scope::RubyTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .ruby_tables
                .get_or_insert_with(|| Arc::new(crate::ruby_scope::RubyTables::new())),
        )
    }

    fn php_tables(&self) -> Arc<crate::php_scope::PhpTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .php_tables
                .get_or_insert_with(|| Arc::new(crate::php_scope::PhpTables::new())),
        )
    }

    fn lua_tables(&self) -> Arc<crate::lua_scope::LuaTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .lua_tables
                .get_or_insert_with(|| Arc::new(crate::lua_scope::LuaTables::new())),
        )
    }

    fn lua_loaders(&self) -> &codegraph_extract::LuaLoaders {
        &self.lua_loaders
    }

    fn dart_tables(&self) -> Arc<crate::dart_scope::DartTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .dart_tables
                .get_or_insert_with(|| Arc::new(crate::dart_scope::DartTables::new())),
        )
    }

    fn dart_libraries(&self) -> Arc<crate::dart_libraries::DartLibraries> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .dart_libraries
                .get_or_insert_with(|| Arc::new(crate::dart_libraries::DartLibraries::new())),
        )
    }

    fn compiled_patterns(
        &self,
        key: &str,
        build: &dyn Fn() -> Vec<(regex::Regex, crate::name_matcher::PatternCheck)>,
    ) -> Arc<Vec<(regex::Regex, crate::name_matcher::PatternCheck)>> {
        {
            let mut c = self.caches.borrow_mut();
            if let Some(at) = c.patterns.iter().position(|(k, _)| k == key)
                && let Some(entry) = c.patterns.remove(at)
            {
                let set = Arc::clone(&entry.1);
                c.patterns.push_back(entry);
                return set;
            }
        }
        let set = Arc::new(build());
        let mut c = self.caches.borrow_mut();
        while c.patterns.len() >= PATTERN_MEMO_LIMIT {
            c.patterns.pop_front();
        }
        c.patterns.push_back((key.to_string(), Arc::clone(&set)));
        set
    }

    fn compiled_regex(&self, pattern: &str) -> Option<regex::Regex> {
        if let Some(compiled) = self.caches.borrow_mut().regexes.get(pattern) {
            return compiled;
        }
        let compiled = regex::Regex::new(pattern).ok();
        self.caches
            .borrow_mut()
            .regexes
            .set(pattern.to_string(), compiled.clone());
        compiled
    }

    fn cfml_tables(&self) -> Arc<crate::cfml_scope::CfmlTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .cfml_tables
                .get_or_insert_with(|| Arc::new(crate::cfml_scope::CfmlTables::new())),
        )
    }

    fn swift_tables(&self) -> Arc<crate::swift_type_visibility::SwiftTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .swift_tables
                .get_or_insert_with(|| Arc::new(crate::swift_type_visibility::SwiftTables::new())),
        )
    }

    fn objc_tables(&self) -> Arc<crate::objc_scope::ObjcTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .objc_tables
                .get_or_insert_with(|| Arc::new(crate::objc_scope::ObjcTables::new())),
        )
    }

    fn go_tables(&self) -> Arc<crate::go_packages::GoTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .go_tables
                .get_or_insert_with(|| Arc::new(crate::go_packages::GoTables::new())),
        )
    }

    fn rust_tables(&self) -> Arc<crate::rust_modules::RustTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .rust_tables
                .get_or_insert_with(|| Arc::new(crate::rust_modules::RustTables::new())),
        )
    }

    fn solidity_tables(&self) -> Arc<crate::solidity_scope::SolidityTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .solidity_tables
                .get_or_insert_with(|| Arc::new(crate::solidity_scope::SolidityTables::new())),
        )
    }

    fn route_tables(&self) -> Arc<crate::frameworks::route_href::RouteTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .route_tables
                .get_or_insert_with(Default::default),
        )
    }

    fn enclosing_function_lines(
        &self,
        file_path: &str,
        qualified: &str,
        start: i64,
        end: i64,
    ) -> Option<(i64, i64)> {
        self.file_callables(file_path)
            .first_enclosing(qualified, start, end)
    }

    fn file_callables(&self, file_path: &str) -> Arc<crate::name_matcher::FileCallables> {
        let cached = self
            .caches
            .borrow_mut()
            .function_scopes_cache
            .get(file_path);
        if let Some(callables) = cached {
            return callables;
        }
        // Only the file's functions and methods, by start line: the rows the
        // index keeps (W5-08).
        let hidden = self.hidden_class_expressions_here();
        let nodes: Vec<Arc<Node>> = Self::without_class_expressions_in(
            self.store
                .callables_by_file_path(file_path)
                .unwrap_or_default()
                .into_iter()
                .map(Arc::new)
                .collect(),
            file_path,
            hidden.as_deref(),
        );
        let callables = Arc::new(crate::name_matcher::FileCallables::of(&nodes));
        self.caches
            .borrow_mut()
            .function_scopes_cache
            .set(file_path.to_string(), Arc::clone(&callables));
        callables
    }

    fn file_methods(&self, file_path: &str) -> Arc<crate::name_matcher::FileMethods> {
        let cached = self.caches.borrow_mut().file_methods_cache.get(file_path);
        if let Some(methods) = cached {
            return methods;
        }
        // Only the file's methods, in the order its every node is listed
        // (the same index walk): the rows the methods keep (W5-08).
        let hidden = self.hidden_class_expressions_here();
        let nodes: Vec<Arc<Node>> = Self::without_class_expressions_in(
            self.store
                .methods_by_file_path(file_path)
                .unwrap_or_default()
                .into_iter()
                .map(Arc::new)
                .collect(),
            file_path,
            hidden.as_deref(),
        );
        let methods = Arc::new(crate::name_matcher::FileMethods::of(&nodes));
        self.caches
            .borrow_mut()
            .file_methods_cache
            .set(file_path.to_string(), Arc::clone(&methods));
        methods
    }

    fn recorded_heads(&self, class: &Node) -> Option<Vec<String>> {
        let stale = self.recorded_heads_stale.as_ref()?;
        if stale.contains(&class.file_path) {
            return None;
        }
        let cached = self
            .caches
            .borrow()
            .head_rows
            .get(&class.file_path)
            .cloned();
        let row = match cached {
            Some(row) => row,
            None => {
                let row = self
                    .store
                    .get_project_metadata(&crate::class_heads::row_key(&class.file_path))
                    .ok()
                    .flatten()
                    .and_then(|value| crate::class_heads::HeadsRow::decode(&value))
                    .map(Arc::new);
                self.caches
                    .borrow_mut()
                    .head_rows
                    .insert(class.file_path.clone(), row.clone());
                row
            }
        }?;
        // The declaration's entries: one answer, or none trusted (two
        // declarations of the name whose heads differ are told apart only
        // by reading the file).
        let mut entries = row
            .entries
            .iter()
            .filter(|entry| entry.language == class.language && entry.name == class.name);
        let first = entries.next()?;
        entries
            .all(|entry| entry.heads == first.heads)
            .then(|| first.heads.clone())
    }

    fn has_callable_named(&self, qualified: &str) -> bool {
        if self.hides_mocks || self.hides_class_expressions {
            // The twin answers from its own lookup, which leaves the mocks
            // and class expressions out; the store's query reads every node.
            return self
                .get_nodes_by_qualified_name_shared(qualified)
                .iter()
                .any(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method));
        }
        self.store.has_callable_named(qualified).unwrap_or(true)
    }

    fn mockless_view(&self, from_file: &str) -> Option<&dyn ResolutionContext> {
        // A class-expression-free twin is asked after the mockless one
        // (`resolve_one_pure`), so it hides the mocks already when it must.
        if self.hides_mocks || self.hides_class_expressions {
            return None;
        }
        let twin = self
            .twin
            .get_or_init(|| {
                self.get_all_files_shared()
                    .iter()
                    .any(|file| is_manual_mock_path(file))
                    .then(|| Box::new(self.mockless_twin()))
            })
            .as_deref()?;
        if is_test_path(from_file) {
            return None;
        }
        Some(twin)
    }

    fn class_expression_free_view(&self, reference: &RefView) -> Option<&dyn ResolutionContext> {
        if self.hides_class_expressions
            || !crate::js_class_expressions::is_class_expression_ref_language(reference.language)
        {
            return None;
        }
        if !self.class_expressions()?.hides_from(reference) {
            return None;
        }
        Some(
            self.class_expression_twin
                .get_or_init(|| Box::new(self.class_expression_free_twin()))
                .as_ref(),
        )
    }

    fn hidden_class_expressions(&self) -> Option<Arc<ClassExpressions>> {
        self.hidden_class_expressions_here()
    }

    fn method_files(&self, name: &str) -> Option<Arc<std::collections::HashSet<String>>> {
        Some(crate::name_matcher::method_files_of(name, self))
    }

    fn name_matcher_tables(&self) -> Arc<crate::name_matcher::NameMatcherTables> {
        Arc::clone(
            self.caches
                .borrow_mut()
                .name_matcher_tables
                .get_or_insert_with(|| Arc::new(crate::name_matcher::NameMatcherTables::new())),
        )
    }

    fn manifest_scope(&self, dir: &str) -> Arc<ManifestScope> {
        if let Some(scope) = self.caches.borrow().manifest_scopes.get(dir) {
            return Arc::clone(scope);
        }
        // Read without holding the cache: the parent's scope and the
        // manifests' text come through this context too.
        let scope = Arc::new(read_manifest_scope(dir, self));
        self.caches
            .borrow_mut()
            .manifest_scopes
            .insert(dir.to_string(), Arc::clone(&scope));
        scope
    }

    fn get_go_module(&self) -> Option<GoModule> {
        let mut c = self.caches.borrow_mut();
        if c.go_module.is_none() {
            c.go_module = Some(load_go_module(&self.project_root));
        }
        c.go_module.clone().flatten()
    }

    fn get_go_modules(&self) -> Vec<GoModule> {
        if let Some(cached) = self.caches.borrow().go_modules.clone() {
            return cached;
        }
        let modules = load_go_modules(&self.project_root, &self.get_all_files());
        self.caches.borrow_mut().go_modules = Some(modules.clone());
        modules
    }

    fn get_rust_crates(&self) -> Arc<crate::rust_scope::RustCrates> {
        if let Some(cached) = self.caches.borrow().rust_crates.clone() {
            return cached;
        }
        let crates = Arc::new(crate::rust_scope::load_rust_crates(
            &self.project_root,
            &self.get_all_files(),
        ));
        self.caches.borrow_mut().rust_crates = Some(Arc::clone(&crates));
        crates
    }

    fn list_directories(&self, dir: &str) -> Vec<String> {
        crate::frameworks::cargo_workspace::list_directories_within(&self.project_root, dir)
    }

    fn cargo_workspace_crates(&self) -> Arc<crate::frameworks::cargo_workspace::CrateMap> {
        if let Some(cached) = self.caches.borrow().cargo_workspace_crates.clone() {
            return cached;
        }
        let crates = Arc::new(crate::frameworks::cargo_workspace::crate_map(self));
        self.caches.borrow_mut().cargo_workspace_crates = Some(Arc::clone(&crates));
        crates
    }

    fn get_re_exports(&self, file_path: &str, _language: Language) -> Vec<ReExport> {
        let mut c = self.caches.borrow_mut();
        if let Some(cached) = c.re_export_cache.get(file_path) {
            return cached;
        }
        drop(c);
        // Read in the BARREL file's own language, by its path alone
        // (index.ts:489-498): the cache is keyed on the path, so the
        // importer's language must not decide what it holds.
        let re_exports = re_export_language(file_path)
            .and_then(|language| {
                self.read_file(file_path)
                    .map(|text| import_resolver::extract_re_exports(&text, language))
            })
            .unwrap_or_default();
        self.caches
            .borrow_mut()
            .re_export_cache
            .set(file_path.to_string(), re_exports.clone());
        re_exports
    }
}

/// Shares [`is_js_family_path`] with the snapshot context.
pub(crate) fn is_js_family_path_pub(file_path: &str) -> bool {
    is_js_family_path(file_path)
}

/// The language a barrel at `file_path` has its re-exports read in, by its
/// path alone, whatever the importer's language: TypeScript for every
/// JavaScript-family file, an ArkTS `.ets` one (upstream `b635dd46`
/// index.ts:982, #1186) and a Vue, Svelte or Astro component, whose text is
/// read whole, as the module surface's digest reads it. `None` for any other
/// file, which has none. Upstream reads a component in the importer's
/// language, so whoever reads it first decides its re-exports for every
/// importer (KNOWN_DIFFS).
pub(crate) fn re_export_language(file_path: &str) -> Option<Language> {
    let lower = file_path.to_ascii_lowercase();
    (is_js_family_path(file_path)
        || [".ets", ".vue", ".svelte", ".astro"]
            .iter()
            .any(|extension| lower.ends_with(extension)))
    .then_some(Language::TypeScript)
}

/// Shares [`load_go_module`] with the snapshot context.
pub(crate) fn load_go_module_pub(project_root: &str) -> Option<GoModule> {
    load_go_module(project_root)
}

/// Shares [`load_go_modules`] with the snapshot context.
pub(crate) fn load_go_modules_pub(project_root: &str, files: &[String]) -> Vec<GoModule> {
    load_go_modules(project_root, files)
}

/// Order name-lookup candidates by `(file_path, start_line, start_column, id)`.
///
/// A full index inserts nodes file-by-file in sorted-path order, each file's
/// nodes in `(start_line, start_column)` emission order, so a candidate list read
/// back in rowid (insertion) order already follows this key. The name matcher's
/// `find_best_match` tie-break keeps the FIRST candidate of an equal score, so
/// its result silently depends on that insertion order. An incremental sync
/// re-extracts a file and re-inserts its nodes at the table end, which would flip
/// such ties; sorting every candidate list by this stable key reproduces the
/// full-index order regardless of when a node was inserted, keeping incremental
/// resolution byte-equal to `index --force`.
pub(crate) fn order_candidates<T: Borrow<Node>>(nodes: &mut [T]) {
    nodes.sort_by(|a, b| {
        let a = a.borrow();
        let b = b.borrow();
        a.file_path
            .cmp(&b.file_path)
            .then(a.start_line.cmp(&b.start_line))
            .then(a.start_column.cmp(&b.start_column))
            .then(a.id.cmp(&b.id))
    });
}

/// Matches `/\.(?:d\.ts|[cm]?tsx?|[cm]?jsx?)$/i` (index.ts:496).
fn is_js_family_path(file_path: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    lower.ends_with(".d.ts")
        || lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".cts")
        || lower.ends_with(".mts")
        || lower.ends_with(".ctsx")
        || lower.ends_with(".mtsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".cjs")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjsx")
        || lower.ends_with(".mjsx")
}

/// Load `module` path from `go.mod` at the project root
/// (mirrors `loadGoModule`, `upstream resolution/go-module.ts`).
fn load_go_module(project_root: &str) -> Option<GoModule> {
    load_go_module_in(project_root, "")
}

/// Read `path` (`relative` in the project) for resolution only if extraction
/// would index it: a regular file no larger than `max_bytes` that is not a video
/// clip named `.ts` (upstream #1553, #1910). The shared bounded reader stats it
/// first, so a dependency archive an import resolves to is never decoded and a
/// FIFO is never opened, and it decodes the text exactly as extraction does.
pub(crate) fn read_source_file(path: &Path, relative: &str, max_bytes: u64) -> Option<String> {
    match codegraph_core::source_file::read_source_file(path, relative, max_bytes)
        .ok()?
        .1
    {
        codegraph_core::source_file::SourceText::Text(text) => Some(text),
        codegraph_core::source_file::SourceText::Oversize(_)
        | codegraph_core::source_file::SourceText::MpegTransportStream
        | codegraph_core::source_file::SourceText::Unreadable(_) => None,
    }
}

/// Read the `module` line of `<project_root>/<dir>/go.mod`.
fn load_go_module_in(project_root: &str, dir: &str) -> Option<GoModule> {
    let relative = if dir.is_empty() {
        "go.mod".to_string()
    } else {
        format!("{dir}/go.mod")
    };
    let text = codegraph_core::source_file::read_regular_to_string(
        &pathutil::lexical_path_within_root(project_root, &relative)?,
        codegraph_core::source_file::CONFIG_READ_LIMIT,
    )
    .ok()?;
    go_module_path(&text).map(|module_path| GoModule {
        module_path: module_path.to_string(),
        dir: dir.to_string(),
    })
}

/// The module path a `go.mod` whose text is `text` declares, as
/// [`load_go_module_in`] reads it, the only thing it reads there: the first
/// line that starts with `module`, leading whitespace aside, and has a path
/// after it. A sync compares it to tell an edit that moves a module from one
/// that moves nothing the module readers read, such as a requirement
/// (upstream #2977).
pub fn go_module_path(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let module_path = line.trim_start().strip_prefix("module")?.trim();
        (!module_path.is_empty()).then_some(module_path)
    })
}

/// Every Go module reachable from the indexed `.go` files, nearest-`go.mod`-first
/// per file (#1521).
///
/// A multi-module layout (`a/go.mod` + `b/go.mod`, no root `go.mod`) produced NO
/// module at all before, because only `<project_root>/go.mod` was ever read; with
/// no module path, every cross-module import classified as EXTERNAL and the Go
/// cross-package resolver bailed on its first line, so such a repo got zero
/// `calls` edges across the module boundary.
///
/// Ordered by `dir` and deduplicated, so the result does not depend on the file
/// iteration order.
fn load_go_modules(project_root: &str, files: &[String]) -> Vec<GoModule> {
    let mut modules: Vec<GoModule> = go_module_inputs(files)
        .iter()
        .filter_map(|relative| {
            let dir = relative
                .strip_suffix("go.mod")
                .map_or("", |dir| dir.trim_end_matches('/'));
            load_go_module_in(project_root, dir)
        })
        .collect();
    modules.sort_by(|a, b| a.dir.cmp(&b.dir).then(a.module_path.cmp(&b.module_path)));
    modules.dedup_by(|a, b| a.dir == b.dir);
    modules
}

/// The project-relative `go.mod` paths [`load_go_modules`] reads for `files`:
/// the root's (all a Go-less project reads), and one in every directory at or
/// above an indexed `.go` file, a missing one included, sorted (W5-06 compares
/// them). A file path that could leave the project root lexically (rooted,
/// UNC, a Windows drive's, or `..` above the root) is skipped, by the rule
/// `pathutil::lexical_path_within_root` applies, and the others are read
/// normalized, so no probe leaves the root and the walk up ends.
pub fn go_module_inputs(files: &[String]) -> Vec<String> {
    let mut dirs: BTreeSet<String> = BTreeSet::from([String::new()]);
    for file in files {
        if !file.ends_with(".go") {
            continue;
        }
        let Some(file) = pathutil::lexical_relative(file) else {
            continue;
        };
        let mut dir = pathutil::dirname(&file);
        while !dir.is_empty() {
            dirs.insert(dir.clone());
            dir = pathutil::dirname(&dir);
        }
    }
    dirs.into_iter()
        .map(|dir| {
            if dir.is_empty() {
                "go.mod".to_string()
            } else {
                format!("{dir}/go.mod")
            }
        })
        .collect()
}

/// A [`StoreResolutionContext`] apart from its store: what it has read and
/// built so far, kept between the calls of a reader that holds the store
/// for one call at a time (a synthesis stage run's steps, which share the
/// stage's store behind a lock). [`Self::attach`] gives the context back
/// over the store for a call and [`StoreResolutionContext::detach`] takes it
/// apart after, so such a reader runs the context's own code, the one
/// reference resolution and every other caller run.
pub(crate) struct DetachedContext {
    project_root: String,
    max_file_size: u64,
    caches: RefCell<Caches>,
    recorded_heads_stale: Option<Arc<std::collections::HashSet<String>>>,
    recorded_bridge_stale: Option<Arc<std::collections::HashSet<String>>>,
    recorded_namespace_tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    bridge_rows: std::cell::OnceCell<Arc<BridgeRows>>,
    lua_loaders: Arc<codegraph_extract::LuaLoaders>,
    hides_mocks: bool,
    /// The mockless twin, apart from the store as this context is.
    twin: std::cell::OnceCell<Option<Box<DetachedContext>>>,
    hides_class_expressions: bool,
    /// The class-expression-free twin, apart from the store as this context
    /// is.
    class_expression_twin: std::cell::OnceCell<Box<DetachedContext>>,
    indexed_files_read_once: bool,
}

impl StoreResolutionContext<'_> {
    /// This context apart from its store, its twins with it.
    pub(crate) fn detach(self) -> DetachedContext {
        let Self {
            store: _,
            project_root,
            max_file_size,
            caches,
            recorded_heads_stale,
            recorded_bridge_stale,
            recorded_namespace_tables,
            bridge_rows,
            lua_loaders,
            hides_mocks,
            twin,
            hides_class_expressions,
            class_expression_twin,
            indexed_files_read_once,
        } = self;
        DetachedContext {
            project_root,
            max_file_size,
            caches,
            recorded_heads_stale,
            recorded_bridge_stale,
            recorded_namespace_tables,
            bridge_rows,
            lua_loaders,
            hides_mocks,
            twin: twin
                .into_inner()
                .map(|twin| twin.map(|twin| Box::new(twin.detach())))
                .map_or_else(std::cell::OnceCell::new, std::cell::OnceCell::from),
            hides_class_expressions,
            class_expression_twin: class_expression_twin
                .into_inner()
                .map(|twin| Box::new(twin.detach()))
                .map_or_else(std::cell::OnceCell::new, std::cell::OnceCell::from),
            indexed_files_read_once,
        }
    }
}

impl DetachedContext {
    /// The context again, over `store`, its twins with it.
    pub(crate) fn attach(self, store: &Store) -> StoreResolutionContext<'_> {
        let Self {
            project_root,
            max_file_size,
            caches,
            recorded_heads_stale,
            recorded_bridge_stale,
            recorded_namespace_tables,
            bridge_rows,
            lua_loaders,
            hides_mocks,
            twin,
            hides_class_expressions,
            class_expression_twin,
            indexed_files_read_once,
        } = self;
        StoreResolutionContext {
            store,
            project_root,
            max_file_size,
            caches,
            recorded_heads_stale,
            recorded_bridge_stale,
            recorded_namespace_tables,
            bridge_rows,
            lua_loaders,
            hides_mocks,
            twin: twin
                .into_inner()
                .map(|twin| twin.map(|twin| Box::new(twin.attach(store))))
                .map_or_else(std::cell::OnceCell::new, std::cell::OnceCell::from),
            hides_class_expressions,
            class_expression_twin: class_expression_twin
                .into_inner()
                .map(|twin| Box::new(twin.attach(store)))
                .map_or_else(std::cell::OnceCell::new, std::cell::OnceCell::from),
            indexed_files_read_once,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{Edge, FileRecord, NodeKind};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let mut p = std::env::temp_dir();
        p.push(format!("cg-ctx-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).expect("mkdir");
        p
    }

    fn open_store(root: &std::path::Path) -> Store {
        Store::open(&root.join("index.db")).expect("open store")
    }

    /// W7-07: a pass's routers share one set of route tables, so each
    /// router reads the route nodes once per pass, not once per call.
    #[test]
    fn a_pass_keeps_one_set_of_route_tables() {
        let root = temp_root("route-tables");
        let store = open_store(&root);
        let context = StoreResolutionContext::new(&store, root.to_string_lossy());
        assert!(Arc::ptr_eq(
            &context.route_tables(),
            &context.route_tables()
        ));
        let other = StoreResolutionContext::new(&store, root.to_string_lossy());
        assert!(!Arc::ptr_eq(&context.route_tables(), &other.route_tables()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The C/C++ namespace tables a sync builds from its rows' facts, in
    /// path order, read the project as a pass reading every file's text
    /// does: the first alias and macro definition by path wins either way,
    /// a file the tables do not read (a source's macros) adds nothing, and a
    /// recorded set is what every context the resolver builds answers.
    #[test]
    fn namespace_tables_from_the_rows_read_as_the_files_do() {
        let root = temp_root("namespace-rows");
        let store = open_store(&root);
        let files = [
            (
                "a/base.h",
                "#define NS_ALIAS realns\n#define BEGIN namespace NS_ALIAS { inline namespace v1 {\n#define END } }\nnamespace py = ::pybind11;\n",
            ),
            (
                "b/other.hpp",
                "#define BEGIN namespace other {\n#define BEGIN_FN(name) namespace name {\n#define END_FN(name) }\nnamespace py = other;\nnamespace fs = std::filesystem;\n",
            ),
            (
                "src/use.cc",
                "#define LOCAL namespace local {\nnamespace al = x;\n",
            ),
            ("src/plain.cc", "int f() { return 0; }\n"),
        ];
        for (path, text) in files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, text).unwrap();
            let mut record = file_record(path, 0);
            record.language = Language::Cpp;
            store.upsert_file(&record).unwrap();
        }
        let mut facts: Vec<(&str, crate::cpp_namespaces::CppNamespaceFacts)> = files
            .iter()
            .map(|(path, text)| (*path, crate::cpp_namespaces::facts_of(path, text)))
            .collect();
        facts.sort_by(|a, b| a.0.cmp(b.0));
        let recorded = Arc::new(crate::cpp_namespaces::CppNamespaceTables::from_facts(
            facts.iter().map(|(_, facts)| facts),
        ));
        let context = StoreResolutionContext::new(&store, root.to_string_lossy());
        let read = context.cpp_namespace_tables();
        assert!(recorded.agrees_with(&read, &context));
        assert_eq!(
            read.namespace_alias("py", &context).as_deref(),
            Some("pybind11")
        );
        // A recorded set answers, through clearing the pass's caches too.
        let trusting = StoreResolutionContext::new(&store, root.to_string_lossy())
            .with_recorded_namespace_tables(Some(Arc::clone(&recorded)));
        assert!(Arc::ptr_eq(&trusting.cpp_namespace_tables(), &recorded));
        trusting.clear_caches();
        assert!(Arc::ptr_eq(&trusting.cpp_namespace_tables(), &recorded));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A pass compiles each per-name pattern once: the second ask is the
    /// first's regex (its pattern text is the same allocation), which matches
    /// as a fresh compile does. A pattern that does not compile is `None`
    /// every time, and another pass compiles its own.
    #[test]
    fn a_pass_compiles_each_per_name_pattern_once() {
        let root = temp_root("regex-memo");
        let store = open_store(&root);
        let context = StoreResolutionContext::new(&store, root.to_string_lossy());
        let pattern = r"(?-u:\b)value\s*(?:<[^<>()]*>)?\s*\(";
        let first = context.compiled_regex(pattern).expect("compiles");
        let again = context.compiled_regex(pattern).expect("compiles");
        assert_eq!(first.as_str().as_ptr(), again.as_str().as_ptr());
        let fresh = regex::Regex::new(pattern).unwrap();
        for text in ["out.value(x)", "value <T> (", "values(", "avalue("] {
            assert_eq!(
                again.find(text).map(|m| m.range()),
                fresh.find(text).map(|m| m.range()),
                "{text}"
            );
        }
        assert!(context.compiled_regex("(unclosed").is_none());
        assert!(context.compiled_regex("(unclosed").is_none());
        let other = StoreResolutionContext::new(&store, root.to_string_lossy());
        let elsewhere = other.compiled_regex(pattern).expect("compiles");
        assert_ne!(first.as_str().as_ptr(), elsewhere.as_str().as_ptr());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn node(id: &str, name: &str, kind: NodeKind, file: &str, line: i64, col: i64) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file.to_string(),
            language: Language::TypeScript,
            start_line: line,
            end_line: line,
            start_column: col,
            end_column: col,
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

    fn file_record(path: &str, count: i64) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: "h".to_string(),
            language: Language::TypeScript,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: count,
            errors: Vec::new(),
            generated: false,
        }
    }

    #[test]
    fn python_lookup_reuses_the_same_masked_import_source() {
        let root = temp_root("python-import-view");
        let source = r##""""from fake import Ghost"""
from real import (  # 日本語
    Handler as Callback,
)
import other as outer
"##;
        std::fs::write(root.join("view.py"), source).unwrap();
        let store = open_store(&root);
        let ctx = StoreResolutionContext::new(&store, root.to_string_lossy());
        let facts = ctx.source_facts("view.py").unwrap();
        let found = ctx.get_import_mappings_shared("view.py", Language::Python);
        assert_eq!(
            *found,
            import_resolver::extract_import_mappings(source, Language::Python)
        );
        assert_eq!(found.len(), 2);
        assert!(facts.python_comments_ready());
    }

    #[test]
    fn python_lookup_does_not_borrow_a_previous_source_after_eviction() {
        let root = temp_root("python-import-move");
        let store = open_store(&root);
        let file = "view.py";
        let old = "from stale import Callback\n";
        let new = "from current import Callback\n";
        std::fs::write(root.join(file), new).unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_string_lossy());
        // Force the state of the independent caches when the text entry
        // was evicted first. The file on disk supplies the new text.
        let stale = Arc::new(SourceFacts::new(Arc::from(old)));
        let _ = stale.python_comment_free();
        ctx.caches
            .borrow_mut()
            .source_facts_cache
            .set(file.to_string(), Some(stale));
        let imports = ctx.get_import_mappings_shared(file, Language::Python);
        assert_eq!(
            *imports,
            import_resolver::extract_import_mappings(new, Language::Python)
        );
        assert_eq!(imports[0].source, "current");
    }

    #[test]
    fn is_js_family_path_matches_extensions() {
        for p in [
            "a.ts", "a.tsx", "a.d.ts", "a.cts", "a.mts", "a.js", "a.jsx", "a.cjs", "a.mjs",
        ] {
            assert!(is_js_family_path(p), "{p} should be js-family");
        }
        assert!(is_js_family_path("A.TS"));
        assert!(!is_js_family_path("a.py"));
        assert!(!is_js_family_path("a.rs"));
    }

    /// W7-24a1: an `.ets` barrel has its re-exports read as TypeScript, as
    /// the JavaScript family's are (upstream `b635dd46` index.ts:982); `.ets`
    /// stays out of the JavaScript family itself, whose other readers (the
    /// module surface, the Vue router) key on it. A Vue, Svelte or Astro
    /// component's are read as TypeScript too, by its path; any other file
    /// has none.
    #[test]
    fn w724a1_ets_barrels_read_re_exports_as_typescript() {
        for path in [
            "core/Index.ets",
            "core/INDEX.ETS",
            "a.ts",
            "a.d.ts",
            "a.mjs",
            "a.vue",
            "A.Svelte",
            "a.astro",
        ] {
            assert_eq!(
                re_export_language(path),
                Some(Language::TypeScript),
                "{path}"
            );
        }
        for path in ["a.py", "a.ets.bak", "notes.md", "a.vue.orig"] {
            assert_eq!(re_export_language(path), None, "{path}");
        }
        assert!(!is_js_family_path("core/Index.ets"));
    }

    #[test]
    fn order_candidates_sorts_by_file_line_col_id() {
        let mut nodes = vec![
            node("z", "n", NodeKind::Function, "b.ts", 5, 0),
            node("a", "n", NodeKind::Function, "a.ts", 2, 3),
            node("b", "n", NodeKind::Function, "a.ts", 2, 1),
            node("c", "n", NodeKind::Function, "a.ts", 1, 0),
        ];
        order_candidates(&mut nodes);
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["c", "b", "a", "z"]);
    }

    #[test]
    fn load_go_module_reads_module_line() {
        let root = temp_root("gomod");
        std::fs::write(root.join("go.mod"), "module example.com/proj\n\ngo 1.22\n").unwrap();
        let gm = load_go_module(root.to_str().unwrap()).expect("go module");
        assert_eq!(gm.module_path, "example.com/proj");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_go_module_none_when_absent_or_empty() {
        let root = temp_root("nogomod");
        assert!(load_go_module(root.to_str().unwrap()).is_none());
        std::fs::write(root.join("go.mod"), "module\n").unwrap();
        assert!(load_go_module(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The module path a sync compares is the one line the module readers
    /// read: the first `module` line with a path, whatever else the file
    /// holds.
    #[test]
    fn go_module_path_is_the_first_module_line_with_a_path() {
        assert_eq!(
            go_module_path("module example.com/app\n\ngo 1.22\n"),
            Some("example.com/app")
        );
        assert_eq!(
            go_module_path(
                "// a comment\r\n  module\texample.com/app  \r\n\ngo 1.22\n\nrequire golang.org/x/text v0.14.0\n"
            ),
            Some("example.com/app")
        );
        assert_eq!(
            go_module_path("module\nmodule example.com/later\nmodule example.com/last\n"),
            Some("example.com/later")
        );
        assert_eq!(go_module_path("go 1.22\n"), None);
        assert_eq!(go_module_path("module\n"), None);
    }

    #[test]
    fn load_go_modules_finds_every_nested_module_without_a_root_one() {
        let root = temp_root("gomods");
        for sub in ["a", "b"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            std::fs::write(
                root.join(sub).join("go.mod"),
                format!("module ex/{sub}\n\ngo 1.21\n"),
            )
            .unwrap();
        }
        let files = vec!["b/main.go".to_string(), "a/helper.go".to_string()];
        let modules = load_go_modules(root.to_str().unwrap(), &files);
        assert_eq!(
            modules
                .iter()
                .map(|m| (m.dir.as_str(), m.module_path.as_str()))
                .collect::<Vec<_>>(),
            vec![("a", "ex/a"), ("b", "ex/b")],
            "both nested modules must be discovered, ordered by dir"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_go_modules_reversed_file_order_is_identical() {
        let root = temp_root("gomodsdet");
        for sub in ["a", "b"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            std::fs::write(
                root.join(sub).join("go.mod"),
                format!("module ex/{sub}\n\ngo 1.21\n"),
            )
            .unwrap();
        }
        let forward = load_go_modules(
            root.to_str().unwrap(),
            &["a/helper.go".to_string(), "b/main.go".to_string()],
        );
        let reverse = load_go_modules(
            root.to_str().unwrap(),
            &["b/main.go".to_string(), "a/helper.go".to_string()],
        );
        assert_eq!(forward, reverse, "discovery must not depend on file order");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_go_modules_root_module_keeps_empty_dir() {
        let root = temp_root("gomodroot");
        std::fs::write(root.join("go.mod"), "module ex/m\n").unwrap();
        let modules = load_go_modules(root.to_str().unwrap(), &["cmd/main.go".to_string()]);
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].dir, "");
        assert_eq!(modules[0].module_path, "ex/m");
        std::fs::remove_dir_all(&root).ok();
    }

    /// W7-15d1: what `load_go_modules` reads, and the Go control kind
    /// compares: the root's `go.mod`, and one in every directory at or above
    /// an indexed `.go` file, by directory, its path normalized; no other
    /// file, and no path that could leave the project: rooted, UNC, a
    /// Windows drive's, absolute or drive-relative, or `..` above the root.
    #[test]
    fn go_module_inputs_are_the_root_and_every_directory_above_a_go_file() {
        assert_eq!(go_module_inputs(&[]), ["go.mod"]);
        assert_eq!(
            go_module_inputs(&[
                "svc/api/handler.go".to_string(),
                "svc\\cli\\main.go".to_string(),
                "web/app.ts".to_string(),
                "a/../b/z.go".to_string(),
                "/abs/x.go".to_string(),
                "\\rooted\\x.go".to_string(),
                "\\\\server\\share\\x.go".to_string(),
                "C:\\outside\\x.go".to_string(),
                "C:/outside/x.go".to_string(),
                "C:outside\\x.go".to_string(),
                "./C:/outside/x.go".to_string(),
                "a\\..\\C:\\outside\\x.go".to_string(),
                "../out/y.go".to_string(),
                "a/../../out/y.go".to_string(),
            ]),
            [
                "go.mod",
                "b/go.mod",
                "svc/go.mod",
                "svc/api/go.mod",
                "svc/cli/go.mod"
            ]
        );
    }

    /// A root `go.mod` that is a FIFO reads as absent, without waiting for a
    /// writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_root_go_mod_is_absent_without_blocking() {
        let root = temp_root("gomod-fifo");
        let fifo = root.join("go.mod");
        crate::test_fifo::make_fifo(&fifo);
        let project = root.to_string_lossy().into_owned();
        let module = crate::test_fifo::returns_without_blocking(
            "load_go_module (go.mod)",
            &fifo,
            move || load_go_module(&project),
        );
        assert!(module.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same for a nested module's `go.mod`: the other modules are still
    /// found.
    #[cfg(unix)]
    #[test]
    fn a_fifo_nested_go_mod_is_absent_without_blocking() {
        let root = temp_root("gomod-nested-fifo");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/go.mod"), "module ex/a\n\ngo 1.21\n").unwrap();
        std::fs::create_dir_all(root.join("svc")).unwrap();
        let fifo = root.join("svc/go.mod");
        crate::test_fifo::make_fifo(&fifo);
        let project = root.to_string_lossy().into_owned();
        let modules = crate::test_fifo::returns_without_blocking(
            "load_go_modules (svc/go.mod)",
            &fifo,
            move || {
                load_go_modules(
                    &project,
                    &["a/helper.go".to_string(), "svc/main.go".to_string()],
                )
            },
        );
        assert_eq!(
            modules
                .iter()
                .map(|m| (m.dir.as_str(), m.module_path.as_str()))
                .collect::<Vec<_>>(),
            vec![("a", "ex/a")]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_go_modules_without_go_files_probes_the_root_only() {
        let root = temp_root("gomodnogo");
        std::fs::write(root.join("go.mod"), "module ex/m\n").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("go.mod"), "module ex/sub\n").unwrap();
        let modules = load_go_modules(root.to_str().unwrap(), &["src/a.ts".to_string()]);
        assert_eq!(
            modules
                .iter()
                .map(|m| m.module_path.as_str())
                .collect::<Vec<_>>(),
            vec!["ex/m"],
            "a project with no .go files must not scan for nested modules"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_node_lookups_and_caching() {
        let root = temp_root("lookups");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 2)).unwrap();
        store
            .upsert_nodes(&[
                node("f1", "foo", NodeKind::Function, "a.ts", 1, 0),
                node("c1", "Widget", NodeKind::Class, "a.ts", 5, 0),
            ])
            .unwrap();

        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert_eq!(ctx.get_nodes_in_file("a.ts").len(), 2);
        // Second call hits the cache path.
        assert_eq!(ctx.get_nodes_in_file("a.ts").len(), 2);
        assert_eq!(ctx.get_nodes_by_name("foo").len(), 1);
        assert_eq!(ctx.get_nodes_by_name("foo").len(), 1);
        assert_eq!(ctx.get_nodes_by_qualified_name("Widget").len(), 1);
        assert_eq!(ctx.get_nodes_by_qualified_name("Widget").len(), 1);
        assert_eq!(ctx.get_nodes_by_kind(NodeKind::Function).len(), 1);
        assert_eq!(ctx.get_nodes_by_lower_name("foo").len(), 1);
        assert_eq!(ctx.get_nodes_by_lower_name("foo").len(), 1);
        assert!(ctx.get_node_by_id("f1").is_some());
        assert!(ctx.get_node_by_id("missing").is_none());
        let by_name = ctx.get_nodes_by_name_shared("foo");
        let by_name_cached = ctx.get_nodes_by_name_shared("foo");
        assert!(Arc::ptr_eq(&by_name[0], &by_name_cached[0]));
        let by_file = ctx.get_nodes_in_file_shared("a.ts");
        let by_file_cached = ctx.get_nodes_in_file_shared("a.ts");
        assert!(Arc::ptr_eq(&by_file[0], &by_file_cached[0]));
        assert!(ctx.known_node_names().contains(&"foo".to_string()));
        assert_eq!(ctx.get_project_root(), root.to_str().unwrap());
        std::fs::remove_dir_all(&root).ok();
    }

    /// A pass reads each node by id once, however many other ids it reads
    /// in between: the second read is the first's node, and an id with no
    /// node stays `None`.
    #[test]
    fn a_pass_reads_each_node_by_id_once() {
        let root = temp_root("node-by-id");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 20)).unwrap();
        let nodes: Vec<Node> = (0..20)
            .map(|i| {
                node(
                    &format!("f{i}"),
                    &format!("f{i}"),
                    NodeKind::Function,
                    "a.ts",
                    i + 1,
                    0,
                )
            })
            .collect();
        store.upsert_nodes(&nodes).unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let first: Vec<Arc<Node>> = (0..20)
            .map(|i| ctx.get_node_by_id_shared(&format!("f{i}")).unwrap())
            .collect();
        for (i, node) in first.iter().enumerate() {
            let again = ctx.get_node_by_id_shared(&format!("f{i}")).unwrap();
            assert!(Arc::ptr_eq(node, &again), "f{i}");
        }
        assert!(ctx.get_node_by_id_shared("missing").is_none());
        assert!(ctx.get_node_by_id_shared("missing").is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// W5-09b: the files a Lua `require` suffix names come from one scan of
    /// the file list per pass, the same files in the same order as scanning
    /// for each `require`, kept apart per suffix.
    #[test]
    fn lua_require_matches_are_the_scan_of_each_suffix() {
        let root = temp_root("lua-require");
        let store = open_store(&root);
        for path in [
            "a/b.lua",
            "lib/a/b.lua",
            "a/b/init.lua",
            "xa/b.lua",
            "b.lua",
            "a/b.luau",
        ] {
            store.upsert_file(&file_record(path, 0)).unwrap();
        }
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let files = ctx.get_all_files();
        let scan = |suffix: &str| -> Vec<String> {
            files
                .iter()
                .filter(|file| file.as_str() == suffix || file.ends_with(&format!("/{suffix}")))
                .cloned()
                .collect()
        };
        for round in 0..2 {
            for suffix in ["a/b.lua", "b.lua", "a/b/init.lua", "a/b.luau", "c.lua"] {
                assert_eq!(
                    *crate::lua_scope::lua_require_matches(suffix, &ctx),
                    scan(suffix),
                    "{suffix}, round {round}"
                );
            }
        }
        assert_eq!(scan("a/b.lua"), ["a/b.lua", "lib/a/b.lua"]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// W5-08: the store context answers a declaration's enclosing function
    /// from its per-file index exactly as the qualified-name lookup does,
    /// before and after the index is cached.
    #[test]
    fn store_context_encloses_as_the_qualified_name_lookup_does() {
        let root = temp_root("enclosing");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 5)).unwrap();
        store.upsert_file(&file_record("b.ts", 1)).unwrap();
        let scoped = |id: &str, kind, qualified: &str, file: &str, lines: (i64, i64), col| {
            let name = qualified.rsplit("::").next().unwrap_or(qualified);
            let mut n = node(id, name, kind, file, lines.0, col);
            n.qualified_name = qualified.to_string();
            n.end_line = lines.1;
            n
        };
        store
            .upsert_nodes(&[
                scoped("f-a", NodeKind::Function, "f", "a.ts", (3, 20), 0),
                scoped("f-b", NodeKind::Function, "f", "a.ts", (3, 20), 4),
                scoped("f-outer", NodeKind::Function, "f", "a.ts", (2, 30), 0),
                scoped("m", NodeKind::Method, "C::m", "a.ts", (5, 9), 2),
                scoped("c", NodeKind::Class, "C", "a.ts", (4, 10), 0),
                scoped("f-other", NodeKind::Function, "f", "b.ts", (1, 100), 0),
            ])
            .unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        for _ in 0..2 {
            for (file, qualified, start, end) in [
                ("a.ts", "f", 6, 7),
                ("a.ts", "f", 25, 26),
                ("a.ts", "f", 31, 31),
                ("a.ts", "C::m", 6, 6),
                ("a.ts", "C", 6, 6),
                ("b.ts", "f", 50, 50),
                ("c.ts", "f", 1, 1),
            ] {
                assert_eq!(
                    ctx.enclosing_function_lines(file, qualified, start, end),
                    crate::name_matcher::enclosing_by_qualified_name(
                        &ctx, file, qualified, start, end
                    ),
                    "{file} {qualified} {start}..={end}"
                );
            }
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn indexed_files_read_once_answer_as_the_queries_do() {
        let root = temp_root("indexed-once");
        let store = open_store(&root);
        for path in ["src/a.ts", "src/b/index.tsx", "lib/c.js"] {
            store.upsert_file(&file_record(path, 0)).unwrap();
        }
        std::fs::write(root.join("ondisk.ts"), "export const x = 1;\n").unwrap();
        let queried = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let read_once = StoreResolutionContext::new(&store, root.to_str().unwrap())
            .with_indexed_files_read_once();
        for path in [
            "src/a.ts",
            "src\\a.ts",
            "src/b/index.tsx",
            "lib/c.js",
            "src/a.js",
            "src/b",
            "ondisk.ts",
            "SRC/a.ts",
            "",
        ] {
            assert_eq!(
                read_once.is_indexed_file(path),
                queried.is_indexed_file(path),
                "{path:?}"
            );
        }
        assert!(read_once.is_indexed_file("src/a.ts"));
        assert!(!read_once.is_indexed_file("ondisk.ts"));
        // The paths are read once: a row written later is not seen.
        store.upsert_file(&file_record("src/later.ts", 0)).unwrap();
        assert!(!read_once.is_indexed_file("src/later.ts"));
        assert!(queried.is_indexed_file("src/later.ts"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_file_exists_and_read_file() {
        let root = temp_root("files");
        let outside = root.parent().unwrap().join(format!(
            "outside-{}",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.ts"), "export const secret = 42;\n").unwrap();
        let store = open_store(&root);
        store.upsert_file(&file_record("known.ts", 0)).unwrap();
        std::fs::write(root.join("ondisk.ts"), "export const x = 1;\n").unwrap();

        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert!(ctx.file_exists("known.ts"));
        assert!(ctx.file_exists("ondisk.ts"));
        assert!(!ctx.file_exists("nowhere.ts"));
        // Only the index's own files are indexed; the disk fallback is not.
        assert!(ctx.is_indexed_file("known.ts"));
        assert!(!ctx.is_indexed_file("ondisk.ts"));
        assert!(!ctx.is_indexed_file("nowhere.ts"));
        assert!(
            !ctx.file_exists(&format!(
                "../{}/secret.ts",
                outside.file_name().unwrap().to_string_lossy()
            )),
            "an existing file outside the project must not become an existence oracle"
        );

        let content = ctx.read_file("ondisk.ts").expect("read");
        assert!(content.contains("export const x"));
        // Cached second read.
        assert!(ctx.read_file("ondisk.ts").is_some());
        assert!(ctx.read_file("missing.ts").is_none());
        assert!(ctx.read_file("missing.ts").is_none());

        assert!(ctx.get_all_files().contains(&"known.ts".to_string()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    /// The paths a read can be asked for that leave `root` lexically, each
    /// naming a readable `secret.ts` beside the project.
    fn escaping_paths(root: &std::path::Path, outside: &std::path::Path) -> Vec<String> {
        let name = outside.file_name().unwrap().to_string_lossy();
        vec![
            format!("../{name}/secret.ts"),
            format!("a/../../{name}/secret.ts"),
            outside.join("secret.ts").to_string_lossy().into_owned(),
            format!(
                "../{}/../{name}/secret.ts",
                root.file_name().unwrap().to_string_lossy()
            ),
        ]
    }

    /// S1f: a stored row or a resolution candidate that leaves the project
    /// root lexically is never read, through `read_file_shared` or through
    /// `files_containing`, though a readable file sits at that path; a file
    /// inside the root is read as before.
    #[test]
    fn reads_never_leave_the_project_root() {
        let root = temp_root("outside-read");
        let outside = root.parent().unwrap().join(format!(
            "outside-{}",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("secret.ts"),
            "export const s = 'S1F_SENTINEL';\n",
        )
        .unwrap();
        std::fs::write(root.join("inside.ts"), "export const i = 'S1F_SENTINEL';\n").unwrap();
        let store = open_store(&root);
        let escapes = escaping_paths(&root, &outside);

        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let read: Vec<&String> = escapes
            .iter()
            .filter(|path| ctx.read_file_shared(path).is_some() || ctx.read_file(path).is_some())
            .collect();
        let fresh = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let mut files = escapes.clone();
        files.push("inside.ts".to_string());
        let matched = fresh.files_containing(&files, &["S1F_SENTINEL"]);
        let inside = fresh.read_file("inside.ts");
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();

        assert!(read.is_empty(), "read outside the root: {read:?}");
        assert_eq!(matched, ["inside.ts"]);
        assert!(inside.is_some_and(|text| text.contains("S1F_SENTINEL")));
    }

    /// W7-19a: `files_containing` keeps `files`' order across batches,
    /// answers a file read earlier from the cache, skips an unreadable one,
    /// and caches each match as `read_file_shared` does.
    #[test]
    fn store_context_files_containing_keeps_order_and_the_cache() {
        let root = temp_root("containing");
        let store = open_store(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        let count = 2 * FILES_CONTAINING_BATCH + 76;
        let files: Vec<String> = (0..count).map(|i| format!("src/f{i:04}.js")).collect();
        for (i, file) in files.iter().enumerate() {
            let body = if i % 7 == 3 {
                "app.use('/x', r);\n"
            } else {
                "const x = 1;\n"
            };
            std::fs::write(root.join(file), body).unwrap();
        }
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        // Read before the search: the search answers from the cache.
        assert!(
            !ctx.read_file_shared("src/f0000.js")
                .unwrap()
                .contains(".use(")
        );
        std::fs::write(root.join("src/f0000.js"), "app.use('/late', r);\n").unwrap();
        let mut searched = files.clone();
        searched.insert(5, "src/missing.js".to_string());
        let expected: Vec<String> = files
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 7 == 3)
            .map(|(_, file)| file.clone())
            .collect();
        assert_eq!(ctx.files_containing(&searched, &[".use("]), expected);
        // A match is cached: an edit after the search is not read.
        std::fs::write(root.join("src/f0003.js"), "const y = 2;\n").unwrap();
        assert!(
            ctx.read_file_shared("src/f0003.js")
                .unwrap()
                .contains(".use(")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// W7-19b: with two needles, a file containing either is kept once, in
    /// `files`' order, and only the matches are cached.
    #[test]
    fn store_context_files_containing_takes_any_needle() {
        let root = temp_root("containing-any");
        let store = open_store(&root);
        std::fs::create_dir_all(root.join("api")).unwrap();
        let bodies = [
            ("api/a.py", "router = APIRouter()\n"),
            ("api/b.py", "x = 1\n"),
            ("api/c.py", "app.include_router(router)\n"),
            ("api/d.py", "r = APIRouter()\napp.include_router(r)\n"),
        ];
        for (file, body) in bodies {
            std::fs::write(root.join(file), body).unwrap();
        }
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let files: Vec<String> = bodies.iter().map(|(file, _)| file.to_string()).collect();
        assert_eq!(
            ctx.files_containing(&files, &["APIRouter", "include_router"]),
            ["api/a.py", "api/c.py", "api/d.py"]
        );
        // The file that matched neither was not cached: its edit is read.
        std::fs::write(root.join("api/b.py"), "router = APIRouter()\n").unwrap();
        assert!(
            ctx.read_file_shared("api/b.py")
                .unwrap()
                .contains("APIRouter")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_reuses_file_list_and_basename_index() {
        let root = temp_root("file-index");
        let store = open_store(&root);
        for path in [
            "frontend/src/Button.vue",
            "mobile/components/Button.vue",
            "backend/src/App.java",
        ] {
            store.upsert_file(&file_record(path, 0)).unwrap();
        }

        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let files = ctx.get_all_files_shared();
        let files_again = ctx.get_all_files_shared();
        assert!(Arc::ptr_eq(&files, &files_again));

        let buttons = ctx.get_files_by_basename_shared("Button.vue");
        let buttons_again = ctx.get_files_by_basename_shared("Button.vue");
        assert!(Arc::ptr_eq(&buttons, &buttons_again));
        assert_eq!(
            buttons.as_ref(),
            &vec![
                "frontend/src/Button.vue".to_string(),
                "mobile/components/Button.vue".to_string(),
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    const SFC_RE_EXPORTS: &str = "<script lang=\"ts\">\nfunction helper() { return 1; }\nexport { helper as util };\nexport * from './y';\n</script>\n";

    /// A component file's re-exports are read by its path, whichever language
    /// asks first: a Vue `<script>`'s `export { helper as util }` and `export
    /// *` are the same list for a component importer and a TypeScript one,
    /// read before or after the other (the first reader once fixed it for
    /// the run). A file of no JavaScript-family or component language has
    /// none, whoever asks.
    #[test]
    fn a_component_files_re_exports_read_the_same_whichever_language_asks_first() {
        let root = temp_root("sfc-re-exports");
        let store = open_store(&root);
        std::fs::write(root.join("Tok.vue"), SFC_RE_EXPORTS).unwrap();
        std::fs::write(root.join("notes.md"), "export * from './y';\n").unwrap();
        let expected = import_resolver::extract_re_exports(SFC_RE_EXPORTS, Language::TypeScript);
        assert_eq!(expected.len(), 2, "{expected:?}");
        for order in [
            [Language::Vue, Language::TypeScript],
            [Language::TypeScript, Language::Vue],
        ] {
            let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
            for language in order {
                assert_eq!(
                    ctx.get_re_exports("Tok.vue", language),
                    expected,
                    "{order:?}: {language:?}"
                );
            }
            assert!(
                ctx.get_re_exports("notes.md", Language::TypeScript)
                    .is_empty()
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_import_mappings_and_re_exports() {
        let root = temp_root("imports");
        let store = open_store(&root);
        std::fs::write(
            root.join("a.ts"),
            "import { foo } from './b';\nexport { foo } from './b';\nexport * from './c';\n",
        )
        .unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let mappings = ctx.get_import_mappings("a.ts", Language::TypeScript);
        assert!(!mappings.is_empty());
        // Cached second call.
        assert!(
            !ctx.get_import_mappings("a.ts", Language::TypeScript)
                .is_empty()
        );
        let re = ctx.get_re_exports("a.ts", Language::TypeScript);
        assert!(!re.is_empty());
        assert!(!ctx.get_re_exports("a.ts", Language::TypeScript).is_empty());
        // Missing file yields empty.
        assert!(
            ctx.get_import_mappings("gone.ts", Language::TypeScript)
                .is_empty()
        );
        assert!(
            ctx.get_re_exports("gone.ts", Language::TypeScript)
                .is_empty()
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A pass hands out one list of a file's import mappings: the shared
    /// read is the same list each time, and the copying read equals it.
    #[test]
    fn a_pass_shares_a_files_import_mappings() {
        let root = temp_root("imports-shared");
        let store = open_store(&root);
        std::fs::write(
            root.join("A.java"),
            "package p;\nimport java.util.List;\nimport java.net.URI;\nclass A {}\n",
        )
        .unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let first = ctx.get_import_mappings_shared("A.java", Language::Java);
        assert_eq!(first.len(), 2);
        assert!(Arc::ptr_eq(
            &first,
            &ctx.get_import_mappings_shared("A.java", Language::Java)
        ));
        assert_eq!(ctx.get_import_mappings("A.java", Language::Java), *first);
        assert!(
            ctx.get_import_mappings_shared("gone.java", Language::Java)
                .is_empty()
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_project_config_caches() {
        let root = temp_root("config");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@/*": ["src/*"] } } }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["packages/*"] }"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("packages/ui")).unwrap();
        std::fs::write(
            root.join("packages/ui/package.json"),
            r#"{ "name": "@app/ui" }"#,
        )
        .unwrap();
        std::fs::write(root.join("go.mod"), "module example.com/x\n").unwrap();

        let store = open_store(&root);
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert!(ctx.get_project_aliases().is_some());
        assert!(ctx.get_project_aliases().is_some());
        assert!(ctx.get_workspace_packages().is_some());
        assert!(ctx.get_workspace_packages().is_some());
        assert!(ctx.get_go_module().is_some());
        assert!(ctx.get_go_module().is_some());
        std::fs::remove_dir_all(&root).ok();
    }

    /// W7-09a (upstream #2165): a file's nearest aliases are those of the
    /// first directory up from it, below the root, whose own config declares
    /// `paths`; a directory without one passes the lookup up, and a file
    /// with none between it and the root has none.
    #[test]
    fn store_context_reads_the_nearest_configs_aliases() {
        let root = temp_root("nearest-aliases");
        std::fs::create_dir_all(root.join("apps/web/src/pages")).unwrap();
        std::fs::create_dir_all(root.join("apps/docs")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@/*": ["src/*"] } } }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("apps/web/tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("apps/web/src/tsconfig.json"),
            r#"{ "compilerOptions": { "strict": true } }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("apps/docs/tsconfig.json"),
            r#"{ "compilerOptions": { "strict": true } }"#,
        )
        .unwrap();
        let store = open_store(&root);
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        for _ in 0..2 {
            let web = ctx
                .get_nearest_aliases("apps/web/src/pages/a.tsx")
                .expect("the web app's aliases");
            assert!(web.base_url.ends_with("/apps/web"));
        }
        assert!(ctx.get_nearest_aliases("apps/docs/a.ts").is_none());
        assert!(ctx.get_nearest_aliases("a.ts").is_none());
        assert!(ctx.get_nearest_aliases("../a.ts").is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_get_supertypes_reads_edges() {
        let root = temp_root("supertypes");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 2)).unwrap();
        store
            .upsert_nodes(&[
                node("child", "Child", NodeKind::Class, "a.ts", 1, 0),
                node("base", "Base", NodeKind::Interface, "a.ts", 5, 0),
            ])
            .unwrap();
        store
            .insert_edges(&[Edge {
                id: None,
                source: "child".to_string(),
                target: "base".to_string(),
                kind: EdgeKind::Implements,
                metadata: None,
                line: Some(1),
                col: Some(0),
                provenance: None,
            }])
            .unwrap();

        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let supers = ctx.get_supertypes("Child", Language::TypeScript);
        assert_eq!(supers, vec!["Base".to_string()]);
        // Unknown type yields empty.
        assert!(ctx.get_supertypes("Nope", Language::TypeScript).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// Upstream #2726: a node's supertype nodes come in the order its
    /// clauses write them, whatever order the rows were inserted in (a sync
    /// re-creates only some of them), in the store and the snapshot alike.
    #[test]
    fn supertype_nodes_come_in_the_order_the_clauses_write_them() {
        let root = temp_root("supertype-nodes");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 4)).unwrap();
        store
            .upsert_nodes(&[
                node("widget", "IWidget", NodeKind::Interface, "a.ts", 1, 0),
                node("middle", "IMiddle", NodeKind::Interface, "a.ts", 2, 0),
                node("sized", "ISized", NodeKind::Interface, "a.ts", 3, 0),
                node(
                    "renderable",
                    "IRenderable",
                    NodeKind::Interface,
                    "a.ts",
                    4,
                    0,
                ),
            ])
            .unwrap();
        let edge = |target: &str, line: i64, col: i64| Edge {
            id: None,
            source: "widget".to_string(),
            target: target.to_string(),
            kind: EdgeKind::Extends,
            metadata: None,
            line: Some(line),
            col: Some(col),
            provenance: None,
        };
        // Inserted last-written first.
        store
            .insert_edges(&[
                edge("renderable", 6, 4),
                edge("middle", 2, 4),
                edge("sized", 3, 4),
            ])
            .unwrap();
        let written = ["IMiddle", "ISized", "IRenderable"];
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert!(ctx.reads_supertype_nodes());
        let names =
            |nodes: Vec<Arc<Node>>| nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(ctx.get_supertype_nodes("widget")), written);
        assert!(ctx.get_supertype_nodes("middle").is_empty());
        let snapshot = crate::snapshot_context::SnapshotResolutionContext::from_store(
            &store,
            root.to_str().unwrap(),
        )
        .unwrap()
        .with_edge_adjacency(crate::snapshot_context::build_edge_adjacency(&store).unwrap());
        assert!(snapshot.reads_supertype_nodes());
        assert_eq!(names(snapshot.get_supertype_nodes("widget")), written);
        assert!(snapshot.get_supertype_nodes("middle").is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_context_clear_caches_resets() {
        let root = temp_root("clear");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("a.ts", 1)).unwrap();
        store
            .upsert_nodes(&[node("f1", "foo", NodeKind::Function, "a.ts", 1, 0)])
            .unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert_eq!(ctx.get_nodes_by_name("foo").len(), 1);
        ctx.clear_caches();
        // Still correct after clearing (re-reads from store).
        assert_eq!(ctx.get_nodes_by_name("foo").len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pub_crate_helpers_delegate() {
        let mut nodes = vec![
            node("b", "n", NodeKind::Function, "b.ts", 1, 0),
            node("a", "n", NodeKind::Function, "a.ts", 1, 0),
        ];
        order_candidates(&mut nodes);
        assert_eq!(nodes[0].id, "a");
        assert!(is_js_family_path_pub("x.ts"));
        assert!(!is_js_family_path_pub("x.py"));

        let root = temp_root("helper-go");
        std::fs::write(root.join("go.mod"), "module m/n\n").unwrap();
        assert_eq!(
            load_go_module_pub(root.to_str().unwrap()).map(|g| g.module_path),
            Some("m/n".to_string())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// W7-21: with the bridge rows trusted, an unchanged indexed file's
    /// facts are its row's, none without one, and a changed or unindexed
    /// file's are read from its text; untrusted, every file's are read.
    #[test]
    fn store_context_reads_bridge_facts_from_the_rows_of_unchanged_files() {
        use crate::frameworks::react_native::{BridgeFacts, row_key};
        let root = temp_root("bridge-rows");
        let store = open_store(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        let text = |module: &str| format!("const m = NativeModules.{module}\n");
        let row = |file: &str, module: &str| BridgeFacts::of_text(file, &text(module)).encode();
        for (file, has_row) in [
            ("src/changed.ts", true),
            ("src/kept.ts", true),
            ("src/rowless.ts", false),
        ] {
            store.upsert_file(&file_record(file, 0)).unwrap();
            std::fs::write(root.join(file), text("Disk")).unwrap();
            if has_row {
                store
                    .set_project_metadata(&row_key(file), &row(file, "Row"))
                    .unwrap();
            }
        }
        // A file on disk the index does not hold, with a row left behind.
        std::fs::write(root.join("src/unindexed.ts"), text("Disk")).unwrap();
        store
            .set_project_metadata(
                &row_key("src/unindexed.ts"),
                &row("src/unindexed.ts", "Row"),
            )
            .unwrap();
        let files: Vec<String> = [
            "src/changed.ts",
            "src/kept.ts",
            "src/rowless.ts",
            "src/unindexed.ts",
        ]
        .map(String::from)
        .to_vec();
        let modules = |ctx: &StoreResolutionContext<'_>| -> Vec<(String, String)> {
            ctx.bridge_facts_of_files(&files)
                .into_iter()
                .map(|(file, facts)| (file, facts.aliases[0].1.clone()))
                .collect()
        };
        let pairs = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
            rows.iter()
                .map(|(file, module)| (file.to_string(), module.to_string()))
                .collect()
        };
        let stale: std::collections::HashSet<String> =
            std::iter::once("src/changed.ts".to_string()).collect();
        let trusted = StoreResolutionContext::new(&store, root.to_str().unwrap())
            .with_recorded_bridge_rows(Some(Arc::new(stale)));
        assert_eq!(
            modules(&trusted),
            pairs(&[
                ("src/changed.ts", "Disk"),
                ("src/kept.ts", "Row"),
                ("src/unindexed.ts", "Disk"),
            ])
        );
        let untrusted = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert_eq!(
            modules(&untrusted),
            pairs(&[
                ("src/changed.ts", "Disk"),
                ("src/kept.ts", "Disk"),
                ("src/rowless.ts", "Disk"),
                ("src/unindexed.ts", "Disk"),
            ])
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// W7-21's cost revision: the store context reads a language's methods
    /// by name and by first keyword as the default reads them from every
    /// method of the language, over the same nodes.
    #[test]
    fn store_method_lookups_read_what_the_default_reads() {
        use crate::frameworks::route_href::test_ctx::RouteCtx;
        use crate::types::MethodKey;
        let root = temp_root("methods-keyed");
        let mut store = open_store(&root);
        let method = |id: &str, name: &str, language: Language, line: i64| Node {
            language,
            ..node(id, name, NodeKind::Method, "src/A", line, 0)
        };
        let nodes = vec![
            method("objc:kw", "kw", Language::ObjC, 1),
            method("objc:kw:", "kw:", Language::ObjC, 2),
            method("objc:kw:with:", "kw:with:", Language::ObjC, 3),
            method("objc:kwx:", "kwx:", Language::ObjC, 4),
            method("objc:Kw:", "Kw:", Language::ObjC, 5),
            method("objc::odd", ":odd", Language::ObjC, 6),
            Node {
                kind: NodeKind::Function,
                ..method("objc-function:kw:", "kw:", Language::ObjC, 7)
            },
            method("java:kw", "kw", Language::Java, 8),
            method("java:kw:", "kw:", Language::Java, 9),
            method("kotlin:run", "run", Language::Kotlin, 10),
            method("swift:run", "run", Language::Swift, 11),
            method("swift:run(x:)", "run(x:)", Language::Swift, 12),
        ];
        store.upsert_nodes(&nodes).unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        let defaults = RouteCtx::default().routes("src/A", nodes.clone());
        let ids = |found: Vec<Arc<Node>>| -> Vec<String> {
            let mut ids: Vec<String> = found.iter().map(|node| node.id.clone()).collect();
            ids.sort();
            ids
        };
        let lists: [&[&str]; 7] = [
            &["kw"],
            &["kw:", "run"],
            &["Kw", "kwx", "run(x:)"],
            &["kw:with"],
            &[""],
            &["absent"],
            &[],
        ];
        for language in [
            Language::ObjC,
            Language::Java,
            Language::Kotlin,
            Language::Swift,
        ] {
            for key in [MethodKey::Name, MethodKey::FirstKeyword] {
                for list in lists {
                    let names: Vec<String> = list.iter().map(|name| (*name).to_string()).collect();
                    assert_eq!(
                        ids(ctx.get_methods_named_shared(language, key, &names)),
                        ids(defaults.get_methods_named_shared(language, key, &names)),
                        "{language:?} {key:?} {names:?}"
                    );
                }
            }
        }
        assert_eq!(
            ids(ctx.get_methods_named_shared(
                Language::ObjC,
                MethodKey::FirstKeyword,
                &["kw".to_string(), String::new()]
            )),
            ["objc::odd", "objc:kw", "objc:kw:", "objc:kw:with:"]
        );
        assert_eq!(
            ids(ctx.get_methods_named_shared(
                Language::Swift,
                MethodKey::Name,
                &["run".to_string()]
            )),
            ["swift:run"]
        );
        drop(ctx);
        drop(store);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Upstream #2790: the mockless twin of the store context and of the
    /// snapshot answers every lookup by name, lower name, qualified name and
    /// kind as the whole graph does without the manual mocks' nodes, in the
    /// whole graph's order; code that is a test, the twin itself, and a
    /// project without mocks resolve on the whole graph.
    #[test]
    fn the_mockless_twins_answer_as_the_graph_without_its_mocks() {
        use crate::snapshot_context::SnapshotResolutionContext;
        use crate::types::MethodKey;
        let root = temp_root("mockless");
        let mut store = open_store(&root);
        let method = |id: &str, file: &str, line: i64| Node {
            qualified_name: "Client::send".to_string(),
            ..node(id, "send", NodeKind::Method, file, line, 0)
        };
        let nodes = vec![
            node("r1", "fetchUser", NodeKind::Function, "src/api.ts", 1, 0),
            node("r2", "Widget", NodeKind::Class, "src/widget.ts", 1, 0),
            method("r3", "src/client.ts", 2),
            node(
                "m1",
                "fetchUser",
                NodeKind::Function,
                "src/__mocks__/api.ts",
                1,
                0,
            ),
            node(
                "m2",
                "onlyMock",
                NodeKind::Function,
                "src/__mocks__/api.ts",
                2,
                0,
            ),
            node(
                "m3",
                "widget",
                NodeKind::Function,
                "src/__MOCKS__/widget.ts",
                1,
                0,
            ),
            method("m4", "src/__mocks__/client.ts", 2),
            node(
                "t1",
                "fetchUser",
                NodeKind::Function,
                "src/api.test.ts",
                1,
                0,
            ),
        ];
        for file in [
            "src/api.ts",
            "src/widget.ts",
            "src/client.ts",
            "src/__mocks__/api.ts",
            "src/__MOCKS__/widget.ts",
            "src/__mocks__/client.ts",
            "src/api.test.ts",
        ] {
            store.upsert_file(&file_record(file, 1)).unwrap();
        }
        store.upsert_nodes(&nodes).unwrap();
        let ids = |found: Vec<Arc<Node>>| -> Vec<String> {
            found.iter().map(|node| node.id.clone()).collect()
        };
        let real = |found: Vec<Arc<Node>>| -> Vec<String> {
            found
                .iter()
                .filter(|node| !node.file_path.to_lowercase().contains("__mocks__/"))
                .map(|node| node.id.clone())
                .collect()
        };
        let names = [
            "fetchUser",
            "onlyMock",
            "widget",
            "Widget",
            "send",
            "absent",
        ];
        let qualified = ["fetchUser", "onlyMock", "widget", "Client::send", "absent"];
        let check = |label: &str, base: &dyn ResolutionContext| {
            assert!(base.mockless_view("src/page.test.ts").is_none(), "{label}");
            assert!(
                base.mockless_view("src/__mocks__/api.ts").is_none(),
                "{label}"
            );
            let view = base.mockless_view("src/page.ts").expect("a twin");
            assert!(view.mockless_view("src/page.ts").is_none(), "{label}");
            for name in names {
                assert_eq!(
                    ids(view.get_nodes_by_name_shared(name)),
                    real(base.get_nodes_by_name_shared(name)),
                    "{label} by name {name}"
                );
                let lower = name.to_lowercase();
                assert_eq!(
                    ids(view.get_nodes_by_lower_name_shared(&lower)),
                    real(base.get_nodes_by_lower_name_shared(&lower)),
                    "{label} by lower name {lower}"
                );
                assert_eq!(
                    view.get_nodes_by_name(name)
                        .into_iter()
                        .map(|node| node.id)
                        .collect::<Vec<_>>(),
                    real(base.get_nodes_by_name_shared(name)),
                    "{label} owned by name {name}"
                );
            }
            for name in qualified {
                assert_eq!(
                    ids(view.get_nodes_by_qualified_name_shared(name)),
                    real(base.get_nodes_by_qualified_name_shared(name)),
                    "{label} by qualified name {name}"
                );
                let callable = base
                    .get_nodes_by_qualified_name_shared(name)
                    .iter()
                    .any(|node| {
                        !node.file_path.to_lowercase().contains("__mocks__/")
                            && matches!(node.kind, NodeKind::Function | NodeKind::Method)
                    });
                assert_eq!(
                    view.has_callable_named(name),
                    callable,
                    "{label} callable {name}"
                );
            }
            assert!(base.has_callable_named("onlyMock"), "{label}");
            assert!(!view.has_callable_named("onlyMock"), "{label}");
            for kind in [NodeKind::Function, NodeKind::Method, NodeKind::Class] {
                assert_eq!(
                    ids(view.get_nodes_by_kind_shared(kind)),
                    real(base.get_nodes_by_kind_shared(kind)),
                    "{label} by kind {kind:?}"
                );
                assert_eq!(
                    view.get_nodes_by_kind(kind)
                        .into_iter()
                        .map(|node| node.id)
                        .collect::<Vec<_>>(),
                    real(base.get_nodes_by_kind_shared(kind)),
                    "{label} owned by kind {kind:?}"
                );
                assert_eq!(
                    ids(view.get_nodes_by_kind_in_languages_shared(kind, &[Language::TypeScript])),
                    real(base.get_nodes_by_kind_in_languages_shared(kind, &[Language::TypeScript])),
                    "{label} by kind in languages {kind:?}"
                );
            }
            let send = ["send".to_string()];
            let mut methods =
                ids(view.get_methods_named_shared(Language::TypeScript, MethodKey::Name, &send));
            methods.sort();
            assert_eq!(methods, ["r3"], "{label} methods named send");
            // What the twin does not filter: a file's nodes and a node by id.
            assert_eq!(
                ids(view.get_nodes_in_file_shared("src/__mocks__/api.ts")),
                ids(base.get_nodes_in_file_shared("src/__mocks__/api.ts")),
                "{label}"
            );
            assert!(view.get_node_by_id("m2").is_some(), "{label}");
        };
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        check("store", &ctx);
        let snapshot =
            SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        check("snapshot", &snapshot);
        let chunk = snapshot.with_edge_adjacency(Arc::new(HashMap::new()));
        check("snapshot chunk", &chunk);
        drop(ctx);
        drop(snapshot);
        drop(chunk);
        drop(store);
        std::fs::remove_dir_all(&root).ok();

        // A project without a manual mock resolves on the whole graph.
        let root = temp_root("no-mocks");
        let mut store = open_store(&root);
        store.upsert_file(&file_record("src/api.ts", 1)).unwrap();
        store
            .upsert_nodes(&[node(
                "r1",
                "fetchUser",
                NodeKind::Function,
                "src/api.ts",
                1,
                0,
            )])
            .unwrap();
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        assert!(ctx.mockless_view("src/page.ts").is_none());
        let snapshot =
            SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        assert!(snapshot.mockless_view("src/page.ts").is_none());
        drop(ctx);
        drop(snapshot);
        drop(store);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Upstream #2499: the class-expression-free twins of the store context
    /// and of the snapshot context answer by name, lower name, qualified
    /// name, kind and a file's nodes as the whole graph does without the
    /// classes named class expressions declare and their members, in the
    /// whole graph's order. A reference written in a class expression
    /// resolves on the whole graph unless it names another one; a class a
    /// CommonJS module exports is not hidden; a twin of a mockless twin
    /// hides the mocks too.
    #[test]
    fn the_class_expression_free_twins_answer_as_the_graph_without_them() {
        use crate::snapshot_context::SnapshotResolutionContext;
        let root = temp_root("class-expressions");
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "src/widgets.ts",
            "register(class Widget {\n  run() {}\n});\nexport class Gadget {}\n",
        );
        write(
            "src/router.ts",
            "module.exports = class Router {\n  route() {}\n};\n",
        );
        write("src/run.ts", "export function run() {}\n");
        write("src/__mocks__/run.ts", "export function run() {}\n");
        let mut store = open_store(&root);
        let expression = |id: &str, name: &str, file: &str, line: i64, col: i64, end: i64| Node {
            signature: Some(format!("class {name}")),
            end_line: end,
            end_column: 1,
            ..node(id, name, NodeKind::Class, file, line, col)
        };
        let member = |id: &str, owner: &str, file: &str, line: i64| Node {
            qualified_name: format!("{owner}::run"),
            ..node(id, "run", NodeKind::Method, file, line, 2)
        };
        let nodes = vec![
            expression("c1", "Widget", "src/widgets.ts", 1, 9, 3),
            member("c2", "Widget", "src/widgets.ts", 2),
            node("d1", "Gadget", NodeKind::Class, "src/widgets.ts", 4, 0),
            expression("j1", "Router", "src/router.ts", 1, 17, 3),
            Node {
                qualified_name: "Router::route".to_string(),
                ..node("j2", "route", NodeKind::Method, "src/router.ts", 2, 2)
            },
            node("f1", "run", NodeKind::Function, "src/run.ts", 1, 0),
            node(
                "m1",
                "run",
                NodeKind::Function,
                "src/__mocks__/run.ts",
                1,
                0,
            ),
        ];
        for file in [
            "src/widgets.ts",
            "src/router.ts",
            "src/run.ts",
            "src/__mocks__/run.ts",
        ] {
            store.upsert_file(&file_record(file, 1)).unwrap();
        }
        store.upsert_nodes(&nodes).unwrap();
        let ids = |found: Vec<Arc<Node>>| -> Vec<String> {
            found.iter().map(|node| node.id.clone()).collect()
        };
        let reference = |name: &str, file: &str, line: i64, column: i64| RefView {
            row_id: None,
            from_node_id: "f1".to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            column,
            file_path: file.to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        let check = |label: &str, base: &dyn ResolutionContext| {
            // Written in `Widget`, a reference sees the whole graph; naming
            // the expression from outside, it sees the twin.
            assert!(
                base.class_expression_free_view(&reference("run", "src/widgets.ts", 2, 4))
                    .is_none(),
                "{label}"
            );
            assert!(
                base.class_expression_free_view(&reference("Widget", "src/other.ts", 1, 0))
                    .is_some(),
                "{label}"
            );
            let mut python = reference("Widget", "src/other.py", 1, 0);
            python.language = Language::Python;
            assert!(
                base.class_expression_free_view(&python).is_none(),
                "{label}"
            );
            let view = base
                .class_expression_free_view(&reference("run", "src/page.ts", 1, 0))
                .expect("a twin");
            assert!(
                view.class_expression_free_view(&reference("run", "src/page.ts", 1, 0))
                    .is_none(),
                "{label}"
            );
            let only = view.hidden_class_expressions().expect("hidden");
            assert!(only.only_names().contains("Widget"), "{label}");
            assert!(!only.only_names().contains("run"), "{label}");
            assert_eq!(
                ids(view.get_nodes_by_name_shared("Widget")),
                Vec::<String>::new()
            );
            let mut run = ids(view.get_nodes_by_name_shared("run"));
            run.sort();
            assert_eq!(run, ["f1", "m1"], "{label} by name run");
            assert_eq!(
                ids(view.get_nodes_by_lower_name_shared("widget")),
                Vec::<String>::new()
            );
            assert!(
                view.get_nodes_by_qualified_name_shared("Widget::run")
                    .is_empty()
            );
            assert!(!view.has_callable_named("Widget::run"), "{label}");
            assert_eq!(
                ids(view.get_nodes_in_file_shared("src/widgets.ts")),
                ["d1"],
                "{label} the expression's file"
            );
            // A class a CommonJS module exports is read as a declaration.
            assert_eq!(
                ids(view.get_nodes_by_name_shared("Router")),
                ["j1"],
                "{label}"
            );
            assert_eq!(
                ids(view.get_nodes_by_qualified_name_shared("Router::route")),
                ["j2"],
                "{label}"
            );
            let mut classes = ids(view.get_nodes_by_kind_shared(NodeKind::Class));
            classes.sort();
            assert_eq!(classes, ["d1", "j1"], "{label} by kind");
            assert!(view.get_node_by_id("c1").is_some(), "{label}");
            // A mockless twin's twin hides both.
            let mockless = base.mockless_view("src/page.ts").expect("a mockless twin");
            let both = mockless
                .class_expression_free_view(&reference("run", "src/page.ts", 1, 0))
                .expect("a twin of the twin");
            assert_eq!(ids(both.get_nodes_by_name_shared("run")), ["f1"], "{label}");
            assert!(
                both.get_nodes_by_name_shared("Widget").is_empty(),
                "{label}"
            );
            assert!(both.mockless_view("src/page.ts").is_none(), "{label}");
        };
        let ctx = StoreResolutionContext::new(&store, root.to_str().unwrap());
        check("store", &ctx);
        let snapshot =
            SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        check("snapshot", &snapshot);
        let chunk = snapshot.with_edge_adjacency(Arc::new(HashMap::new()));
        check("snapshot chunk", &chunk);
        drop(ctx);
        drop(snapshot);
        drop(chunk);
        drop(store);
        std::fs::remove_dir_all(&root).ok();
    }
}
