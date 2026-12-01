//! Framework-resolver EXTENSION POINT.
//!
//! This module defines the [`FrameworkResolver`] trait — a documented extension
//! point porting the upstream `FrameworkResolver` interface
//! (`upstream resolution/types.ts:157-197`).
//!
//! # Concrete implementations
//!
//! The upstream ships ~22 heuristic `FrameworkResolver` implementations. The Rust
//! port implements Laravel, Drupal, Express, NestJS, React, Vue, Godot, Tauri,
//! Nuxt, React Router, TanStack Router, Next.js, Svelte, SvelteKit, Vue Router,
//! Angular Router, Astro, Django, Flask, FastAPI, Rails, Spring, Play, the
//! React Native bridge, Expo modules (their JavaScript side and their Swift
//! and Kotlin declarations), Expo Router, Go, GoFrame, Rust (axum, actix and
//! Cargo workspaces), ASP.NET, SwiftUI, UIKit, Vapor, the Swift↔Objective-C
//! bridge, Fabric's view components and Terraform in [`crate::frameworks`],
//! detected per-project by [`crate::frameworks::detect_frameworks`]. CICS's
//! stays out with COBOL (see `KNOWN_DIFFS.md`). The resolvers are an
//! additive heuristic layer on top of the deterministic import +
//! name-matching core.
//!
//! The detected implementations participate in
//! [`crate::resolver::ReferenceResolver::resolve_one`] exactly where the upstream's
//! `FrameworkResolver` strategy runs (`index.ts:695-701`); their `extract` /
//! `post_extract` passes run from the CLI index + sync flow mirroring the upstream's
//! `tree-sitter.ts` framework-extraction pass and `index.ts` `runPostExtract`.
//! On a project where none are detected the orchestrator holds an empty list, so
//! behavior is identical to the upstream with zero `FrameworkResolver`s detected.

use crate::frameworks::godot_dsl_config::GodotDslConfig;
use crate::types::{FrameworkResolverExtractionResult, RefView, ResolutionContext, ResolvedRef};
use codegraph_core::types::{Language, Node, NodeKind};
use std::sync::Arc;

/// The per-project inputs a [`FrameworkResolver::extract`] pass may need beyond
/// the file itself: the absolute project root, the project's explicitly
/// loaded framework configuration, and its `indexing.max_file_size`.
///
/// Project configuration is PASSED IN, never discovered: the pipeline loads it
/// once from the addressed project's resolved current index root
/// (`<current_root>/codegraph.json`) and hands the same immutable value to every
/// file's extraction. No resolver walks the directory tree, reads a legacy
/// `.codegraph/codegraph.json`, or caches config across projects, so one process
/// serving several projects can never mix their configuration.
#[derive(Debug, Clone)]
pub struct FrameworkExtractionContext {
    project_root: String,
    godot_dsl: Arc<GodotDslConfig>,
    max_file_size: u64,
}

impl FrameworkExtractionContext {
    /// Build a context for `project_root` with the project's Godot DSL config.
    #[must_use]
    pub fn new(project_root: impl Into<String>, godot_dsl: Arc<GodotDslConfig>) -> Self {
        Self {
            project_root: project_root.into(),
            godot_dsl,
            max_file_size: codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
        }
    }

    /// Read the project's other files under its configured read limit
    /// (`indexing.max_file_size`) instead of the default one.
    #[must_use]
    pub fn with_max_file_size(mut self, max_file_size: u64) -> Self {
        self.max_file_size = max_file_size;
        self
    }

    /// Build a context for `project_root` with NO project configuration — the
    /// off-by-default case (and what a caller that addresses no project uses).
    #[must_use]
    pub fn without_config(project_root: impl Into<String>) -> Self {
        Self::new(project_root, GodotDslConfig::empty())
    }

    /// The absolute project root being indexed (may be empty for a caller that
    /// supplies absolute file paths).
    #[must_use]
    pub fn project_root(&self) -> &str {
        &self.project_root
    }

    /// The project's opt-in Godot DSL configuration (empty when it declares none).
    #[must_use]
    pub fn godot_dsl(&self) -> &GodotDslConfig {
        &self.godot_dsl
    }

