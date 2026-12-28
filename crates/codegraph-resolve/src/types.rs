//! Reference-resolution types.
//!
//! Ports `upstream resolution/types.ts`. The upstream `UnresolvedRef`
//! interface (types.ts:12-29) is the denormalized, in-memory resolution shape
//! (it always carries `filePath`/`language`), distinct from the persisted
//! [`codegraph_core::types::UnresolvedRef`] row read from the store. We model it
//! here as [`RefView`] so the two never get confused.

use crate::source_facts::SourceFacts;
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind, ReferenceSubkind};
use std::sync::Arc;

/// The ES-module family: the languages where a symbol declared in another file is
/// visible ONLY through an explicit `import`, each of them one whose imports
/// [`crate::import_resolver::extract_import_mappings`] reads through
/// `extract_js_imports`. That function reads Astro's frontmatter imports too,
/// but Astro is not in this set: the receiver-type rules that read it leave an
/// Astro file out.
///
/// Reading every import of such a file is what makes "declared in this file, or
/// imported into it" a sound visibility oracle here and nowhere else: a
/// package- or namespace-scoped language (Go, Java, Kotlin, C#, Rust, Scala,
/// Dart) makes a sibling-file type
/// visible with no import at all, so the same predicate would delete real edges
/// there. ArkTS is in it (W7-24a1): its modules import as TypeScript's do, as
/// upstream's `ESM_FAMILY` has it (`name-matcher.ts`, `b635dd46` 1360).
pub const ESM_LANGUAGES: [Language; 7] = [
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
    Language::Svelte,
    Language::Vue,
    Language::ArkTs,
];

/// Is `language` in the [`ESM_LANGUAGES`] family?
pub fn is_esm_language(language: Language) -> bool {
    ESM_LANGUAGES.contains(&language)
}

/// Node kinds that DECLARE a name usable as a type.
///
/// Two readings, deliberately one list:
/// - the only legal targets of an `extends`/`implements` reference — a
///   `property`, `enum_member` or `method` sharing a supertype's name is not a
///   supertype (#1537/#1536); and
/// - the same-file declarations that BIND a type name at a call site, which is
///   what the receiver-type visibility gate reads (#1566). A TS
///   `namespace Foo {}` binds `Foo` as much as a `class Foo` does, which is why
///   `Module`/`Namespace` belong here too.
///
/// Matches upstream's 11-kind set: `Union` joined it when `NodeKind::Union` was
/// added (PR #1516), because a C/C++/ObjC/Rust `union` declares a type name
/// exactly as a `struct` does.
pub const TYPE_DECLARING_KINDS: [NodeKind; 11] = [
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::Interface,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Enum,
    NodeKind::TypeAlias,
    NodeKind::Component,
    NodeKind::Module,
    NodeKind::Namespace,
];

/// Does `kind` declare a name usable as a type ([`TYPE_DECLARING_KINDS`])?
pub fn declares_type_name(kind: NodeKind) -> bool {
    TYPE_DECLARING_KINDS.contains(&kind)
}

/// Node kinds an `imports` reference may NEVER target.
///
/// A member of a type is not importable on its own, so an `imports` reference
/// landing on one is fabricated: `import * as path from 'node:path'` binding to
/// some class's `path` property (#1537). Stated as a DENY list rather than an
/// allow list because the importable set is open-ended — a file, class, function,
/// constant, variable, type alias and enum are all legitimately importable — while
/// the members that are not form a small, closed set.
pub const NON_IMPORTABLE_KINDS: [NodeKind; 5] = [
    NodeKind::Property,
    NodeKind::Field,
    NodeKind::Method,
    NodeKind::EnumMember,
    NodeKind::Parameter,
];

/// Is `kind` a legal target for an `imports` reference?
pub fn is_importable_kind(kind: NodeKind) -> bool {
    !NON_IMPORTABLE_KINDS.contains(&kind)
}

/// Is `kind` an inheritance reference, i.e. one whose target must be a type
/// ([`TYPE_DECLARING_KINDS`])?
///
/// Judged on the reference kind as EXTRACTED. `create_edges` later promotes
/// `Extends` → `Implements` when the target is an interface/protocol, so an
/// `Extends` reference must be tested against the supertype set BEFORE that
/// promotion, not after.
pub fn is_inheritance_ref(kind: EdgeKind) -> bool {
    matches!(kind, EdgeKind::Extends | EdgeKind::Implements)
}

/// May a reference of kind `reference_kind` resolve to a node of kind
/// `target_kind`? (#1537/#1536)
///
/// The two gates of item 6's kind eligibility, in one predicate so the candidate
/// filter and the resolution seam cannot drift apart. Every other reference kind
/// is unconstrained here and resolves exactly as before.
/// Whether `target` may be the target of a `reference_kind` reference:
/// [`kind_is_eligible_target`] plus the one language exception upstream
/// makes (`isSupertypeTarget`, #1824) — a Scala `object` is a singleton
/// value, never a parent type, even though Ruby modules are inheritable.
pub fn node_is_eligible_target(reference_kind: EdgeKind, target: &Node) -> bool {
    if is_inheritance_ref(reference_kind) && is_scala_singleton(target) {
        return false;
    }
    kind_is_eligible_target(reference_kind, target.kind)
}

/// A Scala `object` (extracted as a `Module`).
pub fn is_scala_singleton(node: &Node) -> bool {
    node.language == Language::Scala && node.kind == NodeKind::Module
}

pub fn kind_is_eligible_target(reference_kind: EdgeKind, target_kind: NodeKind) -> bool {
    if is_inheritance_ref(reference_kind) {
        return declares_type_name(target_kind);
    }
    if reference_kind == EdgeKind::Imports {
        return is_importable_kind(target_kind);
    }
    true
}

/// An unresolved reference in resolution-ready form.
///
/// Ports the upstream `UnresolvedRef` interface (`types.ts:12-29`). Unlike the
/// stored [`codegraph_core::types::UnresolvedRef`], `file_path` and `language`
/// are always populated (the orchestrator denormalizes them from the source
/// node when the row omitted them — `index.ts:522-531`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefView {
    /// `unresolved_refs.id` of the PERSISTED row this view was read from
    /// (`INTEGER PRIMARY KEY AUTOINCREMENT`, so unique per row), threaded through
    /// resolution so cleanup can delete EXACTLY the row that resolved (#1269/#1270,
    /// upstream `e871c49`).
    ///
    /// `None` for a view that was never persisted — a `FrameworkResolver`
    /// synthesizes `RefView`s in memory, and a test may build one by hand. Such a
    /// view identifies no row, so it must never delete anything; the cleanup path
    /// skips it.
    pub row_id: Option<i64>,
    /// ID of the source node containing the reference (`fromNodeId`).
    pub from_node_id: String,
    /// The name being referenced (`referenceName`).
    pub reference_name: String,
    /// Type of reference (`referenceKind`).
    pub reference_kind: EdgeKind,
    /// Line where the reference occurs.
    pub line: i64,
    /// Column where the reference occurs.
    pub column: i64,
    /// File path where the reference occurs.
    pub file_path: String,
    /// Language of the source file.
    pub language: Language,
    /// Mirrors [`codegraph_core::types::UnresolvedRef::is_function_ref`] — a
    /// upstream `function_ref` callback registration that resolves to a
    /// `references` edge tagged `fnRef: true`.
    pub is_function_ref: bool,
    /// Finer structural extraction label (Godot only); `None` otherwise. Threaded
    /// like `is_function_ref` into the persisted row's `reference_subkind` column.
    pub reference_subkind: Option<ReferenceSubkind>,
}

