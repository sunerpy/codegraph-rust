//! File and directory extraction pipeline.
//!
//! Source map: `upstream extraction/index.ts:90-101` maps to content
//! hashing and size skips; `:402-570` maps to directory scanning; and
//! `tree-sitter.ts:4350-4425` maps to source dispatch.

use anyhow::{Context, Result};
use codegraph_core::config::{Config, IndexingConfig};
use codegraph_core::display::escape_path;
use codegraph_core::project_path::{is_stored_name, stored_name, stored_relative};
use codegraph_core::types::{ExtractionResult, Language};
use rayon::prelude::*;
use regex::Regex;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tree_sitter::{Node as SyntaxNode, Parser, Point};

use crate::ext_config::ExtensionOverrides;
use crate::lang::{cpp_code_mask, spec_for_language};
use crate::links::LinkWalk;
use crate::lua_loaders::LuaLoaders;
use crate::walker::TreeSitterWalker;
use codegraph_core::source_file::{
    CONFIG_READ_LIMIT, ReadFailure, SourceText, read_regular_file, read_source_file,
};

/// Stable diagnostic fragment used when a supported grammar reports parse
/// errors and extraction collapses to only the synthetic file node.
pub const PARSE_COLLAPSE_WARNING: &str = "parse produced no symbols (tree has errors)";

/// Parse-collapse diagnostics are warning-only: the file stays indexed and the
/// index command succeeds, but callers must surface the message honestly.
pub fn is_extraction_warning(message: &str) -> bool {
    message.contains(PARSE_COLLAPSE_WARNING)
}

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub max_file_size: u64,
    pub ignore_dirs: Vec<String>,
    pub ignore_paths: Vec<String>,
    pub exclude: Vec<String>,
    pub include: Vec<String>,
    pub parallel: bool,
    /// The addressed project's custom extension→language overrides, loaded from
    /// ITS current-root `codegraph.json` ([`ExtensionOverrides::load_for_paths`]).
    /// Empty by default, so a project that declares none behaves exactly as
    /// before. Passed explicitly instead of discovered, so two projects handled
    /// by one process can never see each other's overrides.
    pub extensions: Arc<ExtensionOverrides>,
    /// The addressed project's custom Lua module loaders and module roots
    /// (#1617), merged from its `config.toml` `[lua]` table and its
    /// `codegraph.json` `lua` object ([`LuaLoaders::merge`]). Empty by
    /// default, and for a project that names none.
    pub lua_loaders: Arc<LuaLoaders>,
}

/// Coarse, read-only extraction stages for diagnostics.
///
/// Observers are notified only when execution enters a stage. They cannot
/// cancel parsing or alter extraction output, so enabling diagnostics remains
/// behavior-neutral and deterministic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionStage {
    DetectLanguage,
    Prepare,
    Embedded,
    TreeSitterParse,
    Walk,
}

impl ExtractionStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DetectLanguage => "detect_language",
            Self::Prepare => "prepare",
            Self::Embedded => "embedded",
            Self::TreeSitterParse => "tree_sitter_parse",
            Self::Walk => "walk",
        }
    }
}

impl Default for ExtractOptions {
    fn default() -> Self {
        let indexing = IndexingConfig::default();
        Self {
            max_file_size: indexing.max_file_size,
            ignore_dirs: indexing.ignore_dirs,
            ignore_paths: indexing.ignore_paths,
            exclude: indexing.exclude,
            include: indexing.include,
            parallel: true,
            extensions: ExtensionOverrides::empty(),
            lua_loaders: LuaLoaders::empty(),
        }
    }
}

impl ExtractOptions {
    /// Build the scan/extract options for ONE project from its own immutable
    /// [`Config`] and extension overrides. This is the only shape production
    /// callers use; nothing here consults a process-global value. The Lua
    /// loader settings are validated here, each dropped part named in a
    /// warning on stderr.
    #[must_use]
    pub fn for_project(config: &Config, extensions: Arc<ExtensionOverrides>) -> Self {
        let lua_loaders = Arc::new(LuaLoaders::merge(
            config.lua.as_ref(),
            extensions.lua_block(),
        ));
        Self {
            max_file_size: config.indexing.max_file_size,
            ignore_dirs: config.indexing.ignore_dirs.clone(),
            ignore_paths: config.indexing.ignore_paths.clone(),
            exclude: config.indexing.exclude.clone(),
            include: config.indexing.include.clone(),
            parallel: true,
            extensions,
            lua_loaders,
        }
    }
}

/// `ext` is lowercased, no leading dot. `None` is the exact set of extensions a
/// `.codegraph/codegraph.json` override may claim (the golden-safety skip-list).
pub fn builtin_language_for_ext(ext: &str) -> Option<Language> {
    let language = match ext {
        "ts" | "mts" | "cts" => Language::TypeScript,
        "tsx" => Language::Tsx,
        "js" | "mjs" | "cjs" | "xsjs" | "xsjslib" => Language::JavaScript,
        "jsx" => Language::Jsx,
        // Only `.ets` maps to ArkTS; plain `.ts` stays TypeScript (matching upstream).
        "ets" => Language::ArkTs,
        "py" | "pyw" => Language::Python,
        "go" => Language::Go,
        "rs" => Language::Rust,
        "java" => Language::Java,
        "c" | "h" => Language::C,
        "cpp" | "cc" | "cxx" | "hpp" | "hxx" => Language::Cpp,
        // Metal Shading Language (≈ C++14) and CUDA (≈ C++ + dialect tokens) both
        // ride the C++ grammar with a dialect-specific pre-parse blank; no new
        // `Language` variant (upstream maps all three to `cpp`).
        "metal" | "cu" | "cuh" => Language::Cpp,
        "cs" => Language::CSharp,
        "php" | "module" | "install" | "theme" | "inc" => Language::Php,
        "rb" | "rake" => Language::Ruby,
        "swift" => Language::Swift,
        "kt" | "kts" => Language::Kotlin,
        "dart" => Language::Dart,
        "vue" => Language::Vue,
        "svelte" => Language::Svelte,
        "liquid" => Language::Liquid,
        "pas" | "dpr" | "dpk" | "lpr" | "dfm" | "fmx" => Language::Pascal,
        "scala" | "sc" => Language::Scala,
        "lua" => Language::Lua,
        "gd" => Language::Gdscript,
        "tscn" => Language::GodotScene,
        "tres" => Language::GodotResource,
        "luau" => Language::Luau,
        "m" | "mm" => Language::ObjC,
        "r" => Language::R,
        "sol" => Language::Solidity,
        "nix" => Language::Nix,
        "tf" | "tfvars" | "tofu" => Language::Terraform,
        "erl" | "hrl" | "escript" => Language::Erlang,
        "cfc" | "cfm" | "cfs" => Language::Cfml,
        "yml" | "yaml" => Language::Yaml,
        "twig" => Language::Twig,
        "xml" => Language::Xml,
        "properties" => Language::Properties,
        _ => return None,
    };
    Some(language)
}

/// Built-in language detection with NO project extension overrides.
///
/// Use this only where no project is addressed (a bare path classification).
/// Every pipeline path that indexes or syncs a project calls
/// [`detect_language_with`] with that project's own overrides.
pub fn detect_language(file_path: impl AsRef<Path>) -> Language {
    detect_language_with(file_path, &ExtensionOverrides::default())
}

/// Detect `file_path`'s language, consulting `overrides` for extensions the
/// built-in table and the embedded pre-pass leave unclaimed.
///
/// Golden safety: the override is consulted ONLY for extensions unclaimed by
/// both the built-in match and the embedded pre-pass (both checked first), so
/// empty overrides are byte-identical to the pre-override behavior.
pub fn detect_language_with(
    file_path: impl AsRef<Path>,
    overrides: &ExtensionOverrides,
) -> Language {
    let path = file_path.as_ref();
    let normalized = normalize_path(path);
    // A Play routes file has no extension (`conf/routes`) or a made-up one
    // (`conf/api.routes`): it is indexed as a YAML file, which makes no
    // symbols, so the Play framework resolver extracts its routes (upstream
    // `isPlayRoutesFile`, first in `detectLanguage`).
    if is_play_routes_file(&normalized) {
        return Language::Yaml;
    }
    // A Shopify theme's JSON template or section group is Liquid, and only
    // inside a theme under the project root (upstream #2393).
    if crate::embedded::shopify::is_shopify_liquid_json(&normalized, overrides.project_root()) {
        return Language::Liquid;
    }
    // An OTP application resource file holds Erlang terms; its last
    // extension (`.src`) is too generic for the table (upstream
    // `isErlangAppFile`, #1169).
    if is_erlang_app_file(&normalized) {
        return Language::Erlang;
    }
    if let Some(language) = crate::embedded::detect_embedded_language(&normalized) {
        return language;
    }
    // `project.godot` has no extension, so the extension map below cannot catch
    // it. Special-case the bare file name before the extension lookup.
    if path.file_name().and_then(|name| name.to_str()) == Some("project.godot") {
        return Language::GodotProject;
    }
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return Language::Unknown;
    };
    let ext = ext.to_ascii_lowercase();
    if let Some(language) = builtin_language_for_ext(&ext) {
        return language;
    }
    if let Some(language) = overrides.language_for(&ext) {
        return language;
    }
    Language::Unknown
}

/// Whether `path` is an OTP application resource file, `<app>.app.src` or
/// its compiled `<app>.app`, by its whole suffix in any case (upstream
/// `isErlangAppFile`): the Erlang extractor reads its application tuple.
pub fn is_erlang_app_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".app") || lower.ends_with(".app.src")
}

/// Whether `path` (project-relative, `/`-separated) is a Play routes file:
/// `conf/routes`, one under a project's `conf/` (`app/conf/routes`), or any
/// `*.routes` include (upstream `isPlayRoutesFile` in `grammars.ts`, the same
/// from `025ebc88` to `e8ddc4e2`; the suffix is matched case-sensitively, as
/// upstream's `endsWith`).
pub fn is_play_routes_file(path: &str) -> bool {
    path == "conf/routes" || path.ends_with("/conf/routes") || path.ends_with(".routes")
}

/// The language `file_path` is indexed as, given its `source`: the language
/// of its extension, except that a `.h` header holding C++ or Objective-C is
/// that language, a JavaScript file carrying Flow's `@flow` pragma is TSX,
/// and an `.inc` include of Pascal shapes is Pascal. Extraction parses a file
/// with it and every path that records a file row stores it, so the row
/// agrees with the file's nodes.
pub fn detect_language_for_source(
    file_path: &str,
    source: &str,
    overrides: &ExtensionOverrides,
) -> Language {
    sniff_include_language(
        file_path,
        sniff_flow_language(
            sniff_header_language(
                file_path,
                detect_language_with(file_path, overrides),
                source,
            ),
            source,
        ),
        source,
        overrides,
    )
}

/// [`detect_language_for_source`] for a file as the bounded reader returned
/// it. A file over the size limit was never read, so only its extension
/// decides; it has no nodes to disagree with.
pub fn detect_language_of(
    file_path: &str,
    source: &SourceText,
    overrides: &ExtensionOverrides,
) -> Language {
    match source {
        SourceText::Text(text) => detect_language_for_source(file_path, text, overrides),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            detect_language_with(file_path, overrides)
        }
    }
}

/// `language` refined by `source` when `file_path` is a `.h` header of it:
/// C++ or Objective-C content makes the header that language, and so does a
/// declaration only C++ writes, asked after Objective-C, whose generics and
/// block parameters share its shapes (upstream #3401,
/// [`crate::cpp_declaration_header::find_cpp_declaration_syntax`]).
fn sniff_header_language(file_path: &str, language: Language, source: &str) -> Language {
    let header = Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("h"));
    if language != Language::C || !header {
        language
    } else if looks_like_cpp(source) {
        Language::Cpp
    } else if looks_like_objc(source) {
        Language::ObjC
    } else if crate::cpp_declaration_header::find_cpp_declaration_syntax(source).is_some() {
        Language::Cpp
    } else {
        language
    }
}

/// `language` refined by `source` when `file_path` is an `.inc` include of
/// it (upstream #2279): PHP's include extension and Pascal's too, so an
/// untagged include of Pascal shapes is Pascal
/// ([`crate::pascal_include::looks_like_pascal_include`]). A project that
/// maps `.inc` in `codegraph.json` has answered, and is not second-guessed;
/// its mapping, like any of a built-in extension, leaves `.inc` PHP.
fn sniff_include_language(
    file_path: &str,
    language: Language,
    source: &str,
    overrides: &ExtensionOverrides,
) -> Language {
    let include = Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("inc"));
    if language == Language::Php
        && include
        && overrides.language_for("inc").is_none()
        && crate::pascal_include::looks_like_pascal_include(source)
    {
        Language::Pascal
    } else {
        language
    }
}

/// `language` refined by `source` when it is JavaScript: a Flow-typed file
/// (upstream #2161) is read as TSX. The JavaScript grammar cannot parse Flow's
/// annotations (`render(): React.Node` cut a class short), TypeScript's syntax
/// covers most of Flow's, and the TypeScript spec's `pre_parse` blanks the
/// rest.
fn sniff_flow_language(language: Language, source: &str) -> Language {
    if matches!(language, Language::JavaScript | Language::Jsx) && has_flow_pragma(source) {
        Language::Tsx
    } else {
        language
    }
}

/// Whether a JavaScript file's leading comments carry Flow's `@flow` pragma
/// and not `@noflow` (upstream `hasFlowPragma`): the comments, after an
/// optional shebang line, before any code in the first 4096 UTF-16 code units.
pub(crate) fn has_flow_pragma(source: &str) -> bool {
    static FLOW: OnceLock<Regex> = OnceLock::new();
    static NOFLOW: OnceLock<Regex> = OnceLock::new();
    let mut units = 0;
    let head = source
        .char_indices()
        .find(|(_, ch)| {
            units += ch.len_utf16();
            units > 4096
        })
        .map_or(source, |(at, _)| &source[..at]);
    let head = head
        .strip_prefix("#!")
        .and_then(|rest| rest.split_once('\n'))
        .map_or(head, |(_, rest)| rest);
    let mut lead = 0;
    loop {
        let rest = &head[lead..];
        let code = rest.trim_start_matches(codegraph_core::generated_header::is_js_whitespace);
        let comment = if let Some(line) = code.strip_prefix("//") {
            2 + line.find('\n').unwrap_or(line.len())
        } else if let Some(block) = code.strip_prefix("/*") {
            match block.find("*/") {
                Some(close) => 2 + close + 2,
                None => break,
            }
        } else {
            break;
        };
        lead += rest.len() - code.len() + comment;
    }
    let lead = &head[..lead];
    FLOW.get_or_init(|| Regex::new(r"@flow(?-u:\b)").expect("flow pragma"))
        .is_match(lead)
        && !NOFLOW
            .get_or_init(|| Regex::new(r"@noflow(?-u:\b)").expect("noflow pragma"))
            .is_match(lead)
}

/// A `.h` file maps to `Language::C` by extension, but may hold C++ or
/// Objective-C. The ordinary unique-C++ probes retain their bounded 8 KiB pass;
/// a second full-source pass recognizes a plain class/struct base clause, whose
/// shape is never valid C. Both passes run over a lexical code-only view so
/// comments, quoted strings, character literals, raw strings, and preprocessor
/// text cannot fabricate a C++ signal.
fn looks_like_cpp(source: &str) -> bool {
    static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static BASE_CLAUSE_RE: OnceLock<Regex> = OnceLock::new();
    let prefix_re = PREFIX_RE.get_or_init(|| {
        Regex::new(
            r"\bnamespace\b|\bclass\s+\w+\s*[:{]|\b(?:class|struct)\s+[A-Z][A-Z0-9_]+\s+\w+\s*(?:final\s*)?[:{]|\btemplate\s*<|\b(?:public|private|protected)\s*:|\bvirtual\b|\busing\s+(?:namespace\b|\w+\s*=)",
        )
        .expect("looks-like-cpp regex")
    });
    let base_clause_re = BASE_CLAUSE_RE.get_or_init(|| {
        Regex::new(
            r"\b(?:class|struct)\s+[A-Za-z_]\w*\s*(?:final\s*)?:\s*(?:(?:public|protected|private|virtual)\s+)*(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*(?:\s*<[^{};]*>)?\s*[{,]",
        )
        .expect("C++ base-clause regex")
    });

    let mask = cpp_code_mask(source);
    let mut code = source.as_bytes().to_vec();
    for (index, is_code) in mask.into_iter().enumerate() {
        if !is_code && code[index] != b'\n' && code[index] != b'\r' {
            code[index] = b' ';
        }
    }
    let code = String::from_utf8(code).expect("mask preserves UTF-8");
    prefix_re.is_match(prefix_8k(&code)) || base_clause_re.is_match(&code)
}

fn looks_like_objc(source: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"@(?:interface|implementation|protocol|synthesize)\b")
            .expect("looks-like-objc regex")
    });
    re.is_match(prefix_8k(source))
}

fn prefix_8k(source: &str) -> &str {
    match source.char_indices().nth(8192) {
        Some((idx, _)) => &source[..idx],
        None => source,
    }
}

/// Extract `source` with NO project extension overrides. Equivalent to
/// [`extract_source_with`] with empty overrides; used where `language` is already
/// known (embedded delegation) or no project is addressed.
pub fn extract_source(
    file_path: &str,
    source: &str,
    language: Option<Language>,
) -> ExtractionResult {
    extract_source_with(file_path, source, language, &ExtensionOverrides::default())
}

/// Extract `source`, resolving an absent `language` through the addressed
/// project's own extension `overrides`.
pub fn extract_source_with(
    file_path: &str,
    source: &str,
    language: Option<Language>,
    overrides: &ExtensionOverrides,
) -> ExtractionResult {
    extract_source_with_observer(file_path, source, language, overrides, |_| {})
}