    /// The project's `indexing.max_file_size`: a Godot scene or `.gd.uid`
    /// sidecar larger than it stays out of the uid maps, as its extraction as
    /// a source file records it by size alone.
    #[must_use]
    pub fn max_file_size(&self) -> u64 {
        self.max_file_size
    }
}

/// A framework-specific resolution strategy (EXTENSION POINT).
///
/// Ports the upstream `FrameworkResolver` interface (`types.ts:157-197`). Every
/// method maps 1:1 to an upstream field; `Option`-returning methods model the upstream
/// `?:` optionals. The implementations live in [`crate::frameworks`]; the
/// trait remains the seam through which a further resolver is added.
pub trait FrameworkResolver: Sync {
    /// `FrameworkResolver` name (`name`, `types.ts:159`).
    fn name(&self) -> &str;

    /// Languages this resolver applies to; `None` = all languages
    /// (`languages?`, `types.ts:161`).
    fn languages(&self) -> Option<&[Language]> {
        None
    }

    /// The languages whose references `resolve()` sees, when they are not
    /// [`Self::languages`] (upstream #2415 `resolveLanguages`): a framework's
    /// conventions are its languages', so Strategy 1 asks only the resolvers
    /// that read a reference's language. Defaults to [`Self::languages`]; a
    /// resolver that declares neither stays universal.
    fn resolve_languages(&self) -> Option<&[Language]> {
        self.languages()
    }

    /// Packages an app declares when it is built on this framework
    /// (`appDependencies?`, upstream #2129). When some manifest in the project
    /// declares one of them, [`Self::extract`] runs only on files of an app
    /// whose `package.json` (the file's directory's or an enclosing one's)
    /// declares one: in a monorepo with an Expo app beside a Next.js app, Expo
    /// Router must not read the Next app's `app/layout.tsx` as a screen. When
    /// no manifest declares any, detection found the framework by other
    /// evidence and the extractor runs on every file.
    fn app_dependencies(&self) -> Option<&'static [&'static str]> {
        None
    }

    /// Detect whether the project uses this `FrameworkResolver`'s target — called
    /// once at startup (`detect`, `types.ts:163`).
    fn detect(&self, context: &dyn ResolutionContext) -> bool;

    /// Resolve a reference using this `FrameworkResolver`'s convention patterns
    /// (`resolve`, `types.ts:165`).
    fn resolve(&self, reference: &RefView, context: &dyn ResolutionContext) -> Option<ResolvedRef>;

    /// Opt a reference NAME through the name-exists pre-filter even when no node
    /// is named that — needed for dynamic dispatch (`claimsReference?`,
    /// `types.ts:166-173`). Defaults to `false`.
    fn claims_reference(&self, _name: &str) -> bool {
        false
    }

    /// Whether `reference` passes the name-exists pre-filter by this
    /// resolver's claim: by default whenever it claims the reference's name
    /// ([`Self::claims_reference`]). A resolver whose names other extractors
    /// write too narrows its claim to the references it extracts (Laravel,
    /// Drupal: W7-19d).
    fn claims(&self, reference: &RefView) -> bool {
        self.claims_reference(&reference.reference_name)
    }

    /// Extract this `FrameworkResolver`'s nodes + references from a file
    /// (`extract?`, `types.ts:174-182`). `None` when the resolver has no
    /// per-file extraction.
    ///
    /// `file_path` is the repo-RELATIVE path that MUST be used for all node /
    /// reference attribution (preserving golden byte-stability). `context`
    /// carries the absolute project root plus the project's EXPLICITLY loaded
    /// configuration (see [`FrameworkExtractionContext`]); a resolver that needs
    /// per-project config reads it from there instead of discovering a file,
    /// and one that needs none simply ignores it.
    fn extract(
        &self,
        _file_path: &str,
        _content: &str,
        _context: &FrameworkExtractionContext,
    ) -> Option<FrameworkResolverExtractionResult> {
        None
    }

    /// Whether [`Self::extract`] of `file_path` reads files other than the one
    /// it is handed, so its references can change while that file does not: a
    /// sync re-extracts such a file rather than reusing its stored references
    /// (W5-09e). Defaults to `false`.
    fn extraction_reads_other_files(&self, _file_path: &str) -> bool {
        false
    }

    /// Cross-file finalization pass run once after all extraction completes
    /// (`postExtract?`, `types.ts:183-196`). Returns nodes with mutated fields
    /// (node `id` preserved) for the orchestrator to persist. `None` when the
    /// resolver has no finalization pass.
    fn post_extract(
        &self,
        _context: &dyn ResolutionContext,
    ) -> Option<Vec<codegraph_core::types::Node>> {
        None
    }

    /// Nodes no single file's [`Self::extract`] can decide on
    /// (`crossFileNodes?`, upstream #2400): a route table written in one file
    /// is a table of routes only because another file hands it to the
    /// router. It returns the COMPLETE set the framework wants now, so the
    /// pass every index, migration, sync and orphan sweep runs after
    /// [`Self::post_extract`]
    /// ([`crate::resolver::ReferenceResolver::plan_cross_file_nodes`]) can
    /// insert the new ones with their references, remove the ones no longer
    /// wanted or wanted changed, and leave the rest, whose edges then
    /// survive. `None` when the resolver makes no such nodes; React makes the
    /// routes of route tables.
    fn cross_file_nodes(&self, _context: &dyn ResolutionContext) -> Option<CrossFileNodes> {
        None
    }

    /// The navigation calls this resolver's [`Self::resolve`] binds to its
    /// route nodes (`navigation?`, upstream #2425). A navigation call names
    /// its route by path and its reference by the router's method, so a call
    /// parked while its route was missing, or bound to the best route then,
    /// is invisible to a sync's retry by name tail; this says which calls a
    /// changed route may answer, so a sync can put them back (W7-23b).
    /// `None` when the resolver binds no navigation. Every router resolver
    /// (Next.js, Expo Router, React Router, TanStack Router, Vue Router,
    /// SvelteKit, Angular Router) answers it.
    fn navigation(&self) -> Option<&dyn NavigationCalls> {
        None
    }

    /// The files `reference`'s answer is read from through a module it
    /// lazily loads (`lazyModules?`, upstream #2452): the module and every
    /// barrel the lookup passes through, read as the store holds the files
    /// now. A sync sends such a reference back when one of them changed,
    /// since the reference names no symbol of the module and holds no edge
    /// into a barrel. Empty when the resolver reads no module so; React
    /// reads its routes' lazy pages and layouts and its same-file lazy values.
    fn lazy_modules(&self, _reference: &RefView, _context: &dyn ResolutionContext) -> Vec<String> {
        Vec::new()
    }
}