/// How a reference was resolved.
///
/// Ports the `ResolvedRef['resolvedBy']` union (`types.ts:42`). The exact
/// strings feed `edges.metadata.resolvedBy`, so [`ResolvedBy::as_str`] must
/// match the upstream byte-for-byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBy {
    ExactMatch,
    Import,
    QualifiedName,
    Framework, // produced by a FrameworkResolver (react/vue/nestjs in v1)
    Fuzzy,
    InstanceMethod,
    FilePath,
    FunctionRef,
}

impl ResolvedBy {
    /// The upstream `resolvedBy` string written to `edges.metadata`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExactMatch => "exact-match",
            Self::Import => "import",
            Self::QualifiedName => "qualified-name",
            Self::Framework => "framework", // FrameworkResolver extension-point output
            Self::Fuzzy => "fuzzy",
            Self::InstanceMethod => "instance-method",
            Self::FilePath => "file-path",
            Self::FunctionRef => "function-ref",
        }
    }
}

/// A resolved reference.
///
/// Ports the upstream `ResolvedRef` interface (`types.ts:39-71`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedRef {
    /// Original unresolved reference.
    pub original: RefView,
    /// ID of the target node.
    pub target_node_id: String,
    /// Confidence score (0-1).
    pub confidence: f64,
    /// How it was resolved.
    pub resolved_by: ResolvedBy,
    /// What a framework resolver adds to the edges this resolution draws;
    /// `None` for a plain edge of the reference's own kind.
    pub edge: Option<Box<EdgeShape>>,
    /// Picked by a name-only strategy, the receiver's word rather than its
    /// type (upstream `byName`, `3a93f57a`). Not persisted.
    pub by_name: bool,
}

impl ResolvedRef {
    /// A resolution drawing one plain edge of the reference's own kind.
    #[must_use]
    pub fn new(
        original: RefView,
        target_node_id: String,
        confidence: f64,
        resolved_by: ResolvedBy,
    ) -> Self {
        Self {
            original,
            target_node_id,
            confidence,
            resolved_by,
            edge: None,
            by_name: false,
        }
    }

    /// This resolution as a name-only strategy picked it: a guess from the
    /// receiver's word, not from its type.
    #[must_use]
    pub fn guessed_by_name(mut self) -> Self {
        self.by_name = true;
        self
    }

    /// This resolution drawing the edges `edge` describes.
    #[must_use]
    pub fn with_edge(mut self, edge: EdgeShape) -> Self {
        self.edge = Some(Box::new(edge));
        self
    }

    /// This resolution as the framework resolver `framework` made it: the
    /// edge to its target names that resolver in `metadata.framework`
    /// (upstream #2159), so a bridge or router hop says how it got into the
    /// graph, as a synthesized edge's `synthesizedBy` does. The edges to
    /// [`EdgeShape::also_targets`] keep their own metadata, as upstream's do.
    #[must_use]
    pub fn named_by(mut self, framework: &str) -> Self {
        self.edge
            .get_or_insert_with(Box::default)
            .metadata
            .insert("framework".to_string(), serde_json::json!(framework));
        self
    }
}

/// The edges a framework resolution draws when they are not one plain edge
/// of the reference's own kind (upstream `ResolvedRef.edgeKind`, `metadata`
/// and `alsoTargets`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EdgeShape {
    /// The edges' kind when it is not the reference's own: a router turns a
    /// `calls` reference into a `navigates` edge.
    pub edge_kind: Option<EdgeKind>,
    /// Metadata persisted on the edge to the resolution's target (`href`, …).
    pub metadata: serde_json::Map<String, serde_json::Value>,
    /// The other targets, when one reference names several: a navigation
    /// whose destination is a conditional reaches every arm. Each is an edge
    /// of its own with its own metadata, sharing the kind and confidence; the
    /// reference still resolves once.
    pub also_targets: Vec<AlsoTarget>,
}

/// One more target of a resolution ([`EdgeShape::also_targets`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AlsoTarget {
    /// ID of the target node.
    pub target_node_id: String,
    /// Metadata persisted on this target's edge.
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

/// Aggregate resolution statistics.
///
/// Ports `ResolutionResult.stats` (`types.ts:53-59`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionStats {
    pub total: usize,
    pub resolved: usize,
    pub unresolved: usize,
    /// `byMethod`: count of resolutions keyed by `resolvedBy` string.
    pub by_method: std::collections::BTreeMap<String, usize>,
}

/// Result of a resolution pass.
///
/// Ports the upstream `ResolutionResult` interface (`types.ts:48-60`).
#[derive(Debug, Clone, Default)]
pub struct ResolutionResult {
    pub resolved: Vec<ResolvedRef>,
    pub unresolved: Vec<RefView>,
    pub stats: ResolutionStats,
}

/// An import mapping extracted from a file.
///
/// Ports the upstream `ImportMapping` interface (`types.ts:202-215`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportMapping {
    /// Local name used in the file.
    pub local_name: String,
    /// Original exported name (may differ due to aliasing).
    pub exported_name: String,
    /// Source module/path.
    pub source: String,
    /// Whether it's a default import.
    pub is_default: bool,
    /// Whether it's a namespace import (`import * as X`).
    pub is_namespace: bool,
}

/// A re-export declared by a file.
///
/// Ports the upstream `ReExport` union (`types.ts:222-235`):
/// Cross-file re-exports (`export { x } from './other'` / `export * from
/// './other'`) and explicit local export aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReExport {
    /// `export { originalName as exportedName } from 'source'`.
    Named {
        /// Name as exported by THIS file.
        exported_name: String,
        /// Name in the upstream module (differs when renamed via `as`).
        original_name: String,
        /// Module specifier of the upstream module.
        source: String,
    },
    /// `export * from 'source'`.
    Wildcard {
        /// Module specifier of the upstream module.
        source: String,
    },
    /// `export * as ns from 'source'`: only `ns` is exported, the module's
    /// members through it (upstream #2192).
    Namespace {
        /// The namespace's name as exported by THIS file.
        exported_name: String,
        /// Module specifier of the upstream module.
        source: String,
    },
    /// An explicit local export alias such as `export { original as alias }`.
    LocalAlias {
        /// Name as exported by THIS file.
        exported_name: String,
        /// Name of the local declaration.
        original_name: String,
    },
    /// A CommonJS export of a local binding by name (upstream #2189):
    /// `exports.setCharset = function setCharset(…)`, `module.exports.x =
    /// impl`, `module.exports = { parse, format: formatDate }`.
    CommonJsAlias {
        /// Name as exported by THIS file.
        exported_name: String,
        /// Name of the local declaration.
        original_name: String,
    },
}