/// Like [`extract_source_with`], with a read-only stage observer.
///
/// The observer is deliberately notification-only: there is no cancellation
/// return value and no wall-clock timeout. A successful index therefore still
/// parses every admitted file exactly as the ordinary path does.
pub fn extract_source_with_observer(
    file_path: &str,
    source: &str,
    language: Option<Language>,
    overrides: &ExtensionOverrides,
    observer: impl FnMut(ExtractionStage),
) -> ExtractionResult {
    extract_source_with_settings(
        file_path,
        source,
        language,
        overrides,
        LuaLoaders::unconfigured(),
        observer,
    )
}

/// [`extract_source_with_observer`] under one project's Lua loader settings
/// too ([`ExtractOptions::lua_loaders`]): a call of a configured loader is a
/// module import, as `require` is.
fn extract_source_with_settings(
    file_path: &str,
    source: &str,
    language: Option<Language>,
    overrides: &ExtensionOverrides,
    lua_loaders: &LuaLoaders,
    mut observer: impl FnMut(ExtractionStage),
) -> ExtractionResult {
    let start = Instant::now();
    observer(ExtractionStage::DetectLanguage);
    let named = language;
    let language = language.unwrap_or_else(|| detect_language_with(file_path, overrides));
    observer(ExtractionStage::Prepare);
    let language = sniff_header_language(file_path, language, source);
    // A caller that names the language (an embedded block's delegation) keeps
    // it, as upstream's `language || detectLanguage(filePath, source)` does.
    let language = if named.is_none() {
        sniff_include_language(
            file_path,
            sniff_flow_language(language, source),
            source,
            overrides,
        )
    } else {
        language
    };
    observer(ExtractionStage::Embedded);
    if let Some(result) = crate::embedded::extract_embedded(file_path, source, language) {
        return result;
    }
    if is_file_level_only_language(language) {
        // The upstream returns an empty extractor result for yaml/twig/properties at
        // `upstream extraction/tree-sitter.ts:4382-4387`.
        return ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: Vec::new(),
            duration_ms: start.elapsed().as_millis() as i64,
        };
    }
    let Some(spec) = spec_for_language(language) else {
        return ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: if language == Language::Unknown {
                Vec::new()
            } else {
                vec![format!("Unsupported language: {language}")]
            },
            duration_ms: 0,
        };
    };

    let mut parser = Parser::new();
    // Run `pre_parse` first so the grammar selection can see the (possibly
    // rewritten) source. Only CFML overrides `tree_sitter_language_for_source`
    // to pick between its cfscript / cfml tag grammars per file dialect; every
    // other spec inherits the default (`tree_sitter_language`), so this is a
    // behavior-neutral reorder (their `pre_parse` is the identity default, and
    // the two that override it — C++/embedded — don't override the grammar
    // hook, so their parse path is byte-identical).
    observer(ExtractionStage::Prepare);
    let parsed_source = spec.pre_parse(source, file_path);
    let ts_language = spec.tree_sitter_language_for_source(&parsed_source);
    if let Err(error) = parser.set_language(&ts_language) {
        return ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: vec![format!("Failed to set parser language: {error}")],
            duration_ms: start.elapsed().as_millis() as i64,
        };
    }
    observer(ExtractionStage::TreeSitterParse);
    // The walker reads `parsed_source` and `source`, never the parser's own
    // text (see `parser_input`): every position and text is the file's.
    let Some(tree) = parser.parse(parser_input(&parsed_source, language).as_ref(), None) else {
        return ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: vec!["Parser returned null tree".to_string()],
            duration_ms: start.elapsed().as_millis() as i64,
        };
    };
    observer(ExtractionStage::Walk);
    let parse_has_error = tree.root_node().has_error();
    let mut result = TreeSitterWalker::new(file_path, &parsed_source, spec, tree.root_node())
        .with_raw_source(source)
        .with_lua_loaders(lua_loaders)
        .extract(start.elapsed().as_millis() as i64);
    // A CommonJS `require('./x')` is a file import, as ESM's `import` is
    // (upstream #2263).
    if result
        .nodes
        .iter()
        .any(|node| node.kind == codegraph_core::types::NodeKind::File)
    {
        if language == Language::Cpp {
            crate::lang::cpp_macro_methods::append(
                file_path,
                source,
                &parsed_source,
                &mut parser,
                &mut result,
            );
        }
        result
            .unresolved_references
            .extend(crate::commonjs_requires::require_refs(
                file_path,
                &parsed_source,
                tree.root_node(),
                language,
            ));
    }
    // A re-export's import of its module is no symbol of the file's own: a
    // barrel whose other lines failed to parse has lost what it passes on
    // (upstream #2526's `reExportImports`).
    if parse_has_error
        && result.nodes.iter().all(|node| {
            node.kind == codegraph_core::types::NodeKind::File
                || crate::js_reexports::is_re_export_import(node)
        })
    {
        result.errors.push(format!(
            "{file_path}: {PARSE_COLLAPSE_WARNING} - the file is indexed but contributes nothing to the graph"
        ));
    }
    result
}

/// The text tree-sitter reads for `source` in `language`: `source` itself,
/// except a Kotlin text that does not end in `'\n'`, which the parser reads
/// with one `'\n'` appended. tree-sitter-kotlin-ng 1.1.0's external scanner
/// does not return on a text that ends in `@` or an annotation after a
/// property or a class head: two of its loops skip to the next whitespace
/// or newline, and at the end of the text the lookahead stays 0. Both stop
/// at a `'\n'`.
///
/// Only the parser reads the appended newline. What reads the tree reads
/// `source`, its positions and text through [`clamped_start_position`],
/// [`clamped_end_position`], [`clamped_start_byte`], [`clamped_end_byte`]
/// and [`clamped_text`]: every byte before the newline is `source`'s own, at
/// its own offset, so only a node that ends (or starts) on the newline lies
/// past `source`, and those helpers move it back to `source`'s end.
pub fn parser_input(source: &str, language: Language) -> Cow<'_, str> {
    if language == Language::Kotlin && !source.ends_with('\n') {
        let mut padded = String::with_capacity(source.len() + 1);
        padded.push_str(source);
        padded.push('\n');
        Cow::Owned(padded)
    } else {
        Cow::Borrowed(source)
    }
}

/// `byte`, an offset in a tree parsed from [`parser_input`]'s text, no
/// further than the end of `source`.
pub fn clamped_byte(byte: usize, source: &str) -> usize {
    byte.min(source.len())
}

/// `node`'s start byte in `source` (see [`parser_input`]).
pub fn clamped_start_byte(node: SyntaxNode<'_>, source: &str) -> usize {
    clamped_byte(node.start_byte(), source)
}

/// `node`'s end byte in `source` (see [`parser_input`]).
pub fn clamped_end_byte(node: SyntaxNode<'_>, source: &str) -> usize {
    clamped_byte(node.end_byte(), source)
}

/// Where `node` starts in `source`: tree-sitter's row and byte column, or
/// the end of `source` for a node that starts past it (see
/// [`parser_input`]).
pub fn clamped_start_position(node: SyntaxNode<'_>, source: &str) -> Point {
    clamped_point(node.start_position(), node.start_byte(), source)
}

/// Where `node` ends in `source`, as [`clamped_start_position`] reads its
/// start.
pub fn clamped_end_position(node: SyntaxNode<'_>, source: &str) -> Point {
    clamped_point(node.end_position(), node.end_byte(), source)
}

/// `node`'s text in `source`, between [`clamped_start_byte`] and
/// [`clamped_end_byte`]; `None` when either falls inside a character.
pub fn clamped_text<'s>(node: SyntaxNode<'_>, source: &'s str) -> Option<&'s str> {
    source.get(clamped_start_byte(node, source)..clamped_end_byte(node, source))
}

/// `point`, the tree's position of `byte`, or, when `byte` lies past the
/// end of `source`, that end: the last line, at a column of that line's
/// length in bytes, the unit of tree-sitter's columns.
fn clamped_point(point: Point, byte: usize, source: &str) -> Point {
    if byte <= source.len() {
        return point;
    }
    let last_line = source.rfind('\n').map_or(0, |newline| newline + 1);
    Point {
        row: source.bytes().filter(|&byte| byte == b'\n').count(),
        column: source.len() - last_line,
    }
}

/// Extract one file under the DEFAULT options (no project config). Kept for
/// callers that address no project; project pipelines use
/// [`extract_file_with_options`] so the addressed project's `max_file_size` and
/// extension overrides apply.
pub fn extract_file(
    root: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
) -> Result<ExtractionResult> {
    extract_file_with_options(root, relative_path, &ExtractOptions::default())
}

/// Extract one file under ONE project's own `options` (size limit + extension
/// overrides), so a per-project `max_file_size` and custom extension map apply
/// to the incremental path exactly as they do to a full scan.
pub fn extract_file_with_options(
    root: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    options: &ExtractOptions,
) -> Result<ExtractionResult> {
    extract_file_with_options_observer(root, relative_path, options, |_| {})
}

/// Like [`extract_file_with_options`], with a read-only extraction-stage
/// observer. File metadata and source reads remain caller-visible errors.
pub fn extract_file_with_options_observer(
    root: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    options: &ExtractOptions,
    observer: impl FnMut(ExtractionStage),
) -> Result<ExtractionResult> {
    let root = root.as_ref();
    let relative_path = relative_path.as_ref();
    // Only a path in the form the index stores is read: nothing that leads
    // outside the root, and no name the index could not hold as it is.
    let relative_path = stored_relative(relative_path).map_err(|why| {
        anyhow::anyhow!(
            "refusing to extract {relative_path:?}: not a stored project path ({why:?})"
        )
    })?;
    let full_path = root.join(&relative_path);
    let (_, source) = read_source_file(&full_path, &relative_path, options.max_file_size)
        .with_context(|| format!("read source file {}", escape_path(&full_path)))?;
    Ok(extraction_of(&relative_path, &source, options, observer))
}

/// The extraction result for one file as [`read_source_file`] saw it: a parse
/// of its text, the size-skip result over the limit, nothing at all for an
/// MPEG transport stream, which is not source, and the read-failure result
/// for a file that could not be read.
pub fn extraction_of(
    relative_path: &str,
    source: &SourceText,
    options: &ExtractOptions,
    observer: impl FnMut(ExtractionStage),
) -> ExtractionResult {
    match source {
        SourceText::Text(text) => extract_source_with_settings(
            relative_path,
            text,
            None,
            &options.extensions,
            &options.lua_loaders,
            observer,
        ),
        SourceText::Oversize(size) => size_skip_result(relative_path, *size, options.max_file_size),
        SourceText::MpegTransportStream => ExtractionResult {
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: Vec::new(),
            duration_ms: 0,
        },
        SourceText::Unreadable(failure) => read_failure_result(*failure),
    }
}

/// The start of the one error the row of a file the index could not read
/// records ([`read_failure_result`]).
const READ_FAILURE_PREFIX: &str = "read failed: ";

/// What extraction makes of a file the index could not read
/// ([`SourceText::Unreadable`]): no node, and the one error
/// `read failed: <failure>`. The failure is named by the kind of its error as
/// Rust names it (`PermissionDenied`); a kind Rust does not name keeps the
/// operating system's code after that name (`Uncategorized (os error 5)`),
/// and on Windows a sharing violation and a lock violation are
/// `SharingViolation` and `LockViolation`.
pub fn read_failure_result(failure: ReadFailure) -> ExtractionResult {
    ExtractionResult {
        nodes: Vec::new(),
        edges: Vec::new(),
        unresolved_references: Vec::new(),
        errors: vec![format!(
            "{READ_FAILURE_PREFIX}{}",
            read_failure_label(failure.kind, failure.raw_os_error)
        )],
        duration_ms: 0,
    }
}

/// The `Debug` name of the kind Rust gives an error it does not categorize
/// (`io::ErrorKind::Uncategorized`, which stable Rust cannot name in code).
const UNNAMED_KIND: &str = "Uncategorized";

/// How the row of a file the index could not read names the failure, from
/// the error's `kind` and the code the operating system gave it: the kind as
/// Rust names it (`PermissionDenied`), and for a kind Rust does not name,
/// that name and the code, as the error's own message ends it
/// (`Uncategorized (os error 5)`). On Windows a sharing violation and a lock
/// violation are named by their code first (`windows_failure_name`), so
/// their names do not change if a later Rust gives them a kind.
fn read_failure_label(kind: std::io::ErrorKind, raw_os_error: Option<i32>) -> String {
    #[cfg(windows)]
    if let Some(name) = raw_os_error.and_then(windows_failure_name) {
        return name.to_string();
    }
    let name = format!("{kind:?}");
    match raw_os_error {
        Some(code) if name == UNNAMED_KIND => format!("{name} (os error {code})"),
        _ => name,
    }
}

/// The index's own name for a Windows error a read can fail with that Rust
/// gives no kind of its own (Rust 1.98 decodes both as `Uncategorized`): a
/// sharing violation, when another handle holds the file open without
/// sharing it, and a lock violation, when another handle has locked the
/// part of the file the read asked for.
#[cfg(windows)]
fn windows_failure_name(code: i32) -> Option<&'static str> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    match code {
        ERROR_SHARING_VIOLATION => Some("SharingViolation"),
        ERROR_LOCK_VIOLATION => Some("LockViolation"),
        _ => None,
    }
}

/// Whether `file` is the row of a file the index could not read: the size no
/// file has ([`codegraph_core::source_file::UNREADABLE_SIZE`]) and the
/// [`read_failure_result`] error. The error alone does not tell it, since
/// other errors open with the file's path, which can start the same way.
pub fn is_read_failure_row(file: &codegraph_core::types::FileRecord) -> bool {
    file.size == codegraph_core::source_file::UNREADABLE_SIZE
        && file
            .errors
            .iter()
            .any(|error| error.starts_with(READ_FAILURE_PREFIX))
}

/// Whether `file` is the row a file whose read failed with `failure` gets,
/// so that recording the failure again would change nothing: the stamp no
/// file has, an empty content hash, and that failure's error, compared as
/// [`read_failure_result`] writes it.
pub fn records_read_failure(
    file: &codegraph_core::types::FileRecord,
    failure: ReadFailure,
) -> bool {
    file.size == codegraph_core::source_file::UNREADABLE_SIZE
        && file.modified_at == codegraph_core::source_file::UNREADABLE_MODIFIED_AT
        && file.content_hash.is_empty()
        && file.node_count == 0
        && file.errors == read_failure_result(failure).errors
}

pub fn extract_project(
    root: impl AsRef<Path>,
    options: &ExtractOptions,
) -> Result<ExtractionResult> {
    let root = root.as_ref();
    let files = scan_project(root, options)?;
    let parse = |relative: &String| -> Result<ExtractionResult> {
        debug_assert!(
            codegraph_core::project_path::is_stored_form(relative),
            "the scan yields stored paths only: {relative:?}"
        );
        let full = root.join(relative);
        let (_, source) = read_source_file(&full, relative, options.max_file_size)
            .with_context(|| format!("read source file {}", escape_path(&full)))?;
        Ok(extraction_of(relative, &source, options, |_| {}))
    };

    let mut results = if options.parallel {
        files.par_iter().map(parse).collect::<Result<Vec<_>>>()?
    } else {
        files.iter().map(parse).collect::<Result<Vec<_>>>()?
    };
    merge_results(&mut results)
}

/// Result of one source discovery walk. Unsupported extensions are collected
/// during the same traversal so an unsupported-only project can be reported
/// honestly without a second filesystem scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanProjectResult {
    pub files: Vec<String>,
    pub unsupported_by_extension: BTreeMap<String, usize>,
    /// Every symlink the scan followed, sorted by logical path (#935).
    pub links: Vec<FollowedLink>,
    /// Logical path of every directory scanned through a symlink, the links
    /// themselves included, sorted. The watcher watches only these below a link.
    pub linked_dirs: Vec<String>,
    /// For each file link whose target sits in a scanned directory: the
    /// target's logical path → the link paths that alias it, sorted.
    pub file_aliases: BTreeMap<String, Vec<String>>,
    /// Every symlink the scan met and did not follow, sorted by logical path:
    /// it read what the link leads to and skipped it (broken, to anything but
    /// a file or a directory, ignored, a directory scanned already, blocked,
    /// not source, or pruned by its name for what it leads to: a JVM package
    /// `build` or a `build` below `src/` that leads to no directory, a
    /// directory a default glob names, a linked worktree), with what it read
    /// ([`UnfollowedLink`]). A link pruned by its name alone ([`NamePrune`])
    /// is never met. Kept in memory for the watcher's link recheck; nothing
    /// stores it.
    pub unfollowed_links: Vec<UnfollowedLink>,
    /// Root-relative path of every entry skipped because its name cannot be
    /// stored exactly (a backslash, or not valid Unicode), sorted. Nothing
    /// at or below such an entry is scanned; the list is only reported.
    pub unstorable: Vec<PathBuf>,
    /// Logical path of every directory left out as a linked worktree nested
    /// in the project ([`codegraph_core::config::is_linked_worktree_dir`]),
    /// sorted. Nothing below one is scanned; the git fast path for pending
    /// status records the list, since git lists no change when a `.git`
    /// pointer comes or goes.
    pub linked_worktrees: Vec<String>,
}

/// How many skipped names [`unstorable_notice`] lists before it elides the rest.
const UNSTORABLE_NOTICE_LIMIT: usize = 5;

/// The one-line hint for the entries a scan skipped because the index cannot
/// store their names exactly ([`ScanProjectResult::unstorable`]), or `None`
/// when it skipped none. It lists at most five names, each Debug-escaped, so a
/// newline, ESC or other control character never reaches a terminal raw. The
/// CLI prints it after `warning: `; the daemon and catch-up sync log it.
pub fn unstorable_notice(unstorable: &[PathBuf]) -> Option<String> {
    if unstorable.is_empty() {
        return None;
    }
    let mut listed = unstorable
        .iter()
        .take(UNSTORABLE_NOTICE_LIMIT)
        .map(|path| format!("{path:?}"))
        .collect::<Vec<_>>();
    if unstorable.len() > UNSTORABLE_NOTICE_LIMIT {
        listed.push("…".to_string());
    }
    Some(format!(
        "skipped {} path(s) whose names CodeGraph cannot store exactly (a backslash, or not valid UTF-8): {}",
        unstorable.len(),
        listed.join(", ")
    ))
}