/// The nodes a [`FrameworkResolver::cross_file_nodes`] pass wants now
/// (upstream `CrossFileNodes`).
pub struct CrossFileNodes {
    /// The nodes and the references that link them, as an extraction returns
    /// them.
    pub extraction: FrameworkResolverExtractionResult,
    /// The kind every one of these nodes has.
    pub kind: NodeKind,
    /// True for a node this pass produces, and for no node extraction does.
    pub owns: fn(&Node) -> bool,
}

/// The navigation calls a router binds to its routes — `navigate('/login')`,
/// `router.push('/x')` — described so a sync can find the ones a changed
/// route may answer (upstream `NavigationCalls`).
pub trait NavigationCalls: Sync {
    /// The name tails of the calls the resolver accepts as navigation (`push`
    /// for `history.push`), which find them among the parked references; the
    /// resolver then decides on the whole name.
    fn tails(&self) -> &[&str];

    /// The files whose navigation calls can name `route`: the path prefixes
    /// of the apps whose table it is in (`""` for every file), or `None` when
    /// it is not one of this router's routes.
    fn scope(&self, route: &Node, context: &dyn ResolutionContext) -> Option<Vec<String>>;

    /// Whether the router's table reads its route files' text beyond the
    /// route nodes (KEEP-RUST, W7-23b): Vue Router a route's `name`, Angular
    /// a redirect. A sync then counts each route of a file it re-extracted
    /// or removed as changed, before and after the change, since an edit
    /// there can move a call though no route node moved. Defaults to
    /// `false`.
    fn table_reads_route_files(&self) -> bool {
        false
    }