/// Result of a [`FrameworkResolver`] extension's file extraction.
///
/// Ports the upstream `FrameworkResolverExtractionResult` interface (`types.ts:147-152`).
/// Produced by the react/vue/nestjs [`FrameworkResolver`] `extract` passes.
///
/// [`FrameworkResolver`]: crate::framework::FrameworkResolver
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameworkResolverExtractionResult {
    /// `FrameworkResolver`-produced nodes (e.g. routes).
    pub nodes: Vec<Node>,
    /// `FrameworkResolver`-produced unresolved references (e.g. route → handler).
    pub references: Vec<RefView>,
}

/// The part of a method's name [`ResolutionContext::get_methods_named_shared`]
/// matches (W7-21's cost revision).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKey {
    /// The whole name.
    Name,
    /// The name up to its first `:`: an Objective-C selector's first
    /// keyword.
    FirstKeyword,
}

impl MethodKey {
    /// The part of `name` this key reads.
    pub fn of(self, name: &str) -> &str {
        match self {
            Self::Name => name,
            Self::FirstKeyword => name.split(':').next().unwrap_or_default(),
        }
    }
}

/// Context for resolution — provides read access to the graph.
///
/// Ports the upstream `ResolutionContext` interface (`types.ts:65-142`). Methods
/// that are `optional?` in the upstream are modeled either as defaulted trait methods
/// (returning the "absent" value) or always-present methods, so concrete
/// implementations only override what they support. Resolution is synchronous
/// (rusqlite) so every method is sync.
pub trait ResolutionContext {
    /// Get all nodes in a file (`getNodesInFile`, ordered by `start_line`).
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node>;
    /// Shared-node variant for hot resolution paths.
    ///
    /// The default preserves compatibility for lightweight/test contexts.
    /// Production contexts override it so repeated lookups clone only `Arc`
    /// handles instead of every `Node` string/vector field.
    fn get_nodes_in_file_shared(&self, file_path: &str) -> Vec<Arc<Node>> {
        self.get_nodes_in_file(file_path)
            .into_iter()
            .map(Arc::new)
            .collect()
    }
    /// Get all nodes by name (`getNodesByName`).
    fn get_nodes_by_name(&self, name: &str) -> Vec<Node>;
    /// Shared-node variant of [`Self::get_nodes_by_name`].
    fn get_nodes_by_name_shared(&self, name: &str) -> Vec<Arc<Node>> {
        self.get_nodes_by_name(name)
            .into_iter()
            .map(Arc::new)
            .collect()
    }
    /// Get all nodes by exact qualified name (`getNodesByQualifiedName`).
    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node>;
    /// Shared-node variant of [`Self::get_nodes_by_qualified_name`].
    fn get_nodes_by_qualified_name_shared(&self, qualified_name: &str) -> Vec<Arc<Node>> {
        self.get_nodes_by_qualified_name(qualified_name)
            .into_iter()
            .map(Arc::new)
            .collect()
    }
    /// Get all nodes of a kind (`getNodesByKind`).
    fn get_nodes_by_kind(&self, kind: codegraph_core::types::NodeKind) -> Vec<Node>;
    /// Shared-node variant of [`Self::get_nodes_by_kind`].
    fn get_nodes_by_kind_shared(&self, kind: codegraph_core::types::NodeKind) -> Vec<Arc<Node>> {
        self.get_nodes_by_kind(kind)
            .into_iter()
            .map(Arc::new)
            .collect()
    }