/// A symlink the scan followed: its logical path, the canonical path it
/// resolved to, and whether it named a file or a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedLink {
    pub relative: String,
    pub canonical: PathBuf,
    pub kind: LinkKind,
}

/// A symlink the scan met and did not follow: its logical path, and what the
/// scan read it to lead to, a file or a directory, or `None` when it found
/// the link broken, leading to anything else, or (a directory link it went
/// on to follow) to a directory it could not resolve or list. Only that kind
/// is kept, no target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfollowedLink {
    pub relative: String,
    pub kind: Option<LinkKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkKind {
    File,
    Dir,
}

/// How the project scan treats one root-relative path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    /// [`scan_project`] yields the file, or descends into the directory.
    Admitted,
    /// The scan never yields it — including a path that does not exist.
    Rejected,
    /// The path runs through a symlink, which only a full scan can resolve,
    /// or a component could not be inspected.
    Unknown,
}

/// Whether [`scan_project`] would yield `relative` as a source file or, with
/// `dir`, descend into it as a directory, judged component by component by the
/// same per-entry rules the walk applies.
pub fn scan_membership(
    root: &Path,
    options: &ExtractOptions,
    relative: &str,
    dir: bool,
) -> Membership {
    ScanScope::new(root, options).membership(relative, dir, false)
}

/// The scan's rules for one root and its options, read once (the root
/// `.gitignore` and `.git/info/exclude` with them), judging single paths as
/// [`scan_membership`] does. The synthesis stage asks it about the files an
/// `#include` names that the index does not hold (W7-17b).
pub struct ScanScope {
    root: PathBuf,
    ignore_dirs: Vec<String>,
    reserved_roots: std::collections::BTreeSet<PathBuf>,
    ignore_paths: Vec<String>,
    exclude: Vec<String>,
    include: Vec<String>,
    gitignore: RootGitignore,
    overrides: Arc<ExtensionOverrides>,
}

impl ScanScope {
    pub fn new(root: &Path, options: &ExtractOptions) -> Self {
        Self {
            root: root.to_path_buf(),
            ignore_dirs: options.ignore_dirs.clone(),
            reserved_roots: codegraph_core::IndexPaths::reserved_index_roots(
                root,
                std::env::var("CODEGRAPH_DIR").ok().as_deref(),
            ),
            ignore_paths: options.ignore_paths.clone(),
            exclude: options.exclude.clone(),
            include: options.include.clone(),
            gitignore: RootGitignore::load(root),
            overrides: Arc::clone(&options.extensions),
        }
    }

    /// Whether the scan's ignore model admits `relative` as a file, whatever
    /// its extension: [`scan_membership`]'s verdict on a file, without its
    /// question whether the file is extractable source.
    pub fn admits_file(&self, relative: &str) -> Membership {
        self.membership(relative, false, true)
    }

    fn membership(&self, relative: &str, dir: bool, any_extension: bool) -> Membership {
        let ignored_dirs = self
            .ignore_dirs
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let pattern_sets: Vec<&[String]> = vec![&self.ignore_paths, &self.exclude];
        let include = IncludeSet::new(&self.include, &self.exclude);
        let rules = ScanRules {
            root: &self.root,
            build_output: ignored_dirs.contains("build"),
            default_readings: codegraph_core::config::is_default_ignore_dirs(&self.ignore_dirs),
            ignored_dirs: &ignored_dirs,
            reserved_roots: &self.reserved_roots,
            pattern_sets: &pattern_sets,
            gitignore: &self.gitignore,
            include: &include,
            overrides: &self.overrides,
        };
        membership_by(&rules, relative, dir, any_extension)
    }
}

/// [`scan_membership`]'s walk under `rules`; with `any_extension` a file the
/// ignore model admits is admitted whether or not it is extractable source.
fn membership_by(
    rules: &ScanRules<'_>,
    relative: &str,
    dir: bool,
    any_extension: bool,
) -> Membership {
    let root = rules.root;
    let components = relative
        .split('/')
        .filter(|component| !component.is_empty())
        .collect::<Vec<_>>();
    // A name the walk cannot store (one holding a backslash) is one it skips.
    if components.is_empty()
        || components
            .iter()
            .any(|c| *c == "." || *c == ".." || !is_stored_name(c))
    {
        return Membership::Rejected;
    }
    let mut parent = root.to_path_buf();
    let mut above = GitignoreAncestry::default();
    for (index, name) in components.iter().enumerate() {
        let path = parent.join(name);
        let partial = components[..=index].join("/");
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Membership::Rejected;
            }
            Err(_) => return Membership::Unknown,
        };
        if metadata.file_type().is_symlink() {
            return Membership::Unknown;
        }
        let is_dir = metadata.is_dir();
        if rules
            .prunes_by_name(&parent, &path, name, &partial, || is_dir)
            .pruned()
        {
            return Membership::Rejected;
        }
        let last = index + 1 == components.len();
        if last && !dir {
            if !metadata.is_file() {
                return Membership::Rejected;
            }
            return match rules.decide(&partial, false, above) {
                EntryDecision::File { extractable } if extractable || any_extension => {
                    Membership::Admitted
                }
                _ => Membership::Rejected,
            };
        }
        if !is_dir {
            return Membership::Rejected;
        }
        match rules.decide(&partial, true, above) {
            EntryDecision::Descend(next) => above = next,
            _ => return Membership::Rejected,
        }
        parent = path;
    }
    Membership::Admitted
}

pub fn scan_project(root: &Path, options: &ExtractOptions) -> Result<Vec<String>> {
    Ok(scan_project_with_stats(root, options)?.files)
}

pub fn scan_project_with_stats(root: &Path, options: &ExtractOptions) -> Result<ScanProjectResult> {
    let ignored_dirs = options
        .ignore_dirs
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let gitignore = RootGitignore::load(root);
    // Evaluated in order (default paths → config exclude → .gitignore), so a
    // later `!pattern` negation re-includes a path an earlier set excluded.
    let pattern_sets: Vec<&[String]> = vec![&options.ignore_paths, &options.exclude];
    let include = IncludeSet::new(&options.include, &options.exclude);
    // The EXACT resolved reserved index-root PATH for THIS project, resolved
    // once. scan_dir prunes a directory iff its FULL path equals this root,
    // never by basename, so a user `.codegraph-sources/` stays scannable and an
    // unrelated same-basename directory is never mis-excluded.
    let reserved_roots = codegraph_core::IndexPaths::reserved_index_roots(
        root,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    );
    // No symlink may lead into the project's `.git` or a reserved index root.
    // Nor into a pseudo filesystem (`/proc`, `/sys`, `/dev`), whose files are
    // process or kernel state rather than source.
    let blocked = std::iter::once(root.join(".git"))
        .chain(reserved_roots.iter().cloned())
        .chain(crate::links::pseudo_filesystems_beside(root));
    let mut walk = ScanWalk {
        rules: ScanRules {
            root,
            build_output: ignored_dirs.contains("build"),
            default_readings: codegraph_core::config::is_default_ignore_dirs(&options.ignore_dirs),
            ignored_dirs: &ignored_dirs,
            reserved_roots: &reserved_roots,
            pattern_sets: &pattern_sets,
            gitignore: &gitignore,
            include: &include,
            overrides: &options.extensions,
        },
        links: LinkWalk::new(root, blocked),
        files: Vec::new(),
        unsupported_by_extension: BTreeMap::new(),
        followed: Vec::new(),
        met_links: Vec::new(),
        linked_dirs: Vec::new(),
        file_links: Vec::new(),
        unstorable: Vec::new(),
        linked_worktrees: Vec::new(),
    };
    let canonical_root = walk
        .links
        .canonical_root()
        .map_or_else(|| root.to_path_buf(), Path::to_path_buf);
    walk.links.enter(canonical_root.clone(), "");
    walk.scan_dir(root, &canonical_root, GitignoreAncestry::default(), 0)?;
    // Symlinked directories, fewest hops first, then by logical path (#935).
    while let Some(linked) = walk.links.next() {
        walk.followed.push(FollowedLink {
            relative: linked.relative.clone(),
            canonical: linked.canonical.clone(),
            kind: LinkKind::Dir,
        });
        walk.linked_dirs.push(linked.relative);
        walk.scan_dir(&linked.path, &linked.canonical, linked.state, linked.hops)?;
    }
    Ok(walk.finish())
}

/// The scan's per-entry rules, shared by the walk and [`scan_membership`] so
/// that single-path membership cannot drift from what the walk yields.
struct ScanRules<'a> {
    root: &'a Path,
    /// Whether `ignore_dirs` prunes `build`, so that a `build` folder below
    /// `src/` it walks keeps only hand-written source
    /// ([`is_build_output_below_src`]).
    build_output: bool,
    /// Whether `ignore_dirs` is the default list, whose `addons` is skipped
    /// only in a Godot project and whose directory globs apply
    /// ([`codegraph_core::config::is_default_ignore_dirs`]).
    default_readings: bool,
    ignored_dirs: &'a HashSet<&'a str>,
    reserved_roots: &'a std::collections::BTreeSet<PathBuf>,
    pattern_sets: &'a [&'a [String]],
    gitignore: &'a RootGitignore,
    include: &'a IncludeSet<'a>,
    overrides: &'a ExtensionOverrides,
}

/// The scan's verdict on one entry whose kind is known.
enum EntryDecision {
    Skip,
    /// Descend into the directory with this ancestry.
    Descend(GitignoreAncestry),
    /// A file the ignore model admits; it is indexed iff `extractable`, and
    /// otherwise counted as an unsupported extension.
    File {
        extractable: bool,
    },
}

/// The part of [`ScanRules`] that prunes an entry by its name.
struct NameRules<'a> {
    root: &'a Path,
    /// [`ScanRules::default_readings`].
    default_readings: bool,
    ignored_dirs: &'a HashSet<&'a str>,
    reserved_roots: &'a std::collections::BTreeSet<PathBuf>,
}

/// What [`NameRules::prunes`] decided of one entry, and whether that took
/// reading what the entry is or leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePruning {
    /// Not pruned: the scan goes on to read the entry's kind.
    Kept,
    /// Pruned by its name alone, whatever the entry is or leads to.
    ByName,
    /// Pruned by its name for what the entry is or leads to, which the rule
    /// read (`resolves_to_dir`): a link pruned this way is kept once it leads
    /// elsewhere, so the scan lists it as met. A rule whose prune depends on
    /// what an entry is or leads to answers this, so the scan's list and
    /// [`NamePrune`] treat it alike.
    ByTarget {
        /// Whether the entry is a linked worktree nested in the project
        /// ([`codegraph_core::config::is_linked_worktree_dir`]), which the
        /// scan lists ([`ScanProjectResult::linked_worktrees`]).
        linked_worktree: bool,
    },
}

impl NamePruning {
    fn pruned(self) -> bool {
        self != Self::Kept
    }
}

/// A link as the scan reads it where it meets the link
/// ([`NamePrune::read_link`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetLink {
    /// The prune by name keeps the link: what [`crate::resolve_link`] reads
    /// of it, the kind and the canonical target the scan's later rules judge
    /// it by.
    Kept(LinkKind, PathBuf),
    /// The prune by name prunes the link: what it leads to, a file or a
    /// directory, and how it is pruned, all the scan reads of a link it
    /// prunes for what it leads to ([`NamePruning::ByTarget`]).
    Pruned(LinkKind, NamePruning),
}

impl MetLink {
    /// What the link leads to.
    pub fn kind(&self) -> LinkKind {
        match self {
            Self::Kept(kind, _) | Self::Pruned(kind, _) => *kind,
        }
    }
}

impl NameRules<'_> {
    /// Whether, and how, the entry `name` at `path` inside `dir` is pruned
    /// before its kind is read: `.git` directly under the root, an exact
    /// reserved index root at any depth, or an `ignore_dirs` name — except a
    /// `build` that is a JVM package segment under a conventional source root
    /// (#1642) or one below `src/` (upstream #2681), whose files
    /// [`ScanRules::decide`] holds to [`is_build_output_below_src`], which is
    /// pruned only when it resolves to no directory, and the default list's
    /// `addons` outside a Godot project
    /// ([`codegraph_core::config::is_godot_addons_dir`]); with the default
    /// list, also a directory a default glob matches
    /// ([`codegraph_core::config::is_default_ignore_dir_glob`]); and any
    /// directory that is a linked worktree nested in the project
    /// ([`codegraph_core::config::is_linked_worktree_dir`]), a second copy of
    /// a tree (upstream #848, #945). The `build`, glob and worktree rules read
    /// what the entry is or leads to (`resolves_to_dir`, at most once) and
    /// prune [`NamePruning::ByTarget`]; the others prune
    /// [`NamePruning::ByName`] without reading it.
    fn prunes(
        &self,
        dir: &Path,
        path: &Path,
        name: &str,
        relative: &str,
        resolves_to_dir: impl FnOnce() -> bool,
    ) -> NamePruning {
        // Skip `.git` (a direct child of the scan root) and any directory whose
        // FULL path is a resolved reserved index root — matched at any depth, so
        // a nested configured root like `<root>/cache/index` is pruned exactly,
        // while a same-basename user directory elsewhere is not.
        let is_reserved_root_here =
            (dir == self.root && name == ".git") || self.reserved_roots.contains(path);
        // `build` is also a legal JVM package segment: keep it under a
        // conventional source root while still pruning build output (#1642).
        // Below `src/` it is walked too, for the source a project keeps there
        // (upstream #2681).
        if is_reserved_root_here {
            return NamePruning::ByName;
        }
        // Whether the entry is a directory, read once and only when asked.
        let mut resolves_to_dir = Some(resolves_to_dir);
        let mut known = None;
        let mut is_dir = || {
            *known.get_or_insert_with(|| resolves_to_dir.take().is_some_and(|resolve| resolve()))
        };
        let by_target = NamePruning::ByTarget {
            linked_worktree: false,
        };
        let pruning = if !self.ignored_dirs.contains(name) {
            // The default globs upstream ignores name directories only.
            if self.default_readings
                && codegraph_core::config::is_default_ignore_dir_glob(name)
                && is_dir()
            {
                by_target
            } else {
                NamePruning::Kept
            }
        } else if name == "build"
            && (codegraph_core::config::is_jvm_source_build_dir(relative)
                || codegraph_core::config::is_build_dir_below_src(relative))
        {
            if is_dir() {
                NamePruning::Kept
            } else {
                by_target
            }
        } else if self.default_readings
            && name == codegraph_core::config::GODOT_ADDONS_DIR
            && !codegraph_core::config::is_godot_addons_dir(dir)
        {
            // The default `addons` is a Godot project's vendored plugins, and
            // first-party code anywhere else (OD-B17).
            NamePruning::Kept
        } else {
            NamePruning::ByName
        };
        if pruning.pruned() {
            pruning
        } else if is_dir() && codegraph_core::config::is_linked_worktree_dir(path, relative) {
            NamePruning::ByTarget {
                linked_worktree: true,
            }
        } else {
            NamePruning::Kept
        }
    }
}

/// The scan's prune by name alone ([`NameRules::prunes`]) for one project,
/// asked of one path at a time. The scan never meets an entry it prunes by
/// its name alone, so it never reads where a link of that name leads; the
/// watcher's link recheck leaves such a link alone too. One it prunes for
/// what it leads to as well ([`NamePruning::ByTarget`]: a JVM package
/// `build` or a `build` below `src/` that leads to no directory, a
/// directory a default glob names, a linked worktree), the scan meets and
/// the recheck reads, as far as the scan reads it: what it leads to, and
/// the prune ([`NamePrune::read_link`]).
pub struct NamePrune<'a> {
    root: &'a Path,
    options: &'a ExtractOptions,
    default_readings: bool,
    ignored_dirs: HashSet<&'a str>,
    reserved_roots: std::collections::BTreeSet<PathBuf>,
}

impl<'a> NamePrune<'a> {
    /// The prune [`scan_project_with_stats`] applies to `root` under
    /// `options`.
    pub fn new(root: &'a Path, options: &'a ExtractOptions) -> Self {
        Self {
            root,
            options,
            default_readings: codegraph_core::config::is_default_ignore_dirs(&options.ignore_dirs),
            ignored_dirs: options.ignore_dirs.iter().map(String::as_str).collect(),
            reserved_roots: codegraph_core::IndexPaths::reserved_index_roots(
                root,
                std::env::var("CODEGRAPH_DIR").ok().as_deref(),
            ),
        }
    }

    /// The options this prune is the scan's under.
    pub fn options(&self) -> &'a ExtractOptions {
        self.options
    }

    /// Whether the scan prunes the entry at the stored path `relative` by its
    /// name alone, wherever the walk reaches it from and whatever it leads
    /// to.
    pub fn prunes(&self, relative: &str) -> bool {
        let (dir, name) = self.locate(relative);
        let path = dir.join(name);
        self.rules().prunes(&dir, &path, name, relative, || {
            fs::metadata(&path).is_ok_and(|meta| meta.is_dir())
        }) == NamePruning::ByName
    }

    /// The link at the stored path `relative` as the scan reads it where it
    /// meets the link ([`MetLink`]): what it leads to, a file or a directory
    /// ([`crate::links::link_kind`]), and how [`NameRules::prunes`] prunes it,
    /// answered from that read; for a link the prune keeps, what
    /// [`crate::resolve_link`] reads of it as well, the root taken as
    /// canonical. A rule that prunes a link for what it leads to reads that
    /// much more: whether a directory is a linked worktree reads the `.git` in
    /// it, as the scan does each time it meets the link. Of a link the prune
    /// prunes, the scan reads no more, and neither does this: not where it
    /// leads, so a target made again, or another one pruned alike, reads the
    /// same. So a link that reads the same is one the scan judges as before;
    /// the watcher's link recheck reads its links with this (IDX-D2). `None`
    /// for a link that leads to neither a file nor a directory, and for a
    /// kept one where `resolve_link` has it.
    pub fn read_link(&self, relative: &str) -> Option<MetLink> {
        let (dir, name) = self.locate(relative);
        let path = dir.join(name);
        let kind = crate::links::link_kind(&path);
        let pruning = self
            .rules()
            .prunes(&dir, &path, name, relative, || kind == Some(LinkKind::Dir));
        let kind = kind?;
        if pruning.pruned() {
            return Some(MetLink::Pruned(kind, pruning));
        }
        let (kind, target) = crate::links::link_target(self.root, &path, kind)?;
        Some(MetLink::Kept(kind, target))
    }

    /// The directory holding the entry at the stored path `relative`, and its
    /// name.
    fn locate<'r>(&self, relative: &'r str) -> (PathBuf, &'r str) {
        match relative.rsplit_once('/') {
            Some((parent, name)) => (self.root.join(parent), name),
            None => (self.root.to_path_buf(), relative),
        }
    }

    fn rules(&self) -> NameRules<'_> {
        NameRules {
            root: self.root,
            default_readings: self.default_readings,
            ignored_dirs: &self.ignored_dirs,
            reserved_roots: &self.reserved_roots,
        }
    }
}