    /// The files whose calls the table may answer differently because it
    /// reads `file`, which holds no route of its own (KEEP-RUST, W7-23b):
    /// Angular reads the redirects of a file that only lazy-loads routes
    /// files. `None` when the table reads nothing of `file` so.
    fn scopes_read_from(
        &self,
        _file: &str,
        _context: &dyn ResolutionContext,
    ) -> Option<Vec<String>> {
        None
    }

    /// Whether the router reads a call's destination through files other
    /// than the call's (KEEP-RUST, W7-23b): Angular a route constant, a
    /// class property or a constant an import brings, React Router a route
    /// config's `path` or `getHref`. A sync then re-resolves the router's
    /// calls in the files whose references into a changed file it
    /// refreshes. Defaults to `false`.
    fn destinations_read_other_files(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{EdgeKind, Node, NodeKind};

    struct EmptyContext;

    impl ResolutionContext for EmptyContext {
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
            false
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            "/project"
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

    use crate::types::ImportMapping;

    /// Overrides ONLY the two required methods so every defaulted method
    /// (`languages`, `claims_reference`, `extract`, `post_extract`) runs its
    /// trait-default body under test.
    struct BareResolver;

    impl FrameworkResolver for BareResolver {
        fn name(&self) -> &str {
            "bare"
        }
        fn detect(&self, _context: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(
            &self,
            _reference: &RefView,
            _context: &dyn ResolutionContext,
        ) -> Option<ResolvedRef> {
            None
        }
    }

    fn a_ref() -> RefView {
        RefView {
            row_id: None,
            from_node_id: "from".to_string(),
            reference_name: "X".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            column: 0,
            file_path: "a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    #[test]
    fn bare_resolver_required_methods() {
        let ctx = EmptyContext;
        assert_eq!(BareResolver.name(), "bare");
        assert!(BareResolver.detect(&ctx));
        assert!(BareResolver.resolve(&a_ref(), &ctx).is_none());
    }

    #[test]
    fn languages_default_is_none() {
        // `languages()` default returns None (applies to all languages).
        assert!(BareResolver.languages().is_none());
    }

    #[test]
    fn claims_reference_default_is_false() {
        // The default `claims_reference` returns false for any name.
        assert!(!BareResolver.claims_reference("anything"));
        assert!(!BareResolver.claims_reference(""));
    }

    #[test]
    fn extract_default_is_none() {
        // The default `extract` returns None (no per-file extraction).
        assert!(
            BareResolver
                .extract(
                    "a.ts",
                    "content",
                    &FrameworkExtractionContext::without_config("/root")
                )
                .is_none()
        );
    }

    #[test]
    fn post_extract_default_is_none() {
        // The default `post_extract` returns None (no finalization pass).
        let ctx = EmptyContext;
        assert!(BareResolver.post_extract(&ctx).is_none());
    }

    #[test]
    fn resolver_is_usable_as_trait_object() {
        // Boxing exercises the `Sync` bound + dynamic dispatch through the trait
        // object the orchestrator holds.
        let boxed: Box<dyn FrameworkResolver> = Box::new(BareResolver);
        assert_eq!(boxed.name(), "bare");
        assert!(boxed.languages().is_none());
    }

    #[test]
    fn empty_context_methods_return_absent_values() {
        // Drives every EmptyContext method so the helper stub is fully exercised.
        let c = EmptyContext;
        assert!(c.get_nodes_in_file("a").is_empty());
        assert!(c.get_nodes_by_name("a").is_empty());
        assert!(c.get_nodes_by_qualified_name("a").is_empty());
        assert!(c.get_nodes_by_kind(NodeKind::Function).is_empty());
        assert!(!c.file_exists("a"));
        assert!(c.read_file("a").is_none());
        assert_eq!(c.get_project_root(), "/project");
        assert!(c.get_all_files().is_empty());
        assert!(c.get_nodes_by_lower_name("a").is_empty());
        assert!(c.get_node_by_id("a").is_none());
        assert!(c.get_import_mappings("a", Language::TypeScript).is_empty());
    }
}