    /// All node names for the `warmCaches` known-name set (`index.ts:298-308`).
    /// Default loops every kind (old behavior); store contexts override to pull
    /// only the `name` column. Both feed a `BTreeSet`, so the set is identical.
    fn known_node_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for kind in codegraph_core::types::NodeKind::ALL {
            for node in self.get_nodes_by_kind(kind) {
                names.push(node.name);
            }
        }
        names
    }
    /// Check if a file exists (`fileExists`).
    fn file_exists(&self, file_path: &str) -> bool;
    /// Whether `file_path` (project-relative) is one of the files the index
    /// holds. Unlike [`Self::file_exists`], which also answers from the
    /// filesystem, a directory or a `node_modules` file is never one. Import
    /// resolution asks it of every candidate (W7-27).
    fn is_indexed_file(&self, file_path: &str) -> bool {
        let normalized = file_path.replace('\\', "/");
        let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
        self.get_files_by_basename_shared(basename)
            .iter()
            .any(|file| file.replace('\\', "/") == normalized)
    }
    /// Read file content (`readFile`); `None` when unreadable.
    fn read_file(&self, file_path: &str) -> Option<String>;
    /// Whether [`Self::read_file`] can produce source text.
    ///
    /// The default preserves the exact `read_file` semantics. Contexts with
    /// shared source buffers may override this to avoid cloning the full file
    /// when a caller only needs the readable/unreadable distinction.
    fn is_file_readable(&self, file_path: &str) -> bool {
        self.read_file(file_path).is_some()
    }
    /// Shared-buffer variant of [`Self::read_file`]. Contexts with a file
    /// content cache return the cached buffer without copying the file.
    fn read_file_shared(&self, file_path: &str) -> Option<Arc<str>> {
        self.read_file(file_path).map(Arc::from)
    }
    /// The files among `files` whose source text contains one of `needles`,
    /// in `files`' order: the ones [`Self::read_file_shared`] reads and
    /// `str::contains` keeps for some needle. A context that reads files
    /// itself may read the ones it has not cached in parallel.
    fn files_containing(&self, files: &[String], needles: &[&str]) -> Vec<String> {
        files
            .iter()
            .filter(|file| {
                self.read_file_shared(file)
                    .is_some_and(|content| needles.iter().any(|needle| content.contains(needle)))
            })
            .cloned()
            .collect()
    }
    /// Lazily derived facts about `file_path`'s source text, shared by the
    /// resolver's text-scanning gates. Contexts that live for one resolution
    /// pass cache one [`SourceFacts`] per file so every view — and every
    /// memoised gate decision — is computed at most once; the default derives
    /// fresh facts on each call, which is correct but uncached.
    fn source_facts(&self, file_path: &str) -> Option<Arc<SourceFacts>> {
        self.read_file_shared(file_path)
            .map(|source| Arc::new(SourceFacts::new(source)))
    }
    /// Whether any node in `file_path` is exported (`fileHasExportedNode`).
    /// Production contexts answer from a precomputed set.
    fn file_has_exported_node(&self, file_path: &str) -> bool {
        self.get_nodes_in_file_shared(file_path)
            .iter()
            .any(|node| node.is_exported)
    }
    /// The dependency names the project's `package.json` files declare
    /// ([`crate::frameworks::package_deps::declared_dependencies`]). Contexts
    /// that live for one pass compute it once; the default recomputes.
    fn declared_dependencies(&self) -> Arc<std::collections::BTreeSet<String>> {
        Arc::new(crate::frameworks::package_deps::declared_dependencies(self))
    }
    /// Get project root (`getProjectRoot`).
    fn get_project_root(&self) -> &str;
    /// The project's `indexing.max_file_size`, the read limit of its source
    /// files. The default is the default limit.
    fn max_file_size(&self) -> u64 {
        codegraph_core::config::DEFAULT_MAX_FILE_SIZE
    }
    /// Get all files (`getAllFiles`).
    fn get_all_files(&self) -> Vec<String>;
    /// Shared-file-list variant of [`Self::get_all_files`].
    ///
    /// The default preserves compatibility for lightweight and external
    /// contexts. Production contexts override it so repeated framework
    /// detection borrows one immutable list instead of querying and cloning the
    /// complete file table for every resolver.
    fn get_all_files_shared(&self) -> Arc<Vec<String>> {
        Arc::new(self.get_all_files())
    }
    /// Files whose final path component exactly equals `basename`.
    ///
    /// The returned paths retain [`Self::get_all_files`] ordering. Production
    /// contexts override this with a precomputed basename index; the default
    /// keeps existing implementors source-compatible.
    fn get_files_by_basename_shared(&self, basename: &str) -> Arc<Vec<String>> {
        Arc::new(
            self.get_all_files_shared()
                .iter()
                .filter(|file| file.rsplit(['/', '\\']).next().unwrap_or(file.as_str()) == basename)
                .cloned()
                .collect(),
        )
    }
    /// Get nodes by lowercase name (`getNodesByLowerName`, O(1) via index).
    fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node>;
    /// Shared-node variant of [`Self::get_nodes_by_lower_name`].
    fn get_nodes_by_lower_name_shared(&self, lower_name: &str) -> Vec<Arc<Node>> {
        self.get_nodes_by_lower_name(lower_name)
            .into_iter()
            .map(Arc::new)
            .collect()
    }

    /// Resolve a node by id (`queries.getNodeById`). The upstream context reaches
    /// `queries` directly for this (`index.ts:1087,1094`); the Rust port exposes
    /// it on the trait so the orchestrator's language gates stay pure.
    fn get_node_by_id(&self, id: &str) -> Option<Node>;
    /// Shared-node variant of [`Self::get_node_by_id`].
    fn get_node_by_id_shared(&self, id: &str) -> Option<Arc<Node>> {
        self.get_node_by_id(id).map(Arc::new)
    }

    /// Direct supertypes of `type_name` in `language` (`getSupertypes?`).
    ///
    /// Backed by resolved `implements`/`extends` edges, so EMPTY during the
    /// first pass and populated afterward (`types.ts:84-93`). Defaults to empty
    /// so contexts without edge access compile unchanged.
    fn get_supertypes(&self, _type_name: &str, _language: Language) -> Vec<String> {
        Vec::new()
    }

    /// Whether [`Self::get_supertype_nodes`] reads the edges (upstream's
    /// `getSupertypeNodes?` being present): a context without edge access
    /// walks supertypes by name ([`Self::get_supertypes`]) alone.
    fn reads_supertype_nodes(&self) -> bool {
        false
    }

    /// The nodes the `implements`/`extends` edges of the node `id` point to,
    /// in the order its clauses write them (`getSupertypeNodes`, upstream
    /// `e97012eb`). Like [`Self::get_supertypes`], empty before the edges
    /// are persisted.
    fn get_supertype_nodes(&self, _id: &str) -> Vec<Arc<Node>> {
        Vec::new()
    }

    /// Whether [`Self::get_superclass_nodes`] reads the edges (upstream's
    /// `getSuperclassNodes?` being present): a context without edge access
    /// leaves a `super` call to the other strategies.
    fn reads_superclass_nodes(&self) -> bool {
        false
    }

    /// The classes the node `id` extends, through its own resolved `extends`
    /// edges alone, in the order its clause writes them: the parent a
    /// `super.m()` call reaches, never an interface or a class it only
    /// implements (`getSuperclassNodes`, upstream `ab92c90a` #2497). Empty
    /// before the edges are persisted.
    fn get_superclass_nodes(&self, _id: &str) -> Vec<Arc<Node>> {
        Vec::new()
    }

    /// Cached import mappings for a file (`getImportMappings`).
    fn get_import_mappings(&self, file_path: &str, language: Language) -> Vec<ImportMapping>;

    /// [`Self::get_import_mappings`], shared: a context that keeps a file's
    /// mappings hands out the one list rather than a copy per call.
    fn get_import_mappings_shared(
        &self,
        file_path: &str,
        language: Language,
    ) -> Arc<Vec<ImportMapping>> {
        Arc::new(self.get_import_mappings(file_path, language))
    }

    /// Project tsconfig/jsconfig path aliases (`getProjectAliases?`). `None`
    /// when the project declares none (`types.ts:96-103`).
    fn get_project_aliases(&self) -> Option<crate::path_aliases::AliasMap> {
        None
    }

    /// The aliases of the tsconfig or jsconfig nearest `from_file` below the
    /// project root that declares `paths` (upstream #2165
    /// `getNearestAliases`): a monorepo app's own `@/*`. `None` when no
    /// directory between the file's and the root has one. The store and
    /// snapshot contexts keep each directory's answer for the pass.
    fn get_nearest_aliases(&self, _from_file: &str) -> Option<crate::path_aliases::AliasMap> {
        None
    }

    /// Monorepo workspace member packages (`getWorkspacePackages?`). `None` for
    /// single-package repos (`types.ts:113-118`).
    fn get_workspace_packages(&self) -> Option<crate::workspace_packages::WorkspacePackages> {
        None
    }

    /// The package names `dir`'s package.json chain and Deno import maps own
    /// and depend on (upstream #2128 `manifestScope`). `dir` is the
    /// project-relative directory of an indexed file (`""` for the root). The
    /// default reads it uncached; the store and snapshot contexts keep each
    /// directory's for the pass.
    fn manifest_scope(&self, dir: &str) -> Arc<crate::package_manifests::ManifestScope> {
        Arc::new(crate::package_manifests::read_manifest_scope(dir, self))
    }

    /// Go module info from `go.mod` (`getGoModule?`). `None` for non-Go /
    /// module-less projects (`types.ts:104-111`).
    fn get_go_module(&self) -> Option<GoModule> {
        None
    }

    /// EVERY Go module in the project, for multi-`go.mod` layouts (#1521).
    ///
    /// The default lifts [`Self::get_go_module`], so a context that only knows the
    /// root module keeps its exact previous behaviour and no implementor is forced
    /// to change.
    fn get_go_modules(&self) -> Vec<GoModule> {
        self.get_go_module().into_iter().collect()
    }

    /// The project's Rust crates and the ones its manifests depend on, from
    /// every `Cargo.toml` at or above an indexed `.rs` file (upstream #2214).
    /// Contexts that live for one resolution pass read them once; the default
    /// knows none.
    fn get_rust_crates(&self) -> Arc<crate::rust_scope::RustCrates> {
        crate::rust_scope::no_rust_crates()
    }

    /// The direct subdirectories of the project-relative directory `dir`
    /// (`.` the root), sorted by name: what a Cargo workspace's glob member
    /// walks (upstream #151 `listDirectories`). The store and snapshot
    /// contexts list the project's directories; the default lists none.
    fn list_directories(&self, _dir: &str) -> Vec<String> {
        Vec::new()
    }

    /// The Cargo workspace's crates by name and alias, each its member's
    /// directory, which the Rust resolver's module rule reads (W7-19h,
    /// upstream `getCargoWorkspaceCrateMap`). Contexts that live for one
    /// resolution pass read them once; the default reads them on each call.
    fn cargo_workspace_crates(&self) -> Arc<crate::frameworks::cargo_workspace::CrateMap> {
        Arc::new(crate::frameworks::cargo_workspace::crate_map(self))
    }

    /// Re-exports declared by a file (`getReExports?`, `types.ts:119-125`).
    /// Empty when the file has none.
    fn get_re_exports(&self, _file_path: &str, _language: Language) -> Vec<ReExport> {
        Vec::new()
    }

    /// C/C++ include search directories (`getCppIncludeDirs?`,
    /// `types.ts:135-141`). Empty by default.
    fn get_cpp_include_dirs(&self) -> Vec<String> {
        Vec::new()
    }

    /// Python files by the words they spell after `.`, `'` or `"`, which a
    /// module global's write scan reads (upstream #2332). Contexts that live
    /// for one resolution pass build it once; the default builds it on each
    /// call.
    fn python_write_index(&self) -> Arc<crate::python_globals::PythonWriteIndex> {
        Arc::new(crate::python_globals::PythonWriteIndex::build(self))
    }

    /// The project's C/C++ namespace aliases and namespace macros, which a
    /// qualified C/C++ name reads (upstream #2176). Contexts that live for
    /// one resolution pass keep one set; the default makes a new one, which
    /// reads the files again, on each call.
    fn cpp_namespace_tables(&self) -> Arc<crate::cpp_namespaces::CppNamespaceTables> {
        Arc::new(crate::cpp_namespaces::CppNamespaceTables::new())
    }

    /// The project-wide Kotlin facts a bare Kotlin call reads (upstream
    /// #2172's receiver types). Contexts that live for one resolution pass
    /// keep one set; the default makes a new one, which reads the files
    /// again, on each call.
    fn kotlin_tables(&self) -> Arc<crate::kotlin_scope::KotlinTables> {
        Arc::new(crate::kotlin_scope::KotlinTables::new())
    }

    /// The project's Spring config keys a binding reads (W7-19c). Contexts
    /// that live for one resolution pass keep one table; the default makes a
    /// new one, which reads the constants again, on each call.
    fn spring_tables(&self) -> Arc<crate::frameworks::spring::SpringTables> {
        Arc::new(crate::frameworks::spring::SpringTables::new())
    }

    /// The project's Drupal hook implementations a `hook_X` reference reads
    /// (W7-19d). Contexts that live for one resolution pass keep one table;
    /// the default makes a new one, which reads the functions again, on each
    /// call.
    fn drupal_tables(&self) -> Arc<crate::frameworks::drupal::DrupalTables> {
        Arc::new(crate::frameworks::drupal::DrupalTables::new())
    }

    /// The project-wide Scala facts of one resolution pass (W4-SC-01).
    fn scala_tables(&self) -> Arc<crate::scala_scope::ScalaTables> {
        Arc::new(crate::scala_scope::ScalaTables::new())
    }

    /// The project-wide C# facts of one resolution pass (W4-CS-01).
    fn csharp_tables(&self) -> Arc<crate::csharp_types::CsharpTables> {
        Arc::new(crate::csharp_types::CsharpTables::new())
    }

    /// The member-type walk's memos of one resolution pass (W4-CS-03).
    fn member_tables(&self) -> Arc<crate::member_types::MemberTables> {
        Arc::new(crate::member_types::MemberTables::new())
    }

    /// The Ruby ancestry walk's memo of one resolution pass (W4-RB-01).
    fn ruby_tables(&self) -> Arc<crate::ruby_scope::RubyTables> {
        Arc::new(crate::ruby_scope::RubyTables::new())
    }

    /// The PHP file scopes and supertypes for the pass (upstream #2142).
    /// Contexts that live for one resolution pass build them once; the
    /// default builds fresh tables on each call.
    fn php_tables(&self) -> Arc<crate::php_scope::PhpTables> {
        Arc::new(crate::php_scope::PhpTables::new())
    }

    /// The Lua module-member memo for the pass (upstream #2188). Contexts that
    /// live for one resolution pass keep one; the default builds a fresh one
    /// on each call.
    fn lua_tables(&self) -> Arc<crate::lua_scope::LuaTables> {
        Arc::new(crate::lua_scope::LuaTables::new())
    }

    /// The project's custom Lua module loaders and module roots (#1617,
    /// W9-02) a `require` and a loader call are resolved under. The default
    /// names none: a project without `[lua]` settings.
    fn lua_loaders(&self) -> &codegraph_extract::LuaLoaders {
        codegraph_extract::LuaLoaders::unconfigured()
    }

    /// The Dart hierarchy memo for the pass (upstream #2145): declaration
    /// heads, supertypes by name and call-site hierarchies. Contexts that
    /// live for one resolution pass keep one; the default builds a fresh one
    /// on each call.
    fn dart_tables(&self) -> Arc<crate::dart_scope::DartTables> {
        Arc::new(crate::dart_scope::DartTables::new())
    }

    /// The Dart library memos for the pass (upstream #2386): directives,
    /// packages, libraries, export namespaces and file scopes. Contexts that
    /// live for one resolution pass keep one; the default builds a fresh one
    /// on each call.
    fn dart_libraries(&self) -> Arc<crate::dart_libraries::DartLibraries> {
        Arc::new(crate::dart_libraries::DartLibraries::new())
    }

    /// The compiled pattern set `build` makes for `key` (a receiver's type
    /// patterns, a PHP property's). A context that resolves one sync's
    /// references in turn keeps the last few, since the same receivers recur
    /// within a file; one shared by a parallel pass compiles each time, as a
    /// set takes a megabyte or more (W4-PHP-01).
    fn compiled_patterns(
        &self,
        key: &str,
        build: &dyn Fn() -> Vec<(regex::Regex, crate::name_matcher::PatternCheck)>,
    ) -> Arc<Vec<(regex::Regex, crate::name_matcher::PatternCheck)>> {
        let _ = key;
        Arc::new(build())
    }

    /// `pattern` compiled by [`regex::Regex::new`], `None` when it does not
    /// compile: for the patterns a resolution writes per name (a type
    /// parameter's bounds, a call's argument list), which recur within a
    /// file. A compiled regex is the same whichever call compiled it, so a
    /// context that resolves one sync's references in turn keeps them for its
    /// pass; the default, and a context shared by a parallel pass, compiles
    /// each time.
    fn compiled_regex(&self, pattern: &str) -> Option<regex::Regex> {
        regex::Regex::new(pattern).ok()
    }

    /// The CFML `extends` chains of one resolution pass (W4-CF-01).
    fn cfml_tables(&self) -> Arc<crate::cfml_scope::CfmlTables> {
        Arc::new(crate::cfml_scope::CfmlTables::new())
    }

    /// The Swift type-visibility memos of one resolution pass (W4-SW-01).
    fn swift_tables(&self) -> Arc<crate::swift_type_visibility::SwiftTables> {
        Arc::new(crate::swift_type_visibility::SwiftTables::new())
    }

    /// The Objective-C superclass memo of one resolution pass (W4-SW-04).
    fn objc_tables(&self) -> Arc<crate::objc_scope::ObjcTables> {
        Arc::new(crate::objc_scope::ObjcTables::new())
    }

    /// The Go package memos of one resolution pass (W4-GO-01).
    fn go_tables(&self) -> Arc<crate::go_packages::GoTables> {
        Arc::new(crate::go_packages::GoTables::new())
    }

    /// The Rust module-tree memos of one resolution pass (upstream #3014).
    fn rust_tables(&self) -> Arc<crate::rust_modules::RustTables> {
        Arc::new(crate::rust_modules::RustTables::new())
    }

    /// The Solidity `is`-chain memos of one resolution pass (W4-SOL-01).
    fn solidity_tables(&self) -> Arc<crate::solidity_scope::SolidityTables> {
        Arc::new(crate::solidity_scope::SolidityTables::new())
    }

    /// The lines of the first function or method of `file_path` named
    /// `qualified` whose lines hold `start..=end`, in the order the
    /// qualified-name lookup lists them: a declaration's enclosing scope.
    /// Production contexts answer from a per-file index kept for the pass,
    /// which gives the same answer (W5-08).
    fn enclosing_function_lines(
        &self,
        file_path: &str,
        qualified: &str,
        start: i64,
        end: i64,
    ) -> Option<(i64, i64)> {
        crate::name_matcher::enclosing_by_qualified_name(self, file_path, qualified, start, end)
    }

    /// The functions and methods of `file_path`, indexed for the name
    /// matcher's walks (W5-08). Production contexts keep it for the pass.
    fn file_callables(&self, file_path: &str) -> Arc<crate::name_matcher::FileCallables> {
        Arc::new(crate::name_matcher::FileCallables::of(
            &self.get_nodes_in_file_shared(file_path),
        ))
    }

    /// The methods of `file_path` by owner and name, the first of each in
    /// the file's node order (W5-08). Production contexts keep it for the
    /// pass.
    fn file_methods(&self, file_path: &str) -> Arc<crate::name_matcher::FileMethods> {
        Arc::new(crate::name_matcher::FileMethods::of(
            &self.get_nodes_in_file_shared(file_path),
        ))
    }

    /// Whether a function or method of the project has the qualified name
    /// `qualified` (W5-08).
    fn has_callable_named(&self, qualified: &str) -> bool {
        self.get_nodes_by_qualified_name_shared(qualified)
            .iter()
            .any(|node| {
                matches!(
                    node.kind,
                    codegraph_core::types::NodeKind::Function
                        | codegraph_core::types::NodeKind::Method
                )
            })
    }

    /// The files holding a method named `name`, when the context can list
    /// them from the same nodes its file lookups read: a class's file
    /// outside them holds no such method (W5-08). `None`, the default, reads
    /// every class's file.
    fn method_files(&self, _name: &str) -> Option<Arc<std::collections::HashSet<String>>> {
        None
    }

    /// The supertypes `class`'s own head writes, from a class-head row the
    /// context trusts for its file (W5-08): `None`, the default, reads the
    /// source.
    fn recorded_heads(&self, _class: &Node) -> Option<Vec<String>> {
        None
    }

    /// The name matcher's memos of one resolution pass (W5-08).
    fn name_matcher_tables(&self) -> Arc<crate::name_matcher::NameMatcherTables> {
        Arc::new(crate::name_matcher::NameMatcherTables::new())
    }

    /// The routers' route tables of one resolution pass (W7-07). Production
    /// contexts keep them for the pass; this default builds a table each
    /// time a router asks.
    fn route_tables(&self) -> Arc<crate::frameworks::route_href::RouteTables> {
        Arc::new(crate::frameworks::route_href::RouteTables::default())
    }

    /// The nodes of `kind` whose language is one of `languages`, in
    /// [`Self::get_nodes_by_kind_shared`]'s order (W7-21). The store context
    /// reads only those rows.
    fn get_nodes_by_kind_in_languages_shared(
        &self,
        kind: codegraph_core::types::NodeKind,
        languages: &[Language],
    ) -> Vec<Arc<Node>> {
        self.get_nodes_by_kind_shared(kind)
            .into_iter()
            .filter(|node| languages.contains(&node.language))
            .collect()
    }

    /// The methods written in `language` whose name's `key` part is one of
    /// `names`, in [`Self::get_nodes_by_kind_in_languages_shared`]'s order
    /// (W7-21's cost revision). The store context reads only those rows, in
    /// no particular order.
    fn get_methods_named_shared(
        &self,
        language: Language,
        key: MethodKey,
        names: &[String],
    ) -> Vec<Arc<Node>> {
        if names.is_empty() {
            return Vec::new();
        }
        let wanted: std::collections::HashSet<&str> = names.iter().map(String::as_str).collect();
        self.get_nodes_by_kind_in_languages_shared(NodeKind::Method, &[language])
            .into_iter()
            .filter(|node| wanted.contains(key.of(&node.name)))
            .collect()
    }

    /// The non-empty bridge facts of `files`, in `files`' order: what the
    /// React Native and Expo bridges read of each file (W7-21). The default
    /// reads the files' text; a sync's store context reads a file's
    /// `rn_bridge_surface:` row instead, but for the files the sync changed
    /// ([`crate::context::StoreResolutionContext::with_recorded_bridge_rows`]).
    fn bridge_facts_of_files(
        &self,
        files: &[String],
    ) -> Vec<(String, Arc<crate::frameworks::react_native::BridgeFacts>)> {
        crate::frameworks::react_native::bridge_facts_from_text(self, files)
    }

    /// The view of the graph a reference from `from_file` is resolved in
    /// when that is not this context (upstream #2790): for code that is no
    /// test, in a project that indexes Jest or Vitest manual mocks
    /// (`__mocks__/`), a twin of this context whose lookups by name, lower
    /// name, qualified name and kind answer as if no mock were indexed. A
    /// mock re-declares its module's names and stands in for the module only
    /// while a test runs, so production code means what it would mean were
    /// the mocks not there. `None`, the default and every twin's answer,
    /// resolves on this context.
    fn mockless_view(&self, _from_file: &str) -> Option<&dyn ResolutionContext> {
        None
    }

    /// The view of the graph `reference` is resolved in when it is written
    /// outside the named class expressions (upstream #2499
    /// `classExpressionFreeContextFor`): a twin of this context whose
    /// lookups by name, lower name, qualified name, kind and file leave out
    /// the classes class expressions declare and their members
    /// ([`crate::js_class_expressions::ClassExpressions`]). Asked after
    /// [`Self::mockless_view`], so a twin of a mockless twin hides both.
    /// `None`, the default, resolves on this context: a reference inside a
    /// class expression, in a language that writes none, in a project with
    /// none, or one this context resolves without them already.
    fn class_expression_free_view(&self, _reference: &RefView) -> Option<&dyn ResolutionContext> {
        None
    }

    /// The class expressions this context hides, when it is a
    /// [`Self::class_expression_free_view`] twin; `None` otherwise.
    fn hidden_class_expressions(
        &self,
    ) -> Option<Arc<crate::js_class_expressions::ClassExpressions>> {
        None
    }
}