impl ScanRules<'_> {
    /// [`NameRules::prunes`] under these rules.
    fn prunes_by_name(
        &self,
        dir: &Path,
        path: &Path,
        name: &str,
        relative: &str,
        resolves_to_dir: impl FnOnce() -> bool,
    ) -> NamePruning {
        NameRules {
            root: self.root,
            default_readings: self.default_readings,
            ignored_dirs: self.ignored_dirs,
            reserved_roots: self.reserved_roots,
        }
        .prunes(dir, path, name, relative, resolves_to_dir)
    }

    fn decide(&self, relative: &str, is_dir: bool, above: GitignoreAncestry) -> EntryDecision {
        let own = self.gitignore.matched(relative, is_dir);
        let ignored = is_path_ignored(relative, self.pattern_sets, above.decide(own))
            || (!is_dir
                && self.build_output
                && is_build_output_below_src(relative, self.gitignore));
        if is_dir {
            // A model-ignored dir is normally pruned before descent, so a FILE
            // include under a gitignored ancestor would never be reached.
            // Descend anyway when this dir is an ancestor of (or matches) an
            // include pattern; files inside are still pruned unless force-included.
            if ignored && !self.include.wants_descend(relative) {
                EntryDecision::Skip
            } else {
                EntryDecision::Descend(above.child(own))
            }
        } else if !ignored || self.include.forces(relative) {
            // Post-model include decision: a model-ignored file is force-included
            // iff it matches `include` and is NOT overridden by an explicit
            // `exclude` (checked inside `IncludeSet::forces`). Built-in dir skips
            // are already handled structurally above, so include can never
            // resurface node_modules/dist/.git/etc.
            EntryDecision::File {
                extractable: is_extractable_source_path(relative, self.overrides),
            }
        } else {
            EntryDecision::Skip
        }
    }
}

/// One scan's fixed inputs and accumulated output.
struct ScanWalk<'a> {
    rules: ScanRules<'a>,
    links: LinkWalk<GitignoreAncestry>,
    files: Vec<String>,
    unsupported_by_extension: BTreeMap<String, usize>,
    followed: Vec<FollowedLink>,
    /// Every symlink met, followed or not: its logical path and the kind it
    /// read when it met it.
    met_links: Vec<(String, Option<LinkKind>)>,
    linked_dirs: Vec<String>,
    /// Indexed file links: logical path → canonical target.
    file_links: Vec<(String, PathBuf)>,
    /// Entries skipped because their names cannot be stored exactly.
    unstorable: Vec<PathBuf>,
    /// Directories pruned as nested linked worktrees.
    linked_worktrees: Vec<String>,
}

impl ScanWalk<'_> {
    /// Scan `dir`, whose canonical path is `canonical_dir`, reached through
    /// `hops` symlinks. Real subdirectories are scanned at once; a symlinked
    /// one is queued for the next hop level.
    fn scan_dir(
        &mut self,
        dir: &Path,
        canonical_dir: &Path,
        above: GitignoreAncestry,
        hops: usize,
    ) -> Result<()> {
        let entries =
            fs::read_dir(dir).with_context(|| format!("read dir {}", escape_path(dir)))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let file_name = entry.file_name();
            let Ok(below_root) = path.strip_prefix(self.rules.root) else {
                continue;
            };
            // First of all: a name the index cannot store exactly is skipped
            // whole — not pruned, followed, descended into, or counted.
            let stored = stored_name(&file_name)
                .and_then(|name| stored_relative(below_root).map(|relative| (name, relative)));
            let Ok((name, relative)) = stored else {
                self.unstorable.push(below_root.to_path_buf());
                continue;
            };
            // What the prune by name read of a symlink, when it read where
            // the symlink leads.
            let mut link_read = None;
            let pruning = self.rules.prunes_by_name(dir, &path, name, &relative, || {
                let (is_dir, read) = resolves_to_dir(&entry, &path);
                link_read = read;
                is_dir
            });
            match pruning {
                NamePruning::Kept => {}
                NamePruning::ByName => continue,
                // Pruned for where it leads, the link is met: it is kept once
                // it leads elsewhere.
                NamePruning::ByTarget { linked_worktree } => {
                    if let Some(kind) = link_read {
                        self.met_links.push((relative.clone(), kind));
                    }
                    if linked_worktree {
                        self.linked_worktrees.push(relative);
                    }
                    continue;
                }
            }
            let file_type = entry.file_type()?;
            // A symlink is judged at its logical path by what it resolves to
            // (#935). A broken one, or one to anything but a file or a
            // directory, is skipped.
            let (is_dir, is_link) = if file_type.is_symlink() {
                let kind = crate::links::link_kind(&path);
                self.met_links.push((relative.clone(), kind));
                match kind {
                    Some(LinkKind::Dir) => (true, true),
                    Some(LinkKind::File) => (false, true),
                    None => continue,
                }
            } else if file_type.is_dir() {
                (true, false)
            } else if file_type.is_file() {
                (false, false)
            } else {
                continue;
            };
            match self.rules.decide(&relative, is_dir, above) {
                EntryDecision::Skip => {}
                EntryDecision::Descend(next) => {
                    if is_link {
                        self.links.queue(hops + 1, relative, path, next);
                        continue;
                    }
                    let canonical = canonical_dir.join(&file_name);
                    if !self.links.enter(canonical.clone(), &relative) {
                        continue;
                    }
                    if hops > 0 {
                        self.linked_dirs.push(relative);
                    }
                    self.scan_dir(&path, &canonical, next, hops)?;
                }
                EntryDecision::File { extractable } => {
                    let target = if is_link {
                        match self.links.file_target(&path) {
                            Some(target) => Some(target),
                            None => continue,
                        }
                    } else {
                        None
                    };
                    if extractable {
                        if let Some(target) = target {
                            self.followed.push(FollowedLink {
                                relative: relative.clone(),
                                canonical: target.clone(),
                                kind: LinkKind::File,
                            });
                            self.file_links.push((relative.clone(), target));
                        }
                        self.files.push(relative);
                    } else if let Some(extension) = unsupported_extension(&relative) {
                        *self.unsupported_by_extension.entry(extension).or_default() += 1;
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(mut self) -> ScanProjectResult {
        self.files.sort();
        self.followed
            .sort_by(|left, right| left.relative.cmp(&right.relative));
        self.linked_dirs.sort();
        self.unstorable.sort();
        self.linked_worktrees.sort();
        let followed = self
            .followed
            .iter()
            .map(|link| link.relative.as_str())
            .collect::<HashSet<_>>();
        let unresolved = self
            .links
            .unresolved()
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let mut unfollowed_links = self
            .met_links
            .into_iter()
            .filter(|(relative, _)| !followed.contains(relative.as_str()))
            .map(|(relative, kind)| UnfollowedLink {
                kind: if unresolved.contains(relative.as_str()) {
                    None
                } else {
                    kind
                },
                relative,
            })
            .collect::<Vec<_>>();
        unfollowed_links.sort_by(|left, right| left.relative.cmp(&right.relative));
        // A file link aliases its target's logical path when the target sits
        // in a scanned directory, so an edit there can re-index the link too.
        let mut file_aliases = BTreeMap::<String, Vec<String>>::new();
        for (alias, target) in self.file_links {
            let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
                continue;
            };
            let Some(dir) = self.links.logical_dir(parent) else {
                continue;
            };
            // A target whose name the index cannot store was never scanned.
            let Ok(name) = stored_name(name) else {
                continue;
            };
            let primary = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            file_aliases.entry(primary).or_default().push(alias);
        }
        for aliases in file_aliases.values_mut() {
            aliases.sort();
        }
        ScanProjectResult {
            files: self.files,
            unsupported_by_extension: self.unsupported_by_extension,
            links: self.followed,
            linked_dirs: self.linked_dirs,
            file_aliases,
            unfollowed_links,
            unstorable: self.unstorable,
            linked_worktrees: self.linked_worktrees,
        }
    }
}

/// Whether a directory entry is a directory, or a symlink to one, and for a
/// symlink what it leads to ([`crate::links::link_kind`]).
fn resolves_to_dir(entry: &fs::DirEntry, path: &Path) -> (bool, Option<Option<LinkKind>>) {
    match entry.file_type() {
        Ok(kind) if kind.is_symlink() => {
            let leads_to = crate::links::link_kind(path);
            (leads_to == Some(LinkKind::Dir), Some(leads_to))
        }
        Ok(kind) => (kind.is_dir(), None),
        Err(_) => (false, None),
    }
}

fn unsupported_extension(relative: &str) -> Option<String> {
    let extension = Path::new(relative).extension()?.to_str()?;
    (!extension.is_empty()).then(|| format!(".{}", extension.to_ascii_lowercase()))
}

fn merge_results(results: &mut [ExtractionResult]) -> Result<ExtractionResult> {
    let mut merged = ExtractionResult {
        nodes: Vec::new(),
        edges: Vec::new(),
        unresolved_references: Vec::new(),
        errors: Vec::new(),
        duration_ms: 0,
    };
    for result in results {
        merged.duration_ms += result.duration_ms;
        merged.nodes.append(&mut result.nodes);
        merged.edges.append(&mut result.edges);
        merged
            .unresolved_references
            .append(&mut result.unresolved_references);
        merged.errors.append(&mut result.errors);
    }
    Ok(merged)
}

/// The result recorded for a file over the size limit: no symbols, and the
/// error every indexing path reports for it.
pub fn size_skip_result(file_path: &str, size: u64, max: u64) -> ExtractionResult {
    ExtractionResult {
        nodes: Vec::new(),
        edges: Vec::new(),
        unresolved_references: Vec::new(),
        errors: vec![format!("{SIZE_SKIP_PREFIX} ({size} > {max}): {file_path}")],
        duration_ms: 0,
    }
}

/// The repository's own exclude file, relative to the project root. git reads
/// it beside every `.gitignore` for files nobody wants committed (upstream
/// #1728).
pub const REPOSITORY_EXCLUDE: &str = ".git/info/exclude";

/// The largest exclude file read; a bigger one is treated as absent.
const REPOSITORY_EXCLUDE_MAX_BYTES: u64 = 1024 * 1024;

/// The directory holding [`REPOSITORY_EXCLUDE`], when both it and `.git` are
/// real directories of the project root. A `.git` file (a linked worktree or a
/// submodule) names a git directory outside the project, and a symlinked
/// `.git` or `info` can lead there too, so none of them is followed.
pub fn repository_exclude_dir(root: &Path) -> Option<PathBuf> {
    let real_dir = |path: &Path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
    };
    let git = root.join(".git");
    let info = git.join("info");
    (real_dir(&git) && real_dir(&info)).then_some(info)
}

/// The text of [`REPOSITORY_EXCLUDE`]: a regular file (not a link) in
/// [`repository_exclude_dir`], read through the bounded source reader, so it
/// is stat-ed before it is opened and a FIFO there is never opened. `None`
/// when there is no such file, or it is unreadable, over the size limit or
/// NUL-laden.
pub fn read_repository_exclude(root: &Path) -> Option<String> {
    let path = repository_exclude_dir(root)?.join("exclude");
    if !fs::symlink_metadata(&path).ok()?.file_type().is_file() {
        return None;
    }
    match read_source_file(&path, REPOSITORY_EXCLUDE, REPOSITORY_EXCLUDE_MAX_BYTES)
        .ok()?
        .1
    {
        SourceText::Text(text) if !text.contains('\0') => Some(text),
        _ => None,
    }
}

/// The bytes of the project-root `.gitignore`: a regular file (a link is
/// followed) of at most [`CONFIG_READ_LIMIT`] bytes, opened without blocking.
/// `None` when it is absent, not a regular file, unreadable or over the
/// limit. [`RootGitignore::load`] and the watcher's scope fingerprint both
/// read it here, so they judge the same file the same way.
pub fn read_root_gitignore(root: &Path) -> Option<Vec<u8>> {
    read_regular_file(&root.join(".gitignore"), CONFIG_READ_LIMIT).ok()
}

/// The project-root `.gitignore`, together with the repository's own
/// [`REPOSITORY_EXCLUDE`], read with git's own rules through the `ignore`
/// crate, as upstream reads them with the `ignore` package: a leading or inner
/// `/` anchors a rule to the root, a slash-less rule applies at any depth, `*`
/// and `**` glob, a trailing `/` matches directories only, and `!` re-includes.
/// git ranks a `.gitignore` above the exclude file, so the exclude rules are
/// read first and a `.gitignore` line wins a conflict with them. Shared with
/// `codegraph-watch`, so the watcher's verdict is the scan's by construction.
/// An unreadable, non-UTF-8 or NUL-laden `.gitignore` is treated as absent and
/// an unparseable line is skipped, never fatal.
#[derive(Debug, Clone, Default)]
pub struct RootGitignore {
    matcher: Option<ignore::gitignore::Gitignore>,
}

impl RootGitignore {
    pub fn load(root: &Path) -> Self {
        let gitignore = read_root_gitignore(root)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|text| !text.contains('\0'));
        // Rooted at `.` so a root-relative candidate is never prefix-stripped.
        let mut builder = ignore::gitignore::GitignoreBuilder::new(".");
        for text in [read_repository_exclude(root), gitignore]
            .into_iter()
            .flatten()
        {
            for line in text.lines() {
                // An invalid glob drops only its own line; the rest still apply.
                let _ = builder.add_line(None, &git_asterisk_runs(line));
            }
        }
        let matcher = builder.build().ok().filter(|matcher| !matcher.is_empty());
        Self { matcher }
    }

    /// The root `.gitignore` verdict for `relative` (root-relative,
    /// `/`-separated): `Some(true)` ignored, `Some(false)` re-included, `None`
    /// undecided. Walks the directories above it; the scan instead carries
    /// that state down its walk in a [`GitignoreAncestry`].
    pub fn verdict(&self, relative: &str, is_dir: bool) -> Option<bool> {
        self.matcher.as_ref()?;
        let above = relative
            .match_indices('/')
            .fold(GitignoreAncestry::default(), |above, (end, _)| {
                above.child(self.matched(&relative[..end], true))
            });
        above.decide(self.matched(relative, is_dir))
    }

    /// Whether a `!` rule re-includes the file `relative` itself, or one of
    /// the folders above it from `folder` (a folder `relative` is in) down.
    pub fn reincludes_from(&self, relative: &str, folder: &str) -> bool {
        if self.matcher.is_none() {
            return false;
        }
        if self.matched(relative, false) == Some(false) {
            return true;
        }
        relative
            .match_indices('/')
            .map(|(end, _)| &relative[..end])
            .filter(|dir| dir.len() >= folder.len())
            .any(|dir| self.matched(dir, true) == Some(false))
    }

    /// The last rule matching `relative` itself, ignoring its ancestors.
    fn matched(&self, relative: &str, is_dir: bool) -> Option<bool> {
        match self.matcher.as_ref()?.matched(relative, is_dir) {
            ignore::Match::None => None,
            ignore::Match::Ignore(_) => Some(true),
            ignore::Match::Whitelist(_) => Some(false),
        }
    }
}

/// `line` with every run of three or more unescaped `*` written `**`, the
/// one rewrite the `ignore` crate needs to read a pattern as git does
/// (upstream #3050). git's wildmatch reads a run of two or more asterisks
/// that fills a path segment as a globstar, crossing any number of folders,
/// none included, and any other run as one `*`; the crate reads only `**`
/// that way and a longer run as that many `*`, so `a/***/z` skipped `a/z`.
/// A run beside other characters reads as one `*` either way. A `\`
/// escapes the character after it, which is kept as written.
fn git_asterisk_runs(line: &str) -> Cow<'_, str> {
    if !line.contains("***") {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                out.push(ch);
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            }
            '*' => {
                let mut run = 1;
                while chars.next_if_eq(&'*').is_some() {
                    run += 1;
                }
                out.push_str(if run >= 2 { "**" } else { "*" });
            }
            _ => out.push(ch),
        }
    }
    Cow::Owned(out)
}

/// What the root `.gitignore` decided for the directories above a path.
#[derive(Debug, Clone, Copy, Default)]
struct GitignoreAncestry {
    ignored: bool,
    reincluded: bool,
}

impl GitignoreAncestry {
    /// The ancestry of an entry below a directory whose own verdict was `own`.
    fn child(self, own: Option<bool>) -> Self {
        Self {
            ignored: self.ignored || own == Some(true),
            reincluded: self.reincluded || own == Some(false),
        }
    }

    /// An ignored ancestor hides the path, since git never re-includes below an
    /// excluded directory; otherwise the path's own last matching rule decides,
    /// and failing that a re-included ancestor re-includes it, so `!res/values/`
    /// still overrides a default path set that matched the files inside.
    fn decide(self, own: Option<bool>) -> Option<bool> {
        if self.ignored {
            Some(true)
        } else {
            own.or(self.reincluded.then_some(false))
        }
    }
}

