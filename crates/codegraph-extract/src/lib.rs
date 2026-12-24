//! codegraph-extract crate

#![allow(
    clippy::collapsible_if,
    clippy::collapsible_str_replace,
    clippy::filter_next,
    clippy::if_same_then_else,
    clippy::manual_contains
)]

mod commonjs_requires;
mod cpp_declaration_header;
pub mod embedded;
pub mod engine;
pub mod ext_config;
pub mod function_ref;
mod js_reexports;
pub mod lang;
mod links;
pub mod lua_loaders;
mod pascal_include;
pub mod spec;
pub mod syntax_tokens;
#[cfg(all(test, unix))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;
mod value_refs;
pub mod walker;

pub use codegraph_core::source_file::{
    SourceText, is_source_file, oversize_stamp, read_source_file,
};
pub use engine::{
    ExtractOptions, ExtractionStage, PARSE_COLLAPSE_WARNING, RootGitignore, detect_language,
    detect_language_for_source, detect_language_of, detect_language_with, extract_file,
    extract_file_with_options, extract_file_with_options_observer, extract_project, extract_source,
    extract_source_with, extract_source_with_observer, include_exclude_pattern_matches,
    is_extraction_warning, is_play_routes_file, unstorable_notice,
};
pub use ext_config::ExtensionOverrides;
pub use links::resolve_link;
pub use lua_loaders::LuaLoaders;
