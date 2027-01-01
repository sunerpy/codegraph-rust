//! Immutable, `Sync` [`ResolutionContext`] for parallel resolution.
//!
// allow: SIZE_OK — the ~17-method `ResolutionContext` trait impl is an
// indivisible unit (one impl block must cover the whole trait); splitting the
// edge-adjacency builder from the type it populates would only fragment a
// cohesive single-responsibility module.
//!
//! [`StoreResolutionContext`](crate::context::StoreResolutionContext) holds a
//! live `&Store` handle behind `RefCell<Caches>` (LRU memoisation), so it is
//! NOT `Sync` and cannot back a `rayon` parallel resolve. This type captures the
//! same graph read surface into immutable node state plus bounded thread-safe
//! caches, so it can be shared across threads
//! (`SnapshotResolutionContext: Sync`) while producing BYTE-IDENTICAL results
//! to the store-backed context.
//!
//! The snapshot is split in two:
//!   * a WHOLE-RUN immutable part (nodes + project config), built once from the
//!     live store — nodes are static during a resolve pass; and
//!   * a PER-CHUNK edge-adjacency part for [`get_supertypes`], swapped in by the
//!     batched resolver before each chunk's parallel resolve (T4) because the
//!     batched resolver inserts `implements`/`extends` edges per chunk and the
//!     main pass must see the growth.
//!
//! Each node-lookup `Vec` is built by copying the store's own query output
//! verbatim (`nodes_by_file_path`, `nodes_by_kind`, `all_node_names`) or by
//! applying the identical [`order_candidates`](crate::context::order_candidates)
//! tie-break, so the
//! candidate order matches the store context exactly.

use crate::context::{DEFAULT_CACHE_LIMIT, order_candidates};
use crate::import_resolver;
use crate::js_class_expressions::ClassExpressions;
use crate::package_manifests::{ManifestScope, read_manifest_scope};
use crate::path_aliases::{AliasMap, load_directory_aliases, load_project_aliases};
use crate::pathutil;
use crate::source_facts::SourceFacts;
use crate::types::{GoModule, ImportMapping, ReExport, RefView, ResolutionContext};
use crate::workspace_packages::{WorkspacePackages, load_workspace_packages};
use codegraph_core::file_class::{is_manual_mock_path, is_test_path};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use codegraph_store::Store;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

#[cfg(test)]
use std::sync::atomic::AtomicUsize;

/// Edge-adjacency for [`SnapshotResolutionContext::get_supertypes`]: source
/// node id → its `implements`/`extends` edges, in the store's row order
/// within each kind (Implements queried before Extends).
pub type EdgeAdjacency = Arc<HashMap<String, Vec<AdjacentEdge>>>;

/// One `implements`/`extends` edge of an [`EdgeAdjacency`]: its target, its
/// kind, and the line and column its clause writes it at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjacentEdge {
    pub target: String,
    pub kind: EdgeKind,
    pub line: Option<i64>,
    pub col: Option<i64>,
}

impl AdjacentEdge {
    /// The adjacency entry of `edge`.
    pub fn of(edge: &codegraph_core::types::Edge) -> Self {
        Self {
            target: edge.target.clone(),
            kind: edge.kind,
            line: edge.line,
            col: edge.col,
        }
    }
}

/// One single-flight value plus the access bit used by the bounded clock cache.
struct MemoEntry<V> {
    value: OnceLock<V>,
    recently_used: AtomicBool,
}

impl<V> MemoEntry<V> {
    fn new() -> Self {
        Self {
            value: OnceLock::new(),
            recently_used: AtomicBool::new(true),
        }
    }
}

struct BoundedFileMemoState<V> {
    entries: HashMap<Arc<str>, Arc<MemoEntry<V>>>,
    order: VecDeque<Arc<str>>,
}

/// Bounded, read-concurrent file-keyed memoisation.
///
/// Hits take only a shared lock and an atomic access-bit update. Misses install
/// a [`OnceLock`] before doing I/O or parsing, so concurrent callers for the
/// same file share one initialization. The clock eviction policy approximates
/// the upstream LRU without the existing `VecDeque::position` scan on every hit.
struct BoundedFileMemo<V> {
    max_entries: usize,
    state: RwLock<BoundedFileMemoState<V>>,
}