/// Evaluate the ordered `.gitignore`-style config pattern sets with last-match
/// wins negation, then let the root `.gitignore` verdict, when it has one,
/// decide last: a `!pattern` line un-ignores a path an earlier pattern
/// excluded. Sets are scanned in order, patterns within a set in order, and the
/// final matching pattern decides — so a later `!res/values/` re-includes what
/// a default `res/values*` excluded.
fn is_path_ignored(relative: &str, pattern_sets: &[&[String]], gitignore: Option<bool>) -> bool {
    let mut ignored = false;
    for set in pattern_sets {
        for pattern in set.iter() {
            if let Some(negated) = pattern.strip_prefix('!') {
                if pattern_matches(relative, negated) {
                    ignored = false;
                }
            } else if pattern_matches(relative, pattern) {
                ignored = true;
            }
        }
    }
    gitignore.unwrap_or(ignored)
}

/// Whether the file `relative` is what a build step may have written into a
/// `build` folder below `src/` that the default `build` prune walks
/// (upstream #2681 `excludeBuildOutputUnderSrc`): it sits in such a folder
/// ([`codegraph_core::config::src_build_folder_of`]), its name has an
/// extension, and it is no hand-written source
/// ([`codegraph_core::config::is_hand_written_build_source`]). The project's
/// root rules decide first: a file the root `.gitignore` re-includes by
/// name, or whose folder it re-includes from the `build` folder down
/// (`!src/build/`), keeps every type. The scan reads it as an ignore rule
/// below the other pattern sets, so `include` still forces such a file in;
/// the watcher reads the same function.
pub fn is_build_output_below_src(relative: &str, gitignore: &RootGitignore) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    if !name.contains('.') || codegraph_core::config::is_hand_written_build_source(name) {
        return false;
    }
    codegraph_core::config::src_build_folder_of(relative)
        .is_some_and(|folder| !gitignore.reincludes_from(relative, folder))
}

fn pattern_matches(relative: &str, pattern: &str) -> bool {
    if let Some(dir) = pattern.strip_suffix('/') {
        relative == dir || relative.starts_with(&format!("{dir}/"))
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        relative.starts_with(prefix)
    } else {
        relative == pattern || relative.ends_with(&format!("/{pattern}"))
    }
}

/// Single source of truth for the `include`/`exclude` PATH-MATCH decision,
/// shared with `codegraph-watch` so the live watcher's scope is byte-identical
/// to the scan's (AGENTS.md "sync == index --force"). This is the WHOLE-relative
/// path `.gitignore`-style semantics of [`pattern_matches`], so `gen*` matches
/// `gen/helper.ts` in the scan and the watcher alike. Argument order is
/// `(pattern, relative)` to read like "does this pattern match?".
pub fn include_exclude_pattern_matches(pattern: &str, relative: &str) -> bool {
    pattern_matches(relative, pattern)
}

/// The `include` force-inclusion decision (#1063), kept separate from the
/// ordered `.gitignore`-style model so it can flip a model-ignored path back in
/// AFTER that model returns its verdict. An explicit config `exclude` is checked
/// here so `exclude` always wins over `include`. A built-in `ignore_dirs` skip is
/// NOT re-checked — those are pruned structurally in `scan_dir` and can never
/// reach an include decision. Empty `include` makes every method a cheap `false`,
/// so the scan stays byte-identical to today.
struct IncludeSet<'a> {
    include: &'a [String],
    exclude: &'a [String],
}

impl<'a> IncludeSet<'a> {
    fn new(include: &'a [String], exclude: &'a [String]) -> Self {
        Self { include, exclude }
    }

    fn is_empty(&self) -> bool {
        self.include.is_empty()
    }

    /// A model-ignored FILE is force-included iff it matches an `include`
    /// pattern and is not knocked out by an explicit `exclude` (exclude wins).
    fn forces(&self, relative: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        self.include
            .iter()
            .any(|p| include_file_matches(relative, p))
            && !self.exclude.iter().any(|p| pattern_matches(relative, p))
    }

    /// Whether a model-ignored DIRECTORY must still be descended: it either
    /// matches an include pattern itself, or is an ANCESTOR of one (a nested
    /// `Tools/gen/x.ts` include needs `Tools/` and `Tools/gen/` walked). An
    /// explicit `exclude` on the directory prunes the whole subtree (exclude
    /// wins), mirroring `forces`.
    fn wants_descend(&self, relative: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        if self.exclude.iter().any(|p| pattern_matches(relative, p)) {
            return false;
        }
        self.include
            .iter()
            .any(|p| include_touches_dir(relative, p))
    }
}

/// True when include `pattern` matches, or could match, something at or below
/// the directory `dir` (root-relative, no trailing slash) — i.e. whether the
/// ancestor dir of an included path must be descended. A bare name with no `/`
/// (e.g. `local`) names a file that `pattern_matches` accepts at ANY depth, so
/// like upstream's whole-tree walk it touches every dir. Otherwise the pattern
/// has a static path stem (dropping a trailing `/` or `*`): the dir is touched
/// when it is at/under the stem (`Tools` under `Tools/**`) or the stem is
/// at/under the dir (`Tools/gen` under the ancestor `Tools`).
fn include_touches_dir(dir: &str, pattern: &str) -> bool {
    if !pattern.contains('/') && !pattern.ends_with('*') {
        return true;
    }
    let stem = include_static_stem(pattern);
    if stem.is_empty() {
        return true;
    }
    dir == stem || dir.starts_with(&format!("{stem}/")) || stem.starts_with(&format!("{dir}/"))
}

/// The literal leading directory of an include `pattern`, trailing slash / `*` /
/// `**` dropped: `Tools/` → `Tools`, `Tools/**` → `Tools`, `Local/ts/x.ts` →
/// `Local/ts/x.ts` (no glob, so the whole thing is literal). Used only for the
/// directory-descent ancestor test.
fn include_static_stem(pattern: &str) -> &str {
    let p = pattern.trim_end_matches('/');
    match p.split_once('*') {
        Some((prefix, _)) => prefix.trim_end_matches('/'),
        None => p,
    }
}

/// Whether an include `pattern` force-includes the FILE at root-relative
/// `relative`. Extends `pattern_matches` with `**` support (`Tools/**` matches
/// every file under `Tools/`), which the ordered-model matcher deliberately does
/// not handle. A `dir/`-suffixed pattern matches any file under that dir; a
/// trailing `/**` (or bare `**`) matches everything under its prefix; the
/// remaining forms defer to `pattern_matches`.
fn include_file_matches(relative: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern
        .strip_suffix("/**")
        .or_else(|| if pattern == "**" { Some("") } else { None })
    {
        return prefix.is_empty()
            || relative == prefix
            || relative.starts_with(&format!("{prefix}/"));
    }
    pattern_matches(relative, pattern)
}

fn is_extractable_source_path(relative: &str, overrides: &ExtensionOverrides) -> bool {
    let language = detect_language_with(relative, overrides);
    language != Language::Unknown
        && (crate::lang::spec_for_language(language).is_some()
            || crate::embedded::is_embedded_source_path(relative, overrides.project_root())
            || is_file_level_only_language(language))
}

/// Why an indexed file has none of the symbols it should have, which only its
/// stored row tells: the pending-change check calls a file whose content is
/// current up to date (upstream #2336), and lists nothing for a file the index
/// still cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingSymbols {
    /// Stored with no nodes and no recorded reason; every parse stores at least
    /// the file node, so the row was wiped and a rebuild restores it.
    NeedsReindex,
    /// A recorded parse failure left it without symbols; it stays this way
    /// until the file or the parser changes.
    ParseError,
    /// The index could not read the file ([`is_read_failure_row`]), whatever
    /// its language; every sync reads it again and indexes it once a read
    /// succeeds.
    ReadError,
}

/// Classify one stored file row; `None` when it has its symbols or is empty on
/// purpose (a file over the size limit, a file-level-only language). The row
/// of a file the index could not read is a [`MissingSymbols::ReadError`] in
/// every language.
#[must_use]
pub fn missing_symbols(file: &codegraph_core::types::FileRecord) -> Option<MissingSymbols> {
    if is_read_failure_row(file) {
        return Some(MissingSymbols::ReadError);
    }
    let collapsed = file
        .errors
        .iter()
        .any(|error| error.contains(PARSE_COLLAPSE_WARNING));
    if file.node_count > 0 {
        return collapsed.then_some(MissingSymbols::ParseError);
    }
    if is_file_level_only_language(file.language) {
        return None;
    }
    if file.errors.is_empty() {
        return Some(MissingSymbols::NeedsReindex);
    }
    let skipped_for_size = file
        .errors
        .iter()
        .all(|error| error.starts_with(SIZE_SKIP_PREFIX));
    (!skipped_for_size).then_some(MissingSymbols::ParseError)
}

/// The start of the error [`size_skip_result`] records.
const SIZE_SKIP_PREFIX: &str = "File exceeds max size";

/// Whether files of `language` are expected to yield symbols, so that a
/// language with files none of which did is news (upstream `yieldsSymbols`,
/// #3096). Not so for the file-level-only languages, nor for XML, where only
/// MyBatis mappers yield anything, nor for a file of no known language.
#[must_use]
pub fn yields_symbols(language: Language) -> bool {
    !is_file_level_only_language(language) && !matches!(language, Language::Xml | Language::Unknown)
}

fn is_file_level_only_language(language: Language) -> bool {
    matches!(
        language,
        Language::Yaml
            | Language::Twig
            | Language::Properties
            | Language::GodotScene
            | Language::GodotResource
            | Language::GodotProject
    )
}

