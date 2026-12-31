//! codegraph-resolve — deterministic cross-file reference resolution.
//!
//! Ports the CORE deterministic strategies of `upstream resolution/`:
//! import resolution ([`import_resolver`]) and name matching ([`name_matcher`]),
//! orchestrated by [`resolver::ReferenceResolver`] over a
//! [`types::ResolutionContext`] (the store-backed one is [`context::StoreResolutionContext`]).
//! It consumes `unresolved_refs` from `codegraph-store` and writes resolved
//! edges back. Resolution is synchronous (rusqlite).
//!
//! The heuristic `FrameworkResolver` layer is a small additive layer on top of
//! the deterministic import + name-matching core. [`framework::FrameworkResolver`]
//! is the documented EXTENSION POINT; the concrete implementations (NestJS,
//! React, Vue, Godot, Tauri, Nuxt, React Router, Next.js, Expo Router:
//! [`frameworks`]) are detected per-project by
//! [`frameworks::detect_frameworks`]. The other upstream resolvers remain
//! deferred (see `KNOWN_DIFFS.md`).

#![allow(clippy::collapsible_if, clippy::collapsible_else_if)]

mod alias_binding;
mod awaited;
mod c_macro_visibility;
pub mod cfml_scope;
pub mod class_heads;
pub mod context;
#[cfg(test)]
mod counted_context;
pub(crate) mod cpp_chains;
mod cpp_includers;
pub mod cpp_member_rows;
pub mod cpp_members;
pub mod cpp_namespaces;
pub(crate) mod cpp_receivers;
mod cpp_scopes;
mod cpp_supertypes;
pub use cpp_supertypes::{
    CppUsing, UsingKind, cpp_usings_of_source, is_source_file as is_cpp_source_file,
};
pub mod cpp_type_aliases;
mod csharp_calls;
mod csharp_extensions;
mod csharp_scopes;
pub mod csharp_types;
mod dart_annotations;
pub mod dart_chains;
pub mod dart_libraries;
mod dart_local_scope;
pub mod dart_members;
mod dart_prefixes;
pub mod dart_scope;
pub mod destructured_calls;
pub mod enclosing_members;
mod erlang_imports;
pub mod framework; // the FrameworkResolver extension point
pub mod frameworks; // concrete react/vue/nestjs FrameworkResolvers
mod go_calls;
pub mod go_packages;
mod go_scope;
pub mod go_std_methods;
pub mod import_resolver;
mod java_records;
pub mod java_scope;
mod js_call_scope;
pub mod js_class_expressions;
#[cfg(test)]
mod js_specifier_tests;
mod js_specifiers;
mod js_store;
mod js_super_calls;
mod jsx_scopes;
mod jsx_tags;
mod jvm_supertypes;
pub mod kotlin_scope;
pub mod lru_cache;
pub mod lua_scope;
pub mod member_types;
mod member_value;
pub mod module_surface;
pub mod name_matcher;
pub mod navigation;
pub mod objc_scope;
mod object_literal;
mod object_owners;
mod overloads;
pub mod package_manifests;
pub mod path_aliases;
pub mod pathutil;
pub mod php_scope;
mod python_base_list;
pub mod python_globals;
mod python_module_refs;
mod python_overloads;
mod python_values;
pub mod r_scope;
pub mod resolver;
pub mod ruby_scope;
mod rust_bindings;
mod rust_lexical;
pub mod rust_modules;
pub mod rust_scope;
pub mod scala_scope;
mod self_loops;
pub mod sfc_scripts;
mod shopify_themes;
pub mod snapshot_context;
pub mod solidity_scope;
pub mod source_facts;
pub mod strip_comments;
mod swift_scope;
pub mod swift_type_visibility;
pub mod synthesis;
#[cfg(all(test, unix))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;
mod ts_global_scope;
mod ts_typed_receivers;
mod type_parameters;
pub mod types;
pub mod workspace_packages;

pub use context::StoreResolutionContext;
pub use cpp_includers::CppIncludeWalk;
pub use framework::FrameworkResolver;
pub use name_matcher::CASE_INSENSITIVE_LANGUAGES;
pub use resolver::{
    CrossFileApplied, CrossFilePlan, ReferenceResolver, ResolutionObservation, ResolutionTimings,
};
pub use snapshot_context::{EdgeAdjacency, SnapshotResolutionContext, build_edge_adjacency};
pub use types::{
    AlsoTarget, EdgeShape, FrameworkResolverExtractionResult, ImportMapping, ReExport, RefView,
    ResolutionContext, ResolutionResult, ResolutionStats, ResolvedBy, ResolvedRef,
};