impl<V> BoundedFileMemo<V>
where
    V: Clone,
{
    fn new(max_entries: usize) -> Self {
        assert!(
            max_entries > 0,
            "BoundedFileMemo max_entries must be positive"
        );
        Self {
            max_entries,
            state: RwLock::new(BoundedFileMemoState {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    fn get_or_init(&self, file_path: &str, init: impl FnOnce() -> V) -> V {
        let cached = {
            let state = self
                .state
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.entries.get(file_path).cloned()
        };
        let entry = match cached {
            Some(entry) => {
                entry.recently_used.store(true, Ordering::Relaxed);
                entry
            }
            None => {
                let mut state = self
                    .state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = state.entries.get(file_path).cloned() {
                    entry.recently_used.store(true, Ordering::Relaxed);
                    entry
                } else {
                    while state.entries.len() >= self.max_entries {
                        let Some(oldest) = state.order.pop_front() else {
                            state.entries.clear();
                            break;
                        };
                        let Some(oldest_entry) = state.entries.get(oldest.as_ref()).cloned() else {
                            continue;
                        };
                        if oldest_entry.recently_used.swap(false, Ordering::Relaxed) {
                            state.order.push_back(oldest);
                        } else {
                            state.entries.remove(oldest.as_ref());
                        }
                    }

                    let key: Arc<str> = Arc::from(file_path);
                    let entry = Arc::new(MemoEntry::new());
                    state.entries.insert(Arc::clone(&key), Arc::clone(&entry));
                    state.order.push_back(key);
                    entry
                }
            }
        };

        entry.value.get_or_init(init).clone()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }
}

#[cfg(test)]
#[derive(Default)]
struct SnapshotCacheCounters {
    file_loads: AtomicUsize,
    source_facts_builds: AtomicUsize,
    import_parses: AtomicUsize,
    re_export_parses: AtomicUsize,
}

/// Whole-run file-derived caches shared by every per-chunk context clone.
struct SnapshotCaches {
    file_contents: BoundedFileMemo<Option<Arc<str>>>,
    /// Derived source views and memoised per-file gate decisions. Shares the
    /// content budget: a fact set retains its file's text.
    source_facts: BoundedFileMemo<Option<Arc<SourceFacts>>>,
    import_mappings: BoundedFileMemo<Arc<Vec<ImportMapping>>>,
    re_exports: BoundedFileMemo<Arc<Vec<ReExport>>>,
    /// Filesystem existence probes for paths the snapshot does not know: the
    /// same paths are probed again and again, and the tree does not change
    /// within a pass (upstream `fileExistsMemo`).
    fs_exists: BoundedFileMemo<bool>,
    /// Each directory's package.json / Deno import-map scope (upstream
    /// #2128 `manifestScopes`).
    manifest_scopes: BoundedFileMemo<Arc<ManifestScope>>,
    /// Each directory's nearest aliases below the root (upstream #2165).
    dir_aliases: BoundedFileMemo<Option<AliasMap>>,
    /// Each file's functions and methods by qualified name (W5-08).
    function_scopes: BoundedFileMemo<Arc<crate::name_matcher::FileCallables>>,
    /// Each file's methods by owner and name (W5-08).
    file_methods: BoundedFileMemo<Arc<crate::name_matcher::FileMethods>>,
    /// The name matcher's memos for the run (W5-08).
    name_matcher_tables: OnceLock<Arc<crate::name_matcher::NameMatcherTables>>,
    /// The Python write index for the run (upstream #2332).
    python_write_index: OnceLock<Arc<crate::python_globals::PythonWriteIndex>>,
    /// The C/C++ namespace tables for the run (upstream #2176).
    cpp_namespace_tables: OnceLock<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    /// The Kotlin tables for the run (upstream #2172).
    kotlin_tables: OnceLock<Arc<crate::kotlin_scope::KotlinTables>>,
    /// The Spring config keys for the run (W7-19c).
    spring_tables: OnceLock<Arc<crate::frameworks::spring::SpringTables>>,
    /// The Drupal hook implementations for the run (W7-19d).
    drupal_tables: OnceLock<Arc<crate::frameworks::drupal::DrupalTables>>,
    scala_tables: OnceLock<Arc<crate::scala_scope::ScalaTables>>,
    csharp_tables: OnceLock<Arc<crate::csharp_types::CsharpTables>>,
    member_tables: OnceLock<Arc<crate::member_types::MemberTables>>,
    ruby_tables: OnceLock<Arc<crate::ruby_scope::RubyTables>>,
    php_tables: OnceLock<Arc<crate::php_scope::PhpTables>>,
    lua_tables: OnceLock<Arc<crate::lua_scope::LuaTables>>,
    dart_tables: OnceLock<Arc<crate::dart_scope::DartTables>>,
    dart_libraries: OnceLock<Arc<crate::dart_libraries::DartLibraries>>,
    cfml_tables: OnceLock<Arc<crate::cfml_scope::CfmlTables>>,
    swift_tables: OnceLock<Arc<crate::swift_type_visibility::SwiftTables>>,
    objc_tables: OnceLock<Arc<crate::objc_scope::ObjcTables>>,
    go_tables: OnceLock<Arc<crate::go_packages::GoTables>>,
    rust_tables: OnceLock<Arc<crate::rust_modules::RustTables>>,
    solidity_tables: OnceLock<Arc<crate::solidity_scope::SolidityTables>>,
    route_tables: OnceLock<Arc<crate::frameworks::route_href::RouteTables>>,
    /// The Cargo workspace's crates for the run (W7-19h).
    cargo_workspace_crates: OnceLock<Arc<crate::frameworks::cargo_workspace::CrateMap>>,
    /// The lookups of the run's mockless twin
    /// ([`ResolutionContext::mockless_view`]): `None` when the project
    /// indexes no manual mock.
    mockless: OnceLock<Option<Arc<HiddenSnapshot>>>,
    /// The graph's named class expressions for the run (upstream #2499),
    /// read from the whole snapshot whichever twin asks.
    class_expressions: OnceLock<Option<Arc<ClassExpressions>>>,
    /// The lookups of this context's class-expression-free twin
    /// ([`ResolutionContext::class_expression_free_view`]), which hides the
    /// mocks too when this context does.
    class_expression_free: OnceLock<Option<Arc<HiddenSnapshot>>>,
    #[cfg(test)]
    counters: SnapshotCacheCounters,
}

impl SnapshotCaches {
    fn new() -> Self {
        // Match the upstream/store budgets: full source text gets one fifth of
        // the normal cache because it dominates retained memory.
        let content_limit = std::cmp::max(64, DEFAULT_CACHE_LIMIT / 5);
        Self {
            file_contents: BoundedFileMemo::new(content_limit),
            source_facts: BoundedFileMemo::new(content_limit),
            import_mappings: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            re_exports: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            fs_exists: BoundedFileMemo::new(crate::context::FILE_EXISTS_MEMO_LIMIT),
            manifest_scopes: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            dir_aliases: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            function_scopes: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            file_methods: BoundedFileMemo::new(DEFAULT_CACHE_LIMIT),
            name_matcher_tables: OnceLock::new(),
            python_write_index: OnceLock::new(),
            cpp_namespace_tables: OnceLock::new(),
            kotlin_tables: OnceLock::new(),
            spring_tables: OnceLock::new(),
            drupal_tables: OnceLock::new(),
            scala_tables: OnceLock::new(),
            csharp_tables: OnceLock::new(),
            member_tables: OnceLock::new(),
            ruby_tables: OnceLock::new(),
            php_tables: OnceLock::new(),
            lua_tables: OnceLock::new(),
            dart_tables: OnceLock::new(),
            dart_libraries: OnceLock::new(),
            cfml_tables: OnceLock::new(),
            swift_tables: OnceLock::new(),
            objc_tables: OnceLock::new(),
            go_tables: OnceLock::new(),
            rust_tables: OnceLock::new(),
            solidity_tables: OnceLock::new(),
            route_tables: OnceLock::new(),
            cargo_workspace_crates: OnceLock::new(),
            mockless: OnceLock::new(),
            class_expressions: OnceLock::new(),
            class_expression_free: OnceLock::new(),
            #[cfg(test)]
            counters: SnapshotCacheCounters::default(),
        }
    }
}

/// WHOLE-RUN immutable node + project-config snapshot, shared across chunks.
///
/// Built ONCE per resolve pass (after framework extraction injects its nodes —
/// see T4) and never mutated, so it is cheap to clone (`Arc` bumps only) and
/// safe to share across `rayon` threads.
struct NodeSnapshot {
    project_root: String,
    by_name: HashMap<String, Vec<Arc<Node>>>,
    by_lower_name: HashMap<String, Vec<Arc<Node>>>,
    by_qualified_name: HashMap<String, Vec<Arc<Node>>>,
    by_kind: HashMap<NodeKind, Vec<Arc<Node>>>,
    by_file_path: HashMap<String, Vec<Arc<Node>>>,
    by_id: HashMap<String, Arc<Node>>,
    /// Files holding at least one exported node (`fileHasExportedNode`).
    files_with_exported_nodes: HashSet<String>,
    known_node_names: Vec<String>,
    known_file_paths: HashSet<String>,
    all_file_paths: Arc<Vec<String>>,
    files_by_basename: HashMap<String, Arc<Vec<String>>>,
    project_aliases: Option<AliasMap>,
    workspace_packages: Option<WorkspacePackages>,
    go_module: Option<GoModule>,
    go_modules: Vec<GoModule>,
    rust_crates: Arc<crate::rust_scope::RustCrates>,
}

/// The lookups a twin answers from before its [`NodeSnapshot`]: for each
/// name, lower name, qualified name and kind a hidden node has, the
/// snapshot's list without the hidden nodes, in its order, and for each file
/// holding a hidden class expression its nodes without them. Every other
/// key has no hidden node, so the snapshot's own list answers it. A
/// mockless twin (upstream #2790) hides the nodes of manual mocks
/// (`__mocks__/`); a class-expression-free twin (upstream #2499) the classes
/// named class expressions declare and their members, and the mocks too
/// when the context it is made from hides them.
struct HiddenSnapshot {
    /// Whether the manual mocks' nodes are hidden.
    hides_mocks: bool,
    /// The class expressions hidden, when they are.
    class_expressions: Option<Arc<ClassExpressions>>,
    by_name: HashMap<String, Vec<Arc<Node>>>,
    by_lower_name: HashMap<String, Vec<Arc<Node>>>,
    by_qualified_name: HashMap<String, Vec<Arc<Node>>>,
    by_kind: HashMap<NodeKind, Vec<Arc<Node>>>,
    by_file_path: HashMap<String, Vec<Arc<Node>>>,
    /// The twin's run caches: every table it derives reads its lookups, so
    /// none is shared with the whole graph's.
    caches: Arc<SnapshotCaches>,
}

impl HiddenSnapshot {
    /// The lookups over `snapshot` without the manual mocks' nodes (when
    /// `hides_mocks`) and `class_expressions`' classes and members, `None`
    /// when it holds no such node.
    fn of(
        snapshot: &NodeSnapshot,
        hides_mocks: bool,
        class_expressions: Option<Arc<ClassExpressions>>,
    ) -> Option<Self> {
        let hidden = |node: &Node| {
            (hides_mocks && is_manual_mock_path(&node.file_path))
                || class_expressions
                    .as_deref()
                    .is_some_and(|expressions| expressions.hides(node))
        };
        fn without<K: Clone + Eq + std::hash::Hash>(
            table: &mut HashMap<K, Vec<Arc<Node>>>,
            key: &K,
            source: &HashMap<K, Vec<Arc<Node>>>,
            hidden: &dyn Fn(&Node) -> bool,
        ) {
            if !table.contains_key(key) {
                let mut nodes = source.get(key).cloned().unwrap_or_default();
                nodes.retain(|node| !hidden(node));
                table.insert(key.clone(), nodes);
            }
        }
        let mut view = Self {
            hides_mocks,
            class_expressions: class_expressions.clone(),
            by_name: HashMap::new(),
            by_lower_name: HashMap::new(),
            by_qualified_name: HashMap::new(),
            by_kind: HashMap::new(),
            by_file_path: HashMap::new(),
            caches: Arc::new(SnapshotCaches::new()),
        };
        let mut any = false;
        for (file, nodes) in &snapshot.by_file_path {
            let mocks = hides_mocks && is_manual_mock_path(file);
            let expressions = class_expressions
                .as_deref()
                .is_some_and(|expressions| expressions.holds_file(file));
            if !mocks && !expressions {
                continue;
            }
            if expressions {
                without(
                    &mut view.by_file_path,
                    file,
                    &snapshot.by_file_path,
                    &hidden,
                );
            }
            for node in nodes {
                if !hidden(node) {
                    continue;
                }
                any = true;
                without(&mut view.by_name, &node.name, &snapshot.by_name, &hidden);
                without(
                    &mut view.by_lower_name,
                    &node.name.to_lowercase(),
                    &snapshot.by_lower_name,
                    &hidden,
                );
                without(
                    &mut view.by_qualified_name,
                    &node.qualified_name,
                    &snapshot.by_qualified_name,
                    &hidden,
                );
                without(&mut view.by_kind, &node.kind, &snapshot.by_kind, &hidden);
            }
        }
        any.then_some(view)
    }
}

/// A `Sync`, immutable [`ResolutionContext`] over a precomputed [`NodeSnapshot`]
/// plus a per-chunk [`EdgeAdjacency`] map.
///
/// Mirrors the read surface of
/// [`StoreResolutionContext`](crate::context::StoreResolutionContext) without a
/// live store handle, so it is `Sync` and usable from a `rayon` parallel map.
/// File-derived methods share bounded, single-flight run caches; candidate
/// ordering, parsing, and aliasing still match the store context.
pub struct SnapshotResolutionContext {
    snapshot: Arc<NodeSnapshot>,
    caches: Arc<SnapshotCaches>,
    /// Largest file read for resolution, the project's extraction limit.
    max_file_size: u64,
    /// Per-chunk `implements`/`extends` adjacency for [`Self::get_supertypes`].
    /// Empty until the resolver installs a chunk's map (T4); an empty map yields
    /// the same result the store context gives before any such edge exists.
    edges: EdgeAdjacency,
    /// The project's custom Lua module loaders and roots
    /// ([`Self::with_lua_loaders`]); none by default.
    lua_loaders: Arc<codegraph_extract::LuaLoaders>,
    /// The C/C++ namespace tables a sync built from the namespace rows
    /// ([`Self::with_recorded_namespace_tables`]), else read from the files.
    recorded_namespace_tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    /// The lookups this context answers from first: a mockless or
    /// class-expression-free twin's ([`ResolutionContext::mockless_view`],
    /// [`ResolutionContext::class_expression_free_view`]), `None` otherwise.
    hidden: Option<Arc<HiddenSnapshot>>,
    /// This context's mockless twin, built the first time a reference from
    /// code that is no test asks for it in a project with manual mocks.
    twin: OnceLock<Box<SnapshotResolutionContext>>,
    /// This context's class-expression-free twin, built the first time a
    /// reference outside the class expressions asks.
    class_expression_twin: OnceLock<Box<SnapshotResolutionContext>>,
}

impl SnapshotResolutionContext {
    /// The nearest aliases from the first of `dirs` (a walk from
    /// [`crate::path_aliases::nearest_alias_walk`]) upward: that directory's
    /// own, else the next one's. A directory's parent is another key, so the
    /// memo never re-enters the entry it is filling.
    fn nearest_aliases_from(&self, dirs: &[&str]) -> Option<AliasMap> {
        let (dir, above) = dirs.split_first()?;
        self.caches.dir_aliases.get_or_init(dir, || {
            load_directory_aliases(&std::path::Path::new(&self.snapshot.project_root).join(dir))
                .or_else(|| self.nearest_aliases_from(above))
        })
    }

    /// Build the WHOLE-RUN snapshot from the live `store` rooted at
    /// `project_root`, with an empty per-chunk edge map.
    ///
    /// Reads every node once and loads the project aliases / go module /
    /// workspace packages once. The per-file and per-kind candidate lists are
    /// copied from the store's own queries (`nodes_by_file_path`,
    /// `nodes_by_kind`) so their order is byte-identical; the name-keyed lists
    /// apply the same [`order_candidates`](crate::context) tie-break.
    pub fn from_store(store: &Store, project_root: impl Into<String>) -> anyhow::Result<Self> {
        let project_root = project_root.into();
        let nodes = store.all_nodes()?;

        let mut by_name: HashMap<String, Vec<Arc<Node>>> = HashMap::new();
        let mut by_lower_name: HashMap<String, Vec<Arc<Node>>> = HashMap::new();
        let mut by_qualified_name: HashMap<String, Vec<Arc<Node>>> = HashMap::new();
        let mut by_id: HashMap<String, Arc<Node>> = HashMap::with_capacity(nodes.len());

        for node in nodes {
            let node = Arc::new(node);
            by_name
                .entry(node.name.clone())
                .or_default()
                .push(Arc::clone(&node));
            by_lower_name
                .entry(node.name.to_lowercase())
                .or_default()
                .push(Arc::clone(&node));
            by_qualified_name
                .entry(node.qualified_name.clone())
                .or_default()
                .push(Arc::clone(&node));
            by_id.insert(node.id.clone(), node);
        }
        for list in by_name.values_mut() {
            order_candidates(list);
        }
        for list in by_lower_name.values_mut() {
            order_candidates(list);
        }
        for list in by_qualified_name.values_mut() {
            order_candidates(list);
        }

        // Per-file and per-kind lists copy the store's own query output verbatim
        // so the candidate order matches `nodes_by_file_path` (ORDER BY
        // start_line) and `nodes_by_kind` (SQLite scan order) exactly. Each list
        // is collected from a borrowing iterator: collected from the query's
        // `Vec<Node>` by value, it reused that buffer in place and kept a
        // node's worth of room for every 8-byte handle for the whole pass
        // (17 MiB on this repository; W10-04).
        let mut file_paths: Vec<String> = by_id.values().map(|n| n.file_path.clone()).collect();
        file_paths.sort_unstable();
        file_paths.dedup();
        let mut by_file_path: HashMap<String, Vec<Arc<Node>>> =
            HashMap::with_capacity(file_paths.len());
        for fp in &file_paths {
            let entries = store
                .nodes_by_file_path(fp)
                .unwrap_or_default()
                .iter()
                .filter_map(|node| by_id.get(&node.id).cloned())
                .collect();
            by_file_path.insert(fp.clone(), entries);
        }

        let mut by_kind: HashMap<NodeKind, Vec<Arc<Node>>> = HashMap::new();
        for kind in NodeKind::ALL {
            let entries = store
                .nodes_by_kind(kind)
                .unwrap_or_default()
                .iter()
                .filter_map(|node| by_id.get(&node.id).cloned())
                .collect();
            by_kind.insert(kind, entries);
        }

        let files_with_exported_nodes: HashSet<String> = by_id
            .values()
            .filter(|node| node.is_exported)
            .map(|node| node.file_path.clone())
            .collect();

        let known_node_names = store.all_node_names().unwrap_or_default();

        let known_file_paths: HashSet<String> = store
            .all_files()
            .map(|files| files.into_iter().map(|f| f.path).collect())
            .unwrap_or_default();
        let mut all_file_paths: Vec<String> = known_file_paths.iter().cloned().collect();
        // `all_files` returns `ORDER BY path`; mirror it for `get_all_files`.
        all_file_paths.sort();
        let mut files_by_basename: HashMap<String, Vec<String>> = HashMap::new();
        for file in &all_file_paths {
            let basename = file
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(file.as_str())
                .to_string();
            files_by_basename
                .entry(basename)
                .or_default()
                .push(file.clone());
        }
        let files_by_basename = files_by_basename
            .into_iter()
            .map(|(name, files)| (name, Arc::new(files)))
            .collect();
        let all_file_paths = Arc::new(all_file_paths);

        let project_aliases = load_project_aliases(&project_root);
        let workspace_packages = load_workspace_packages(&project_root);
        let go_module = crate::context::load_go_module_pub(&project_root);
        let go_modules = crate::context::load_go_modules_pub(&project_root, &all_file_paths);
        let rust_crates = Arc::new(crate::rust_scope::load_rust_crates(
            &project_root,
            &all_file_paths,
        ));

        Ok(Self {
            snapshot: Arc::new(NodeSnapshot {
                project_root,
                by_name,
                by_lower_name,
                by_qualified_name,
                by_kind,
                by_file_path,
                by_id,
                files_with_exported_nodes,
                known_node_names,
                known_file_paths,
                all_file_paths,
                files_by_basename,
                project_aliases,
                workspace_packages,
                go_module,
                go_modules,
                rust_crates,
            }),
            caches: Arc::new(SnapshotCaches::new()),
            max_file_size: codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
            edges: Arc::new(HashMap::new()),
            lua_loaders: codegraph_extract::LuaLoaders::empty(),
            recorded_namespace_tables: None,
            hidden: None,
            twin: OnceLock::new(),
            class_expression_twin: OnceLock::new(),
        })
    }

    /// The twin [`ResolutionContext::mockless_view`] and
    /// [`ResolutionContext::class_expression_free_view`] answer with: this
    /// context over `hidden`'s lookups and caches. Written out field by
    /// field: a new setting must say whether the twin keeps it.
    fn hidden_twin(&self, hidden: &Arc<HiddenSnapshot>) -> Self {
        Self {
            snapshot: Arc::clone(&self.snapshot),
            caches: Arc::clone(&hidden.caches),
            max_file_size: self.max_file_size,
            edges: Arc::clone(&self.edges),
            lua_loaders: Arc::clone(&self.lua_loaders),
            recorded_namespace_tables: self.recorded_namespace_tables.clone(),
            hidden: Some(Arc::clone(hidden)),
            twin: OnceLock::new(),
            class_expression_twin: OnceLock::new(),
        }
    }

    /// The graph's named class expressions, `None` when it has none: read
    /// from the whole snapshot, so every twin finds the same.
    fn class_expressions(&self) -> Option<Arc<ClassExpressions>> {
        self.caches
            .class_expressions
            .get_or_init(|| {
                let classes: Vec<Arc<Node>> = self
                    .snapshot
                    .by_kind
                    .get(&NodeKind::Class)
                    .map(|classes| {
                        classes
                            .iter()
                            .filter(|class| {
                                crate::js_class_expressions::is_class_expression_ref_language(
                                    class.language,
                                )
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                ClassExpressions::of(
                    &classes,
                    |file| {
                        self.snapshot
                            .by_file_path
                            .get(file)
                            .cloned()
                            .unwrap_or_default()
                    },
                    |name| self.snapshot.by_name.get(name).cloned().unwrap_or_default(),
                    |file| self.source_facts(file),
                )
                .map(Arc::new)
            })
            .clone()
    }

    fn read_file_cached(&self, file_path: &str) -> Option<Arc<str>> {
        self.caches.file_contents.get_or_init(file_path, || {
            #[cfg(test)]
            self.caches
                .counters
                .file_loads
                .fetch_add(1, Ordering::Relaxed);
            // Nothing outside the root lexically is read (S1f).
            let full_path =
                crate::pathutil::lexical_path_within_root(&self.snapshot.project_root, file_path)?;
            crate::context::read_source_file(&full_path, file_path, self.max_file_size)
                .map(Arc::from)
        })
    }

    /// Install the per-chunk `implements`/`extends` edge-adjacency map that
    /// [`Self::get_supertypes`] reads. Cheap (`Arc` swap); the resolver rebuilds
    /// it from the live store before each chunk's parallel resolve (T4).
    pub fn set_edge_adjacency(&mut self, edges: EdgeAdjacency) {
        self.edges = edges;
        // A twin built before holds the old adjacency.
        self.twin = OnceLock::new();
        self.class_expression_twin = OnceLock::new();
    }

    /// A clone sharing the same WHOLE-RUN node snapshot but carrying `edges` as
    /// the per-chunk adjacency. Lets the resolver derive a per-chunk context
    /// without rebuilding the node maps.
    pub fn with_edge_adjacency(&self, edges: EdgeAdjacency) -> Self {
        Self {
            snapshot: Arc::clone(&self.snapshot),
            caches: Arc::clone(&self.caches),
            max_file_size: self.max_file_size,
            edges,
            lua_loaders: Arc::clone(&self.lua_loaders),
            recorded_namespace_tables: self.recorded_namespace_tables.clone(),
            hidden: self.hidden.clone(),
            twin: OnceLock::new(),
            class_expression_twin: OnceLock::new(),
        }
    }

    /// Resolve Lua `require`s and loader calls under the addressed project's
    /// custom Lua module settings (#1617), as
    /// [`crate::context::StoreResolutionContext::with_lua_loaders`] does.
    #[must_use]
    pub fn with_lua_loaders(mut self, lua_loaders: Arc<codegraph_extract::LuaLoaders>) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.lua_loaders = lua_loaders;
        self
    }

    /// Answer the C/C++ namespace tables with `tables`, as
    /// [`crate::context::StoreResolutionContext::with_recorded_namespace_tables`]
    /// does. Set it before the first read: per-chunk clones share one cache.
    #[must_use]
    pub fn with_recorded_namespace_tables(
        mut self,
        tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    ) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.recorded_namespace_tables = tables;
        self
    }

    /// Read files up to the addressed project's extraction limit
    /// (`indexing.max_file_size`) instead of the default one. Set it before the
    /// first read: per-chunk clones share one file cache.
    #[must_use]
    pub fn with_max_file_size(mut self, max_file_size: u64) -> Self {
        debug_assert!(self.twin.get().is_none(), "a setting after the twin");
        self.max_file_size = max_file_size;
        self
    }

    #[cfg(test)]
    fn cache_counts(&self) -> (usize, usize, usize) {
        (
            self.caches.counters.file_loads.load(Ordering::Relaxed),
            self.caches.counters.import_parses.load(Ordering::Relaxed),
            self.caches
                .counters
                .re_export_parses
                .load(Ordering::Relaxed),
        )
    }
}

impl ResolutionContext for SnapshotResolutionContext {
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
        self.get_nodes_in_file_shared(file_path)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_in_file_shared(&self, file_path: &str) -> Vec<Arc<Node>> {
        if let Some(nodes) = self
            .hidden
            .as_ref()
            .and_then(|h| h.by_file_path.get(file_path))
        {
            return nodes.clone();
        }
        self.snapshot
            .by_file_path
            .get(file_path)
            .cloned()
            .unwrap_or_default()
    }

    fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
        self.get_nodes_by_name_shared(name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_name_shared(&self, name: &str) -> Vec<Arc<Node>> {
        if let Some(nodes) = self.hidden.as_ref().and_then(|h| h.by_name.get(name)) {
            return nodes.clone();
        }
        self.snapshot.by_name.get(name).cloned().unwrap_or_default()
    }

    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
        self.get_nodes_by_qualified_name_shared(qualified_name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_qualified_name_shared(&self, qualified_name: &str) -> Vec<Arc<Node>> {
        if let Some(nodes) = self
            .hidden
            .as_ref()
            .and_then(|h| h.by_qualified_name.get(qualified_name))
        {
            return nodes.clone();
        }
        self.snapshot
            .by_qualified_name
            .get(qualified_name)
            .cloned()
            .unwrap_or_default()
    }

    fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
        self.get_nodes_by_kind_shared(kind)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_kind_shared(&self, kind: NodeKind) -> Vec<Arc<Node>> {
        if let Some(nodes) = self.hidden.as_ref().and_then(|h| h.by_kind.get(&kind)) {
            return nodes.clone();
        }
        self.snapshot
            .by_kind
            .get(&kind)
            .cloned()
            .unwrap_or_default()
    }

    fn known_node_names(&self) -> Vec<String> {
        self.snapshot.known_node_names.clone()
    }

    fn file_exists(&self, file_path: &str) -> bool {
        // Known-file fast path then filesystem fallback (matches the store
        // context: store-known files, normalized variant, then FS probe).
        // Import resolution asks `is_indexed_file` of its candidates instead
        // (W7-27), so only the callers that are not import resolution read
        // the fallback.
        if self.snapshot.known_file_paths.contains(file_path) {
            return true;
        }
        let normalized = file_path.replace('\\', "/");
        if normalized != file_path && self.snapshot.known_file_paths.contains(&normalized) {
            return true;
        }
        self.caches.fs_exists.get_or_init(file_path, || {
            pathutil::lexical_path_within_root(&self.snapshot.project_root, file_path)
                .is_some_and(|full_path| full_path.exists())
        })
    }

    fn is_indexed_file(&self, file_path: &str) -> bool {
        self.snapshot
            .known_file_paths
            .contains(&file_path.replace('\\', "/"))
    }

    fn read_file(&self, file_path: &str) -> Option<String> {
        self.read_file_cached(file_path)
            .as_deref()
            .map(str::to_owned)
    }

    fn is_file_readable(&self, file_path: &str) -> bool {
        self.read_file_cached(file_path).is_some()
    }

    fn read_file_shared(&self, file_path: &str) -> Option<Arc<str>> {
        self.read_file_cached(file_path)
    }

    fn source_facts(&self, file_path: &str) -> Option<Arc<SourceFacts>> {
        self.caches.source_facts.get_or_init(file_path, || {
            #[cfg(test)]
            self.caches
                .counters
                .source_facts_builds
                .fetch_add(1, Ordering::Relaxed);
            self.read_file_cached(file_path)
                .map(|source| Arc::new(SourceFacts::new(source)))
        })
    }

    fn file_has_exported_node(&self, file_path: &str) -> bool {
        self.snapshot.files_with_exported_nodes.contains(file_path)
    }

    fn get_project_root(&self) -> &str {
        &self.snapshot.project_root
    }

    fn max_file_size(&self) -> u64 {
        self.max_file_size
    }

    fn get_all_files(&self) -> Vec<String> {
        self.snapshot.all_file_paths.as_ref().clone()
    }

    fn get_all_files_shared(&self) -> Arc<Vec<String>> {
        Arc::clone(&self.snapshot.all_file_paths)
    }

    fn get_files_by_basename_shared(&self, basename: &str) -> Arc<Vec<String>> {
        self.snapshot
            .files_by_basename
            .get(basename)
            .cloned()
            .unwrap_or_else(|| Arc::new(Vec::new()))
    }

    fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
        self.get_nodes_by_lower_name_shared(lower_name)
            .into_iter()
            .map(|node| node.as_ref().clone())
            .collect()
    }

    fn get_nodes_by_lower_name_shared(&self, lower_name: &str) -> Vec<Arc<Node>> {
        if let Some(nodes) = self
            .hidden
            .as_ref()
            .and_then(|h| h.by_lower_name.get(lower_name))
        {
            return nodes.clone();
        }
        self.snapshot
            .by_lower_name
            .get(lower_name)
            .cloned()
            .unwrap_or_default()
    }

    fn get_node_by_id(&self, id: &str) -> Option<Node> {
        self.get_node_by_id_shared(id)
            .map(|node| node.as_ref().clone())
    }

    fn get_node_by_id_shared(&self, id: &str) -> Option<Arc<Node>> {
        self.snapshot.by_id.get(id).cloned()
    }

    fn get_supertypes(&self, type_name: &str, language: Language) -> Vec<String> {
        // Union implements/extends targets of every same-named type node,
        // reading the per-chunk edge adjacency instead of the live store
        // (matches `StoreResolutionContext::get_supertypes`).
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
            let Some(adjacency) = self.edges.get(&tn.id) else {
                continue;
            };
            for edge in adjacency {
                if !matches!(edge.kind, EdgeKind::Implements | EdgeKind::Extends) {
                    continue;
                }
                if let Some(target) = self.snapshot.by_id.get(&edge.target) {
                    if !target.name.is_empty() && target.name != type_name {
                        supertypes.insert(target.name.clone());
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
        let Some(adjacency) = self.edges.get(id) else {
            return Vec::new();
        };
        let mut edges: Vec<&AdjacentEdge> = adjacency
            .iter()
            .filter(|edge| matches!(edge.kind, EdgeKind::Implements | EdgeKind::Extends))
            .collect();
        // In the order the clauses write them (the store context's order).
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
            .filter_map(|edge| self.snapshot.by_id.get(&edge.target).cloned())
            .collect()
    }

    fn reads_superclass_nodes(&self) -> bool {
        true
    }

    fn get_superclass_nodes(&self, id: &str) -> Vec<Arc<Node>> {
        let Some(adjacency) = self.edges.get(id) else {
            return Vec::new();
        };
        let mut edges: Vec<&AdjacentEdge> = adjacency
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Extends)
            .collect();
        // In the order the clause writes them (the store context's order).
        edges.sort_by(|a, b| (a.line, a.col, &a.target).cmp(&(b.line, b.col, &b.target)));
        edges
            .iter()
            .filter_map(|edge| self.snapshot.by_id.get(&edge.target).cloned())
            .collect()
    }

    fn get_import_mappings(&self, file_path: &str, language: Language) -> Vec<ImportMapping> {
        self.caches
            .import_mappings
            .get_or_init(file_path, || {
                #[cfg(test)]
                self.caches
                    .counters
                    .import_parses
                    .fetch_add(1, Ordering::Relaxed);
                Arc::new(
                    self.read_file_cached(file_path)
                        .map(|text| import_resolver::extract_import_mappings(&text, language))
                        .unwrap_or_default(),
                )
            })
            .as_ref()
            .clone()
    }

    fn get_project_aliases(&self) -> Option<AliasMap> {
        self.snapshot.project_aliases.clone()
    }

    fn get_nearest_aliases(&self, from_file: &str) -> Option<AliasMap> {
        self.nearest_aliases_from(&crate::path_aliases::nearest_alias_walk(from_file))
    }

    fn get_workspace_packages(&self) -> Option<WorkspacePackages> {
        self.snapshot.workspace_packages.clone()
    }

    fn python_write_index(&self) -> Arc<crate::python_globals::PythonWriteIndex> {
        Arc::clone(
            self.caches
                .python_write_index
                .get_or_init(|| Arc::new(crate::python_globals::PythonWriteIndex::build(self))),
        )
    }

    fn cpp_namespace_tables(&self) -> Arc<crate::cpp_namespaces::CppNamespaceTables> {
        Arc::clone(self.caches.cpp_namespace_tables.get_or_init(|| {
            self.recorded_namespace_tables
                .clone()
                .unwrap_or_else(|| Arc::new(crate::cpp_namespaces::CppNamespaceTables::new()))
        }))
    }

    fn kotlin_tables(&self) -> Arc<crate::kotlin_scope::KotlinTables> {
        Arc::clone(
            self.caches
                .kotlin_tables
                .get_or_init(|| Arc::new(crate::kotlin_scope::KotlinTables::new())),
        )
    }

    fn spring_tables(&self) -> Arc<crate::frameworks::spring::SpringTables> {
        Arc::clone(
            self.caches
                .spring_tables
                .get_or_init(|| Arc::new(crate::frameworks::spring::SpringTables::new())),
        )
    }

    fn drupal_tables(&self) -> Arc<crate::frameworks::drupal::DrupalTables> {
        Arc::clone(
            self.caches
                .drupal_tables
                .get_or_init(|| Arc::new(crate::frameworks::drupal::DrupalTables::new())),
        )
    }

    fn scala_tables(&self) -> Arc<crate::scala_scope::ScalaTables> {
        Arc::clone(
            self.caches
                .scala_tables
                .get_or_init(|| Arc::new(crate::scala_scope::ScalaTables::new())),
        )
    }

    fn csharp_tables(&self) -> Arc<crate::csharp_types::CsharpTables> {
        Arc::clone(
            self.caches
                .csharp_tables
                .get_or_init(|| Arc::new(crate::csharp_types::CsharpTables::new())),
        )
    }

    fn member_tables(&self) -> Arc<crate::member_types::MemberTables> {
        Arc::clone(
            self.caches
                .member_tables
                .get_or_init(|| Arc::new(crate::member_types::MemberTables::new())),
        )
    }

    fn ruby_tables(&self) -> Arc<crate::ruby_scope::RubyTables> {
        Arc::clone(
            self.caches
                .ruby_tables
                .get_or_init(|| Arc::new(crate::ruby_scope::RubyTables::new())),
        )
    }

    fn php_tables(&self) -> Arc<crate::php_scope::PhpTables> {
        Arc::clone(
            self.caches
                .php_tables
                .get_or_init(|| Arc::new(crate::php_scope::PhpTables::new())),
        )
    }

    fn lua_tables(&self) -> Arc<crate::lua_scope::LuaTables> {
        Arc::clone(
            self.caches
                .lua_tables
                .get_or_init(|| Arc::new(crate::lua_scope::LuaTables::new())),
        )
    }

    fn lua_loaders(&self) -> &codegraph_extract::LuaLoaders {
        &self.lua_loaders
    }

    fn dart_tables(&self) -> Arc<crate::dart_scope::DartTables> {
        Arc::clone(
            self.caches
                .dart_tables
                .get_or_init(|| Arc::new(crate::dart_scope::DartTables::new())),
        )
    }

    fn dart_libraries(&self) -> Arc<crate::dart_libraries::DartLibraries> {
        Arc::clone(
            self.caches
                .dart_libraries
                .get_or_init(|| Arc::new(crate::dart_libraries::DartLibraries::new())),
        )
    }

    fn cfml_tables(&self) -> Arc<crate::cfml_scope::CfmlTables> {
        Arc::clone(
            self.caches
                .cfml_tables
                .get_or_init(|| Arc::new(crate::cfml_scope::CfmlTables::new())),
        )
    }

    fn swift_tables(&self) -> Arc<crate::swift_type_visibility::SwiftTables> {
        Arc::clone(
            self.caches
                .swift_tables
                .get_or_init(|| Arc::new(crate::swift_type_visibility::SwiftTables::new())),
        )
    }

    fn objc_tables(&self) -> Arc<crate::objc_scope::ObjcTables> {
        Arc::clone(
            self.caches
                .objc_tables
                .get_or_init(|| Arc::new(crate::objc_scope::ObjcTables::new())),
        )
    }

    fn go_tables(&self) -> Arc<crate::go_packages::GoTables> {
        Arc::clone(
            self.caches
                .go_tables
                .get_or_init(|| Arc::new(crate::go_packages::GoTables::new())),
        )
    }

    fn rust_tables(&self) -> Arc<crate::rust_modules::RustTables> {
        Arc::clone(
            self.caches
                .rust_tables
                .get_or_init(|| Arc::new(crate::rust_modules::RustTables::new())),
        )
    }

    fn solidity_tables(&self) -> Arc<crate::solidity_scope::SolidityTables> {
        Arc::clone(
            self.caches
                .solidity_tables
                .get_or_init(|| Arc::new(crate::solidity_scope::SolidityTables::new())),
        )
    }

    fn route_tables(&self) -> Arc<crate::frameworks::route_href::RouteTables> {
        Arc::clone(self.caches.route_tables.get_or_init(Default::default))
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
        self.caches.function_scopes.get_or_init(file_path, || {
            Arc::new(crate::name_matcher::FileCallables::of(
                &self.get_nodes_in_file_shared(file_path),
            ))
        })
    }

    fn file_methods(&self, file_path: &str) -> Arc<crate::name_matcher::FileMethods> {
        self.caches.file_methods.get_or_init(file_path, || {
            Arc::new(crate::name_matcher::FileMethods::of(
                &self.get_nodes_in_file_shared(file_path),
            ))
        })
    }

    fn method_files(&self, name: &str) -> Option<Arc<std::collections::HashSet<String>>> {
        Some(crate::name_matcher::method_files_of(name, self))
    }

    fn name_matcher_tables(&self) -> Arc<crate::name_matcher::NameMatcherTables> {
        Arc::clone(
            self.caches
                .name_matcher_tables
                .get_or_init(|| Arc::new(crate::name_matcher::NameMatcherTables::new())),
        )
    }

    fn mockless_view(&self, from_file: &str) -> Option<&dyn ResolutionContext> {
        if self.hidden.is_some() {
            return None;
        }
        let hidden = self
            .caches
            .mockless
            .get_or_init(|| HiddenSnapshot::of(&self.snapshot, true, None).map(Arc::new))
            .as_ref()?;
        if is_test_path(from_file) {
            return None;
        }
        Some(
            self.twin
                .get_or_init(|| Box::new(self.hidden_twin(hidden)))
                .as_ref(),
        )
    }

    fn class_expression_free_view(&self, reference: &RefView) -> Option<&dyn ResolutionContext> {
        if self
            .hidden
            .as_ref()
            .is_some_and(|hidden| hidden.class_expressions.is_some())
            || !crate::js_class_expressions::is_class_expression_ref_language(reference.language)
        {
            return None;
        }
        let expressions = self.class_expressions()?;
        if !expressions.hides_from(reference) {
            return None;
        }
        let hides_mocks = self
            .hidden
            .as_ref()
            .is_some_and(|hidden| hidden.hides_mocks);
        let hidden = self
            .caches
            .class_expression_free
            .get_or_init(|| {
                HiddenSnapshot::of(&self.snapshot, hides_mocks, Some(expressions)).map(Arc::new)
            })
            .as_ref()?;
        Some(
            self.class_expression_twin
                .get_or_init(|| Box::new(self.hidden_twin(hidden)))
                .as_ref(),
        )
    }

    fn hidden_class_expressions(&self) -> Option<Arc<ClassExpressions>> {
        self.hidden
            .as_ref()
            .and_then(|hidden| hidden.class_expressions.clone())
    }

    fn manifest_scope(&self, dir: &str) -> Arc<ManifestScope> {
        // A directory's parent is another key, so the memo never re-enters
        // the entry it is filling.
        self.caches
            .manifest_scopes
            .get_or_init(dir, || Arc::new(read_manifest_scope(dir, self)))
    }

    fn get_go_module(&self) -> Option<GoModule> {
        self.snapshot.go_module.clone()
    }

    fn get_go_modules(&self) -> Vec<GoModule> {
        self.snapshot.go_modules.clone()
    }

    fn get_rust_crates(&self) -> Arc<crate::rust_scope::RustCrates> {
        Arc::clone(&self.snapshot.rust_crates)
    }

    fn list_directories(&self, dir: &str) -> Vec<String> {
        crate::frameworks::cargo_workspace::list_directories_within(
            &self.snapshot.project_root,
            dir,
        )
    }

    fn cargo_workspace_crates(&self) -> Arc<crate::frameworks::cargo_workspace::CrateMap> {
        Arc::clone(
            self.caches
                .cargo_workspace_crates
                .get_or_init(|| Arc::new(crate::frameworks::cargo_workspace::crate_map(self))),
        )
    }

    fn get_re_exports(&self, file_path: &str, _language: Language) -> Vec<ReExport> {
        self.caches
            .re_exports
            .get_or_init(file_path, || {
                #[cfg(test)]
                self.caches
                    .counters
                    .re_export_parses
                    .fetch_add(1, Ordering::Relaxed);
                // In the BARREL file's own language, by its path alone, as the
                // store context reads it: the memo is keyed on the path.
                Arc::new(
                    crate::context::re_export_language(file_path)
                        .and_then(|language| {
                            self.read_file_cached(file_path)
                                .map(|text| import_resolver::extract_re_exports(&text, language))
                        })
                        .unwrap_or_default(),
                )
            })
            .as_ref()
            .clone()
    }
}

/// Build the per-chunk [`EdgeAdjacency`] map from the live store: every
/// `implements`/`extends` edge of every node, grouped by source id in
/// `edges_by_source_kind` order (Implements before Extends). T4 calls this
/// before each chunk's parallel resolve so [`SnapshotResolutionContext::get_supertypes`]
/// sees the same edges the store context would.
pub fn build_edge_adjacency(store: &Store) -> anyhow::Result<EdgeAdjacency> {
    let mut adjacency: HashMap<String, Vec<AdjacentEdge>> = HashMap::new();
    // Two graph-wide indexed queries replace two queries PER NODE. Query kinds
    // in this order to preserve the old adjacency ordering exactly.
    for edge_kind in [EdgeKind::Implements, EdgeKind::Extends] {
        for edge in store.edges_by_kind(edge_kind)? {
            let entry = AdjacentEdge::of(&edge);
            adjacency.entry(edge.source).or_default().push(entry);
        }
    }
    Ok(Arc::new(adjacency))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{Edge, FileRecord};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let mut p = std::env::temp_dir();
        p.push(format!("cg-snap-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).expect("mkdir");
        p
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

    fn populated_store(root: &std::path::Path) -> Store {
        let mut store = Store::open(&root.join("index.db")).expect("open");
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
        store
    }

    /// W7-09a (upstream #2165): the snapshot reads a file's nearest aliases
    /// as the store context does, from the first directory up whose own
    /// config declares `paths`, and none below the root's.
    #[test]
    fn a_snapshot_reads_the_nearest_configs_aliases() {
        let root = temp_root("nearest-aliases");
        std::fs::create_dir_all(root.join("apps/web/src/pages")).unwrap();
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
        let store = Store::open(&root.join("index.db")).expect("open");
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        for file in [
            "apps/web/src/pages/a.tsx",
            "apps/web/src/b.tsx",
            "apps/web/c.ts",
        ] {
            let web = ctx
                .get_nearest_aliases(file)
                .expect("the web app's aliases");
            assert!(web.base_url.ends_with("/apps/web"), "{file}");
        }
        assert!(ctx.get_nearest_aliases("apps/other/a.ts").is_none());
        assert!(ctx.get_nearest_aliases("a.ts").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// W7-07: a snapshot's routers share one set of route tables.
    #[test]
    fn a_snapshot_keeps_one_set_of_route_tables() {
        let root = temp_root("route-tables");
        let store = Store::open(&root.join("index.db")).expect("open");
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        assert!(Arc::ptr_eq(&ctx.route_tables(), &ctx.route_tables()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// W5-08: the snapshot context answers a declaration's enclosing
    /// function from its per-file memo exactly as the qualified-name lookup
    /// does, before and after the memo holds the file.
    #[test]
    fn snapshot_encloses_as_the_qualified_name_lookup_does() {
        let root = temp_root("enclosing");
        let mut store = Store::open(&root.join("index.db")).expect("open");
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
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap())
            .expect("snapshot");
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

    /// W10-04: the per-file and per-kind lists hold only their handles. Each
    /// was collected from the store's `Vec<Node>` in place and kept that
    /// buffer, a node's size of room per 8-byte handle, through the whole
    /// resolution pass.
    #[test]
    fn snapshot_lists_keep_no_node_sized_buffers() {
        let root = temp_root("list-room");
        let mut store = Store::open(&root.join("index.db")).expect("open");
        store.upsert_file(&file_record("a.ts", 40)).unwrap();
        let nodes: Vec<Node> = (0..40_i64)
            .map(|i| {
                node(
                    &format!("f{i}"),
                    &format!("F{i}"),
                    NodeKind::Function,
                    "a.ts",
                    i + 1,
                    0,
                )
            })
            .collect();
        store.upsert_nodes(&nodes).unwrap();
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap())
            .expect("snapshot");
        let lists = ctx
            .snapshot
            .by_file_path
            .values()
            .chain(ctx.snapshot.by_kind.values());
        let mut checked = 0;
        for list in lists.filter(|list| !list.is_empty()) {
            assert!(
                list.capacity() <= 2 * list.len().max(4),
                "a list of {} handles keeps room for {}",
                list.len(),
                list.capacity()
            );
            checked += 1;
        }
        assert!(
            checked >= 2,
            "the file's list and the function list were checked"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn from_store_builds_node_lookups() {
        let root = temp_root("build");
        let store = populated_store(&root);
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap())
            .expect("snapshot");

        assert_eq!(ctx.get_nodes_in_file("a.ts").len(), 2);
        assert_eq!(ctx.get_nodes_by_name("Child").len(), 1);
        assert_eq!(ctx.get_nodes_by_qualified_name("Child").len(), 1);
        assert_eq!(ctx.get_nodes_by_kind(NodeKind::Class).len(), 1);
        assert_eq!(ctx.get_nodes_by_lower_name("child").len(), 1);
        assert!(ctx.get_node_by_id("child").is_some());
        assert!(ctx.get_node_by_id("missing").is_none());
        let by_name = ctx.get_nodes_by_name_shared("Child");
        let by_file = ctx.get_nodes_in_file_shared("a.ts");
        let by_kind = ctx.get_nodes_by_kind_shared(NodeKind::Class);
        let by_id = ctx.get_node_by_id_shared("child").expect("shared id");
        assert!(Arc::ptr_eq(&by_name[0], &by_file[0]));
        assert!(Arc::ptr_eq(&by_name[0], &by_kind[0]));
        assert!(Arc::ptr_eq(&by_name[0], &by_id));
        assert!(ctx.known_node_names().contains(&"Child".to_string()));
        assert_eq!(ctx.get_project_root(), root.to_str().unwrap());
        assert!(ctx.get_nodes_in_file("nope.ts").is_empty());
        assert!(ctx.get_nodes_by_name("Nope").is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// S1f: the snapshot context reads no path that leaves the project root
    /// lexically, through any of its readers, though a readable file sits
    /// there; a file inside the root is read as before.
    #[test]
    fn reads_never_leave_the_project_root() {
        let root = temp_root("outside-read");
        let outside = root.parent().unwrap().join(format!(
            "outside-{}",
            root.file_name().unwrap().to_string_lossy()
        ));
        let name = outside.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("secret.ts"),
            "export const s = 'S1F_SENTINEL';\n",
        )
        .unwrap();
        std::fs::write(root.join("inside.ts"), "export const i = 'S1F_SENTINEL';\n").unwrap();
        let store = populated_store(&root);
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        let escapes = [
            format!("../{name}/secret.ts"),
            format!("a/../../{name}/secret.ts"),
            outside.join("secret.ts").to_string_lossy().into_owned(),
        ];
        let read: Vec<&String> = escapes
            .iter()
            .filter(|path| {
                ctx.read_file_shared(path).is_some()
                    || ctx.read_file(path).is_some()
                    || ctx.is_file_readable(path)
                    || ctx.source_facts(path).is_some()
            })
            .collect();
        let mut files = escapes.to_vec();
        files.push("inside.ts".to_string());
        let matched = ctx.files_containing(&files, &["S1F_SENTINEL"]);
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();

        assert!(read.is_empty(), "read outside the root: {read:?}");
        assert_eq!(matched, ["inside.ts"]);
    }

    #[test]
    fn file_exists_uses_known_set_and_fs() {
        let root = temp_root("exists");
        let outside = root.parent().unwrap().join(format!(
            "outside-{}",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.ts"), "x").unwrap();
        let store = populated_store(&root);
        std::fs::write(root.join("ondisk.ts"), "x").unwrap();
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        assert!(ctx.file_exists("a.ts"));
        assert!(ctx.file_exists("ondisk.ts"));
        assert!(!ctx.file_exists("nowhere.ts"));
        // Only the index's own files are indexed; the disk fallback is not.
        assert!(ctx.is_indexed_file("a.ts"));
        assert!(!ctx.is_indexed_file("ondisk.ts"));
        assert!(
            !ctx.file_exists(&format!(
                "../{}/secret.ts",
                outside.file_name().unwrap().to_string_lossy()
            )),
            "an existing file outside the project must not become an existence oracle"
        );
        assert!(ctx.get_all_files().contains(&"a.ts".to_string()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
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
        let store = Store::open(&root.join("index.db")).unwrap();
        std::fs::write(root.join("Tok.vue"), SFC_RE_EXPORTS).unwrap();
        std::fs::write(root.join("notes.md"), "export * from './y';\n").unwrap();
        let expected = import_resolver::extract_re_exports(SFC_RE_EXPORTS, Language::TypeScript);
        assert_eq!(expected.len(), 2, "{expected:?}");
        for order in [
            [Language::Vue, Language::TypeScript],
            [Language::TypeScript, Language::Vue],
        ] {
            let ctx =
                SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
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
    fn read_file_and_import_and_re_exports_are_cached() {
        let root = temp_root("read");
        let store = Store::open(&root.join("index.db")).unwrap();
        let original =
            "import { foo } from './c';\nexport { foo } from './c';\nexport * from './d';\n";
        std::fs::write(root.join("b.ts"), original).unwrap();
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();

        assert_eq!(ctx.read_file("b.ts").as_deref(), Some(original));
        let imports = ctx.get_import_mappings("b.ts", Language::TypeScript);
        let re_exports = ctx.get_re_exports("b.ts", Language::TypeScript);
        assert!(!imports.is_empty());
        assert!(!re_exports.is_empty());

        // All three caches retain the first immutable-run view, including across
        // the per-chunk context clones used by the parallel resolver.
        std::fs::write(
            root.join("b.ts"),
            "import { changed } from './new';\nexport { changed } from './new';\n",
        )
        .unwrap();
        let cloned = ctx.with_edge_adjacency(Arc::new(HashMap::new()));
        assert_eq!(cloned.read_file("b.ts").as_deref(), Some(original));
        assert_eq!(
            cloned.get_import_mappings("b.ts", Language::TypeScript),
            imports
        );
        assert_eq!(
            cloned.get_re_exports("b.ts", Language::TypeScript),
            re_exports
        );

        assert!(ctx.read_file("missing.ts").is_none());
        assert!(!ctx.is_file_readable("missing.ts"));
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

    #[test]
    fn source_facts_are_shared_once_per_file_across_chunk_clones() {
        let root = temp_root("facts");
        let store = Store::open(&root.join("index.db")).unwrap();
        let source = "const a = 1;\nexport function b() {}\n";
        std::fs::write(root.join("f.ts"), source).unwrap();
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        let cloned = ctx.with_edge_adjacency(Arc::new(HashMap::new()));

        let first = ctx.source_facts("f.ts").expect("readable file has facts");
        let second = cloned.source_facts("f.ts").expect("shared cache");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.source(), source);
        assert_eq!(
            ctx.caches
                .counters
                .source_facts_builds
                .load(Ordering::Relaxed),
            1
        );
        // The shared buffer is the cached content, not a copy.
        let shared = ctx.read_file_shared("f.ts").unwrap();
        assert!(Arc::ptr_eq(&shared, &ctx.read_file_shared("f.ts").unwrap()));
        assert!(ctx.source_facts("missing.ts").is_none());
        // No indexed nodes here, so no file reports an exported node.
        assert!(!ctx.file_has_exported_node("f.ts"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bounded_file_memo_is_single_flight_and_bounded() {
        let cache = Arc::new(BoundedFileMemo::new(2));
        let starts = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut workers = Vec::new();
        for _ in 0..8 {
            let cache = Arc::clone(&cache);
            let starts = Arc::clone(&starts);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                cache.get_or_init("shared.ts", || {
                    starts.fetch_add(1, Ordering::Relaxed);
                    7
                })
            }));
        }
        for worker in workers {
            assert_eq!(worker.join().unwrap(), 7);
        }
        assert_eq!(starts.load(Ordering::Relaxed), 1);

        assert_eq!(cache.get_or_init("second.ts", || 2), 2);
        assert_eq!(cache.get_or_init("third.ts", || 3), 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.get_or_init("shared.ts", || {
                starts.fetch_add(1, Ordering::Relaxed);
                9
            }),
            9,
            "the oldest entry is reloaded after bounded eviction"
        );
        assert_eq!(starts.load(Ordering::Relaxed), 2);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn parallel_file_derived_lookups_initialize_once() {
        let root = temp_root("parallel-cache");
        let store = Store::open(&root.join("index.db")).unwrap();
        std::fs::write(
            root.join("b.ts"),
            "import { foo } from './c';\nexport { foo } from './c';\n",
        )
        .unwrap();
        let ctx = Arc::new(
            SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap(),
        );
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let mut workers = Vec::new();
        for _ in 0..16 {
            let ctx = Arc::clone(&ctx);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                assert!(ctx.read_file("b.ts").is_some());
                assert!(
                    !ctx.get_import_mappings("b.ts", Language::TypeScript)
                        .is_empty()
                );
                assert!(!ctx.get_re_exports("b.ts", Language::TypeScript).is_empty());
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }

        assert_eq!(
            ctx.cache_counts(),
            (1, 1, 1),
            "file I/O and both parsers are single-flight across rayon-style callers"
        );
        let cloned = ctx.with_edge_adjacency(Arc::new(HashMap::new()));
        assert!(cloned.read_file("b.ts").is_some());
        assert!(
            !cloned
                .get_import_mappings("b.ts", Language::TypeScript)
                .is_empty()
        );
        assert!(
            !cloned
                .get_re_exports("b.ts", Language::TypeScript)
                .is_empty()
        );
        assert_eq!(cloned.cache_counts(), (1, 1, 1));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn get_supertypes_empty_without_edges() {
        let root = temp_root("noedges");
        let store = populated_store(&root);
        let ctx = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        // No edge adjacency installed yet → empty, matching the store context
        // before edges are persisted.
        assert!(ctx.get_supertypes("Child", Language::TypeScript).is_empty());
        assert!(ctx.get_supertypes("Nope", Language::TypeScript).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn get_supertypes_reads_installed_adjacency() {
        let root = temp_root("edges");
        let store = populated_store(&root);
        let adjacency = build_edge_adjacency(&store).expect("adjacency");
        assert!(adjacency.contains_key("child"));

        let base = SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        // `with_edge_adjacency` shares the node snapshot but swaps the edge map.
        let ctx = base.with_edge_adjacency(Arc::clone(&adjacency));
        assert_eq!(
            ctx.get_supertypes("Child", Language::TypeScript),
            vec!["Base".to_string()]
        );

        // `set_edge_adjacency` mutates in place with the same effect.
        let mut owned =
            SnapshotResolutionContext::from_store(&store, root.to_str().unwrap()).unwrap();
        owned.set_edge_adjacency(adjacency);
        assert_eq!(
            owned.get_supertypes("Child", Language::TypeScript),
            vec!["Base".to_string()]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn build_edge_adjacency_empty_store() {
        let root = temp_root("emptyadj");
        let store = Store::open(&root.join("index.db")).unwrap();
        let adjacency = build_edge_adjacency(&store).expect("adjacency");
        assert!(adjacency.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn build_edge_adjacency_bulk_query_keeps_kind_order() {
        let root = temp_root("adj-order");
        let mut store = Store::open(&root.join("index.db")).unwrap();
        store.upsert_file(&file_record("a.ts", 3)).unwrap();
        store
            .upsert_nodes(&[
                node("child", "Child", NodeKind::Class, "a.ts", 1, 0),
                node(
                    "implemented",
                    "Implemented",
                    NodeKind::Interface,
                    "a.ts",
                    2,
                    0,
                ),
                node("extended", "Extended", NodeKind::Class, "a.ts", 3, 0),
            ])
            .unwrap();
        store
            .insert_edges(&[
                Edge {
                    id: None,
                    source: "child".to_string(),
                    target: "extended".to_string(),
                    kind: EdgeKind::Extends,
                    metadata: None,
                    line: Some(1),
                    col: Some(0),
                    provenance: None,
                },
                Edge {
                    id: None,
                    source: "child".to_string(),
                    target: "implemented".to_string(),
                    kind: EdgeKind::Implements,
                    metadata: None,
                    line: Some(1),
                    col: Some(0),
                    provenance: None,
                },
            ])
            .unwrap();

        let adjacency = build_edge_adjacency(&store).unwrap();
        assert_eq!(
            adjacency
                .get("child")
                .unwrap()
                .iter()
                .map(|edge| (edge.target.clone(), edge.kind))
                .collect::<Vec<_>>(),
            vec![
                ("implemented".to_string(), EdgeKind::Implements),
                ("extended".to_string(), EdgeKind::Extends),
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn snapshot_context_is_sync() {
        fn assert_sync<T: Sync>() {}
        assert_sync::<SnapshotResolutionContext>();
    }
}