fn normalize_path(path: impl AsRef<Path>) -> String {
    path.as_ref()
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    /// A root `.gitignore` that is a FIFO reads as absent, without waiting for
    /// a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_root_gitignore_is_absent_without_blocking() {
        let root = std::env::temp_dir().join(format!(
            "codegraph-engine-gitignore-fifo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let fifo = root.join(".gitignore");
        crate::test_fifo::make_fifo(&fifo);

        let worker_root = root.clone();
        let gitignore =
            crate::test_fifo::returns_without_blocking("RootGitignore::load", &fifo, move || {
                super::RootGitignore::load(&worker_root)
            });
        assert_eq!(gitignore.verdict("a.ts", false), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One project's options carry its Lua loader settings, `config.toml`'s
    /// keys replacing `codegraph.json`'s whole (#1617); a project naming
    /// none has the empty settings.
    #[test]
    fn for_project_merges_the_lua_settings() {
        use super::{Config, ExtensionOverrides, ExtractOptions};
        let dir = std::env::temp_dir().join(format!(
            "codegraph-engine-lua-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let json = dir.join("codegraph.json");
        std::fs::write(
            &json,
            r#"{"lua": {"loaderFunctions": ["Include"], "moduleRoots": ["Lib"]}}"#,
        )
        .unwrap();
        let extensions = ExtensionOverrides::load_from_file(&json);
        let config = Config {
            lua: Some(serde_json::json!({"loader_functions": ["Require"]})),
            ..Config::default()
        };
        let options = ExtractOptions::for_project(&config, std::sync::Arc::clone(&extensions));
        assert_eq!(options.lua_loaders.loader_functions(), ["Require"]);
        assert_eq!(options.lua_loaders.module_roots(), ["Lib"]);

        let options = ExtractOptions::for_project(&Config::default(), extensions);
        assert_eq!(options.lua_loaders.loader_functions(), ["Include"]);
        assert_eq!(options.lua_loaders.module_roots(), ["Lib"]);

        let options = ExtractOptions::for_project(&Config::default(), ExtensionOverrides::empty());
        assert!(!options.lua_loaders.is_configured());
        assert!(!ExtractOptions::default().lua_loaders.is_configured());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_symbols_classifies_stored_rows_like_upstream() {
        use codegraph_core::types::FileRecord;
        let row = |language: Language, node_count: i64, errors: &[&str]| FileRecord {
            path: "src/a.ts".to_string(),
            content_hash: String::new(),
            language,
            size: 1,
            modified_at: 0,
            indexed_at: 0,
            node_count,
            errors: errors.iter().map(|error| (*error).to_string()).collect(),
            generated: false,
        };
        let collapsed = format!(
            "src/a.ts: {PARSE_COLLAPSE_WARNING} - the file is indexed but contributes nothing to the graph"
        );
        assert_eq!(missing_symbols(&row(Language::TypeScript, 3, &[])), None);
        assert_eq!(
            missing_symbols(&row(Language::TypeScript, 1, &[&collapsed])),
            Some(MissingSymbols::ParseError)
        );
        assert_eq!(
            missing_symbols(&row(Language::TypeScript, 0, &[])),
            Some(MissingSymbols::NeedsReindex)
        );
        assert_eq!(missing_symbols(&row(Language::Yaml, 0, &[])), None);
        assert_eq!(missing_symbols(&row(Language::GodotScene, 0, &[])), None);
        let oversized = size_skip_result("src/a.ts", 9, 4).errors;
        let oversized = oversized.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(
            missing_symbols(&row(Language::TypeScript, 0, &oversized)),
            None
        );
        assert_eq!(
            missing_symbols(&row(Language::TypeScript, 0, &["could not read the file"])),
            Some(MissingSymbols::ParseError)
        );
    }

    /// The row of a file the index could not read is told by its stamp as
    /// well as by its error: an error that opens with the path of a file
    /// whose name starts the way the read failure's error does is no read
    /// failure.
    #[test]
    fn a_read_failure_row_is_told_by_its_stamp_as_well_as_its_error() {
        use codegraph_core::source_file::{UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE};
        use codegraph_core::types::FileRecord;
        let unreadable = FileRecord {
            path: "src/a.ts".to_string(),
            content_hash: String::new(),
            language: Language::TypeScript,
            size: UNREADABLE_SIZE,
            modified_at: UNREADABLE_MODIFIED_AT,
            indexed_at: 0,
            node_count: 0,
            errors: read_failure_result(ReadFailure {
                kind: std::io::ErrorKind::PermissionDenied,
                raw_os_error: None,
            })
            .errors,
            generated: false,
        };
        assert!(is_read_failure_row(&unreadable), "{unreadable:?}");
        let named_like_one = FileRecord {
            path: "read failed: a.ts".to_string(),
            content_hash: "0".repeat(64),
            size: 24,
            modified_at: 1,
            node_count: 1,
            errors: vec![format!(
                "read failed: a.ts: {PARSE_COLLAPSE_WARNING} - the file is indexed but contributes nothing to the graph"
            )],
            ..unreadable.clone()
        };
        assert!(!is_read_failure_row(&named_like_one), "{named_like_one:?}");
    }

    #[test]
    fn every_language_but_the_file_level_ones_xml_and_unknown_yields_symbols() {
        let silent = [
            Language::Yaml,
            Language::Twig,
            Language::Properties,
            Language::GodotScene,
            Language::GodotResource,
            Language::GodotProject,
            Language::Xml,
            Language::Unknown,
        ];
        for language in Language::ALL {
            assert_eq!(
                yields_symbols(language),
                !silent.contains(&language),
                "{language:?}"
            );
        }
    }

    /// The row of a file the index could not read is a read error in every
    /// language, file-level-only ones too, and a parse error of a file named
    /// the way that error starts stays a parse error.
    #[test]
    fn missing_symbols_tells_a_read_failure_in_any_language() {
        use codegraph_core::source_file::{UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE};
        use codegraph_core::types::FileRecord;
        let read_failed = |language: Language| FileRecord {
            path: "src/a".to_string(),
            content_hash: String::new(),
            language,
            size: UNREADABLE_SIZE,
            modified_at: UNREADABLE_MODIFIED_AT,
            indexed_at: 0,
            node_count: 0,
            errors: read_failure_result(ReadFailure {
                kind: std::io::ErrorKind::PermissionDenied,
                raw_os_error: None,
            })
            .errors,
            generated: false,
        };
        for language in [
            Language::TypeScript,
            Language::Yaml,
            Language::Twig,
            Language::Properties,
            Language::GodotScene,
            Language::GodotResource,
            Language::GodotProject,
        ] {
            assert_eq!(
                missing_symbols(&read_failed(language)),
                Some(MissingSymbols::ReadError),
                "{language:?}"
            );
        }
        let named_like_one = FileRecord {
            path: "read failed: a.ts".to_string(),
            content_hash: "0".repeat(64),
            size: 24,
            modified_at: 1,
            node_count: 1,
            errors: vec![format!(
                "read failed: a.ts: {PARSE_COLLAPSE_WARNING} - the file is indexed but contributes nothing to the graph"
            )],
            ..read_failed(Language::TypeScript)
        };
        assert_eq!(
            missing_symbols(&named_like_one),
            Some(MissingSymbols::ParseError)
        );
    }

    /// The errors extraction records for a file whose read failed with
    /// `error`: what every indexing pass writes in its row.
    #[track_caller]
    fn read_failure_errors(error: &std::io::Error) -> Vec<String> {
        let source = SourceText::of_failed_read(error)
            .unwrap_or_else(|| panic!("a read that failed with {error:?} leaves no row"));
        extraction_of("src/a.ts", &source, &ExtractOptions::default(), |_| {}).errors
    }

    /// A read failure whose kind Rust does not name keeps the code the
    /// operating system gave it after that name, as the error's own message
    /// ends: an I/O error (EIO, 5 on Linux and macOS), and EDOM (33 there),
    /// the code of a lock violation on Windows.
    #[cfg(unix)]
    #[test]
    fn a_read_failure_rust_names_no_kind_for_keeps_its_os_error_code() {
        for (code, recorded) in [
            (5, "read failed: Uncategorized (os error 5)"),
            (33, "read failed: Uncategorized (os error 33)"),
        ] {
            assert_eq!(
                read_failure_errors(&std::io::Error::from_raw_os_error(code)),
                [recorded],
                "os error {code}"
            );
        }
    }

    /// A read failure of a kind Rust names is recorded by that name alone,
    /// whether or not the operating system gave it a code: a denied read
    /// (EACCES on Unix, ERROR_ACCESS_DENIED on Windows), and on Linux and
    /// macOS a broken pipe (EPIPE, 32 there), the code of a sharing
    /// violation on Windows.
    #[test]
    fn a_read_failure_of_a_kind_rust_names_is_recorded_by_that_name() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            read_failure_errors(&denied),
            ["read failed: PermissionDenied"]
        );
        let denied_code = if cfg!(windows) { 5 } else { 13 };
        assert_eq!(
            read_failure_errors(&std::io::Error::from_raw_os_error(denied_code)),
            ["read failed: PermissionDenied"],
            "os error {denied_code}"
        );
        #[cfg(unix)]
        assert_eq!(
            read_failure_errors(&std::io::Error::from_raw_os_error(32)),
            ["read failed: BrokenPipe"]
        );
    }

    /// On Windows a sharing violation and a lock violation, whose kind Rust
    /// does not name, are recorded by names of their own; another failure
    /// Rust names no kind for keeps its code there too (ERROR_IO_DEVICE).
    #[cfg(windows)]
    #[test]
    fn a_sharing_or_lock_violation_is_recorded_by_its_own_name_on_windows() {
        for (code, recorded) in [
            (32, "read failed: SharingViolation"),
            (33, "read failed: LockViolation"),
            (1117, "read failed: Uncategorized (os error 1117)"),
        ] {
            assert_eq!(
                read_failure_errors(&std::io::Error::from_raw_os_error(code)),
                [recorded],
                "os error {code}"
            );
        }
    }

    /// A read failure's name is a function of its kind and OS code alone:
    /// the kind as Rust names it, with the code beside a kind Rust does not
    /// name. Only on Windows do the codes of a sharing and a lock violation
    /// name the failure, before whatever kind comes with them.
    #[test]
    fn a_read_failure_is_named_from_its_kind_and_os_code_alone() {
        use std::io::ErrorKind;
        let unnamed = std::io::Error::from_raw_os_error(i32::MAX).kind();
        assert_eq!(format!("{unnamed:?}"), UNNAMED_KIND);
        for (kind, code, name) in [
            (ErrorKind::PermissionDenied, None, "PermissionDenied"),
            (ErrorKind::PermissionDenied, Some(13), "PermissionDenied"),
            (unnamed, None, "Uncategorized"),
            (unnamed, Some(5), "Uncategorized (os error 5)"),
        ] {
            assert_eq!(read_failure_label(kind, code), name, "{kind:?} {code:?}");
        }
        let (sharing, lock, busy) = if cfg!(windows) {
            ("SharingViolation", "LockViolation", "SharingViolation")
        } else {
            (
                "Uncategorized (os error 32)",
                "Uncategorized (os error 33)",
                "ResourceBusy",
            )
        };
        assert_eq!(read_failure_label(unnamed, Some(32)), sharing);
        assert_eq!(read_failure_label(unnamed, Some(33)), lock);
        assert_eq!(read_failure_label(ErrorKind::ResourceBusy, Some(32)), busy);
    }

    /// The row a read failure leaves records that failure, as the check
    /// compares the text the row was written with: a failure Rust names no
    /// kind for is told by its OS code, and one of a kind Rust names by that
    /// name, whether or not an OS code came with it.
    #[test]
    fn a_read_failure_row_records_the_failure_it_was_written_for() {
        use codegraph_core::source_file::{UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE};
        use codegraph_core::types::FileRecord;
        let row = |failure: ReadFailure| FileRecord {
            path: "src/a.ts".to_string(),
            content_hash: String::new(),
            language: Language::TypeScript,
            size: UNREADABLE_SIZE,
            modified_at: UNREADABLE_MODIFIED_AT,
            indexed_at: 0,
            node_count: 0,
            errors: read_failure_result(failure).errors,
            generated: false,
        };
        let failure = |code: i32| ReadFailure::of(&std::io::Error::from_raw_os_error(code));
        // Codes Rust names no kind for: EIO and EDOM on Unix, an I/O device
        // error and a CRC error on Windows.
        let (one, other) = if cfg!(windows) { (1117, 23) } else { (5, 33) };
        assert_eq!(failure(one).kind, failure(other).kind);
        assert!(records_read_failure(&row(failure(one)), failure(one)));
        assert!(!records_read_failure(&row(failure(one)), failure(other)));
        let denied = ReadFailure {
            kind: std::io::ErrorKind::PermissionDenied,
            raw_os_error: None,
        };
        let denied_with_code = failure(if cfg!(windows) { 5 } else { 13 });
        assert!(records_read_failure(&row(denied), denied_with_code));
        assert!(records_read_failure(&row(denied_with_code), denied));
        assert!(!records_read_failure(&row(denied), failure(one)));
    }

    use super::*;

    #[test]
    fn the_unstorable_notice_escapes_and_caps_the_names_it_lists() {
        assert_eq!(unstorable_notice(&[]), None);
        let one = unstorable_notice(&[PathBuf::from("src/a\\b.cs")]).unwrap();
        assert_eq!(
            one,
            "skipped 1 path(s) whose names CodeGraph cannot store exactly \
             (a backslash, or not valid UTF-8): \"src/a\\\\b.cs\""
        );
        let raw = (0..7)
            .map(|n| PathBuf::from(format!("d/n{n}\n\u{1b}[31m")))
            .collect::<Vec<_>>();
        let many = unstorable_notice(&raw).unwrap();
        assert!(many.starts_with("skipped 7 path(s) "), "{many}");
        assert!(many.ends_with("\"d/n4\\n\\u{1b}[31m\", …"), "{many}");
        assert!(!many.contains("n5"), "{many}");
        assert!(!many.contains('\n') && !many.contains('\u{1b}'), "{many}");
    }
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::SystemTime;

    fn unique_project(tag: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("cg_scan_{tag}_{}_{nanos}_{n}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp project");
        dir
    }

    fn touch(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).expect("create parent dirs");
        fs::write(&path, contents).expect("write file");
    }

    /// The scanner excludes ONLY the exact selected index root, never an
    /// arbitrary `.codegraph-*`-prefixed user directory.
    #[test]
    fn scan_keeps_user_codegraph_prefixed_dir_but_excludes_reserved_roots() {
        let project = unique_project("reserved_roots");
        touch(
            &project,
            ".codegraph-sources/kept.ts",
            "export const a = 1;",
        );
        touch(&project, ".codegraph/codegraph.db", "reserved");
        touch(
            &project,
            ".codegraph-v2/retired_name.ts",
            "export const retired = 0;",
        );
        touch(&project, "src/app.ts", "export const b = 2;");

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan project");

        assert!(
            files.contains(&".codegraph-sources/kept.ts".to_string()),
            "a user `.codegraph-sources` dir must stay scannable: {files:?}"
        );
        assert!(
            files.contains(&"src/app.ts".to_string()),
            "ordinary source must be indexed: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with(".codegraph/")),
            "the selected `.codegraph` root must be excluded: {files:?}"
        );
        assert!(
            files.contains(&".codegraph-v2/retired_name.ts".to_string()),
            "the retired basename is not reserved and must stay scannable: {files:?}"
        );

        fs::remove_dir_all(&project).ok();
    }

    /// Exclusion is by EXACT resolved root PATH, not basename: a directory that
    /// merely SHARES the reserved basename but lives at a different path (nested
    /// under a source subtree) is NOT a resolved root and stays scannable.
    #[test]
    fn scan_excludes_only_top_level_root_paths_not_same_named_nested_dirs() {
        let project = unique_project("reserved_nested");
        touch(&project, ".codegraph/inner.ts", "export const r = 0;");
        touch(&project, "src/.codegraph/nested.ts", "export const a = 1;");
        touch(&project, "src/app.ts", "export const b = 2;");

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan project");

        assert!(
            files.contains(&"src/.codegraph/nested.ts".to_string()),
            "a same-basename dir nested off the root is NOT the reserved root: {files:?}"
        );
        assert!(files.contains(&"src/app.ts".to_string()), "{files:?}");
        assert!(
            !files.iter().any(|f| f.starts_with(".codegraph/")),
            "the top-level `.codegraph` root is still excluded: {files:?}"
        );

        fs::remove_dir_all(&project).ok();
    }

    /// Upstream #3050: a run of three or more asterisks is written `**`, an
    /// escaped character is kept with its backslash, and a line with no such
    /// run is the line itself.
    #[test]
    fn a_gitignore_line_keeps_git_asterisk_runs() {
        for (line, read) in [
            ("stars/***/z.ts", "stars/**/z.ts"),
            ("a/****/z", "a/**/z"),
            ("***/z.ts", "**/z.ts"),
            ("d/***", "d/**"),
            ("a***b.ts", "a**b.ts"),
            ("a/**/z", "a/**/z"),
            ("\\***x", "\\***x"),
            ("\\*\\*\\*", "\\*\\*\\*"),
            ("*.log", "*.log"),
        ] {
            assert_eq!(git_asterisk_runs(line), read, "{line}");
        }
        assert!(matches!(git_asterisk_runs("a/**/z"), Cow::Borrowed(_)));
    }

    /// A real directory scan of a Godot project (a `project.godot` beside
    /// `addons/`) skips the regenerated `.godot/` engine cache and the
    /// vendored `addons/` plugin tree while still finding first-party `.gd`
    /// business code.
    #[test]
    fn scan_ignores_godot_cache_and_addons_by_default() {
        let project = unique_project("godot");
        touch(&project, "project.godot", "config_version=5\n");
        touch(&project, "player.gd", "extends Node");
        touch(&project, ".godot/imported/icon.png-abc.ctex", "cache");
        touch(&project, ".godot/global_script_class_cache.cfg", "[]");
        touch(
            &project,
            "addons/some_plugin/plugin.gd",
            "extends EditorPlugin",
        );

        let options = ExtractOptions::default();
        let files = scan_project(&project, &options).expect("scan project");

        assert!(
            files.contains(&"player.gd".to_string()),
            "first-party business code must be indexed: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with(".godot/")),
            ".godot/ engine cache must be skipped: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with("addons/")),
            "addons/ vendored plugins must be skipped: {files:?}"
        );

        fs::remove_dir_all(&project).ok();
    }

    /// `build` is a legal JVM package segment: a Java/Kotlin/Scala package
    /// directory named `build` under a conventional source root stays indexed,
    /// while module build output and the other defaults inside it stay pruned
    /// (upstream #1642).
    #[test]
    fn scan_keeps_jvm_packages_named_build_but_prunes_build_output() {
        let project = unique_project("jvm_build_package");
        touch(
            &project,
            "src/main/java/com/acme/build/Builder.java",
            "class Builder {}",
        );
        touch(
            &project,
            "app/src/test/kotlin/build/BuildTest.kt",
            "class BuildTest",
        );
        touch(&project, "src/main/scala/build/Tool.scala", "object Tool");
        touch(&project, "build/generated/Gen.java", "class Gen {}");
        touch(&project, "app/build/classes/Out.java", "class Out {}");
        touch(
            &project,
            "src/main/resources/build/Res.java",
            "class Res {}",
        );
        touch(
            &project,
            "src/main/java/build/node_modules/dep.js",
            "export {}",
        );

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan project");
        assert_eq!(
            files,
            vec![
                "app/src/test/kotlin/build/BuildTest.kt".to_string(),
                "src/main/java/com/acme/build/Builder.java".to_string(),
                "src/main/scala/build/Tool.scala".to_string(),
            ]
        );

        fs::remove_dir_all(&project).ok();
    }

    /// A team authoring first-party code under `addons/` can re-include it by
    /// overriding `indexing.ignore_dirs` (the same override surface a custom
    /// `.codegraph/config.toml` populates), proving the default is opt-out.
    #[test]
    fn scan_reincludes_addons_when_override_drops_it() {
        let project = unique_project("godot_override");
        touch(&project, "addons/first_party/tool.gd", "extends Node");
        touch(&project, ".godot/cache.cfg", "[]");

        let mut options = ExtractOptions::default();
        options.ignore_dirs.retain(|dir| dir != "addons");
        let files = scan_project(&project, &options).expect("scan project");
        assert!(
            files.contains(&"addons/first_party/tool.gd".to_string()),
            "addons/ must be re-includable via ignore_dirs override: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with(".godot/")),
            ".godot/ stays ignored even when addons is re-included: {files:?}"
        );

        fs::remove_dir_all(&project).ok();
    }

    /// `[indexing] exclude` skips root-relative path patterns the same way
    /// `.gitignore` does, while leaving everything else indexed.
    #[test]
    fn scan_honors_config_exclude_patterns() {
        let project = unique_project("exclude");
        touch(&project, "src/app.ts", "export const a = 1;");
        touch(&project, "static/bundle.ts", "export const b = 2;");
        touch(&project, "gen/out.ts", "export const c = 3;");

        let options = ExtractOptions {
            exclude: vec!["static/".to_string(), "gen".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &options).expect("scan project");

        assert!(
            files.contains(&"src/app.ts".to_string()),
            "non-excluded source must be indexed: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with("static/")),
            "excluded static/ must be skipped: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with("gen/")),
            "excluded gen must be skipped: {files:?}"
        );

        fs::remove_dir_all(&project).ok();
    }

    /// #1063 (a): a `.gitignore`d dir named in `include` is force-indexed.
    #[test]
    fn scan_include_forces_gitignored_dir_into_index() {
        let project = unique_project("include_dir");
        touch(&project, ".gitignore", "Tools/\n");
        touch(&project, "src/app.ts", "export const a = 1;");
        touch(&project, "Tools/helper.ts", "export const b = 2;");

        let options = ExtractOptions {
            include: vec!["Tools/".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &options).expect("scan project");
        assert!(
            files.contains(&"Tools/helper.ts".to_string()),
            "gitignored Tools/ in include must be indexed: {files:?}"
        );
        assert!(files.contains(&"src/app.ts".to_string()));
        fs::remove_dir_all(&project).ok();
    }

    /// #1063 (b): a built-in skip (`node_modules`) named in `include` stays
    /// skipped — include can never resurface a built-in ignored dir.
    #[test]
    fn scan_include_never_reincludes_builtin_skip() {
        let project = unique_project("include_builtin");
        touch(&project, "src/app.ts", "export const a = 1;");
        touch(&project, "node_modules/pkg/index.ts", "export const x = 1;");

        let options = ExtractOptions {
            include: vec!["node_modules/".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &options).expect("scan project");
        assert!(
            !files.iter().any(|f| f.starts_with("node_modules/")),
            "include must not resurface a built-in skip: {files:?}"
        );
        assert!(files.contains(&"src/app.ts".to_string()));
        fs::remove_dir_all(&project).ok();
    }

    /// #1063 (c): a path in BOTH `include` and `exclude` is skipped — an
    /// explicit `exclude` always wins over `include`.
    #[test]
    fn scan_exclude_wins_over_include() {
        let project = unique_project("include_exclude");
        touch(&project, ".gitignore", "Tools/\n");
        touch(&project, "Tools/helper.ts", "export const b = 2;");

        let options = ExtractOptions {
            include: vec!["Tools/".to_string()],
            exclude: vec!["Tools/".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &options).expect("scan project");
        assert!(
            !files.iter().any(|f| f.starts_with("Tools/")),
            "exclude must win over include: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    /// #1063 (d): an `include` naming a SINGLE FILE (or nested `**` glob) under a
    /// gitignored ANCESTOR is indexed — the ancestor dir is descended even though
    /// the ordered model would prune it, while non-included siblings stay pruned.
    #[test]
    fn scan_include_reaches_file_under_gitignored_ancestor() {
        let project = unique_project("include_ancestor");
        touch(&project, ".gitignore", "Local/\n");
        touch(&project, "Local/ts/wanted.ts", "export const w = 1;");
        touch(&project, "Local/ts/other.ts", "export const o = 2;");
        touch(&project, "Local/skip.ts", "export const s = 3;");

        let options = ExtractOptions {
            include: vec!["Local/ts/wanted.ts".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &options).expect("scan project");
        assert!(
            files.contains(&"Local/ts/wanted.ts".to_string()),
            "a file include under a gitignored ancestor must be indexed: {files:?}"
        );
        assert!(
            !files.contains(&"Local/ts/other.ts".to_string())
                && !files.contains(&"Local/skip.ts".to_string()),
            "non-included siblings under the ancestor stay pruned: {files:?}"
        );

        let glob = ExtractOptions {
            include: vec!["Local/ts/**".to_string()],
            ..ExtractOptions::default()
        };
        let files = scan_project(&project, &glob).expect("scan project");
        assert!(
            files.contains(&"Local/ts/wanted.ts".to_string())
                && files.contains(&"Local/ts/other.ts".to_string()),
            "a nested ** include pulls in the whole subdir: {files:?}"
        );
        assert!(
            !files.contains(&"Local/skip.ts".to_string()),
            "the ** glob does not reach a sibling outside its dir: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    /// #1063 (e): empty `include` leaves the scanned file set byte-identical.
    #[test]
    fn scan_empty_include_is_byte_identical() {
        let project = unique_project("include_empty");
        touch(&project, ".gitignore", "vendor/\n");
        touch(&project, "src/app.ts", "export const a = 1;");
        touch(&project, "vendor/dep.ts", "export const d = 2;");

        let base = scan_project(&project, &ExtractOptions::default()).expect("scan");
        let with_empty = scan_project(
            &project,
            &ExtractOptions {
                include: Vec::new(),
                ..ExtractOptions::default()
            },
        )
        .expect("scan");
        assert_eq!(
            base, with_empty,
            "empty include must not change the file set"
        );
        assert!(!base.iter().any(|f| f.starts_with("vendor/")));
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn extract_file_reads_and_parses_a_real_source_file() {
        let project = unique_project("extract_file");
        touch(&project, "src/lib.rs", "pub fn run() -> i32 { helper() }\n");
        let result = extract_file(&project, "src/lib.rs").expect("extract file");
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(
            result.nodes.iter().any(|n| n.name == "run"),
            "expected the run fn node: {:#?}",
            result.nodes
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn extract_project_merges_nodes_serially_and_in_parallel() {
        let project = unique_project("extract_project");
        touch(&project, "a.rs", "pub fn a() {}\n");
        touch(&project, "b.rs", "pub fn b() {}\n");

        let serial = ExtractOptions {
            parallel: false,
            ..ExtractOptions::default()
        };
        let merged = extract_project(&project, &serial).expect("serial extract");
        assert!(merged.nodes.iter().any(|n| n.name == "a"));
        assert!(merged.nodes.iter().any(|n| n.name == "b"));

        let parallel = ExtractOptions::default();
        let merged_par = extract_project(&project, &parallel).expect("parallel extract");
        assert!(merged_par.nodes.iter().any(|n| n.name == "a"));
        assert!(merged_par.nodes.iter().any(|n| n.name == "b"));

        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn extract_project_skips_over_size_limit_file_with_error() {
        let project = unique_project("extract_project_big");
        touch(&project, "small.rs", "pub fn ok() {}\n");
        touch(&project, "big.rs", &"// x\n".repeat(64));

        let options = ExtractOptions {
            max_file_size: 8,
            parallel: false,
            ..ExtractOptions::default()
        };
        let merged = extract_project(&project, &options).expect("extract");
        assert!(
            merged.errors.iter().any(|e| e.contains("exceeds max size")),
            "expected a size-skip error: {:?}",
            merged.errors
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn detect_language_unknown_for_extensionless_and_foreign_extensions() {
        assert_eq!(detect_language("README"), Language::Unknown);
        assert_eq!(detect_language("data.bin"), Language::Unknown);
        assert_eq!(detect_language("project.godot"), Language::GodotProject);
        assert_eq!(detect_language("src/lib.rs"), Language::Rust);
    }

    /// A Play routes file is a YAML file (upstream `isPlayRoutesFile`): the
    /// root's `conf/routes`, a project's under it, any `*.routes` include,
    /// the suffix case-sensitive; the scan indexes it as a file only.
    #[test]
    fn play_routes_files_are_yaml_files() {
        for path in [
            "conf/routes",
            "play-java-hello/conf/routes",
            "conf/api.routes",
            "modules/admin.routes",
        ] {
            assert!(is_play_routes_file(path), "{path}");
            assert_eq!(detect_language(path), Language::Yaml, "{path}");
            assert!(
                is_extractable_source_path(path, &ExtensionOverrides::default()),
                "{path}"
            );
        }
        for path in [
            "routes",
            "xconf/routes",
            "conf/routes.txt",
            "conf/ROUTES",
            "conf/api.ROUTES",
            "config/routes",
        ] {
            assert!(!is_play_routes_file(path), "{path}");
        }
        assert_eq!(detect_language("conf/routes.txt"), Language::Unknown);
        assert_eq!(detect_language("xconf/routes"), Language::Unknown);
    }

    #[test]
    fn gd_uid_sidecar_never_becomes_file_record() {
        assert_eq!(
            detect_language("Scripts/effect_manager.gd.uid"),
            Language::Unknown
        );
        assert!(
            !is_extractable_source_path(
                "Scripts/effect_manager.gd.uid",
                &ExtensionOverrides::default()
            ),
            ".gd.uid sidecar must never be scanned into a file record"
        );
    }

    #[test]
    fn metal_cu_cuh_map_to_cpp() {
        assert_eq!(detect_language("s.metal"), Language::Cpp);
        assert_eq!(detect_language("k.cu"), Language::Cpp);
        assert_eq!(detect_language("k.cuh"), Language::Cpp);
        assert_eq!(Language::ALL.len(), 42);
    }

    #[test]
    fn arkts_extension_maps_to_arkts() {
        assert_eq!(detect_language("view.ets"), Language::ArkTs);
    }

    #[test]
    fn sol_maps_to_solidity() {
        assert_eq!(detect_language("Token.sol"), Language::Solidity);
    }

    #[test]
    fn nix_extension_maps_to_nix() {
        assert_eq!(detect_language("flake.nix"), Language::Nix);
    }

    #[test]
    fn terraform_extensions_map_to_terraform() {
        assert_eq!(detect_language("main.tf"), Language::Terraform);
        assert_eq!(detect_language("prod.tfvars"), Language::Terraform);
        assert_eq!(detect_language("main.tofu"), Language::Terraform);
    }

    #[test]
    fn erlang_extensions_map_to_erlang() {
        assert_eq!(detect_language("m.erl"), Language::Erlang);
        assert_eq!(detect_language("defs.hrl"), Language::Erlang);
    }

    /// W7-24d: an escript, and an OTP application resource file by its whole
    /// suffix, in any case (upstream `isErlangAppFile`), are Erlang; a bare
    /// `.src` is nothing.
    #[test]
    fn w724d_escripts_and_app_resource_files_are_erlang() {
        assert_eq!(detect_language("bin/tool.escript"), Language::Erlang);
        assert_eq!(detect_language("src/sample.app.src"), Language::Erlang);
        assert_eq!(detect_language("ebin/sample.app"), Language::Erlang);
        assert_eq!(detect_language("src/SAMPLE.APP.SRC"), Language::Erlang);
        assert_eq!(detect_language("notes.src"), Language::Unknown);
        assert_eq!(detect_language("app"), Language::Unknown);
    }

    #[test]
    fn cfml_extensions_map_to_cfml() {
        assert_eq!(detect_language("Widget.cfc"), Language::Cfml);
        assert_eq!(detect_language("page.cfm"), Language::Cfml);
        assert_eq!(detect_language("Gadget.cfs"), Language::Cfml);
    }

    #[test]
    fn plain_ts_stays_typescript() {
        assert_eq!(detect_language("m.ts"), Language::TypeScript);
    }

    #[test]
    fn extract_source_unknown_language_yields_empty_no_error() {
        let result = extract_source("mystery.unknownext", "content", None);
        assert!(result.nodes.is_empty());
        assert!(
            result.errors.is_empty(),
            "unknown language must be silent: {:?}",
            result.errors
        );
    }

    #[test]
    fn extract_source_file_level_only_language_is_empty() {
        let result = extract_source("config.yaml", "a: 1\nb: 2\n", Some(Language::Yaml));
        assert!(result.nodes.is_empty());
        assert!(result.edges.is_empty());
        assert!(result.errors.is_empty());
    }

    #[test]
    fn size_skip_result_formats_the_error_and_is_empty() {
        let skip = size_skip_result("huge.rs", 100, 50);
        assert!(skip.nodes.is_empty());
        assert_eq!(skip.errors.len(), 1);
        assert!(skip.errors[0].contains("100 > 50"));
        assert!(skip.errors[0].contains("huge.rs"));
    }

    #[test]
    fn is_ignored_by_patterns_matches_dir_prefix_and_suffix_forms() {
        assert!(pattern_matches("dist/app.js", "dist/"));
        assert!(pattern_matches("gen", "gen"));
        assert!(pattern_matches("src/gen", "gen"));
        assert!(pattern_matches("tmpfile.txt", "tmp*"));
        assert!(!pattern_matches("src/app.js", "dist/"));
        assert!(!pattern_matches("src/app.js", "gen"));
        assert!(!pattern_matches("src/app.js", "tmp*"));
    }

    #[test]
    fn scan_excludes_android_res_variants_by_default() {
        // #1047: standard Android res/ subdirs (and their locale/density
        // variants) are excluded by default; real code stays indexed.
        let project = unique_project("android_res");
        touch(&project, "src/main/java/App.java", "class App {}");
        touch(&project, "res/values/strings.xml", "<resources/>");
        touch(&project, "res/values-es/strings.xml", "<resources/>");
        touch(&project, "res/drawable/ic.xml", "<vector/>");
        touch(&project, "res/drawable-hdpi/ic.xml", "<vector/>");
        touch(&project, "res/layout/main.xml", "<LinearLayout/>");
        touch(&project, "res/menu/m.xml", "<menu/>");

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
        assert!(
            files.contains(&"src/main/java/App.java".to_string()),
            "first-party Java must be indexed: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with("res/")),
            "Android res/ variants must be excluded by default: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn scan_keeps_res_raw_and_src_main_resources_by_default() {
        // #1047 preservation: res/raw/ holds real assets and MyBatis mapper XML
        // under src/main/resources/ carries code symbols — neither is excluded.
        let project = unique_project("android_keep");
        touch(&project, "res/raw/data.xml", "<data/>");
        touch(
            &project,
            "src/main/resources/mapper/UserMapper.xml",
            "<mapper/>",
        );
        touch(&project, "res/values/strings.xml", "<resources/>");

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
        assert!(
            files.contains(&"res/raw/data.xml".to_string()),
            "res/raw/ must be kept: {files:?}"
        );
        assert!(
            files.contains(&"src/main/resources/mapper/UserMapper.xml".to_string()),
            "src/main/resources/ MyBatis mappers must be kept: {files:?}"
        );
        assert!(
            !files.contains(&"res/values/strings.xml".to_string()),
            "res/values/ still excluded alongside the kept dirs: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn gitignore_negation_reincludes_default_excluded_res_dir() {
        // #1047: a user can re-include a default-excluded res/ dir with a
        // .gitignore negation (`!res/values/`).
        let project = unique_project("android_negation");
        touch(&project, ".gitignore", "!res/values/\n");
        touch(&project, "res/values/strings.xml", "<resources/>");
        touch(&project, "res/drawable/ic.xml", "<vector/>");

        let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
        assert!(
            files.contains(&"res/values/strings.xml".to_string()),
            "negation must re-include res/values/: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.starts_with("res/drawable")),
            "un-negated res/drawable stays excluded: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn is_path_ignored_negation_is_last_match_wins() {
        let defaults = vec!["res/values*".to_string()];
        let user = vec!["!res/values/".to_string()];
        assert!(is_path_ignored(
            "res/values/strings.xml",
            &[&defaults],
            None
        ));
        assert!(!is_path_ignored(
            "res/values/strings.xml",
            &[&defaults, &user],
            None
        ));
        assert!(is_path_ignored(
            "res/values-es/strings.xml",
            &[&defaults, &user],
            None
        ));
    }

    #[test]
    fn scan_project_honors_root_gitignore() {
        let project = unique_project("gitignore");
        touch(&project, ".gitignore", "# comment\nvendor/\n\n*.log\n");
        touch(&project, "src/main.rs", "fn main() {}\n");
        touch(&project, "vendor/dep.rs", "pub fn dep() {}\n");
        let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(
            !files.iter().any(|f| f.starts_with("vendor/")),
            ".gitignore vendor/ must be skipped: {files:?}"
        );
        fs::remove_dir_all(&project).ok();
    }

    /// The root `.gitignore` is read with git's own rules, as upstream's `ignore`
    /// matcher reads it: a leading or inner `/` anchors a rule to the root, a
    /// slash-less rule applies at any depth, `*` and `**` glob, and nothing below
    /// an ignored directory can be re-included.
    #[test]
    fn scan_project_reads_the_root_gitignore_with_git_rules() {
        let project = unique_project("gitignore_git_rules");
        touch(
            &project,
            ".gitignore",
            "/artifacts/\n*.gen.ts\ndocs/**/draft/\nscratch/\nlogs/\n!logs/keep.ts\n",
        );
        for file in [
            "src/app.ts",
            "artifacts/a.ts",
            "src/artifacts/b.ts",
            "src/types.gen.ts",
            "docs/guide/draft/c.ts",
            "docs/guide/final/d.ts",
            "src/scratch/e.ts",
            "logs/keep.ts",
        ] {
            touch(&project, file, "export const x = 1;\n");
        }
        let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
        assert_eq!(
            files,
            vec!["docs/guide/final/d.ts", "src/app.ts", "src/artifacts/b.ts"]
        );
        fs::remove_dir_all(&project).ok();
    }

    /// The root `.gitignore` lines the ignore crate's line reader decides,
    /// as git reads them: a line's trailing spaces are dropped unless escaped
    /// (`kept\  ` keeps `kept `), a tab is part of the pattern, and a bare `!`
    /// is a line that says nothing.
    #[test]
    fn a_root_gitignore_rule_and_its_trailing_whitespace() {
        let project = unique_project("gitignore_trailing_space");
        touch(
            &project,
            ".gitignore",
            "notes.txt \nnotes.md\t\nspaced\\ \nkept\\  \n",
        );
        let gitignore = RootGitignore::load(&project);
        let verdicts: Vec<(&str, Option<bool>)> = [
            "notes.txt",
            "notes.txt ",
            "notes.md",
            "notes.md\t",
            "spaced ",
            "spaced",
            "kept ",
            "kept",
            "kept\\",
        ]
        .into_iter()
        .map(|path| (path, gitignore.verdict(path, false)))
        .collect();
        assert_eq!(
            verdicts,
            [
                ("notes.txt", Some(true)),
                ("notes.txt ", None),
                ("notes.md", None),
                ("notes.md\t", Some(true)),
                ("spaced ", Some(true)),
                ("spaced", None),
                ("kept ", Some(true)),
                ("kept", None),
                ("kept\\", None),
            ]
        );
        touch(&project, ".gitignore", "*.log\n!\n");
        let gitignore = RootGitignore::load(&project);
        assert_eq!(gitignore.verdict("debug.log", false), Some(true));
        fs::remove_dir_all(&project).ok();
    }

    /// An explicit root `.gitignore` still decides a JVM package named `build`
    /// (upstream #1642): a bare `build/` hides it as git does, while Android's
    /// anchored `/build` and Spring Initializr's `build/` plus
    /// `!**/src/main/**/build/` keep it. Module build output stays pruned.
    #[test]
    fn root_gitignore_still_decides_jvm_packages_named_build() {
        for (gitignore, kept) in [
            ("build/\n", false),
            ("/build\n", true),
            (
                "build/\n!**/src/main/**/build/\n!**/src/test/**/build/\n",
                true,
            ),
        ] {
            let project = unique_project("jvm_build_gitignore");
            touch(&project, ".gitignore", gitignore);
            touch(&project, "src/main/java/App.java", "class App {}");
            touch(
                &project,
                "src/main/java/com/acme/build/Hidden.java",
                "class Hidden {}",
            );
            touch(&project, "app/build/generated/Out.java", "class Out {}");
            let files = scan_project(&project, &ExtractOptions::default()).expect("scan");
            let mut expected = vec!["src/main/java/App.java".to_string()];
            if kept {
                expected.push("src/main/java/com/acme/build/Hidden.java".to_string());
            }
            assert_eq!(files, expected, "{gitignore:?}");
            fs::remove_dir_all(&project).ok();
        }
    }

    #[test]
    fn scan_project_reports_visible_unsupported_extensions_in_the_same_walk() {
        let project = unique_project("unsupported-extensions");
        touch(&project, ".gitignore", "ignored.move\n");
        touch(&project, "a.move", "module a {}\n");
        touch(&project, "nested/b.MOVE", "module b {}\n");
        touch(&project, "tool.pl", "print 1;\n");
        touch(&project, "ignored.move", "module ignored {}\n");
        touch(&project, "README", "no extension\n");

        let report = scan_project_with_stats(&project, &ExtractOptions::default()).expect("scan");
        assert!(report.files.is_empty());
        assert_eq!(
            report.unsupported_by_extension,
            BTreeMap::from([(".move".to_string(), 2), (".pl".to_string(), 1)])
        );
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn extract_project_parallel_path_merges_results() {
        let project = unique_project("extract_project_par");
        touch(&project, "a.rs", "pub fn a() {}\n");
        touch(&project, "b.rs", "pub fn b() {}\n");
        let options = ExtractOptions {
            parallel: true,
            ..ExtractOptions::default()
        };
        let merged = extract_project(&project, &options).expect("extract");
        fs::remove_dir_all(&project).ok();
        assert!(
            merged.nodes.iter().any(|n| n.name == "a")
                && merged.nodes.iter().any(|n| n.name == "b"),
            "parallel extract merges both files: {:?}",
            merged.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn looks_like_cpp_export_macro_class() {
        assert!(looks_like_cpp(
            "class ENGINE_API UFoo : public UObject { };"
        ));
    }

    #[test]
    fn looks_like_cpp_plain_c_false() {
        assert!(!looks_like_cpp("struct Foo { int x; };\nvoid f(void);\n"));
    }

    #[test]
    fn looks_like_cpp_plain_base_clause_forms() {
        for source in [
            "struct Base {};\nstruct Derived : Base {};\n",
            "struct Derived : public Base {};\n",
            "struct Derived : ns::Base {};\n",
            "struct Derived : Base<int, Foo<T>> {};\n",
            "struct Derived final : Base {};\n",
            "class Derived : public A, private B\n{\n};\n",
            "struct Derived : virtual protected Base {};\n",
        ] {
            assert!(looks_like_cpp(source), "expected C++: {source}");
        }
    }

    #[test]
    fn looks_like_cpp_base_clause_scans_past_prefix() {
        let preamble =
            "#ifndef BIG_H\n#define BIG_H\n".to_string() + &"#define VALUE_0 0\n".repeat(700);
        assert!(preamble.len() > 8192);
        assert!(looks_like_cpp(&format!(
            "{preamble}struct Base {{}};\nstruct Derived : Base {{}};\n#endif\n"
        )));
    }

    #[test]
    fn looks_like_cpp_masks_c_false_positives() {
        for source in [
            "struct S { unsigned int a : 3; unsigned int b : 5; };\n",
            "static inline int sz(int x) { return x ? sizeof(struct foo) : 0; }\n",
            "static void g(void) {\nstruct_end:\n  return;\n}\n",
            "/* struct Fake : Base { }; */\nstruct Real { int x; };\n",
            "const char *s = \"struct Fake : Base {\";\nstruct Real { int x; };\n",
            "const char c = ':';\nstruct Real { int x; };\n",
            "#define FAKE struct Fake : Base {\nstruct Real { int x; };\n",
        ] {
            assert!(!looks_like_cpp(source), "expected C: {source}");
        }
    }

    #[test]
    fn looks_like_objc_interface() {
        assert!(looks_like_objc("@interface Foo\n@end\n"));
    }

    #[test]
    fn dot_h_reclassified_to_cpp_by_content() {
        let result = extract_source(
            "F.h",
            "class ENGINE_API UFoo : public UObject { GENERATED_BODY() };",
            None,
        );
        assert!(
            result.nodes.iter().any(|n| n.name == "UFoo"),
            "a UE .h should be reclassified to C++ and yield a UFoo class node, got: {:?}",
            result
                .nodes
                .iter()
                .map(|n| (n.kind, n.name.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn dot_h_plain_derived_struct_is_cpp_without_phantom_function() {
        let result = extract_source(
            "min.h",
            "struct Base {};\nstruct Derived : Base {};\n",
            None,
        );
        let derived = result
            .nodes
            .iter()
            .find(|node| node.name == "Derived")
            .expect("Derived node");
        assert_eq!(derived.kind, codegraph_core::types::NodeKind::Struct);
        assert_eq!(derived.language, Language::Cpp);
        assert!(!result.nodes.iter().any(|node| {
            node.name == "Base" && node.kind == codegraph_core::types::NodeKind::Function
        }));
    }

    #[test]
    fn dot_h_plain_c_stays_c() {
        let result = extract_source("plain.h", "int add(int a, int b);\n", None);
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
    }

    /// Upstream #2161's Flow-typed component (`__tests__/flow-js.test.ts`).
    const FLOW_COMPONENT: &str = "/**\n * @flow strict-local\n * @format\n */\nimport typeof * as React from 'react';\nimport * as React from 'react';\n\ntype Props = $ReadOnly<{|\n  values: ?Array<string>,\n  onChange?: ?(event: {nativeEvent: {value: string}, ...}) => mixed,\n|}>;\n\nopaque type Token = string;\n\nclass SegmentedControl extends React.Component<Props> {\n  render(): React.Node {\n    return this._renderItems();\n  }\n\n  _renderItems(): React.Node {\n    return null;\n  }\n}\n\nmodule.exports = SegmentedControl;\n";

    #[test]
    fn a_flow_pragma_reads_a_javascript_file_as_tsx() {
        let none = ExtensionOverrides::default();
        let detect = |path: &str, source: &str| detect_language_for_source(path, source, &none);
        assert_eq!(
            detect("js/SegmentedControl.js", FLOW_COMPONENT),
            Language::Tsx
        );
        assert_eq!(
            detect("js/plain.js", "function plain() {}"),
            Language::JavaScript
        );
        assert_eq!(
            detect("js/x.js", "// @noflow\nconst a = 1;"),
            Language::JavaScript
        );
        assert_eq!(
            detect("js/x.jsx", "// @flow\nconst a = <b />;"),
            Language::Tsx
        );
        assert_eq!(
            detect("js/x.mjs", "/* @flow */\nexport const a = 1;"),
            Language::Tsx
        );
        // Only JavaScript reads the pragma.
        assert_eq!(
            detect("src/x.ts", "// @flow\nconst a = 1;"),
            Language::TypeScript
        );
        // A shebang line comes first; a byte-order mark is whitespace.
        assert_eq!(
            detect("bin/cli.js", "#!/usr/bin/env node\n// @flow\nmain();"),
            Language::Tsx
        );
        assert_eq!(
            detect("js/bom.js", "\u{feff}// @flow\nconst a = 1;"),
            Language::Tsx
        );
    }

    #[test]
    fn the_flow_pragma_is_read_from_the_leading_comments_only() {
        for source in [
            "const a = 1; // @flow\n",
            "'use strict';\n// @flow\n",
            "/* @flowtype */\nconst a = 1;\n",
            "// @flow\n// @noflow\nconst a = 1;\n",
            "/* @flow\nconst a = 1;\n",
            "#!/usr/bin/env node // @flow",
        ] {
            assert!(!has_flow_pragma(source), "{source:?}");
        }
        assert!(has_flow_pragma("// a\n\n/* b */ /** @flow */\n"));
        // The leading comments are read in the first 4096 UTF-16 code units
        // (`é` is one unit and two bytes).
        assert!(has_flow_pragma(&format!(
            "// {}\n// @flow\n",
            "é".repeat(4000)
        )));
        assert!(!has_flow_pragma(&format!(
            "// {}\n// @flow\n",
            "é".repeat(4096)
        )));
    }

    #[test]
    fn the_typescript_specs_blank_flow_syntax_keeping_every_offset() {
        let flow_only = Regex::new(r"\{\||\|\}|import\s+typeof|opaque\s+type|:\s*\?Array")
            .expect("Flow-only syntax");
        for language in [Language::TypeScript, Language::Tsx] {
            let spec = crate::lang::spec_for_language(language).expect("TypeScript spec");
            let out = spec.pre_parse(FLOW_COMPONENT, "js/SegmentedControl.js");
            assert_eq!(out.len(), FLOW_COMPONENT.len());
            assert_eq!(out.lines().count(), FLOW_COMPONENT.lines().count());
            assert!(!flow_only.is_match(&out), "{out}");
            // Not a Flow file, or not a JavaScript path: unchanged.
            assert_eq!(
                spec.pre_parse("const a = {| b |};", "plain.js"),
                "const a = {| b |};"
            );
            assert_eq!(spec.pre_parse(FLOW_COMPONENT, "src/x.tsx"), FLOW_COMPONENT);
        }
    }

    #[test]
    fn a_flow_typed_javascript_file_keeps_its_class_and_methods() {
        let flow = extract_source("js/SegmentedControl.js", FLOW_COMPONENT, None);
        let mut methods: Vec<(&str, Language)> = flow
            .nodes
            .iter()
            .filter(|node| node.kind == codegraph_core::types::NodeKind::Method)
            .map(|node| (node.name.as_str(), node.language))
            .collect();
        methods.sort_by_key(|(name, _)| *name);
        assert_eq!(
            methods,
            [("_renderItems", Language::Tsx), ("render", Language::Tsx)]
        );
        // A caller that names the language keeps it.
        let named = extract_source(
            "js/SegmentedControl.js",
            FLOW_COMPONENT,
            Some(Language::JavaScript),
        );
        assert!(
            named
                .nodes
                .iter()
                .all(|node| node.language == Language::JavaScript)
        );
    }

    fn cpp_raw_string(delimiter: &str) -> String {
        format!(
            "const char* kTemplate = R\"{delimiter}(\nstruct Ignored {{ int v; }};\n){delimiter}\";\n\nint after_the_raw_string(int x) {{\n  return x + 1;\n}}\n"
        )
    }

    #[test]
    fn parse_collapse_warning_is_honest_and_narrow() {
        let collapsed = extract_source("min.cpp", &cpp_raw_string("FILE_TEMPLATE_V1"), None);
        assert_eq!(
            collapsed
                .nodes
                .iter()
                .filter(|node| node.kind != codegraph_core::types::NodeKind::File)
                .count(),
            0
        );
        assert_eq!(collapsed.errors.len(), 1);
        assert!(is_extraction_warning(&collapsed.errors[0]));
        assert!(collapsed.errors[0].contains(PARSE_COLLAPSE_WARNING));

        let healthy = extract_source("min.cpp", &cpp_raw_string("FILE_TEMPLATE_V"), None);
        assert!(
            healthy
                .nodes
                .iter()
                .any(|node| node.name == "after_the_raw_string")
        );
        assert!(healthy.errors.is_empty(), "errors={:?}", healthy.errors);

        for (path, source) in [
            ("empty.cpp", ""),
            ("includes.cpp", "#include <stdio.h>\n#include <stdlib.h>\n"),
            (
                "survivor.cpp",
                "int before() { return 0; }\nconst char* x = R\"FILE_TEMPLATE_V1(\nstruct Ignored {};\n)FILE_TEMPLATE_V1\";\n",
            ),
        ] {
            let result = extract_source(path, source, None);
            assert!(
                result.errors.is_empty(),
                "a healthy/partially surviving file must not be called a collapse: {path}: {:?}",
                result.errors
            );
        }
    }

    /// A Kotlin file that ends in `@` or an annotation after a class head or
    /// a property, with no newline after it, is extracted:
    /// tree-sitter-kotlin-ng 1.1.0's scanner never returns on one. Each file
    /// is extracted on a thread of its own, so a parse that does not return
    /// fails the test instead of hanging the test binary. Every node stays
    /// within the file's own two lines.
    #[test]
    fn a_kotlin_file_ending_in_an_annotation_without_a_newline_is_extracted() {
        use codegraph_core::types::NodeKind;
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::{Duration, Instant};
        let files = [
            ("class A\n@", Some((NodeKind::Class, "A"))),
            ("val x = 1\n@Suppress", None),
            ("interface I\n@", Some((NodeKind::Interface, "I"))),
            ("class A\n@Suppress(\"x\"", Some((NodeKind::Class, "A"))),
        ];
        let deadline = Instant::now() + Duration::from_secs(10);
        let results: Vec<_> = files
            .iter()
            .map(|&(source, _)| {
                let (sender, receiver) = channel();
                std::thread::spawn(move || {
                    let _ = sender.send(extract_source("src/a.kt", source, None));
                });
                receiver
            })
            .collect();
        let mut hung = Vec::new();
        for (&(source, declared), receiver) in files.iter().zip(results) {
            let wait = deadline.saturating_duration_since(Instant::now());
            let result = match receiver.recv_timeout(wait) {
                Ok(result) => result,
                Err(RecvTimeoutError::Timeout) => {
                    hung.push(source);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => panic!("extracting {source:?} panicked"),
            };
            let file = result
                .nodes
                .iter()
                .find(|node| node.kind == NodeKind::File)
                .unwrap_or_else(|| panic!("{source:?}: no file node: {:?}", result.nodes));
            assert_eq!(file.end_line, 2, "{source:?}: the file node's last line");
            for node in &result.nodes {
                assert!(
                    node.end_line <= 2,
                    "{source:?}: a node ends past the file's last line: {node:?}"
                );
            }
            if let Some((kind, name)) = declared {
                assert!(
                    result
                        .nodes
                        .iter()
                        .any(|node| node.kind == kind && node.name == name),
                    "{source:?}: no {kind:?} {name}: {:?}",
                    result.nodes
                );
            }
        }
        assert!(
            hung.is_empty(),
            "extracting {hung:?} did not return within 10 s"
        );
    }

    #[test]
    fn observed_extraction_reports_stages_without_changing_output() {
        let source = "export function answer(): number { return 42; }\n";
        let mut ordinary = extract_source_with(
            "src/answer.ts",
            source,
            None,
            &ExtensionOverrides::default(),
        );
        let mut stages = Vec::new();
        let mut observed = extract_source_with_observer(
            "src/answer.ts",
            source,
            None,
            &ExtensionOverrides::default(),
            |stage| stages.push(stage),
        );
        ordinary.duration_ms = 0;
        observed.duration_ms = 0;
        assert_eq!(observed, ordinary);
        assert_eq!(
            stages,
            vec![
                ExtractionStage::DetectLanguage,
                ExtractionStage::Prepare,
                ExtractionStage::Embedded,
                ExtractionStage::Prepare,
                ExtractionStage::TreeSitterParse,
                ExtractionStage::Walk,
            ]
        );
    }

    /// A sandbox holding a project root `repo` and a sibling `outside`
    /// directory with one source file, removed on drop.
    struct Contained {
        sandbox: PathBuf,
        repo: PathBuf,
        outside: PathBuf,
    }

    impl Contained {
        fn new(tag: &str) -> Self {
            let sandbox = unique_project(&format!("contained_{tag}"));
            let repo = sandbox.join("repo");
            let outside = sandbox.join("outside");
            fs::create_dir_all(&repo).unwrap();
            touch(
                &outside,
                "secret.cs",
                "public class OutsideSecret { public void Leak() {} }\n",
            );
            Self {
                sandbox,
                repo,
                outside,
            }
        }
    }

    impl Drop for Contained {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.sandbox);
        }
    }

    /// On Linux and macOS a backslash is an ordinary byte of a file name, so a
    /// repository can hold names that read as other paths once a backslash is
    /// taken for a separator. The scan skips every name it cannot store as it
    /// is: none of them, nor anything below such a directory, is scanned.
    #[cfg(unix)]
    #[test]
    fn scan_skips_names_it_cannot_store() {
        let project = Contained::new("names");
        let repo = &project.repo;
        for real in ["inside.cs", "x.cs", "a/b.cs", "a/ina.cs", "d/y.cs"] {
            touch(repo, real, "public class Real {}\n");
        }
        let rooted = format!(
            "{}\\secret.cs",
            project.outside.to_string_lossy().replace('/', "\\")
        );
        for decoy in [
            "..\\outside\\secret.cs",
            rooted.as_str(),
            "a\\..\\..\\outside\\secret.cs",
            ".\\x.cs",
            "a\\\\b.cs",
            "d\\/y.cs",
            "..\\..\\outdir/z.cs",
        ] {
            touch(repo, decoy, "public class Decoy {}\n");
        }

        let scanned = scan_project_with_stats(repo, &ExtractOptions::default()).expect("scan");
        assert_eq!(
            scanned.files,
            ["a/b.cs", "a/ina.cs", "d/y.cs", "inside.cs", "x.cs"],
            "only the names the index can store are scanned"
        );
        // Each skipped entry is listed once, at its own name: nothing below
        // the directories `d\` and `..\..\outdir` is reached.
        let mut skipped = vec![
            "..\\outside\\secret.cs".to_string(),
            rooted.clone(),
            "a\\..\\..\\outside\\secret.cs".to_string(),
            ".\\x.cs".to_string(),
            "a\\\\b.cs".to_string(),
            "d\\".to_string(),
            "..\\..\\outdir".to_string(),
        ];
        skipped.sort();
        assert_eq!(
            scanned.unstorable,
            skipped.into_iter().map(PathBuf::from).collect::<Vec<_>>()
        );
    }

    /// A name that is not valid UTF-8 cannot be stored as it is either (Linux;
    /// macOS refuses to create one): the scan skips it, so extracting the
    /// project reads only the files beside it.
    #[cfg(target_os = "linux")]
    #[test]
    fn scan_skips_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;

        let project = Contained::new("not_utf8");
        let repo = &project.repo;
        touch(repo, "inside.cs", "public class Inside {}\n");
        fs::write(
            repo.join(std::ffi::OsStr::from_bytes(b"b\xff.cs")),
            "public class NotUnicode {}\n",
        )
        .unwrap();

        let scanned = scan_project_with_stats(repo, &ExtractOptions::default()).expect("scan");
        assert_eq!(scanned.files, ["inside.cs"]);
        assert_eq!(
            scanned.unstorable,
            [PathBuf::from(std::ffi::OsStr::from_bytes(b"b\xff.cs"))]
        );
        let extracted = extract_project(repo, &ExtractOptions::default());
        assert!(
            extracted.is_ok(),
            "extracting the project reads only names it can store: {extracted:?}"
        );
    }

    /// Extracting one file by a path that leads outside the project root
    /// fails before anything is read, however the path is spelled.
    #[test]
    fn extract_file_refuses_a_path_outside_the_root() {
        let project = Contained::new("extract");
        fs::create_dir_all(project.repo.join("a")).unwrap();
        let absolute = project.outside.join("secret.cs");
        let mut paths = vec![
            PathBuf::from("../outside/secret.cs"),
            PathBuf::from("a/../../outside/secret.cs"),
            absolute,
        ];
        if cfg!(unix) {
            paths.push(PathBuf::from("a\\..\\..\\outside\\secret.cs"));
        }
        let extracted = paths
            .iter()
            .filter_map(|path| {
                let result = extract_file(&project.repo, path).ok()?;
                let names = result.nodes.into_iter().map(|node| node.name);
                Some((path.display().to_string(), names.collect::<Vec<_>>()))
            })
            .collect::<Vec<_>>();
        assert!(
            extracted.is_empty(),
            "extracted files outside the root: {extracted:?}"
        );
        // The refusal names the path, escaped, and touches no file: it is the
        // same under a root that does not exist.
        let missing = project.sandbox.join("no-such-root");
        for path in &paths {
            let error = extract_file(&missing, path)
                .expect_err("refused")
                .to_string();
            assert!(
                error.contains(&format!("{path:?}")) && error.contains("not a stored project path"),
                "{error}"
            );
        }
    }

    /// A stored path is extracted exactly as it was; `./x`, `""` and `.` are
    /// refused, the first because it would store an alias of `x`.
    #[test]
    fn extract_file_reads_stored_paths_only() {
        let project = Contained::new("stored_only");
        touch(&project.repo, "a/b.cs", "public class Inside {}\n");
        let result = extract_file(&project.repo, "a/b.cs").expect("a stored path");
        assert!(result.nodes.iter().any(|node| node.name == "Inside"));
        assert!(result.nodes.iter().all(|node| node.file_path == "a/b.cs"));
        for alias in ["./a/b.cs", "", "."] {
            assert!(extract_file(&project.repo, alias).is_err(), "{alias:?}");
        }
    }

    /// A file or directory that cannot be read fails the read with an error
    /// that names its path as text output writes one: a control character of
    /// the name is written `\u{XXXX}`, so the message cannot run an escape
    /// sequence in a terminal or add a line.
    #[cfg(unix)]
    #[test]
    fn a_read_error_names_the_path_escaped() {
        use std::os::unix::fs::PermissionsExt;

        let project = Contained::new("unreadable");
        let repo = &project.repo;
        let name = "src/c\u{1b}[2Jd.ts";
        touch(repo, name, "export const locked = 1;\n");
        touch(
            repo,
            "src/k\u{1b}[2Jl/inner.ts",
            "export const inner = 1;\n",
        );
        let file = repo.join(name);
        let directory = repo.join("src/k\u{1b}[2Jl");
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("change a mode")
        };
        mode(&file, 0o000);
        if fs::read(&file).is_ok() {
            // Running as root: permissions do not apply, nothing to prove.
            return;
        }
        let shown = |error: anyhow::Error| format!("{error:#}");
        let mut errors = vec![
            (
                "extract_file",
                shown(extract_file(repo, name).expect_err("unreadable")),
            ),
            (
                "extract_project",
                shown(extract_project(repo, &ExtractOptions::default()).expect_err("unreadable")),
            ),
        ];
        mode(&file, 0o644);
        mode(&directory, 0o000);
        let scanned = scan_project(repo, &ExtractOptions::default());
        mode(&directory, 0o755);
        errors.push(("scan_project", shown(scanned.expect_err("unlistable"))));
        let escaped = ["c\\u{001B}[2Jd.ts", "c\\u{001B}[2Jd.ts", "k\\u{001B}[2Jl"];
        let wrong: Vec<String> = errors
            .iter()
            .zip(escaped)
            .filter(|((_, error), escaped)| !error.contains(escaped) || error.contains('\u{1b}'))
            .map(|((what, error), _)| format!("{what}: {error:?}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