/// Go module info parsed from `go.mod`.
///
/// Mirrors the upstream `GoModule` (`upstream resolution/go-module.ts`),
/// referenced by `ResolutionContext.getGoModule?` (`types.ts:104-111`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoModule {
    pub module_path: String,
    /// Project-relative directory holding this module's `go.mod`, `/`-separated,
    /// EMPTY for a module at the project root. An import path is rewritten to a
    /// directory as `dir` + the part of the import after `module_path`, so a
    /// nested module's packages resolve to their real on-disk location (#1521).
    pub dir: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{Language, Node, NodeKind};

    #[test]
    fn all_node_kinds_classified_against_supertype_and_import_sets() {
        // Every one of the 23 kinds is classified explicitly, so a kind added
        // later cannot be silently omitted from either gate: the two expected
        // lists below are exhaustive and the assertion compares whole sets.
        let type_declaring: Vec<NodeKind> = NodeKind::ALL
            .into_iter()
            .filter(|k| declares_type_name(*k))
            .collect();
        assert_eq!(
            type_declaring,
            vec![
                NodeKind::Module,
                NodeKind::Class,
                NodeKind::Struct,
                NodeKind::Interface,
                NodeKind::Trait,
                NodeKind::Protocol,
                NodeKind::Enum,
                NodeKind::TypeAlias,
                NodeKind::Namespace,
                NodeKind::Component,
                NodeKind::Union,
            ],
            "11 supertype-eligible kinds, `Union` among them since Tier 3"
        );

        let non_importable: Vec<NodeKind> = NodeKind::ALL
            .into_iter()
            .filter(|k| !is_importable_kind(*k))
            .collect();
        assert_eq!(
            non_importable,
            vec![
                NodeKind::Method,
                NodeKind::Property,
                NodeKind::Field,
                NodeKind::EnumMember,
                NodeKind::Parameter,
            ]
        );

        assert_eq!(
            NodeKind::ALL.len(),
            23,
            "kind count changed — revisit both sets"
        );
    }

    #[test]
    fn kind_eligibility_gates_only_inheritance_and_imports() {
        // Inheritance refs demand a type-declaring target.
        for kind in [EdgeKind::Extends, EdgeKind::Implements] {
            assert!(is_inheritance_ref(kind));
            assert!(kind_is_eligible_target(kind, NodeKind::Trait));
            assert!(kind_is_eligible_target(kind, NodeKind::TypeAlias));
            assert!(!kind_is_eligible_target(kind, NodeKind::EnumMember));
            assert!(!kind_is_eligible_target(kind, NodeKind::Function));
        }
        // Imports refs deny type members.
        assert!(kind_is_eligible_target(
            EdgeKind::Imports,
            NodeKind::Function
        ));
        assert!(kind_is_eligible_target(EdgeKind::Imports, NodeKind::Import));
        assert!(!kind_is_eligible_target(
            EdgeKind::Imports,
            NodeKind::Property
        ));
        // Every other reference kind is unconstrained.
        assert!(!is_inheritance_ref(EdgeKind::Calls));
        for target in NodeKind::ALL {
            assert!(kind_is_eligible_target(EdgeKind::Calls, target));
            assert!(kind_is_eligible_target(EdgeKind::References, target));
        }
    }

    /// W7-24a1: ArkTS reads its imports through `extract_js_imports`, so it
    /// is in the family, as in upstream's `ESM_FAMILY` (`name-matcher.ts`,
    /// `b635dd46` 1360) that the #1566 receiver gate reads.
    #[test]
    fn w724a1_arkts_is_an_esm_language() {
        assert!(is_esm_language(Language::ArkTs));
        assert!(
            !crate::import_resolver::extract_import_mappings(
                "import { a } from './a';\n",
                Language::ArkTs
            )
            .is_empty()
        );
    }

    #[test]
    fn esm_language_set_is_the_import_required_family() {
        for language in ESM_LANGUAGES {
            assert!(is_esm_language(language), "{language:?}");
        }
        // Package/namespace-scoped languages must stay out: a sibling-file type
        // is visible there with no import, so the visibility oracle would delete
        // real edges.
        for language in [
            Language::Go,
            Language::Java,
            Language::Kotlin,
            Language::CSharp,
            Language::Rust,
            Language::Scala,
            Language::Dart,
            Language::Python,
            Language::Cpp,
        ] {
            assert!(!is_esm_language(language), "{language:?}");
        }
    }

    #[test]
    fn resolved_by_as_str_all_variants() {
        assert_eq!(ResolvedBy::ExactMatch.as_str(), "exact-match");
        assert_eq!(ResolvedBy::Import.as_str(), "import");
        assert_eq!(ResolvedBy::QualifiedName.as_str(), "qualified-name");
        assert_eq!(ResolvedBy::Framework.as_str(), "framework");
        assert_eq!(ResolvedBy::Fuzzy.as_str(), "fuzzy");
        assert_eq!(ResolvedBy::InstanceMethod.as_str(), "instance-method");
        assert_eq!(ResolvedBy::FilePath.as_str(), "file-path");
        assert_eq!(ResolvedBy::FunctionRef.as_str(), "function-ref");
    }

    #[test]
    fn resolved_by_derives() {
        let a = ResolvedBy::Import;
        let b = a;
        assert_eq!(a, b);
        assert_ne!(ResolvedBy::Fuzzy, ResolvedBy::Import);
        assert!(format!("{a:?}").contains("Import"));
    }

    fn sample_ref() -> RefView {
        RefView {
            row_id: None,
            from_node_id: "fn:1".to_string(),
            reference_name: "foo".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 3,
            column: 5,
            file_path: "src/a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    #[test]
    fn ref_view_constructs_and_derives() {
        let r = sample_ref();
        assert_eq!(r.clone(), r);
        assert_eq!(r.reference_kind, EdgeKind::Calls);
        assert!(format!("{r:?}").contains("RefView"));
    }

    #[test]
    fn ref_view_with_subkind() {
        let mut r = sample_ref();
        r.reference_subkind = Some(ReferenceSubkind::ScriptAttach);
        r.is_function_ref = true;
        assert_eq!(r.reference_subkind, Some(ReferenceSubkind::ScriptAttach));
        assert!(r.is_function_ref);
    }

    #[test]
    fn resolved_ref_constructs() {
        let rr = ResolvedRef::new(
            sample_ref(),
            "fn:2".to_string(),
            0.75,
            ResolvedBy::ExactMatch,
        );
        assert_eq!(rr.clone(), rr);
        assert!((rr.confidence - 0.75).abs() < f64::EPSILON);
        assert_eq!(rr.resolved_by, ResolvedBy::ExactMatch);
    }

    #[test]
    fn resolution_stats_default_and_by_method() {
        let mut stats = ResolutionStats::default();
        assert_eq!(stats.total, 0);
        stats.total = 10;
        stats.resolved = 7;
        stats.unresolved = 3;
        stats.by_method.insert("import".to_string(), 4);
        assert_eq!(stats.by_method.get("import"), Some(&4));
        assert_eq!(stats.clone(), stats);
    }

    #[test]
    fn resolution_result_default() {
        let res = ResolutionResult::default();
        assert!(res.resolved.is_empty());
        assert!(res.unresolved.is_empty());
        assert_eq!(res.stats.total, 0);
    }

    #[test]
    fn import_mapping_constructs() {
        let im = ImportMapping {
            local_name: "X".to_string(),
            exported_name: "Y".to_string(),
            source: "./mod".to_string(),
            is_default: true,
            is_namespace: false,
        };
        assert_eq!(im.clone(), im);
        assert!(im.is_default);
        assert!(format!("{im:?}").contains("ImportMapping"));
    }

    #[test]
    fn re_export_named_and_wildcard() {
        let named = ReExport::Named {
            exported_name: "A".to_string(),
            original_name: "B".to_string(),
            source: "./x".to_string(),
        };
        let wild = ReExport::Wildcard {
            source: "./y".to_string(),
        };
        assert_eq!(named.clone(), named);
        assert_ne!(named, wild);
        assert!(format!("{wild:?}").contains("Wildcard"));
    }

    #[test]
    fn framework_extraction_result_default() {
        let r = FrameworkResolverExtractionResult::default();
        assert!(r.nodes.is_empty());
        assert!(r.references.is_empty());
        let r2 = FrameworkResolverExtractionResult {
            nodes: Vec::new(),
            references: vec![sample_ref()],
        };
        assert_eq!(r2.references.len(), 1);
    }

    #[test]
    fn go_module_constructs_and_derives() {
        let gm = GoModule {
            module_path: "example.com/mod".to_string(),
            dir: "sub".to_string(),
        };
        assert_eq!(gm.clone(), gm);
        assert_eq!(gm.module_path, "example.com/mod");
        assert_eq!(gm.dir, "sub");
        assert!(format!("{gm:?}").contains("GoModule"));
    }

    fn node(name: &str, kind: NodeKind) -> Node {
        Node {
            id: format!("{kind:?}:{name}"),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "src/a.ts".to_string(),
            language: Language::TypeScript,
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

    /// Minimal context exercising the trait's DEFAULT method bodies (the
    /// `known_node_names` loop and the always-empty optional-method defaults),
    /// which the store/snapshot contexts override and so never cover.
    struct MiniContext {
        nodes: Vec<Node>,
    }

    impl ResolutionContext for MiniContext {
        fn get_nodes_in_file(&self, _file_path: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name == name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_qualified_name(&self, _qualified_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.kind == kind)
                .cloned()
                .collect()
        }
        fn file_exists(&self, _file_path: &str) -> bool {
            false
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            "/proj"
        }
        fn get_all_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, _id: &str) -> Option<Node> {
            None
        }
        fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    #[test]
    fn default_known_node_names_loops_all_kinds() {
        let ctx = MiniContext {
            nodes: vec![
                node("Foo", NodeKind::Class),
                node("bar", NodeKind::Function),
            ],
        };
        let mut names = ctx.known_node_names();
        names.sort();
        assert_eq!(names, vec!["Foo".to_string(), "bar".to_string()]);
    }

    #[test]
    fn default_optional_methods_return_empty() {
        let ctx = MiniContext { nodes: Vec::new() };
        assert!(ctx.get_supertypes("T", Language::TypeScript).is_empty());
        assert!(ctx.get_project_aliases().is_none());
        assert!(ctx.get_workspace_packages().is_none());
        assert!(ctx.get_go_module().is_none());
        assert!(ctx.get_re_exports("f.ts", Language::TypeScript).is_empty());
        assert!(ctx.get_cpp_include_dirs().is_empty());
    }

    /// Files the index holds, by basename, for the default
    /// [`ResolutionContext::is_indexed_file`]; `file_exists` says yes to every
    /// path, as a probe of a tree holding everything would.
    struct BasenameContext {
        by_basename: std::collections::HashMap<&'static str, Vec<&'static str>>,
        asked: std::cell::RefCell<Vec<String>>,
    }

    impl ResolutionContext for BasenameContext {
        fn get_nodes_in_file(&self, _file_path: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_name(&self, _name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_qualified_name(&self, _qualified_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _kind: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, _file_path: &str) -> bool {
            true
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            "/proj"
        }
        fn get_all_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_files_by_basename_shared(&self, basename: &str) -> Arc<Vec<String>> {
            self.asked.borrow_mut().push(basename.to_string());
            Arc::new(
                self.by_basename
                    .get(basename)
                    .map(|files| files.iter().map(|file| file.to_string()).collect())
                    .unwrap_or_default(),
            )
        }
        fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, _id: &str) -> Option<Node> {
            None
        }
        fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    /// W7-27: the default `is_indexed_file`, which import resolution asks of
    /// every candidate, looks the path's basename up through
    /// `get_files_by_basename_shared` and takes only that exact path, `\`
    /// read as `/` on either side; `file_exists` plays no part, so a path
    /// only on disk or a directory is not one.
    #[test]
    fn default_is_indexed_file_looks_the_basename_up() {
        let ctx = BasenameContext {
            by_basename: [
                ("index.ts", vec!["src/api/index.ts"]),
                ("win.ts", vec!["lib\\win.ts"]),
            ]
            .into_iter()
            .collect(),
            asked: std::cell::RefCell::new(Vec::new()),
        };
        for (path, expected) in [
            ("src/api/index.ts", true),
            ("src\\api\\index.ts", true),
            ("lib/win.ts", true),
            ("lib\\win.ts", true),
            ("index.ts", false),
            ("src/other/index.ts", false),
            ("src/api.ts", false),
            ("src/api", false),
        ] {
            assert!(ctx.file_exists(path));
            assert_eq!(ctx.is_indexed_file(path), expected, "{path}");
        }
        assert_eq!(
            *ctx.asked.borrow(),
            [
                "index.ts", "index.ts", "win.ts", "win.ts", "index.ts", "index.ts", "api.ts", "api"
            ]
        );
    }

    #[test]
    fn mini_context_required_methods_exercised() {
        let ctx = MiniContext {
            nodes: vec![node("Foo", NodeKind::Class)],
        };
        assert!(ctx.get_nodes_in_file("a.ts").is_empty());
        assert_eq!(ctx.get_nodes_by_name("Foo").len(), 1);
        assert!(ctx.get_nodes_by_qualified_name("Foo").is_empty());
        assert_eq!(ctx.get_nodes_by_kind(NodeKind::Class).len(), 1);
        assert!(!ctx.file_exists("a.ts"));
        assert!(ctx.read_file("a.ts").is_none());
        assert!(!ctx.is_file_readable("a.ts"));
        assert_eq!(ctx.get_project_root(), "/proj");
        assert!(ctx.get_all_files().is_empty());
        assert!(ctx.get_nodes_by_lower_name("foo").is_empty());
        assert!(ctx.get_node_by_id("x").is_none());
        assert!(
            ctx.get_import_mappings("a.ts", Language::TypeScript)
                .is_empty()
        );
    }
}
